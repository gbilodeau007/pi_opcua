//! Tag provider mode: the server shows the tags of a real program (a PLC
//! runtime) instead of simulating them.
//!
//! The program builds a [`TagServer`] with its tags, then, between two of its
//! cycles:
//!
//! - [`TagServer::take_writes`] gives the values clients wrote since the last
//!   call, to put into the program's memory;
//! - [`TagServer::set_values`] publishes the program's current values, which
//!   also notifies subscribed clients.
//!
//! A client write is checked (writable tag, right data type) and answered Good
//! at once; the program applies it at its next cycle, as a PLC does. While
//! [`TagServer::set_accepting`] is off (the PLC is in STOP), writes are answered
//! `BadOutOfService`.
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use pi_opcua::plc_types::PlcType;
//! use pi_opcua::provider::{ProviderTag, TagServer};
//! let mut cfg = pi_opcua::config::ServerConfig::default();
//! cfg.port = 4840;
//! let tags = vec![ProviderTag::new("Motor", PlcType::Bool, true)];
//! let server = TagServer::start(cfg, "Tags", tags)?;
//! server.set_values([(0, pi_opcua::opcua::types::Variant::Boolean(true))]);
//! for (index, value) in server.take_writes() { /* into the PLC memory */ }
//! server.stop().await;
//! # Ok(()) }
//! ```

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::anyhow;
use opcua::server::node_manager::memory::SimpleNodeManager;
use opcua::server::ServerHandle;
use opcua::types::{DataValue, NodeId, StatusCode, Variant};
use tokio::task::JoinHandle;

use crate::config::{FolderConfig, ServerConfig, TagConfig};
use crate::plc_types::PlcType;
use crate::server::{tag_node_id, PlcServer, DIAG_FOLDER};

/// One tag the program shows.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderTag {
    /// Its name, and NodeId `<folder>.<name>`. May contain dots, not `/`.
    pub name: String,
    pub plc_type: PlcType,
    /// Whether clients may write it.
    pub writable: bool,
    /// Shown as the variable's description (empty: none).
    pub description: String,
}

impl ProviderTag {
    pub fn new(name: &str, plc_type: PlcType, writable: bool) -> Self {
        ProviderTag {
            name: name.into(),
            plc_type,
            writable,
            description: String::new(),
        }
    }
}

/// A running server showing a program's tags.
pub struct TagServer {
    handle: ServerHandle,
    manager: Arc<SimpleNodeManager>,
    ids: Vec<NodeId>,
    types: Vec<PlcType>,
    writes: Mutex<Receiver<(usize, Variant)>>,
    accepting: Arc<AtomicBool>,
    written: Arc<AtomicU32>,
    task: Mutex<Option<JoinHandle<anyhow::Result<()>>>>,
    diag_cycles: NodeId,
    diag_uptime: NodeId,
    updates: AtomicU32,
    started: Instant,
    url: String,
}

