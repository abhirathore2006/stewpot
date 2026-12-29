#!/usr/bin/env python3
"""Build the documentation site from docs/, so that nothing is written twice.

    site/build.py            build into target/site/book, and check every link inside the site
    site/build.py --serve    then show it on http://127.0.0.1:3000
    site/build.py --check    everything that needs no mdbook: docs/capabilities.md, links to files and headings, and that
                             pages name only commands, options, settings, features, variables and methods that exist

Needs mdbook. Every file in docs/ is either in PAGES, in the place where readers find it, or in REPOSITORY_ONLY.
"""
import collections
import functools
import html
import html.parser
import json
import pathlib
import re
import shlex
import shutil
import subprocess
import sys
import tomllib
import typing

import names

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "target" / "site"
REPO = "https://github.com/abhirathore2006/stewpot/blob/main/"

class Section(typing.NamedTuple):
    """Pages that fold away in the sidebar. Its own page lists them, and is made here."""
    name: str
    title: str
    about: str
    pages: list


# Labels are short names of things, not sentences: the sidebar is there to be scanned.
# Each page is the file in docs/ and its label.
PAGES = [
    ("Get started", [
        ("install.md", "Installation"),
        ("quick-start.md", "Quickstart"),
        ("models.md", "Models"),
    ]),
    ("Use Stewpot", [
        Section("interfaces", "Interfaces", "Where you work with your agents.", [
            ("terminal.md", "Terminal"),
            ("web.md", "Web app"),
            ("desktop.md", "Desktop app"),
            ("remote.md", "Remote access"),
            ("dictation.md", "Dictation"),
            ("themes.md", "Themes"),
        ]),
        Section("working", "Sessions", "Each conversation with an agent is a session, which you can leave and take up again.", [
            ("sessions.md", "Manage sessions"),
            ("instructions.md", "Instructions and skills"),
            ("attachments.md", "Pictures and PDFs"),
            ("memory.md", "Memory"),
            ("usage.md", "Usage and context"),
            ("artifacts.md", "Artifacts"),
            ("replay.md", "Replay"),
        ]),
        Section("changes", "Code changes", "See what an agent changed, check it, commit it or take it back.", [
            ("review.md", "Review and commit"),
            ("checks.md", "Project checks"),
            ("language-servers.md", "Language servers"),
            ("rewind.md", "Rewind"),
            ("snapshots.md", "Snapshots"),
            ("copies.md", "Separate copies"),
            ("attempts.md", "Parallel attempts"),
        ]),
        Section("automation", "Agents and automation", "Have several agents work, also while you are away.", [
            ("agents.md", "Named agents"),
            ("subagents.md", "Subagents"),
            ("external-agents.md", "External agents"),
            ("work-board.md", "Work board"),
            ("schedules.md", "Schedules"),
            ("webhooks.md", "Webhooks"),
            ("notifications.md", "Notifications"),
            ("evaluation.md", "Evaluation"),
        ]),
        Section("extending", "Extensions", "Add tools, commands and other parts of your own.", [
            ("mcp.md", "MCP servers"),
            ("plugins.md", "Plugins"),
            ("write-plugins.md", "Plugin development"),
            ("hooks.md", "Hooks"),
            ("commands.md", "Custom commands"),
            # Comes with docs/command-tools.md, from the branch that writes it:
            # ("command-tools.md", "Command tools"),
            ("mcp-server.md", "Stewpot as MCP server"),
        ]),
    ]),
    ("Operate", [
        Section("security", "Security", "What agents may do, and what keeps them to it.", [
            ("permissions.md", "Modes and permissions"),
            ("auto-mode.md", "Auto mode"),
            ("sandbox.md", "Sandbox"),
            ("credentials.md", "Credentials"),
            ("masking.md", "Data masking"),
            ("guardrails.md", "Guardrails"),
            ("untrusted-content.md", "Untrusted content"),
            ("limits.md", "Resource limits"),
            ("threat-model.md", "Threat model"),
            ("known-limits.md", "Known limitations"),
        ]),
        Section("administration", "Administration", "Run Stewpot on a server or for several users.", [
            ("deploy.md", "Server deployment"),
            ("administrator.md", "Managed settings"),
            ("approved.md", "Approved sources"),
            ("network.md", "Network access"),
            ("storage.md", "Storage"),
            ("backup.md", "Backup and restore"),
            ("telemetry.md", "Telemetry"),
        ]),
    ]),
    ("Resources", [
        Section("developers", "SDKs", "Use Stewpot from your own programs in TypeScript, Python and Rust.", [
            ("sdks.md", "SDK guide"),
            ("repeating-calls.md", "Safe retries"),
            ("sdk-reference.md", "API reference"),
        ]),
        Section("reference", "Reference", "Every command and setting, and facts about the project.", [
            ("command-reference.md", "Commands"),
            ("settings.md", "Configuration files"),
            ("settings-reference.md", "Settings"),
            ("standards.md", "Supported standards"),
            ("release-notes.md", "Release notes"),
            ("contributing.md", "Contributing"),
        ]),
    ]),
]
# These are made from the source, and are not in docs/.
GENERATED = {"command-reference.md": lambda: command_reference(), "settings-reference.md": lambda: settings_reference()}

