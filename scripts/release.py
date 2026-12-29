#!/usr/bin/env python3
"""Put a release together. Nothing here publishes anything; see docs/publishing.md.

    scripts/release.py archive <stewpot> <target> <folder>   one archive, with licences and a bill of materials
    scripts/release.py finish <folder>                       SHA256SUMS and a Homebrew formula for all archives there
    scripts/release.py check                                 the licences, for every target: may all this be shipped? And that
                                                             each crate to publish has all it needs in its own folder

The archive is the same, byte for byte, whenever the program in it is. The bill of materials is CycloneDX JSON.
Needs cargo, git and Python 3.11.
"""
import gzip
import hashlib
import io
import json
import pathlib
import re
import subprocess
import sys
import tarfile
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
REPO = "https://github.com/abhirathore2006/stewpot"
TARGETS = ["aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
# Licences that allow shipping in a program under Apache 2.0, given their text or, for MPL, a pointer to the source.
FINE = {"MIT", "Apache-2.0", "ISC", "BSD-2-Clause", "BSD-3-Clause", "Zlib", "Unicode-3.0", "BSL-1.0", "Unlicense",
        "CDLA-Permissive-2.0", "MPL-2.0", "0BSD", "CC0-1.0", "Apache-2.0 WITH LLVM-exception"}
TEXT = re.compile(r"(licen[sc]e|copying|notice|unlicense|copyright)", re.I)
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the Software without restriction, including without limitation the
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit
persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""
MIT_IS = "fe2a9817987f862eaced948f0468c7f51d2fedfc48c5c505b246a49a3870e9a5"


def out(*command):
    return subprocess.run(command, cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout


def version():
    return tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]


def shipped(target):
    """Every crate that may end up in the program: not what only builds or tests it. The features are those of the
    whole workspace, so there may be one too many here, but none too few."""
    meta = json.loads(out("cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target))
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    root = next(p["id"] for p in meta["packages"] if p["name"] == "stewpot-cli")
    uses, todo = {}, [root]
    while todo:
        i = todo.pop()
        if i not in uses:
            uses[i] = [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
            todo += uses[i]
    return packages, uses, root


def allowed(expression):
    """Whether an SPDX expression can be met with licences from FINE."""
    e = expression.replace("/", " OR ")
    if e.startswith("(") and e.endswith(")") and "(" not in e[1:]:
        e = e[1:-1]
    parts, depth, word = [], 0, ""
    for token in re.split(r"( AND |\(|\))", e):
        depth += (token == "(") - (token == ")")
        if token == " AND " and depth == 0:
            parts.append(word)
            word = ""
        else:
            word += token
    parts.append(word)
    if len(parts) > 1:
        return all(allowed(p.strip()) for p in parts)
    return any(one.strip() in FINE for one in e.split(" OR "))


def texts(package):
    """The licence files in a crate, also those of code from elsewhere inside it."""
    folder = pathlib.Path(package["manifest_path"]).parent
    skip = {".rs", ".toml", ".py", ".sh", ".json"}
    files = sorted(f for f in folder.rglob("*") if f.is_file() and TEXT.match(f.name) and f.suffix not in skip)
    return [(str(f.relative_to(folder)), f.read_text(errors="replace").strip()) for f in files]


def licences(target):
    packages, uses, _ = shipped(target)
    crates = sorted((packages[i] for i in uses if packages[i]["source"]), key=lambda p: (p["name"], p["version"]))
    by_text, bad, listed = {}, [], []
    # Parts of Wasmtime come without this text, which names nobody and is the same for all of them.
    llvm = next((t for p in crates if p["name"] == "wasmtime" for _, t in texts(p) if "LLVM Exceptions to the Apache 2.0" in t), None)
    for p in crates:
        name, terms = f"{p['name']} {p['version']}", p["license"] or ""
        if not allowed(terms):
            bad.append(f"{name}: {terms or 'no licence'}")
        listed.append(f"{name} ({terms}) https://crates.io/crates/{p['name']}/{p['version']}")
        found = texts(p)
        if not any("/" not in f for f, _ in found):
            # The crate names its licence but leaves out the text.
            whose = ", ".join(re.sub(r"\s*<[^>]*>", "", a) for a in p["authors"]) or f"the authors of {p['name']}"
            if terms == "Apache-2.0 WITH LLVM-exception" and llvm:
                found.append((terms, llvm))
            else:
                if not re.search(r"\bMIT\b", terms):
                    bad.append(f"{name}: no text for {terms}")
                found.append(("MIT", f"Copyright (c) {whose}\n\n{MIT}"))
        for f, text in found:
            by_text.setdefault(text, []).append(f"{name}: {f}")
    if bad:
        sys.exit("these cannot be shipped as they are:\n  " + "\n  ".join(bad))
    head = (f"Stewpot is under the Apache License 2.0; see LICENSE. The program for {target} also holds the Rust standard\n"
            "library (MIT or Apache 2.0, the Rust Project Developers) and the crates below. Their source is at the addresses\n"
            "given. Each text comes once, after the names of all it is for.\n\n")
    rule = "\n\n" + "=" * 100 + "\n"
    return head + "\n".join(listed) + "".join(rule + "\n".join(who) + "\n" + "-" * 100 + "\n" + text for text, who in by_text.items()) + "\n"


def bill(target, program):
    packages, uses, root = shipped(target)
    sums = {(p["name"], p["version"]): p.get("checksum") for p in tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]}

    def ref(i):
        return f"pkg:cargo/{packages[i]['name']}@{packages[i]['version']}"

    def component(i):
        p, checksum = packages[i], sums.get((packages[i]["name"], packages[i]["version"]))
        c = {"type": "library", "bom-ref": ref(i), "name": p["name"], "version": p["version"], "purl": ref(i)}
        if p["license"]:
            c["licenses"] = [{"expression": p["license"].replace("/", " OR ")}]
        if checksum:
            c["hashes"] = [{"alg": "SHA-256", "content": checksum}]
        if p["repository"]:
            c["externalReferences"] = [{"type": "vcs", "url": p["repository"]}]
        return c

    top = component(root)
    top.update(type="application", name="stewpot", hashes=[{"alg": "SHA-256", "content": hashlib.sha256(program).hexdigest()}],
               properties=[{"name": "stewpot:target", "value": target}, {"name": "stewpot:commit", "value": out("git", "rev-parse", "HEAD").strip()},
                           {"name": "stewpot:rustc", "value": out("rustc", "--version").strip()}])
    ids = sorted(uses, key=ref)
    return {
        "bomFormat": "CycloneDX", "specVersion": "1.5", "version": 1, "metadata": {"component": top},
        "components": [component(i) for i in ids if i != root],
        "dependencies": [{"ref": ref(i), "dependsOn": sorted({ref(d) for d in uses[i]})} for i in ids],
    }


def archive(program, target, folder):
    if target not in TARGETS:
        sys.exit(f"unknown target {target}; one of {', '.join(TARGETS)}")
    program, folder = pathlib.Path(program).read_bytes(), pathlib.Path(folder)
    name = f"stewpot-{version()}-{target}"
    when = int(out("git", "log", "-1", "--format=%ct"))
    sbom = json.dumps(bill(target, program), indent=1).encode() + b"\n"
    files = [("stewpot", program, 0o755), ("LICENSE", (ROOT / "LICENSE").read_bytes(), 0o644),
             ("THIRD-PARTY-LICENSES.txt", licences(target).encode(), 0o644), ("stewpot.cdx.json", sbom, 0o644),
             ("INSTALL.md", (ROOT / "docs/install.md").read_bytes(), 0o644)]
    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for f, content, mode in files:
            info = tarfile.TarInfo(f"{name}/{f}")
            info.size, info.mode, info.mtime = len(content), mode, when
            tar.addfile(info, io.BytesIO(content))
    folder.mkdir(parents=True, exist_ok=True)
    (folder / f"{name}.tar.gz").write_bytes(gzip.compress(raw.getvalue(), 9, mtime=0))
    (folder / f"{name}.cdx.json").write_bytes(sbom)
    print(folder / f"{name}.tar.gz")


FORMULA = """class Stewpot < Formula
  desc "Agent harness that runs every command in a sandbox"
  homepage "{repo}"
  version "{version}"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "{base}/stewpot-{version}-aarch64-apple-darwin.tar.gz"
      sha256 "{aarch64-apple-darwin}"
    end
    on_intel do
      url "{base}/stewpot-{version}-x86_64-apple-darwin.tar.gz"
      sha256 "{x86_64-apple-darwin}"
    end
  end

  on_linux do
    depends_on "bubblewrap"
    on_arm do
      url "{base}/stewpot-{version}-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "{aarch64-unknown-linux-gnu}"
    end
    on_intel do
      url "{base}/stewpot-{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "{x86_64-unknown-linux-gnu}"
    end
  end

  def install
    bin.install "stewpot"
    doc.install "THIRD-PARTY-LICENSES.txt", "stewpot.cdx.json"
  end

  def caveats
    <<~EOS
      To start the service when you sign in, and again after a crash:
        stewpot service install --web 127.0.0.1:7343
      After an update: stewpot service restart
      Before `brew uninstall`: stewpot service uninstall
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{{bin}}/stewpot --version")
  end
end
"""


def finish(folder):
    folder, v = pathlib.Path(folder), version()
    names = {t: folder / f"stewpot-{v}-{t}.tar.gz" for t in TARGETS}
    missing = [f.name for f in names.values() if not f.is_file()]
    if missing:
        sys.exit("missing: " + ", ".join(missing))
    sums = {f.name: hashlib.sha256(f.read_bytes()).hexdigest() for f in sorted(folder.iterdir()) if f.name.startswith("stewpot-")}
    (folder / "SHA256SUMS").write_text("".join(f"{s}  {n}\n" for n, s in sums.items()))
    values = {t: sums[f.name] for t, f in names.items()}
    (folder / "stewpot.rb").write_text(FORMULA.format(repo=REPO, base=f"{REPO}/releases/download/v{v}", version=v, **values))
    print((folder / "SHA256SUMS").read_text(), end="")


def packages():
    """What `cargo package` would leave out of the crates that are published, and only fail on then."""
    bad = [w for w in ("LICENSE", "NOTICE", "NOTICE.txt", "COPYING") if not TEXT.match(w)]
    # A text that others wrote has to stay as they wrote it.
    if hashlib.sha256(" ".join(MIT.split()).encode()).hexdigest() != MIT_IS:
        bad.append("the text of the MIT licence was changed")
    names = re.search(r"cargo package (.*)", (ROOT / "scripts/packages.sh").read_text()).group(1)
    for folder in (ROOT / "crates" / n for n in re.findall(r"-p (\S+)", names)):
        if not (folder / "LICENSE").is_file():
            bad.append(f"{folder.name} has no LICENSE")
        for f in folder.rglob("src/**/*.rs"):
            # Tests are not built from a package.
            code = "" if f.name == "tests.rs" else f.read_text().split("#[cfg(test)]\nmod ")[0]
            for path in re.findall(r'include_(?:str|bytes)!\("([^"]+)"\)', code):
                if not (f.parent / path).resolve().is_relative_to(folder):
                    bad.append(f"{f.relative_to(ROOT)} needs {path}, which is not in its crate")
    if bad:
        sys.exit("not ready to be packaged:\n  " + "\n  ".join(bad))


if __name__ == "__main__":
    do, rest = (sys.argv[1:2] or [""])[0], sys.argv[2:]
    if do == "archive" and len(rest) == 3:
        archive(*rest)
    elif do == "finish" and len(rest) == 1:
        finish(*rest)
    elif do == "check" and not rest:
        for t in TARGETS:
            licences(t)
        packages()
        print("all licences are fine to ship, and the crates are complete")
    else:
        sys.exit(__doc__)
