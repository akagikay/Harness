pub mod baseline;
pub mod kernel;

/// Deterministic pseudo-random matrix of values in -9..=9.
pub fn fill(n: usize, seed: u64) -> Vec<i32> {
    let mut s = seed;
    (0..n * n)
        .map(|_| {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((s >> 33) % 19) as i32 - 9
        })
        .collect()
}

/// FNV-1a over the matrix, so a whole product collapses to one number.
pub fn checksum(m: &[i32]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &v in m {
        h ^= v as u32 as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(test)]
mod tests {
    #[test]
    fn fill_is_deterministic() {
        assert_eq!(super::fill(8, 7), super::fill(8, 7));
    }
}
