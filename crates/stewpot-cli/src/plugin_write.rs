//! Write a plugin (PLG-20): start one from working parts, check it, and try it from its folder while it changes.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, ensure, Context, Result};
use clap::{Args, ValueEnum};
use stewpot_core::plugins::{PluginComparison, PluginDraft};
use stewpot_core::Engine;

use crate::{one_line, plugin_from, print_list, print_needed, show_plugin, tui};

#[derive(Args)]
pub struct NewArgs {
    /// What it is called: small letters, digits, hyphens and underscores.
    name: String,
    /// What it brings, each as a part that works. Can be given several times, or with commas.
    #[arg(long = "with", value_enum, value_delimiter = ',', default_value = "command")]
    kinds: Vec<Kind>,
    /// Where to make its folder. The default is the current folder.
    #[arg(long = "in", value_name = "FOLDER")]
    place: Option<PathBuf>,
}

#[derive(Args)]
pub struct CheckArgs {
    /// The folder of the plugin.
    #[arg(default_value = ".")]
    folder: PathBuf,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct DevArgs {
    /// The folder of the plugin.
    #[arg(default_value = ".")]
    folder: PathBuf,
    /// Do not ask, also when a change wants more than before.
    #[arg(long, short)]
    yes: bool,
}

/// A kind of part that `new` can write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    /// A prompt that you start with /NAME.hello
    Command,
    /// Instructions that the agent reads when they fit
    Skill,
    /// A subagent for one kind of work
    Subagent,
    /// Colours for the terminal, web and desktop
    Theme,
    /// A program that the agent can call
    Tool,
    /// A program that looks at calls and can refuse them
    Hook,
    /// Words that must not leave
    Guardrail,
    /// A program that looks at the work before the agent is done
    Check,
    /// Mistakes in the code, as an editor shows them
    LanguageServer,
    /// Tools of an MCP server
    McpServer,
    /// Models at an address of your own
    Models,
    /// An agent of your own that speaks ACP
    ExternalAgent,
    /// A command whose text a program of the plugin writes
    Program,
    /// Models that a program of the plugin answers for
    ServedModels,
    /// Something to look at beside a session
    Panel,
    /// A page of HTML beside a session
    Page,
    /// A way to be notified
    Channel,
    /// Speech to text
    Speech,
    /// Where memory is kept
    Memory,
    /// Takes telemetry
    Telemetry,
}

/// What one kind brings: its lines in the manifest, its files, and what the plugin's program does for it.
struct Part {
    toml: &'static str,
    /// Those in `bin` can be started.
    files: &'static [(&'static str, &'static str)],
    code: &'static str,
    /// The kind and the name in the manifest, and the function in `code`.
    serves: &'static str,
}

const DATA: Part = Part { toml: "", files: &[], code: "", serves: "" };