impl TagServer {
    /// Builds the server for `tags`, all in one folder, and starts it on the
    /// current tokio runtime. The folders and tags of `cfg` are replaced; its
    /// endpoints, users and certificates apply as for the simulated PLC.
    pub fn start(
        mut cfg: ServerConfig,
        folder: &str,
        tags: Vec<ProviderTag>,
    ) -> anyhow::Result<TagServer> {
        let mut seen = std::collections::HashSet::new();
        for t in &tags {
            if t.name.trim().is_empty() || t.name.contains('/') {
                return Err(anyhow!(
                    "'{}' is not a valid tag name (no empty names or '/')",
                    t.name
                ));
            }
            if !seen.insert(t.name.to_ascii_lowercase()) {
                return Err(anyhow!("tag {} is defined twice", t.name));
            }
        }
        cfg.folders = vec![FolderConfig {
            name: folder.into(),
            tags: tags
                .iter()
                .map(|t| TagConfig {
                    name: t.name.clone(),
                    plc_type: t.plc_type,
                    initial: None,
                    writable: Some(t.writable),
                    description: (!t.description.is_empty()).then(|| t.description.clone()),
                    sim: None,
                })
                .collect(),
        }];
        let url = format!(
            "opc.tcp://{}:{}{}",
            crate::server::advertised_host(&cfg.host),
            cfg.port,
            cfg.endpoint_path
        );
        let plc = PlcServer::build(cfg)?;
        let ns = plc.ns;
        let handle = plc.handle.clone();
        let manager = plc.manager();
        let ids: Vec<NodeId> = tags
            .iter()
            .map(|t| tag_node_id(ns, folder, &t.name))
            .collect();
        let (tx, rx) = channel();
        let accepting = Arc::new(AtomicBool::new(true));
        let written = Arc::new(AtomicU32::new(0));
        for i in (0..tags.len()).filter(|i| tags[*i].writable) {
            let (tx, accepting, written) =
                (Mutex::new(tx.clone()), accepting.clone(), written.clone());
            manager
                .inner()
                .add_write_callback(ids[i].clone(), move |v: DataValue, range| {
                    if !range.is_none() {
                        return StatusCode::BadIndexRangeInvalid;
                    }
                    if !accepting.load(Ordering::Relaxed) {
                        return StatusCode::BadOutOfService;
                    }
                    let Some(v) = v.value else {
                        return StatusCode::BadNothingToDo;
                    };
                    match tx.lock().map(|tx| tx.send((i, v))) {
                        Ok(Ok(())) => {
                            written.fetch_add(1, Ordering::Relaxed);
                            StatusCode::Good
                        }
                        _ => StatusCode::BadServerHalted,
                    }
                });
        }
        let task = tokio::spawn(plc.run_provided());
        Ok(TagServer {
            handle,
            manager,
            ids,
            types: tags.iter().map(|t| t.plc_type).collect(),
            writes: Mutex::new(rx),
            accepting,
            written,
            task: Mutex::new(Some(task)),
            diag_cycles: tag_node_id(ns, DIAG_FOLDER, "CycleCount"),
            diag_uptime: tag_node_id(ns, DIAG_FOLDER, "Uptime_s"),
            updates: AtomicU32::new(0),
            started: Instant::now(),
            url,
        })
    }

    /// The endpoint URL, with the machine's name as host.
    pub fn endpoint_url(&self) -> &str {
        &self.url
    }

    /// The data type of each tag, by index.
    pub fn types(&self) -> &[PlcType] {
        &self.types
    }

    /// Publishes values by tag index. Values of another type are converted.
    pub fn set_values(&self, values: impl IntoIterator<Item = (usize, Variant)>) {
        let n = self.updates.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let mut out: Vec<(&NodeId, Option<&opcua::types::NumericRange>, DataValue)> = values
            .into_iter()
            .filter_map(|(i, v)| {
                let id = self.ids.get(i)?;
                let ty = self.types[i];
                let v = if PlcType::of_variant(&v) == Some(ty) {
                    v
                } else {
                    crate::plc_types::convert_variant(&v, ty)
                };
                Some((id, None, DataValue::new_now(v)))
            })
            .collect();
        out.push((
            &self.diag_cycles,
            None,
            DataValue::new_now(Variant::UInt32(n)),
        ));
        out.push((
            &self.diag_uptime,
            None,
            DataValue::new_now(Variant::Double(self.started.elapsed().as_secs_f64())),
        ));
        let _ = self
            .manager
            .set_values(self.handle.subscriptions(), out.into_iter());
    }

    /// The values clients wrote since the last call, oldest first.
    pub fn take_writes(&self) -> Vec<(usize, Variant)> {
        self.writes
            .lock()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default()
    }

    /// Whether writes are taken (FALSE: answered BadOutOfService).
    pub fn set_accepting(&self, on: bool) {
        self.accepting.store(on, Ordering::Relaxed);
    }

    /// Writes accepted since the start.
    pub fn writes_accepted(&self) -> u32 {
        self.written.load(Ordering::Relaxed)
    }

