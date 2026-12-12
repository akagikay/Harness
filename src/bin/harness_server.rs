use deepseek_harness_rs::config::HarnessConfig;
use deepseek_harness_rs::state::AppState;
use deepseek_harness_rs::web;
use std::net::SocketAddr;
use std::path::PathBuf;

/// Refuse a command line this binary cannot honour, in the shape every binary
/// in this crate shares: what is wrong, then the one command that fixes it.
fn refuse(problem: &str, fix: &str) -> ! {
    eprintln!("harness-server: {problem}");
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
        "--sandbox",
        "--id",
        "--server-id",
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
            &format!("usage: harness-server {flag} <value>; run `harness-server --help`"),
        ),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = HarnessConfig::default();
    config.port = 8081;
    config.server_identity = std::env::var("HARNESS_SERVER_ID").unwrap_or_else(|_| "server-1".to_string());

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("harness-server {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "harness-server {} - headless tool execution server\n\n\
             USAGE:\n  harness-server [OPTIONS]\n\n\
             OPTIONS:\n\
             \x20 --host <ADDR>          Bind address (default: 127.0.0.1)\n\
             \x20 --port <PORT>          Bind port (default: 8081; env PORT overrides)\n\
             \x20 --sandbox <PATH>       Workspace sandbox root\n\
             \x20 --id, --server-id <ID> Server identity (env HARNESS_SERVER_ID; default: server-1)\n\
             \x20 --tray                 Accepted for parity: this binary is headless and never opens a tray\n\
             \x20 --version, -V          Print version and exit\n\
             \x20 --help, -h             Print this help and exit\n\n\
             ENVIRONMENT:\n\
             \x20 HARNESS_SERVER_ID      Default server identity (--id overrides)\n\
             \x20 PORT                   Bind port (overrides --port)\n\
             \x20 HARNESS_AUTH_TOKEN     Required when binding a non-loopback address\n\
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
                        "expected a number in 1..=65535; run `harness-server --help`",
                    )
                });
            }
            "--sandbox" => {
                config.sandbox_root = PathBuf::from(value_after(&args, &mut i, "--sandbox"))
            }
            "--id" | "--server-id" => {
                let flag = args[i].clone();
                config.server_identity = value_after(&args, &mut i, &flag);
            }
            other if other.starts_with('-') => {
                let fix = match suggest_flag(other) {
                    Some(known) => format!(
                        "did you mean '{known}'? Run `harness-server --help` for the options this binary accepts"
                    ),
                    None => "run `harness-server --help` for the options this binary accepts"
                        .to_string(),
                };
                refuse(&format!("unknown option '{other}'"), &fix);
            }
            other => refuse(
                &format!("unexpected argument '{other}'"),
                "this binary takes options only; run `harness-server --help`",
            ),
        }
        i += 1;
    }
    if let Ok(port_str) = std::env::var("PORT") {
        if let Ok(p) = port_str.parse::<u16>() {
            config.port = p;
        }
    }

    let addr: SocketAddr = format!("{}:{}", config.host, config.port).parse()?;
    // Fail safe: never expose the tool-execution API on a non-loopback address
    // without a token. The server router can run arbitrary tools.
    if !web::security::is_loopback_bind(&config.host) && config.auth_token.trim().is_empty() {
        return Err(
            "Refusing to bind the execution server to a non-loopback address without \
             HARNESS_AUTH_TOKEN set. Set HARNESS_AUTH_TOKEN or bind 127.0.0.1."
                .into(),
        );
    }
    let state = AppState::new(config.clone());
    let router = web::build_server_router(state);

    println!("============================================================");
    println!("   🛠  Harness Tool Execution Server ({})   ", config.server_identity);
    println!("============================================================");
    println!("Listening on      : http://{}", addr);
    println!("Workspace Sandbox : {}", config.sandbox_root.display());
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
