//! PI_OPCUA client: test communications with an OPC UA server or PLC.
//!
//!     pi_opcua_client endpoints
//!     pi_opcua_client browse objects -d 3
//!     pi_opcua_client read Simulation.Counter Commands.Mode
//!     pi_opcua_client write Commands.Motor_Start TRUE
//!     pi_opcua_client monitor Simulation.Sine Status.Motor_Running
//!     pi_opcua_client test --write
//!
//! Node ids: full form (`ns=3;s="DB1"."Speed"`, `ns=2;i=5`) or, against
//! PI_OPCUA, just `Folder.Tag` (string id in namespace --ns, default 2).

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail};
use clap::{Args as ClapArgs, Parser, Subcommand};
use pi_opcua::client::{
    describe_endpoint, get_endpoints, parse_node_id, policy_name, ConnectOptions, Connection,
    SecurityMode, ShowValue, VariableInfo,
};
use pi_opcua::opcua::client::{DataChangeCallback, MonitoredItem};
use pi_opcua::opcua::types::{
    DataValue, MonitoredItemCreateRequest, NodeClass, NodeId, StatusCode, TimestampsToReturn,
    Variant,
};
use pi_opcua::plc_types::{format_variant, PlcType};
use tokio_util::sync::CancellationToken;

const DEFAULT_URL: &str = "opc.tcp://localhost:4840/";

/// `monitor` and `poll`: time between two attempts to reconnect.
const RETRY: Duration = Duration::from_secs(2);
/// `monitor`: how often to check that the server still answers. A quiet
/// subscription looks the same as a lost connection.
const ALIVE_CHECK: Duration = Duration::from_secs(1);

#[derive(Parser, Debug)]
#[command(
    name = "pi_opcua_client",
    version,
    about = "OPC UA client for testing PLC communications (PI_OPCUA)"
)]
struct Cli {
    #[command(flatten)]
    conn: ConnArgs,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(ClapArgs, Debug)]
struct ConnArgs {
    /// Server URL.
    #[arg(short, long, global = true, default_value = DEFAULT_URL, env = "PI_OPCUA_URL")]
    url: String,

    /// Security mode: none, sign, encrypt.
    #[arg(short, long, global = true, default_value = "none")]
    security: SecurityMode,

    /// Security policy (Basic256Sha256, Aes128Sha256RsaOaep, Aes256Sha256RsaPss).
    /// Default: the strongest the server offers.
    #[arg(long, global = true)]
    policy: Option<String>,

    /// User name (anonymous login when not given).
    #[arg(long, global = true)]
    user: Option<String>,

    /// Password for --user (or set PI_OPCUA_PASSWORD; asked for if missing).
    #[arg(long, global = true, env = "PI_OPCUA_PASSWORD", hide_env_values = true)]
    password: Option<String>,

    /// Namespace index for short node ids like `Folder.Tag`.
    #[arg(long, global = true, default_value_t = 2)]
    ns: u16,

    /// Folder for the client certificate.
    #[arg(long, global = true, default_value = "pki-client")]
    pki_dir: std::path::PathBuf,

    /// Full certificate checks: only trust server certificates in
    /// <pki-dir>/trusted and check host name, URI and dates (default: trust
    /// any server certificate, skip those checks).
    #[arg(long, global = true)]
    strict_certs: bool,

    /// Timeout in milliseconds for connecting and each request.
    #[arg(long, global = true, default_value_t = 5000)]
    timeout_ms: u64,

