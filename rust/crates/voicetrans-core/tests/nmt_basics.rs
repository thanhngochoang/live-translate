mod common;

use voicetrans_core::nmt::{NmtMeta, SentencePieceModel};

#[test]
fn meta_defaults_match_kotlin() {
    let m = NmtMeta::parse(r#"{"model":"x"}"#).unwrap();
    assert_eq!(m.model, "x");
    assert_eq!((m.eos, m.pad, m.unk, m.decoder_start), (0, 1, 3, 2));
    assert_eq!(m.forced_bos, None);
    assert_eq!(m.src_lang_token, None);
    assert!(m.bad_words.is_empty());
    assert!(!m.forced_eos_at_max);
    assert_eq!(m.length_penalty, 1.0);
    assert!(m.early_stopping);
    assert_eq!((m.num_layers, m.num_heads, m.head_dim), (6, 8, 64));
    assert!(m.past_input_names.is_empty());
}

#[test]
fn meta_rejects_missing_model() {
    assert!(NmtMeta::parse("{}").is_err());
}

#[test]
fn meta_parses_published_nllb() {
    let bytes = common::read_model("nmt/nllb-600m/meta.json");
    let m = NmtMeta::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
    assert_eq!(m.model, "nllb-600m");
    assert_eq!(m.eos, 2);
    assert_eq!(m.past_input_names.len(), 4 * m.num_layers);
}

#[test]
fn spm_loads_nllb_pieces() {
    let spm = SentencePieceModel::load(&common::read_model("nmt/nllb-600m/sentencepiece.bpe.model")).unwrap();
    assert!(spm.pieces.len() > 200_000, "{}", spm.pieces.len());
    assert_eq!(spm.pieces.len(), spm.scores.len());
    assert!(spm.piece_to_index.contains_key("▁"));
}

#[test]
fn spm_loads_opus_source() {
    let spm = SentencePieceModel::load(&common::read_model("nmt/opus-zh-vi/source.spm")).unwrap();
    assert!(spm.pieces.len() > 10_000, "{}", spm.pieces.len());
}
