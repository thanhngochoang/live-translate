mod common;

use serde::Deserialize;
use voicetrans_core::nmt::marian::MarianTokenizer;
use voicetrans_core::nmt::nllb::NllbTokenizer;
use voicetrans_core::nmt::tokenizer::SubwordTokenizer;
use voicetrans_core::nmt::NmtMeta;

#[derive(Deserialize)]
struct Entry {
    text: String,
    ids: Vec<i64>,
}

#[derive(Deserialize)]
struct GoldenSet {
    encode: Vec<Entry>,
    decode: Vec<Entry>,
}

fn goldens(model: &str) -> GoldenSet {
    let p = common::repo_root().join(format!("app/src/test/resources/nmt/tokenizer-{model}.json"));
    serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())))
        .expect("golden json")
}

fn read_text(rel: &str) -> String {
    String::from_utf8(common::read_model(rel)).expect("utf8")
}

fn nllb_meta() -> NmtMeta {
    NmtMeta::parse(&read_text("nmt/nllb-600m/meta.json")).unwrap()
}

fn nllb() -> NllbTokenizer {
    let kept = std::fs::read_to_string(common::models_dir().join("nmt/nllb-600m/kept_ids.txt"))
        .ok()
        .map(|t| NllbTokenizer::read_kept_ids(&t));
    NllbTokenizer::new(&common::read_model("nmt/nllb-600m/sentencepiece.bpe.model"), &nllb_meta(), kept).unwrap()
}

fn marian() -> MarianTokenizer {
    MarianTokenizer::new(
        &common::read_model("nmt/opus-zh-vi/source.spm"),
        &common::read_model("nmt/opus-zh-vi/target.spm"),
        &read_text("nmt/opus-zh-vi/vocab.json"),
        &NmtMeta::parse(&read_text("nmt/opus-zh-vi/meta.json")).unwrap(),
    )
    .unwrap()
}

fn check_encode(t: &dyn SubwordTokenizer, set: &GoldenSet) {
    assert!(!set.encode.is_empty());
    for e in &set.encode {
        assert_eq!(t.encode(&e.text), e.ids, "encode {:?}", e.text);
    }
}

fn check_decode(t: &dyn SubwordTokenizer, set: &GoldenSet) {
    assert!(!set.decode.is_empty());
    for e in &set.decode {
        assert_eq!(t.decode(&e.ids), e.text, "decode ids {:?}", e.ids);
    }
}

#[test]
fn nllb_encode_matches_hf() {
    check_encode(&nllb(), &goldens("nllb-600m"));
}

#[test]
fn nllb_decode_matches_hf() {
    check_decode(&nllb(), &goldens("nllb-600m"));
}

#[test]
fn marian_encode_matches_hf() {
    check_encode(&marian(), &goldens("opus-zh-vi"));
}

#[test]
fn marian_decode_matches_hf() {
    check_decode(&marian(), &goldens("opus-zh-vi"));
}

#[test]
fn nllb_ignores_stale_kept_ids() {
    let kept_path = common::models_dir().join("nmt/nllb-600m/kept_ids.txt");
    let Ok(kept_text) = std::fs::read_to_string(&kept_path) else {
        eprintln!("skipped: needs the trimmed model's kept_ids.txt");
        return;
    };
    let kept = NllbTokenizer::read_kept_ids(&kept_text);
    let mut meta = nllb_meta();
    meta.src_lang_token = Some(256047);
    meta.forced_bos = Some(256193);
    let spm = common::read_model("nmt/nllb-600m/sentencepiece.bpe.model");
    let plain = NllbTokenizer::new(&spm, &meta, None).unwrap();
    let stale = NllbTokenizer::new(&spm, &meta, Some(kept)).unwrap();
    let text = "The weather is lovely today.";
    assert_eq!(plain.encode(text), stale.encode(text));
    assert_eq!(stale.encode(text)[0], 256047);
}
