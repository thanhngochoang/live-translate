//! Beam search over decoder log-probabilities (port of `BeamSearch.kt`).
//!
//! Greedy when `beams <= 1`. Otherwise each step expands every active hypothesis with its top `2 * beams` tokens,
//! scores them with the Hugging Face length penalty (`sum_log_probs / gen_len ^ length_penalty`), moves those ending
//! in eos to the finished list (best `beams` kept) and keeps the best `beams` others active.

use crate::error::CoreError;

use super::meta::NmtMeta;

/// Scores the next token for each beam.
pub trait StepScorer {
    /// `beam_tokens[b]` is beam `b`'s tokens so far, starting with the decoder start token. Returns one row of raw
    /// logits (or log-probabilities) over the vocabulary per beam, in the same order.
    fn log_probs(&mut self, beam_tokens: &[Vec<i64>]) -> Result<Vec<Vec<f32>>, CoreError>;
}

struct Hypothesis {
    tokens: Vec<i64>,
    sum_log_probs: f32,
    score: f32,
}

/// Generates up to `max_new_tokens` tokens after `meta.decoder_start`; the result excludes the start token and ends
/// with eos when the model emitted it.
pub fn beam_search(
    scorer: &mut dyn StepScorer,
    meta: &NmtMeta,
    beams: usize,
    max_new_tokens: usize,
) -> Result<Vec<i64>, CoreError> {
    if beams <= 1 {
        return greedy_search(scorer, meta, max_new_tokens);
    }

    let mut active = vec![Hypothesis {
        tokens: vec![meta.decoder_start],
        sum_log_probs: 0.0,
        score: 0.0,
    }];
    let mut finished: Vec<Hypothesis> = Vec::new();

    for step in 1..=max_new_tokens {
        let beam_tokens: Vec<Vec<i64>> = active.iter().map(|h| h.tokens.clone()).collect();
        let rows = scorer.log_probs(&beam_tokens)?;
        check_rows(&rows, active.len())?;

        let mut candidates = Vec::with_capacity(active.len() * 2 * beams);
        for (hyp, row) in active.iter().zip(rows.iter()) {
            let mut log_probs = log_softmax(row);
            let vocab = log_probs.len();

            if step == 1 {
                if let Some(forced) = meta.forced_bos {
                    let f = index(forced, vocab, "forced bos")?;
                    log_probs.fill(f32::NEG_INFINITY);
                    log_probs[f] = 0.0;
                }
            }

            ban_bad_words(&mut log_probs, &meta.bad_words);

            if step == max_new_tokens && meta.forced_eos_at_max {
                let e = index(meta.eos, vocab, "eos")?;
                log_probs.fill(f32::NEG_INFINITY);
                log_probs[e] = 0.0;
            }

            for token in top_k(&log_probs, 2 * beams) {
                let lp = log_probs[token];
                if lp == f32::NEG_INFINITY {
                    continue;
                }
                let mut tokens = Vec::with_capacity(hyp.tokens.len() + 1);
                tokens.extend_from_slice(&hyp.tokens);
                tokens.push(token as i64);
                let sum = hyp.sum_log_probs + lp;
                let gen_len = (tokens.len() - 1) as f64;
                let penalty = gen_len.powf(f64::from(meta.length_penalty)) as f32;
                let score = if penalty > 0.0 { sum / penalty } else { sum };
                candidates.push(Hypothesis {
                    tokens,
                    sum_log_probs: sum,
                    score,
                });
            }
        }

        // Stable, like Kotlin's sortByDescending.
        candidates.sort_by(|a, b| b.score.total_cmp(&a.score));

        let mut next_active = Vec::with_capacity(beams);
        for cand in candidates {
            if cand.tokens.last() == Some(&meta.eos) {
                finished.push(cand);
                finished.sort_by(|a, b| b.score.total_cmp(&a.score));
                finished.truncate(beams);
            } else if next_active.len() < beams {
                next_active.push(cand);
            }
        }
        active = next_active;

        if active.is_empty() {
            break;
        }

        if meta.early_stopping && finished.len() >= beams {
            let worst_finished = finished[finished.len() - 1].score;
            let best_active = active[0].score;
            if worst_finished >= best_active {
                break;
            }
        }
    }

    let best = first_max(&finished).or_else(|| first_max(&active));
    Ok(best.map(|h| h.tokens[1..].to_vec()).unwrap_or_default())
}

