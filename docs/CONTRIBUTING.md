# Contributing

The rules are those of PlayDQMJ1: [FantasmaGlad/playdqmj1-client, CONTRIBUTING.md](https://github.com/FantasmaGlad/playdqmj1-client/blob/main/docs/CONTRIBUTING.md). Contributions are accepted under the [MIT license](../LICENSE). Vulnerabilities: [SECURITY.md](SECURITY.md).

## Build

```bash
cargo install --locked --git \
  https://github.com/FantasmaGlad/playdqmj1-server \
  playdqmj1-server
dqmj1-extract tables game.nds tables
playdqmj1-server --data-dir tables --server-name localhost:8080
```

[dqmj1-extract](https://github.com/FantasmaGlad/playdqmj1-reverse) takes the battle tables from your own ROM. `playdqmj1-server --help` lists the settings. The server listens on the loopback interface: a reverse proxy with TLS goes in front of `/ws` and `/api/v1/`, named by `--trusted-proxy`.

## Checks

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny check
shellcheck --external-sources .github/scripts/*.sh deploy/playdqmj1-*
```

CI also runs the scripts of `deploy/` and the commands of its [guide](../deploy/README.md) on a disposable host.

A change of the hub or of the transport is measured before and after:

```bash
cargo test --release --test hub_load -- --ignored --nocapture
```
