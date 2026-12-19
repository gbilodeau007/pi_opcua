//! PI_OPCUA server: a simulated PLC reachable over OPC UA.
//!
//!     pi_opcua_server                      # built-in demo tags on port 4840
//!     pi_opcua_server -c my_plc.toml       # your own tag table
//!     pi_opcua_server --write-config my_plc.toml   # start from the demo file

use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use log::{info, warn};
use pi_opcua::config::ServerConfig;
use pi_opcua::server::{load_config, PlcServer};

#[derive(Parser, Debug)]
#[command(
    name = "pi_opcua_server",
    version,
    about = "OPC UA server simulating a PLC (PI_OPCUA)"
)]
struct Args {
    /// Configuration file (TOML). Without it the built-in demo tags are used.
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Write the built-in demo configuration to this file and exit.
    #[arg(long, value_name = "FILE")]
    write_config: Option<PathBuf>,

    /// Override the TCP port.
    #[arg(short, long)]
    port: Option<u16>,

    /// Override the listen address (e.g. 127.0.0.1).
    #[arg(long)]
    host: Option<String>,

    /// Override the simulation cycle in milliseconds.
    #[arg(long)]
    cycle_ms: Option<u64>,

    /// Print the tag table and exit.
    #[arg(long)]
    list: bool,

    /// More logging (-v: debug, -vv: trace incl. OPC UA stack).
    #[arg(short, long, action = clap::ArgAction::Count)]
    verbose: u8,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    init_logging(args.verbose);

    if let Some(path) = &args.write_config {
        if path.exists() {
            anyhow::bail!("{} already exists; not overwriting it", path.display());
        }
        std::fs::write(path, pi_opcua::config::DEFAULT_CONFIG_TOML)
            .with_context(|| format!("cannot write {}", path.display()))?;
        println!("Wrote {}", path.display());
        return Ok(());
    }

    let mut cfg = load_config(args.config.as_deref())?;
    if let Some(p) = args.port {
        cfg.port = p;
    }
    if let Some(h) = args.host {
        cfg.host = h;
    }
    if let Some(c) = args.cycle_ms {
        cfg.cycle_ms = c;
    }

    if args.list {
        print_tags(&cfg, None);
        return Ok(());
    }

    let server = PlcServer::build(cfg.clone())?;
    println!(
        "PI_OPCUA server {} — PLC \"{}\"",
        env!("CARGO_PKG_VERSION"),
        cfg.plc_name
    );
    println!("  Endpoint : {}", server.endpoint_url());
    println!("  Listening: {}:{}", cfg.host, cfg.port);
    println!("  Namespace: ns={} ({})", server.ns, cfg.namespace_uri);
    println!("  Security : {}", security_summary(&cfg));
    println!(
        "  Logins   : {}{}",
        if cfg.security.anonymous {
            "anonymous"
        } else {
            ""
        },
        cfg.security
            .users
            .iter()
            .map(|u| format!(", user '{}'", u.name))
            .collect::<String>()
    );
    println!("  Cycle    : {} ms, {} tags", cfg.cycle_ms, cfg.tag_count());
    print_tags(&cfg, Some(server.ns));
    println!("Press Ctrl+C to stop.");

    let handle = server.handle.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_err() {
            warn!("cannot catch Ctrl+C");
            return;
        }
        info!("stopping");
        handle.cancel();
    });

    server.run().await?;
    println!("Server stopped.");
    Ok(())
}

fn security_summary(cfg: &ServerConfig) -> String {
    let s = &cfg.security;
    let mut parts = Vec::new();
    if s.allow_none {
        parts.push("None");
    }
    if s.allow_sign {
        parts.push("Sign");
    }
    if s.allow_sign_encrypt {
        parts.push("SignAndEncrypt");
    }
    format!(
        "{} (Basic256Sha256, Aes128Sha256RsaOaep, Aes256Sha256RsaPss){}",
        parts.join(", "),
        if s.trust_client_certs {
            ", any client certificate accepted"
        } else {
            ""
        }
    )
}

fn print_tags(cfg: &ServerConfig, ns: Option<u16>) {
    let ns_text = ns.map(|n| n.to_string()).unwrap_or_else(|| "?".into());
    println!();
    println!(
        "  {:<36} {:<7} {:<3} Simulation / start value",
        "NodeId", "Type", "R/W"
    );
    for f in &cfg.folders {
        for t in &f.tags {
            let id = format!("ns={ns_text};s={}.{}", f.name, t.name);
            let rw = if t.is_writable() { "RW" } else { "R" };
            let what = match (&t.sim, &t.initial) {
                (Some(sim), _) => format!("{sim:?}"),
                (None, Some(i)) => format!("= {i}"),
                (None, None) => String::new(),
            };
            println!("  {:<36} {:<7} {:<3} {}", id, t.plc_type.name(), rw, what);
        }
    }
    println!(
        "  {:<36} {:<7} R   CycleCount, Uptime_s, CycleTime_ms, Version",
        format!("ns={ns_text};s={}.*", pi_opcua::server::DIAG_FOLDER),
        ""
    );
    println!();
}

fn init_logging(verbose: u8) {
    let filter = match verbose {
        0 => "warn,pi_opcua=info,pi_opcua_server=info",
        1 => "info,pi_opcua=debug,pi_opcua_server=debug",
        _ => "trace",
    };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(filter))
        .format_timestamp_millis()
        .init();
}
