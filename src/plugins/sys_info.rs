use async_trait::async_trait;
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use sysinfo::{Disks, Pid, System};
use tokio::process::Command;
use tokio::time::timeout;

use super::contract::{OutputContract, ToolContract, ToolFailureMode, ToolPermission};
use super::ToolPlugin;

pub struct SysInfoPlugin;

#[async_trait]
impl ToolPlugin for SysInfoPlugin {
    fn name(&self) -> &'static str {
        "sys_info"
    }

    fn description(&self) -> &'static str {
        "Get host hardware, OS, memory/CPU usage, workspace disk space, and the developer toolchain on PATH (python, node/JavaScript, rustc, cargo, go, java, dotnet, gcc, clang, cl, zig, git, docker, powershell, bash). Every tool is probed once, concurrently, with a 5-second cap, so a missing tool is reported as not found rather than failing the call."
    }

    fn advertised_schema(&self) -> Option<Value> {
        Some(json!({ "type": "object", "properties": {} }))
    }

    fn contract(&self) -> ToolContract {
        ToolContract {
            name: self.name().to_string(),
            description: self.description().to_string(),
            category: "system".to_string(),
            permission_level: ToolPermission::ReadOnly,
            fields: vec![],
            expected_output: OutputContract::new(
                "text",
                "Human-readable diagnostics: OS and kernel, hostname, CPU architecture and logical cores, host RAM, harness RSS memory, PID, workspace disk free/total, then one line per developer tool with its version and path - or 'not found'. Probes run concurrently with a 5-second cap each, so the toolchain section can take a few seconds when tools are present.",
                "System Information:\n - OS: Windows (Kernel: 10.0)\n - Hostname: DESKTOP-ABC123\n - Architecture: x86_64\n - CPUs: 8 logical cores\n - Host Memory: 8192.0 MB used / 16384.0 MB total\n - Workspace Disk: 120.5 GB free / 476.9 GB total (C:\\)\n - Harness Process RSS Memory: 12.50 MB (Ultra-low footprint!)\n - Process ID: 4242\n\nDeveloper Toolchain (each probe capped at 5s):\n - python: Python 3.12.4  [C:\\Python312\\python.exe]\n - node (JavaScript runtime): v20.11.0  [C:\\Program Files\\nodejs\\node.exe]\n - go: not found",
            ),
            failure_modes: vec![
                ToolFailureMode::new(
                    "invalid_args",
                    "Arguments passed as a non-object JSON value",
                    "Contract violation for tool 'sys_info': arguments must be a JSON object",
                    "Call sys_info with an empty JSON object {}.",
                ),
                ToolFailureMode::new(
                    "partial_host_metadata",
                    "OS or kernel metadata unavailable on the current platform",
                    "Fields may report 'Unknown' if restricted by OS permissions",
                    "Use bash for platform-specific hardware diagnostics if detailed OS metadata is missing.",
                ),
            ],
            timeout_secs: 10,
            is_custom: false,
        }
    }

    async fn execute(&self, _args: Value, sandbox: &Path) -> Result<String, String> {
        let mut sys = System::new();
        sys.refresh_memory();
        sys.refresh_cpu();

        let pid = Pid::from_u32(std::process::id());
        sys.refresh_process(pid);

        let process_mem_mb = sys.process(pid)
            .map(|p| p.memory() as f64 / 1024.0 / 1024.0)
            .unwrap_or(0.0);

        let total_mem_mb = sys.total_memory() as f64 / 1024.0 / 1024.0;
        let used_mem_mb = sys.used_memory() as f64 / 1024.0 / 1024.0;

        let os_name = System::name().unwrap_or_else(|| "Unknown".into());
        let kernel = System::kernel_version().unwrap_or_else(|| "Unknown".into());
        let hostname = System::host_name().unwrap_or_else(|| "Unknown".into());
        let arch = System::cpu_arch().unwrap_or_else(|| "Unknown".into());
        let cpu_count = sys.cpus().len();

        let disk = workspace_disk(sandbox);
        let tools = collect_toolchain().await;

        let mut out = format!(
            "System Information:\n\
             - OS: {} (Kernel: {})\n\
             - Hostname: {}\n\
             - Architecture: {}\n\
             - CPUs: {} logical cores\n\
             - Host Memory: {:.1} MB used / {:.1} MB total\n",
            os_name, kernel, hostname, arch, cpu_count, used_mem_mb, total_mem_mb
        );
        match disk {
            Some((mount, total, available)) => out.push_str(&format!(
                " - Workspace Disk: {:.1} GB free / {:.1} GB total ({})\n",
                available as f64 / GIB,
                total as f64 / GIB,
                mount
            )),
            None => out.push_str(" - Workspace Disk: Unknown\n"),
        }
        out.push_str(&format!(
            " - Harness Process RSS Memory: {:.2} MB (Ultra-low footprint!)\n\
             - Process ID: {}\n\n\
             Developer Toolchain (each probe capped at {}s):\n",
            process_mem_mb,
            pid,
            PROBE_TIMEOUT.as_secs()
        ));
        for tool in &tools {
            out.push_str(" - ");
            out.push_str(&tool.render());
            out.push('\n');
        }
        Ok(out)
    }
}

