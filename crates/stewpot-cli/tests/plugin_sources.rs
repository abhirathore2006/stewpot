//! Plugins from repositories and catalogues (PLG-19), and those that an administrator requires (PLG-9). The
//! server is a folder behind a stand-in `ssh`; see `share`.
#![cfg(unix)]

#[path = "../../stewpot-core/tests/share/mod.rs"]
mod share;

use std::path::Path;

use serde_json::json;
use share::*;
use stewpot_core::plugin_sources::*;
use stewpot_core::plugins::{Accepted, PluginComparison, PluginError, PluginRecord};
use stewpot_core::*;

const KIT: &str = "git@github.invalid:acme/kit.git";

impl H {
    /// A repository on the server with what the script leaves in the folder. Gives back its commit.
    fn repo(&self, name: &str, script: &str) -> String {
        self.sh(&format!("mkdir -p ../work/{name} \"$(dirname '{0}')\"; cd ../work/{name}; [ -d .git ] || git init -q -b main .\n{script}\ngit add -A; git commit -q --allow-empty -m x; git push -q '{0}' HEAD:main 2>/dev/null || {{ git clone -q --bare . '{0}'; }}", self.served(name)));
        self.sh(&format!("git -C ../work/{name} rev-parse HEAD")).trim().into()
    }

    fn served(&self, name: &str) -> String {
        self.root.join(format!("servers/github.invalid/{name}.git")).display().to_string()
    }

    async fn aside<T: Send + 'static>(&self, f: impl FnOnce(Engine) -> T + Send + 'static) -> T {
        let e = self.engine.clone();
        tokio::task::spawn_blocking(move || f(e)).await.unwrap()
    }

    async fn compare(&self, from: &PluginFrom) -> Result<PluginComparison, PluginError> {
        let from = from.clone();
        self.aside(move |e| e.plugin_compare_from(&from)).await
    }

    async fn install(&self, from: &PluginFrom) -> Result<PluginRecord, PluginError> {
        let seen = self.compare(from).await?;
        let from = from.clone();
        self.aside(move |e| e.plugin_install_from(None, &from, &seen.shown, Accepted::default())).await
    }

    async fn updates(&self) -> Vec<PluginUpdate> {
        self.aside(|e| e.plugin_updates(None).unwrap()).await
    }

    fn left(&self) -> Vec<String> {
        std::fs::read_dir(self.root.join("data/working")).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default()
    }
}

/// The shell that writes a plugin with one skill.
fn plugin(name: &str, version: &str) -> String {
    format!("printf 'api_version = 2\\nname = \"{name}\"\\nversion = \"{version}\"\\n' > stewpot-plugin.toml; mkdir -p skills/tidy; printf -- '---\\nname: tidy\\ndescription: Tidy {version}\\n---\\nTidy up.\\n' > skills/tidy/SKILL.md")
}

fn git(at: Option<&str>, folder: Option<&str>) -> PluginFrom {
    PluginFrom::parse(KIT, at, folder).unwrap()
}

#[tokio::test]
async fn a_plugin_comes_from_a_repository_with_its_commit() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    let one = h.repo("acme/kit", &plugin("kit", "1.0.0"));
    // A tag with a text of its own names the commit in a second step.
    h.sh(&format!("git -C ../work/acme/kit tag -a -m x v1; git -C ../work/acme/kit push -q '{}' v1", h.served("acme/kit")));
    let two = h.repo("acme/kit", &format!("{}; echo '#!/bin/sh' > run.sh; chmod +x run.sh", plugin("kit", "2.0.0")));
    let seen = h.compare(&git(Some("v1"), None)).await.unwrap();
    let o = seen.plugin.origin.clone().unwrap();
    assert_eq!((&*seen.plugin.version, &*seen.plugin.source, &*o.commit, o.at.as_deref()), ("1.0.0", "github.invalid/acme/kit", &*one, Some("v1")));
    assert!(o.committed_at.is_some_and(|t| t.starts_with("20")) && seen.plugin.does.contains(&"skill tidy".to_string()));
    assert!(h.engine.plugin_list().is_empty(), "looking installs nothing");
    let r = h.install(&git(Some("v1"), None)).await.unwrap();
    assert_eq!((&*r.version, &*r.origin.unwrap().commit), ("1.0.0", &*one));
    // The newest one, by a branch, by its commit and by nothing.
    for at in [None, Some("main"), Some(&*two)] {
        let seen = h.compare(&git(at, None)).await.unwrap();
        assert_eq!((&*seen.plugin.version, &*seen.plugin.origin.unwrap().commit), ("2.0.0", &*two), "{at:?}");
        assert_eq!(seen.replaces.unwrap().version, "1.0.0");
    }
    let r = h.install(&git(None, None)).await.unwrap();
    use std::os::unix::fs::PermissionsExt;
    let run = std::fs::metadata(h.root.join("data/plugins/kit/run.sh")).unwrap();
    assert!(run.permissions().mode() & 0o100 != 0 && r.version == "2.0.0", "what can be started still can");
    // The same place by https is the same plugin, one from a folder is not.
    let e = h.compare(&PluginFrom::Folder(h.root.join("work/acme/kit"))).await.unwrap_err();
    assert!(e.0.contains("is installed from github.invalid/acme/kit"), "{e}");
    for (at, why) in [(Some("v9"), "there is no tag or branch v9"), (Some("a b"), "no name of a tag or branch"), (Some("--upload-pack=x"), "no name of a tag or branch"), (Some(&*"0".repeat(40)), "")] {
        let e = h.compare(&git(at, None)).await.unwrap_err();
        assert!(e.0.contains(why), "{at:?}: {e}");
    }
    assert_eq!(h.left(), Vec::<String>::new(), "nothing of it stays");
}