# For people who work on Stewpot. They are not on the site, and links to them go to GitHub.
REPOSITORY_ONLY = {
    "requirements.md", "cloud-capabilities.md", "capabilities.md",  # what is to be built, and what is
    "developer-experience.md", "extensions.md",  # why, and in which order
    "publishing.md", "standards-evidence.md", "verification.md",  # how a release is made, and what was checked
}

# Addresses that pages had before. They lead to where the text is now.
MOVED = {
    "hooks-and-plugins.html": "plugins.html", "extensions.html": "plugins.html", "safety.html": "permissions.html", "web-app.html": "web.html",
    "sdks-in-detail.html": "sdks.html", "kept.html": "sessions.html", "development.html": "contributing.html", "status.html": "release-notes.html",
    **{f"{n}.html": f"{REPO}docs/{n}.md" for n in ("requirements", "cloud-capabilities", "capabilities", "developer-experience", "publishing")},
}


# Files in TOML besides config.toml, and the type that reads them. A comment in front of a block says which it is.
FILES = {"stewpot-plugin.toml": "plugin_manifest::ManifestV2", "task.toml": "tasks::TaskToml", "suite.toml": "tasks::SuiteToml", "a theme": "themes::File", "another program": None}
# Methods of the Agent Client Protocol that begin like those of Stewpot.
OTHERS = {"session/new", "session/load", "session/prompt", "session/cancel", "session/request_permission", "session/set_config_option"}


def outside_code(text, change):
    """Apply `change` to each line that is not in a fenced code block."""
    out, fence = [], False
    for line in text.split("\n"):
        if line.lstrip().startswith("```"):
            fence = not fence
        elif not fence:
            line = change(line)
        out.append(line)
    return "\n".join(out)


def slug(heading):
    return re.sub(r"\s", "-", re.sub(r"[^\w\s-]", "", heading.strip().lower()))


def check_capabilities():
    """docs/capabilities.md has every requirement once, right counts, and names only tests that exist."""
    docs, bad = ROOT / "docs", []
    wanted = re.findall(r"^\|\s*([A-Z]+-\d+)\s*\|", (docs / "requirements.md").read_text(), re.M)
    for prefix, numbers in re.findall(r"^\|\s*([A-Z]+)-(\d+(?:, \d+)*)\s*\|", (docs / "cloud-capabilities.md").read_text(), re.M):
        wanted += [f"{prefix}-{n}" for n in numbers.split(", ")]
    text = (docs / "capabilities.md").read_text()
    rows = re.findall(r"^\| ([A-Z]+-\d+) \| ([^|]+) \| (.*) \|$", text, re.M)
    have = [r[0] for r in rows]
    bad += [f"{i} is missing" for i in wanted if i not in have]
    bad += [f"{i} is not a requirement" for i in have if i not in wanted]
    bad += [f"{i} is listed {n} times" for i, n in collections.Counter(have).items() if n > 1]

    files = dict(re.findall(r"^\| ([a-z0-9-]+) \| \[[^\]]+\]\(\.\./([^)]+)\) \|$", text, re.M))
    found = {name: (ROOT / f).read_text() if (ROOT / f).is_file() else None for name, f in files.items()}
    bad += [f"{files[name]} does not exist" for name, source in found.items() if source is None]
    shapes = {
        ".rs": r"#\[(?:tokio::test|test|kani::proof)\b[^\]]*\]\s*(?:(?:#\[(?!ignore)[^\]]*\]|//[^\n]*)\s*)*(?:async )?fn %s\(|^ +\(\"%s\", \w+\),$",
        ".py": r"(?:def %s\(|say\(\"%s\"\))",
        ".mjs": r"^test\([\"']%s[\"']",
        ".sh": r"^say \"%s\"$",
    }

    def exists(name, test):
        shape = shapes[pathlib.Path(files[name]).suffix]
        return re.search(shape.replace("%s", re.escape(test)), found[name], re.M)

    for name, test in sorted(set(re.findall(r"`([a-z0-9-]+)::([^`]+)`", text))):
        if name not in files:
            bad.append(f"{name} is not in the list of test files")
        elif found[name] is not None and not exists(name, test):
            bad.append(f"there is no test {test} in {files[name]}")

    states = ["Built", "Built, not tested", "Partial", "Missing"]
    bad += [f"{i}: unknown state {s}" for i, s, _ in rows if s not in states]
    bad += [f"{i} is built, but no test is named" for i, s, why in rows if s == "Built" and "::" not in why]
    parts = re.split(r"^## (.+)$", text, flags=re.M)
    counts = {}
    for title, part in zip(parts[1::2], parts[2::2]):
        got = collections.Counter(re.findall(r"^\| [A-Z]+-\d+ \| ([^|]+) \|", part, re.M))
        if got:
            counts[f"[{title}](#{slug(title)})"] = [str(got[s]) for s in states]
    every = collections.Counter(s for _, s, _ in rows)
    counts[f"**All {len(rows)}**"] = [f"**{every[s]}**" for s in states]
    for area, numbers in counts.items():
        if f"| {area} | {' | '.join(numbers)} |" not in text:
            bad.append(f"the summary should say: {area}: {', '.join(numbers)}")
    if bad:
        sys.exit("docs/capabilities.md:\n  " + "\n  ".join(bad))
    print(f"{len(rows)} requirements, each listed once")


