-- Info: (20270101 - Luphia) FR-ENV-06 不可在入列後更換或移除活躍鏈計畫，重驗繼承原件。
ALTER TABLE backup_jobs ADD COLUMN checkpoint_pin TEXT CHECK(checkpoint_pin IS NULL OR
  (measurement=0 AND length(checkpoint_pin)=64 AND checkpoint_pin NOT GLOB '*[^0-9a-f]*'));
ALTER TABLE backup_jobs ADD COLUMN claimed_checkpoint INTEGER NOT NULL DEFAULT 0;
CREATE TRIGGER bind_recheck_plan BEFORE INSERT ON backup_jobs
WHEN NEW.origin IS NOT NULL AND NOT EXISTS(
  SELECT 1 FROM backup_jobs WHERE id=NEW.origin AND checkpoint_pin IS NEW.checkpoint_pin)
BEGIN
  SELECT RAISE(ABORT,'BACKUP_SCOPE');
END;
CREATE TRIGGER pin_checkpoint BEFORE UPDATE ON backup_jobs
WHEN OLD.checkpoint_pin IS NOT NEW.checkpoint_pin
 OR (OLD.checkpoint_pin IS NOT NULL AND OLD.phase='queued' AND NEW.phase IN ('capturing','reading') AND NEW.claimed_checkpoint<>1)
BEGIN
  SELECT RAISE(ABORT,'BACKUP_SCOPE');
END;
DROP VIEW backup_activity;
CREATE VIEW backup_activity AS
  SELECT r.*,j.measurement,j.stream_upper,j.stable,j.access_pin,j.target_pin,j.checkpoint_pin
  FROM backup_reports r JOIN backup_jobs j ON j.id=r.id;
