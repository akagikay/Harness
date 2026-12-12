//! Shared scene + checksum. The two renderers must agree bit for bit.

pub mod baseline;
pub mod candidate;

pub struct Tri {
    pub v: [(f64, f64, f64); 3],
    pub color: u32,
}

pub struct Scene {
    pub width: usize,
    pub height: usize,
    pub tris: Vec<Tri>,
}

pub const BACKGROUND: u32 = 0x0c1218;

pub fn make_scene(seed: u64, n: usize) -> Scene {
    let mut s = seed;
    let mut next = || {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((s >> 33) as f64) / ((1u64 << 31) as f64)
    };
    let mut tris = Vec::with_capacity(n);
    for i in 0..n {
        let cx = next() * 1.6 - 0.8;
        let cy = next() * 1.6 - 0.8;
        let r = 0.04 + next() * 0.22;
        let z = next();
        let color = ((i as u32 * 2654435761) & 0xffffff) | 0x010101;
        tris.push(Tri {
            v: [
                (cx - r, cy - r * 0.6, z),
                (cx + r, cy - r * 0.3, z),
                (cx - r * 0.2, cy + r, z),
            ],
            color,
        });
    }
    Scene { width: 256, height: 192, tris }
}

/// FNV-1a over the colour buffer and the raw depth bits.
pub fn checksum(color: &[u32], depth: &[f64]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &c in color {
        h ^= c as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    for &d in depth {
        h ^= d.to_bits();
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn project(w: usize, h: usize, x: f64, y: f64) -> (f64, f64) {
    ((x + 1.0) * 0.5 * (w as f64 - 1.0), (1.0 - y) * 0.5 * (h as f64 - 1.0))
}

pub fn edge(a: (f64, f64), b: (f64, f64), p: (f64, f64)) -> f64 {
    (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn scene_is_deterministic() {
        let a = super::make_scene(7, 4);
        let b = super::make_scene(7, 4);
        assert_eq!(a.tris.len(), b.tris.len());
        assert_eq!(a.tris[0].color, b.tris[0].color);
        assert_eq!(a.tris[3].v[2], b.tris[3].v[2]);
    }
}
