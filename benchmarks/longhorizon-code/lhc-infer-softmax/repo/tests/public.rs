//! Visible tests: moderate logits, a mask that keeps something.

use attention::{attention, logsumexp, masked_softmax, softmax};

#[test]
fn softmax_sums_to_one() {
    let p = softmax(&[0.5, -1.0, 2.0]);
    assert!((p.iter().sum::<f64>() - 1.0).abs() < 1e-12);
}

#[test]
fn masked_entries_are_zero() {
    let p = masked_softmax(&[1.0, 2.0, 3.0], &[true, false, true]);
    assert_eq!(p[1], 0.0);
    assert!((p.iter().sum::<f64>() - 1.0).abs() < 1e-12);
}

#[test]
fn logsumexp_matches_naive() {
    let v = [0.1, 0.2, 0.3];
    let naive = v.iter().map(|x: &f64| x.exp()).sum::<f64>().ln();
    assert!((logsumexp(&v) - naive).abs() < 1e-12);
}

#[test]
fn attention_averages_values() {
    let q = [0.0, 0.0];
    let k = [[0.0, 0.0], [0.0, 0.0]];
    let v = [[1.0, 2.0], [3.0, 4.0]];
    let out = attention(&q, &[&k[0], &k[1]], &[&v[0], &v[1]], None);
    assert!((out[0] - 2.0).abs() < 1e-12);
    assert!((out[1] - 3.0).abs() < 1e-12);
}