fn part(kind: Kind) -> Part {
    match kind {
        Kind::Command => Part {
            toml: "# /{{name}}.hello in every client.\n[commands.hello]\nfile = \"commands/hello.md\"\n",
            files: &[("commands/hello.md", "---\ndescription: Says what this project is for\nargument-hint: FOR WHOM\n---\nRead the README and say in three sentences what this project is for. Write for $ARGUMENTS.\n")],
            ..DATA
        },
        Kind::Skill => Part {
            toml: "", // It is a line at the top of the manifest.
            files: &[("skills/release-notes/SKILL.md", "---\nname: release-notes\ndescription: How to write release notes for this team. Use it when asked for release notes or a changelog.\n---\n\n- Begin with what users notice, and leave out what they do not.\n- One line for each change, with a verb first.\n")],
            ..DATA
        },
        Kind::Subagent => Part {
            toml: "# plugin.{{name}}.reviewer for the agent. It never gets more than the session that starts it.\n[agents.reviewer]\ndescription = \"Looks for mistakes in a change\"\nprompt = \"Read the change and list what is wrong with it, the worst first.\"\ntools = [\"core.read\", \"core.search\"]\nmode = \"plan\"\n",
            ..DATA
        },
        Kind::Theme => Part { toml: "# Chosen as {{name}}.dusk.\n[themes.dusk]\nfile = \"themes/dusk.toml\"\n", files: &[("themes/dusk.toml", include_str!("../templates/dusk.toml"))], ..DATA },
        Kind::Tool => Part {
            toml: "# plugin.{{name}}.count for the agent. It only reads, so it runs without asking.\n[tools.count]\ndescription = \"Counts the lines and words of a file\"\ncommand = [\"${PLUGIN_ROOT}/bin/count\", \"{path}\"]\neffect = \"read_only\"\npaths = { path = \"read\" }\npermissions = { read = [\"workspace\"] }\ninput_schema = { type = \"object\", properties = { path = { type = \"string\", description = \"The file\" } }, required = [\"path\"] }\n",
            files: &[("bin/count", include_str!("../templates/bin/count"))],
            ..DATA
        },
        Kind::Hook => Part {
            toml: "[[hooks]]\nname = \"no-force\"\nevent = \"PreToolUse\"\ncommand = \"${PLUGIN_ROOT}/bin/no-force\"\n",
            files: &[("bin/no-force", include_str!("../templates/bin/no-force"))],
            ..DATA
        },
        Kind::Guardrail => Part { toml: "[guardrails.codenames]\nat = [\"request\", \"answer\"]\nwords = [\"project heron\"]\nthen = \"ask\"\n", ..DATA },
        Kind::Check => Part {
            toml: "# Runs when a turn changed one of these files.\n[checks.no-fixme]\ncommand = \"${PLUGIN_ROOT}/bin/no-fixme\"\nfiles = [\"*.md\"]\npermissions = { read = [\"workspace\"] }\n",
            files: &[("bin/no-fixme", include_str!("../templates/bin/no-fixme"))],
            ..DATA
        },
        Kind::LanguageServer => Part {
            toml: "# Used in folders that you trust. The agent is told of errors, which have the severity 1.\n[lsp_servers.todo]\ncommand = \"${PLUGIN_ROOT}/bin/todo-server\"\nextensions = [\".txt\"]\npermissions = { read = [\"workspace\"] }\n",
            files: &[("bin/todo-server", include_str!("../templates/bin/todo-server"))],
            ..DATA
        },
        Kind::McpServer => Part {
            toml: "# Without `permissions` it reaches no host and sees no file of yours.\n[mcp_servers.tracker]\ncommand = \"${PLUGIN_ROOT}/bin/tracker\"\n",
            files: &[("bin/tracker", include_str!("../templates/bin/tracker"))],
            ..DATA
        },
        Kind::Models => Part {
            toml: "# plugin.{{name}}/large. Whoever installs it says where the server is, and Stewpot adds the key.\n[providers.models]\napi = \"openai\"\nbase_url = \"https://${settings.server}/v1\"\nkey = \"settings.key\"\nmodels = [\"large\"]\ncontext = 200000\n\n[settings.server]\ntype = \"host\"\nabout = \"The server with the models\"\n\n[settings.key]\ntype = \"secret\"\nabout = \"Your key for it\"\nhosts = [\"${settings.server}\"]\npaths = [\"/v1\"]\n",
            ..DATA
        },
        Kind::ExternalAgent => Part {
            toml: "# plugin.{{name}}.helper, once you turn it on in the settings.\n[external_agents.helper]\ndescription = \"Answers questions about our framework\"\ncommand = \"${PLUGIN_ROOT}/bin/helper\"\n",
            files: &[("bin/helper", include_str!("../templates/bin/helper"))],
            ..DATA
        },
        Kind::Program => Part {
            toml: "# /{{name}}.status, with a text that the program writes each time.\n[commands.status]\nserved = true\ndescription = \"Shows the state of a release\"\nhint = \"VERSION\"\n",
            code: "\ndef status(given):\n    return {\"text\": f\"Look at the release {given['text']} and say what is missing.\"}\n",
            serves: "\"command\", \"status\": status",
            ..DATA
        },
        Kind::ServedModels => Part {
            toml: "# plugin.{{name}}/echo\n[providers.own]\nserved = true\nmodels = [\"echo\"]\n",
            code: "\ndef answer(given):\n    said = \" \".join(b.get(\"text\", \"\") for b in given[\"messages\"][-1][\"content\"])\n    return {\"message\": {\"role\": \"assistant\", \"content\": [{\"type\": \"text\", \"text\": \"You said: \" + said}]}, \"stop_reason\": \"end_turn\"}\n",
            serves: "\"provider\", \"own\": answer",
            ..DATA
        },
        Kind::Panel => Part {
            toml: "# Beside each session, under Plugins. place = \"page\" gives it a page of its own.\n[panels.releases]\ntitle = \"Releases\"\n",
            code: "\nplanned = []\n\n\ndef releases(given):\n    # `act` names the button or form that somebody used, and is not there when they only look.\n    if given.get(\"act\") == \"plan\":\n        planned.append(given[\"values\"][\"version\"])\n    return {\"blocks\": [\n        {\"type\": \"text\", \"text\": f\"{len(planned)} planned\"},\n        {\"type\": \"table\", \"columns\": [\"Version\", \"State\"], \"rows\": [[{\"text\": v}, {\"text\": \"planned\", \"tone\": \"warning\"}] for v in planned]},\n        {\"type\": \"form\", \"act\": \"plan\", \"label\": \"Plan a release\", \"fields\": [{\"name\": \"version\", \"label\": \"Version\"}]},\n    ]}\n",
            serves: "\"panel\", \"releases\": releases",
            ..DATA
        },
        Kind::Page => Part {
            toml: "# HTML in the web and desktop apps. The terminal shows `blocks`.\n[panels.days]\ntitle = \"Days\"\npage = \"ui/days.html\"\n",
            files: &[("ui/days.html", include_str!("../templates/ui/days.html"))],
            code: "\ncounted = [3, 5, 8]\n\n\ndef days(given):\n    if given.get(\"act\") == \"add\":\n        counted.append(1)\n    return {\"blocks\": [{\"type\": \"text\", \"text\": \"Days: \" + \", \".join(map(str, counted))}], \"data\": {\"days\": counted}}\n",
            serves: "\"panel\", \"days\": days",
        },
        Kind::Channel => Part {
            toml: "# Off until you choose it: stewpot notifications channel {{name}}.pager on\n[channels.pager]\nabout = \"Writes notifications into the log\"\n",
            code: "\ndef pager(given):\n    # Send it to where people look. An exception here means that it is tried again later.\n    log(\"notification:\", given[\"message\"])\n",
            serves: "\"channel\", \"pager\": pager",
            ..DATA
        },
        Kind::Speech => Part {
            toml: "# Off until you choose it: plugin = \"{{name}}.scribe\" under [dictation]\n[speech.scribe]\nabout = \"Writes down what you say\"\n",
            code: "\ndef scribe(given):\n    # `data` is the recording in base64. Give it to what knows speech.\n    return {\"text\": f\"a recording of {len(given['data']) * 3 // 4} bytes, {given['media_type']}\"}\n",
            serves: "\"speech\", \"scribe\": scribe",
            ..DATA
        },
        Kind::Memory => Part {
            toml: "# Off until you choose it: stewpot memory store {{name}}.notes\n[memory.notes]\nabout = \"Keeps what is remembered in one file\"\n",
            code: "\ndef notes(given):\n    at, op = os.path.join(DATA, \"notes.json\"), given[\"op\"]\n    # More than one of this program can run at once.\n    with open(at + \".lock\", \"w\") as lock:\n        fcntl.flock(lock, fcntl.LOCK_EX)\n        kept = json.load(open(at)) if os.path.exists(at) else []\n        if op in (\"list\", \"search\"):\n            words = given.get(\"query\", \"\").lower().split()\n            found = [e for e in kept if e[\"space\"] in given[\"spaces\"] and all(w in e[\"text\"].lower() for w in words)]\n            return {\"entries\": found[:given.get(\"limit\") or None]}\n        if op == \"undo\":\n            raise ValueError(\"these notes have no older versions\")\n        mine = given[\"entry\"] if op == \"write\" else given\n        others = [e for e in kept if (e[\"space\"], e[\"id\"]) != (mine[\"space\"], mine[\"id\"])]\n        now = others + ([mine] if op == \"write\" else [])\n        with open(at + \".new\", \"w\") as f:\n            json.dump(now, f)\n        os.replace(at + \".new\", at)\n        return {\"done\": op == \"write\" or len(others) < len(kept)}\n",
            serves: "\"memory\", \"notes\": notes",
            ..DATA
        },
        Kind::Telemetry => Part {
            toml: "# Off until you choose it: stewpot telemetry plugin {{name}}.tap\n[telemetry.tap]\nabout = \"Counts what sessions send\"\n",
            code: "\ndef tap(given):\n    # `body` is a request of OTLP as JSON.\n    log(given[\"signal\"], len(json.dumps(given[\"body\"])), \"bytes\")\n",
            serves: "\"telemetry\", \"tap\": tap",
            ..DATA
        },
    }
}