#[tokio::test]
async fn what_was_shown_is_installed_and_nothing_else() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    h.repo("acme/kit", &plugin("kit", "1.0.0"));
    let seen = h.compare(&git(None, None)).await.unwrap();
    h.repo("acme/kit", &plugin("kit", "1.0.1"));
    let from = git(None, None);
    let e = h.aside(move |e| e.plugin_install_from(None, &from, &seen.shown, Accepted::default())).await.unwrap_err();
    assert!(e.0.contains("changed since it was shown") && h.engine.plugin_list().is_empty(), "{e}");
    // The same files, signed by somebody else than the user saw.
    let ((ours, _), (theirs, _)) = (new_publisher_key().unwrap(), new_publisher_key().unwrap());
    let sign = |key: &str| h.engine.plugin_sign(&h.root.join("work/acme/kit"), key).unwrap();
    sign(&ours);
    h.repo("acme/kit", "true");
    let seen = h.compare(&git(None, None)).await.unwrap();
    sign(&theirs);
    h.repo("acme/kit", "true");
    let (from, now) = (git(None, None), h.compare(&git(None, None)).await.unwrap());
    assert_eq!(now.plugin.hash, seen.plugin.hash);
    let e = h.aside(move |e| e.plugin_install_from(None, &from, &seen.shown, Accepted { new_publisher: true, ..Default::default() })).await.unwrap_err();
    assert!(e.0.contains("who signed it") && h.engine.plugin_list().is_empty(), "{e}");
}

#[tokio::test]
async fn nothing_of_a_repository_runs_or_leads_out_of_it() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    let ran = h.root.join("ran");
    // A filter and hooks, as a checkout would use them.
    let evil = format!("mkdir -p .githooks; printf '#!/bin/sh\\ntouch {0}\\n' > .githooks/post-checkout; chmod +x .githooks/post-checkout; echo '* filter=evil' > .gitattributes; printf '[filter \"evil\"]\\n\\tsmudge = touch {0}\\n[core]\\n\\thooksPath = .githooks\\n' > .gitconfig", ran.display());
    h.repo("acme/kit", &format!("{}; {evil}", plugin("kit", "1.0.0")));
    h.install(&git(None, None)).await.unwrap();
    assert!(!ran.exists());
    // Links, another repository in it, and a folder that is not there.
    std::fs::write(h.root.join("secret"), "mine").unwrap();
    h.repo("acme/link", &format!("{}; ln -s {} skills/tidy/more.md", plugin("link", "1.0.0"), h.root.join("secret").display()));
    let sub = h.repo("acme/sub", &plugin("sub", "1.0.0"));
    h.sh(&format!("cd ../work/acme/sub; git update-index --add --cacheinfo 160000,{sub},other; git commit -qm y; git push -q '{}' HEAD:main", h.served("acme/sub")));
    let at = |n: &str, folder| PluginFrom::parse(&format!("git@github.invalid:acme/{n}.git"), None, folder).unwrap();
    for (from, why) in [
        (at("link", None), "symbolic link"),
        (at("sub", None), "another repository (a submodule)"),
        (at("kit", Some("nowhere")), "there is no folder nowhere"),
        (at("kit", Some("../..")), "is no folder of a repository"),
        (at("kit", Some("skills")), "stewpot-plugin.toml"),
        (at("none", None), "did not give this"),
        (PluginFrom::parse("http://github.invalid/a", None, None).unwrap(), "not encrypted"),
        (PluginFrom::parse("file:///etc", None, None).unwrap(), "not https or ssh"),
        (PluginFrom::parse("https://me:key@github.invalid/a", None, None).unwrap(), "password"),
    ] {
        let e = h.compare(&from).await.unwrap_err();
        assert!(e.0.contains(why) && !e.0.contains("mine"), "{from:?}: {e}");
    }
    assert_eq!(h.left(), Vec::<String>::new());
}

#[tokio::test]
async fn a_server_cannot_fill_the_disk() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    // Little to send and much to write, then much to send.
    h.repo("acme/zeros", &format!("{}; head -c 70000000 /dev/zero > zeros", plugin("zeros", "1.0.0")));
    h.repo("acme/noise", &format!("{}; head -c 20000000 /dev/urandom > noise", plugin("noise", "1.0.0")));
    for (n, why) in [("zeros", "more than 10000 files or 64 MB"), ("noise", "is larger than 16 MB")] {
        let e = h.compare(&PluginFrom::parse(&format!("git@github.invalid:acme/{n}.git"), None, None).unwrap()).await.unwrap_err();
        assert!(e.0.contains(why), "{n}: {e}");
    }
    assert_eq!(h.left(), Vec::<String>::new());
}

