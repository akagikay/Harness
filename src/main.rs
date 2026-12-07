use deepseek_harness_rs::config::HarnessConfig;
use deepseek_harness_rs::db::HarnessDb;
use deepseek_harness_rs::state::AppState;
use deepseek_harness_rs::web;
use std::net::SocketAddr;
use std::path::PathBuf;
use sysinfo::{Pid, System};

/// Validate an `owner/repo` shape before it is used to build a GitHub API URL.
///
/// `HARNESS_UPDATE_REPO` is read verbatim from the environment and persisted, so
/// anyone who can set an env var or write the `app_config` row chose which
/// repository the harness installs its binary from - the release JSON supplies
/// the `browser_download_url`. The host is pinned to `api.github.com`, so this is
/// not a host pivot, but the repository must at least be well-formed
/// (round-11 updater P2-7).
fn is_valid_repo_slug(slug: &str) -> bool {
    let s = slug.trim();
    if s.is_empty() || s.starts_with('/') || s.ends_with('/') || s.contains("//") {
        return false;
    }
    let mut parts = s.splitn(2, '/');
    let owner = parts.next().unwrap_or("");
    let repo = parts.next().unwrap_or("");
    if owner.is_empty() || repo.is_empty() {
        return false;
    }
    // GitHub owner names: alphanumerics and single hyphens.
    let owner_ok = !owner.starts_with('-')
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    // Repo names additionally allow `_` and `.`.
    let repo_ok = !repo.starts_with('-')
        && !repo.starts_with('.')
        && repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    owner_ok && repo_ok
}

