# Rust core, step 1: shared offline translation — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Android and the desktop app translate with one Rust implementation of the NLLB/OPUS offline translator (lazy per-language engines), the desktop drops Google Translate, and the default source mode becomes Chinese on both.

**Architecture:** The Cargo workspace moves from `desktop/` to `rust/`. `voicetrans-core` gains an `nmt` module (port of `feature/translate/nmt/*.kt`) on the `ort` crate with dynamic ONNX Runtime loading. `voicetrans-ffi` exposes it to Kotlin through UniFFI; a Kotlin `RustTranslator` implements the existing `Translator` interface, so the session, UI and Hilt graph do not change. The desktop app calls the core crate directly from a translation worker thread.

**Tech Stack:** Rust 2021 (stable via rustup), `ort` 2.0.0-rc.15 (`load-dynamic`), UniFFI 0.29, cargo-ndk, NDK 28.2.13676358, Kotlin/Hilt/coroutines, JNA, egui (desktop).

**Spec:** `docs/superpowers/specs/2026-12-01-rust-shared-core-design.md` (step 1 of 4).

## Global Constraints

- Work in `.worktrees/rust-core` on `agent/rust-core`; local commits only; files listed as hot in AGENTS.md (`gradle/libs.versions.toml`, `app/build.gradle.kts`, `settings.gradle.kts`, strings) change in separate `chore(shared): …` commits. No push/PR without the user.
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Generation settings are copied, not retuned: FINAL = 4 beams, max 128 new tokens; DRAFT = 1 beam (greedy), max 64; ORT intra-op threads = 2; idle unload = 120 s; EOS trimmed before decoding.
- `ort = { version = "=2.0.0-rc.15", default-features = false, features = ["std", "load-dynamic"] }` (the version the desktop already locks). ONNX Runtime is loaded from a path the platform gives: Android `applicationInfo.nativeLibraryDir + "/libonnxruntime.so"` (sherpa's ORT 1.28.2, already in the APK); desktop `model_manager::resolve_ort_lib_path`.
- `kept_ids.txt` is used only when `(meta.src_lang_token ?: 256047) < kept_ids.len()` (stale-file guard, commit 2b1e850).
- Translation is offline only, into Vietnamese. Default source mode is ZH on Android and desktop; Auto and EN stay selectable.
- arm64-v8a only; `libvoicetrans_ffi.so` must have 16 KB-aligned LOAD segments.
- JVM-only Gradle builds (`testDebugUnitTest`) must not need Rust or the NDK: generated Kotlin bindings are committed; cargo-ndk runs only for `assemble*`/`install*`.
- Every FFI call catches panics and returns `CoreError`; nothing may abort the process.
- Bars (spec): FLORES devtest[:200] chrF++ within 0.5 of the reference per model; `VT-NMT` final/draft p50 at most 10% slower; RSS with one model loaded at most +50 MB; APK at most +5 MB. A miss after reasonable effort: stop and report numbers to the user.
- Host test assets: models in `$VOICETRANS_MODELS_DIR` (else `<repo>/build/models`, filled by `scripts/fetch-models.sh`); ORT for host engine tests in `$VOICETRANS_ORT_LIB` (on this Mac: `…/.worktrees/quant-nmt/build/nmt-venv/lib/python3.12/site-packages/onnxruntime/capi/libonnxruntime.1.32.0.dylib`). Engine tests that need ORT are `#[ignore]` and run with `cargo test -- --ignored`.

## Review Focus

1. **Model files missing or corrupt** (half-finished download, deleted file): `translate` returns an error, that language's state becomes `Failed`, the app keeps running, and the next sentence retries the load. → test `load_failure_fails_that_sentence_next_retries` (Task 5) and adapter test `loadFailure_surfacesAsFailedResult` (Task 7).
2. **A Rust panic inside an engine** (bad tensor shape, unexpected model output): Kotlin gets a failed `Result`, the process does not abort. → test `panic_in_engine_becomes_core_error` (Task 6).
3. **`trimMemory` while a sentence is being translated** (system memory pressure mid-sentence): the busy engine stays loaded and the sentence completes. → test `trim_memory_keeps_busy_engine` (Task 5).
4. **Very long or edge input** (the 60-word `rf02_long_en`, emoji, empty/whitespace, full-width digits): output ends with EOS before 128 tokens, empty input gives an empty translation, no CJK in the output. → tests in Task 4 (`long_line_ends_with_eos`, `edge_lines_translate`).
5. **Desktop config from the previous version** (has `target_lang`, no `source_mode`): loads without error, source mode becomes ZH, nothing is sent to the network. → test `old_config_loads_with_zh_default` (Task 9).

---

### Task 0: Baseline benchmark on the current Kotlin translator

**Files:**
- Create: `app/src/androidTest/java/io/github/thanhngochoang/voicetrans/feature/translate/TranslatorBenchmarkTest.kt`
- Modify: `feature/translate/nmt/NmtModule.kt` (provider returns `Translator`), `di/AppModule.kt:36` (remove `@Binds abstract fun translator(impl: NmtTranslator): Translator` and its import — the provider now binds `Translator` directly; hot file → own `chore(shared)` commit)

**Interfaces:**
- Consumes: `NmtModule.provideNmtTranslator(models: ModelStore, dispatcher: CoroutineDispatcher): Translator` (return type widened from `NmtTranslator` to `Translator` in this task so Task 7 can swap the implementation without touching the test), `TestModels.dir()`, `ModelModule.modelStore(context)`, `app/src/androidTest/assets/nmt/translations.json`.
- Produces: logcat lines `VT-BENCH lang=<EN|ZH> mode=<final|draft> p50=<ms> p95=<ms>` and `VT-BENCH rss lang=<EN|ZH> kb=<VmRSS>`; the baseline numbers recorded in the plan's Task 8 checklist.

- [ ] **Step 1:** Write `TranslatorBenchmarkTest.benchmark()`: get the translator from `NmtModule.provideNmtTranslator(ModelModule.modelStore(ctx), Executors.newSingleThreadExecutor().asCoroutineDispatcher())` after `TestModels.dir()`; for EN then ZH: `retainOnly(lang)`, translate the 10 suite lines of that language once as warm-up, then each line FINAL and DRAFT, timing each; log p50/p95 per lang/mode and `VmRSS` from `/proc/self/status` right after the warm-up; assert every result `isSuccess`.
- [ ] **Step 2:** Widen the return type of `provideNmtTranslator` to `Translator`, delete the `@Binds` line in `AppModule`, run `./gradlew :app:testDebugUnitTest assembleDebug` → PASS (Hilt graph resolves `Translator` from the provider).
- [ ] **Step 3:** Take the emulator lock, install, run `am instrument -w -e class …TranslatorBenchmarkTest …`, copy the `VT-BENCH` lines into Task 8's checklist as the baseline; record `app-release.apk` size (`./gradlew assembleRelease`). Release the lock.
- [ ] **Step 4:** Commit `chore(shared): bind Translator from NmtModule` (AppModule) and `test(nmt): translator benchmark for the Rust port baseline` (rest).

### Task 1: Move the Cargo workspace to `rust/` and set up the toolchain

**Files:**
- Move: `desktop/` → `rust/` (`git mv`), keeping `crates/voicetrans-core`, `crates/voicetrans-desktop`, `Cargo.toml`, `Cargo.lock`.
- Modify: `.github/workflows/build.yml` (every `working-directory: desktop`, `workspaces: desktop`, `desktop/dist-*` artifact paths → `rust/…`), `.gitignore` (`desktop/target`, `desktop/dist-*` → `rust/…`), `AGENTS.md` (paths, toolchain line: rustup + `aarch64-linux-android` + cargo-ndk + NDK 28.2.13676358), `rust/crates/voicetrans-desktop/build.rs` if it references `desktop/`.

**Interfaces:**
- Produces: workspace root `rust/`; `include_str!("../../../../app/src/main/assets/models/models.json")` keeps working (same depth).

- [ ] **Step 1:** Machine setup (once): `brew uninstall rust && brew install rustup && rustup-init -y --no-modify-path`, then `~/.cargo/bin/rustup default stable`, `rustup target add aarch64-linux-android`, `cargo install cargo-ndk`, `~/Library/Android/sdk/cmdline-tools/latest/bin/sdkmanager "ndk;28.2.13676358"`. Verify: `cargo ndk --version`, `ls ~/Library/Android/sdk/ndk/28.2.13676358`. Record the setup in the memory note `android-sdk-this-machine`.
- [ ] **Step 2:** `git mv desktop rust`; update the files above; `grep -rn "desktop/" .github AGENTS.md .gitignore rust/crates/*/build.rs` shows no stale workspace path.
- [ ] **Step 3:** `cd rust && cargo test --workspace && cargo build --release --bin voicetrans-desktop` → PASS (9 core tests).
- [ ] **Step 4:** Commit `chore: move the Cargo workspace to rust/ (shared core for every platform)`.

### Task 2: ORT runtime, `NmtMeta`, `SentencePieceModel`

**Files:**
- Create: `rust/crates/voicetrans-core/src/runtime.rs`, `src/nmt/mod.rs`, `src/nmt/meta.rs`, `src/nmt/spm.rs`, `src/error.rs`; tests `rust/crates/voicetrans-core/tests/common/mod.rs` (asset paths).
- Modify: `rust/crates/voicetrans-core/Cargo.toml` (add `ort` as in Global Constraints, `serde_json = "1"`), `src/lib.rs`.

**Interfaces:**
- Produces:
  - `pub enum CoreError { ModelFiles(String), Runtime(String), Inference(String), Closed, Internal(String) }` (`thiserror`, `Display`), in `error.rs`.
  - `pub fn runtime::init(ort_lib: &Path) -> Result<Arc<ort::environment::Environment>, CoreError>` — loads once per process (`OnceLock`), later calls return the same environment (and ignore a different path).
  - `pub struct NmtMeta { model: String, eos: i64, pad: i64, unk: i64, decoder_start: i64, forced_bos: Option<i64>, src_lang_token: Option<i64>, bad_words: Vec<Vec<i64>>, forced_eos_at_max: bool, length_penalty: f32, early_stopping: bool, num_layers: usize, num_heads: usize, head_dim: usize, past_input_names: Vec<String> }` with `NmtMeta::parse(json: &str) -> Result<Self, CoreError>` (serde, camelCase keys, Kotlin defaults: eos 0, pad 1, unk 3, decoderStart 2, lengthPenalty 1.0, earlyStopping true, numLayers 6, numHeads 8, headDim 64).
  - `pub struct SentencePieceModel { pub pieces: Vec<String>, pub scores: Vec<f32>, pub piece_to_index: HashMap<String, usize> }` with `load(bytes: &[u8]) -> Result<Self, CoreError>` (same protobuf walk as `SentencePieceModel.kt`).
  - `tests/common::models_dir() -> PathBuf`, `ort_lib() -> Option<PathBuf>`, `repo_root() -> PathBuf`.

- [ ] **Step 1:** Tests `meta_defaults_match_kotlin` (minimal JSON `{"model":"x"}` → the defaults above), `meta_parses_published_nllb` (`build/models/nmt/nllb-600m/meta.json`: `model == "nllb-600m"`, `eos == 2`, `past_input_names.len() == 4 * num_layers`), `spm_loads_nllb_pieces` (piece count > 200_000, `piece_to_index["▁"]` exists), `spm_loads_opus_source` (`opus-zh-vi/source.spm`, count > 10_000).
- [ ] **Step 2:** `cargo test -p voicetrans-core` → FAIL (missing modules).
- [ ] **Step 3:** Implement the modules.
- [ ] **Step 4:** `cargo test -p voicetrans-core` → PASS.
- [ ] **Step 5:** Commit `feat(core): ORT runtime, NMT meta and SentencePiece model parser`.

### Task 3: Tokenizers (NLLB with kept ids, Marian)

**Files:**
- Create: `rust/crates/voicetrans-core/src/nmt/tokenizer.rs` (trait), `src/nmt/nllb.rs`, `src/nmt/marian.rs`; test `rust/crates/voicetrans-core/tests/tokenizer_golden.rs`.

**Interfaces:**
- Consumes: `NmtMeta`, `SentencePieceModel` (Task 2).
- Produces:
  - `pub trait SubwordTokenizer: Send + Sync { fn encode(&self, text: &str) -> Vec<i64>; fn decode(&self, ids: &[i64]) -> String; }`
  - `NllbTokenizer::new(spm: &[u8], meta: &NmtMeta, kept_ids: Option<Vec<i64>>) -> Result<Self, CoreError>` and `NllbTokenizer::read_kept_ids(text: &str) -> Vec<i64>` — port of `NllbTokenizer.kt` incl. NFKC (`unicode-normalization` crate), BPE merge loop, fairseq offset, greedy longest-match fallback, stale-file guard.
  - `MarianTokenizer::new(source_spm: &[u8], target_spm: &[u8], vocab_json: &str, meta: &NmtMeta) -> Result<Self, CoreError>` — port of `MarianTokenizer.kt` (unigram DP, max piece 32 chars).

- [ ] **Step 1:** Port `TokenizerGoldenTest.kt` to `tokenizer_golden.rs`: read `app/src/test/resources/nmt/tokenizer-nllb-600m.json` and `tokenizer-opus-zh-vi.json` (`encode`/`decode` arrays of `{text, ids}`) with `serde_json`; tests `nllb_encode_matches_hf`, `nllb_decode_matches_hf`, `marian_encode_matches_hf`, `marian_decode_matches_hf`, `nllb_ignores_stale_kept_ids` (meta with `src_lang_token = 256047`, `forced_bos = 256193` + kept ids → same ids as without kept ids, first id 256047).
- [ ] **Step 2:** `cargo test -p voicetrans-core --test tokenizer_golden` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run → PASS (every golden entry, both models).
- [ ] **Step 5:** Commit `feat(core): NLLB and Marian tokenizers (HF goldens)`.

### Task 4: Beam search and the seq2seq engine

**Files:**
- Create: `rust/crates/voicetrans-core/src/nmt/beam.rs`, `src/nmt/seq2seq.rs`, `src/nmt/engine.rs`, `src/chrf.rs` (`#[cfg(any(test, feature = "eval"))]`); tests `tests/beam.rs`, `tests/engine_golden.rs`; example `rust/crates/voicetrans-core/examples/flores_eval.rs`.

**Interfaces:**
- Consumes: Task 2–3 types, `runtime::init`.
- Produces:
  - `pub trait StepScorer { fn log_probs(&mut self, beam_tokens: &[Vec<i64>]) -> Result<Vec<Vec<f32>>, CoreError>; }` and `pub fn beam_search(scorer: &mut dyn StepScorer, meta: &NmtMeta, beams: usize, max_new_tokens: usize) -> Result<Vec<i64>, CoreError>` — port of `BeamSearch.kt` (greedy when `beams <= 1`, forced BOS at step 1, bad words, forced EOS at max, HF length penalty, early stopping, top `2 * beams` candidates).
  - `pub struct Seq2SeqEngine` with `load(env: &Arc<Environment>, dir: &Path, meta: NmtMeta, intra_threads: usize) -> Result<Self, CoreError>` (opens `encoder_model.onnx`, `decoder_model_merged.onnx`) and `generate(&mut self, input: &[i64], beams: usize, max_new_tokens: usize) -> Result<Vec<i64>, CoreError>` — port of `Seq2SeqEngine.kt` (merged decoder with `use_cache_branch`, KV cache reorder by parent beam, cross-attention cache from step 1).
  - `pub enum TranslateMode { Final, Draft }`; `pub struct TextEngineImpl { tokenizer: Box<dyn SubwordTokenizer>, engine: Seq2SeqEngine, eos: i64 }` implementing `TextEngine` (Task 5) with the FINAL/DRAFT settings from Global Constraints; `pub fn load_nllb(env, dir) -> Result<TextEngineImpl, CoreError>` and `pub fn load_opus(env, dir) -> Result<TextEngineImpl, CoreError>` (dirs `nmt/nllb-600m`, `nmt/opus-zh-vi`, `kept_ids.txt` optional).
  - `chrf::sentence_chrf(hyp: &str, reference: &str) -> f64` — same formula as `Chrf.kt` (char n-grams 1–6, β 2, whitespace removed).

- [ ] **Step 1:** Port `BeamSearchTest.kt` (fake scorer) to `tests/beam.rs`: `greedy_picks_argmax_until_eos`, `beam_prefers_higher_final_score_over_greedy_prefix`, `forced_bos_is_first_token`, `bad_words_never_emitted`, `forced_eos_at_max_ends_with_eos`, `length_penalty_applied_as_hugging_face` — same fixtures and expected ids as the Kotlin tests.
- [ ] **Step 2:** `tests/engine_golden.rs` (all `#[ignore]`, need `VOICETRANS_ORT_LIB`): `finals_close_to_reference` (20 suite lines of `app/src/androidTest/assets/nmt/translations.json`, FINAL: each `sentence_chrf >= 40`, mean `>= 80`), `drafts_non_empty_no_cjk` (DRAFT, non-blank, no char in `\u{4E00}..=\u{9FFF}`), `long_line_ends_with_eos` (`rf02_long_en` through `Seq2SeqEngine::generate(…, 4, 128)`: `len < 128`, last id == `meta.eos`), `edge_lines_translate` (`""` → `""`; `"😀 lol"`, `"１２３"`, `"我们明天开meeting"` → non-empty, no CJK), `chrf_matches_sacrebleu` (pairs from the Kotlin port check: 52.6, 66.1, 76.0, 1.8 at one decimal).
- [ ] **Step 3:** `cargo test -p voicetrans-core --test beam` and `VOICETRANS_ORT_LIB=… cargo test -p voicetrans-core --test engine_golden -- --ignored` → FAIL.
- [ ] **Step 4:** Implement.
- [ ] **Step 5:** Both commands → PASS.
- [ ] **Step 6:** `examples/flores_eval.rs <models_dir> <ort_lib> <input.txt> <en|zh> <out.txt>` translates line by line (FINAL). Run it on FLORES devtest[:200] (`…/.worktrees/quant-nmt/build/data/flores.devtest.{eng_Latn,zho_Hans}`), score with `sacrebleu` (chrF++, `word_order=2`) against `flores.devtest.vie_Latn[:200]` using the quant-nmt venv. Bar: NLLB ≥ 56.75 (reference 57.25, Python ORT 1.32), OPUS ≥ 29.59 (reference 30.09). Write both scores into Task 8's checklist.
- [ ] **Step 7:** Commit `feat(core): beam search and seq2seq NMT engine (FLORES parity with Python)`.

### Task 5: Lazy per-language `NmtTranslator`

**Files:**
- Create: `rust/crates/voicetrans-core/src/nmt/translator.rs`; test `tests/translator.rs`.

**Interfaces:**
- Consumes: `SourceLang` (existing `translate.rs`), `TranslateMode`, `CoreError`, `load_nllb`/`load_opus`.
- Produces:
  - `pub trait TextEngine: Send { fn translate(&mut self, text: &str, mode: TranslateMode) -> Result<String, CoreError>; }`
  - `pub enum LangEngineState { Unloaded, Loading, Ready, Failed(String) }`
  - `pub type EngineLoader = Arc<dyn Fn(SourceLang) -> Result<Box<dyn TextEngine>, CoreError> + Send + Sync>;`
  - `pub type StateListener = Arc<dyn Fn(SourceLang, LangEngineState) + Send + Sync>;`
  - `pub struct NmtTranslator` with `new(loader: EngineLoader, idle_unload: Duration, listener: Option<StateListener>) -> Arc<Self>`; `translate(&self, text: &str, from: SourceLang, mode: TranslateMode) -> Result<String, CoreError>` (blocking); `preload(&self, lang)` and `retain_only(&self, lang)` (return at once, work on a spawned thread); `trim_memory(&self)` (non-blocking, `try_lock` per language); `state(&self, lang) -> LangEngineState`; `close(&self)` (blocking, waits for a running translation, then unloads; later calls return `CoreError::Closed`).
  - `pub fn onnx_loader(env: Arc<Environment>, models_dir: PathBuf) -> EngineLoader` (EN → `load_nllb`, ZH → `load_opus`).
  - Locking as in `NmtTranslator.kt`: one `Mutex` per language (load + translate of that language) plus one global translate lock (translations never run in parallel); idle unload 120 s after the last use, re-armed by each use, on one timer thread.

- [ ] **Step 1:** Port the 12 `NmtTranslatorTest.kt` cases that apply (fake engines counting loads; `idle_unload` = 50 ms in tests): `loads_only_the_language_that_is_translated`, `no_engine_loads_at_creation`, `mode_passed_through`, `concurrent_callers_share_one_load`, `load_failure_fails_that_sentence_next_retries` (state `Failed`, next call loads again), `preload_loads_without_translating`, `idle_engine_unloaded_after_timeout_and_reloaded_on_next_use`, `retain_only_releases_the_other_language`, `trim_memory_keeps_busy_engine` (engine blocked mid-translate on a barrier: `trim_memory` unloads the idle language only, the sentence completes), `close_during_translate_waits_then_releases`, `calls_are_serialized_across_languages`, `listener_sees_loading_then_ready`. (`translateBeforeModelsReady_waits` stays in the Kotlin adapter, Task 7.)
- [ ] **Step 2:** `cargo test -p voicetrans-core --test translator` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run → PASS; then `cargo test -p voicetrans-core --test translator` 20 times in a loop → PASS every time (no timing flake).
- [ ] **Step 5:** Commit `feat(core): lazy per-language NMT translator`.

### Task 6: `voicetrans-ffi` (UniFFI) and the Android native build

**Files:**
- Create: `rust/crates/voicetrans-ffi/{Cargo.toml,uniffi.toml,src/lib.rs,src/bin/uniffi-bindgen.rs}`, `scripts/gen-uniffi.sh`, `scripts/check-so-alignment.sh`, generated `app/src/main/java/io/github/thanhngochoang/voicetrans/core/ffi/voicetrans_ffi.kt`.
- Modify: `rust/Cargo.toml` (member), `gradle/libs.versions.toml` (`jna = "5.17.0"`, `jna = { module = "net.java.dev.jna:jna", version.ref = "jna" }`), `app/build.gradle.kts` (`implementation("${libs.jna.get()}@aar")`, cargo-ndk task), `.github/workflows/build.yml` (Android job: rustup stable + `aarch64-linux-android`, `cargo install cargo-ndk --locked`, `sdkmanager "ndk;28.2.13676358"`, `cd rust && cargo test -p voicetrans-core -p voicetrans-ffi`, `scripts/gen-uniffi.sh && git diff --exit-code app/src/main/java/io/github/thanhngochoang/voicetrans/core/ffi`, `scripts/check-so-alignment.sh app/build/outputs/apk/release/app-release.apk`).

**Interfaces:**
- Consumes: `NmtTranslator`, `onnx_loader`, `runtime::init`, `CoreError`, `LangEngineState`.
- Produces (Kotlin package `io.github.thanhngochoang.voicetrans.core.ffi`, set by `uniffi.toml` `[bindings.kotlin] package_name`):
  - `#[uniffi::export] fn init_runtime(ort_lib: String) -> Result<(), FfiError>`
  - `#[derive(uniffi::Enum)] enum FfiSourceLang { En, Zh }`, `enum FfiTranslateMode { Final, Draft }`, `enum FfiLangState { Unloaded, Loading, Ready, Failed { message: String } }`
  - `#[derive(uniffi::Error)] enum FfiError { ModelFiles { message }, Runtime { message }, Inference { message }, Closed, Internal { message } }` (from `CoreError`; a caught panic → `Internal`).
  - `#[uniffi::export(callback_interface)] trait EngineStateListener: Send + Sync { fn on_state(&self, lang: FfiSourceLang, state: FfiLangState); }`
  - `#[derive(uniffi::Object)] struct FfiTranslator` with constructor `new(models_dir: String, idle_unload_ms: u64, listener: Box<dyn EngineStateListener>) -> Result<Arc<Self>, FfiError>` (requires `init_runtime` first) and methods `translate(text, from, mode) -> Result<String, FfiError>`, `preload(lang)`, `retain_only(lang)`, `trim_memory()`, `close()`.
  - Gradle task `cargoNdkBuild` (`cargo ndk -t arm64-v8a --platform 26 -o app/build/rustJniLibs build --release -p voicetrans-ffi`, run in `rust/`), added to `android.sourceSets["main"].jniLibs.srcDir("build/rustJniLibs")` and made a dependency of `merge{Debug,Release}JniLibFolders` only.

- [ ] **Step 1:** Rust test in `voicetrans-ffi` (`tests/ffi.rs`, with a test-only constructor `FfiTranslator::with_loader(loader, …)` behind `#[cfg(feature = "test-hooks")]`): `panic_in_engine_becomes_core_error` (fake engine panics → `Err(FfiError::Internal{..})`, a second call still answers), `listener_receives_states` (fake loader → `Loading`, `Ready` for `En`).
- [ ] **Step 2:** `cargo test -p voicetrans-ffi --features test-hooks` → FAIL.
- [ ] **Step 3:** Implement the crate (`crate-type = ["cdylib", "lib"]`, `uniffi = "0.29"` with `features = ["cli"]` for the bindgen bin, `std::panic::catch_unwind(AssertUnwindSafe(..))` around every exported body); `scripts/gen-uniffi.sh` builds the host cdylib and runs `cargo run -p voicetrans-ffi --bin uniffi-bindgen -- generate --library <host lib> --language kotlin --out-dir app/src/main/java --no-format`; commit the output; `scripts/check-so-alignment.sh <apk>` unzips `lib/arm64-v8a/*.so` and fails if any LOAD `p_align` < 0x4000 (`llvm-readelf -l` from the NDK).
- [ ] **Step 4:** `cargo test -p voicetrans-ffi --features test-hooks` → PASS; `./gradlew :app:testDebugUnitTest` with `PATH` lacking cargo → PASS (JVM-only build needs no Rust); `./gradlew :app:assembleDebug` → APK contains `lib/arm64-v8a/libvoicetrans_ffi.so`; `scripts/check-so-alignment.sh app/build/outputs/apk/debug/app-debug.apk` → PASS.
- [ ] **Step 5:** Commit in two parts: `chore(shared): JNA dependency and cargo-ndk build for the Rust core` (libs.versions.toml, app/build.gradle.kts) and `feat(ffi): UniFFI surface for the Rust translator` (rest).

### Task 7: Kotlin `RustTranslator` replaces `NmtTranslator`; default source mode ZH

**Files:**
- Create: `app/src/main/java/io/github/thanhngochoang/voicetrans/feature/translate/rust/RustTranslator.kt`, `…/rust/NativeTranslator.kt`; test `app/src/test/java/…/feature/translate/rust/RustTranslatorTest.kt`.
- Modify: `feature/translate/nmt/NmtModule.kt` (provides `RustTranslator`), `core/settings/SettingsRepository.kt:63` (`?: SourceMode.ZH`), `app/src/test/…/SettingsRepositoryTest.kt` (default expectation), `app/src/androidTest/…/NmtEngineGoldenTest.kt` (through `RustTranslator`; `longLine_notTruncated` removed — now `long_line_ends_with_eos` in Rust).

**Interfaces:**
- Consumes: generated `FfiTranslator`, `initRuntime`, `EngineStateListener`, `FfiError` (Task 6); `ModelStore.state`, `ModelStore.root`; Kotlin `Translator`, `EngineState`, `LangEngineState`, `SourceLang`, `TranslateMode`.
- Produces:
  - `interface NativeTranslator : Closeable { fun translate(text: String, from: SourceLang, mode: TranslateMode): String; fun preload(lang: SourceLang); fun retainOnly(lang: SourceLang); fun trimMemory() }` (throws on failure) and `class FfiNativeTranslator(modelsDir: File, ortLib: File, onState: (SourceLang, LangEngineState) -> Unit) : NativeTranslator` (calls `initRuntime(ortLib.path)` once, maps enums/errors).
  - `class RustTranslator(modelsReady: suspend () -> Unit, createNative: ((SourceLang, LangEngineState) -> Unit) -> NativeTranslator, scope: CoroutineScope, ioDispatcher: CoroutineDispatcher) : Translator` — `state` Loading → Ready after `modelsReady()` (Failed if it throws); native created lazily on first use after models are ready; `translate` = `runCatching { awaitModels(); withContext(ioDispatcher) { native.translate(…) } }`; `engineStates` from the callback; `preload/retainOnly/trimMemory` delegate (no-op before the native exists); `close` closes the native.
  - `NmtModule.provideNmtTranslator(models, dispatcher): Translator` returns `RustTranslator(…, createNative = { cb -> FfiNativeTranslator(models.root, File(ctx.applicationInfo.nativeLibraryDir, "libonnxruntime.so"), cb) }, …)` (add `@ApplicationContext context: Context` parameter; update Task 0's test call accordingly).

- [ ] **Step 1:** `RustTranslatorTest` (fake `NativeTranslator`, `runTest`): `translateBeforeModelsReady_waits`, `noNativeCreatedUntilFirstUse`, `engineStatesFollowNativeCallbacks`, `loadFailure_surfacesAsFailedResult` (fake throws `IllegalStateException("model files")` → `Result.failure`, `engineStates[ZH]` is `Failed`), `modelsReadyThrows_stateFailed`, `retainOnlyAndTrim_delegate`. `SettingsRepositoryTest`: default `sourceMode` is `SourceMode.ZH`.
- [ ] **Step 2:** `./gradlew :app:testDebugUnitTest` → the new tests FAIL.
- [ ] **Step 3:** Implement; switch `NmtModule`; change the default.
- [ ] **Step 4:** `./gradlew :app:testDebugUnitTest` → PASS (all, incl. the existing session/UI tests).
- [ ] **Step 5:** Emulator (lock): `./gradlew :app:installDebug :app:installDebugAndroidTest`, `am instrument -w -e class …NmtEngineGoldenTest …` → OK; full suite with `-e notClass io.github.thanhngochoang.voicetrans.feature.asr.AsrEngineTest` → only the 5 known `OverlayControllerTest` failures.
- [ ] **Step 6:** Commit `feat(nmt): Android translates through the Rust core; default source mode Chinese`.

### Task 8: Acceptance on the emulator, then delete the Kotlin NMT

**Files:**
- Delete: `app/src/main/java/…/feature/translate/nmt/{Seq2SeqEngine,BeamSearch,NllbTokenizer,MarianTokenizer,SentencePieceModel,NmtMeta,NmtTranslator,SubwordTokenizer}.kt`, `app/src/test/…/nmt/{TokenizerGoldenTest,BeamSearchTest,NmtTranslatorTest}.kt`, `app/src/main/jniLibs/arm64-v8a/libonnxruntime4j_jni.so`.
- Modify: `gradle/libs.versions.toml` + `app/build.gradle.kts` (drop `onnxruntime-android` and the `pickFirsts` for `libonnxruntime.so`; separate `chore(shared)` commit), `AGENTS.md` (Models/Architecture: translation runs in `rust/crates/voicetrans-core`, Kotlin adapter `RustTranslator`), `app/src/androidTest/…/NmtEngineGoldenTest.kt` imports.

**Interfaces:**
- Consumes: Task 0 baseline, Task 4 FLORES scores.

Baseline / result checklist (fill in):

| Bar | Kotlin baseline (Task 0) | Rust | Limit |
|---|---|---|---|
| FLORES chrF++ NLLB (host, ORT 1.32) | 57.25 (Python) | 57.25 (Task 4) | ≥ 56.75 |
| FLORES chrF++ OPUS (host, ORT 1.32) | 30.09 (Python) | 30.08 (Task 4) | ≥ 29.59 |
| EN final / draft p50 (ms) | 4221 / 995 | 173 / 111 | ≤ 1.10 × baseline |
| ZH final / draft p50 (ms) | 2775 / 278 | 40 / 18 | ≤ 1.10 × baseline |
| RSS EN / ZH loaded (kB) | 826820 / 405760 | 803900 / 426004 | ≤ baseline + 51 200 |
| release APK (bytes) | 61015940 | 62479643 (+1 463 703, before deleting Kotlin NMT) | ≤ baseline + 5 242 880 |

- [ ] **Step 1:** Emulator (lock): run `TranslatorBenchmarkTest` on the Task 7 build, fill the table; `./gradlew assembleRelease`, fill the APK row. Any row over its limit → stop, report the table to the user, do not continue.
- [ ] **Step 2:** Delete the files above; `./gradlew :app:testDebugUnitTest assembleRelease` → PASS; `scripts/check-so-alignment.sh app/build/outputs/apk/release/app-release.apk` → PASS; `unzip -l` shows exactly one `libonnxruntime.so` and no `libonnxruntime4j_jni.so`.
- [ ] **Step 3:** Emulator: `NmtEngineGoldenTest` and `TranslatorBenchmarkTest` again → PASS, numbers still within the table.
- [ ] **Step 4:** Commit `chore(shared): drop onnxruntime-android` and `refactor(nmt): remove the Kotlin NMT now served by the Rust core`.

### Task 9: Desktop translates offline through the core

**Files:**
- Modify: `rust/crates/voicetrans-desktop/src/config.rs` (drop `target_lang`; add `#[serde(default)] pub source_mode: SourceMode`), `src/pipeline.rs` (remove `translate_text`, `url_encode` and the Google URL; Finals go to a translation worker; VAD uses `runtime::init`), `src/overlay_window.rs` (replace the "Dịch sang" picker with "Ngôn ngữ nguồn": `Tự động` / `Tiếng Anh` / `Tiếng Trung`; handle `PipelineEvent::Translated`; pending text), `src/model_manager.rs` (parse the `nmt` group, download it, add its files to `check_missing_components`), `rust/crates/voicetrans-core/src/translate.rs` (add `SourceMode`).
- Test: `rust/crates/voicetrans-desktop/src/config.rs` unit tests, `src/pipeline.rs` unit tests.

**Interfaces:**
- Consumes: `NmtTranslator`, `onnx_loader`, `runtime::init`, `TranslateMode`, `LangEngineState`, existing `PipelineEvent`, `Utterance`, `saas_pill_button`.
- Produces:
  - `voicetrans_core::translate::SourceMode { Auto, En, Zh }` with `#[default] Zh` and `fn fixed(self) -> Option<SourceLang>`.
  - `PipelineEvent::Translated { id: i64, result: Result<String, String> }` and `PipelineEvent::LoadingModel(Option<SourceLang>)`; `Utterance` is emitted at the Final with `translation: None`, then completed by `Translated`.
  - `fn spawn_translation_worker(translator: Arc<NmtTranslator>, rx: std::sync::mpsc::Receiver<(i64, String, SourceLang)>, events: Sender<PipelineEvent>, on_wake: impl Fn() + Send + 'static) -> JoinHandle<()>` — sequential, FINAL mode.
  - `spawn_asr_translate_pipeline(models_dir, source_mode: SourceMode, running, audio_rx, event_tx, on_wake)` (replaces the `target_lang: String` parameter); on start it calls `translator.retain_only` + `preload` for a fixed mode; language per Final = `source_mode.fixed().unwrap_or_else(|| detector.detect(&text))`.
  - Overlay pending line: "Đang dịch…", or "Đang nạp model tiếng Anh…" / "Đang nạp model tiếng Trung…" while that language is `Loading` (same strings as Android's `loading_model_en/zh`). The overlay stays button-free (AGENTS.md).

- [ ] **Step 1:** Tests: `old_config_loads_with_zh_default` (JSON with `"target_lang":"ja"` and no `source_mode` → loads, `source_mode == SourceMode::Zh`); `source_mode_fixed_maps` (`Auto → None`, `En → Some(En)`, `Zh → Some(Zh)`); `worker_translates_in_order_and_reports_errors` (fake `TextEngine` through `NmtTranslator::new` with a fake loader: two requests → two `Translated` events in order; a failing engine → `Translated { result: Err(_) }`); `no_network_translation_code` (`include_str!("pipeline.rs")` contains no `googleapis`).
- [ ] **Step 2:** `cd rust && cargo test -p voicetrans-desktop` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** `cargo test --workspace` → PASS; `cargo build --release --bin voicetrans-desktop` → OK.
- [ ] **Step 5:** Package `rust/dist-macos/VoiceTrans VI.app` exactly as the CI macOS job does, ad-hoc sign; ask the user to launch it (`open` is blocked in the sandbox) with a Chinese clip playing and confirm: models download (incl. `nmt`), Chinese is translated to Vietnamese offline (Wi-Fi off after the download), switching to `Tiếng Anh` translates English. Record the RSS of the app with one model loaded (`ps -o rss= -p <pid>`, run by the user or outside the sandbox).
- [ ] **Step 6:** Commit `feat(desktop): offline translation through the shared core; source-language picker, default Chinese`.

### Task 10: Step-1 wrap-up

**Files:**
- Modify: `AGENTS.md` (desktop now offline, `rust/` layout, host test env vars `VOICETRANS_MODELS_DIR`/`VOICETRANS_ORT_LIB`), `docs/superpowers/specs/2026-12-01-rust-shared-core-design.md` (step 1 status + measured table; note that the `text` helpers — `CjkFilter`, `SentenceSplitter`, `DisplayText`, `DraftPolicy` — move with the session in step 3, because on Android only the session and UI use them; step 1 needed only the existing CJK-ratio detector).

- [ ] **Step 1:** Full checks on the branch: `cd rust && cargo test --workspace && cargo test -p voicetrans-core -- --ignored` (with `VOICETRANS_ORT_LIB`), `./gradlew testDebugUnitTest assembleRelease`, emulator suite (as Task 7 Step 5) → only the known failures.
- [ ] **Step 2:** Commit `docs: Rust core step 1 status`.
- [ ] **Step 3:** Report to the user (Vietnamese): the bar table, the macOS app result, and ask whether to open the PR into `main` (merging publishes a release).
