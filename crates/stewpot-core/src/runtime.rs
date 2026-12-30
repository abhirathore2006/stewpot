//! Engine internals: live sessions, client subscriptions, provider chains and the
//! on-disk session index.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use stewpot_protocol::{Event, Notification, SessionId, SessionState};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::engine::EngineConfig;
use crate::eventlog::{read_events, LogError};
use crate::provider::RetryingProvider;
use crate::session::{lock, Session, SessionMeta};
use crate::store::Store;

/// How long a cancelled turn gets to record its end at shutdown.
const CANCEL_WAIT: Duration = Duration::from_secs(5);

/// A client's subscriptions: (subscription id, forwarding task).
type ClientSubs = Vec<(String, JoinHandle<()>)>;

/// Shared engine state.
pub struct Runtime {
    /// Configuration.
    pub cfg: EngineConfig,
    /// Session logs, records and locks.
    pub store: Arc<dyn Store>,
    /// Cancelled when the engine starts to stop: no new turns, and running ones end at their
    /// next step boundary.
    pub stopping: CancellationToken,
    /// All sessions are done and the last telemetry is sent: the programs of plugins end.
    pub(crate) over: CancellationToken,
    /// Live sessions.
    pub sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    /// Subscriptions per client: (subscription id, forwarding task).
    pub subs: Mutex<HashMap<String, ClientSubs>>,
    /// Serialises opening a session so two resumes cannot race (SID-4).
    pub open_lock: tokio::sync::Mutex<()>,
    /// Background tasks, timers, message budgets and the scheduler.
    pub longrun: crate::extras::LongRun,
    /// What is known about each project folder.
    shared: Mutex<HashMap<PathBuf, Arc<crate::shared::Shared>>>,
    /// Where that is kept.
    snapshots: PathBuf,
    /// Own copies of projects that sessions work in.
    pub(crate) copies: crate::copies::Copies,
    /// Snapshots of whole projects.
    pub(crate) saved: crate::copies::saved::Snapshots,
    /// What scratchpads hold, and their limits.
    pub scratch: Arc<crate::scratch::Quota>,
    /// Calls with an idempotency key.
    pub(crate) calls: crate::repeat::Calls,
    /// This computer's key for stand-ins (MSK-4).
    pub(crate) mask_key: [u8; 32],
    /// Places for recordings that are being turned into text.
    pub(crate) dictations: tokio::sync::Semaphore,
    /// The models of the providers, as they listed them last.
    pub(crate) models: crate::models::Listed,
    /// Programs of plugins (PLG-15).
    pub(crate) programs: crate::programs::Programs,
    /// What connected programs serve (SDK-8).
    pub(crate) clients: crate::client_parts::ClientParts,
    /// Pull requests and their checks, as they were seen last.
    pub(crate) pulls: crate::review::Pulls,
    /// Measurements that clients began (CLD-56).
    pub(crate) evaluations: crate::evaluation::service::Running,
}

/// Where the folders of `private_folder` are, in the data folder.
const WORKING: &str = "working";

