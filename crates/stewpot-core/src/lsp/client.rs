//! One running language server: starting it, talking to it, and ending it.
//!
//! The server runs code of the project, so nothing it says is believed further than it has to be. A
//! message has a largest size, messages have a largest number for a time, what is kept of them has a
//! limit, and a server that goes over one is ended. What it wants to have done, such as an edit, is
//! refused.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::folders::InUse;
use super::text::{self, Encoding};
use crate::confine::{Confined, ServerRun};
use crate::limits::{kill_group, on_lasting_thread, Over};
use crate::sandbox::CommandSpec;
use crate::session::lock;

/// Largest message, which takes several times as much memory while it is read.
const MAX_MESSAGE: usize = 4 << 20;
/// Longest head of a message.
const MAX_HEAD: usize = 8 << 10;
/// What a server may say in a stretch of [`STRETCH`].
const MAX_MESSAGES: u32 = 50_000;
const MAX_BYTES: usize = 256 << 20;
const STRETCH: Duration = Duration::from_secs(10);
/// Messages in a row that make no sense.
const MAX_NONSENSE: u32 = 20;
/// Files whose findings are kept, findings of one file, and characters of one.
const MAX_FILES: usize = 2000;
const MAX_FINDINGS: usize = 200;
const MAX_WORDS: usize = 4000;
/// Things a server says it is busy with.
const MAX_BUSY: usize = 64;
/// Messages that wait for a server to read them. One of them can be a whole file.
const MAX_WAITING: usize = 32;
/// Answers to it that wait. They do not wait behind files, as it can need one to go on.
const MAX_ANSWERS: usize = 32;
/// Parts of the settings that a server can ask for at once.
const MAX_ASKED: usize = 16;
/// How long a server may take to start, and to read what it is sent.
const START: Duration = Duration::from_secs(60);
const READS: Duration = Duration::from_secs(5);
/// Questions in a row without an answer.
const MAX_SILENT: u32 = 3;
/// What is kept of its error output.
const TAIL: usize = 4 << 10;
/// Without news for this long, it is not about to say that it is busy.
const CALM: Duration = Duration::from_millis(300);
/// The same while it reads the project, once it said that it is busy: between two things it is so for a while.
const GAP: Duration = Duration::from_secs(1);
/// Says when it is ready, so nothing else counts, unless it says nothing at all for long.
const TELLS: &str = "rust-analyzer";
const UNTOLD: Duration = Duration::from_secs(30);

/// Something a server found in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Finding {
    /// Line and column from 0, in what the server counts.
    pub line: u32,
    pub column: u32,
    /// 1 is an error, 4 a hint.
    pub severity: u8,
    pub code: Option<String>,
    pub message: String,
    /// It sent that by itself, and did not answer with it.
    pub pushed: bool,
}

