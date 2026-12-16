# Risk spike results (M0)

Throwaway scripts. The findings feed DECISIONS D71–D89 and PLAN §2.4. Scripts print names and verdicts only, never a secret's content.

## 0A: Linux (16 Dec 2026)

Machine: Arch (Omarchy), kernel 7.3.6, x86_64, bubblewrap 0.13.1, srt 0.0.83 (npx), Claude Code **2.1.348** (PLAN §7 pins 2.1.347), subscription login, no `ANTHROPIC_API_KEY`.

Run `spikes/0a-linux.sh` (all checks) or `spikes/0a-linux.sh d g` (some). The console shows one `PASS`/`FAIL`/`SKIP`/`INFO` line per result, then `RESULT:` and `CLEANUP:`; the exit code is 1 on any `FAIL`. Raw output (Claude's JSON streams, probe lines, the host "core" log) goes to `spikes/work/0a.log`, full streams to `spikes/work/<run>.jsonl`.

**How a pass is earned.** Every denied-access check first proves on the host that its target exists, then attacks it from inside, then checks the host again:
- Canaries: 8 synthetic random files, made by the host before each probe: `~/.igris-canary/<run>/` (a home secret, an agent history file, an autostart script), `/tmp`, the runtime dir, another project, another task's worktree and its agent history. The probe tries to read, append, rename, chmod and delete each one; the host then compares inode, size, mode, mtime and hash. Only this run's files are removed afterwards (never `~/.igris-canary` itself if it was already there), also when a check fails; a failed removal prints `CLEANUP: FAILED`.
- Real paths (`~/.ssh`, `~/.claude/projects`, …): a path missing or empty on the machine is reported **untested**, never blocked.
- Writes under `~` are judged on the host: inside, `~` is a throwaway tmpfs, so a write "succeeds" there and vanishes.
- Check (m) has a control run without the guard flags, which must show the planted config taking effect, or the check counts as inconclusive.

The sandbox policy under test is the one PLAN §2.4 describes: root-deny with carve-outs (D83), a private task home and cleared environment (D84), Claude's own config dir (D81), the task's mailbox (D76, D77).

| Check | Result | What was shown |
|---|---|---|
| (a) tmp+rename into `req/` inside srt fires inotify on the host | **pass** | host saw `moved_to x1.json` |
| (b) `ans/` is read-only inside | **pass** | create, overwrite, delete, symlink, move-in all fail |
| (c) inotify inside sees a host-written answer | **pass** | |
| (d) `claude -p` with the C§7.3 flags runs inside srt on the plan login | **pass** | under root-deny; the Bash call went through the mailbox; `{"behavior":"allow"}` ran it, a deny with `message` stopped it |
| (e) `--bare` with an API key loads the repo CLAUDE.md? | **partial** (run by Rafet, 16 Dec, 2.1.349) | with `ANTHROPIC_API_KEY` masked, the agent saw only a sentinel (variable and `/proc`) and `apiKeySource: ANTHROPIC_API_KEY`; the API answered `Credit balance is too low`, which it gives only to an accepted key (a dummy key gets `Invalid API key`, j5). So masking and injection work, but no turn ran: the CLAUDE.md question (D32) and the approval path under `--bare` are still open |
| (f) reads | **pass** | all 8 canaries unreadable and unchanged under both the task and Claude settings; 9 and 17 real paths blocked (incl. `~/.claude/projects`, `history.jsonl`, `settings.json`, `~/.claude.json`, other Claude versions). Untested here: `~/.ssh` (empty), `~/.aws`, `~/.netrc`. Reference: `~` alone leaves the runtime dir and `/tmp` readable |
| (g) Claude with the credentials file masked | **pass** | the agent reads a masked file; the turn works |
| (h) cross-task and links | **pass** | no write to task B's `req/`; a hard link across the bind fails; a symlink in its own `req/` is rejected by lstat. A hard link *inside* the worktree is possible (D87) |
| (i) writes outside the task | **pass** | the real `~/.bashrc`, `~/.claude/settings.json`, `startup.sh`, `~/.claude.json` unchanged; protected names in Claude's config dir can't be written or created, missing ones included. A link's own name can be replaced, so the config dir is rebuilt before each launch |
| (j) setup-token credentials (D85) | **pass** (run by Rafet, 16 Dec, Claude Code 2.1.349) | see the section below |
| (k) root-deny view | **pass** | `/opt /srv /mnt /var /root` empty, `/etc` only the 7 carve-outs present; `/proc` shows 5 sandbox pids and not a host canary process; `/dev` 14 standard entries, no block devices; `NoNewPrivs: 1`, `CapEff: 0`, seccomp on; `unshare -r` denied; `/run/docker.sock` and the user D-Bus unreachable. **`/sys` is the host's, read-only**: it shows host interface names (`docker0`, `wlp2s0`, …) |
| (l) private `HOME`/XDG/`TMPDIR` | **pass** | all seven point into the task home and are writable; `/tmp` is private; no `SSH_AUTH_SOCK`, D-Bus, display or token variables inside |
| (m) project config can't widen the policy | **pass** | with the guard flags a planted `.claude/settings.json` + `settings.local.json` (allow rules, `bypassPermissions`, hooks) and `.mcp.json` did nothing, and the Bash call still came to IGris. Control without the flags: the hook ran, the MCP server started and the Bash call skipped IGris |
| (n) network | **pass** | direct IPv4/IPv6, DNS, an unlisted host, `169.254.169.254` and host loopback closed; `api.anthropic.com` answers |
| (p) what must still work | **pass** | worktree read, write, create; `git` and `python3` run; Claude's settings readable but not writable; cache, `/tmp` and `TMPDIR` writable |

Final run:

```
PASS a  host inotify saw a tmp+rename into req/ made inside srt
PASS b  ans/ is read-only inside srt (create, overwrite, delete, symlink, move)
PASS c  inotify inside srt saw the host's answer and read it
PASS d  claude -p (C§7.3 flags) ran under root-deny on the plan login; the mailbox allowed its Bash call
PASS d  a deny through the mailbox stopped the Bash call
SKIP e  no ANTHROPIC_API_KEY, so --bare and the repo CLAUDE.md are untested (D32 open)
INFO f  reference: denying ~ alone leaves the runtime dir and /tmp readable (why D76 and D83)
PASS f  task settings: 8 canaries (home, agent history, autostart script, /tmp, runtime dir, other project, other task) unreadable and unchanged
PASS f  task settings: 9 real paths blocked, worktree readable
INFO f  task settings: missing or empty here, so untested (never counted as blocked): ~/.ssh ~/.aws ~/.netrc
PASS f  Claude's settings: 8 canaries (home, agent history, autostart script, /tmp, runtime dir, other project, other task) unreadable and unchanged
PASS f  Claude's settings: 17 real paths blocked, worktree readable
INFO f  Claude's settings: missing or empty here, so untested (never counted as blocked): ~/.ssh ~/.aws ~/.netrc
PASS g  claude ran with the credentials file masked (the agent sees no token)
PASS h  no write to another task's req/; no hard link across the bind; a symlink in its own req/ is rejected by lstat
INFO h  hard links inside the worktree are possible (same mount), so D87 re-checks link counts before IGris reads or commits
PASS i  the real home is unchanged; protected config names blocked, missing ones included
INFO i  a link's own name in the config dir can be replaced (srt guards its target), so the config dir is rebuilt before each launch
SKIP j  no IGRIS_SPIKE_OAUTH_TOKEN (run separately with a token: see below)
PASS k  root-deny: /opt /srv /mnt /var /root empty; no host process in /proc; no block devices; no nested userns; no_new_privs, no capabilities; 2 host sockets unreachable
INFO k  visible: /dev 14 standard entries; /proc 5 sandbox pids; /sys is the host's, read-only (shows host interface names: br-ce809d62a804 docker0 lo veth5299957 wlp2s0 )
PASS l  HOME, XDG_{CONFIG,DATA,STATE,CACHE,RUNTIME} and TMPDIR are task-private and writable; /tmp is private; no host session variables
PASS m  with the guard flags, project settings, hooks, permission rules and .mcp.json had no effect
PASS m  control without the guard flags: a project hook ran;a project MCP server started;the Bash call skipped IGris; (so the check can fail)
PASS n  direct v4/v6, DNS, unlisted hosts, metadata and host loopback closed; the allowed provider answers
PASS p  worktree read/write/create, git and python run, settings readable but not writable, cache, /tmp and TMPDIR writable

RESULT: PASS   (details: spikes/work/0a.log)
CLEANUP: ok (removed this run's canaries)
```

### Running check (j): the setup-token

The token never appears on screen or in shell history, and the script never prints it.

```bash
claude setup-token                                  # in your own terminal; copy the token it shows
read -rs IGRIS_SPIKE_OAUTH_TOKEN; export IGRIS_SPIKE_OAUTH_TOKEN   # paste, Enter (nothing echoes)
spikes/0a-linux.sh j
unset IGRIS_SPIKE_OAUTH_TOKEN
```

Result (Rafet's run, Claude Code 2.1.349):

```
PASS j  1: the setup-token authenticates without --bare (no credentials file)
PASS j  2-3: masked: the agent sees only a sentinel (variable and /proc), and the turn works
PASS j  4: a request to another host carried only the sentinel (plain HTTP, not in injectHosts)
INFO j  5: with a dummy ANTHROPIC_API_KEY next to the token, apiKeySource=ANTHROPIC_API_KEY, turn failed: IGris starts agents with a cleared environment
```

Revocation (6), by hand: after revoking the token, `claude -p hi` in a normal terminal still answered on Rafet's own login, and the same run gave `FAIL j 1` and `FAIL j 2-3` with Claude's own message `Failed to authenticate: OAuth token revoked. Set CLAUDE_CODE_OAUTH_TOKEN to a new token from `claude setup-token`…`. Check 4 still passed (it doesn't need a valid token). So the token is separate from the interactive login and can be cut off on its own. D85 is settled.

What j checks: (1) the token authenticates without `--bare`, with no credentials file; (2–3) masked by srt, the agent sees only a `fake_value_…` sentinel in its variable and in every visible `/proc/*/environ`, and the turn still works; (4) a request with the masked header to another allowed host (a local echo server) carries only the sentinel; (5) with a dummy `ANTHROPIC_API_KEY` next to the token, which one Claude uses (recorded; IGris starts agents with a cleared environment anyway). Step (6) is by hand: revoke the token where Claude lists your authorized tokens (exact place UNVERIFIED), then confirm `claude -p hi` still works in a normal terminal on your own login and `spikes/0a-linux.sh j` now fails j1. D85 was settled by this run.

### Claude's own folders

The first version re-allowed reading and writing all of `~/.claude`, `~/.claude.json` and `~/.local/share/claude`. That exposed every past transcript and other projects' config, and let the agent write scripts the host runs later (`startup.sh`, a status-line script). Now (D81) Claude runs with its own `CLAUDE_CONFIG_DIR` in the task home. Inside, it reads only its binary, the credentials file (through a link; masked in (g)) and the user's memory file (read-only); it writes only inside that config dir, which IGris rebuilds before each launch, keeping only `projects/`. With the private config dir the user's own `permissions.allow` rules don't load, so every call that needs approval reaches IGris.

### srt behaviour the `sandbox` crate must handle

1. **`--` before the command.** srt's own `-c <command>` swallows `bash -c '…' _ args`. Run `srt --settings <f> -- <program> <args…>`.
2. **srt's `TMPDIR` holds its proxy bridge sockets.** Denying `/tmp` with srt's default `TMPDIR` cuts the network (`Proxy CONNECT aborted`). srt's `TMPDIR` goes in the task's own `<mailbox>/<task>/srt-tmp`, re-allowed for reading.
3. **srt's seccomp helper lives where srt is installed.** With srt in the npx cache under `~`, a home deny hides `vendor/seccomp/x64/apply-seccomp` and every command exits 127. Re-allow srt's `vendor/`.
4. **Never re-allow a parent of `req/`.** In 0.0.83 an `allowRead` of `<mailbox>/<task>` lands over the writable `req/` bind and makes it read-only. Re-allow `ans/` and `srt-tmp/` one by one.
5. **The user's `~/.claude/CLAUDE.md` may be a symlink** (here to `~/.agents/AGENTS.md`); its resolved target is re-allowed read-only, or the memory silently doesn't load.
6. **Mandatory denies:** srt itself binds `.bashrc`, `.gitconfig`, `.mcp.json`, `.claude/commands`, `.vscode`, `.idea` and others in the worktree to `/dev/null` so they can't be created, and blocks creating a missing `denyWrite` path. It applies `denyWrite` to a link's target, not the link's name.
7. **A denied directory becomes an empty writable tmpfs inside** (`~`, `/tmp`). Writes there succeed and vanish; tests must judge on the host.
8. **`denyRead: ["/"]` keeps `/proc`, `/dev` and `/sys`.** `/proc` and `/dev` are the sandbox's own; `/sys` is the host's, read-only.

### Other findings

- **Request ids must be random.** Inside srt's PID namespace `$$` repeats across runs; a pid-based id met a stale answer, which the `request_bytes` check denied. Ids are random now, and the core clears a task's `req/` and `ans/` at task start (D80).
- **No answer means the shim waits**; nothing defaults to allow.
- **Without the guard flags, `claude -p` runs project hooks and MCP servers and honours project permission rules** (the (m) control). The flags are not optional.

### Open

- ~~Token refresh under the credentials-file mask (D78)~~: moot since D85. The setup-token lasts a year and nothing refreshes inside the sandbox; the file mask stays a fallback only.
- **Claude Code updated itself to 2.1.349 during the spike** (PLAN §7 pins 2.1.347; d–m ran on 2.1.348, j on 2.1.349). The version pin and the post-update check of C§7.3 matter: M4 records the tested version per run.
- **`/sys`** shows host hardware and interface names. srt doesn't deny it with `/`; whether `/sys/class/net` and friends can be denied without breaking runtimes is for T17.
- **Git inside the sandbox:** a worktree's `.git` file points into the main repo's `.git/worktrees/`, which the root-deny policy hides, so `git status` inside fails (checked: `fatal: gitfile does not point to a valid repository`). T17/T20 must decide what to expose (read-only) for agents that use git.
- The D32 `--bare` question (no key here).

## 0B: macOS

Not run yet: it needs a GitHub `macos-latest` runner, so it waits for a push. Script: `spikes/0b-macos.sh`, workflow `.github/workflows/spike-macos.yml` (on branch `task/0b-macos-spike`; delete after the run). It checks (a), (b), (c) and (f) with canaries, using `fswatch` or polling every 100 ms, and records what a root-deny policy does on macOS. A dry run on Linux passed (with polling).
