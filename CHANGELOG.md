# Changelog

All notable changes are listed here. Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Versions: [Semantic Versioning](https://semver.org/). Before 1.0, a patch (0.1.x) is for compatible fixes and small changes, and a minor (0.x.0) is for a substantial feature or a breaking change; the notes then say what to change.

## [Unreleased]

### Added
- Home: press `a` (or click) on a task that was held before it started. A box shows the whole task text and why it was held, with No selected; only an explicit yes starts that exact text, as a new run with `igris run --approved`, and only if the held task is still held with the same text. One start per held task: the task is claimed before anything runs (two Homes cannot both start it), shows as **Started** afterwards, and is given back only when the program could not be started at all. Any other end (a crash or a quit between the claim and the run, a run that failed before saving anything) leaves the task marked Started, and it is then started from a shell: there is no automatic takeover, so a claim can never be released while a run may exist. The text must be showable exactly: ASCII, precomposed Latin, Greek, Cyrillic, Hebrew and Arabic letters, kana, Hangul syllables, CJK ideographs and ordinary punctuation, single spaces, no word wider than a row (words are never split, so a row break is always one space) and short enough to show whole in the window. The run gets the same `--config` path the held task had, and the box names it; the file is read when the run starts, as with any run, and a task first run without `--config` uses the default lookup of that moment. Anything else (control or invisible characters, combining marks, emoji, double spaces) or a window too small gets a notice, and the task is started from a shell as before. Both approval boxes' No and Yes can be clicked (#265).

### Changed
- `igris merge` settles a merge that died half-way, from where the base is and what its reflog says: if the reflog shows the base going from the recorded old tip to the task's commit and it is there, the task is recorded as merged (the cleanup of its worktree and branch is left to you); if the base is at the old tip and its reflog never reached the commit, the claim is closed as failed and this run goes on with its own yes; anything else (the base somewhere else, a merge that was later rewound, no reflog to read) stays `unknown`, is never retried, and `igris merge` tells you to look at `git log`. A claim younger than ten minutes is left alone, as it may still be running (M2 slice 5).

- `igris merge` refuses a base branch that was rewound since the task started: a task now remembers the tip of the base it was built on, and a base that no longer has it in its history is refused before anything is claimed, with the commit named (#268). A task from an older IGris has no such tip and merges as before.

- `igris run` now records in the task report what was approved to start: the method (`flag`, `home_confirmation` when Home's box was answered, or `none_required` when the task needed no yes), a digest of the task text and of the agents, check command and risk policy it starts under, and that the start was used. A task held before start records nothing. The `approved` field stays (M2 slice 3).

- `igris merge` now records what it saw in the task report: the approval for this exact commit (how it was given: `flag`, `home_confirmation`, or `none_required` when the task needed none), the claim with the ref and tips it will move, and the outcome, each with its time. The claim is written before the branch moves, so a merge that died half-way is not repeated: the next `igris merge` says to look at `git log` first. A second `igris merge` of a merged task returns the recorded commit instead of an error. `--approved` now prints one line on stderr saying it does not identify the approver; stdout and exit codes are unchanged (M2 slice 2).

- A task started with `igris run --approved` is now held for approval after the work if its final commit touches risky paths, like any other task, and waits for `igris merge <id> --approved` on that exact commit. Before, the start approval also waived the check of the paths, so a task that edited `.env` or `.github` ended `done` and merged without a second yes. A risky word in the task text is still covered by the start approval, and a task that finished as `done` before this change keeps that status. The merge outcome in `decisions.jsonl` records `start_approved` and `commit_approved` (#264).

- Home: each list row now starts with the task's state and the task text, and ends with the file count and the last eight characters of its run ID. Before, a row started with the whole 44-character run ID, which left almost no room for the task at 80 columns. A row never wraps; a long task is cut with an ellipsis and the count and ID stay. The state word is painted by its state (waiting for you, finished, running) and is always shown as a word, so colour is never the only cue. The selected task's detail shows the full ID on its Status line.

- Home: the detail of a task that is not finished shows its reason and its next action on two separate lines, for every state (held, started, needs approval, blocked, running, failed, interrupted); when the report recorded nothing, a plain sentence stands in. The next action comes before the evidence in an approval's detail, so a long list of paths cannot push it off the screen. The list is grouped as Needs you, Running and Recent, each with a header and a count; the cursor and the clicks follow the order on screen, and the selected task stays selected when its state moves it to another group (#272).
- Home: in a window 160 columns wide or more, the task list (40 columns) sits beside the detail, with the live log and the task input across the bottom; in a narrower window everything stacks as before. In the narrow list a task keeps at least 20 columns, so the short ID and then the file count are left out when they would take them.
- Home: in a truecolor terminal the panel sits on a dark shade above the black window with no outer frame, the selected row on a lighter one with a `▎` stripe, and dialogs on the panel shade and framed (decision 0022). Below truecolor nothing is shaded: the panel keeps its frame, the selected row and a focused task box are bold, the selected row keeps its `>` marker, regions are separated by a rule, and every dialog stays framed. Text keeps the contrast of decision 0017 on black, both shades and a hovered row: secondary text is a little lighter (`#9c97b6`, 7.5:1 on black, 6.4:1 on a hovered row) and red text is lifted to `#ff5860` (5.8:1 on a hovered row; the wordmark plume keeps `#ff3038`).

### Fixed
- `igris run` saves its report before Herdr creates the worktree, so a stop in that window leaves a task to see and refuse (#251, #260).
- Shortened text and the approval reason in Home never come out wider than the width they were cut to: an emoji sequence counts as two columns, a row never gets a second omission marker, and the approval box keeps its Reason label when there is no room for the text (#261).

## [0.1.2] - 2026-12-08

Home is now where you run tasks, not only read them: it follows the selected task's log live, starts a task from a task box, stops it cleanly when you quit, opens its agent in Herdr, and approves a task that waits for your yes after showing you the reason, the exact commit and the risky paths. The `serde_json` security advisory is fixed too, and no confirmation can be answered in a window too small to show it.

### Added
- Home shows a live log under the selected task: the decision, the build, the changed files, the review verdict, the checks, an approval, blocked, failed, done and merged, in plain words. It reads only what was appended, keeps the last 100 lines, says when older events are left out, and never shows raw JSON or agent screen text. A log over 1 MiB takes a few seconds to catch up (#185).
- Home: press `n` (or click the box), type a task and press Enter to start it from the app. The task goes to `igris run` as one argument, never through a shell; empty text and a NUL byte are refused. A row shows the task as starting until its report exists, and says why in plain words if the child ends first (#185).
- Home: quitting, a terminal error or a hangup while a task started from Home runs stops that task, process group included, and keeps its report. After a normal quit one line says so and points to `igris status` and `igris continue`. A task Home stopped shows as **Interrupted** on the next Home with `run igris continue <id>`; a report that still says Running and has no such marker stays Running, because Home cannot know (#185, #246).
- Home: press `o` to open the selected task's agent in Herdr (`herdr agent attach`, never `--takeover`) and come back to Home when Herdr returns. It says why when there is nothing to open: no selection, a finished task, no agent pane, Herdr not on the PATH, or a `herdr.bin` you have not trusted (#185).
- Home: press `a` on a task that waits for your yes. A box shows the task, why it waits, the full commit and the risky paths of that commit (up to 10, then how many are left), with No selected; only an explicit Yes approves. Yes runs `igris merge <id> --approved --expect-commit=<commit shown>`, which refuses if the report changed since you looked (#186).
- A run that is held for approval records its exact risky paths in its report (`risky_paths`); older reports load as before. `igris merge --expect-commit` is a hidden flag for the app (#186).

### Fixed
- A confirmation can no longer be answered while the window is smaller than 80x24 and only the "make the window bigger" message is drawn: Yes, Enter in the guided setup (also in the command field), the second Quit of the discard box and Apply on Review do nothing until the window fits again (#256).
- A task held before it started (a risky word in its text; nothing ran) now says "Held before start" and tells you to run `igris run --approved` in a shell with the task as one quoted `--task` argument. Before, Home pointed at its task box, which never passes `--approved` (#186).
- `serde_json` is pinned to 1.0.157, the release that fixes the RustSec advisory `cargo deny` reported on 1.0.154.

### Changed
- AGENTS.md, CONTRIBUTING.md, the README, SECURITY.md, the Hermes skill and the example config say what the code does today: which commands the app runs, what is a default and what is not, what the task reports and the decision log hold, and how to fix permissions on `~/.igris`.
- The README describes Home's keys.

### Known limits
- On Linux the download needs glibc 2.35 or newer; on an older system, build from source (see the README).
- Live-proven on Linux x86_64 only (#96). macOS and Linux arm64 build, and macOS passes the tests in CI; their installs and key presses are not proven.
- Windows: a tester confirmed the login scan and the starting of Claude Code and Codex by their `.cmd` files in an earlier build (#206). Home's new keys were not tried on Windows, and stopping a task's process tree and the hangup cleanup are best effort there.
- Home cannot start a task that was held before it started; run `igris run --approved` in a shell.
- If Home is killed without a hangup (for example `kill -9`), it writes no marker and the stopped task still shows as Running. A stop before Herdr has created the task's worktree leaves no report to recover (#251).
- The check that stops a confirmation in a small window is covered by tests, not by pressing keys in a real window resized below 80x24.
- Only Codex's failed-hook line is dropped from the reviewer's findings; the same failure from a Claude Code hook has not been captured yet (#159).
- `igris continue --yes` does not answer Codex's update screen when "Skip until next version" is selected; press Enter in the Herdr pane.
- If a killed Codex process never exits, key storage stays busy until IGris is closed.

## [0.1.1] - 2026-12-05

Fixes and small additions since 0.1.0: a Home screen lists the tasks of your repository, Windows can start `claude` and `codex` by their `.cmd` files (a tester ran it on Windows 11), a task that stops for a prompt says why and quotes what its pane shows, recovery after a stalled prompt reuses a reply that is already there, setup can store a Codex API key behind a mask, and setup and help say in plain words what each step is for. `igris status` (the task list) and `igris log` show what a run did without any agent screen text; `igris status <id>` shows the full report, including the quoted pane in a blocked reason.

### Added
- `igris status` lists each task with its builder and reviewer agents, how long it ran (from its events) and why it stopped, without any agent screen text. The list shows `seconds` as `null` when timing is unavailable, including when the report ID disagrees with its filename or the event file exceeds 1 MiB. `igris status <id>` shows the full report (#120).
- A run writes its steps to `~/.igris/runs/<id>/events.jsonl` as it goes (decided, build started, files changed, review verdict, checks result, needs approval, blocked, done, failed, merged), and `igris log <id>` prints them; `--follow` keeps printing until the run ends or waits for you. The events never hold an agent's screen text. A task from an older build has no events (#184).
- Guided setup can store a Codex API key: choose **Store a key** or **API key** under Tools, type or paste into a masked field, press Enter. The key goes to `codex login --with-api-key` on stdin; IGris does not keep it, and it never shows in the history or on screen (#227).
- `igris doctor` and the setup's Test step check that git has a user name and email, because the builder cannot commit without them (#223).
- Home: `igris --home` and Enter on the last setup screen open a list of this repository's tasks (newest first, with status, files changed and task text) and, for the selected task, its status, next step and reason. Text from reports is shown without escape sequences; other repositories' tasks and unreadable task files never hide the list (#185, first part).

### Fixed
- On Windows `igris doctor` names the file that runs (`claude.cmd`), not the shell script npm puts beside it, and paths no longer mix `/` and `\` (`C:/…/repo\igris.toml`) (#218).
- The help overlay wraps a long line instead of cutting it at the edge of the box (#219).
- When Herdr cannot remove a finished task's worktree after `igris merge`, the message no longer lists the files of a repository around the leftover folder (on Windows, a home folder that is a git repository) as files to delete; it gives Herdr's own reason (#214).
- After `r` on Verify, the dashboard keeps Review locked through the requested rescan and live checks. The lock notice shows when a rescan is pending and which tools still need verification once the scan finishes.
- On Windows, Log in, the login check, the API-key store and live checks start `claude` and `codex` by their `.cmd` files, which npm installs. Before, they reported "program not found" (#206).
- A reviewer that never answers (for example one stopped by a usage limit) ends the task as `failed` with what its pane shows, not only "the reviewer gave no verdict". IGris quotes the screen and does not guess the cause (#75).
- On Windows the app shows the violet truecolor theme of the README instead of 16 colours: Windows Terminal and the Windows console draw 24-bit colour but never set `COLORTERM`. `NO_COLOR` still turns colour off (#205).
- A task that stops for your yes now says why: a risky word from `policy.risky_words`, a decision model that judged it risky (with the question and score), or a model that was only unsure (with the score). It used to say "risk is high" for all three (#175).
- `decision.threshold` did nothing, so setup no longer writes it to a new `igris.toml` or shows it as a setting. A file that already has it still loads, whatever the value, and keeps it (#176).
- When the sample task cannot remove its throwaway folder, the result now names the folder so you can delete it, instead of saying nothing, on the Test step and on Done, also when you finish while the sample is blocked. The sample still passes (#173).
- `igris continue <id>` without `--config` now uses the config file the task started with, and says which one, instead of loading the repository's own `igris.toml`. `--config` on `continue` still wins (#171).
- Setup no longer replaces a symlinked `igris.toml` with a plain file and no longer writes a backup of the target beside the link; it says the config is a symbolic link and leaves it alone (#172).
- A reviewer that cannot review (a usage limit, a missing folder, denied commands) answers `CANNOT` and the task is `blocked` with its reason, instead of being read as a request for changes that spends fix rounds and ends `failed` (#146). `igris continue <id>` asks the reviewer again.
- `igris merge <id> | head -1` (and any command whose output pipe closes early) no longer ends with exit 101 and a panic; the command's own exit code stands (#160).
- `igris continue` after a stalled prompt first looks for a reply that is already in the pane instead of sending the task again, and keeps its baseline so a changed worktree is not taken for finished work (#225, #234).
- When a reviewer is stopped by Codex's "Update available" screen, the blocked reason names it and quotes the pane; `igris continue --yes` picks **Skip**, never **Update now**, and refuses when the cursor is on "Skip until next version" (#217, #233).
- `igris status` no longer hangs when something other than a file sits where a run's events file belongs (#226, #228).
- Key storage keeps its slot until the old Codex process has exited after a cancel or timeout, and `r` on Verify keeps the scan-then-check order after a stored key (#232, #235).
- A failed hook line that Codex prints after its answer (`• Hook failed`) no longer becomes the reviewer's findings (#159, #239).

### Changed
- Setup refreshes tool status in the background after an agent choice, a successful install, or a login session. The dashboard's Verify screen uses the latest scan when it opens. Press `r` to refresh manually. On Verify, `r` requests a fresh scan, queued behind any active scan, then reruns all live checks (#180).
- Release archives are named `igris-<version>-<system>`: `linux-x64`, `linux-arm64`, `macos` (one build for both kinds of Mac) and `windows-x64`. Each release page lists what is new, what is in it, the known limits and how to verify the download, and no release is made without them. The install scripts still install 0.1.0 and its release candidates by their old names (#178).
- The README says which check command setup proposes and that nothing runs before your yes. The README and the Hermes skill say that Codex can ask before its own commit and that `continue --yes` does not answer it (#177).
- `igris --help` and the package description say what the README says: a decision layer judges risk, one agent builds, another reviews, your own tests decide. They named Hermes and said the decision layer "picks".
- A repository's `herdr.bin` is no longer started without your yes (#174). When `igris.toml` names anything other than plain `herdr`, `run`, `continue`, `merge` and `doctor` ask in a terminal, and refuse when nobody can answer (a script or an assistant). `--trust-herdr-bin` after the command is the yes. `doctor` shows the refusal as a failing `herdr` row. Plain `herdr` is unchanged.
- Setup, the help screen and the README explain the six roles (Workspace, Assistant, Decision, Builder, Reviewer, Checks) in plain words, from one place in the code; each setup question shows a line saying why the step matters, and the README screenshots show it (#181).
- `igris --home` now opens Home first; the six dashboard screens (Scan, Tools, Pipeline, Verify, Review, Test) are keys 1 to 6, and Home is key 0.

### Known limits
- On Linux the download needs glibc 2.35 or newer; on an older system, build from source (see the README).
- Live-proven on Linux x86_64 only (#96). macOS and Linux arm64 build, and macOS passes the tests in CI; their installs and key presses are not proven.
- Windows: a tester ran a build of main on Windows 11 and confirmed that the login scan and the starting of Claude Code and Codex by their `.cmd` files work (#206). Clicking through Log in in the app and storing a key there were not tried.
- Only Codex's failed-hook line is dropped from the reviewer's findings; the same failure from a Claude Code hook has not been captured yet (#159).
- `igris continue --yes` does not answer Codex's update screen when "Skip until next version" is selected; press Enter in the Herdr pane.
- If a killed Codex process never exits, key storage stays busy until IGris is closed.

## [0.1.0] - 2026-12-03

The first release. IGris asks nine questions in the terminal, writes `igris.toml` after your yes, and runs a task through a builder agent, a reviewer agent and your check command. Risk is judged by Rules by default; Laya or Jev can only raise it.

### Added
- Guided setup as the first screen: Workspace, Assistant, Builder, Reviewer, Decision, Checks, Test tools, Save, Try it. One question at a time, the exact `igris.toml` diff before anything is written. Keys and clicks do the same. `igris --home` opens a dashboard instead.
- A decision layer with three backends: Rules (built in, the default), Laya (a small model on your machine) and Jev (hosted: the task text leaves your machine, the key comes from `TYPESAFE_API_KEY` and is never stored). A fixed safety floor of risky paths and words stays in code; a model can only add to it.
- Hermes Agent and OpenClaw as chat assistants. The last setup screen shows what to add (`examples/hermes`, `examples/openclaw`).
- Install commands for the agents in the catalog, taken from each vendor's own page. IGris runs only the documented command, after your yes.
- Release archives carry a GitHub build-provenance attestation (#116).

### Changed
- Risky work waits for your yes in code, not only in the docs. A task that mentions risky words (migration, auth, token, SQL, release and more) asks before any work. A finished task that touches a risky path (`.env`, SQL, migrations, auth, `igris.toml`, `.github`) ends as `needs_approval` (exit 3), and `igris merge <id> --approved` is your yes. A config that already lists its own words and paths keeps them.
- A task is done for one commit: the reviewer approves it, the checks pass on it, and `igris merge` lands that commit or nothing. Uncommitted work after a fix round fails the task, and a branch that moved after done is refused. Tasks from earlier builds record no commit and must be run again.
- The terminal app starts only the `herdr` found on PATH, so opening a repository never runs a program its `igris.toml` names (`run`, `doctor` and `merge` still read it).
- The README is rebuilt, and its images are recorded from the real app (#152, #154).
- The unpublished website sources and the Pages workflow are removed. The pipeline page and the font that build the README animation moved to `preview/`.

### Fixed
- Setup finds the repository root from a subfolder, a fresh config takes the branch the repository is on, and the app's own `igris.toml.bak` no longer makes the repository look dirty (#142).
- A sample task that passes removes its Herdr workspace (#145). Findings sent to the builder no longer include the reviewer's screen chrome (#144).
- Task reports and the decision log under `~/.igris` are readable by you alone on Linux and macOS (#149). An older install keeps its modes: run `chmod -R go-rwx ~/.igris` once.
- A second audit of the safety gates (#151): changes hidden from `git status` count as uncommitted, risky paths match in any letter case, `igris merge` refuses any commit other than the reviewed one, and the app's sample task no longer passes a repository's `agents` arguments to the agents.
- The Hermes skill lists what an assistant must never do on its own: merge, `--yes`, `--approved`, a retry after a failure, and key presses in a pane (#143).

### Known limits
- Live-proven on Linux x86_64 only. macOS and Windows build and pass the tests in CI; their installs and key presses are not proven.
- The Linux download needs glibc 2.35 or newer.
- An agent in auto mode can run commands without asking; IGris sets no permission mode. An agent in its default mode may ask before running a command, depending on the agent and the command (Codex asked before its commit); the task is then reported as `blocked`. A new worktree also asks to trust the folder (#147).
- A reviewer stopped by a usage limit ends the task as `failed` with "the reviewer gave no verdict"; the report does not say why (#75). Other reviewers that cannot review may still be read as a request for changes (#146).
- `continue --yes` knows two folder-trust dialogs. The Codex one was run end to end once (Codex 0.173.0, through a chat assistant).
- A chat assistant decides for itself when to ask, and it may edit its own copy of the IGris skill. Read an assistant's first runs before you trust it.
- Jev was tried on a small sample. It raised the risk of every risky task. On small harmless tasks it was sometimes unsure (about 0.5) and IGris asked for approval (a model can only raise risk, so it fails closed). Laya takes about 20 seconds on its first call on a CPU.
- The task category (feature, bug fix, read-only) is not decided yet; only risk and your yes are (#97).
- Two different non-UTF-8 symlink targets on an `--assume-unchanged` link compare as equal.

## [0.1.0-rc3] - 2026-11-27

Small fixes found while running the chain for real. Pre-release: `continue --yes` was proven live on Claude Code 2.1.332 only; the Codex dialog entry rests on a screen captured on 2026-11-27 (Codex 0.171.0) and was not run end to end, and Windows, macOS and other agents were not probed. 493 tests.

### Added
- `igris continue <id> --yes` answers the folder-trust dialog of a blocked task, then continues. It presses keys only when the agent is Claude Code (2.1.332) or Codex (0.171.0), the screen shows that exact dialog, and the pane is in the task's own worktree; an update prompt, an unknown screen or another agent is reported with what is on screen and nothing is pressed. A blocked report that shows such a dialog now says what is asked (for Codex in a worktree: the repository root) and prints the `--yes` command (#84).
- The task report has a `reviewed_by` field: the reviewer's agent, with "(same agent, new session)" when the builder and the reviewer are the same agent. The check command stays the final judge (#85).

### Fixed
- A task that fails with "the builder left uncommitted changes" now names the files (up to ten, then `and N more`), and so does the one reminder sent to the builder, which also offers `.gitignore` for generated files. A check that leaves `__pycache__/` no longer fails without saying why.
- A blocked report names the agent that is waiting (from Herdr, else the configured one) and quotes the last lines of its screen, cleaned of escape sequences. It no longer says "Claude Code" for a Codex update prompt, and it says the answer is a key press in the Herdr pane (#82).
- The hints in `igris doctor` and the blocked report no longer promise that trusting a parent folder covers new worktrees: that was never verified.
- The next-step line of a blocked or risky task repeats the `--config` file the run was given, quoted for the shell, so the printed command runs as it stands (#83).

## [0.1.0-rc2] - 2026-11-25

The guided setup: six steps from a scan to a tested pipeline. Pre-release: it has passed CI and a scripted walk with fake agents, not yet a live run with real accounts.

### Added
- A guided setup in six steps: Scan, Tools, Pipeline, Verify, Review, Test (keys `1` to `6`). Tools lists the workspace, builder, reviewer, decision layer and assistant, with the install and connect methods each tool documents (a login, or an API key typed into a masked box that goes to the tool's own command by stdin, never argv or disk). Installs and model pulls run in the background with a timeout and a clean tail, and quitting or closing the terminal stops them.
- Local-model suggestions that fit the machine, judged by `llmfit` when it is installed (IGris's own list; no command is built from llmfit's output).
- Verify runs one live check per chosen tool and shows its time. Review stays locked until the chosen tools pass; the builder, reviewer and Herdr cannot be skipped.
- A **Next steps** box on the Test screen after a green sample run, and a tmux test that walks all six steps with fake agents (`scripts/tui-e2e.sh`).
- `preview/tools.png` and `preview/verify.png`; the other screenshots and the GIF are rebuilt for the six steps.

### Changed
- The Check screen is titled Scan. Pipeline no longer lists the builder and the reviewer (Tools chooses them) but still validates them.
- The assistant is a required answer; "CLI only" is one of them. The README's "Chat with it" section is no longer marked optional.

### Fixed
- A background job (install, pull, check) no longer outlives a closed terminal.

## [0.1.0-rc1] - 2026-11-23

The first pre-release: the terminal app, the orchestrator and `igris doctor`, with installers for Linux, macOS and Windows.

### Removed
- The web setup app (`igris setup`, its 127.0.0.1 server and pages). It never shipped in a release. A terminal app replaces it (see Added).

### Changed
- The README follows the torlink layout: the wordmark logo, a GIF of IGris in use, one section per screen with a screenshot, and a GIF of a task through the pipeline, all in `preview/` and rebuilt from the real app by `scripts/preview.py`.
- The GitHub Pages site is frozen until it is ready: Pages is off, the deploy workflow runs only by hand, and the crate homepage is the repository. The site source stays in `site/`.
- The top band says what IGris does and where it runs in a few words: `Build · Review · Verify` and `Runs on your machine`. The version is no longer in the band; `igris --version` has it.
- The pipeline page (`/pipeline/`) is redesigned and keeps its terminal look, top to bottom: You and Hermes (optional), then an IGris group holding the decision (agent, tier, risk, needs_approval) and the three Herdr panes (Claude Code builds, Codex reviews, your shell checks), then the report. Fixed-size boxes, no window frame, the real Claude Code, Codex, Hermes, Jev (TypeSafe AI), Telegram and MiniMax logos in one solid colour each, a soft glow in each tool's own colour while it works, and a tail of pixels carrying the task along the wires. Four example tasks follow the real rules (exit 3 for a risky task, 2 review rounds, 2 fix rounds). With reduced motion it shows one finished task. No hover boxes.
- The terminal app has a new look: the wordmark with a moving sheen while the first scan runs, then a step rail (or a strip in a narrow window), framed panels, aligned status columns that never clip, a detail strip, a framed input box, progress bars, hover highlight and a `Next` row above calm key hints. `IGRIS_NO_MOTION=1` stops the animation.
- The Pages Home is rebuilt in the style of the owner's reference: a white grid page, a big bold headline, numbered sections and a floating Index pill with the scroll percentage. The pipeline animation moves to `/pipeline/`. The docs take the same red and fonts. Fonts are self-hosted (Inter, JetBrains Mono); the site loads nothing from outside.
- `igris merge` names the files that block removing the worktree and says what to do. `scripts/smoke.sh` takes `SMOKE_AGENTS` to pick agents and models.

### Fixed
- `igris` now ends when its terminal is closed (SIGHUP). Before, it kept running at about 45% CPU on a dead terminal, and `scripts/tui-e2e.sh` checks it.

### Added
- `examples/hermes/igris/SKILL.md`: a Hermes skill that tells Hermes how to run a task through IGris (`igris run`), what the exit codes mean, and to ask you before `--approved` and before `igris merge`.
- `igris` with no arguments opens a terminal app (keyboard and mouse): Check what this machine has and fix gaps (a tool's own login, the documented Herdr install after a yes), edit `igris.toml` in a Pipeline form with live validation, Review the exact change and Apply it (the old file is kept as `.bak`), then Test with the doctor's checks and an optional sample task. Without a terminal it prints the usage and exits 2.
- The IGris logo set in `assets/logo/`: smooth SVGs (original colours, full colour for dark and light backgrounds, one colour, avatar), PNG exports, a favicon, and a script that rebuilds them from the original artwork. The app and the site now use the logo as their tab icon.
- `igris doctor --json`: one JSON document with the machine (CPU, RAM, GPU, disk), Herdr, the 24 agent kinds and their login state, Hermes, Laya, whether a Jev key is set, and local model servers. New `igris-detect` crate. Secrets, emails and account names never appear in it.
- The orchestrator (`igris-core`): a Herdr wrapper, `igris.toml` loader, rules-based decisions with an append-only decision log, and the build, review and check loop with saved state and resume.
- Commands: `igris doctor`, `igris run`, `igris continue`, `igris status`, `igris merge` (JSON on stdout, exit codes 0/1/2/3).
- `scripts/smoke.sh`: an end-to-end check with real agents on a throwaway repo.
- Rust workspace with the `igris` binary (`--version`, `--help`).
- License, community files, CI (format, lint, tests, dependency policy, secret scan).
- Website with the pipeline demo as its Home page.
