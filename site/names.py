"""The names that pages may use: commands and options, settings, and methods. They are read from the source, so nothing has to be built."""
import functools
import json
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parent.parent


def kebab(name):
    return re.sub(r"(?<!^)(?=[A-Z])", "-", name).lower().replace("_", "-")


def parts(text):
    """Split at the commas of the top level. Strings, comments and brackets keep theirs."""
    out, start, deep, i = [], 0, 0, 0
    while i < len(text):
        if text.startswith("//", i):
            i = text.find("\n", i) if "\n" in text[i:] else len(text)
            continue
        c = text[i]
        if c == '"':
            i += 1
            while text[i] != '"':
                i += 2 if text[i] == "\\" else 1
        elif c == "'" and re.match(r"'(\\.|[^\\])'", text[i:]):
            i += len(re.match(r"'(\\.|[^\\])'", text[i:]).group(0)) - 1
        elif c in "([{<":
            deep += 1
        elif c in ")]}" or c == ">" and text[i - 1] not in "-=":
            deep -= 1
        elif c == "," and deep == 0:
            out.append(text[start:i])
            start = i + 1
        i += 1
    return [p for p in out + [text[start:]] if p.strip()]


def block(text, at):
    """What is between the bracket at `at` and the one that closes it."""
    deep, i = 0, at
    while True:
        if text.startswith("//", i):
            i = text.index("\n", i)
        elif text[i] == '"':
            i += 1
            while text[i] != '"':
                i += 2 if text[i] == "\\" else 1
        elif text[i] in "{(":
            deep += 1
        elif text[i] in "})":
            deep -= 1
            if deep == 0:
                return text[at + 1:i]
        i += 1


def items(body):
    """Each field or variant: its comment, its attributes, and the rest."""
    for part in parts(body):
        about = [m.strip() for m in re.findall(r"^\s*///(.*)$", part, re.M)]
        code = re.sub(r"^\s*//.*$", "", part, flags=re.M)
        attributes = []
        while (m := re.match(r"\s*#\[", code)):
            deep, i, quoted = 1, m.end(), False
            while deep:
                c = code[i]
                if c == '"' and code[i - 1] != "\\":
                    quoted = not quoted
                deep += 0 if quoted else (c == "[") - (c == "]")
                i += 1
            attributes.append(code[m.end():i - 1])
            code = code[i:]
        yield "\n".join(about), " ".join(attributes), re.sub(r"^pub(\([a-z]+\))? ", "", code.strip())


@functools.cache
def types(folder):
    """Every struct and enum below a folder, by name and by module::name."""
    found = {}
    for f in sorted((ROOT / folder).rglob("*.rs")):
        text = f.read_text()
        for m in re.finditer(r"^((?:[ \t]*#\[[^\n]*\n|[ \t]*//[^\n]*\n)*)(?:pub(?:\([a-z]+\))? )?(struct|enum) (\w+)(?:<[^>]*>)? \{", text, re.M):
            what = {"kind": m[2], "attributes": m[1], "items": list(items(block(text, m.end() - 1))), "file": f}
            found.setdefault(m[3], what)
            found[f"{f.stem}::{m[3]}"] = what
        for m in re.finditer(r"^pub type (\w+) = ([^;]+);", text, re.M):
            found.setdefault(m[1], {"kind": "alias", "attributes": "", "items": [("", "", m[2])], "file": f})
    return found


class Command:
    def __init__(self, name, about):
        self.name, self.about, self.below, self.options, self.values = name, about, {}, {}, []
        self.hidden = False


def choices(kind, how, home):
    """The words that an option takes, when it takes only some."""
    kind = re.sub(r"^(?:Option|Vec)<(.*)>$", r"\1", kind)
    if "value_enum" not in how and "Mode" not in kind:
        return []
    known = types("crates/stewpot-cli/src")
    t = known.get("::".join(kind.split("::")[-2:]) if "::" in kind else f"{home}::{kind}") or known.get(kind.split("::")[-1])
    if t and t["kind"] == "enum":
        named = [(re.search(r'\bname = "([^"]+)"', how), code) for _, how, code in t["items"]]
        return [m[1] if m else kebab(re.match(r"\w+", code)[0]) for m, code in named]
    return ["plan", "manual", "auto", "dangerous"] if kind.split("::")[-1] == "Mode" else []