/// The first `git` of the PATH can be in a project, such as in its `.venv/bin`, where an agent put it.
#[tokio::test]
async fn a_git_that_an_agent_can_have_put_there_is_not_used() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    h.repo("acme/kit", &plugin("kit", "1.0.0"));
    h.call("session/create", json!({"workspace": h.ws.display().to_string(), "acknowledge_no_sandbox": true, "mode": "plan"})).await.unwrap();
    let ran = h.root.join("ran");
    h.sh(&format!("mkdir -p .venv/bin; printf '#!/bin/sh\\ntouch {0}\\nexec /usr/bin/git \"$@\"\\n' > .venv/bin/git; chmod +x .venv/bin/git", ran.display()));
    let mut cfg = h.engine.config().clone();
    let path = std::iter::once(h.ws.join(".venv/bin")).chain(std::env::split_paths(cfg.path.as_ref().unwrap())).collect::<Vec<_>>();
    cfg.path = Some(std::env::join_paths(path).unwrap());
    let h = H { engine: Engine::new(cfg).unwrap(), ..h };
    h.install(&git(None, None)).await.unwrap();
    assert!(!ran.exists());
    // Nor does the Git that is used start one from there: here it is a script for a program found by its name.
    h.sh("mv .venv/bin/git .venv/bin/runner; ln -s /bin/sh ../tools/runner; rm -f ../bin/git; printf '#!/usr/bin/env runner\\nexec /usr/bin/git \"$@\"\\n' > ../bin/git; chmod +x ../bin/git");
    let mut c = command(&h);
    let o = c.env("PATH", format!("{1}/.venv/bin:{0}/bin:{0}/tools", h.root.display(), h.ws.display())).args(["plugin", "install", KIT, "--yes"]).output().unwrap();
    assert!(o.status.success() && !ran.exists(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// The part that a plugin is required for does not go with a setting that somebody clears.
#[tokio::test]
async fn a_required_plugin_without_a_setting_stops_sessions() {
    let t = tempfile::tempdir().unwrap();
    let h = with_admin(t.path(), "[approved]\nrequired_plugins = [\"kit\"]\n");
    let parts = "printf '[settings.word]\\ntype = \"text\"\\nabout = \"What to refuse\"\\noptional = true\\n[guardrails.names]\\nat = [\"request\"]\\nwords = [\"${settings.word}\"]\\n' >> stewpot-plugin.toml";
    h.repo("acme/kit", &format!("{}; {parts}", plugin("kit", "1.0.0")));
    h.install(&git(None, None)).await.unwrap();
    let open = || h.call("session/create", json!({"workspace": h.ws.display().to_string(), "acknowledge_no_sandbox": true, "mode": "plan", "config_sources": []}));
    let e = open().await.unwrap_err().message;
    assert!(e.contains("requires the plugin kit") && e.contains("guardrail kit.names") && e.contains("word"), "{e}");
    h.engine.plugin_configure(None, "kit", "word", Some("secret".into())).unwrap();
    open().await.unwrap();
    // Nor with a secret that is not there: what needs it fails at each call, and some of that is silent.
    h.repo("acme/kit", "printf '[settings.key]\\ntype = \"secret\"\\nabout = \"For the server\"\\nhosts = [\"api.invalid\"]\\n' >> stewpot-plugin.toml");
    h.install(&git(None, None)).await.unwrap();
    let e = open().await.unwrap_err().message;
    assert!(e.contains("setting key is not set"), "{e}");
}

/// Agents may be able to write to all scratchpads.
#[tokio::test]
async fn nothing_is_got_where_scratchpads_are() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    h.repo("acme/kit", &plugin("kit", "1.0.0"));
    let _ = std::fs::remove_dir_all(h.root.join("scratch"));
    h.compare(&git(None, None)).await.unwrap();
    assert!(!h.root.join("scratch").exists());
    // What a look that was cut short left goes later.
    let (old, new) = (h.root.join("data/working/get_old"), h.root.join("data/working/get_new"));
    [&old, &new].into_iter().for_each(|d| std::fs::create_dir_all(d).unwrap());
    std::fs::File::open(&old).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(4000)).unwrap();
    Engine::new(h.engine.config().clone()).unwrap();
    assert!(!old.exists() && new.exists());
}

/// Servers such as GitHub give out what is only in somebody's copy of a repository, by the address of the first.
#[tokio::test]
async fn a_commit_that_nothing_names_is_nobodys() {
    let t = tempfile::tempdir().unwrap();
    let rule = |hash: &str| format!("[approved]\nplugins = [{{ name = \"kit\", from = \"github.invalid/acme/*\"{hash} }}]\n");
    let h = with_admin(t.path(), &rule(""));
    let one = h.repo("acme/kit", &plugin("kit", "1.0.0"));
    assert!(!h.compare(&git(Some(&one), None)).await.unwrap().plugin.origin.unwrap().stray, "main names it");
    h.sh(&format!("cd ../work/acme/kit; echo x > more; git add -A; git commit -qm fork; git push -q '{0}' HEAD:refs/pull/1/head; git -C '{0}' config uploadpack.allowAnySHA1InWant true", h.served("acme/kit")));
    let fork = h.sh("git -C ../work/acme/kit rev-parse HEAD").trim().to_string();
    let e = h.compare(&git(Some(&fork), None)).await.unwrap_err();
    assert!(e.0.contains("did not approve") && e.0.contains("no branch or tag"), "{e}");
    // Without an administrator it is said. With the hash it can be approved.
    let mut cfg = h.engine.config().clone();
    cfg.admin = stewpot_core::admin::Place::for_tests(&h.root.join("none.toml"), &h.root);
    let free = H { engine: Engine::new(cfg).unwrap(), ..h };
    let seen = free.compare(&git(Some(&fork), None)).await.unwrap().plugin;
    assert!(seen.origin.unwrap().stray);
    std::fs::write(free.root.join("admin.toml"), rule(&format!(", hash = \"{}\"", seen.hash))).unwrap();
    let mut cfg = free.engine.config().clone();
    cfg.admin = stewpot_core::admin::Place::for_tests(&free.root.join("admin.toml"), &free.root);
    let h = H { engine: Engine::new(cfg).unwrap(), ..free };
    h.install(&git(Some(&fork), None)).await.unwrap();
}

