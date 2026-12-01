package io.github.thanhngochoang.voicetrans.feature.translate.nmt

import android.content.Context
import dagger.Module
import dagger.Provides
import dagger.hilt.InstallIn
import dagger.hilt.android.qualifiers.ApplicationContext
import dagger.hilt.components.SingletonComponent
import io.github.thanhngochoang.voicetrans.core.model.ModelState
import io.github.thanhngochoang.voicetrans.core.model.ModelStore
import io.github.thanhngochoang.voicetrans.feature.translate.api.Translator
import io.github.thanhngochoang.voicetrans.feature.translate.rust.FfiNativeTranslator
import io.github.thanhngochoang.voicetrans.feature.translate.rust.RustTranslator
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.flow.first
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

    /**
     * The app's translator: the Rust core (`rust/crates/voicetrans-ffi`) through [RustTranslator]. The Kotlin engines
     * in this package stay until the Rust port is measured on the phone.
     */
    @Provides
    @Singleton
    fun provideNmtTranslator(
        @ApplicationContext context: Context,
        models: ModelStore,
        @Named("nmt") dispatcher: CoroutineDispatcher,
    ): Translator = RustTranslator(
        // The models are downloaded files: the translator stays Loading until they are all on the device.
        modelsReady = { models.state.first { it is ModelState.Ready } },
        createNative = { onState ->
            FfiNativeTranslator(
                modelsDir = models.root,
                ortLib = FfiNativeTranslator.ortLibrary(context.applicationInfo.nativeLibraryDir),
                onState = onState,
            )
        },
        scope = CoroutineScope(SupervisorJob() + Dispatchers.Default),
        ioDispatcher = dispatcher,
    )
}
