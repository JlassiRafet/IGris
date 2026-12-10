<p align="center"><img src="preview/wordmark.png" alt="IGris" width="440"></p>

<p align="center"><b>The multi-agent orchestrator for your terminal.</b><br>Ask, decide, build, review, check, report: one pipeline, on your own machine.</p>

<p align="center">
  <a href="https://github.com/JlassiRafet/IGris/releases"><img alt="Release" src="https://img.shields.io/github/v/release/JlassiRafet/IGris?include_prereleases&color=7c5cff"></a>
  <a href="https://github.com/JlassiRafet/IGris/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/JlassiRafet/IGris/ci.yml?branch=main&label=CI"></a>
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue"></a>
  <img alt="Tested in CI on Linux, macOS and Windows" src="https://img.shields.io/badge/CI-Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-lightgrey">
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#set-it-up">Set up</a> ·
  <a href="#how-a-task-runs">How a task runs</a> ·
  <a href="#chat-assistants">Chat assistants</a> ·
  <a href="#commands">Commands</a> ·
  <a href="#faq">FAQ</a>
</p>

<p align="center"><img src="preview/igris.gif" alt="IGris setup: the agents, the decision layer, the check command, the config as a diff, then done"></p>

IGris runs a small team of AI coding agents and keeps them honest. You give it a task. One agent builds it in its own git worktree, another reviews the diff, and a command you choose (`cargo test`, `npm test`, anything) decides if the work is done. Risky work waits for your yes.

- **One pipeline:** ask, decide, build, review, check, report.
- **A decision layer judges risk first:** built-in rules by default, or a small local or hosted model that can only raise the risk, never lower it.
- **One agent is enough:** it reviews its own work in a fresh session. Two different agents are better.
- **Your tests decide:** done means an approving review and a passing check command.
- **Risky work asks first:** only the commit that was reviewed and checked can be merged.
- **Your own subscriptions:** IGris does not resell or proxy any model, and it has no telemetry.
- **Ask from any device:** connect a chat assistant and send tasks from your phone while the work runs on your machine.
- **One command installs it, nine questions set it up.**

## Install

No Rust and no administrator rights needed. The installer checks the download's SHA-256.

**macOS and Linux**

```sh
curl -fsSL https://raw.githubusercontent.com/JlassiRafet/IGris/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/JlassiRafet/IGris/main/scripts/install.ps1 | iex
```

**From source** (needs Rust)

```sh
cargo install --git https://github.com/JlassiRafet/IGris --tag v0.1.2 igris
```

This builds the release `v0.1.2`. Without `--tag` it builds the `main` branch, which can be ahead of the latest release and may hold unreleased changes.

Set `IGRIS_VERSION` (for example `v0.1.0`) to pick a version. On Linux the download needs glibc 2.35 or newer; on an older system, build from source.

