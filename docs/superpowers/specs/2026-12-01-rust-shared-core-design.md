# Rust shared core for Android, macOS, Windows and Linux — design

Date: 2026-12-01. Status: Step 1 implemented on agent/rust-core (2026-12-01), not merged.

**Step 1 status (2026-12-01): done** on branch `agent/rust-core` (Tasks 0-9 of the step-1 plan; not yet merged into
`main`). Android translates through `RustTranslator` -> UniFFI -> `voicetrans-core`; the Kotlin NMT and
`onnxruntime-android` are deleted; the desktop app translates offline through the same core. Measured against the
Kotlin baseline (Task 8 of `docs/superpowers/plans/2026-12-01-rust-core-step1-translation.md`):

| Bar | Kotlin baseline (Task 0) | Rust | Limit |
|---|---|---|---|
| FLORES chrF++ NLLB (host, ORT 1.32) | 57.25 (Python) | 57.25 | >= 56.75 |
| FLORES chrF++ OPUS (host, ORT 1.32) | 30.09 (Python) | 30.08 | >= 29.59 |
| EN final / draft p50 (ms) | 4221 / 995 | 173-1110 / 111-892 | <= 1.10 x baseline |
| ZH final / draft p50 (ms) | 2775 / 278 | 40-260 / 18-116 | <= 1.10 x baseline |
| RSS EN / ZH loaded (kB) | 826820 / 405760 | 803900 / 426004 | <= baseline + 51 200 |
| release APK (bytes) | 61015940 | 62214628 (+1 198 688, final) | <= baseline + 5 242 880 |

The chrF bar was checked on the host against Python ORT 1.32 (same runtime as the reference) rather than against the Kotlin path on device; the on-device check is NmtEngineGoldenTest (mean chrF 91.2, same as Kotlin).

Latency on the emulator varies between runs (EN final p50 173 ms in one run, 920 ms in a later one; both far below
the Kotlin baseline; the final wrap-up runs gave EN 1110 and 682 ms, ZH 260 and 145 ms). The `text` helpers (`CjkFilter`, `SentenceSplitter`, `DisplayText`, `DraftPolicy`) were not
ported in step 1: on Android only the session and the UI use them, so they move with the session in step 3. Step 1
needed only the existing CJK-ratio language detector.

## Why

The user wants one core, written once in Rust, that every platform calls, so behaviour is fixed in one place instead of
drifting per platform (request 2026-11-30: "viết lại phần core bằng Rust để dùng lại trên tất cả các OS"; started
2026-12-01). Today there are three separate cores:

| Platform | Language | What its core does |
|---|---|---|
| Android (`app/`) | Kotlin, ~3,000 lines of logic | VAD + streaming Zipformer ASR (sherpa-onnx Kotlin API), audio tagging (music/singing gate), EN/ZH detection, CJK filter, **offline NMT** (NLLB-600M trimmed int8 for EN, OPUS-MT zh-vi int8 for ZH: SentencePiece tokenizers, seq2seq with KV cache, beam search, lazy per-language loading), the session (Final queue, class gate, drafts, sentence rules, sequential translation), model download and SHA-256 check. |
| Desktop (`desktop/`, Windows/Linux/macOS release) | Rust | `voicetrans-core` crate is thin (types, CJK detector, translation queue). `voicetrans-desktop/src/pipeline.rs` runs Silero VAD (`ort`) and the sherpa C API (`libloading`), then translates **online through `translate.googleapis.com`**. `model_manager.rs` downloads the `files` group of `models.json` plus the sherpa/ORT shared libraries. |
| macOS (`macos/`, Swift) | Swift | A separate app (llama.cpp translator). Not built into any release. |

