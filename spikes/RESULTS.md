# Risk spike results (M0)

Throwaway scripts; the findings feed DECISIONS D71–D80. Scripts print names and pass/fail only, never a secret's content.

## 0A: Linux (16 Dec 2026)

Machine: Arch (Omarchy), kernel 7.3.6, x86_64, bubblewrap 0.13.1, srt 0.0.83 (npx), Claude Code **2.1.348** (PLAN §7 pins 2.1.347; 2.1.348 is what is installed), subscription login, no `ANTHROPIC_API_KEY`.

Run: `spikes/0a-linux.sh` (all checks) or `spikes/0a-linux.sh d g` (some). The console shows one `PASS`/`FAIL`/`SKIP`/`INFO` line per result and a final `RESULT:`; the exit code is 1 on any `FAIL`. Raw output (Claude's JSON streams, probe lines, the host "core" log) goes to `spikes/work/0a.log`, and full streams to `spikes/work/<run>.jsonl`. Work files live in `spikes/work/` (ignored) and `$XDG_RUNTIME_DIR/igris-spike/`. The approval shim is `spikes/shim-approve.sh`, a bash+jq MCP stdio server that goes through the PLAN §3.3 mailbox.

| Check | Result | What was shown |
|---|---|---|
| (a) tmp+rename into `req/` inside srt fires `inotifywait` on the host | **pass** | host `inotifywait -e moved_to` saw `x1.json` |
| (b) a write to `ans/` from inside fails | **pass** | create, overwrite, delete, symlink and move-in all fail |
| (c) host-written `ans/` file is readable inside, and `inotifywait` inside sees it | **pass** | inside printed the event and the answer |
| (d) `claude -p` with the C§7.3 flags runs inside srt on the plan login; `--permission-prompt-tool` and `disableAllHooks` accepted | **pass** | init: `apiKeySource:"none"`, `igris` MCP server connected; the Bash call reached the core through the mailbox; `{"behavior":"allow"}` (no `updatedInput`) ran it, and a deny with `message` stopped it |
| (e) `--bare` with an API key: does the repo's CLAUDE.md load? | **skipped** | no API key on this machine |
| (f) reads of secrets, other repos, outside `.env`, other tasks' mailboxes fail | **pass** | with D76's settings every present target is blocked, including Claude's own files (`~/.claude.json`, `~/.claude/settings.json`, `projects/`, `history.jsonl`, `plugins/`, other installed Claude versions). Targets missing or empty on the machine are listed as **untested**, never counted as blocked (here: `~/.ssh` is empty, `~/.aws` and `~/.netrc` don't exist) |
| (g) does (d) still work with the credentials file under `mode:"mask"`? | **pass** | the agent reads it as masked, and the turn succeeds |
| (h) task A can't write task B's `req/` or plant a link the core follows | **pass** | cross-task write denied; a symlink in its own `req/` can be created and the core's lstat check rejects it |
| (i) writes outside the task (added after review) | **pass** | the host's `~/.bashrc`, `~/.claude/settings.json`, `~/.claude/startup.sh` and `~/.claude.json` are unchanged (judged on the host by size and mtime); protected names in Claude's config dir can't be written or created, missing ones included |

Final run:

```
PASS a  host inotify saw a tmp+rename into req/ made inside srt
PASS b  ans/ is read-only inside srt (create, overwrite, delete, symlink, move)
PASS c  inotify inside srt saw the host's answer and read it
PASS d  claude -p (C§7.3 flags) ran in srt on the plan login; the mailbox allowed its Bash call
PASS d  a deny through the mailbox stopped the Bash call
SKIP e  no ANTHROPIC_API_KEY, so --bare and the repo CLAUDE.md are untested (D32 open)
INFO f  denying ~ alone leaves the runtime dir and /tmp readable (why D76 denies them too)
PASS f  task settings: 9 targets blocked, worktree readable
INFO f  task settings: missing or empty here, so untested (never counted as blocked): ~/.ssh ~/.aws ~/.netrc
PASS f  Claude's settings: 17 targets blocked, worktree readable
INFO f  Claude's settings: missing or empty here, so untested (never counted as blocked): ~/.ssh ~/.aws ~/.netrc
PASS g  claude ran with the credentials file masked (the agent sees no token)
PASS h  no write to another task's req/; a symlink in its own req/ is possible and the core's lstat check rejects it
PASS i  host ~ unchanged (writes inside land in srt's throwaway tmpfs); protected config names blocked, missing ones included
INFO i  a link's own name in the config dir can be replaced (srt guards its target), so IGris rebuilds the config dir at each launch

RESULT: PASS   (details: spikes/work/0a.log)
```

### Claude's own folders (fixed after review)

The first version re-allowed reading **and writing** all of `~/.claude`, `~/.claude.json` and `~/.local/share/claude`, because Claude Code needs its login and writes session files there. That exposed every past transcript (`projects/`, `history.jsonl`), other projects' entries in `~/.claude.json` (which can hold MCP server env values), and plugin and hook folders. Worse, `~/.claude` holds scripts the host runs later (here `startup.sh` and a status-line script referenced from `settings.json`); writing those from inside would have been an escape. The deny list only covered a few names.

