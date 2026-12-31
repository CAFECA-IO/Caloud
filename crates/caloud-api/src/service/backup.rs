//! Info: (20261231 - Luphia) FR-ENV-06 受管 production 卷的異地備份與隔離還原驗證。
mod agent;
mod archive;
mod jobs;
mod store;
use super::{deploy, migrate, projects};
use crate::{
    error::{ApiError, ApiResult},
    AppState, CurrentUser,
};
use caloud_core::{db::audit, now};
pub use jobs::spawn;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
pub use store::Destination;

type Checked<T> = Result<T, &'static str>;
const DB: &str = "JOURNAL_UNAVAILABLE";
const KEY: &str = "RECOVERY_KEY";
const STALE: &str = "LEASE_EXPIRED";

fn sha(data: impl AsRef<[u8]>) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, data.as_ref()).as_ref())
}

fn reason(code: &str) -> &'static str {
    match code {
        "STORE_UNSET" => "請平台管理員設定異地儲存。",
        "STORE_INVALID" => "請核對 HTTPS 儲存端點、區域、儲存桶與三組獨立憑證。",
        "STORE_UNAVAILABLE" => "異地儲存未回應或權限不足，請檢查目的地。",
        "VERSION_REQUIRED" => "請先啟用物件版本與條件寫入，確認允許讀取及清理指定版本。",
        KEY => "請核對平台主金鑰與獨立復原鑰。",
        "NO_VOLUMES" => "此版本沒有可備份的具名卷。",
        "NOT_STABLE" => "請等待正式環境穩定後重新整理。",
        "TPM_BOUND" => "目前不接受綁定 TPM 的環境。",
        "UPGRADE_REQUIRED" => "請由平台更新 Runner 並確認隔離自檢通過。",
        "MEMORY_LIMIT" => "節點需有 1 個可用 CPU 與 2.5 GiB 可用記憶體。",
        "BACKUP_BUSY" => "節點正在處理另一份備份，請稍後更新狀態。",
        "AGENT_OFFLINE" | "STREAM_FAILED" => "節點連線中斷，請等平台顯示已連線再試。",
        "SOURCE_CHANGED" => "擷取時來源仍在變動，請等資料穩定再試。",
        "SOURCE_MISMATCH" => "執行版本、服務或卷歸屬不符，請核對目前發布。",
        "UNSUPPORTED_VOLUME" => "無法確認全部卷的歸屬，請檢查具名卷和掛載。",
        "UNSUPPORTED_CONTENT" | "SIZE_LIMIT" => "資料超出容量或含不支援的檔案，請核對具名卷內容。",
        "OBJECT_MISMATCH" | "RESTORE_MISMATCH" => "還原檔案或遠端版本未通過核對，請保留先前的復原點。",
        "RECEIPT_MISMATCH" => "還原回執與紀錄不符，請先核對平台保護鑰及封存。",
        "BACKUP_HELPER" => "隔離工作容器無法完成，請確認平台的映像和可用資源。",
        STALE => "作業已逾時，未更新還原紀錄。",
        _ => "暫時無法完成查核，請核對平台作業紀錄。",
    }
}

fn conflict(code: &str) -> ApiError {
    ApiError::Conflict(reason(code).into())
}

fn require_keys(s: &AppState) -> Checked<(&caloud_core::secret::MasterKey, &caloud_core::secret::MasterKey)> {
    Ok((s.master_key.as_deref().ok_or(KEY)?, s.backup_key.as_deref().ok_or(KEY)?))
}

async fn configuration(s: &AppState) -> Checked<Destination> {
    let (master, recovery) = require_keys(s)?;
    let (storage, sealed, proof): (String, String, String) =
        sqlx::query_as("SELECT storage,sealed,recovery_check FROM backup_destination WHERE singleton=1")
            .fetch_optional(&s.db)
            .await
            .map_err(|_| DB)?
            .ok_or("STORE_UNSET")?;
    let dest: Destination =
        serde_json::from_slice(&master.open("backup-destination", &storage, &sealed).map_err(|_| KEY)?).map_err(|_| KEY)?;
    if dest.identifier() != storage || recovery.open("backup-destination", &storage, &proof).map_err(|_| KEY)? != b"caloud-recovery-v1" {
        return Err(KEY);
    }
    Ok(dest)
}

/// Info: (20261231 - Luphia) FR-ENV-06 只回傳目的地與準備狀態，不傳送憑證、授權標頭和物件位置。
pub async fn admin_status(s: &AppState, me: &CurrentUser) -> ApiResult<Value> {
    me.require_admin()?;
    let cleanup: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backup_jobs WHERE disposal='due'")
        .fetch_one(&s.db)
        .await?;
    match configuration(s).await {
        Ok(d) => Ok(json!({"ready":true,"endpoint":d.endpoint,"region":d.region,"bucket":d.bucket,"pending_cleanup":cleanup})),
        Err(DB) => Err(conflict(DB)),
        Err(code) => Ok(json!({"ready":false,"issue":code,"message":reason(code),"pending_cleanup":cleanup})),
    }
}

