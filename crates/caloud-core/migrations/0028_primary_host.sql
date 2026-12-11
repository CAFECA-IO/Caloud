-- M7-55 自訂網域成為主要網址（FR-DOM-18，ADR 0045）

-- 用戶指定的主要主機名稱；NULL＝自動（最早指向的可用主機名稱）
ALTER TABLE environments ADD COLUMN primary_host TEXT;
-- 上次改寫用戶變數時所用的主要主機名稱；NULL＝平臺子網域
ALTER TABLE environments ADD COLUMN origin_host TEXT;
-- 主機名稱指到目前環境的時間（決定「最早指向」）
ALTER TABLE domains ADD COLUMN bound_at INTEGER;
UPDATE domains SET bound_at = created_at WHERE env_subdomain IS NOT NULL;
