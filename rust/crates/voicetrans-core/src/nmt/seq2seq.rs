//! Encoder + merged decoder (with KV cache) run through ONNX Runtime (port of `Seq2SeqEngine.kt`).
//!
//! The encoder runs once per sentence. The merged decoder (`decoder_model_merged.onnx`, Hugging Face Optimum export)
//! takes `use_cache_branch = false` and dummy one-position past tensors on the first step, then its own `present.*`
//! outputs: the self-attention cache is reordered each step by the parent beam of every hypothesis, and the
//! cross-attention cache is captured once, from the first step, and repeated for each beam.

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use ort::environment::Environment;
use ort::session::{Session, SessionInputValue, SessionOutputs};
use ort::value::Tensor;

use crate::error::CoreError;

use super::beam::{beam_search, StepScorer};
use super::meta::NmtMeta;

pub const ENCODER_FILE: &str = "encoder_model.onnx";
pub const DECODER_FILE: &str = "decoder_model_merged.onnx";

pub struct Seq2SeqEngine {
    encoder: Session,
    decoder: Session,
    meta: NmtMeta,
}

impl Seq2SeqEngine {
    /// Opens `encoder_model.onnx` and `decoder_model_merged.onnx` in `dir`.
    pub fn load(
        env: &Arc<Environment>,
        dir: &Path,
        meta: NmtMeta,
        intra_threads: usize,
    ) -> Result<Self, CoreError> {
        let encoder = open_session(env, &dir.join(ENCODER_FILE), intra_threads)?;
        let decoder = open_session(env, &dir.join(DECODER_FILE), intra_threads)?;
        Ok(Seq2SeqEngine {
            encoder,
            decoder,
            meta,
        })
    }

    pub fn meta(&self) -> &NmtMeta {
        &self.meta
    }

    /// Translates encoder input ids into output ids (ending with eos when the model emitted it).
    pub fn generate(
        &mut self,
        input: &[i64],
        beams: usize,
        max_new_tokens: usize,
    ) -> Result<Vec<i64>, CoreError> {
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let (enc_hidden, hidden_dim) = self.encode(input)?;
        let mut scorer = DecoderScorer {
            decoder: &mut self.decoder,
            meta: &self.meta,
            enc_hidden: &enc_hidden,
            enc_len: input.len(),
            hidden_dim,
            first: true,
            prev_beams: Vec::new(),
            self_k: Vec::new(),
            self_v: Vec::new(),
            self_len: 0,
            cross_k: Vec::new(),
            cross_v: Vec::new(),
            cross_tensors: None,
        };
        beam_search(&mut scorer, &self.meta, beams, max_new_tokens)
    }

    /// Runs the encoder; returns `last_hidden_state` (batch 1) and its hidden size.
    fn encode(&mut self, input: &[i64]) -> Result<(Vec<f32>, usize), CoreError> {
        let n = input.len();
        let ids = Tensor::from_array(([1usize, n], input.to_vec())).map_err(inference)?;
        let mask = Tensor::from_array(([1usize, n], vec![1i64; n])).map_err(inference)?;
        let outputs = self
            .encoder
            .run(ort::inputs!["input_ids" => ids, "attention_mask" => mask])
            .map_err(inference)?;
        let (shape, data) = extract(&outputs, "last_hidden_state")?;
        if shape.len() != 3 || shape[0] != 1 || shape[1] != n as i64 || shape[2] <= 0 {
            return Err(CoreError::Inference(format!(
                "last_hidden_state has shape {shape:?}, expected [1, {n}, H]"
            )));
        }
        let hidden = shape[2] as usize;
        if data.len() != n * hidden {
            return Err(CoreError::Inference(format!(
                "last_hidden_state has {} values for {shape:?}",
                data.len()
            )));
        }
        Ok((data.to_vec(), hidden))
    }
}

fn open_session(
    env: &Arc<Environment>,
    path: &Path,
    intra_threads: usize,
) -> Result<Session, CoreError> {
    if !path.is_file() {
        return Err(CoreError::ModelFiles(format!("missing {}", path.display())));
    }
    let runtime = |e: ort::Error| CoreError::Runtime(format!("{}: {e}", path.display()));
    Session::builder(env)
        .map_err(runtime)?
        .with_intra_threads(intra_threads)
        .map_err(|e| runtime(e.into()))?
        .commit_from_file(path)
        .map_err(runtime)
}

fn inference(e: impl std::fmt::Display) -> CoreError {
    CoreError::Inference(e.to_string())
}