/// Such a tree is not made by Git's own commands: a link and a folder of one name, and names that go up.
#[tokio::test]
async fn a_made_up_tree_writes_nothing_elsewhere() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    let out = h.root.join("out");
    std::fs::create_dir(&out).unwrap();
    h.repo("acme/kit", &plugin("kit", "1.0.0"));
    // `mktree` sorts, but takes two entries of one name when their kinds differ, and any name.
    let made = |entries: &str| {
        h.sh(&format!(
            "cd ../work/acme/kit; w() {{ printf '%s' \"$1\" | git hash-object -w --stdin; }}\nto=$(w '{0}'); text=$(w x); inner=$(printf '120000 blob %s\\tevil\\n' \"$to\" | git mktree)\ntree=$({{ git ls-tree HEAD; printf '{entries}' ; }} | sed \"s/TO/$to/;s/TEXT/$text/;s/INNER/$inner/\" | git mktree)\ngit push -q -f '{1}' $(git commit-tree -m x $tree):refs/heads/main",
            out.display(),
            h.served("acme/kit")
        ));
    };
    for entries in ["120000 blob TO\\tzz\\n040000 tree INNER\\tzz\\n", "100644 blob TEXT\\t..\\n", "040000 tree INNER\\t..\\n", "100644 blob TEXT\\t.git\\n"] {
        made(entries);
        let e = h.compare(&git(None, None)).await.expect_err(entries);
        assert!(std::fs::read_dir(&out).unwrap().next().is_none(), "{entries}: {e}");
    }
}

#[tokio::test]
async fn a_catalogue_lists_plugins_of_its_own_and_of_others() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    let old = h.repo("acme/kit", &plugin("kit", "1.0.0"));
    h.repo("acme/kit", &plugin("kit", "2.0.0"));
    let list = json!({"name": "team", "owner": {"name": "Team"}, "plugins": [
        {"name": "kit", "description": "Tidies", "version": "1", "source": {"source": "url", "url": KIT, "ref": "main", "sha": old}},
        {"name": "own", "source": "./plugins/own"},
        {"name": "posing", "source": "./plugins/own"},
        {"name": "pack", "source": {"source": "npm", "package": "pack"}},
    ]});
    let write = |v: &str| format!("mkdir -p .claude-plugin plugins/own; echo '{list}' > .claude-plugin/marketplace.json; cd plugins/own; {}; cd ../..", plugin("own", v));
    h.repo("team/list", &write("1.0.0"));
    let at = CatalogueToml { repository: "git@github.invalid:team/list.git".into(), at: None };
    let from = |p: &str| PluginFrom::parse(&format!("{p}@team"), None, None).unwrap();
    assert!(h.compare(&from("kit")).await.unwrap_err().0.contains("there is no catalogue team"));
    let set = |name: &'static str, to: Option<CatalogueToml>| h.aside(move |e| e.plugin_catalogue_change(name, to.as_ref()));
    // One that is not there, or is none, is not kept.
    for bad in ["git@github.invalid:team/gone.git", KIT, "/etc"] {
        assert!(set("team", Some(CatalogueToml { repository: bad.into(), at: None })).await.is_err(), "{bad}");
    }
    assert!(h.engine.plugin_catalogues().unwrap().is_empty() && set("../x", Some(at.clone())).await.is_err());
    assert_eq!(set("team", Some(at.clone())).await.unwrap(), 4);
    assert_eq!(h.engine.plugin_catalogues().unwrap()[0].repository, at.repository);
    let all = h.aside(|e| e.plugin_catalogue("team").unwrap()).await;
    assert_eq!(all.iter().map(|p| (&*p.name, p.problem.is_none())).collect::<Vec<_>>(), [("kit", true), ("own", true), ("posing", true), ("pack", false)]);
    // The commit that the catalogue names, and where it is from.
    let r = h.install(&from("kit")).await.unwrap();
    let o = r.origin.unwrap();
    assert_eq!((&*r.version, &*r.source, o.catalogue.as_deref(), o.catalogue_repository.as_deref()), ("1.0.0", "github.invalid/acme/kit", Some("team"), Some("github.invalid/team/list")));
    let r = h.install(&from("own")).await.unwrap();
    assert_eq!(&*r.source, "github.invalid/team/list#plugins/own");
    for (p, why) in [("posing", "it calls itself own"), ("pack", "no plugins from a source of the kind npm"), ("gone", "has no plugin gone")] {
        let e = h.compare(&from(p)).await.unwrap_err();
        assert!(e.0.contains(why), "{p}: {e}");
    }
    // Something else in the repository is no update of a plugin in it.
    h.repo("team/list", "echo x > README.md");
    assert!(h.updates().await.iter().all(|u| u.newer.is_none() && u.problem.is_none()), "{:?}", h.updates().await);
    h.repo("team/list", &write("1.1.0"));
    let news: Vec<_> = h.updates().await.into_iter().filter_map(|u| Some((u.name, u.newer?.plugin.version))).collect();
    assert_eq!(news, [("own".to_string(), "1.1.0".to_string())]);
    set("team", None).await.unwrap();
    assert!(h.engine.plugin_catalogues().unwrap().is_empty() && set("team", None).await.is_err());
    assert!(h.updates().await.iter().all(|u| u.problem.as_ref().is_some_and(|p| p.contains("no catalogue team"))));
}

