<p align="center">
  <img src="docs/cover.png" width="240" alt="Cover art of Dragon Quest Monsters: Joker">
</p>

<h1 align="center">playdqmj1-server</h1>

<p align="center">
  <b>English</b> · <a href="docs/README.fr.md">Français</a> · <a href="docs/README.ja.md">日本語</a>
</p>

<p align="center">
  PvP server and public API of PlayDQMJ1, in one Rust binary.
</p>

<p align="center">
  <a href="https://play.dqmj1.wiki"><b>Play</b></a> ·
  <a href="https://play.dqmj1.wiki/leaderboards">Leaderboards</a> ·
  <a href="https://play.dqmj1.wiki/status">Status</a> ·
  <a href="https://play.dqmj1.wiki/api/v1/openapi.json">API</a> ·
  <a href="docs/SECURITY.md">Security</a>
</p>

<p align="center">
  <a href="https://codeberg.org/FantasmaGlad/playdqmj1-server"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/icons/codeberg-white.svg"><img src="docs/icons/codeberg.svg" width="16" height="16" valign="middle" alt="Codeberg"></picture></a>&nbsp;Backup copy:&nbsp;<a href="https://codeberg.org/FantasmaGlad/playdqmj1-server">codeberg.org/FantasmaGlad/playdqmj1-server</a>
</p>

<p align="center">
  <a href="https://github.com/FantasmaGlad/playdqmj1-server/actions/workflows/ci.yml"><img src="https://github.com/FantasmaGlad/playdqmj1-server/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue" alt="License: MIT"></a>
</p>

## Install

Each [release](https://github.com/FantasmaGlad/playdqmj1-server/releases) holds one Linux archive for `x86_64` and one for `aarch64`, for glibc 2.36 or later. Its notes give the commands that check the signature, the checksum and the provenance with the [release key](https://security.dqmj1.wiki). On Debian 13, follow `deploy/README.md` in the archive, then run `playdqmj1-install server`.

From source, `playdqmj1-server --help` lists the settings:

```sh
cargo install --locked --git \
  https://github.com/FantasmaGlad/playdqmj1-server \
  playdqmj1-server
```

The server reads sixteen battle tables that [dqmj1-extract](https://github.com/FantasmaGlad/playdqmj1-reverse) takes from your own ROM. No game data is part of a release. `--server-name` is required: it is the host of the address that players open, and every login is signed for it.

```sh
dqmj1-extract tables game.nds tables
playdqmj1-server --data-dir tables \
  --server-name localhost:8080
```

By default it listens on the loopback interface only. Put a reverse proxy with TLS in front of `/ws` and `/api/v1/`, and name it with `--trusted-proxy`.

## Security

Report a vulnerability privately: [security policy](docs/SECURITY.md).

## Contributing

Read the [contributing guide](docs/CONTRIBUTING.md) and the [code of conduct](docs/CODE_OF_CONDUCT.md) first.

## Related

| Repository | Content |
| :--- | :--- |
| [playdqmj1-client](https://github.com/FantasmaGlad/playdqmj1-client) | The client, for desktop and browser |
| [playdqmj1-web](https://github.com/FantasmaGlad/playdqmj1-web) | [play.dqmj1.wiki](https://play.dqmj1.wiki) |
| [playdqmj1-core](https://github.com/FantasmaGlad/playdqmj1-core) | Formats, battles and protocol |
| [playdqmj1-reverse](https://github.com/FantasmaGlad/playdqmj1-reverse) | ROM tools and verification |
| [playdqmj1-security](https://github.com/FantasmaGlad/playdqmj1-security) | Vulnerability reports and release keys |
| [playdqmj1-wiki](https://github.com/FantasmaGlad/playdqmj1-wiki) | [dqmj1.wiki](https://dqmj1.wiki) |

## License

MIT: [LICENSE](LICENSE). It covers neither the cover art nor the game Dragon Quest Monsters: Joker: all rights to both, and to the music, belong to ARMOR PROJECT, BIRD STUDIO, SQUARE ENIX and SUGIYAMA KOBO. PlayDQMJ1 is an unofficial fan project, not affiliated with SQUARE ENIX.
