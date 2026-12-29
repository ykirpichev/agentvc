#!/usr/bin/env bash
# Use built binaries the way a person does on day one, against a throwaway
# local remote: a stack, two worktrees syncing at once, an agent that lands,
# and the review UI. No network, GitHub token or coding agent needed.
#
#   scripts/smoke.sh DIR          # the folder with agentvc and agentvcd
#   SMOKE_UI=1 scripts/smoke.sh DIR   # the review UI must be built in too
set -euo pipefail

bin=$(cd "${1:?usage: smoke.sh DIR}" && pwd)
ext=""
[ -e "$bin/agentvc.exe" ] && ext=.exe
av="$bin/agentvc$ext"
avd="$bin/agentvcd$ext"
t=$(mktemp -d)
export AGENTVC_HOME="$t/home"
export GIT_CONFIG_GLOBAL="$t/gitconfig" GIT_CONFIG_NOSYSTEM=1
# Never reach GitHub from here.
unset GITHUB_TOKEN GH_TOKEN || true
cleanup() {
  (cd "$t/one" 2>/dev/null && "$avd" stop >/dev/null 2>&1) || true
  rm -rf "$t" 2>/dev/null || true
}
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
step() { echo "==> $*"; }

git config --global user.name smoke
git config --global user.email smoke@example.com
git config --global core.autocrlf false
git config --global init.defaultBranch main

step "versions"
"$av" --version
"$avd" --version

step "a stack in two worktrees"
git init -q --bare "$t/origin.git"
git clone -q "$t/origin.git" "$t/one" 2>/dev/null
cd "$t/one"
seq 1 20 >a.txt
git add . && git commit -qm init && git push -q origin HEAD:main
git fetch -q
git worktree add -q -b two-start "$t/two"
for w in one two; do
  cd "$t/$w"
  echo "$w" >"$w.txt"
  "$av" stack create "$w-1" -am "Add $w" --json >/dev/null
  echo "$w more" >>"$w.txt"
  "$av" stack create "$w-2" -am "More $w" --json >/dev/null
  "$av" stack submit --no-pr --json >/dev/null
done

step "both sync at once after the trunk moved"
git clone -q "$t/origin.git" "$t/mate"
(cd "$t/mate" && echo 21 >>a.txt && git commit -qam "Trunk moves" && git push -q)
(cd "$t/one" && "$av" stack sync --json >"$t/one.json") & p1=$!
(cd "$t/two" && "$av" stack sync --json >"$t/two.json") & p2=$!
wait $p1 || fail "sync in one: $(cat "$t/one.json")"
wait $p2 || fail "sync in two: $(cat "$t/two.json")"
for w in one two; do
  git -C "$t/$w" merge-base --is-ancestor origin/main "$w-1" || fail "$w-1 was not restacked"
  git -C "$t/$w" merge-base --is-ancestor "$w-1" "$w-2" || fail "$w-2 is not on $w-1"
done

step "an agent lands on the stack"
cd "$t/one"
"$av" agent start --from one-2 --json --auto-land \
  --command 'echo working; echo agent > agent.txt' --check 'test -f agent.txt' "Add agent.txt" >/dev/null
# Wait until agent $1 is in state $2, or in another one it stays in.
wait_agent() {
  state=""
  for _ in $(seq 1 60); do
    state=$("$av" agent show "$1" --json | tr -d ' \n' | sed -n 's/.*"state":"\([a-z_]*\)".*/\1/p')
    case "$state" in "$2") return 0 ;; failed | tests_failing | stopped | landed) break ;; esac
    sleep 1
  done
  "$av" agent show "$1" >&2
  fail "agent $1 is $state, not $2"
}
wait_agent ag1 landed

step "an agent can be watched and stopped"
"$av" agent start --from one-2 --json --command 'echo waiting; sleep 300' "Take long" >/dev/null
wait_agent ag2 running
sleep 2
"$av" agent ls --json >/dev/null
wait_agent ag2 running
"$av" agent stop ag2 --json >/dev/null
wait_agent ag2 stopped

step "the daemon and the review UI"
"$avd" start --port 0 --pr-poll-secs 0 --json >"$t/daemon.json"
url=$(tr -d ' \n' <"$t/daemon.json" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
[ -n "$url" ] || fail "no url in $(cat "$t/daemon.json")"
curl -fsS "${url%/}/api/workspaces" | grep -q 'one-2' || fail "the API does not list the stack"
if [ "${SMOKE_UI:-0}" = 1 ]; then
  page=$(curl -fsS "$url")
  js=$(printf '%s' "$page" | sed -n 's/.*src="\([^"]*\.js\)".*/\1/p' | head -n 1)
  [ -n "$js" ] || fail "the review UI is not built in"
  curl -fsS "${url%/}/${js#/}" >/dev/null || fail "the review UI's script is missing"
fi
"$avd" stop >/dev/null

if [ -z "$ext" ]; then
  step "the demo"
  "$av" demo --dir "$t/demo" --json >"$t/demo.json"
  url=$(tr -d ' \n' <"$t/demo.json" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
  curl -fsS "${url%/}/api/workspaces" | grep -q 'csv-docs' || fail "the demo has no stacks"
  "$av" demo --stop --dir "$t/demo" --json >/dev/null
  [ ! -e "$t/demo" ] || fail "the demo left files behind"
fi

echo "smoke test passed"
