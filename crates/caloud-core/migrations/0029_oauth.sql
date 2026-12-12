-- M7-58 MCP OAuth 2.1 授權伺服器（FR-MCP-14，ADR 0046）

-- 用戶端：以 Client ID Metadata Document 識別（client_id 是文件網址），不開放動態註冊。
-- 這裡只是抓取結果的快取（24 小時）。
CREATE TABLE oauth_clients (
    client_id     TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    redirect_uris TEXT NOT NULL,                    -- JSON 陣列
    fetched_at    INTEGER NOT NULL,
    last_used_at  INTEGER
);

-- 使用者 × 用戶端的授權；30 天未使用即失效
CREATE TABLE oauth_grants (
    id             TEXT PRIMARY KEY,
    account        TEXT NOT NULL REFERENCES users(account) ON DELETE CASCADE,
    client_id      TEXT NOT NULL,
    client_name    TEXT NOT NULL,
    scopes         TEXT NOT NULL,                   -- 以空白分隔
    created_at     INTEGER NOT NULL,
    last_used_at   INTEGER NOT NULL,
    revoked_at     INTEGER,
    revoked_reason TEXT                             -- user｜client｜replay｜replaced｜idle
);
CREATE INDEX oauth_grants_account ON oauth_grants(account, client_id);

-- 授權碼：只存雜湊，10 分鐘、只能用一次。csrf_hash 讓同一份授權表單只能送出一次。
CREATE TABLE oauth_codes (
    code_hash      TEXT PRIMARY KEY,
    client_id      TEXT NOT NULL,
    account        TEXT NOT NULL REFERENCES users(account) ON DELETE CASCADE,
    redirect_uri   TEXT NOT NULL,
    code_challenge TEXT NOT NULL,
    scopes         TEXT NOT NULL,
    resource       TEXT NOT NULL,
    csrf_hash      TEXT NOT NULL UNIQUE,
    expires_at     INTEGER NOT NULL,
    used_at        INTEGER,
    grant_id       TEXT                             -- 換發 token 後填入；授權碼重放時據此撤銷
);

-- access token（1 小時）與 refresh token（每次使用輪替）；只存雜湊
CREATE TABLE oauth_tokens (
    token_hash TEXT PRIMARY KEY,
    grant_id   TEXT NOT NULL REFERENCES oauth_grants(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL CHECK (kind IN ('access', 'refresh')),
    expires_at INTEGER NOT NULL,
    revoked_at INTEGER
);
CREATE INDEX oauth_tokens_grant ON oauth_tokens(grant_id);
