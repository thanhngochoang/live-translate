//! Sentence chrF (port of `Chrf.kt`): character n-grams 1–6, β = 2, whitespace removed, 0–100, as sacrebleu's
//! `sentence_chrf`. int8 outputs differ slightly between ONNX Runtime builds and CPUs, so tests compare translations
//! with their references by chrF instead of exact text.

use std::collections::HashMap;

const MAX_ORDER: usize = 6;
const BETA: f64 = 2.0;

pub fn sentence_chrf(hyp: &str, reference: &str) -> f64 {
    let hyp: Vec<char> = hyp.chars().filter(|c| !c.is_whitespace()).collect();
    let reference: Vec<char> = reference.chars().filter(|c| !c.is_whitespace()).collect();
    if hyp.is_empty() || reference.is_empty() {
        return if hyp == reference { 100.0 } else { 0.0 };
    }
    let mut precision = 0.0;
    let mut recall = 0.0;
    let mut orders = 0;
    for n in 1..=MAX_ORDER {
        let h = ngrams(&hyp, n);
        let r = ngrams(&reference, n);
        if h.is_empty() || r.is_empty() {
            break;
        }
        let matches: usize = h
            .iter()
            .map(|(g, &c)| c.min(r.get(g).copied().unwrap_or(0)))
            .sum();
        precision += matches as f64 / h.values().sum::<usize>() as f64;
        recall += matches as f64 / r.values().sum::<usize>() as f64;
        orders += 1;
    }
    precision /= f64::from(orders);
    recall /= f64::from(orders);
    if precision + recall == 0.0 {
        return 0.0;
    }
    let b2 = BETA * BETA;
    100.0 * (1.0 + b2) * precision * recall / (b2 * precision + recall)
}

fn ngrams(s: &[char], n: usize) -> HashMap<&[char], usize> {
    let mut out = HashMap::new();
    if s.len() >= n {
        for w in s.windows(n) {
            *out.entry(w).or_insert(0) += 1;
        }
    }
    out
}