/// Info: (20261231 - Luphia) FR-ENV-06 先完成測試物件的條件寫入與隔離清理，才啟用新憑證。
pub async fn configure(s: &AppState, me: &CurrentUser, d: Destination) -> ApiResult<Value> {
    me.require_admin()?;
    let (master, recovery) = require_keys(s).map_err(conflict)?;
    let storage = d.identifier();
    let previous: Option<String> = sqlx::query_scalar("SELECT storage FROM backup_destination")
        .fetch_optional(&s.db)
        .await?;
    if previous.as_ref().is_some_and(|old| old != &storage) {
        return Err(ApiError::Conflict(
            "請保留原目的地以便重驗舊版本。只能更新相同目的地的憑證。".into(),
        ));
    }
    if previous.is_some() {
        configuration(s).await.map_err(conflict)?;
    }
    let recovery_check = recovery.seal("backup-destination", &storage, b"caloud-recovery-v1")?;
    let sealed = master.seal("backup-destination", &storage, &serde_json::to_vec(&d).map_err(|_| conflict(KEY))?)?;
    let result = async { d.connect().await?.probe().await }.await;
    if let Err(code) = result {
        audit(
            &s.db,
            Some(&me.0.account),
            "backup_destination_rejected",
            None,
            me.audit_detail(Some(code)).as_deref(),
        )
        .await;
        return Err(conflict(code));
    }
    let done = sqlx::query(
        "INSERT INTO backup_destination(singleton,storage,sealed,recovery_check,updated_at) SELECT 1,?,?,?,?
        WHERE NOT EXISTS(SELECT 1 FROM backup_jobs WHERE finished_at IS NULL)
        ON CONFLICT(singleton) DO UPDATE SET sealed=excluded.sealed,updated_at=excluded.updated_at WHERE storage=excluded.storage",
    )
    .bind(&storage)
    .bind(sealed)
    .bind(recovery_check)
    .bind(now())
    .execute(&s.db)
    .await?;
    if done.rows_affected() != 1 {
        return Err(ApiError::Conflict("目的地已變更或備份尚未結束。".into()));
    }
    audit(
        &s.db,
        Some(&me.0.account),
        "backup_destination_set",
        None,
        me.audit_detail(Some(&storage)).as_deref(),
    )
    .await;
    admin_status(s, me).await
}

/// Info: (20261231 - Luphia) FR-ENV-06 在改寫部署變數之前檢查。取得寫入權時還有 SQLite 的排他條件。
pub(super) async fn ensure_idle(s: &AppState, env: &str) -> ApiResult<()> {
    let busy: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backup_jobs WHERE env=? AND finished_at IS NULL)")
        .bind(env)
        .fetch_one(&s.db)
        .await?;
    if busy {
        return Err(ApiError::Conflict("正在備份或還原查核，請等作業完成。".into()));
    }
    Ok(())
}

/// Info: (20261231 - Luphia) FR-ENV-06 擷取頻率，以小時計算。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    enabled: bool,
    interval_hours: i64,
}

/// Info: (20261231 - Luphia) FR-ENV-06 排程綁定擁有者與現行環境。移轉後需重新啟用。
pub async fn schedule(s: &AppState, me: &CurrentUser, id: &str, input: Schedule) -> ApiResult<Value> {
    let p = projects::owned(s, me, id).await?;
    if !(1..=24).contains(&input.interval_hours) {
        return Err(ApiError::BadRequest("備份間隔須為 1 至 24 小時。".into()));
    }
    let env = deploy::production(s, id).await?.ok_or(ApiError::NotFound)?;
    if input.enabled {
        configuration(s).await.map_err(conflict)?;
        agent::source(s, &env).await.map_err(conflict)?;
    }
    sqlx::query("INSERT INTO backup_schedules(project,owner,env,enabled,interval_hours,next_at) VALUES(?,?,?,?,?,?)
        ON CONFLICT(project) DO UPDATE SET owner=excluded.owner,env=excluded.env,enabled=excluded.enabled,interval_hours=excluded.interval_hours,
        next_at=CASE WHEN enabled=1 AND excluded.enabled=1 AND owner=excluded.owner AND env=excluded.env
            THEN MIN(next_at,excluded.next_at) ELSE excluded.next_at END,
        first_due=CASE WHEN enabled=1 AND excluded.enabled=1 AND owner=excluded.owner AND env=excluded.env THEN first_due END")
        .bind(id).bind(&p.owner).bind(&env.subdomain).bind(input.enabled).bind(input.interval_hours).bind(now()+3600*input.interval_hours).execute(&s.db).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "backup_schedule_set",
        Some(id),
        me.audit_detail(Some(&format!("enabled={} hours={}", input.enabled, input.interval_hours)))
            .as_deref(),
    )
    .await;
    status(s, me, id).await
}

