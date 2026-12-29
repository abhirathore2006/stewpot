//! Runs one WebAssembly program and ends (PLG-3, HOOK-3, CLD-57). `stewpot` starts itself for this.
//!
//! It takes both kinds that compilers make: modules for WASI 0.1 (`wasm32-wasip1`) and components for WASI 0.2
//! (`wasm32-wasip2`). The program has its input, output, arguments, the clock and random numbers, and what the
//! [`Job`] names. Nothing in here can give it more: there is no option for the network or for starting programs.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::path::Path;

use anyhow::{Context, Result};
use stewpot_core::wasm::{Job, VAR, WORD};
use wasmtime::component::{self, Component, ResourceTable};
use wasmtime::{Cache, CacheConfig, Config, Engine, Linker, Module, Store};
use wasmtime_wasi::p2::bindings::sync::Command;
use wasmtime_wasi::{DirPerms, FilePerms, I32Exit, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

/// Compiled programs that are kept for one plugin part or hook: an update makes the old one useless.
const KEPT: u64 = 64 << 20;

/// Run a program, if this process was started to do that, and give its exit code.
pub fn main() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != WORD {
        return None;
    }
    Some(match run(args.collect()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("this WebAssembly program failed: {e:#}");
            1
        }
    })
}

fn run(args: Vec<OsString>) -> Result<i32> {
    let args: Vec<String> = args.into_iter().map(|a| a.into_string().map_err(|_| anyhow::anyhow!("an argument is not text"))).collect::<Result<_>>()?;
    let [job, own @ ..] = &args[..] else { anyhow::bail!("nothing to run") };
    let file = own.first().context("nothing to run")?;
    let job: Job = serde_json::from_str(job).context("what it may use")?;
    let bytes = std::fs::read(file).with_context(|| file.clone())?;
    let engine = Engine::new(&config(job.cache.as_deref()))?;

    let mut ctx = WasiCtxBuilder::new();
    ctx.inherit_stdio().args(own);
    for name in &job.env {
        if let Ok(value) = std::env::var(format!("{VAR}{name}")) {
            ctx.env(name, value);
        }
    }
    for f in job.folders.iter().filter(|f| f.at.is_dir()) {
        let (dirs, files) = if f.write { (DirPerms::all(), FilePerms::all()) } else { (DirPerms::READ, FilePerms::READ) };
        ctx.preopened_dir(&f.at, &f.name, dirs, files).with_context(|| f.name.clone())?;
    }

    // The bytes after the magic number say which of the two it is.
    let done = if bytes.get(4..8) == Some(&[1, 0, 0, 0]) {
        let module = Module::new(&engine, &bytes)?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::preview1::add_to_linker_sync(&mut linker, |c| c)?;
        let mut store = Store::new(&engine, ctx.build_p1());
        let start = linker.instantiate(&mut store, &module).and_then(|i| i.get_typed_func::<(), ()>(&mut store, "_start"));
        start.and_then(|f| f.call(&mut store, ())).map(|()| 0)
    } else {
        let component = Component::new(&engine, &bytes)?;
        let mut linker = component::Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)?;
        let mut store = Store::new(&engine, Has { ctx: ctx.build(), table: ResourceTable::new() });
        let command = Command::instantiate(&mut store, &component, &linker);
        command.and_then(|c| c.wasi_cli_run().call_run(&mut store)).map(|r| i32::from(r.is_err()))
    };
    // This is how a program ends itself.
    done.or_else(|e| e.downcast_ref::<I32Exit>().map(|x| x.0).ok_or(e))
}

fn config(cache: Option<&Path>) -> Config {
    let mut c = Config::new();
    // The sandbox of macOS does not need to allow them then.
    #[cfg(target_os = "macos")]
    c.macos_use_mach_ports(false);
    // Without one it compiles each time, which is slower and works.
    let kept = cache.and_then(|dir| {
        std::fs::create_dir_all(dir).ok()?;
        let mut to = CacheConfig::new();
        to.with_directory(dir.canonicalize().ok()?).with_files_total_size_soft_limit(KEPT);
        Cache::new(to).ok()
    });
    c.cache(kept);
    c
}

/// For tests here and of `stewpot`.
#[doc(hidden)]
pub mod testing {
    /// In the text form: says which paths it can open in which folder.
    pub const PROBE: &str = include_str!("probe.wat");
}

struct Has {
    ctx: WasiCtx,
    table: ResourceTable,
}

impl WasiView for Has {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.ctx, table: &mut self.table }
    }
}
