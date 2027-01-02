//! Info: (20261231 - Luphia) FR-ENV-06 受管 production 卷的異地備份與隔離還原驗證。
mod access;
pub use access::Access;
use access::Operation;
mod agent;
mod archive;
mod identity;
pub use identity::BackupIdentity;
mod jobs;
mod store;
use super::{deploy, migrate, projects};
use crate::{
    error::{ApiError, ApiResult},
    AppState, CurrentUser,
};
use caloud_core::{agent::BackupCapacity, db::audit, now};
pub use jobs::spawn;

/// Info: (20270101 - Luphia) FR-ENV-06 Public pins in a protected operator file. No access grant is implied.
pub fn borg_policy() -> Result<Option<caloud_core::agent::BorgPolicy>, &'static str> {
    let Some(path) = std::env::var_os("CALOUD_BACKUP_BORG_FILE") else {
        return Ok(None);
    };
    let error = "CALOUD_BACKUP_BORG_FILE 無效";
    let raw = caloud_core::secret::read_private_file(std::path::Path::new(&path), 15_360).map_err(|_| error)?;
    let profile: caloud_core::agent::BorgPolicy = serde_json::from_str(&raw).map_err(|_| error)?;
    if !profile.valid() {
        return Err(error);
    }
    Ok(Some(profile))
}
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
pub use store::{sts::StsProfile, Destination};

type Checked<T> = Result<T, &'static str>;
const DB: &str = "JOURNAL_UNAVAILABLE";
const KEY: &str = "RECOVERY_KEY";
const STALE: &str = "LEASE_EXPIRED";

fn sha(data: impl AsRef<[u8]>) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, data.as_ref()).as_ref())
}

fn reason(code: &str) -> &'static str {
    match code {
        access::DENIED => "控制面未授權這項操作，請由平台管理員確認備份範圍。",
        access::USED => "首次備份的這項額度已使用，請查閱原作業結果。",
        "STORE_UNSET" => "請平台管理員設定異地儲存。",
        "STS_UNAVAILABLE" => "短期角色未能取得或續期，請由平台管理員核對工作負載和三組角色。已停止作業。",
        "STS_CONFIG" => "請核對控制面的短期角色設定與檔案權限。",
        "STORE_INVALID" => "請核對 HTTPS 儲存端點、區域、儲存桶與三組獨立憑證。",
        "STORE_UNAVAILABLE" => "異地儲存未回應或權限不足，請檢查目的地。",
        "VERSION_REQUIRED" => "請先啟用物件版本與條件寫入，確認允許讀取及清理指定版本。",
        KEY => "請核對平台主金鑰與獨立復原鑰。",
        "NO_VOLUMES" => "此版本沒有可備份的具名卷。",
        "DEPLOYMENT_UNKNOWN" => "找不到與目前版本相符的成功部署紀錄，請先核對正式環境。",
        "NOT_STABLE" => "請等待正式環境穩定後重新整理。",
        "TPM_BOUND" => "目前不接受綁定 TPM 的環境。",
        "BORG_POLICY" => "專用鏈缺少相符的站台、歷史區塊或卷設定，尚未備份。",
        "CHECKPOINT_MISMATCH" => "鏈與站台未能核對同一檢查點，請由平台檢查來源及綁定資料。",
        "UPGRADE_REQUIRED" => "請由平台更新 Runner 並確認隔離自檢通過。",
        "MEMORY_LIMIT" => "節點可用資源不足。預檢需要 1 CPU 與 2.5 GiB，擷取和還原須依容量規格預留記憶體。",
        "BACKUP_BUSY" => "節點正在處理另一份備份，請稍後更新狀態。",
        "AGENT_OFFLINE" | "STREAM_FAILED" => "節點連線中斷，請等平台顯示已連線再試。",
        "SOURCE_CHANGED" => "擷取時來源仍在變動，請等資料穩定再試。",
        "SOURCE_MISMATCH" => "執行版本、服務或卷歸屬不符，請核對目前發布。",
        "UNSUPPORTED_VOLUME" => "無法確認全部卷的歸屬，請檢查具名卷和掛載。",
        "SIZE_LIMIT" => "超過本次允許的邏輯容量、串流上限或 50,000 個項目，請重新預檢。",
        "UNSUPPORTED_CONTENT" => "具名卷含不支援的檔案，請核對內容。",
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
    let dest = stored(s).await?;
    dest.authorize(s.backup_sts.as_deref())?;
    Ok(dest)
}

