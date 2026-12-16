# IGris: guide for coding agents and contributors

IGris is a local-first, pure-Rust command center that runs, watches and reviews coding agents. No telemetry; lightweight, fast, secure.

Status: pre-alpha. The Cargo workspace arrives with the first code, so the commands below describe the intended setup.

## Layout
- A Cargo workspace with one crate per module under `crates/`. Dependencies point down only: `cli → core, tui → the rest → contracts`.
- `crates/contracts` holds every shared type, the socket protocol and the approval mailbox format. `crates/store/migrations` holds the database schema. Changing either is an interface change: put `[interface]` in the PR title and explain it in the description.
- The binary is the `igris` package in `crates/cli`.

## Workflow
- Branch from an up-to-date `main` (`git fetch origin && git rebase origin/main`). One change per branch, one PR per change.
- Conventional Commits: `feat:`, `fix:`, `docs:`, `test:`, `refactor:`, `chore:`.
- Keep a PR to the files its change needs.

## Commands
- `cargo build --workspace` · `cargo test --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings` · `cargo fmt --all --check`
- TUI snapshots: `cargo insta test` / `cargo insta review` (needs `cargo install cargo-insta`)
- The Rust toolchain is pinned in `rust-toolchain.toml`.
- Live agent tests run only with `IGRIS_LIVE=1`, by hand, never in CI.

## Done means
- Build, test, clippy and fmt pass, and the PR shows the output.
- Every change adds tests. A bug fix adds a test that fails before the fix.

## Honesty
- Never invent an API, flag, file, crate or version. Check the code, docs.rs or the official docs, or run it.
- Say "unverified" instead of guessing. Never claim something works without running it.
- If the spec is unclear or sources disagree, stop and ask.

## Product rules
- Tasks live in the core, never in a screen. An agent never lands its own work; IGris commits with hooks off.
- No model grants a permission. An approval card never times out into a yes. Adapters claim only tested features.
- Every task ends Landed, Dropped, Failed, Stopped or Interrupted. Reports separate IGris's own runs from agent claims.

## Security
- Never log, print or commit secrets. Keys go only into the child's environment.
- Launch agents from a program and an argument list, never a shell string. Strip control sequences from agent text.
- Never send ACP `allow_always` or Codex `acceptForSession`.
- Containment is IGris's own and is never weakened silently:
  - every agent and check runs inside the per-task sandbox, with a private home, temp and runtime directories and a cleared environment;
  - never enable nested user namespaces or a weaker sandbox profile, and never fall back to running outside the sandbox without the user's explicit, labelled opt-out;
  - if the sandbox can't be set up, refuse to launch.
- Approvals cross the sandbox only through the task's file mailbox. Never add another path around it, and never let a request file act as an approval.
- Project files (agent settings, hooks, MCP config) never widen the sandbox policy. Changes to automation files (CI workflows, package scripts, hooks) need their own approval before they land.
- Host-side file operations stay beneath IGris's own roots and never follow links out of them.
- Nothing leaves the machine unless the user turned it on.