#[derive(sqlx::FromRow, Serialize)]
struct Summary {
    #[serde(skip_serializing)]
    project: String,
    #[serde(skip_serializing)]
    owner: String,
    #[serde(skip_serializing)]
    env: String,
    #[serde(skip_serializing)]
    node: String,
    #[serde(skip_serializing)]
    fingerprint: Option<String>,
    #[serde(skip_serializing)]
    sealed_index: Option<String>,
    id: String,
    origin: Option<String>,
    revision: String,
    phase: String,
    issue: Option<String>,
    created_at: i64,
    captured_at: Option<i64>,
    finished_at: Option<i64>,
    volumes: Option<i64>,
    entries: Option<i64>,
    logical_bytes: Option<i64>,
    bytes_done: i64,
    available: bool,
    receipt: Option<String>,
}

impl Summary {
    // Info: (20261231 - Luphia) FR-ENV-06 成功標記須有兩道可查核的封存，不能信任可修改的摘要欄位。
    fn authentic(&self, s: &AppState) -> Checked<()> {
        let invalid = "RECEIPT_MISMATCH";
        let (master, recovery) = require_keys(s)?;
        let data = recovery
            .open("backup-verified", &self.id, self.receipt.as_deref().ok_or(invalid)?)
            .map_err(|_| invalid)?;
        let proof: archive::Receipt = serde_json::from_slice(&data).map_err(|_| invalid)?;
        let scope = proof.scope;
        if scope.id != self.origin.as_ref().unwrap_or(&self.id).as_str()
            || scope.project != self.project
            || scope.owner != self.owner
            || scope.node != self.node
            || scope.env != self.env
            || scope.revision != self.revision
            || Some(&scope.fingerprint) != self.fingerprint.as_ref()
            || proof.manifest.len() != 64
            || self.captured_at != Some(proof.captured)
            || self.finished_at != Some(proof.finished)
            || self.created_at != proof.started
            || self.volumes != Some(proof.volumes)
            || self.entries != Some(proof.entries)
            || self.logical_bytes != Some(proof.bytes)
        {
            return Err(invalid);
        }
        if let Some(sealed) = &self.sealed_index {
            if sha(sealed) != proof.index {
                return Err(invalid);
            }
            master.open("backup-receipt", &scope.binding()?, sealed).map_err(|_| invalid)?;
        }
        Ok(())
    }

    fn safe(mut self, s: &AppState) -> ApiResult<Value> {
        if self.phase == "verified" {
            if let Err(code) = self.authentic(s) {
                self.phase = "failed".into();
                self.issue = Some(code.into());
                self.receipt = None;
            }
        }
        self.receipt = self.receipt.map(sha);
        let mut out = serde_json::to_value(&self).map_err(|_| conflict(DB))?;
        out["message"] = json!(self.issue.as_deref().map(reason));
        Ok(out)
    }
}

