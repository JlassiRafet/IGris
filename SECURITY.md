# Security policy

## Reporting a vulnerability

Report it privately: open a security advisory at
<https://github.com/JlassiRafet/IGris/security/advisories/new>.
Please do not open a public issue for a vulnerability.

Say what you found, how to reproduce it, and what an attacker could do with it. You will get a reply within 7 days.

## What IGris does and does not do

IGris runs on your machine and drives other tools. The parts most worth testing:

- Anything that reads or writes credentials. IGris does not store a login or a key. A key you type goes straight to the tool's own command.
- The commands IGris runs for you. Install commands run only after your yes. Key presses are sent only for a known dialog in the task's own worktree.
- The install scripts and the release files.

A git worktree separates a task's edits, not its privileges: the agents and your check command run as you, with your credentials, and beyond giving the reviewer a default read-only flag (`--sandbox read-only` for Codex, `--permission-mode plan` for Claude Code; an explicit `agents.reviewer_args` replaces it, and agents with no known flag get none) IGris does not sandbox them. `igris merge --approved` is a flag, not a login: IGris cannot tell who passed it, and a yes given when a task is started (`igris run --approved`) covers starting it, not the risky files it later changes: such a task still waits for `igris merge --approved` on its exact commit. A task that finished as `done` under 0.1.2 or earlier keeps that status.

`igris merge --approved` is an unauthenticated instruction, not proof of a person's approval. Any process running with your account's privileges can pass it, edit IGris reports or policy, simulate terminal input, or invoke Git directly. Approval records describe what IGris observed and checked; local records can be forged or changed by that process. A protected landing path controlled by a separate authority is needed to enforce a boundary against it.

IGris trusts the `igris.toml` of the repository where you run it. Its `checks.command` and agent arguments run as you, so run `igris` only in repositories you trust. `herdr.bin` is asked about: when it names anything other than plain `herdr`, `run`, `continue`, `merge` and `doctor` ask in a terminal before starting it, and refuse when nobody is there to ask (a script, an assistant). `--trust-herdr-bin` is your yes; read the program first.

IGris has no telemetry and runs no server. It talks to local model servers on 127.0.0.1 only to detect them. The one network call it makes itself is to the hosted decision model Jev, and only if you choose it. That call sends the task text (and any code you pasted into it) to Jev's service through `curl`. The key comes from the `TYPESAFE_API_KEY` environment variable and is passed on stdin.

What IGris writes under `~/.igris` (or `IGRIS_HOME`):

- Task reports hold the task text, the reviewer's findings and the end of the agents' screens: up to five cleaned lines in the reason, and the last lines of a check command's output or of a blocked pane as the tool printed them. A secret that a test or an agent prints can land there.
- The decision log (`decisions.jsonl`) holds each answer and the outcomes it recorded. An outcome's reason can quote that screen. It has no field for the task text, but a quoted screen can contain it.
- The event files (`runs/<id>/events.jsonl`) hold no screen text.
- `igris events` reads those files as untrusted data and prints them; it sends nothing. An event is kept only if its name is one IGris writes, and only fields of the right type are passed on (a commit as hex, a count, a word from a short list); a folder or file that is a link is not read. Its `text` field is fixed wording around the repository's folder name, the task id and the first 7 characters of a commit. No free-form text of an event file is printed: a reason is recognised only as one of IGris's own kinds (a risky word, risky files, the decision layer's doubt) and printed as fixed words, and the reasons of `blocked` and `failed` events, which can quote what a tool said, are never printed. Changed files are printed as a count, never as names, and an agent's or tier's name is not printed. The repository's folder name, the task id and a short commit are in the text, so treat a notification service you pipe it into as a place those go. The stream is for notifying, not for auditing: an event that could not be written is not replayed, a replaced event file makes ids repeat, and a file cut and grown past the read position between two reads is not noticed.

On Linux and macOS, only you can read these files. IGris sets no permissions on Windows. If an earlier version created them, run `chmod -R go-rwx ~/.igris` (or your `IGRIS_HOME`) once.

## Checking a download

The install scripts check each archive against the `SHA256SUMS` file of the same release. That catches a damaged download, not a replaced release. Starting with v0.1.0, releases also carry a GitHub build-provenance attestation; the earlier pre-releases (v0.1.0-rc1 to rc3) do not. To check that an archive was built by this repository's release workflow:

```sh
gh attestation verify igris-<version>-<system>.tar.gz --repo JlassiRafet/IGris --signer-workflow JlassiRafet/IGris/.github/workflows/release.yml
```

`<system>` is `linux-x64`, `linux-arm64` or `macos` (`windows-x64` for the `.zip`), and `<version>` has no `v`: `igris-0.1.1-linux-x64.tar.gz`. v0.1.0 and its release candidates keep the old names, which end in a Rust target such as `x86_64-unknown-linux-gnu`.

## Supported versions

Only the latest release, until 1.0.
