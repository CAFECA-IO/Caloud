//! Info: (20261231 - Luphia) FR-ENV-06 持久佇列與到期清理。只有控制面能完成還原驗證。
use super::{
    super::environments::Environment,
    access, agent,
    archive::{Archive, Scope},
    configuration, deploy, migrate, require_keys, Checked, DB, KEY, STALE,
};
use crate::{
    error::{ApiError, ApiResult},
    AppState,
};
use caloud_core::{
    agent::{BackupCapacity, TransferItem},
    db::{audit, Db},
    now,
    tunnel::WriteOnly,
};
use std::time::Duration;
use tokio::time::timeout;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

const LEASE: i64 = 3600;
const INVALID: &str = "SOURCE_MISMATCH";

#[derive(sqlx::FromRow)]
struct Job {
    id: String,
    project: String,
    owner: String,
    env: String,
    node: String,
    revision: String,
    origin: Option<String>,
    measurement: bool,
    access_pin: Option<String>,
    target_pin: Option<String>,
    checkpoint_pin: Option<String>,
    capacity_gib: u8,
    created_at: i64,
}

// Info: (20270101 - Luphia) FR-ENV-06 檢查點計畫只保留摘要，完整版本由受保護的索引辨識。
fn checkpoint_pin(plan: Option<&caloud_core::agent::BorgPlan>) -> Checked<Option<String>> {
    plan.map(|p| serde_json::to_vec(p).map(super::sha).map_err(|_| INVALID)).transpose()
}

#[derive(sqlx::FromRow)]
struct Origin {
    revision: String,
    captured_at: Option<i64>,
    volumes: Option<i64>,
    entries: Option<i64>,
    logical_bytes: Option<i64>,
    checkpoint_pin: Option<String>,
    capacity_gib: u8,
}

pub(super) async fn enqueue(
    s: &AppState,
    owner: &str,
    e: &Environment,
    actor: &str,
    request: &str,
    origin: Option<&str>,
) -> ApiResult<String> {
    reserve(s, owner, e, actor, request, origin, access::Operation::Archive).await
}

