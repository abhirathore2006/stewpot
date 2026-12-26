#!/usr/bin/env bash
# The container from nothing: refused without a sandbox, started, signed in to, a session run with a
# scripted model, the container replaced, the session resumed, a backup restored into empty volumes.
# Usage: scripts/container-test.sh [another compose file...], such as docker/compose.apparmor.yaml
# Removes only the containers and volumes it makes, by their project name.
set -euo pipefail
cd "$(dirname "$0")/.."
export STEWPOT_WEB_URL=http://127.0.0.1:7343
tmp=$(mktemp -d)
files=(-f docker/compose.yaml)
for f in "$@"; do files+=(-f "$f"); done
a="stewpot-test-$$-a" b="stewpot-test-$$-b"
dc() { local p=$1; shift; docker compose -p "$p" "${files[@]}" "$@"; }
cleanup() {
  local code=$?
  [ $code -eq 0 ] || dc "$a" logs --tail 30 || true
  dc "$a" down -v --timeout 5 >/dev/null 2>&1 || true
  dc "$b" down -v --timeout 5 >/dev/null 2>&1 || true
  rm -r "$tmp"
  [ $code -eq 0 ] && echo "container test passed" || echo "container test FAILED" >&2
}
trap cleanup EXIT
say() { echo "== $*"; }
die() { echo "FAILED: $*" >&2; exit 1; }
has() { case "$1" in *"$2"*) ;; *) die "expected \"$2\" in: $1" ;; esac; }

docker compose -p "$a" "${files[@]}" build --quiet
image=stewpot:local

say "Docker's default options are refused, with the reason"
out=$(docker run --rm --name "$a-refused" "$image" service 2>&1) && die "it started without a sandbox"
has "$out" "not starting without a sandbox"
out=$(docker run --rm --name "$a-refused" "$image" run hello 2>&1) && die "a session ran without a sandbox"

say "starts from nothing and becomes healthy"
dc "$a" up -d --wait
in_a() { dc "$a" exec -T stewpot "$@"; }
[ "$(in_a id -u)" = 1000 ] || die "runs as root"
in_a touch /usr/x 2>/dev/null && die "the image can be written to"
has "$(in_a stewpot doctor)" "Selected backend: bubblewrap"

say "a browser signs in with a link"
link=$(in_a stewpot web login 2>/dev/null)
code=${link##*code=}
curl -fsS -c "$tmp/jar" -H "Origin: $STEWPOT_WEB_URL" -H 'Content-Type: application/json' -d "{\"code\":\"$code\",\"device\":\"test\"}" "$STEWPOT_WEB_URL/auth/sign-in" >/dev/null
curl -fsS -b "$tmp/jar" "$STEWPOT_WEB_URL/auth/devices" | grep -q test
[ "$(curl -s -o /dev/null -w '%{http_code}' "$STEWPOT_WEB_URL/auth/devices")" = 401 ] || die "open without signing in"

say "a session runs, in the sandbox"
in_a sh -c 'cat > /work/model.json' <<'JSON'
{"steps": [
  {"text": "", "tool_calls": [{"name": "core.shell", "input": {"command": "echo made > made.txt; r=/usr; touch $r/x || echo root-is-closed; d=stewpot; echo state-files: $(ls -A /data/.$d | wc -l); cat /proc/[0-9]*/environ 2>/dev/null | tr '\\0' '\\n' | grep -q REQUIRE_SANDBOX || echo service-is-hidden; curl -sS -m 5 http://127.0.0.1:7340/readyz 2>&1 || echo no-network"}}]},
  {"text": "The word is plum."}
]}
JSON
in_a stewpot --fake-model /work/model.json run --approve-all --name fruit "make a file" | grep -q plum
[ "$(in_a cat /work/made.txt)" = made ] || die "the command did not run"
log=$(in_a stewpot export fruit --json | grep '"tool.finished"')
echo "$log" | grep -o '"output":"[^"]*"'
has "$log" root-is-closed
has "$log" 'state-files: 0'
has "$log" service-is-hidden
has "$log" no-network
in_a stewpot --fake-model /work/model.json agents create on --description x >/dev/null
in_a stewpot --fake-model /work/model.json agents create off --description x >/dev/null
in_a stewpot agents pause off >/dev/null
printf 'sk-plum\n' | in_a stewpot login openai >/dev/null

say "a new container goes on where the old one stopped"
before=$(dc "$a" ps -q)
dc "$a" up -d --wait --force-recreate
[ "$before" != "$(dc "$a" ps -q)" ] || die "the container was not replaced"
curl -fsS -b "$tmp/jar" "$STEWPOT_WEB_URL/auth/devices" | grep -q test
has "$(in_a stewpot --fake-model /work/model.json resume fruit "what was the word?" </dev/null)" plum
has "$(in_a stewpot doctor)" "providers  openai"

say "a backup made while it runs restores into empty volumes"
in_a stewpot backup - > "$tmp/backup.tar" 2>/dev/null
grep -q sk-plum "$tmp/backup.tar" && die "the model key is in the backup"
if in_a stewpot restore - --replace < "$tmp/backup.tar" 2>/dev/null; then die "restored under a running service"; fi
dc "$a" stop
in_b() { dc "$b" exec -T stewpot "$@"; }
dc "$b" run --rm -T stewpot restore - < "$tmp/backup.tar"
dc "$b" up -d --wait
has "$(in_b stewpot export fruit)" "what was the word?"
agents=$(in_b stewpot agents list)
echo "$agents"
echo "$agents" | grep '^off' | grep -q paused || die "a paused agent is not paused"
has "$(in_b stewpot web devices)" "no browser is signed in"
