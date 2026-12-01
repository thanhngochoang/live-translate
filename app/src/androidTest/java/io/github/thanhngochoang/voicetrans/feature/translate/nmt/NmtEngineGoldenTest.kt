package io.github.thanhngochoang.voicetrans.feature.translate.nmt

import android.content.res.AssetManager
import android.util.Log
import androidx.test.platform.app.InstrumentationRegistry
import io.github.thanhngochoang.voicetrans.TestModels
import io.github.thanhngochoang.voicetrans.feature.translate.api.CjkFilter
import io.github.thanhngochoang.voicetrans.feature.translate.api.SourceLang
import io.github.thanhngochoang.voicetrans.feature.translate.api.TranslateMode
import io.github.thanhngochoang.voicetrans.feature.translate.rust.FfiNativeTranslator
import io.github.thanhngochoang.voicetrans.feature.translate.rust.RustTranslator
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.junit.AfterClass
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.BeforeClass
import org.junit.Test

/**
 * The app's translation path end to end on the device: [RustTranslator] over the Rust core (`libvoicetrans_ffi.so`,
 * ONNX Runtime from the APK), compared with the Python references. That a long line ends with EOS instead of being
 * cut at the token limit is tested in Rust (`long_line_ends_with_eos`).
 */
class NmtEngineGoldenTest {

    data class SuiteItem(
        val id: String,
        val lang: String,
        val text: String,
        val final: String,
        val draft: String
    )

    companion object {
        private const val TAG = "NmtEngineGoldenTest"
        private const val LINE_CHRF_FLOOR = 40.0
        private const val MEAN_CHRF_FLOOR = 80.0
        private lateinit var scope: CoroutineScope
        private lateinit var translator: RustTranslator
        private lateinit var suiteItems: List<SuiteItem>

        private val testAssets: AssetManager
            get() = InstrumentationRegistry.getInstrumentation().context.assets

        @BeforeClass
        @JvmStatic
        fun setUp() {
            val target = InstrumentationRegistry.getInstrumentation().targetContext
            val modelsDir = TestModels.dir() // downloads whatever is missing
            scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
            translator = RustTranslator(
                modelsReady = {},
                createNative = { onState ->
                    FfiNativeTranslator(modelsDir, FfiNativeTranslator.ortLibrary(target.applicationInfo.nativeLibraryDir), onState)
                },
                scope = scope,
                ioDispatcher = Dispatchers.IO,
            )

            val jsonStr = testAssets.open("nmt/translations.json").bufferedReader().readText()
            val jsonArray = JSONArray(jsonStr)
            val list = mutableListOf<SuiteItem>()
            for (i in 0 until jsonArray.length()) {
                val obj = jsonArray.getJSONObject(i)
                list.add(
                    SuiteItem(
                        id = obj.getString("id"),
                        lang = obj.getString("lang"),
                        text = obj.getString("text"),
                        final = obj.getString("final"),
                        draft = obj.getString("draft")
                    )
                )
            }
            suiteItems = list
        }

        @AfterClass
        @JvmStatic
        fun tearDown() {
            if (::translator.isInitialized) translator.close()
            if (::scope.isInitialized) scope.cancel()
        }
    }

    private fun translate(text: String, lang: String, mode: TranslateMode): String = runBlocking {
        translator.translate(text, SourceLang.valueOf(lang), mode).getOrThrow().trim()
    }

