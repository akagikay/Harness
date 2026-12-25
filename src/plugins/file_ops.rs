use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tokio::fs;

use super::contract::{
    OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission,
};
use super::ToolPlugin;
use crate::engine::swarm::task_path_candidates;

/// Lexically normalize a path without touching the filesystem: `.` components
/// are dropped and `..` components pop the previous component (an empty result
/// means the traversal climbed above the root).
fn lexically_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            // Push the component itself (not `as_os_str()`) so Windows drive
            // prefixes, UNC prefixes and root separators survive normalization.
            other => out.push(other),
        }
    }
    out
}

/// True when `path` is a reparse point: a symlink, or a Windows junction.
///
/// A reparse point at a granted path can be re-aimed later, so the grant it
/// represents is not stable. Round-11 CRITICAL-1: a project folder granted inside
/// the operator's floor was replaced with a junction to a directory outside it,
/// and because the root sets re-canonicalize stored project paths on every
/// request, the filesystem endpoints then followed the junction - browsing,
/// renaming and recursively DELETING files outside the sandbox. A normal directory
/// always canonicalizes to itself, so refusing reparse points costs nothing
/// legitimate.
///
/// This lives here, in the plugin layer, because there are TWO root sets that
/// must agree on this question: `crate::web::fs_allowed_roots` (the HTTP file
/// endpoints) and `crate::state::AppState::resolve_session_roots` (the tool layer -
/// `read_file`/`write_file`/`edit_file`/`delete_file` inside the agent loop). A
/// private copy in the web module answered only half of it, which is exactly how
/// the round-11 CRITICAL survived its own first fix.
///
/// `symlink_metadata` deliberately does NOT follow the link: the attributes of the
/// link itself are what we want, and they are readable even when the target is
/// not. An unreadable path is therefore reported as "not a reparse point" - a path
/// that cannot be read is not a link that can be re-aimed.
pub fn is_reparse_point(path: &Path) -> bool {
    #[cfg(windows)]
    {
        // FILE_ATTRIBUTE_REPARSE_POINT (0x400) covers symlinks, junctions and
        // mount points; `std` has no dedicated API, but the attributes are exposed.
        use std::os::windows::fs::MetadataExt;
        match std::fs::symlink_metadata(path) {
            Ok(meta) => meta.file_attributes() & 0x400 != 0,
            Err(_) => false,
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::symlink_metadata(path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    }
}

/// The nearest ancestor of `path` that exists on disk, canonicalized.
///
/// A write target does not exist yet, so canonicalizing the *target* fails -
/// and that failure used to be read as "cannot prove an escape, allow it". The
/// nearest existing ancestor is the right thing to canonicalize instead: the
/// remainder is then re-attached, which is the pattern the HTTP endpoints use
/// (`ensure_within_fs_roots`).
fn canonical_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cur = path.to_path_buf();
    loop {
        if let Ok(c) = cur.canonicalize() {
            return Some(c);
        }
        if !cur.pop() {
            return None;
        }
    }
}

/// Returns `true` when `candidate` is `sandbox` itself or lives underneath it.
///
/// Lexical normalization is the primary gate. The canonical comparison is made
/// per existing COMPONENT rather than once over the whole candidate, because a
/// candidate that does not exist yet (every write target) cannot be
/// canonicalized as a whole - and the old whole-path fallback granted those.
/// Walking the components also catches a reparse point planted INSIDE an
/// already-granted root, which the granted-root filters never inspect: the
/// round-11/17 checks look at the path the operator granted, not at a junction
/// someone created underneath it afterwards. A write that traverses one is
/// refused whether or not the final component exists.
fn is_within_sandbox(sandbox: &Path, candidate: &Path) -> bool {
    if !lexically_normalize(candidate).starts_with(lexically_normalize(sandbox)) {
        return false;
    }
    // A sandbox that does not exist yet has nothing inside it either - and no
    // reparse point can exist in a tree that has no nodes - so the lexical gate
    // alone is sufficient for it.
    let Some(canon_sandbox) = canonical_existing_ancestor(sandbox) else {
        return true;
    };
    // Walk the components between the sandbox and the candidate, checking every
    // one that exists for both reparse-point attributes and containment.
    let rel = match candidate.strip_prefix(sandbox) {
        Ok(r) => r,
        Err(_) => Path::new(""),
    };
    let mut probe = canon_sandbox.clone();
    for comp in rel.components() {
        probe.push(comp.as_os_str());
        if !probe.exists() {
            // Nothing below here exists either, so there is nothing left to
            // traverse: the remaining components cannot be reparse points.
            break;
        }
        if is_reparse_point(&probe) {
            return false;
        }
        if let Ok(canon) = probe.canonicalize() {
            if !canon.starts_with(&canon_sandbox) {
                return false;
            }
        }
    }
    true
}

/// Join a workspace-relative path onto the sandbox, rejecting anything that
/// could escape it: absolute inputs, `..` traversal, null bytes, and paths that
/// resolve (lexically or via symlinks) outside the sandbox root.
pub fn resolve_sandboxed_path(sandbox: &Path, rel: &str) -> Result<PathBuf, String> {
    const ESCAPE_ERR: &str = "Path escapes the workspace sandbox";

    if rel.contains('\0') {
        return Err(format!("{}: null bytes are not allowed", ESCAPE_ERR));
    }

    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(format!("{}: absolute paths are not allowed", ESCAPE_ERR));
    }
    if p.components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!("{}: '..' traversal is not allowed", ESCAPE_ERR));
    }

    let joined = sandbox.join(p);
    if !is_within_sandbox(sandbox, &joined) {
        return Err(ESCAPE_ERR.to_string());
    }
    Ok(lexically_normalize(&joined))
}

