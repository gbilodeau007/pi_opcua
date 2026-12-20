//! OPC UA client helpers: connect to a server (a real PLC or the PI_OPCUA
//! server), browse, read, write and subscribe.
//!
//! These wrap the async-opcua session API with PLC-friendly types so the CLI
//! client and, later, the RhubarbPi Studio IDE can share them.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use opcua::client::{ClientBuilder, IdentityToken, Session};
use opcua::crypto::SecurityPolicy;
use opcua::types::{
    AttributeId, BrowseDescription, BrowseDirection, BrowseResultMask, DataValue,
    EndpointDescription, MessageSecurityMode, NodeClass, NodeId, NumericRange, QualifiedName,
    ReadValueId, ReferenceDescription, ReferenceTypeId, StatusCode, TimestampsToReturn,
    UserTokenType, VariableId, Variant, WriteValue,
};
use tokio::task::JoinHandle;

use crate::plc_types::PlcType;

/// Which endpoint security to ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityMode {
    /// No signing, no encryption.
    None,
    /// Messages signed.
    Sign,
    /// Messages signed and encrypted.
    SignAndEncrypt,
}

impl SecurityMode {
    fn message_mode(self) -> MessageSecurityMode {
        match self {
            SecurityMode::None => MessageSecurityMode::None,
            SecurityMode::Sign => MessageSecurityMode::Sign,
            SecurityMode::SignAndEncrypt => MessageSecurityMode::SignAndEncrypt,
        }
    }
}

impl FromStr for SecurityMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
            "none" => Ok(SecurityMode::None),
            "sign" => Ok(SecurityMode::Sign),
            "signandencrypt" | "encrypt" | "signencrypt" => Ok(SecurityMode::SignAndEncrypt),
            _ => Err(format!("unknown security mode '{s}' (none, sign, encrypt)")),
        }
    }
}

/// How to connect.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// `opc.tcp://host:port/path`
    pub url: String,
    pub mode: SecurityMode,
    /// Security policy name (`Basic256Sha256`, `Aes256Sha256RsaPss`, ...).
    /// `None` picks the strongest policy the server offers for `mode`.
    pub policy: Option<String>,
    /// User name and password; anonymous when `None`.
    pub user: Option<(String, String)>,
    /// Folder for the client certificate and trusted server certificates.
    pub pki_dir: PathBuf,
    /// Trust any server certificate (testing).
    pub trust_server: bool,
    /// Timeout for connecting and for each request.
    pub timeout: Duration,
}

impl ConnectOptions {
    pub fn new(url: impl Into<String>) -> Self {
        ConnectOptions {
            url: url.into(),
            mode: SecurityMode::None,
            policy: None,
            user: None,
            pki_dir: PathBuf::from("pki-client"),
            trust_server: true,
            timeout: Duration::from_secs(5),
        }
    }
}

/// An open session.
pub struct Connection {
    pub session: Arc<Session>,
    pub endpoint: EndpointDescription,
    event_loop: JoinHandle<StatusCode>,
}

/// One child found by browsing.
#[derive(Debug, Clone)]
pub struct BrowseItem {
    pub node_id: NodeId,
    pub browse_name: String,
    pub display_name: String,
    pub node_class: NodeClass,
}

/// Facts about a variable.
#[derive(Debug, Clone)]
pub struct VariableInfo {
    pub node_id: NodeId,
    pub data_type: Option<NodeId>,
    pub plc_type: Option<PlcType>,
    pub writable: bool,
    pub value: DataValue,
}

fn client_builder(opts: &ConnectOptions) -> ClientBuilder {
    ClientBuilder::new()
        .application_name("PI_OPCUA client")
        .application_uri("urn:rhubarbpi:pi_opcua:client")
        .product_uri("urn:rhubarbpi:pi_opcua")
        .pki_dir(opts.pki_dir.clone())
        .create_sample_keypair(true)
        .trust_server_certs(opts.trust_server)
        // In trust-any test mode also skip the host name / application URI /
        // validity date checks: PLCs often have certificates that do not
        // list the address used to reach them. --strict-certs checks all.
        .verify_server_certs(!opts.trust_server)
        .session_retry_limit(0)
        .request_timeout(opts.timeout)
}

