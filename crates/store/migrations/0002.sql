-- The task whose agent started this one.
ALTER TABLE tasks ADD COLUMN parent_id TEXT REFERENCES tasks;
