-- FR-OPS-28、FR-OPS-29（ADR 0051）：從管理介面更新 Runner
CREATE TABLE node_upgrades (
    id TEXT PRIMARY KEY,
    node TEXT NOT NULL,
    from_commit TEXT,
    to_commit TEXT NOT NULL,
    -- queued（批次中排隊）／waiting（等待節點上的工作完成）／running／done／failed／rolled_back／canceled
    status TEXT NOT NULL,
    -- manual／batch／auto
    trigger TEXT NOT NULL,
    -- 同一批次的更新依 seq 一次一台
    batch TEXT,
    seq INTEGER NOT NULL DEFAULT 0,
    -- 等待中的原因（節點上進行中的工作）
    waiting_reason TEXT,
    error TEXT,
    created_by TEXT,
    created_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER
);
CREATE INDEX node_upgrades_node ON node_upgrades(node, created_at);
CREATE INDEX node_upgrades_status ON node_upgrades(status);

-- 自動更新（第二階段）：每天在指定時間（以 utc_offset_minutes 的當地時間）把版本不同的節點依序更新
CREATE TABLE upgrade_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    auto_enabled INTEGER NOT NULL DEFAULT 1,
    auto_time TEXT NOT NULL DEFAULT '03:00',
    utc_offset_minutes INTEGER NOT NULL DEFAULT 480,
    -- 最近一次自動更新的當地日期（YYYY-MM-DD）
    last_auto_date TEXT
);
INSERT INTO upgrade_settings (id) VALUES (1);