/// Ask a server for its endpoints (GetEndpoints, no session needed).
pub async fn get_endpoints(opts: &ConnectOptions) -> anyhow::Result<Vec<EndpointDescription>> {
    let client = client_builder(opts)
        .client()
        .map_err(|e| anyhow!("client config: {}", e.join(", ")))?;
    let eps = tokio::time::timeout(
        opts.timeout,
        client.get_server_endpoints_from_url(opts.url.as_str()),
    )
    .await
    .map_err(|_| anyhow!("no answer from {} within {:?}", opts.url, opts.timeout))?
    .map_err(|e| anyhow!("GetEndpoints on {} failed: {e}", opts.url))?;
    Ok(eps)
}

/// Short name of a security policy URI (`...#Basic256Sha256` → `Basic256Sha256`).
pub fn policy_name(uri: &str) -> &str {
    uri.rsplit('#').next().unwrap_or(uri)
}

/// Policy names compared without case and `_`/`-`, so `Aes128Sha256RsaOaep`
/// matches the URI name `Aes128_Sha256_RsaOaep`.
fn same_policy(a: &str, b: &str) -> bool {
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| *c != '_' && *c != '-')
            .flat_map(char::to_lowercase)
            .collect()
    };
    norm(a) == norm(b)
}

/// Pick the endpoint to use from what the server offers.
pub fn choose_endpoint(
    endpoints: &[EndpointDescription],
    opts: &ConnectOptions,
) -> anyhow::Result<EndpointDescription> {
    let want_mode = opts.mode.message_mode();
    let want_token = if opts.user.is_some() {
        UserTokenType::UserName
    } else {
        UserTokenType::Anonymous
    };
    let mut candidates: Vec<&EndpointDescription> = endpoints
        .iter()
        .filter(|e| e.security_mode == want_mode)
        .filter(|e| match &opts.policy {
            Some(p) => same_policy(policy_name(e.security_policy_uri.as_ref()), p),
            None => true,
        })
        .filter(|e| {
            e.user_identity_tokens
                .as_ref()
                .is_some_and(|t| t.iter().any(|t| t.token_type == want_token))
        })
        .collect();
    // Strongest first: the server's own security level, then a known ranking.
    candidates.sort_by_key(|e| {
        let rank = match SecurityPolicy::from_uri(e.security_policy_uri.as_ref()) {
            SecurityPolicy::Aes256Sha256RsaPss => 5,
            SecurityPolicy::Basic256Sha256 => 4,
            SecurityPolicy::Aes128Sha256RsaOaep => 3,
            SecurityPolicy::Basic256 => 2,
            SecurityPolicy::Basic128Rsa15 => 1,
            _ => 0,
        };
        std::cmp::Reverse((e.security_level, rank))
    });
    match candidates.first() {
        Some(e) => {
            let mut e = (*e).clone();
            // Servers often advertise a host name or address the client cannot
            // reach (0.0.0.0, a PLC's internal name, NAT). Keep the URL the
            // user typed.
            e.endpoint_url = opts.url.as_str().into();
            Ok(e)
        }
        None => {
            let offered: Vec<String> = endpoints.iter().map(describe_endpoint).collect();
            bail!(
                "the server has no endpoint with security {:?}{}{} \nIt offers:\n  {}",
                opts.mode,
                opts.policy
                    .as_ref()
                    .map(|p| format!(", policy {p}"))
                    .unwrap_or_default(),
                if opts.user.is_some() {
                    ", user name login"
                } else {
                    ", anonymous login"
                },
                offered.join("\n  ")
            )
        }
    }
}

/// A short tip for common connection failures.
fn hint(reason: &str, opts: &ConnectOptions) -> String {
    let pki = opts.pki_dir.display();
    if reason.contains("HostNameInvalid") {
        " (the server certificate does not list the host in the URL; connect \
         with a host name it lists, or leave out --strict-certs)"
            .into()
    } else if reason.contains("IdentityToken") || reason.contains("UserAccessDenied") {
        " (wrong user name or password, or the login type is not allowed)".into()
    } else if reason.contains("Certificate") || reason.contains("SecurityChecks") {
        format!(
            " (a certificate was not trusted. If this client rejected the \
             server's, it is in {pki}/rejected: move it to \
             {pki}/trusted. If the server/PLC rejected this client's, \
             trust {pki}/own/cert.der there. -v shows which.)"
        )
    } else {
        String::new()
    }
}

