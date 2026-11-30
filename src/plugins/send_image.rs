//! Send an image back to the user.
//!
//! The agent could always *make* a picture - a chart from `bash`, a rendered
//! mock, a screenshot from `browser_ui` - but nothing carried it to the person
//! on the other side of the screen. The picture stayed a file path in a tool
//! result, and the user had to go find it. This tool takes a picture the agent
//! already has, verifies it really is an image, publishes it through the same
//! artifact channel the UI already renders, and emits the stream event so it
//! appears in the conversation next to the agent's own words.
//!
//! Security notes that shaped the design:
//!
//! * The path is resolved against the workspace and must land inside it; a path
//!   that escapes (via `..`, an absolute path, or a junction) is refused rather
//!   than republished, because publishing would hand the browser a file the
//!   workspace never gave it.
//! * The bytes are sniffed, not trusted by extension: a `.png` that is really a
//!   shell script is refused. SVG is refused outright - it is an image format
//!   that can execute script, and the artifact endpoint answers it with a
//!   forced download, so accepting it here would break that promise.
//! * The size cap keeps one tool call from filling the disk through the copy.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::fs;

use super::contract::{
    OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission,
};
use super::{SessionToolContext, ToolPlugin};

static IMAGE_SEQ: AtomicUsize = AtomicUsize::new(1);

const MAX_SEND_IMAGE_BYTES: u64 = 10 * 1024 * 1024;

/// Sniff the leading bytes of a real raster image. Returns the canonical
/// extension and MIME type, or None when the bytes are not an image we serve.
pub fn sniff_image(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.len() < 12 {
        return None;
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(("png", "image/png"));
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(("jpg", "image/jpeg"));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(("gif", "image/gif"));
    }
    if bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some(("webp", "image/webp"));
    }
    if bytes.starts_with(b"BM") {
        return Some(("bmp", "image/bmp"));
    }
    None
}

/// Width and height of a PNG/JPEG/GIF/WebP/BMP image, when readable from the
/// header alone. A wrong guess here is cosmetic (the UI scales to the box), so
/// a format whose header we do not parse simply reports `None`.
pub fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) && bytes.len() >= 24 {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        if bytes.len() >= 10 {
            let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
            let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        // Walk the JPEG markers to the start-of-frame.
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
                i += 2;
                continue;
            }
            let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
                if i + 8 < bytes.len() {
                    let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                    let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                    if w > 0 && h > 0 {
                        return Some((w, h));
                    }
                }
            }
            i += 2 + len.max(1);
        }
    }
    None
}

fn sanitize_filename(raw: &str, fallback: &str) -> String {
    let base = Path::new(raw.trim())
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.starts_with('.') {
        fallback.to_string()
    } else {
        cleaned
    }
}

pub struct SendImagePlugin;

#[async_trait]
impl ToolPlugin for SendImagePlugin {
    fn name(&self) -> &str {
        "send_image"
    }

    fn description(&self) -> &str {
        "Send an image from the workspace to the user: it appears in the conversation \
         and the inspector, and can be opened full size. Use this after generating, \
         downloading or rendering a picture, instead of leaving the user a file path."
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "media".to_string(),
            // It copies a file into `.harness_artifacts/`, so it is a workspace
            // write like `create_artifact` - not a pure read, however harmless
            // the destination is.
            permission_level: ToolPermission::WorkspaceWrite,
            fields: vec![
                ToolFieldSpec::required_string(
                    "path",
                    "The image's path, absolute or relative to the workspace root.",
                    "Pass the path of an image file that exists in the workspace.",
                ),
                ToolFieldSpec::optional_string(
                    "caption",
                    "One sentence shown with the image in the conversation.",
                ),
                ToolFieldSpec::optional_string(
                    "title",
                    "A short title for the inspector entry (defaults to the file name).",
                ),
                ToolFieldSpec::optional_string(
                    "filename",
                    "A file name to publish it under (defaults to the original name).",
                ),
            ],
            expected_output: OutputContract::new(
                "json",
                "The published URL, the stored path, the byte size, and the pixel size when readable.",
                "{\"url\":\"/api/artifacts/chart_1.png\",\"path\":\".harness_artifacts/chart_1.png\",\"bytes\":20480,\"width\":800,\"height\":600,\"mime_type\":\"image/png\"}",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "not_an_image",
                    "The file is not a PNG, JPEG, GIF, WebP or BMP image",
                    "That file is not an image this tool can send (PNG, JPEG, GIF, WebP or BMP).",
                    "Check the path points at a real image, or convert it first.",
                ),
                ToolFailureMode::new(
                    "too_large",
                    "The image is larger than 10 MB",
                    "That image is larger than the 10 MB limit for sending.",
                    "Downscale or re-compress it, then send it again.",
                ),
                ToolFailureMode::new(
                    "outside_workspace",
                    "The path resolves outside the workspace",
                    "That path is outside the workspace, so it cannot be sent.",
                    "Move or copy the image into the workspace first.",
                ),
            ],
            timeout_secs: 20,
            is_custom: false,
        }
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        self.send_image_inner(args, sandbox, None).await
    }

    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        self.send_image_inner(args, sandbox, ctx).await
    }
}