pub(super) async fn reserve(
    s: &AppState,
    owner: &str,
    e: &Environment,
    actor: &str,
    request: &str,
    origin: Option<&str>,
    operation: access::Operation<'_>,
) -> ApiResult<String> {
    let project = e.project.as_deref().ok_or(ApiError::NotFound)?;
    let measurement = operation.measurement();
    let admin = matches!(operation, access::Operation::AdminMeasure(_));
    let (scope, target) = operation.scope(s, owner, e).await.map_err(super::conflict)?;
    let pin = scope.as_deref();
    if actor == "scheduler" && (!s.backup_access.platform() || measurement) {
        return Err(super::conflict(access::DENIED));
    }
    let Origin {
        revision,
        captured_at: captured,
        volumes,
        entries,
        logical_bytes: logical,
        checkpoint_pin: checkpoint,
        capacity_gib,
    } = if let Some(reference) = origin {
        let prior=sqlx::query_as::<_, Origin>(
            "SELECT revision,captured_at,volumes,entries,logical_bytes,checkpoint_pin,capacity_gib FROM backup_jobs WHERE id=? AND project=? AND owner=? AND env=? AND node=?
             AND origin IS NULL AND sealed_index IS NOT NULL AND disposal='keep' AND finished_at IS NOT NULL AND access_pin IS ? AND target_pin IS ?",
        )
        .bind(reference)
        .bind(project)
        .bind(owner)
        .bind(&e.subdomain)
        .bind(&e.node)
        .bind(pin)
        .bind(target)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)?;
        let cap = BackupCapacity::try_from(prior.capacity_gib).map_err(super::conflict)?;
        if !cap.standard() {
            agent::ready_at(s, e, cap).await.map_err(super::conflict)?;
        }
        if prior.checkpoint_pin.is_some() {
            agent::can_checkpoint(s, e).await.map_err(super::conflict)?;
        }
        prior
    } else {
        let source = agent::source(s, e).await.map_err(super::conflict)?;
        let (checkpoint_pin, capacity) = if measurement {
            // Info: (20270102 - Luphia) FR-ENV-06 Estimation ceiling only. The measurement container always uses the small budget.
            (
                None,
                if source.pair() {
                    BackupCapacity::Eight
                } else {
                    BackupCapacity::Standard
                },
            )
        } else {
            let plan = agent::borg_plan(s, e, &source).await.map_err(super::conflict)?;
            (
                checkpoint_pin(plan.as_deref()).map_err(super::conflict)?,
                BackupCapacity::from_plan(plan.as_deref()),
            )
        };
        Origin {
            revision: e.running_commit.clone().ok_or(ApiError::NotFound)?,
            captured_at: None,
            volumes: None,
            entries: None,
            logical_bytes: None,
            checkpoint_pin,
            capacity_gib: capacity.into(),
        }
    };
    let id = migrate::new_id();
    let ts = now();
    let insert = sqlx::query(
        "INSERT INTO backup_jobs(id,project,owner,env,node,revision,actor,request_id,created_at,origin,
            phase,lease_until,captured_at,volumes,entries,logical_bytes,measurement,access_pin,target_pin,checkpoint_pin,capacity_gib)
         SELECT ?,?,?,?,?,?,?,?,?,?,'queued',?,?,?,?,?,?,?,?,?,?
         WHERE NOT ? OR EXISTS(SELECT 1 FROM users WHERE account=? AND role IN ('admin','super_admin'))",
    )
    .bind(&id)
    .bind(project)
    .bind(owner)
    .bind(&e.subdomain)
    .bind(&e.node)
    .bind(&revision)
    .bind(actor)
    .bind(request)
    .bind(ts)
    .bind(origin)
    .bind(ts + 300)
    .bind(captured)
    .bind(volumes)
    .bind(entries)
    .bind(logical)
    .bind(measurement)
    .bind(pin)
    .bind(target)
    .bind(&checkpoint)
    .bind(capacity_gib)
    .bind(admin)
    .bind(actor)
    .execute(&s.db)
    .await;
    if insert.as_ref().is_ok_and(|r| r.rows_affected() != 1) {
        return Err(ApiError::Forbidden);
    }
    if let Err(error) = insert {
        if error.as_database_error().is_some_and(|e| e.message().contains("BACKUP_SCOPE")) {
            return Err(super::conflict(access::DENIED));
        }
        if error.as_database_error().is_some_and(|e| e.message().contains("BACKUP_RESOURCE")) {
            return Err(super::conflict("MEMORY_LIMIT"));
        }
        if error
            .as_database_error()
            .is_some_and(|e| e.is_unique_violation() || e.message().contains("BACKUP_BUSY"))
        {
            let duplicate: Option<String> = sqlx::query_scalar(
                "SELECT id FROM backup_jobs WHERE project=? AND owner=? AND env=? AND request_id=? AND revision=? AND origin IS ? AND measurement=? AND access_pin IS ? AND target_pin IS ? AND (NOT ? OR actor=?)",
            )
            .bind(project)
            .bind(owner)
            .bind(&e.subdomain)
            .bind(request)
            .bind(&revision)
            .bind(origin)
            .bind(measurement)
            .bind(pin)
            .bind(target)
            .bind(admin)
            .bind(actor)
            .fetch_optional(&s.db)
            .await?;
            if duplicate.is_none() && !measurement && pin.is_some() && used(s, pin, origin.is_some()).await? {
                return Err(super::conflict(access::USED));
            }
            return duplicate.ok_or_else(|| ApiError::Conflict("此節點正在備份或環境正在變更，請等待目前作業完成。".into()));
        }
        return Err(error.into());
    }
    audit(
        &s.db,
        Some(actor),
        if admin {
            "backup_admin_preflight"
        } else if measurement {
            "backup_preflight"
        } else if origin.is_some() {
            "backup_recheck"
        } else {
            "backup_create"
        },
        Some(project),
        Some(&id),
    )
    .await;
    Ok(id)
}

pub(super) async fn used(s: &AppState, pin: Option<&str>, verify: bool) -> ApiResult<bool> {
    let Some(pin) = pin else { return Ok(false) };
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backup_jobs WHERE access_pin=? AND measurement=0 AND (origin IS NOT NULL)=?)")
            .bind(pin)
            .bind(verify)
            .fetch_one(&s.db)
            .await?,
    )
}