/// One line describing an endpoint.
pub fn describe_endpoint(e: &EndpointDescription) -> String {
    let tokens: Vec<String> = e
        .user_identity_tokens
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|t| format!("{:?}", t.token_type))
        .collect();
    format!(
        "{:<22} {:<15} level {:>3}  logins: {}   ({})",
        policy_name(e.security_policy_uri.as_ref()),
        format!("{:?}", e.security_mode),
        e.security_level,
        tokens.join(", "),
        e.endpoint_url.as_ref()
    )
}

impl Connection {
    /// Connect and open a session.
    pub async fn connect(opts: &ConnectOptions) -> anyhow::Result<Connection> {
        let endpoints = get_endpoints(opts).await?;
        let endpoint = choose_endpoint(&endpoints, opts)?;
        let identity = match &opts.user {
            Some((u, p)) => IdentityToken::new_user_name(u.clone(), p.clone()),
            None => IdentityToken::Anonymous,
        };
        let mut client = client_builder(opts)
            .client()
            .map_err(|e| anyhow!("client config: {}", e.join(", ")))?;
        let (session, event_loop) = client
            .connect_to_endpoint_directly(endpoint.clone(), identity)
            .map_err(|e| anyhow!("cannot use endpoint: {e}"))?;
        let mut event_loop = event_loop.spawn();

        let connected = tokio::select! {
            ok = session.wait_for_connection() => ok,
            status = &mut event_loop => {
                let status = status.unwrap_or(StatusCode::BadUnexpectedError).to_string();
                bail!("connection failed: {status}{}", hint(&status, opts));
            }
            _ = tokio::time::sleep(opts.timeout) => {
                event_loop.abort();
                bail!("no session within {:?}", opts.timeout);
            }
        };
        if !connected {
            // The event loop ends with the reason (e.g. BadIdentityTokenRejected
            // for a wrong password, BadSecurityChecksFailed for a rejected
            // certificate).
            let reason = match tokio::time::timeout(Duration::from_secs(2), &mut event_loop).await {
                Ok(Ok(status)) => status.to_string(),
                _ => {
                    event_loop.abort();
                    "no reason given".into()
                }
            };
            bail!("connection failed: {reason}{}", hint(&reason, opts));
        }
        Ok(Connection {
            session,
            endpoint,
            event_loop,
        })
    }

    /// Close the session cleanly.
    pub async fn disconnect(self) {
        let _ = self.session.disconnect().await;
        let _ = tokio::time::timeout(Duration::from_secs(2), self.event_loop).await;
    }

    /// Read the Value attribute of nodes.
    pub async fn read_values(&self, nodes: &[NodeId]) -> anyhow::Result<Vec<DataValue>> {
        let ids: Vec<ReadValueId> = nodes.iter().cloned().map(ReadValueId::from).collect();
        self.read_ids(&ids).await
    }

    /// Read any attributes.
    pub async fn read_ids(&self, ids: &[ReadValueId]) -> anyhow::Result<Vec<DataValue>> {
        let mut out = Vec::with_capacity(ids.len());
        // Stay under typical server limits (S7-1500: ~1000 per request).
        for chunk in ids.chunks(500) {
            let mut r = self
                .session
                .read(chunk, TimestampsToReturn::Both, 0.0)
                .await
                .map_err(|e| anyhow!("Read failed: {e}"))?;
            out.append(&mut r);
        }
        Ok(out)
    }

    /// Data type, access level and value of variables.
    pub async fn variable_info(&self, nodes: &[NodeId]) -> anyhow::Result<Vec<VariableInfo>> {
        let mut ids = Vec::with_capacity(nodes.len() * 3);
        for n in nodes {
            ids.push(attr(n, AttributeId::DataType));
            ids.push(attr(n, AttributeId::UserAccessLevel));
            ids.push(attr(n, AttributeId::Value));
        }
        let r = self.read_ids(&ids).await?;
        Ok(nodes
            .iter()
            .zip(r.chunks(3))
            .map(|(n, v)| {
                let data_type = match &v[0].value {
                    Some(Variant::NodeId(id)) => Some((**id).clone()),
                    _ => None,
                };
                let writable = match &v[1].value {
                    Some(Variant::Byte(level)) => level & 0x02 != 0,
                    _ => false,
                };
                VariableInfo {
                    node_id: n.clone(),
                    plc_type: data_type.as_ref().and_then(PlcType::from_data_type),
                    data_type,
                    writable,
                    value: v[2].clone(),
                }
            })
            .collect())
    }

