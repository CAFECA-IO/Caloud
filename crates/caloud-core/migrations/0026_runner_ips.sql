-- Runner 直連的專屬 IP（FR-OPS-19，ADR 0042）
-- 節點的網段群組：同一群組的節點在同一個 L2 網段
ALTER TABLE nodes ADD COLUMN segment TEXT;
-- 直連 IP 是否也作為環境的出站 IP
ALTER TABLE ip_assignments ADD COLUMN egress INTEGER NOT NULL DEFAULT 0;
-- 直連 IP 由節點回報的錯誤
ALTER TABLE ip_addresses ADD COLUMN error TEXT;

-- 轉發表加上協定（udp 只限直連 IP）；主鍵改為 (address, protocol, port)
CREATE TABLE ip_forwards_new (
    address        TEXT NOT NULL REFERENCES ip_addresses(address) ON DELETE CASCADE,
    protocol       TEXT NOT NULL DEFAULT 'tcp' CHECK (protocol IN ('tcp', 'udp')),
    port           INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
    service        TEXT NOT NULL,
    target_port    INTEGER NOT NULL CHECK (target_port BETWEEN 1 AND 65535),
    proxy_protocol INTEGER NOT NULL DEFAULT 0,
    created_by     TEXT NOT NULL,
    created_at     INTEGER NOT NULL,
    PRIMARY KEY (address, protocol, port)
);
INSERT INTO ip_forwards_new (address, protocol, port, service, target_port, proxy_protocol, created_by, created_at)
    SELECT address, 'tcp', port, service, target_port, proxy_protocol, created_by, created_at FROM ip_forwards;
DROP TABLE ip_forwards;
ALTER TABLE ip_forwards_new RENAME TO ip_forwards;