/// All roots a tool call may use: the tool sandbox plus the session's project
/// folders and user-approved extra roots.
pub(crate) fn effective_roots(
    sandbox: &Path,
    ctx: Option<&super::SessionToolContext>,
) -> Vec<PathBuf> {
    let mut roots = vec![sandbox.to_path_buf()];
    if let Some(c) = ctx {
        for r in &c.sandbox_roots {
            if !roots.iter().any(|x| x == r) {
                roots.push(r.clone());
            }
        }
        for r in &c.config.extra_access_roots {
            if !roots.iter().any(|x| x == r) {
                roots.push(r.clone());
            }
        }
    }
    roots
}

/// Resolve a file path for `read_file` / `write_file` / `edit_file` / `list_dir`.
///
/// Checks live `extra_access_roots` from `ctx.state` (so paths granted mid-turn
/// work immediately) and allows outside-workspace paths when permission mode is
/// `Autonomous` or `Yolo`.
pub(crate) async fn resolve_tool_path(
    sandbox: &Path,
    ctx: Option<&super::SessionToolContext>,
    rel: &str,
) -> Result<(Vec<PathBuf>, PathBuf), String> {
    if rel.contains('\0') {
        return Err("Path escapes the workspace sandbox: null bytes are not allowed".to_string());
    }
    let mut roots = effective_roots(sandbox, ctx);
    let mut mode = ctx
        .map(|c| c.config.permissions.mode)
        .unwrap_or(crate::config::PermissionMode::Auto);
    if let Some(c) = ctx {
        if let Some(ref st) = c.state {
            let live = st.config.read().await;
            mode = live.permissions.mode;
            for r in &live.extra_access_roots {
                if !roots.iter().any(|x| x == r) {
                    roots.push(r.clone());
                }
            }
        }
    }
    match resolve_sandboxed_path_multi(&roots, rel) {
        Ok(p) => Ok((roots, p)),
        Err(err) => {
            let allow_outside = matches!(
                mode,
                crate::config::PermissionMode::Autonomous | crate::config::PermissionMode::Yolo
            );
            if allow_outside {
                let p = Path::new(rel);
                let resolved = if p.is_absolute() {
                    lexically_normalize(p)
                } else {
                    lexically_normalize(&sandbox.join(p))
                };
                Ok((roots, resolved))
            } else {
                Err(err)
            }
        }
    }
}

/// Refuse a write to a path another worker's active task owns.
///
/// The task board is the ledger of claims, and this is where an actual write
/// passes: `invoke_subagent`'s spawn check could only ever see an optional
/// files list. The path is folded back to the workspace-relative spelling
/// claims use before it is compared. `bash` is a separate tool and can still
/// write around this - the boundary is stated in the contracts, not hidden.
async fn check_task_write_ownership(
    roots: &[PathBuf],
    full_path: &Path,
    ctx: Option<&super::SessionToolContext>,
) -> Result<(), String> {
    let Some(ctx) = ctx else {
        return Ok(());
    };
    let Some(ref swarm) = ctx.swarm else {
        return Ok(());
    };
    let claim = task_path_candidates(roots, &full_path.to_string_lossy());
    if claim.is_empty() {
        return Ok(());
    }
    swarm.check_write_ownership(&ctx.agent_id, &claim).await
}

/// Resolve a workspace path against several allowed roots (multi-folder projects).
///
/// The first root that contains the path wins. Absolute paths are accepted only
/// when they fall inside one of the roots, so a project with extra folders can
/// address files in any of them without widening the sandbox.
pub(crate) fn resolve_sandboxed_path_multi(roots: &[PathBuf], rel: &str) -> Result<PathBuf, String> {
    if roots.is_empty() {
        return Err("Path escapes the workspace sandbox".to_string());
    }
    if rel.contains('\0') {
        return Err("Path escapes the workspace sandbox: null bytes are not allowed".to_string());
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        for root in roots {
            let joined = p.to_path_buf();
            if is_within_sandbox(root, &joined) {
                return Ok(lexically_normalize(&joined));
            }
        }
        return Err("Path escapes the workspace sandbox: absolute path outside project folders".to_string());
    }
    // Relative: try each root, preferring the first that contains it.
    for root in roots {
        if let Ok(resolved) = resolve_sandboxed_path(root, rel) {
            if resolved.exists() {
                return Ok(resolved);
            }
        }
    }
    // Nothing existed yet: use the primary root (creates files there).
    resolve_sandboxed_path(&roots[0], rel)
}

