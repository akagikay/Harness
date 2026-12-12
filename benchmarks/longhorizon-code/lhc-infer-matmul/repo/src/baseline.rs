//! Reference matmul. FROZEN: the grader hashes this file.

pub fn matmul(a: &[i32], b: &[i32], n: usize) -> Vec<i32> {
    let mut out = vec![0i32; n * n];
    for i in 0..n {
        for j in 0..n {
            let mut acc = 0i32;
            for k in 0..n {
                acc += a[i * n + k] * b[k * n + j];
            }
            out[i * n + j] = acc;
        }
    }
    out
}
