# Contributing

The rules are those of PlayDQMJ1: [FantasmaGlad/playdqmj1-client, CONTRIBUTING.md](https://github.com/FantasmaGlad/playdqmj1-client/blob/main/docs/CONTRIBUTING.md). Contributions are accepted under the [MIT license](../LICENSE). Vulnerabilities: [SECURITY.md](SECURITY.md).

The checks a pull request must pass here:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny check
shellcheck --external-sources .github/scripts/*.sh deploy/playdqmj1-*
```

CI also runs the scripts of `deploy/` in containers and on a virtual host.

`cargo test --release --test hub_load -- --ignored --nocapture` measures the server under load, from 16 to 2,000 connections: turns per second and per second of processor, delay of a turn, results written, and memory of the server. `HUB_LOAD_CONNECTIONS` and `HUB_LOAD_TURNS` change the load. Run it before and after a change of the hub or of the transport.

The bench is a single program, whose path `cargo test --release --test hub_load --no-run` prints. Copied to another Linux machine with the same architecture and a C library at least as recent, it runs there with `./hub_load --ignored --nocapture`: it starts its own server on the loopback interface, with a database in the temporary directory, and removes both.