So the platforms already differ in behaviour (desktop needs the network and has none of Android's session rules), and
every fix to the pipeline has to be made twice or is made once.

## Decisions taken with the user

- **Scope: the whole pipeline (option 2, 2026-12-01).** The core takes audio frames in and emits session events out:
  VAD, ASR, audio tagging, language detection, CJK filter, NMT, the session rules and translation queue, and the model
  catalog. Each platform keeps only audio capture, UI/overlay, OS services (Android foreground service, tray, …) and
  settings storage.
- **Binding: UniFFI (option A, 2026-12-01).** The core is a Rust crate with a small object API; UniFFI generates the
  Kotlin bindings for Android (and Swift if ever needed). The desktop app uses the crate directly.
- **Migration: step by step behind the existing Kotlin interfaces** (proposed with option A and accepted). Android keeps
  working after every step; Kotlin code is deleted only when the Rust replacement is equal or better on quality,
  latency and memory.
- **Translation is offline only, into Vietnamese, one model per source language, loaded lazily, on every platform
  (2026-12-01).** The desktop "Dịch sang" picker (vi/en/zh-CN/ja/ko through `translate.googleapis.com`) is removed with
  the network translation code and `target_lang` in `config.rs`. **The default source mode is Chinese (ZH → VI)**;
  Auto and English stay selectable. Reading of the user's answer: the ZH default applies to Android too (its default is
  Auto today); confirm when approving.
- **Each step ships as its own PR into `main`** (2026-12-01): merging publishes a release for all four platforms, so
  every step must be releasable on Android and desktop. Opening each PR is still confirmed with the user (AGENTS.md).
- **The macOS app is a deliverable of every step:** build the release `.app` like CI and run it on this Mac,
  translating Chinese to Vietnamese offline.
- **The Swift macOS app (`macos/`) is out of scope**: left as it is; deleting it is a separate decision.

## Goals

1. One Rust implementation of the pipeline, used by the Android app and the desktop app.
2. Android behaviour and quality unchanged for the user (same models, same translations within the chrF tolerance
   below, same session rules).
3. The desktop app (Windows, Linux, macOS) gains Android's offline translation and session rules, and runs on this Mac.

## Non-goals

- Rewriting UI, overlay, capture, services or settings storage in Rust.
- New models, new languages, or retuning the session rules (port them as they are, bugs included, and fix them later
  in one place).
- iOS.
- Changing the model release or `models.json` format (the core reads the existing v2 catalog).

## Anti-goals (a failure even if it "works")

- Android gets slower, uses noticeably more memory, or the APK grows much: see the acceptance bars.
- A step that leaves Android broken or half on Rust in a released build.
- Two live implementations of the same piece for long: each step ends by deleting the Kotlin it replaced.
- Crashes across the FFI boundary: a Rust panic must become an error on the Kotlin side, never abort the process.

## Constraints and facts

- The APK already ships `libonnxruntime.so` (ORT 1.28.2, from the sherpa-onnx 2.0.1 AAR) and
  `libsherpa-onnx-c-api.so` (178 `SherpaOnnx*` exports). The core loads both **dynamically**, as the desktop app
  already does (`ort` with `load-dynamic`, sherpa C API through `libloading`), so it adds no second copy of either.
- arm64-v8a only. Android 15+ needs 16 KB-aligned `.so` LOAD segments: build with NDK r28 (16 KB default) and add an
  alignment check for `libvoicetrans_ffi.so` to CI (none exists yet).
- The APK also bundles `onnxruntime-android` 1.28.0 (`libonnxruntime4j_jni.so`, plus a checked-in copy in
  `app/src/main/jniLibs`) with `pickFirsts` choosing between two `libonnxruntime.so`. Both go when the Kotlin NMT code
  is deleted (step 1), leaving sherpa's ORT as the only one.
