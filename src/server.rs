//! The OPC UA server: a simulated PLC built from a [`ServerConfig`].
//!
//! Each folder of the configuration becomes an OPC UA folder under
//! `Objects/<plc_name>`, and each tag a variable with the string NodeId
//! `<Folder>.<Tag>` in the configured namespace. A simulation task updates the
//! simulated tags every `cycle_ms` and notifies subscribed clients.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use log::{info, warn};
use opcua::crypto::SecurityPolicy;
use opcua::nodes::{AccessLevel, NodeBase};
use opcua::server::address_space::{AddressSpace, Variable};
use opcua::server::diagnostics::NamespaceMetadata;
use opcua::server::node_manager::memory::{
    simple_node_manager, InMemoryNodeManager, SimpleNodeManager, SimpleNodeManagerImpl,
};
use opcua::server::{
    Server, ServerBuilder, ServerHandle, ServerUserToken, SubscriptionCache,
    ANONYMOUS_USER_TOKEN_ID,
};
use opcua::types::{
    BuildInfo, DataEncoding, DataValue, DateTime, LocalizedText, MessageSecurityMode, NodeId,
    NumericRange, TimestampsToReturn, UAString, Variant,
};

use crate::config::{ServerConfig, Sim, TagConfig};
use crate::plc_types::{convert_variant, PlcType};

type NodeManager = Arc<InMemoryNodeManager<SimpleNodeManagerImpl>>;

/// Folder for the server's own status tags.
pub const DIAG_FOLDER: &str = "_Diagnostics";

/// A built server, not yet running.
pub struct PlcServer {
    pub server: Server,
    pub handle: ServerHandle,
    /// Namespace index of the tags.
    pub ns: u16,
    manager: NodeManager,
    cfg: ServerConfig,
}

/// The string NodeId a tag gets: `Folder.Tag`.
pub fn tag_node_id(ns: u16, folder: &str, tag: &str) -> NodeId {
    NodeId::new(ns, format!("{folder}.{tag}"))
}

impl PlcServer {
    /// Build the server and its address space from the configuration.
    pub fn build(cfg: ServerConfig) -> anyhow::Result<PlcServer> {
        cfg.validate()?;
        let sec = &cfg.security;
        let path = cfg.endpoint_path.as_str();

        let mut token_ids: Vec<String> = Vec::new();
        if sec.anonymous {
            token_ids.push(ANONYMOUS_USER_TOKEN_ID.to_string());
        }
        for u in &sec.users {
            token_ids.push(format!("user_{}", u.name));
        }
        let ids: Vec<&str> = token_ids.iter().map(String::as_str).collect();

        let app_name = format!("PI_OPCUA {}", cfg.plc_name);
        let app_uri = format!("urn:rhubarbpi:pi_opcua:server:{}", cfg.plc_name);
        let mut builder = ServerBuilder::new()
            .application_name(app_name)
            .application_uri(app_uri.clone())
            .product_uri("urn:rhubarbpi:pi_opcua")
            .build_info(BuildInfo {
                product_uri: "urn:rhubarbpi:pi_opcua".into(),
                manufacturer_name: "RhubarbPi".into(),
                product_name: "PI_OPCUA server".into(),
                software_version: env!("CARGO_PKG_VERSION").into(),
                build_number: "1".into(),
                build_date: DateTime::now(),
            })
            .host(cfg.host.clone())
            .port(cfg.port)
            .discovery_urls(vec![format!(
                "opc.tcp://{}:{}{}",
                advertised_host(&cfg.host),
                cfg.port,
                path
            )])
            .pki_dir(PathBuf::from(&sec.pki_dir))
            .certificate_path("own/cert.der")
            .private_key_path("private/private.pem")
            .create_sample_keypair(true)
            .trust_client_certs(sec.trust_client_certs)
            .with_node_manager(simple_node_manager(
                NamespaceMetadata {
                    namespace_uri: cfg.namespace_uri.clone(),
                    ..Default::default()
                },
                "pi_plc",
            ));

        for u in &sec.users {
            builder = builder.add_user_token(
                format!("user_{}", u.name),
                ServerUserToken::user_pass(u.name.as_str(), u.password.as_str()),
            );
        }

        let ids = &ids as &[&str];
        if sec.allow_none {
            builder = builder.add_endpoint(
                "none",
                (path, SecurityPolicy::None, MessageSecurityMode::None, ids),
            );
        }
        let secure = [
            ("basic256sha256", SecurityPolicy::Basic256Sha256),
            ("aes256sha256rsapss", SecurityPolicy::Aes256Sha256RsaPss),
            ("aes128sha256rsaoaep", SecurityPolicy::Aes128Sha256RsaOaep),
        ];
        for (name, policy) in secure {
            if sec.allow_sign {
                builder = builder.add_endpoint(
                    format!("{name}_sign"),
                    (path, policy, MessageSecurityMode::Sign, ids),
                );
            }
            if sec.allow_sign_encrypt {
                builder = builder.add_endpoint(
                    format!("{name}_sign_encrypt"),
                    (path, policy, MessageSecurityMode::SignAndEncrypt, ids),
                );
            }
        }

        ensure_certificate(&cfg, &app_uri)?;
        let (server, handle) = builder.build().map_err(|e| anyhow!("server config: {e}"))?;
        let manager = handle
            .node_managers()
            .get_of_type::<SimpleNodeManager>()
            .ok_or_else(|| anyhow!("node manager missing"))?;
        let ns = handle
            .get_namespace_index(&cfg.namespace_uri)
            .ok_or_else(|| anyhow!("namespace {} not registered", cfg.namespace_uri))?;

        populate(&manager, ns, &cfg);
        Ok(PlcServer {
            server,
            handle,
            ns,
            manager,
            cfg,
        })
    }

