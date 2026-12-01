//! `meta.json` that ships next to each exported NMT model.

use serde::Deserialize;

use crate::error::CoreError;

fn eos() -> i64 { 0 }
fn pad() -> i64 { 1 }
fn unk() -> i64 { 3 }
fn decoder_start() -> i64 { 2 }
fn length_penalty() -> f32 { 1.0 }
fn yes() -> bool { true }
fn layers() -> usize { 6 }
fn heads() -> usize { 8 }
fn head_dim() -> usize { 64 }

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NmtMeta {
    pub model: String,
    #[serde(default = "eos")]
    pub eos: i64,
    #[serde(default = "pad")]
    pub pad: i64,
    #[serde(default = "unk")]
    pub unk: i64,
    #[serde(default = "decoder_start")]
    pub decoder_start: i64,
    #[serde(default)]
    pub forced_bos: Option<i64>,
    #[serde(default)]
    pub src_lang_token: Option<i64>,
    #[serde(default)]
    pub bad_words: Vec<Vec<i64>>,
    #[serde(default)]
    pub forced_eos_at_max: bool,
    #[serde(default = "length_penalty")]
    pub length_penalty: f32,
    #[serde(default = "yes")]
    pub early_stopping: bool,
    #[serde(default = "layers")]
    pub num_layers: usize,
    #[serde(default = "heads")]
    pub num_heads: usize,
    #[serde(default = "head_dim")]
    pub head_dim: usize,
    #[serde(default)]
    pub past_input_names: Vec<String>,
}

impl NmtMeta {
    pub fn parse(json: &str) -> Result<Self, CoreError> {
        serde_json::from_str(json).map_err(|e| CoreError::ModelFiles(format!("meta.json: {e}")))
    }
}