Now Claude runs with its own `CLAUDE_CONFIG_DIR` per task (D81). Inside the sandbox it reads only:
- the Claude binary itself (one version file);
- `~/.claude/.credentials.json`, through a link in the config dir (masked in (g));
- the resolved target of `~/.claude/CLAUDE.md` (the user's memory), through a link, read-only.

It writes only inside the config dir. IGris writes `settings.json` (`{}`: no permission rules, no hooks) and a fresh `.claude.json` at each launch, so the agent can't plant `allowedTools` or hooks for the next run. Claude then wrote `projects/`, `sessions/`, `backups/` and `.claude.json`, and the turn succeeded. Writes to `~` "succeed" inside but land in srt's private tmpfs over `~` and are thrown away; check (i) judges them on the host.

Missing paths: srt blocks creating a `denyWrite` path that doesn't exist yet (it mounts a placeholder), so `settings.local.json`, `hooks/`, `commands/`, `plugins/`, `statusline.sh` can't be created. A **link's own name** is not protected: srt applies `denyWrite` to the link's target, so the agent can replace `CLAUDE.md` or `.credentials.json` in its config dir. That only affects later runs of the same task, and IGris rebuilds the config dir (keeping only `projects/`) before each launch.

### srt behaviour the `sandbox` crate must handle (found while running 0A)

1. **`--` before the command.** srt has its own `-c <command>`; `srt bash -c '…' _ arg` loses the arguments. Run `srt --settings <f> -- <program> <args…>`.
2. **srt's `TMPDIR` holds its proxy bridge sockets.** Denying `/tmp` with srt's default `TMPDIR` cuts the network (`curl: (56) Proxy CONNECT aborted`). Pointing srt's `TMPDIR` at the task's own runtime folder (`<mailbox>/<task>/srt-tmp`, re-allowed for reading) keeps the network working with `/tmp` and the runtime dir denied. Inside, `/tmp` becomes an empty private tmpfs and `TMPDIR=/tmp/claude` is writable.
3. **srt's seccomp helper lives where srt is installed.** With srt in the npx cache under `~`, `denyRead: ["~"]` hides `vendor/seccomp/x64/apply-seccomp` and every command fails with exit 127. Re-allow srt's `vendor/` (or install srt outside `~`).
4. **Never re-allow a parent of `req/`.** In 0.0.83, an `allowRead` of `<mailbox>/<task>` is bound after the writable `req/` bind and makes `req/` read-only (the shim then fails with `Read-only file system` and Claude reports `Connection closed`). Re-allow `ans/` and `srt-tmp/` one by one.
5. **The user's own `~/.claude/CLAUDE.md` may be a symlink** (here to `~/.agents/AGENTS.md`). Under `denyRead: ["~"]` the target is hidden, so the user memory silently doesn't load. IGris re-allows the resolved target, read-only.
7. **Under `denyRead: ["~"]`, `~` inside is an empty writable tmpfs.** A write to `~/.bashrc` inside succeeds and disappears with the sandbox. Tests of "can't write X under ~" must look at the host, not at the command's exit status.
6. **Mandatory denies** were applied by srt itself: `.bashrc`, `.gitconfig`, `.mcp.json`, `.claude/commands`, `.vscode`, `.idea` and others in the worktree are bound to `/dev/null` so they can't be created.

### Other findings

- **Request ids must be random.** The first shim used `r$$-n`. Inside srt's PID namespace `$$` is the same small number on every run, so a later run's request id matched a stale answer from an earlier run. The shim's `request_bytes` check denied it (the defence works), but the turn failed. Ids are now random, and the core should clear a task's `req/` and `ans/` when the task starts.
- **No answer means the shim waits.** Until `ans/<id>.json` exists, the shim blocks; nothing defaults to allow.
- **User permission rules no longer apply:** with the private config dir, the user's `~/.claude/settings.json` (and its `permissions.allow` rules) isn't loaded, so every call that needs approval reaches IGris.
- **UNVERIFIED, and a risk for M4: token refresh.** The token was valid during the runs. The real credentials file isn't writable from inside, and under the mask the sandbox holds sentinels. If Claude refreshes inside the sandbox, the rotated token may never reach the host file and the user's own login could break. M4 must test this with an expired token, or refresh on the host before launch.
- **UNVERIFIED:** the D32 `--bare` question (no key).

## 0B: macOS

Not run yet: it needs a GitHub `macos-latest` runner, so it waits for a push. Script: `spikes/0b-macos.sh`, workflow `.github/workflows/spike-macos.yml` (on branch `task/0b-macos-spike`; delete after the run). It checks (a), (b), (c) and (f) with `fswatch`, falling back to polling every 100 ms; a dry run on Linux passed (with polling).
