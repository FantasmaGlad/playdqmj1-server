#!/usr/bin/env bash
set -euo pipefail

owner=https://github.com/FantasmaGlad
work=${WORK:?names the directory of the test}

new_key() {
  gpg --batch --quiet --pinentry-mode loopback --passphrase '' "${@:4}" \
    --quick-gen-key "$1 <$1@example.invalid>" ed25519 "$2" "$3" 2> /dev/null
  gpg --batch --quiet --no-auto-check-trustdb --with-colons --list-secret-keys "$1@example.invalid" | awk -F: '/^fpr/ {print $10; exit}'
}

adapt() {
  local file=$1 pair name value
  shift
  for pair in "$@"; do
    name=${pair%%=*}
    value=${pair#*=}
    grep -q "^readonly $name=" "$file"
    sed -i "s|^readonly $name=.*|readonly $name=$value|" "$file"
  done
}

create_commands() {
  mkdir -p "$work/bin"
  cat > "$work/bin/curl" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
file=/dev/stdout format= headers= url= given=" $* "
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output) file=$2 && shift ;;
    --write-out) format=$2 && shift ;;
    --dump-header) headers=$2 && shift ;;
    --max-time | --connect-timeout | --retry | --max-filesize | --proto | --proto-redir) shift ;;
    http*) url=$1 ;;
  esac
  shift
done
if [[ "$url" == https:* ]]; then
  [[ "$given" == *" --proto =https "* ]]
  [[ "$given" == *" --head "* || "$given" == *" --proto-redir =https "*" --max-filesize "* ]]
fi
running=$(cat "$WORK/state/running" 2> /dev/null || true)
answers() { [ -n "$running" ] && [ ! -e "$WORK/behaviour/$running/unhealthy" ]; }
case "$url" in
  */releases/latest)
    component=${url%/releases/latest}
    component=${component##*-}
    [ ! -e "$WORK/remote/$component/latest" ] || printf '%s' "${url%/latest}/tag/v$(cat "$WORK/remote/$component/latest")"
    ;;
  https://raw.githubusercontent.com/*) cp "$WORK/remote/key.asc" "$file" ;;
  https://github.com/*)
    path=${url#*playdqmj1-}
    found="$WORK/remote/${path%%/*}/${path#*/download/}"
    [ -e "$found" ] || { echo "curl: (22) 404 $url" >&2 && exit 22; }
    if [ -e "$WORK/state/slow" ] && [[ "$url" == *.tar.gz ]]; then
      touch "$WORK/state/reached"
      sleep 3
    fi
    cp "$found" "$file"
    ;;
  */readyz)
    touch "$WORK/state/probed"
    answers || exit 22
    ;;
  */metrics)
    answers || exit 22
    [ ! -e "$WORK/behaviour/$running/other-build" ] || echo 0000000 > "$WORK/state/revision"
    printf 'playdqmj1_ready 1\nplaydqmj1_build_info{version="%s",revision="%s"} 1\n' "$running" "$(cut -c 1-7 "$WORK/state/revision")"
    ;;
  */version.json)
    [ ! -e "$WORK/behaviour/$(basename "$(readlink "$WORK/root/current/web")")/other-site" ] || printf other
    cat "$WORK/root/current/web/site/version.json"
    ;;
  *:8088/)
    behaviour="$WORK/behaviour/$(basename "$(readlink "$WORK/root/current/web")")"
    [ ! -e "$behaviour/unhealthy" ] || exit 22
    policy='Content-Security-Policy: none\r\n'
    [ ! -e "$behaviour/without-policy" ] || policy=
    printf "HTTP/1.1 200 OK\r\n$policy" > "${headers/#-//dev/stdout}"
    ;;
esac
STUB
  cat > "$work/bin/cosign" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[ "$2" != --help ] || { echo "  --new-bundle-format  expect a bundle" && exit; }
[ "$1" = verify-blob-attestation ]
[[ " $* " == *" --new-bundle-format "* && " $* " == *" --type https://slsa.dev/provenance/v1 "* ]]
while [ "$#" -gt 1 ]; do
  case "$1" in
    --bundle) bundle=$2 ;;
    --certificate-identity) identity=$2 ;;
    --certificate-oidc-issuer) issuer=$2 ;;
  esac
  shift
done
[ ! -e "$(dirname "$1")/tree" ] || { echo "Error: the archive is already extracted" >&2 && exit 1; }
expected="$identity $issuer $(sha256sum "$1" | cut -d ' ' -f 1)"
[ "$(cat "$bundle")" = "$expected" ] || { echo "Error: none of the expected identities matched" >&2 && exit 1; }
STUB
  cat > "$work/bin/systemctl" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >> "$WORK/state/systemctl"
