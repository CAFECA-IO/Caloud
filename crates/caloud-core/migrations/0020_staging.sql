-- ADR 0032：staging 休眠（最近一次請求的時間）
ALTER TABLE environments ADD COLUMN last_request_at INTEGER;
