# Deployment

These files run `playdqmj1-server` and the site of `playdqmj1-web` on one Debian 13 host behind Cloudflare. Root runs the commands, from the directory that holds `deploy`. A new host takes the sections from "Packages" to "Check", in this order. The notes of each release give the commands that verify its archive first.

## Packages

```bash
apt-get install --no-install-recommends \
  ca-certificates cosign curl gpg logrotate nftables nginx \
  libnginx-mod-http-brotli-static sqlite3 zstd
```

## Files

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

## Values of the host

Replace the documentation values, and add the files that no release holds:

| File | Value |
| :--- | :--- |
| `/etc/nginx/sites-available/playdqmj1.conf` | `play.example.org`: name of the site |
| `/etc/nftables.conf` | `LAN4`, `LAN6`: local networks. SSH is accepted from `LAN4` only |
| `/etc/nftables.conf` | `DHCP4`, `RESOLVER4`, `RESOLVER6`: DHCP server, and the name servers of `/etc/resolv.conf` |
| `/etc/nginx/certs/origin.pem`, `origin.key` | Certificate of the server and its key |
| `/etc/nginx/certs/cloudflare-origin-pull-ca.pem` | Cloudflare origin pull authority |
| `/srv/playdqmj1/data/*.bin` | The sixteen tables that `dqmj1-extract tables` takes from a ROM |
| `/etc/playdqmj1/server.env` | `PLAYDQMJ1_SERVER_NAME=` and the host that players open. `playdqmj1-server --help` lists the other settings |

## Firewall

A wrong `LAN4` closes SSH. The first block removes the firewall after five minutes, unless the second one runs:

```bash
nft --check --file /etc/nftables.conf &&
  systemd-run --on-active=5min --unit=playdqmj1-firewall-undo \
    systemctl disable --now nftables.service &&
  systemctl enable nftables.service &&
  systemctl reload-or-restart nftables.service
```

Open a second SSH session. If it opens:

```bash
systemctl stop playdqmj1-firewall-undo.timer
```

Run both blocks after each change of `/etc/nftables.conf`.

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

## Check

```bash
playdqmj1-install --status
systemctl is-active playdqmj1-server.service nginx.service \
  nftables.service playdqmj1-backup.timer playdqmj1-cloudflare.timer
curl --fail --silent --show-error http://127.0.0.1:9090/readyz
curl --fail --silent --show-error --output /dev/null \
  http://127.0.0.1:8088/
```

Messages are in `journalctl --identifier playdqmj1-install`.

## Update

```bash
playdqmj1-install server
playdqmj1-install web
```

A version after the name installs that version: `playdqmj1-install server 1.2.3`. A release without a valid signature, checksum or provenance is refused. A version that does not answer is undone. The server stops during its update: a match that takes more than 30 seconds to end has no winner.

The files of the version that runs are in `/srv/playdqmj1/current/server/deploy`. When those of the new version differ from the former ones, follow "Update of the files".

## Rollback

```bash
playdqmj1-install --rollback server
playdqmj1-install --rollback web
```

A version of the server that is older than the schema of the database is refused, and the active one is kept. It runs again only with a copy made before: see "Backups".

## Update of the files

The commands under "Files" put the documentation values back in the firewall. Stop its daily refresh first:

```bash
systemctl stop playdqmj1-cloudflare.timer
systemctl stop playdqmj1-cloudflare.service
```

Run the commands under "Files" from `/srv/playdqmj1/current/server`, set the values of the host again, then run those under "Firewall". Do not restart the host in between. Then:

```bash
systemctl daemon-reload
systemctl start playdqmj1-cloudflare.timer
```

Restart the other units whose file changed.

## Interrupted activation

The next start, installation or rollback returns to the former version. When the return waits for a choice, `--status` names what is possible, and `--accept` keeps the version that runs:

```bash
playdqmj1-install --status
playdqmj1-install --accept server
```

`playdqmj1-install --rollback server` returns to the former version and to its copy instead. The writes made since are moved to `/var/lib/private/playdqmj1-refused-<date>/`.

A killed installation can leave the new version running. If that version changed the schema of the database, run `playdqmj1-install --accept server` before any other command: a return takes the writes of the players out of the active database.

## Backups

One copy per day goes to `/var/backups/playdqmj1`, for fourteen days. A copy holds the secret keys of the matches in progress: show it to nobody before the server has run for 67 hours after it, with the default timeouts, and longer with longer ones. The same holds for a database moved to `/var/lib/private`.

To restore the newest copy, or the one named in `copy`:

```bash
copy=$(find /var/backups/playdqmj1 -name '*.sqlite.zst' |
  sort | tail -n 1)
playdqmj1-install --restore "$copy"
```

A damaged copy is refused and the server keeps running. The replaced database is moved to `/var/lib/private/playdqmj1-replaced-<date>/`. The databases moved there are never removed automatically: remove them once they are no longer needed.
