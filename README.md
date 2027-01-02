<p align="center"><img src="docs/preview/wordmark.png" alt="IGris"></p>

# IGris

Run coding agents in your terminal and review their changes before they reach your branch.
IGris gives each task a separate Git worktree, so you can keep working while the agent edits files and runs commands.

**Pre-alpha** · [Download 0.5.0](https://github.com/JlassiRafet/IGris/releases/tag/v0.5.0) · [Release notes](CHANGELOG.md) · [User guide](docs/guide.md)

![IGris shows three tasks, a passing check and the proposed merge beside the diff](docs/preview/review.svg)

*Development preview using demo data. Review the changes on the right, then land or drop the task.*

| Platform | Version 0.5.0 | Development branch (`main`) |
| --- | --- | --- |
| Linux x86-64 | Claude Code, demo agent | Claude Code, Codex, demo agent |
| macOS Apple silicon | Demo agent | Demo agent |

## Try a task

Upgrading from an older version? [Back up your data before starting the new core](docs/guide.md#install).

1. Download the archive for your system and `sha256.sum` from the release above. Verify the checksum, extract the archive and put `igris` on your `PATH`. An [installer](docs/guide.md#install) is also available.
2. In a Git repository, run `igris version`, then `igris`. Use `/model` to select the built-in fake agent for a demo without an account or tokens.
3. Type a task and press Enter. Open it from Home to follow the log. The demo replays recorded work. For real changes, [set up Claude Code](docs/guide.md#running-claude-code) or [try Codex on main](docs/guide.md#running-codex).
4. When a change is ready, review the diff. Ask for a revision, drop the change or choose **Land** to merge it locally.

<details>
<summary>Ubuntu 24.04 and later · sandbox setup</summary>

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

</details>

## What can an agent do?

Agents can edit files and run commands inside their sandbox without asking each time.
IGris shows its own check results separately from agent claims. [Configure a check](docs/guide.md#quick-start) to test the proposed merge.

IGris collects no telemetry. Live agents contact their providers using your account.

## Help and development

[Report a problem](https://github.com/JlassiRafet/IGris/issues) or [report a vulnerability privately](docs/SECURITY.md).
[JlassiRafet](https://github.com/JlassiRafet) maintains IGris. Ideas and bug reports are welcome. External pull requests are closed for now.

[Contributing](docs/CONTRIBUTING.md) · [Project direction](docs/PROJECT.md) · [Development workflow](AGENTS.md)

## License
Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
