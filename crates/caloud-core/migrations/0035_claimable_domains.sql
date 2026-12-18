-- ADR 0043 補充（FR-DOM-16）：Admin 的系統服務網域也可開放用戶申請一層子網域
ALTER TABLE domains ADD COLUMN claimable INTEGER NOT NULL DEFAULT 0;
