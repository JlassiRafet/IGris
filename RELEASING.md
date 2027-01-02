# Releasing IGris

A pushed tag `vX.Y.Z` publishes the release: [dist](https://axodotdev.github.io/cargo-dist/book/quickstart/rust.html) (`.github/workflows/release.yml`) builds the archives and the installer and creates the GitHub Release, and then `install-test.yml` installs it on fresh machines. Publishing needs the owner's yes.

## 1. Pick the version
IGris follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Its public interface is what users and their data depend on: the `igris` commands, the `igris.*` git settings, the socket protocol, the stored database, and what the documentation promises.

While the version is 0.y.z:

| The release has | Raise | Example |
|---|---|---|
| a breaking change (a `!` commit) or a new feature | y | 0.4.0 → 0.5.0 |
| only fixes | z | 0.5.0 → 0.5.1 |

An old core and a new `igris` that can't work together, or a database an older version can't read, is a breaking change.

To try a release out first, use a pre-release such as `0.5.0-rc.1`. GitHub marks it as one, and the installer's `latest` link skips it.

## 2. Prepare the pull request
Start from an up-to-date `main` whose CI is green.

1. Look for open problems: `gh pr list`, `gh issue list`, and the repository's Dependabot alerts.
2. Set `workspace.package.version` in `Cargo.toml`, then run `cargo check --workspace` to update `Cargo.lock`.
3. Draft the changelog with [git-cliff](https://git-cliff.org):

   ```sh
   git cliff --offline --unreleased --tag vX.Y.Z --prepend CHANGELOG.md
   ```

   Then rewrite that section for people who use IGris, as [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) asks: what they will notice, breaking changes first and with what to do about them, and nothing about bugs that were never released. Add the version's link at the end of the file. dist copies the section into the GitHub Release.
4. Update the README download and platform table. Check tested versions and upgrade steps in [the guide](docs/guide.md). Lead the release notes with any action required before launch. Group related changes by what users can now do. Keep security fixes and rollback limits explicit.
5. Open the pull request as `chore(release): X.Y.Z`.

## 3. Test the candidate
On the pull request's commit:

- CI is green, on Linux and macOS, and `dist plan` lists every archive.
- `cargo build --release --locked`, then in a scratch data folder: `igris version`, `igris doctor`, and one real task from start to landing.
- Upgrade: start the previous release with a task in its database, then the new one on the same data. The task must still be there.

## 4. Publish
Merge the pull request, wait for CI on `main`, then tag the merge commit:

```sh
git fetch origin
git tag -a vX.Y.Z -m "IGris X.Y.Z" origin/main
git push origin vX.Y.Z
```

## 5. Check what was published
- The Release run and the `install-test` run after it are green. To test a release again: `gh workflow run install-test.yml -f tag=vX.Y.Z`.
- The release page has every archive, `sha256.sum` and the right notes.
- The [installer](docs/guide.md#install), on your own machine, gives the new `igris version`.

## If something is wrong
Never move a tag or replace a published file: people may already have it. Fix the problem and release the next patch version. If the bad release is dangerous, say so at the top of its notes, mark it `[YANKED]` in the changelog, and make the last good release the latest one with `gh release edit vA.B.C --latest`.