/// The files of a new plugin, and whether each can be started.
fn files(name: &str, kinds: &[Kind]) -> Vec<(String, String, bool)> {
    let mut seen = vec![];
    kinds.iter().for_each(|k| if !seen.contains(k) { seen.push(*k) });
    let parts: Vec<Part> = seen.iter().map(|k| part(*k)).collect();
    let mut toml = format!("api_version = 2\nname = \"{name}\"\nversion = \"0.1.0\"\ndescription = \"Say here what it is good for\"\n");
    if seen.contains(&Kind::Skill) {
        toml += "skills = [\"skills\"]\n";
    }
    parts.iter().filter(|p| !p.toml.is_empty()).for_each(|p| toml += &format!("\n{}", p.toml));
    let mut out: Vec<_> = parts.iter().flat_map(|p| p.files).map(|(at, text)| (at.to_string(), text.to_string(), at.starts_with("bin/"))).collect();
    if parts.iter().any(|p| !p.serves.is_empty()) {
        toml += "\n# One program for all parts above that it serves. It goes on running. `api` would say what it may ask Stewpot for.\n[program]\ncommand = \"${PLUGIN_ROOT}/bin/program\"\n";
        let code: String = parts.iter().filter(|p| !p.code.is_empty()).map(|p| format!("\n{}", p.code)).collect();
        let table: String = parts.iter().filter_map(|p| p.serves.split_once(": ")).map(|(of, does)| format!("\n    ({of}): {does},")).collect();
        let mut text = include_str!("../templates/program.py").replace("{{parts}}", code.trim_end()).replace("{{table}}", &table);
        if seen.contains(&Kind::Memory) {
            text = text.replacen("import json\n", "import fcntl\nimport json\n", 1);
        }
        out.push(("bin/program".into(), text, true));
    }
    out.insert(0, ("stewpot-plugin.toml".into(), toml, false));
    out.into_iter().map(|(at, text, runs)| (at, text.replace("{{name}}", name), runs)).collect()
}

