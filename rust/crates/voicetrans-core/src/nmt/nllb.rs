//! NLLB SentencePiece BPE tokenizer (port of `NllbTokenizer.kt`).
//!
//! With `kept_ids` the published model keeps only part of NLLB's 256k vocabulary: model id = line number, the value is
//! the original Hugging Face id. Text is encoded with the full SentencePiece model, then each original id is mapped
//! to its model id; a piece outside the kept vocabulary is split greedily into the longest kept pieces, or `unk`.

use std::collections::HashMap;

use crate::error::CoreError;

use super::meta::NmtMeta;
use super::spm::SentencePieceModel;
use super::tokenizer::{normalize, SubwordTokenizer};

const DEFAULT_SRC_LANG: i64 = 256047; // eng_Latn in the original vocabulary

pub struct NllbTokenizer {
    sp: SentencePieceModel,
    prefix: i64,
    eos: i64,
    unk: i64,
    /// Model id -> original HF id (None: the model uses the original ids).
    kept: Option<Vec<i64>>,
    old_to_new: Option<HashMap<i64, i64>>,
    kept_pieces: HashMap<String, i64>,
    max_kept_piece_len: usize,
    space_token_id: i64,
}

impl NllbTokenizer {
    pub fn new(spm: &[u8], meta: &NmtMeta, kept_ids: Option<Vec<i64>>) -> Result<Self, CoreError> {
        let sp = SentencePieceModel::load(spm)?;
        let prefix = meta.src_lang_token.unwrap_or(DEFAULT_SRC_LANG);
        // A trimmed model's language-token ids are below the kept vocabulary size; an untrimmed model's are not, so a
        // kept_ids.txt left beside an untrimmed model is ignored.
        let kept = kept_ids.filter(|k| prefix < k.len() as i64);
        let old_to_new = kept.as_ref().map(|k| k.iter().enumerate().map(|(i, &o)| (o, i as i64)).collect());
        let mut tok = NllbTokenizer {
            sp,
            prefix,
            eos: meta.eos,
            unk: meta.unk,
            kept,
            old_to_new,
            kept_pieces: HashMap::new(),
            max_kept_piece_len: 0,
            space_token_id: 0,
        };
        if let Some(k) = tok.kept.clone() {
            for (i, &o) in k.iter().enumerate() {
                if let Some(p) = tok.piece_of(o) {
                    tok.kept_pieces.insert(p.to_string(), i as i64);
                }
            }
            tok.max_kept_piece_len =
                tok.kept_pieces.keys().map(|p| p.encode_utf16().count()).max().unwrap_or(0);
        }
        let space_hf = tok.sp.piece_to_index.get("\u{2581}").map(|&i| i as i64 + 1).unwrap_or(248059);
        tok.space_token_id = tok.to_model_ids(space_hf)[0];
        Ok(tok)
    }

    /// Parses kept_ids.txt: one original HF id per line.
    pub fn read_kept_ids(text: &str) -> Vec<i64> {
        text.lines().filter_map(|l| l.trim().parse().ok()).collect()
    }

    /// SentencePiece text of an original HF id (fairseq offset: HF id = SentencePiece index + 1).
    fn piece_of(&self, hf_id: i64) -> Option<&str> {
        if (0..=3).contains(&hf_id) || hf_id >= 256000 {
            return None;
        }
        let idx = usize::try_from(hf_id - 1).ok()?;
        self.sp.pieces.get(idx).map(String::as_str)
    }

    /// Original HF id -> model ids: itself, its kept id, or the longest kept pieces it splits into.
    fn to_model_ids(&self, hf_id: i64) -> Vec<i64> {
        let Some(map) = &self.old_to_new else { return vec![hf_id] };
        if let Some(&m) = map.get(&hf_id) {
            return vec![m];
        }
        let Some(piece) = self.piece_of(hf_id) else { return vec![self.unk] };
        let chars: Vec<char> = piece.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            let mut j = chars.len().min(i + self.max_kept_piece_len);
            let mut found = None;
            while j > i {
                let sub: String = chars[i..j].iter().collect();
                if let Some(&id) = self.kept_pieces.get(&sub) {
                    found = Some(id);
                    break;
                }
                j -= 1;
            }
            match found {
                Some(id) => {
                    out.push(id);
                    i = j;
                }
                None => {
                    out.push(self.unk);
                    i += 1;
                }
            }
        }
        out
    }
}

impl SubwordTokenizer for NllbTokenizer {
    fn encode(&self, text: &str) -> Vec<i64> {
        if text.is_empty() {
            return vec![self.prefix, self.eos];
        }
        if text.chars().all(char::is_whitespace) {
            return vec![self.prefix, self.space_token_id, self.eos];
        }
        let norm = normalize(text);
        let mut symbols: Vec<String> = norm.chars().map(String::from).collect();

        // BPE merges: repeatedly merge the adjacent pair whose merged piece has the highest score.
        while symbols.len() >= 2 {
            let mut best: Option<(usize, f32, String)> = None;
            for i in 0..symbols.len() - 1 {
                let pair = format!("{}{}", symbols[i], symbols[i + 1]);
                if let Some(&idx) = self.sp.piece_to_index.get(&pair) {
                    let score = self.sp.scores[idx];
                    if best.as_ref().map_or(score > f32::NEG_INFINITY, |b| score > b.1) {
                        best = Some((i, score, pair));
                    }
                }
            }
            let Some((i, _, merged)) = best else { break };
            symbols[i] = merged;
            symbols.remove(i + 1);
        }

        let mut out = Vec::with_capacity(symbols.len() + 2);
        out.push(self.prefix);
        for s in &symbols {
            let hf_id = match self.sp.piece_to_index.get(s) {
                Some(&0) => 3,
                Some(&1) => 0,
                Some(&2) => 2,
                Some(&idx) => idx as i64 + 1,
                None => self.unk,
            };
            out.extend(self.to_model_ids(hf_id));
        }
        out.push(self.eos);
        out
    }

    fn decode(&self, ids: &[i64]) -> String {
        let mut sb = String::new();
        for &id in ids {
            let hf_id = match &self.kept {
                Some(k) => match usize::try_from(id).ok().and_then(|i| k.get(i)) {
                    Some(&h) => h,
                    None => continue,
                },
                None => id,
            };
            if (0..=3).contains(&hf_id) || hf_id >= 256000 {
                continue;
            }
            if let Some(p) = self.piece_of(hf_id) {
                sb.push_str(p);
            }
        }
        sb.replace('\u{2581}', " ").trim_matches(|c: char| c <= ' ').to_string()
    }
}