fn short(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

impl Finding {
    fn read(v: &Value) -> Option<Finding> {
        let at = &v["range"]["start"];
        let number = |v: &Value| v.as_u64().map(|n| n.min(u32::MAX.into()) as u32);
        let code = match &v["code"] {
            // Not a part of it: half a password is not found by who hides them.
            Value::String(s) => Some(s.clone()).filter(|s| s.len() <= 100),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        // Without a word on it, it is for the client to say what it is.
        let severity = v["severity"].as_u64().filter(|s| (1..=4).contains(s)).unwrap_or(1) as u8;
        Some(Finding { line: number(&at["line"])?, column: number(&at["character"])?, severity, code, message: short(v["message"].as_str()?, MAX_WORDS), pushed: false })
    }

    /// The worst ones of a list.
    fn list(v: &Value) -> Vec<Finding> {
        let mut all: Vec<Finding> = v.as_array().into_iter().flatten().filter_map(Finding::read).collect();
        all.sort_by_key(|f| (f.severity, f.line, f.column));
        all.truncate(MAX_FINDINGS);
        all
    }
}

/// What a server can do, by its own word.
#[derive(Clone, Debug)]
pub(crate) struct Can {
    pub encoding: Encoding,
    /// It answers when asked for the findings of a file. Others send them by themselves.
    pub pull: bool,
    pull_id: Option<String>,
    /// It takes changes of an open file.
    change: bool,
    /// It wants to know when a file was written, and with its text.
    save: Option<bool>,
    pub definition: bool,
    pub references: bool,
    pub hover: bool,
    pub symbols: bool,
    pub search: bool,
    /// Its name and version, for people.
    pub name: String,
}

impl Can {
    fn read(v: &Value) -> Result<Can, String> {
        let c = &v["capabilities"];
        let on = |k: &str| !matches!(c[k], Value::Null | Value::Bool(false));
        let encoding = Encoding::named(c["positionEncoding"].as_str()).ok_or("it counts columns in a way that it was not offered")?;
        let sync = &c["textDocumentSync"];
        let save = match &sync["save"] {
            // One that says no more than a number wants to know, as ever.
            Value::Null if sync.is_number() => Some(false),
            Value::Bool(true) => Some(false),
            s @ Value::Object(_) => Some(s["includeText"] == true),
            _ => None,
        };
        let info = &v["serverInfo"];
        let name = [&info["name"], &info["version"]].iter().filter_map(|x| x.as_str()).filter(|x| x.len() <= 100).collect::<Vec<_>>().join(" ");
        Ok(Can {
            encoding,
            pull: on("diagnosticProvider"),
            pull_id: c["diagnosticProvider"]["identifier"].as_str().filter(|i| i.len() < 200).map(String::from),
            change: sync.as_u64().or(sync["change"].as_u64()).unwrap_or(0) > 0,
            save,
            definition: on("definitionProvider"),
            references: on("referencesProvider"),
            hover: on("hoverProvider"),
            symbols: on("documentSymbolProvider"),
            search: on("workspaceSymbolProvider"),
            name,
        })
    }
}

/// An open file.
struct Doc {
    text: Arc<str>,
    version: i64,
    /// What it answered about a version.
    pulled: Option<(i64, Vec<Finding>)>,
    used: Instant,
}

/// What a server sent by itself about a file.
struct Pushed {
    /// The version that was open then, or the one that it named.
    at: i64,
    findings: Vec<Finding>,
    /// It is known to be about that version: it named it, or there was no text before.
    sure: bool,
}

enum Phase {
    Starting,
    Up(Arc<Can>),
    /// It is gone, and why.
    Over(Ending),
}

/// How a server ended.
#[derive(Clone, Debug)]
pub(crate) struct Ending {
    pub why: String,
    /// It did that by itself, or had to be ended for what it did.
    pub fault: bool,
}

type Answer = Result<Value, (i64, String)>;

struct State {
    phase: Phase,
    ending: Option<Ending>,
    waiting: HashMap<u64, oneshot::Sender<Answer>>,
    docs: BTreeMap<PathBuf, Doc>,
    /// Files whose text was not the first one that it was told.
    again: BTreeSet<PathBuf>,
    pushed: BTreeMap<PathBuf, Pushed>,
    busy: BTreeSet<String>,
    /// It was busy at some time.
    worked: bool,
    /// Some say when they have read the project.
    quiescent: Option<bool>,
    /// What it says that does not work, such as the compiler that it runs.
    unwell: Option<String>,
    /// Questions for the findings of a file that have no answer yet, and whether to ask again then.
    pulling: usize,
    stale: bool,
    /// It was seen to have nothing to do since it started. What it said before is not worth much.
    loaded: bool,
    /// The last news.
    news: Instant,
    used: Instant,
    silent: u32,
}

/// Where things are.
pub(crate) struct Around {
    pub name: String,
    /// The session's folder.
    pub root: PathBuf,
    /// What it is told when it starts, and what it can ask for.
    pub options: Value,
    pub settings: Value,
    /// Its own folder, when that goes with it.
    pub temporary: bool,
    /// It ends when nobody needed it for this long.
    pub idle: Duration,
    /// The sandbox it is in.
    pub sandbox: Option<Confined>,
    /// It can reach other computers, as far as anybody knows.
    pub open: bool,
}

pub(crate) struct Client {
    pub around: Around,
    to: mpsc::Sender<Vec<u8>>,
    state: Mutex<State>,
    /// Counts what happens.
    news: watch::Sender<u64>,
    stop: CancellationToken,
    next: AtomicU64,
    /// The process, until it is waited for.
    pid: Mutex<Option<u32>>,
    over: OnceLock<Over>,
    tail: Mutex<Vec<u8>>,
    /// One at a time tells it about files, so that versions come in order.
    pub(super) order: tokio::sync::Mutex<()>,
}

/// Why a question has no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum No {
    /// The server says so, with a code.
    Said(i64, String),
    /// It took too long.
    Late,
    /// It is gone.
    Over(String),
}

impl std::fmt::Display for No {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            No::Said(_, why) => write!(f, "it says: {why}"),
            No::Late => write!(f, "it did not answer in time"),
            No::Over(why) => write!(f, "{why}"),
        }
    }
}

/// Codes for "ask again": the files changed, or the question was dropped.
const AGAIN: [i64; 3] = [-32801, -32802, -32800];