// ----------------------------------------------------------------------------
// ReadFilePlugin
// ----------------------------------------------------------------------------
pub struct ReadFilePlugin;

#[async_trait]
impl ToolPlugin for ReadFilePlugin {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn description(&self) -> &'static str {
        "Read contents of a file within the workspace, optionally restricted by line numbers."
    }

    /// Only what a call needs; the contract keeps the prose and errors.
    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["path"],
            "properties": {
                "path": { "type": "string", "description": "File to read." },
                "start_line": { "type": "integer", "description": "First line (1-based)." },
                "end_line": { "type": "integer", "description": "Last line (1-based)." }
            }
        }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "filesystem".to_string(),
            permission_level: ToolPermission::ReadOnly,
            fields: vec![
                ToolFieldSpec::required_string(
                    "path",
                    "Relative or absolute path to the file.",
                    "Provide a non-empty file path relative to the workspace or an absolute path.",
                )
                .non_empty(),
                ToolFieldSpec::optional_int(
                    "start_line",
                    "1-based starting line number (inclusive).",
                )
                .with_min(1.0)
                .with_error_hint("Provide a 1-based positive integer >= 1 for start_line."),
                ToolFieldSpec::optional_int(
                    "end_line",
                    "1-based ending line number (inclusive).",
                )
                .with_min(1.0)
                .with_error_hint("Provide a 1-based positive integer >= 1 for end_line."),
            ],
            expected_output: OutputContract::new(
                "text",
                "Full file contents, or 1-based line-numbered slice when start_line/end_line are provided.",
                "   1 | fn main() {\n   2 |     println!(\"hello\");\n   3 | }",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "file_not_found",
                    "Target file path does not exist",
                    "Failed to read file '<path>': No such file or directory",
                    "Use list_dir or grep_search to verify the exact file path before retrying.",
                ),
                ToolFailureMode::new(
                    "unreadable_or_binary_file",
                    "File lacks read permissions, is a directory, or contains non-UTF-8 bytes",
                    "Failed to read file '<path>': <io error>",
                    "Verify the target is a readable UTF-8 text file rather than a directory or binary.",
                ),
            ],
            timeout_secs: 15,
            is_custom: false,
        }
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        self.execute_with_context(args, sandbox, None).await
    }

    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&super::SessionToolContext>,
    ) -> Result<String, String> {
        let path_str = args.get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing required parameter 'path'".to_string())?;

        let (_roots, full_path) = resolve_tool_path(sandbox, ctx, path_str).await?;
        let content = fs::read_to_string(&full_path).await
            .map_err(|e| format!("Failed to read file '{}': {}", full_path.display(), e))?;

        let start_line = args.get("start_line").and_then(|v| v.as_u64()).map(|n| n as usize);
        let end_line = args.get("end_line").and_then(|v| v.as_u64()).map(|n| n as usize);

        if start_line.is_none() && end_line.is_none() {
            return Ok(content);
        }

        let lines: Vec<&str> = content.lines().collect();
        let total_lines = lines.len();
        let start = start_line.unwrap_or(1).saturating_sub(1);
        let end = end_line.unwrap_or(total_lines).min(total_lines);

        if start >= total_lines {
            return Ok(format!("(Empty: start_line {} exceeds total file lines {})", start + 1, total_lines));
        }
        // A reversed range is a model mistake, not a slice: `lines[start..end]`
        // with end < start panics, and a panic in one tool call used to take the
        // whole session down. Report it like the out-of-range case above.
        if end < start {
            return Ok(format!(
                "(Empty: end_line {} is before start_line {})",
                end_line.unwrap_or(total_lines),
                start + 1
            ));
        }

        let mut output = String::with_capacity(content.len());
        for (idx, line) in lines[start..end].iter().enumerate() {
            output.push_str(&format!("{:4} | {}\n", start + idx + 1, line));
        }
        Ok(output)
    }
}

// ----------------------------------------------------------------------------
// WriteFilePlugin
// ----------------------------------------------------------------------------
pub struct WriteFilePlugin;

