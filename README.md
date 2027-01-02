<p align="center"><img src="preview/wordmark.png" alt="IGris"></p>

# IGris

IGris is a local-first command center for coding agents, written in Rust. It runs, watches and reviews agents such as Claude Code, Codex and ACP-compatible agents from one terminal interface.

> **Status: pre-alpha.** Version 0.5.0 runs Claude Code on Linux inside each task's sandbox, lets it hand parts of a task to child tasks, runs your own check on the merge, and lands its work locally on your yes. A built-in fake agent still runs anywhere, without tokens. `main` also runs [Codex](#running-codex), not yet released.

## What it aims to do
- **Run each task in its own boundary.** Every agent gets its own git worktree and a per-task sandbox: a private home and temp directories, its task workspace and the system resources it is allowed, and network only to the hosts it needs. Unrelated files, credentials and processes on your machine, and other tasks, are restricted.
- **Keep you in charge.** An agent works in its own copy of your repo: it edits files and runs commands there without asking, and the sandbox limits what they can reach. Anything else it asks for comes to you with the exact action. An agent never lands its own work: you review the whole change first.
- **Check claims against facts.** IGris runs the check you name on each task's commit and reports what it verified itself, separately from what the agent says.
- **Stay on your machine.** IGris runs locally and collects no telemetry; it sends nothing off the machine unless you turn it on. Agents talk to the providers you configure, limited by the task's network policy.

Linux comes first, then macOS. Windows is not planned for the first release.

