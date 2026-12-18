-- 系統服務的 volume 交給專案（FR-OPS-30，ADR 0054）：一筆搬遷的對應、進度與結果
CREATE TABLE app_handovers (
    id          TEXT PRIMARY KEY,
    app         TEXT NOT NULL,                 -- 系統服務（紀錄保留，不設外鍵：系統服務之後可能刪除）
    project     TEXT NOT NULL,
    env         TEXT NOT NULL,                 -- 專案的 production 環境（子網域）
    node        TEXT NOT NULL,                 -- 接收資料的節點
    volumes     TEXT NOT NULL,                 -- JSON：[{from, to, bytes, files}]
    phase       TEXT NOT NULL DEFAULT 'prepare',
    status      TEXT NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'done', 'failed', 'canceled')),
    bytes_total INTEGER NOT NULL DEFAULT 0,
    bytes_done  INTEGER NOT NULL DEFAULT 0,
    written     TEXT NOT NULL DEFAULT '[]',    -- JSON：這次寫入過、失敗後尚未清空的目標 volume
    error       TEXT,
    created_by  TEXT,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE INDEX app_handovers_app ON app_handovers(app, started_at);