#[async_trait]
impl ToolPlugin for WriteFilePlugin {
    fn name(&self) -> &'static str {
        "write_file"
    }

    fn description(&self) -> &'static str {
        "Write full contents to a file. Overwrites existing files or creates parent directories."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["path", "content"],
            "properties": {
                "path": { "type": "string", "description": "Target file." },
                "content": { "type": "string", "description": "Full content." }
            }
        }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "filesystem".to_string(),
            permission_level: ToolPermission::WorkspaceWrite,
            fields: vec![
                ToolFieldSpec::required_string(
                    "path",
                    "Relative or absolute path to the file. A path owned by another active task's worker is refused (write_file and edit_file are guarded by the task board; shell commands are not).",
                    "Provide a non-empty target file path.",
                )
                .non_empty(),
                ToolFieldSpec::required_string(
                    "content",
                    "Full file content to write.",
                    "Provide the string content to write to the file (may be empty).",
                ),
            ],
            expected_output: OutputContract::new(
                "text",
                "Confirmation message reporting the number of bytes written and target file path.",
                "Successfully wrote 128 bytes to 'src/example.rs'",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "directory_create_failed",
                    "Parent directory hierarchy could not be created",
                    "Failed to create directories for '<path>': <io error>",
                    "Verify the target path is valid and its parent location is writable.",
                ),
                ToolFailureMode::new(
                    "write_failed",
                    "File could not be written (permissions, lock, or path is a directory)",
                    "Failed to write file '<path>': <io error>",
                    "Check file permissions and confirm the path does not point to an existing directory.",
                ),
            ],
            timeout_secs: 15,
            is_custom: false,
        }
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        self.execute_with_context(args, sandbox, None).await
    }

    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&super::SessionToolContext>,
    ) -> Result<String, String> {
        let path_str = args.get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing required parameter 'path'".to_string())?;

        let content = args.get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing required parameter 'content'".to_string())?;

        let (roots, full_path) = resolve_tool_path(sandbox, ctx, path_str).await?;
        check_task_write_ownership(&roots, &full_path, ctx).await?;
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent).await
                .map_err(|e| format!("Failed to create directories for '{}': {}", full_path.display(), e))?;
        }

        fs::write(&full_path, content.as_bytes()).await
            .map_err(|e| format!("Failed to write file '{}': {}", full_path.display(), e))?;

        Ok(format!("Successfully wrote {} bytes to '{}'", content.len(), full_path.display()))
    }
}

// ----------------------------------------------------------------------------
// EditFilePlugin
// ----------------------------------------------------------------------------
pub struct EditFilePlugin;

#[async_trait]
impl ToolPlugin for EditFilePlugin {
    fn name(&self) -> &'static str {
        "edit_file"
    }

    fn description(&self) -> &'static str {
        "Replace exact substring occurrences in an existing file (single target/replacement or atomic multi-hunk `edits` array)."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "required": ["path"],
            "properties": {
                "path": { "type": "string", "description": "File to edit." },
                "target": { "type": "string", "description": "Exact text to replace." },
                "replacement": { "type": "string", "description": "Replacement text." },
                "edits": {
                    "type": "array",
                    "items": { "type": "object" },
                    "description": "Array of {target, replacement} applied atomically."
                }
            }
        }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "filesystem".to_string(),
            permission_level: ToolPermission::WorkspaceWrite,
            fields: vec![
                ToolFieldSpec::required_string(
                    "path",
                    "Relative or absolute path to the file. A path owned by another active task's worker is refused (write_file and edit_file are guarded by the task board; shell commands are not).",
                    "Provide a non-empty path to an existing file.",
                )
                .non_empty(),
                ToolFieldSpec::optional_string(
                    "target",
                    "The exact character sequence to replace (when not using `edits`).",
                )
                .non_empty(),
                ToolFieldSpec::optional_string(
                    "replacement",
                    "The text to replace target with (when not using `edits`).",
                ),
                ToolFieldSpec::optional_array(
                    "edits",
                    "Optional array of `{target, replacement}` objects applied sequentially in one atomic write.",
                ),
            ],
            expected_output: OutputContract::new(
                "text",
                "Confirmation summary reporting the number of exact occurrences replaced.",
                "Successfully replaced 1 occurrence(s) in 'src/main.rs'",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "file_not_found",
                    "Target file does not exist or cannot be read",
                    "Failed to read file '<path>': <io error>",
                    "Verify the file path using list_dir or read_file before editing.",
                ),
                ToolFailureMode::new(
                    "target_not_found",
                    "Exact target substring does not appear in the file",
                    "Target string not found in '<path>'. Ensure exact whitespace matching.",
                    "Read the file lines with read_file and copy the exact target text including indentation.",
                ),
                ToolFailureMode::new(
                    "write_failed",
                    "Updated file contents could not be written back to disk",
                    "Failed to write updated file '<path>': <io error>",
                    "Check filesystem write permissions and ensure the file is not locked.",
                ),
            ],
            timeout_secs: 15,
            is_custom: false,
        }
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        self.execute_with_context(args, sandbox, None).await
    }

    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&super::SessionToolContext>,
    ) -> Result<String, String> {
        let path_str = args.get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing required parameter 'path'".to_string())?;

        let mut edit_pairs: Vec<(&str, &str)> = Vec::new();
        if let Some(arr) = args.get("edits").and_then(|v| v.as_array()) {
            if arr.is_empty() {
                return Err("Parameter 'edits' must be a non-empty array of {target, replacement}.".to_string());
            }
            for item in arr {
                let t = item.get("target").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
                    .ok_or_else(|| "Each item in 'edits' requires a non-empty 'target' string.".to_string())?;
                let r = item.get("replacement").and_then(|v| v.as_str())
                    .ok_or_else(|| "Each item in 'edits' requires a 'replacement' string.".to_string())?;
                edit_pairs.push((t, r));
            }
        } else {
            // An EMPTY target is not a no-op: str::matches("") counts every
            // boundary and str::replace("") splices the replacement between
            // every character, silently rewriting the whole file. The `edits`
            // array already refuses an empty target; this path must agree.
            let target = args.get("target")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing required parameter 'target'".to_string())?;
            let replacement = args.get("replacement")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter 'replacement'".to_string())?;
            edit_pairs.push((target, replacement));
        }

        let (roots, full_path) = resolve_tool_path(sandbox, ctx, path_str).await?;
        check_task_write_ownership(&roots, &full_path, ctx).await?;
        let content = fs::read_to_string(&full_path).await
            .map_err(|e| format!("Failed to read file '{}': {}", full_path.display(), e))?;

        let mut total_count = 0usize;
        let mut working = content;
        for (target, replacement) in edit_pairs {
            let (n, updated) = apply_single_edit(&working, target, replacement, &full_path)?;
            total_count += n;
            working = updated;
        }

        fs::write(&full_path, working.as_bytes()).await
            .map_err(|e| format!("Failed to write updated file '{}': {}", full_path.display(), e))?;

        Ok(format!("Successfully replaced {} occurrence(s) in '{}'", total_count, full_path.display()))
    }
}

