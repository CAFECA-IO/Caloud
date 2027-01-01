-- Info: (20270101 - Luphia) FR-ENV-26 舊設定與入口隔離隨環境存續，不保存任何解析後的機密。
ALTER TABLE environments ADD COLUMN writer_previous TEXT;
ALTER TABLE environments ADD COLUMN writer_hold TEXT;


-- Info: (20270101 - Luphia) FR-ENV-26 取得排他權後，即使階段逾時也禁止另一工作接手寫入。
CREATE TRIGGER forbid_moving_writer BEFORE INSERT ON env_migrations
WHEN EXISTS(SELECT 1 FROM environments WHERE subdomain=NEW.env AND (writer_previous IS NOT NULL OR writer_hold IS NOT NULL))
BEGIN
    SELECT RAISE(ABORT,'WRITER_BUSY');
END;
CREATE TRIGGER forbid_copying_writer BEFORE INSERT ON backup_jobs
WHEN EXISTS(SELECT 1 FROM environments WHERE subdomain=NEW.env AND (writer_previous IS NOT NULL OR writer_hold IS NOT NULL))
BEGIN
    SELECT RAISE(ABORT,'BACKUP_BUSY');
END;