impl SendImagePlugin {
    async fn send_image_inner(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&SessionToolContext>,
    ) -> Result<String, String> {
        let raw = args
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing required parameter 'path'.".to_string())?;
        let caption = args
            .get("caption")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let title = args
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // Resolve inside the workspace. An absolute path is taken at its word;
        // a relative one is joined to the sandbox. Both are then canonicalised
        // so a junction or `..` cannot smuggle a file the workspace never had.
        let candidate = Path::new(raw);
        let as_given: PathBuf = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            sandbox.join(candidate)
        };
        let canonical_sandbox = fs::canonicalize(sandbox)
            .await
            .map_err(|_| "The workspace folder does not exist.".to_string())?;
        let resolved = match fs::canonicalize(&as_given).await {
            Ok(p) => p,
            Err(_) => {
                return Err(format!(
                    "No file at '{}'. Check the path exists and is readable.",
                    raw
                ))
            }
        };
        if !resolved.starts_with(&canonical_sandbox) {
            return Err(format!(
                "That path resolves outside the workspace ({}), so it cannot be sent.",
                resolved.display()
            ));
        }
        let meta = fs::metadata(&resolved)
            .await
            .map_err(|_| format!("No file at '{}'.", raw))?;
        if !meta.is_file() {
            return Err(format!("'{}' is not a file.", raw));
        }
        if meta.len() > MAX_SEND_IMAGE_BYTES {
            return Err(format!(
                "That image is {:.1} MB; the limit for sending is 10 MB.",
                meta.len() as f64 / (1024.0 * 1024.0)
            ));
        }

        let bytes = fs::read(&resolved)
            .await
            .map_err(|e| format!("Failed to read '{}': {}", raw, e))?;
        let (ext, mime) = sniff_image(&bytes).ok_or_else(|| {
            "That file is not an image this tool can send (PNG, JPEG, GIF, WebP or BMP). \
             SVG is deliberately not accepted: it can carry script."
                .to_string()
        })?;
        let (width, height) = image_dimensions(&bytes).unzip();

        // Publish under `.harness_artifacts/<stem>-<n>.<ext>`, which is the only
        // folder the artifact endpoint serves. A file that already lives there
        // is re-registered rather than copied into itself.
        let artifacts_dir = canonical_sandbox.join(".harness_artifacts");
        fs::create_dir_all(&artifacts_dir)
            .await
            .map_err(|e| format!("Failed to create .harness_artifacts: {}", e))?;

        let already_an_artifact = resolved
            .parent()
            .map(|p| p == artifacts_dir)
            .unwrap_or(false);
        let seq = IMAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stem = sanitize_filename(
            resolved
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("image"),
            "image",
        );
        let stored_name = if already_an_artifact {
            resolved
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("image")
                .to_string()
        } else {
            let requested = args
                .get("filename")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .map(|f| sanitize_filename(&f, &format!("{}_{}.{}", stem, seq, ext)))
                .unwrap_or_else(|| format!("{}_{}.{}", stem, seq, ext));
            let stored_name = if requested.to_lowercase().ends_with(&format!(".{}", ext)) {
                requested
            } else {
                format!("{}.{}", requested, ext)
            };
            let dest = artifacts_dir.join(&stored_name);
            fs::copy(&resolved, &dest)
                .await
                .map_err(|e| format!("Failed to copy the image into the workspace: {}", e))?;
            stored_name
        };

        let rel_path = format!(".harness_artifacts/{}", stored_name);
        let url = format!("/api/artifacts/{}", stored_name);
        let display_title = title.unwrap_or_else(|| {
            resolved
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Image")
                .to_string()
        });
        let preview = caption
            .clone()
            .unwrap_or_else(|| match (width, height) {
                (Some(w), Some(h)) => format!("{}x{} image", w, h),
                _ => "Image".to_string(),
            });

        if let Some(ctx) = ctx {
            super::swarm_tools::emit_artifact_created(
                ctx,
                display_title.clone(),
                "image".to_string(),
                rel_path.clone(),
                preview.clone(),
            )
            .await;
        }