Only Linux x86_64 is proven end to end. macOS and Windows build and pass the tests in CI, but their installs and key presses are not proven yet: if you try one, send a [platform test report](https://github.com/JlassiRafet/IGris/issues/new?template=platform.yml) with what happened.

Then open a terminal in a git repository and run:

```sh
igris
```

## Set it up

`igris` asks one question at a time. `Enter` answers, the arrow keys choose, `←` goes back, `q` quits. A click works too.

<p align="center"><img src="preview/setup-1-workspace.png" alt="Workspace question: Herdr runs your agents side by side" width="780"></p>

1. **Workspace:** [Herdr](https://herdr.dev) runs each AI coding agent in its own terminal pane.
2. **Assistant:** A chat assistant sends remote requests, or choose Terminal only.
3. **Builder:** An AI coding tool writes the code.
4. **Reviewer:** An AI coding tool reads the changes; it can be the builder in a new session.
5. **Decision:** Built-in Rules, Laya (a small model on your machine), or hosted Jev judge risk; Jev sends the task text off your machine.
6. **Checks:** The command that proves a task is done; IGris proposes one from your repository files. See below.
7. **Test tools:** a quick live check of each tool you picked.
8. **Save:** the change to `igris.toml`, shown as a diff. Nothing is written before your yes.
9. **Try it:** a small sample task. You can skip it.

<details>
<summary>A screenshot of every step</summary>

**2. Assistant: Terminal only, Hermes Agent or OpenClaw**

<img src="preview/setup-2-assistant.png" alt="2. Assistant: Terminal only, Hermes Agent or OpenClaw" width="780">

**3. Builder: the agents found on this machine, ready ones first**

<img src="preview/setup-3-builder.png" alt="3. Builder: the agents found on this machine, ready ones first" width="780">

**4. Reviewer: a different agent, or the same one in a new session**

<img src="preview/setup-4-reviewer.png" alt="4. Reviewer: a different agent, or the same one in a new session" width="780">

**5. Decision: Rules, Laya or Jev**

<img src="preview/setup-5-decision.png" alt="5. Decision: Rules, Laya or Jev" width="780">

**6. Checks: the command that proves a task is done**

<img src="preview/setup-6-checks.png" alt="6. Checks: the command that proves a task is done" width="780">

**7. Test tools: a live check of each tool**

<img src="preview/setup-7-test-tools.png" alt="7. Test tools: a live check of each tool" width="780">

**8. Save: the new igris.toml as a diff**

<img src="preview/setup-8-save.png" alt="8. Save: the new igris.toml as a diff" width="780">

**9. Try it: the sample task**

<img src="preview/setup-9-try-it.png" alt="9. Try it: the sample task" width="780">

**Done: the next steps**

<img src="preview/setup-done.png" alt="Done: the next steps" width="780">

</details>

**Which check command is proposed.** Proposing a command only reads files in your repository. `Cargo.toml` proposes `cargo test`, a `package.json` with a real `test` script proposes `npm test`, `pyproject.toml` proposes `pytest`, and `go.mod` proposes `go test ./...`. A repository with none of these gets no proposal and you type your own. It is one command per language, with no monorepo awareness. Setup never runs your check command: it is saved to `igris.toml` only after your yes on the diff, and it runs only inside a task, in its own pane.

Setup scans this machine at startup and refreshes tool status in the background after an agent choice, a successful install in IGris, or a login session. Press `r` to scan again after changes you make outside IGris.

Later, `igris --home` opens Home, which lists this repository's tasks (arrows or a click select one; its status, reason and next step show below, with its log following live), starts and approves tasks (`n` types a new task, `a` approves a task that waits for your yes after a box shows the reason, the commit and the risky paths, or, for a task held before it started, shows the whole task text and starts exactly that text on your yes (a task whose text cannot be shown whole, or a window too small for it, is started from a shell instead), `o` opens the task's agent in Herdr; on Windows Herdr cannot attach yet, so Home names the agent to look for in Herdr), and a dashboard of six screens (keys 1 to 6) to change one tool without going through every question again. Enter on the last setup screen opens Home too. Opening Verify uses the latest scan to check tools that still need a result. Press `r` on Verify to request a fresh scan and then rerun all live checks. If a scan is already running, the fresh scan starts when it finishes. Review stays locked through the requested scan and until the chosen tools are verified or skipped where allowed.

To connect Codex with an API key, choose **Store a key** in guided setup or **API key** under Tools. Type or paste into the masked field and press Enter. IGris sends the key on stdin to `codex login --with-api-key`. Press Esc to clear the field or cancel a pending store. The store has a 30-second deadline. After a successful store, or if the command starts but its exit status is unavailable, IGris scans again using `codex login status`. If you quit while storage is pending, IGris reports that the result is unknown; the next launch scans login status again. Codex manages its own credentials.

## How a task runs

```sh
igris run --task "fix the failing cart test"
```

IGris decides how risky the task is, starts the builder in its own worktree, has the reviewer read the diff, then runs your check command. The result is one JSON document, and the exit code says where it ended:

| Exit code | Meaning |
|---|---|
| `0` | Done: approved and the checks passed. `igris merge <id>` merges it. |
| `3` | Not done. Read `status`: `needs_approval`, `blocked` or `failed`. |
| `1` | The command could not run. |
| `2` | Wrong use. |

While a task runs, `igris log <id> --follow` prints its steps as they happen, one JSON object per line (decided, build started, files changed, review verdict, checks result, and how it ended). Without `--follow` it prints what is there. The events never hold an agent's screen text; they are written to `~/.igris/runs/<id>/events.jsonl`, readable by you alone on Linux and macOS, and the format is in `crates/igris-core/src/events.rs`. A task from an older build has none.

### Being told when a task needs you

`igris events --follow` does the same for every task at once, on one stream, and prints only what needs you: a task that needs your yes, is blocked, failed, finished checked or merged, and a failed or timed-out check. `--all` adds the other events, and `--since <unix-seconds>` skips older ones. Each line is the task's event plus `v` (the format version, 1), `id` (`<task>:<line number>`, the same every time for a file that is only appended to), `run` (the task), `repo` (the repository's folder name) and `text`, one sentence of at most 120 characters built from fixed wording. `text` holds no task text, no agent screen text and no file names: why a task needs your yes is one of a few fixed phrases (risky files, a risky word, the decision layer's doubt), and the reasons of blocked and failed tasks are not printed (`igris status <id>` shows them). Changed files are counted, not named. Events within one task are in file order; across tasks they follow the clock within each read, and a very large backlog arrives in chunks.

IGris sends nothing itself. Pipe the stream into the notifier you already use. After a restart, read everything again (no `--since`) and drop the `id`s you have already shown: that is the only catch-up that cannot miss an event. Keep the `id` when you pipe:

```sh
seen="$HOME/.cache/igris-events-seen"; touch "$seen"
igris events --follow | jq --unbuffered -r '[.id, .text] | @tsv' | while IFS=$'\t' read -r id text; do
  grep -qxF "$id" "$seen" || { echo "$id" >> "$seen"; notify-send IGris "$text"; }
done
```

If an event file is replaced or cut short, `igris events` says so on stderr and reads it again from its start, so ids can repeat.

To act on a notification from your phone, SSH into the machine, run `igris --home`, and press `a` on the task. The approval stays on the machine that runs IGris. A task that has not started yet (it needs a yes before it begins) is approved the same way: `a` shows its text and starts it as a new run. Events are recorded best effort: one that could not be written is not replayed.

<p align="center"><img src="preview/how-it-runs.gif" alt="One task from request to report: decide, build, review, check"></p>

**Risky work asks first.** Words like migration, auth, token, SQL or release stop a task before any work and ask. A finished task that touches risky files (`.env`, SQL, migrations, auth, `igris.toml`, `.github`) ends as `needs_approval`, and `igris merge <id> --approved` is your yes. A yes given when you start a task (`igris run --approved`) covers starting it, not the files it later changes: if it touches risky files it still ends as `needs_approval` and waits for `igris merge <id> --approved` on that exact commit. The lists live in `igris.toml`, so you can change them for your project. A config that sets its own lists keeps them, so add the newer words and paths to an existing config.

**Blocked.** An agent sometimes asks a question in its pane, for example whether to trust a folder. IGris reports `blocked`. Answer in Herdr, then run `igris continue <id>`. With `--yes`, IGris answers the known folder-trust dialogs for you; any other question is always yours. Codex in its default mode can ask before it runs its own commit, which ends the task as `blocked` near the end: answer in its pane and run `igris continue <id>`. `--yes` does not answer that question. IGris never changes an agent's permission mode.

**Stalled prompts.** If Herdr accepts a prompt but sees no activity within five seconds, IGris reports a stall. Check the pane, then run `igris continue <id>`. It waits for the agent to settle and looks for the current request's completion marker before retrying a build or fix. If a stalled build changed the worktree without a completion reply, add the requested tagged `DONE` reply in the builder's pane before continuing. For an older report without a build marker or baseline, commit or discard worktree changes and continue; committed work proceeds to review, while a clean worktree at the base retries the build. Before retrying a fix, IGris repeats the review if the commit or worktree changed, and reruns failed checks. A recovered review verdict must match the request and the same commit.

**Codex startup.** If the agent running in the pane still shows “Waiting for startup” after a short wait, IGris blocks before sending a new prompt. Wait for its input box, then run `igris continue <id>`. Before delivering a queued fix, IGris reuses review findings only for the same clean commit and reruns failed checks to get a fresh result. A discarded fix uses no round.

**A reviewer that cannot review.** If the reviewer cannot read the work at all (a usage limit, a folder that does not exist, commands it is not allowed to run), it answers `CANNOT` with its reason. That is not a request for changes: no fix round is spent, the builder is not asked to fix anything, and the task is `blocked` with the reviewer's reason in `reason`. Fix the cause, then run `igris continue <id>` to ask the reviewer again.

## Chat assistants

A chat assistant can take your request from a chat app and run it through IGris. [Hermes Agent](https://hermes-agent.nousresearch.com) and [OpenClaw](https://docs.openclaw.ai) are supported out of the box; setup shows what to add.

- **Hermes:** copy [`examples/hermes/igris/SKILL.md`](examples/hermes/igris/SKILL.md) to `~/.hermes/skills/igris/SKILL.md`.
- **OpenClaw:** add the two lines in [`examples/openclaw/AGENTS.md`](examples/openclaw/AGENTS.md) to `AGENTS.md` in your OpenClaw workspace.

Any assistant that can run a terminal command can call `igris run`. It needs a model that can call tools. Read an assistant's first runs before you trust it.

## Commands

Results are JSON on stdout, and the exit code says what happened.

| Command | What it does |
|---|---|
| `igris` | The guided setup. |
| `igris doctor` | Checks the config, Herdr, the agents and the repository. |
| `igris run --task "…"` | Runs one task: build, review, check. |
| `igris status [id]` | Lists task history with agents, duration and reason, or shows one full report. |
| `igris log <id> [--follow]` | Prints the events of one run. |
| `igris events [--follow] [--since <time>] [--all]` | Prints the events that need you, from every task, for a notifier. |
| `igris continue <id>` | Continues a blocked or interrupted task. |
| `igris merge <id>` | Merges a finished task into its base branch (fast-forward only). |

The history measures `seconds` between the first and last valid events. It shows `null` if timing is unavailable, including when the report ID disagrees with its filename or the event file exceeds 1 MiB. `igris log <id>` can still print the full event log.

`igris --no-mouse` keeps your terminal's own text selection. Press `?` in the app to see every key.

## FAQ

**Which agents work?** Claude Code and Codex CLI are tested. Others are detected and can be chosen; setup runs a live check before it relies on one.

**Does my code leave my machine?** Only as your own agents send it to their own providers. IGris has no network library. With Jev as the decision backend, the task text goes to Jev's service, and the setup says so. Rules and Laya stay local.

**Is it safe to let agents write code?** Each task runs in its own git worktree, the reviewer sees the committed diff, and only that commit can merge. Task reports are readable by you alone. See [SECURITY.md](SECURITY.md).

**Can an assistant merge by itself?** Its instructions say to wait for your yes, but that is an instruction, not a lock. IGris refuses to merge a task that finished on risky files without `--approved`, though it cannot tell who passed the flag, and a yes given at the start of a task does not cover the risky files it later changes. A green task that is not risky merges when anyone runs `igris merge <id>`.

**Something went wrong.** Run `igris doctor` and open an issue with its output.

## More

[CONTRIBUTING.md](CONTRIBUTING.md) · [CHANGELOG.md](CHANGELOG.md) · [SECURITY.md](SECURITY.md) · Apache-2.0, see [LICENSE](LICENSE) and [NOTICE](NOTICE).