## Install
IGris runs on Linux (x86_64) and macOS (Apple silicon). Install the latest release with:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/JlassiRafet/IGris/releases/latest/download/igris-installer.sh | sh
```

On Linux it picks a build for your system's glibc, or a static one if glibc is too old or missing. It needs `curl`, `tar` and `xz`.

The installer checks the archive's SHA-256, puts `igris` in `$CARGO_HOME/bin` (`~/.cargo/bin` by default) and adds that folder to your `PATH`; set `IGRIS_NO_MODIFY_PATH=1` to leave your shell profile alone. Open a new terminal, then check it:

```sh
igris version
```

If it doesn't print the version you installed, another `igris` comes earlier on your `PATH`. `type -a igris` lists every `igris` in `PATH` order; remove the others or put `~/.cargo/bin` first.

`igris doctor` checks what IGris needs to run agents and prints each ✗ with its fix. In a terminal it offers to install the sandbox runtime (srt) with npm; it installs nothing unless you answer y.

**Upgrading from 0.4.0 or older.** An older core and this version refuse each other. Stop the old core first (its running tasks stop too; finished tasks, cards and their branches are kept):

```sh
pkill -f "igris core"
```

Then run `igris doctor` and answer y to update the sandbox runtime, and start `igris` again. The new core upgrades IGris's database, which older versions then can't open; copy `~/.local/share/igris` first if you may want to go back.

To install by hand instead, download your platform's archive and `sha256.sum` from the [releases page](https://github.com/JlassiRafet/IGris/releases), check the archive against `sha256.sum`, and put the `igris` binary from the archive on your `PATH`.

To uninstall, delete the `igris` binary. IGris keeps its database and logs in `$XDG_DATA_HOME/igris` (`~/.local/share/igris` by default); delete that folder too to remove them.

## Quick start
IGris works on a git repository. Open it there:

```console
$ cd path/to/your/repo
$ igris
```

`igris` opens a full-screen terminal interface and starts IGris's background core if it isn't running. Type what the agent should do in the input line and press Enter. The task runs Claude Code or [Codex](#running-codex) once one is set up (see [Running Claude Code](#running-claude-code)); otherwise it runs the built-in fake agent, which spends no tokens. Home lists every task with its state; each task also gets a tab with its live log (Ctrl+←/→ or Alt+1…9 switch tabs). A task is called by its title, the first sentence or line of what you typed; where two open tasks look the same, the end of each one's id follows.

On Home, Tab moves between the input and the task list. In the list, ↑/↓ (or Home/End) select a task and Enter opens it; Tab in a task goes back to the list. Clicking a task selects it too, and the mouse wheel over the list moves the selection. In a window at least 110 columns wide, each task has two rows: its title and state, then its agent, its time and, while its land card is open, the size of its change (`+added -removed`), and an empty row sets tasks apart while all of them fit. The selected task is a solid block and has a pane beside the list, with its title, the id its branch `igris/<id>` is named after, and two tabs: **Activity**, its log, and **Diff**, the changes its land card would land, file by file. In the list ←/→ switch between them, as does a click on a tab, and PgUp/PgDn or the mouse wheel over the pane scroll what it shows. Typing in the list goes to the input, so you can always start a new task.

One accent colour, your terminal's magenta, marks what has focus or is shown: the tab, the selected task, the card or the input bar. Red is for what needs you or failed, green for what is verified. The last line shows the keys that work now, the likeliest first; in a narrow window some are left out, but never the last, which is the way out.

In a running task's tab, type a follow-up and press Enter. The core queues up to 16 messages in order. Each starts a new turn in the same session after the previous turn succeeds. The task log records when a message is queued and when its turn starts. Stopping the task discards any waiting messages.

When the task is Ready, type a reply in its tab to continue it: answer the agent's question, or ask for a change after reading the diff. The agent picks up the same conversation in the same worktree, and a new land card shows the whole change. If the reply fails or you stop it, the task is Ready again with the commit it had.

A task that failed, that you stopped, or that was cut off when the core ended isn't lost: open it and send a message, such as "go on". It continues in the same worktree with what was done so far, and in the same conversation if the agent had begun one; otherwise it gets the task's text again with your message.

The agent works in its own git worktree under `.igris/worktrees/` (which IGris adds to `.git/info/exclude`), and IGris commits its change to a new branch. Your checkout is left as it was until you land.

**Child tasks.** Claude Code can hand separate parts of a task to other agents that work at the same time; ask for it, or let it decide. Each part becomes a child task with its own worktree, sandbox and log, which Home shows as `working · for <parent task>`. A child starts from the commit its parent started from. When it is done, the parent's agent gets its report and a patch, applies what it wants, and answers for the whole: a child never lands by itself, and you review one change, the parent's. Children's permission requests come to you like any other. A task can start up to 8 children, and a child can't start its own. Children still at work when their parent's run ends are stopped, and finished ones close when the parent lands or is dropped; the unfinished files of a stopped or failed child go then too.

Two agents of each kind work at a time and more wait their turn; one that waits for its child leaves its place to it.

**Don't run git inside a task's worktree.** Its files are the agent's, and an agent can leave a repo there whose settings run commands when you run git in that folder. IGris's own git never reads them, and after each run IGris removes the repos it finds, but that is best effort. Look at a task's changes through IGris (or `git log -p igris/<task>` in your own checkout), and consider `git config --global safe.bareRepository explicit`.

**Cards.** When IGris needs your answer, a card appears above the input, or at the bottom of the selected task's pane in a wide window. There, if only other tasks have cards, a line above the input says how many wait. Nothing is ever approved for you:

1. press Ctrl+N, or click the card, to give it focus (↑/↓ move between cards). Home shows the selected task's card first. Ctrl+N again goes on to the next card; in a task's tab it goes on to the next task that has one;
2. pick a button with ←/→ or its letter. A letter only picks, and nothing is picked at first;
3. press Enter to confirm. Esc returns to the input and leaves the card open.

A request too long for the window is cut, and the card's lower border says which lines show. With the card in focus, PgUp/PgDn, Home/End or the mouse wheel scroll it; its buttons always stay on screen. In a wide window the wheel scrolls the log or diff instead while it is over that, and PgUp/PgDn do when the card shows whole. Tab opens the task's log over the screen without answering, and Esc returns to the card.

**Permissions.** When the agent asks before acting, the card shows the request whole: the command or paths, the folder and any network hosts. Its buttons:

- **Allow once** allows it this time;
- **Allow this command for this task** allows this exact request for the rest of the task;
- **Deny** refuses it;
- **Cancel task** refuses it and stops the task.

An unanswered permission card stays open while the agent is waiting. When the agent's run ends, IGris closes any that are left as denied.

**Landing.** When the task is ready, IGris prepares the merge of the task's branch into the branch you have checked out, without touching your checkout, and shows a land card for it. The card names each commit by git's short id and its subject:

- the proposed merge (git has the commit, but no branch points to it until you land);
- the task's commit;
- the current commit of the branch it lands into.

It also gives the size of the change. The short ids are only for reading: IGris binds the card to the full ids, and lands exactly the merge the card showed. Its buttons:

- **Land** moves your branch to that merge commit. If either branch has moved since the card was shown, nothing lands and a new card is shown;
- **Drop** drops the task: nothing lands, and its branch stays;
- **View diff** shows what git recorded for each commit (full ids, parents, author, committer, dates and full messages; git records these as given, so they don't prove who did the work), then `git diff` from the target commit to the proposed merge, which is exactly what lands. Each file starts with one row in place of git's header lines: its path (`old → new` for a rename), `+added -removed`, and whether it is new, deleted, copied, binary, a symlink or submodule, or its mode changed. Any header line that row doesn't cover is shown as git printed it. Each line has its old and new number, added and removed lines are tinted and keep their `+` and `-`, the part that differs in a replaced line is bold on a stronger tint, and long lines wrap. The changed files are listed with their counts: beside the diff in a window at least 110 columns wide, above it in a narrower one. `n` and `p`, or a click on a file, jump between files. A diff too long for the card says it was cut short, and how to see all of it. Esc closes it.

**When your branch has changed the same lines**, git can't merge the task by itself, and a card names the files. **Have it resolved** (or any reply) merges your branch into the task's worktree and gives the agent the conflicts to resolve. IGris commits the result as a merge once no conflict markers are left; your check runs on it, and you review it on a new land card.

To decide later, leave the card open. IGris lands only onto a branch (not a detached `HEAD`) that contains the commit the task started from, and only when git can fast-forward to the merge without touching your uncommitted changes. A task that changed nothing shows "nothing to land" with Drop.

**Your check.** Name the command that must pass before a task lands, once per repo:

```sh
git config igris.check "cargo test --offline"
```

After each commit, a reply's too, IGris runs it with `sh -c` in its own sandbox, on a fresh checkout of the merge that would land: not in the agent's worktree, and without your uncommitted files. It runs on Linux only for now, without network, for at most 30 minutes. Esc twice in the task's tab ends it and keeps the task. The land card says whether it passed; if it failed or didn't finish, the task's log shows the end of its output and where all of it is, and landing takes an explicit **Land anyway**. **Have it fixed** on that card sends the agent back to work; as with any reply you type then, IGris adds how the check went and the end of its output. If your branch has moved since then, **Land** lands nothing yet: IGris first runs the check on the new merge, then shows a new card for it. The agent can't change the command (IGris ignores files your git config includes, since one could be in the repo), but it can change the tests and scripts the command runs, so read the diff too.

Without `igris.check`, nothing is checked and the card says so.

**Your tools.** An agent and your check see only the programs in `/usr`. Name any other folder a repo's tasks need, such as a toolchain in your home:

```sh
git config --add igris.read ~/.cargo/bin
git config --add igris.read ~/.cargo/registry
git config --add igris.read ~/.rustup
```

Each is read-only, is found at the same place under the task's own `~`, and joins its `PATH` if it is on yours. Tasks have no network for downloads, so fetch dependencies yourself first (`cargo fetch`). Name what is inside `~/.cache`, `~/.config` or `~/.local/share`, not those folders themselves: a task has its own. Like the check, this lives only in your git config.

An agent sends what it reads to its model's provider, so name nothing that holds secrets: `~/.cargo` itself can hold your crates.io token.

**Automation changes.** If the task adds, changes, renames or deletes a file that runs code (CI workflows, package scripts, git hooks, agent settings), or changes a file's mode, the land card offers **Review automation changes** instead of Land. Review shows those changes in the same view and asks you to approve them, for that exact commit. Approving lands nothing; Land then appears on the land card. If the task's branch moves, the approval no longer counts.

**Quitting.** Press Ctrl+C twice on an empty input. IGris names what is still running or waiting, then asks:

- **Quit** closes the screen; running tasks keep running in the core;
- **Stay** keeps the screen open;
- **Quit and stop the core** is offered when nothing is running. It stops the core; ready tasks and their cards are kept for next time.

The core otherwise keeps running after you quit, and `igris` reconnects to it. `git log -p igris/<task>` shows a task's commit, and `igris help` lists the commands.

## Running Claude Code
IGris runs Claude Code inside each task's sandbox. It offers Claude Code on the combination IGris's own tests ran it on, with Claude Code at the tested version or newer:

| | Tested |
|---|---|
| System | Linux (x86_64) with unprivileged user namespaces ([Ubuntu 24.04 and later](#ubuntu-2404-and-later) need one step first) |
| Sandbox | srt 0.0.83 (bubblewrap) |
| Claude Code | 2.1.355; a newer version runs, marked "tested with 2.1.355" |
| Node.js (runs srt) | 22.12.0 or newer |

Anywhere else, `/model` says why Claude Code isn't offered, and new tasks run the fake agent. macOS runs IGris's sandbox tests in CI, but not Claude Code yet.

1. **Install Claude Code and sign in with its own login**: run `claude`, then `/login`. This version uses Claude's own login only; using your own API key instead comes later. IGris uses the login Claude keeps in `$CLAUDE_CONFIG_DIR`, or `~/.claude` by default. IGris never opens that file; the task's sandbox can read it but not change it. IGris looks for `claude` at `$IGRIS_CLAUDE`, then `~/.local/bin/claude`, then on your `PATH`.
2. **Run `igris doctor` in a terminal.** It checks bubblewrap, socat, ripgrep, bash, which, Node.js, git, user namespaces, the runtime folder, Claude Code and its version, and the sign-in. It offers to install srt 0.0.83 into IGris's data folder with `npm ci` from the lockfile built into `igris`; answer y.
3. **Open `igris` in your repo.** Claude Code is the agent for new tasks when it is offered. Type `/model` and press Enter to see the agents and pick one.

Inside the sandbox Claude Code can write only to its task's worktree and its own private home, and reach only api.anthropic.com, claude.ai and platform.claude.com. It edits files in its worktree and runs commands, such as your build and tests, without asking: the sandbox, not a card, limits what a command can reach, and the diff you review before anything lands shows what changed in the worktree. The rest comes to you as a card, such as editing a file outside the worktree, or changing files Claude Code protects, such as `.git` and `.claude`. The sandbox's own limits hold even after you allow one: a repo's `.claude` folder stays read-only. Before each launch IGris checks the task's sandbox with its own probe: if the sandbox can't be set up or the check fails, Claude Code doesn't start and the task says why. A Claude Code task uses your own Claude plan or account.

Claude Code and Codex currently run in Build mode. The fake agent also offers Plan, Ask, and Review for read-only demos.

## Running Codex
IGris also runs Codex, on Linux, in the same sandbox and with the same check before each launch. It was tested with Codex 0.175.0; a newer version runs, marked "tested with 0.175.0".

1. **Install Codex and sign in with ChatGPT**: run `codex login`. An OpenAI API key doesn't work in this version. IGris uses the sign-in in `$CODEX_HOME`, or `~/.codex` by default, and looks for Codex at `$IGRIS_CODEX`, then on your `PATH`.
2. **Pick it**: type `/model` in `igris`, press Enter and choose Codex. Claude Code stays the default when both are there. `igris doctor` says whether Codex can run.

What differs from Claude Code:

- **It never asks for permission.** Codex can't ask while it works for IGris, so there are no permission cards: what the sandbox doesn't allow just doesn't work. Its writes reach only its worktree and its own private home (elsewhere they fail, or go to a throwaway folder that ends with the run), and it can connect only to chatgpt.com. Its web search is off, because it runs at OpenAI, outside the sandbox. You still review the whole change before it lands.
- **It can't start child tasks** yet. Codex's own sub-agents work, inside the task's sandbox; the log shows only that Codex waits for them.
- **Your sign-in.** IGris reads Codex's `auth.json` and gives the task a copy of the run's tokens only: not the token that renews them, nor an API key or any other credential in the file; the copy is deleted when the run ends. When your sign-in has less than 12 hours left, IGris first has your own Codex renew it. If that doesn't work and more than an hour is left, the task starts and its log says so; otherwise it doesn't start. Your Codex settings aren't used, but your `~/.codex/AGENTS.md` is.

### Ubuntu 24.04 and later
Ubuntu limits user namespaces through AppArmor, which stops the sandbox until you allow them for bubblewrap. IGris changes nothing on your system, so this step is yours:

```sh
sudo tee /etc/apparmor.d/bwrap > /dev/null <<'EOF'
abi <abi/4.0>,
include <tunables/global>

