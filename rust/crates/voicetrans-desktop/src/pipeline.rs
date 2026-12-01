use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::mpsc;
use voicetrans_core::nmt::engine::TranslateMode;
use voicetrans_core::nmt::translator::{
    onnx_loader, LangEngineState, NmtTranslator, StateListener, DEFAULT_IDLE_UNLOAD,
};
use voicetrans_core::runtime;
use voicetrans_core::session::{Utterance, UtteranceKind};
use voicetrans_core::translate::{
    CjkRatioLanguageDetector, LanguageDetector, SourceLang, SourceMode,
};

use crate::model_manager;

/// Translations always go into Vietnamese, offline.
pub const TARGET_LANG: &str = "vi";

#[derive(Debug, Clone)]
pub enum PipelineEvent {
    Partial(String),
    /// A finished sentence, emitted at once with `translation: None`; its [`PipelineEvent::Translated`] follows.
    Utterance(Utterance),
    /// The translation of utterance `id`, or why it failed.
    Translated {
        id: i64,
        result: Result<String, String>,
    },
    /// A quick (draft-mode) translation of the sentence still being spoken; replaced by the sentence's
    /// [`PipelineEvent::Translated`] once it ends.
    DraftTranslated(String),
    /// The language whose model is loading now, or `None` once no model is loading.
    LoadingModel(Option<SourceLang>),
    Warning(String),
}

/// A finished sentence waiting for translation: `(utterance id, text, source language)`.
pub type TranslationRequest = (i64, String, SourceLang);

static NEXT_UTTERANCE_ID: AtomicI64 = AtomicI64::new(1);

/// A fresh subtitle id, unique for the whole process: sessions restart (stop/start, source-mode change)
/// while the transcript keeps earlier rows, and a `Translated` event finds its row by id.
pub fn next_utterance_id() -> i64 {
    NEXT_UTTERANCE_ID.fetch_add(1, Ordering::Relaxed)
}

type Wake = Arc<dyn Fn() + Send + Sync>;

/// Makes `on_wake` callable from any thread (the listener runs on whichever thread loads a model).
fn shared_wake(on_wake: impl Fn() + Send + 'static) -> Wake {
    let on_wake = Mutex::new(on_wake);
    Arc::new(move || (on_wake.lock().unwrap_or_else(PoisonError::into_inner))())
}

/// Whether the sentence being spoken has grown enough since the last draft to translate it again (same rule
/// as Android's `DraftPolicy`): English from 3 words, then every 2 more; Chinese from 4 characters, then
/// every 3 more.
pub fn should_draft(text: &str, last_drafted: Option<&str>, lang: SourceLang) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return false;
    }
    let size = |t: &str| match lang {
        SourceLang::En => t.split_whitespace().count(),
        SourceLang::Zh => t.chars().filter(|c| !c.is_whitespace()).count(),
    };
    let (first, step) = match lang {
        SourceLang::En => (3, 2),
        SourceLang::Zh => (4, 3),
    };
    match last_drafted {
        None => size(text) >= first,
        Some(last) => size(text) >= size(last) + step,
    }
}

#[derive(Default)]
struct DraftSlot {
    pending: Option<(String, SourceLang)>,
    /// Bumped when a sentence ends, so a draft of the finished sentence is never shown after it.
    sentence: u64,
}

/// The latest draft request: the ASR thread offers the sentence being spoken, the worker takes only the newest.
#[derive(Clone, Default)]
pub struct Drafts(Arc<Mutex<DraftSlot>>);

impl Drafts {
    fn slot(&self) -> std::sync::MutexGuard<'_, DraftSlot> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Replaces any pending draft with this text.
    pub fn offer(&self, text: String, lang: SourceLang) {
        self.slot().pending = Some((text, lang));
    }

    /// The sentence ended (its Final is queued): drop its pending draft and any draft still being translated.
    pub fn end_sentence(&self) {
        let mut slot = self.slot();
        slot.pending = None;
        slot.sentence += 1;
    }

    fn take(&self) -> Option<(u64, String, SourceLang)> {
        let mut slot = self.slot();
        let sentence = slot.sentence;
        slot.pending.take().map(|(t, l)| (sentence, t, l))
    }

    fn sentence(&self) -> u64 {
        self.slot().sentence
    }
}

/// How long the worker waits for a finished sentence before it translates the newest draft.
const DRAFT_POLL: Duration = Duration::from_millis(40);