fn apply_single_edit(
    content: &str,
    target: &str,
    replacement: &str,
    full_path: &Path,
) -> Result<(usize, String), String> {
        let exact_count = content.matches(target).count();
        if exact_count > 0 {
            return Ok((exact_count, content.replace(target, replacement)));
        }
        // Fall back to line-ending normalized matching (handles Windows CRLF vs LF seamlessly)
        let uses_crlf = content.contains("\r\n");
        let norm_content = content.replace("\r\n", "\n");
        let norm_target = target.replace("\r\n", "\n");
        let norm_count = norm_content.matches(&norm_target).count();
        if norm_count == 0 {
            let mut candidate_needles: Vec<&str> = norm_target
                .lines()
                .map(str::trim)
                .filter(|l| l.len() >= 4)
                .collect();
            candidate_needles.sort_by_key(|l| std::cmp::Reverse(l.len()));
            let anchor_hint = candidate_needles
                .into_iter()
                .find_map(|needle| {
                    norm_content
                        .lines()
                        .enumerate()
                        .find(|(_, line)| line.contains(needle))
                        .map(|(idx, line)| {
                            format!(
                                " Closest line match at line {}: `{}`",
                                idx + 1,
                                line.trim().chars().take(120).collect::<String>()
                            )
                        })
                })
                .unwrap_or_default();
            return Err(format!(
                "Target string not found in '{}'. Ensure exact whitespace matching.{}",
                full_path.display(),
                anchor_hint
            ));
        }
        let norm_repl = replacement.replace("\r\n", "\n");
        let replaced = norm_content.replace(&norm_target, &norm_repl);
        let final_text = if uses_crlf {
            replaced.replace('\n', "\r\n")
        } else {
            replaced
        };
        Ok((norm_count, final_text))
}

// ----------------------------------------------------------------------------
// ListDirPlugin
// ----------------------------------------------------------------------------
pub struct ListDirPlugin;

