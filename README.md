# playdqmj1-server

Self-hosted Rust multiplayer server for PlayDQMJ1. It serves the binary WebSocket PvP endpoint `/ws` with Ed25519 and proof-of-work authentication, isolated `Vanilla` and `Untested` matchmaking queues, unranked private rooms with spectators, authoritative turn resolution via `playdqmj1-core`, bounded SQLite WAL rating storage with lock-free leaderboard snapshots, a read-only public HTTP JSON API described by OpenAPI 3.1.0, and loopback-only health and metrics probes.

## Modules

| Module | Role |
| :--- | :--- |
| `api` | Public `/api/v1/*` JSON documents with ETag revalidation, RFC 9457 problems, cursor pagination, and cross-origin reads; loopback `/healthz`, `/readyz`, and OpenMetrics `/metrics` |
| `auth` | CSPRNG challenges, proof-of-work checks, and strict Ed25519 verification |
| `net` | Binary WebSocket `/ws` transport, bounded send queues, frame rate limits, IP/key quotas, HTTP request quotas, and trusted proxy address resolution |
| `pvp` | Isolated `Vanilla` and `Untested` matchmaking, unranked private rooms, spectators, authoritative turn loop with one lock per match, turn deadlines in a timer queue, and symmetric integer Elo |
| `rules` | Startup loader for extracted battle tables (`DamageTbl.bin`, `TokugiDataTbl.bin`, `EnmyKindTbl.bin`) and league-specific roster validation |
| `storage` | Single-writer batched SQLite WAL persistence with active-page pruning, `max_page_count` cap, `ArcSwap` leaderboard snapshots, generation notifications, and idle recovery checks after a failed write |

## Usage

| Option | Environment variable | Default | Role |
| :--- | :--- | :--- | :--- |
| `--bind <addr>` | `PLAYDQMJ1_BIND` | `127.0.0.1:8080` | Public TCP listener for `/ws` and `/api/v1/*` |
| `--admin-bind <addr>` | `PLAYDQMJ1_ADMIN_BIND` | `127.0.0.1:9090` | Loopback listener for `/healthz`, `/readyz`, and `/metrics`; non-loopback addresses are rejected |
| `--trusted-proxy <ip>` | `PLAYDQMJ1_TRUSTED_PROXY` | unset | Unicast peer allowed to set a single `X-Real-IP` header for quotas on `/ws` and `/api/v1/*`; when unset, the TCP peer address is used |
| `--db <path>` | `PLAYDQMJ1_DB_PATH` | `playdqmj1.sqlite3` | SQLite WAL file path or `:memory:` |
| `--data-dir <dir>` | `PLAYDQMJ1_DATA_DIR` | required | Directory holding extracted battle tables |
| `--pow-difficulty <bits>` | `PLAYDQMJ1_POW_DIFFICULTY` | `12` | Leading zero bits required on auth proof-of-work |

## HTTP endpoints

| Path | Listener | Content |
| :--- | :--- | :--- |
| `/api/v1/` | public | Link to the OpenAPI document |
| `/api/v1/openapi.json` | public | OpenAPI 3.1.0 contract of every public response |
| `/api/v1/leaderboards?league=<vanilla\|untested>` | public | Top 500 players per league, 50 per page, with an opaque `cursor` |
| `/api/v1/stats` | public | Ranked players and confirmed matches per league |
| `/api/v1/status` | public | Server status, authenticated identities online, and active matches |
| `/api/v1/replays` | public | Replay catalog availability |
| `/healthz` | admin | Process liveness |
| `/readyz` | admin | `503` while storage, its write queue, or leaderboard publication is degraded |
| `/metrics` | admin | OpenMetrics 1.0.0 counters and gauges |

Public responses accept `GET` and `HEAD` only, carry `ETag`, `Cache-Control`, `RateLimit-Policy`, and `RateLimit` headers, and allow anonymous cross-origin reads without credentials. After a failed SQLite write, leaderboards are served with `stale: true` and `Cache-Control: private, no-store` until a batch commits or an idle check obtains the write lock and reloads the snapshots. A storage fault that only affects later writes is reported again by the next write.

## Verification

1. Run unit and end-to-end tests (`tests/pvp_e2e.rs`, `tests/ws_lifecycle.rs`, `tests/http_api.rs`, `tests/storage_and_rules.rs`): `cargo test --workspace --locked`
2. Check formatting and lints: `cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings`
3. Audit locked dependencies: `cargo deny --all-features --locked check`
4. Measure concurrent turn resolution over loopback WebSockets: `cargo test --release --test hub_load -- --ignored --nocapture`. `HUB_LOAD_MATCHES` (default 200) and `HUB_LOAD_TURNS` (default 100, at most 199) set the load; the test prints turns per second and the p50, p99 and maximum latency of a turn.

The crate builds with the stable toolchain pinned in `rust-toolchain.toml`. Fuzz targets in `fuzz/` use the nightly toolchain named in `.github/workflows/fuzz.yml`.

## Related

| Repository | Role |
| :--- | :--- |
| [playdqmj1-core](https://github.com/FantasmaGlad/playdqmj1-core) | Core formats, save handling, deterministic battle simulation, and binary protocol |
| [playdqmj1-reverse](https://github.com/FantasmaGlad/playdqmj1-reverse) | ROM extraction, inspection, and differential verification tools |
| [playdqmj1-client](https://github.com/FantasmaGlad/playdqmj1-client) | Native and WebAssembly 3D, audio, and F3 diagnostic client |
| [playdqmj1-server](https://github.com/FantasmaGlad/playdqmj1-server) | Binary WebSocket PvP server with Ed25519 auth, SQLite WAL ratings, and public HTTP API |
| [playdqmj1-web](https://github.com/FantasmaGlad/playdqmj1-web) | Static web shell, OPFS storage, and local portal views |

## License

MIT: [LICENSE](LICENSE).
