<p align="center"><img src="preview/wordmark.png" alt="IGris"></p>

# IGris

IGris is a local-first command center for coding agents, written in Rust. It runs, watches and reviews agents such as Claude Code, Codex and ACP-compatible agents from one terminal interface.

> **Status: pre-alpha.** There is no release and nothing to install yet. The design is being settled and the first code is on its way.

## What it aims to do
- **Run each task in its own boundary.** Every agent gets its own git worktree and a per-task sandbox: a private home and temp directories, no access to the rest of your machine, and network only to the hosts it needs.
- **Keep you in charge.** An agent asks before it acts outside its sandbox, and IGris shows you the exact action. Nothing is approved by default, and an agent never lands its own work.
- **Check claims against facts.** IGris runs the project's own checks before and after a task and reports what it verified itself, separately from what the agent says.
- **Stay on your machine.** No telemetry. Nothing leaves the machine unless you turn it on.

Linux comes first, then macOS. Windows is not planned for the first release.

## Contributing
Contributions aren't open yet. [AGENTS.md](AGENTS.md) describes how the project is built and the rules for anyone (human or agent) working on it.

## License
Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