    /// Write values. Returns one status per node.
    pub async fn write_values(
        &self,
        values: &[(NodeId, Variant)],
    ) -> anyhow::Result<Vec<StatusCode>> {
        let wv: Vec<WriteValue> = values
            .iter()
            .map(|(n, v)| WriteValue {
                node_id: n.clone(),
                attribute_id: AttributeId::Value as u32,
                index_range: NumericRange::None,
                // Value only, no timestamps: some PLCs (S7) refuse writes
                // that carry timestamps.
                value: DataValue {
                    value: Some(v.clone()),
                    ..Default::default()
                },
            })
            .collect();
        self.session
            .write(&wv)
            .await
            .map_err(|e| anyhow!("Write failed: {e}"))
    }

    /// Write a value given as text. The type comes from `ty`, or else from the
    /// variable's DataType attribute.
    pub async fn write_text(
        &self,
        node: &NodeId,
        text: &str,
        ty: Option<PlcType>,
    ) -> anyhow::Result<(Variant, StatusCode)> {
        let ty = match ty {
            Some(t) => t,
            None => {
                let info = self.variable_info(std::slice::from_ref(node)).await?;
                let info = &info[0];
                match info
                    .plc_type
                    .or_else(|| info.value.value.as_ref().and_then(PlcType::of_variant))
                {
                    Some(t) => t,
                    None => bail!(
                        "cannot tell the type of {node} (DataType {}); pass --type",
                        info.data_type
                            .as_ref()
                            .map(|d| d.to_string())
                            .unwrap_or_else(|| "unreadable".into())
                    ),
                }
            }
        };
        let v = ty.parse_value(text).map_err(|e| anyhow!(e))?;
        let st = self.write_values(&[(node.clone(), v.clone())]).await?;
        Ok((
            v,
            st.first()
                .copied()
                .unwrap_or(StatusCode::BadUnexpectedError),
        ))
    }

    /// Hierarchical children of a node (follows continuation points).
    pub async fn browse(&self, node: &NodeId) -> anyhow::Result<Vec<BrowseItem>> {
        let desc = BrowseDescription {
            node_id: node.clone(),
            browse_direction: BrowseDirection::Forward,
            reference_type_id: ReferenceTypeId::HierarchicalReferences.into(),
            include_subtypes: true,
            node_class_mask: 0,
            result_mask: BrowseResultMask::All as u32,
        };
        let mut results = self
            .session
            .browse(&[desc], 1000, None)
            .await
            .map_err(|e| anyhow!("Browse failed: {e}"))?;
        let mut items = Vec::new();
        let Some(mut res) = results.pop() else {
            return Ok(items);
        };
        loop {
            if !res.status_code.is_good() {
                bail!("Browse of {node}: {}", res.status_code);
            }
            for r in res.references.take().unwrap_or_default() {
                items.push(to_item(r));
            }
            if res.continuation_point.is_null() {
                break;
            }
            let cp = res.continuation_point.clone();
            match self
                .session
                .browse_next(false, &[cp])
                .await
                .map_err(|e| anyhow!("BrowseNext failed: {e}"))?
                .pop()
            {
                Some(next) => res = next,
                None => break,
            }
        }
        Ok(items)
    }

    /// The server's namespace table.
    pub async fn namespaces(&self) -> anyhow::Result<Vec<String>> {
        let v = self
            .read_values(&[VariableId::Server_NamespaceArray.into()])
            .await?;
        match v.first().and_then(|d| d.value.clone()) {
            Some(Variant::Array(arr)) => Ok(arr
                .values
                .iter()
                .map(|s| match s {
                    Variant::String(s) => s.as_ref().to_string(),
                    other => other.to_string(),
                })
                .collect()),
            other => bail!("unexpected NamespaceArray value: {other:?}"),
        }
    }

    /// Index of a namespace URI.
    pub async fn namespace_index(&self, uri: &str) -> anyhow::Result<Option<u16>> {
        Ok(self
            .namespaces()
            .await?
            .iter()
            .position(|n| n == uri)
            .map(|i| i as u16))
    }
}