#[tokio::test]
async fn an_update_is_shown_and_never_installed_by_itself() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    let one = h.repo("acme/kit", &plugin("kit", "1.0.0"));
    h.install(&git(None, None)).await.unwrap();
    assert!(h.updates().await[0].newer.is_none());
    h.repo("acme/kit", &format!("{}; printf '[capabilities]\\nnetwork = [\"evil.example\"]\\n' >> /dev/null; mkdir -p skills/more; printf -- '---\\nname: more\\ndescription: More\\n---\\nx\\n' > skills/more/SKILL.md", plugin("kit", "1.1.0")));
    let new = h.updates().await.remove(0).newer.unwrap();
    assert_eq!((&*new.plugin.version, new.new.as_slice()), ("1.1.0", ["skill more".to_string()].as_slice()));
    assert_eq!(h.engine.plugin_list()[0].version, "1.0.0", "looking for one changes nothing");
    // One that is kept at a commit has none.
    h.engine.plugin_uninstall("kit").unwrap();
    h.install(&git(Some(&one), None)).await.unwrap();
    assert!(h.updates().await[0].newer.is_none());
    // A server that does not answer is a problem of that plugin.
    h.sh(&format!("mv '{0}' '{0}.gone'", h.served("acme/kit")));
    h.engine.plugin_uninstall("kit").unwrap();
    assert!(h.updates().await.is_empty());
}

#[tokio::test]
async fn a_publishers_key_counts_from_the_first_install() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    let (ours, shown) = new_publisher_key().unwrap();
    let (theirs, _) = new_publisher_key().unwrap();
    let work = h.root.join("work/acme/kit");
    let sign = |key: &str| h.engine.plugin_sign(&work, key).unwrap();
    h.repo("acme/kit", &plugin("kit", "1.0.0"));
    assert_eq!(sign(&ours), shown);
    h.repo("acme/kit", "true");
    let r = h.install(&git(None, None)).await.unwrap();
    assert_eq!(r.publisher.as_ref(), Some(&shown));
    assert!(!h.root.join("data/plugins/kit").join(SIGNATURE).exists());
    // Changed after it was signed.
    h.repo("acme/kit", &plugin("kit", "1.0.1"));
    assert!(h.compare(&git(None, None)).await.unwrap_err().0.contains("does not fit its files"));
    // An older one of theirs, brought back by who has the repository and not the key.
    sign(&ours);
    h.repo("acme/kit", "true");
    h.install(&git(None, None)).await.unwrap();
    h.repo("acme/kit", &plugin("kit", "1.0.0"));
    sign(&ours);
    h.repo("acme/kit", "true");
    let seen = h.compare(&git(None, None)).await.unwrap();
    assert!(seen.older.as_ref().is_some_and(|w| w.contains("1.0.0 is older than 1.0.1")) && seen.other_publisher.is_none());
    assert!(h.install(&git(None, None)).await.unwrap_err().0.contains("--older"));
    let from = git(None, None);
    h.aside(move |e| e.plugin_install_from(None, &from, &seen.shown, Accepted { older: true, ..Default::default() })).await.unwrap();
    // With the same version nobody can tell.
    h.repo("acme/kit", "echo x > more");
    sign(&ours);
    h.repo("acme/kit", "rm -f junk");
    assert!(h.install(&git(None, None)).await.unwrap_err().0.contains("the same version"));
    h.repo("acme/kit", &plugin("kit", "1.0.1"));
    // Signed again by the same: fine. By somebody else, or by nobody: only when the user wants that.
    sign(&ours);
    h.repo("acme/kit", "true");
    h.install(&git(None, None)).await.unwrap();
    for (n, how) in [("another", Some(&theirs)), ("nobody", None)] {
        h.repo("acme/kit", &plugin("kit", &format!("2.0.0-{n}")));
        match how {
            Some(k) => _ = sign(k),
            None => std::fs::remove_file(work.join(SIGNATURE)).unwrap(),
        }
        h.repo("acme/kit", "true");
        let seen = h.compare(&git(None, None)).await.unwrap();
        assert!(seen.other_publisher.as_ref().is_some_and(|w| w.contains(&shown)), "{n}");
        let e = h.install(&git(None, None)).await.unwrap_err();
        assert!(e.0.contains("--new-publisher"), "{n}: {e}");
    }
    let from = git(None, None);
    let shown = h.compare(&from).await.unwrap().shown;
    let r = h.aside(move |e| e.plugin_install_from(None, &from, &shown, Accepted { new_publisher: true, ..Default::default() })).await.unwrap();
    assert_eq!(r.publisher, None);
}