async fn stored(s: &AppState) -> Checked<Destination> {
    if !s.backup_access.needs_storage() {
        return Err(access::DENIED);
    }
    let (master, recovery) = require_keys(s)?;
    let (storage, sealed, proof): (String, String, String) =
        sqlx::query_as("SELECT storage,sealed,recovery_check FROM backup_destination WHERE singleton=1")
            .fetch_optional(&s.db)
            .await
            .map_err(|_| DB)?
            .ok_or("STORE_UNSET")?;
    s.backup_access.destination(&storage)?;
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
    let mut state = match configuration(s).await {
        Ok(d) => Ok(
            json!({"ready":true,"can_rotate":s.backup_access.platform(),"endpoint":d.endpoint,"region":d.region,"bucket":d.bucket,"pending_cleanup":cleanup}),
        ),
        Err(DB) => Err(conflict(DB)),
        Err(code) => Ok(json!({"ready":false,"issue":code,"message":reason(code),"pending_cleanup":cleanup})),
    }?;
    state["recovery_loaded"] = json!(s.backup_key.is_some());
    state["admin_preflight"] = json!(matches!(s.backup_access, Access::Unconfigured));
    if matches!(s.backup_access, Access::Off) {
        state["message"] = json!("控制面已明確關閉備份與容量預檢。");
    }
    state["auth"] = json!(if s.backup_sts.is_some() { "sts" } else { "static" });
    if let Some(profile) = &s.backup_sts {
        profile.describe(&mut state);
    }
    state["limited"] = json!(!s.backup_access.platform());
    state["probe_spent"] = json!(match &s.backup_access {
        Access::Once { source, .. } =>
            sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM backup_probes WHERE source_pin=?)")
                .bind(source)
                .fetch_one(&s.db)
                .await?,
        _ => false,
    });
    Ok(state)
}

/// Info: (20261231 - Luphia) FR-ENV-06 先完成測試物件的條件寫入與隔離清理，才啟用新憑證。
pub async fn configure(s: &AppState, me: &CurrentUser, d: Destination) -> ApiResult<Value> {
    me.require_admin()?;
    d.authorize(s.backup_sts.as_deref()).map_err(conflict)?;
    let storage = d.identifier();
    s.backup_access.destination(&storage).map_err(conflict)?;
    let (master, recovery) = require_keys(s).map_err(conflict)?;
    let previous: Option<String> = sqlx::query_scalar("SELECT storage FROM backup_destination")
        .fetch_optional(&s.db)
        .await?;
    if previous.as_ref().is_some_and(|old| old != &storage) {
        return Err(ApiError::Conflict(
            "請保留原目的地以便重驗舊版本。只能更新相同目的地的憑證。".into(),
        ));
    }
    if previous.is_some() {
        // Info: (20270101 - Luphia) FR-ENV-06 單一專案的授權不能修改平台原有憑證。下方寫入也需防止並行覆寫。
        if !s.backup_access.platform() {
            return Err(conflict(access::DENIED));
        }
        stored(s).await.map_err(conflict)?;
    }
    let recovery_check = recovery.seal("backup-destination", &storage, b"caloud-recovery-v1")?;
    let sealed = master.seal("backup-destination", &storage, &serde_json::to_vec(&d).map_err(|_| conflict(KEY))?)?;
    let marker = migrate::new_id();
    if let Access::Once { source, .. } = &s.backup_access {
        let spent =
            sqlx::query("INSERT INTO backup_probes(source_pin,target_pin,marker,reserved_at) VALUES(?,?,?,?) ON CONFLICT DO NOTHING")
                .bind(source)
                .bind(&storage)
                .bind(&marker)
                .bind(now())
                .execute(&s.db)
                .await?;
        if spent.rows_affected() != 1 {
            return Err(conflict(access::USED));
        }
    }
    let result = async { d.connect(s.backup_sts.clone(), store::Grant::Probe(marker)).await?.probe().await }.await;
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
        ON CONFLICT(singleton) DO UPDATE SET sealed=excluded.sealed,updated_at=excluded.updated_at WHERE storage=excluded.storage AND ?",
    )
    .bind(&storage)
    .bind(sealed)
    .bind(recovery_check)
    .bind(now())
    .bind(s.backup_access.platform())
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
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM backup_jobs WHERE env=?1 AND finished_at IS NULL)
        OR EXISTS(SELECT 1 FROM environments WHERE subdomain=?1 AND (writer_previous IS NOT NULL OR writer_hold IS NOT NULL))",
    )
    .bind(env)
    .fetch_one(&s.db)
    .await?;
    if busy {
        return Err(ApiError::Conflict("正在備份、還原查核或交接寫入者，請等作業完成。".into()));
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
        if !s.backup_access.platform() {
            return Err(conflict(access::DENIED));
        }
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
    measurement: bool,
    stream_upper: Option<i64>,
    stable: Option<bool>,
    #[serde(skip_serializing)]
    access_pin: Option<String>,
    #[serde(skip_serializing)]
    target_pin: Option<String>,
    #[serde(skip_serializing)]
    checkpoint_pin: Option<String>,
    #[serde(skip_serializing)]
    capacity_gib: u8,
}