- UniFFI's generated Kotlin uses JNA (`net.java.dev.jna:jna` AAR) on Android.
- Bytecode target 17, JDK 21, Gradle 9.6/AGP 9.5 (AGENTS.md). The Rust toolchain must become part of the Android build
  (local and CI). This Mac has Rust 1.100 from Homebrew, which has no `rustup` and only the
  macOS standard library, so it cannot build for `aarch64-linux-android`; it needs `rustup` (+ the
  `aarch64-linux-android` target and `cargo-ndk`) and NDK 28.2.13676358 (`~/Library/Android/sdk/ndk` is missing).
  Setup: `brew uninstall rust && brew install rustup`, `rustup default stable`, `rustup target add
  aarch64-linux-android`, `cargo install cargo-ndk`, `sdkmanager "ndk;28.2.13676358"`.
- int8 results depend on the ONNX Runtime build and CPU: compare translations by chrF, not exact text (as
  `NmtEngineGoldenTest` now does).
- Multi-agent rules in AGENTS.md apply: own worktree `.worktrees/rust-core` on `agent/rust-core`, local commits only,
  hot shared files in `chore(shared)` commits, emulator lock, no push or merge to `main` unless the user asks.

## Approaches considered

| | How | Trade-off |
|---|---|---|
| **A. UniFFI (chosen)** | `#[uniffi::export]` objects and callback interfaces; `uniffi-bindgen` generates Kotlin at build time. | Type-safe, callbacks and errors handled, API changes only on the Rust side; adds Rust + NDK + codegen to the Android build. |
| B. Hand-written JNI (`jni` crate) | `extern "system" fn Java_…` per method, manual marshalling. | No codegen, but every method and event type is converted by hand on both sides; error-prone. |
| C. C ABI + cbindgen | `extern "C"` API, a JNI shim on Android. | Callable from anything, but the most manual, and Android still needs the JNI layer. |

## Architecture

### Repository layout (builder's call within this shape)

Move the Cargo workspace from `desktop/` to a repo-level `rust/` workspace so the core is not "inside the desktop app":

```
rust/
  Cargo.toml                # workspace
  crates/
    voicetrans-core/        # all pipeline logic, no FFI types; unit tests here
    voicetrans-ffi/         # UniFFI surface over voicetrans-core; cdylib for Android (libvoicetrans_ffi.so)
    voicetrans-desktop/     # the existing desktop app, now on voicetrans-core
```

CI (`Swatinem/rust-cache` `workspaces:`, working directories) and `AGENTS.md` follow the move.

### Core modules (`voicetrans-core`)

Ported from Kotlin with the same behaviour; names follow Rust conventions.

- `engine::ort` — loads ORT from a given library path once per process (`ort::init_from`).
- `nmt` — `SentencePieceModel`, `NllbTokenizer` (incl. `kept_ids.txt` and the stale-file guard), `MarianTokenizer`,
  `NmtMeta`, `Seq2SeqEngine` (KV cache, merged decoder), `BeamSearch`, and `NmtTranslator` (lazy per-language engines,
  per-language lock + global translate lock, idle unload 120 s, `preload`, `retain_only`, `trim_memory`, engine
  states). Thread count and beam sizes as in `NmtModule.kt`.
- `text` — `CjkRatioLanguageDetector` (≥ 30% CJK), `CjkFilter`, `SentenceSplitter`, `DisplayText`, `DraftPolicy`.
- `asr` — sherpa C API binding (from `pipeline.rs`), streaming Zipformer recognizer (config from `AsrConfig.kt`,
  `numThreads = 2`), Silero VAD, audio tagging (`SherpaAudioClassifier`, `AudioClass`, `ClassTimeline`, class rules).
- `session` — the `TranslationSession` pipeline: frame fan-out to ASR and classifier, Final queue, class gate
  (`CLASSIFY_WAIT_MS` etc.), music/singing note rows, partial drafts, sequential translation, capture-blocked
  detection, idle polling; emits events. Settings (source mode, …) and playback state come in as inputs.
- `models` — parse `models.json` v2, decide what is missing, verify SHA-256, report progress. **The HTTP transfer is a
  platform callback** (`Downloader` trait): Android keeps its Kotlin downloader (resume, OkHttp/URLConnection, system
  trust store), the desktop app keeps `ureq`. This avoids shipping a TLS stack in the Android `.so`.