/// The directory crash dumps are written to.
///
/// `--db <path>` wins, then the config's own `db_path`, then the sandbox root -
/// in that order, because a dump describes a database and belongs beside it. An
/// operator running `--db D:\harness\harness.db` should find
/// `D:\harness\debug_*.txt`, not a file in the sandbox they may never look in.
///
/// The parent directory is created if it does not exist: the crash hook runs
/// before anything else has a reason to make it.
fn crash_dump_dir(args: &[String], config: &HarnessConfig) -> PathBuf {
    let explicit = args
        .iter()
        .position(|a| a == "--db")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);
    let dir = explicit
        .or_else(|| config.db_path.clone())
        .unwrap_or_else(|| config.sandbox_root.clone());
    let dir = dir.parent().map(std::path::Path::to_path_buf).unwrap_or(dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = HarnessConfig::default();

    let args: Vec<String> = std::env::args().collect();
    // Install the crash hook AFTER argument parsing, so it points at the
    // directory the db is actually in. Installing before parsing - which is
    // where this started - pointed it at `sandbox_root`, the wrong directory on
    // every `--db <path>` launch: the dump landed beside the sandbox instead of
    // beside the database it describes.
    //
    // The window between process start and here is a few microseconds of arg
    // parsing, which cannot panic in a way worth writing down.
    let crash_dir = deepseek_harness_rs::crash_report::install(&crash_dump_dir(&args, &config));
    // Tell the operator where a crash would land, rather than making them guess
    // once the process is already gone.
    if std::env::var("HARNESS_CRASH_DIR").ok().as_deref() == Some("1") {
        eprintln!("[crash] dumps will be written to {}", crash_dir.display());
    }
    let mut mode = std::env::var("HARNESS_MODE").unwrap_or_else(|_| "standalone".to_string());
    // The tray flag. Default ON for this binary: the tray is how an operator can
    // reach `Open the admin console` without a terminal, and the headless
    // halves cannot open one however they are launched - their own binaries have
    // no tray launch code, and their refusal is keyed on an EXPLICIT ask.
    let mut tray = deepseek_harness_rs::tray::tray_requested(
        &args,
        std::env::var("HARNESS_TRAY").ok().as_deref(),
    );

    // The update repository is read verbatim from the environment and persisted,
    // so it decides which repository a self-update installs its binary from. An
    // operator who typos it should hear about it at startup rather than discover
    // it as a mysterious 502 from the updater (round-11 updater P2-7).
    //
    // `HarnessConfig::default()` above has ALREADY read the variable into
    // `config.update_repo`, so removing the env var is not enough - the config
    // field has to be reset too, or the bad value is what the updater uses.
    let mut ui_harness: Option<PathBuf> = None;
    let mut wgpu_harness: Option<PathBuf> = None;
    let bad_repo = std::env::var("HARNESS_UPDATE_REPO")
        .ok()
        .filter(|v| !v.trim().is_empty() && !is_valid_repo_slug(v));
    if let Some(bad) = bad_repo {
        eprintln!(
            "Invalid HARNESS_UPDATE_REPO '{}': expected owner/repo such as akagikay/Harness. \
             Falling back to akagikay/Harness.",
            bad
        );
        std::env::remove_var("HARNESS_UPDATE_REPO");
        config.update_repo = deepseek_harness_rs::updater::DEFAULT_REPO.to_string();
    }
    // Version/help must exit before any server startup.
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("harness {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "harness {} — ultra-efficient agentic workspace runtime\n\n\
             USAGE:\n  harness [OPTIONS]\n\n\
             OPTIONS:\n\
             \x20 --mode <standalone|server>   Run mode (default: standalone)\n\
             \x20 --host <ADDR>                Bind address (default: 127.0.0.1)\n\
             \x20 --port <PORT>                Bind port (default: 8080)\n\
             \x20 --sandbox <PATH>             Workspace sandbox root\n\
             \x20 --db <PATH>                  SQLite database path\n\
             \x20 --server-id <ID>             Server identity for remote dispatch\n\
             \x20 --remote-allow <PATH>        Root a client-dispatched run may access (repeatable)\n\
             \x20 --check-update               Check GitHub for a newer release\n\
             \x20 --ui-harness <DIR>           Drive the admin console with no window\n\
             \x20                              and no GPU, capture every frame into DIR,\n\
             \x20                              and exit non-zero if a step fails\n\
             \x20 --update                     Download, verify and install the latest release\n\
             \x20 --update-pin <VERSION>       Install (or roll back to) that exact release\n\
             \x20 --tray                       Open the tray + admin console (ON by default)\n\
             \x20 --wgpu                       Open the native wgpu Harness Workspace on startup\n\
             \x20 --no-tray                    Do not open the tray\n\
             \x20 --version, -V                Print version and exit\n\
             \x20 --help, -h                   Print this help and exit\n\n\
             ENVIRONMENT:\n\
             \x20 HARNESS_AUTH_TOKEN           Require a bearer token on /api/*\n\
             \x20 HARNESS_MASTER_KEY           AES-256 key (hex or base64) for stored credentials\n\
             \x20 MODEL_API_KEY, MODEL_API_BASE, MODEL_NAME\n\
             \x20 HARNESS_UPDATE_REPO          owner/repo for auto-update\n\
             \x20 HARNESS_UPDATE_PIN           Pin auto-update to one exact version\n\
             \x20 HARNESS_REMOTE_ROOT_ALLOWLIST  Extra roots for client-dispatched runs\n\
             \x20                                (PATH entries separated by the OS separator)\n",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" if i + 1 < args.len() => {
                mode = args[i + 1].clone();
                i += 1;
            }
            "--host" if i + 1 < args.len() => {
                config.host = args[i + 1].clone();
                i += 1;
            }
            "--port" if i + 1 < args.len() => {
                // An unparseable or out-of-range port used to be silently dropped,
                // so the server bound the 8080 default instead of the port that was
                // asked for - "Listening on : http://127.0.0.1:8080" after
                // `--port 99999`. Fail loudly before any listener exists.
                match args[i + 1].parse::<u16>() {
                    Ok(p) => config.port = p,
                    Err(_) => {
                        eprintln!(
                            "Invalid --port '{}': expected a number in 1..=65535.",
                            args[i + 1]
                        );
                        std::process::exit(2);
                    }
                }
                i += 1;
            }
            "--sandbox" if i + 1 < args.len() => {
                config.sandbox_root = PathBuf::from(&args[i + 1]);
                i += 1;
            }
            "--server-id" if i + 1 < args.len() => {
                config.server_identity = args[i + 1].clone();
                i += 1;
            }
            // Repeatable: each occurrence adds one root the server will grant a
            // client-dispatched run. Without this the field that gates the whole
            // remote-root contract was only reachable by hand-editing the DB row.
            "--remote-allow" if i + 1 < args.len() => {
                let path = PathBuf::from(&args[i + 1]);
                if !config.remote_root_allowlist.iter().any(|p| p == &path) {
                    config.remote_root_allowlist.push(path);
                }
                i += 1;
            }
            "--db" if i + 1 < args.len() => {
                config.db_path = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--tray" => {
                // Explicit, and no longer necessary: the default is ON. It is
                // kept because dropping a documented flag breaks scripts.
                tray = true;
            }
            // The off switch for the default. The tray is ON here, so a script
            // that launches this binary on a machine with no interactive session
            // needs a way to say "no window".
            "--no-tray" => {
                tray = false;
            }
            // The UI harness: drive the admin console and capture what it drew,
            // with no window and no GPU. Headless by design, so the tray is NOT
            // started for it and no server either - it is a test that runs on
            // every build, and it exits with its own status.
            "--ui-harness" if i + 1 < args.len() => {
                ui_harness = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--wgpu-harness" if i + 1 < args.len() => {
                wgpu_harness = Some(PathBuf::from(&args[i + 1]));
                i += 1;
            }
            "--update-pin" if i + 1 < args.len() => {
                // `--update-pin --update` used to swallow the next flag and then
                // have the loop skip it, silently starting a server on 8080 with
                // the cwd as its sandbox. Validate at parse time instead of at
                // check time, so the mistake is reported where it was made.
                let pin = args[i + 1].clone();
                if pin.starts_with('-') {
                    eprintln!(
                        "Invalid --update-pin '{}': expected a version such as 1.2.3, not another flag.",
                        pin
                    );
                    std::process::exit(2);
                }
                if !pin.is_empty()
                    && !deepseek_harness_rs::updater::is_valid_version_pin(&pin)
                {
                    eprintln!(
                        "Invalid --update-pin '{}': expected a dotted version such as 1.2.3 (optionally v-prefixed).",
                        pin
                    );
                    std::process::exit(2);
                }
                config.update_pin_version = pin;
                i += 1;
            }
            "--check-update" => {
                let repo = config.update_repo.clone();
                let pin = config.update_pin_version.clone();
                match deepseek_harness_rs::updater::check_pinned(&repo, env!("CARGO_PKG_VERSION"), &pin).await {
                    Ok(info) if info.available => {
                        println!(
                            "Update available: {} -> {} ({}){}",
                            info.current_version,
                            info.latest_version,
                            info.html_url,
                            if info.pinned { " [pinned]" } else { "" }
                        );
                    }
                    Ok(info) if info.pinned => {
                        println!("Pinned to v{} (running v{}).", info.latest_version, info.current_version)
                    }
                    Ok(info) => println!("Up to date (v{}).", info.current_version),
                    Err(e) => eprintln!("Update check failed: {e}"),
                }
                return Ok(());
            }
            "--update" => {
                let repo = config.update_repo.clone();
                let pin = config.update_pin_version.clone();
                let dest = std::env::temp_dir().join("harness-update");
                match deepseek_harness_rs::updater::update_now_pinned(
                    &repo,
                    env!("CARGO_PKG_VERSION"),
                    &pin,
                    &dest,
                )
                .await
                {
                    Ok(info) if info.available => {
                        println!(
                            "Installed v{} (was v{}). Restarting...",
                            info.latest_version, info.current_version
                        );
                        return Ok(());
                    }
                    Ok(info) if info.pinned => {
                        println!("Pinned to v{} (already running it).", info.latest_version);
                        return Ok(());
                    }
                    Ok(info) => {
                        println!("Already up to date (v{}).", info.current_version);
                        return Ok(());
                    }
                    Err(e) => {
                        eprintln!("Update failed: {e}");
                        return Err(e.into());
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }

    // The UI harness runs headless and EXITS: it drives the admin console and
    // captures what it drew, with no window, no GPU, no tray and no server, and
    // answers with a status so it is a test that can be run on every build.
    // Parsed beside `--tray` and run before any server starts, because the tray
    // is NOT started for it - it is headless by design.
    if let Some(dir) = ui_harness {
        let status = deepseek_harness_rs::tray::run_ui_harness(&dir);
        std::process::exit(status);
    }
    if let Some(dir) = wgpu_harness {
        let status = deepseek_harness_rs::wgpu_workspace::run_wgpu_harness(&dir);
        std::process::exit(status);
    }

    if let Ok(port_str) = std::env::var("PORT") {
        if let Ok(p) = port_str.parse::<u16>() {
            config.port = p;
        }
    }
    if let Ok(host_str) = std::env::var("HOST") {
        config.host = host_str;
    }
    if let Ok(db_str) = std::env::var("HARNESS_DB_PATH") {
        if !db_str.trim().is_empty() {
            config.db_path = Some(PathBuf::from(db_str));
        }
    }
    // The server-owned allowlist of roots a client-dispatched run may reach.
    // Without an env var or a flag, the field that gates the whole remote-root
    // contract was only reachable by hand-editing the SQLite config row - and the
    // 409 message tells the operator to change exactly that.
    if let Ok(list) = std::env::var("HARNESS_REMOTE_ROOT_ALLOWLIST") {
        let separator = if cfg!(windows) { ';' } else { ':' };
        for entry in list.split(separator) {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            let path = PathBuf::from(trimmed);
            if !config.remote_root_allowlist.iter().any(|p| p == &path) {
                config.remote_root_allowlist.push(path);
            }
        }
    }

    // The default project is seeded beside the executable before the flags are
    // applied; with an explicit `--sandbox` it must live INSIDE that workspace,
    // otherwise the sandbox stays empty and everything the agent writes lands in
    // the build-output tree.
    config.relocate_default_project_into_sandbox();

    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    let is_server_only = mode.eq_ignore_ascii_case("server");

    // Fail safe: a non-loopback bind exposes a fully privileged API. Require a
    // token in that case so the harness cannot be driven by any local webpage.
    if !web::security::is_loopback_bind(&config.host) && config.auth_token.trim().is_empty() {
        return Err(
            "Refusing to bind to a non-loopback address without HARNESS_AUTH_TOKEN set. \
             Set HARNESS_AUTH_TOKEN or bind 127.0.0.1."
                .into(),
        );
    }

    let mut db_for_shutdown: Option<HarnessDb> = None;
    let state = if is_server_only {
        AppState::new(config.clone())
    } else {
        let db_path = config
            .db_path
            .clone()
            .unwrap_or_else(|| config.sandbox_root.join("harness.db"));
        let db = HarnessDb::open(&db_path)?;
        db_for_shutdown = Some(db.clone());
        AppState::with_db(config.clone(), db)
    };

    // Start the automation scheduler and automatic restart recovery (not in pure execution-server mode).
    if !is_server_only {
        deepseek_harness_rs::automation_runner::spawn_scheduler(std::sync::Arc::new(state.clone()));
        deepseek_harness_rs::web::handlers::spawn_boot_recovery(state.clone());
    }

    let router = if is_server_only {
        web::build_server_router(state.clone())
    } else {
        web::build_router(state.clone())
    };

    // Background auto-update: check, download with progress, verify, install,
    // and relaunch - fully automatic on launch (unless disabled in settings).
    // The pipeline reads the live config itself, so the settings toggles take
    // effect without a restart. Execution-server mode only reports availability.
    if !is_server_only {
        deepseek_harness_rs::auto_update::spawn(
            std::sync::Arc::new(state.clone()),
            env!("CARGO_PKG_VERSION"),
        );
    } else {
        let repo = {
            let conf = state.config.read().await;
            conf.update_repo.clone()
        };
        tokio::spawn(async move {
            match deepseek_harness_rs::updater::check(&repo, env!("CARGO_PKG_VERSION")).await {
                Ok(info) if info.available => println!(
                    "Update available: v{} -> v{} ({})",
                    info.current_version, info.latest_version, info.html_url
                ),
                Ok(_) => {}
                Err(e) => eprintln!("[harness-update] check failed: {e}"),
            }
        });
    }

    let mut sys = System::new();
    let pid = Pid::from_u32(std::process::id());
    sys.refresh_process(pid);
    let start_rss = sys
        .process(pid)
        .map(|p| p.memory() as f64 / 1024.0 / 1024.0)
        .unwrap_or(0.0);

    println!("============================================================");
    println!(
        "              🦀 Harness Workspace Runtime v{}           ",
        env!("CARGO_PKG_VERSION")
    );
    println!("============================================================");
    println!("Mode                : {}", mode);
    println!("Listening on        : http://{}", addr);
    println!("Workspace Sandbox   : {}", config.sandbox_root.display());
    if !is_server_only {
        let db_p = config
            .db_path
            .clone()
            .unwrap_or_else(|| config.sandbox_root.join("harness.db"));
        println!("SQLite Database     : {}", db_p.display());
    }
    println!("Starting RSS RAM    : {:.2} MB", start_rss);
    println!("============================================================");

    // A relaunched process can start before its predecessor released the port, so
    // retry briefly instead of crashing (this is the normal update path).
    let listener =
        deepseek_harness_rs::updater::bind_with_retry(addr, std::time::Duration::from_secs(30))
            .await?;

    // The tray runs on its own thread: `#[tokio::main]` owns this one for the life
    // of the process, and a windowing event loop wants to own the thread it runs
    // on. It is a detached, non-joined thread - it lives as long as the process.
    if tray {
        // Only the standalone binary reaches this line. `harness-server` and
        // `harness-client` have their own binaries with no such call site, so the
        // headless halves cannot open a tray however they are launched.
        let base_url = format!("http://127.0.0.1:{}", config.port);
        let open_wgpu = deepseek_harness_rs::wgpu_workspace::workspace_requested(&args);
        let tray_db = db_for_shutdown.clone().map(std::sync::Arc::new).unwrap_or_else(|| {
            // Server-only mode has no local database, and a tray that could not
            // read one would be useless: refuse loudly instead of half-opening.
            std::sync::Arc::new(HarnessDb::open_in_memory().expect("an in-memory tray db"))
        });
        std::thread::spawn(move || {
            deepseek_harness_rs::tray::run_tray_with_workspace(base_url, tray_db, open_wgpu);
        });
    }

    // `with_connect_info` is what lets the security middleware see the peer
    // address, and the peer address is what decides the harness's outermost trust
    // boundary: loopback is trusted admin, and anything else must hold a real
    // account. Without it the middleware cannot tell the two apart.
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    // Reclaim storage + checkpoint WAL on clean shutdown (best-effort).
    if let Some(db) = db_for_shutdown {
        match db.optimize() {
            Ok(()) => println!("Database checkpointed and optimized."),
            Err(e) => eprintln!("[harness-db] shutdown optimize failed: {e}"),
        }
    }

    println!("\nHarness shut down cleanly.");
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    println!("\nShutdown signal received, draining active tasks...");
}