def commands():
    """`stewpot` with all that is below it, as the definitions for clap say."""
    known = types("crates/stewpot-cli/src")

    def fill(cmd, fields, home):
        for about, how, code in fields:
            name, _, kind = code.partition(":")
            name, kind = name.strip(), kind.strip()
            inner = re.sub(r"^Option<(.*)>$", r"\1", kind)
            if "subcommand" in how:
                variants(cmd, inner, home)
            elif "flatten" in how:
                t = find(inner, home)
                fill(cmd, t["items"], t["file"].stem)
            elif re.search(r"\b(long|short)\b", how):
                long = re.search(r'\blong = "([^"]+)"', how)
                word = "--" + (long[1] if long else name.replace("_", "-")) if "long" in how else None
                short = re.search(r"\bshort = '(.)'", how)
                also = [f"-{short[1] if short else name[0]}"] if "short" in how else []
                also += ["--" + a for a in re.findall(r'\balias(?:es)? = "([^"]+)"', how)]
                also += ["--" + a for m in re.findall(r"\baliases = \[([^\]]+)\]", how) for a in re.findall(r'"([^"]+)"', m)]
                takes = inner != "bool"
                cmd.options[word or also[0]] = {"about": about, "also": also, "takes": takes, "global": "global = true" in how, "how": how, "type": kind, "name": name, "choices": choices(kind, how, home)}
            else:
                cmd.values.append({"name": name, "about": about, "type": kind, "how": how, "choices": choices(kind, how, home)})

    def find(kind, home):
        kind = re.sub(r"^Box<(.*)>$", r"\1", kind)
        return known.get("::".join(kind.split("::")[-2:]) if "::" in kind else f"{home}::{kind}") or known[kind.split("::")[-1]]

    def variants(cmd, kind, home):
        t = find(kind, home if "::" in kind else home)
        home = t["file"].stem
        for about, how, code in t["items"]:
            m = re.match(r"(\w+)\s*([({]?)", code)
            named = re.search(r'\bname = "([^"]+)"', how)
            c = Command(named[1] if named else kebab(m[1]), about)
            c.hidden = "hide = true" in how
            for a in re.findall(r'alias = "([^"]+)"', how):
                cmd.below[a] = c
            cmd.below[c.name] = c
            if m[2] == "{":
                fill(c, items(block(code, m.end() - 1)), home)
            elif m[2] == "(":
                inner = block(code, m.end() - 1).strip()
                if re.search(r"\bsubcommand\b", how):
                    variants(c, inner, home)
                else:
                    x = find(inner, home)
                    fill(c, x["items"], x["file"].stem)

    top = Command("stewpot", "")
    fill(top, known["main::Cli"]["items"], "main")
    return top


def settings(of="config::ConfigFile"):
    """What config.toml, or the file of another type, may hold: a tree of tables. A type that this cannot look into is `None`."""
    known = dict(types("crates/stewpot-protocol/src"))
    known.update(types("crates/stewpot-core/src"))

    def look(kind, home=""):
        kind = kind.strip().rstrip(",")
        kind = re.sub(r"^(Option|Vec|Box)<(.*)>$", r"\2", kind)
        if kind.startswith(("Option<", "Vec<", "Box<")):
            return look(kind, home)
        if (m := re.match(r"(?:BTreeMap|HashMap|IndexMap)<String, (.*)>$", kind)):
            return {"*": look(m[1], home)}
        t = known.get(f"{home}::{kind}") or known.get("::".join(kind.split("::")[-2:])) or known.get(kind.split("::")[-1])
        if t and t["kind"] == "alias":
            return look(t["items"][0][2], t["file"].stem)
        tag = t and re.search(r'\btag = "([^"]+)"', t["attributes"])
        if tag:
            fields = {tag[1]: None}
            for _, _, code in t["items"]:
                if "{" in code:
                    fields.update(table({**t, "items": items(block(code, code.index("{")))}))
            return fields
        return table(t) if t and t["kind"] == "struct" else None

    def table(t):
        out, home = {}, t["file"].stem
        for _, how, code in t["items"]:
            name, _, kind = code.partition(":")
            if re.search(r"\bskip\b(?!_)", how):
                continue
            if "flatten" in how:
                out.update(look(kind, home) or {})
                continue
            renamed = re.search(r'\brename = "([^"]+)"', how)
            for n in [renamed[1] if renamed else name.strip().removeprefix("r#")] + re.findall(r'\balias = "([^"]+)"', how):
                out[n] = look(kind, home)
        return out

    return table(known[of])