    /**
     * The references come from Python ONNX Runtime (scripts/export-nmt.py). int8 kernels round differently on each
     * runtime build and CPU, so a line may come out with other words of the same meaning: compare by chrF, which a
     * broken pipeline (wrong ids, wrong cache, wrong language token) fails by a wide margin (< 20).
     */
    @Test
    fun finals_closeToReference() {
        val testLines = suiteItems.filter { it.id.matches(Regex("^(en|zh)\\d+$")) }
        assertEquals("Expected 20 suite lines", 20, testLines.size)

        var exact = 0
        val scores = testLines.map { item ->
            val actual = translate(item.text, item.lang, TranslateMode.FINAL)
            if (actual == item.final) exact++ else Log.w(TAG, "GOLDEN-DIFF ${item.id} expected: '${item.final}' actual: '$actual'")
            val score = Chrf.score(actual, item.final)
            assertTrue("${item.id}: chrF $score < $LINE_CHRF_FLOOR for '$actual' (reference '${item.final}')", score >= LINE_CHRF_FLOOR)
            score
        }
        Log.i(TAG, "Finals: $exact / ${testLines.size} identical to the reference, mean chrF ${"%.1f".format(scores.average())}")
        assertTrue("Mean chrF ${scores.average()} < $MEAN_CHRF_FLOOR", scores.average() >= MEAN_CHRF_FLOOR)
    }

    @Test
    fun drafts_nonEmpty_noCjk() {
        val testLines = suiteItems.filter { it.id.matches(Regex("^(en|zh)\\d+$")) }
        assertEquals("Expected 20 suite lines", 20, testLines.size)

        for (item in testLines) {
            val actual = translate(item.text, item.lang, TranslateMode.DRAFT)
            assertTrue("Draft for ${item.id} must be non-empty", actual.isNotBlank())
            assertFalse("Draft for ${item.id} must not contain CJK: '$actual'", CjkFilter.hasCjk(actual))
        }
    }

    @Test
    fun codeSwitchedLines_translated() {
        val zhItem = suiteItems.first { it.id == "rf05_mixed_zh" } // "我们明天开meeting"
        val enItem = suiteItems.first { it.id == "rf05_mixed_en" } // "let's go to the 公司 now"

        val zhActual = translate(zhItem.text, "ZH", TranslateMode.FINAL)
        assertTrue("ZH mixed line output must be non-empty", zhActual.isNotBlank())
        assertFalse("ZH mixed line must have no CJK: '$zhActual'", CjkFilter.hasCjk(zhActual))
        assertTrue("ZH mixed line too far from '${zhItem.final}': '$zhActual'", Chrf.score(zhActual, zhItem.final) >= LINE_CHRF_FLOOR)

        val enActual = translate(enItem.text, "EN", TranslateMode.FINAL)
        assertTrue("EN mixed line output must be non-empty", enActual.isNotBlank())
        assertFalse("EN mixed line must have no CJK: '$enActual'", CjkFilter.hasCjk(enActual))
        assertTrue("EN mixed line too far from '${enItem.final}': '$enActual'", Chrf.score(enActual, enItem.final) >= LINE_CHRF_FLOOR)
    }

    @Test
    fun latency_logged() {
        val sample = suiteItems.filter { it.id.matches(Regex("^(en|zh)\\d+$")) }.take(6)
        val finalLatencies = mutableListOf<Long>()
        val draftLatencies = mutableListOf<Long>()

        for (item in sample) {
            val t0 = System.currentTimeMillis()
            translate(item.text, item.lang, TranslateMode.FINAL)
            finalLatencies.add(System.currentTimeMillis() - t0)

            val t1 = System.currentTimeMillis()
            translate(item.text, item.lang, TranslateMode.DRAFT)
            draftLatencies.add(System.currentTimeMillis() - t1)
        }

        finalLatencies.sort()
        draftLatencies.sort()

        val fP50 = finalLatencies[finalLatencies.size / 2]
        val fP95 = finalLatencies[(finalLatencies.size * 0.95).toInt().coerceAtMost(finalLatencies.size - 1)]
        val dP50 = draftLatencies[draftLatencies.size / 2]
        val dP95 = draftLatencies[(draftLatencies.size * 0.95).toInt().coerceAtMost(draftLatencies.size - 1)]

        Log.i(TAG, "VT-NMT mode=final p50=$fP50 p95=$fP95")
        Log.i(TAG, "VT-NMT mode=draft p50=$dP50 p95=$dP95")
    }
}
