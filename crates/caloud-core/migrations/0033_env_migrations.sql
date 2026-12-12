-- FR-OPS-23（ADR 0049）：帶資料遷移
CREATE TABLE env_migrations (
    id TEXT PRIMARY KEY,
    env TEXT NOT NULL,
    project TEXT,
    from_node TEXT NOT NULL,
    to_node TEXT NOT NULL,
    -- preflight／prepare／presync／freeze／sync／verify／start／done
    phase TEXT NOT NULL,
    -- running／done／failed／canceled
    status TEXT NOT NULL,
    direct INTEGER NOT NULL DEFAULT 0,
    presync INTEGER NOT NULL DEFAULT 1,
    -- JSON：[{name, bytes}]
    volumes TEXT NOT NULL DEFAULT '[]',
    images TEXT NOT NULL DEFAULT '[]',
    bytes_total INTEGER NOT NULL DEFAULT 0,
    bytes_done INTEGER NOT NULL DEFAULT 0,
    -- 凍結前的環境欄位，回退與控制面重啟時還原
    snapshot TEXT,
    note TEXT,
    error TEXT,
    created_by TEXT,
    started_at INTEGER NOT NULL,
    frozen_at INTEGER,
    finished_at INTEGER
);
CREATE INDEX env_migrations_env ON env_migrations(env, started_at);