The core owns its threads (std threads/channels; no tokio in the FFI surface). Every exported call catches panics and
returns an error.

### FFI surface (`voicetrans-ffi`, UniFFI)

Small and coarse-grained; exact signatures are the builder's call. Shape:

```rust
#[uniffi::export] fn init_runtime(ort_lib: String, sherpa_lib: String) -> Result<(), CoreError>;

#[derive(uniffi::Object)] struct Translator;      // step 1
  fn new(models_dir: String, listener: Box<dyn EngineStateListener>) -> Result<Arc<Self>, CoreError>;
  fn translate(&self, text: String, from: SourceLang, mode: TranslateMode) -> Result<String, CoreError>; // blocking
  fn preload(&self, lang: SourceLang); fn retain_only(&self, lang: SourceLang); fn trim_memory(&self); fn close(&self);

#[derive(uniffi::Object)] struct Session;         // step 3 (steps 2 add Asr/Vad/Classifier objects used by it)
  fn new(models_dir: String, translator: Arc<Translator>, listener: Box<dyn SessionListener>) -> Result<Arc<Self>, CoreError>;
  fn start(&self, settings: SessionSettings); fn push_audio(&self, frames: Vec<f32>); fn set_playback(&self, playing: bool);
  fn update_settings(&self, settings: SessionSettings); fn stop(&self, reason: StopReason);

#[uniffi::export(callback_interface)] trait SessionListener: Send + Sync {
  fn on_utterances(&self, list: Vec<Utterance>); fn on_partial(&self, text: Option<String>, translation: Option<String>);
  fn on_state(&self, state: SessionState); fn on_audio_class(&self, c: AudioClass); fn on_capture_warning(&self, w: Option<CaptureWarning>);
  fn on_loading_model(&self, lang: Option<SourceLang>); fn on_translated(&self, u: Utterance, latency_ms: u64);
}
```

On Android, thin Kotlin adapters keep today's interfaces (`Translator`, then `AsrEngine`/`AudioClassifier`, then
`TranslationSession`'s `StateFlow`s) so the UI, overlay, service and Hilt graph do not change. Listener callbacks run
on Rust threads; adapters only update `MutableStateFlow`s.

### Build

- **JVM-only builds must not need Rust (builder decision, 2026-12-01):** the generated Kotlin bindings are committed
  (`app/src/main/java/.../core/ffi/`, regenerated by `scripts/gen-uniffi.sh`; CI fails if they are stale), and the
  cargo-ndk task is wired only into the native-library merge of `assemble*`/`install*`. So `testDebugUnitTest` (run
  by the coordinator and by Lane B) keeps working without Rust or the NDK.
- Android: a Gradle task runs `cargo ndk -t arm64-v8a -o app/src/main/jniLibs build --release -p voicetrans-ffi`
  (or the `rust-android-gradle`-style equivalent) and `uniffi-bindgen generate --language kotlin` into
  `app/build/generated/uniffi`, before `compile*Kotlin`. Local builds and CI need Rust stable, `cargo-ndk`, the
  `aarch64-linux-android` target and NDK 28.2.13676358. JVM unit tests on the host do not load the `.so` (adapters are
  tested with fakes); the Rust logic is tested by `cargo test`.
- Desktop: unchanged commands, from `rust/`.
- CI Android job: add the Rust toolchain + target + `cargo-ndk`, and run `cargo test -p voicetrans-core` (not the
  whole workspace: the desktop crate needs GTK packages that job does not install; the desktop jobs test it).

## Steps (each is mergeable on its own and leaves Android fully working)

1. **Workspace + translation.** Move the workspace to `rust/`; port `nmt` and `text`; `voicetrans-ffi` with
   `Translator`; Kotlin `RustTranslator` implements `Translator` and replaces `NmtTranslator` in `NmtModule`. Desktop
   replaces the Google call with the core translator (per-language lazy engines, as on Android), downloads the `nmt`
   group too, drops the target picker and gets the source-mode control (default ZH); Android's default source mode
   becomes ZH. Delete the Kotlin NMT code
   (`feature/translate/nmt/*` except what the adapter needs) once the bars pass.
