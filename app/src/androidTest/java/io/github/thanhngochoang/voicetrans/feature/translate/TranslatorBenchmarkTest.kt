package io.github.thanhngochoang.voicetrans.feature.translate

import android.util.Log
import androidx.test.platform.app.InstrumentationRegistry
import io.github.thanhngochoang.voicetrans.TestModels
import io.github.thanhngochoang.voicetrans.core.model.ModelModule
import io.github.thanhngochoang.voicetrans.feature.translate.api.SourceLang
import io.github.thanhngochoang.voicetrans.feature.translate.api.TranslateMode
import io.github.thanhngochoang.voicetrans.feature.translate.nmt.NmtModule
import java.io.File
import java.util.concurrent.Executors
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.junit.Assert.assertTrue
import org.junit.Test

/** Baseline latency and memory of the translator; logs `VT-BENCH` lines for comparing the Rust port. */
class TranslatorBenchmarkTest {

    @Test
    fun benchmark() {
        val instr = InstrumentationRegistry.getInstrumentation()
        TestModels.dir() // downloads whatever is missing
        // A fresh store starts without a state: refresh it so the translator sees ModelState.Ready.
        val store = ModelModule.modelStore(instr.targetContext)
        runBlocking { store.refresh() }
        val translator = NmtModule.provideNmtTranslator(
            instr.targetContext,
            store,
            Executors.newSingleThreadExecutor().asCoroutineDispatcher(),
        )
        val array = JSONArray(instr.context.assets.open("nmt/translations.json").bufferedReader().use { it.readText() })
        val lines = (0 until array.length()).map { array.getJSONObject(it) }

        runBlocking {
            for (lang in listOf(SourceLang.EN, SourceLang.ZH)) {
                val texts = lines.filter { Regex("(en|zh)\\d\\d").matches(it.getString("id")) && it.getString("lang") == lang.name }.map { it.getString("text") }
                assertTrue("no suite lines for $lang", texts.size == 10)
                translator.retainOnly(lang)
                for (t in texts) {
                    val r = translator.translate(t, lang, TranslateMode.FINAL)
                    assertTrue("warm-up failed: $r", r.isSuccess)
                }
                Log.i(TAG, "VT-BENCH rss lang=${lang.name} kb=${vmRssKb()}")
                for (mode in listOf(TranslateMode.FINAL, TranslateMode.DRAFT)) {
                    val times = texts.map { t ->
                        val start = System.nanoTime()
                        val r = translator.translate(t, lang, mode)
                        val ms = (System.nanoTime() - start) / 1_000_000
                        assertTrue("$lang $mode failed: $r", r.isSuccess)
                        ms
                    }.sorted()
                    Log.i(
                        TAG,
                        "VT-BENCH lang=${lang.name} mode=${mode.name.lowercase()} p50=${percentile(times, 50)} p95=${percentile(times, 95)}",
                    )
                }
            }
        }
        translator.close()
    }

    private fun percentile(sorted: List<Long>, p: Int): Long =
        sorted[((sorted.size * p + 99) / 100 - 1).coerceIn(0, sorted.size - 1)]

    private fun vmRssKb(): Long =
        File("/proc/self/status").readLines().first { it.startsWith("VmRSS:") }
            .substringAfter(':').trim().substringBefore(' ').toLong()

    private companion object {
        const val TAG = "TranslatorBenchmark"
    }
}
