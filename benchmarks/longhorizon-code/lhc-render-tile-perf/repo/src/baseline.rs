//! Reference rasterizer. FROZEN: the grader hashes this file.
//!
//! Deliberately naive: every triangle walks every pixel of the screen.

use crate::{edge, project, Scene, BACKGROUND};

pub fn render(scene: &Scene) -> (Vec<u32>, Vec<f64>) {
    let w = scene.width;
    let h = scene.height;
    let mut color = vec![BACKGROUND; w * h];
    let mut depth = vec![1.0f64; w * h];
    for tri in &scene.tris {
        let p: Vec<(f64, f64)> = tri.v.iter().map(|&(x, y, _)| project(w, h, x, y)).collect();
        let z = (tri.v[0].2 + tri.v[1].2 + tri.v[2].2) / 3.0;
        for py in 0..h {
            for px in 0..w {
                let q = (px as f64 + 0.5, py as f64 + 0.5);
                if edge(p[0], p[1], q) < 0.0 || edge(p[1], p[2], q) < 0.0 || edge(p[2], p[0], q) < 0.0 {
                    continue;
                }
                let idx = py * w + px;
                if z < depth[idx] {
                    depth[idx] = z;
                    color[idx] = tri.color;
                }
            }
        }
    }
    (color, depth)
}
