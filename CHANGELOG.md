# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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

[0.4.0]: https://github.com/JlassiRafet/IGris/compare/v0.3.0..v0.4.0
[0.3.0]: https://github.com/JlassiRafet/IGris/compare/v0.2.0..v0.3.0
[0.2.0]: https://github.com/JlassiRafet/IGris/compare/v0.1.1..v0.2.0
[0.1.1]: https://github.com/JlassiRafet/IGris/compare/v0.1.0..v0.1.1
[0.1.0]: https://github.com/JlassiRafet/IGris/tree/v0.1.0

<!-- generated by git-cliff -->