impl Client {
    /// Start `command` as `run` says. It is there at once, and [`up`](Self::up) says when it can be used.
    pub fn start(around: Around, mut command: CommandSpec, own_env: &BTreeMap<String, String>, run: ServerRun, held: Option<InUse>) -> Result<Arc<Client>, String> {
        let program = command.program.clone();
        if let Some(sandbox) = run.sandbox.clone() {
            let own = own_env.clone();
            command = on_lasting_thread(move || sandbox.wrap(command, &own))?.map_err(|e| e.to_string())?;
        }
        let mut cmd = Command::new(&command.program);
        cmd.args(&command.args).env_clear().envs(&command.env).current_dir(&command.cwd);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(unix)]
        crate::sandbox::own_session(cmd.as_std_mut());
        let mut child = on_lasting_thread(move || cmd.spawn())?.map_err(|e| format!("{program} cannot be started: {e}"))?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else { return Err("it has no input or output".into()) };
        let (to, rx) = mpsc::channel(MAX_WAITING);
        let (answers, first) = mpsc::channel(MAX_ANSWERS);
        let now = Instant::now();
        let c = Arc::new(Client {
            around,
            to,
            state: Mutex::new(State {
                phase: Phase::Starting,
                ending: None,
                waiting: HashMap::new(),
                docs: BTreeMap::new(),
                again: BTreeSet::new(),
                pushed: BTreeMap::new(),
                busy: BTreeSet::new(),
                worked: false,
                quiescent: None,
                unwell: None,
                pulling: 0,
                stale: false,
                loaded: false,
                news: now,
                used: now,
                silent: 0,
            }),
            news: watch::channel(0).0,
            stop: CancellationToken::new(),
            next: AtomicU64::new(1),
            pid: Mutex::new(child.id()),
            over: OnceLock::new(),
            tail: Default::default(),
            order: Default::default(),
        });
        tokio::spawn(write(stdin, first, rx, c.stop.clone()));
        let errors = tokio::spawn(c.clone().hear_errors(stderr));
        let read = tokio::spawn(c.clone().read(BufReader::new(stdout), answers));
        tokio::spawn(c.clone().keep(child, (read, errors), run, held));
        tokio::spawn(c.clone().greet());
        Ok(c)
    }

    fn told(&self) {
        self.news.send_modify(|n| *n += 1);
    }

    /// End it now. `fault`: for something it did. What it is told or asked afterwards goes nowhere.
    pub fn cut(&self, why: &str, fault: bool) {
        lock(&self.state).ending.get_or_insert(Ending { why: why.into(), fault });
        self.stop.cancel();
        // Not later: what comes next may be what it must not see.
        if let Some(pid) = *lock(&self.pid) {
            kill_group(pid);
        }
    }

    /// Ask it to end, and see to it.
    pub async fn close(&self, why: &str) {
        let up = matches!(lock(&self.state).phase, Phase::Up(_));
        lock(&self.state).ending.get_or_insert(Ending { why: why.into(), fault: false });
        if up {
            let polite = async {
                let _ = self.ask_for("shutdown", Value::Null, Duration::from_millis(500)).await;
                let _ = self.to.send(framed(&json!({"jsonrpc": "2.0", "method": "exit"}))).await;
                self.gone().await;
            };
            let _ = tokio::time::timeout(Duration::from_secs(1), polite).await;
        }
        self.stop.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.gone()).await;
    }

    /// Until nothing is left of it.
    pub async fn gone(&self) {
        let mut news = self.news.subscribe();
        while self.ended().is_none() {
            if news.changed().await.is_err() {
                return;
            }
        }
    }

    /// How it ended, if it has.
    pub fn ended(&self) -> Option<Ending> {
        match &lock(&self.state).phase {
            Phase::Over(e) => Some(e.clone()),
            _ => None,
        }
    }

    /// Whether it still can be used. One that is about to end cannot.
    pub fn alive(&self) -> bool {
        !self.stop.is_cancelled() && lock(&self.state).ending.is_none()
    }

    /// Wait for `f`, until `until`.
    async fn wait<T>(&self, until: Instant, mut f: impl FnMut(&Client) -> Option<T>) -> Option<T> {
        let mut news = self.news.subscribe();
        loop {
            if let Some(x) = f(self) {
                return Some(x);
            }
            let left = until.checked_duration_since(Instant::now()).filter(|l| !l.is_zero())?;
            // Also without news, as calm is a matter of time.
            let _ = tokio::time::timeout(left.min(Duration::from_millis(50)), news.changed()).await;
        }
    }

    /// What it can do, once it has started.
    pub async fn up(&self, until: Instant) -> Result<Arc<Can>, No> {
        let up = |c: &Client| match &lock(&c.state).phase {
            Phase::Starting => None,
            Phase::Up(can) => Some(Ok(can.clone())),
            Phase::Over(e) => Some(Err(No::Over(e.why.clone()))),
        };
        self.wait(until, up).await.unwrap_or(Err(No::Late))
    }

    /// Whether it has read the project, as far as it says.
    fn is_ready(&self) -> bool {
        let mut s = lock(&self.state);
        let calm = match &s.phase {
            Phase::Up(can) if can.name.starts_with(TELLS) => UNTOLD,
            _ if s.worked => GAP,
            _ => CALM,
        };
        if !s.loaded && s.quiescent.is_none() && matches!(s.phase, Phase::Up(_)) && s.busy.is_empty() && s.news.elapsed() >= calm {
            s.loaded = true;
            // What it answered while it knew half of the project is of no use.
            s.docs.values_mut().for_each(|d| d.pulled = None);
        }
        s.loaded && s.quiescent != Some(false)
    }

    pub async fn ready(&self, until: Instant) -> bool {
        self.wait(until, |c| (c.is_ready() || c.ended().is_some()).then(|| c.ended().is_none())).await.unwrap_or(false)
    }

    /// Wait until it has said something about these files as they are, and has calmed down. False when
    /// it was not done in time.
    pub async fn settled(&self, files: &[PathBuf], until: Instant) -> bool {
        self.calm(files, until, CALM / 2).await
    }

    /// The same, with how long it has to be calm.
    pub async fn calm(&self, files: &[PathBuf], until: Instant, calm: Duration) -> bool {
        let done = |c: &Client| {
            if c.ended().is_some() {
                return Some(false);
            }
            let ready = c.is_ready() && files.iter().all(|f| c.answered(f));
            let s = lock(&c.state);
            (ready && s.busy.is_empty() && s.pulling == 0 && s.news.elapsed() >= calm).then_some(true)
        };
        self.wait(until, done).await.unwrap_or(false)
    }

    /// Whether it said something about a file as it is open now.
    pub fn answered(&self, p: &Path) -> bool {
        if !self.is_ready() {
            return false;
        }
        let s = lock(&self.state);
        let Phase::Up(can) = &s.phase else { return false };
        let Some(d) = s.docs.get(p) else { return false };
        match can.pull {
            true => d.pulled.as_ref().is_some_and(|(v, _)| *v == d.version),
            false => s.pushed.get(p).is_some_and(|x| x.at >= d.version),
        }
    }

    /// What it last said about a file, if it did, with the text that is open.
    pub fn findings(&self, p: &Path) -> Option<(Vec<Finding>, Arc<str>)> {
        if !self.is_ready() {
            return None;
        }
        let s = lock(&self.state);
        let d = s.docs.get(p)?;
        let pushed = s.pushed.get(p);
        if d.pulled.is_none() && pushed.is_none() {
            return None;
        }
        // One that answers can also send more by itself, such as what the compiler says. That is about
        // the text it was built from, and has other words for what is in the answer too.
        let mut all = d.pulled.as_ref().map(|x| x.1.clone()).unwrap_or_default();
        let mut once = all.clone();
        let pulls = matches!(&s.phase, Phase::Up(can) if can.pull);
        // What it sent before the file was opened is about the disk, which had the first text. It does not
        // say that again when nothing changed.
        for f in pushed.filter(|x| !pulls || x.at >= d.version || !s.again.contains(p)).map(|x| x.findings.as_slice()).unwrap_or_default() {
            let twin = |o: &Finding| (o.line, o.severity, &o.code) == (f.line, f.severity, &f.code) && (f.code.is_some() || o.message == f.message);
            match once.iter().position(twin) {
                Some(i) => _ = once.swap_remove(i),
                None => all.push(f.clone()),
            }
        }
        all.sort_by_key(|f| (f.severity, f.line, f.column));
        Some((all, d.text.clone()))
    }

    /// Only what it said about the text that is open, and not what a compiler said about the disk.
    pub fn about_text(&self, p: &Path) -> Option<Vec<Finding>> {
        let s = lock(&self.state);
        match &s.phase {
            Phase::Up(can) if can.pull => s.docs.get(p)?.pulled.as_ref().map(|x| x.1.clone()),
            _ => s.pushed.get(p).map(|x| x.findings.clone()),
        }
    }

    /// What it says that does not work. Then it can find less than there is.
    pub fn unwell(&self) -> Option<String> {
        lock(&self.state).unwell.clone()
    }

    /// What it counts columns in, once it is up.
    pub fn encoding(&self) -> Option<Encoding> {
        match &lock(&self.state).phase {
            Phase::Up(can) => Some(can.encoding),
            _ => None,
        }
    }

    /// The text that it has of a file.
    pub fn text(&self, p: &Path) -> Option<Arc<str>> {
        lock(&self.state).docs.get(p).map(|d| d.text.clone())
    }

    /// What it sent about an older text, when it is one that answers.
    pub fn outdated(&self, p: &Path) -> Vec<Finding> {
        let s = lock(&self.state);
        let (Phase::Up(can), Some(d), Some(x)) = (&s.phase, s.docs.get(p), s.pushed.get(p)) else { return vec![] };
        if can.pull && x.at < d.version && s.again.contains(p) { x.findings.clone() } else { vec![] }
    }

    /// Whether what it sent about a file is about the text that is open. Many servers do not say which
    /// text they mean, and what they find in the one before can come after a change.
    pub fn names_version(&self, p: &Path) -> bool {
        lock(&self.state).pushed.get(p).is_none_or(|x| x.sure || x.findings.is_empty())
    }

    pub fn is_open(&self, p: &Path) -> bool {
        lock(&self.state).docs.contains_key(p)
    }

    /// The files that are open, with their text.
    pub fn open(&self) -> Vec<(PathBuf, Arc<str>)> {
        lock(&self.state).docs.iter().map(|(p, d)| (p.clone(), d.text.clone())).collect()
    }

    /// Tell it what is in a file. Hold [`order`](Self::order) while doing that.
    pub async fn sync(&self, can: &Can, p: &Path, text: Arc<str>, language: &str, saved: bool) {
        let uri = text::uri(p);
        let (version, new, oldest) = {
            let mut s = lock(&self.state);
            s.used = Instant::now();
            match s.docs.get_mut(p) {
                Some(d) if d.text == text => {
                    d.used = Instant::now();
                    return;
                }
                Some(d) => {
                    (d.text, d.used) = (text.clone(), Instant::now());
                    d.version += 1;
                    let version = d.version;
                    s.again.insert(p.into());
                    (version, false, None)
                }
                None => {
                    let oldest = (s.docs.len() >= super::MAX_OPEN).then(|| s.docs.iter().min_by_key(|d| d.1.used).map(|d| d.0.clone())).flatten();
                    // Counted on, so that what comes late about an earlier time is not taken for this one.
                    let version = s.pushed.get(p).map_or(1, |x| x.at + 1);
                    s.docs.insert(p.into(), Doc { text: text.clone(), version, pulled: None, used: Instant::now() });
                    (version, true, oldest)
                }
            }
        };
        let mut told = Told(self, false);
        if let Some(o) = oldest {
            self.shut(&o).await;
        }
        let open = json!({"textDocument": {"uri": uri, "languageId": language, "version": version, "text": &*text}});
        match (new, can.change) {
            (true, _) => self.tell("textDocument/didOpen", open).await,
            (_, true) => self.tell("textDocument/didChange", json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": [{"text": &*text}]})).await,
            (_, false) => {
                self.tell("textDocument/didClose", json!({"textDocument": {"uri": uri}})).await;
                self.tell("textDocument/didOpen", open).await;
            }
        }
        if let Some(with_text) = can.save.filter(|_| saved) {
            let mut m = json!({"textDocument": {"uri": uri}});
            if with_text {
                m["text"] = json!(&*text);
            }
            self.tell("textDocument/didSave", m).await;
        }
        told.1 = true;
    }

    /// A file is not needed any more, or not there.
    pub async fn shut(&self, p: &Path) {
        let was = {
            let mut s = lock(&self.state);
            s.pushed.remove(p);
            s.again.insert(p.into());
            s.docs.remove(p).is_some()
        };
        if was {
            self.tell("textDocument/didClose", json!({"textDocument": {"uri": text::uri(p)}})).await;
        }
    }

    /// Files changed on the disk. The numbers are those of the protocol: 1 made, 2 changed, 3 removed.
    pub async fn on_disk(&self, files: &[(PathBuf, u8)]) {
        let all: Vec<Value> = files.iter().map(|(p, how)| json!({"uri": text::uri(p), "type": how})).collect();
        self.tell("workspace/didChangeWatchedFiles", json!({"changes": all})).await;
    }

    /// Ask what it finds in a file. The answer is there when it comes, also if nobody waits any more.
    pub fn pull(self: &Arc<Self>, can: &Can, p: &Path) {
        let version = {
            let mut s = lock(&self.state);
            let Some(version) = s.docs.get(p).map(|d| d.version) else { return };
            s.pulling += 1;
            version
        };
        let (c, p) = (self.clone(), p.to_path_buf());
        let mut ask = json!({"textDocument": {"uri": text::uri(&p)}});
        if let Some(id) = &can.pull_id {
            ask["identifier"] = json!(id);
        }
        tokio::spawn(async move {
            let _one = Pulling(c.clone());
            let Ok(v) = c.ask("textDocument/diagnostic", ask, START).await else { return };
            // `unchanged` cannot be: it was not told of an earlier answer.
            if v["kind"] != "full" {
                return;
            }
            let found = Finding::list(&v["items"]);
            {
                let mut s = lock(&c.state);
                if let Some(d) = s.docs.get_mut(&p).filter(|d| d.version == version) {
                    d.pulled = Some((version, found));
                }
                s.news = Instant::now();
            }
            c.told();
        });
    }

    /// Its answers may be others now, so ask for those that it gave. Until then they count as they are.
    fn pull_again(self: &Arc<Self>) {
        let (can, files) = {
            let mut s = lock(&self.state);
            let Phase::Up(can) = &s.phase else { return };
            let can = can.clone();
            if !can.pull || !s.loaded || s.quiescent == Some(false) {
                return;
            }
            s.stale = s.pulling > 0;
            s.news = Instant::now();
            (can, if s.stale { vec![] } else { s.docs.keys().cloned().collect::<Vec<_>>() })
        };
        files.iter().for_each(|p| self.pull(&can, p));
    }

    async fn tell(&self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params})).await;
    }

    async fn send(&self, m: Value) {
        if self.stop.is_cancelled() {
            return;
        }
        if let Err(mpsc::error::SendTimeoutError::Timeout(_)) = self.to.send_timeout(framed(&m), READS).await {
            self.cut("it does not read what it is sent", true);
        }
    }

    /// Ask it something, again while it says that it was disturbed.
    pub async fn ask(&self, method: &str, params: Value, limit: Duration) -> Result<Value, No> {
        let until = Instant::now() + limit;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.ask_for(method, params.clone(), left).await {
                Err(No::Said(code, _)) if AGAIN.contains(&code) && left > Duration::from_millis(400) => tokio::time::sleep(Duration::from_millis(200)).await,
                r => return r,
            }
        }
    }

    async fn ask_for(&self, method: &str, params: Value, limit: Duration) -> Result<Value, No> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut s = lock(&self.state);
            if let Phase::Over(e) = &s.phase {
                return Err(No::Over(e.why.clone()));
            }
            s.used = Instant::now();
            s.waiting.insert(id, tx);
        }
        let _gone = Forget(self, id);
        let mut m = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if m["params"].is_null() {
            m.as_object_mut().map(|m| m.remove("params"));
        }
        let answer = async {
            self.send(m).await;
            rx.await
        };
        match tokio::time::timeout(limit, answer).await {
            Ok(Ok(r)) => r.map_err(|(code, why)| No::Said(code, why)),
            Ok(Err(_)) => Err(No::Over(self.ended().map_or("it has ended".into(), |e| e.why))),
            Err(_) => {
                let silent = {
                    let mut s = lock(&self.state);
                    s.silent += 1;
                    s.silent
                };
                if silent >= MAX_SILENT {
                    self.cut("it did not answer several times in a row", true);
                } else {
                    let _ = self.to.try_send(framed(&json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": id}})));
                }
                Err(No::Late)
            }
        }
    }

    /// The first words, after which it can be used.
    async fn greet(self: Arc<Self>) {
        let a = &self.around;
        let root = text::uri(&a.root);
        let folder = a.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let hello = json!({
            // In the sandbox it may not see this process, and would take it for gone.
            "processId": null,
            "clientInfo": {"name": "Stewpot"},
            "rootUri": root,
            "workspaceFolders": [{"uri": root, "name": folder}],
            "initializationOptions": a.options,
            "capabilities": {
                "general": {"positionEncodings": ["utf-8", "utf-16"]},
                "window": {"workDoneProgress": true},
                "workspace": {"workspaceFolders": true, "configuration": !a.settings.is_null(), "applyEdit": false, "symbol": {}, "diagnostics": {"refreshSupport": true}},
                "textDocument": {
                    "synchronization": {"didSave": true},
                    "publishDiagnostics": {"versionSupport": true},
                    "diagnostic": {},
                    "definition": {"linkSupport": true},
                    "references": {},
                    "hover": {"contentFormat": ["plaintext", "markdown"]},
                    "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                },
                // rust-analyzer's word on whether it has read the project.
                "experimental": {"serverStatusNotification": true},
            },
        });
        let can = match self.ask_for("initialize", hello, START).await {
            Ok(v) => Can::read(&v),
            Err(No::Late) => Err(format!("it did not start within {} s", START.as_secs())),
            Err(No::Over(_)) => return,
            Err(e) => Err(e.to_string()),
        };
        let can = match can {
            Ok(c) => c,
            Err(why) => return self.cut(&why, true),
        };
        self.tell("initialized", json!({})).await;
        if !a.settings.is_null() {
            self.tell("workspace/didChangeConfiguration", json!({"settings": a.settings})).await;
        }
        {
            let mut s = lock(&self.state);
            if matches!(s.phase, Phase::Starting) {
                s.phase = Phase::Up(Arc::new(can));
            }
            s.news = Instant::now();
        }
        self.told();
    }

    async fn hear_errors(self: Arc<Self>, mut from: tokio::process::ChildStderr) {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = from.read(&mut buf).await {
            let mut t = lock(&self.tail);
            t.extend_from_slice(&buf[..n]);
            let more = t.len().saturating_sub(TAIL);
            t.drain(..more);
        }
    }

    /// The last lines of its error output. The first may be cut, and with it something to be masked.
    pub fn last_words(&self) -> String {
        let t = lock(&self.tail);
        let text = String::from_utf8_lossy(&t);
        let whole = if t.len() < TAIL { &text } else { text.split_once('\n').map_or("", |(_, r)| r) };
        whole.trim().to_string()
    }

    async fn read(self: Arc<Self>, mut from: BufReader<tokio::process::ChildStdout>, answers: mpsc::Sender<Vec<u8>>) -> Option<String> {
        let (mut since, mut messages, mut bytes, mut nonsense) = (Instant::now(), 0u32, 0usize, 0u32);
        loop {
            let body = match message(&mut from).await {
                Ok(Some(b)) => b,
                Ok(None) => return None,
                Err(why) => return Some(why),
            };
            if since.elapsed() > STRETCH {
                (since, messages, bytes) = (Instant::now(), 0, 0);
            }
            (messages, bytes) = (messages + 1, bytes + body.len());
            if messages > MAX_MESSAGES || bytes > MAX_BYTES {
                return Some("it sent far too much".into());
            }
            // More than 128 levels are a mistake for the parser.
            match serde_json::from_slice::<Value>(&body) {
                Ok(v @ Value::Object(_)) => {
                    nonsense = 0;
                    let Some(answer) = self.hear(v) else { continue };
                    // Nothing more is heard from it meanwhile, so what it asks for does not pile up.
                    if let Err(mpsc::error::SendTimeoutError::Timeout(_)) = answers.send_timeout(framed(&answer), READS).await {
                        return Some("it asks without reading the answers".into());
                    }
                }
                _ => nonsense += 1,
            }
            if nonsense >= MAX_NONSENSE {
                return Some("what it sends makes no sense".into());
            }
        }
    }

    /// Take in what it says. When it wants something, the answer to that.
    fn hear(self: &Arc<Self>, mut v: Value) -> Option<Value> {
        let Some(method) = v["method"].as_str().map(String::from) else {
            let answer = match v.get_mut("error").map(Value::take) {
                Some(e) if !e.is_null() => Err((e["code"].as_i64().unwrap_or(0), short(e["message"].as_str().unwrap_or("it failed"), MAX_WORDS))),
                _ => Ok(v.get_mut("result").map(Value::take).unwrap_or_default()),
            };
            let to = {
                let mut s = lock(&self.state);
                let to = v["id"].as_u64().and_then(|id| s.waiting.remove(&id));
                if to.is_some() {
                    s.silent = 0;
                }
                to
            };
            if let Some(to) = to {
                let _ = to.send(answer);
            }
            return None;
        };
        let params = v.get_mut("params").map(Value::take).unwrap_or_default();
        if let Some(id) = v.get("id").filter(|i| i.is_u64() || i.is_i64() || i.as_str().is_some_and(|s| s.len() < 200)) {
            let mut answer = self.wanted(&method, &params);
            answer["jsonrpc"] = json!("2.0");
            answer["id"] = id.clone();
            return Some(answer);
        }
        match method.as_str() {
            "textDocument/publishDiagnostics" => self.found(&params),
            "$/progress" => {
                let token = match &params["token"] {
                    Value::String(s) if s.len() < 200 => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => return None,
                };
                let mut s = lock(&self.state);
                let was = s.busy.len();
                s.worked = true;
                match params["value"]["kind"].as_str() {
                    Some("begin") if s.busy.len() < MAX_BUSY => _ = s.busy.insert(token),
                    Some("end") => _ = s.busy.remove(&token),
                    _ => {}
                }
                if s.busy.len() != was {
                    s.news = Instant::now();
                }
            }
            "experimental/serverStatus" => {
                let words = params["message"].as_str().map(str::trim).filter(|m| !m.is_empty() && matches!(params["health"].as_str(), Some("warning" | "error")));
                lock(&self.state).unwell = words.map(|w| short(w, MAX_WORDS));
                if let Some(q) = params["quiescent"].as_bool() {
                    let changed = {
                        let mut s = lock(&self.state);
                        let changed = s.quiescent != Some(q);
                        if changed {
                            // What it answered while it knew half of the project is of no use.
                            s.docs.values_mut().for_each(|d| d.pulled = None);
                            (s.quiescent, s.news) = (Some(q), Instant::now());
                            s.loaded |= q;
                        }
                        changed
                    };
                    if changed && q {
                        self.pull_again();
                    }
                }
            }
            _ => return None,
        }
        self.told();
        None
    }

    fn found(&self, params: &Value) {
        // Nothing outside the project is looked at, so nobody would ask.
        let Some(p) = params["uri"].as_str().and_then(text::path).filter(|p| p.starts_with(&self.around.root)) else { return };
        let mut findings = Finding::list(&params["diagnostics"]);
        findings.iter_mut().for_each(|f| f.pushed = true);
        let mut s = lock(&self.state);
        if !s.pushed.contains_key(&p) && !s.docs.contains_key(&p) && s.pushed.len() >= MAX_FILES {
            return;
        }
        let now = s.docs.get(&p).map_or(0, |d| d.version);
        let at = params["version"].as_i64().map_or(now, |v| v.min(now));
        // One about an older text can still come after a newer one.
        if s.pushed.get(&p).is_none_or(|x| x.at <= at) {
            let sure = params["version"].is_i64() || !s.again.contains(&p);
            s.pushed.insert(p, Pushed { at, findings, sure });
        }
        s.news = Instant::now();
    }

    /// The answer to what a server wants. It may ask for its settings, and gets nothing done.
    fn wanted(self: &Arc<Self>, method: &str, params: &Value) -> Value {
        let result = match method {
            "workspace/configuration" => {
                let part = |i: &Value| match i["section"].as_str() {
                    None | Some("") => self.around.settings.clone(),
                    Some(s) => s.split('.').try_fold(&self.around.settings, |v, k| v.get(k)).cloned().unwrap_or_default(),
                };
                params["items"].as_array().into_iter().flatten().take(MAX_ASKED).map(part).collect()
            }
            "workspace/workspaceFolders" => json!([{"uri": text::uri(&self.around.root), "name": "project"}]),
            "workspace/applyEdit" => json!({"applied": false, "failureReason": "Stewpot changes no files for a language server"}),
            "window/showDocument" => json!({"success": false}),
            "workspace/diagnostic/refresh" => {
                self.pull_again();
                Value::Null
            }
            "window/showMessageRequest" | "window/workDoneProgress/create" | "client/registerCapability" | "client/unregisterCapability" => Value::Null,
            _ => return json!({"error": {"code": -32601, "message": "Stewpot does not do this for a language server"}}),
        };
        json!({"result": result})
    }

    /// Watch over the process until it ends, and clean up behind it.
    async fn keep(self: Arc<Self>, mut child: Child, (read, errors): (tokio::task::JoinHandle<Option<String>>, tokio::task::JoinHandle<()>), run: ServerRun, held: Option<InUse>) {
        let _note = crate::left_over::note(child.id());
        let pid = child.id().unwrap_or(0);
        let mut said = None;
        let idle = async {
            loop {
                let left = self.around.idle.saturating_sub(lock(&self.state).used.elapsed());
                if left.is_zero() {
                    return;
                }
                tokio::time::sleep(left).await;
            }
        };
        tokio::select! {
            _ = self.stop.cancelled() => {}
            r = read => said = r.ok().flatten(),
            _ = exited(&mut child, pid) => {}
            _ = watch(pid, &run, &self.over) => {}
            _ = idle => {
                let c = self.clone();
                // It is asked to end by somebody who does not have to watch.
                tokio::spawn(async move { c.close("nobody needed it for a while").await });
                tokio::select! {
                    _ = exited(&mut child, pid) => {}
                    _ = self.stop.cancelled() => {}
                }
            }
        }
        // How it ended by itself is known a moment later.
        if !self.stop.is_cancelled() && said.is_none() {
            let _ = tokio::time::timeout(Duration::from_millis(500), exited(&mut child, pid)).await;
        }
        self.stop.cancel();
        kill_group(pid);
        #[cfg(unix)]
        let _ = tokio::task::spawn_blocking(move || crate::limits::end_all(pid)).await;
        // From here on the number can belong to another process.
        lock(&self.pid).take();
        let _ = child.start_kill();
        let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.ok().and_then(Result::ok);
        // What it said last may still be on its way.
        let _ = tokio::time::timeout(Duration::from_millis(500), errors).await;
        if self.around.temporary {
            let _ = tokio::task::spawn_blocking(move || held.map(InUse::over)).await;
        } else {
            drop(held);
        }
        let ending = {
            let mut s = lock(&self.state);
            let by_itself = || {
                let why = match (said, self.over.get(), status) {
                    (Some(why), ..) => why,
                    (_, Some(o), _) => o.to_string(),
                    (_, _, Some(st)) => format!("it ended by itself ({st})"),
                    _ => "it ended by itself".into(),
                };
                Ending { why, fault: true }
            };
            let e = s.ending.take().unwrap_or_else(by_itself);
            s.phase = Phase::Over(e.clone());
            s.ending = Some(e.clone());
            s.waiting.clear();
            s.docs.clear();
            s.pushed.clear();
            e
        };
        tracing::debug!(server = %self.around.name, "language server ended: {}", ending.why);
        self.told();
    }
}

/// When nobody waits any more for a server to take what it is sent, it knows other text than this
/// side thinks. So it ends.
struct Told<'a>(&'a Client, bool);