profile bwrap /usr/bin/bwrap flags=(unconfined) {
  userns,
  include if exists <local/bwrap>
}
EOF
# Newer releases ship a stricter profile for bwrap, which would win over this one.
if [ -e /etc/apparmor.d/bwrap-userns-restrict ]; then
  sudo ln -sf /etc/apparmor.d/bwrap-userns-restrict /etc/apparmor.d/disable/
  sudo apparmor_parser -R /etc/apparmor.d/bwrap-userns-restrict
fi
sudo systemctl reload apparmor
```

The profile is the one [Claude Code's own docs](https://code.claude.com/docs/en/sandbox-troubleshooting) give. Ubuntu's limit stays on for every other program, but any program you run can then use `bwrap` to get a user namespace, and what Flatpak and others run through `bwrap` loses that stricter profile. `igris doctor` tells you whether it worked.

To undo it, delete `/etc/apparmor.d/bwrap` and `/etc/apparmor.d/disable/bwrap-userns-restrict`, then restart.

## Contributing
Bug reports and ideas are welcome as issues; pull requests aren't accepted yet. See [CONTRIBUTING.md](CONTRIBUTING.md). [PROJECT.md](PROJECT.md) describes where IGris is headed. [AGENTS.md](AGENTS.md) describes how the project is built and the rules for anyone (human or agent) working on it.

## License
Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