def headings_of(text):
    """What a link may name after its `#`: a second heading of the same name has `-1` after it."""
    return {anchor for _, anchor in anchors(text)}


def anchors(text):
    """Each heading line, and what a link to it names."""
    lines = []
    outside_code(text, lambda l: (lines.append(l) if re.match(r"#+ ", l) else None, l)[1])
    found = [slug(re.sub(r"\]\([^)]*\)", "", l.lstrip("#"))) for l in lines]
    return [(l, f"{s}-{found[:n].count(s)}" if s in found[:n] else s) for n, (l, s) in enumerate(zip(lines, found))]


def without_ids(text):
    """Comments in the source name requirements, which are nothing for readers."""
    ids = r"[A-Z0-9]*[A-Z]-\d+(?:(?: to|,| and) [A-Z0-9]*[A-Z]-\d+)*"
    return re.sub(rf" ?\({ids}\)|(?<=\w), {ids}(?=\))", "", text)


def command_reference():
    """The page with every command, from the definitions that the program itself uses."""
    top = names.commands()
    out = ["# Commands", "", "These are all commands and options of `stewpot`, made from the source of the program. `stewpot help COMMAND` shows the same for the version that you have.", "",
           "- `NAME` stands for a value that you give. `[NAME]` may be left out, and `NAME...` may be repeated.",
           "- [Options for every command](#options-for-every-command) work with all commands below.", ""]

    def options(c):
        rows = []
        for word, o in sorted(c.options.items()):
            shown = ", ".join([a for a in o["also"] if len(a) == 2] + [word] * (word not in o["also"]))
            value = re.search(r'value_name = "([^"]+)"', o["how"])
            value = value[1] if value else o["name"].upper()
            if o["takes"]:
                shown += f"[={value}]" if "num_args = 0..=1" in o["how"] and "require_equals" in o["how"] else f" [{value}]" if "num_args = 0..=1" in o["how"] else f" {value}"
            default = re.search(r'\bdefault_value(?:_t)? = "?([^",]+)"?', o["how"])
            env = re.search(r'env = "([^"]+)"', o["how"])
            about = without_ids(" ".join(o["about"].split("\n")))
            if o["choices"] and not all(w in about for w in o["choices"]):
                about = f"{about.rstrip('.')}: {', '.join(o['choices'])}"
            rows.append((shown, about, default[1].split("::")[-1] if default else "", env[1] if env else ""))
        if rows:
            variables = any(r[3] for r in rows)
            out.extend(["| Option | What it does | Default |" + (" Variable |" if variables else ""), "| --- | --- | --- |" + (" --- |" if variables else "")])
            for a, b, c_, d in rows:
                b = b.replace("|", "\\|").replace("<", "&lt;")
                out.append(f"| `{a}` | {b} | {f'`{c_}`' if c_ else ''} |" + (f" {f'`{d}`' if d else ''} |" if variables else ""))
            out.append("")

    def show(c, path):
        words = []
        for v in c.values:
            many, may = v["type"].startswith("Vec<"), v["type"].startswith(("Option<", "Vec<")) or "default_value" in v["how"]
            word = v["name"].upper() + "..." * many
            words.append(f"[{word}]" if may and "required = true" not in v["how"] else word)
        line = " ".join(["stewpot", *path, *words] + ["[OPTIONS]"] * bool(c.options))
        out.extend([f"{'##' if len(path) == 1 else '###'} {' '.join(path)}", ""])
        out.extend([without_ids(c.about).replace("<", "&lt;"), "", "```text", line, "```", ""])
        for v in c.values:
            if v["about"] or v["choices"]:
                words = f" One of: {', '.join(v['choices'])}." if v["choices"] else ""
                out.append(f"- `{v['name'].upper()}`: {without_ids(' '.join(v['about'].splitlines()))}{words}")
        if any(v["about"] or v["choices"] for v in c.values):
            out.append("")
        options(c)
        for name, b in c.below.items():
            if name == b.name and not b.hidden:
                show(b, path + [name])

    out.extend(["## Options for every command", ""])
    options(top)
    for name, b in top.below.items():
        if name == b.name and not b.hidden:
            show(b, [name])
    return "\n".join(out)


