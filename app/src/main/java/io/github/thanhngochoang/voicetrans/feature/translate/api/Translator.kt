package io.github.thanhngochoang.voicetrans.feature.translate.api

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import java.io.Closeable

/** App-level state: [Ready] once the model files are on the device. Engines themselves load lazily, per language. */
sealed interface EngineState {
    data object Loading : EngineState
    data object Ready : EngineState
    data class Failed(val message: String) : EngineState
}

/** State of the engine for one source language. */
sealed interface LangEngineState {
    data object Unloaded : LangEngineState
    data object Loading : LangEngineState
    data object Ready : LangEngineState
    data class Failed(val message: String) : LangEngineState
}

interface Translator : Closeable {
    val state: StateFlow<EngineState>

    /** Per-language engine state; languages never touched are [LangEngineState.Unloaded]. */
    val engineStates: StateFlow<Map<SourceLang, LangEngineState>> get() = ALL_UNLOADED

    /** Loads the translation engine for [from] if needed (first use), then translates. */
    suspend fun translate(
        text: String,
        from: SourceLang,
        mode: TranslateMode = TranslateMode.FINAL,
    ): Result<String>

    /** Starts loading the engine for [lang] in the background without translating. No-op when loaded or loading. */
    fun preload(lang: SourceLang) {}

    /** Releases every engine except the one for [lang] (the user fixed the source language). */
    fun retainOnly(lang: SourceLang) {}

    /** Memory pressure: releases every engine that is not busy right now. */
    fun trimMemory() {}
}

private val ALL_UNLOADED: StateFlow<Map<SourceLang, LangEngineState>> =
    MutableStateFlow(SourceLang.entries.associateWith { LangEngineState.Unloaded })
