package io.github.thanhngochoang.voicetrans.feature.translate.nmt

import io.github.thanhngochoang.voicetrans.feature.translate.api.EngineState
import io.github.thanhngochoang.voicetrans.feature.translate.api.LangEngineState
import io.github.thanhngochoang.voicetrans.feature.translate.api.SourceLang
import io.github.thanhngochoang.voicetrans.feature.translate.api.TranslateMode
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.Closeable
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

@OptIn(ExperimentalCoroutinesApi::class)
class NmtTranslatorTest {

    /** Fake engine factory: counts loads and closes per language. */
    private class Engines(private val failFirst: Set<SourceLang> = emptySet()) {
        val loads = ConcurrentHashMap<SourceLang, AtomicInteger>()
        val closes = ConcurrentHashMap<SourceLang, AtomicInteger>()
        var lastMode: TranslateMode? = null
        private val failed = ConcurrentHashMap.newKeySet<SourceLang>()

        fun loads(lang: SourceLang) = loads[lang]?.get() ?: 0
        fun closes(lang: SourceLang) = closes[lang]?.get() ?: 0

        fun load(lang: SourceLang): NmtTranslator.TextEngine {
            loads.getOrPut(lang) { AtomicInteger() }.incrementAndGet()
            if (lang in failFirst && failed.add(lang)) error("missing $lang model")
            return object : NmtTranslator.TextEngine, Closeable {
                override fun translate(text: String, mode: TranslateMode): String {
                    lastMode = mode
                    return "$lang:$text"
                }

                override fun close() {
                    closes.getOrPut(lang) { AtomicInteger() }.incrementAndGet()
                }
            }
        }
    }

    private fun TestScope.translator(
        engines: Engines,
        modelsReady: suspend () -> Unit = {},
    ): NmtTranslator {
        val d = StandardTestDispatcher(testScheduler)
        return NmtTranslator(
            modelsReady = modelsReady,
            loadEngine = engines::load,
            scope = backgroundScope,
            dispatcher = d,
            loadDispatcher = d,
            idleUnloadMs = IDLE,
        )
    }

    @Test
    fun loadsOnlyTheLanguageThatIsTranslated() = runTest {
        val engines = Engines()
        val t = translator(engines)

        assertEquals("EN:hello", t.translate("hello", SourceLang.EN).getOrThrow())

        assertEquals(1, engines.loads(SourceLang.EN))
        assertEquals(0, engines.loads(SourceLang.ZH))
        assertEquals(LangEngineState.Ready, t.engineStates.value[SourceLang.EN])
        assertEquals(LangEngineState.Unloaded, t.engineStates.value[SourceLang.ZH])

        assertEquals("ZH:你好", t.translate("你好", SourceLang.ZH).getOrThrow())
        assertEquals(1, engines.loads(SourceLang.ZH))
    }

    @Test
    fun noEngineLoadsAtStartup_stateReadyOnceModelsArePresent() = runTest {
        val engines = Engines()
        val gate = CompletableDeferred<Unit>()
        val t = translator(engines, modelsReady = { gate.await() })
        runCurrent()
        assertEquals(EngineState.Loading, t.state.value)

        gate.complete(Unit)
        runCurrent()

        assertEquals(EngineState.Ready, t.state.value)
        assertEquals(0, engines.loads(SourceLang.EN) + engines.loads(SourceLang.ZH))
    }

    @Test
    fun translateBeforeModelsReady_waits() = runTest {
        val engines = Engines()
        val gate = CompletableDeferred<Unit>()
        val t = translator(engines, modelsReady = { gate.await() })

        val pending = async { t.translate("wait", SourceLang.EN) }
        runCurrent()
        assertFalse(pending.isCompleted)

        gate.complete(Unit)
        assertEquals("EN:wait", pending.await().getOrThrow())
    }

    @Test
    fun modePassedThrough() = runTest {
        val engines = Engines()
        val t = translator(engines)
        t.translate("x", SourceLang.EN, TranslateMode.DRAFT)
        assertEquals(TranslateMode.DRAFT, engines.lastMode)
        t.translate("x", SourceLang.EN, TranslateMode.FINAL)
        assertEquals(TranslateMode.FINAL, engines.lastMode)
    }

    @Test
    fun concurrentCallers_shareOneLoad() = runTest {
        val engines = Engines()
        val t = translator(engines)

        val a = async { t.translate("a", SourceLang.EN) }
        val b = async { t.translate("b", SourceLang.EN) }
        t.preload(SourceLang.EN)

        assertEquals("EN:a", a.await().getOrThrow())
        assertEquals("EN:b", b.await().getOrThrow())
        runCurrent()
        assertEquals(1, engines.loads(SourceLang.EN))
    }

    @Test
    fun loadFailure_failsThatSentence_nextSentenceRetries() = runTest {
        val engines = Engines(failFirst = setOf(SourceLang.EN))
        val t = translator(engines)

        val first = t.translate("one", SourceLang.EN)
        assertTrue(first.isFailure)
        assertTrue(first.exceptionOrNull()!!.message!!.contains("missing EN model"))
        assertTrue(t.engineStates.value[SourceLang.EN] is LangEngineState.Failed)

        assertEquals("EN:two", t.translate("two", SourceLang.EN).getOrThrow())
        assertEquals(2, engines.loads(SourceLang.EN))
        assertEquals(LangEngineState.Ready, t.engineStates.value[SourceLang.EN])
    }

