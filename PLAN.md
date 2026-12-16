# IGris build plan

What to build and in what order. Reasons live in DECISIONS.md (cited as D-numbers). `C§` and `T§` are sections of `reference/IGris-Conception.html` and `reference/IGris-tuiGuide.html`. **UNVERIFIED** marks anything not yet proven.

## 1. Modules

A cargo workspace with one crate per module. Each crate has a `CONTEXT.md` contract. Dependencies point down only: `cli → core, tui → the rest → contracts`.

| Crate | Job | Owns |
|---|---|---|
| `contracts` | Shared types, socket protocol, mailbox format (§3). No logic. | Every interface. A change is an interface change. |
| `store` | SQLite records, migrations, crash recovery | `igris.db`, schema, log paths |
| `workspace` | git: worktree, base, exclude, commit with hooks off, fresh checkout, merge, push/PR, `igris.toml` commit | `.igris/worktrees/`, every git call |
| `sandbox` | Process groups, stop, time limits, srt wrapper and per-task settings | every spawn of an agent or check |
| `agents` | Adapters `fake`, `claude`, `codex`, `acp`; capability records | agent args and protocol parsing |
| `checks` | Check detection, runs, baseline cache, flags, overall word (C§8.10) | `igris.toml` parsing |
| `decide` | Providers: rules, Laya, Jev (one interface) | risk rules, the three questions |
| `core` | Task engine, scheduler, socket server, approval memory, mailbox watcher, cleanup | task states, socket, mailbox, removal policy |
| `tui` | Ratatui client | every screen |
| `cli` (package `igris`) | Commands (§2.1), output (§2.2), hidden `core` and `mcp-approve` | the command line |