/// Shape and values of a float output.
fn extract<'a>(
    outputs: &'a SessionOutputs<'_>,
    name: &str,
) -> Result<(Vec<i64>, &'a [f32]), CoreError> {
    let value = outputs
        .get(name)
        .ok_or_else(|| CoreError::Inference(format!("decoder output {name} missing")))?;
    let (shape, data) = value
        .try_extract_tensor::<f32>()
        .map_err(|e| CoreError::Inference(format!("{name}: {e}")))?;
    Ok((shape.to_vec(), data))
}

/// Checks a `[batch, heads, len, head_dim]` cache tensor and returns `len`.
fn cache_len(
    name: &str,
    shape: &[i64],
    len: usize,
    batch: usize,
    meta: &NmtMeta,
) -> Result<usize, CoreError> {
    let ok = shape.len() == 4
        && shape[0] == batch as i64
        && shape[1] == meta.num_heads as i64
        && shape[3] == meta.head_dim as i64
        && shape[2] >= 0
        && len == batch * meta.num_heads * shape[2] as usize * meta.head_dim;
    if !ok {
        return Err(CoreError::Inference(format!(
            "{name} has shape {shape:?} ({len} values), expected [{batch}, {}, L, {}]",
            meta.num_heads, meta.head_dim
        )));
    }
    Ok(shape[2] as usize)
}

/// Per layer, the cross-attention key and value repeated for a batch size.
type CrossTensors = Vec<(Tensor<f32>, Tensor<f32>)>;

/// Decoder state for one `generate` call.
struct DecoderScorer<'a> {
    decoder: &'a mut Session,
    meta: &'a NmtMeta,
    enc_hidden: &'a [f32],
    enc_len: usize,
    hidden_dim: usize,
    first: bool,
    /// The beams of the previous step, in the batch order of the cached self-attention tensors.
    prev_beams: Vec<Vec<i64>>,
    /// Per layer, `[prev_beams.len(), heads, self_len, head_dim]`.
    self_k: Vec<Vec<f32>>,
    self_v: Vec<Vec<f32>>,
    self_len: usize,
    /// Per layer, batch 1: `[1, heads, enc_len, head_dim]`.
    cross_k: Vec<Vec<f32>>,
    cross_v: Vec<Vec<f32>>,
    /// The cross-attention cache repeated for a batch size, reused while the beam count stays the same.
    cross_tensors: Option<(usize, CrossTensors)>,
}

impl DecoderScorer<'_> {
    /// Parent beam (index into `prev_beams`) of each hypothesis, found by its prefix.
    fn parents(&self, beam_tokens: &[Vec<i64>]) -> Vec<usize> {
        if self.prev_beams.len() == 1 {
            return vec![0; beam_tokens.len()];
        }
        beam_tokens
            .iter()
            .map(|t| {
                let prefix = &t[..t.len().saturating_sub(1)];
                self.prev_beams
                    .iter()
                    .position(|p| p.as_slice() == prefix)
                    .unwrap_or(0)
            })
            .collect()
    }

    fn ensure_cross_tensors(&mut self, batch: usize) -> Result<(), CoreError> {
        if matches!(&self.cross_tensors, Some((b, _)) if *b == batch) {
            return Ok(());
        }
        let (h, d) = (self.meta.num_heads, self.meta.head_dim);
        let repeat = |one: &[f32]| -> Vec<f32> {
            let mut out = Vec::with_capacity(one.len() * batch);
            for _ in 0..batch {
                out.extend_from_slice(one);
            }
            out
        };
        let mut layers = Vec::with_capacity(self.meta.num_layers);
        for (k, v) in self.cross_k.iter().zip(self.cross_v.iter()) {
            let shape = [batch, h, self.enc_len, d];
            let kt = Tensor::from_array((shape, repeat(k))).map_err(inference)?;
            let vt = Tensor::from_array((shape, repeat(v))).map_err(inference)?;
            layers.push((kt, vt));
        }
        self.cross_tensors = Some((batch, layers));
        Ok(())
    }
}

