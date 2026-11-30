# Lazy, per-language NMT loading (Android) — design

Date: 2026-11-30. Status: draft for approval.

## Why

The Android app loads both translation models at startup, right after the model download: NLLB-600M (English, ~1.15 GB)
and OPUS-MT zh-vi (Chinese, ~0.58 GB). Measured on the API 37 arm64 emulator (4 GB RAM): the process reaches
**~1.75 GB RSS on the "Allow background running" screen**, before a session starts, the ASR loads or capture begins,
and the low-memory killer kills 40+ other processes (including Play Services) to make room. On a real phone, next to a
video app and in the background, One UI kills it. This is why "the Android app doesn't run".

## Goal

Hold in memory only the translation model for the language actually being heard (user decision, 2026-11-30:
"split the English and Chinese models so they load lazily", option C).

- Non-goals: splitting the **download** per language (the user still downloads all model groups; can come later);
  quantizing OPUS/NLLB further (separate work); the Rust shared core (separate project, after this).
- Anti-goals: an app that starts but stalls on every sentence; losing the Auto (EN/ZH detection) behaviour.

## Approaches considered

| | Approach | Peak RAM | Trade-off |
|---|---|---|---|
| A | One engine at a time, swap on language change | ~1.15 GB | 10–40 s stall on every language switch |
| B | Load on demand, keep, unload after 2 min idle or on memory pressure | 1 engine usually, ~1.75 GB for mixed videos | mixed videos stay heavy |
| **C (chosen)** | B plus a source-language choice **Auto / English / Chinese**; a fixed choice only ever loads that engine | EN ~1.15 GB, ZH ~0.58 GB | one more setting |

## Design

1. **Setting.** `SettingsRepository.sourceMode: Flow<SourceMode>` with `SourceMode { AUTO, EN, ZH }`, default `AUTO`,
   DataStore key `source_mode`.
2. **Where it is chosen.** The existing "Ngôn ngữ nguồn / Source language" row in Settings becomes a 3-way segmented
   selector (Tự động / Tiếng Anh / Tiếng Trung), and the same compact selector sits on the Live screen above the
   Start button, so it can be set per video. Strings in `values` (vi) and `values-en`. Changing it during a session
   applies to the next sentence.
3. **Language per sentence.** `AUTO`: the CJK-ratio detector as today. `EN`/`ZH`: the fixed language for every
   sentence (badge shows it); the detector is not consulted.
4. **Lazy engines.** `NmtTranslator` holds one lazily created engine per `SourceLang` instead of a map built up front.
   - An engine is created on first `translate(…, lang)`, on the NMT dispatcher, under a per-language lock; concurrent
     callers wait for the same load.
   - `preload(lang)` starts a load without translating. The session calls it at session start for a fixed `EN`/`ZH`,
     and in `AUTO` on the first partial (draft) detected in a language, so the load overlaps with the speaker finishing
     the sentence.
   - Unload: an engine not used for **2 minutes** is closed; switching the setting to a fixed language closes the other
     engine immediately; `onTrimMemory(TRIM_MEMORY_RUNNING_LOW` or higher / `BACKGROUND`) closes every engine that is
     not translating right now. Unload never happens mid-translation.
5. **State.** The app-level `EngineState` no longer blocks on model loading: it is `Ready` as soon as
   `ModelState.Ready` (files downloaded and verified), so the Live screen opens immediately; the global
   "Loading translation models…" screen goes away for this case. A per-language
   `engineStates: StateFlow<Map<SourceLang, LangEngineState>>` (`Unloaded | Loading | Ready | Failed(msg)`) drives
   the UI: while a sentence waits for its engine, its card / the overlay shows the source text with
   "Đang nạp model tiếng Anh…" / "…tiếng Trung…" in place of the translation. A failed load marks that sentence
   failed (as today) and the next sentence retries the load.
6. **Startup.** `VoiceTransApp` no longer calls `warmUp`; nothing NMT-related is loaded until a session needs it.

## Tests

- JVM: `NmtTranslator` with fake engines: creates only the requested language; one load for concurrent callers;
  idle unload after the timeout (virtual time); trim closes idle engines but not a busy one; a failed load is retried.
- JVM: `SettingsRepository` source mode round trip; `TranslationSession` uses the fixed language and calls `preload`.
- Emulator check (Lane A / device lock rules): RSS after startup with models present stays near the ASR-only
  baseline; first EN sentence loads NLLB only; ZH-only session never maps the NLLB files.

## Left to the builder

Exact placement and styling of the Live-screen selector within `docs/design/ui-spec.md` rules; log wording; whether
`preload` also fires from the Final path when no partial preceded it.