/// Translates the queued sentences one after another (FINAL mode) and reports each as
/// [`PipelineEvent::Translated`]; between sentences it translates the newest draft (DRAFT mode) and reports
/// [`PipelineEvent::DraftTranslated`]. Finished sentences always go first. Sending to the queue never blocks,
/// so the ASR thread never waits for a translation. Ends when the queue's sender or the event receiver is
/// dropped, then closes `translator`.
pub fn spawn_translation_worker(
    translator: Arc<NmtTranslator>,
    rx: Receiver<TranslationRequest>,
    drafts: Drafts,
    events: Sender<PipelineEvent>,
    on_wake: impl Fn() + Send + 'static,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("translation-worker".into())
        .spawn(move || {
            loop {
                match rx.recv_timeout(DRAFT_POLL) {
                    Ok((id, text, lang)) => {
                        let result = translator
                            .translate(&text, lang, TranslateMode::Final)
                            .map_err(|e| e.to_string());
                        if events.send(PipelineEvent::Translated { id, result }).is_err() {
                            break;
                        }
                        on_wake();
                        continue;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                let Some((sentence, text, lang)) = drafts.take() else { continue };
                // A failed draft is not shown: the sentence's final translation reports any error.
                if let Ok(t) = translator.translate(&text, lang, TranslateMode::Draft) {
                    if drafts.sentence() == sentence {
                        if events.send(PipelineEvent::DraftTranslated(t)).is_err() {
                            break;
                        }
                        on_wake();
                    }
                }
            }
            translator.close();
        })
        .expect("spawn translation worker")
}

fn lang_index(lang: SourceLang) -> usize {
    match lang {
        SourceLang::En => 0,
        SourceLang::Zh => 1,
    }
}

/// Forwards model loading to the UI as [`PipelineEvent::LoadingModel`]. It only records the state, sends an
/// event and wakes the UI: the translator calls it with a language lock held.
fn loading_listener(events: Sender<PipelineEvent>, on_wake: Wake) -> StateListener {
    let loading = Mutex::new([false; 2]);
    Arc::new(move |lang, state| {
        let now = {
            let mut loading = loading.lock().unwrap_or_else(PoisonError::into_inner);
            loading[lang_index(lang)] = state == LangEngineState::Loading;
            [SourceLang::Zh, SourceLang::En]
                .into_iter()
                .find(|&l| loading[lang_index(l)])
        };
        let _ = events.send(PipelineEvent::LoadingModel(now));
        on_wake();
    })
}

pub fn diag_inspect_models(models_dir: &Path) {
    let ort_path = model_manager::resolve_ort_lib_path(models_dir);
    let sherpa_path = model_manager::resolve_sherpa_c_api_path(models_dir);
    eprintln!("[diag-pipeline] ort_path={} exists={}", ort_path.display(), ort_path.exists());
    eprintln!("[diag-pipeline] sherpa_path={} exists={}", sherpa_path.display(), sherpa_path.exists());

    let env = match runtime::init(&ort_path) {
        Ok(e) => e,
        Err(err) => {
            eprintln!("[diag-pipeline] ort init error: {err}");
            return;
        }
    };

    let vad_path = models_dir.join("vad/silero_vad.onnx");
    eprintln!("[diag-pipeline] loading VAD {} (exists={})", vad_path.display(), vad_path.exists());
    match Session::builder(&env).and_then(|mut b| b.commit_from_file(&vad_path)) {
        Ok(sess) => {
            for inp in sess.inputs() {
                eprintln!("  IN  name={} type={:?}", inp.name(), inp.dtype());
            }
            for out in sess.outputs() {
                eprintln!("  OUT name={} type={:?}", out.name(), out.dtype());
            }
        }
        Err(e) => eprintln!("  LOAD ERR: {e}"),
    }

    let encoder_path = models_dir.join("asr/encoder-epoch-99-avg-1.int8.onnx");
    let decoder_path = models_dir.join("asr/decoder-epoch-99-avg-1.onnx");
    let joiner_path = models_dir.join("asr/joiner-epoch-99-avg-1.int8.onnx");
    let tokens_path = models_dir.join("asr/tokens.txt");

    match SherpaStreamingZipformer::load(
        &sherpa_path,
        &encoder_path,
        &decoder_path,
        &joiner_path,
        &tokens_path,
    ) {
        Ok(mut asr) => {
            let fake_audio: Vec<f32> = (0..16000).map(|i| (i as f32 * 0.05).sin() * 0.05).collect();
            asr.accept_waveform(&fake_audio);
            asr.decode_all_ready();
            eprintln!("[diag-pipeline] Zipformer init & decode test OK: result='{}'", asr.get_text());
        }
        Err(e) => eprintln!("[diag-pipeline] Zipformer load err: {e}"),
    }
}

/// Audio → VAD → streaming ASR on this thread; each Final is emitted untranslated and queued for the
/// translation worker (Vietnamese, offline, through the shared core). The source language of a Final is
/// `source_mode`'s fixed language, or detected from the text in `Auto`. The mode is fixed for the pipeline's
/// lifetime: the app restarts the pipeline when the user changes it.
pub fn spawn_asr_translate_pipeline(
    models_dir: std::path::PathBuf,
    source_mode: SourceMode,
    running: Arc<AtomicBool>,
    mut audio_rx: mpsc::Receiver<Vec<f32>>,
    event_tx: Sender<PipelineEvent>,
    on_wake: impl Fn() + Send + 'static,
) -> JoinHandle<()> {
    let on_wake = shared_wake(on_wake);
    std::thread::spawn(move || {
        let ort_path = model_manager::resolve_ort_lib_path(&models_dir);
        let env = match runtime::init(&ort_path) {
            Ok(env) => env,
            Err(e) => {
                let _ = event_tx.send(PipelineEvent::Warning(format!(
                    "Không nạp được ONNX Runtime: {e}"
                )));
                on_wake();
                return;
            }
        };

        // Nothing loads here: the fixed language is preloaded below, other languages on first use.
        let translator = NmtTranslator::new(
            onnx_loader(env.clone(), models_dir.clone()),
            DEFAULT_IDLE_UNLOAD,
            Some(loading_listener(event_tx.clone(), on_wake.clone())),
        );
        if let Some(lang) = source_mode.fixed() {
            translator.retain_only(lang);
            translator.preload(lang);
        }
        let (translate_tx, translate_rx) = std::sync::mpsc::channel::<TranslationRequest>();
        let worker_wake = on_wake.clone();
        // Not joined: it finishes the sentence in hand, then ends once `translate_tx` is dropped.
        let drafts = Drafts::default();
        let _worker = spawn_translation_worker(translator, translate_rx, drafts.clone(), event_tx.clone(), move || {
            worker_wake()
        });

        let vad_path = models_dir.join("vad/silero_vad.onnx");
        let mut vad = match SileroVad::load(&env, &vad_path) {
            Ok(v) => Some(v),
            Err(e) => {
                let _ = event_tx.send(PipelineEvent::Warning(format!("Lỗi nạp VAD: {e}")));
                on_wake();
                None
            }
        };

        let sherpa_path = model_manager::resolve_sherpa_c_api_path(&models_dir);
        let encoder_path = models_dir.join("asr/encoder-epoch-99-avg-1.int8.onnx");
        let decoder_path = models_dir.join("asr/decoder-epoch-99-avg-1.onnx");
        let joiner_path = models_dir.join("asr/joiner-epoch-99-avg-1.int8.onnx");
        let tokens_path = models_dir.join("asr/tokens.txt");

        let mut asr = match SherpaStreamingZipformer::load(
            &sherpa_path,
            &encoder_path,
            &decoder_path,
            &joiner_path,
            &tokens_path,
        ) {
            Ok(a) => a,
            Err(e) => {
                let _ = event_tx.send(PipelineEvent::Warning(format!(
                    "Lỗi nạp Sherpa Streaming Zipformer ASR: {e}"
                )));
                on_wake();
                return;
            }
        };

        let lang_det = CjkRatioLanguageDetector;
        let mut pcm_ring: Vec<f32> = Vec::with_capacity(16000);
        let mut in_speech = false;
        let mut silence_frames = 0usize;
        let mut last_partial = String::new();
        let mut last_drafted: Option<String> = None;
        // Offers a draft of the sentence being spoken when it has grown enough (Android's rule).
        let offer_draft = |text: &str, last_drafted: &mut Option<String>| {
            let lang = source_mode.fixed().unwrap_or_else(|| lang_det.detect(text));
            if should_draft(text, last_drafted.as_deref(), lang) {
                drafts.offer(text.to_string(), lang);
                *last_drafted = Some(text.to_string());
            }
        };

        while running.load(Ordering::Relaxed) {
            match audio_rx.blocking_recv() {
                Some(chunk) => {
                    pcm_ring.extend_from_slice(&chunk);
                }
                None => break,
            }
            while let Ok(more) = audio_rx.try_recv() {
                pcm_ring.extend_from_slice(&more);
            }

            while pcm_ring.len() >= 512 {
                let frame: Vec<f32> = pcm_ring.drain(..512).collect();
                let is_speech = if let Some(v) = vad.as_mut() {
                    v.is_speech(&frame).unwrap_or_else(|_| rms_energy(&frame) > 0.012)
                } else {
                    rms_energy(&frame) > 0.012
                };

                if is_speech {
                    if !in_speech {
                        in_speech = true;
                    }
                    silence_frames = 0;
                    asr.accept_waveform(&frame);
                    asr.decode_all_ready();

                    let partial = asr.get_text();
                    let trimmed = partial.trim().to_string();
                    if !trimmed.is_empty() && trimmed != last_partial {
                        last_partial = trimmed.clone();
                        offer_draft(&trimmed, &mut last_drafted);
                        let _ = event_tx.send(PipelineEvent::Partial(trimmed));
                        on_wake();
                    }
                } else if in_speech {
                    silence_frames += 1;
                    asr.accept_waveform(&frame);
                    asr.decode_all_ready();

                    let is_ep = asr.is_endpoint() || silence_frames >= 16; // ~500ms silence
                    if is_ep {
                        asr.input_finished();
                        asr.decode_all_ready();
                        let final_text = asr.get_text().trim().to_string();

                        in_speech = false;
                        silence_frames = 0;
                        last_partial.clear();
                        last_drafted = None;
                        drafts.end_sentence();
                        asr.reset();
                        if let Some(v) = vad.as_mut() {
                            v.reset();
                        }

                        if !final_text.is_empty() {
                            let src_lang = source_mode
                                .fixed()
                                .unwrap_or_else(|| lang_det.detect(&final_text));
                            let id = next_utterance_id();
                            let utt = Utterance {
                                id,
                                kind: UtteranceKind::Speech,
                                source: final_text.clone(),
                                source_lang: src_lang,
                                target_lang: TARGET_LANG.to_string(),
                                translation: None,
                                translation_failed: false,
                                timestamp_ms: 0,
                                end_ms: 0,
                            };
                            let _ = event_tx.send(PipelineEvent::Utterance(utt));
                            // Unbounded queue: never blocks this thread.
                            let _ = translate_tx.send((id, final_text, src_lang));
                            on_wake();
                        }
                    } else {
                        let partial = asr.get_text();
                        let trimmed = partial.trim().to_string();
                        if !trimmed.is_empty() && trimmed != last_partial {
                            last_partial = trimmed.clone();
                            offer_draft(&trimmed, &mut last_drafted);
                            let _ = event_tx.send(PipelineEvent::Partial(trimmed));
                            on_wake();
                        }
                    }
                }
            }
        }
    })
}

fn rms_energy(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f32 = samples.iter().map(|s| s * s).sum();
    (sum / samples.len() as f32).sqrt()
}

struct SileroVad {
    session: Session,
    h: Vec<f32>,
    c: Vec<f32>,
    state_dim: usize,
    is_v5: bool,
    has_x_input: bool,
}

impl SileroVad {
    fn load(env: &Environment, path: &Path) -> Result<Self, String> {
        let session = Session::builder(env)
            .map_err(|e| e.to_string())?
            .with_intra_threads(1)
            .map_err(|e| e.to_string())?
            .commit_from_file(path)
            .map_err(|e| e.to_string())?;

        let is_v5 = session.inputs().iter().any(|i| i.name() == "state");
        let has_x_input = session.inputs().iter().any(|i| i.name() == "x");
        let state_dim = if is_v5 { 128 } else { 64 };
        let h = vec![0.0f32; 2 * state_dim];
        let c = vec![0.0f32; 2 * state_dim];
        Ok(Self {
            session,
            h,
            c,
            state_dim,
            is_v5,
            has_x_input,
        })
    }

    fn reset(&mut self) {
        self.h.fill(0.0);
        self.c.fill(0.0);
    }

    fn is_speech(&mut self, chunk: &[f32]) -> Result<bool, String> {
        let n = chunk.len();
        if n != 512 {
            return Ok(false);
        }
        let t_audio = Tensor::from_array(([1usize, n], chunk.to_vec())).map_err(|e| e.to_string())?;
        let t_sr = Tensor::from_array(([1usize], vec![16000i64])).map_err(|e| e.to_string())?;

        let prob = if self.is_v5 {
            let t_state = Tensor::from_array(([2usize, 1, self.state_dim], self.h.clone()))
                .map_err(|e| e.to_string())?;
            let outputs = self
                .session
                .run(ort::inputs![
                    "input" => t_audio,
                    "state" => t_state,
                    "sr" => t_sr
                ])
                .map_err(|e| e.to_string())?;
            let (_shape, out_state) = outputs[1]
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            let h_len = self.h.len();
            if out_state.len() >= h_len {
                self.h.copy_from_slice(&out_state[..h_len]);
            }
            let (_p_shape, p_data) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            p_data.first().copied().unwrap_or(0.0)
        } else {
            let t_h = Tensor::from_array(([2usize, 1, self.state_dim], self.h.clone()))
                .map_err(|e| e.to_string())?;
            let t_c = Tensor::from_array(([2usize, 1, self.state_dim], self.c.clone()))
                .map_err(|e| e.to_string())?;
            let audio_input_name = if self.has_x_input { "x" } else { "input" };
            let outputs = self
                .session
                .run(ort::inputs![
                    audio_input_name => t_audio,
                    "sr" => t_sr,
                    "h" => t_h,
                    "c" => t_c
                ])
                .map_err(|e| e.to_string())?;

            let (_h_shape, out_h) = outputs[1]
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            let (_c_shape, out_c) = outputs[2]
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            let h_len = self.h.len();
            if out_h.len() >= h_len {
                self.h.copy_from_slice(&out_h[..h_len]);
            }
            let c_len = self.c.len();
            if out_c.len() >= c_len {
                self.c.copy_from_slice(&out_c[..c_len]);
            }
            let (_p_shape, p_data) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            p_data.first().copied().unwrap_or(0.0)
        };

        Ok(prob >= 0.40)
    }
}

#[repr(C)]
struct SherpaOnnxFeatureConfig {
    sample_rate: i32,
    feature_dim: i32,
}

#[repr(C)]
struct SherpaOnnxOnlineTransducerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    joiner: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOnlineParaformerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOnlineZipformer2CtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOnlineModelConfig {
    transducer: SherpaOnnxOnlineTransducerModelConfig,
    paraformer: SherpaOnnxOnlineParaformerModelConfig,
    zipformer2_ctc: SherpaOnnxOnlineZipformer2CtcModelConfig,
    tokens: *const c_char,
    num_threads: i32,
    provider: *const c_char,
    debug: i32,
    model_type: *const c_char,
    modeling_unit: *const c_char,
    bpe_vocab: *const c_char,
    tokens_buf: *const c_char,
    tokens_buf_size: i32,
    nemo_ctc_model: *const c_char,
    t_one_ctc_model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOnlineCtcFstDecoderConfig {
    graph: *const c_char,
    max_active: i32,
}

#[repr(C)]
struct SherpaOnnxHomophoneReplacerConfig {
    dict_dir: *const c_char,
    lexicon: *const c_char,
    rule_fsts: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOnlineRecognizerConfig {
    feat_config: SherpaOnnxFeatureConfig,
    model_config: SherpaOnnxOnlineModelConfig,
    decoding_method: *const c_char,
    max_active_paths: i32,
    enable_endpoint: i32,
    rule1_min_trailing_silence: f32,
    rule2_min_trailing_silence: f32,
    rule3_min_utterance_length: f32,
    hotwords_file: *const c_char,
    hotwords_score: f32,
    ctc_fst_decoder_config: SherpaOnnxOnlineCtcFstDecoderConfig,
    rule_fsts: *const c_char,
    rule_fars: *const c_char,
    blank_penalty: f32,
    hotwords_buf: *const c_char,
    hotwords_buf_size: i32,
    hr: SherpaOnnxHomophoneReplacerConfig,
}

#[repr(C)]
struct SherpaOnnxOnlineRecognizerResult {
    text: *const c_char,
    tokens: *const c_char,
    tokens_arr: *const *const c_char,
    timestamps: *mut f32,
    count: i32,
    json: *const c_char,
}

type FnCreateOnlineRecognizer =
    unsafe extern "C" fn(*const SherpaOnnxOnlineRecognizerConfig) -> *mut c_void;
type FnDestroyOnlineRecognizer = unsafe extern "C" fn(*mut c_void);
type FnCreateOnlineStream = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type FnDestroyOnlineStream = unsafe extern "C" fn(*mut c_void);
type FnOnlineStreamAcceptWaveform =
    unsafe extern "C" fn(*mut c_void, i32, *const f32, i32);
type FnIsOnlineStreamReady = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
type FnDecodeOnlineStream = unsafe extern "C" fn(*mut c_void, *mut c_void);
type FnOnlineStreamIsEndpoint = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;
type FnOnlineStreamReset = unsafe extern "C" fn(*mut c_void, *mut c_void);
type FnOnlineStreamInputFinished = unsafe extern "C" fn(*mut c_void);
type FnGetOnlineStreamResult =
    unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const SherpaOnnxOnlineRecognizerResult;
type FnDestroyOnlineRecognizerResult =
    unsafe extern "C" fn(*const SherpaOnnxOnlineRecognizerResult);

pub struct SherpaStreamingZipformer {
    _lib: Arc<libloading::Library>,
    recognizer: *mut c_void,
    stream: *mut c_void,
    fn_destroy_recognizer: FnDestroyOnlineRecognizer,
    fn_destroy_stream: FnDestroyOnlineStream,
    fn_accept_waveform: FnOnlineStreamAcceptWaveform,
    fn_is_ready: FnIsOnlineStreamReady,
    fn_decode: FnDecodeOnlineStream,
    fn_is_endpoint: FnOnlineStreamIsEndpoint,
    fn_reset: FnOnlineStreamReset,
    fn_input_finished: FnOnlineStreamInputFinished,
    fn_get_result: FnGetOnlineStreamResult,
    fn_destroy_result: FnDestroyOnlineRecognizerResult,
}

unsafe impl Send for SherpaStreamingZipformer {}

impl SherpaStreamingZipformer {
    pub fn load(
        lib_path: &Path,
        encoder_path: &Path,
        decoder_path: &Path,
        joiner_path: &Path,
        tokens_path: &Path,
    ) -> Result<Self, String> {
        let lib = unsafe {
            libloading::Library::new(lib_path)
                .map_err(|e| format!("Không thể nạp thư viện {}: {e}", lib_path.display()))?
        };
        let lib = Arc::new(lib);

        let fn_create_recognizer: FnCreateOnlineRecognizer = unsafe {
            *lib.get(b"SherpaOnnxCreateOnlineRecognizer")
                .map_err(|e| e.to_string())?
        };
        let fn_destroy_recognizer: FnDestroyOnlineRecognizer = unsafe {
            *lib.get(b"SherpaOnnxDestroyOnlineRecognizer")
                .map_err(|e| e.to_string())?
        };
        let fn_create_stream: FnCreateOnlineStream = unsafe {
            *lib.get(b"SherpaOnnxCreateOnlineStream")
                .map_err(|e| e.to_string())?
        };
        let fn_destroy_stream: FnDestroyOnlineStream = unsafe {
            *lib.get(b"SherpaOnnxDestroyOnlineStream")
                .map_err(|e| e.to_string())?
        };
        let fn_accept_waveform: FnOnlineStreamAcceptWaveform = unsafe {
            *lib.get(b"SherpaOnnxOnlineStreamAcceptWaveform")
                .map_err(|e| e.to_string())?
        };
        let fn_is_ready: FnIsOnlineStreamReady = unsafe {
            *lib.get(b"SherpaOnnxIsOnlineStreamReady")
                .map_err(|e| e.to_string())?
        };
        let fn_decode: FnDecodeOnlineStream = unsafe {
            *lib.get(b"SherpaOnnxDecodeOnlineStream")
                .map_err(|e| e.to_string())?
        };
        let fn_is_endpoint: FnOnlineStreamIsEndpoint = unsafe {
            *lib.get(b"SherpaOnnxOnlineStreamIsEndpoint")
                .map_err(|e| e.to_string())?
        };
        let fn_reset: FnOnlineStreamReset = unsafe {
            *lib.get(b"SherpaOnnxOnlineStreamReset")
                .map_err(|e| e.to_string())?
        };
        let fn_input_finished: FnOnlineStreamInputFinished = unsafe {
            *lib.get(b"SherpaOnnxOnlineStreamInputFinished")
                .map_err(|e| e.to_string())?
        };
        let fn_get_result: FnGetOnlineStreamResult = unsafe {
            *lib.get(b"SherpaOnnxGetOnlineStreamResult")
                .map_err(|e| e.to_string())?
        };
        let fn_destroy_result: FnDestroyOnlineRecognizerResult = unsafe {
            *lib.get(b"SherpaOnnxDestroyOnlineRecognizerResult")
                .map_err(|e| e.to_string())?
        };

        let c_encoder = CString::new(encoder_path.to_string_lossy().as_bytes())
            .map_err(|e| e.to_string())?;
        let c_decoder = CString::new(decoder_path.to_string_lossy().as_bytes())
            .map_err(|e| e.to_string())?;
        let c_joiner = CString::new(joiner_path.to_string_lossy().as_bytes())
            .map_err(|e| e.to_string())?;
        let c_tokens = CString::new(tokens_path.to_string_lossy().as_bytes())
            .map_err(|e| e.to_string())?;
        let c_provider = CString::new("cpu").unwrap();
        let c_model_type = CString::new("zipformer").unwrap();
        let c_method = CString::new("greedy_search").unwrap();

        let mut config: SherpaOnnxOnlineRecognizerConfig = unsafe { std::mem::zeroed() };
        config.feat_config.sample_rate = 16000;
        config.feat_config.feature_dim = 80;
        config.model_config.transducer.encoder = c_encoder.as_ptr();
        config.model_config.transducer.decoder = c_decoder.as_ptr();
        config.model_config.transducer.joiner = c_joiner.as_ptr();
        config.model_config.tokens = c_tokens.as_ptr();
        config.model_config.num_threads = 2;
        config.model_config.provider = c_provider.as_ptr();
        config.model_config.model_type = c_model_type.as_ptr();
        config.decoding_method = c_method.as_ptr();
        config.enable_endpoint = 1;
        config.rule1_min_trailing_silence = 2.4;
        config.rule2_min_trailing_silence = 0.6;
        config.rule3_min_utterance_length = 12.0;

        let recognizer = unsafe { fn_create_recognizer(&config) };
        if recognizer.is_null() {
            return Err("SherpaOnnxCreateOnlineRecognizer trả về NULL".into());
        }

        let stream = unsafe { fn_create_stream(recognizer) };
        if stream.is_null() {
            unsafe { fn_destroy_recognizer(recognizer) };
            return Err("SherpaOnnxCreateOnlineStream trả về NULL".into());
        }

        Ok(Self {
            _lib: lib,
            recognizer,
            stream,
            fn_destroy_recognizer,
            fn_destroy_stream,
            fn_accept_waveform,
            fn_is_ready,
            fn_decode,
            fn_is_endpoint,
            fn_reset,
            fn_input_finished,
            fn_get_result,
            fn_destroy_result,
        })
    }

    pub fn accept_waveform(&mut self, samples: &[f32]) {
        if !self.stream.is_null() && !samples.is_empty() {
            unsafe {
                (self.fn_accept_waveform)(
                    self.stream,
                    16000,
                    samples.as_ptr(),
                    samples.len() as i32,
                );
            }
        }
    }

    pub fn decode_all_ready(&mut self) {
        if !self.recognizer.is_null() && !self.stream.is_null() {
            unsafe {
                while (self.fn_is_ready)(self.recognizer, self.stream) != 0 {
                    (self.fn_decode)(self.recognizer, self.stream);
                }
            }
        }
    }

    pub fn get_text(&self) -> String {
        if self.recognizer.is_null() || self.stream.is_null() {
            return String::new();
        }
        unsafe {
            let res = (self.fn_get_result)(self.recognizer, self.stream);
            if res.is_null() {
                return String::new();
            }
            let text = if (*res).text.is_null() {
                String::new()
            } else {
                CStr::from_ptr((*res).text).to_string_lossy().to_string()
            };
            (self.fn_destroy_result)(res);
            text
        }
    }

    pub fn is_endpoint(&self) -> bool {
        if self.recognizer.is_null() || self.stream.is_null() {
            false
        } else {
            unsafe { (self.fn_is_endpoint)(self.recognizer, self.stream) != 0 }
        }
    }

    pub fn input_finished(&mut self) {
        if !self.stream.is_null() {
            unsafe { (self.fn_input_finished)(self.stream) };
        }
    }

    pub fn reset(&mut self) {
        if !self.recognizer.is_null() && !self.stream.is_null() {
            unsafe { (self.fn_reset)(self.recognizer, self.stream) };
        }
    }
}

impl Drop for SherpaStreamingZipformer {
    fn drop(&mut self) {
        if !self.stream.is_null() {
            unsafe { (self.fn_destroy_stream)(self.stream) };
            self.stream = std::ptr::null_mut();
        }
        if !self.recognizer.is_null() {
            unsafe { (self.fn_destroy_recognizer)(self.recognizer) };
            self.recognizer = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc as std_mpsc;
    use std::time::Duration;
    use voicetrans_core::error::CoreError;
    use voicetrans_core::nmt::engine::{TextEngine, TranslateMode};
    use voicetrans_core::nmt::translator::{EngineLoader, LangEngineState, NmtTranslator};

    /// Prefixes the text with the language; fails on "boom".
    struct FakeEngine(SourceLang);

    impl TextEngine for FakeEngine {
        fn translate(&mut self, text: &str, mode: TranslateMode) -> Result<String, CoreError> {
            if text == "boom" {
                return Err(CoreError::Inference("boom".into()));
            }
            match mode {
                TranslateMode::Final => Ok(format!("vi[{}]:{text}", self.0.code())),
                TranslateMode::Draft => Ok(format!("draft[{}]:{text}", self.0.code())),
            }
        }
    }

    fn fake_loader() -> EngineLoader {
        Arc::new(|lang| Ok(Box::new(FakeEngine(lang)) as Box<dyn TextEngine>))
    }

    fn recv_translated(rx: &std_mpsc::Receiver<PipelineEvent>) -> (i64, Result<String, String>) {
        loop {
            match rx.recv_timeout(Duration::from_secs(5)).expect("a Translated event") {
                PipelineEvent::Translated { id, result } => return (id, result),
                _ => continue,
            }
        }
    }

    #[test]
    fn worker_translates_in_order_and_reports_errors() {
        let translator = NmtTranslator::new(fake_loader(), Duration::from_secs(60), None);
        let (req_tx, req_rx) = std_mpsc::channel();
        let (ev_tx, ev_rx) = std_mpsc::channel();
        let handle = spawn_translation_worker(translator, req_rx, Drafts::default(), ev_tx, || {});

        req_tx.send((1, "你好".to_string(), SourceLang::Zh)).unwrap();
        req_tx.send((2, "hello".to_string(), SourceLang::En)).unwrap();
        req_tx.send((3, "boom".to_string(), SourceLang::En)).unwrap();

        assert_eq!(recv_translated(&ev_rx), (1, Ok("vi[ZH]:你好".to_string())));
        assert_eq!(recv_translated(&ev_rx), (2, Ok("vi[EN]:hello".to_string())));
        let (id, result) = recv_translated(&ev_rx);
        assert_eq!(id, 3);
        assert!(result.unwrap_err().contains("boom"));

        drop(req_tx);
        handle.join().unwrap();
    }

    #[test]
    fn should_draft_follows_android() {
        // English: 3 words to start, then every 2 new words.
        assert!(!should_draft("hello there", None, SourceLang::En));
        assert!(should_draft("hello there friend", None, SourceLang::En));
        assert!(!should_draft("hello there friend how", Some("hello there friend"), SourceLang::En));
        assert!(should_draft("hello there friend how are", Some("hello there friend"), SourceLang::En));
        // Chinese: 4 characters to start, then every 3 new ones.
        assert!(!should_draft("今天天", None, SourceLang::Zh));
        assert!(should_draft("今天天气", None, SourceLang::Zh));
        assert!(!should_draft("今天天气很好", Some("今天天气"), SourceLang::Zh));
        assert!(should_draft("今天天气非常好", Some("今天天气"), SourceLang::Zh));
        assert!(!should_draft("   ", None, SourceLang::Zh));
    }

    fn recv_draft(rx: &std_mpsc::Receiver<PipelineEvent>) -> String {
        loop {
            match rx.recv_timeout(Duration::from_secs(5)).expect("a DraftTranslated event") {
                PipelineEvent::DraftTranslated(t) => return t,
                _ => continue,
            }
        }
    }

    #[test]
    fn worker_translates_the_latest_draft_in_draft_mode() {
        let translator = NmtTranslator::new(fake_loader(), Duration::from_secs(60), None);
        let (req_tx, req_rx) = std_mpsc::channel::<TranslationRequest>();
        let (ev_tx, ev_rx) = std_mpsc::channel();
        let drafts = Drafts::default();
        let handle = spawn_translation_worker(translator, req_rx, drafts.clone(), ev_tx, || {});

        drafts.offer("今天天气".to_string(), SourceLang::Zh);
        assert_eq!(recv_draft(&ev_rx), "draft[ZH]:今天天气");

        drop(req_tx);
        handle.join().unwrap();
    }

    #[test]
    fn a_final_sentence_discards_its_pending_draft() {
        let translator = NmtTranslator::new(fake_loader(), Duration::from_secs(60), None);
        let drafts = Drafts::default();
        // Offered, then the sentence ends before the worker gets to it: the draft is dropped, never shown.
        drafts.offer("今天天气".to_string(), SourceLang::Zh);
        drafts.end_sentence();
        let (req_tx, req_rx) = std_mpsc::channel::<TranslationRequest>();
        let (ev_tx, ev_rx) = std_mpsc::channel();
        let handle = spawn_translation_worker(translator, req_rx, drafts.clone(), ev_tx, || {});
        req_tx.send((1, "今天天气很好".to_string(), SourceLang::Zh)).unwrap();
        assert_eq!(recv_translated(&ev_rx), (1, Ok("vi[ZH]:今天天气很好".to_string())));
        drop(req_tx);
        handle.join().unwrap();
        assert!(
            !ev_rx.try_iter().any(|e| matches!(e, PipelineEvent::DraftTranslated(_))),
            "no draft after the sentence ended"
        );
    }

    #[test]
    fn worker_reports_a_failed_model_load() {
        let loader: EngineLoader =
            Arc::new(|_| Err(CoreError::ModelFiles("nmt/opus-zh-vi/meta.json: missing".into())));
        let translator = NmtTranslator::new(loader, Duration::from_secs(60), None);
        let (req_tx, req_rx) = std_mpsc::channel();
        let (ev_tx, ev_rx) = std_mpsc::channel();
        let handle = spawn_translation_worker(translator, req_rx, Drafts::default(), ev_tx, || {});
        req_tx.send((7, "你好".to_string(), SourceLang::Zh)).unwrap();
        let (id, result) = recv_translated(&ev_rx);
        assert_eq!(id, 7);
        assert!(result.unwrap_err().contains("meta.json"));
        drop(req_tx);
        handle.join().unwrap();
    }

    /// The ASR thread hands sentences to the worker and goes on: enqueueing never waits for a translation.
    #[test]
    fn enqueue_never_waits_for_a_slow_translation() {
        struct Gate(Arc<Mutex<()>>);
        impl TextEngine for Gate {
            fn translate(&mut self, text: &str, _: TranslateMode) -> Result<String, CoreError> {
                let _wait = self.0.lock().unwrap();
                Ok(text.to_string())
            }
        }
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let g = gate.clone();
        let loader: EngineLoader = Arc::new(move |_| Ok(Box::new(Gate(g.clone())) as Box<dyn TextEngine>));
        let translator = NmtTranslator::new(loader, Duration::from_secs(60), None);
        let (req_tx, req_rx) = std_mpsc::channel();
        let (ev_tx, ev_rx) = std_mpsc::channel();
        let handle = spawn_translation_worker(translator, req_rx, Drafts::default(), ev_tx, || {});

        let start = std::time::Instant::now();
        for id in 0..20 {
            req_tx.send((id, format!("s{id}"), SourceLang::En)).unwrap();
        }
        assert!(start.elapsed() < Duration::from_millis(200));
        assert!(ev_rx.recv_timeout(Duration::from_millis(100)).is_err(), "nothing translated yet");

        drop(held);
        for id in 0..20 {
            assert_eq!(recv_translated(&ev_rx), (id, Ok(format!("s{id}"))));
        }
        drop(req_tx);
        handle.join().unwrap();
    }

    #[test]
    fn loading_listener_reports_the_loading_language() {
        let (ev_tx, ev_rx) = std_mpsc::channel();
        let listener = loading_listener(ev_tx, Arc::new(|| {}));
        let loading = |rx: &std_mpsc::Receiver<PipelineEvent>| match rx.try_recv() {
            Ok(PipelineEvent::LoadingModel(l)) => l,
            other => panic!("expected LoadingModel, got {other:?}"),
        };

        listener(SourceLang::Zh, LangEngineState::Loading);
        assert_eq!(loading(&ev_rx), Some(SourceLang::Zh));
        listener(SourceLang::En, LangEngineState::Loading);
        assert!(loading(&ev_rx).is_some());
        listener(SourceLang::Zh, LangEngineState::Ready);
        assert_eq!(loading(&ev_rx), Some(SourceLang::En), "English is still loading");
        listener(SourceLang::En, LangEngineState::Failed("x".into()));
        assert_eq!(loading(&ev_rx), None);
    }

    /// The desktop's real offline path, headless: ONNX Runtime and the models as the app resolves them
    /// (override with `VOICETRANS_ORT_LIB` / `VOICETRANS_MODELS_DIR`), one Chinese and one English sentence.
    #[test]
    #[ignore = "needs the nmt models and ONNX Runtime (VOICETRANS_MODELS_DIR, VOICETRANS_ORT_LIB)"]
    fn offline_translation_end_to_end() {
        use std::path::PathBuf;
        let models_dir = std::env::var_os("VOICETRANS_MODELS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(model_manager::resolve_models_dir);
        let ort_lib = std::env::var_os("VOICETRANS_ORT_LIB")
            .map(PathBuf::from)
            .unwrap_or_else(|| model_manager::resolve_ort_lib_path(&models_dir));
        eprintln!("models: {}\nORT: {}", models_dir.display(), ort_lib.display());
        assert!(model_manager::missing_nmt_files(&models_dir).is_empty());

        let env = runtime::init(&ort_lib).expect("ONNX Runtime loads");
        let (ev_tx, ev_rx) = std_mpsc::channel();
        let translator = NmtTranslator::new(
            onnx_loader(env, models_dir),
            DEFAULT_IDLE_UNLOAD,
            Some(loading_listener(ev_tx.clone(), Arc::new(|| {}))),
        );
        let (req_tx, req_rx) = std_mpsc::channel();
        let handle = spawn_translation_worker(translator, req_rx, Drafts::default(), ev_tx, || {});
        let sentences = [
            (1, "今天天气很好，我们去公园散步吧。", SourceLang::Zh),
            (2, "The weather is nice today, let's go for a walk in the park.", SourceLang::En),
        ];
        let start = std::time::Instant::now();
        for (id, text, lang) in sentences {
            req_tx.send((id, text.to_string(), lang)).unwrap();
        }
        drop(req_tx);

        let mut loading = Vec::new();
        let mut done = Vec::new();
        while done.len() < sentences.len() {
            match ev_rx.recv_timeout(Duration::from_secs(120)).expect("an event") {
                PipelineEvent::LoadingModel(l) => loading.push(l),
                PipelineEvent::Translated { id, result } => {
                    let text = result.expect("translates");
                    eprintln!("[{id}] {:?} -> {text} ({:?})", sentences[id as usize - 1].1, start.elapsed());
                    assert!(!text.trim().is_empty());
                    done.push(id);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(done, vec![1, 2]);
        assert!(loading.contains(&Some(SourceLang::Zh)) && loading.contains(&Some(SourceLang::En)));
        handle.join().unwrap();
    }

    #[test]
    fn utterance_ids_never_repeat_across_sessions() {
        // Two sessions (threads) drawing ids at the same time, then a later one.
        let draw = || std::thread::spawn(|| (0..1000).map(|_| next_utterance_id()).collect::<Vec<_>>());
        let (a, b) = (draw(), draw());
        let mut ids: Vec<i64> = a.join().unwrap().into_iter().chain(b.join().unwrap()).collect();
        let later = next_utterance_id();
        assert!(ids.iter().all(|&id| id < later && id >= 1));
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 2000, "an id was handed out twice");
    }

    #[test]
    fn no_network_translation_code() {
        let src = include_str!("pipeline.rs");
        // Built with concat! so this test's own text does not match.
        for needle in [
            concat!("google", "apis"),
            concat!("ureq", "::"),
            concat!("native", "_tls"),
            concat!("https", "://"),
        ] {
            assert!(!src.contains(needle), "pipeline.rs still contains {needle:?}");
        }
    }
}
