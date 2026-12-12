use std::env;
use std::fs;
use std::process::ExitCode;

use raster::camera::Camera;
use raster::raster::{parse_scene, rasterize, write_ppm};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: raster <scene.txt> <out.ppm>");
        return ExitCode::from(2);
    }
    let text = match fs::read_to_string(&args[1]) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read {}: {e}", args[1]);
            return ExitCode::from(2);
        }
    };
    let scene = match parse_scene(&text) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let cam = Camera::new(scene.width, scene.height);
    let (img, stats) = rasterize(&scene, &cam);
    if let Err(e) = write_ppm(&args[2], scene.width, scene.height, &img) {
        eprintln!("cannot write {}: {e}", args[2]);
        return ExitCode::from(2);
    }
    println!("scene {}: rendered={} culled={}", args[1], stats.rendered, stats.culled);
    ExitCode::SUCCESS
}