async fn environment(s: &AppState, job: &Job) -> Checked<Environment> {
    let actual = deploy::production(s, &job.project).await.map_err(|_| DB)?.ok_or(INVALID)?;
    let admin_pin = access::admin_marker(job.access_pin.as_deref());
    let permission: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM projects p JOIN users u ON u.account=p.owner JOIN backup_jobs j ON j.project=p.id
         LEFT JOIN users a ON a.account=j.actor
         WHERE p.id=? AND p.owner=? AND u.role IN ('member','admin','super_admin') AND j.id=?
           AND (NOT ? OR a.role IN ('admin','super_admin'))
           AND (j.actor=p.owner OR a.role IN ('admin','super_admin') OR (j.actor='scheduler' AND EXISTS(
                SELECT 1 FROM backup_schedules b WHERE b.project=p.id AND b.owner=p.owner AND b.env=j.env AND b.enabled=1))))",
    )
    .bind(&job.project)
    .bind(&job.owner)
    .bind(&job.id)
    .bind(admin_pin.is_some())
    .fetch_one(&s.db)
    .await
    .map_err(|_| DB)?;
    if !permission
        || actual.subdomain != job.env
        || actual.node != job.node
        || (job.origin.is_none() && actual.running_commit.as_ref() != Some(&job.revision))
    {
        return Err(INVALID);
    }
    if admin_pin.is_some() {
        // Info: (20270101 - Luphia) FR-ENV-06 只允許本次純量測，直到工作結束都不得改用部署授權。
        if !matches!(s.backup_access, access::Access::Unconfigured) || !job.measurement || job.origin.is_some() || job.target_pin.is_some()
        {
            return Err(access::DENIED);
        }
        return Ok(actual);
    }
    if (job.access_pin.as_deref(), job.target_pin.as_deref()) != s.backup_access.scope(job.measurement) {
        return Err(access::DENIED);
    }
    access::authorize(s, &job.owner, &actual, job.measurement).await?;
    Ok(actual)
}

async fn step(db: &Db, id: &str, phase: &str) -> Checked<()> {
    let done = sqlx::query("UPDATE backup_jobs SET phase=?,bytes_done=0 WHERE id=? AND lease_until>? AND finished_at IS NULL")
        .bind(phase)
        .bind(id)
        .bind(now())
        .execute(db)
        .await
        .map_err(|_| DB)?;
    if done.rows_affected() != 1 {
        return Err(STALE);
    }
    Ok(())
}

// Info: (20270101 - Luphia) FR-ENV-06 預檢沒有目的地、資料鑰、暫存封存或還原回執。
async fn measure_source(s: &AppState, job: &Job) -> Checked<(Environment, agent::Source)> {
    let env = environment(s, job).await?;
    let source = agent::source(s, &env).await?;
    if let Some(pin) = access::admin_marker(job.access_pin.as_deref()) {
        let deployment = access::deployment(s, &env).await?;
        if pin != access::confirmation(deployment, &access::pin(&job.owner, &env, &source)) {
            return Err(INVALID);
        }
    }
    Ok((env, source))
}

async fn measure(s: &AppState, job: &Job) -> Checked<(agent::Measurement, String)> {
    let (env, source) = measure_source(s, job).await?;
    let cap = BackupCapacity::try_from(job.capacity_gib)?;
    let mut attempts = 0;
    loop {
        attempts += 1;
        let report = agent::measure(s, &env, &source).await?;
        if measure_source(s, job).await?.1.fingerprint != source.fingerprint {
            return Err(INVALID);
        }
        if !report.resample(cap, source.pair(), attempts) {
            return Ok((report, source.fingerprint));
        }
        // Info: (20270102 - Luphia) FR-ENV-06 Recheck the exact same deployment before any store connection.
        tokio::time::sleep(Duration::from_millis(170 * u64::from(attempts))).await;
        if measure_source(s, job).await?.1.fingerprint != source.fingerprint {
            return Err(INVALID);
        }
    }
}

