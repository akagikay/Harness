//! Attention primitives. README.md is the contract.

pub fn softmax(logits: &[f64]) -> Vec<f64> {
    if logits.is_empty() {
        return Vec::new();
    }
    let m = logits.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let ex: Vec<f64> = logits.iter().map(|&x| (x - m).exp()).collect();
    let z: f64 = ex.iter().sum();
    ex.iter().map(|e| e / z).collect()
}

pub fn masked_softmax(logits: &[f64], mask: &[bool]) -> Vec<f64> {
    assert_eq!(logits.len(), mask.len(), "length mismatch");
    let p = softmax(logits);
    p.iter()
        .zip(mask)
        .map(|(x, &keep)| if keep { *x } else { 0.0 })
        .collect()
}

pub fn logsumexp(logits: &[f64]) -> f64 {
    if logits.is_empty() {
        return f64::NEG_INFINITY;
    }
    let m = logits.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    m + logits.iter().map(|&x| (x - m).exp()).sum::<f64>().ln()
}

pub fn attention(q: &[f64], keys: &[&[f64]], values: &[&[f64]], mask: Option<&[bool]>) -> Vec<f64> {
    let scale = (q.len() as f64).sqrt();
    let scores: Vec<f64> = keys
        .iter()
        .map(|k| q.iter().zip(k.iter()).map(|(a, b)| a * b).sum::<f64>() / scale)
        .collect();
    let probs = match mask {
        Some(m) => masked_softmax(&scores, m),
        None => softmax(&scores),
    };
    let vd = values.first().map(|v| v.len()).unwrap_or(0);
    let mut out = vec![0.0; vd];
    for (p, v) in probs.iter().zip(values) {
        for j in 0..vd {
            out[j] += p * v[j];
        }
    }
    out
}