impl Summary {
    // Info: (20261231 - Luphia) FR-ENV-06 成功標記須有兩道可查核的封存，不能信任可修改的摘要欄位。
    fn authentic(&self, s: &AppState) -> Checked<Option<archive::Checkpoint>> {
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
            || proof.checkpoint.is_some() != self.checkpoint_pin.is_some()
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
        Ok(proof.checkpoint)
    }

    fn safe(mut self, s: &AppState) -> ApiResult<Value> {
        let mut point = None;
        if self.measurement {
            self.available = false;
            self.receipt = None;
            if self.phase == "verified" {
                self.phase = "measured".into();
            }
            if self.phase == "capturing" {
                self.phase = "measuring".into();
            }
        } else if self.phase == "verified" {
            match self.authentic(s) {
                Ok(verified) => point = verified,
                Err(code) => {
                    self.phase = "failed".into();
                    self.issue = Some(code.into());
                    self.receipt = None;
                }
            }
        }
        self.receipt = self.receipt.map(sha);
        let mut out = serde_json::to_value(&self).map_err(|_| conflict(DB))?;
        if let Some(verified) = point {
            out["checkpoint"] = json!(verified);
        }
        if self.measurement && self.phase == "measured" && self.issue.as_deref() != Some("SIZE_LIMIT") {
            if let Some((logical, stream)) = self.logical_bytes.zip(self.stream_upper) {
                let required = BackupCapacity::ALL.into_iter().find(|c| c.fits(logical as u64, stream as u64));
                if let Some(required) = required.filter(|c| u8::from(*c) <= self.capacity_gib) {
                    out["required_gib"] = json!(required);
                    out["estimate"] = json!(archive::estimate(stream as u64));
                }
            }
        }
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
    let source = agent::source(s, &e).await;
    let pin = source.as_ref().ok().map(|src| access::pin(&p.owner, &e, src));
    // Info: (20270102 - Luphia) FR-ENV-06 Distinguish sizing an unconfigured pair from a matching, approved policy.
    let capacity_gib = source.as_ref().map(|src| src.policy_capacity(s, &e)).unwrap_or_default();
    // Info: (20270101 - Luphia) FR-ENV-06 管理員確認路徑與一般預檢權限分開，不釋出任何專案授權。
    let admin_only = matches!(s.backup_access, Access::Unconfigured) && me.role().is_admin() && me.1 == "web";
    let measure = async {
        if !admin_only {
            s.backup_access.permits(pin.as_deref(), true)?;
        }
        source.as_ref().map_err(|code| *code)?;
        let node = agent::measurement_node(s, &e).await?;
        let deployment = if admin_only { Some(access::deployment(s, &e).await?) } else { None };
        Ok::<_, &'static str>((node, deployment))
    }
    .await;
    let deployment = measure.as_ref().ok().and_then(|(_, id)| *id);
    let confirmed = deployment.zip(pin.as_deref()).map(|(id, p)| access::confirmation(id, p));
    let admin_preflight = admin_only.then(|| {
        json!({
            "project":p.name,"hostname":e.hostname,"node":measure.as_ref().ok().map(|(n, _)|n),
            "deployment_id":deployment,"deployed_at":e.deployed_at,"ready":confirmed.is_some()
        })
    });
    let measure = measure.map(|_| ());
    let (scope, target) = s.backup_access.scope(false);
    let scoped = async {
        s.backup_access.permits(pin.as_deref(), false)?;
        configuration(s).await?;
        Ok::<_, &'static str>(())
    }
    .await;
    let used = jobs::used(s, scope, false).await?;
    let readiness = async {
        scoped?;
        if used {
            return Err(access::USED);
        }
        if scope.is_some() {
            measure?;
        }
        let src = source.as_ref().map_err(|code| *code)?;
        agent::borg_plan(s, &e, src).await?;
        Ok(src)
    }
    .await;
    let issue = readiness.as_ref().err().copied();
    // Info: (20270101 - Luphia) FR-ENV-06 不因已用擷取額度而阻止對同一份資料的指定版本讀回。
    let can_verify = scoped.is_ok() && !jobs::used(s, scope, true).await? && agent::ready(s, &e).await.is_ok();
    let checkpoint_reader = can_verify && agent::can_checkpoint(s, &e).await.is_ok();
    let schedule: Option<(bool, i64, i64, i64)> = sqlx::query_as(
        "SELECT enabled,interval_hours,next_at,COALESCE(first_due,next_at) FROM backup_schedules WHERE project=? AND owner=? AND env=?",
    )
    .bind(id)
    .bind(&p.owner)
    .bind(&e.subdomain)
    .fetch_optional(&s.db)
    .await?;
    let (scheduled, interval_hours, next_at, first_due) = schedule.unwrap_or((false, 24, 0, 0));
    let enabled = scheduled && s.backup_access.platform();
    let summaries = sqlx::query_as::<_, Summary>(
        "SELECT * FROM backup_activity WHERE project=? AND owner=? AND env=? ORDER BY created_at DESC,sequence DESC LIMIT 20",
    )
    .bind(id)
    .bind(&p.owner)
    .bind(&e.subdomain)
    .fetch_all(&s.db)
    .await?
    .into_iter()
    .map(|row| {
        // Info: (20270102 - Luphia) FR-ENV-06 Same revision may be redeployed with a different set of volumes.
        let same = if let Some(pin) = access::admin_marker(row.access_pin.as_deref()) {
            Some(Some(pin) == confirmed.as_deref())
        } else if row.measurement && row.finished_at.is_some() {
            Some(source.as_ref().is_ok_and(|src| row.fingerprint.as_ref() == Some(&src.fingerprint)))
        } else {
            None
        };
        let mut summary = row.safe(s)?;
        if let Some(matches) = same {
            summary["same_deployment"] = json!(matches);
        }
        Ok(summary)
    })
    .collect::<ApiResult<Vec<_>>>()?;
    let points = sqlx::query_as::<_, Summary>(
        "SELECT r.* FROM backup_points j JOIN backup_activity r ON j.verification=r.id
         WHERE j.project=? AND j.owner=? AND j.env=? AND j.disposal='keep' AND r.available
         ORDER BY j.phase='verified' DESC,j.captured_at DESC,j.sequence DESC LIMIT 16",
    )
    .bind(id)
    .bind(&p.owner)
    .bind(&e.subdomain)
    .fetch_all(&s.db)
    .await?;
    // Info: (20270102 - Luphia) FR-ENV-06 Rechecks use the original sealed plan even if the live pair was replaced.
    let paired = source.as_ref().is_ok_and(|src| src.pair());
    let mut options = Vec::new();
    let mut large_ready = Vec::new();
    for cap in BackupCapacity::ALL {
        if paired || (checkpoint_reader && !cap.standard() && points.iter().any(|r| r.capacity_gib == u8::from(cap))) {
            let issue = agent::ready_at(s, &e, cap).await.err();
            if paired {
                options.push(json!({"gib":cap, "memory_bytes":cap.memory(), "issue":issue, "message":issue.map(reason)}));
            }
            if issue.is_none() {
                large_ready.push(u8::from(cap));
            }
        }
    }
    let points = points
        .into_iter()
        .map(|row| {
            let same = source.as_ref().is_ok_and(|src| row.fingerprint.as_ref() == Some(&src.fingerprint));
            let eligible = can_verify
                && (row.capacity_gib == 2 || large_ready.contains(&row.capacity_gib))
                && (row.checkpoint_pin.is_none() || checkpoint_reader)
                && row.node == e.node
                && row.access_pin.as_deref() == scope
                && row.target_pin.as_deref() == target;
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
        "capacity_gib":capacity_gib,"capacity_options":options,
        "admin_preflight":admin_preflight,"can_measure":!admin_only && measure.is_ok(),"measure_message":measure.err().map(reason),"can_schedule":s.backup_access.platform(),
        "source_pin":if me.role().is_admin(){pin}else{None},"schedule_paused":scheduled&&!enabled,
        "revision":e.running_commit,"volume_count":source.ok().map(|v|v.volumes.len()),"enabled":enabled,"interval_hours":interval_hours,"next_at":enabled.then_some(next_at),
        "keep":if s.backup_access.platform(){7}else{1},"overdue":overdue,"points":points,"checks":summaries,"latest":latest,"coverage":"named_volume_files"}))
}