def spoken(words):
    """What serde writes for the variants of an enum, or `None` when they hold something."""
    case = re.search(r'rename_all = "(\w+)"', words["attributes"])
    out = []
    for _, how, code in words["items"]:
        if re.search(r"[({]", code):
            return None
        name, renamed = code.split("=")[0].strip(), re.search(r'\brename = "([^"]+)"', how)
        out.append(renamed[1] if renamed else kebab(name).replace("-", "_") if case and case[1] == "snake_case" else kebab(name) if case and case[1] == "kebab-case" else name.lower() if case else name)
    return out


def settings_told():
    """Each setting with its kind and what its comment says, in the order of the source: (dotted name, kind, about)."""
    known = dict(types("crates/stewpot-protocol/src"))
    known.update(types("crates/stewpot-core/src"))

    def find(kind, home):
        return known.get(f"{home}::{kind}") or known.get("::".join(kind.split("::")[-2:])) or known.get(kind.split("::")[-1])

    def look(path, kind, about, home, many=False):
        kind = kind.strip().rstrip(",")
        if (m := re.match(r"(Option|Box|Vec)<(.*)>$", kind)):
            yield from look(path, m[2], about, home, many or m[1] == "Vec")
        elif (m := re.match(r"(?:BTreeMap|HashMap)<String, (.*)>$", kind)):
            yield from look(f"{path}.NAME", m[1], about, home)
        elif (t := find(kind, home)) and t["kind"] == "alias":
            yield from look(path, t["items"][0][2], about, t["file"].stem, many)
        elif t and t["kind"] == "struct":
            yield path, "tables" if many else "table", about
            yield from table(path, t)
        elif t and (words := spoken(t)):
            yield path, ("list of " if many else "") + ", ".join(f"`{w}`" for w in words), about
        elif t and (tag := re.search(r'\btag = "([^"]+)"', t["attributes"])):
            yield path, "tables" if many else "table", about
        else:
            word = {"bool": "true or false", "String": "text", "PathBuf": "path", "f64": "number"}.get(kind) or ("number" if re.fullmatch(r"(std::num::NonZero)?[UIui]\d+", kind) else "text" if t else "any value")
            yield path, f"list of {word}" if many else word, about

    def table(path, t):
        for about, how, code in t["items"]:
            name, _, kind = code.partition(":")
            name = name.strip().removeprefix("r#")
            if re.search(r"\bskip\b(?!_)", how):
                continue
            renamed = re.search(r'\brename = "([^"]+)"', how)
            name = renamed[1] if renamed else name
            if "flatten" in how:
                f = find(kind.strip(), t["file"].stem)
                if f and f["kind"] == "struct":
                    yield from table(path, f)
                    continue
                name = "NAME"
                kind = re.sub(r"^BTreeMap<String, (.*)>$", r"\1", kind.strip()) if "BTreeMap" in kind else kind
                if f and f["kind"] == "enum":
                    continue
            yield from look(f"{path}.{name}" if path else name, kind, about.split("\n"), t["file"].stem)

    return list(table("", known["config::ConfigFile"]))


def administrator():
    """What an administrator can do with a setting: its name, and Plain, Ordered or Always."""
    text = (ROOT / "crates/stewpot-core/src/admin.rs").read_text()
    return re.findall(r'\("([a-z_.]+)", Kind::(\w+)\)', text[text.index("pub const SETTINGS"):])


def methods():
    schema = json.loads((ROOT / "schema/stewpot.schema.json").read_text())
    return set(schema["methods"]) | set(schema["notifications"]), set(schema["eventTypes"]), {f["name"]: f for f in schema["flags"]}


if __name__ == "__main__":
    def show(c, path):
        print(" ".join(path), "|", " ".join(sorted(o for o in c.options)), "|", " ".join(v["name"] for v in c.values))
        for n, b in c.below.items():
            if n == b.name:
                show(b, path + [n])

    def keys(t, at):
        for k, v in t.items():
            print(".".join(at + [k]))
            if v:
                keys(v, at + [k])

    show(commands(), ["stewpot"])
    keys(settings(), [])