**Paths:**
- Data: `$XDG_DATA_HOME/igris/` (`igris.db`, `logs/<task>/`, `repos/<id>/igris.toml`)
- Cache: `$XDG_CACHE_HOME/igris/`
- Socket: `$XDG_RUNTIME_DIR/igris/core.sock` (0600)
- Mailbox: `$XDG_RUNTIME_DIR/igris/mailbox/<task>/{req,ans,srt-tmp}/` (`srt-tmp` holds srt's proxy sockets, D77)
- Task home: `$XDG_DATA_HOME/igris/tasks/<task>/home/` (the agent's private `HOME`, XDG dirs, `TMPDIR` and Claude's config dir; D81, D84)
- Settings: `~/.config/igris/config.toml`
- On macOS there is no runtime dir, so use a short private folder instead. Socket paths are capped at about 104 bytes there (**UNVERIFIED**).

## 2. Product surface

### 2.1 Commands

| Command | Job | Arrives |
|---|---|---|
| `igris` | Opens the TUI and starts the core if needed. Opens setup when `config.toml` is missing. | M3 (setup M10) |
| `igris setup [step]` | Redo setup or one step. `/setup` in the TUI does the same. | M10 |
| `igris doctor` | Checklist; every ✗ comes with its fix | M4 basic, M10 full |
| `igris version`, `--version` | Prints the version | Task 1 |
| `igris update` | Updates IGris only from the latest GitHub Release: show, ask, download, verify the archive against `sha256.sum`, and replace the binary only if it matches | M10 |
| `igris run`, `igris export` | **Temporary**, removed at the end of M3 | Task 8 |
| hidden `igris core`, `igris mcp-approve` | Internal | Task 7, M4 |

Everything else (status, logs, approvals, land, drop, core shutdown, cleanup) lives in the TUI.

### 2.2 Output

- Human sentences by default. JSON only with `--json`.
- Every run ends in a single word: worked, failed or interrupted (exit codes 0, 1, 130).
- Errors say what happened, why, and how to fix it (`Problem`).
- Colour (green, red, yellow) only on a colour terminal, always paired with a glyph and a word. Plain output under `NO_COLOR` or when not writing to a TTY.
- Long steps show `[n/m] label…`, then the result with elapsed time.

### 2.3 Cleanup

- Allowed only under IGris's own roots: the cache, temp files, the DB's finished-task worktrees, and logs. Every path is opened beneath one of those roots (D88); anything else is refused.
- Lists items with their sizes and deletes nothing until confirmed. Branches of dropped tasks are listed unselected and are never removed automatically.
- Automatic removal:
  - landed or dropped worktrees: at land or drop
  - failed, stopped or interrupted worktrees: after 7 days
  - logs: after 30 days
  - runs at core start and once a day; the day counts live in `config.toml`

### 2.4 Task-level containment

IGris does not aim to replace or manage the user's outer execution environment. Users may run IGris directly on their operating system, inside a container, inside a virtual machine, or within a managed agent sandbox.

IGris is responsible for establishing and enforcing a task-specific containment boundary for every coding agent it launches. This boundary provides controlled access to the task workspace, approved read-only tools and resources, private temporary and runtime directories, isolated task state, process supervision, and controlled access to resources outside the task.

The containment policy is owned by IGris and applies independently of the coding agent's own permission system. Different operating systems and execution environments may need different enforcement backends, but each backend must satisfy IGris's minimum security contract (below).

Before launching an agent, IGris verifies that the required containment controls are available and active. If they can't be established, IGris refuses to launch the agent in protected mode. It never silently falls back to unrestricted execution or a weaker profile (D82).

An outer environment may provide extra isolation, but IGris doesn't assume it protects every resource or integration. Shared workspaces, credentials, host-side tools, MCP servers, sockets and other connections are accounted for explicitly.

Future versions may integrate external sandbox providers, such as managed containers or microVMs. Such integrations add execution backends; they don't change IGris's responsibility for task orchestration, permissions, verification, review and safe delivery.

**Minimum security contract (v1 backend: srt; D76–D89).**
- Filesystem: root-deny with explicit read carve-outs; the worktree, the task's `req/` and its task home are the only writable paths; another task's files, the user's home, history and credentials are invisible (D76, D83).
- Task identity: private `HOME`, XDG dirs, `TMPDIR` and `/tmp`; a cleared environment (D84).
- Agent profile: the agent's binary, an IGris-written config and the user's memory, read-only; no past conversations (D81).
- Credentials: never readable in clear by the agent where the backend can mask them; where it can't, IGris says so (D78, D85).
- Processes: own PID namespace, no capabilities, `no_new_privs`, no nested user namespaces; children die with the task (D82, 0A(k)).
- Network: no direct connections or DNS; only listed hosts through srt's proxy; metadata and host addresses refused (0A(n)).
- Approvals cross the boundary only through the task's mailbox (D36, D79, D80).
- Project config never widens the policy (D07, D86).
- Proof: both conformance suites (D89) pass for each supported combination of OS, backend and versions.

## 3. Interfaces (`crates/contracts`)

```rust
// task.rs
pub type TaskId = String;   // slug of first 4 words (≤ 24 ASCII) + "-" + 4 hex
pub enum Mode { Build, Plan, Ask, Review }
pub enum Role { Builder, Reviewer }
pub enum Tier { Light, Strong }
pub enum TaskState { Queued, Preparing, Baseline, Running, NeedsYou, Checking, Reviewing, Ready,
                     Landed, Dropped, Failed, Stopped, Interrupted }   // last five are end states
pub enum Overall { Verified, PartlyVerified, Unverified, Failed }
pub struct Criterion { pub text: String, pub state: CriterionState }
pub enum CriterionState { Shown { evidence: String }, NotShown, Unchecked, CantBeMet { reason: String } }

// agent.rs
pub enum AgentKind { Fake, Claude, Codex, Acp { name: String } }
pub struct AgentSpec {
    pub kind: AgentKind, pub program: PathBuf, pub args: Vec<String>,   // never a shell string
    pub cwd: PathBuf, pub mode: Mode, pub role: Role, pub model: Option<String>,
    pub effort: Option<String>, pub resume: Option<String>, pub max_turns: u32,   // default 50
    #[serde(skip)] pub env: Secrets,
}
pub struct Secrets(pub Vec<(String, zeroize::Zeroizing<String>)>);   // Debug prints "<redacted>"
pub enum AgentEvent {
    Started { session_id: Option<String>, version: Option<String>, capabilities: serde_json::Value },
    Text { delta: String }, Thought { text: String },
    ToolUse { kind: ToolKind, title: String, detail: String },
    FileChange { path: PathBuf, added: u32, removed: u32 },
    Usage { cost_usd: Option<f64>, estimate: bool, input_tokens: Option<u64>, output_tokens: Option<u64> },
    Permission(PermissionRequest), TurnEnded { outcome: TurnOutcome }, Exited { code: Option<i32> },
}
pub enum TurnOutcome { Completed, Interrupted, Failed { message: String } }
#[derive(thiserror::Error)] pub enum AgentError { NotFound(PathBuf), Spawn(String), Protocol(String) }
pub enum ToolKind { Read, Edit, Delete, Move, Search, Execute, Fetch, Other }
pub enum AgentCommand { Prompt(String), Answer { request_id: String, answer: Answer }, Stop }
pub struct AgentHandle { pub commands: tokio::sync::mpsc::Sender<AgentCommand> }
pub trait Adapter: Send + Sync {
    fn kind(&self) -> AgentKind;
    fn capabilities(&self) -> &Capabilities;   // from testing, not from the agent
    fn spawn(&self, spec: AgentSpec, events: tokio::sync::mpsc::Sender<AgentEvent>)
        -> Result<AgentHandle, AgentError>;
}
pub struct Capabilities { pub read_only_modes: Vec<Mode>, pub approvals: bool, pub effort: bool,
                          pub resume: bool, pub tested_version: Option<String> }

// approval.rs
pub struct PermissionRequest { pub id: String, pub kind: ToolKind, pub command: Option<String>,
    pub paths: Vec<PathBuf>, pub cwd: PathBuf, pub network_hosts: Vec<String>, pub raw: serde_json::Value }
pub enum Answer { AllowOnce, AllowForTask, Deny, DenyAndCancel }
pub struct ApprovalKey(pub String);   // exact (kind, command or paths, cwd)
pub enum CardKind { Criteria, FirstRepo, Uncommitted, Risk, CommitConfig, Permission(PermissionRequest),
                    Land { commit: String, overall: Overall, flags: Vec<String> } }
pub struct Card { pub id: String, pub task: TaskId, pub kind: CardKind }

// workspace.rs
pub enum BaseChoice { LastCommit, IncludeChanges }
pub struct Worktree { pub path: PathBuf, pub branch: String, pub base: String }

// check.rs
pub struct Check { pub name: String, pub command: String, pub dir: PathBuf, pub required: bool } // `sh -c`, inside isolation
pub enum CheckState { Passed, Failed, FailedBefore, CouldntRun, NotAvailable }
pub struct CheckResult { pub check: Check, pub state: CheckState, pub exit_code: Option<i32>,
                         pub duration_ms: u64, pub log_path: PathBuf }

// failure.rs
pub enum StopReason { TimeLimit, Cancelled { by: String }, Crashed { detail: String }, AgentExited { code: Option<i32> } }
pub struct Problem { pub what: String, pub why: String, pub fix: String }

// decision.rs
pub enum Question { Mode, Difficulty, Risk }
pub enum ProviderKind { Rules, Laya, Jev }
pub struct Guess { pub question: Question, pub choice: String, pub confidence: f32,
                   pub provider: ProviderKind, pub latency_ms: u32 }
```

### 3.1 Socket protocol

One JSON object per line, `#[serde(tag = "type", rename_all = "snake_case")]`. The client sends `hello` first; a `proto` mismatch gets `error` and the connection closes.

```rust
pub const PROTO: u32 = 1;
pub struct Request { pub id: u64, pub msg: ClientMsg }
pub enum ClientMsg {
    Hello { proto: u32, client: String },
    StartTask { repo: PathBuf, text: String, mode: Mode, agent: AgentKind, model: Option<String> },
    Subscribe { task: Option<TaskId>, since_seq: u64 },
    Message { task: TaskId, text: String },
    Answer { card: String, answer: Answer, from: String },
    Land { task: TaskId, commit: String, anyway: bool },   // commit must match the open land card
    Drop { task: TaskId }, Stop { task: TaskId }, ListTasks, Export { task: TaskId },
    CleanupScan, CleanupRun { items: Vec<PathBuf> }, Shutdown { keep_tasks: bool },
}
pub enum CoreMsg {
    Welcome { proto: u32, core_version: String },
    Ok { id: u64 }, Error { id: Option<u64>, code: String, problem: Problem },
    Task(TaskSummary), Event { task: TaskId, seq: u64, at: String, event: TaskEvent },
    Card(Card), CardClosed { card: String },
    Export { task: TaskId, record: serde_json::Value },
    CleanupList { items: Vec<CleanupItem> },
}
pub struct CleanupItem { pub path: PathBuf, pub kind: String, pub bytes: u64, pub age_days: u32 }
pub enum TaskEvent { State(TaskState), Agent(AgentEvent), Criteria(Vec<Criterion>),
    Check { phase: String, result: CheckResult }, Report(Report),
    Progress { step: u8, of: u8, label: String }, Note(String) }
pub struct TaskSummary { pub id: TaskId, pub repo: PathBuf, pub mode: Mode, pub agent: AgentKind,
    pub state: TaskState, pub overall: Option<Overall>, pub cost_usd: Option<f64>,
    pub cost_estimate: bool, pub elapsed_ms: u64, pub needs_you: bool }
pub struct Report { pub summary: String, pub overall: Overall, pub checks: Vec<CheckResult>,
    pub criteria: Vec<Criterion>, pub flags: Vec<String>, pub review: Option<String>,
    pub base_commit: String, pub final_commit: Option<String>, pub failed_step: Option<String> }
```

### 3.2 SQLite schema (`crates/store/migrations/0001.sql`)

WAL, `foreign_keys=ON`, version in `PRAGMA user_version`. On start, every task not in an end state becomes `Interrupted`.

```sql
CREATE TABLE repos  (id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL, checks_toml TEXT, first_task_ok INTEGER NOT NULL DEFAULT 0);
CREATE TABLE tasks  (id TEXT PRIMARY KEY, repo_id INTEGER NOT NULL REFERENCES repos, text TEXT NOT NULL,
  mode_guessed TEXT, mode_sent TEXT NOT NULL, agent TEXT NOT NULL, model TEXT, tier TEXT,
  state TEXT NOT NULL, overall TEXT, base_commit TEXT, branch TEXT, worktree TEXT, final_commit TEXT,
  agent_session TEXT, cost_usd REAL, cost_estimate INTEGER, created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL, ended_at TEXT, override_by TEXT, worktree_removed_at TEXT);
CREATE TABLE events (task_id TEXT NOT NULL REFERENCES tasks, seq INTEGER NOT NULL, at TEXT NOT NULL,
  kind TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY (task_id, seq));
CREATE TABLE criteria (task_id TEXT NOT NULL REFERENCES tasks, idx INTEGER NOT NULL, text TEXT NOT NULL,
  state TEXT NOT NULL, evidence TEXT, PRIMARY KEY (task_id, idx));
CREATE TABLE cards  (id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks, kind TEXT NOT NULL,
  body TEXT NOT NULL, opened_at TEXT NOT NULL, answer TEXT, answered_by TEXT, answered_from TEXT, answered_at TEXT);
CREATE TABLE allowed (task_id TEXT NOT NULL REFERENCES tasks, key TEXT NOT NULL, PRIMARY KEY (task_id, key));
CREATE TABLE check_runs (id INTEGER PRIMARY KEY, task_id TEXT REFERENCES tasks, repo_id INTEGER NOT NULL,
  commit_id TEXT NOT NULL, phase TEXT NOT NULL, name TEXT NOT NULL, command TEXT NOT NULL,
  required INTEGER NOT NULL, state TEXT NOT NULL, exit_code INTEGER, duration_ms INTEGER, log_path TEXT);
CREATE TABLE reviews (task_id TEXT NOT NULL REFERENCES tasks, round INTEGER NOT NULL, agent TEXT NOT NULL,
  body TEXT NOT NULL, PRIMARY KEY (task_id, round));
CREATE TABLE guesses (task_id TEXT REFERENCES tasks, question TEXT NOT NULL, provider TEXT NOT NULL,
  choice TEXT NOT NULL, confidence REAL, final_choice TEXT, latency_ms INTEGER);
```

### 3.3 Approval mailbox (Claude `mcp-approve` shim ↔ core)

```rust
// Folder: <mailbox>/<task>/. Inside srt, only req/ is writable; ans/ is read-only.
pub struct MailRequest { pub id: String, pub tool_name: String, pub input: serde_json::Value, pub created_at: String }
pub struct MailAnswer  { pub id: String, pub request_bytes: String,   // the exact req file the core showed
                         pub allow: bool, pub message: Option<String> }
// Write <id>.json.tmp, fsync, rename to <id>.json. Watch with notify, then re-check the file exists.
// The shim denies when request_bytes differs from what it wrote. No answer means wait; never allow.
// The core accepts only ids matching [A-Za-z0-9-]{1,64}, only regular files (a symlink is rejected),
// only in the task's own folder, and answers each id once (a replay gets nothing).
```

## 4. Milestones

Every milestone passes CI on Linux and macOS (build, test, clippy, fmt) plus its own check, then ships through its release task Rn. Live tests use `IGRIS_LIVE=1`; from M3 on they drive the core socket.

| M | Delivers | Tasks | Done when | Version |
|---|---|---|---|---|
| M0 | Risk spikes: sandbox reads, mailbox, Claude login inside srt, the containment contract (§2.4) | 0A Linux · 0B macOS runner | Results in `spikes/RESULTS.md`; Linux checks (a)–(p) pass with real canaries (j with a setup-token, then revoked; e is partial and deferred until an API key with credits, and blocks nothing); Task 2 waits for 0A | — |
| M1 | Fake task end to end, up to Ready; CI; release pipeline | Tasks 1–8, R1 (§6) | Two parallel fake tasks reach **Ready** with a commit on their branch; a crash leaves `Interrupted`; nothing is merged | 0.1.0 |
| M2 | Approvals and landing | T9 approval memory · T10 land card bound to its commit, local merge · T11 card prompts in `run`, no default · R2 | Unanswered card stays open; a different argument asks again; a stale land is refused | 0.2.0 |
| M3 | Minimal TUI | T12 loop and terminal restore · T13 Home and input · T14 task tab, log, control-char strip · T15 cards (focus+Enter, Cancel task), land card · T16 quit dialog, remove `run`/`export` · R3 | Snapshots at 80×24 and 120×40; update() tests; PTY tests of the real binary: start, type, Ctrl+C twice quits, the terminal is restored after quit and after a panic | 0.3.0 |
| M4 | Claude Code inside srt | T17 srt wrapper and `igris-sandbox-probe` (sandbox conformance, D89) · T18 mailbox watcher · T19 `mcp-approve` (rmcp) · T20 Claude adapter and its integration conformance · T21 basic doctor and launch self-test (refuses to launch when a control is missing) · T22 macOS CI job (srt, mailbox, fake agent) · R4 | Both conformance suites pass on Linux and the supported combination is recorded; a launch with a control missing is refused. Linux live: lands after a yes; outside write fails. Mailbox tests deny a swapped, replayed, wrong-task, bad-id or symlinked request, and two tasks at once never cross | 0.4.0 |
| M5 | Verification | T23 check detection · T24 runs, baseline and dependency cache · T25 fresh checkout, `igris.toml` card · T26 flags, overall word, report · T27 Land block · T28 eval-suite seed · R5 | Broken → Failed; good → Verified; none → Unverified; old failure → failed before too | 0.5.0 |
| M6 | Codex and the reviewer | T29 Codex adapter (0.175.0) · T30 reviewer, fix round, way out · T31 Codex inside srt · R6 | Codex reviews a Claude task, and the other way round | 0.6.0 |
| M7 | ACP agents | T32 ACP adapter and SDK test agent · T33 OpenCode · T34 codex-acp · R7 | Test agent covers prompt, permission and cancel; OpenCode finishes a task | 0.7.0 |
| M8 | Decision providers | T35 rules · T36 Laya · T37 Jev, key in keyring · T38 mode chip guess · R8 | Timeout or low confidence → rules; a guess never removes a card | 0.8.0 |
| M9 | Full TUI | T39 report and diff · T40 copy, OSC 52 · T41 160×50 layout · T42 colour tiers, theme · T43 motion · T44 plain mode · T45 cleanup · R9 | Snapshots at 3 sizes; theme tests; cleanup refuses paths outside its roots | 0.9.0 |
| M10 | Setup and v1 | T46 setup map and steps · T47 sample run · T48 full doctor · T49 `update` (verify before replace) · T50 macOS CI pass · R10 | Setup opens on first run only; sample run Verified on clean Linux; macOS CI green; `update` with a corrupted archive changes nothing | 1.0.0-rc.1 → 1.0.0 |

Antigravity CLI comes after M7, as its own minor release. v1 lists macOS as "CI-tested, not hands-on tested".

## 5. Releases

### 5.1 Versioning

- SemVer. One workspace version (`[workspace.package] version`), one `vX.Y.Z` tag per release. Library crates are `publish = false`.
- Public surface: CLI commands and flags, `config.toml`, `igris.toml`, socket `PROTO`, DB schema (migrations only go forward).
- Before 1.0: one minor per milestone (§4).
- After 1.0: major for breaking changes, minor for compatible features, patch for fixes.
- GitHub Releases only until 1.0.0; nothing goes to crates.io.

### 5.2 Patches

- A bug in 0.3.0 is fixed in 0.3.1; a bug in 1.2.0 in 1.2.1. A bug in 1.0.0-rc.1 is fixed in 1.0.0-rc.2.
- A patch holds only fixes, security fixes and dependency updates that leave the public surface alone. It never adds a migration, a `PROTO` change, a config-format change, a flag or a feature; those go in the next minor, or a major if they break.
- Fix on `main` first. If `main` has nothing else unreleased, release from `main`. Otherwise cut `release/X.Y` from tag `vX.Y.0`, cherry-pick the fix, tag there, then merge `release/X.Y` back into `main`.
- Only the newest release line gets fixes. A published tag is never moved or deleted; a broken release is corrected by a newer one.

### 5.3 Release steps (task Rn, only after Rafet's yes)

1. Bump `workspace.package.version`.
2. Run `git cliff --tag vX.Y.Z -o CHANGELOG.md`. The changelog follows Keep a Changelog and is built from Conventional Commits.
3. Open a PR; Rafet merges.
4. `git tag vX.Y.Z && git push origin vX.Y.Z`.
5. The cargo-dist workflow builds the Linux and macOS tarballs, the shell installer and `sha256.sum`, then creates the GitHub Release. Pre-release versions are marked as such.
6. Install test on fresh `ubuntu-latest` and `macos-latest` runners: download the archive and `sha256.sum`, check `sha256sum -c`, run the shell installer, and confirm `igris version` prints the new version.

## 6. Tasks (M0, M1)

Rules for every task are in AGENTS.md. A task that creates a crate also writes its `CONTEXT.md` from `_templates/crate-CONTEXT.md`. **Prerequisite:** Rust 1.100.1 stable through rustup (done: plain `cargo --version` gives 1.100.1).

**Task 0A: Linux risk spike** (throwaway; can run in parallel with Task 1)
- Goal: prove the sandbox's read limits, the mailbox and the Claude login inside srt, with shell scripts only. Run srt as `npx --package @anthropic-ai/sandbox-runtime@0.0.83 srt --settings <file> …`.
- May touch: `spikes/**`.
- Reads: PLAN §3.3; C§7.3, C§13.
- Checks:
  - (a) a tmp+rename into `req/` inside srt fires `inotifywait` on the host
  - (b) a write to `ans/` from inside fails
  - (c) a host-written `ans/` file is readable inside srt, and an `inotifywait` inside sees it
  - (d) a `claude -p` turn with the C§7.3 flags runs inside srt on the subscription login, and `--permission-prompt-tool` and `disableAllHooks` are accepted
  - (e) with `--bare` and an API key, does the repo's CLAUDE.md load? Without a key, mark it skipped.
  - (f) with `denyRead` on `~` and `allowRead` only on what the task needs, reads of `~/.ssh`, `~/.gnupg`, `~/.config/gh`, `~/.codex/auth.json`, another repo and `.env` files outside the worktree all fail
  - (g) does (d) still work with `~/.claude/.credentials.json` under `credentials.files` `mode: "mask"`? It needs `network.tlsTerminate`, and on macOS a masked file is denied. If not, record what the agent can read.
  - (h) the sandbox of task A can't write task B's `req/`, and can't place a symlink in its own `req/` that the core would follow
  - Added by the containment review (D82–D89). Every denied-access check first proves on the host that its target exists (synthetic canaries in `~/.igris-canary/<run>/`, `/tmp` and the runtime dir, removed after the run), then verifies on the host that it is unchanged:
  - (i) writes outside the task: the real home is unchanged; protected names in the agent's config dir can't be written or created, missing ones included
  - (j) setup-token (D85, passed 16 Dec): auth without `--bare`; masked, the agent sees a sentinel in its variable and `/proc`; no other host gets the real value; an inherited `ANTHROPIC_API_KEY` takes precedence; revocation leaves the user's own login alone (by hand)
  - (k) root-deny view (D83): what `/`, `/proc`, `/dev` and `/sys` show; no host process, block device, nested user namespace or host socket; `no_new_privs`, no capabilities
  - (l) private `HOME`, XDG dirs and `TMPDIR` (D84); no host session variables
  - (m) project settings, hooks, permission rules and `.mcp.json` have no effect under the guard flags, with a control run that shows they do without them
  - (n) network: direct IPv4/IPv6, DNS, unlisted hosts, metadata and host loopback closed; the allowed provider answers
  - (p) what must still work: worktree read, write and create, tools run, settings readable but not writable, cache and temp writable
- Done: `spikes/RESULTS.md` records pass, fail or skipped per check, with commands and output. One DECISIONS line per result.

**Task 0B: macOS risk spike** (throwaway)
- Goal: checks (a)–(c) and (f) under srt on a GitHub `macos-latest` runner, with canaries as in 0A. Use `fswatch`, or polling if it's missing. Also try a root-deny policy and record what macOS needs (D83: no copy of the Linux list).
- May touch: `spikes/**`, `.github/workflows/spike-macos.yml` (delete it after the run).
- Reads: as 0A.
- Done: results appended to `spikes/RESULTS.md`. If watching `ans/` fails inside the sandbox, the shim polls every 100 ms.

**Task 1: Workspace skeleton and CI**
- Goal:
  - workspace with `members = ["crates/*"]`, `[workspace.package] version = "0.1.0"`, and libraries set to `publish = false`
  - package `igris` at `crates/cli`, with `igris version` and `--version`
  - `rust-toolchain.toml` and lint config
  - CI on `ubuntu-latest` and `macos-latest` for every PR: build, test, clippy, fmt
- May touch: `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `rustfmt.toml`, `.gitignore`, `.github/workflows/ci.yml`, `crates/cli/**`, `crates/contracts/{Cargo.toml,CONTEXT.md,src/lib.rs}` (lib.rs empty).
- Reads: PLAN §1, §5.1.
- Done: all four commands pass locally and on both runners. `cargo run -p igris -- version` prints `igris 0.1.0`.

**Task 2: Contracts** (after 0A)
- Goal: every type in §3, §3.1 and §3.3, with serde. `Secrets` is never serialized and its Debug redacts the values.
- May touch: `crates/contracts/**`.
- Reads: PLAN §3; C§2, C§4, C§9.
- Done: a round-trip test for every variant; golden JSON fixtures for `ClientMsg`, `CoreMsg`, `MailRequest` and `MailAnswer`; Debug of `Secrets` shows no value.

**Task 3: Store**
- Goal: the §3.2 schema, migrations, functions for tasks, events, cards and allowed keys, and `recover()`.
- May touch: `crates/store/**`.
- Reads: PLAN §3.2; C§4, C§15.
- Done: data survives a reopen; `seq` order holds; `Running` becomes `Interrupted` after `recover()`; an unknown `user_version` is an error.

**Task 4: Workspace (git)** (after Task 5)
- Goal: worktree at `.igris/worktrees/<task>` on `igris/<task>`; record the base; exclude `.igris/` once; commit with hooks off; merge locally (used from M2); remove, only through `sandbox::paths::inside`; `commit_only(repo, "igris.toml")`.
- May touch: `crates/workspace/**`.
- Reads: PLAN §3 (workspace.rs); C§6, C§8.11.
- Done:
  - with a failing `pre-commit` hook that writes a marker, the commit succeeds and the marker never appears
  - `.igris/` doesn't show in `git status`
  - remove leaves nothing behind, and refuses a path outside `.igris/worktrees/`
  - `commit_only` leaves other staged files staged and uncommitted
  - every regular file has `st_nlink == 1` after creation and after importing dirty or untracked files; a planted hard link is recreated or the task stops (D87)

**Task 5: Process supervisor**
- Goal: `process_group(0)`; stop with SIGINT, then SIGTERM, then SIGKILL (`nix::sys::signal::killpg`); wait for all children; time limit; `kill_on_drop(true)`. Plus `paths::inside(root, path)`: opens the path relative to a descriptor of `root` and refuses anything that escapes it (D88): on Linux `openat2` with `RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS`, on macOS a descriptor-relative walk with `O_NOFOLLOW` on each component. Which crate exposes `openat2` is **UNVERIFIED**; check docs.rs first. Every write or delete IGris makes from M1 on goes through it.
- May touch: `crates/sandbox/**`.
- Reads: C§4, C§8.12.
- Done: after `stop()`, neither an `sh` nor its `sleep 300` grandchild is alive. A time-limit test returns `StopReason::TimeLimit`. `inside` refuses `../x`, an absolute path elsewhere, a symlink pointing out of `root`, and a symlink swapped in while a loop keeps opening the path. All pass on both runners.

**Task 6: Fake agent**
- Goal: replay a JSONL recording of `AgentEvent`s, apply its file edits in `cwd` (through `sandbox::paths::inside`), wait on `Permission` until an `Answer` arrives, stop on `Stop`.
- May touch: `crates/agents/{Cargo.toml,CONTEXT.md,src/lib.rs,src/fake.rs}`, `crates/agents/tests/fake*.rs`, `crates/agents/fixtures/fake/**`.
- Reads: PLAN §3 (agent.rs); C§7.2, C§8.13.
- Done: events arrive in order; Stop gives `TurnEnded{Interrupted}` then `Exited`; a Deny shows in the next event.

**Task 7: Core engine and socket**
- Goal: hidden `igris core` entry (a lib function); socket 0600 with the macOS fallback (§1); `hello` check; the M1 flow up to Ready (worktree, fake agent, commit); events go to the DB and to subscribers; at most 2 tasks per agent type; `Export`.
- May touch: `crates/core/**`.
- Reads: PLAN §1, §3.1; C§3, C§4.
- Done:
  - two StartTasks reach Ready while a third waits as Queued
  - streamed events equal stored events
  - a wrong `proto` gets an `error` with `Problem` filled in
  - the socket path fits the macOS limit

**Task 8: CLI** (temporary run and export, output rules)
- Goal:
  - `igris run "<task>" [--agent fake] [--repo .]` starts the core if needed, shows `[n/m]` progress, and stops at Ready, printing the branch and commit (landing arrives in M2)
  - `igris export <task>` prints JSON
  - output follows §2.2
- May touch: `crates/cli/**`.
- Reads: PLAN §2; C§15; T§17.
- Done:
  - the M1 end-to-end test passes: two parallel runs both reach Ready with a commit on their branch and the base branch unchanged; killing the core leaves `Interrupted`
  - `NO_COLOR=1` with piped output has no escape codes
  - a missing repo prints what, why and fix, and exits 1

**Task R1: Release pipeline and 0.1.0**
- Goal: `dist init` for Linux and macOS with a shell installer; `cliff.toml`; `CHANGELOG.md`.
- May touch: `Cargo.toml` or `dist-workspace.toml` (whichever `dist init` writes), `.github/workflows/release.yml`, `cliff.toml`, `CHANGELOG.md`.
- Reads: PLAN §5.
- Done:
  - `dist plan` lists only `igris`, for both targets
  - the tag pattern in `release.yml` is noted in DECISIONS, including whether a tag on `release/*` triggers it
  - after the `v0.1.0` tag, the Release holds both tarballs, the installer and `sha256.sum`, and the install test (§5.3 step 6) passes on both runners

## 7. Pinned versions (15 Dec 2026)

| Name | Version | Link |
|---|---|---|
| Rust (rustup 1.29.3, stable) | 1.100.1 | https://rust-lang.org/tools/install |
| tokio | 1.54.2 | https://docs.rs/tokio |
| serde / serde_json / toml | 1.0.230 / 1.0.157 / 1.2.3 | https://crates.io/crates/serde |
| clap / anstream / anstyle | 4.6.10 / 1.0.1 / 1.0.15 | https://crates.io/crates/clap |
| directories / notify / nix | 6.0.0 / 9.0.0 / 0.32.0 | https://crates.io/crates/notify |
| rusqlite (`bundled`) | 0.44.0 | https://crates.io/crates/rusqlite |
| thiserror / anyhow / tracing | 2.0.21 / 1.0.105 / 0.1.45 | https://crates.io/crates/thiserror |
| agent-client-protocol (`process`, v1 only) | 5.9.0 | https://github.com/agentclientprotocol/rust-sdk |
| rmcp (`server`, `transport-io`, `macros`) | 3.15.0 | https://github.com/modelcontextprotocol/rust-sdk |
| keyring / zeroize | 4.2.0 / 1.9.2 | https://crates.io/crates/keyring |
| ratatui / crossterm / ratatui-textarea / tachyonfx | 0.30.2 / 0.29.0 / 0.9.5 / 0.25.3 | https://crates.io/crates/ratatui |
| throbber-widgets-tui / tui-markdown / unicode-width | 0.11.1 / 0.3.15 / 0.2.3 | https://crates.io/crates/tui-markdown |
| insta / portable-pty / vt100 / tempfile | 1.49.0 / 0.9.0 / 0.18.1 / 3.27.0 | https://crates.io/crates/insta |
| cargo-dist / git-cliff | 0.34.0 / 2.14.2 | https://axodotdev.github.io/cargo-dist/book/ |
| Claude Code | 2.1.347 | https://code.claude.com/docs/en/headless |
| Codex CLI (types from `codex app-server generate-json-schema`) | 0.175.0 | https://learn.chatgpt.com/docs/app-server.md |
| codex-acp (npm `@agentclientprotocol/codex-acp`) | 2.15.0 | https://github.com/agentclientprotocol/codex-acp |
| OpenCode | 2.5.1 | https://opencode.ai/docs/acp |
| srt (npm `@anthropic-ai/sandbox-runtime`) | 0.0.83 | https://github.com/anthropics/sandbox-runtime |