/// Info: (20261231 - Luphia) FR-ENV-06 專案網站的安全摘要。舊備份重驗不改變成功的資料時間。
pub async fn status(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Value> {
    let p = projects::owned(s, me, id).await?;
    let Some(e) = deploy::production(s, id).await? else {
        return Ok(json!({"ready":false,"message":"尚未有正式環境。","checks":[]}));
    };
    let readiness = async {
        configuration(s).await?;
        agent::source(s, &e).await
    }
    .await;
    let issue = readiness.as_ref().err().copied();
    // Info: (20261231 - Luphia) FR-ENV-06 即使新版已無來源卷，仍可針對同一節點重驗歷史版本。
    let can_verify = readiness.is_ok()
        || (matches!(issue, Some("NO_VOLUMES" | "UNSUPPORTED_VOLUME" | "SOURCE_MISMATCH")) && agent::ready(s, &e).await.is_ok());
    let schedule: Option<(bool, i64, i64, i64)> = sqlx::query_as(
        "SELECT enabled,interval_hours,next_at,COALESCE(first_due,next_at) FROM backup_schedules WHERE project=? AND owner=? AND env=?",
    )
    .bind(id)
    .bind(&p.owner)
    .bind(&e.subdomain)
    .fetch_optional(&s.db)
    .await?;
    let (enabled, interval_hours, next_at, first_due) = schedule.unwrap_or((false, 24, 0, 0));
    let summaries = sqlx::query_as::<_, Summary>(
        "SELECT * FROM backup_reports WHERE project=? AND owner=? AND env=? ORDER BY created_at DESC,sequence DESC LIMIT 20",
    )
    .bind(id)
    .bind(&p.owner)
    .bind(&e.subdomain)
    .fetch_all(&s.db)
    .await?
    .into_iter()
    .map(|row| row.safe(s))
    .collect::<ApiResult<Vec<_>>>()?;
    let points = sqlx::query_as::<_, Summary>(
        "SELECT r.* FROM backup_points j JOIN backup_reports r ON j.verification=r.id
         WHERE j.project=? AND j.owner=? AND j.env=? AND j.disposal='keep' AND r.available
         ORDER BY j.phase='verified' DESC,j.captured_at DESC,j.sequence DESC LIMIT 16",
    )
    .bind(id)
    .bind(&p.owner)
    .bind(&e.subdomain)
    .fetch_all(&s.db)
    .await?
    .into_iter()
    .map(|row| {
        let same = readiness
            .as_ref()
            .is_ok_and(|src| row.fingerprint.as_ref() == Some(&src.fingerprint));
        let eligible = can_verify && row.node == e.node;
        let mut point = row.safe(s)?;
        point["same_deployment"] = json!(same);
        point["can_verify"] = json!(eligible);
        Ok(point)
    })
    .collect::<ApiResult<Vec<_>>>()?;
    let latest = points.iter().find(|v| v["phase"] == "verified");
    let overdue = enabled
        && latest
            .and_then(|v| v["captured_at"].as_i64())
            .map_or(first_due <= now(), |captured| now() - captured > 3600 * interval_hours);
    Ok(json!({"ready":readiness.is_ok(),"issue":issue,"message":issue.map(reason),
        "revision":e.running_commit,"volume_count":readiness.ok().map(|v|v.volumes.len()),"enabled":enabled,"interval_hours":interval_hours,"next_at":enabled.then_some(next_at),
        "keep":7,"overdue":overdue,"points":points,"checks":summaries,"latest":latest,"coverage":"named_volume_files"}))
}

/// Info: (20261231 - Luphia) FR-ENV-06 依擁有者、專案及 production 環境核對作業。
pub async fn details(s: &AppState, me: &CurrentUser, id: &str, job: &str) -> ApiResult<Value> {
    let p = projects::owned(s, me, id).await?;
    let e = deploy::production(s, id).await?.ok_or(ApiError::NotFound)?;
    sqlx::query_as::<_, Summary>("SELECT * FROM backup_reports WHERE project=? AND owner=? AND env=? AND id=?")
        .bind(id)
        .bind(p.owner)
        .bind(e.subdomain)
        .bind(job)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)?
        .safe(s)
}

/// Info: (20261231 - Luphia) FR-ENV-06 手動作業識別。重驗時不接受變更來源版本。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    request_id: String,
    revision: Option<String>,
}

/// Info: (20261231 - Luphia) FR-ENV-06 送出作業，重複請求回到同一筆。
pub async fn start(s: &AppState, me: &CurrentUser, id: &str, origin: Option<&str>, request: Request) -> ApiResult<Value> {
    let p = projects::owned(s, me, id).await?;
    if origin.is_some() == request.revision.is_some() || uuid::Uuid::parse_str(&request.request_id).is_err() {
        return Err(ApiError::BadRequest("請提供作業識別與正確的版本。".into()));
    }
    let previous: Option<(String, Option<String>, String, String)> =
        sqlx::query_as("SELECT id,origin,revision,env FROM backup_jobs WHERE project=? AND owner=? AND request_id=?")
            .bind(id)
            .bind(&p.owner)
            .bind(&request.request_id)
            .fetch_optional(&s.db)
            .await?;
    let e = deploy::production(s, id).await?.ok_or(ApiError::NotFound)?;
    if let Some((job, old, rev, env)) = previous {
        if env != e.subdomain || old.as_deref() != origin || request.revision.as_ref().is_some_and(|r| r != &rev) {
            return Err(ApiError::Conflict("同一作業識別不可變更備份範圍。".into()));
        }
        return details(s, me, id, &job).await;
    }
    if request.revision.is_some() && request.revision != e.running_commit {
        return Err(conflict("NOT_STABLE"));
    }
    configuration(s).await.map_err(conflict)?;
    if origin.is_some() {
        agent::ready(s, &e).await.map_err(conflict)?;
    } else {
        agent::source(s, &e).await.map_err(conflict)?;
    }
    let job = jobs::enqueue(s, &p.owner, &e, &me.0.account, &request.request_id, origin).await?;
    details(s, me, id, &job).await
}