    /// The endpoint URL clients should use.
    pub fn endpoint_url(&self) -> String {
        format!(
            "opc.tcp://{}:{}{}",
            advertised_host(&self.cfg.host),
            self.cfg.port,
            self.cfg.endpoint_path
        )
    }

    /// The node manager holding the tags.
    pub fn manager(&self) -> NodeManager {
        self.manager.clone()
    }

    /// Run without the simulation: the values come from the program using
    /// [`crate::provider::TagServer`].
    pub async fn run_provided(self) -> anyhow::Result<()> {
        self.server
            .run()
            .await
            .map_err(|e| anyhow!("server stopped: {e}"))
    }

    /// Run until the handle is cancelled (Ctrl+C in the binary).
    pub async fn run(self) -> anyhow::Result<()> {
        let sim = Simulator::new(&self.cfg, self.ns, self.manager.clone(), &self.handle);
        let token = self.handle.token().clone();
        let cycle = Duration::from_millis(self.cfg.cycle_ms.max(1));
        let subs = self.handle.subscriptions().clone();
        tokio::spawn(sim.run(subs, cycle, token));
        self.server
            .run()
            .await
            .map_err(|e| anyhow!("server stopped: {e}"))
    }
}

/// Host names and addresses the server certificate must list: the machine's
/// name, every interface address and the configured extras. Clients check
/// that the host in the URL they use appears here (BadCertificateHostNameInvalid
/// otherwise).
pub fn certificate_addresses(cfg: &ServerConfig) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: String| {
        if !s.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&s)) {
            out.push(s);
        }
    };
    add(advertised_host("0.0.0.0"));
    add("localhost".into());
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for i in ifaces {
            let ip = i.ip();
            // IPv6 link-local addresses need a zone and are never used in URLs.
            if let std::net::IpAddr::V6(v6) = ip {
                if (v6.segments()[0] & 0xffc0) == 0xfe80 {
                    continue;
                }
            }
            add(ip.to_string());
        }
    }
    for h in &cfg.security.cert_hostnames {
        add(h.trim().to_string());
    }
    out
}

