-- ADR 0027：同一個 GitHub 安裝可由多位成員共用
CREATE TABLE github_installation_members (
    installation  INTEGER NOT NULL REFERENCES github_installations(id) ON DELETE CASCADE,
    account       TEXT NOT NULL REFERENCES users(account),
    github_login  TEXT,
    repos         TEXT,              -- JSON 陣列；NULL＝安裝內全部
    linked_at     INTEGER NOT NULL,
    PRIMARY KEY (installation, account)
);
-- 既有擁有者維持原本的權限
INSERT INTO github_installation_members (installation, account, github_login, repos, linked_at)
    SELECT id, owner, NULL, NULL, created_at FROM github_installations;