# Defaults that the source has in no single place. The others are read from it, see `defaults` in names.py.
DEFAULTS = {
    "reviewer_model": "The model of the session", "review_all": "`false`", "own_copy": "`false`", "no_push": "`false`", "tools.NAME.cwd": "`workspace`",
    "storage.state": "`files`", "storage.large": "`state`", "storage.encrypt": "`false`", "storage.sessions": "`~/.stewpot`", "storage.memory": "`~/.stewpot/memory`",
    "storage.scratch": "`~/.local/share/stewpot/scratch`", "storage.copies": "`~/.local/share/stewpot/copies`", "sandbox.network": "None", "sandbox.write": "None",
    "network.only": "Every host", "network.block": "None",
    **names.defaults(),
}
# Where the type of a value says too little.
SIZE, COUNT, TIME = "size such as `\"6 GB\"`, or `\"off\"`", "number, or `\"off\"`", "time such as `\"30m\"`"
VALUES = {
    "mode": "`plan`, `manual`, `auto`", "limits.memory": SIZE, "limits.cpu": f"{TIME}, or `\"off\"`", "limits.processes": COUNT, "limits.time": TIME, "limits.subagents": COUNT,
    "limits.subagent_depth": "number up to 8", "storage.scratch_max": SIZE, "storage.scratch_max_files": COUNT, "storage.scratch_total_max": SIZE,
}
HOLDS = {"Plain": "Can lock it", "Ordered": "Can lock it, or allow only stricter values", "Always": "Always holds; others can only be stricter"}


def settings_reference():
    """The page with every setting, from the types that read config.toml."""
    out = ["# Settings", "", "These are all keys that `config.toml` can hold, made from the source of the program. [Configuration files](settings.md) says where the files",
           "are and which one counts. `stewpot config check` finds mistakes in yours.", "",
           "- `NAME` stands for a name that you choose. `tables` means that the part can be there several times, as `[[deny]]`.",
           "- **Default** is empty where this page names none.",
           "- What `[[allow]]` and `[[deny]]` can match is in [Permissions](permissions.md#what-a-rule-can-match).",
           "- **Administrator** says what [the file of the administrator](administrator.md) can do with the setting. For a whole part, the line of the part says it.", ""]
    out += ["## Features", "", "They are set below `[flags]`. [Settings files](settings.md#turn-features-on-and-off) says how. Beta features are on by default,",
            "experimental ones are off.", "", "| Name | Default | Stage | What it does |", "| --- | --- | --- | --- |"]
    out += [f"| `{f['name']}` | {'On' if f['default'] else 'Off'} | {f['stage']} | {without_ids(f['description'])} |" for f in names.methods()[2].values()]
    out += [""]
    held, told, part = dict(names.administrator()), names.settings_told(), None
    if wrong := (set(DEFAULTS) | set(VALUES)) - {t[0] for t in told}:
        sys.exit(f"site/build.py: DEFAULTS or VALUES names what is no setting: {', '.join(sorted(wrong))}")
    out += ["## Single settings", "", "| Key | Values | Default | What it sets | Administrator |", "| --- | --- | --- | --- | --- |"]
    single = [t for t in told if "." not in t[0] and t[1] not in ("table", "tables")]

    def row(path, kind, about, short):
        about = without_ids(" ".join(about)).replace("|", "\\|").replace("<", "&lt;")
        about = re.sub(r"\[`(?:crate::)?[\w:]+`\]", "", about).replace(" (),", ",").replace(" ().", ".")
        out.append(f"| `{short}` | {VALUES.get(path, kind)} | {DEFAULTS.get(path, '')} | {about} | {HOLDS.get(held.get(path), '')} |")

    for path, kind, about in single:
        row(path, kind, about, path)
    for path, kind, about in told:
        if (path, kind, about) in single:
            continue
        top = path.split(".")[0]
        if top != part:
            part = top
            word = f"[[{top}]]" if kind == "tables" else f"[{top}]" if "NAME" not in path else f"[{top}.NAME]"
            out += ["", f"## {word}", ""]
            if path == top or path == f"{top}.NAME":
                out += [without_ids(" ".join(about)), ""]
            if top in held:
                out += [f"Administrator: {HOLDS[held[top]][0].lower()}{HOLDS[held[top]][1:]}.", ""]
            out += ["| Key | Values | Default | What it sets | Administrator |", "| --- | --- | --- | --- | --- |"]
            if path == top or path == f"{top}.NAME" and kind == "table":
                continue
        row(path, kind, about, path.removeprefix(top + ".").removeprefix("NAME.") if not path == f"{top}.NAME" else "NAME")
    return "\n".join(out) + "\n"