async fn finish_measure(db: &Db, job: &Job, result: Checked<(agent::Measurement, String)>) -> Result<(), sqlx::Error> {
    let (phase, stats, issue, fingerprint) = match result {
        Ok((report, fingerprint)) => {
            let issue = BackupCapacity::try_from(job.capacity_gib)
                .and_then(|cap| report.eligible(cap))
                .err();
            ("verified", Some(report), issue, Some(fingerprint))
        }
        Err(issue) => ("failed", None, Some(issue), None),
    };
    let stats = stats.as_ref();
    sqlx::query(
        "UPDATE backup_jobs SET phase=?,issue=?,finished_at=?,volumes=?,entries=?,logical_bytes=?,stream_upper=?,stable=?,fingerprint=?
        WHERE id=? AND measurement=1 AND finished_at IS NULL AND lease_until>?",
    )
    .bind(phase)
    .bind(issue)
    .bind(now())
    .bind(stats.map(|m| m.volumes))
    .bind(stats.map(|m| m.entries))
    .bind(stats.map(|m| m.logical_bytes))
    .bind(stats.map(|m| m.stream_upper))
    .bind(stats.map(|m| m.stable))
    .bind(fingerprint)
    .bind(&job.id)
    .bind(now())
    .execute(db)
    .await?;
    Ok(())
}

async fn execute(s: &AppState, job: &Job) -> Checked<(i64, String)> {
    if job.measurement {
        return Err(access::DENIED);
    }
    // Info: (20270101 - Luphia) FR-ENV-06 首份上傳在連接異地儲存前重新量測來源。
    let capacity = BackupCapacity::try_from(job.capacity_gib)?;
    if (job.access_pin.is_some() || !capacity.standard()) && job.origin.is_none() {
        measure(s, job).await?.0.eligible(capacity)?;
    }
    let env = environment(s, job).await?;
    agent::ready_at(s, &env, capacity).await?;
    if job.origin.is_none() && !capacity.standard() {
        let source = agent::source(s, &env).await?;
        let plan = agent::borg_plan(s, &env, &source).await?;
        if checkpoint_pin(plan.as_deref())? != job.checkpoint_pin || BackupCapacity::from_plan(plan.as_deref()) != capacity {
            return Err("BORG_POLICY");
        }
    }
    let dest = configuration(s).await?;
    let storage = dest.identifier();
    let grant = match &job.origin {
        Some(id) => super::store::Grant::Verify(id.clone()),
        None => super::store::Grant::Capture(job.id.clone()),
    };
    let store = dest.connect(s.backup_sts.clone(), grant).await?;
    let (master, recovery) = require_keys(s)?;
    let mut scope = Scope {
        id: job.id.clone(),
        project: job.project.clone(),
        owner: job.owner.clone(),
        env: job.env.clone(),
        node: job.node.clone(),
        revision: job.revision.clone(),
        storage,
        fingerprint: String::new(),
    };
    let (archive, sealed) = if let Some(origin) = &job.origin {
        let (node, fp, receipt): (String, String, String) = sqlx::query_as(
            "SELECT node,fingerprint,sealed_index FROM backup_jobs WHERE id=? AND project=? AND owner=? AND env=? AND revision=?
           AND node=? AND disposal='keep' AND origin IS NULL AND finished_at IS NOT NULL AND sealed_index IS NOT NULL",
        )
        .bind(origin)
        .bind(&job.project)
        .bind(&job.owner)
        .bind(&job.env)
        .bind(&job.revision)
        .bind(&job.node)
        .fetch_optional(&s.db)
        .await
        .map_err(|_| DB)?
        .ok_or(INVALID)?;
        scope.id = origin.clone();
        scope.node = node;
        scope.fingerprint = fp;
        (
            Archive {
                db: &s.db,
                master,
                recovery,
                store: &store,
                scope,
            },
            receipt,
        )
    } else {
        let source = agent::source(s, &env).await?;
        let borg = agent::borg_plan(s, &env, &source).await?;
        if checkpoint_pin(borg.as_deref())? != job.checkpoint_pin || BackupCapacity::from_plan(borg.as_deref()) != capacity {
            return Err("BORG_POLICY");
        }
        scope.fingerprint = source.fingerprint;
        let a = Archive {
            db: &s.db,
            master,
            recovery,
            store: &store,
            scope,
        };
        let transfer = agent::Transfer::new(
            s,
            &job.node,
            &job.env,
            TransferItem::Backup {
                services: source.services,
                borg: borg.clone(),
            },
        )?;
        let mut stream = transfer.stream().await?;
        let draft = a.capture(&mut stream, source.volumes, job.created_at, borg).await;
        drop(stream);
        if matches!(draft, Err("STREAM_FAILED")) {
            transfer.answer(None).await?;
            return Err("STREAM_FAILED");
        }
        let draft = draft?;
        transfer.answer(Some(&draft)).await?;
        if agent::source(s, &environment(s, job).await?).await?.fingerprint != a.scope.fingerprint {
            return Err(INVALID);
        }
        let receipt = a.seal(draft).await?;
        (a, receipt)
    };
    step(&s.db, &job.id, "reading").await?;
    let verified = archive.reopen(&sealed).await?;
    let borg = verified.borg();
    if checkpoint_pin(borg.as_deref())? != job.checkpoint_pin || BackupCapacity::from_plan(borg.as_deref()) != capacity {
        return Err("CHECKPOINT_MISMATCH");
    }
    if borg.is_some() {
        agent::can_checkpoint(s, &env).await?;
    }
    agent::ready_at(s, &environment(s, job).await?, capacity).await?;
    let transfer = agent::Transfer::new(
        s,
        &job.node,
        &job.env,
        TransferItem::VerifyBackup {
            volumes: verified.volumes(),
            borg,
        },
    )?;
    let mut stream = WriteOnly(transfer.stream().await?);
    step(&s.db, &job.id, "restoring").await?;
    archive.restore(&verified, &job.id, &mut stream).await?;
    transfer.answer(Some(&verified)).await?;
    let live = environment(s, job).await?;
    if job.origin.is_none() && agent::source(s, &live).await?.fingerprint != archive.scope.fingerprint {
        return Err(INVALID);
    }
    // Info: (20261231 - Luphia) FR-ENV-06 復原鑰簽封回執，綁定本次作業和原始擷取回執。
    verified.evidence(&sealed, job.created_at)?.seal(recovery, &job.id)
}

