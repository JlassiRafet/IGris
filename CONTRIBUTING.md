# Contributing to IGris

Thanks for helping. A few rules keep the project easy to trust.

## Where things are

| Path | What |
|---|---|
| `crates/igris-core` | The pipeline: orchestrator, decision layer, config, git helpers. |
| `crates/igris-detect` | What is installed on the machine: agents, logins, Herdr, local models. |
| `crates/igris` | The program: the terminal app (`src/tui/`) and the commands. |
| `examples/` | The example `igris.toml` and the chat-assistant files. |
| `scripts/` | The installers, their tests, the end-to-end checks and `preview.py`. |
| `preview/` | The README images and GIFs, made by `scripts/preview.py`, with the pipeline page (`pipeline/`) and the font (`fonts/`) it uses. |
| `.github/` | CI and release workflows, issue and pull request templates. |

## Where you can help

IGris works as described, but it needs more people to try it. The most useful help:

- **Try an install on macOS or Windows** and tell us what happened. These installs are not proven yet ([#96](https://github.com/JlassiRafet/IGris/issues/96)).
- **Try other agents and chat assistants** with a small task, and tell us where it stopped or confused you.
- **Read what IGris tells you** (errors, `blocked`, `needs_approval`). If a message is unclear, open an issue with the text.
- **Pick an issue** labelled [`good first issue`](https://github.com/JlassiRafet/IGris/labels/good%20first%20issue) or [`help wanted`](https://github.com/JlassiRafet/IGris/labels/help%20wanted).

What is checked and what is still open is listed in the [CHANGELOG](CHANGELOG.md) under "Known limits".

## Testing IGris on your machine

Only Linux x86_64 is proven end to end. macOS and Windows build and pass the tests in CI; Linux arm64 is built by the release workflow but is not tested in CI. A person has not run these platforms through yet ([#96](https://github.com/JlassiRafet/IGris/issues/96)). A run from you is worth a lot, even a short one:

1. Install: the command for your system from the [README](README.md#install) (to pick a release, set `IGRIS_VERSION` to its tag: `curl ... | IGRIS_VERSION=v0.1.0 sh` on Linux and macOS, `$env:IGRIS_VERSION = 'v0.1.0'` before `irm ... | iex` in PowerShell). Then `igris --version`.
2. `igris doctor`.
3. `igris`: go through the setup. Note whether colours, boxes and mouse clicks work, and where it stopped or confused you.
4. Run the sample task at the end of the setup. You can skip it.

Then open a [platform test report](https://github.com/JlassiRafet/IGris/issues/new?template=platform.yml) and tick what worked. For every step that did not, give the exact message. You need at least one agent installed (Claude Code or Codex) and [Herdr](https://herdr.dev) for the sample task; without them, report steps 1 to 3.

Building from source instead? `cargo test` is the same check CI runs. A failure on your machine that CI does not show is a bug worth reporting.

## Reporting a problem

Open a [bug report](https://github.com/JlassiRafet/IGris/issues/new/choose). Include:

- what you did, what you expected, what you got, and the steps to repeat it;
- `igris --version` and your operating system;
- the output of `igris doctor`, with anything private removed.

Do not paste a task report or `decisions.jsonl` as they are: a report holds the task text and the end of the agents' screens, and the decision log can quote that screen too. Quote the lines that matter.

## Before you start

- A small fix (a typo, one bug with a clear cause): open the pull request.
- Anything larger, or a new feature: comment on an issue or open one first, so nobody builds what will not be merged.
- The milestone is the release being built. An issue without a milestone is not scheduled and carries no promise.

## Set up

- Rust: `rustup` installs the toolchain pinned in `rust-toolchain.toml` on the first build.

## Before you open a pull request

Run what CI runs:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo deny check
```

- A bug fix starts with a test that fails without the fix.
- New dependencies are pinned to an exact version (`=x.y.z`) and must pass `cargo deny`.
- Never commit secrets, `.env` files or personal paths.
- Platform code lives in `crates/igris-core/src/platform.rs`. Start a program with `platform::program_here(name)`, not `Command::new(name)`: on Windows, `claude` and `codex` are `.cmd` files.
- A decision model can only raise a task's risk, never lower it. Keep it that way.
- Files IGris writes under `~/.igris` stay private to the user.
- After a change to the terminal app, `cargo build && scripts/tui-e2e.sh` drives the real program in tmux. To refresh the README images, run `scripts/preview.py` (needs `tmux`, `chromium` and Pillow).

## Reviewing a pull request from someone else (maintainers)

Do not run a stranger's code on your machine as it is: tests, build scripts and proc macros all execute.

```sh
scripts/review-pr.sh <number>
```

It reads the diff first and runs nothing. A change to `Cargo.toml`, `Cargo.lock`, a `build.rs`, `.github/`, `deny.toml`, the toolchain file, the installers or `CONTRIBUTING.md` stops it (exit 3): read those lines, then run it again with `--allow-hold`. It then builds and tests the result of merging the PR into `main` inside bubblewrap (no network, read-only system, empty home), runs fmt, clippy, the tests three times (a test that passes only some of the time fails the review), `cargo deny`, and puts the base version of the changed source back to check that the new tests fail without the fix. It ends with the exact commit it tested; merge that commit only:

```sh
gh pr merge <number> --squash --match-head-commit <sha>
```

It cannot prove code for another platform or how a screen looks: read the NOTE lines it prints, and look at the CI result for that platform. `scripts/test-review-pr.sh` tests the script itself on a throwaway repository, including that the sandbox keeps a build script from writing outside its folder or opening a connection. Needs `bwrap` (bubblewrap) and `gh`; `gitleaks` and `cargo-deny` are used when installed.

## AI tools

You may use them. You are responsible for everything you submit: you must be able to explain every line, and you answer a reviewer's "why", not the tool. Say in the pull request whether AI wrote none, some or most of it.

## Branches and commits

- Branch: `<type>/<area>-<task>`, where type is `feat`, `fix`, `docs` or `chore`.
- Commit subject, one line, past tense: `<Action>: <what changed>`.
- A maintainer fixes a branch name or pull request title on merge if needed; these do not block a pull request.
- Pull requests are squash-merged once CI is green.

## Pull requests

- One topic per pull request. Say what you checked and, in one line, what you did not.
- Reference the issue with `Refs #N` when there is an issue. A maintainer closes it after checking the result.
- Do not edit `CHANGELOG.md` in a pull request. Its title is the release note: use the past tense, for example `Fixed: the install error`. When releasing, a maintainer writes the `## [x.y.z]` section, including `### Known limits` with entries; the release page is built from that section.
- The CI run of a first pull request from a fork waits for a maintainer to approve it. That is normal, not a failure.
- CodeRabbit reviews every pull request. Every comment gets an answer: a fix, or a reason you left it.
- On Windows or macOS, say what you ran there. Those platforms are still being proven ([#96](https://github.com/JlassiRafet/IGris/issues/96)).

## License

By contributing you agree your work is licensed under Apache-2.0. No CLA. Please follow the [Code of Conduct](CODE_OF_CONDUCT.md).
