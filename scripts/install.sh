#!/bin/sh
# Installs the `stewpot` program for this user. No root, and nothing is started.
#
#   sh install.sh [--from ADDRESS-OR-FOLDER] [--to FOLDER]
#
# --from  where the archives and SHA256SUMS are (default: the latest release on GitHub)
# --to    where the program goes (default: ~/.local/bin)
#
# The archive is checked against SHA256SUMS. Both come from the same place, so this finds a broken
# download, not a forged one; docs/install.md says how to check who built it.
set -eu

from=https://github.com/abhirathore2006/stewpot/releases/latest/download
to=${HOME:?}/.local/bin

fail() { echo "install.sh: $*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --from) from=${2:?--from needs an address or a folder}; shift 2 ;;
    --to) to=${2:?--to needs a folder}; shift 2 ;;
    -h | --help) sed -n '2,12s/^# \{0,1\}//p' "$0"; exit 0 ;;
    *) fail "unknown option $1" ;;
  esac
done

[ "$(id -u)" -ne 0 ] || fail "run this as yourself, not as root"
case "$to" in /*) ;; *) to=$PWD/$to ;; esac

case "$(uname -s)" in
  Darwin) os=apple-darwin ;;
  Linux)
    os=unknown-linux-gnu
    if ls /lib/ld-musl-* >/dev/null 2>&1; then fail "this system uses musl; there is no build for it. Build from source instead"; fi ;;
  *) fail "there is a build for macOS and Linux only" ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) cpu=aarch64 ;;
  x86_64 | amd64) cpu=x86_64 ;;
  *) fail "there is no build for $(uname -m)" ;;
esac
# A shell under Rosetta says x86_64 on an Apple silicon Mac.
if [ "$os" = apple-darwin ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" = 1 ]; then cpu=aarch64; fi

tmp=$(mktemp -d)
new=
trap 'rm -rf "$tmp"; [ -z "$new" ] || rm -f "$new"' EXIT
trap 'exit 1' INT TERM

get() {
  case "$from" in
    https://*) curl --proto '=https' --tlsv1.2 -fsSL -o "$tmp/$1" "$from/$1" || fail "could not get $from/$1. If nothing has been released yet, build from source" ;;
    *://*) fail "only https addresses and folders work" ;;
    *) cp "$from/$1" "$tmp/$1" || fail "there is no $1 in $from" ;;
  esac
}

get SHA256SUMS
name=$(sed -n "s/^[0-9a-f]\{64\}  \(stewpot-[0-9A-Za-z.+-]*-$cpu-$os\.tar\.gz\)\$/\1/p" "$tmp/SHA256SUMS")
[ -n "$name" ] && [ "$(echo "$name" | wc -l)" -eq 1 ] || fail "SHA256SUMS does not name one archive for $cpu-$os"
get "$name"
want=$(sed -n "s/^\([0-9a-f]\{64\}\)  $name\$/\1/p" "$tmp/SHA256SUMS")
if command -v sha256sum >/dev/null; then have=$(sha256sum "$tmp/$name"); else have=$(shasum -a 256 "$tmp/$name"); fi
[ "${have%% *}" = "$want" ] || fail "$name is damaged: its checksum is not the one in SHA256SUMS. Nothing was installed"

# Only the program, by its exact name: an archive cannot put files elsewhere.
tar -xzf "$tmp/$name" -C "$tmp" "${name%.tar.gz}/stewpot"
program=$tmp/${name%.tar.gz}/stewpot
version=$("$program" --version) || fail "the program does not run on this system"

if [ -L "$to/stewpot" ] || { [ -e "$to/stewpot" ] && [ ! -f "$to/stewpot" ]; }; then
  fail "$to/stewpot is a link or a folder, which this script did not make. Remove it first, or choose another place with --to"
fi
mkdir -p "$to"
# Beside the old one and then in its place, so that a running service keeps its program.
new=$to/.stewpot-new-$$
cp "$program" "$new"
chmod 755 "$new"
mv -f "$new" "$to/stewpot"
new=

echo "Installed $version in $to/stewpot"
case ":$PATH:" in *":$to:"*) ;; *) echo "That folder is not on your PATH. Add it: export PATH=\"$to:\$PATH\"" ;; esac
[ "$os" != unknown-linux-gnu ] || command -v bwrap >/dev/null || echo "Agents' commands need a sandbox: install the package bubblewrap"
echo "Check it: stewpot doctor"
echo "If the service is installed: stewpot service restart"