def check_names(files):
    """Pages name only what is there: commands and options, settings, features, variables and methods."""
    top, known, bad = names.commands(), names.settings(), []
    called, events, flags = names.methods()
    groups = {m.split("/")[0] for m in called if "/" in m}
    variables = set()
    for folder in ("crates", "desktop", "docker", "scripts", "sdk"):
        for f in (ROOT / folder).rglob("*"):
            if f.suffix in (".rs", ".py", ".sh", ".mjs", ".ts", ".yaml", "") and not {"node_modules", "target", "dist"} & set(f.parts) and f.is_file():
                variables |= set(re.findall(r"STEWPOT_[A-Z0-9_]*[A-Z0-9]", f.read_text(errors="replace")))

    def command(line, where):
        try:
            words = shlex.split(line, comments=True)
        except ValueError:
            words = line.split()
        at, every, i = top, dict(top.options), 1
        while i < len(words):
            w = words[i]
            i += 1
            if w in ("|", "||", "&&", ";", ">", "<", "2>&1", "&", "--"):
                return
            if w.startswith("-") and len(w) > 1:
                word, _, given = w.partition("=")
                o = next((o for k, o in every.items() if word == k or word in o["also"]), None)
                if word in ("--help", "-h", "--version", "-V"):
                    continue
                if o is None:
                    bad.append(f"{where}: `{line.strip()}`: there is no option {word}")
                    return
                if o["takes"] and not given and "num_args = 0..=1" not in o["how"]:
                    i += 1
            elif at.below and re.fullmatch(r"[a-z][a-z-]*", w) and w != "help":
                if w not in at.below:
                    if not at.values:
                        bad.append(f"{where}: `{line.strip()}`: there is no command {w}")
                        return
                    continue
                at = at.below[w]
                every = {k: o for k, o in every.items() if o["global"]} | at.options

    def keys(got, want, path, where):
        for k, v in got.items():
            name = ".".join([*path, k])
            if want is None:
                return
            if k not in want and "*" not in want:
                bad.append(f"{where}: there is no setting {name}")
                continue
            if want is known.get("flags") and not k.startswith("plugin.") and k not in flags:
                bad.append(f"{where}: there is no feature {k}")
            below = want.get(k, want.get("*"))
            for x in v if isinstance(v, list) else [v]:
                if isinstance(x, dict):
                    keys(x, below, [*path, k], where)

    def exists(dotted, t=known):
        for part in dotted.split("."):
            if t is None:
                return True
            if part not in t and "*" not in t:
                return False
            t = t.get(part, t.get("*"))
        return True

    def somewhere(dotted, t=known):
        """`sandbox.read` below the name of a server, for one."""
        return exists(dotted, t) or any(somewhere(dotted, b) for b in t.values() if b)

    for f in files:
        text, where = f.read_text(), f.name
        for v in set(re.findall(r"STEWPOT_[A-Z0-9_]*[A-Z0-9]", text)) - variables:
            bad.append(f"{where}: there is no variable {v}")
        # A TOML block is part of config.toml unless a comment in front of it says of which file it is.
        for other, kind, body in re.findall(r"(?:^ *<!-- file: ([^>]*?) -->\n)?^ *```([a-z,]*)\n(.*?)^ *```", text, re.M | re.S):
            if kind == "toml":
                try:
                    want = known if not other else FILES[other] and names.settings(FILES[other])
                    keys(tomllib.loads(body), want, [], where)
                except tomllib.TOMLDecodeError as e:
                    bad.append(f"{where}: a block of settings cannot be read: {e}")
            if kind in ("sh", "bash", "console", "text", ""):
                for line in re.sub(r"\\\n\s*", " ", body).split("\n"):
                    if kind not in ("sh", "bash") and not line.lstrip().startswith("$ "):
                        continue
                    for m in re.finditer(r"(?:^|&& |\$ |\$\(|; |\| |exec -T stewpot |exec stewpot |--rm (?:-T )?)((?:\S*/)?stewpot) (?=\S)", line):
                        command(line[m.start(1):], where)
        for f in re.findall(r"--(?:enable|disable) ([\w.]+)", text) + [w.split("=")[0].strip() for m in re.findall(r'STEWPOT_FLAGS="?([^"`\n]+)', text) for w in m.split(",")]:
            if f not in flags and not f.startswith("plugin."):
                bad.append(f"{where}: there is no feature {f}")
        plain = re.sub(r"^ *```.*?^ *```", "", text, flags=re.M | re.S)
        for code in re.findall(r"(?<!`)`([^`\n]+)`(?!`)", plain):
            if code.startswith("stewpot "):
                command(code, where)
            elif (m := re.fullmatch(r'"?((?:tools|mcp|import|adapters|context)\.[a-z_]+)"?(?: = (?:true|false))?', code)) and m[1] not in flags and m[1] not in events and m[1] != "mcp.json":
                bad.append(f"{where}: there is no feature {m[1]}")
            elif (m := re.fullmatch(r"([a-z_]+)/([a-z_]+)", code)) and m[1] in groups and code not in called | OTHERS:
                bad.append(f"{where}: there is no method {code}")
            elif (m := re.fullmatch(r"\[+([a-z_]+(?:\.[a-z_]+)*)\]+", code)) and m[1].split(".")[0] in known and not somewhere(m[1]):
                bad.append(f"{where}: there is no setting {m[1]}")
            elif (m := re.fullmatch(r"([a-z_]+(?:\.[a-z_]+)+)(?: = .*)?", code)) and m[1].split(".")[0] in known and m[1] not in flags and m[1] not in events and not somewhere(m[1]):
                bad.append(f"{where}: there is no setting {m[1]}")
        # A table with a column of defaults says what the source has. Words are free there, the numbers are not.
        for table in re.findall(r"((?:^\|.*\n)+)", plain, re.M):
            head, _, *rows = [re.split(r"(?<!\\)\|", r.strip("|")) for r in table.splitlines()] + [[]]
            if head[-1].strip() != "Default":
                continue
            for row in filter(None, rows):
                keys_said = re.findall(r"`([a-z_.0-9]+)`", row[0])
                # `max_tokens` alone is in two parts of the settings, and says too little.
                named = [t[0] for t in names.settings_told() if len(keys_said) == 1 and "NAME" not in t[0] and f".{t[0]}".endswith(f".{keys_said[0]}")]
                for key in [k for k in named if len(named) == 1 and k in names.defaults()]:
                    said = re.sub(r"\b(two|three)\b", lambda m: {"two": "2", "three": "3"}[m[0].lower()], row[-1].replace(",", ""), flags=re.I)
                    if missing := set(re.findall(r"\d+", names.defaults()[key])) - set(re.findall(r"\d+", said)):
                        bad.append(f"{where}: the default of {key} is {names.defaults()[key]}, not {row[-1].strip()} ({', '.join(missing)})")
    source = (ROOT / "crates/stewpot-protocol/src/methods.rs").read_text()
    keyed = set(re.findall(r'"([a-z_/]+)"', re.search(r"pub const KEYED: &\[&str\] = &\[(.*?)\];", source, re.S)[1]))
    table = [r.split("|") for r in (ROOT / "docs/repeating-calls.md").read_text().splitlines() if r.startswith("| `")]
    said = {m for r in table if r[2].strip().startswith("Yes") for m in re.findall(r"`([a-z_]+/[a-z_]+)`", r[1])}
    bad += [f"docs/repeating-calls.md: {m} takes a key, or does not, other than the table says" for m in keyed ^ said]
    if bad:
        sys.exit("names that do not exist, or defaults that differ:\n  " + "\n  ".join(sorted(set(bad))))
    print(f"{len(files)} pages name only what exists")


