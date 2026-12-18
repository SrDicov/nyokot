# Ñyokot - Agent Guide

## Commands
- **Run**: `cargo run` (needs `.env`, see `.env.example`)
- **Verify** (CI order in `.github/workflows/ci.yml`): `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`
- **Audit**: `cargo audit` — config lives in `.cargo/audit.toml` (root `audit.toml` is NOT read); ignores only advisories without a compatible fix on the shipped dependency line (justified inline) — fix fixable ones by bumping the dep/lockfile, never by adding ignores
- **Release**: `cargo build --release` (Dockerfile cross-builds static `x86_64-unknown-linux-musl`)
- **Supply chain**: `cargo deny check` (`deny.toml`) and `cargo audit` (`.cargo/audit.toml`)
- **Fuzz**: `cargo +nightly fuzz run <parse_event|commands|verify_signature|truncate>` (`fuzz/`); **coverage**: `cargo llvm-cov --summary-only`; **mutants**: `cargo mutants --file <src/file.rs>`

## Architecture
- **Entry**: `src/main.rs` (thin) — lib crate (`src/lib.rs`); integration tests in `tests/` use `nyokot::…`
- **Chatry port**: `umf.rs` (envelope + `trace_path`), `adapters/` (`Adapter` trait = `BaseAdapter`), `bus.rs` (`BusMsg::Egress` only; no ingress router)
- **Commands**: `commands.rs` (pure grammar, multi-prefix from `NYOKOT_PREFIXES`, `|`-separated) + `command_exec.rs` (`handle_text` = single entry for all 3 gateways; `RepoSource` trait fakes GitHub in tests)
- **GitHub**: `github.rs` (HMAC-SHA256 over raw bytes, event parsers, App client via `get_org_installation`); `webhook.rs` resolves DB channels, dedupes `X-GitHub-Delivery` (`deliveries` table), emits `Egress` directly
- **DB**: SQLite WAL (`db.rs` + `migrations/`); `disconnect`/`pause`/`resume` are per-channel and admin-only; `connect` writes run in one transaction; write helpers take `&mut SqliteConnection`
- **Discord** (`adapters/discord.rs`): only live gateway (serenity, manual prefix dispatch — no poise); admin = owner or role with `ADMINISTRATOR`/`MANAGE_GUILD`, fail-closed
- **Stoat/Fluxer**: single `adapters/http_shim.rs` (`HttpShimAdapter`); egress POST `{BASE}/channels/{id}/messages` (shape provisional); ingress = `inbound_text()` once gateway docs land
- **Tests**: integration tests in `tests/`, plus one white-box `#[cfg(test)]` module in `src/notifier.rs` for private Outbox state; `RepoSource::list_repos` fakes GitHub and `notifier::Deliver` is a closure type alias faking HTTP — tests need no network (webhook tests bind `127.0.0.1:0`)
- **Notifier**: `Outbox` paces per channel (one task per channel, independent); `shutdown()` drains with timeout; broadcast consumers must handle `RecvError::Lagged` (skip + continue), never stop the loop
- **`docs/SPEC.md`** is the original pre-implementation design (poise/slash commands, `src/discord/`, `src/github/` layout) — it does NOT match the shipped code; trust `src/`, not the spec
- **Audit mode**: full protocol in `AUDIT.md` (delusional audit: baseline + proof bar mandatory; no changes without reproducible evidence)

## Gotchas
- Fail-closed boot: missing `GITHUB_APP_ID`/`GITHUB_PRIVATE_KEY_PATH`/`GITHUB_WEBHOOK_SECRET` → exit(1), no side effects
- `octocrab 0.55` + `jsonwebtoken 10.4`: `builder().app(id, EncodingKey)`, `apps().get_org_installation(org)`, `installation(id)` returns `Result`
- `sqlx 0.9`: `query()` takes only `&'static str` (static SQL); dynamic SQL needs `QueryBuilder` or explicit `AssertSqlSafe`
- serenity 0.12: `Member::permissions` is deprecated — role lookup via `to_partial_guild`
- `sqlx::migrate!()` embeds `migrations/`; tests use temp-file DBs (never `sqlite::memory:` with a pool)
- rustls 0.22 stack pinned by serenity 0.12.5/tungstenite 0.21 is ignored in `.cargo/audit.toml` + `deny.toml`; revisit when serenity ships rustls 0.23
- No `.env`/`*.pem`/`*.db` in repo (gitignored); license is GPL-3.0-only — keep deps MIT/Apache/BSD
