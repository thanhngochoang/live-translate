package io.github.thanhngochoang.voicetrans.feature.translate.nmt

import ai.onnxruntime.OrtEnvironment
import ai.onnxruntime.OrtSession
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent
import io.github.thanhngochoang.voicetrans.core.model.ModelState
import io.github.thanhngochoang.voicetrans.core.model.ModelStore
import io.github.thanhngochoang.voicetrans.feature.translate.api.SourceLang
import io.github.thanhngochoang.voicetrans.feature.translate.api.TranslateMode
import io.github.thanhngochoang.voicetrans.feature.translate.api.Translator
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.flow.first
import java.io.Closeable
import java.io.File
import java.util.concurrent.Executors
import javax.inject.Named
import javax.inject.Singleton

@Module
@InstallIn(SingletonComponent::class)
object NmtModule {

    @Provides
    @Singleton
    @Named("nmt")
    fun provideNmtDispatcher(): CoroutineDispatcher =
        Executors.newSingleThreadExecutor { r ->
            Thread(r, "nmt").apply { isDaemon = true }
        }.asCoroutineDispatcher()

    @Provides
    @Singleton
    fun provideNmtTranslator(
        models: ModelStore,
        @Named("nmt") dispatcher: CoroutineDispatcher,
    ): Translator {
        val env by lazy {
            runCatching { System.loadLibrary("onnxruntime") }
            OrtEnvironment.getEnvironment()
        }
        val opts by lazy { OrtSession.SessionOptions().apply { setIntraOpNumThreads(2) } }

        class RealEngine(
            private val tokenizer: SubwordTokenizer,
            private val engine: Seq2SeqEngine,
            private val eosId: Int,
        ) : NmtTranslator.TextEngine, Closeable {
            override fun translate(text: String, mode: TranslateMode): String {
                val inputIds = tokenizer.encode(text)
                val (beams, maxNewTokens) = when (mode) {
                    TranslateMode.FINAL -> 4 to 128
                    TranslateMode.DRAFT -> 1 to 64
                }
                val outputIds = engine.generate(inputIds, beams, maxNewTokens)
                val trimmed = if (outputIds.isNotEmpty() && outputIds.last() == eosId) {
                    outputIds.copyOfRange(0, outputIds.size - 1)
                } else {
                    outputIds
                }
                return tokenizer.decode(trimmed)
            }

            override fun close() {
                engine.close()
            }
        }

        /** Chinese: OPUS-MT zh-vi. */
        fun loadOpus(dir: File): NmtTranslator.TextEngine {
            val meta = NmtMeta.parse(File(dir, "meta.json").readText())
            val enc = env.createSession(File(dir, "encoder_model.onnx").path, opts)
            val dec = try {
                env.createSession(File(dir, "decoder_model_merged.onnx").path, opts)
            } catch (t: Throwable) {
                enc.close()
                throw t
            }
            val tok = File(dir, "source.spm").inputStream().use { src ->
                File(dir, "target.spm").inputStream().use { tgt ->
                    File(dir, "vocab.json").inputStream().use { vocab -> MarianTokenizer(src, tgt, vocab, meta) }
                }
            }
            return RealEngine(tok, Seq2SeqEngine(enc, dec, meta, env), meta.eos)
        }

        /** English: NLLB-600M, English + Vietnamese vocabulary, int8. */
        fun loadNllb(dir: File): NmtTranslator.TextEngine {
            val meta = NmtMeta.parse(File(dir, "meta.json").readText())
            val enc = env.createSession(File(dir, "encoder_model.onnx").path, opts)
            val dec = try {
                env.createSession(File(dir, "decoder_model_merged.onnx").path, opts)
            } catch (t: Throwable) {
                enc.close()
                throw t
            }
            // kept_ids.txt: the model keeps only the English + Vietnamese vocabulary (absent for an untrimmed model).
            val keptIds = File(dir, "kept_ids.txt").takeIf { it.exists() }?.inputStream()?.use { NllbTokenizer.readKeptIds(it) }
            val tok = File(dir, "sentencepiece.bpe.model").inputStream().use { NllbTokenizer(it, meta, keptIds) }
            return RealEngine(tok, Seq2SeqEngine(enc, dec, meta, env), meta.eos)
        }

        return NmtTranslator(
            // The models are downloaded files: the translator stays Loading until they are all on the device.
            modelsReady = { models.state.first { it is ModelState.Ready } },
            loadEngine = { lang ->
                when (lang) {
                    SourceLang.EN -> loadNllb(File(models.root, "nmt/nllb-600m"))
                    SourceLang.ZH -> loadOpus(File(models.root, "nmt/opus-zh-vi"))
                }
            },
            scope = CoroutineScope(SupervisorJob() + Dispatchers.Default),
            dispatcher = dispatcher,
            // Loading one language must not wait behind a translation in the other.
            loadDispatcher = Dispatchers.IO,
        )
    }
}
