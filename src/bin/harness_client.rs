use deepseek_harness_rs::config::HarnessConfig;
use deepseek_harness_rs::db::HarnessDb;
use deepseek_harness_rs::state::AppState;
use deepseek_harness_rs::web;
use std::net::SocketAddr;
use std::path::PathBuf;

/// Refuse a command line this binary cannot honour, in the shape every binary
/// in this crate shares: what is wrong, then the one command that fixes it.
fn refuse(problem: &str, fix: &str) -> ! {
    eprintln!("harness-client: {problem}");
    eprintln!("  {fix}");
    std::process::exit(2);
}

/// Plain Levenshtein distance over chars. Flags are short, so the table is tiny.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitute = prev[j] + usize::from(ca != cb);
            cur[j + 1] = substitute.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// The known flag closest to `raw`, so an unknown-flag error names the fix and
/// not only the mistake. Past two edits the suggestion would be noise.
fn suggest_flag(raw: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &[
        "--tray",
        "--host",
        "--port",
        "--db",
        "--version",
        "-V",
        "--help",
        "-h",
    ];
    let raw = raw.trim_start_matches('-');
    KNOWN
        .iter()
        .map(|known| (*known, edit_distance(raw, known.trim_start_matches('-'))))
        .filter(|(_, distance)| *distance <= 2)
        .min_by_key(|(_, distance)| *distance)
        .map(|(known, _)| known)
}

/// The value after a flag, or a refusal naming the flag and the fix.
fn value_after(args: &[String], i: &mut usize, flag: &str) -> String {
    match args.get(*i + 1) {
        Some(value) => {
            *i += 1;
            value.clone()
        }
        None => refuse(
            &format!("{flag} needs a value"),
            &format!("usage: harness-client {flag} <value>; run `harness-client --help`"),
        ),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = HarnessConfig::default();
    config.port = 8080;

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("harness-client {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "harness-client {} - standalone client (Web UI + history database)\n\n\
             USAGE:\n  harness-client [OPTIONS]\n\n\
             OPTIONS:\n\
             \x20 --host <ADDR>          Bind address (default: 127.0.0.1)\n\
             \x20 --port <PORT>          Bind port (default: 8080)\n\
             \x20 --db <PATH>            SQLite history database path (default: <sandbox>/harness.db)\n\
             \x20 --tray                 Accepted for parity: this binary is headless and never opens a tray\n\
             \x20 --version, -V          Print version and exit\n\
             \x20 --help, -h             Print this help and exit\n\n\
             ENVIRONMENT:\n\
             \x20 HARNESS_TRAY           Tray preference; a headless binary never opens one\n",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--tray" => {
                // Refused, not silently swallowed: this binary runs headless on
                // another machine, so it never opens a tray. The refusal is a log
                // line, because refusing outright would be a new failure mode.
                eprintln!(
                    "{}",
                    deepseek_harness_rs::tray::headless_tray_refusal(
                        &args,
                        std::env::var("HARNESS_TRAY").ok().as_deref()
                    )
                    .unwrap_or_else(|| "This binary runs headless and never opens a tray.".to_string())
                );
            }
            "--host" => config.host = value_after(&args, &mut i, "--host"),
            "--port" => {
                let raw = value_after(&args, &mut i, "--port");
                config.port = raw.parse::<u16>().unwrap_or_else(|_| {
                    refuse(
                        &format!("invalid --port '{raw}'"),
                        "expected a number in 1..=65535; run `harness-client --help`",
                    )
                });
            }
            "--db" => {
                config.db_path = Some(PathBuf::from(value_after(&args, &mut i, "--db")))
            }
            other if other.starts_with('-') => {
                let fix = match suggest_flag(other) {
                    Some(known) => format!(
                        "did you mean '{known}'? Run `harness-client --help` for the options this binary accepts"
                    ),
                    None => "run `harness-client --help` for the options this binary accepts"
                        .to_string(),
                };
                refuse(&format!("unknown option '{other}'"), &fix);
            }
            other => refuse(
                &format!("unexpected argument '{other}'"),
                "this binary takes options only; run `harness-client --help`",
            ),
        }
        i += 1;
    }

    let db_path = config
        .db_path
        .clone()
        .unwrap_or_else(|| config.sandbox_root.join("harness.db"));
    let db = HarnessDb::open(&db_path)?;
    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    let state = AppState::with_db(config.clone(), db);
    let router = web::build_router(state);

    println!("============================================================");
    println!("   💬 Harness Client (History DB + Multi-Server UI)   ");
    println!("============================================================");
    println!("Web UI            : http://{}", addr);
    println!("SQLite Database   : {}", db_path.display());
    println!("============================================================");

    let listener = tokio::net::TcpListener::bind(addr).await?;
    // Same reason as main.rs: the middleware needs the peer address to decide
    // loopback-admin vs must-hold-an-account.
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
