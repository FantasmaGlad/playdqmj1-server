# playdqmj1-server

Self-hosted Rust multiplayer server for PlayDQMJ1. It serves the binary WebSocket PvP endpoint `/ws` with Ed25519 and proof-of-work authentication, isolated `Vanilla` and `Untested` matchmaking queues, unranked private rooms with spectators, authoritative turn resolution via `playdqmj1-core`, and bounded SQLite WAL rating storage with lock-free leaderboard snapshots.

## Modules

| Module | Role |
| :--- | :--- |
| `auth` | CSPRNG challenges, proof-of-work checks, and strict Ed25519 verification |
| `net` | Binary WebSocket `/ws` transport, bounded send queues, frame rate limits, and IP/key quotas |
| `pvp` | Isolated `Vanilla` and `Untested` matchmaking, unranked private rooms, spectators, authoritative turn loop, turn timeouts, and symmetric integer Elo |
| `rules` | Startup loader for extracted battle tables (`DamageTbl.bin`, `TokugiDataTbl.bin`, `EnmyKindTbl.bin`) and league-specific roster validation |
| `storage` | Single-writer batched SQLite WAL persistence with active-page pruning, `max_page_count` cap, and `ArcSwap` leaderboard snapshots |

## Usage

| Option | Environment variable | Default | Role |
| :--- | :--- | :--- | :--- |
| `--bind <addr>` | `PLAYDQMJ1_BIND` | `127.0.0.1:8080` | TCP listener address for `/ws` |
| `--db <path>` | `PLAYDQMJ1_DB_PATH` | `playdqmj1.sqlite3` | SQLite WAL file path or `:memory:` |
| `--data-dir <dir>` | `PLAYDQMJ1_DATA_DIR` | required | Directory holding extracted battle tables |
| `--pow-difficulty <bits>` | `PLAYDQMJ1_POW_DIFFICULTY` | `12` | Leading zero bits required on auth proof-of-work |

## Verification

1. Run unit and end-to-end tests (`tests/pvp_e2e.rs`, `tests/storage_and_rules.rs`): `cargo test --workspace --locked`
2. Check formatting and lints: `cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings`
3. Audit locked dependencies: `cargo deny --all-features --locked check`

## Related

| Repository | Role |
| :--- | :--- |
| [playdqmj1-core](https://github.com/FantasmaGlad/playdqmj1-core) | Core formats, save handling, deterministic battle simulation, and binary protocol |
| [playdqmj1-reverse](https://github.com/FantasmaGlad/playdqmj1-reverse) | ROM extraction, inspection, and differential verification tools |
| [playdqmj1-client](https://github.com/FantasmaGlad/playdqmj1-client) | Native and WebAssembly 3D, audio, and F3 diagnostic client |
| [playdqmj1-server](https://github.com/FantasmaGlad/playdqmj1-server) | Binary WebSocket PvP server with Ed25519 auth and SQLite WAL ratings |
| [playdqmj1-web](https://github.com/FantasmaGlad/playdqmj1-web) | Static web shell, OPFS storage, and local portal views |

## License

MIT: [LICENSE](LICENSE).