        Ok(format!(
            "Image sent to the user:\n{}",
            serde_json::to_string_pretty(&json!({
                "url": url,
                "path": rel_path,
                "caption": caption,
                "bytes": bytes.len(),
                "mime_type": mime,
                "width": width,
                "height": height,
            }))
            .unwrap_or_else(|_| url.clone())
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_png() -> Vec<u8> {
        // 1x1 transparent PNG, the smallest thing that sniffs as one.
        let b: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89,
        ];
        b.to_vec()
    }

    #[test]
    fn sniffs_real_raster_images() {
        assert_eq!(sniff_image(&tiny_png()), Some(("png", "image/png")));
        assert_eq!(sniff_image(&[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4, 5, 6, 7, 8]), Some(("jpg", "image/jpeg")));
        assert_eq!(sniff_image(b"GIF89a............"), Some(("gif", "image/gif")));
        assert_eq!(sniff_image(b"GIF87a............"), Some(("gif", "image/gif")));
        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&[0u8; 4]);
        webp.extend_from_slice(b"WEBPVP8 ");
        assert_eq!(sniff_image(&webp), Some(("webp", "image/webp")));
        assert_eq!(sniff_image(b"BM............\0\0\0"), Some(("bmp", "image/bmp")));
    }

    #[test]
    fn refuses_anything_that_is_not_a_raster_image() {
        // The security-relevant cases: active content wearing an image name,
        // and anything that cannot be identified.
        assert_eq!(sniff_image(b"<svg xmlns=\"http://www.w3.org/2000/svg\">"), None);
        assert_eq!(sniff_image(b"#!/bin/sh\nrm -rf /"), None);
        assert_eq!(sniff_image(b"MZ\x90\x00.............."), None);
        assert_eq!(sniff_image(b"PK\x03\x04............"), None);
        assert_eq!(sniff_image(b"%PDF-1.4............"), None);
        assert_eq!(sniff_image(&[]), None);
        assert_eq!(sniff_image(b"short"), None);
    }

    #[test]
    fn reads_dimensions_from_png_and_gif_headers() {
        assert_eq!(image_dimensions(&tiny_png()), Some((1, 1)));
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[0x40, 0x01]); // 320
        gif.extend_from_slice(&[0xF0, 0x00]); // 240
        gif.extend_from_slice(&[0u8; 4]);
        assert_eq!(image_dimensions(&gif), Some((320, 240)));
    }

    #[test]
    fn reads_dimensions_from_a_jpeg_sof_marker() {
        // SOI, then an APP0 (JFIF) segment, then SOF0 carrying the size.
        let mut jpeg: Vec<u8> = vec![0xFF, 0xD8, 0xFF, 0xE0];
        jpeg.extend_from_slice(&[0x00, 0x10]); // APP0 length 16
        jpeg.extend_from_slice(b"JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00");
        jpeg.extend_from_slice(&[0xFF, 0xC0]); // SOF0
        jpeg.extend_from_slice(&[0x00, 0x11]); // length 17
        jpeg.extend_from_slice(&[0x08]); // precision
        jpeg.extend_from_slice(&[0x02, 0xD0]); // height 720
        jpeg.extend_from_slice(&[0x05, 0x00]); // width 1280
        jpeg.extend_from_slice(&[0u8; 6]);
        assert_eq!(image_dimensions(&jpeg), Some((1280, 720)));
    }

    #[test]
    fn dimensions_are_none_when_the_header_is_not_parsed() {
        assert_eq!(image_dimensions(b"BM............\0\0\0"), None);
        assert_eq!(image_dimensions(&[]), None);
    }

    #[test]
    fn published_file_names_are_flat_and_safe() {
        for raw in [
            "chart.png",
            "/etc/passwd",
            "..\\..\\harness.key",
            "con charts v2.png",
            "",
            ".",
            "..",
        ] {
            let name = sanitize_filename(raw, "fallback.png");
            assert!(!name.contains('/'), "'{}' produced '{}'", raw, name);
            assert!(!name.contains('\\'), "'{}' produced '{}'", raw, name);
            assert!(!name.is_empty(), "'{}' produced an empty name", raw);
            assert!(!name.starts_with('.'), "'{}' produced '{}'", raw, name);
        }
        // A traversal is reduced to a flat base name, never a directory.
        assert_eq!(sanitize_filename("..\\..\\harness.key", "fallback"), "harness.key");
        assert_eq!(sanitize_filename("/etc/passwd", "fallback.png"), "passwd");
        assert_eq!(sanitize_filename("", "fallback.png"), "fallback.png");
    }
}
#[cfg(test)]
mod contract_tests {
    use super::*;

    #[test]
    fn the_contract_declares_a_workspace_write_with_a_required_path() {
        let c = SendImagePlugin.contract();
        assert_eq!(c.name, "send_image");
        // It copies into `.harness_artifacts/`: a write, so it prompts in Ask
        // mode exactly like `create_artifact` does.
        assert_eq!(c.permission_level, ToolPermission::WorkspaceWrite);
        let path = c.fields.iter().find(|f| f.name == "path").expect("path field");
        assert!(path.required, "path must be required");
        // Nothing else is required: an image alone is a valid answer.
        assert_eq!(
            c.fields.iter().filter(|f| f.required).count(),
            1,
            "only 'path' is required"
        );
    }
}