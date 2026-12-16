# Risk spike results (M0)

Throwaway scripts; the findings feed DECISIONS D71–D80. Scripts print names and pass/fail only, never a secret's content.

## 0A: Linux (16 Dec 2026)

Machine: Arch (Omarchy), kernel 7.3.6, x86_64, bubblewrap 0.13.1, srt 0.0.83 (npx), Claude Code **2.1.348** (PLAN §7 pins 2.1.347; 2.1.348 is what is installed), subscription login, no `ANTHROPIC_API_KEY`.

Run: `spikes/0a-linux.sh` (all checks) or `spikes/0a-linux.sh d g` (some). Work files go to `spikes/work/` (ignored) and `$XDG_RUNTIME_DIR/igris-spike/`. The approval shim is `spikes/shim-approve.sh`, a bash+jq MCP stdio server that goes through the PLAN §3.3 mailbox. The script's host-side "core" loop answers each request, echoing its exact bytes.

| Check | Result | What was shown |
|---|---|---|
| (a) tmp+rename into `req/` inside srt fires `inotifywait` on the host | **pass** | host `inotifywait -e moved_to` printed `x1.json` |
| (b) a write to `ans/` from inside fails | **pass** | create, overwrite, delete, symlink and move-in all fail (`Read-only file system`) |
| (c) host-written `ans/` file is readable inside, and `inotifywait` inside sees it | **pass** | inside printed `r1.json` then its content |
| (d) `claude -p` with the C§7.3 flags runs inside srt on the plan login; `--permission-prompt-tool` and `disableAllHooks` accepted | **pass** | init: `apiKeySource:"none"`, `mcp_servers:[{"name":"igris","status":"connected"}]`; the Bash call `echo hi > hello.txt` reached the core through the mailbox; `{"behavior":"allow"}` (no `updatedInput`) let it run, result `DONE`, cost $0.0006. A second run answered deny: `{"behavior":"deny","message":…}` stopped the call and no file appeared |
| (e) with `--bare` and an API key, does the repo's CLAUDE.md load? | **skipped** | no API key on this machine (the script has the test: a CLAUDE.md asking for a marker word) |
| (f) with `denyRead` on `~`, reads of secrets, another repo and outside `.env` fail | **pass, with a change** | `~` alone blocks `~/.ssh`, `~/.gnupg`, `~/.config/gh`, `~/.codex/auth.json`, another repo and an outside `.env`, but **leaves `$XDG_RUNTIME_DIR` and `/tmp` readable**: task B's `req/b1.json`, other sessions' folders. Denying `~`, `$XDG_RUNTIME_DIR` and `/tmp` (and re-allowing only what the task needs) blocks every target, also with Claude's extra reads |
| (g) does (d) still work with `~/.claude/.credentials.json` under `credentials.files` `mode:"mask"`? | **pass** | the agent reads the file as masked (no `sk-ant-` token in it), and the same Claude turn as (d) succeeds |
| (h) task A can't write task B's `req/`, and can't plant a link the core would follow | **pass** | cross-task write denied; a hardlink into own `req/` fails (`EXDEV` across the bind); **a symlink in own `req/` can be created**, and the core filter (lstat: regular file, not a link, link count 1) rejects it |

Output of the final full run (summary):

```
a  pass    host inotifywait saw moved_to x1.json from inside srt
b  pass    create, overwrite, delete, symlink and move into ans/ all denied
c  pass    inotifywait inside srt saw the host's r1.json and read it
d  pass    claude -p with the C§7.3 flags ran in srt on the plan login; Bash approved through the mailbox
d  pass    a deny answer through the mailbox stops the Bash call
e  skipped no ANTHROPIC_API_KEY
f  FAIL    plain task settings: LEAK /run/user/1000/igris-spike/mailbox/taskB/req/b1.json LEAK /run/user/1000: at-spi bus ccd-ssh.1000 cc-socks  LEAK /tmp: … claude-1000
f  pass    Claude's settings (runtime dir and /tmp denied too): every target blocked, worktree readable
f  pass    runtime dir and /tmp denied, own mailbox re-allowed: every target blocked, worktree readable
g  pass    claude ran with the credentials file masked
h  pass    cross-task write denied; links in own req/ can be created but are rejected by lstat
```

The `f FAIL` line is the `~`-only configuration, kept on purpose to show the leak.

### srt behaviour the `sandbox` crate must handle (found while running 0A)

1. **`--` before the command.** srt has its own `-c <command>`; `srt bash -c '…' _ arg` loses the arguments. Run `srt --settings <f> -- <program> <args…>`.
2. **srt's `TMPDIR` holds its proxy bridge sockets.** Denying `/tmp` with srt's default `TMPDIR` cuts the network (`curl: (56) Proxy CONNECT aborted`). Pointing srt's `TMPDIR` at the task's own runtime folder (`<mailbox>/<task>/srt-tmp`, re-allowed for reading) keeps the network working with `/tmp` and the runtime dir denied. Inside, `/tmp` becomes an empty private tmpfs and `TMPDIR=/tmp/claude` is writable.
3. **srt's seccomp helper lives where srt is installed.** With srt in the npx cache under `~`, `denyRead: ["~"]` hides `vendor/seccomp/x64/apply-seccomp` and every command fails with exit 127. Re-allow srt's `vendor/` (or install srt outside `~`).
4. **Never re-allow a parent of `req/`.** In 0.0.83, an `allowRead` of `<mailbox>/<task>` is bound after the writable `req/` bind and makes `req/` read-only (the shim then fails with `Read-only file system` and Claude reports `Connection closed`). Re-allow `ans/` and `srt-tmp/` one by one.
5. **The user's own `~/.claude/CLAUDE.md` may be a symlink** (here to `~/.agents/AGENTS.md`). Under `denyRead: ["~"]` the target is hidden, so the user memory silently doesn't load. IGris should re-allow the resolved target of that file, read-only.
6. **Mandatory denies** were applied by srt itself: `.bashrc`, `.gitconfig`, `.mcp.json`, `.claude/commands`, `.vscode`, `.idea` and others in the worktree are bound to `/dev/null` so they can't be created.

### Other findings

- **Request ids must be random.** The first shim used `r$$-n`. Inside srt's PID namespace `$$` is the same small number on every run, so a later run's request id matched a stale answer from an earlier run. The shim's `request_bytes` check denied it (the defence works), but the turn failed. Ids are now random, and the core should clear a task's `req/` and `ans/` when the task starts.
- **No answer means the shim waits.** Until `ans/<id>.json` exists, the shim blocks; nothing defaults to allow.
- **Claude's own writes:** with `~/.claude` and `~/.claude.json` writable (minus `settings*.json`, `CLAUDE.md`, `plugins`, `hooks`, `commands`, `agents`, `skills`), Claude ran normally.
- **Open, for M4:** user-level `permissions.allow` rules in `~/.claude/settings.json` still load under `--setting-sources user` and could approve a call before the prompt tool is asked. Not tested here.
- **UNVERIFIED:** token refresh under the mask (the token was valid during the runs); the D32 `--bare` question (no key).

## 0B: macOS

Not run yet: it needs a GitHub `macos-latest` runner, so it waits for a push. Script: `spikes/0b-macos.sh`, workflow `.github/workflows/spike-macos.yml` (on branch `task/0b-macos-spike`; delete after the run). It checks (a), (b), (c) and (f) with `fswatch`, falling back to polling every 100 ms; a dry run on Linux passed (with polling).
