-- M7-43 固定 IP 池與分配（FR-OPS-16、FR-OPS-17，ADR 0037、ADR 0040）

CREATE TABLE ip_addresses (
    address      TEXT PRIMARY KEY,               -- 對外位址（IPv4 或 IPv6，正規化後的文字）
    location     TEXT NOT NULL DEFAULT 'edge',   -- edge，或 Runner 的網段群組（M7-45）
    bind_address TEXT,                           -- 一對一 NAT 時主機上實際綁定的位址；直接持有公網 IP 時為 NULL
    usage        TEXT NOT NULL CHECK (usage IN ('shared', 'dedicated')),
    status       TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'ready', 'unreachable')),
    note         TEXT NOT NULL DEFAULT '',
    checked_at   INTEGER,
    created_by   TEXT NOT NULL,
    created_at   INTEGER NOT NULL
);

-- 一個 IP 同時只屬於一個對象；一個對象可以有多個 IP
CREATE TABLE ip_assignments (
    address     TEXT PRIMARY KEY REFERENCES ip_addresses(address) ON DELETE CASCADE,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('app', 'environment', 'domain')),
    target      TEXT NOT NULL,                   -- App ID、環境子網域 ID 或主機名稱
    assigned_by TEXT NOT NULL,
    assigned_at INTEGER NOT NULL
);
CREATE INDEX ip_assignments_target ON ip_assignments(target_kind, target);
