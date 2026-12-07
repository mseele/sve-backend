# Agent Guidelines for SVE Backend

Rust backend service for the SVE website, deployed as an AWS Lambda.

## Commands

```bash
# Build / test / lint
cargo build
cargo test
cargo clippy --all-features
cargo fmt

# Lambda CI build
cargo build --release --locked --target aarch64-unknown-linux-musl

# Update SQLx offline metadata after query changes
cargo sqlx prepare -- --all-targets
```

## Style

- Import order: `std::`, external crates, `crate::` (blank lines between groups).
- `pub(crate)` for crate-wide items.
- PascalCase types/enums, snake_case functions/variables, SCREAMING_SNAKE_CASE constants.
- `anyhow::Result<T>`, `?`, `bail!`, `.context()` for errors.
- `i32` for DB IDs, `BigDecimal` for money, `DateTime<Utc>` for timestamps.
- Compile-time checked SQLx queries; `QueryBuilder` for dynamic queries.
- Inline `#[cfg(test)]` modules; use `pretty_assertions`.
- Log through `tracing`; never log credentials, tokens, IBANs or whole
  request/subscriber structs. Third-party verbose targets are guarded in
  `src/logging.rs`, not via `RUST_LOG`.

## Structure

- Logic: `src/logic/`
- Models: `src/models.rs`
- Routes: `src/api.rs`
- DB: `src/db.rs`

## Environment

Load from `.env` in development:

- `DATABASE_URL`
- `CAPTCHA_SECRET`
- Secrets managed via `src/logic/secrets.rs`

Run local server: `cargo run` (port 8080).

`cargo test` needs a live Postgres: `#[sqlx::test]` spins up ephemeral
`_sqlx_test_*` databases on `DATABASE_URL` (CI uses a postgres:16 service).
Locally: `brew services start postgresql@14`, then
`SQLX_OFFLINE=true DATABASE_URL=postgres://<user>@localhost:5432/postgres cargo test`.

## Git

- Always use conventional commits: `type(scope): summary`, type one of `feat fix chore refactor perf test docs style build ci`. Summary: imperative, ≤ 72 chars, no period.
- Body states what changed and why in short plain sentences. No filler or bloat.
- Commit closes an issue/ticket → end the body with `closes #<issue>`.
- One logical change per commit. Lint/format before committing, push the branch afterwards.

## Agent skills

### Issue tracker

Issues live in GitHub Issues (`mseele/sve-backend`), managed via the `gh` CLI. External PRs are not a triage surface. See `docs/agents/issue-tracker.md`.

### Triage labels

Use the default canonical label strings (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See `docs/agents/triage-labels.md`.

### Domain docs

Single-context repo: read `CONTEXT.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.