fn write(dir: &Path, all: &[(String, String, bool)]) -> std::io::Result<()> {
    for (at, text, runs) in all {
        let at = dir.join(at);
        std::fs::create_dir_all(at.parent().unwrap_or(dir))?;
        std::fs::write(&at, text)?;
        #[cfg(unix)]
        if *runs {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755))?;
        }
        #[cfg(not(unix))]
        let _ = runs;
    }
    Ok(())
}

fn said(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{}", tui::text::reveal(&e.to_string()))
}

pub fn new(engine: &Engine, a: &NewArgs) -> Result<()> {
    // It is a part of paths and of the manifest before Stewpot reads that.
    let fine = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
    ensure!(!a.name.is_empty() && a.name.len() <= 64 && a.name.chars().all(fine), "a plugin's name has small letters, digits, hyphens and underscores, and at most 64 of them");
    let dir = a.place.clone().unwrap_or_default().join(&a.name);
    if let Some(p) = &a.place {
        std::fs::create_dir_all(p).with_context(|| p.display().to_string())?;
    }
    // Never into one that is there.
    std::fs::create_dir(&dir).with_context(|| dir.display().to_string())?;
    let all = files(&a.name, &a.kinds);
    write(&dir, &all).with_context(|| dir.display().to_string())?;
    engine.plugin_check(&dir).map_err(said)?;
    let shown = tui::text::reveal(&dir.display().to_string());
    println!("{shown} has:");
    all.iter().for_each(|(at, ..)| println!("  {at}"));
    println!("\nTry it while you change it:  stewpot plugin dev {shown}");
    println!("Look for mistakes:           stewpot plugin check {shown}");
    println!("Install it:                  stewpot plugin install {shown}");
    Ok(())
}

pub async fn check(engine: &Engine, a: &CheckArgs) -> Result<()> {
    let (e, dir) = (engine.clone(), std::path::absolute(&a.folder)?);
    let (p, hints) = tokio::task::spawn_blocking(move || e.plugin_check(&dir)).await?.map_err(said)?;
    if a.json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "plugin": p, "hints": hints }))?);
        return Ok(());
    }
    show_plugin(&p);
    if !hints.is_empty() {
        print_list("Worth another look:", &hints);
    }
    println!("\nIt can be installed.");
    Ok(())
}

