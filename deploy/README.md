# Deployment

These files run `playdqmj1-server` and the site of `playdqmj1-web` on one Debian 13 host behind Cloudflare. The commands below are run by root, in this order, from the directory that holds this `deploy` directory.

The notes of each release give the commands that verify its archive before it is extracted: signature, checksum, and provenance with `cosign`. On a new host, install the packages below first.

## Packages

```bash
apt-get install --no-install-recommends \
  ca-certificates cosign curl gpg logrotate nftables nginx \
  libnginx-mod-http-brotli-static sqlite3 zstd
```

## Files

The site that Debian enables on port 80 is removed.

```bash
install -d /etc/nftables.d /etc/nginx/snippets /etc/sysusers.d
install -d /etc/systemd/journald.conf.d /etc/tmpfiles.d
install -d -m 0700 /etc/nginx/certs
install -m 0755 deploy/playdqmj1-* /usr/local/sbin/
install -m 0644 deploy/systemd/* /etc/systemd/system/
install -m 0644 deploy/journald.conf.d/* /etc/systemd/journald.conf.d/
install -m 0644 deploy/logrotate.d/nginx /etc/logrotate.d/
install -m 0644 deploy/sysusers.d/playdqmj1.conf /etc/sysusers.d/
install -m 0644 deploy/tmpfiles.d/playdqmj1.conf /etc/tmpfiles.d/
install -m 0644 deploy/nginx/nginx.conf /etc/nginx/
install -m 0644 deploy/nginx/snippets/* /etc/nginx/snippets/
install -m 0644 deploy/nginx/playdqmj1.conf /etc/nginx/sites-available/
install -m 0644 deploy/nftables/cloudflare-*.nft /etc/nftables.d/
install -m 0755 deploy/nftables/nftables.conf /etc/
ln -sfn ../sites-available/playdqmj1.conf /etc/nginx/sites-enabled/
rm -f /etc/nginx/sites-enabled/default
systemd-sysusers playdqmj1.conf
systemd-tmpfiles --create playdqmj1.conf
systemctl enable playdqmj1-resume.service
find /var/log/nginx -regextype posix-extended \
  -regex '.*\.log\.(1[3-9]|[2-9][0-9])(\.gz)?' -delete
```

The last command removes the logs that the rotation of the Debian package keeps longer than this one, which never reaches them again.

`playdqmj1-install` replaces the server and the site only. It never changes these files, itself included. When the `deploy` directory of a new release differs from the one in `/srv/playdqmj1/current/server/deploy`, run them again as given under "Update of the files". An installation is refused while `playdqmj1-resume.service` is not enabled.

## Values of the host

The installed copies hold documentation values. Replace them:

| File | Value | Meaning |
| :--- | :--- | :--- |
| `/etc/nginx/sites-available/playdqmj1.conf` | `play.example.org` | Name of the site |
| `/etc/nftables.conf` | `LAN4`, `LAN6` | Local networks. SSH is accepted from `LAN4` only, and the host opens no connection to either |
| `/etc/nftables.conf` | `DHCP4` | DHCP server, and the broadcast address |
| `/etc/nftables.conf` | `RESOLVER4`, `RESOLVER6` | Name servers that `/etc/resolv.conf` lists, in each family. A name server of the local network that is absent from this list is unreachable, and with it every download |

Then add four kinds of files that no release holds:

