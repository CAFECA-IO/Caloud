-- ADR 0030：跨裝置 QR 登入
CREATE TABLE login_relays (
    id           TEXT PRIMARY KEY,
    nonce        TEXT NOT NULL,
    secret_hash  TEXT NOT NULL,
    link         TEXT,
    response     TEXT,
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL
);