async fn finish(db: &Db, job: &Job, answer: Checked<(i64, String)>) -> Result<(), sqlx::Error> {
    let (phase, issue, receipt, finished) = match answer {
        Ok((when, r)) => ("verified", None, Some(r), when),
        Err(code) => ("failed", Some(code), None, now()),
    };
    let mut tx = db.begin().await?;
    let changed =
        sqlx::query("UPDATE backup_jobs SET phase=?,issue=?,receipt=?,finished_at=? WHERE id=? AND finished_at IS NULL AND lease_until>?")
            .bind(phase)
            .bind(issue)
            .bind(receipt)
            .bind(finished)
            .bind(&job.id)
            .bind(now())
            .execute(&mut *tx)
            .await?;
    if changed.rows_affected() == 1 && job.access_pin.is_none() {
        // Info: (20261231 - Luphia) FR-ENV-06 失敗的上傳不占七份成功名額。保留最近一份可再查核的失敗封存。
        if phase == "verified" {
            sqlx::query(
                "UPDATE backup_jobs SET disposal='due' WHERE id IN (SELECT id FROM backup_points WHERE project=? AND owner=? AND env=?
                AND id IN (SELECT id FROM backup_jobs WHERE access_pin IS NULL) AND phase='verified' AND disposal='keep' ORDER BY captured_at DESC,sequence DESC LIMIT -1 OFFSET 7)",
            )
            .bind(&job.project)
            .bind(&job.owner)
            .bind(&job.env)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE backup_jobs SET disposal='due' WHERE id IN (SELECT id FROM backup_points WHERE project=? AND owner=? AND env=?
             AND id IN (SELECT id FROM backup_jobs WHERE access_pin IS NULL) AND phase='failed' AND disposal='keep' AND NOT EXISTS(SELECT 1 FROM backup_jobs v WHERE (v.id=backup_points.id OR v.origin=backup_points.id) AND v.phase='verified')
             ORDER BY captured_at DESC,sequence DESC LIMIT -1 OFFSET 1)")
            .bind(&job.project).bind(&job.owner).bind(&job.env).execute(&mut *tx).await?;
        sqlx::query("UPDATE backup_jobs SET disposal='due' WHERE id=? AND origin IS NULL AND phase='failed' AND sealed_index IS NULL")
            .bind(&job.id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

async fn work(s: &AppState, id: &str) -> Result<(), sqlx::Error> {
    let job = sqlx::query_as::<_, Job>(
        "UPDATE backup_jobs SET phase=CASE WHEN origin IS NULL THEN 'capturing' ELSE 'reading' END,lease_until=?,claimed_v2=1,claimed_checkpoint=1,claimed_capacity=1
         WHERE id=? AND phase='queued' AND lease_until>? AND finished_at IS NULL
         AND (SELECT COUNT(*) FROM backup_jobs WHERE phase!='queued' AND finished_at IS NULL)<2
         RETURNING id,project,owner,env,node,revision,origin,created_at,measurement,access_pin,target_pin,checkpoint_pin,capacity_gib",
    )
    .bind(now() + LEASE + 30)
    .bind(id)
    .bind(now())
    .fetch_optional(&s.db)
    .await?;
    if let Some(job) = job {
        if job.measurement {
            let report = timeout(Duration::from_secs(300), measure(s, &job)).await.unwrap_or(Err(STALE));
            return finish_measure(&s.db, &job, report).await;
        }
        let answer = timeout(Duration::from_secs(LEASE as u64), execute(s, &job))
            .await
            .unwrap_or(Err(STALE));
        finish(&s.db, &job, answer).await?;
    }
    Ok(())
}

// Info: (20261231 - Luphia) FR-ENV-06 按確切版本清理。上一份物件有保留鎖時，其他已到期的封存仍可處理。
async fn retire_one(s: &AppState, store: &super::store::Store, id: &str) -> Checked<()> {
    let (master, _) = require_keys(s)?;
    let objects: Vec<(i64, String)> = sqlx::query_as("SELECT part,sealed_version FROM backup_objects WHERE job=? ORDER BY part DESC")
        .bind(id)
        .fetch_all(&s.db)
        .await
        .map_err(|_| DB)?;
    for (part, version) in objects {
        let raw = master.open("backup-object", &format!("{id}/{part}"), &version).map_err(|_| KEY)?;
        store
            .retire(id, u32::try_from(part).map_err(|_| DB)?, std::str::from_utf8(&raw).map_err(|_| DB)?)
            .await?;
        sqlx::query("DELETE FROM backup_objects WHERE job=? AND part=? AND sealed_version=?")
            .bind(id)
            .bind(part)
            .bind(&version)
            .execute(&s.db)
            .await
            .map_err(|_| DB)?;
    }
    sqlx::query(
        "UPDATE backup_jobs SET disposal='removed',sealed_index=NULL WHERE id=? AND disposal='due'
            AND NOT EXISTS(SELECT 1 FROM backup_objects WHERE job=?)",
    )
    .bind(id)
    .bind(id)
    .execute(&s.db)
    .await
    .map_err(|_| DB)?;
    audit(&s.db, None, "backup_retire", Some(id), Some("exact versions")).await;
    Ok(())
}

async fn retire(s: &AppState) -> Checked<()> {
    if !s.backup_access.platform() {
        return Ok(());
    }
    let jobs: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM backup_jobs WHERE disposal='due' AND measurement=0 AND access_pin IS NULL AND finished_at IS NOT NULL AND origin IS NULL AND cleanup_after<=? ORDER BY finished_at,rowid LIMIT 10",
    )
    .bind(now()).fetch_all(&s.db)
    .await
    .map_err(|_| DB)?;
    if jobs.is_empty() {
        return Ok(());
    }

    let store = configuration(s)
        .await?
        .connect(s.backup_sts.clone(), super::store::Grant::Retire)
        .await?;
    let mut result = Ok(());
    for id in jobs {
        if let Err(code) = retire_one(s, &store, &id).await {
            sqlx::query("UPDATE backup_jobs SET cleanup_after=? WHERE id=? AND disposal='due'")
                .bind(now() + 3600)
                .bind(&id)
                .execute(&s.db)
                .await
                .map_err(|_| DB)?;
            audit(&s.db, None, "backup_retire_deferred", Some(&id), Some(code)).await;
            result = Err(code);
        }
    }
    result
}

async fn schedule_due(s: &AppState) -> ApiResult<()> {
    if !s.backup_access.platform() {
        return Ok(());
    }
    let now = now();
    // Info: (20270102 - Luphia) FR-OPS-51 限制候選筆數之前，先扣除驗證與並行換版的預留量。
    // Info: (20261231 - Luphia) FR-ENV-06 不讓資源不足或正在切換的前幾個排程卡住其他節點，入列仍由觸發器原子守門。
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backup_jobs WHERE finished_at IS NULL")
        .fetch_one(&s.db)
        .await?;
    let mut capacity = 2 - pending;
    if capacity <= 0 {
        return Ok(());
    }
    let due: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT b.project,b.owner,b.env,b.next_at FROM backup_schedules b
         JOIN projects p ON p.id=b.project AND p.owner=b.owner
         JOIN users u ON u.account=p.owner AND u.role IN ('member','admin','super_admin')
         JOIN environments e ON e.subdomain=b.env AND e.project=p.id AND e.kind='production'
         JOIN nodes n ON n.id=e.node AND n.status='active'
         JOIN backup_capacity c ON c.node=n.id
         WHERE b.enabled=1 AND b.next_at<=? AND e.status='running' AND e.switch_id IS NULL AND e.slot_cleanup IS NULL AND e.running_commit=e.commit_sha
           AND COALESCE(e.stage,'') NOT IN ('fetch','build','release','start','health')
           AND c.free_cpu>=1000 AND c.free_mem>=CASE WHEN b.project=? THEN ? ELSE 2684354560 END
           AND NOT EXISTS(SELECT 1 FROM backup_jobs WHERE (node=e.node OR project=b.project) AND finished_at IS NULL)
           AND NOT EXISTS(SELECT 1 FROM env_migrations WHERE env=e.subdomain AND status='running')
           AND NOT EXISTS(SELECT 1 FROM deployments WHERE env=e.subdomain AND status='in_progress')
           AND NOT EXISTS(SELECT 1 FROM node_upgrades WHERE node=e.node AND status='running')
         ORDER BY b.next_at,b.project LIMIT 12",
    )
    .bind(now)
    .bind(s.backup_borg.as_deref().map(|p| &p.project))
    .bind(s.backup_borg.as_deref().map(|p| p.capacity_gib.memory() as i64))
    .fetch_all(&s.db)
    .await?;
    for (project, owner, env, at) in due {
        let Some(e) = deploy::production(s, &project).await? else {
            continue;
        };
        if e.subdomain != env || deploy::in_progress(&e) {
            continue;
        }
        let key = format!("scheduled-{env}-{at}");
        match enqueue(s, &owner, &e, "scheduler", &key, None).await {
            Ok(_) => {
                capacity -= 1;
                if capacity == 0 {
                    break;
                }
            }
            Err(ApiError::Conflict(_)) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

async fn tick(s: &AppState) -> ApiResult<()> {
    sqlx::query("UPDATE backup_jobs SET phase='failed',issue='LEASE_EXPIRED',finished_at=?,
        disposal=CASE WHEN measurement=0 AND access_pin IS NULL AND sealed_index IS NULL AND origin IS NULL THEN 'due' ELSE disposal END WHERE finished_at IS NULL AND lease_until<=?")
        .bind(now()).bind(now()).execute(&s.db).await?;
    schedule_due(s).await?;
    let queued: Vec<String> = sqlx::query_scalar("SELECT id FROM backup_jobs WHERE phase='queued' ORDER BY created_at LIMIT 4")
        .fetch_all(&s.db)
        .await?;
    for id in queued {
        let s = s.clone();
        tokio::spawn(async move {
            if let Err(error) = work(&s, &id).await {
                tracing::error!(job=%id,%error,"backup journal failed");
            }
        });
    }
    Ok(())
}

/// Info: (20261231 - Luphia) FR-ENV-06 不需人工操作 Runner。清理另行執行，避免儲存保留鎖阻塞新查核。
pub fn spawn(s: AppState) {
    let jobs = s.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if let Err(e) = tick(&jobs).await {
                tracing::error!(error=%e,"backup queue failed")
            }
        }
    });
    tokio::spawn(async move {
        loop {
            if let Err(code) = retire(&s).await {
                tracing::warn!(issue = code, "backup cleanup pending")
            }
            tokio::time::sleep(Duration::from_secs(300)).await;
        }
    });
}