#[async_trait]
impl ToolPlugin for ListDirPlugin {
    fn name(&self) -> &'static str {
        "list_dir"
    }

    fn description(&self) -> &'static str {
        "List files and directories in a directory with file sizes."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Directory (default '.')." }
            }
        }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "filesystem".to_string(),
            permission_level: ToolPermission::ReadOnly,
            fields: vec![
                ToolFieldSpec::optional_string(
                    "path",
                    "Path to directory (default: current directory).",
                )
                .with_default(json!("."))
                .with_error_hint(
                    "Provide a relative or absolute directory path (omit or use '.' for workspace root).",
                ),
            ],
            expected_output: OutputContract::new(
                "text",
                "Sorted newline-delimited list of [DIR] and [FILE] entries with byte sizes, or an empty directory notice.",
                "[DIR]  src/\n[FILE] Cargo.toml (1024 bytes)",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "dir_not_found",
                    "Target directory path does not exist",
                    "Failed to read directory '<path>': No such file or directory",
                    "Call list_dir with path='.' to inspect top-level workspace directories.",
                ),
                ToolFailureMode::new(
                    "not_a_directory",
                    "Target path is a regular file or lacks read permissions",
                    "Failed to read directory '<path>': <io error>",
                    "Use read_file if the target is a file, or verify directory permissions.",
                ),
            ],
            timeout_secs: 15,
            is_custom: false,
        }
    }

    async fn execute(&self, args: Value, sandbox: &Path) -> Result<String, String> {
        self.execute_with_context(args, sandbox, None).await
    }

    async fn execute_with_context(
        &self,
        args: Value,
        sandbox: &Path,
        ctx: Option<&super::SessionToolContext>,
    ) -> Result<String, String> {
        let path_str = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let (_roots, full_path) = resolve_tool_path(sandbox, ctx, path_str).await?;

        let mut read_dir = fs::read_dir(&full_path).await
            .map_err(|e| format!("Failed to read directory '{}': {}", full_path.display(), e))?;

        let mut entries = Vec::new();
        while let Ok(Some(entry)) = read_dir.next_entry().await {
            let meta = entry.metadata().await.ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let name = entry.file_name().to_string_lossy().to_string();

            if is_dir {
                entries.push(format!("[DIR]  {}/", name));
            } else {
                entries.push(format!("[FILE] {} ({} bytes)", name, size));
            }
        }

        entries.sort();
        if entries.is_empty() {
            Ok(format!("Directory '{}' is empty.", full_path.display()))
        } else {
            Ok(entries.join("\n"))
        }
    }
}

#[cfg(test)]
mod harness_tests {
    use super::*;

