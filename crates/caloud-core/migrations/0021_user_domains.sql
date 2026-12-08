-- M7-04 用戶托管網域（FR-DOM-11～15，ADR 0038）
-- domains 是全站唯一的主機名稱登記處：scope = system（Admin 的系統服務網域，綁 App）或 user（用戶托管網域，綁專案環境）

ALTER TABLE domains ADD COLUMN scope TEXT NOT NULL DEFAULT 'system' CHECK (scope IN ('system', 'user'));
-- 所屬托管網域；托管網域本身為 NULL
ALTER TABLE domains ADD COLUMN parent TEXT REFERENCES domains(hostname) ON DELETE CASCADE;
-- 指向的專案與環境；刪除時改為未指向
ALTER TABLE domains ADD COLUMN project TEXT REFERENCES projects(id) ON DELETE SET NULL;
ALTER TABLE domains ADD COLUMN env_subdomain TEXT REFERENCES environments(subdomain) ON DELETE SET NULL;
-- FR-DOM-13：TXT 失效的起始時間與上次檢查時間
ALTER TABLE domains ADD COLUMN verify_failed_since INTEGER;
ALTER TABLE domains ADD COLUMN verify_checked_at INTEGER;
-- FR-DOM-12：DNS 是否已指到 Edge
ALTER TABLE domains ADD COLUMN dns_ok INTEGER NOT NULL DEFAULT 0;
ALTER TABLE domains ADD COLUMN dns_checked_at INTEGER;

CREATE INDEX domains_parent ON domains(parent);
CREATE INDEX domains_env ON domains(env_subdomain);

-- FR-DOM-13：全站上限
CREATE TABLE domain_settings (
    id          INTEGER PRIMARY KEY CHECK (id = 1),
    max_domains INTEGER NOT NULL DEFAULT 5,
    max_hosts   INTEGER NOT NULL DEFAULT 20
);
INSERT INTO domain_settings (id) VALUES (1);

-- FR-DOM-13：個別用戶的托管網域數上限
CREATE TABLE domain_limits (
    account     TEXT PRIMARY KEY REFERENCES users(account) ON DELETE CASCADE,
    max_domains INTEGER NOT NULL
);