    @Test
    fun preload_loadsWithoutTranslating() = runTest {
        val engines = Engines()
        val t = translator(engines)

        t.preload(SourceLang.ZH)
        runCurrent()

        assertEquals(1, engines.loads(SourceLang.ZH))
        assertEquals(LangEngineState.Ready, t.engineStates.value[SourceLang.ZH])
        assertEquals(0, engines.loads(SourceLang.EN))
    }

    @Test
    fun idleEngine_isUnloadedAfterTimeout_andReloadedOnNextUse() = runTest {
        val engines = Engines()
        val t = translator(engines)
        t.translate("a", SourceLang.EN)

        advanceTimeBy(IDLE - 1_000)
        t.translate("b", SourceLang.EN) // use resets the idle timer
        advanceTimeBy(IDLE - 1_000)
        runCurrent()
        assertEquals(0, engines.closes(SourceLang.EN))

        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(1, engines.closes(SourceLang.EN))
        assertEquals(LangEngineState.Unloaded, t.engineStates.value[SourceLang.EN])

        t.translate("c", SourceLang.EN)
        assertEquals(2, engines.loads(SourceLang.EN))
    }

    @Test
    fun retainOnly_releasesTheOtherLanguage() = runTest {
        val engines = Engines()
        val t = translator(engines)
        t.translate("a", SourceLang.EN)
        t.translate("b", SourceLang.ZH)

        t.retainOnly(SourceLang.ZH)
        runCurrent()

        assertEquals(1, engines.closes(SourceLang.EN))
        assertEquals(0, engines.closes(SourceLang.ZH))
        assertEquals(LangEngineState.Unloaded, t.engineStates.value[SourceLang.EN])
        assertEquals(LangEngineState.Ready, t.engineStates.value[SourceLang.ZH])
    }

    @Test
    fun trimMemory_releasesIdleEngines_butNotABusyOne() = runBlocking {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val inTranslate = CountDownLatch(1)
        val unblock = CountDownLatch(1)
        val closed = ConcurrentHashMap<SourceLang, Boolean>()
        val t = NmtTranslator(
            modelsReady = {},
            loadEngine = { lang ->
                object : NmtTranslator.TextEngine, Closeable {
                    override fun translate(text: String, mode: TranslateMode): String {
                        if (lang == SourceLang.EN) {
                            inTranslate.countDown()
                            unblock.await(5, TimeUnit.SECONDS)
                        }
                        return "$lang:$text"
                    }

                    override fun close() { closed[lang] = true }
                }
            },
            scope = scope,
            dispatcher = Dispatchers.Default,
            loadDispatcher = Dispatchers.Default,
        )
        t.translate("idle", SourceLang.ZH).getOrThrow()
        val busy = async(Dispatchers.Default) { t.translate("busy", SourceLang.EN) }
        assertTrue(inTranslate.await(2, TimeUnit.SECONDS))

        t.trimMemory()

        assertEquals(true, closed[SourceLang.ZH])
        assertEquals(null, closed[SourceLang.EN])
        unblock.countDown()
        assertEquals("EN:busy", busy.await().getOrThrow())
        scope.cancel()
    }

    @Test
    fun closeDuringTranslate_waitsThenReleases() = runBlocking {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val releaseCount = AtomicInteger(0)
        val inTranslate = CountDownLatch(1)
        val unblock = CountDownLatch(1)
        val t = NmtTranslator(
            modelsReady = {},
            loadEngine = {
                object : NmtTranslator.TextEngine, Closeable {
                    override fun translate(text: String, mode: TranslateMode): String {
                        inTranslate.countDown()
                        unblock.await(5, TimeUnit.SECONDS)
                        return "done:$text"
                    }

                    override fun close() { releaseCount.incrementAndGet() }
                }
            },
            scope = scope,
            dispatcher = Dispatchers.Default,
            loadDispatcher = Dispatchers.Default,
        )
        val translateJob = async(Dispatchers.Default) { t.translate("in-flight", SourceLang.EN) }
        assertTrue(inTranslate.await(2, TimeUnit.SECONDS))

        val closeJob = launch(Dispatchers.Default) { t.close() }
        delay(50)
        assertEquals(0, releaseCount.get())

        unblock.countDown()
        translateJob.await()
        closeJob.join()
        assertEquals(1, releaseCount.get())
        assertTrue(t.translate("after", SourceLang.EN).isFailure)
        scope.cancel()
    }

    @Test
    fun callsAreSerialized_acrossLanguages() = runBlocking {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        val inFlight = AtomicInteger(0)
        val overlap = AtomicBoolean(false)
        val t = NmtTranslator(
            modelsReady = {},
            loadEngine = {
                NmtTranslator.TextEngine { text, _ ->
                    if (inFlight.incrementAndGet() > 1) overlap.set(true)
                    Thread.sleep(50)
                    inFlight.decrementAndGet()
                    "done:$text"
                }
            },
            scope = scope,
            dispatcher = Dispatchers.Default,
            loadDispatcher = Dispatchers.Default,
        )
        val jobs = listOf(
            async(Dispatchers.Default) { t.translate("1", SourceLang.EN) },
            async(Dispatchers.Default) { t.translate("2", SourceLang.ZH) },
            async(Dispatchers.Default) { t.translate("3", SourceLang.EN) },
        )
        jobs.forEach { it.await().getOrThrow() }
        assertFalse("Calls should not overlap", overlap.get())
        scope.cancel()
    }

    private companion object {
        const val IDLE = 120_000L
    }
}
