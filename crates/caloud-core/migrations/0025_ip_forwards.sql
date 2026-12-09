-- 專屬 IP 的 TCP port 轉發（FR-OPS-18，ADR 0041）
CREATE TABLE ip_forwards (
    address        TEXT NOT NULL REFERENCES ip_addresses(address) ON DELETE CASCADE,
    port           INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
    service        TEXT NOT NULL,               -- 分配對象的 service 名稱
    target_port    INTEGER NOT NULL CHECK (target_port BETWEEN 1 AND 65535),
    proxy_protocol INTEGER NOT NULL DEFAULT 0,  -- 1：先對服務送出 PROXY protocol v2 標頭
    created_by     TEXT NOT NULL,
    created_at     INTEGER NOT NULL,
    PRIMARY KEY (address, port)
);