impl StepScorer for DecoderScorer<'_> {
    fn log_probs(&mut self, beam_tokens: &[Vec<i64>]) -> Result<Vec<Vec<f32>>, CoreError> {
        let batch = beam_tokens.len();
        if batch == 0 {
            return Err(CoreError::Internal("decoder step with no beams".into()));
        }
        let meta = self.meta;
        let (layers, heads, head_dim) = (meta.num_layers, meta.num_heads, meta.head_dim);
        let enc_len = self.enc_len;

        let last_ids = beam_tokens
            .iter()
            .map(|t| t.last().copied())
            .collect::<Option<Vec<i64>>>()
            .ok_or_else(|| CoreError::Internal("empty beam".into()))?;

        let mut enc_hidden = Vec::with_capacity(batch * self.enc_hidden.len());
        for _ in 0..batch {
            enc_hidden.extend_from_slice(self.enc_hidden);
        }

        let mut inputs: Vec<(Cow<'static, str>, SessionInputValue<'_>)> =
            Vec::with_capacity(4 + 4 * layers);
        inputs.push((
            "input_ids".into(),
            Tensor::from_array(([batch, 1], last_ids))
                .map_err(inference)?
                .into(),
        ));
        inputs.push((
            "encoder_attention_mask".into(),
            Tensor::from_array(([batch, enc_len], vec![1i64; batch * enc_len]))
                .map_err(inference)?
                .into(),
        ));
        inputs.push((
            "encoder_hidden_states".into(),
            Tensor::from_array(([batch, enc_len, self.hidden_dim], enc_hidden))
                .map_err(inference)?
                .into(),
        ));
        inputs.push((
            "use_cache_branch".into(),
            Tensor::from_array(([1usize], vec![!self.first]))
                .map_err(inference)?
                .into(),
        ));

        if self.first {
            let dummy = vec![0f32; heads * head_dim];
            for name in &meta.past_input_names {
                let t = Tensor::from_array(([1usize, heads, 1, head_dim], dummy.clone()))
                    .map_err(inference)?;
                inputs.push((Cow::Owned(name.clone()), t.into()));
            }
        } else {
            let parents = self.parents(beam_tokens);
            let stride = heads * self.self_len * head_dim;
            let gather = |old: &[f32]| -> Vec<f32> {
                let mut out = Vec::with_capacity(batch * stride);
                for &p in &parents {
                    out.extend_from_slice(&old[p * stride..(p + 1) * stride]);
                }
                out
            };
            let shape = [batch, heads, self.self_len, head_dim];
            for l in 0..layers {
                let k = Tensor::from_array((shape, gather(&self.self_k[l]))).map_err(inference)?;
                let v = Tensor::from_array((shape, gather(&self.self_v[l]))).map_err(inference)?;
                inputs.push((format!("past_key_values.{l}.decoder.key").into(), k.into()));
                inputs.push((
                    format!("past_key_values.{l}.decoder.value").into(),
                    v.into(),
                ));
            }
            self.ensure_cross_tensors(batch)?;
            let Some((_, cross)) = &self.cross_tensors else {
                return Err(CoreError::Internal("cross-attention cache missing".into()));
            };
            for (l, (k, v)) in cross.iter().enumerate() {
                inputs.push((format!("past_key_values.{l}.encoder.key").into(), k.into()));
                inputs.push((
                    format!("past_key_values.{l}.encoder.value").into(),
                    v.into(),
                ));
            }
        }

        let outputs = self.decoder.run(inputs).map_err(inference)?;

        let (_, logits) = extract(&outputs, "logits")?;
        if logits.is_empty() || logits.len() % batch != 0 {
            return Err(CoreError::Inference(format!(
                "logits has {} values for {batch} beams",
                logits.len()
            )));
        }
        let vocab = logits.len() / batch;
        let rows: Vec<Vec<f32>> = logits.chunks_exact(vocab).map(<[f32]>::to_vec).collect();

        let mut self_k = Vec::with_capacity(layers);
        let mut self_v = Vec::with_capacity(layers);
        let mut new_len = None;
        for l in 0..layers {
            for (part, dst) in [("key", &mut self_k), ("value", &mut self_v)] {
                let name = format!("present.{l}.decoder.{part}");
                let (shape, data) = extract(&outputs, &name)?;
                let len = cache_len(&name, &shape, data.len(), batch, meta)?;
                if *new_len.get_or_insert(len) != len {
                    return Err(CoreError::Inference(format!(
                        "{name} has length {len}, other layers {new_len:?}"
                    )));
                }
                dst.push(data.to_vec());
            }
        }
        if self.first {
            if batch != 1 {
                return Err(CoreError::Internal(format!(
                    "first decoder step with {batch} beams"
                )));
            }
            for l in 0..layers {
                for (part, dst) in [("key", &mut self.cross_k), ("value", &mut self.cross_v)] {
                    let name = format!("present.{l}.encoder.{part}");
                    let (shape, data) = extract(&outputs, &name)?;
                    let len = cache_len(&name, &shape, data.len(), 1, meta)?;
                    if len != enc_len {
                        return Err(CoreError::Inference(format!(
                            "{name} has length {len}, encoder {enc_len}"
                        )));
                    }
                    dst.push(data.to_vec());
                }
            }
        }
        drop(outputs);

        self.self_k = self_k;
        self.self_v = self_v;
        self.self_len = new_len.unwrap_or(0);
        self.prev_beams = beam_tokens.to_vec();
        self.first = false;
        Ok(rows)
    }
}