    /// More logging (-v, -vv).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// List the server's endpoints (security policies and logins).
    Endpoints,
    /// Show the namespace table.
    Namespaces,
    /// Browse the address space as a tree.
    Browse {
        /// Start node (default: Objects).
        #[arg(default_value = "objects")]
        node: String,
        /// How deep to go.
        #[arg(short, long, default_value_t = 4)]
        depth: usize,
        /// Also show values and types of variables.
        #[arg(long)]
        values: bool,
        /// Include the standard `Server` object.
        #[arg(long)]
        all: bool,
    },
    /// Read values once.
    Read {
        #[arg(required = true)]
        nodes: Vec<String>,
    },
    /// Write a value. The type comes from the variable unless --type is given.
    Write {
        node: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// PLC type (Bool, Int, DInt, Real, String, ...).
        #[arg(short = 't', long = "type")]
        ty: Option<PlcType>,
    },
    /// Subscribe and print changes until Ctrl+C. Reconnects when the
    /// connection is lost.
    Monitor {
        #[arg(required = true)]
        nodes: Vec<String>,
        /// Sampling / publishing interval in milliseconds.
        #[arg(short, long, default_value_t = 250)]
        interval_ms: u64,
        /// Stop after this many seconds (default: run until Ctrl+C).
        #[arg(long)]
        seconds: Option<u64>,
    },
    /// Read cyclically (like an HMI without subscriptions) and print timing.
    /// Reconnects when the connection is lost.
    Poll {
        #[arg(required = true)]
        nodes: Vec<String>,
        #[arg(short, long, default_value_t = 1000)]
        interval_ms: u64,
        /// Number of reads (default: until Ctrl+C). Reads missed while the
        /// connection is lost count too.
        #[arg(short, long)]
        count: Option<u64>,
    },
    /// Automatic communication test: connect, browse, read everything,
    /// measure latency, subscribe, and (with --write) write/read-back.
    Test {
        /// Where to start browsing for variables.
        #[arg(default_value = "objects")]
        node: String,
        /// Browse depth.
        #[arg(short, long, default_value_t = 6)]
        depth: usize,
        /// Number of single reads for the latency test.
        #[arg(long, default_value_t = 100)]
        reads: u32,
        /// Seconds to watch the subscription.
        #[arg(long, default_value_t = 3)]
        subscribe_s: u64,
        /// Also write writable variables (writes a changed value, reads it
        /// back, then restores the original). Do NOT use on a running machine.
        #[arg(long)]
        write: bool,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    init_logging(cli.conn.verbose);
    if let Err(e) = run(cli).await {
        eprintln!("ERROR: {e:#}");
        std::process::exit(1);
    }
}

fn options(c: &ConnArgs) -> anyhow::Result<ConnectOptions> {
    let user = match (&c.user, &c.password) {
        (Some(u), Some(p)) => Some((u.clone(), p.clone())),
        (Some(u), None) => Some((u.clone(), ask_password(u)?)),
        (None, Some(_)) => bail!("--password needs --user"),
        (None, None) => None,
    };
    Ok(ConnectOptions {
        url: c.url.clone(),
        mode: c.security,
        policy: c.policy.clone(),
        user,
        pki_dir: c.pki_dir.clone(),
        trust_server: !c.strict_certs,
        timeout: Duration::from_millis(c.timeout_ms),
    })
}

/// Ask for the password on stdin (it is echoed; use PI_OPCUA_PASSWORD to
/// avoid typing it).
fn ask_password(user: &str) -> anyhow::Result<String> {
    use std::io::Write;
    eprint!("Password for {user}: ");
    std::io::stderr().flush().ok();
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(s.trim_end_matches(['\r', '\n']).to_string())
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let opts = options(&cli.conn)?;
    let ns = cli.conn.ns;
    let ids = |v: &[String]| -> anyhow::Result<Vec<NodeId>> {
        v.iter().map(|s| parse_node_id(s, ns)).collect()
    };

    if let Cmd::Endpoints = cli.cmd {
        let eps = get_endpoints(&opts).await?;
        println!("{} endpoint(s) at {}:", eps.len(), opts.url);
        for e in &eps {
            println!("  {}", describe_endpoint(e));
        }
        return Ok(());
    }

    let t0 = Instant::now();
    let mut conn = Connection::connect(&opts).await?;
    log::info!(
        "connected in {} ms ({} / {:?})",
        t0.elapsed().as_millis(),
        policy_name(conn.endpoint.security_policy_uri.as_ref()),
        conn.endpoint.security_mode
    );

    let result = match cli.cmd {
        Cmd::Endpoints => unreachable!(),
        Cmd::Namespaces => match conn.namespaces().await {
            Ok(list) => {
                for (i, n) in list.iter().enumerate() {
                    println!("  ns={i:<3} {n}");
                }
                Ok(())
            }
            Err(e) => Err(e),
        },
        Cmd::Browse {
            node,
            depth,
            values,
            all,
        } => match parse_node_id(&node, ns) {
            Ok(start) => browse_tree(&conn, &start, depth, values, all).await,
            Err(e) => Err(e),
        },
        Cmd::Read { nodes } => match ids(&nodes) {
            Ok(ids) => read_cmd(&conn, &nodes, &ids).await,
            Err(e) => Err(e),
        },
        Cmd::Write { node, value, ty } => match parse_node_id(&node, ns) {
            Ok(id) => write_cmd(&conn, &node, &id, &value, ty).await,
            Err(e) => Err(e),
        },
        Cmd::Monitor {
            nodes,
            interval_ms,
            seconds,
        } => match ids(&nodes) {
            Ok(ids) => {
                let stop_after = seconds.map(Duration::from_secs);
                monitor(&mut conn, &opts, &ids, interval_ms, stop_after).await
            }
            Err(e) => Err(e),
        },
        Cmd::Poll {
            nodes,
            interval_ms,
            count,
        } => match ids(&nodes) {
            Ok(ids) => poll(&mut conn, &opts, &nodes, &ids, interval_ms, count).await,
            Err(e) => Err(e),
        },
        Cmd::Test {
            node,
            depth,
            reads,
            subscribe_s,
            write,
        } => match parse_node_id(&node, ns) {
            Ok(start) => {
                let t = TestPlan {
                    depth,
                    reads,
                    subscribe_s,
                    write,
                };
                comm_test(&conn, &opts, t0, &start, t).await
            }
            Err(e) => Err(e),
        },
    };
    // Always close the session, also after an error.
    conn.disconnect().await;
    result
}

fn type_label(info: &VariableInfo) -> String {
    match (&info.plc_type, &info.data_type) {
        (Some(t), _) => t.name().to_string(),
        (None, Some(d)) => d.to_string(),
        (None, None) => "?".into(),
    }
}

async fn read_cmd(conn: &Connection, names: &[String], ids: &[NodeId]) -> anyhow::Result<()> {
    let infos = conn.variable_info(ids).await?;
    let mut bad = 0;
    for (name, info) in names.iter().zip(&infos) {
        if !info.value.status.unwrap_or(StatusCode::Good).is_good() {
            bad += 1;
        }
        println!(
            "{:<32} {:<7} {:<2} {}",
            name,
            type_label(info),
            if info.writable { "RW" } else { "R" },
            ShowValue(&info.value)
        );
    }
    if bad > 0 {
        bail!("{bad} read(s) with bad status");
    }
    Ok(())
}

async fn write_cmd(
    conn: &Connection,
    name: &str,
    id: &NodeId,
    text: &str,
    ty: Option<PlcType>,
) -> anyhow::Result<()> {
    let (v, status) = conn.write_text(id, text, ty).await?;
    if !status.is_good() {
        bail!("write {name} := {} refused: {status}", format_variant(&v));
    }
    let (back, ms) = read_back(conn, id, &v).await?;
    println!(
        "{name} := {}  -> Good, read back {}{}",
        format_variant(&v),
        ShowValue(&back),
        if ms > 0 && back.value.as_ref() == Some(&v) {
            format!(" (after {ms} ms)")
        } else {
            String::new()
        }
    );
    Ok(())
}

/// Reads a value just written. A PLC may take a write at its next scan, so the
/// value is read again for up to [`READ_BACK_WAIT`] until it shows. Gives the last
/// value read and the time spent, in ms.
async fn read_back(
    conn: &Connection,
    id: &NodeId,
    want: &Variant,
) -> anyhow::Result<(opcua::types::DataValue, u128)> {
    let start = std::time::Instant::now();
    loop {
        let back = conn.read_values(std::slice::from_ref(id)).await?.remove(0);
        if back.value.as_ref() == Some(want) || start.elapsed() >= READ_BACK_WAIT {
            return Ok((back, start.elapsed().as_millis()));
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// How long a written value may take to show (the PLC's next scan).
const READ_BACK_WAIT: std::time::Duration = std::time::Duration::from_millis(1000);

// ------------------------------------------------------------------ browse

async fn browse_tree(
    conn: &Connection,
    start: &NodeId,
    depth: usize,
    values: bool,
    all: bool,
) -> anyhow::Result<()> {
    println!("{start}");
    let mut seen = HashSet::new();
    seen.insert(start.clone());
    browse_level(conn, start, depth, values, all, String::new(), &mut seen).await
}

type BoxFut<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>;

fn browse_level<'a>(
    conn: &'a Connection,
    node: &'a NodeId,
    depth: usize,
    values: bool,
    all: bool,
    indent: String,
    seen: &'a mut HashSet<NodeId>,
) -> BoxFut<'a, anyhow::Result<()>> {
    Box::pin(async move {
        if depth == 0 {
            return Ok(());
        }
        let mut items = conn.browse(node).await?;
        if !all {
            // The standard Server object is large and the same everywhere.
            let server: NodeId = pi_opcua::opcua::types::ObjectId::Server.into();
            items.retain(|i| i.node_id != server);
        }
        let var_ids: Vec<NodeId> = items
            .iter()
            .filter(|i| i.node_class == NodeClass::Variable)
            .map(|i| i.node_id.clone())
            .collect();
        let infos = if values && !var_ids.is_empty() {
            conn.variable_info(&var_ids).await?
        } else {
            Vec::new()
        };
        let n = items.len();
        for (k, item) in items.iter().enumerate() {
            let last = k + 1 == n;
            let branch = if last { "└─ " } else { "├─ " };
            let class = match item.node_class {
                NodeClass::Object => "Obj",
                NodeClass::Variable => "Var",
                NodeClass::Method => "Met",
                NodeClass::ObjectType => "OTy",
                NodeClass::VariableType => "VTy",
                NodeClass::ReferenceType => "Ref",
                NodeClass::DataType => "DTy",
                NodeClass::View => "Vie",
                _ => "?",
            };
            let mut line = format!(
                "{indent}{branch}[{class}] {}  ({})",
                item.browse_name, item.node_id
            );
            if let Some(info) = infos.iter().find(|i| i.node_id == item.node_id) {
                line.push_str(&format!(
                    "  {}{} = {}",
                    type_label(info),
                    if info.writable { " RW" } else { "" },
                    ShowValue(&info.value)
                ));
            }
            println!("{line}");
            if seen.insert(item.node_id.clone()) {
                let child_indent = format!("{indent}{}", if last { "   " } else { "│  " });
                browse_level(
                    conn,
                    &item.node_id,
                    depth - 1,
                    values,
                    all,
                    child_indent,
                    seen,
                )
                .await?;
            }
        }
        Ok(())
    })
}

/// All variables under `start` (breadth first), skipping the Server object.
async fn collect_variables(
    conn: &Connection,
    start: &NodeId,
    depth: usize,
) -> anyhow::Result<Vec<(String, NodeId)>> {
    let server: NodeId = pi_opcua::opcua::types::ObjectId::Server.into();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut queue = VecDeque::new();
    queue.push_back((start.clone(), String::new(), 0usize));
    seen.insert(start.clone());
    while let Some((node, path, d)) = queue.pop_front() {
        if d >= depth {
            continue;
        }
        for item in conn.browse(&node).await? {
            if item.node_id == server || !seen.insert(item.node_id.clone()) {
                continue;
            }
            let p = if path.is_empty() {
                item.browse_name.clone()
            } else {
                format!("{path}/{}", item.browse_name)
            };
            match item.node_class {
                NodeClass::Variable => {
                    out.push((p.clone(), item.node_id.clone()));
                    // Variables can have properties (EngineeringUnits...).
                    queue.push_back((item.node_id, p, d + 1));
                }
                NodeClass::Object => queue.push_back((item.node_id, p, d + 1)),
                _ => {}
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------ monitor / poll

fn now() -> impl std::fmt::Display {
    chrono::Local::now().format("%H:%M:%S%.3f")
}

/// Cancelled by Ctrl+C, or after `stop_after`.
fn stop_signal(stop_after: Option<Duration>) -> CancellationToken {
    let stop = CancellationToken::new();
    let token = stop.clone();
    tokio::spawn(async move {
        let time_up = async {
            match stop_after {
                Some(d) => tokio::time::sleep(d).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = time_up => {}
        }
        token.cancel();
    });
    stop
}

/// How often and how long the connection was lost.
#[derive(Default)]
struct Outages {
    count: u32,
    total: Duration,
}

impl Outages {
    /// Report the lost connection and try again every [`RETRY`] until the
    /// server is back. Fails when `stop` comes first.
    async fn reconnect(
        &mut self,
        conn: &mut Connection,
        opts: &ConnectOptions,
        why: anyhow::Error,
        stop: &CancellationToken,
    ) -> anyhow::Result<()> {
        let lost = Instant::now();
        self.count += 1;
        eprintln!(
            "{}  CONNECTION LOST: {why:#} (trying again every {} s)",
            now(),
            RETRY.as_secs()
        );
        // The server may only be unreachable: close the old session beside,
        // so that it does not go on next to the new one.
        let old = conn.session.clone();
        tokio::spawn(async move {
            let _ = tokio::time::timeout(RETRY, old.disconnect()).await;
        });
        let mut last_error = String::new();
        let attempts = async {
            loop {
                tokio::time::sleep(RETRY).await;
                match Connection::connect(opts).await {
                    Ok(c) => break c,
                    Err(e) => {
                        let e = format!("{e:#}");
                        if e != last_error {
                            eprintln!("{}  not back yet: {e}", now());
                            last_error = e;
                        }
                    }
                }
            }
        };
        let back = tokio::select! {
            c = attempts => Some(c),
            _ = stop.cancelled() => None,
        };
        let down = lost.elapsed();
        self.total += down;
        let Some(c) = back else {
            bail!(
                "stopped without a connection (lost for {:.1} s)",
                down.as_secs_f64()
            );
        };
        *conn = c;
        eprintln!(
            "{}  CONNECTED AGAIN after {:.1} s",
            now(),
            down.as_secs_f64()
        );
        Ok(())
    }

    fn print(&self) {
        if self.count > 0 {
            println!(
                "Connection lost {} time(s), {:.1} s in total.",
                self.count,
                self.total.as_secs_f64()
            );
        }
    }
}

async fn monitor(
    conn: &mut Connection,
    opts: &ConnectOptions,
    ids: &[NodeId],
    interval_ms: u64,
    stop_after: Option<Duration>,
) -> anyhow::Result<()> {
    let count = Arc::new(AtomicU64::new(0));
    let mut outages = Outages::default();
    // Refused from the start: an error, not a lost connection.
    let mut sub = subscribe(conn, ids, interval_ms, count.clone(), true)
        .await?
        .0;
    println!(
        "Monitoring {} item(s) every {interval_ms} ms. Ctrl+C to stop.",
        ids.len()
    );
    let stop = stop_signal(stop_after);
    let result = loop {
        let mut why = tokio::select! {
            e = until_lost(conn) => e,
            _ = stop.cancelled() => {
                let _ = conn.session.delete_subscription(sub).await;
                break Ok(());
            }
        };
        // A new session has no subscriptions: make them again.
        let again = loop {
            if let Err(e) = outages.reconnect(conn, opts, why, &stop).await {
                break Err(e);
            }
            match subscribe(conn, ids, interval_ms, count.clone(), true).await {
                Ok((id, _)) => break Ok(id),
                Err(e) => why = e,
            }
        };
        match again {
            Ok(id) => sub = id,
            Err(e) => break Err(e),
        }
    };
    println!("{} notification(s).", count.load(Ordering::Relaxed));
    outages.print();
    result
}

/// Returns the reason once the server does not answer any more.
async fn until_lost(conn: &Connection) -> anyhow::Error {
    // Server_ServerStatus_State, which every OPC UA server has.
    let state = [NodeId::new(0, 2259u32)];
    loop {
        tokio::time::sleep(ALIVE_CHECK).await;
        if let Err(e) = conn.read_values(&state).await {
            return e;
        }
    }
}

/// Create a subscription for `ids`. Returns its id and per-item statuses.
async fn subscribe(
    conn: &Connection,
    ids: &[NodeId],
    interval_ms: u64,
    count: Arc<AtomicU64>,
    print: bool,
) -> anyhow::Result<(u32, Vec<StatusCode>)> {
    let sub = conn
        .session
        .create_subscription(
            Duration::from_millis(interval_ms),
            60,
            10,
            0,
            0,
            true,
            DataChangeCallback::new(move |dv: DataValue, item: &MonitoredItem| {
                count.fetch_add(1, Ordering::Relaxed);
                if print {
                    println!(
                        "{}  {:<34} {}",
                        chrono::Local::now().format("%H:%M:%S%.3f"),
                        item.item_to_monitor().node_id.to_string(),
                        ShowValue(&dv)
                    );
                }
            }),
        )
        .await
        .map_err(|e| anyhow!("CreateSubscription failed: {e}"))?;
    let reqs: Vec<MonitoredItemCreateRequest> = ids
        .iter()
        .cloned()
        .map(|id| {
            let mut r: MonitoredItemCreateRequest = id.into();
            r.requested_parameters.sampling_interval = interval_ms as f64;
            r.requested_parameters.queue_size = 10;
            r
        })
        .collect();
    let results = conn
        .session
        .create_monitored_items(sub, TimestampsToReturn::Both, reqs)
        .await
        .map_err(|e| anyhow!("CreateMonitoredItems failed: {e}"))?;
    let statuses: Vec<StatusCode> = results.iter().map(|r| r.result.status_code).collect();
    for (id, st) in ids.iter().zip(&statuses) {
        if !st.is_good() {
            eprintln!("  cannot monitor {id}: {st}");
        }
    }
    Ok((sub, statuses))
}

async fn poll(
    conn: &mut Connection,
    opts: &ConnectOptions,
    names: &[String],
    ids: &[NodeId],
    interval_ms: u64,
    count: Option<u64>,
) -> anyhow::Result<()> {
    let interval = Duration::from_millis(interval_ms.max(1));
    let mut stats = Stats::default();
    let mut outages = Outages::default();
    let mut ticker = tokio::time::interval(interval);
    let stop = stop_signal(None);
    let mut n = 0u64;
    let result = loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = stop.cancelled() => break Ok(()),
        }
        let t = Instant::now();
        let read = tokio::select! {
            r = conn.read_values(ids) => r,
            _ = stop.cancelled() => break Ok(()),
        };
        let vals = match read {
            Ok(v) => v,
            // Refused from the start: an error, not a lost connection.
            Err(e) if stats.samples.is_empty() => break Err(e),
            Err(e) => {
                // With a number of reads, the missed ones count: it ends in
                // time even if the server never comes back.
                let until = stop.child_token();
                if let Some(c) = count {
                    let left = u32::try_from(c - n).unwrap_or(u32::MAX);
                    let (left, until) = (interval.saturating_mul(left), until.clone());
                    tokio::spawn(async move {
                        tokio::time::sleep(left).await;
                        until.cancel();
                    });
                }
                if let Err(e) = outages.reconnect(conn, opts, e, &until).await {
                    break Err(e);
                }
                n += (t.elapsed().as_nanos() / interval.as_nanos()).max(1) as u64;
                if count.is_some_and(|c| n >= c) {
                    break Ok(());
                }
                ticker.reset_immediately();
                continue;
            }
        };
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        stats.add(ms);
        let text: Vec<String> = names
            .iter()
            .zip(&vals)
            .map(|(n, v)| {
                let val = v.value.as_ref().map(format_variant);
                format!("{n}={}", val.unwrap_or_else(|| "<none>".into()))
            })
            .collect();
        println!("{}  {ms:>6.1} ms  {}", now(), text.join("  "));
        n += 1;
        if count.is_some_and(|c| n >= c) {
            break Ok(());
        }
    };
    if !stats.samples.is_empty() {
        println!("{}", stats.summary("read round trip"));
    }
    outages.print();
    result
}

// ------------------------------------------------------------------- test

#[derive(Default)]
struct Stats {
    samples: Vec<f64>,
}

impl Stats {
    fn add(&mut self, ms: f64) {
        self.samples.push(ms);
    }
    fn summary(&self, what: &str) -> String {
        if self.samples.is_empty() {
            return format!("{what}: no samples");
        }
        let mut s = self.samples.clone();
        s.sort_by(|a, b| a.total_cmp(b));
        let avg = s.iter().sum::<f64>() / s.len() as f64;
        let pct = |p: f64| s[((s.len() as f64 - 1.0) * p).round() as usize];
        format!(
            "{what}: n={} min {:.2} / avg {:.2} / p95 {:.2} / max {:.2} ms",
            s.len(),
            s[0],
            avg,
            pct(0.95),
            s[s.len() - 1]
        )
    }
}

struct Report {
    passed: u32,
    failed: u32,
}

impl Report {
    fn check(&mut self, ok: bool, what: impl AsRef<str>) {
        if ok {
            self.passed += 1;
            println!("  PASS  {}", what.as_ref());
        } else {
            self.failed += 1;
            println!("  FAIL  {}", what.as_ref());
        }
    }
    fn info(&self, what: impl AsRef<str>) {
        println!("        {}", what.as_ref());
    }
}

struct TestPlan {
    depth: usize,
    reads: u32,
    subscribe_s: u64,
    write: bool,
}

async fn comm_test(
    conn: &Connection,
    opts: &ConnectOptions,
    t_connect: Instant,
    start: &NodeId,
    plan: TestPlan,
) -> anyhow::Result<()> {
    let mut r = Report {
        passed: 0,
        failed: 0,
    };
    println!("PI_OPCUA communication test — {}", opts.url);
    println!();

    println!("1. Connection");
    r.check(
        true,
        format!(
            "session open ({} / {:?}, {})",
            policy_name(conn.endpoint.security_policy_uri.as_ref()),
            conn.endpoint.security_mode,
            if opts.user.is_some() {
                "user login"
            } else {
                "anonymous"
            }
        ),
    );
    r.info(format!(
        "connect time (GetEndpoints + channel + session): {} ms",
        t_connect.elapsed().as_millis()
    ));
    match conn.namespaces().await {
        Ok(ns) => {
            r.check(true, "read namespace table");
            for (i, n) in ns.iter().enumerate() {
                r.info(format!("ns={i} {n}"));
            }
        }
        Err(e) => r.check(false, format!("read namespace table: {e:#}")),
    }

    println!();
    println!("2. Browse from {start} (depth {})", plan.depth);
    let t = Instant::now();
    let vars = match collect_variables(conn, start, plan.depth).await {
        Ok(v) => {
            r.check(
                !v.is_empty(),
                format!(
                    "found {} variable(s) in {} ms",
                    v.len(),
                    t.elapsed().as_millis()
                ),
            );
            v
        }
        Err(e) => {
            r.check(false, format!("browse failed: {e:#}"));
            Vec::new()
        }
    };

    println!();
    println!("3. Read all variables");
    let ids: Vec<NodeId> = vars.iter().map(|(_, id)| id.clone()).collect();
    let mut infos = Vec::new();
    if !ids.is_empty() {
        let t = Instant::now();
        match conn.variable_info(&ids).await {
            Ok(i) => {
                let ms = t.elapsed().as_millis();
                let bad: Vec<_> = i
                    .iter()
                    .zip(&vars)
                    .filter(|(info, _)| !info.value.status.unwrap_or(StatusCode::Good).is_good())
                    .collect();
                r.check(
                    bad.is_empty(),
                    format!(
                        "{} value(s) with type and access level read ({ms} ms), {} with bad status",
                        i.len(),
                        bad.len()
                    ),
                );
                for (info, (path, _)) in bad.iter().take(10) {
                    r.info(format!("{path}: {}", ShowValue(&info.value)));
                }
                infos = i;
            }
            Err(e) => r.check(false, format!("read failed: {e:#}")),
        }
    }
    let writable = infos.iter().filter(|i| i.writable).count();
    r.info(format!("{writable} writable variable(s)"));

    println!();
    println!("4. Read latency ({} single reads)", plan.reads);
    if let Some(probe) = pick_probe(&vars, &infos) {
        let mut stats = Stats::default();
        let mut errors = 0;
        for _ in 0..plan.reads {
            let t = Instant::now();
            match conn.read_values(std::slice::from_ref(&probe)).await {
                Ok(_) => stats.add(t.elapsed().as_secs_f64() * 1000.0),
                Err(_) => errors += 1,
            }
        }
        r.check(
            errors == 0,
            format!("{} reads of {probe}, {errors} error(s)", plan.reads),
        );
        r.info(stats.summary("round trip"));
    } else {
        r.info("skipped (no variable found)");
    }

    println!();
    println!("5. Subscription ({} s, 100 ms)", plan.subscribe_s);
    if !ids.is_empty() {
        let sample: Vec<NodeId> = ids.iter().take(200).cloned().collect();
        let count = Arc::new(AtomicU64::new(0));
        match subscribe(conn, &sample, 100, count.clone(), false).await {
            Ok((sub, statuses)) => {
                let ok = statuses.iter().filter(|s| s.is_good()).count();
                r.check(
                    ok == statuses.len(),
                    format!("{ok}/{} monitored item(s) created", statuses.len()),
                );
                tokio::time::sleep(Duration::from_secs(plan.subscribe_s)).await;
                let n = count.load(Ordering::Relaxed);
                // Every item sends its initial value, so n >= items.
                r.check(
                    n >= ok as u64,
                    format!("{n} data change notification(s) received"),
                );
                let _ = conn.session.delete_subscription(sub).await;
            }
            Err(e) => r.check(false, format!("subscription failed: {e:#}")),
        }
    } else {
        r.info("skipped (no variable found)");
    }

    println!();
    if plan.write {
        println!("6. Write / read back / restore (writable variables)");
        for (info, (path, _)) in infos.iter().zip(&vars) {
            if info.writable {
                write_check(conn, &mut r, path, info).await;
            }
        }
        if writable == 0 {
            r.info("no writable variables");
        }
    } else {
        println!("6. Write test skipped (add --write; it changes values on the server)");
    }

    println!();
    println!(
        "Result: {} passed, {} failed — {}",
        r.passed,
        r.failed,
        if r.failed == 0 {
            "OK"
        } else {
            "PROBLEMS FOUND"
        }
    );
    if r.failed > 0 {
        bail!("{} check(s) failed", r.failed);
    }
    Ok(())
}

/// A variable with a good value, for the latency test.
fn pick_probe(vars: &[(String, NodeId)], infos: &[VariableInfo]) -> Option<NodeId> {
    let good = |i: &&VariableInfo| {
        i.value.status.unwrap_or(StatusCode::Good).is_good() && i.value.value.is_some()
    };
    // Prefer the PLC's own tags (namespace > 0) over standard nodes.
    infos
        .iter()
        .filter(good)
        .find(|i| i.node_id.namespace > 0)
        .or_else(|| infos.iter().find(good))
        .map(|i| i.node_id.clone())
        .or_else(|| vars.first().map(|(_, id)| id.clone()))
}

async fn write_check(conn: &Connection, r: &mut Report, path: &str, info: &VariableInfo) {
    let Some(orig) = info.value.value.clone() else {
        r.info(format!("{path}: no value, skipped"));
        return;
    };
    let Some(ty) = info.plc_type.or_else(|| PlcType::of_variant(&orig)) else {
        r.info(format!(
            "{path}: type {} not handled, skipped",
            type_label(info)
        ));
        return;
    };
    let new = changed_value(ty, &orig);
    let id = &info.node_id;
    match conn.write_values(&[(id.clone(), new.clone())]).await {
        Ok(st) if st[0].is_good() => {
            let back = read_back(conn, id, &new).await;
            let back_v = back.ok().and_then(|(b, _)| b.value);
            r.check(
                back_v.as_ref() == Some(&new),
                format!(
                    "{path} ({ty}): {} -> {}, read back {}",
                    format_variant(&orig),
                    format_variant(&new),
                    back_v
                        .as_ref()
                        .map(format_variant)
                        .unwrap_or_else(|| "<none>".into())
                ),
            );
            let restore = conn.write_values(&[(id.clone(), orig.clone())]).await;
            if !matches!(restore, Ok(ref s) if s[0].is_good()) {
                r.check(
                    false,
                    format!("{path}: could not restore {}", format_variant(&orig)),
                );
            }
        }
        Ok(st) => r.check(false, format!("{path} ({ty}): write refused: {}", st[0])),
        Err(e) => r.check(false, format!("{path} ({ty}): {e:#}")),
    }
}

/// A different value of the same type.
fn changed_value(ty: PlcType, v: &Variant) -> Variant {
    match v {
        Variant::Boolean(b) => Variant::Boolean(!b),
        Variant::String(s) => Variant::String(format!("{}_pi", s.as_ref()).into()),
        _ => {
            let x = pi_opcua::plc_types::variant_as_f64(v).unwrap_or(0.0);
            if matches!(ty, PlcType::Real | PlcType::LReal) {
                ty.from_f64(x + 0.5)
            } else if x >= 1.0 {
                ty.from_f64(x - 1.0)
            } else {
                ty.from_f64(x + 1.0)
            }
        }
    }
}

fn init_logging(verbose: u8) {
    let filter = match verbose {
        // Errors are reported by this program itself; the stack's own log
        // lines are only shown with -v.
        0 => "off",
        1 => "warn,pi_opcua=info,pi_opcua_client=info",
        _ => "debug",
    };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(filter))
        .format_timestamp_millis()
        .init();
}
