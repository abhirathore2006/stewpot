//! Programs that are WebAssembly (PLG-3, HOOK-3, CLD-57).
//!
//! A command whose file ends in `.wasm` is run by Stewpot itself, in a process of its own. Such a program has
//! nothing that it was not given: no network, no other programs, and of the files only the folders named here.
//! That process is in the sandbox of the system like any other, so a mistake in one of the two opens nothing.
//!
//! What runs it is `stewpot-wasm`. This crate only says what it may use.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::sandbox::{CommandSpec, SandboxError, DEFAULT_ENV_ALLOWLIST};

/// The first argument of the process that runs one.
pub const WORD: &str = "__wasm";

/// Before the name of each variable that is for the program. Under its own name one could make the process that runs
/// the program load something, such as `LD_PRELOAD`.
pub const VAR: &str = "STEWPOT_WASM_VAR_";

/// Whether a command is WebAssembly.
pub fn is(command: &str) -> bool {
    Path::new(command).extension().is_some_and(|e| e == "wasm")
}

static RUNNER: OnceLock<PathBuf> = OnceLock::new();

/// Which program runs them when it is started with [`WORD`]. An application with the engine in it says this once,
/// if it has a `main` that does; without it, a WebAssembly program is not started.
pub fn run_with(program: PathBuf) {
    let _ = RUNNER.set(program);
}

/// Where that program is.
pub(crate) fn runner() -> Option<&'static PathBuf> {
    RUNNER.get()
}

/// A folder that a program may use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    /// Where it is.
    pub at: PathBuf,
    /// What the program calls it: as it was written, before links were followed.
    pub name: String,
    /// Whether it may change what is in it.
    pub write: bool,
}

/// What a program may use, for the process that runs it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    /// Its folders. It has no other files.
    pub folders: Vec<Folder>,
    /// The variables that it sees. That process has them with [`VAR`] before their names.
    pub env: Vec<String>,
    /// Compiled programs are kept here. The program itself cannot use this folder.
    pub cache: Option<PathBuf>,
}

/// How a program is started, as part of its sandbox.
#[derive(Clone, Debug, Default)]
pub(crate) struct Wasm {
    pub folders: Vec<Folder>,
    pub cache: PathBuf,
    /// There is no sandbox around it.
    pub alone: bool,
    /// Why it cannot be started.
    pub refused: Option<String>,
}

impl Wasm {
    /// `cmd`, which is the program itself, as it has to be started.
    pub(crate) fn wrap(&self, mut cmd: CommandSpec) -> Result<CommandSpec, SandboxError> {
        if let Some(why) = &self.refused {
            return Err(SandboxError(why.clone()));
        }
        let runner = runner().ok_or_else(|| SandboxError(format!("{} is WebAssembly, which this program cannot run", cmd.program)))?;
        let mut folders = self.folders.clone();
        let cwd = crate::paths::normalize(&cmd.cwd);
        // The deepest one that holds it says whether it may write there.
        if let Some(f) = self.folders.iter().filter(|f| cwd.starts_with(&f.at)).max_by_key(|f| f.at.components().count()) {
            folders.push(Folder { at: cwd, name: ".".into(), write: f.write });
        }
        let env = seen(&cmd.env);
        for k in &env {
            if let Some(v) = cmd.env.remove(k) {
                cmd.env.insert(format!("{VAR}{k}"), v);
            }
        }
        let job = Job { folders, env, cache: Some(self.cache.clone()) };
        let job = serde_json::to_string(&job).map_err(|e| SandboxError(e.to_string()))?;
        let own = std::mem::take(&mut cmd.args);
        cmd.args = [WORD.into(), job, std::mem::replace(&mut cmd.program, runner.display().to_string())].into_iter().chain(own).collect();
        Ok(cmd)
    }
}

/// The variables that were given to it, and not those that every program here gets from the system.
fn seen(env: &BTreeMap<String, String>) -> Vec<String> {
    env.keys().filter(|k| *k != "NODE_USE_ENV_PROXY" && !DEFAULT_ENV_ALLOWLIST.contains(&k.as_str())).cloned().collect()
}
