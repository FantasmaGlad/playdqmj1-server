#!/usr/bin/env bash
set -euo pipefail

scripts=$(dirname "$(realpath "$0")")
programs=(playdqmj1-install playdqmj1-backup playdqmj1-cloudflare)

calls_of() {
  grep -nE '(^|[^-[:alnum:]])sync ' "$scripts/../../deploy/$1" | cut -d : -f 1
}

if [ "$#" -eq 0 ]; then
  logs=$(mktemp -d)
  trap 'rm -rf "$logs"' EXIT
  "$0" none 0
  failed=0
  for program in "${programs[@]}"; do
    pids=()
    lines=$(calls_of "$program")
    for line in $lines; do
      "$0" "$program" "$line" > "$logs/$line" 2>&1 &
      pids+=("$!")
    done
    for pid in "${pids[@]}"; do
      wait "$pid" || failed=1
    done
    for line in $lines; do
      cat "$logs/$line"
    done
  done
  exit "$failed"
fi

without=$1
line=$2

# shellcheck source-path=SCRIPTDIR source=install-bench.sh
source "$scripts/install-bench.sh"

create_witnesses() {
  local name
  mkdir "$work/watched"
  cat > "$work/watched/witness" <<'STUB'
#!/usr/bin/env bash
name=${0##*/}
paths=()
for argument in "$@"; do
  [[ "$argument" = -* ]] || paths+=("$argument")
done
if [ "$name" = mv ] && [ -L "${paths[0]}" ]; then
  name=mv-link
elif [ "$name" = rm ] && [ ! -e "${paths[0]}" ] && [ ! -L "${paths[0]}" ]; then
  name=
fi
PATH=${PATH#"$WORK/watched:"} "${0##*/}" "$@" || exit
[ -z "$name" ] || (IFS=$'\t' && printf '%s\t%s\n' "$name" "${paths[*]}" >> "$WORK/trace")
STUB
  chmod +x "$work/watched/witness"
  for name in mv rm sync systemctl; do
    ln -s witness "$work/watched/$name"
  done
}

misplaced() {
  awk -F '\t' -v root="$work/root/" '
    function parent(path) { sub("/[^/]*$", "", path); return path }
    function settled(before, except, directory) {
      for (directory in renamed) {
        if (directory != except) {
          print "line " NR ": " before " comes before the sync of " directory ", changed by " renamed[directory]
        }
      }
    }
    $1 == "sync" { for (i = 2; i <= NF; i++) { written[$i] = 1; delete renamed[$i] } }
    $1 == "mv" || $1 == "mv-link" {
      settled("the renaming of " $2, parent($3))
      if ($1 == "mv" && !($2 in written)) { print "line " NR ": " $2 " is renamed before its sync" }
      for (path in written) {
        if (index(path, $2 "/") == 1) { written[$3 substr(path, length($2) + 1)] = 1 }
      }
      delete written[$2]
      renamed[parent($3)] = $3
    }
    $1 == "rm" && index($2, root) == 1 && $2 ~ "/(current|previous|pending)/[^/]*$" {
      settled("the removal of " $2, parent($2))
      renamed[parent($2)] = $2
    }
    $1 == "systemctl" { settled("systemctl " $2) }
    END { settled("the end") }
  ' "$work/trace"
}

prepare_cloudflare() {
  local name
  mkdir -p "$work/run" "$work/ranges/nft" "$work/ranges/nginx"
  cp "$deploy/playdqmj1-cloudflare" "$work/"
  adapt "$work/playdqmj1-cloudflare" NFT_V4="$work/ranges/nft/v4" NFT_V6="$work/ranges/nft/v6" \
    REAL_IP="$work/ranges/nginx/real-ip" APPLIED="$work/run/applied"
  sed 's/^elements = { //; s/ }$//; s/,/\n/g' "$deploy/nftables/cloudflare-ipv4.nft" > "$work/remote/ips-v4"
  sed 's/^elements = { //; s/ }$//; s/,/\n/g' "$deploy/nftables/cloudflare-ipv6.nft" > "$work/remote/ips-v6"
  mkdir "$work/cloudflare"
  # shellcheck disable=SC2016
  printf '#!/usr/bin/env bash\nurl=${*: -3:1}\ncp "$WORK/remote/${url##*/}" "${*: -1}"\n' > "$work/cloudflare/curl"
  for name in nft nginx systemctl; do
    printf '#!/bin/sh\n' > "$work/cloudflare/$name"
  done
  chmod +x "$work"/cloudflare/*
}

stop_halfway() {
  # shellcheck disable=SC2016
  printf '#!/bin/sh\ncase "$*" in *restored*) exit 1 ;; esac\nPATH=$REAL_PATH exec mv "$@"\n' > "$work/bin/mv"
  chmod +x "$work/bin/mv"
  PATH="$work/watched:$work/bin:$PATH" "$work/playdqmj1-install" --restore "$(find "$work/backups" -type f)" > "$work/output" 2>&1 || true
  rm "$work/bin/mv"
  echo stray > "$work/var/playdqmj1.sqlite-journal"
}

run_everything() {
  : > "$work/trace"
  stop_halfway
  PATH="$work/watched:$work/bin:$PATH" "$work/playdqmj1-install" --resume >> "$work/output" 2>&1
  PATH="$work/watched:$work/bin:$PATH" "$work/playdqmj1-install" server 2.0.0 >> "$work/output" 2>&1 || true
  PATH="$work/watched:$work/bin:$PATH" "$work/playdqmj1-install" server 1.1.0 >> "$work/output" 2>&1
  PATH="$work/watched:$work/cloudflare:$PATH" "$work/playdqmj1-cloudflare" >> "$work/output" 2>&1
}

trace_is_complete() {
  local path
  for path in "$work/root/releases/server/2.0.0" "$work/root/current/server" "$work/root/previous/server" "$work/root/pending/server" \
    "$work/var/playdqmj1.sqlite" "$work/playdqmj1-refused-" "$work/playdqmj1-replaced-[^/]*/later\.[^/]*/" "$work/backups/" "$work/ranges/nft/v6" "$work/ranges/nginx/real-ip"; do
    grep -qE "^mv(-link)?"$'\t.*\t'"$path" "$work/trace" || { echo "no renaming to $path" && return 1; }
  done
}

create_witnesses
prepare_cloudflare
publish server 1.0.0
publish server 2.0.0
publish server 1.1.0
echo 3 > "$work/behaviour/2.0.0/schema"
touch "$work/behaviour/2.0.0/unhealthy"
run server 1.0.0
"$work/playdqmj1-backup" > /dev/null
if [ "$without" != none ]; then
  sed -i -E "${line}s/(^|[^-[:alnum:]])sync /\1true /" "$work/$without"
fi
run_everything
found=$(misplaced | grep -vF "$work/run" || true)
output=${found:-$(cat "$work/output")}
if [ "$without" = none ]; then
  holds "every kind of renaming is seen" trace_is_complete
  holds "a renaming follows the sync of its content and precedes the sync of its directory" test -z "$found"
else
  holds "the sync at line $line of $without is needed" test -n "$found"
fi
[ "$failures" -eq 0 ]
