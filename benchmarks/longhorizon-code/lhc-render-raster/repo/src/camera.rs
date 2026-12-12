//! World -> screen mapping.

pub struct Camera {
    pub w: usize,
    pub h: usize,
}

impl Camera {
    pub fn new(w: usize, h: usize) -> Self {
        Camera { w, h }
    }

    pub fn project(&self, x: f64, y: f64) -> (f64, f64) {
        (
            (x + 1.0) * 0.5 * (self.w as f64 - 1.0),
            (1.0 - y) * 0.5 * (self.h as f64 - 1.0),
        )
    }
}