database="$WORK/var/playdqmj1.sqlite"
case "$1" in
  is-enabled) [ ! -e "$WORK/state/not-enabled" ] ;;
  show)
    if [ -e "$WORK/state/unit-state" ]; then
      cat "$WORK/state/unit-state"
    else
      [ -e "$WORK/state/running" ] && echo active || echo inactive
    fi
    ;;
  stop)
    [ ! -e "$WORK/state/no-stop" ] || exit 1
    rm -f "$WORK/state/running"
    ;;
  restart)
    rm -f "$WORK/state/running"
    [ -x "$WORK/root/current/server/playdqmj1-server" ] || exit 1
    version=$(basename "$(readlink "$WORK/root/current/server")")
    behaviour="$WORK/behaviour/$version"
    schema=$(cat "$behaviour/schema" 2> /dev/null || echo 2)
    PATH=$REAL_PATH sqlite3 "$database" "PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS schema_meta(version INTEGER PRIMARY KEY); CREATE TABLE IF NOT EXISTS log(version TEXT)" > /dev/null
    [ "$(sqlite3 "$database" 'SELECT COALESCE(MAX(version), 0) FROM schema_meta')" -le "$schema" ] || exit 1
    identifier=$(wc -l < "$WORK/state/systemctl")
    sqlite3 -cmd '.dbconfig no_ckpt_on_close on' "$database" "INSERT OR IGNORE INTO schema_meta VALUES($schema);
      CREATE TABLE IF NOT EXISTS writes(id INTEGER); INSERT INTO log VALUES('$version'); INSERT INTO writes VALUES($identifier)" > /dev/null
    echo "$identifier" >> "$WORK/state/writes"
    [ ! -x "$behaviour/after-start" ] || "$behaviour/after-start"
    [ ! -e "$behaviour/broken" ] || exit 1
    sed -n 's/.*"revision": *"\([0-9a-f]*\)".*/\1/p' "$WORK/root/current/server/version.json" > "$WORK/state/revision"
    echo "$version" > "$WORK/state/running"
    ;;
esac
STUB
  # shellcheck disable=SC2016
  printf '#!/bin/sh\n[ ! -e "$WORK/state/no-logger" ] || exit 1\necho "$*" >> "$WORK/state/journal"\n' > "$work/bin/logger"
  # shellcheck disable=SC2016
  printf '#!/bin/sh\ncat "$WORK/state/user" 2> /dev/null || echo 0\n' > "$work/bin/id"
  # shellcheck disable=SC2016
  printf '#!/bin/sh\n[ ! -e "$WORK/root/current/web/refused-by-nginx" ]\n' > "$work/bin/nginx"
  chmod +x "$work"/bin/*
}

write_tree() {
  local component=$1 version=$2 tree=$3 revision
  revision=$(sha1sum <<< "$component $version" | cut -d ' ' -f 1)
  if [ "$component" = server ]; then
    mkdir -p "$tree/deploy"
    printf '#!/bin/sh\n' > "$tree/playdqmj1-server"
    chmod 0775 "$tree/playdqmj1-server"
    printf '{"name": "playdqmj1-server", "version": "%s", "revision": "%s", "target": "%s-unknown-linux-gnu"}' \
      "$version" "$revision" "$(uname -m)" > "$tree/version.json"
  else
    mkdir -p "$tree/site"
    echo "headers" > "$tree/headers.conf"
    printf '{"version": "%s"}' "$version" > "$tree/version.json"
    printf '{"version": "%s+abcdef0"}' "$version" > "$tree/site/version.json"
  fi
}

archive_of() {
  if [ "$1" = server ]; then
    echo "playdqmj1-server-linux-$(uname -m).tar.gz"
  else
    echo "playdqmj1-web-$2.tar.zst"
  fi
}

seal() {
  local component=$1 version=$2 key=${3:-$release} archive directory
  directory="$work/remote/$component/v$version"
  archive=$(archive_of "$component" "$version")
  echo "$owner/playdqmj1-$component/.github/workflows/release.yml@refs/tags/v$version" \
    "https://token.actions.githubusercontent.com $(sha256sum "$directory/$archive" | cut -d ' ' -f 1)" \
    > "$directory/$archive.sigstore.json"
  (cd "$directory" && sha256sum -- playdqmj1-* > SHA256SUMS)
  sign "$component" "$version" "$key"
}

sign() {
  local directory="$work/remote/$1/v$2"
  gpg --batch --yes --quiet --no-auto-check-trustdb --pinentry-mode loopback --passphrase '' "${@:4}" --local-user "$3!" \
    --armor --output "$directory/SHA256SUMS.asc" --detach-sign "$directory/SHA256SUMS"
}

publish() {
  local component=$1 version=$2 directory tree
  directory="$work/remote/$component/v$version"
  tree=$(mktemp -d -p "$work")
  rm -rf "$directory"
  mkdir -p "$directory" "$work/behaviour/$version"
  write_tree "$component" "$version" "$tree"
  if [ "$#" -gt 2 ]; then
    (cd "$tree" && "${@:3}")
  fi
  tar --create --auto-compress --absolute-names --file "$directory/$(archive_of "$component" "$version")" -C "$tree" .
  echo "$version" > "$work/remote/$component/latest"
  seal "$component" "$version"
}
