-- ADR 0028：AI Agent 讀取驗證結果
CREATE TABLE project_keys (
    id            TEXT PRIMARY KEY,
    project       TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    key_hash      TEXT NOT NULL UNIQUE,
    prefix        TEXT NOT NULL,
    created_by    TEXT,
    created_at    INTEGER NOT NULL,
    expires_at    INTEGER NOT NULL,
    last_used_at  INTEGER
);
CREATE INDEX project_keys_project ON project_keys(project);

-- 問題所在位置前後的程式碼（秘密已遮蔽）
ALTER TABLE verification_issues ADD COLUMN snippet TEXT;