// ============================================================================
// Developer toolchain inventory
// ============================================================================

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// How long any single tool may take to answer before it is cut off. Probes
/// run concurrently, so this is also the worst case for the whole section -
/// a tool that hangs costs its own 5 seconds, not everyone else's.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest version line kept from a tool. A first line is meant to be a
/// version, not a transcript, and a hostile or chatty executable must not be
/// able to dump kilobytes into the tool result.
const MAX_VERSION_CHARS: usize = 200;

/// The harness's own credentials must not ride along into a probed tool: a
/// probe asks "which version", not "run with my keys". Same targeted denylist
/// as `bash` - a blanket `env_clear()` would starve legitimate toolchains of
/// PATH, SystemRoot and the rest of the environment they need to start.
const HARNESS_SECRET_ENV: &[&str] = &[
    "HARNESS_AUTH_TOKEN",
    "HARNESS_MASTER_KEY",
    "MODEL_API_KEY",
    "MODEL_API_BASE",
    "TINYFISH_API_KEY",
];

/// One tool to look for on PATH and the argument that makes it print a version.
struct ProbeSpec {
    /// Label in the output. Usually the tool; `node` carries the JavaScript
    /// runtime label because Node IS the JavaScript runtime on this harness.
    name: &'static str,
    /// Executable names to try, in order (python3 before python, pwsh before
    /// powershell). Looked up in PATH directly, never through a shell.
    programs: &'static [&'static str],
    args: &'static [&'static str],
}

const PROBES: &[ProbeSpec] = &[
    ProbeSpec { name: "python", programs: &["python3", "python"], args: &["--version"] },
    // Node is the JavaScript runtime, so it is reported once, here, labelled -
    // there is no separate "javascript" executable to probe.
    ProbeSpec { name: "node (JavaScript runtime)", programs: &["node"], args: &["--version"] },
    ProbeSpec { name: "rustc", programs: &["rustc"], args: &["--version"] },
    ProbeSpec { name: "cargo", programs: &["cargo"], args: &["--version"] },
    ProbeSpec { name: "go", programs: &["go"], args: &["version"] },
    ProbeSpec { name: "java", programs: &["java"], args: &["-version"] },
    ProbeSpec { name: "dotnet", programs: &["dotnet"], args: &["--version"] },
    ProbeSpec { name: "gcc", programs: &["gcc"], args: &["--version"] },
    ProbeSpec { name: "clang", programs: &["clang"], args: &["--version"] },
    ProbeSpec { name: "cl (MSVC)", programs: &["cl"], args: &["--version"] },
    ProbeSpec { name: "zig", programs: &["zig"], args: &["cc", "--version"] },
    ProbeSpec { name: "git", programs: &["git"], args: &["--version"] },
    ProbeSpec { name: "docker", programs: &["docker"], args: &["--version"] },
    // Windows PowerShell 5.1 has no `-Version` switch - it reads the flag as a
    // command and prints an error - while `$PSVersionTable` answers on both
    // Windows PowerShell and pwsh. `pwsh -Version` would work, but one probe
    // for both shells is simpler and the constant argument is not a shell
    // string built from anything the caller sent.
    ProbeSpec {
        name: "powershell",
        programs: &["pwsh", "powershell"],
        args: &["-NoProfile", "-Command", "$PSVersionTable.PSVersion.ToString()"],
    },
    ProbeSpec { name: "bash", programs: &["bash"], args: &["--version"] },
];

