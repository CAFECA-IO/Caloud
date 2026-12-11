-- M7-51 申請平臺子網域（FR-DOM-16、FR-DOM-17，ADR 0043）

-- 申請的平臺子網域：來源網域池；自己的網域為 NULL
ALTER TABLE domains ADD COLUMN pool TEXT;

-- FR-DOM-17：依名稱字數的等級與預設配額
CREATE TABLE claim_tiers (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    name    TEXT NOT NULL,
    min_len INTEGER NOT NULL CHECK (min_len BETWEEN 1 AND 63),
    max_len INTEGER NOT NULL CHECK (max_len BETWEEN 1 AND 63),
    quota   INTEGER NOT NULL DEFAULT 0 CHECK (quota BETWEEN 0 AND 1000)
);
INSERT INTO claim_tiers (name, min_len, max_len, quota) VALUES
    ('頂級', 1, 2, 0),
    ('稀有', 3, 3, 0),
    ('進階', 4, 4, 0),
    ('一般', 5, 63, 1);

-- FR-DOM-17：個別用戶在某等級的配額
CREATE TABLE claim_limits (
    account TEXT NOT NULL REFERENCES users(account) ON DELETE CASCADE,
    tier    INTEGER NOT NULL REFERENCES claim_tiers(id) ON DELETE CASCADE,
    quota   INTEGER NOT NULL CHECK (quota BETWEEN 0 AND 1000),
    PRIMARY KEY (account, tier)
);