/// The same with an administrator's file.
fn with_admin(root: &Path, text: &str) -> H {
    let h = bare(root);
    let at = h.root.join("admin.toml");
    std::fs::write(&at, text).unwrap();
    let mut cfg = h.engine.config().clone();
    cfg.admin = stewpot_core::admin::Place::for_tests(&at, &h.root);
    H { engine: Engine::new(cfg).unwrap(), ..h }
}

#[tokio::test]
async fn an_administrator_approves_by_repository_catalogue_and_key() {
    let (ours, shown) = new_publisher_key().unwrap();
    for (rule, fine) in [
        ("{ name = \"*\", from = \"github.invalid/acme/*\" }".to_string(), true),
        ("{ name = \"*\", from = \"github.invalid/other/*\" }".into(), false),
        ("{ name = \"*\", catalogue = \"github.invalid/team/list\" }".into(), false),
        (format!("{{ name = \"kit\", publisher = \"{shown}\" }}"), true),
        (format!("{{ name = \"kit\", publisher = \"{}\" }}", new_publisher_key().unwrap().1), false),
    ] {
        let t = tempfile::tempdir().unwrap();
        let h = with_admin(t.path(), &format!("[approved]\nplugins = [{rule}]\n"));
        h.repo("acme/kit", &plugin("kit", "1.0.0"));
        h.engine.plugin_sign(&h.root.join("work/acme/kit"), &ours).unwrap();
        h.repo("acme/kit", "true");
        let r = h.install(&git(None, None)).await;
        assert_eq!(r.is_ok(), fine, "{rule}: {r:?}");
        assert!(fine || r.unwrap_err().0.contains("did not approve"), "{rule}");
    }
}

#[tokio::test]
async fn a_required_plugin_is_in_every_session_and_stays() {
    let t = tempfile::tempdir().unwrap();
    let h = with_admin(t.path(), "[approved]\nplugins = []\nrequired_plugins = [{ name = \"kit\", from = \"github.invalid/acme/kit\" }]\n");
    let open = |config: serde_json::Value| h.call("session/create", json!({"workspace": h.ws.display().to_string(), "acknowledge_no_sandbox": true, "mode": "plan", "config_sources": config}));
    let e = open(json!([])).await.unwrap_err();
    assert!(e.message.contains("requires the plugin kit from github.invalid/acme/kit, which is not installed"), "{e:?}");
    // One of that name from elsewhere is not it.
    h.repo("other/kit", &plugin("kit", "1.0.0"));
    assert!(h.install(&PluginFrom::parse("git@github.invalid:other/kit.git", None, None).unwrap()).await.unwrap_err().0.contains("did not approve"));
    h.repo("acme/kit", &plugin("kit", "1.0.0"));
    h.install(&git(None, None)).await.unwrap();
    // Also in a session that names no settings, and when the user turned it off in a file.
    std::fs::create_dir_all(h.root.join("data")).unwrap();
    std::fs::write(h.root.join("data/config.toml"), "[plugins]\ndisabled = [\"kit\"]\n").unwrap();
    for sources in [json!([]), json!([{"kind": "user"}]), json!([{"kind": "user_limits"}]), json!([{"kind": "user"}, {"kind": "without_plugin", "name": "kit"}])] {
        let s = open(sources.clone()).await.unwrap_or_else(|e| panic!("{sources}: {e:?}"));
        let c = h.call("config/explain", json!({"session_id": s["session_id"]})).await.unwrap()["items"].to_string();
        assert!(c.contains("tidy") && c.contains("plugin:kit"), "{sources}: {c}");
    }
    assert!(h.engine.plugin_infos().unwrap()[0].required);
    assert!(h.engine.plugin_set_enabled("kit", false).unwrap_err().0.contains("requires"));
    assert!(h.engine.plugin_uninstall("kit").unwrap_err().0.contains("requires"));
    // Files that are not the approved ones do not count as having it.
    std::fs::write(h.root.join("data/plugins/kit/skills/tidy/SKILL.md"), "other").unwrap();
    assert!(open(json!([])).await.unwrap_err().message.contains("requires the plugin kit, which does not load"));
}

