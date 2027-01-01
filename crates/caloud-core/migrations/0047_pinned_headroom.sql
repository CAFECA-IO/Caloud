-- Info: (20270101 - Luphia) FR-OPS-51 NULL is reserved for rows predating admission.
ALTER TABLE environments ADD COLUMN pinned_tpm INTEGER CHECK(pinned_tpm IN (0,1));

-- Info: (20270102 - Luphia) FR-OPS-51 Only numeric limits of the previous slot and overlapping builds.
ALTER TABLE environments ADD COLUMN slot_budget TEXT;

-- Info: (20270101 - Luphia) FR-OPS-51 A live verifier consumes its slot, not a second reserve.
CREATE VIEW pinned_capacity AS
WITH slots AS (
    SELECT node,kind,cpu_millis,memory_bytes,pinned_tpm,
        coalesce(json_extract(slot_budget,'$.cpu'),0) AS prior_cpu,
        coalesce(json_extract(slot_budget,'$.mem'),0) AS prior_mem,
        CASE WHEN error IS NULL THEN coalesce(json_extract(slot_budget,'$.parallelCpu'),0) ELSE 0 END AS parallel_cpu,
        CASE WHEN error IS NULL THEN coalesce(json_extract(slot_budget,'$.parallelMem'),0) ELSE 0 END AS parallel_mem
    FROM environments
), demand AS (
    SELECT node, sum(max(cpu_millis,prior_cpu+parallel_cpu)) AS cpu,
        sum(max(memory_bytes,prior_mem+parallel_mem)) AS mem,
        max(CASE WHEN pinned_tpm=1 AND kind='production' THEN max(cpu_millis,prior_cpu) ELSE 0 END) AS peak_cpu,
        max(CASE WHEN pinned_tpm=1 AND kind='production' THEN max(memory_bytes,prior_mem) ELSE 0 END) AS peak_mem,
        sum(CASE WHEN pinned_tpm=1 AND kind='verify' THEN cpu_millis ELSE 0 END) AS testing_cpu,
        sum(CASE WHEN pinned_tpm=1 AND kind='verify' THEN memory_bytes ELSE 0 END) AS testing_mem,
        sum(CASE WHEN pinned_tpm=1 AND kind='verify' THEN 1 ELSE 0 END) AS testing
    FROM slots GROUP BY node HAVING max(pinned_tpm)=1
), workers AS (
    SELECT node,count(*) AS jobs FROM backup_jobs WHERE finished_at IS NULL GROUP BY node
)
SELECT d.node, d.testing, max(d.peak_cpu-d.testing_cpu,0) AS extra_cpu,
       max(d.peak_mem-d.testing_mem,0) AS extra_mem,
       d.cpu+coalesce(w.jobs,0)*1000 AS assigned_cpu,
       d.mem+coalesce(w.jobs,0)*2684354560 AS assigned_mem
FROM demand d LEFT JOIN workers w ON w.node=d.node;

-- Info: (20270102 - Luphia) FR-OPS-51 Preflight uses the larger live or cached usage.
CREATE VIEW placement_capacity AS
WITH usage AS (
    SELECT n.id AS node, n.alloc_cpu, n.alloc_mem,
        max(n.assigned_cpu,coalesce(c.assigned_cpu,0)) AS used_cpu,
        max(n.assigned_mem,coalesce(c.assigned_mem,0)) AS used_mem,
        coalesce(c.extra_cpu,0) AS reserve_cpu, coalesce(c.extra_mem,0) AS reserve_mem
    FROM nodes n LEFT JOIN pinned_capacity c ON c.node=n.id
)
SELECT node, used_cpu, used_mem, reserve_cpu, reserve_mem,
       alloc_cpu-used_cpu-reserve_cpu AS free_cpu, alloc_mem-used_mem-reserve_mem AS free_mem
FROM usage;

CREATE VIEW pinned_rejection AS
SELECT c.node FROM pinned_capacity c JOIN nodes n ON c.node=n.id
WHERE n.status!='active' OR c.testing>1 OR c.assigned_cpu+c.extra_cpu>n.alloc_cpu
    OR c.assigned_mem+c.extra_mem>n.alloc_mem;

-- Info: (20270101 - Luphia) FR-OPS-51 Serialize against actual rows in SQLite's writer transaction.
CREATE TRIGGER pinned_verify_slot BEFORE INSERT ON environments
WHEN NEW.kind='verify' AND NEW.pinned_tpm=1 AND EXISTS(
    SELECT 1 FROM environments WHERE node=NEW.node AND kind='verify' AND pinned_tpm=1)
BEGIN
    SELECT RAISE(ABORT,'PINNED_BUSY');
END;

CREATE TRIGGER pinned_insert AFTER INSERT ON environments
WHEN EXISTS(SELECT 1 FROM pinned_rejection WHERE node=NEW.node)
BEGIN
    SELECT RAISE(ABORT,'PINNED_CAPACITY');
END;

CREATE TRIGGER pinned_update AFTER UPDATE OF node,kind,cpu_millis,memory_bytes,pinned_tpm ON environments
WHEN OLD.pinned_tpm IS NOT NULL
BEGIN
    SELECT CASE WHEN OLD.pinned_tpm=1 AND (NEW.pinned_tpm IS NOT 1 OR NEW.node<>OLD.node)
        THEN RAISE(ABORT,'PINNED_IDENTITY') END;
    SELECT CASE WHEN EXISTS(SELECT 1 FROM pinned_rejection WHERE node=NEW.node)
        THEN RAISE(ABORT,'PINNED_CAPACITY') END;
END;

CREATE TRIGGER pinned_backup AFTER INSERT ON backup_jobs
WHEN NEW.finished_at IS NULL AND EXISTS(SELECT 1 FROM pinned_rejection WHERE node=NEW.node)
BEGIN
    SELECT RAISE(ABORT,'BACKUP_RESOURCE');
END;
