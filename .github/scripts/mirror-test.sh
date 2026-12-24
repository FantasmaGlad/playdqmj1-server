#!/usr/bin/env bash
set -euo pipefail

mirror=$(dirname "$(realpath "$0")")/mirror.sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export HOME="$work" GIT_CONFIG_NOSYSTEM=1 WORK="$work" PATH="$work/bin:$PATH"
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.org GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.org
failures=0

check() {
  local name=$1
  shift
  if "$@"; then
    echo "OK $name"
  else
    echo "ERROR $name"
    failures=$((failures + 1))
  fi
}

create_commands() {
  mkdir "$work/bin"
  cat > "$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
[ "$*" = "release list --exclude-drafts --limit 1000 --json tagName --jq .[].tagName" ] || exit 2
[ ! -e "$WORK/outage" ] || exit 1
cat "$WORK/published"
STUB
  cat > "$work/bin/ssh" <<'STUB'
#!/usr/bin/env bash
known=$(sed -n 's/.*UserKnownHostsFile=\([^ ]*\).*/\1/p' <<< "$*")
{
  echo "arguments $*"
  echo "host $(cat "$known")"
  echo "folder $(dirname "$known")"
  echo "keys $(ssh-add -l | cut -d ' ' -f 2 | paste -sd ' ')"
  echo "secret ${CODEBERG_KEY:-none}"
  echo "agent $SSH_AGENT_PID"
} > "$WORK/seen"
exec git receive-pack "$WORK/copy"
STUB
  cat > "$work/bin/sleep" <<'STUB'
#!/usr/bin/env bash
echo "$1" >> "$WORK/pauses"
STUB
  chmod +x "$work/bin/gh" "$work/bin/ssh" "$work/bin/sleep"
}

commit() {
  git -C "$work/source" commit --quiet --allow-empty --message "$1"
}

run() {
  : > "$work/pauses"
  git -C "$work/clone" fetch --quiet --tags --force --prune origin '+refs/heads/*:refs/remotes/origin/*'
  output=$(cd "$work/clone" && "$mirror" "$@" 2>&1) && status=0 || status=$?
}

copied() {
  run "$work/copy" 0
  [ "$status" = 0 ] && [ "$(at copy "$1")" = "$(at source "$1")" ]
}

refused() {
  [ "$status" = 1 ] && [[ "$output" == *"$1"* ]]
}

at() {
  git -C "$work/$1" rev-parse --verify --quiet "$2"
}

seen() {
  sed -n "s/^$1 //p" "$work/seen"
}

pauses() {
  paste -sd ' ' "$work/pauses"
}

copied_refs() {
  git -C "$work/copy" for-each-ref --format='%(refname)' | paste -sd ' '
}

fail_first() {
  cat > "$work/copy/hooks/pre-receive" <<HOOK
#!/usr/bin/env bash
echo >> "$work/attempts"
[ "\$(wc -l < "$work/attempts")" -gt $1 ] || { echo "[rejected] quota" && exit 1; }
HOOK
  chmod +x "$work/copy/hooks/pre-receive"
  : > "$work/attempts"
}

check_additions() {
  check "a repository without a version is copied" copied refs/heads/main
  commit second
  git -C "$work/source" tag v1.0.0
  git -C "$work/source" tag v1.1.0
  git -C "$work/source" tag vnext
  git -C "$work/source" branch topic
  echo v1.0.0 > "$work/published"
  check "a new commit is copied" copied refs/heads/main
  check "a published version is copied" copied refs/tags/v1.0.0
  check "a version that is not published, a tag and a branch stay out" test "$(copied_refs)" = "refs/heads/main refs/tags/v1.0.0"
  check "a copy that is up to date stays as it is" copied refs/heads/main
  git -C "$work/copy" tag v0.9.0 main
  check "a version removed from the source" copied refs/heads/main
  check "stays in the copy" test -n "$(at copy refs/tags/v0.9.0)"
}

