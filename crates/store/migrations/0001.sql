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
