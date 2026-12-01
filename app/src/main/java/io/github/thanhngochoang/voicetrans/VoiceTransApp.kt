package io.github.thanhngochoang.voicetrans

import android.app.Application
import android.content.ComponentCallbacks2
import dagger.hilt.android.HiltAndroidApp
import io.github.thanhngochoang.voicetrans.core.model.ModelStore
import io.github.thanhngochoang.voicetrans.feature.overlay.OverlayController
import io.github.thanhngochoang.voicetrans.feature.translate.api.Translator
import javax.inject.Inject

@HiltAndroidApp
class VoiceTransApp : Application() {
    @Inject lateinit var overlayController: OverlayController
    @Inject lateinit var translator: Translator
    @Inject lateinit var modelStore: ModelStore

    override fun onCreate() {
        super.onCreate()
        overlayController.bindProcessLifecycle() // foreground/background drives the floating subtitle
        modelStore.startRefresh() // finds out whether the models still have to be downloaded
        // Translation engines load lazily, per language, when a session first needs them (see RustTranslator).
    }

    /**
     * Releases idle translation engines under memory pressure, or when the process drops to the background list
     * (no session running). Not on UI_HIDDEN: that fires whenever the user switches to the video being translated.
     */
    @Suppress("DEPRECATION") // RUNNING_LOW / RUNNING_CRITICAL are only delivered before API 34
    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        val pressure = level == ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW ||
            level == ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL ||
            level >= ComponentCallbacks2.TRIM_MEMORY_BACKGROUND
        if (pressure) translator.trimMemory()
    }
}
