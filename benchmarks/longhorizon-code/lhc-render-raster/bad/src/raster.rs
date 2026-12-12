//! Triangle rasterization: culling fixed, depth and coverage still wrong.

pub type Rgb = (u8, u8, u8);

pub struct Tri {
    pub v: [(f64, f64, f64); 3],
    pub color: Rgb,
}

pub struct Scene {
    pub width: usize,
    pub height: usize,
    pub tris: Vec<Tri>,
}

#[derive(Default)]
pub struct Stats {
    pub rendered: usize,
    pub culled: usize,
}

pub fn parse_scene(text: &str) -> Result<Scene, String> {
    let mut width = 0;
    let mut height = 0;
    let mut tris = Vec::new();
    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts[0] {
            "size" => {
                width = parts[1].parse().map_err(|_| format!("line {}: bad width", lineno + 1))?;
                height = parts[2].parse().map_err(|_| format!("line {}: bad height", lineno + 1))?;
            }
            "tri" => {
                if parts.len() != 13 {
                    return Err(format!("line {}: tri needs 12 numbers", lineno + 1));
                }
                let n: Vec<f64> = parts[1..10]
                    .iter()
                    .map(|s| s.parse::<f64>().map_err(|_| format!("line {}: bad number", lineno + 1)))
                    .collect::<Result<_, _>>()?;
                let c: Vec<u8> = parts[10..13]
                    .iter()
                    .map(|s| s.parse::<u8>().map_err(|_| format!("line {}: bad colour", lineno + 1)))
                    .collect::<Result<_, _>>()?;
                tris.push(Tri {
                    v: [(n[0], n[1], n[2]), (n[3], n[4], n[5]), (n[6], n[7], n[8])],
                    color: (c[0], c[1], c[2]),
                });
            }
            other => return Err(format!("line {}: unknown directive {:?}", lineno + 1, other)),
        }
    }
    if width == 0 || height == 0 {
        return Err("scene has no size".into());
    }
    Ok(Scene { width, height, tris })
}

fn edge(a: (f64, f64), b: (f64, f64), p: (f64, f64)) -> f64 {
    (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
}

pub fn rasterize(scene: &Scene, cam: &crate::camera::Camera) -> (Vec<Rgb>, Stats) {
    let w = scene.width;
    let h = scene.height;
    let mut img = vec![(12u8, 18u8, 24u8); w * h];
    let mut depth = vec![0.0f64; w * h];
    let mut stats = Stats::default();

    for tri in &scene.tris {
        let p: Vec<(f64, f64)> = tri.v.iter().map(|&(x, y, _)| cam.project(x, y)).collect();
        let z = (tri.v[0].2 + tri.v[1].2 + tri.v[2].2) / 3.0;
        let a2 = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[2].0 - p[0].0) * (p[1].1 - p[0].1);
        if a2 <= 0.0 {
            stats.culled += 1;
            continue;
        }
        stats.rendered += 1;

        let min_x = p.iter().map(|q| q.0).fold(f64::INFINITY, f64::min);
        let max_x = p.iter().map(|q| q.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = p.iter().map(|q| q.1).fold(f64::INFINITY, f64::min);
        let max_y = p.iter().map(|q| q.1).fold(f64::NEG_INFINITY, f64::max);
        let x0 = (min_x.floor().max(0.0)) as usize;
        let y0 = (min_y.floor().max(0.0)) as usize;
        let x1 = (max_x as usize).min(w);
        let y1 = (max_y as usize).min(h);

        for py in y0..y1 {
            for px in x0..x1 {
                let q = (px as f64 + 0.5, py as f64 + 0.5);
                let e0 = edge(p[0], p[1], q);
                let e1 = edge(p[1], p[2], q);
                let e2 = edge(p[2], p[0], q);
                if e0 < 0.0 || e1 < 0.0 || e2 < 0.0 {
                    continue;
                }
                let idx = py * w + px;
                if z > depth[idx] {
                    depth[idx] = z;
                    img[idx] = tri.color;
                }
            }
        }
    }
    (img, stats)
}

pub fn write_ppm(path: &str, w: usize, h: usize, img: &[Rgb]) -> std::io::Result<()> {
    use std::io::Write;
    let mut out = String::with_capacity(w * h * 12 + 32);
    out.push_str(&format!("P3\n{} {}\n255\n", w, h));
    for px in img {
        out.push_str(&format!("{} {} {}\n", px.0, px.1, px.2));
    }
    let mut f = std::fs::File::create(path)?;
    f.write_all(out.as_bytes())
}