| File | Content |
| :--- | :--- |
| `/etc/nginx/certs/origin.pem`, `origin.key` | Certificate of the server and its key |
| `/etc/nginx/certs/cloudflare-origin-pull-ca.pem` | Cloudflare origin pull authority. A client without a certificate of this authority is refused |
| `/srv/playdqmj1/data/*.bin` | The sixteen extracted battle tables. The server does not start without one of them, and names it in its journal. Add those that a new version needs before its installation |
| `/etc/playdqmj1/server.env` | At least `PLAYDQMJ1_SERVER_NAME=` and the name of the game, for example `play.example.org`. It is required, see [Settings](#settings) |

## Update of the files

On a host that already runs, the commands under "Files" put the documentation values back in `/etc/nftables.conf`. With these values the firewall refuses SSH from the real local network, and the daily refresh of the Cloudflare ranges loads this file. Stop the refresh first:

```bash
systemctl stop playdqmj1-cloudflare.timer
systemctl stop playdqmj1-cloudflare.service
```

Then run the commands under "Files" from the new release and set the values of the host again. Do not restart the host or `nftables.service` in between. Load the firewall with the commands under "Firewall", then start the refresh again:

```bash
systemctl daemon-reload
systemctl start playdqmj1-cloudflare.timer
```

Restart the other units whose file changed.

## Firewall

A wrong `LAN4` closes SSH. The second command removes the firewall after five minutes unless it is cancelled:

```bash
nft --check --file /etc/nftables.conf &&
  systemd-run --on-active=5min --unit=playdqmj1-firewall-undo \
    systemctl disable --now nftables.service &&
  systemctl enable nftables.service &&
  systemctl reload-or-restart nftables.service
```

Open a second SSH session. If it opens, keep the firewall:

```bash
systemctl stop playdqmj1-firewall-undo.timer
```

After a later change of `/etc/nftables.conf`, run both blocks again, the second one included: without it, the firewall is removed five minutes later.

## First installation

```bash
systemctl daemon-reload
systemctl restart systemd-journald.service
playdqmj1-install server
playdqmj1-install web
systemctl enable playdqmj1-server.service
systemctl start playdqmj1-backup.service playdqmj1-cloudflare.service
systemctl enable --now playdqmj1-backup.timer playdqmj1-cloudflare.timer
```

## Versions

| Path | Content |
| :--- | :--- |
| `/srv/playdqmj1/releases/<component>/<version>/` | Verified release |
| `/srv/playdqmj1/current/<component>` | Link to the active version |
| `/srv/playdqmj1/previous/<component>` | Link to the version active before it |
| `/srv/playdqmj1/pending/<component>` | Present during an activation: what a return needs |

| Command | Effect |
| :--- | :--- |
| `playdqmj1-install server\|web` | Install the latest published release |
| `playdqmj1-install server\|web 1.2.3` | Install this version; a version older than the active one is refused |
| `playdqmj1-install --rollback server\|web` | Return to the version active before |
| `playdqmj1-install --accept server\|web` | Keep the version of an interrupted activation, if it answers |
| `playdqmj1-install --restore <copy>` | Replace the database by a copy, as given under "Backups" |
| `playdqmj1-install --resume` | Undo interrupted activations before the services start. Run by `playdqmj1-resume.service` |
| `playdqmj1-install --status` | Print the active and previous versions, and an activation that is not finished |

A release is installed when `SHA256SUMS` is signed by the release key, the archive matches its checksum, and its attestation names the release workflow at the tag of this version. An archive that takes more than 256 MiB once extracted is refused. No option skips a check. The new version must then answer: the server on `/readyz` with its own build in `/metrics`, the site on `127.0.0.1:8088`. Otherwise the former version is active again and the command exits with a non-zero status. Messages are in `journalctl --identifier playdqmj1-install`.

A closed terminal does not stop an activation, and Ctrl-C returns to the former version.

A new version, a return or a restoration of the server stops it. No match begins from then on. A match that ends within 30 seconds, the default of `PLAYDQMJ1_DRAIN_TIMEOUT_SECS`, is ranked as usual. The others then end without a winner and change no rating. Every player receives the close code 1001.

An older server refuses a newer database schema. The installer saves the database before each switch and restores this copy only when the refused version changed the schema. The refused database is moved, with every later write, to `/var/lib/private/playdqmj1-refused-<date>/`, which the journal names and which is never removed automatically. A rollback to a version that predates a migration is refused by that version, which leaves the database as it is, and the active one is kept. That version runs again only together with a copy of the database made before the migration: neither goes back without the other.

## Interrupted activation

After a power cut, `playdqmj1-resume.service` returns to the former version before the server and nginx start. After a killed command, the next installation or rollback does it first, even that of the other component, and `--rollback` then goes no further.

A killed command leaves the server running on the version that was being installed. When this version changed the schema and players write during the ten minutes after its activation began, the return takes these writes out of the active database. To keep them, run `playdqmj1-install --accept server` before any other command.

The return waits for a choice, and the version that was being installed keeps running on its own database, in two cases:

1. The refused version changed the schema, and the copy made before it is missing or damaged.
2. The refused version changed the schema, the copy is usable, and the last write is dated before its activation began, more than ten minutes after, or in the future. An activation ends in less than ten minutes, so later writes are those of players. A clock that went back is noticed only when it leaves such a date.

A return also needs room for the whole database in `/var/lib/private`. Without it, the refused version stays active on its own database, `playdqmj1-resume.service` fails when this happens at start, and the next installation, rollback or start tries the return again. Free the space first. `--accept` remains possible.

`--status`, run by root, checks the copy, for which it needs the same room, and names what is possible. To keep the version that runs, if it answers:

```bash
playdqmj1-install --status
playdqmj1-install --accept server
```

To return to the former version and to the copy instead, run `playdqmj1-install --rollback server`. The later writes are then moved with the refused database.

A return moves the refused database, with every write that is not in the copy, to `/var/lib/private/playdqmj1-refused-<date>/`. To read the most recent one:

```bash
kept=$(find /var/lib/private -maxdepth 1 \
  -name 'playdqmj1-refused-*' -printf '%T@ %p\n' |
  sort -n | tail -n 1 | cut -d ' ' -f 2)
sqlite3 -readonly "$kept/playdqmj1.sqlite" .tables
```

When the copy is missing or damaged, `--rollback` fails. A newer version, given by its number, can then replace the refused one, for example `playdqmj1-install server 1.2.4`. It starts on the database as it is, saved first, and the refused version becomes the previous one. This is refused while the copy is usable, and for a version that is not newer than the refused one. When the newer version does not answer, or when the power is cut before it does, the refused version is active again and waits for the same choice.

When the refused version does not answer either and no newer version exists, return to the former version with another copy, such as an older one: `playdqmj1-install --restore <copy>`. The refused database is moved as above.

A copy that an interrupted activation needs is not removed by the backup.

If a database is half moved and the move cannot be finished, no version is active and the server does not start. Correct the cause named in `journalctl --identifier playdqmj1-install`, then run `systemctl start playdqmj1-resume.service playdqmj1-server.service`.

## Settings

`/etc/playdqmj1/server.env` holds the environment variables that `playdqmj1-server --help` lists. Only the first of these is required:

| Variable | Value |
| :--- | :--- |
| `PLAYDQMJ1_SERVER_NAME` | Required, without a default. Host of the address that players open, in lowercase, followed by `:` and the port when it is neither 80 nor 443. A login signed for another name is refused. `playdqmj1-install server` refuses a host where it is missing, before it stops the running version |
| `PLAYDQMJ1_RETENTION_DAYS` | Optional, 365 by default, from 30 to 3650. Days without a login after which a player is erased with its ratings, and its key replaced in its matches, as given under [Clock](#clock). The copies in `/var/backups/playdqmj1` made before keep it until they are removed. So do the databases in `/var/lib/private/playdqmj1-refused-<date>/` and `/var/lib/private/playdqmj1-replaced-<date>/`, which are never removed automatically: remove them once they are no longer needed |
| `PLAYDQMJ1_DRAIN_TIMEOUT_SECS`, `PLAYDQMJ1_SHUTDOWN_TIMEOUT_SECS` | Optional, 30 and 10 by default. A stop can take the first plus twice the second, then the time to write the last results. Keep the sum well under `TimeoutStopSec` of the unit, 90 seconds: past it, systemd kills the server, and the matches in progress end without a message to their players. For a longer stop, raise `TimeoutStopSec` in a drop-in |

The addresses, the database, and the table directory are set by the unit and take precedence over it. `LimitNOFILE` must cover `PLAYDQMJ1_MAX_TCP_CONNECTIONS`.

## Clock

The server never erases a player on the date of the host alone. Its database records one date per day of service, and a player is erased when as many days as `PLAYDQMJ1_RETENTION_DAYS` have been recorded since its last login. The days during which the server is stopped do not count.

A clock that is behind the last recorded date, or more than two days ahead of it, erases nobody. The server writes `clock too far from the last recorded day` to its journal as an error, adds one to `playdqmj1_erasures_postponed_total{cause="clock"}` in `/metrics`, and tries again every hour. It goes on with the erasures as soon as the clock is right, or once the server has run for a day with this clock. A server that was stopped for months therefore needs no command. A wrong clock that is kept erases no player before its days are recorded.

The unit is ordered after `time-sync.target`. This target waits for a synchronized clock only when `systemd-time-wait-sync.service` is enabled. The server then does not start before a time server has answered, which the firewall refuses to one of the local network.

## Match seeds

The seed of a match fixes its draws. `/api/v1/matches/<number>/seed` serves it once it is public. Until then, the answer is the one given for an unknown match.

The server computes a seed from the number of the match and from a secret key. Each hour has two keys, one for the queue and one for the rooms. A key is public 24 hours after the last moment at which a match of its hour, or the last rematch of its room, can end. That moment follows the turn and rematch timeouts that ran when the key was drawn, and other settings after a restart do not change it. With the default settings, the longest waits are:

| Match | Longest wait after its start |
| :--- | :--- |
| Queue | 27 hours and 30 minutes |
| Room | 66 hours |

An hour with more than two million matches of the queue or of the rooms ends early, and the next one can then last two hours: the waits are an hour longer.

Once a key is public, every number of its hour answers, even one that was never played. A seed therefore proves nothing about the existence of a match. The commitment that the players received at the start of the match proves its seed.

The waits count the time during which the server runs, not the date of the host. A clock that is late, ahead or corrected publishes nothing early. In the other direction, a stop delays the seeds by its duration, and a cut by up to one more minute. The clock of the host only gives the high part of the match numbers: a clock set back after a restoration can give again the numbers of matches that the restored copy does not know.

A key is drawn and written an hour before its use. When the storage refuses it, the server keeps it in memory, uses it and tries again. The journal gives the error `seed keys not written`, then `seed keys written at last`, or at the stop `seed keys never written`: the matches of these hours then have no proof. Both errors give the number from which the matches of each key start. A match that a cut interrupts keeps its proof. The keys take about one megabyte per year and are never removed.

## Cloudflare ranges

`playdqmj1-cloudflare.timer` reads the published ranges once per day and loads them in the firewall and in nginx. The former ranges stay when the firewall is not loaded, when a list holds a range that is not public, or when more than half of the ranges in use are missing from it. Messages are in `journalctl --unit playdqmj1-cloudflare.service`.

## Logs

The logs of nginx and the journal hold network addresses. `/etc/logrotate.d/nginx` replaces the file of the Debian package and removes a log after thirteen days. nginx opens the new log on a signal that systemd sends to its main process, only while it runs. `/etc/systemd/journald.conf.d/playdqmj1.conf` closes the journal file each day and removes it after twelve days.

## Backups

`playdqmj1-backup.timer` writes one consistent copy per day to `/var/backups/playdqmj1`, readable by the group `playdqmj1-backup`. A copy that fails its integrity check is not kept. Copies older than fourteen days are removed, except the three newest and the copy that an interrupted activation needs.

A copy holds [seed keys](#match-seeds) that are still secret: with it, a player knows the draws of a match in progress. Show it to nobody before the server has run for 67 hours after the copy was made, or longer with longer timeouts. The same holds for the databases that a return or a restoration moves to `/var/lib/private`. A restoration loses the keys drawn after the copy, and the proof of their matches.

To restore the newest copy, or the one named in `copy`:

```bash
copy=$(find /var/backups/playdqmj1 -name '*.sqlite.zst' |
  sort | tail -n 1)
playdqmj1-install --restore "$copy"
```

The copy is decompressed beside the database, then its integrity and its schema are checked, while the server runs. The server is stopped only after that. When the copy is missing, damaged, given by a symbolic link, larger once decompressed than 256 MiB, the current database and the copy of an interrupted activation, not a database of the server, or of a schema newer than the current one, and when the disk has no room for it, the command fails, the server keeps running, and its database is unchanged. A current database that is unreadable has no known schema: a copy that is newer than the server is then put in place, the server does not start, and a second restoration with an older copy corrects it.

The replaced database is moved, with every write that is not in the copy, to `/var/lib/private/playdqmj1-replaced-<date>/`, which the journal names and which is never removed automatically. To return to it, `sqlite3 <directory>/playdqmj1.sqlite "VACUUM INTO '<file>'"` then `zstd <file>` make a copy that `--restore` accepts. After a power cut or a killed command, the next start, installation or rollback finishes the replacement if it had begun, without reading the copy again; the server does not start on an empty database in between. A file that another program created meanwhile in place of the database is moved to a `later.*` directory beside the replaced one. An interrupted activation is undone first; when it waits for a choice, the copy given here is the one the return uses, and the former version is active again.