/// Create the server certificate, or re-create it when it does not list all
/// current addresses (new IP from DHCP, new host name, new cert_hostnames).
fn ensure_certificate(cfg: &ServerConfig, app_uri: &str) -> anyhow::Result<()> {
    use opcua::crypto::{ApplicationCertificateKind, CertificateStore, X509Data, X509};
    use opcua::types::ApplicationDescription;

    let pki = PathBuf::from(&cfg.security.pki_dir);
    let cert_path = pki.join("own/cert.der");
    let key_path = pki.join("private/private.pem");
    let wanted = certificate_addresses(cfg);

    if cert_path.exists() && key_path.exists() {
        let cert = std::fs::read(&cert_path)
            .ok()
            .and_then(|der| X509::from_der(&der).ok());
        if let Some(cert) = cert {
            let missing: Vec<&String> = wanted
                .iter()
                .filter(|h| cert.is_hostname_valid(h).is_err())
                .collect();
            let uri_ok = cert.is_application_uri_valid(app_uri).is_ok();
            if missing.is_empty() && uri_ok {
                return Ok(());
            }
            warn!(
                "server certificate re-created (missing: {}{}); clients that \
                 trusted the old one must trust the new one",
                missing
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                if uri_ok { "" } else { ", application URI" }
            );
        }
    }

    let desc = ApplicationDescription {
        application_uri: app_uri.into(),
        application_name: LocalizedText::new("", &format!("PI_OPCUA {}", cfg.plc_name)),
        ..Default::default()
    };
    let mut data = X509Data::from((desc, Some(wanted.clone())));
    data.key_size = 2048;
    data.certificate_duration_days = 5 * 365;
    CertificateStore::create_certificate_and_key(
        ApplicationCertificateKind::RSA,
        &data,
        true,
        &cert_path,
        &key_path,
    )
    .map_err(|e| {
        anyhow!(
            "cannot create the server certificate in {}: {e}",
            pki.display()
        )
    })?;
    info!("server certificate for: {}", wanted.join(", "));
    Ok(())
}

/// `0.0.0.0` cannot be connected to; advertise the machine's name instead.
pub fn advertised_host(host: &str) -> String {
    if host == "0.0.0.0" || host == "::" {
        std::fs::read_to_string("/etc/hostname")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("COMPUTERNAME").ok())
            .unwrap_or_else(|| "localhost".into())
    } else {
        host.to_string()
    }
}

/// Create folders and variables.
fn populate(manager: &NodeManager, ns: u16, cfg: &ServerConfig) {
    let address_space = manager.address_space();
    let mut space = address_space.write();

    let root = NodeId::new(ns, cfg.plc_name.clone());
    space.add_folder(
        &root,
        &cfg.plc_name,
        &cfg.plc_name,
        &NodeId::objects_folder_id(),
    );

    for folder in &cfg.folders {
        let folder_id = NodeId::new(ns, folder.name.clone());
        space.add_folder(&folder_id, &folder.name, &folder.name, &root);
        let vars: Vec<Variable> = folder
            .tags
            .iter()
            .map(|t| make_variable(ns, &folder.name, t))
            .collect();
        let _ = space.add_variables(vars, &folder_id);
    }

    // Server status tags, like a PLC's system data.
    let diag = NodeId::new(ns, DIAG_FOLDER);
    space.add_folder(&diag, DIAG_FOLDER, DIAG_FOLDER, &root);
    let diag_vars = vec![
        diag_variable(
            ns,
            "CycleCount",
            PlcType::UDInt,
            "Simulation cycles since start",
        ),
        diag_variable(ns, "Uptime_s", PlcType::LReal, "Seconds since start"),
        diag_variable(ns, "CycleTime_ms", PlcType::LReal, "Configured cycle time"),
        diag_variable(ns, "Version", PlcType::String, "PI_OPCUA version"),
    ];
    let _ = space.add_variables(diag_vars, &diag);
    set_initial(
        &mut space,
        &tag_node_id(ns, DIAG_FOLDER, "Version"),
        Variant::String(UAString::from(env!("CARGO_PKG_VERSION"))),
    );
    set_initial(
        &mut space,
        &tag_node_id(ns, DIAG_FOLDER, "CycleTime_ms"),
        Variant::Double(cfg.cycle_ms as f64),
    );
}

fn make_variable(ns: u16, folder: &str, tag: &TagConfig) -> Variable {
    let id = tag_node_id(ns, folder, &tag.name);
    let value = match &tag.initial {
        Some(text) => tag
            .plc_type
            .parse_value(text)
            .unwrap_or_else(|_| tag.plc_type.default_value()),
        None => tag.plc_type.default_value(),
    };
    let mut v = Variable::new(&id, tag.name.as_str(), tag.name.as_str(), value);
    v.set_data_type(tag.plc_type.data_type_id());
    if let Some(d) = &tag.description {
        v.set_description(LocalizedText::new("", d));
    }
    let level = if tag.is_writable() {
        AccessLevel::CURRENT_READ | AccessLevel::CURRENT_WRITE
    } else {
        AccessLevel::CURRENT_READ
    };
    v.set_access_level(level);
    v.set_user_access_level(level);
    v
}

