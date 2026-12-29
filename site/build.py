#!/usr/bin/env python3
"""Build the documentation site from README.md and docs/, so that nothing is written twice.

    site/build.py            build into target/site/book, and check every link inside the site
    site/build.py --serve    then show it on http://127.0.0.1:3000
    site/build.py --check    only check docs/capabilities.md and links to files and headings, without mdbook

Needs mdbook. A new file in docs/ appears by itself; give it a place in PAGES to choose where.
"""
import collections
import functools
import html.parser
import pathlib
import re
import shutil
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "target" / "site"
REPO = "https://github.com/abhirathore2006/stewpot/blob/main/"

# Page, title, and where it comes from: a section of the README ("# Title") or a file.
PAGES = [
    ("Start", [
        ("quick-start.md", "Quick start", "# Quick start"),
        ("install.md", "Installing and updating", "docs/install.md"),
        ("terminal.md", "The terminal interface", "# The terminal interface"),
        ("auto-mode.md", "Auto mode", "# Auto mode"),
        ("safety.md", "Safety model", "# Safety model"),
    ]),
    ("Agents that keep working", [
        ("agents.md", "Named agents and lead agents", "# Named agents and lead agents"),
        ("notifications.md", "Notifications and schedules", "docs/notifications.md"),
        ("webhooks.md", "Incoming webhooks", "docs/webhooks.md"),
        ("artifacts.md", "Artifacts", "# Artifacts"),
        ("memory.md", "Memory", "# What it remembers"),
    ]),
    ("From anywhere", [
        ("web-app.md", "The web app", "# The web app"),
        ("web.md", "The web app in detail", "docs/web.md"),
        ("commands.md", "Commands of your own", "docs/commands.md"),
        ("themes.md", "Themes of your own", "docs/themes.md"),
        ("desktop.md", "The desktop app", "docs/desktop.md"),
        ("remote.md", "From another computer", "# From another computer"),
        ("deploy.md", "On a server", "docs/deploy.md"),
    ]),
    ("Connect", [
        ("sdks.md", "SDKs", "# SDKs"),
        ("sdks-in-detail.md", "SDKs in detail", "docs/sdks.md"),
        ("sdk-reference.md", "SDK reference", "docs/sdk-reference.md"),
        ("mcp.md", "MCP servers", "docs/mcp.md"),
        ("external-agents.md", "External agents", "docs/external-agents.md"),
        ("mcp-server.md", "Stewpot as an MCP server", "docs/mcp-server.md"),
        ("command-tools.md", "Tools made of a command", "docs/command-tools.md"),
        ("hooks-and-plugins.md", "Hooks and plugins", "docs/hooks-and-plugins.md"),
        ("extensions.md", "Extending Stewpot: the design", "docs/extensions.md"),
        ("credentials.md", "Credentials", "docs/credentials.md"),
        ("telemetry.md", "Telemetry", "docs/telemetry.md"),
    ]),
    ("Reference", [
        ("settings.md", "Settings", "docs/settings.md"),
        ("network.md", "Network control", "docs/network.md"),
        ("kept.md", "Where things are kept", "# Where things are kept, and resuming"),
        ("rewind.md", "Rewind and shared folders", "docs/rewind.md"),
        ("copies.md", "Own copies", "docs/copies.md"),
        ("sandbox.md", "A sandbox of your own", "docs/sandbox.md"),
        ("snapshots.md", "Snapshots", "docs/snapshots.md"),
        ("attempts.md", "Several attempts", "docs/attempts.md"),
        ("work-board.md", "The work board", "docs/work-board.md"),
        ("review.md", "Review of changes", "docs/review.md"),
        ("usage.md", "Usage, context and inbox", "docs/usage.md"),
        ("untrusted-content.md", "Untrusted content", "docs/untrusted-content.md"),
        ("checks.md", "Project checks", "docs/checks.md"),
        ("language-servers.md", "Language servers", "docs/language-servers.md"),
        ("attachments.md", "Pictures and PDFs", "docs/attachments.md"),
        ("dictation.md", "Dictation", "docs/dictation.md"),
        ("guardrails.md", "Guardrails", "docs/guardrails.md"),
        ("masking.md", "Hiding sensitive information", "docs/masking.md"),
        ("replay.md", "Replay with changes", "docs/replay.md"),
        ("evaluation.md", "Measuring agents", "docs/evaluation.md"),
        ("storage.md", "Postgres and S3", "docs/storage.md"),
        ("standards.md", "Standards", "docs/standards.md"),
        ("threat-model.md", "Threat model", "docs/threat-model.md"),
        ("release-notes.md", "Release notes", "docs/release-notes.md"),
        ("status.md", "What is built", "# Status"),
        ("capabilities.md", "What is built, one by one", "docs/capabilities.md"),
        ("cloud-capabilities.md", "Cloud capabilities", "docs/cloud-capabilities.md"),
        ("developer-experience.md", "Developer experience", "docs/developer-experience.md"),
        ("requirements.md", "Requirements", "docs/requirements.md"),
        ("publishing.md", "Publishing a release", "docs/publishing.md"),
        ("development.md", "Development", "# Development"),
    ]),
]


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


