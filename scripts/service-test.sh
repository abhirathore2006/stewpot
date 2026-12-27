#!/bin/bash
# `stewpot service install` with the system's real launchd or systemd. It signs a service in for this user, kills it, and
# takes it away again, so it runs only on a machine of GitHub's that is thrown away afterwards.
#   scripts/service-test.sh <stewpot>
set -euo pipefail
if [ "${GITHUB_ACTIONS:-}" != true ] || [ "${RUNNER_ENVIRONMENT:-}" != github-hosted ]; then
  echo "this changes what the system starts, so it runs only on GitHub's own runners" >&2
  exit 1
fi
say() { printf '\n== %s\n' "$1"; }
bin=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
work=$(mktemp -d)
cp "$bin" "$work/stewpot"
bin=$work/stewpot
trap '"$bin" service uninstall --discard-changes || true' EXIT

if [ "$(uname)" = Linux ]; then
  # A runner's session is not one of systemd's, so nobody started the part of it that belongs to the user.
  sudo loginctl enable-linger "$(id -un)"
  export XDG_RUNTIME_DIR=/run/user/$(id -u)
  for _ in $(seq 50); do systemctl --user show --property=Version >/dev/null 2>&1 && break; sleep 0.2; done
  file=$HOME/.config/systemd/user/stewpot.service
else
  file=$HOME/Library/LaunchAgents/io.github.abhirathore2006.stewpot.plist
fi
test ! -e "$file"
mkdir "$work/odd \$HOME 100% \"q\" 'r' é"
echo '{"steps": []}' > "$work/script.json"
# The folder that counts here: this may be a machine with the XDG variables.
data=
pid() { sed -n 's/.*"pid":\([0-9]*\).*/\1/p' "$data/service.json"; }

say "the system starts it with exactly these options"
"$bin" service install --yes --fake-model "$work/script.json" --web 127.0.0.1:7343 --ag-ui --workspace "$work/odd \$HOME 100% \"q\" 'r' é"
data=$("$bin" service status | sed -n 's/^data  *//p')
test -d "$data"
if [ "$(uname)" = Linux ]; then systemd-analyze --user verify "$file"; else plutil -lint "$file"; fi
curl -fsS -o /dev/null http://127.0.0.1:7343/
first=$(pid)
ps -ww -o args= -p "$first" | tee "$work/args"
grep -qF -- "--workspace=$work/odd \$HOME 100% \"q\" 'r' " "$work/args"
"$bin" service status

say "it comes back after a crash"
kill -9 "$first"
for _ in $(seq 90); do if [ "$(pid)" != "$first" ] && "$bin" service status >/dev/null; then break; fi; sleep 1; done
"$bin" service status
test "$(pid)" != "$first"

say "an update is noticed and restart changes over"
cp "$bin" "$work/new" && mv "$work/new" "$bin"
"$bin" service status | grep "was updated"
"$bin" service restart
if "$bin" service status | grep "was updated"; then exit 1; fi

say "uninstall stops it and leaves only the data"
last=$(pid)
"$bin" service uninstall
if kill -0 "$last" 2>/dev/null; then echo "it still runs"; exit 1; fi
test ! -e "$file"
if [ "$(uname)" = Linux ]; then
  test ! -e "$HOME/.config/systemd/user/default.target.wants/stewpot.service"
elif launchctl print "gui/$(id -u)/io.github.abhirathore2006.stewpot" >/dev/null 2>&1; then
  echo "launchd still knows it"; exit 1
fi
grep -c "starts at" "$data/service.log"
grep -q "stopping" "$data/service.log"
echo; echo "all good"