fn greedy_search(
    scorer: &mut dyn StepScorer,
    meta: &NmtMeta,
    max_new_tokens: usize,
) -> Result<Vec<i64>, CoreError> {
    let mut tokens = vec![meta.decoder_start];

    for step in 1..=max_new_tokens {
        let rows = scorer.log_probs(std::slice::from_ref(&tokens))?;
        check_rows(&rows, 1)?;
        let mut log_probs = log_softmax(&rows[0]);

        let next = match meta.forced_bos {
            Some(forced) if step == 1 => forced,
            _ if step == max_new_tokens && meta.forced_eos_at_max => meta.eos,
            _ => {
                ban_bad_words(&mut log_probs, &meta.bad_words);
                let mut best_id = 0usize;
                let mut best_val = f32::NEG_INFINITY;
                for (i, &v) in log_probs.iter().enumerate() {
                    if v > best_val {
                        best_val = v;
                        best_id = i;
                    }
                }
                best_id as i64
            }
        };

        tokens.push(next);
        if next == meta.eos {
            break;
        }
    }

    Ok(tokens[1..].to_vec())
}

fn check_rows(rows: &[Vec<f32>], expected: usize) -> Result<(), CoreError> {
    if rows.len() != expected {
        return Err(CoreError::Inference(format!(
            "scorer returned {} rows for {expected} beams",
            rows.len()
        )));
    }
    if rows.iter().any(Vec::is_empty) {
        return Err(CoreError::Inference(
            "scorer returned an empty logits row".into(),
        ));
    }
    Ok(())
}

fn index(id: i64, vocab: usize, what: &str) -> Result<usize, CoreError> {
    usize::try_from(id)
        .ok()
        .filter(|&i| i < vocab)
        .ok_or_else(|| {
            CoreError::Inference(format!("{what} id {id} outside the vocabulary of {vocab}"))
        })
}

/// Single-token bad words only, like the Kotlin port.
fn ban_bad_words(log_probs: &mut [f32], bad_words: &[Vec<i64>]) {
    for bw in bad_words {
        if let [id] = bw.as_slice() {
            if let Some(v) = usize::try_from(*id).ok().and_then(|i| log_probs.get_mut(i)) {
                *v = f32::NEG_INFINITY;
            }
        }
    }
}

/// First hypothesis with the highest score (Kotlin's `maxByOrNull`).
fn first_max(hyps: &[Hypothesis]) -> Option<&Hypothesis> {
    let mut best: Option<&Hypothesis> = None;
    for h in hyps {
        if best.is_none_or(|b| h.score > b.score) {
            best = Some(h);
        }
    }
    best
}

fn log_softmax(logits: &[f32]) -> Vec<f32> {
    let max = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    if max == f32::NEG_INFINITY {
        return logits.to_vec();
    }
    let sum_exp: f64 = logits
        .iter()
        .filter(|&&v| v != f32::NEG_INFINITY)
        .map(|&v| f64::from(v - max).exp())
        .sum();
    let log_sum_exp = (f64::from(max) + sum_exp.ln()) as f32;
    logits
        .iter()
        .map(|&v| {
            if v == f32::NEG_INFINITY {
                v
            } else {
                v - log_sum_exp
            }
        })
        .collect()
}

/// Indices of the `k` largest finite values, largest first.
fn top_k(values: &[f32], k: usize) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..values.len())
        .filter(|&i| values[i] != f32::NEG_INFINITY)
        .collect();
    let cmp = |a: &usize, b: &usize| values[*b].total_cmp(&values[*a]).then(a.cmp(b));
    if idx.len() > k && k > 0 {
        idx.select_nth_unstable_by(k - 1, cmp);
        idx.truncate(k);
    }
    idx.truncate(k);
    idx.sort_by(cmp);
    idx
}