fn diag_variable(ns: u16, name: &str, ty: PlcType, desc: &str) -> Variable {
    let t = TagConfig {
        name: name.into(),
        plc_type: ty,
        initial: None,
        writable: Some(false),
        description: Some(desc.into()),
        sim: None,
    };
    make_variable(ns, DIAG_FOLDER, &t)
}

fn set_initial(space: &mut AddressSpace, id: &NodeId, value: Variant) {
    if let Some(opcua::nodes::NodeType::Variable(v)) = space.find_mut(id) {
        let _ = v.set_value(&NumericRange::None, value);
    }
}

/// Current value of a variable in the address space.
fn read_value(space: &AddressSpace, id: &NodeId) -> Option<Variant> {
    match space.find(id) {
        Some(opcua::nodes::NodeType::Variable(v)) => {
            v.value(
                TimestampsToReturn::Neither,
                &NumericRange::None,
                &DataEncoding::Binary,
                0.0,
            )
            .value
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- simulation

struct SimTag {
    id: NodeId,
    path: String,
    ty: PlcType,
    sim: Sim,
    /// Counter state.
    acc: f64,
    /// Mirror: source node, last source value seen, pending delayed values.
    source: Option<NodeId>,
    last_source: Option<Variant>,
    pending: VecDeque<(Instant, Variant)>,
}

/// A writable, non-simulated tag, watched only to log client writes.
struct WatchedTag {
    id: NodeId,
    path: String,
    last: Option<Variant>,
}

struct Simulator {
    manager: NodeManager,
    tags: Vec<SimTag>,
    watched: Vec<WatchedTag>,
    diag_cycles: NodeId,
    diag_uptime: NodeId,
}

impl Simulator {
    fn new(cfg: &ServerConfig, ns: u16, manager: NodeManager, _handle: &ServerHandle) -> Self {
        let mut tags = Vec::new();
        let mut watched = Vec::new();
        for folder in &cfg.folders {
            for t in &folder.tags {
                let id = tag_node_id(ns, &folder.name, &t.name);
                let path = format!("{}.{}", folder.name, t.name);
                match &t.sim {
                    Some(sim) => {
                        let source = match sim {
                            Sim::Mirror { source, .. } => Some(NodeId::new(ns, source.clone())),
                            _ => None,
                        };
                        let acc = match sim {
                            Sim::Counter { min, .. } => *min,
                            _ => 0.0,
                        };
                        tags.push(SimTag {
                            id,
                            path,
                            ty: t.plc_type,
                            sim: sim.clone(),
                            acc,
                            source,
                            last_source: None,
                            pending: VecDeque::new(),
                        });
                    }
                    None if t.is_writable() => watched.push(WatchedTag {
                        id,
                        path,
                        last: None,
                    }),
                    None => {}
                }
            }
        }
        Simulator {
            manager,
            tags,
            watched,
            diag_cycles: tag_node_id(ns, DIAG_FOLDER, "CycleCount"),
            diag_uptime: tag_node_id(ns, DIAG_FOLDER, "Uptime_s"),
        }
    }

    async fn run(
        mut self,
        subs: Arc<SubscriptionCache>,
        cycle: Duration,
        token: tokio_util::sync::CancellationToken,
    ) {
        let start = Instant::now();
        let mut interval = tokio::time::interval(cycle);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut cycles: u32 = 0;
        loop {
            tokio::select! {
                _ = token.cancelled() => break,
                _ = interval.tick() => {}
            }
            cycles = cycles.wrapping_add(1);
            let now = Instant::now();
            let t = now.duration_since(start).as_secs_f64();
            let updates = self.step(now, t, cycles);
            let refs = updates.iter().map(|(id, v)| (id, None, v.clone()));
            if let Err(e) = self.manager.set_values(&subs, refs) {
                warn!("simulation update failed: {e}");
            }
        }
    }

    /// Compute one cycle. Returns the values to publish.
    fn step(&mut self, now: Instant, t: f64, cycles: u32) -> Vec<(NodeId, DataValue)> {
        let mut out = Vec::with_capacity(self.tags.len() + 2);
        let space_lock = self.manager.address_space();
        let space = space_lock.read();

        for w in &mut self.watched {
            let v = read_value(&space, &w.id);
            if w.last.is_some() && v != w.last {
                if let Some(v) = &v {
                    info!("{} = {}", w.path, crate::plc_types::format_variant(v));
                }
            }
            w.last = v;
        }

        for tag in &mut self.tags {
            let value: Option<Variant> = match &tag.sim {
                Sim::Counter { step, min, max } => {
                    let v = tag.acc;
                    tag.acc += step;
                    if let Some(max) = max {
                        if tag.acc > *max {
                            tag.acc = *min;
                        }
                    }
                    Some(tag.ty.from_f64(v))
                }
                Sim::Toggle { period_ms } => {
                    let half = (*period_ms).max(2) as f64 / 2000.0;
                    let on = ((t / half) as u64) % 2 == 1;
                    Some(convert_variant(&Variant::Boolean(on), tag.ty))
                }
                Sim::Sine {
                    period_ms,
                    amplitude,
                    offset,
                } => {
                    let p = (*period_ms).max(1) as f64 / 1000.0;
                    let x = offset + amplitude * (2.0 * std::f64::consts::PI * t / p).sin();
                    Some(number_value(tag.ty, x))
                }
                Sim::Ramp {
                    period_ms,
                    min,
                    max,
                } => {
                    let p = (*period_ms).max(1) as f64 / 1000.0;
                    let x = min + (max - min) * ((t % p) / p);
                    Some(number_value(tag.ty, x))
                }
                Sim::Square {
                    period_ms,
                    low,
                    high,
                } => {
                    let p = (*period_ms).max(1) as f64 / 1000.0;
                    let x = if (t % p) < p / 2.0 { *low } else { *high };
                    Some(number_value(tag.ty, x))
                }
                Sim::Clock => Some(clock_value(tag.ty)),
                Sim::Mirror { delay_ms, .. } => {
                    let src = tag.source.as_ref().and_then(|s| read_value(&space, s));
                    if let Some(src) = src {
                        if tag.last_source.as_ref() != Some(&src) {
                            let first = tag.last_source.is_none();
                            tag.last_source = Some(src.clone());
                            let due = if first {
                                now
                            } else {
                                now + Duration::from_millis(*delay_ms)
                            };
                            tag.pending.push_back((due, src));
                        }
                    }
                    let mut latest = None;
                    while tag.pending.front().is_some_and(|(due, _)| *due <= now) {
                        latest = tag.pending.pop_front().map(|(_, v)| v);
                    }
                    latest.map(|v| {
                        let v = convert_variant(&v, tag.ty);
                        log::debug!("{} <- {}", tag.path, crate::plc_types::format_variant(&v));
                        v
                    })
                }
            };
            if let Some(v) = value {
                out.push((tag.id.clone(), DataValue::new_now(v)));
            }
        }
        drop(space);

        out.push((
            self.diag_cycles.clone(),
            DataValue::new_now(Variant::UInt32(cycles)),
        ));
        out.push((
            self.diag_uptime.clone(),
            DataValue::new_now(Variant::Double(t)),
        ));
        out
    }
}

/// Numbers for numeric tags; Bool is true when > 0; String gets the text.
fn number_value(ty: PlcType, x: f64) -> Variant {
    match ty {
        PlcType::Bool => Variant::Boolean(x > 0.0),
        PlcType::String => Variant::String(UAString::from(format!("{x:.3}"))),
        _ => ty.from_f64(x),
    }
}

fn clock_value(ty: PlcType) -> Variant {
    let now = DateTime::now();
    let chrono = now.as_chrono();
    let local = chrono.with_timezone(&chrono::Local);
    match ty {
        PlcType::String => Variant::String(UAString::from(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
        )),
        _ => {
            use chrono::Timelike;
            ty.from_f64(local.num_seconds_from_midnight() as f64)
        }
    }
}

/// Load a config file, or the built-in demo when `path` is `None`.
pub fn load_config(path: Option<&std::path::Path>) -> anyhow::Result<ServerConfig> {
    match path {
        Some(p) => ServerConfig::load(p),
        None => Ok(ServerConfig::demo()),
    }
    .context("server configuration")
}