impl Drop for Told<'_> {
    fn drop(&mut self) {
        if !self.1 {
            self.0.cut("it does not read what it is sent", true);
        }
    }
}

/// One question for the findings of a file, until it has an answer or nobody waits for it.
struct Pulling(Arc<Client>);

impl Drop for Pulling {
    fn drop(&mut self) {
        let again = {
            let mut s = lock(&self.0.state);
            s.pulling -= 1;
            s.pulling == 0 && std::mem::take(&mut s.stale)
        };
        if again {
            self.0.pull_again();
        }
        self.0.told();
    }
}

/// Takes a question back when nobody waits for its answer.
struct Forget<'a>(&'a Client, u64);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        lock(&self.0.state).waiting.remove(&self.1);
    }
}

async fn watch(pid: u32, run: &ServerRun, over: &OnceLock<Over>) {
    let told = Arc::new(OnceLock::new());
    crate::limits::watch_server(pid, &run.limits, told.clone()).await;
    if let Some(o) = told.get() {
        let _ = over.set(*o);
    }
}

/// Until the program has ended. On Unix it is not waited for yet, so that its number stays its own.
async fn exited(child: &mut Child, pid: u32) {
    #[cfg(unix)]
    {
        let _ = child;
        while !crate::limits::ended(pid) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        let _ = child.wait().await;
    }
}

