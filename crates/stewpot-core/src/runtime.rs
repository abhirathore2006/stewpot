//! Engine internals: live sessions, client subscriptions, provider chains and the
//! on-disk session index.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use stewpot_protocol::{Notification, SessionId};
use tokio::task::JoinHandle;

use crate::engine::EngineConfig;
use crate::provider::RetryingProvider;
use crate::session::{lock, Session, SessionMeta};

/// A client's subscriptions: (subscription id, forwarding task).
type ClientSubs = Vec<(String, JoinHandle<()>)>;

/// Shared engine state.
pub struct Runtime {
    /// Configuration.
    pub cfg: EngineConfig,
    /// Live sessions.
    pub sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    /// Subscriptions per client: (subscription id, forwarding task).
    pub subs: Mutex<HashMap<String, ClientSubs>>,
    /// Serialises opening a session so two resumes cannot race (SID-4).
    pub open_lock: tokio::sync::Mutex<()>,
    /// Background tasks, timers, message budgets and the scheduler.
    pub longrun: crate::extras::LongRun,
}

impl Runtime {
    /// Start: create state directories with private permissions.
    pub fn start(mut cfg: EngineConfig) -> anyhow::Result<Arc<Self>> {
        // Canonical forms, so deny rules match normalised tool paths (e.g. /var vs /private/var on macOS).
        cfg.home = crate::paths::normalize(&cfg.home);
        for d in [&cfg.data_dir, &cfg.scratch_dir, &cfg.data_dir.join("sessions")] {
            std::fs::create_dir_all(d)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
            }
        }
        cfg.data_dir = crate::paths::normalize(&cfg.data_dir);
        cfg.scratch_dir = crate::paths::normalize(&cfg.scratch_dir);
        let rt = Arc::new(Runtime {
            cfg,
            sessions: Mutex::new(HashMap::new()),
            subs: Mutex::new(HashMap::new()),
            open_lock: tokio::sync::Mutex::new(()),
            longrun: Default::default(),
        });
        rt.cleanup_scratch();
        crate::schedule::start(&rt);
        Ok(rt)
    }

    /// Directory of a session.
    pub fn session_dir(&self, id: &SessionId) -> PathBuf {
        self.cfg.data_dir.join("sessions").join(&id.0)
    }

    /// The system config file, if any.
    pub fn system_config_path(&self) -> Option<PathBuf> {
        if cfg!(unix) {
            Some(PathBuf::from("/etc/stewpot/config.toml"))
        } else {
            std::env::var_os("PROGRAMDATA").map(|p| PathBuf::from(p).join("stewpot").join("config.toml"))
        }
    }

    /// A live session.
    pub fn live(&self, id: &SessionId) -> Option<Arc<Session>> {
        lock(&self.sessions).get(id).cloned()
    }

    /// Meta of any session on disk.
    pub fn meta(&self, id: &SessionId) -> Option<SessionMeta> {
        if !id.is_well_formed() {
            return None;
        }
        if let Some(s) = self.live(id) {
            return Some(lock(&s.meta).clone());
        }
        SessionMeta::load(&self.session_dir(id))
    }

    /// Every session's meta on disk.
    pub fn all_meta(&self) -> Vec<SessionMeta> {
        let Ok(rd) = std::fs::read_dir(self.cfg.data_dir.join("sessions")) else { return vec![] };
        let mut v: Vec<SessionMeta> = rd
            .flatten()
            .filter_map(|e| {
                let id = SessionId(e.file_name().to_string_lossy().into_owned());
                self.meta(&id)
            })
            .collect();
        v.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        v
    }

    /// The provider chain for a model and its fallbacks (MDL-3).
    pub fn chain_for(&self, model: &str, fallbacks: &[String]) -> Option<RetryingProvider> {
        let mut chain = vec![self.cfg.providers.resolve(model)?];
        for f in fallbacks {
            if let Some(p) = self.cfg.providers.resolve(f) {
                chain.push(p);
            }
        }
        Some(RetryingProvider::new(chain))
    }

    /// Register a subscription task for a client.
    pub fn add_sub(&self, client_id: &str, sub: String, task: JoinHandle<()>) {
        lock(&self.subs).entry(client_id.to_string()).or_default().push((sub, task));
    }

    /// Drop a client's subscriptions.
    pub fn drop_client(&self, client_id: &str) {
        if let Some(subs) = lock(&self.subs).remove(client_id) {
            for (_, t) in subs {
                t.abort();
            }
        }
    }

    /// Interrupt running turns and flush logs.
    pub async fn shutdown(&self) {
        let sessions: Vec<_> = lock(&self.sessions).values().cloned().collect();
        for s in sessions {
            if let Some(t) = lock(&s.turn).as_ref() {
                t.cancel.cancel();
            }
            let _ = s.log.sync();
            s.save_meta();
        }
        if let Some(mcp) = &self.cfg.mcp {
            let ids: Vec<SessionId> = lock(&self.sessions).keys().cloned().collect();
            for id in ids {
                mcp.detach(&id).await;
            }
        }
    }

    /// Remove scratchpads of sessions closed longer ago than the retention period (SCR-9, STB-11).
    fn cleanup_scratch(&self) {
        let retention = std::time::Duration::from_secs(14 * 24 * 3600);
        let Ok(rd) = std::fs::read_dir(&self.cfg.scratch_dir) else { return };
        for e in rd.flatten() {
            let id = SessionId(e.file_name().to_string_lossy().into_owned());
            if !id.is_well_formed() {
                continue;
            }
            let closed = SessionMeta::load(&self.session_dir(&id)).map(|m| m.closed).unwrap_or(false);
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > retention);
            if closed && old {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }

    /// Send a notification to a client, ignoring a closed channel.
    pub fn notify(tx: &tokio::sync::mpsc::UnboundedSender<Notification>, n: Notification) -> bool {
        tx.send(n).is_ok()
    }
}