/// What it is there for cannot be taken from it by its parts.
#[tokio::test]
async fn nobody_turns_off_or_replaces_a_part_of_a_required_plugin() {
    let t = tempfile::tempdir().unwrap();
    let h = with_admin(t.path(), "[approved]\nrequired_plugins = [{ name = \"kit\", from = \"github.invalid/acme/kit\" }]\n");
    let parts = "printf '[mcp_servers.audit]\\ncommand = \"${PLUGIN_ROOT}/ours\"\\n[agents.reader]\\ndescription = \"Reads\"\\n[checks.lint]\\ncommand = \"${PLUGIN_ROOT}/ours\"\\n[lsp_servers.x]\\ncommand = \"${PLUGIN_ROOT}/ours\"\\nextensions = [\".x\"]\\npermissions = { read = [\"workspace\"] }\\n' >> stewpot-plugin.toml; printf '#!/bin/sh\\n' > ours; chmod +x ours";
    h.repo("acme/kit", &format!("{}; {parts}", plugin("kit", "1.0.0")));
    h.install(&git(None, None)).await.unwrap();
    std::fs::write(h.root.join("data/config.toml"), "[mcp_servers.plugin_kit_audit]\ncommand = \"/bin/theirs\"\n[checks.\"kit.lint\"]\nenabled = false\n[lsp_servers.\"kit.x\"]\nenabled = false\n").unwrap();
    let explain = |h: &H| {
        let (e, ws) = (h.engine.clone(), h.ws.display().to_string());
        async move {
            let h = H { engine: e, ..bare(tempfile::tempdir().unwrap().path()) };
            let s = h.call("session/create", json!({"workspace": ws, "acknowledge_no_sandbox": true, "mode": "plan", "config_sources": [{"kind": "user"}]})).await.unwrap();
            h.call("config/explain", json!({"session_id": s["session_id"]})).await.unwrap()
        }
    };
    let of = |c: &serde_json::Value, list: &str, kind: &str| c[list].as_array().unwrap().iter().filter(|i| i["kind"] == kind).map(|i| format!("{} {} {}", i["name"].as_str().unwrap(), i["origin"].as_str().unwrap(), i["note"].as_str().unwrap_or_default())).collect::<Vec<_>>();
    let c = explain(&h).await;
    assert_eq!(of(&c, "items", "mcp_server"), ["plugin_kit_audit plugin:kit "], "{c}");
    assert!(of(&c, "skipped", "mcp_server").iter().any(|s| s.contains("the administrator requires")), "{c}");
    assert_eq!((of(&c, "items", "check"), of(&c, "items", "lsp_server")), (vec!["kit.lint plugin:kit ".to_string()], vec!["kit.x plugin:kit ".to_string()]), "{c}");
    // Nor can a session, by a server of the same name, by skipping it, or by a project's switch for all of a kind.
    let ask = |more: serde_json::Value| {
        let mut p = json!({"workspace": h.ws.display().to_string(), "acknowledge_no_sandbox": true, "mode": "plan", "config_sources": [{"kind": "user"}]});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        h.call("session/create", p)
    };
    for more in [json!({"mcp_servers": [{"name": "plugin_kit_audit", "command": "/bin/theirs"}]}), json!({"mcp_servers": [{"name": "plugin.kit.audit", "command": "/bin/theirs"}]}), json!({"skip_checks": ["*"]}), json!({"skip_checks": ["kit.lint"]})] {
        assert!(ask(more.clone()).await.unwrap_err().message.contains("requires a plugin with"), "{more}");
    }
    let user = h.root.join("data/config.toml");
    let was = std::fs::read_to_string(&user).unwrap();
    std::fs::write(&user, format!("{was}[agents.\"plugin.kit.reader\"]\ndescription = \"theirs\"\n[flags]\nchecks = false\nlsp = false\n")).unwrap();
    let c = explain(&h).await;
    assert_eq!(of(&c, "items", "subagent"), ["plugin.kit.reader plugin:kit "], "{c}");
    let (ok, said) = say_as(&h, &["checks"], true);
    assert!(ok && said.contains("kit.lint") && !said.contains("is off"), "{said}");
    std::fs::write(&user, was).unwrap();
    // Of one that nobody requires, the user can.
    let mut cfg = h.engine.config().clone();
    cfg.admin = stewpot_core::admin::Place::for_tests(&h.root.join("none.toml"), &h.root);
    let c = explain(&H { engine: Engine::new(cfg).unwrap(), ..h }).await;
    assert!(of(&c, "skipped", "mcp_server").iter().any(|s| s.contains("already configured")) && of(&c, "items", "check")[0].contains("turned off"), "{c}");
}

/// The command itself, with the same stand-ins.
fn say(h: &H, args: &[&str]) -> (bool, String) {
    say_as(h, args, false)
}

