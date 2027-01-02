-- Info: (20270102 - Luphia) FR-ENV-06 Measurements use only the small sandbox. Existing jobs retain their original budget.
ALTER TABLE backup_jobs ADD COLUMN capacity_gib INTEGER NOT NULL DEFAULT 2
    CHECK(capacity_gib IN (2,6,8) AND (capacity_gib=2 OR checkpoint_pin IS NOT NULL OR measurement=1));
ALTER TABLE backup_jobs ADD COLUMN reserved_bytes INTEGER GENERATED ALWAYS AS (
    CASE WHEN measurement=1 OR capacity_gib=2 THEN 2684354560 ELSE (capacity_gib*1024+768)*1048576 END
) VIRTUAL;
ALTER TABLE backup_jobs ADD COLUMN claimed_capacity INTEGER NOT NULL DEFAULT 0;

CREATE TRIGGER bind_backup_capacity BEFORE INSERT ON backup_jobs
WHEN NEW.origin IS NOT NULL AND NOT EXISTS(
    SELECT 1 FROM backup_jobs WHERE id=NEW.origin AND capacity_gib=NEW.capacity_gib)
BEGIN
    SELECT RAISE(ABORT,'BACKUP_SCOPE');
END;
CREATE TRIGGER pin_backup_capacity BEFORE UPDATE ON backup_jobs
WHEN OLD.capacity_gib<>NEW.capacity_gib OR OLD.measurement<>NEW.measurement OR OLD.node<>NEW.node
  OR (OLD.capacity_gib>2 AND OLD.phase='queued' AND NEW.phase IN ('capturing','reading') AND NEW.claimed_capacity<>1)
BEGIN
    SELECT RAISE(ABORT,'BACKUP_SCOPE');
END;

DROP VIEW backup_activity;
CREATE VIEW backup_activity AS
  SELECT r.*,j.measurement,j.stream_upper,j.stable,j.access_pin,j.target_pin,j.checkpoint_pin,j.capacity_gib
  FROM backup_reports r JOIN backup_jobs j ON j.id=r.id;

-- Info: (20270102 - Luphia) FR-ENV-06 Keep deferred slot cleanup and TPM headroom in the same placement view.
DROP VIEW live_capacity;
CREATE VIEW live_capacity AS
WITH demand AS (
    SELECT node, max(pinned_tpm) AS pinned, sum(charge_cpu) AS cpu, sum(charge_mem) AS mem,
        max(CASE WHEN pinned_tpm=1 AND kind='production' THEN peak_cpu ELSE 0 END) AS peak_cpu,
        max(CASE WHEN pinned_tpm=1 AND kind='production' THEN peak_mem ELSE 0 END) AS peak_mem,
        sum(CASE WHEN pinned_tpm=1 AND kind='verify' THEN cpu_millis ELSE 0 END) AS testing_cpu,
        sum(CASE WHEN pinned_tpm=1 AND kind='verify' THEN memory_bytes ELSE 0 END) AS testing_mem,
        sum(CASE WHEN pinned_tpm=1 AND kind='verify' THEN 1 ELSE 0 END) AS testing
    FROM slot_demand GROUP BY node
), workers AS (
    SELECT node,count(*) AS jobs, sum(reserved_bytes) AS bytes FROM backup_jobs WHERE finished_at IS NULL GROUP BY node
)
SELECT d.node, d.pinned, d.testing, max(d.peak_cpu-d.testing_cpu,0) AS extra_cpu,
       max(d.peak_mem-d.testing_mem,0) AS extra_mem,
       d.cpu+coalesce(w.jobs,0)*1000 AS assigned_cpu,
       d.mem+coalesce(w.bytes,0) AS assigned_mem
FROM demand d LEFT JOIN workers w ON w.node=d.node;

-- Info: (20270102 - Luphia) FR-ENV-06 Account for live slots even before cached assignment counters refresh.
CREATE VIEW backup_capacity AS
SELECT p.node,
       min(p.free_cpu,n.alloc_cpu-coalesce(c.assigned_cpu,0)-p.reserve_cpu) AS free_cpu,
       min(p.free_mem,n.alloc_mem-coalesce(c.assigned_mem,0)-p.reserve_mem) AS free_mem
FROM placement_capacity p JOIN nodes n ON n.id=p.node LEFT JOIN live_capacity c ON c.node=p.node;

DROP TRIGGER reserve_backup_resources;
CREATE TRIGGER reserve_backup_resources AFTER INSERT ON backup_jobs
WHEN NEW.finished_at IS NULL
BEGIN
    UPDATE nodes SET assigned_cpu=assigned_cpu+1000,assigned_mem=assigned_mem+NEW.reserved_bytes
        WHERE id=NEW.node AND status='active' AND alloc_cpu-assigned_cpu>=1000 AND alloc_mem-assigned_mem>=NEW.reserved_bytes;
    SELECT CASE WHEN changes()!=1 THEN RAISE(ABORT,'BACKUP_RESOURCE') END;
    -- Info: (20270102 - Luphia) Check the final balance atomically, after busy/cleanup and uniqueness checks.
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM backup_capacity WHERE node=NEW.node AND free_cpu>=0 AND free_mem>=0
    ) THEN RAISE(ABORT,'BACKUP_RESOURCE') END;
    UPDATE backup_schedules SET first_due=COALESCE(first_due,next_at),next_at=NEW.created_at+interval_hours*3600
        WHERE NEW.actor='scheduler' AND project=NEW.project AND owner=NEW.owner AND env=NEW.env;
END;
DROP TRIGGER audit_backup_finish;
CREATE TRIGGER audit_backup_finish AFTER UPDATE OF finished_at ON backup_jobs
WHEN OLD.finished_at IS NULL AND NEW.finished_at IS NOT NULL
BEGIN
    UPDATE nodes SET assigned_cpu=max(assigned_cpu-1000,0),assigned_mem=max(assigned_mem-OLD.reserved_bytes,0) WHERE id=NEW.node;
    INSERT INTO audit_log(account,action,target,detail,at)
    VALUES(NEW.actor,CASE WHEN NEW.measurement THEN 'backup_preflight_finish' ELSE 'backup_finish' END,NEW.project,
        json_object('job',NEW.id,'phase',CASE WHEN NEW.measurement AND NEW.phase='verified' THEN 'measured' ELSE NEW.phase END,
        'issue',NEW.issue,'env',NEW.env),NEW.finished_at);
END;