    /// Whether the server still runs; if it stopped, why.
    pub fn status(&self) -> Result<(), String> {
        let mut task = self.task.lock().map_err(|_| "poisoned".to_string())?;
        match task.as_ref() {
            Some(t) if t.is_finished() => {
                let t = task.take().unwrap();
                // Finished: polling it once gives the result without waiting.
                let r = futures_now(t);
                *task = None;
                Err(r)
            }
            Some(_) => Ok(()),
            None => Err("the server stopped".into()),
        }
    }

    /// Stops the server and waits for it to close its port.
    pub async fn stop(self) {
        self.handle.cancel();
        let task = self.task.lock().ok().and_then(|mut t| t.take());
        if let Some(t) = task {
            let _ = t.await;
        }
    }
}

impl Drop for TagServer {
    fn drop(&mut self) {
        self.handle.cancel();
    }
}

/// The error of a finished server task.
fn futures_now(t: JoinHandle<anyhow::Result<()>>) -> String {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let mut t = std::pin::pin!(t);
    match t.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(Ok(Ok(()))) => "the server stopped".into(),
        Poll::Ready(Ok(Err(e))) => format!("{e:#}"),
        Poll::Ready(Err(e)) => format!("the server task failed: {e}"),
        Poll::Pending => "the server stopped".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{ConnectOptions, Connection, SecurityMode};

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn values_and_writes() {
        let dir = std::env::temp_dir().join(format!("pi_opcua_provider_{}", std::process::id()));
        let mut cfg = ServerConfig {
            host: "127.0.0.1".into(),
            port: free_port(),
            ..Default::default()
        };
        cfg.security.pki_dir = dir.join("server").display().to_string();
        let tags = vec![
            ProviderTag::new("Motor", PlcType::Bool, true),
            ProviderTag::new("Data.Level", PlcType::Real, false),
            ProviderTag::new("Speed", PlcType::Int, true),
        ];
        let server = TagServer::start(cfg.clone(), "Tags", tags).unwrap();
        server.set_values([
            (0, Variant::Boolean(false)),
            (1, Variant::Double(2.5)),
            (2, Variant::Int32(1200)),
        ]);

        let mut opts = ConnectOptions::new(format!("opc.tcp://127.0.0.1:{}/", cfg.port));
        opts.mode = SecurityMode::None;
        opts.pki_dir = dir.join("client");
        let conn = Connection::connect(&opts).await.unwrap();
        let ns = conn
            .namespace_index(crate::DEFAULT_NAMESPACE_URI)
            .await
            .unwrap()
            .unwrap();
        let ids = [
            tag_node_id(ns, "Tags", "Motor"),
            tag_node_id(ns, "Tags", "Data.Level"),
            tag_node_id(ns, "Tags", "Speed"),
        ];
        let read = conn.read_values(&ids).await.unwrap();
        assert_eq!(read[1].value, Some(Variant::Float(2.5)));
        assert_eq!(read[2].value, Some(Variant::Int16(1200)));

        let st = conn
            .write_values(&[(ids[2].clone(), Variant::Int16(-7))])
            .await
            .unwrap();
        assert!(st[0].is_good(), "{st:?}");
        let st = conn
            .write_values(&[(ids[1].clone(), Variant::Float(1.0))])
            .await
            .unwrap();
        assert_eq!(st[0], StatusCode::BadNotWritable);
        let st = conn
            .write_values(&[(ids[0].clone(), Variant::Int16(1))])
            .await
            .unwrap();
        assert_eq!(st[0], StatusCode::BadTypeMismatch);
        assert_eq!(server.take_writes(), vec![(2, Variant::Int16(-7))]);
        assert!(server.take_writes().is_empty());
        assert_eq!(server.writes_accepted(), 1);

        server.set_accepting(false);
        let st = conn
            .write_values(&[(ids[0].clone(), Variant::Boolean(true))])
            .await
            .unwrap();
        assert_eq!(st[0], StatusCode::BadOutOfService);
        assert!(server.status().is_ok());

        conn.disconnect().await;
        server.stop().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