2. **VAD, ASR, audio tagging.** Port `asr` (reuse `pipeline.rs`'s sherpa binding); Kotlin adapters implement
   `AsrEngine` and `AudioClassifier`; delete `SherpaAsrEngine`/`SherpaAudioClassifier`. Remove the unused
   `SenseVoiceAsrEngine` and its stale test (they read a model that is no longer shipped).
3. **Session.** Port `TranslationSession` and its helpers to `session`; the Kotlin `TranslationSession` becomes an
   adapter over `Session` with the same public `StateFlow`s; the desktop `pipeline.rs` is replaced by `Session`.
4. **Model catalog.** Port catalog parsing, missing-file planning and verification to `models`; Kotlin `ModelStore` and
   desktop `model_manager.rs` keep only the transfer callback and UI state.

## Desktop behaviour after step 3 (builder decision, 2026-12-01)

The desktop gets Android's session rules, including the music/singing gate (sung text is no longer shown) and
Android's VAD/endpointing. Settings the rules read get controls in the desktop main window (AGENTS.md: controls live
there): source mode (Auto/EN/ZH) and draft translation. Auto-stop on idle is off on desktop (it exists on Android to
save battery); the core takes it as a setting.

## Testing and acceptance

- **Rust unit tests** port the Kotlin ones with the same fixtures: tokenizer goldens
  (`app/src/test/resources/nmt/*.json`, models from `build/models` via `scripts/fetch-models.sh`), `BeamSearchTest`,
  `NmtTranslatorTest` (lazy loading, idle unload, retain/trim), `TranslationSessionTest` (fake ASR/classifier/translator,
  virtual time → an injectable clock), CJK filter, sentence splitter, draft policy, catalog.
- **Parity during a step:** while both implementations exist, an instrumented test runs the Kotlin and Rust paths on
  the suite and logs both; the step's bar is checked before the Kotlin code is deleted.
- **Device tests:** `NmtEngineGoldenTest` (chrF: each line ≥ 40, mean ≥ 80), `SherpaSmokeTest`, `ModelCatalogDeviceTest`
  and the UI tests run against the Rust-backed build. The 5 `OverlayControllerTest` drag failures are pre-existing on
  `main` and not part of this work.
- **The bars below define "equal or better"** (builder decision). If a step misses a bar after reasonable effort, stop
  and report to the user with the numbers; do not ship that step and do not keep both implementations as a fallback.
- **Bars for each step, measured on the API 37 emulator against the current `main` build:**
  - translation: FLORES devtest[:200] chrF++ within 0.5 of the Kotlin path for each model (NLLB ≈ 57.4, OPUS ≈ 29.4);
  - latency: `VT-NMT` final/draft p50 no more than 10% slower; ASR keeps real time;
  - memory: session RSS with one NMT model loaded no more than +50 MB (baseline in the memory notes: ~1.07 GB OPUS,
    ~1.51 GB NLLB);
  - APK: no more than +5 MB;
  - no process crash in the instrumented suite (apart from the known `AsrEngineTest`, removed in step 2).
- Desktop: `cargo test --workspace`; build the release `.app` as CI does and run it on this Mac, translating a ZH clip
  (default mode) and an EN clip offline. Memory with one model loaded is reported alongside Android's.

## Left to the builder

- Exact UniFFI signatures, error enum, and whether `translate` is exposed blocking (called from a Kotlin IO dispatcher)
  or as a UniFFI async function.
- Crate choices for SentencePiece (port the existing Kotlin parser, ~90 lines, rather than a C++ dependency) and JSON.
- The Gradle wiring for cargo-ndk/uniffi-bindgen and caching.
- How the desktop UI shows model download size and per-language loading.
