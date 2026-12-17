<p align="center"><img src="preview/wordmark.png" alt="IGris"></p>

# IGris

IGris is a local-first command center for coding agents, written in Rust. It runs, watches and reviews agents such as Claude Code, Codex and ACP-compatible agents from one terminal interface.

> **Status: pre-alpha.** Version 0.1.0 runs a built-in fake agent from start to finish; it doesn't run real agents yet.

## What it aims to do
- **Run each task in its own boundary.** Every agent gets its own git worktree and a per-task sandbox: a private home and temp directories, no access to the rest of your machine, and network only to the hosts it needs.
- **Keep you in charge.** An agent asks before it acts outside its sandbox, and IGris shows you the exact action. Nothing is approved by default, and an agent never lands its own work.
- **Check claims against facts.** IGris runs the project's own checks before and after a task and reports what it verified itself, separately from what the agent says.
- **Stay on your machine.** No telemetry. Nothing leaves the machine unless you turn it on.

Linux comes first, then macOS. Windows is not planned for the first release.

## Install
IGris runs on Linux (x86_64) and macOS (Apple silicon). Install the latest release with:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/JlassiRafet/IGris/releases/latest/download/igris-installer.sh | sh
```

The installer checks the archive's SHA-256, puts `igris` in `$CARGO_HOME/bin` (`~/.cargo/bin` by default) and adds that folder to your `PATH`; set `IGRIS_NO_MODIFY_PATH=1` to leave your shell profile alone. Open a new terminal, then check it:

```sh
igris version
```

If it doesn't print the version you installed, another `igris` comes earlier on your `PATH`. `type -a igris` lists every `igris` in `PATH` order; remove the others or put `~/.cargo/bin` first.

To install by hand instead, download your platform's archive and `sha256.sum` from the [releases page](https://github.com/JlassiRafet/IGris/releases), check the archive against `sha256.sum`, and put the `igris` binary from the archive on your `PATH`.

To uninstall, delete the `igris` binary. IGris keeps its database and logs in `$XDG_DATA_HOME/igris` (`~/.local/share/igris` by default); delete that folder too to remove them.

## Quick start
IGris works on a git repository. A task runs the built-in fake agent, which spends no tokens:

```console
$ cd path/to/your/repo
$ igris run "write a hello file"
Task write-a-hello-file-9d77 started.
[1/3] Waiting for a free agent slot… done (0.0 s)
[2/3] Making the worktree… done (0.0 s)
[3/3] Agent working… done (0.0 s)
Ready: branch igris/write-a-hello-file-9d77 at 486886033366d7b460bcf2917d87f3e841322163.
Land card:
  merge    60e4109ce83259404b6c9387d1dd609fddd7f27a
  of       igris/write-a-hello-file-9d77 at 486886033366d7b460bcf2917d87f3e841322163
  into     main at eaea66d70a60746dacb4fb418fb7d1cc8460b592
See exactly what lands: git diff eaea66d70a60746dacb4fb418fb7d1cc8460b592 60e4109ce83259404b6c9387d1dd609fddd7f27a
  land = move main to the merge · keep = decide later · drop = drop the task
Type land, keep, drop, then Enter: land
Landed: main is now at 60e4109ce83259404b6c9387d1dd609fddd7f27a.
✓ worked
```

The agent works in its own git worktree under `.igris/worktrees/` (which IGris adds to `.git/info/exclude`), and IGris commits its change to a new branch. Your checkout is left as it was until you land.

**Landing.** When the task is ready, IGris prepares the merge of the task's branch into the branch you have checked out, without touching your checkout, and shows a land card for it. Before you answer, `git diff <into commit> <merge commit>` (the line the card prints) shows exactly what would land. Then type:

- `land` to move your branch to that merge commit. If either branch has moved since the card was shown, nothing lands and a new card is shown;
- `keep` to decide later: the task and its branch stay as they are;
- `drop` to drop the task: nothing lands, and its branch stays.

An empty line or any other word asks again: there is no default, and closed input never answers. IGris lands only onto a branch (not a detached `HEAD`) that contains the commit the task started from, and only when git can fast-forward to the merge without touching your uncommitted changes. Changes to files that run code, such as CI workflows, package scripts, git hooks or agent settings, can't land yet; the card lists them.

**Permissions.** When the agent asks before acting, `igris run` shows the request whole, with the command, paths, folder and network hosts, and asks the same way: `once` allows it this time, `task` allows this exact request for the rest of the task, `deny` refuses it, `cancel` refuses it and stops the task.

Then:

- `git log -p igris/<task>` shows the task's commit;
- `igris export <task>` prints the task's full record as JSON;
- `igris help` lists the commands.

`igris run` starts a background core that keeps the task records and keeps running after the command returns. There is no command to stop it yet; `pkill -f "igris core"` does.

## Contributing
Contributions aren't open yet. [AGENTS.md](AGENTS.md) describes how the project is built and the rules for anyone (human or agent) working on it.

## License
Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