/// The result of one probe, in the shape the tool reports:
/// `{name, found, version, path}`. A missing tool is `found: false` with a
/// null version and path - it is data, never an error.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolInfo {
    name: &'static str,
    found: bool,
    version: Option<String>,
    path: Option<PathBuf>,
}

impl ToolInfo {
    fn missing(name: &'static str) -> Self {
        Self { name, found: false, version: None, path: None }
    }

    /// `name: version  [path]`, `name: found, no version reported  [path]`,
    /// or `name: not found`.
    ///
    /// A tool that timed out or printed nothing is still `found`: the file is
    /// on PATH, it just did not say which version it is.
    fn render(&self) -> String {
        match (self.found, &self.version, &self.path) {
            (true, Some(version), Some(path)) => {
                format!("{}: {}  [{}]", self.name, version, path.display())
            }
            (true, _, Some(path)) => {
                format!("{}: found, no version reported  [{}]", self.name, path.display())
            }
            (true, _, None) => format!("{}: found, no version reported", self.name),
            (false, _, _) => format!("{}: not found", self.name),
        }
    }
}

/// Resolve the first name in `programs` that exists in `path_var`.
///
/// A plain directory walk, not a shell: no program name is ever interpolated
/// into a command line, and on Windows PATHEXT decides which suffixes count
/// (a bare `git` file is still tried first, as it is on Unix).
fn resolve_program(programs: &[&str], path_var: Option<&OsStr>) -> Option<PathBuf> {
    let path_var = path_var?;
    let dirs: Vec<PathBuf> = std::env::split_paths(path_var).collect();

    for name in programs {
        for dir in &dirs {
            let exact = dir.join(name);
            if exact.is_file() {
                return Some(exact);
            }
            #[cfg(target_os = "windows")]
            {
                for ext in executable_extensions() {
                    let candidate = dir.join(format!("{name}{ext}"));
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    None
}

/// PATHEXT as a list, defaulting to the Windows default when unset.
#[cfg(target_os = "windows")]
fn executable_extensions() -> Vec<String> {
    std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .filter_map(|ext| {
            let ext = ext.trim();
            if ext.is_empty() {
                None
            } else if ext.starts_with('.') {
                Some(ext.to_string())
            } else {
                Some(format!(".{ext}"))
            }
        })
        .collect()
}

/// Probe one tool, bounded by `limit`. Never returns an error: a tool that is
/// absent, fails to spawn, or hangs is reported in `ToolInfo` instead.
async fn probe_tool(spec: &ProbeSpec, path_var: Option<&OsStr>, limit: Duration) -> ToolInfo {
    let Some(path) = resolve_program(spec.programs, path_var) else {
        return ToolInfo::missing(spec.name);
    };

    let mut cmd = Command::new(&path);
    cmd.args(spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A cut probe must not leave the child running behind the future.
        .kill_on_drop(true);
    for secret in HARNESS_SECRET_ENV {
        cmd.env_remove(secret);
    }

    match timeout(limit, cmd.output()).await {
        Ok(Ok(out)) => ToolInfo {
            name: spec.name,
            found: true,
            version: first_version_line(&out.stdout, &out.stderr),
            path: Some(path),
        },
        // Timeout or spawn failure: the executable is on PATH, it just could
        // not tell us a version. Report it and let the other probes finish.
        Ok(Err(_)) | Err(_) => ToolInfo {
            name: spec.name,
            found: true,
            version: None,
            path: Some(path),
        },
    }
}

/// Probe every tool concurrently so the whole section is bounded by one
/// timeout, not by the number of tools.
async fn collect_toolchain() -> Vec<ToolInfo> {
    let path_var = std::env::var_os("PATH");
    let path_ref = path_var.as_ref().map(|p| p.as_os_str());
    let probes = PROBES
        .iter()
        .map(|spec| probe_tool(spec, path_ref, PROBE_TIMEOUT));
    futures_util::future::join_all(probes).await
}

/// The first non-empty line of stdout, else of stderr, clipped to
/// `MAX_VERSION_CHARS`.
///
/// Tools disagree about the stream: python and node print to stdout, java and
/// older pythons print their version to stderr. Both are read, stdout first.
fn first_version_line(stdout: &[u8], stderr: &[u8]) -> Option<String> {
    fn first_line(bytes: &[u8]) -> Option<String> {
        let text = String::from_utf8_lossy(bytes);
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| line.chars().take(MAX_VERSION_CHARS).collect())
    }
    first_line(stdout).or_else(|| first_line(stderr))
}

/// Total and available space of the disk that holds the workspace, with its
/// mount point. The longest matching mount point wins, so a workspace on
/// `/home` is not attributed to `/`.
fn workspace_disk(path: &Path) -> Option<(String, u64, u64)> {
    let root = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let needle = root.to_string_lossy().to_ascii_lowercase();

    let disks = Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter_map(|disk| {
            let mount = disk.mount_point().to_string_lossy().to_string();
            if needle.starts_with(&mount.to_ascii_lowercase()) {
                Some((mount, disk.total_space(), disk.available_space()))
            } else {
                None
            }
        })
        .max_by_key(|(mount, _, _)| mount.len())
}

#[cfg(test)]
mod harness_tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    /// A throwaway directory that removes itself, so a failed assertion does
    /// not leave stubs in the temp dir.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "harness_sys_info_{}_{}",
                tag,
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn path_var(&self) -> std::ffi::OsString {
            self.0.as_os_str().to_os_string()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn make_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Compare paths the way the platform does: Windows is case-insensitive
    /// and PATHEXT decides the extension's case (`python3.BAT` is the stub
    /// written as `python3.bat`), while Unix is exact.
    fn same_path(a: &Path, b: &Path) -> bool {
        if cfg!(windows) {
            a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
        } else {
            a == b
        }
    }

    /// A stub executable that prints `version` and exits - a .bat on Windows,
    /// a shell script elsewhere, which is exactly how a real python/node
    /// resolves through PATH on each platform.
    fn write_stub(dir: &Path, name: &str, version: &str) -> PathBuf {
        #[cfg(target_os = "windows")]
        {
            let path = dir.join(format!("{name}.bat"));
            fs::write(&path, format!("@echo off\r\necho {version}\r\n")).unwrap();
            path
        }
        #[cfg(not(target_os = "windows"))]
        {
            let path = dir.join(name);
            fs::write(&path, format!("#!/bin/sh\necho '{version}'\n")).unwrap();
            make_executable(&path);
            path
        }
    }

    /// A stub that never answers in time. `ping` is the portable sleep in a
    /// batch file: `timeout` refuses to run with a redirected stdin.
    fn write_hanging_stub(dir: &Path, name: &str) -> PathBuf {
        #[cfg(target_os = "windows")]
        {
            let path = dir.join(format!("{name}.bat"));
            fs::write(&path, "@echo off\r\nping -n 5 127.0.0.1 >nul\r\n").unwrap();
            path
        }
        #[cfg(not(target_os = "windows"))]
        {
            let path = dir.join(name);
            fs::write(&path, "#!/bin/sh\nsleep 4\n").unwrap();
            make_executable(&path);
            path
        }
    }

    /// The core promise of the inventory: a tool on PATH is reported under its
    /// label, with the FIRST line of its version output and the path it came
    /// from. The fake PATH proves resolution went through PATH, not a shell.
    #[tokio::test]
    async fn a_stub_on_path_is_found_with_its_label_version_and_path() {
        let dir = TempDir::new("found");
        let stub = write_stub(dir.path(), "python3", "Python 3.99.0");
        let path_var = dir.path_var();
        let spec = ProbeSpec {
            name: "python",
            programs: &["python3", "python"],
            args: &["--version"],
        };

        let tool = probe_tool(&spec, Some(path_var.as_os_str()), PROBE_TIMEOUT).await;

        assert_eq!(tool.name, "python", "the label is the runtime, not the executable");
        assert!(tool.found, "the stub is on the fake PATH");
        assert_eq!(tool.version.as_deref(), Some("Python 3.99.0"));
        let reported = tool.path.expect("a found tool reports where it was found");
        assert!(
            same_path(&reported, &stub),
            "the reported path must be the executable PATH resolved: {} vs {}",
            reported.display(),
            stub.display()
        );
    }

    /// A missing tool is data, not a failure: found:false, null version and
    /// path. `probe_tool` has no error channel at all, which is the point.
    #[tokio::test]
    async fn a_missing_tool_is_reported_not_failed() {
        let dir = TempDir::new("missing");
        let path_var = dir.path_var();
        let spec = ProbeSpec { name: "go", programs: &["go"], args: &["version"] };

        let tool = probe_tool(&spec, Some(path_var.as_os_str()), PROBE_TIMEOUT).await;

        assert_eq!(tool.name, "go");
        assert!(!tool.found);
        assert_eq!(tool.version, None);
        assert_eq!(tool.path, None);
        assert_eq!(tool.render(), "go: not found");
    }

    /// A hanging probe is cut at its own timeout instead of blocking the tool,
    /// and what is left is still an honest report: the executable exists, so
    /// found is true, but no version was learned.
    #[tokio::test]
    async fn a_hanging_probe_is_cut_at_the_timeout() {
        let dir = TempDir::new("hang");
        write_hanging_stub(dir.path(), "slowpoke");
        let path_var = dir.path_var();
        let spec = ProbeSpec { name: "slowpoke", programs: &["slowpoke"], args: &[] };
        let limit = Duration::from_millis(300);

        let started = Instant::now();
        let tool = probe_tool(&spec, Some(path_var.as_os_str()), limit).await;
        let elapsed = started.elapsed();

        assert!(tool.found, "the executable is on PATH even though it never answered");
        assert_eq!(tool.version, None, "a cut probe reports no version");
        assert!(elapsed >= limit, "it must wait for the timeout: {elapsed:?}");
        assert!(
            elapsed < Duration::from_secs(3),
            "the stub sleeps ~4s; the probe must be cut, not awaited: {elapsed:?}"
        );
    }

    /// Version parsing: first non-empty line, stdout before stderr, empty
    /// output is null, and a giant line is clipped rather than passed on.
    #[test]
    fn the_version_is_the_first_non_empty_line_and_falls_back_to_stderr() {
        assert_eq!(
            first_version_line(b"\n v1.2.3 \nsecond line\n", b""),
            Some("v1.2.3".to_string())
        );
        assert_eq!(
            first_version_line(b"", b"\njava version \"17\"\nmore\n"),
            Some("java version \"17\"".to_string())
        );
        assert_eq!(first_version_line(b"", b""), None);
        assert_eq!(
            first_version_line(b"stdout wins\n", b"stderr loses\n"),
            Some("stdout wins".to_string())
        );

        let huge = vec![b'x'; MAX_VERSION_CHARS + 500];
        let clipped = first_version_line(&huge, b"").expect("a line was present");
        assert_eq!(
            clipped.chars().count(),
            MAX_VERSION_CHARS,
            "the version line is bounded, not a transcript"
        );
    }

    /// The inventory must stay comprehensive and each label unique - this is
    /// the regression pin for "comprehensive details" rather than the old
    /// OS/CPU/memory-only report.
    #[test]
    fn the_probe_list_covers_the_environment_inventory() {
        let names: Vec<&str> = PROBES.iter().map(|p| p.name).collect();
        for expected in [
            "python", "node", "rustc", "cargo", "go", "java", "dotnet", "gcc", "clang", "cl",
            "zig", "git", "docker", "powershell", "bash",
        ] {
            assert!(
                names.iter().any(|n| n.starts_with(expected)),
                "no probe for '{expected}': {names:?}"
            );
        }

        let mut deduped = names.clone();
        deduped.sort_unstable();
        deduped.dedup();
        assert_eq!(deduped.len(), names.len(), "probe labels must be unique: {names:?}");

        // Node is the JavaScript runtime: reported exactly once, under a label
        // that says so, and never as a second "javascript" probe.
        let js: Vec<&ProbeSpec> = PROBES.iter().filter(|p| p.name.contains("JavaScript")).collect();
        assert_eq!(js.len(), 1, "the JavaScript runtime is reported once: {names:?}");
        assert_eq!(js[0].programs, &["node"]);
    }
}