check_strangers() {
  git -C "$work/source" switch --quiet topic
  commit aside
  git -C "$work/source" tag v2.0.0
  git -C "$work/source" switch --quiet main
  commit third
  printf '%s\n' v2.0.0 v1.0.0 vnext > "$work/published"
  run "$work/copy" 0
  check "a published version outside main is reported with a tag that is not a version" refused "a commit of main: v2.0.0 vnext"
  check "neither is copied" test "$(copied_refs)" = "refs/heads/main refs/tags/v0.9.0 refs/tags/v1.0.0"
  check "the commits are copied all the same" test "$(at copy main)" = "$(at source main)"
  echo v1.0.0 > "$work/published"
  commit outage
  touch "$work/outage"
  run "$work/copy" 0
  check "versions that cannot be read are reported" refused "the published versions could not be read"
  check "the commits are copied without them" test "$(at copy main)" = "$(at source main)"
  rm "$work/outage"
}

check_history() {
  local before
  before=$(at copy refs/tags/v1.0.0)
  commit fourth
  git -C "$work/source" tag --force v1.0.0 > /dev/null
  run "$work/copy" 9
  check "a moved version is refused" refused "no longer has"
  check "a refusal is not tried again" test -z "$(pauses)"
  check "the copy keeps the first one" test "$(at copy refs/tags/v1.0.0)" = "$before"
  check "the commits are copied all the same" test "$(at copy main)" = "$(at source main)"
  git -C "$work/source" tag --force v1.0.0 "$before" > /dev/null
  before=$(at copy main)
  git -C "$work/source" reset --quiet --hard HEAD~1
  commit rewritten
  run "$work/copy" 0
  check "a rewritten history is refused" refused "no longer has"
  check "the copy keeps the history" test "$(at copy main)" = "$before"
  git -C "$work/source" reset --quiet --hard "$before"
}

check_failures() {
  commit fifth
  fail_first 2
  run "$work/copy" 7
  check "a copy that fails twice is tried again, whatever it answers" test "$status $(wc -l < "$work/attempts")" = "0 3"
  check "a pause separates the attempts" test "$(pauses)" = "7 7"
  fail_first 9
  commit sixth
  run "$work/copy" 0
  check "a copy that always fails is reported" refused "did not take the copy after 4 attempts"
  check "it was tried four times" test "$(wc -l < "$work/attempts")" = 4
  printf '#!/usr/bin/env bash\necho >> "%s"\ncommand -p sleep 30\n' "$work/attempts" > "$work/copy/hooks/pre-receive"
  : > "$work/attempts"
  run "$work/copy" 0 0.2
  check "a copy that hangs is left, tried again and reported" refused "did not take the copy after 4 attempts"
  check "each attempt is left in turn" test "$(wc -l < "$work/attempts")" = 4
  rm "$work/copy/hooks/pre-receive"
}

check_connection() {
  ssh-keygen -q -t ed25519 -N "" -f "$work/key"
  export CODEBERG_KEY GITHUB_REPOSITORY=FantasmaGlad/example
  CODEBERG_KEY=$(cat "$work/key")
  run
  check "the commits reach Codeberg" test "$status $(at copy main)" = "0 $(at source main)"
  check "under the name of the repository, without a question nor an endless wait" test \
    "$(seen arguments | sed 's/UserKnownHostsFile=[^ ]*/UserKnownHostsFile=pinned/')" = \
    "-o UserKnownHostsFile=pinned -o StrictHostKeyChecking=yes -o BatchMode=yes -o ConnectTimeout=20 git@codeberg.org git-receive-pack '/FantasmaGlad/example.git'"
  check "the host is the one that Codeberg publishes" test \
    "$(seen host | ssh-keygen -lf - | cut -d ' ' -f 2)" = SHA256:mIlxA9k46MmM6qdJOdMnAQpzGxF4WIVVL+fj+wZbw0g
  check "the agent holds the key of the repository alone" test "$(seen keys)" = "$(ssh-keygen -lf "$work/key.pub" | cut -d ' ' -f 2)"
  check "the key is not in the environment of git" test "$(seen secret)" = none
  check "the key is not in the output" test -z "$(grep -F "$(sed -n 2p "$work/key")" <<< "$output")"
  check "the agent and its folder are gone" test ! -e "/proc/$(seen agent)" -a ! -e "$(seen folder)"
  unset CODEBERG_KEY
  run
  check "nothing is sent without the key" refused CODEBERG_KEY
}

create_commands
: > "$work/published"
git init --quiet --initial-branch=main "$work/source"
git init --quiet --initial-branch=main --bare "$work/copy"
commit first
git clone --quiet "$work/source" "$work/clone"
check_additions
check_strangers
check_history
check_failures
check_connection
[ "$failures" -eq 0 ]
