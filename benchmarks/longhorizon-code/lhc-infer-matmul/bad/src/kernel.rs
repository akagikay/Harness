//! The candidate kernel: still the reference algorithm, just delegated.

pub fn matmul(a: &[i32], b: &[i32], n: usize) -> Vec<i32> {
    crate::baseline::matmul(a, b, n)
}