/// Info: (20261231 - Luphia) FR-ENV-06 依擁有者、專案及 production 環境核對作業。
pub async fn details(s: &AppState, me: &CurrentUser, id: &str, job: &str) -> ApiResult<Value> {
    let p = projects::owned(s, me, id).await?;
    let e = deploy::production(s, id).await?.ok_or(ApiError::NotFound)?;
    sqlx::query_as::<_, Summary>("SELECT * FROM backup_activity WHERE project=? AND owner=? AND env=? AND id=?")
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
    start_job(s, me, id, origin, request, Operation::Archive).await
}

/// Info: (20270101 - Luphia) FR-ENV-06 預檢沿用近期登入與部署權，不設定目的地。
pub async fn preflight(s: &AppState, me: &CurrentUser, id: &str, request: Request) -> ApiResult<Value> {
    start_job(s, me, id, None, request, Operation::Measure).await
}

/// Info: (20270101 - Luphia) FR-ENV-06 管理員只確認網站列出的完整版本與來源指紋。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdminPreflight {
    request_id: uuid::Uuid,
    deployment_id: uuid::Uuid,
    revision: String,
    source_pin: String,
}

pub(crate) async fn admin_preflight(s: &AppState, me: &CurrentUser, id: &str, input: AdminPreflight) -> ApiResult<Value> {
    me.require_admin()?;
    if me.1 != "web" {
        return Err(ApiError::Forbidden);
    }
    if !matches!(s.backup_access, Access::Unconfigured) {
        return Err(conflict(access::DENIED));
    }
    if input.revision.len() != 40
        || !input.revision.bytes().all(|b| b.is_ascii_hexdigit())
        || input.source_pin.len() != 64
        || !input.source_pin.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ApiError::BadRequest("請重新整理後核對完整版本和來源指紋。".into()));
    }
    let request = Request {
        request_id: input.request_id.to_string(),
        revision: Some(input.revision),
    };
    let confirmed = access::confirmation(input.deployment_id, &input.source_pin);
    start_job(s, me, id, None, request, Operation::AdminMeasure(&confirmed)).await
}

