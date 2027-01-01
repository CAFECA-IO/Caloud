-- Info: (20270102 - Luphia) FR-OPS-51 路由已切換時，原槽仍可能在寬限或等待人工核對。
ALTER TABLE environments ADD COLUMN slot_cleanup TEXT;
ALTER TABLE environments ADD COLUMN slot_published INTEGER CHECK(slot_published IN (0,1));
ALTER TABLE environments ADD COLUMN slot_legacy INTEGER NOT NULL DEFAULT 0 CHECK(slot_legacy IN (0,1));
ALTER TABLE environments ADD COLUMN slot_published_at INTEGER;
CREATE INDEX pending_slot_cleanup ON environments(node) WHERE slot_cleanup IS NOT NULL;

-- Info: (20270102 - Luphia) FR-OPS-51 保留更新時尚未交接的平行部署。未知結果不得由時間推定。
UPDATE environments SET slot_cleanup=switch_id, slot_legacy=1
WHERE switch_id IS NOT NULL AND switch_id<>''
  AND (error IS NULL OR coalesce(stage,'') NOT IN ('fetch','build','release'))
  AND (json_extract(slot_budget,'$.parallelCpu')>0 OR json_extract(slot_budget,'$.parallelMem')>0);

-- Info: (20270102 - Luphia) FR-OPS-51 只有原節點完成這次回收，才可把錯誤視為已無候選槽。
CREATE VIEW slot_demand AS
WITH slots AS (
    SELECT subdomain,node,kind,cpu_millis,memory_bytes,pinned_tpm,
        coalesce(json_extract(slot_budget,'$.cpu'),0) AS prior_cpu,
        coalesce(json_extract(slot_budget,'$.mem'),0) AS prior_mem,
        CASE WHEN error IS NULL OR slot_cleanup IS NOT NULL THEN coalesce(json_extract(slot_budget,'$.parallelCpu'),0) ELSE 0 END AS overlap_cpu,
        CASE WHEN error IS NULL OR slot_cleanup IS NOT NULL THEN coalesce(json_extract(slot_budget,'$.parallelMem'),0) ELSE 0 END AS overlap_mem
    FROM environments
)
SELECT subdomain,node,kind,pinned_tpm,
    max(cpu_millis,prior_cpu+overlap_cpu) AS charge_cpu,
    max(memory_bytes,prior_mem+overlap_mem) AS charge_mem,
    max(cpu_millis,prior_cpu) AS peak_cpu,
    max(memory_bytes,prior_mem) AS peak_mem,
    cpu_millis,memory_bytes
FROM slots;

DROP VIEW pinned_capacity;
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
    SELECT node,count(*) AS jobs FROM backup_jobs WHERE finished_at IS NULL GROUP BY node
)
SELECT d.node, d.pinned, d.testing, max(d.peak_cpu-d.testing_cpu,0) AS extra_cpu,
       max(d.peak_mem-d.testing_mem,0) AS extra_mem,
       d.cpu+coalesce(w.jobs,0)*1000 AS assigned_cpu,
       d.mem+coalesce(w.jobs,0)*2684354560 AS assigned_mem
FROM demand d LEFT JOIN workers w ON w.node=d.node;

CREATE VIEW pinned_capacity AS
SELECT node,testing,extra_cpu,extra_mem,assigned_cpu,assigned_mem FROM live_capacity WHERE pinned=1;

-- Info: (20270102 - Luphia) FR-ENV-24 同機擴容和選點皆須先扣除換版與待驗證的最大配置。
DROP VIEW placement_capacity;
CREATE VIEW placement_capacity AS
WITH usage AS (
    SELECT n.id AS node, n.alloc_cpu, n.alloc_mem, coalesce(c.pinned,0) AS pinned,
        max(n.assigned_cpu,coalesce(c.assigned_cpu,0)) AS used_cpu,
        max(n.assigned_mem,coalesce(c.assigned_mem,0)) AS used_mem,
        coalesce(c.extra_cpu,0) AS reserve_cpu, coalesce(c.extra_mem,0) AS reserve_mem
    FROM nodes n LEFT JOIN live_capacity c ON c.node=n.id
)
SELECT node, used_cpu, used_mem, reserve_cpu, reserve_mem, pinned,
       alloc_cpu-used_cpu-reserve_cpu AS free_cpu, alloc_mem-used_mem-reserve_mem AS free_mem
FROM usage;

-- Info: (20270102 - Luphia) FR-OPS-51 防止搬移、備份或下一次派工作廢仍未回收的配置。
CREATE TRIGGER keep_slot_owner BEFORE UPDATE OF node,slot_cleanup ON environments
WHEN OLD.slot_cleanup IS NOT NULL AND (NEW.node<>OLD.node OR
     (NEW.slot_cleanup IS NOT NULL AND NEW.slot_cleanup<>OLD.slot_cleanup))
BEGIN
    SELECT RAISE(ABORT,'SLOT_CLEANUP');
END;
CREATE TRIGGER forbid_moving_slot BEFORE INSERT ON env_migrations
WHEN EXISTS(SELECT 1 FROM environments WHERE subdomain=NEW.env AND slot_cleanup IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT,'SLOT_CLEANUP');
END;
CREATE TRIGGER forbid_copying_slot BEFORE INSERT ON backup_jobs
WHEN EXISTS(SELECT 1 FROM environments WHERE subdomain=NEW.env AND slot_cleanup IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT,'BACKUP_BUSY');
END;

-- Info: (20270102 - Luphia) FR-OPS-51 舊程式不會送清理回執，已切換的舊工作允許升級後盤點。升級本身不釋放容量。
CREATE VIEW slot_upgrade_blockers AS
SELECT node,subdomain FROM environments WHERE slot_cleanup IS NOT NULL
AND (slot_legacy=0 OR slot_published IS NOT 1 OR slot_published_at IS NULL OR slot_published_at>unixepoch()-60);