/// Look at the folder, and load what is there if somebody wants that. Gives back whether it is loaded.
async fn again(draft: &mut PluginDraft, seen: PluginComparison, yes: bool, first: bool) -> Result<bool> {
    // The first time all of it is new. Later only what it could not do before is asked about.
    if first {
        show_plugin(&seen.plugin);
        println!("\nWhatever is in this folder runs with these permissions as long as this command does, also when an agent changes it.");
    } else if !seen.new.is_empty() {
        print_list("It wants more than before:", &seen.new);
    }
    if (first || !seen.new.is_empty()) && !agreed(yes).await? {
        println!("{}", if first { "not loaded" } else { "not loaded; the version before goes on" });
        return Ok(false);
    }
    let r = tokio::task::block_in_place(|| draft.load(&seen.shown)).map_err(said)?;
    println!("\nloaded {} {} as a draft, for new sessions", r.name, one_line(&r.version));
    Ok(true)
}

async fn agreed(yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    ensure!(std::io::stdin().is_terminal(), "not loaded: nobody to ask; add --yes to load it");
    // On a thread of its own: one that waits for a key would keep the command from ending.
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || _ = tx.send(plugin_from::agreed("Load it?", false)));
    rx.await?
}

/// What the plugin's program wrote since the last look.
fn log(engine: &Engine, name: &str, had: &mut usize) {
    let Ok(Some(t)) = engine.plugin_log(name) else { return };
    // The older half goes when it is full.
    if t.len() < *had {
        *had = 0;
    }
    // Only whole lines, and `had` can be inside a character after that.
    let (Some(new), Some(end)) = (t.get(*had..), t.rfind('\n')) else { return *had = t.len() };
    if end >= *had {
        new[..=end - *had].lines().for_each(|l| println!("  | {}", one_line(l)));
        *had = end + 1;
    }
}

/// Gives back whether it was loaded at all.
pub async fn dev(engine: &Engine, a: &DevArgs) -> Result<bool> {
    let dir = std::path::absolute(&a.folder)?;
    let mut draft = engine.plugin_draft(&dir).map_err(said)?;
    let r = tokio::select! {
        r = tries(engine, &mut draft, a.yes) => Some(r),
        _ = crate::stop_signal() => None,
    };
    // Whatever ended this, the draft goes with it.
    drop(draft);
    r.unwrap_or_else(|| {
        println!("\nended; the draft is gone");
        Ok(true)
    })
}

async fn tries(engine: &Engine, draft: &mut PluginDraft, yes: bool) -> Result<bool> {
    let mut state = draft.state();
    let seen = tokio::task::block_in_place(|| draft.look()).map_err(said)?;
    let (mut name, mut had) = (seen.plugin.name.clone(), 0);
    if !again(draft, seen, yes, true).await? {
        return Ok(false);
    }
    println!("It is loaded again after each change. Ctrl-C ends it.");
    let user = stewpot_server::current_user();
    loop {
        if let Some(p) = engine.plugin_infos().map_err(said)?.iter().find(|p| p.name == name) {
            print_needed(p);
        }
        // Mistakes in it show now, and not when somebody needs it.
        if let Some(Err(why)) = engine.plugin_program_starts(&user, &name).await {
            println!("Its program does not run: {}", one_line(&why));
        }
        loop {
            log(engine, &name, &mut had);
            tokio::time::sleep(Duration::from_millis(500)).await;
            let now = draft.state();
            if now == state {
                continue;
            }
            // An editor or a build may still be writing.
            tokio::time::sleep(Duration::from_millis(200)).await;
            if draft.state() != now {
                continue;
            }
            state = now;
            match tokio::task::block_in_place(|| draft.look()) {
                Err(e) => println!("\nnot loaded; the version before goes on: {}", one_line(&e.to_string())),
                Ok(seen) => {
                    let next = seen.plugin.name.clone();
                    match again(draft, seen, yes, false).await {
                        Ok(true) => {
                            had = if next == name { had } else { 0 };
                            name = next;
                            break;
                        }
                        Ok(false) => {}
                        Err(e) => println!("\nnot loaded: {}", one_line(&e.to_string())),
                    }
                }
            }
        }
    }
}
