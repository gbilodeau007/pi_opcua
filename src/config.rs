//! Server configuration, read from a TOML file.
//!
//! The file describes the network side (port, security, users) and the tag
//! table the simulated PLC exposes, grouped in folders like data blocks.
//! Run `pi_opcua_server --write-config my.toml` to get a commented starting
//! point.

use std::path::Path;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::plc_types::PlcType;

/// The default configuration, also written by `--write-config`.
pub const DEFAULT_CONFIG_TOML: &str = include_str!("default_server.toml");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// Name of the simulated PLC. Also the name of the root folder under
    /// Objects and part of the application URI.
    #[serde(default = "default_plc_name")]
    pub plc_name: String,
    /// Address to listen on. `0.0.0.0` listens on every interface.
    #[serde(default = "default_host")]
    pub host: String,
    /// TCP port (4840 is the standard OPC UA port).
    #[serde(default = "default_port")]
    pub port: u16,
    /// Endpoint path, e.g. `/` gives `opc.tcp://host:4840/`.
    #[serde(default = "default_path")]
    pub endpoint_path: String,
    /// Namespace URI of the tags. Clients find the namespace index from it.
    #[serde(default = "default_namespace")]
    pub namespace_uri: String,
    /// Simulation cycle in milliseconds.
    #[serde(default = "default_cycle_ms")]
    pub cycle_ms: u64,
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default, rename = "folder")]
    pub folders: Vec<FolderConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityConfig {
    /// Offer the unsecured endpoint (SecurityPolicy None).
    #[serde(default = "yes")]
    pub allow_none: bool,
    /// Offer Basic256Sha256 and Aes256Sha256RsaPss with Sign.
    #[serde(default = "yes")]
    pub allow_sign: bool,
    /// Offer Basic256Sha256 and Aes256Sha256RsaPss with SignAndEncrypt.
    #[serde(default = "yes")]
    pub allow_sign_encrypt: bool,
    /// Accept anonymous logins.
    #[serde(default = "yes")]
    pub anonymous: bool,
    /// Accept every client certificate (handy for testing). When false, put
    /// trusted client certificates in `<pki_dir>/trusted`; rejected ones
    /// land in `<pki_dir>/rejected`.
    #[serde(default = "yes")]
    pub trust_client_certs: bool,
    /// Folder for the server certificate and the trust lists. A self-signed
    /// certificate is created there on first start.
    #[serde(default = "default_pki")]
    pub pki_dir: String,
    /// Extra host names or addresses to put in the server certificate, e.g. a
    /// DNS name or a NAT/public address clients use. The machine's own name
    /// and all its IP addresses are always included.
    #[serde(default)]
    pub cert_hostnames: Vec<String>,
    /// User name / password logins.
    #[serde(default, rename = "user")]
    pub users: Vec<UserConfig>,
}

impl Default for ServerConfig {
    /// Every setting at its default, with no tags.
    fn default() -> Self {
        toml::from_str("").expect("every setting has a default")
    }
}