CORE = "crates/stewpot-core/src/"
# Where the source has a default: the file, and what stands around it. What is between is the default, as the page says it.
WHERE = {
    "mode": (CORE + "dispatch.rs", r"p\.mode\.unwrap_or\(Mode::(\w+)\)", "`{}`"),
    "after_untrusted": ("crates/stewpot-protocol/src/types.rs", r"enum AfterUntrusted \{[^}]*#\[default\]\s+(\w+)", "`{}`"),
    "budgets.max_steps_per_turn": (CORE + "agent.rs", r"DEFAULT_MAX_STEPS: u32 = ([\d_]+);", "{}"),
    "compact_at": (CORE + "agent.rs", r"COMPACT_AT: u64 = ([\d_]+);", "{}"),
    "limits.processes": (CORE + "limits.rs", r"\(cores \* (\d+)\)\.max\((\d+)\)\.min\(sys::user_processes\(\)\.map_or\(OFF, \|n\| \(n / 2\)", "{1}, or {0} for each core if that is more; at most half of what the system allows"),
    "limits.cpu": (CORE + "limits.rs", r"cpu: Some\(cores \* (\d+) \* 3600\)", "{} hours for each core"),
    "limits.memory": (CORE + "limits.rs", r"\(total / 4 \* 3\)\.max\(total\.min\((\d+) \* GB\)\)", "Three quarters of the memory; below 10.7 GB all of it, up to {} GB"),
    "limits.time": (CORE + "limits.rs", r"const TIME: u64 = (\d+);", lambda secs: f"{int(secs) // 60} minutes"),
    "limits.subagents": (CORE + "subagent.rs", r"const USUAL: u32 = (\d+);", "{}"),
    "limits.subagent_depth": (CORE + "subagent.rs", r"const USUAL_DEPTH: usize = (\d+);", "{}"),
    "guardrails.max_tokens": (CORE + "guardrails.rs", r"DEFAULT_TOKENS: u64 = ([\d_]+);", "{}"),
    "masking.patterns.action": (CORE + "masking.rs", r"placed\(action\.unwrap_or\(MaskAction::(\w+)\)", "`{}`"),
    "tools.NAME.capabilities.effect": (CORE + "declarative.rs", r"effect: c\.effect\.unwrap_or\(Effect::(\w+)\)", "`{}`"),
    "storage.scratch_retention_days": (CORE + "engine.rs", r"scratch_retention: std::time::Duration::from_secs\((\d+) \* 24 \* 3600\)", "{}"),
    "storage.sessions_retention_days": (CORE + "engine.rs", r"sessions_retention: None()", "Never"),
    "storage.scratch_max": (CORE + "scratch.rs", r"Limits \{ bytes: Some\((\d+) << 30\)", '`"{} GB"`'),
    "storage.scratch_max_files": (CORE + "scratch.rs", r"Limits \{ bytes: Some\(\d+ << 30\), files: Some\(([\d_]+)\)", "{}"),
    "storage.scratch_total_max": (CORE + "scratch.rs", r"Limits \{ bytes: Some\(\d+ << 30\), files: [^,]+, total: Some\((\d+) << 30\)", '`"{} GB"`'),
    "storage.postgres.port": ("crates/stewpot-storage/src/postgres.rs", r"at\.port\.unwrap_or\((\d+)\)", "{}"),
    "storage.postgres.schema": ("crates/stewpot-storage/src/postgres.rs", r'at\.schema\.clone\(\)\.unwrap_or_else\(\|\| "([^"]+)"', "`{}`"),
    "storage.s3.region": ("crates/stewpot-storage/src/s3.rs", r'at\.region\.clone\(\)\.unwrap_or_else\(\|\| "([^"]+)"', "`{}`"),
    "storage.s3.prefix": ("crates/stewpot-storage/src/s3.rs", r'at\.prefix\.clone\(\)\.unwrap_or_else\(\|\| "([^"]+)"', "`{}`"),
    "telemetry.signals": ("crates/stewpot-server/src/otlp.rs", r"USUAL: \[Signal; 2\] = \[Signal::(\w+), Signal::(\w+)\]", "`{}`, `{}`"),
    "telemetry.encoding": (CORE + "config.rs", r"enum Encoding \{[^}]*#\[default\]\s+(\w+)", "`{}`"),
}


@functools.cache
def defaults():
    """The defaults that the source has as a value. Whoever moves one gets told to correct its place here."""
    out = {}
    for key, (file, pattern, said) in WHERE.items():
        found = re.findall(pattern, (ROOT / file).read_text())
        if len(found) != 1:
            raise SystemExit(f"site/names.py: the default of {key} is no longer where WHERE says, in {file}")
        values = [v.replace("_", "").lower() for v in (found[0] if isinstance(found[0], tuple) else (found[0],))]
        out[key] = (said if callable(said) else said.format)(*values)
    return out
