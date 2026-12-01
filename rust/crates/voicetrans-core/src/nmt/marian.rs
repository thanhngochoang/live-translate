//! Marian (OPUS-MT) tokenizer: SentencePiece unigram segmentation of the source side, ids from vocab.json
//! (port of `MarianTokenizer.kt`).

use std::collections::HashMap;

use crate::error::CoreError;

use super::meta::NmtMeta;
use super::spm::SentencePieceModel;
use super::tokenizer::{normalize, SubwordTokenizer};

const MAX_PIECE_CHARS: usize = 32;

pub struct MarianTokenizer {
    src_sp: SentencePieceModel,
    vocab: HashMap<String, i64>,
    id_to_piece: HashMap<i64, String>,
    eos: i64,
    unk: i64,
    pad: i64,
}

impl MarianTokenizer {
    /// `target_spm` is accepted for interface parity with the Kotlin port and is not used.
    pub fn new(source_spm: &[u8], _target_spm: &[u8], vocab_json: &str, meta: &NmtMeta) -> Result<Self, CoreError> {
        let src_sp = SentencePieceModel::load(source_spm)?;
        let vocab: HashMap<String, i64> = serde_json::from_str(vocab_json)
            .map_err(|e| CoreError::ModelFiles(format!("vocab.json: {e}")))?;
        let id_to_piece = vocab.iter().map(|(k, &v)| (v, k.clone())).collect();
        Ok(MarianTokenizer { src_sp, vocab, id_to_piece, eos: meta.eos, unk: meta.unk, pad: meta.pad })
    }
}

impl SubwordTokenizer for MarianTokenizer {
    fn encode(&self, text: &str) -> Vec<i64> {
        if text.chars().all(char::is_whitespace) {
            return vec![self.eos];
        }
        let chars: Vec<char> = normalize(text).chars().collect();
        let n = chars.len();
        let mut dp = vec![f32::NEG_INFINITY; n + 1];
        let mut best_prev = vec![usize::MAX; n + 1];
        dp[0] = 0.0;

        for i in 0..n {
            if dp[i] == f32::NEG_INFINITY {
                continue;
            }
            let max_end = n.min(i + MAX_PIECE_CHARS);
            let mut sub = String::new();
            for end in (i + 1)..=max_end {
                sub.push(chars[end - 1]);
                if let Some(&idx) = self.src_sp.piece_to_index.get(&sub) {
                    let score = dp[i] + self.src_sp.scores[idx];
                    if score > dp[end] {
                        dp[end] = score;
                        best_prev[end] = i;
                    }
                }
            }
            // Fallback for a single character not in the piece vocabulary.
            if dp[i + 1] == f32::NEG_INFINITY {
                dp[i + 1] = dp[i] - 10000.0;
                best_prev[i + 1] = i;
            }
        }

        let mut pieces = Vec::new();
        let mut cur = n;
        while cur > 0 {
            let prev = best_prev[cur];
            pieces.push(chars[prev..cur].iter().collect::<String>());
            cur = prev;
        }
        pieces.reverse();

        let unk_id = self.vocab.get("<unk>").copied().unwrap_or(self.unk);
        let mut out: Vec<i64> = pieces.iter().map(|p| self.vocab.get(p).copied().unwrap_or(unk_id)).collect();
        out.push(self.eos);
        out
    }

    fn decode(&self, ids: &[i64]) -> String {
        let mut sb = String::new();
        for &id in ids {
            if id == self.eos || id == self.unk || id == self.pad {
                continue;
            }
            if let Some(p) = self.id_to_piece.get(&id) {
                sb.push_str(p);
            }
        }
        sb.replace('\u{2581}', " ").trim_matches(|c: char| c <= ' ').to_string()
    }
}