impl Default for SecurityConfig {
    fn default() -> Self {
        SecurityConfig {
            allow_none: true,
            allow_sign: true,
            allow_sign_encrypt: true,
            anonymous: true,
            trust_client_certs: true,
            pki_dir: default_pki(),
            cert_hostnames: Vec::new(),
            users: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserConfig {
    pub name: String,
    pub password: String,
}

/// A folder of tags (like a data block or a tag table).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderConfig {
    pub name: String,
    #[serde(default, rename = "tag")]
    pub tags: Vec<TagConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagConfig {
    pub name: String,
    #[serde(rename = "type")]
    pub plc_type: PlcType,
    /// Start value, as text (`TRUE`, `42`, `16#FF`, `3.5`, `hello`).
    #[serde(default)]
    pub initial: Option<String>,
    /// Whether clients may write the tag. Simulated tags are read-only unless
    /// this is set.
    #[serde(default)]
    pub writable: Option<bool>,
    /// Free text shown as the node's Description.
    #[serde(default)]
    pub description: Option<String>,
    /// Let the server drive the value.
    #[serde(default)]
    pub sim: Option<Sim>,
}

impl TagConfig {
    /// Writable unless simulated, if not stated.
    pub fn is_writable(&self) -> bool {
        self.writable.unwrap_or(self.sim.is_none())
    }
}

/// How the simulator drives a tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Sim {
    /// Adds `step` every cycle; wraps from `max` back to `min`.
    Counter {
        #[serde(default = "one")]
        step: f64,
        #[serde(default)]
        min: f64,
        #[serde(default)]
        max: Option<f64>,
    },
    /// Flips every `period_ms / 2` (a clock bit, like _Clock_1s).
    Toggle {
        #[serde(default = "default_period")]
        period_ms: u64,
    },
    /// `offset + amplitude * sin(2π t / period)`.
    Sine {
        #[serde(default = "default_period")]
        period_ms: u64,
        #[serde(default = "one")]
        amplitude: f64,
        #[serde(default)]
        offset: f64,
    },
    /// Sawtooth from `min` to `max` over `period_ms`.
    Ramp {
        #[serde(default = "default_period")]
        period_ms: u64,
        #[serde(default)]
        min: f64,
        #[serde(default = "hundred")]
        max: f64,
    },
    /// Square wave between `low` and `high`.
    Square {
        #[serde(default = "default_period")]
        period_ms: u64,
        #[serde(default)]
        low: f64,
        #[serde(default = "one")]
        high: f64,
    },
    /// Follows another tag (`Folder.Tag`), optionally after `delay_ms`, like a
    /// PLC output that answers a command. Good for write → feedback tests.
    Mirror {
        source: String,
        #[serde(default)]
        delay_ms: u64,
    },
    /// Local time as text `YYYY-MM-DD HH:MM:SS` (String tags) or seconds
    /// since midnight (number tags).
    Clock,
}

impl ServerConfig {
    /// Load from a TOML file.
    pub fn load(path: &Path) -> anyhow::Result<ServerConfig> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    /// Parse TOML text and check it.
    pub fn parse(text: &str) -> anyhow::Result<ServerConfig> {
        let cfg: ServerConfig = toml::from_str(text)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// The built-in demo configuration.
    pub fn demo() -> ServerConfig {
        Self::parse(DEFAULT_CONFIG_TOML).expect("built-in config is valid")
    }

    /// Check names, initial values and mirror sources.
    pub fn validate(&self) -> anyhow::Result<()> {
        let mut seen = std::collections::HashSet::new();
        for folder in &self.folders {
            check_name(&folder.name)?;
            for tag in &folder.tags {
                // Tag names may contain dots ("Data.Level"); folder names not.
                if tag.name.trim().is_empty() || tag.name.contains('/') {
                    anyhow::bail!(
                        "'{}' is not a valid tag name (no empty names or '/')",
                        tag.name
                    );
                }
                let path = format!("{}.{}", folder.name, tag.name);
                if !seen.insert(path.clone()) {
                    anyhow::bail!("tag {path} is defined twice");
                }
                if let Some(init) = &tag.initial {
                    tag.plc_type
                        .parse_value(init)
                        .map_err(|e| anyhow::anyhow!("{path}: {e}"))?;
                }
            }
        }
        for folder in &self.folders {
            for tag in &folder.tags {
                if let Some(Sim::Mirror { source, .. }) = &tag.sim {
                    if !seen.contains(source) {
                        anyhow::bail!(
                            "{}.{}: mirror source '{source}' is not a tag (use Folder.Tag)",
                            folder.name,
                            tag.name
                        );
                    }
                }
            }
        }
        if self.security.users.is_empty() && !self.security.anonymous {
            anyhow::bail!("anonymous logins are off and no [[security.user]] is defined");
        }
        if !(self.security.allow_none
            || self.security.allow_sign
            || self.security.allow_sign_encrypt)
        {
            anyhow::bail!("every endpoint is turned off in [security]");
        }
        Ok(())
    }

    /// Number of tags in all folders.
    pub fn tag_count(&self) -> usize {
        self.folders.iter().map(|f| f.tags.len()).sum()
    }
}

fn check_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty() || name.contains('.') || name.contains('/') {
        anyhow::bail!("'{name}' is not a valid name (no empty names, '.' or '/')");
    }
    Ok(())
}

fn default_plc_name() -> String {
    "PI_PLC".into()
}
fn default_host() -> String {
    "0.0.0.0".into()
}
fn default_port() -> u16 {
    4840
}
fn default_path() -> String {
    "/".into()
}
fn default_namespace() -> String {
    crate::DEFAULT_NAMESPACE_URI.into()
}
fn default_cycle_ms() -> u64 {
    100
}
fn default_pki() -> String {
    "pki-server".into()
}
fn default_period() -> u64 {
    1000
}
fn yes() -> bool {
    true
}
fn one() -> f64 {
    1.0
}
fn hundred() -> f64 {
    100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_config_is_valid() {
        let cfg = ServerConfig::demo();
        assert!(cfg.tag_count() > 10);
        assert_eq!(cfg.port, 4840);
    }

    #[test]
    fn bad_mirror_is_rejected() {
        let text = r#"
            [[folder]]
            name = "A"
            [[folder.tag]]
            name = "X"
            type = "Bool"
            sim = { kind = "mirror", source = "A.Nope" }
        "#;
        assert!(ServerConfig::parse(text).is_err());
    }

    #[test]
    fn bad_initial_is_rejected() {
        let text = r#"
            [[folder]]
            name = "A"
            [[folder.tag]]
            name = "X"
            type = "Int"
            initial = "99999"
        "#;
        assert!(ServerConfig::parse(text).is_err());
    }
}
