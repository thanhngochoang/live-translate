package io.github.thanhngochoang.voicetrans.feature.ui.live

import io.github.thanhngochoang.voicetrans.feature.session.CaptureWarning
import io.github.thanhngochoang.voicetrans.feature.session.SessionState
import io.github.thanhngochoang.voicetrans.feature.session.Utterance
import io.github.thanhngochoang.voicetrans.feature.translate.api.EngineState
import io.github.thanhngochoang.voicetrans.feature.ui.background.BackgroundStatus
import io.github.thanhngochoang.voicetrans.core.settings.SourceMode
import io.github.thanhngochoang.voicetrans.feature.translate.api.SourceLang
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

private val DEFAULT_SOURCE_MODE: StateFlow<SourceMode> = MutableStateFlow(SourceMode.DEFAULT)
private val NO_LOADING_MODEL: StateFlow<SourceLang?> = MutableStateFlow(null)

/** Asks for screen-capture consent. The handlers live in the implementation (registered in the activity's onCreate). */
interface ConsentRequester {
    fun request()
}

/** What the Live route needs; implemented by [LiveViewModel] and by fakes in tests. */
interface LiveModel {
    val utterances: StateFlow<List<Utterance>>
    val partial: StateFlow<String?>
    val partialTranslation: StateFlow<String?>
    val sessionState: StateFlow<SessionState>
    val captureWarning: StateFlow<CaptureWarning?>
    val engineState: StateFlow<EngineState>
    val consentExplainerSeen: StateFlow<Boolean>
    val consentDenied: StateFlow<Boolean>
    val background: StateFlow<BackgroundStatus>
    val subtitleSizeSp: StateFlow<Int>

    /** String-resource id of a recent abnormal exit (memory, battery...), shown once, or null. */
    val exitReason: StateFlow<Int?>

    /** Auto / English / Chinese; a fixed language loads only that translation model. */
    val sourceMode: StateFlow<SourceMode> get() = DEFAULT_SOURCE_MODE

    /** Language whose translation model is loading now (sentences of it show "loading model"), or null. */
    val loadingModel: StateFlow<SourceLang?> get() = NO_LOADING_MODEL

    fun setSourceMode(mode: SourceMode) {}

    suspend fun markExplainerSeen()
    fun dismissExitReason()
    fun stopSession()
    fun refreshBackground()
}
