//! Candidate rasterizer: cull, bound each triangle, and bin it into tiles.

use crate::{edge, project, Scene, BACKGROUND};

const TILE: usize = 16;

struct Prep {
    p: [(f64, f64); 3],
    z: f64,
    color: u32,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
}

pub fn render(scene: &Scene) -> (Vec<u32>, Vec<f64>) {
    let w = scene.width;
    let h = scene.height;
    let mut color = vec![BACKGROUND; w * h];
    let mut depth = vec![1.0f64; w * h];

    let mut preps = Vec::new();
    for tri in &scene.tris {
        let p = [
            project(w, h, tri.v[0].0, tri.v[0].1),
            project(w, h, tri.v[1].0, tri.v[1].1),
            project(w, h, tri.v[2].0, tri.v[2].1),
        ];
        let a2 = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[2].0 - p[0].0) * (p[1].1 - p[0].1);
        if a2 <= 0.0 {
            continue;
        }
        let z = (tri.v[0].2 + tri.v[1].2 + tri.v[2].2) / 3.0;
        let min_x = p.iter().map(|q| q.0).fold(f64::INFINITY, f64::min);
        let max_x = p.iter().map(|q| q.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = p.iter().map(|q| q.1).fold(f64::INFINITY, f64::min);
        let max_y = p.iter().map(|q| q.1).fold(f64::NEG_INFINITY, f64::max);
        preps.push(Prep {
            p,
            z,
            color: tri.color,
            x0: (min_x.floor().max(0.0) as usize).min(w),
            x1: (max_x.ceil() as usize).min(w),
            y0: (min_y.floor().max(0.0) as usize).min(h),
            y1: (max_y.ceil() as usize).min(h),
        });
    }

    let tw = (w + TILE - 1) / TILE;
    let th = (h + TILE - 1) / TILE;
    let mut bins: Vec<Vec<u32>> = vec![Vec::new(); tw * th];
    for (i, pr) in preps.iter().enumerate() {
        if pr.x0 >= pr.x1 || pr.y0 >= pr.y1 {
            continue;
        }
        let tx0 = pr.x0 / TILE;
        let tx1 = ((pr.x1 + TILE - 1) / TILE).min(tw);
        let ty0 = pr.y0 / TILE;
        let ty1 = ((pr.y1 + TILE - 1) / TILE).min(th);
        for ty in ty0..ty1 {
            for tx in tx0..tx1 {
                bins[ty * tw + tx].push(i as u32);
            }
        }
    }

    for ty in 0..th {
        for tx in 0..tw {
            for &i in &bins[ty * tw + tx] {
                let pr = &preps[i as usize];
                let px0 = pr.x0.max(tx * TILE);
                let px1 = pr.x1.min((tx + 1) * TILE);
                let py0 = pr.y0.max(ty * TILE);
                let py1 = pr.y1.min((ty + 1) * TILE);
                for py in py0..py1 {
                    for px in px0..px1 {
                        let q = (px as f64 + 0.5, py as f64 + 0.5);
                        if edge(pr.p[0], pr.p[1], q) < 0.0
                            || edge(pr.p[1], pr.p[2], q) < 0.0
                            || edge(pr.p[2], pr.p[0], q) < 0.0
                        {
                            continue;
                        }
                        let idx = py * w + px;
                        if pr.z < depth[idx] {
                            depth[idx] = pr.z;
                            color[idx] = pr.color;
                        }
                    }
                }
            }
        }
    }
    (color, depth)
}