def first_sentence(text):
    """What a page says about itself first, as plain text."""
    text = re.sub(r"<!--.*?-->|^#[^\n]*", "", text, flags=re.S | re.M).strip().split("\n\n")[0]
    if text.startswith("```"):
        return ""
    text = re.sub(r"\[([^\]]+)\]\([^)]*\)|[`*]", lambda m: m[1] or "", " ".join(text.split()))
    return re.split(r"(?<=[.:?]) (?=[A-Z])|(?<=\.) (?=[a-z])", text)[0].rstrip(":")


def name_neighbours(book, titles):
    """The links to the page before and after say where they lead, and not only show an arrow."""
    for f in book.glob("*.html"):
        def link(m):
            to = re.search(r'href="([a-z0-9-]+)\.html"', m[0])[1]
            said = f"<small>{'Next' if 'mobile-nav-chapters next' in m[0] else 'Previous'}</small> {html.escape(titles[to])}"
            return re.sub(r"<span class=.?fa-svg.*?</span>", said, re.sub(r' (?:title|aria-label)="[^"]*"', "", m[0]), flags=re.S)
        f.write_text(re.sub(r'<a [^>]*class="mobile-nav-chapters.*?</a>', link, f.read_text(), flags=re.S))


def contents(text):
    """The list of the headings, for wide windows, where it stands beside the text. It is put into the finished page, or
    the search would find its words too."""
    found = [(html.escape(re.sub("[`*]", "", l[3:].strip()), quote=False), anchor) for l, anchor in anchors(text) if l.startswith("## ")]
    if len(found) < 2:
        return ""
    items = "".join(f'<li><a href="#{anchor}">{title}</a></li>' for title, anchor in found)
    return f'<nav class="contents" aria-label="On this page"><p>On this page</p><ul>{items}</ul></nav>'


