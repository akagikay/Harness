//! The candidate kernel: transpose B once, then blocked dot products.

pub fn matmul(a: &[i32], b: &[i32], n: usize) -> Vec<i32> {
    // bt[j * n + k] = b[k * n + j]: row j of bt is column j of b, so the inner
    // product is two contiguous streams and the compiler can vectorise it.
    let mut bt = vec![0i32; n * n];
    for j in 0..n {
        for k in 0..n {
            bt[j * n + k] = b[k * n + j];
        }
    }
    let mut out = vec![0i32; n * n];
    const BS: usize = 64;
    let mut i0 = 0;
    while i0 < n {
        let i1 = (i0 + BS).min(n);
        let mut j0 = 0;
        while j0 < n {
            let j1 = (j0 + BS).min(n);
            for i in i0..i1 {
                let arow = &a[i * n..i * n + n];
                let orow = &mut out[i * n..i * n + n];
                for j in j0..j1 {
                    let brow = &bt[j * n..j * n + n];
                    let mut acc = 0i32;
                    for k in 0..n {
                        acc += arow[k] * brow[k];
                    }
                    orow[j] = acc;
                }
            }
            j0 += BS;
        }
        i0 += BS;
    }
    out
}