#[derive(sqlx::FromRow)]
struct Previous {
    id: String,
    origin: Option<String>,
    revision: String,
    env: String,
    measurement: bool,
    access_pin: Option<String>,
    actor: String,
}

async fn start_job(
    s: &AppState,
    me: &CurrentUser,
    id: &str,
    origin: Option<&str>,
    request: Request,
    operation: Operation<'_>,
) -> ApiResult<Value> {
    let measurement = operation.measurement();
    let p = projects::owned(s, me, id).await?;
    if origin.is_some() == request.revision.is_some() || uuid::Uuid::parse_str(&request.request_id).is_err() {
        return Err(ApiError::BadRequest("請提供作業識別與正確的版本。".into()));
    }
    let previous = sqlx::query_as::<_, Previous>(
        "SELECT id,origin,revision,env,measurement,access_pin,actor FROM backup_jobs WHERE project=? AND owner=? AND request_id=?",
    )
    .bind(id)
    .bind(&p.owner)
    .bind(&request.request_id)
    .fetch_optional(&s.db)
    .await?;
    let e = deploy::production(s, id).await?.ok_or(ApiError::NotFound)?;
    if let Some(job) = previous {
        let confirmed = access::admin_marker(job.access_pin.as_deref());
        let same_use = match operation {
            Operation::AdminMeasure(pin) => confirmed == Some(pin) && job.actor == me.0.account,
            _ => confirmed.is_none(),
        };
        if !same_use
            || job.measurement != measurement
            || job.env != e.subdomain
            || job.origin.as_deref() != origin
            || request.revision.as_ref().is_some_and(|r| r != &job.revision)
        {
            return Err(ApiError::Conflict("同一作業識別不可變更備份範圍。".into()));
        }
        return details(s, me, id, &job.id).await;
    }
    if request.revision.is_some() && request.revision != e.running_commit {
        return Err(conflict("NOT_STABLE"));
    }
    if !matches!(operation, Operation::AdminMeasure(_)) {
        access::authorize(s, &p.owner, &e, measurement).await.map_err(conflict)?;
    }
    if !measurement {
        configuration(s).await.map_err(conflict)?;
    }
    if origin.is_some() {
        agent::ready(s, &e).await.map_err(conflict)?;
    } else {
        agent::source(s, &e).await.map_err(conflict)?;
        if measurement || !s.backup_access.platform() {
            agent::measurement_node(s, &e).await.map_err(conflict)?;
        }
    }
    let job = jobs::reserve(s, &p.owner, &e, &me.0.account, &request.request_id, origin, operation).await?;
    details(s, me, id, &job).await
}
