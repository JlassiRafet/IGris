# IGris: guide for coding agents and contributors

IGris is a local-first, pure-Rust command center that runs, watches and reviews coding agents. No telemetry.

## Rules
1. Tests first: for a behavior change or bug fix, write a test, show it failing, then make it pass. Docs, CI-only and dependency-only changes need none.
2. Never delete, skip, ignore or loosen a test, special-case test inputs, or swap the code under test for a mock to get green. If a test looks wrong, stop and say why.
3. Report the commands you ran and their output; mark everything else unverified. Check the real state (git, CI, files) before reporting it.
4. Never invent an API, flag, file, crate or version: check the code, docs.rs or the official docs, or run it.
5. If the spec is unclear or sources disagree, stop and ask.

## Security invariants (a change that weakens one is refused)
- Never log, print or commit secrets. Keys go only into the child's environment.
- Every agent and check runs inside the per-task sandbox, with a private home, temp and runtime folders and a cleared environment. If the sandbox can't be set up, IGris refuses to launch: no nested user namespaces, no weaker profile, no fallback outside the sandbox without the user's explicit, labelled opt-out.
- Approvals cross the sandbox only through the task's file mailbox. A request file never acts as an approval, no model grants a permission, and an approval card never times out into a yes.
- Project files (agent settings, hooks, MCP config) never widen the sandbox policy.
- Launch agents from a program and an argument list, never a shell string. Strip control sequences from agent text.
- Host-side file operations stay beneath IGris's own roots and never follow links out of them.
- An agent never lands its own work; IGris commits with hooks off.
- Never send ACP `allow_always` or Codex `acceptForSession`.
- IGris itself sends nothing off the machine unless the user turned it on.

## Product rules
- Tasks live in the core, never in a screen. Every task ends Landed, Dropped, Failed, Stopped or Interrupted.
- Reports separate IGris's own runs from agent claims. Adapters claim only tested features.

## Workflow
- [PROJECT.md](docs/PROJECT.md) holds the goal, and only the maintainer changes it. Pick the smallest task that moves directly toward it; issues are provisional.
- Branch from an up-to-date `main`. One change per branch and per PR, touching only the files it needs. Conventional Commits.
- `crates/contracts` (shared types, socket protocol, mailbox format) and `crates/store/migrations` are interfaces: a change to either has `[interface]` in the PR title and is explained in the description.
- Before a PR is called ready, a fresh session of another agent reviews and tests it in a throwaway copy. Give it the goal, these rules, a plain spec and the code; keep back your reasoning, your tests and hints. Fix the real gaps, then ask a new session, until none remain.
- Merging, tagging and releasing need the maintainer's explicit yes.
- Changes to CI workflows, package scripts or hooks need their own approval before they land.
- Crate dependencies point down only: `cli → core, tui → the rest → contracts`.

## Commands (as CI runs them)
- `cargo build --workspace --locked` · `cargo test --workspace --locked`
- `cargo clippy --workspace --all-targets --locked -- -D warnings` · `cargo fmt --all --check`
- TUI snapshots: `cargo insta test`, `cargo insta review`. Live agent tests: `IGRIS_LIVE=1`, by hand, never in CI.
- Codex's own sandbox refuses Unix sockets, so the core and CLI socket tests fail there with `Operation not permitted`: run them outside it.
- Sandbox tests need the pinned srt: `npm ci --ignore-scripts` in `crates/sandbox/srt`; without it they skip locally and fail under `CI`. On Ubuntu 24.04+ with AppArmor's user-namespace limit they check that srt refuses instead; after the [AppArmor setup](README.md#ubuntu-2404-and-later), set `IGRIS_TEST_SANDBOX=1` to run them.

## Parallel UI and core work

- Fetch before starting. Use one branch per change from current `origin/main`, for example `git worktree add --no-track -b feat/task-log ../IGris-task-log origin/main`. Keep worktrees, review patches and scripts outside Cargo's disposable `target/`.
- Before review, run `git fetch origin main` and `git rev-list --left-right --count origin/main...HEAD`. The first number counts missing commits. If behind, preserve local edits, then test the change on a fresh branch from current main. Coordinate before rewriting shared history.
- For a UI change, check the real core events and task states, run the workspace checks above and review the affected snapshots. For a core change, check what Home, the task log and approval cards show. Describe any dependency on another open change.
- For serial checks, reuse a trusted local build directory with `CARGO_TARGET_DIR="$HOME/.cache/igris-dev/build" cargo test --workspace --locked`. Keep sandboxed tasks isolated. Avoid copying build outputs into reviews.
- After merge, confirm the tip is in main with `git merge-base --is-ancestor HEAD origin/main`. Check `git status --short --ignored` for remaining work. Get owner approval before removing a worktree, then use `git worktree remove <path>` without force. Retire temporary review builds when the review ends.
