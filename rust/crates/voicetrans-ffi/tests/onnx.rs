//! The FFI translator with the real ONNX engines. Needs `VOICETRANS_ORT_LIB` and the models
//! (`scripts/fetch-models.sh`, or `VOICETRANS_MODELS_DIR`):
//! `cargo test -p voicetrans-ffi --test onnx -- --ignored`.

use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;

use voicetrans_ffi::{
    init_runtime, EngineStateListener, FfiLangState, FfiSourceLang, FfiTranslateMode, FfiTranslator,
};

struct ChannelListener(Mutex<Sender<(FfiSourceLang, FfiLangState)>>);

impl EngineStateListener for ChannelListener {
    fn on_state(&self, lang: FfiSourceLang, state: FfiLangState) {
        let _ = self.0.lock().unwrap().send((lang, state));
    }
}

fn models_dir() -> PathBuf {
    std::env::var_os("VOICETRANS_MODELS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../build/models"))
}

#[test]
#[ignore = "needs VOICETRANS_ORT_LIB and the NMT models"]
fn translates_english_and_chinese() {
    let ort = std::env::var("VOICETRANS_ORT_LIB").expect("VOICETRANS_ORT_LIB");
    init_runtime(ort).unwrap();
    let (tx, rx) = mpsc::channel();
    let translator = FfiTranslator::new(
        models_dir().to_string_lossy().into_owned(),
        120_000,
        Box::new(ChannelListener(Mutex::new(tx))),
    )
    .unwrap();

    let en = translator
        .translate(
            "Good morning, how are you?".into(),
            FfiSourceLang::En,
            FfiTranslateMode::Final,
        )
        .unwrap();
    let zh = translator
        .translate(
            "今天天气很好。".into(),
            FfiSourceLang::Zh,
            FfiTranslateMode::Draft,
        )
        .unwrap();
    println!("EN → {en}\nZH → {zh}");
    assert!(
        !en.trim().is_empty() && !en.contains("Good morning"),
        "{en}"
    );
    assert!(!zh.trim().is_empty() && !zh.contains('今'), "{zh}");

    translator.close();
    let states: Vec<_> = rx.iter().collect();
    for lang in [FfiSourceLang::En, FfiSourceLang::Zh] {
        let mine: Vec<_> = states
            .iter()
            .filter(|(l, _)| *l == lang)
            .map(|(_, s)| s.clone())
            .collect();
        assert_eq!(
            mine,
            [
                FfiLangState::Loading,
                FfiLangState::Ready,
                FfiLangState::Unloaded
            ],
            "{lang:?}"
        );
    }
}