    fn unique_sandbox(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "harness_fops_{}_{}",
            tag,
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Round-17 red team P1, reproduced: a junction planted inside an
    /// already-granted root let `write_file` land a file outside the sandbox.
    ///
    /// The bug was that a write target does not exist yet, so canonicalizing it
    /// fails, and the old whole-path fallback read that failure as "cannot prove
    /// an escape" and granted the write - while `read_file` on the same junction
    /// (an existing file, so canonicalization succeeds) was correctly refused.
    ///
    /// A junction needs no elevated privilege on Windows, so this creates the
    /// real thing and drives the real resolver.
    #[test]
    #[cfg(windows)]
    fn a_junction_inside_the_sandbox_cannot_carry_a_write_outside_it() {
        let sandbox = unique_sandbox("junc");
        let outside = sandbox.parent().unwrap().join(format!(
            "harness_fops_junc_outside_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "OUTSIDE-SECRET").unwrap();

        // The junction lives INSIDE the granted root, which is exactly what the
        // granted-root reparse filters never inspect.
        let link = sandbox.join("junc");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output();
        match made {
            Ok(o) if o.status.success() => {}
            // A host that refuses to make links cannot prove the fix here; say so
            // rather than silently passing.
            _ => {
                eprintln!("SKIP: this host refused to create a junction");
                let _ = std::fs::remove_dir_all(&outside);
                let _ = std::fs::remove_dir_all(&sandbox);
                return;
            }
        }
        assert!(
            is_reparse_point(&link),
            "the test fixture must actually be a reparse point"
        );

        // The write path: the file does not exist yet, so its own
        // canonicalization fails - the exact case that used to be granted.
        let escaped = resolve_sandboxed_path(&sandbox, "junc/made-by-agent.txt");
        assert!(
            escaped.is_err(),
            "a write through a junction inside the sandbox must be refused: {:?}",
            escaped
        );
        assert!(
            !outside.join("made-by-agent.txt").exists(),
            "no file may be written outside the sandbox through the junction"
        );

        // ...and the nested-directory variant, where the tool itself would
        // create the missing components.
        let nested = resolve_sandboxed_path(&sandbox, "junc/deep/nested/made-by-agent.txt");
        assert!(
            nested.is_err(),
            "a nested write through a junction must be refused: {:?}",
            nested
        );

        let _ = std::fs::remove_dir_all(&link);
        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&sandbox);
    }

    #[test]
    #[cfg(not(windows))]
    fn a_junction_inside_the_sandbox_cannot_carry_a_write_outside_it() {
        // POSIX equivalent: a directory symlink inside the sandbox.
        let sandbox = unique_sandbox("junc");
        let outside = sandbox.parent().unwrap().join(format!(
            "harness_fops_junc_outside_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&outside).unwrap();
        let link = sandbox.join("junc");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let escaped = resolve_sandboxed_path(&sandbox, "junc/made-by-agent.txt");
        assert!(
            escaped.is_err(),
            "a write through a symlink inside the sandbox must be refused: {:?}",
            escaped
        );
        assert!(!outside.join("made-by-agent.txt").exists());
        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// A brand-new file inside the sandbox must stay WRITABLE - the fix may not
    /// trade a sandbox escape for a broken editor.
    #[test]
    fn a_new_file_inside_the_sandbox_is_still_writable() {
        let sandbox = unique_sandbox("newwrite");
        let ok = resolve_sandboxed_path(&sandbox, "sub/new-file.txt")
            .expect("a new file inside the sandbox must be writable");
        assert!(ok.starts_with(&sandbox), "{ok:?}");
        let deeper = resolve_sandboxed_path(&sandbox, "a/b/c/new.txt")
            .expect("a new file in a not-yet-existing subdirectory must be writable");
        assert!(deeper.starts_with(&sandbox), "{deeper:?}");
        let _ = std::fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn rejects_absolute_input_paths() {
        let sandbox = unique_sandbox("absolute");

        #[cfg(windows)]
        let absolute_paths = [
            r"C:\Windows\System32\drivers\etc\hosts",
            r"\\server\share\file.txt",
        ];
        #[cfg(not(windows))]
        let absolute_paths = ["/etc/passwd", "/root/.ssh/authorized_keys"];

        for bad in absolute_paths {
            let err = resolve_sandboxed_path(&sandbox, bad)
                .expect_err("absolute paths must be rejected");
            assert!(
                err.contains("Path escapes the workspace sandbox"),
                "'{}' should be rejected, got: {}",
                bad,
                err
            );
        }

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn rejects_parent_dir_traversal() {
        let sandbox = unique_sandbox("traversal");

        for bad in [
            r"..\..\x",
            "../x",
            "sub/../../escape.txt",
            r"a\..\..\b.txt",
            "..",
        ] {
            let err = resolve_sandboxed_path(&sandbox, bad)
                .expect_err("'..' components must be rejected");
            assert!(
                err.contains("Path escapes the workspace sandbox"),
                "'{}' should be rejected, got: {}",
                bad,
                err
            );
        }

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    // Windows-only: rooted-without-prefix (`\Windows\...`) and drive-relative
    // (`C:Windows`) paths are not `is_absolute()`, yet they silently replace the
    // sandbox directory when joined, so containment must reject them too.
    #[cfg(windows)]
    #[test]
    fn rejects_rooted_paths_replacing_sandbox() {
        let sandbox = unique_sandbox("rooted");

        for bad in [
            r"\Windows\System32\drivers\etc\hosts",
            r"C:Windows\System32",
        ] {
            let err = resolve_sandboxed_path(&sandbox, bad)
                .expect_err("rooted / drive-relative paths must be rejected");
            assert!(
                err.contains("Path escapes the workspace sandbox"),
                "'{}' should be rejected, got: {}",
                bad,
                err
            );
        }

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn rejects_null_bytes() {
        let sandbox = unique_sandbox("nul");
        let err = resolve_sandboxed_path(&sandbox, "evil\0.txt")
            .expect_err("null bytes must be rejected");
        assert!(err.contains("Path escapes the workspace sandbox"), "{}", err);
        let _ = std::fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn resolves_relative_paths_under_sandbox() {
        let sandbox = unique_sandbox("relative");
        std::fs::create_dir_all(sandbox.join("sub")).unwrap();

        let resolved = resolve_sandboxed_path(&sandbox, "sub/file.txt")
            .expect("relative path should resolve inside the sandbox");
        assert_eq!(resolved, sandbox.join("sub").join("file.txt"));
        assert!(resolved.starts_with(&sandbox));

        // '.' segments are pure noise and must not change the target.
        let dotted = resolve_sandboxed_path(&sandbox, "./sub/./nested/file.txt").unwrap();
        assert_eq!(dotted, sandbox.join("sub").join("nested").join("file.txt"));

        // The sandbox root itself remains addressable (list_dir default).
        let root = resolve_sandboxed_path(&sandbox, ".").unwrap();
        assert_eq!(root, lexically_normalize(&sandbox));

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    #[tokio::test]
    async fn read_file_reports_a_reversed_line_range_instead_of_panicking() {
        let sandbox = unique_sandbox("readrange");
        std::fs::write(sandbox.join("five.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
        let plugin = ReadFilePlugin;

        // start_line past end_line used to reach `lines[start..end]` and panic.
        let out = plugin
            .execute(
                serde_json::json!({ "path": "five.txt", "start_line": 4, "end_line": 2 }),
                &sandbox,
            )
            .await
            .expect("a reversed range must be reported, not abort the session");
        assert!(out.contains("end_line"), "unexpected output: {out}");
        assert!(out.contains("start_line"), "unexpected output: {out}");

        // A normal range still reads, so the guard did not break slicing.
        let out = plugin
            .execute(
                serde_json::json!({ "path": "five.txt", "start_line": 2, "end_line": 3 }),
                &sandbox,
            )
            .await
            .expect("a normal range still reads");
        assert!(out.contains("2 | two"), "unexpected output: {out}");
        assert!(out.contains("3 | three"), "unexpected output: {out}");

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    #[tokio::test]
    async fn edit_file_refuses_an_empty_target() {
        let sandbox = unique_sandbox("empty-target");
        let file = sandbox.join("t.txt");
        std::fs::write(&file, "abc").unwrap();

        // An empty target is not a no-op: replace("") rewrites the whole file.
        let err = EditFilePlugin
            .execute(
                serde_json::json!({ "path": "t.txt", "target": "", "replacement": "X" }),
                &sandbox,
            )
            .await
            .expect_err("an empty target must be refused");
        assert!(err.contains("target"), "unexpected error: {err}");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "abc",
            "the file must be untouched by the refused edit"
        );

        let _ = std::fs::remove_dir_all(&sandbox);
    }

    #[tokio::test]
    async fn edit_file_supports_atomic_multi_hunk_edits() {
        let sandbox = unique_sandbox("multi-edit");
        let file = sandbox.join("sample.txt");
        std::fs::write(&file, "alpha = 1\r\nbeta = 2\r\ngamma = 3\r\n").unwrap();
        let plugin = EditFilePlugin;
        let out = plugin
            .execute(
                serde_json::json!({
                    "path": "sample.txt",
                    "edits": [
                        { "target": "alpha = 1", "replacement": "alpha = 10" },
                        { "target": "gamma = 3", "replacement": "gamma = 30" }
                    ]
                }),
                &sandbox,
            )
            .await
            .expect("multi-edit should succeed");
        assert!(out.contains("2 occurrence(s)"), "{out}");
        let after = std::fs::read_to_string(&file).unwrap();
        assert_eq!(after, "alpha = 10\r\nbeta = 2\r\ngamma = 30\r\n");

        // Atomic check: failing second hunk leaves original file untouched
        let err = plugin
            .execute(
                serde_json::json!({
                    "path": "sample.txt",
                    "edits": [
                        { "target": "alpha = 10", "replacement": "alpha = 99" },
                        { "target": "does_not_exist", "replacement": "x" }
                    ]
                }),
                &sandbox,
            )
            .await
            .unwrap_err();
        assert!(err.contains("Target string not found"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), after);
        let _ = std::fs::remove_dir_all(&sandbox);
    }

    /// F1: the write tools are where an actual write passes, so a claim
    /// another worker holds is refused here - not only at spawn time.
    #[tokio::test]
    async fn write_file_refuses_a_path_another_workers_task_owns() {
        use crate::engine::swarm::{SwarmBoard, TaskDraft};
        use crate::plugins::SessionToolContext;

        let sandbox = unique_sandbox("ownership");
        let board = SwarmBoard::new();
        board
            .create_task(TaskDraft {
                id: Some("T1".into()),
                title: "Own the file".into(),
                deliverable: "owned.txt exists".into(),
                contract: "the owner writes it".into(),
                owned_files: vec!["owned.txt".into()],
                created_by: "coordinator".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        board.claim_task("T1", "sub_owner").await.unwrap();

        let cfg = crate::config::HarnessConfig::default();
        let ctx = SessionToolContext {
            session_id: "ses_unit".into(),
            agent_id: "sub_intruder".into(),
            parent_id: None,
            depth: 1,
            max_depth: 4,
            state: None,
            swarm: Some(board),
            event_tx: None,
            config: cfg.clone(),
            registry: crate::plugins::PluginRegistry::new(&cfg),
            model: std::sync::Arc::new(crate::models::mock_client::MockClient),
            cancel_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            sandbox_roots: Vec::new(),
            pending_context_evictions: None,
        };

        let err = WriteFilePlugin
            .execute_with_context(
                serde_json::json!({ "path": "owned.txt", "content": "x" }),
                &sandbox,
                Some(&ctx),
            )
            .await
            .expect_err("another worker's claim is refused");
        assert!(err.contains("T1") && err.contains("sub_owner"), "{err}");
        assert!(!sandbox.join("owned.txt").exists(), "nothing was written");

        // The owner writes its own claim, and a disjoint path is free.
        let mut owner_ctx = ctx.clone();
        owner_ctx.agent_id = "sub_owner".into();
        WriteFilePlugin
            .execute_with_context(
                serde_json::json!({ "path": "owned.txt", "content": "x" }),
                &sandbox,
                Some(&owner_ctx),
            )
            .await
            .expect("the owner writes");
        WriteFilePlugin
            .execute_with_context(
                serde_json::json!({ "path": "free.txt", "content": "ok" }),
                &sandbox,
                Some(&ctx),
            )
            .await
            .expect("a disjoint path is free");

        // edit_file is guarded by the same hook.
        let err = EditFilePlugin
            .execute_with_context(
                serde_json::json!({ "path": "owned.txt", "target": "x", "replacement": "y" }),
                &sandbox,
                Some(&ctx),
            )
            .await
            .expect_err("edit_file refuses too");
        assert!(err.contains("T1"), "{err}");

        let _ = std::fs::remove_dir_all(&sandbox);
    }
}