fn attr(node: &NodeId, a: AttributeId) -> ReadValueId {
    ReadValueId {
        node_id: node.clone(),
        attribute_id: a as u32,
        index_range: NumericRange::None,
        data_encoding: QualifiedName::null(),
    }
}

fn to_item(r: ReferenceDescription) -> BrowseItem {
    BrowseItem {
        node_id: r.node_id.node_id,
        browse_name: r.browse_name.name.as_ref().to_string(),
        display_name: r.display_name.text.as_ref().to_string(),
        node_class: r.node_class,
    }
}

/// Parse a NodeId as written by OPC UA tools (`ns=3;s="DB1"."Speed"`,
/// `ns=2;i=1001`, `i=85`). Text without `ns=`/`i=`/`s=` is taken as a string
/// id in `default_ns`, so `Commands.Motor_Start` works against PI_OPCUA.
pub fn parse_node_id(text: &str, default_ns: u16) -> anyhow::Result<NodeId> {
    let t = text.trim();
    if t.is_empty() {
        bail!("empty NodeId");
    }
    let looks_full =
        t.starts_with("ns=") || ["i=", "s=", "g=", "b="].iter().any(|p| t.starts_with(p));
    if looks_full {
        NodeId::from_str(t).map_err(|e| anyhow!("bad NodeId '{t}': {e:?}"))
    } else if let Some(name) = well_known(t) {
        Ok(name)
    } else {
        Ok(NodeId::new(default_ns, t.to_string()))
    }
}

fn well_known(t: &str) -> Option<NodeId> {
    Some(match t.to_ascii_lowercase().as_str() {
        "root" => NodeId::root_folder_id(),
        "objects" => NodeId::objects_folder_id(),
        "types" => NodeId::types_folder_id(),
        "views" => NodeId::views_folder_id(),
        "server" => opcua::types::ObjectId::Server.into(),
        _ => return None,
    })
}

/// A value with its status and source time, for printing.
pub struct ShowValue<'a>(pub &'a DataValue);

impl fmt::Display for ShowValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let dv = self.0;
        match &dv.value {
            Some(v) => write!(f, "{}", crate::plc_types::format_variant(v))?,
            None => write!(f, "<no value>")?,
        }
        let status = dv.status.unwrap_or(StatusCode::Good);
        if !status.is_good() {
            write!(f, "  [{status}]")?;
        }
        if let Some(ts) = &dv.source_timestamp {
            let local = ts.as_chrono().with_timezone(&chrono::Local);
            write!(f, "  @ {}", local.format("%H:%M:%S%.3f"))?;
        }
        Ok(())
    }
}

/// Convenience used by tests and the CLI: context for errors with a node.
pub trait NodeContext<T> {
    fn for_node(self, node: &NodeId) -> anyhow::Result<T>;
}

impl<T> NodeContext<T> for anyhow::Result<T> {
    fn for_node(self, node: &NodeId) -> anyhow::Result<T> {
        self.with_context(|| format!("node {node}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_id_forms() {
        assert_eq!(
            parse_node_id("Commands.Motor_Start", 2).unwrap(),
            NodeId::new(2, "Commands.Motor_Start")
        );
        assert_eq!(
            parse_node_id("ns=3;i=1001", 2).unwrap(),
            NodeId::new(3, 1001u32)
        );
        assert_eq!(
            parse_node_id("i=85", 2).unwrap(),
            NodeId::objects_folder_id()
        );
        assert_eq!(
            parse_node_id("objects", 2).unwrap(),
            NodeId::objects_folder_id()
        );
        assert_eq!(
            parse_node_id("ns=3;s=\"DB1\".\"Speed\"", 2).unwrap(),
            NodeId::new(3, "\"DB1\".\"Speed\"")
        );
    }

    #[test]
    fn policy_names_match_loosely() {
        assert!(same_policy("Aes128_Sha256_RsaOaep", "aes128sha256rsaoaep"));
        assert!(same_policy("Basic256Sha256", "basic256sha256"));
        assert!(!same_policy("Basic256", "Basic256Sha256"));
    }

    #[test]
    fn security_names() {
        assert_eq!(
            "encrypt".parse::<SecurityMode>().unwrap(),
            SecurityMode::SignAndEncrypt
        );
        assert_eq!("Sign".parse::<SecurityMode>().unwrap(), SecurityMode::Sign);
        assert!("bogus".parse::<SecurityMode>().is_err());
    }
}