def readme_sections():
    sections, name, fence = {}, None, False
    for line in (ROOT / "README.md").read_text().split("\n"):
        if line.startswith("```"):
            fence = not fence
        if not fence and line.startswith("## "):
            name = line[3:].strip()
            sections[name] = []
        elif name:
            sections[name].append(line)
    return {k: "\n".join(v).strip() + "\n" for k, v in sections.items()}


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


def main():
    check_capabilities()
    pages = [(part, list(items)) for part, items in PAGES]
    known = {src for _, items in pages for _, _, src in items}
    for f in sorted((ROOT / "docs").glob("*.md")):
        src = f"docs/{f.name}"
        if src not in known:
            title = re.search(r"^# (.+)$", f.read_text(), re.M)
            pages[-1][1].insert(-1, (f.name, title.group(1) if title else f.stem, src))
    sections = readme_sections()
    every = [item for _, items in pages for item in items]
    titles = {src: title for _, title, src in every}
    place = {src: page for page, _, src in every}
    # Where a "#heading" of the README went.
    anchors = {}
    for page, _, src in every:
        if src.startswith("# "):
            body = sections[src[2:]]
            anchors[slug(src[2:])] = page
            for h in re.findall(r"^###+ (.+)$", body, re.M):
                anchors[slug(h)] = f"{page}#{slug(h)}"

    @functools.cache
    def headings(src):
        """What a link may name after its `#`: a second heading of the same name has `-1` after it."""
        found = []
        outside_code((ROOT / src).read_text(), lambda l: (found.append(slug(re.sub(r"\]\([^)]*\)", "", l.lstrip("#")))) if re.match(r"#+ ", l) else None, l)[1])
        return {f"{s}-{found[:n].count(s)}" if s in found[:n] else s for n, s in enumerate(found)}

    def fix_links(text, base, source):
        references = dict(re.findall(r"^\[([^\]]+)\]:\s*(\S+)$", (ROOT / "README.md").read_text(), re.M)) if base == "" else {}

        def link(m):
            label, target = m.group(1), m.group(2)
            if re.match(r"[a-z]+:", target):
                return m.group(0)
            path, _, anchor = target.partition("#")
            here = f"{base}/{path}" if base else path
            if anchor and (not path or path.endswith(".md")) and (ROOT / here).exists() and anchor not in headings(here if path else source):
                sys.exit(f"{source}: there is no heading for {target}")
            if not path:
                return f"[{label}]({anchors.get(anchor, '#' + anchor)})" if base == "" else m.group(0)
            full = str(pathlib.PurePosixPath(base, path)) if base else path
            full = str((ROOT / full).resolve().relative_to(ROOT))
            if full in place:
                shown = titles[full] if label.strip("`") in (path, full) else label
                return f"[{shown}]({place[full]}{'#' + anchor if anchor else ''})"
            if not (ROOT / full).exists():
                sys.exit(f"{base or 'README.md'}: {target} does not exist")
            return f"[{label}]({REPO}{full}{'#' + anchor if anchor else ''})"

        text = outside_code(text, lambda l: re.sub(r"\[([^\]]+)\]\(([^)\s]+)\)", link, l))
        for name, url in references.items():
            if f"[{name}]" in text and f"\n[{name}]:" not in text:
                text += f"\n[{name}]: {url}\n"
        return text

    shutil.rmtree(OUT, ignore_errors=True)
    src_dir = OUT / "src"
    src_dir.mkdir(parents=True)
    summary = ["# Summary", "", "[Stewpot](index.md)", ""]
    for part, items in pages:
        summary += [f"# {part}", ""]
        for page, title, src in items:
            if src.startswith("# "):
                body = outside_code(sections[src[2:]], lambda l: l[1:] if l.startswith("###") else l)
                text = f"# {title}\n\n" + fix_links(body, "", "README.md")
            else:
                text = fix_links((ROOT / src).read_text(), "docs", src)
            (src_dir / page).write_text(text)
            summary.append(f"- [{title}]({page})")
        summary.append("")
    (src_dir / "SUMMARY.md").write_text("\n".join(summary))
    shutil.copy(ROOT / "site" / "index.md", src_dir / "index.md")
    shutil.copy(ROOT / "assets" / "stewpot-mark.svg", src_dir / "mark.svg")
    (OUT / "theme").mkdir()
    shutil.copy(ROOT / "assets" / "stewpot-mark.svg", OUT / "theme" / "favicon.svg")
    for f in ("book.toml", "stewpot.css"):
        shutil.copy(ROOT / "site" / f, OUT / f)
    if "--check" in sys.argv:
        return
    subprocess.run(["mdbook", "build", str(OUT)], check=True)
    check_links(OUT / "book")
    if "--serve" in sys.argv:
        subprocess.run([sys.executable, "-m", "http.server", "3000", "--bind", "127.0.0.1", "-d", str(OUT / "book")])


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
