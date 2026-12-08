-- M7-46 Runner 離線自動搬移（FR-OPS-20、FR-OPS-21、FR-ENV-18，ADR 0039）

CREATE TABLE failover_settings (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    enabled        INTEGER NOT NULL DEFAULT 1,
    threshold_secs INTEGER NOT NULL DEFAULT 300,
    -- 離線節點超過半數時暫停自動搬移的原因；恢復後為 NULL
    paused_reason  TEXT
);
INSERT INTO failover_settings (id) VALUES (1);

-- 個別節點的開關（預定維護時關閉）
ALTER TABLE nodes ADD COLUMN failover INTEGER NOT NULL DEFAULT 1;

-- 專案的搬移方式；NULL＝沒有 volume 為 auto、有 volume 為 restore
ALTER TABLE projects ADD COLUMN failover TEXT CHECK (failover IN ('auto', 'restore', 'manual'));

-- 最近一次自動搬移（或決定不搬移）的時間、原節點名稱與說明
ALTER TABLE environments ADD COLUMN failover_at INTEGER;
ALTER TABLE environments ADD COLUMN failover_from TEXT;
ALTER TABLE environments ADD COLUMN failover_note TEXT;
-- 搬移中：Edge 回 503「服務搬移中」；部署結束時清除
ALTER TABLE environments ADD COLUMN moving INTEGER NOT NULL DEFAULT 0;

-- FR-OPS-21：節點重新連線時被停下的殘留環境（volume 保留 7 天）
CREATE TABLE node_orphans (
    node       TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    env        TEXT NOT NULL,
    stopped_at INTEGER NOT NULL,
    PRIMARY KEY (node, env)
);