impl Runtime {
    /// Start: create state directories with private permissions.
    pub fn start(mut cfg: EngineConfig) -> anyhow::Result<Arc<Self>> {
        // Canonical forms, so deny rules match normalised tool paths (e.g. /var vs /private/var on macOS).
        cfg.home = crate::paths::normalize(&cfg.home);
        for d in [&cfg.data_dir, &cfg.scratch_dir] {
            std::fs::create_dir_all(d)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                // Someone else may have made the folder first, for example in a shared /tmp.
                // SAFETY: geteuid has no preconditions and cannot fail.
                if std::fs::metadata(d)?.uid() != unsafe { libc::geteuid() } {
                    anyhow::bail!("{} belongs to another user", d.display());
                }
                let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
            }
        }
        cfg.data_dir = crate::paths::normalize(&cfg.data_dir);
        cfg.scratch_dir = crate::paths::normalize(&cfg.scratch_dir);
        if let Some(d) = &cfg.memory_dir {
            std::fs::create_dir_all(d)?;
            cfg.memory_dir = Some(crate::paths::normalize(d));
        }
        let store = cfg.open_store();
        cfg.secrets = Arc::new(crate::secrets::Known { broker: cfg.secrets, providers: cfg.providers.clone(), store: store.clone(), more: Default::default() });
        crate::store::moving::usable(&*store)?;
        // Tools may write to scratchpads but never touch Stewpot's own state, so neither can
        // contain the other.
        let state = [vec![cfg.data_dir.clone()], store.local_paths(), cfg.memory_dir.iter().cloned().collect()].concat();
        for d in state.iter().map(|d| crate::paths::normalize(d)) {
            if d.starts_with(&cfg.scratch_dir) || cfg.scratch_dir.starts_with(&d) {
                anyhow::bail!("the scratch folder {} and the state folder {} must not be inside one another", cfg.scratch_dir.display(), d.display());
            }
        }
        let mut snapshots = cfg.data_dir.join("snapshots");
        let all = snapshots.clone();
        if store.name() == "memory" {
            // Nothing is to stay behind.
            snapshots.push(format!("temporary-{}", uuid::Uuid::now_v7().simple()));
        }
        let mask_key = crate::masking::key(&cfg.data_dir).map_err(|e| anyhow::anyhow!("the key for stand-ins cannot be used: {e}"))?;
        let rt = Arc::new(Runtime {
            shared: Default::default(),
            snapshots,
            copies: crate::copies::Copies::new(&cfg),
            saved: crate::copies::saved::Snapshots::new(&cfg),
            scratch: Arc::new(crate::scratch::Quota::new(&cfg.scratch_dir, cfg.scratch_limits)),
            cfg,
            store,
            stopping: CancellationToken::new(),
            over: CancellationToken::new(),
            sessions: Mutex::new(HashMap::new()),
            subs: Mutex::new(HashMap::new()),
            open_lock: tokio::sync::Mutex::new(()),
            longrun: Default::default(),
            calls: Default::default(),
            mask_key,
            dictations: tokio::sync::Semaphore::new(crate::dictation::AT_ONCE),
            models: Default::default(),
            programs: Default::default(),
            clients: Default::default(),
            pulls: Default::default(),
            evaluations: Default::default(),
        });
        for t in &rt.cfg.telemetry {
            t.started(crate::programs::Asker::new(&rt));
        }
        // Before anything connects. If it cannot be used, nothing does, and a session says why.
        if let Err(e) = rt.admin() {
            tracing::error!("nothing outside this computer can be reached, and no session starts: {e}");
        }
        crate::notifications::take_over(&rt.cfg.data_dir);
        crate::left_over::start(&rt.cfg.data_dir);
        rt.cleanup_scratch();
        rt.cleanup_private();
        // It can be a lot, and nobody has to wait for it.
        let (servers, keep) = (crate::paths::normalize(&rt.cfg.data_dir).join("servers"), rt.cfg.scratch_retention);
        std::thread::spawn(move || {
            crate::dictation::sweep(&servers);
            crate::lsp::folders::sweep(&servers, keep);
        });
        std::thread::spawn(move || crate::shared::clean(&all));
        crate::external_agents::sweep(&rt);
        let weak = Arc::downgrade(&rt);
        std::thread::spawn(move || crate::copies::clean(&weak));
        crate::repeat::clean(&rt);
        crate::retention::start(&rt);
        crate::schedule::start(&rt);
        crate::servers::watch(&rt);
        crate::messaging::watch(&rt);
        Ok(rt)
    }

    /// What is known about a project folder.
    pub(crate) fn shared(&self, workspace: &std::path::Path) -> std::io::Result<Arc<crate::shared::Shared>> {
        let mut all = lock(&self.shared);
        if let Some(s) = all.get(workspace) {
            return Ok(s.clone());
        }
        let s = Arc::new(crate::shared::Shared::open(&self.snapshots, workspace)?);
        all.insert(workspace.into(), s.clone());
        Ok(s)
    }

    /// Every durable event of a session, open here or not.
    pub fn events(&self, id: &SessionId) -> Result<Vec<Event>, LogError> {
        match self.live(id) {
            Some(s) => s.log.read_from(1),
            None => read_events(&*self.store, id),
        }
    }

    /// What the administrator decided, as the file is now. An error means that no session may start.
    /// What may be reached follows it from here on, in the whole program.
    pub fn admin(&self) -> Result<crate::admin::Admin, String> {
        crate::reach::follow(&self.cfg.data_dir, &self.cfg.admin)
    }

    /// A live session.
    pub fn live(&self, id: &SessionId) -> Option<Arc<Session>> {
        lock(&self.sessions).get(id).cloned()
    }

    /// Meta of any session.
    pub fn meta(&self, id: &SessionId) -> Option<SessionMeta> {
        if !id.is_well_formed() {
            return None;
        }
        if let Some(s) = self.live(id) {
            return Some(lock(&s.meta).clone());
        }
        SessionMeta::load(&*self.store, id)
    }

    /// Every session's meta, newest first.
    pub fn all_meta(&self) -> Vec<SessionMeta> {
        let saved = self.store.get_below("sessions", "meta.json").unwrap_or_else(|e| {
            tracing::error!("could not list sessions: {e}");
            vec![]
        });
        let read = |id: &str, b: &[u8]| {
            serde_json::from_slice(b).map_err(|e| tracing::error!("could not read the description of session {id}: {e}")).ok()
        };
        let mut v: Vec<SessionMeta> = saved
            .into_iter()
            .filter(|(id, _)| SessionId(id.clone()).is_well_formed())
            .filter_map(|(id, b)| self.live(&SessionId(id.clone())).map(|s| lock(&s.meta).clone()).or_else(|| read(&id, &b)))
            .collect();
        v.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        v
    }

    /// The configuration of the administrator and the user, and that of a project.
    pub(crate) fn config_for(&self, workspace: Option<&str>) -> crate::config::LoadedConfig {
        use stewpot_protocol::ConfigSource;
        let at = workspace.map_or_else(|| self.cfg.data_dir.clone(), |w| crate::paths::normalize(std::path::Path::new(w)));
        let env = crate::tool::PlanEnv { workspace: at, scratch: self.cfg.scratch_dir.clone(), shared: Default::default(), home: self.cfg.home.clone(), project: None };
        let sources = [vec![ConfigSource::User], workspace.map(|_| ConfigSource::Project).into_iter().collect()].concat();
        let (admin, broken) = self.admin().map_or_else(|why| (Default::default(), Some(why)), |a| (a, None));
        let mut cfg = crate::config::Loader { data_dir: &self.cfg.data_dir, admin: &admin, env: &env }.load(&sources);
        cfg.broken = broken.or(cfg.broken);
        cfg.settle_flags(&cfg.flags.clone());
        cfg
    }

    /// Masking for what is shown outside a session.
    pub(crate) fn mask(&self) -> crate::masking::Masker {
        self.mask_in(None)
    }

    /// The same, with what the project says too.
    pub(crate) fn mask_in(&self, workspace: Option<&str>) -> crate::masking::Masker {
        let mut cfg = self.config_for(workspace);
        if cfg.broken.is_some() || cfg.unsafe_config.is_some() {
            // What it should be is not known, so it is no less than without any file.
            cfg.masking.join(&Default::default());
        }
        crate::masking::Masker::new(self.cfg.secrets.clone(), cfg.masking, self.mask_key)
    }

    /// The provider chain for a model and its fallbacks (MDL-3).
    pub fn chain_for(&self, model: &str, fallbacks: &[String]) -> Option<RetryingProvider> {
        let first = self.cfg.providers.resolve(model).or_else(|| {
            // A fallback that the user named may still take over, and otherwise this is what the turn ends with.
            let (id, m) = model.split_once('/').filter(|(id, _)| id.starts_with(crate::provider::PLUGIN_PREFIX))?;
            let gone = crate::plugin_models::Gone { id: id.into(), why: self.cfg.providers.missing(model) };
            Some((Arc::new(gone), m.to_string()))
        });
        let mut chain = vec![first?];
        for f in fallbacks {
            if let Some(p) = self.cfg.providers.resolve(f) {
                chain.push(p);
            }
        }
        Some(RetryingProvider::new(chain))
    }

    /// Register a subscription task for a client.
    pub fn add_sub(&self, client_id: &str, sub: String, task: JoinHandle<()>) {
        let mut subs = lock(&self.subs);
        let mine = subs.entry(client_id.to_string()).or_default();
        // Those that ended by themselves.
        mine.retain(|(_, t)| !t.is_finished());
        mine.push((sub, task));
    }

    /// How many subscriptions a client has.
    pub(crate) fn subs_of(&self, client_id: &str) -> usize {
        lock(&self.subs).get(client_id).map_or(0, Vec::len)
    }

    /// End one subscription of a client.
    pub(crate) fn drop_sub(&self, client_id: &str, sub: &str) {
        if let Some(subs) = lock(&self.subs).get_mut(client_id) {
            subs.extract_if(.., |(s, _)| s == sub).for_each(|(_, t)| t.abort());
        }
    }

    /// Drop a client's subscriptions.
    pub fn drop_client(&self, client_id: &str) {
        crate::notifications::watching(self, client_id, None);
        self.clients.gone(client_id);
        if let Some(subs) = lock(&self.subs).remove(client_id) {
            for (_, t) in subs {
                t.abort();
            }
        }
    }

    /// Stop running turns, giving their current step time to finish, and flush logs.
    pub async fn shutdown(&self) {
        self.stopping.cancel();
        let sessions: Vec<_> = lock(&self.sessions).values().cloned().collect();
        let deadline = Instant::now() + self.cfg.shutdown_grace;
        // A turn waiting for a person will not finish by itself, so it is not waited for.
        let working = |s: &Arc<Session>| lock(&s.turn).is_some() && lock(&s.live).state != SessionState::Waiting;
        while Instant::now() < deadline && sessions.iter().any(working) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for s in &sessions {
            if let Some(t) = lock(&s.turn).as_ref() {
                t.cancel.cancel();
            }
        }
        // Cancelled turns still have to record how they ended.
        let deadline = Instant::now() + CANCEL_WAIT;
        while Instant::now() < deadline && sessions.iter().any(|s| lock(&s.turn).is_some()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for s in &sessions {
            let _ = s.log.sync();
            s.save_meta();
        }
        crate::evaluation::service::close(self).await;
        futures::future::join_all(sessions.iter().map(|s| async move { tokio::join!(crate::external_agents::close(s), crate::lsp::close(s)) })).await;
        sessions.iter().for_each(|s| crate::external_agents::shut(self, s));
        if let Some(mcp) = &self.cfg.mcp {
            let ids: Vec<SessionId> = lock(&self.sessions).keys().cloned().collect();
            for id in ids {
                mcp.detach(&id).await;
            }
            mcp.shutdown().await;
        }
        for t in &self.cfg.telemetry {
            t.flush().await;
        }
        crate::programs::close(self).await;
        if self.store.name() == "memory" {
            let _ = std::fs::remove_dir_all(&self.snapshots);
        }
    }

    /// Folders holding Stewpot's own state besides `data_dir`.
    pub fn state_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = [self.store.local_paths(), self.store.private_files()].concat();
        dirs.extend(self.cfg.memory_dir.clone());
        // The key of the administrator's collector.
        dirs.extend(self.cfg.admin.read().ok().and_then(|a| a.cfg.telemetry.headers_file));
        dirs.iter().map(|d| crate::paths::normalize(d)).filter(|d| !d.starts_with(&self.cfg.data_dir)).collect()
    }

    /// The scratchpad of a session: the folder it was given when it started. Sessions from
    /// before that was recorded are looked for where scratchpads used to go.
    pub fn scratch_of(&self, m: &SessionMeta) -> PathBuf {
        if let Some(d) = &m.scratch {
            return PathBuf::from(d);
        }
        let here = self.cfg.scratch_dir.join(&m.session_id.0);
        let old = crate::engine::old_scratch_dir(&self.cfg.home).join(&m.session_id.0);
        if !here.exists() && old.exists() { old } else { here }
    }

    /// The names and folders of the scratchpads that a session shares.
    pub(crate) fn shared_of(&self, m: &SessionMeta) -> Vec<(String, PathBuf)> {
        // Others go on using them, so a replay has some of its own instead.
        let end = if m.replay.is_some() { m.session_id.0.clone() } else { self.end_of_shared(&m.owner) };
        m.params.shared_scratch.iter().map(|n| (n.clone(), crate::scratch::shared(&self.cfg.scratch_dir, n, &end))).collect()
    }

    /// How the folders of shared scratchpads end: not the same for two owners, or for two data folders that know nothing
    /// of each other's sessions.
    fn end_of_shared(&self, owner: &str) -> String {
        crate::ids::sha256_hex(format!("{owner}\0{}", self.cfg.data_dir.display()).as_bytes())[..12].into()
    }

    /// What a session of this owner has to know of them.
    pub(crate) fn shared_pads(&self, owner: &str, joined: Vec<(String, PathBuf)>) -> crate::scratch::SharedPads {
        crate::scratch::SharedPads { joined, all: Some((self.cfg.scratch_dir.clone(), self.end_of_shared(owner))) }
    }

    /// A new folder for work outside the sandbox. Not where scratchpads are, as some agents can write to all of those.
    pub fn private_folder(&self, what: &str) -> std::io::Result<PathBuf> {
        let at = self.cfg.data_dir.join(WORKING).join(crate::ids::new_id(what));
        crate::confine::make_private(&at)?;
        Ok(at)
    }

    /// Remove what was left there by work that was cut short. None takes an hour.
    fn cleanup_private(&self) {
        let Ok(rd) = std::fs::read_dir(self.cfg.data_dir.join(WORKING)) else { return };
        for e in rd.flatten().filter(|e| e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > 3600)) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }

    /// Remove scratchpads of sessions closed longer ago than the retention period (SCR-9, STB-11).
    fn cleanup_scratch(&self) {
        let retention = self.cfg.scratch_retention;
        let Ok(rd) = std::fs::read_dir(&self.cfg.scratch_dir) else { return };
        let old = |t: Option<std::time::SystemTime>| t.and_then(|t| t.elapsed().ok()).is_some_and(|age| age > retention);
        for e in rd.flatten() {
            let id = SessionId(e.file_name().to_string_lossy().into_owned());
            if crate::scratch::is_shared(&id.0) {
                if old(crate::scratch::changed(&e.path())) && self.shared_by_open(&e.path()) == Some(false) {
                    let _ = std::fs::remove_dir_all(e.path());
                }
                continue;
            }
            if !id.is_well_formed() {
                continue;
            }
            let closed = SessionMeta::load(&*self.store, &id).map(|m| m.closed).unwrap_or(false);
            if closed && old(e.metadata().and_then(|m| m.modified()).ok()) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }

    /// For each session that has this shared scratchpad, whether it is open. `None` when that cannot be known.
    fn sharers(&self, folder: &Path) -> Option<Vec<bool>> {
        let all = self.store.get_below("sessions", "meta.json").ok()?;
        let all = all.iter().map(|(_, bytes)| serde_json::from_slice(bytes).ok()).collect::<Option<Vec<SessionMeta>>>()?;
        Some(all.iter().filter(|m| self.shared_of(m).iter().any(|(_, at)| at == folder)).map(|m| !m.closed).collect())
    }

    /// Whether a session that is not closed uses this shared scratchpad. `None` when that cannot be known, also because
    /// no session here ever had it.
    pub(crate) fn shared_by_open(&self, folder: &Path) -> Option<bool> {
        self.sharers(folder).filter(|s| !s.is_empty()).map(|s| s.contains(&true))
    }

    /// Whether it is certain that no session has it any more.
    pub(crate) fn shared_by_none(&self, folder: &Path) -> bool {
        self.sharers(folder).is_some_and(|s| s.is_empty())
    }

    /// Send a notification to a client, ignoring a closed channel.
    pub fn notify(tx: &tokio::sync::mpsc::UnboundedSender<Notification>, n: Notification) -> bool {
        tx.send(n).is_ok()
    }
}

