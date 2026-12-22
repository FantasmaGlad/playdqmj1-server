# Deployment

These files run `playdqmj1-server` and the site of `playdqmj1-web` on one Debian 13 host behind Cloudflare. `play.example.org`, `example.org`, `192.0.2.0/24`, `192.0.2.1`, and `2001:db8::/32` are documentation values: replace them in the installed copies.

| File | Destination |
| :--- | :--- |
| `playdqmj1-install`, `playdqmj1-backup`, `playdqmj1-cloudflare` | `/usr/local/sbin/`, mode `0755` |
| `systemd/*` | `/etc/systemd/system/` |
| `sysusers.d/playdqmj1.conf`, `tmpfiles.d/playdqmj1.conf` | `/etc/sysusers.d/`, `/etc/tmpfiles.d/` |
| `nginx/nginx.conf`, `nginx/snippets/*` | `/etc/nginx/`, `/etc/nginx/snippets/` |
| `nginx/playdqmj1.conf` | `/etc/nginx/sites-available/`, linked from `sites-enabled/` |
| `nftables/nftables.conf`, `nftables/cloudflare-*.nft` | `/etc/nftables.conf`, `/etc/nftables.d/` |

## Host

1. Install the packages: `curl gpg cosign zstd sqlite3 nginx libnginx-mod-http-brotli-static nftables`.
2. Copy the files, then run `systemd-sysusers playdqmj1.conf`, `systemd-tmpfiles --create playdqmj1.conf`, and `systemctl daemon-reload`.
3. Copy the extracted battle tables to `/srv/playdqmj1/data`. They are not part of a release.
4. Write the server certificate to `/etc/nginx/certs/origin.pem` and `origin.key`, and the Cloudflare origin pull authority to `/etc/nginx/certs/cloudflare-origin-pull-ca.pem`. A client without a certificate of this authority is refused.
5. Run `playdqmj1-install server` and `playdqmj1-install web`.
6. Run `systemctl enable playdqmj1-server.service` and `systemctl enable --now playdqmj1-backup.timer playdqmj1-cloudflare.timer`.

Load the firewall with a delayed way back, because a wrong local network in `LAN4` closes SSH:

```bash
nft --check --file /etc/nftables.conf
systemd-run --on-active=5min --unit=playdqmj1-firewall-undo nft delete table inet playdqmj1
nft --file /etc/nftables.conf
```

Open a second SSH session, then run `systemctl stop playdqmj1-firewall-undo.timer` and `systemctl enable nftables.service`.

## Versions

| Path | Content |
| :--- | :--- |
| `/srv/playdqmj1/releases/<component>/<version>/` | Verified release |
| `/srv/playdqmj1/current/<component>` | Link to the active version |
| `/srv/playdqmj1/previous/<component>` | Link to the version active before it |

| Command | Effect |
| :--- | :--- |
| `playdqmj1-install server\|web` | Install the latest published release |
| `playdqmj1-install server\|web 1.2.3` | Install this version; a version older than the active one is refused |
| `playdqmj1-install --rollback server\|web` | Return to the version active before |
| `playdqmj1-install --status` | Print the active and previous versions |

A release is installed when `SHA256SUMS` is signed by the release key, the archive matches its checksum, and its attestation names the release workflow at the tag of this version. No option skips a check. The new version must then answer: the server on `/readyz` with its own build in `/metrics`, the site on `127.0.0.1:8088`. Otherwise the former version is active again and the command exits with a non-zero status. Messages are in `journalctl --identifier playdqmj1-install`.

An older server refuses a newer database schema. The installer saves the database before each switch and restores this copy only when the refused version changed the schema. The migrated database is saved first, so later writes stay available in `/var/backups/playdqmj1`. A rollback to a version that predates a migration is refused by that version, and the active one is kept.

## Settings

`/etc/playdqmj1/server.env` is optional and holds the environment variables listed in the README of the repository. The addresses, the database, and the table directory are set by the unit and take precedence over it. `LimitNOFILE` must cover `PLAYDQMJ1_MAX_TCP_CONNECTIONS`.

## Backups

`playdqmj1-backup.timer` writes one consistent copy per day to `/var/backups/playdqmj1`, readable by the group `playdqmj1-backup`. A copy that fails its integrity check is not kept. Copies older than fourteen days are removed, except the three newest.

To restore a copy, stop the server, then:

```bash
database=/var/lib/private/playdqmj1/playdqmj1.sqlite
zstd --decompress --force <copy> -o "$database.restored"
chown --reference="$database" "$database.restored"
chmod --reference="$database" "$database.restored"
rm -f "$database-wal" "$database-shm"
mv "$database.restored" "$database"
```
