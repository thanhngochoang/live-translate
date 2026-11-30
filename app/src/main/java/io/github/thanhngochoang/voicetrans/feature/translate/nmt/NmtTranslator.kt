package io.github.thanhngochoang.voicetrans.feature.translate.nmt

import android.util.Log
import io.github.thanhngochoang.voicetrans.feature.translate.api.EngineState
import io.github.thanhngochoang.voicetrans.feature.translate.api.LangEngineState
import io.github.thanhngochoang.voicetrans.feature.translate.api.SourceLang
import io.github.thanhngochoang.voicetrans.feature.translate.api.TranslateMode
import io.github.thanhngochoang.voicetrans.feature.translate.api.Translator
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import java.io.Closeable

/**
 * Translates with one engine per source language (NLLB for English, OPUS-MT for Chinese), each created on first use
 * and released after [idleUnloadMs] without use, on [retainOnly] for the other language, or on [trimMemory].
 * Nothing is loaded at startup: the two engines together take ~1.75 GB, which is more than a phone keeps alive.
 *
 * Locking: each language has its own lock, held while that engine loads, translates or unloads, so an engine is never
 * released mid-translation. A global lock (always taken after a language lock) keeps translations sequential, while a
 * load of one language can overlap a translation in the other.
 */
class NmtTranslator(
    private val modelsReady: suspend () -> Unit,
    private val loadEngine: (SourceLang) -> TextEngine,
    private val scope: CoroutineScope,
    private val dispatcher: CoroutineDispatcher,
    private val loadDispatcher: CoroutineDispatcher = dispatcher,
    private val idleUnloadMs: Long = IDLE_UNLOAD_MS,
) : Translator {

    fun interface TextEngine {
        fun translate(text: String, mode: TranslateMode): String
    }

    private class Slot {
        val lock = Mutex()
        var engine: TextEngine? = null
        var idleJob: Job? = null
    }

    private val slots = SourceLang.entries.associateWith { Slot() }
    private val translateLock = Mutex()
    @Volatile private var closed = false

    private val _state = MutableStateFlow<EngineState>(EngineState.Loading)
    override val state: StateFlow<EngineState> = _state.asStateFlow()

    private val _engineStates = MutableStateFlow<Map<SourceLang, LangEngineState>>(
        SourceLang.entries.associateWith { LangEngineState.Unloaded },
    )
    override val engineStates: StateFlow<Map<SourceLang, LangEngineState>> = _engineStates.asStateFlow()

    init {
        scope.launch {
            try {
                modelsReady()
                _state.value = EngineState.Ready
            } catch (e: CancellationException) {
                throw e
            } catch (t: Throwable) {
                Log.e(TAG, "models never became ready", t)
                _state.value = EngineState.Failed(t.message ?: "Models unavailable")
            }
        }
    }

    override suspend fun translate(text: String, from: SourceLang, mode: TranslateMode): Result<String> = runCatching {
        awaitModels()
        val slot = slots.getValue(from)
        slot.lock.withLock {
            check(!closed) { "Translator is closed" }
            val engine = ensureLoaded(from, slot)
            try {
                translateLock.withLock { withContext(dispatcher) { engine.translate(text, mode) } }
            } finally {
                scheduleIdleUnload(from, slot)
            }
        }
    }

    override fun preload(lang: SourceLang) {
        if (closed || _engineStates.value[lang] == LangEngineState.Ready) return
        val slot = slots.getValue(lang)
        scope.launch {
            runCatching { awaitModels() }.onFailure { return@launch }
            slot.lock.withLock {
                if (closed) return@withLock
                try {
                    ensureLoaded(lang, slot)
                    scheduleIdleUnload(lang, slot)
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Throwable) {
                    // Already logged and published as Failed; the next sentence retries.
                }
            }
        }
    }

    override fun retainOnly(lang: SourceLang) {
        for ((other, slot) in slots) {
            if (other == lang) continue
            scope.launch { slot.lock.withLock { unloadLocked(other, slot) } }
        }
    }

    override fun trimMemory() {
        for ((lang, slot) in slots) {
            if (!slot.lock.tryLock()) continue // loading or translating right now
            try {
                unloadLocked(lang, slot)
            } finally {
                slot.lock.unlock()
            }
        }
    }

    override fun close() {
        closed = true
        runBlocking {
            for ((lang, slot) in slots) slot.lock.withLock { unloadLocked(lang, slot) }
        }
    }

    private suspend fun awaitModels() {
        val s = state.first { it !is EngineState.Loading }
        if (s is EngineState.Failed) error(s.message)
    }

    /** Caller holds [Slot.lock]. */
    private suspend fun ensureLoaded(lang: SourceLang, slot: Slot): TextEngine {
        slot.engine?.let { return it }
        setLang(lang, LangEngineState.Loading)
        Log.i(TAG, "loading $lang engine")
        val engine = try {
            withContext(loadDispatcher) { loadEngine(lang) }
        } catch (e: CancellationException) {
            setLang(lang, LangEngineState.Unloaded)
            throw e
        } catch (t: Throwable) {
            Log.e(TAG, "failed to load $lang engine", t)
            setLang(lang, LangEngineState.Failed(t.message ?: "Failed to load $lang model"))
            throw t
        }
        slot.engine = engine
        setLang(lang, LangEngineState.Ready)
        Log.i(TAG, "$lang engine ready")
        return engine
    }

    /** Caller holds [Slot.lock]. */
    private fun scheduleIdleUnload(lang: SourceLang, slot: Slot) {
        slot.idleJob?.cancel()
        slot.idleJob = scope.launch {
            delay(idleUnloadMs)
            slot.lock.withLock {
                Log.i(TAG, "$lang engine idle for ${idleUnloadMs / 1000}s, releasing")
                slot.idleJob = null
                unloadLocked(lang, slot)
            }
        }
    }

    /** Caller holds [Slot.lock]. */
    private fun unloadLocked(lang: SourceLang, slot: Slot) {
        slot.idleJob?.cancel() // the idle job clears this before calling, so it never cancels itself
        slot.idleJob = null
        val engine = slot.engine ?: return
        slot.engine = null
        (engine as? Closeable)?.close()
        setLang(lang, LangEngineState.Unloaded)
        Log.i(TAG, "$lang engine released")
    }

    private fun setLang(lang: SourceLang, s: LangEngineState) {
        _engineStates.update { it + (lang to s) }
    }

    private companion object {
        const val TAG = "NmtTranslator"
        const val IDLE_UNLOAD_MS = 120_000L
    }
}
