-- Info: (20270101 - Luphia) FR-ENV-06 專案授權與純中繼資料作業，保留 0042 的排他與資源歸還規則。
ALTER TABLE backup_jobs ADD COLUMN measurement INTEGER NOT NULL DEFAULT 0 CHECK(measurement IN (0,1));
ALTER TABLE backup_jobs ADD COLUMN stream_upper INTEGER;
ALTER TABLE backup_jobs ADD COLUMN stable INTEGER CHECK(stable IN (0,1));
ALTER TABLE backup_jobs ADD COLUMN access_pin TEXT;
ALTER TABLE backup_jobs ADD COLUMN target_pin TEXT;
ALTER TABLE backup_jobs ADD COLUMN claimed_v2 INTEGER NOT NULL DEFAULT 0;

-- Info: (20270101 - Luphia) FR-ENV-06 先取得唯一名額，未知結果也保留名額。變更儲存桶不可重置同一來源的額度。
CREATE UNIQUE INDEX backup_first_use ON backup_jobs(access_pin,(origin IS NOT NULL))
    WHERE access_pin IS NOT NULL AND measurement=0;
CREATE TRIGGER require_backup_scope BEFORE INSERT ON backup_jobs
WHEN (NEW.measurement=1 AND (NEW.origin IS NOT NULL OR NEW.target_pin IS NOT NULL))
  OR (NEW.measurement=0 AND ((NEW.access_pin IS NULL)<>(NEW.target_pin IS NULL)))
  OR ((NEW.measurement=1 OR NEW.access_pin IS NOT NULL) AND NEW.actor='scheduler')
  OR (NEW.origin IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM backup_jobs j WHERE j.id=NEW.origin AND j.measurement=0
      AND j.access_pin IS NEW.access_pin AND j.target_pin IS NEW.target_pin))
BEGIN
    SELECT RAISE(ABORT,'BACKUP_SCOPE');
END;
-- Info: (20270101 - Luphia) FR-ENV-06 禁止舊工作者把純預檢解釋為原版的擷取工作。
CREATE TRIGGER require_backup_worker_v2 BEFORE UPDATE OF phase ON backup_jobs
WHEN OLD.phase='queued' AND NEW.phase IN ('capturing','reading')
  AND (OLD.measurement=1 OR OLD.access_pin IS NOT NULL) AND NEW.claimed_v2<>1
BEGIN
    SELECT RAISE(ABORT,'BACKUP_SCOPE');
END;
CREATE TRIGGER forbid_measure_archive BEFORE UPDATE ON backup_jobs
WHEN OLD.measurement=1 AND (NEW.measurement<>1 OR NEW.sealed_index IS NOT NULL OR NEW.captured_at IS NOT NULL
         OR NEW.receipt IS NOT NULL OR NEW.bytes_done<>0 OR NEW.origin IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT,'BACKUP_SCOPE');
END;
CREATE VIEW backup_activity AS
  SELECT r.*,j.measurement,j.stream_upper,j.stable,j.access_pin,j.target_pin
  FROM backup_reports r JOIN backup_jobs j ON j.id=r.id;

DROP TRIGGER audit_backup_finish;
CREATE TRIGGER audit_backup_finish AFTER UPDATE OF finished_at ON backup_jobs
WHEN OLD.finished_at IS NULL AND NEW.finished_at IS NOT NULL
BEGIN
    UPDATE nodes SET assigned_cpu=max(assigned_cpu-1000,0),assigned_mem=max(assigned_mem-2684354560,0) WHERE id=NEW.node;
    INSERT INTO audit_log(account,action,target,detail,at)
    VALUES(NEW.actor,CASE WHEN NEW.measurement THEN 'backup_preflight_finish' ELSE 'backup_finish' END,NEW.project,
        json_object('job',NEW.id,'phase',CASE WHEN NEW.measurement AND NEW.phase='verified' THEN 'measured' ELSE NEW.phase END,
        'issue',NEW.issue,'env',NEW.env),NEW.finished_at);
END;