async fn write(mut to: ChildStdin, mut first: mpsc::Receiver<Vec<u8>>, mut rx: mpsc::Receiver<Vec<u8>>, stop: CancellationToken) {
    let all = async {
        loop {
            let m = tokio::select! {
                biased;
                Some(m) = first.recv() => m,
                Some(m) = rx.recv() => m,
                else => return,
            };
            if to.write_all(&m).await.is_err() || to.flush().await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        _ = all => {}
        _ = stop.cancelled() => {}
    }
}

fn framed(m: &Value) -> Vec<u8> {
    let body = m.to_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
}

/// The next message, `None` at the end. An error is one after which nothing more can be read.
async fn message(from: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Vec<u8>>, String> {
    let foreign = || String::from("what it sends is not the Language Server Protocol");
    let (mut length, mut head) = (None, 0);
    loop {
        let mut line = vec![];
        head += (&mut *from).take((MAX_HEAD - head) as u64).read_until(b'\n', &mut line).await.map_err(|e| e.to_string())?;
        if line.last() != Some(&b'\n') {
            return if head < MAX_HEAD { Ok(None) } else { Err(foreign()) };
        }
        let line = String::from_utf8_lossy(&line);
        match line.trim().split_once(':') {
            Some((k, v)) if k.trim().eq_ignore_ascii_case("content-length") => length = v.trim().parse::<usize>().ok(),
            Some(_) => {}
            None if line.trim().is_empty() && length.is_some() => break,
            None => return Err(foreign()),
        }
    }
    let length = length.unwrap_or(0);
    if length > MAX_MESSAGE {
        return Err(format!("it sent a message of more than {} MB", MAX_MESSAGE >> 20));
    }
    // Not all at once: it may say a size and send nothing.
    let mut body = Vec::with_capacity(length.min(64 << 10));
    let n = from.take(length as u64).read_to_end(&mut body).await.map_err(|e| e.to_string())?;
    Ok((n == length).then_some(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn all(bytes: &[u8]) -> Result<Vec<String>, String> {
        let mut from = BufReader::new(bytes);
        let mut out = vec![];
        while let Some(m) = message(&mut from).await? {
            out.push(String::from_utf8(m).unwrap());
        }
        Ok(out)
    }

    #[tokio::test]
    async fn messages_are_read_within_limits() {
        assert_eq!(all(b"Content-Length: 2\r\n\r\n{}content-length:3\r\nContent-Type: x\r\n\r\n[1]").await.unwrap(), ["{}", "[1]"]);
        assert_eq!(all("Content-Length: 4\r\n\r\n\"é\"".as_bytes()).await.unwrap(), ["\"é\""]);
        // Cut off, it is the end.
        assert_eq!(all(b"Content-Length: 9\r\n\r\n{}").await.unwrap(), [""; 0]);
        assert_eq!(all(b"Content-Le").await.unwrap(), [""; 0]);
        for bad in ["hello\n", "\r\n\r\n", "Content-Length: x\r\n\r\n{}", &format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE + 1), &format!("X: {}", "a".repeat(MAX_HEAD)), &"A: b\r\n".repeat(MAX_HEAD)] {
            assert!(all(bad.as_bytes()).await.is_err(), "{}", short(bad, 40));
        }
    }

    #[test]
    fn findings_are_kept_within_limits() {
        let one = |line: u64, severity: u64, message: String| json!({"range": {"start": {"line": line, "character": 0}}, "severity": severity, "message": message});
        let mut all: Vec<Value> = (0..5000).map(|i| one(i, 2, "x".into())).collect();
        all.push(one(9, 1, "é".repeat(100_000)));
        all.push(json!({"message": 3}));
        let kept = Finding::list(&json!(all));
        assert_eq!((kept.len(), kept[0].line, kept[0].message.chars().count()), (MAX_FINDINGS, 9, MAX_WORDS));
    }
}
