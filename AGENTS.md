# IGris: entry file for building agents

IGris is a local-first, pure-Rust command center that runs, watches and reviews coding agents. No telemetry; lightweight, fast, secure.
Deliberate ICM break: this entry file also holds the short working rules, because every task needs them.

## Where things live
| Path | What it holds |
|---|---|
| `DECISIONS.md` | every decision with its reason. **Read it first.** It wins over the design docs. |
| `PLAN.md` | §1 modules · §2 product surface · §3 interfaces · §4 milestones · §5 releases · §6 tasks · §7 pinned versions |
| `crates/<name>/CONTEXT.md` | each crate's contract: inputs, job, outputs, check |
| `_templates/` | starters to copy (a new crate's `CONTEXT.md`) |
| `reference/` | the design (HTML). Read only the sections your task's `Reads:` line names. |
| `spikes/` | throwaway risk spikes and `RESULTS.md` |

## Route by task
| If you are | Do |
|---|---|
| starting a task | read DECISIONS.md, your task in PLAN §6 and its `Reads:` sections, then the crate's `CONTEXT.md` |
| creating a crate | copy `_templates/crate-CONTEXT.md` to `crates/<name>/CONTEXT.md` and fill it in |
| making a decision | add one line to DECISIONS.md: decision · reason · source |
| versioning, patching or releasing | follow PLAN §5. It is the only home for these rules. Release only after Rafet's yes. |

## Workflow
- `git fetch origin && git rebase origin/main` first. One task per branch (`task/<n>-<slug>`), one PR per task.
- Conventional Commits (`feat:`, `fix:`, `docs:`, `test:`, `refactor:`, `chore:`).
- Touch only the files your task names (`Cargo.lock` is always allowed). If you need another file, stop and ask.
- Code against `crates/contracts` and `crates/store/migrations`. Changing either is an interface change: put `[interface]` in the PR title and add a DECISIONS.md line.

## Commands (UNVERIFIED until Task 1 pins Rust 1.100.1)
- `cargo build --workspace` · `cargo test --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings` · `cargo fmt --all --check`
- TUI snapshots: `cargo insta test` / `cargo insta review` (needs `cargo install cargo-insta`)
- Live agent tests: only with `IGRIS_LIVE=1`, by hand, never in CI

## Done means
- Build, test, clippy and fmt pass, and the PR shows the output. Every change adds tests; a bug fix adds a test that fails before the fix.
- The task's own done-check in PLAN §6 passes.

## Honesty
- Never invent an API, flag, file, crate or version. Check the code, docs.rs or the official docs, or run it.
- Say "unverified" instead of guessing. Never claim something works without running it.
- If the spec is unclear or sources disagree, stop and ask.

## Fixed product rules
- Tasks live in the core, never in a screen. An agent never lands its own work; IGris commits with hooks off.
- No model grants a permission. A card never times out into a yes. Adapters claim only tested features.
- Every task ends Landed, Dropped, Failed, Stopped or Interrupted. Reports separate IGris's own runs from agent claims.
- Commands, output and cleanup follow PLAN §2.

## Security
- Never log, print or commit secrets. Keys go only into the child's env.
- Launch agents from a program and an argument list, never a shell string. Strip control sequences from agent text.
- Never send ACP `allow_always` or Codex `acceptForSession`. Approvals cross the sandbox only through the file mailbox.
- Nothing leaves the machine unless the user turned it on.
