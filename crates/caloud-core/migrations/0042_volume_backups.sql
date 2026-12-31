-- Info: (20261231 - Luphia) FR-ENV-06 儲存設定一次一處，輪替憑證不改既存復原點的來源。
CREATE TABLE backup_destination (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    storage TEXT NOT NULL,
    sealed TEXT NOT NULL,
    recovery_check TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE backup_schedules (
    project TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    owner TEXT NOT NULL,
    env TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
    interval_hours INTEGER NOT NULL DEFAULT 24 CHECK(interval_hours BETWEEN 1 AND 24),
    next_at INTEGER NOT NULL,
    first_due INTEGER
);
CREATE INDEX backup_due ON backup_schedules(enabled,next_at);

-- Info: (20261231 - Luphia) FR-ENV-06 重驗引用原作業，不覆寫原擷取時間或成功狀態。專案消失不丟失既有物件的版本索引。
CREATE TABLE backup_jobs (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL, owner TEXT NOT NULL, env TEXT NOT NULL, node TEXT NOT NULL,
    revision TEXT NOT NULL, request_id TEXT NOT NULL,
    actor TEXT NOT NULL, created_at INTEGER NOT NULL,
    origin TEXT REFERENCES backup_jobs(id),
    phase TEXT NOT NULL CHECK(phase IN ('queued','capturing','uploading','reading','restoring','verified','failed')),
    lease_until INTEGER NOT NULL,
    captured_at INTEGER, finished_at INTEGER,
    bytes_done INTEGER NOT NULL DEFAULT 0, volumes INTEGER, entries INTEGER, logical_bytes INTEGER,
    issue TEXT, fingerprint TEXT, sealed_index TEXT, receipt TEXT,
    disposal TEXT NOT NULL DEFAULT 'keep' CHECK(disposal IN ('keep','due','removed')),
    cleanup_after INTEGER NOT NULL DEFAULT 0,
    UNIQUE(project,owner,request_id)
);
CREATE UNIQUE INDEX backup_project_active ON backup_jobs(project) WHERE finished_at IS NULL;
CREATE UNIQUE INDEX backup_node_active ON backup_jobs(node) WHERE finished_at IS NULL;
CREATE INDEX backup_history ON backup_jobs(project,env,created_at);
CREATE INDEX backup_pending ON backup_jobs(phase,lease_until);
CREATE INDEX backup_disposal ON backup_jobs(disposal,cleanup_after);
CREATE INDEX backup_rechecks ON backup_jobs(origin,finished_at);
-- Info: (20261231 - Luphia) FR-ENV-06 重驗失敗立即撤下可還原標示。保留原擷取與驗證的兩個時間。
CREATE VIEW backup_points AS
 SELECT j.rowid AS sequence,j.id,j.project,j.owner,j.env,j.revision,j.captured_at,j.volumes,j.entries,j.logical_bytes,j.disposal,
        c.id AS verification,c.phase,c.issue,c.created_at,c.finished_at,c.receipt,c.bytes_done
 FROM backup_jobs j JOIN backup_jobs c ON c.id=COALESCE(
   (SELECT v.id FROM backup_jobs v WHERE v.origin=j.id AND v.finished_at IS NOT NULL ORDER BY v.finished_at DESC,v.rowid DESC LIMIT 1),j.id)
 WHERE j.origin IS NULL AND j.sealed_index IS NOT NULL AND j.finished_at IS NOT NULL;
-- Info: (20261231 - Luphia) FR-ENV-06 報告綁定原封存，查詢時同時檢查核對回執與精確的索引。
CREATE VIEW backup_reports AS
 SELECT c.rowid AS sequence,c.id,c.origin,c.revision,c.project,c.owner,c.node,c.env,c.phase,c.issue,c.created_at,c.captured_at,c.finished_at,
        c.volumes,c.entries,c.logical_bytes,c.bytes_done,c.receipt,j.fingerprint,j.sealed_index,
        (j.disposal='keep' AND j.sealed_index IS NOT NULL AND j.finished_at IS NOT NULL) AS available
 FROM backup_jobs c JOIN backup_jobs j ON j.id=COALESCE(c.origin,c.id)
   AND j.project=c.project AND j.owner=c.owner AND j.env=c.env AND j.revision=c.revision;
CREATE TABLE backup_objects (
    job TEXT NOT NULL REFERENCES backup_jobs(id),
    part INTEGER NOT NULL,
    sealed_version TEXT NOT NULL,
    PRIMARY KEY(job,part)
);

-- Info: (20261231 - Luphia) FR-ENV-06 與發布及搬移的排他條件在同一 SQLite 寫入內判斷，讀回在隔離空間進行。
CREATE TRIGGER prevent_backup_overlap BEFORE INSERT ON backup_jobs
WHEN NOT EXISTS (
 SELECT 1 FROM environments e JOIN projects p ON p.id=e.project
 WHERE p.id=NEW.project AND p.owner=NEW.owner AND e.subdomain=NEW.env AND e.kind='production'
   AND e.node=NEW.node AND e.status='running' AND e.switch_id IS NULL AND e.running_commit=e.commit_sha
   AND (NEW.origin IS NOT NULL OR e.running_commit=NEW.revision)
   AND COALESCE(e.stage,'') NOT IN ('fetch','build','release','start','health')
) OR EXISTS (SELECT 1 FROM env_migrations WHERE env=NEW.env AND status='running')
  OR EXISTS (SELECT 1 FROM deployments WHERE env=NEW.env AND status='in_progress')
  OR EXISTS (SELECT 1 FROM node_upgrades WHERE node=NEW.node AND status='running')
  OR (NEW.actor='scheduler' AND NOT EXISTS (
      SELECT 1 FROM backup_schedules b WHERE b.enabled=1 AND b.project=NEW.project AND b.owner=NEW.owner AND b.env=NEW.env
        AND b.next_at<=NEW.created_at AND NEW.request_id='scheduled-'||NEW.env||'-'||b.next_at))
  OR (NEW.origin IS NOT NULL AND NOT EXISTS (
      SELECT 1 FROM backup_jobs j WHERE j.id=NEW.origin AND j.project=NEW.project AND j.owner=NEW.owner AND j.env=NEW.env
        AND j.node=NEW.node AND j.revision=NEW.revision AND j.origin IS NULL AND j.finished_at IS NOT NULL
        AND j.sealed_index IS NOT NULL AND j.disposal='keep'))
BEGIN
    SELECT RAISE(ABORT,'BACKUP_BUSY');
END;
CREATE TRIGGER prevent_moving_snapshot BEFORE INSERT ON env_migrations
WHEN EXISTS(SELECT 1 FROM backup_jobs WHERE env=NEW.env AND finished_at IS NULL)
BEGIN
    SELECT RAISE(ABORT,'BACKUP_BUSY');
END;

-- Info: (20261231 - Luphia) FR-ENV-06 與調度共用可配置量，資源不足時不入列。
CREATE TRIGGER reserve_backup_resources AFTER INSERT ON backup_jobs
WHEN NEW.finished_at IS NULL
BEGIN
    UPDATE nodes SET assigned_cpu=assigned_cpu+1000,assigned_mem=assigned_mem+2684354560
        WHERE id=NEW.node AND status='active' AND alloc_cpu-assigned_cpu>=1000 AND alloc_mem-assigned_mem>=2684354560;
    SELECT CASE WHEN changes()!=1 THEN RAISE(ABORT,'BACKUP_RESOURCE') END;
    UPDATE backup_schedules SET first_due=COALESCE(first_due,next_at),next_at=NEW.created_at+interval_hours*3600
        WHERE NEW.actor='scheduler' AND project=NEW.project AND owner=NEW.owner AND env=NEW.env;
END;

-- Info: (20261231 - Luphia) FR-ENV-06 作業異常中止也會留下最後階段與錯誤分類，永不寫入物件位置與憑證。
CREATE TRIGGER audit_backup_finish AFTER UPDATE OF finished_at ON backup_jobs
WHEN OLD.finished_at IS NULL AND NEW.finished_at IS NOT NULL
BEGIN
    UPDATE nodes SET assigned_cpu=max(assigned_cpu-1000,0),assigned_mem=max(assigned_mem-2684354560,0) WHERE id=NEW.node;
    INSERT INTO audit_log(account,action,target,detail,at)
    VALUES(NEW.actor,'backup_finish',NEW.project,json_object('job',NEW.id,'phase',NEW.phase,'issue',NEW.issue,'env',NEW.env),NEW.finished_at);
END;
