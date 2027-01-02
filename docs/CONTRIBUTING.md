# Contributing to IGris

Thanks for your interest. IGris is pre-alpha and maintained by one person, so contributions work like this for now:

- **Bug reports and ideas are welcome** as [issues](https://github.com/JlassiRafet/IGris/issues). For a bug, include the IGris version (`igris version`), your OS, what you did, what happened and what you expected. Replace any API keys, tokens or passwords with placeholders.
- **Pull requests aren't accepted yet.** If you'd like to change something, open an issue to talk about it first.
- **Security problems** go through private reporting, never a public issue: see [SECURITY.md](SECURITY.md).

Everyone taking part follows the [code of conduct](CODE_OF_CONDUCT.md).

## How the project is built
[AGENTS.md](../AGENTS.md) holds the rules for anyone, human or agent, working on IGris: tests first, the security invariants, the workflow and the commands CI runs. To build and test locally:

```sh
cargo build --workspace --locked
cargo test --workspace --locked
```

The sandbox tests need the pinned sandbox runtime: run `npm ci --ignore-scripts` in `crates/sandbox/srt` first.

[RELEASING.md](RELEASING.md) describes how a release is made.

## License

IGris is licensed under the [GNU Affero General Public License, version 3 only](../LICENSE) (`AGPL-3.0-only`).