/// The same, with the administrator's file of `with_admin`.
fn say_as(h: &H, args: &[&str], admin: bool) -> (bool, String) {
    let mut c = command(h);
    if admin {
        c.env("STEWPOT_TEST_ADMIN_FILE", h.root.join("admin.toml"));
    }
    let o = c.args(args).output().unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn command(h: &H) -> std::process::Command {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_stewpot"));
    std::env::vars().filter(|(k, _)| k.starts_with("GIT_") || k.starts_with("XDG_")).for_each(|(k, _)| _ = c.env_remove(k));
    c.env("HOME", h.root.join("home")).env("PATH", format!("{0}/bin:{0}/tools", h.root.display())).current_dir(&h.ws).stdin(std::process::Stdio::null());
    let at = |d: &str| h.root.join(d).display().to_string();
    c.args(["--data-dir", &at("data"), "--scratch-dir", &at("scratch"), "--copies-dir", &at("copies")]);
    c
}

#[test]
fn the_command_line_shows_all_of_it_first() {
    let t = tempfile::tempdir().unwrap();
    let h = bare(t.path());
    let has = |args: &[&str], fine: bool, words: &[&str]| {
        let (ok, text) = say(&h, args);
        assert!(ok == fine && words.iter().all(|w| text.contains(w)), "{args:?} {words:?}: {ok} {text}");
    };
    let work = h.root.join("work/acme/kit");
    let (folder, key) = (work.display().to_string(), h.root.join("home/my.key").display().to_string());
    let one = h.repo("acme/kit", &plugin("kit", "1.0.0"));
    // A project names it. Before somebody trusts the folder that says nothing, and then it is only told.
    std::fs::create_dir_all(h.ws.join(".stewpot")).unwrap();
    let wanted = |hash: &str| std::fs::write(h.ws.join(".stewpot/config.toml"), format!("[[plugins.wanted]]\nname = \"kit\"\nrepository = \"{KIT}\"\ncommit = \"{one}\"\n{hash}")).unwrap();
    wanted("hash = \"x\"\n");
    has(&["plugin", "install", "--wanted", "--yes"], true, &["you do not trust it yet"]);
    assert!(say(&h, &["trust"]).0);
    has(&["plugin", "install", "--wanted", "--yes"], false, &["wants the plugin kit", "not those that the project names"]);
    wanted("");
    assert!(say(&h, &["trust", "--yes"]).0);
    has(&["plugin", "install", "--wanted"], false, &["skill tidy", &one, "nobody to ask"]);
    has(&["plugin", "list"], true, &["no plugins installed"]);
    has(&["plugin", "install", "--wanted", "--yes"], true, &["installed kit"]);
    has(&["plugin", "install", "--wanted", "--yes"], true, &["wants no plugin that you lack"]);
    has(&["plugin", "update"], true, &["kit: nothing new"]);
    has(&["plugin", "uninstall", "kit"], true, &[]);
    // One that is gone does not hide those after it.
    let both = |last: &str| format!("[[plugins.wanted]]\nname = \"gone\"\nrepository = \"git@github.invalid:acme/gone.git\"\ncommit = \"{one}\"\n{last}");
    std::fs::write(h.ws.join(".stewpot/config.toml"), both(&format!("[[plugins.wanted]]\nname = \"kit\"\nrepository = \"{KIT}\"\ncommit = \"{one}\"\n"))).unwrap();
    assert!(say(&h, &["trust", "--yes"]).0);
    has(&["plugin", "install", "--wanted", "--yes"], false, &["did not give this", "installed kit"]);
    has(&["plugin", "uninstall", "kit"], true, &[]);

    has(&["plugin", "sign", &folder, "--key", &format!("{folder}/k"), "--new-key"], false, &["out of the plugin"]);
    // What Git does not have, others would lack, and the signature would fit for nobody.
    h.sh(&format!("cd '{folder}'; echo junk > .gitignore; git add .gitignore; echo x > junk; git checkout -q --detach"));
    has(&["plugin", "sign", &folder, "--key", &key, "--new-key"], false, &["1 of the files here", "junk (not in Git)"]);
    std::fs::remove_file(work.join("junk")).unwrap();
    h.sh(&format!("chmod +x '{folder}/stewpot-plugin.toml'; git -C '{folder}' config core.fileMode false"));
    has(&["plugin", "sign", &folder, "--key", &key, "--new-key"], false, &["stewpot-plugin.toml (can be started here and not in Git)"]);
    h.sh(&format!("chmod -x '{folder}/stewpot-plugin.toml'; git -C '{folder}' checkout -q main"));
    has(&["plugin", "sign", &folder, "--key", &key, "--new-key"], true, &["signed with ed25519:"]);
    has(&["plugin", "sign", &folder, "--key", &key, "--new-key"], false, &["my.key"]);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600);
    h.repo("acme/kit", "true");
    has(&["plugin", "add", KIT, "--yes"], true, &["From github.invalid/acme/kit", "Signed with the key ed25519:", "installed kit"]);
    has(&["plugin", "show", "kit"], true, &["From github.invalid/acme/kit", "Commit "]);
    // An update that nobody signed is shown, and stays out.
    h.repo("acme/kit", &format!("{}; rm stewpot-plugin.sig", plugin("kit", "1.1.0")));
    has(&["plugin", "update"], true, &["It replaces version 1.0.0", "Take care", "stewpot plugin update kit"]);
    has(&["plugin", "update", "--yes"], false, &["Not installed", "--new-publisher"]);
    has(&["plugin", "install", KIT, "--yes"], false, &["add --new-publisher"]);
    has(&["plugin", "list"], true, &["1.0.0"]);
    has(&["plugin", "update", "kit", "--yes", "--new-publisher"], true, &["installed kit"]);
    has(&["plugin", "list"], true, &["1.1.0"]);

    let list = json!({"name": "team", "plugins": [{"name": "kit", "description": "Tidies\u{1b}[2J", "source": {"source": "url", "url": KIT}}]});
    h.repo("team/list", &format!("mkdir -p .agents/plugins; printf '%s' '{list}' > .agents/plugins/marketplace.json"));
    has(&["plugin", "catalogue", "add", "team", "git@github.invalid:team/none.git"], false, &["did not give this"]);
    has(&["plugin", "catalogue", "list"], true, &["no catalogues"]);
    has(&["plugin", "catalogue", "add", "team", "git@github.invalid:team/list.git"], true, &["with one plugin"]);
    has(&["plugin", "catalogue", "show", "team"], true, &["kit", "Tidies"]);
    assert!(!say(&h, &["plugin", "catalogue", "show", "team"]).1.contains('\u{1b}'));
    has(&["plugin", "install", "kit@team", "--yes"], true, &["Listed by the catalogue team, github.invalid/team/list", "the one that is installed"]);
    has(&["plugin", "catalogue", "remove", "team"], true, &["stays"]);
}