def main():
    check_capabilities()
    docs = ROOT / "docs"
    every = [page for _, items in PAGES for i in items for page in (i.pages if isinstance(i, Section) else [i])]
    shown = {src for src, _ in every} - set(GENERATED)
    there = {f.name for f in docs.glob("*.md")}
    if (wrong := there ^ (shown | REPOSITORY_ONLY)) or (wrong := shown & REPOSITORY_ONLY):
        sys.exit(f"site/build.py: each file of docs/ is in PAGES or in REPOSITORY_ONLY, and this is not so for {', '.join(sorted(wrong))}")
    titles = {f"docs/{src}": title for src, title in every}
    check_names([docs / src for src in sorted(shown)] + [ROOT / "README.md", ROOT / "site/index.md"])
    made_here = {f"docs/{name}": make() for name, make in GENERATED.items()}

    @functools.cache
    def headings(path):
        return headings_of(made_here[path] if path in made_here else (ROOT / path).read_text())

    def fix_links(text, source, site=True):
        base = str(pathlib.PurePosixPath(source).parent)

        def link(m):
            label, target = m[1], m[2]
            if re.match(r"[a-z]+:", target):
                return m[0]
            path, _, anchor = target.partition("#")
            if path.endswith(".html") and source == "site/index.md":
                path = path.removesuffix(".html") + ".md"
            full = source if not path else str(((ROOT / ("docs" if source == "site/index.md" else base) / path).resolve()).relative_to(ROOT))
            if full not in made_here and not (ROOT / full).exists():
                sys.exit(f"{source}: {target} does not exist")
            if anchor and full.endswith(".md") and anchor not in headings(full):
                sys.exit(f"{source}: there is no heading for {target}")
            if not path or not site:
                return m[0]
            if full in titles:
                return f"[{label}]({pathlib.PurePosixPath(full).name}{'#' + anchor if anchor else ''})"
            return f"[{label}]({REPO}{full}{'#' + anchor if anchor else ''})"

        return outside_code(text, lambda l: re.sub(r"\[([^\]]+)\]\(([^)\s]+)\)", link, l))

    for f in [docs / n for n in sorted(REPOSITORY_ONLY & there)] + sorted((docs / "adr").glob("*.md")) + [ROOT / "README.md", ROOT / "SECURITY.md"]:
        fix_links(f.read_text(), str(f.relative_to(ROOT)), site=False)

    shutil.rmtree(OUT, ignore_errors=True)
    src_dir = OUT / "src"
    src_dir.mkdir(parents=True)

    labels, beside = dict(every), {}

    def write(src):
        """Write the page as it is on the site, and return its first sentence."""
        text = fix_links(made_here[f"docs/{src}"] if src in GENERATED else (docs / src).read_text(), f"docs/{src}")
        text = re.sub(r"^ *<!-- .*-->\n", "", text, flags=re.M)
        # A quote that begins with Warning or Caution gets a colour of its own.
        text = re.sub(r"^((?:> ?.*\n)+)", lambda m: m[0] if not (k := re.match(r"> \*\*(Warning|Caution)", m[0])) else f'<div class="{k[1].lower()}-box">\n\n' + m[0] + "\n</div>\n", text, flags=re.M)
        text = without_ids(text) if src == "sdk-reference.md" else text
        inside = sorted(set(re.findall(r"\b(?:" + "|".join(prefixes()) + r")-\d+\b|`[a-z0-9-]+::[a-z0-9_]{12,}`", text)))
        if inside:
            sys.exit(f"docs/{src}: requirements and tests are nothing for readers of the site: {', '.join(inside)}")
        if src == "sdk-reference.md":
            text = re.sub(r"^# .*", f"# {labels[src]}", text, count=1, flags=re.M)
        # The page of a section shows the first sentence, and the title is what the sidebar says.
        title, first = re.search(r"^# (.*)", text, re.M)[1], first_sentence(text)
        if not title.lower().startswith(labels[src].lower()):
            sys.exit(f"docs/{src}: the title {title!r} does not begin with its label {labels[src]!r}")
        if not first.endswith(".") or len(first) > 140 or re.match(r"(This|The) page\b", first):
            sys.exit(f"docs/{src}: a page begins with one sentence of at most 140 characters that says what the thing is, not with {first!r}")
        (src_dir / src).write_text(text)
        beside[src] = contents(text)
        return first

    summary = ["# Summary", "", "[Overview](index.md)", ""]
    for part, items in PAGES:
        summary += [f"# {part}", ""]
        for i in items:
            if not isinstance(i, Section):
                write(i[0])
                summary.append(f"- [{i[1]}]({i[0]})")
                continue
            listed = "".join(f"<dt><a href=\"{src.removesuffix('.md')}.html\">{title}</a></dt>\n<dd>{html.escape(write(src), quote=False)}</dd>\n" for src, title in i.pages)
            if (src_dir / f"about-{i.name}.md").exists():
                sys.exit(f"site/build.py: two pages are called about-{i.name}")
            (src_dir / f"about-{i.name}.md").write_text(f"# {i.title}\n\n{i.about}\n\n<dl class=\"does\">\n{listed}</dl>\n")
            summary += [f"- [{i.title}](about-{i.name}.md)"] + [f"  - [{title}]({src})" for src, title in i.pages]
        summary.append("")
    (src_dir / "SUMMARY.md").write_text("\n".join(summary))
    index = (ROOT / "site" / "index.md").read_text()
    (src_dir / "index.md").write_text(fix_links(index, "site/index.md"))
    shutil.copy(ROOT / "assets" / "stewpot-mark.svg", src_dir / "mark.svg")
    (OUT / "theme").mkdir()
    shutil.copy(ROOT / "assets" / "stewpot-mark.svg", OUT / "theme" / "favicon.svg")
    shutil.copy(ROOT / "site" / "stewpot.css", OUT / "stewpot.css")
    moved = "\n[output.html.redirect]\n" + "".join(f'"/{old}" = "{new}"\n' for old, new in MOVED.items())
    (OUT / "book.toml").write_text((ROOT / "site" / "book.toml").read_text() + moved)
    if "--check" in sys.argv:
        return
    subprocess.run(["mdbook", "build", str(OUT)], check=True)
    for src, nav in beside.items():
        f = OUT / "book" / f"{src.removesuffix('.md')}.html"
        f.write_text(f.read_text().replace("<main>", f"<main>\n{nav}", 1))
    name_neighbours(OUT / "book", {"index": "Overview", **{src.removesuffix(".md"): title for src, title in every}, **{f"about-{i.name}": i.title for _, items in PAGES for i in items if isinstance(i, Section)}})
    check_links(OUT / "book")
    if "--serve" in sys.argv:
        subprocess.run([sys.executable, "-m", "http.server", "3000", "--bind", "127.0.0.1", "-d", str(OUT / "book")])


