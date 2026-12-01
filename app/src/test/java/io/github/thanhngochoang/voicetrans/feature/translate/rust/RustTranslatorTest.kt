package io.github.thanhngochoang.voicetrans.feature.translate.rust

import io.github.thanhngochoang.voicetrans.feature.translate.api.EngineState
import io.github.thanhngochoang.voicetrans.feature.translate.api.LangEngineState
import io.github.thanhngochoang.voicetrans.feature.translate.api.SourceLang
import io.github.thanhngochoang.voicetrans.feature.translate.api.TranslateMode
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class RustTranslatorTest {

    /** Stands in for the Rust translator: reports Loading/Ready through the callback on first use of a language. */
    private class FakeNative(
        private val onState: (SourceLang, LangEngineState) -> Unit,
        private val failLoad: Set<SourceLang> = emptySet(),
    ) : NativeTranslator {
        val loaded = mutableSetOf<SourceLang>()
        val calls = mutableListOf<String>()
        var closed = false

        private fun load(lang: SourceLang) {
            if (lang in loaded) return
            onState(lang, LangEngineState.Loading)
            if (lang in failLoad) {
                onState(lang, LangEngineState.Failed("model files"))
                throw IllegalStateException("model files")
            }
            loaded += lang
            onState(lang, LangEngineState.Ready)
        }

        override fun translate(text: String, from: SourceLang, mode: TranslateMode): String {
            calls += "translate $from $mode"
            load(from)
            return "$from:$text"
        }

        override fun preload(lang: SourceLang) {
            calls += "preload $lang"
            load(lang)
        }

        override fun retainOnly(lang: SourceLang) {
            calls += "retainOnly $lang"
            for (other in loaded.filter { it != lang }) {
                loaded -= other
                onState(other, LangEngineState.Unloaded)
            }
        }

        override fun trimMemory() {
            calls += "trimMemory"
        }

        override fun close() {
            closed = true
        }
    }

    private class Factory(private val failLoad: Set<SourceLang> = emptySet(), private val failCreate: Boolean = false) {
        val created = mutableListOf<FakeNative>()
        val native get() = created.single()

        fun create(onState: (SourceLang, LangEngineState) -> Unit): NativeTranslator {
            if (failCreate) throw IllegalStateException("libonnxruntime.so missing")
            return FakeNative(onState, failLoad).also { created += it }
        }
    }

    private fun TestScope.translator(factory: Factory, modelsReady: suspend () -> Unit = {}) = RustTranslator(
        modelsReady = modelsReady,
        createNative = factory::create,
        scope = backgroundScope,
        ioDispatcher = StandardTestDispatcher(testScheduler),
    )

    @Test
    fun translateBeforeModelsReady_waits() = runTest {
        val models = CompletableDeferred<Unit>()
        val factory = Factory()
        val t = translator(factory) { models.await() }
        val result = async { t.translate("你好", SourceLang.ZH, TranslateMode.FINAL) }
        runCurrent()
        assertEquals(EngineState.Loading, t.state.value)
        assertFalse(result.isCompleted)
        assertTrue(factory.created.isEmpty())

        models.complete(Unit)
        assertEquals("ZH:你好", result.await().getOrThrow())
        assertEquals(EngineState.Ready, t.state.value)
    }

    @Test
    fun noNativeCreatedUntilFirstUse() = runTest {
        val factory = Factory()
        val t = translator(factory)
        runCurrent()
        assertEquals(EngineState.Ready, t.state.value)
        t.retainOnly(SourceLang.ZH)
        t.trimMemory()
        runCurrent()
        assertTrue("retainOnly/trimMemory must not create the native translator", factory.created.isEmpty())

        t.translate("hello", SourceLang.EN, TranslateMode.DRAFT).getOrThrow()
        t.translate("你好", SourceLang.ZH, TranslateMode.FINAL).getOrThrow()
        assertEquals(1, factory.created.size)
        assertEquals(listOf("translate EN DRAFT", "translate ZH FINAL"), factory.native.calls)
    }

    @Test
    fun engineStatesFollowNativeCallbacks() = runTest {
        val factory = Factory()
        val t = translator(factory)
        assertEquals(LangEngineState.Unloaded, t.engineStates.value[SourceLang.ZH])
        t.translate("你好", SourceLang.ZH, TranslateMode.FINAL).getOrThrow()
        assertEquals(LangEngineState.Ready, t.engineStates.value[SourceLang.ZH])
        assertEquals(LangEngineState.Unloaded, t.engineStates.value[SourceLang.EN])

        t.translate("hi", SourceLang.EN, TranslateMode.FINAL).getOrThrow()
        assertEquals(LangEngineState.Ready, t.engineStates.value[SourceLang.EN])
        t.retainOnly(SourceLang.EN)
        runCurrent()
        assertEquals(LangEngineState.Unloaded, t.engineStates.value[SourceLang.ZH])
        assertEquals(LangEngineState.Ready, t.engineStates.value[SourceLang.EN])
    }

    @Test
    fun loadFailure_surfacesAsFailedResult() = runTest {
        val factory = Factory(failLoad = setOf(SourceLang.ZH))
        val t = translator(factory)
        val r = t.translate("你好", SourceLang.ZH, TranslateMode.FINAL)
        assertTrue(r.isFailure)
        assertTrue(r.exceptionOrNull() is IllegalStateException)
        assertEquals("model files", r.exceptionOrNull()?.message)
        assertEquals(LangEngineState.Failed("model files"), t.engineStates.value[SourceLang.ZH])
    }

    @Test
    fun nativeCreationFailure_failsAndMarksLanguageFailed() = runTest {
        val t = translator(Factory(failCreate = true))
        val r = t.translate("你好", SourceLang.ZH, TranslateMode.FINAL)
        assertTrue(r.isFailure)
        assertEquals(LangEngineState.Failed("libonnxruntime.so missing"), t.engineStates.value[SourceLang.ZH])
        assertEquals(LangEngineState.Unloaded, t.engineStates.value[SourceLang.EN])
    }

    @Test
    fun modelsReadyThrows_stateFailed() = runTest {
        val factory = Factory()
        val t = translator(factory) { error("download failed") }
        runCurrent()
        assertEquals(EngineState.Failed("download failed"), t.state.value)
        val r = t.translate("hi", SourceLang.EN, TranslateMode.FINAL)
        assertTrue(r.isFailure)
        assertEquals("download failed", r.exceptionOrNull()?.message)
        assertTrue(factory.created.isEmpty())
    }

    @Test
    fun retainOnlyAndTrim_delegate() = runTest {
        val factory = Factory()
        val t = translator(factory)
        t.translate("hi", SourceLang.EN, TranslateMode.FINAL).getOrThrow()
        t.retainOnly(SourceLang.ZH)
        t.trimMemory()
        runCurrent()
        assertEquals(listOf("translate EN FINAL", "retainOnly ZH", "trimMemory"), factory.native.calls)
    }

    @Test
    fun preload_createsNativeOnceModelsAreReady() = runTest {
        val models = CompletableDeferred<Unit>()
        val factory = Factory()
        val t = translator(factory) { models.await() }
        t.preload(SourceLang.ZH)
        runCurrent()
        assertTrue(factory.created.isEmpty())

        models.complete(Unit)
        runCurrent()
        assertEquals(listOf("preload ZH"), factory.native.calls)
        assertEquals(LangEngineState.Ready, t.engineStates.value[SourceLang.ZH])
    }

    @Test
    fun close_closesNative_andLaterCallsFail() = runTest {
        val factory = Factory()
        val t = translator(factory)
        t.translate("hi", SourceLang.EN, TranslateMode.FINAL).getOrThrow()
        t.close()
        assertTrue(factory.native.closed)
        assertTrue(t.translate("hi", SourceLang.EN, TranslateMode.FINAL).isFailure)
        assertEquals(1, factory.created.size)
    }

    @Test
    fun close_beforeFirstUse_createsNothing() = runTest {
        val factory = Factory()
        val t = translator(factory)
        t.close()
        assertTrue(t.translate("hi", SourceLang.EN, TranslateMode.FINAL).isFailure)
        t.preload(SourceLang.EN)
        runCurrent()
        assertTrue(factory.created.isEmpty())
    }
}
