# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.5.0] - 2026-12-31

### Breaking

- A running 0.4.0 core and this version refuse each other: stop the old one with `pkill -f "igris core"`, then start `igris`.
- The database is upgraded when the new core first starts, and 0.4.0 can't open it afterwards. Copy `~/.local/share/igris` first if you may want to go back.
- The sandbox runtime has to be installed again, for its security update: run `igris doctor` in a terminal and answer y.
- Claude Code now edits files and runs commands in its task's sandbox without a card for each one. You still review the whole change before it lands.

### Added

- Child tasks: Claude Code can hand parts of its task to up to 8 agents that work at the same time. Only the parent's change is reviewed and lands.
- Follow-up messages: write to a running task, or reply to one that is Ready, and the same conversation goes on.
- Your own check: `git config igris.check "<command>"` runs on the merge that would land. When it fails, **Have it fixed** sends the agent back to work with the output.
- Conflicts: when your branch has changed the same lines, **Have it resolved** has the agent resolve them.
- Your own tools: `git config --add igris.read <folder>` lets agents and your check use a tool folder outside `/usr`, read-only.
- A static Linux build, which the installer picks where glibc is older than 2.35 or missing, such as RHEL 9 and Alpine.
- The steps that let the sandbox run on Ubuntu 24.04 and later, in the README.

### Changed

- `igris doctor` tries the user namespaces the sandbox needs instead of only reading the settings, and also checks for bash and which.

### Removed

- Plan, Ask and Review for Claude Code: they were offered, but the agent had full access anyway.

### Fixed

- A permission card stays open until you answer it, or the agent's run ends; it closed itself after 30 minutes.
- A task with several open permission cards keeps showing that it needs you until the last one is answered.
- Permission cards close when their agent's run ends, and an interrupted task's log shows how it ended.
- A core with a waiting task no longer keeps a CPU busy.
- Claude Code reads with git without asking first.

### Security

- An approval of automation changes counts only for the exact changes it showed.
- The sandbox runtime uses node-forge 1.5.0, which fixes four advisories, two of them high.

## [0.4.0] - 2026-12-26

### Added

- Approval mailbox watcher
- Igris mcp-approve, the permission prompt tool for Claude
- Run children under srt with a per-task policy
- Igris sandbox-probe and sandbox conformance
- The probe also checks the task's cache folder is writable
- A task-owned git store; host git never reads the worktree's .git
- Igris doctor checks the setup and installs the pinned srt
- Read Claude Code's stream-json into AgentEvents
- Run Claude Code inside the task's sandbox, asking through the mailbox
- A run's record names the tested Claude Code when it runs a newer one
- The capability record lists what an adapter drops from a request
- Check the task's sandbox with the probe before Claude Code starts
- The doctor checks Claude Code as a launch finds it, and stops what it starts
- /model picks the agent, offering only tested combinations
- Offer Claude Code at the tested version or newer, with a note

### Changed

- The picker uses the launch's version rule, and says when claude is a wrapper

### Fixed

- Resolve read rules before the request-folder check
- Keep the host's time zone; drop /etc/resolv.conf on Linux
- Keep the task's git store out of the worktree
- Never commit a repo the agent made in the worktree
- Give agents no store over submodules, an old store or a link
- Remove every .git below the worktree root after the agent
- The nested-git cleanup also catches bare-shaped folders
- The nested-git cleanup walks by descriptor and doesn't stop early
- Read each folder once through its own descriptor (macOS)
- The cleanup after a run removes links into the agent's own folders
- The cleanup reaches any depth and removes links that lead nowhere yet
- An entry gone before the cleanup reaches it counts as removed
- The cleanup removes every link that leads out of the worktree to a folder
- Links to files outside go too; tracked repo-shaped fixtures stay
- A tracked repo-shaped folder stays only when its content is the commit's
- An untouched fixture stays whatever its size, line endings or links
- MacOS tasks can run git; /tmp stays shut on macOS
- MacOS tasks reach the developer folder xcode-select names
- MacOS tasks may read the whole Xcode app the developer folder is in
- Find the Xcode app without a PathBuf method that doesn't exist
- The doctor checks every file of the installed srt, not only its version
- The doctor tries a user namespace, and survives a closed output
- Install srt writable by its owner only, whatever the umask
- The doctor's install and checks don't depend on the user's setup
- A program that never answers is a cross, not a hung doctor
- No pipe in srt's folder holds the doctor, and output before exit counts
- A changed login link in the agent's config fails the run
- Refuse a Claude Code older than the tested one, and keep its failure reason
- Never take a wrapper script on PATH for Claude Code
- Claude Code launches on Linux only in this version
- An agent can't lock IGris out of its task folder, add settings, or misname a host
- A Claude that never answers `--version` is stopped after 10 s
- The launch check refuses changed sandbox settings and sends a Problem
- Refuse a launch when srt's Node.js is older than it needs
- Srt gets only absolute PATH folders; the launch check checks the task's policy
- The picker counts srt only as a launch does
- Read Claude Code's version in its own process group; empty IGRIS_CLAUDE is unset
- A runtime folder too deep for srt's sockets is named as such
- Require confirmed agent shutdown before committing work

## [0.3.0] - 2026-12-19

### Added

- Open a terminal screen from bare `igris`, with safe terminal restore
- Home with the task list, the input box and the wordmark
- Task tab with the live log
- Cards in the TUI, with the land card's diff and the automation approval
- Quit dialog; remove igris run and igris export
- An idle screen offers to stop the core too

### Fixed

- Wait for the core's answer to hello before other requests
- Status line, nothing-to-land row and elapsed time after reopening
- Compact Home wordmark that stays put, without the plume
- The log's Ready line says when there is nothing to land
- Focus, stop, hints and the card folder after hands-on testing
- Shift+Enter adds a line in kitty
- A 0.2.0 core's refusal says how to stop it

## [0.2.0] - 2026-12-18

### Added

- Remember "allow for this task" by the exact operation
- Land card bound to both sides of the merge, local land
- Igris run answers cards and lands, keeps or drops the task
- Readable land card with short ids, subjects, size and details

### Fixed

- Show the replacement card after a stale land, and tidy run's messages

## [0.1.1] - 2026-12-17

### Fixed

- Parallel tasks in one repo no longer fail while making their worktrees

## [0.1.0] - 2026-12-17

### Added

- Shared types, socket protocol and approval mailbox format
- SQLite task records, events, cards, allowed keys and recovery
- Process groups with staged stop, time limits, and contained paths
- Task worktrees, hook-free commits and merges, contained removal
- Fake agent that replays JSONL recordings
- Task engine and socket server
- Igris run and export on the core, with the output rules

### Fixed

- Decide the single running core with a file lock

[0.5.0]: https://github.com/JlassiRafet/IGris/compare/v0.4.0..v0.5.0
[0.4.0]: https://github.com/JlassiRafet/IGris/compare/v0.3.0..v0.4.0
[0.3.0]: https://github.com/JlassiRafet/IGris/compare/v0.2.0..v0.3.0
[0.2.0]: https://github.com/JlassiRafet/IGris/compare/v0.1.1..v0.2.0
[0.1.1]: https://github.com/JlassiRafet/IGris/compare/v0.1.0..v0.1.1
[0.1.0]: https://github.com/JlassiRafet/IGris/tree/v0.1.0

<!-- generated by git-cliff -->