@functools.cache
def prefixes():
    """The letters that IDs of requirements begin with."""
    text = (ROOT / "docs/requirements.md").read_text() + (ROOT / "docs/cloud-capabilities.md").read_text()
    return sorted(set(re.findall(r"^\|\s*([A-Z]+)-\d+", text, re.M)))


def check_links(book):
    class Page(html.parser.HTMLParser):
        def __init__(self):
            super().__init__()
            self.ids, self.links = set(), []

        def handle_starttag(self, tag, attrs):
            a = dict(attrs)
            if a.get("id"):
                self.ids.add(a["id"])
            for k in ("href", "src"):
                if a.get(k):
                    self.links.append(a[k])

    pages = {}
    for f in book.glob("*.html"):
        pages[f.name] = Page()
        pages[f.name].feed(f.read_text())
    bad = []
    for name, p in pages.items():
        if name in ("404.html", "toc.html"):
            continue
        for link in p.links:
            if re.match(r"[a-z]+:|//", link):
                continue
            path, _, anchor = link.partition("#")
            path = path or name
            if not (book / path).exists() or (anchor and path in pages and anchor not in pages[path].ids):
                bad.append(f"{name}: {link}")
    if bad:
        sys.exit("broken links:\n  " + "\n  ".join(sorted(set(bad))))
    print(f"{len(pages)} pages, no broken links")


if __name__ == "__main__":
    main()
