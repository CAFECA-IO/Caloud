//! Info: (20261219 - Luphia) 最小部署流程（FR-ENV-12，[ADR 0018](../../../../docs/adr/0018-minimal-deploy.md)）：
//! Info: (20261219 - Luphia) 確認後部署到 production 環境、回報階段與 log、健康檢查後開放網址。
//!
//! Info: (20261219 - Luphia) - 每個專案一個 production 環境：8 碼子網域，之後固定不變；
//! Info: (20261219 - Luphia) - 部署的 compose 是確認的版本；最新解析的 compose 與確認時相同，就部署最新的 commit，
//! Info: (20261219 - Luphia)   否則部署確認時的 commit，並提示「設定有變動，請重新確認」；
//! Info: (20261219 - Luphia) - 私有儲存庫附 installation token（只在 `Deploy` 訊息中）。
use super::environments::{self as envs, Environment};
use super::projects::owned;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_analyzer::Analysis;
use caloud_core::agent::{EnvSource, EnvSpec, PlatformVar, ServerMsg};
use caloud_core::db::{audit, HttpMode};
use caloud_core::model::{AnalysisRow, Project};
use caloud_core::now;
use caloud_core::subdomain::EnvKind;
use caloud_orchestrator::{validate_with, Policy};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Info: (20261219 - Luphia) 專案頁顯示的 log 行數
pub(crate) const SHOW_LOGS: i64 = 300;

pub(crate) async fn bound_tpm(s: &AppState, id: &str) -> ApiResult<bool> {
    let yaml: String = sqlx::query_scalar("SELECT compose FROM environments WHERE subdomain=?")
        .bind(id)
        .fetch_one(&s.db)
        .await?;
    caloud_orchestrator::policy::requires_tpm(&yaml).map_err(|e| conflict(e.to_string()))
}

// Info: (20261229 - Luphia) FR-OPS-45
fn pinned_runner(value: &serde_yaml::Value, role: &str, existing: Option<&str>) -> ApiResult<String> {
    if !caloud_core::model::Role::parse(role).is_some_and(|r| r.is_admin()) {
        return Err(conflict("僅管理者專案可指定 TPM 節點。"));
    }
    let id = value
        .as_str()
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
        .ok_or_else(|| conflict("TPM 節點須為 UUID。"))?
        .to_string();
    if existing.is_some_and(|old| old != id) {
        return Err(conflict("指定節點與原 TPM 節點不符。"));
    }
    Ok(id)
}

// Info: (20261229 - Luphia) FR-OPS-47 共用發布和驗證的節點約束，不授予容器任何額外權限。
pub(crate) async fn required_runner(s: &AppState, p: &Project, compose: &str, existing: Option<&str>) -> ApiResult<Option<String>> {
    let mut doc: serde_yaml::Value = serde_yaml::from_str(compose).map_err(|e| conflict(e.to_string()))?;
    doc.apply_merge().map_err(|e| conflict(e.to_string()))?;
    let Some(value) = doc.get("x-caloud-runner") else { return Ok(None) };
    let role: String = sqlx::query_scalar("SELECT role FROM users WHERE account=?")
        .bind(&p.owner)
        .fetch_one(&s.db)
        .await?;
    pinned_runner(value, &role, existing).map(Some)
}

#[test]
fn pin_rejects_replacement() {
    let id = "f713fb29-eec9-4b12-8d4d-fb14051cec11";
    let v = serde_yaml::Value::String(id.into());
    assert!(pinned_runner(&v, "admin", Some("other")).is_err());
    assert!(pinned_runner(&v, "member", None).is_err());
    assert_eq!(pinned_runner(&v, "admin", Some(id)).unwrap(), id);
}

fn conflict(m: impl Into<String>) -> ApiError {
    ApiError::Conflict(m.into())
}

async fn analysis(s: &AppState, id: &str) -> ApiResult<Option<AnalysisRow>> {
    Ok(sqlx::query_as("SELECT * FROM analyses WHERE id = ?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?)
}

async fn latest(s: &AppState, project: &str) -> ApiResult<Option<AnalysisRow>> {
    Ok(
        sqlx::query_as("SELECT * FROM analyses WHERE project = ? ORDER BY created_at DESC, rowid DESC LIMIT 1")
            .bind(project)
            .fetch_optional(&s.db)
            .await?,
    )
}

fn parse(a: &AnalysisRow) -> ApiResult<Analysis> {
    serde_json::from_str(&a.result).map_err(|e| ApiError::Internal(e.into()))
}

/// Info: (20261219 - Luphia) 要部署（或驗證）的內容
#[derive(Clone)]
pub(crate) struct Target {
    pub compose: String,
    pub compose_dir: String,
    pub public_service: String,
    pub public_port: i64,
    pub commit: String,
    /// Info: (20261219 - Luphia) 最新解析的設定與確認時不同
    pub pending_changes: bool,
    /// Info: (20261219 - Luphia) 確認的解析 ID（ADR 0020）
    pub analysis: String,
    /// Info: (20261219 - Luphia) 設定指紋（部署關卡與自動部署比對，ADR 0024）
    pub settings: String,
    /// Info: (20261219 - Luphia) 驗證計畫（ADR 0020）
    pub verify: caloud_analyzer::VerifyPlan,
    /// Info: (20261219 - Luphia) GPU 服務的顯示記憶體需求（ADR 0022、ADR 0047）；空＝沒有 GPU 服務
    pub gpu: Vec<caloud_core::placement::GpuNeed>,
    /// Info: (20261219 - Luphia) 各服務的資源上限與排程預留量（ADR 0025）
    pub limits: Vec<caloud_core::agent::ServiceLimit>,
    pub need: caloud_core::placement::Resources,
    /// Info: (20261219 - Luphia) 帶資料遷移（ADR 0049）：compose 已改用搬過來的建置映像，不取得原始碼、不建置、不跑發布前任務
    pub migrate: bool,
    /// Info: (20261219 - Luphia) 同上：原本從儲存庫建置的服務（注入變數用）
    pub prebuilt: Vec<String>,
    /// Info: (20261219 - Luphia) 擁有者已確認遷移（FR-ENV-24，ADR 0053）：原節點放不下、volume 合計 1 GB 以上時才需要
    pub confirm_migration: bool,
    /// Info: (20261219 - Luphia) 這次部署接在自動遷移之後（FR-ENV-24）：新節點仍放不下時回錯誤，不再遷移
    pub migrated: bool,
}

/// Info: (20261219 - Luphia) 設定指紋（ADR 0024）：有效 compose（編輯過的優先）、compose 目錄、對外服務。
/// Info: (20261226 - Luphia) FR-CI-10 設定指紋包含驗證版本與完整計畫。
pub(crate) fn settings_key(a: &AnalysisRow) -> Option<String> {
    let r: Analysis = serde_json::from_str(&a.result).ok()?;
    let compose = a.compose.clone().or(r.compose)?;
    let plan = serde_json::to_string(&r.verify).ok()?;
    let raw = format!(
        "{compose}\0{}\0{}\0{}\0{plan}",
        r.compose_dir,
        a.public_service.as_deref().unwrap_or_default(),
        r.verify_revision
    );
    Some(hex::encode(
        &ring::digest::digest(&ring::digest::SHA256, raw.as_bytes()).as_ref()[..16],
    ))
}

/// Info: (20261219 - Luphia) 改動一筆解析的確認內容前，先把引用它、還沒有記錄設定指紋的驗證固定下來（ADR 0024）
pub(crate) async fn freeze_settings(s: &AppState, a: &AnalysisRow) -> ApiResult<()> {
    if let Some(key) = settings_key(a) {
        sqlx::query("UPDATE verifications SET settings = ? WHERE analysis = ? AND settings IS NULL")
            .bind(key)
            .bind(&a.id)
            .execute(&s.db)
            .await?;
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 確認的解析
pub(crate) async fn confirmed(s: &AppState, p: &Project) -> ApiResult<AnalysisRow> {
    let cid = p
        .confirmed_analysis
        .as_deref()
        .ok_or_else(|| conflict("請先確認解析結果再部署。"))?;
    analysis(s, cid).await?.ok_or_else(|| conflict("請先確認解析結果再部署。"))
}

// Info: (20261226 - Luphia) FR-CI-10 舊解析或錯誤的明示設定不可開啟新驗證。
pub(crate) fn check_plan(a: &Analysis) -> ApiResult<()> {
    if a.verify_revision != 1 {
        return Err(conflict("驗證規則已更新，請重新解析儲存庫。"));
    }
    if let Some(f) = a
        .findings
        .iter()
        .find(|f| f.key == "verify_file" && f.confidence == caloud_analyzer::Confidence::Low)
    {
        return Err(conflict(f.message.clone()));
    }
    Ok(())
}

pub(crate) async fn target(s: &AppState, p: &Project) -> ApiResult<Target> {
    let c = confirmed(s, p).await?;
    check_plan(&parse(&c)?)?;
    let pending_changes = p.status != "confirmed" || latest(s, &p.id).await?.is_some_and(|l| l.id != c.id);
    let commit = c.commit_sha.clone();
    target_for(p, &c, commit, pending_changes)
}

/// Info: (20261219 - Luphia) 確認的有效 compose（通過平臺政策）；沒有確認時為 None
pub(crate) async fn confirmed_compose(s: &AppState, p: &Project) -> ApiResult<Option<caloud_orchestrator::ValidatedCompose>> {
    let Some(cid) = p.confirmed_analysis.as_deref() else {
        return Ok(None);
    };
    let Some(c) = analysis(s, cid).await? else { return Ok(None) };
    let ca = parse(&c)?;
    let depth = ca.compose_dir.split('/').filter(|x| !x.is_empty()).count();
    Ok(c.compose
        .clone()
        .or(ca.compose)
        .and_then(|y| validate_with(&y, Policy::platform(depth)).ok()))
}

/// Info: (20261219 - Luphia) 以一筆（已確認的）解析與指定 commit 組成部署內容（ADR 0024：部署指定版本）
pub(crate) fn target_for(p: &Project, c: &AnalysisRow, commit: String, pending_changes: bool) -> ApiResult<Target> {
    let ca = parse(c)?;
    let compose = c
        .compose
        .clone()
        .or_else(|| ca.compose.clone())
        .ok_or_else(|| conflict("確認的解析沒有 compose。"))?;
    let public_service = c.public_service.clone().ok_or_else(|| conflict("請先選擇對外服務並確認。"))?;
    let depth = ca.compose_dir.split('/').filter(|x| !x.is_empty()).count();
    let v = validate_with(&compose, Policy::platform(depth)).map_err(|e| conflict(e.to_string()))?;
    if ca.verify.release.iter().any(|task| !v.services.contains(&task.service)) {
        return Err(conflict("發布前任務指定的服務不存在，請檢查 compose。"));
    }
    // Info: (20261231 - Luphia) FR-ENV-26 交接前不能用發布任務另起同一個背景服務。
    let followers =
        caloud_orchestrator::handoff::followers(&v, &super::strategy::built_services(&v.doc), &public_service).map_err(conflict)?;
    if caloud_orchestrator::handoff::single_writer(&v, &super::strategy::built_services(&v.doc), &public_service)
        .map_err(conflict)?
        .is_some()
        && !ca.verify.release.is_empty()
    {
        return Err(conflict("單一寫入者交接不允許發布前任務。"));
    }
    if ca.verify.release.iter().any(|task| followers.contains(&task.service)) {
        return Err(conflict("交接背景服務不能執行發布前任務"));
    }
    let singletons = caloud_orchestrator::sandbox::singletons(&v, &public_service).map_err(conflict)?;
    if ca.verify.release.iter().any(|task| singletons.contains(&task.service)) {
        return Err(conflict("GPU 單例不能執行發布前任務"));
    }
    let public_port = ca
        .services
        .iter()
        .find(|x| x.name == public_service)
        .and_then(|x| x.port)
        .ok_or_else(|| {
            conflict(format!(
                "對外服務 `{public_service}` 沒有偵測到連接埠，請在 compose 加上 expose 後重新解析。"
            ))
        })?;
    // Info: (20261219 - Luphia) ADR 0025：依專案上限決定各服務資源
    let resolved = super::limits::resolve(&v, p.memory_limit_mb, p.cpu_limit).map_err(conflict)?;
    Ok(Target {
        need: super::limits::need(&resolved),
        limits: resolved.into_iter().map(|r| r.limit).collect(),
        analysis: c.id.clone(),
        settings: settings_key(c).unwrap_or_default(),
        verify: ca.verify.clone(),
        compose,
        compose_dir: ca.compose_dir,
        public_service,
        public_port: i64::from(public_port),
        gpu: super::gpu::needs(&v).map_err(conflict)?,
        commit,
        pending_changes,
        migrate: false,
        prebuilt: vec![],
        confirm_migration: false,
        migrated: false,
    })
}

pub(crate) async fn production(s: &AppState, project: &str) -> ApiResult<Option<Environment>> {
    env_of(s, project, EnvKind::Production).await
}

/// Info: (20261219 - Luphia) 專案某種環境（production／staging，ADR 0032）
pub(crate) async fn env_of(s: &AppState, project: &str, kind: EnvKind) -> ApiResult<Option<Environment>> {
    let sub: Option<String> = sqlx::query_scalar("SELECT subdomain FROM environments WHERE project = ? AND kind = ?")
        .bind(project)
        .bind(kind.as_str())
        .fetch_optional(&s.db)
        .await?;
    match sub {
        Some(x) => Ok(Some(envs::get(s, &x).await?)),
        None => Ok(None),
    }
}

/// Info: (20261219 - Luphia) 超過這個時間沒有進展，視為中斷（agent 重啟等），可以重新部署
const STALE_SECS: i64 = 40 * 60;

/// Info: (20261219 - Luphia) 部署進行中：在某個階段、尚未失敗且仍有進展
pub(crate) fn in_progress(e: &Environment) -> bool {
    e.error.is_none()
        && now() - e.updated_at < STALE_SECS
        && e.status != "failed"
        && matches!(e.stage.as_deref(), Some("fetch" | "build" | "release" | "start" | "health"))
}

/// Info: (20261219 - Luphia) 專案已暫停或恢復中（ADR 0026）
pub(crate) fn paused(e: &Environment) -> bool {
    matches!(e.status.as_str(), "paused" | "resuming")
}

const PAUSED: &str = "專案已暫停，請先恢復。";

/// Info: (20261219 - Luphia) 暫停中的專案不能部署（ADR 0026）
pub(crate) async fn ensure_not_paused(s: &AppState, project: &str) -> ApiResult<()> {
    match production(s, project).await? {
        Some(e) if paused(&e) => Err(conflict(PAUSED)),
        _ => Ok(()),
    }
}

/// Info: (20261219 - Luphia) `POST /api/projects/{id}/pause`（ADR 0026）：停止容器，保留 volume、子網域與預留量
pub async fn pause(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Value> {
    let p = owned(s, me, id).await?;
    let e = production(s, &p.id).await?.ok_or_else(|| conflict("專案還沒有部署。"))?;
    if e.status != "running" || in_progress(&e) {
        return Err(conflict(if paused(&e) {
            "專案已經暫停。"
        } else {
            "只有運作中、沒有部署進行中的專案可以暫停。"
        }));
    }
    if !s.agents.is_connected(&e.node) {
        return Err(conflict("環境所在的 Runner 節點離線，請稍後再試。"));
    }
    let changed = sqlx::query(
        "UPDATE environments SET status = 'paused', error = NULL, updated_at = ? WHERE subdomain = ? AND status = 'running'
        AND writer_previous IS NULL AND writer_hold IS NULL
        AND NOT EXISTS(SELECT 1 FROM backup_jobs WHERE env=environments.subdomain AND finished_at IS NULL)",
    )
    .bind(now())
    .bind(&e.subdomain)
    .execute(&s.db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(conflict("環境已變更或正在備份。"));
    }
    envs::reload_routes(s).await;
    s.agents.send(
        &e.node,
        ServerMsg::Stop {
            env_id: e.subdomain.clone(),
        },
    );
    audit(
        &s.db,
        Some(&me.0.account),
        "project_pause",
        Some(id),
        me.audit_detail(Some(&e.hostname)).as_deref(),
    )
    .await;
    Ok(deployment(s, &p).await?.unwrap_or(Value::Null))
}

/// Info: (20261219 - Luphia) `POST /api/projects/{id}/resume`（ADR 0026）：以原容器啟動
pub async fn resume(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Value> {
    let p = owned(s, me, id).await?;
    let e = production(s, &p.id).await?.ok_or_else(|| conflict("專案還沒有部署。"))?;
    if e.status != "paused" {
        return Err(conflict("專案沒有暫停。"));
    }
    if !s.agents.is_connected(&e.node) {
        return Err(conflict("環境所在的 Runner 節點離線，請稍後再試。"));
    }
    sqlx::query("UPDATE environments SET status = 'resuming', error = NULL, updated_at = ? WHERE subdomain = ? AND status = 'paused'")
        .bind(now())
        .bind(&e.subdomain)
        .execute(&s.db)
        .await?;
    s.agents.send(
        &e.node,
        ServerMsg::Start {
            env_id: e.subdomain.clone(),
        },
    );
    audit(
        &s.db,
        Some(&me.0.account),
        "project_resume",
        Some(id),
        me.audit_detail(Some(&e.hostname)).as_deref(),
    )
    .await;
    Ok(deployment(s, &p).await?.unwrap_or(Value::Null))
}

/// Info: (20261219 - Luphia) 平臺變數（ADR 0023）：App 可讀的版本資訊
/// Info: (20261219 - Luphia) `host`：環境的主要主機名稱（ADR 0045）
pub(crate) fn platform_vars(commit: &str, branch: &str, kind: &str, host: &str) -> Vec<PlatformVar> {
    let at = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    [
        ("CALOUD_COMMIT", commit.to_string()),
        ("CALOUD_COMMIT_SHORT", commit.chars().take(7).collect()),
        ("CALOUD_BRANCH", branch.to_string()),
        ("CALOUD_ENV", kind.to_string()),
        ("CALOUD_DEPLOYED_AT", at),
        ("CALOUD_HOST", host.to_string()),
        ("CALOUD_ORIGIN", format!("https://{host}")),
    ]
    .into_iter()
    .map(|(n, v)| PlatformVar { name: n.into(), value: v })
    .collect()
}

/// Info: (20261219 - Luphia) 平臺映像 `caloud-env/<env>/<service>:<commit 前 12 碼>` 的 commit；現成映像為 None
pub(crate) fn image_commit(image: &str) -> Option<String> {
    let rest = image.strip_prefix("caloud-env/")?;
    let (_, tag) = rest.rsplit_once(':')?;
    (!tag.is_empty() && tag.len() <= 40 && tag.bytes().all(|b| b.is_ascii_hexdigit())).then(|| tag.to_string())
}

/// Info: (20261219 - Luphia) `POST /api/projects/{id}/deploy` 的選項
#[derive(Debug, Default, serde::Deserialize)]
pub struct DeployInput {
    /// Info: (20261219 - Luphia) admin+：略過驗證（ADR 0020）
    #[serde(default)]
    pub force: bool,
    /// Info: (20261219 - Luphia) 部署指定版本（ADR 0024）：已通過驗證或曾成功上線的 commit
    #[serde(default)]
    pub commit: Option<String>,
    /// Info: (20261219 - Luphia) 原節點放不下、需要遷移時的確認（FR-ENV-24，ADR 0053）
    #[serde(default)]
    pub confirm_migration: bool,
}

/// Info: (20261219 - Luphia) 指定版本使用的設定（ADR 0024）：最近一次通過驗證所用的解析；沒有時用曾成功部署時的解析。
/// Info: (20261219 - Luphia) 回傳（解析、是否為回到舊版）
pub(crate) async fn analysis_for_commit(s: &AppState, project: &str, commit: &str) -> ApiResult<(AnalysisRow, bool)> {
    let verified: Option<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT analysis, settings, status FROM verifications WHERE project = ? AND commit_sha = ? AND trigger != 'pr' \
         ORDER BY created_at DESC, rowid DESC LIMIT 1",
    )
    .bind(project)
    .bind(commit)
    .fetch_optional(&s.db)
    .await?;
    if let Some((a, Some(key), status)) = verified {
        if let Some(row) = analysis(s, &a).await? {
            if status == "passed" && settings_key(&row).as_ref() == Some(&key) && check_plan(&parse(&row)?).is_ok() {
                return Ok((row, false));
            }
        }
    }
    let deployed: Option<String> = sqlx::query_scalar(
        "SELECT analysis FROM deployments WHERE project = ? AND commit_sha = ? AND status = 'success' AND analysis IS NOT NULL \
         ORDER BY created_at DESC, rowid DESC LIMIT 1",
    )
    .bind(project)
    .bind(commit)
    .fetch_optional(&s.db)
    .await?;
    if let Some(a) = deployed {
        if let Some(row) = analysis(s, &a).await? {
            return Ok((row, true));
        }
    }
    Err(conflict("這個版本沒有通過驗證，也沒有成功上線過，不能直接部署。"))
}

/// Info: (20261219 - Luphia) `POST /api/projects/{id}/deploy`：目標 commit 未通過驗證時先驗證（ADR 0020）；
/// Info: (20261219 - Luphia) 帶 `commit` 時部署指定版本（ADR 0024）
pub async fn deploy(s: &AppState, me: &CurrentUser, id: &str, input: DeployInput) -> ApiResult<Value> {
    let p = owned(s, me, id).await?;
    ensure_not_paused(s, &p.id).await?;
    // Info: (20261229 - Luphia) M9-43：確認的解析是舊版分析器產生的 → 先自動重新解析（指定舊版本時用當時的解析，不重跑）
    let p = if input.commit.is_none() {
        super::projects::refresh_stale(s, &p).await?
    } else {
        p
    };
    if let Some(commit) = input.commit.as_deref() {
        if input.force {
            return Err(ApiError::BadRequest("指定版本時不能同時強制部署。".into()));
        }
        if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ApiError::BadRequest("commit 需為 40 碼的 sha。".into()));
        }
        let (row, rollback) = analysis_for_commit(s, &p.id, commit).await?;
        let mut t = target_for(&p, &row, commit.to_string(), false)?;
        t.confirm_migration = input.confirm_migration;
        let env = start_target(s, &p, t, "manual", Some(&me.0.account)).await?;
        let detail = format!(
            "{} {}{}",
            env.hostname,
            &commit[..12],
            if rollback { " rollback" } else { " pinned" }
        );
        audit(
            &s.db,
            Some(&me.0.account),
            "project_deploy",
            Some(id),
            me.audit_detail(Some(&detail)).as_deref(),
        )
        .await;
        return Ok(deployment(s, &p).await?.unwrap_or(Value::Null));
    }
    let mut t = target(s, &p).await?;
    if t.pending_changes {
        return Err(conflict("請先確認最新解析設定。"));
    }
    if input.force {
        me.require_admin()?;
    } else {
        if !super::verify::passed(s, &p.id, &t.commit, &t.settings).await? {
            let v = super::verify::start(
                s,
                &p,
                "deploy",
                true,
                false,
                Some(&me.0.account),
                &me.audit_detail(None).unwrap_or_default(),
                None,
            )
            .await?;
            return Ok(json!({ "verification": v }));
        }
    }
    t.confirm_migration = input.confirm_migration;
    let env = start_target(s, &p, t, if input.force { "forced" } else { "manual" }, Some(&me.0.account)).await?;
    let detail = format!(
        "{} {}{}",
        env.hostname,
        env.commit_sha.as_deref().unwrap_or_default().chars().take(12).collect::<String>(),
        if input.force { " forced" } else { "" }
    );
    audit(
        &s.db,
        Some(&me.0.account),
        "project_deploy",
        Some(id),
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    Ok(deployment(s, &p).await?.unwrap_or(Value::Null))
}

/// Info: (20261219 - Luphia) 驗證通過後部署（`deploy_after`，ADR 0020）：部署通過驗證的那個 commit；`by` 為觸發驗證的人
pub(crate) async fn deploy_verified(s: &AppState, p: &Project, commit: &str, via: &str, by: Option<&str>) -> ApiResult<()> {
    let trigger = if via == "github" { "push" } else { "manual" };
    let t = target(s, p).await?;
    if t.pending_changes || t.commit != commit || !super::verify::passed(s, &p.id, commit, &t.settings).await? {
        return Err(conflict("目標或驗證狀態已變更，請重新驗證。"));
    }
    let env = start_target(s, p, t, trigger, by).await?;
    audit(
        &s.db,
        None,
        "project_deploy",
        Some(&p.id),
        Some(&format!(
            "via={via}; {} {} verified",
            env.hostname,
            env.commit_sha.as_deref().unwrap_or_default().chars().take(12).collect::<String>()
        )),
    )
    .await;
    Ok(())
}

/// Info: (20261219 - Luphia) GitHub push 後：驗證；已部署且設定未變動時，通過後自動重新部署（ADR 0020）
pub(crate) async fn verify_after_push(s: &AppState, project: &str) {
    let Ok(p) = sqlx::query_as::<_, Project>("SELECT * FROM projects WHERE id = ?")
        .bind(project)
        .fetch_one(&s.db)
        .await
    else {
        return;
    };
    if p.confirmed_analysis.is_none() {
        return;
    }
    // Info: (20261219 - Luphia) ADR 0026：暫停中只驗證，不自動部署
    let deployed = matches!(production(s, project).await, Ok(Some(e)) if e.running_commit.is_some() && !paused(&e));
    let unchanged = matches!(target(s, &p).await, Ok(t) if !t.pending_changes);
    if let Err(e) = super::verify::start(s, &p, "push", deployed && unchanged, false, None, "via=github", None).await {
        tracing::warn!(%project, error = %e, "verification after push skipped");
    }
}

/// Info: (20261220 - Luphia) FR-CI-09 由可信資料產生範圍，移交帳戶後不沿用舊快取。
pub(crate) fn build_scope(p: &Project, run: Option<String>) -> caloud_core::agent::BuildCache {
    let key = format!("{}\0{}\0{}", p.owner, p.id, p.repo_url);
    let scope = hex::encode(ring::digest::digest(&ring::digest::SHA256, key.as_bytes()));
    caloud_core::agent::BuildCache { scope, run }
}

/// Info: (20261219 - Luphia) 以指定的部署內容開始部署；`trigger`：`manual`、`forced`、`push` 等（ADR 0023 部署紀錄）
pub(crate) async fn start_target(s: &AppState, p: &Project, t: Target, trigger: &str, by: Option<&str>) -> ApiResult<Environment> {
    start_target_kind(s, p, t, trigger, by, EnvKind::Production).await
}

/// Info: (20261219 - Luphia) 同 [`start_target`]，指定環境種類（staging，ADR 0032）
pub(crate) async fn start_target_kind(
    s: &AppState,
    p: &Project,
    t: Target,
    trigger: &str,
    by: Option<&str>,
    kind: EnvKind,
) -> ApiResult<Environment> {
    let staging = kind == EnvKind::Staging;
    // Info: (20261228 - Luphia) FR-OPS-41
    let tpm = caloud_orchestrator::policy::requires_tpm(&t.compose).map_err(|e| conflict(e.to_string()))?;
    if tpm && (kind != EnvKind::Production || t.migrate || !t.verify.release.is_empty()) {
        return Err(conflict("TPM 僅允許正式環境且不得執行遷移或發布前任務。"));
    }
    // Info: (20261220 - Luphia) FR-CI-09 只有同設定、同提交的分支驗證可授權晉升。
    let approved: Option<(String, String)> = if trigger == "forced" || t.migrate {
        None
    } else {
        sqlx::query_as(
            "SELECT id,node FROM verifications WHERE project=? AND commit_sha=? AND settings=?
         AND node IS NOT NULL AND trigger!='pr' AND pr_number IS NULL AND status='passed' ORDER BY finished_at DESC,rowid DESC LIMIT 1",
        )
        .bind(&p.id)
        .bind(&t.commit)
        .bind(&t.settings)
        .fetch_optional(&s.db)
        .await?
    };
    // Info: (20261219 - Luphia) ADR 0021：建置分鐘上限與建置資源
    super::build::check_quota(s, &p.owner).await?;
    let build = super::build::limits(s).await?;
    // Info: (20261219 - Luphia) ADR 0045：部署前先依主要網址改寫用戶變數（改寫算在這次部署的版本內）
    if let Some(e) = env_of(s, &p.id, kind).await? {
        super::backup::ensure_idle(s, &e.subdomain).await?;
        super::slot::ensure_idle(&s.db, &e.subdomain).await?;
        super::primary::sync(s, &e.subdomain).await?;
    }
    // Info: (20261219 - Luphia) ADR 0019：秘密變數（先讀版本，產生資料庫密碼不算變更）
    let vars_rev = super::vars::rev(s, &p.id).await?;
    let vars = super::vars::for_deploy(s, &p.id, kind.as_str(), &t.compose).await?;
    let need = t.need;
    let ts = now();
    let mut existing = env_of(s, &p.id, kind).await?;
    // Info: (20270101 - Luphia) FR-ENV-26 指定寫入者後不可自動搬移或降級為先停後啟。
    let doc = validate_with(
        &t.compose,
        Policy::platform(t.compose_dir.split('/').filter(|x| !x.is_empty()).count()),
    )
    .map_err(|e| conflict(e.to_string()))?;
    let built = super::strategy::built_services(&doc.doc);
    let writer = !staging
        && existing.is_some()
        && caloud_orchestrator::handoff::single_writer(&doc, &built, &t.public_service)
            .map_err(conflict)?
            .is_some();
    if !staging && trigger == "push" && !writer {
        if let Some(e) = &existing {
            if super::writer::enabled(s, &e.subdomain)
                .await
                .map_err(|_| conflict("無法核對原寫入者，保留原版。"))?
            {
                return Err(conflict("原站啟用了單一寫入者，請先恢復相關交接設定。"));
            }
        }
    }
    if writer
        && (tpm
            || t.migrate
            || trigger == "migrate"
            || !t.verify.release.is_empty()
            || existing.as_ref().is_some_and(|e| !s.agents.is_connected(&e.node)))
    {
        return Err(conflict("禁止搬移、交接前任務或在原節點離線時換版。"));
    }
    // Info: (20261229 - Luphia) FR-OPS-45
    let required = required_runner(s, p, &t.compose, existing.as_ref().map(|e| e.node.as_str())).await?;
    let mut moved: Option<String> = None;
    // Info: (20261219 - Luphia) ADR 0035：原節點已離線或移除時，改在其他節點重建（子網域不變）
    if let Some(e) = &existing {
        if bound_tpm(s, &e.subdomain).await? && !tpm {
            return Err(conflict("已綁定 TPM，不可取消封存要求。"));
        }
        if tpm
            && (!s.agents.is_connected(&e.node)
                || !super::admin::get_node(s, &e.node)
                    .await?
                    .specs
                    .capabilities
                    .iter()
                    .any(|v| v == caloud_core::agent::CAP_TPM))
        {
            return Err(conflict("原 TPM 節點無法使用，已阻止異機啟動。"));
        }
        if !s.agents.is_connected(&e.node) && !in_progress(e) && e.status != "destroying" {
            let st: Option<String> = sqlx::query_scalar("SELECT status FROM nodes WHERE id = ?")
                .bind(&e.node)
                .fetch_optional(&s.db)
                .await?;
            if st.as_deref().is_none_or(|x| x == "offline") {
                let (env, line) = relocate(s, e, t.need, &t.gpu, by).await?;
                existing = Some(env);
                moved = Some(line);
            }
        }
    }
    // Info: (20261219 - Luphia) ADR 0031：藍綠或先停後啟；staging 一律先停後啟（ADR 0032）
    let strat = if tpm {
        super::strategy::Strategy {
            mode: caloud_core::agent::STRATEGY_RECREATE,
            reasons: vec!["TPM 單一執行個體".into()],
        }
    } else if staging {
        super::strategy::Strategy {
            mode: caloud_core::agent::STRATEGY_RECREATE,
            reasons: vec!["staging 一律先停後啟".into()],
        }
    } else {
        super::strategy::decide(s, p, existing.as_ref(), &t).await?
    };
    // Info: (20261231 - Luphia) FR-ENV-25 Never silently take a live site offline on push.
    let continuous = !staging
        && trigger == "push"
        && p.deploy_strategy != caloud_core::agent::STRATEGY_RECREATE
        && existing
            .as_ref()
            .is_some_and(|e| e.status == "running" && e.running_commit.is_some());
    // Info: (20270102 - Luphia) FR-OPS-51 舊版無回收回執時，TPM 主機不得開始並行換版。
    let (switch_ack, track_cleanup) = if strat.mode == caloud_core::agent::STRATEGY_BLUE_GREEN {
        use caloud_core::agent::{CAP_HTTP_SWITCH, CAP_SLOT_CLEANUP, CAP_TPM};
        let node = &existing.as_ref().ok_or_else(|| conflict("找不到原環境"))?.node;
        let caps = super::admin::get_node(s, node).await?.specs.capabilities;
        let supports = |name: &str| caps.iter().any(|c| c == name);
        let ack = supports(CAP_HTTP_SWITCH);
        let track = ack && supports(CAP_SLOT_CLEANUP) && !writer;
        if !writer && !track && (supports(CAP_TPM) || envs::capacity(s, node).await?.pinned) {
            return Err(conflict("請先升級 TPM 主機的 Runner，以確認平行換版的槽位已清除。已保留線上版本。"));
        }
        (ack, track)
    } else {
        (false, false)
    };
    if continuous || writer {
        if let Some(reason) = strat.reason_text() {
            return Err(conflict(format!(
                "保留線上版本，無法無中斷換版：{reason}。請排除原因或安排手動部署。"
            )));
        }
        if !switch_ack {
            return Err(conflict("請先升級 Runner 以支援 HTTP 就緒與切換確認，已保留線上版本。"));
        }
        if existing
            .as_ref()
            .is_some_and(|e| e.public_service != t.public_service || e.public_port != t.public_port)
        {
            return Err(conflict("入口服務或連接埠變更，已保留線上版本，請安排手動部署。"));
        }
    }
    // Info: (20261219 - Luphia) ADR 0018 §3：installation token 只在 Deploy 訊息中
    let auth_header = match p.installation_id {
        Some(_) if t.migrate => None,
        Some(inst) => {
            let token = crate::github::app::installation_token(s, inst)
                .await
                .map_err(|e| conflict(format!("無法取得 GitHub 授權：{e}")))?;
            Some(crate::github::app::git_auth_header(&token))
        }
        None => None,
    };
    let dep_id = uuid::Uuid::new_v4().to_string();
    let env = match existing {
        Some(e) => {
            if paused(&e) && !staging {
                return Err(conflict(PAUSED));
            }
            if in_progress(&e) || e.status == "destroying" {
                return Err(conflict("部署進行中，請等這次完成。"));
            }
            if !s.agents.is_connected(&e.node) {
                return Err(conflict("環境所在的 Runner 節點離線，請稍後再試。"));
            }
            // Info: (20261219 - Luphia) FR-ENV-24（ADR 0053）：原節點放不下新的需求時，遷移到放得下的節點再部署。
            // Info: (20261219 - Luphia) 帶資料遷移自己的部署（trigger = migrate）沿用遷移時為目標節點算好的分卡（ADR 0048、0049）。
            let gpus = if trigger == "migrate" {
                e.gpus.clone()
            } else {
                match fit_here(s, p, &e, &t).await? {
                    Ok(gpus) => gpus,
                    Err(_) if tpm => return Err(conflict("TPM 節點容量不足，禁止自動搬移。")),
                    Err(short) if continuous || writer => {
                        return Err(conflict(format!("無法並行換版，保留線上版本：{}", short_text(&short))))
                    }
                    Err(short) if t.migrated => {
                        return Err(conflict(format!(
                            "環境已遷移，但新的節點仍放不下新的需求（{}）。請稍後再部署一次，或降低需求。",
                            short_text(&short)
                        )))
                    }
                    Err(short) => return super::migrate::for_deploy(s, p, &e, &t, trigger, by, kind, &short).await,
                }
            };
            // Info: (20270102 - Luphia) FR-OPS-51 同一交易保留線上槽，失敗再部署時仍以原槽為準。
            let (parallel_cpu, parallel_mem) = if !writer && strat.mode == caloud_core::agent::STRATEGY_BLUE_GREEN {
                super::strategy::parallel_budget(&t, &built)
            } else {
                (0, 0)
            };
            let changed=sqlx::query(
                "UPDATE environments SET slot_budget=CASE WHEN running_commit IS NOT NULL THEN json_object( \
                 'cpu',coalesce(json_extract(slot_budget,'$.cpu'),cpu_millis),'mem',coalesce(json_extract(slot_budget,'$.mem'),memory_bytes), \
                 'parallelCpu',?,'parallelMem',?) END,slot_cleanup=?,slot_published=NULL, writer_previous=CASE WHEN ? THEN json_object('compose',compose,'cpu',cpu_millis,'mem',memory_bytes,'vars',vars_rev,'gpus',gpus,'rev',commit_sha) END, \
                 compose = ?, public_service = ?, public_port = ?, cpu_millis = ?, memory_bytes = ?, commit_sha = ?, \
                 stage = 'fetch', error = NULL, status = CASE WHEN status = 'running' THEN 'running' ELSE 'deploying' END, updated_at = ?, vars_rev = ?, \
                 gpus = ?, switch_id = ?, pinned_tpm = ?, candidate_ip = NULL, candidate_services = NULL WHERE subdomain = ? \
                 AND writer_previous IS NULL AND writer_hold IS NULL AND slot_cleanup IS NULL \
                 AND (NOT ? OR (status='running' AND node=? AND running_commit=? AND project=? \
                    AND (switch_id IS NULL OR (? AND error IS NOT NULL AND stage IN ('fetch','build','release'))) \
                    AND NOT EXISTS(SELECT 1 FROM env_migrations WHERE env=environments.subdomain AND status='running') \
                    AND NOT EXISTS(SELECT 1 FROM node_upgrades WHERE node=environments.node AND status='running'))) \
                 AND NOT EXISTS(SELECT 1 FROM backup_jobs WHERE env=environments.subdomain AND finished_at IS NULL)",
            )
            .bind(parallel_cpu)
            .bind(parallel_mem)
            .bind(track_cleanup.then_some(&dep_id))
            .bind(writer)
            .bind(&t.compose)
            .bind(&t.public_service)
            .bind(t.public_port)
            .bind(need.cpu_millis as i64)
            .bind(need.memory_bytes as i64)
            .bind(&t.commit)
            .bind(ts)
            .bind(vars_rev)
            .bind(super::gpu::to_json(&gpus))
            .bind(switch_ack.then_some(&dep_id))
            .bind(required.is_some())
            .bind(&e.subdomain)
            .bind(writer || track_cleanup)
            .bind(&e.node)
            .bind(&e.running_commit)
            .bind(&p.id)
            .bind(track_cleanup)
            .execute(&s.db)
            .await?;
            if changed.rows_affected() != 1 {
                return Err(conflict("環境已變更或正在維護，保留線上版本。"));
            }
            e
        }
        None => {
            let gpu = envs_gpu(&t.gpu, &p.id, false);
            let envs::Placed { node, index, gpus } = envs::place_near(
                s,
                need,
                approved.as_ref().map(|(_, node)| node.as_str()),
                &gpu,
                tpm,
                required.as_deref(),
                false,
            )
            .await?;
            let (subdomain, hostname) = super::admin::new_env_id(s, kind).await?;
            sqlx::query(
                "INSERT INTO environments (subdomain, hostname, kind, node, subnet_index, compose, public_service, public_port, cpu_millis, memory_bytes, \
                 status, created_by, created_at, updated_at, project, commit_sha, stage, vars_rev, gpus, pinned_tpm) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'deploying', ?, ?, ?, ?, ?, 'fetch', ?, ?, ?)",
            )
            .bind(&subdomain)
            .bind(&hostname)
            .bind(kind.as_str())
            .bind(&node)
            .bind(index)
            .bind(&t.compose)
            .bind(&t.public_service)
            .bind(t.public_port)
            .bind(need.cpu_millis as i64)
            .bind(need.memory_bytes as i64)
            .bind(&p.owner)
            .bind(ts)
            .bind(ts)
            .bind(&p.id)
            .bind(&t.commit)
            .bind(vars_rev)
            .bind(super::gpu::to_json(&gpus))
            .bind(required.is_some())
            .execute(&s.db)
            .await?;
            envs::get(s, &subdomain).await?
        }
    };
    envs::refresh_assigned(s, &env.node).await?;
    sqlx::query("DELETE FROM deploy_logs WHERE env = ?")
        .bind(&env.subdomain)
        .execute(&s.db)
        .await?;
    // Info: (20261219 - Luphia) ADR 0023：部署紀錄；先前未結束的（agent 中斷等）標為失敗
    sqlx::query(
        "UPDATE deployments SET status = 'failure', error = '被新的部署取代', finished_at = ? WHERE env = ? AND status = 'in_progress'",
    )
    .bind(ts)
    .bind(&env.subdomain)
    .execute(&s.db)
    .await?;
    sqlx::query(
        "INSERT INTO deployments (id, project, env, commit_sha, trigger, status, created_by, created_at, analysis, strategy, strategy_reason) \
         VALUES (?, ?, ?, ?, ?, 'in_progress', ?, ?, ?, ?, ?)",
    )
    .bind(&dep_id)
    .bind(&p.id)
    .bind(&env.subdomain)
    .bind(&t.commit)
    .bind(trigger)
    .bind(by)
    .bind(ts)
    .bind(&t.analysis)
    .bind(strat.mode)
    .bind(strat.reason_text())
    .execute(&s.db)
    .await?;
    // Info: (20261219 - Luphia) ADR 0035：重建說明寫在這次部署 log 的開頭
    if let Some(line) = moved {
        sqlx::query("INSERT INTO deploy_logs (env, stage, line, at) VALUES (?, 'fetch', ?, ?)")
            .bind(&env.subdomain)
            .bind(line)
            .bind(ts)
            .execute(&s.db)
            .await?;
    }

    let public = super::primary::public_host(s, &env.subdomain, &env.hostname).await?;
    let env_url = format!("https://{public}");
    if !staging {
        crate::github::deployments::spawn_create(s.clone(), p.clone(), dep_id.clone(), t.commit.clone(), env_url);
    }
    let branch = p.git_ref.clone().or_else(|| p.branch.clone()).unwrap_or_default();
    let platform_vars = platform_vars(&t.commit, &branch, kind.as_str(), &public);
    let gpus = super::gpu::of_env(s, &env.subdomain).await?;

    let queued = s.agents.try_send(
        &env.node,
        ServerMsg::Deploy {
            env: Box::new(EnvSpec {
                switch_id: if switch_ack { dep_id.clone() } else { String::new() },
                published_ip: if switch_ack {
                    env.services
                        .iter()
                        .find(|service| service.name == env.public_service)
                        .map(|service| service.ip.clone())
                        .unwrap_or_default()
                } else {
                    String::new()
                },
                switch_path: t.verify.smoke.first().cloned().unwrap_or_default(),
                id: env.subdomain.clone(),
                kind: kind.as_str().into(),
                compose: t.compose,
                subnet_index: env.subnet_index as u16,
                public_service: t.public_service,
                source: (!t.migrate).then(|| EnvSource {
                    cache: approved
                        .filter(|(_, node)| node == &env.node)
                        .map(|(id, _)| build_scope(p, Some(id))),
                    repo_url: p.repo_url.clone(),
                    commit: t.commit.clone(),
                    git_ref: p.git_ref.clone().or_else(|| p.branch.clone()),
                    compose_dir: t.compose_dir.clone(),
                    auth_header,
                }),
                build: (!t.migrate).then_some(build),
                release: t
                    .verify
                    .release
                    .iter()
                    .filter(|_| !t.migrate)
                    .map(|r| caloud_core::agent::ReleaseTask {
                        service: r.service.clone(),
                        command: r.command.clone(),
                    })
                    .collect(),
                vars,
                platform_vars,
                limits: t.limits.clone(),
                strategy: strat.mode.to_string(),
                public_port: u16::try_from(t.public_port).unwrap_or(0),
                gpus,
                prebuilt: t.prebuilt.clone(),
            }),
        },
    );
    if !queued && (writer || track_cleanup) {
        let message = "派工前節點連線已關閉，已保留原版。";
        envs::report(
            s,
            &env.node,
            &env.subdomain,
            "failed",
            Some("fetch".into()),
            Some(message.into()),
            Vec::new(),
        )
        .await?;
        // Info: (20270102 - Luphia) FR-OPS-51 只有確定未入列時，控制面能證明未啟動。
        if track_cleanup {
            super::slot::cleaned(&s.db, &env.node, &env.subdomain, &dep_id, false).await?;
        }
        return Err(conflict(message));
    }
    envs::get(s, &env.subdomain).await
}

/// Info: (20261219 - Luphia) 原節點放不下的資源種類（FR-ENV-24）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Short {
    Gpu,
    Cpu,
    Memory,
}

impl Short {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Short::Gpu => "gpu",
            Short::Cpu => "cpu",
            Short::Memory => "memory",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Short::Gpu => "GPU 顯示記憶體",
            Short::Cpu => "CPU",
            Short::Memory => "記憶體",
        }
    }
}

pub(crate) fn short_text(short: &[Short]) -> String {
    short.iter().map(|k| k.label()).collect::<Vec<_>>().join("、")
}

/// Info: (20261219 - Luphia) CPU 與記憶體：需求比環境目前的配置多時，才檢查原節點扣掉自己之後放不放得下（FR-ENV-24）。
/// Info: (20261219 - Luphia) 需求沒有增加時不檢查：原本就超額配置的節點，照舊可以重新部署。
pub(crate) fn short_resources(
    allocatable: caloud_core::placement::Resources,
    allocated: caloud_core::placement::Resources,
    own: caloud_core::placement::Resources,
    need: caloud_core::placement::Resources,
) -> Vec<Short> {
    let free = allocatable.minus(allocated.minus(own));
    let mut out = Vec::new();
    if need.cpu_millis > own.cpu_millis && free.cpu_millis < need.cpu_millis {
        out.push(Short::Cpu);
    }
    if need.memory_bytes > own.memory_bytes && free.memory_bytes < need.memory_bytes {
        out.push(Short::Memory);
    }
    out
}

/// Info: (20261219 - Luphia) 原節點是否放得下新的需求（FR-ENV-24，ADR 0053）：放得下時回傳 GPU 分卡（ADR 0047，扣掉自己原本的配置），
/// Info: (20261219 - Luphia) 放不下時回傳不足的資源種類
async fn fit_here(
    s: &AppState,
    p: &Project,
    e: &Environment,
    t: &Target,
) -> ApiResult<Result<Vec<caloud_core::agent::GpuAssign>, Vec<Short>>> {
    let n = super::admin::get_node(s, &e.node).await?;
    let mut short = Vec::new();
    let mut gpus = vec![];
    if !t.gpu.is_empty() {
        let assigned = if n.specs.gpu_ready {
            let ex = super::gpu::Exclude {
                env: Some(&e.subdomain),
                project: None,
                verify_of: Some(&p.id),
            };
            let cards = super::gpu::cards(s, &e.node, &n.specs, ex).await?;
            caloud_core::placement::assign_gpus(&cards, &t.gpu)
        } else {
            None
        };
        match assigned {
            Some(a) => gpus = a,
            None => short.push(Short::Gpu),
        }
    }
    // Info: (20270102 - Luphia) FR-ENV-24、FR-OPS-51 其他租戶、原槽及固定驗證預留必須與選點一致。
    let candidate = envs::capacity(s, &e.node).await?.candidate(&n);
    let (cpu, mem): (i64, i64) = sqlx::query_as("SELECT charge_cpu, charge_mem FROM slot_demand WHERE subdomain = ? AND node=?")
        .bind(&e.subdomain)
        .bind(&e.node)
        .fetch_one(&s.db)
        .await?;
    let own = caloud_core::placement::Resources {
        cpu_millis: cpu.max(0) as u64,
        memory_bytes: mem.max(0) as u64,
    };
    short.extend(short_resources(candidate.allocatable, candidate.allocated, own, t.need));
    Ok(if short.is_empty() { Ok(gpus) } else { Err(short) })
}

/// Info: (20261219 - Luphia) 排程的 GPU 需求（ADR 0047）：同一個專案的驗證與 production／staging 互不計入（`verify`：為驗證排程）
pub(crate) fn envs_gpu<'a>(needs: &[caloud_core::placement::GpuNeed], project: &'a str, verify: bool) -> super::gpu::GpuReq<'a> {
    super::gpu::GpuReq {
        needs: needs.to_vec(),
        exclude: super::gpu::Exclude {
            env: None,
            project: verify.then_some(project),
            verify_of: (!verify).then_some(project),
        },
    }
}

/// Info: (20261219 - Luphia) ADR 0035：把離線節點上的環境改排到其他節點；子網域不變，volume 資料不搬移
async fn relocate(
    s: &AppState,
    e: &Environment,
    need: caloud_core::placement::Resources,
    gpu: &[caloud_core::placement::GpuNeed],
    by: Option<&str>,
) -> ApiResult<(Environment, String)> {
    // Info: (20261219 - Luphia) FR-OPS-19：有直連 IP 的環境只能搬到同一個網段群組的節點
    let segment = super::ips::segment_for_env(s, &e.subdomain).await?;
    let envs::Placed { node, index, gpus } = envs::place_in(
        s,
        need,
        None,
        true,
        &envs_gpu(gpu, e.project.as_deref().unwrap_or_default(), false),
        segment.as_deref(),
    )
    .await?;
    let name: String = sqlx::query_scalar("SELECT name FROM nodes WHERE id = ?")
        .bind(&node)
        .fetch_one(&s.db)
        .await?;
    let ts = now();
    sqlx::query(
        "UPDATE environments SET node = ?, subnet_index = ?, status = 'deploying', stage = NULL, error = NULL, public_ip = NULL, \
         services = '[]', running_commit = NULL, updated_at = ?, gpus = ? WHERE subdomain = ?",
    )
    .bind(&node)
    .bind(index)
    .bind(ts)
    .bind(super::gpu::to_json(&gpus))
    .bind(&e.subdomain)
    .execute(&s.db)
    .await?;
    envs::refresh_assigned(s, &e.node).await?;
    envs::reload_routes(s).await;
    let line = format!("原節點離線，已改在 {name} 重建；volume 資料不會搬移");
    tracing::warn!(env = %e.subdomain, from = %e.node, to = %node, "environment relocated");
    audit(
        &s.db,
        by,
        "env_relocate",
        e.project.as_deref(),
        Some(&format!("{} {} → {name}", e.hostname, e.node)),
    )
    .await;
    Ok((envs::get(s, &e.subdomain).await?, line))
}

/// Info: (20261219 - Luphia) 部署結束（ADR 0023）：更新部署紀錄並回寫 GitHub Deployments。
/// Info: (20261219 - Luphia) `kept_old`：失敗時舊版仍在執行（取得原始碼、建置、發布前任務）
pub(crate) async fn finish(s: &AppState, env_id: &str, ok: bool, stage: Option<&str>, error: Option<&str>, kept_old: bool) {
    // Info: (20261219 - Luphia) ADR 0039：搬移結束（成功或失敗），不再回 503「服務搬移中」
    if let Err(e) = sqlx::query("UPDATE environments SET moving = 0, moving_progress = NULL WHERE subdomain = ? AND moving = 1")
        .bind(env_id)
        .execute(&s.db)
        .await
    {
        tracing::warn!(error = %e, "clear moving flag failed");
    }
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT id, project, commit_sha FROM deployments WHERE env = ? AND status = 'in_progress' ORDER BY created_at DESC, rowid DESC LIMIT 1",
    )
    .bind(env_id)
    .fetch_optional(&s.db)
    .await
    .ok()
    .flatten();
    let Some((dep_id, project, commit)) = row else { return };
    let error: Option<String> = error.map(|e| e.chars().take(2000).collect());
    if let Err(e) = sqlx::query("UPDATE deployments SET status = ?, stage = ?, error = ?, finished_at = ? WHERE id = ?")
        .bind(if ok { "success" } else { "failure" })
        .bind(if ok { None } else { stage })
        .bind(&error)
        .bind(now())
        .bind(&dep_id)
        .execute(&s.db)
        .await
    {
        tracing::error!(error = %e, "deployment record not saved");
    }
    let Ok(p) = sqlx::query_as::<_, Project>("SELECT * FROM projects WHERE id = ?")
        .bind(&project)
        .fetch_one(&s.db)
        .await
    else {
        return;
    };
    let hostname: Option<String> = sqlx::query_scalar("SELECT hostname FROM environments WHERE subdomain = ?")
        .bind(env_id)
        .fetch_optional(&s.db)
        .await
        .ok()
        .flatten();
    let short: String = commit.chars().take(7).collect();
    let description = if ok {
        format!("已上線 {short}")
    } else {
        format!(
            "{} 階段失敗{}：{}",
            stage.unwrap_or("部署"),
            if kept_old { "，仍執行舊版" } else { "" },
            error.as_deref().unwrap_or("未知錯誤").lines().next().unwrap_or_default()
        )
    };
    let url = hostname.map(|h| format!("https://{h}")).unwrap_or_default();
    crate::github::deployments::spawn_finish(s.clone(), p, dep_id, ok, description, url);
}

/// Info: (20261219 - Luphia) 專案頁的部署資訊（`GET /api/projects/{id}` 的 `deployment`）
pub(crate) async fn deployment(s: &AppState, p: &Project) -> ApiResult<Option<Value>> {
    let Some(e) = production(s, &p.id).await? else {
        return Ok(None);
    };
    let mut logs: Vec<(i64, String, String, i64)> =
        sqlx::query_as("SELECT id,stage, line, at FROM deploy_logs WHERE env = ? ORDER BY id DESC LIMIT ?")
            .bind(&e.subdomain)
            .bind(SHOW_LOGS)
            .fetch_all(&s.db)
            .await?;
    logs.reverse();
    let env_rev: Option<i64> = sqlx::query_scalar("SELECT vars_rev FROM environments WHERE subdomain = ?")
        .bind(&e.subdomain)
        .fetch_one(&s.db)
        .await?;
    let vars_pending = env_rev.unwrap_or(0) != super::vars::rev(s, &p.id).await?;
    let missing_vars = super::vars::missing(s, &p.id, "production").await?;
    let (pending, strategy) = match target(s, p).await {
        Ok(t) => (t.pending_changes, super::strategy::decide(s, p, Some(&e), &t).await.ok()),
        Err(_) => (false, None),
    };
    // Info: (20261219 - Luphia) ADR 0023：實際映像、分支最新 commit 與它的驗證狀態
    let services: Vec<Value> = e
        .services
        .iter()
        .map(|x| json!({ "name": x.name, "image": x.image, "commit": x.image.as_deref().and_then(image_commit) }))
        .collect();
    let branch_commit: Option<String> = latest(s, &p.id).await?.map(|a| a.commit_sha);
    let branch_verify: Option<String> = match &branch_commit {
        Some(c) => sqlx::query_scalar(
            "SELECT status FROM verifications WHERE project = ? AND commit_sha = ? AND trigger != 'pr' ORDER BY created_at DESC, rowid DESC LIMIT 1",
        )
        .bind(&p.id)
        .bind(c)
        .fetch_optional(&s.db)
        .await?,
        None => None,
    };
    let urls = super::primary::url_fields(s, &e.subdomain, &e.hostname).await?;
    Ok(Some(json!({
        "subdomain": e.subdomain,
        "hostname": e.hostname,
        "url": urls["url"],
        "public_host": urls["public_host"],
        "primary_host": urls["primary_host"],
        "system_url": urls["system_url"],
        "status": e.status,
        "stage": e.stage,
        "error": e.error,
        "commit": e.commit_sha,
        "target_commit": e.commit_sha,
        "running_commit": e.running_commit,
        "deployed_at": e.deployed_at,
        "services": services,
        "branch_commit": branch_commit,
        "branch_verify": branch_verify,
        "node": e.node,
        "updated_at": e.updated_at,
        "in_progress": in_progress(&e),
        "pending_changes": pending,
        "vars_pending": vars_pending,
        "missing_vars": missing_vars,
        "strategy": strategy,
        "logs": logs.into_iter().map(|(id,stage, line, at)| json!({ "id":id,"stage": stage, "line": line, "at": at })).collect::<Vec<_>>(),
    })))
}

/// Info: (20261219 - Luphia) 部署紀錄（ADR 0023）
#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct DeploymentRecord {
    #[serde(serialize_with = "super::verify::as_json")]
    pub phase_times: String,
    pub id: String,
    pub env: String,
    #[serde(rename = "commit")]
    pub commit_sha: String,
    pub trigger: String,
    pub status: String,
    pub stage: Option<String>,
    pub error: Option<String>,
    pub created_by: Option<String>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    /// Info: (20261219 - Luphia) 可「回到這個版本」（ADR 0024）
    pub rollback: bool,
    /// Info: (20261219 - Luphia) 藍綠或先停後啟，與改用先停後啟的原因（ADR 0031）
    pub strategy: Option<String>,
    pub strategy_reason: Option<String>,
    /// Info: (20261219 - Luphia) `production` 或 `staging`（ADR 0032）
    pub kind: Option<String>,
}

/// Info: (20261219 - Luphia) `GET /api/projects/{id}/deployments`：最近 20 筆
pub async fn history(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Vec<DeploymentRecord>> {
    owned(s, me, id).await?;
    let running: Option<String> = production(s, id).await?.and_then(|e| e.running_commit);
    Ok(sqlx::query_as(
        "SELECT d.phase_times, d.id, d.env, d.commit_sha, d.trigger, d.status, d.stage, d.error, d.created_by, d.created_at, d.finished_at, \
         (d.status = 'success' AND d.commit_sha != COALESCE(?, '') AND (d.analysis IS NOT NULL OR EXISTS ( \
            SELECT 1 FROM verifications v WHERE v.project = d.project AND v.commit_sha = d.commit_sha AND v.status = 'passed' AND v.trigger != 'pr'))) AS rollback, \
         d.strategy, d.strategy_reason, (SELECT kind FROM environments e WHERE e.subdomain = d.env) AS kind \
         FROM deployments d WHERE d.project = ? ORDER BY d.created_at DESC, d.rowid DESC LIMIT 20",
    )
    .bind(running)
    .bind(id)
    .fetch_all(&s.db)
    .await?)
}

/// Info: (20261219 - Luphia) 經通道對 `target` 發一次 `GET /`；收到任何 HTTP 回應即通過
pub async fn probe(tunnels: &caloud_proxy::TunnelRegistry, node: Option<&str>, target: &str, host: &str) -> bool {
    probe_mode(tunnels, node, target, host, HttpMode::Default).await
}

// Info: (20261229 - Luphia) FR-OPS-44
pub(super) async fn probe_mode(
    tunnels: &caloud_proxy::TunnelRegistry,
    node: Option<&str>,
    target: &str,
    host: &str,
    mode: HttpMode,
) -> bool {
    probe_http(tunnels, node, target, host, mode, false).await
}

async fn probe_http(
    tunnels: &caloud_proxy::TunnelRegistry,
    node: Option<&str>,
    target: &str,
    host: &str,
    mode: HttpMode,
    writer: bool,
) -> bool {
    let path = match mode {
        HttpMode::Default => "/",
        HttpMode::Private => "/live",
        HttpMode::Ready => "/ready",
    };
    let job = async {
        let mut c = tunnels.dial(node, target).await.ok()?;
        c.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Caloud-Health\r\nConnection: close\r\n\r\n").as_bytes())
            .await
            .ok()?;
        let mut buf = [0u8; 5];
        c.read_exact(&mut buf).await.ok()?;
        if (mode == HttpMode::Default && !writer) || &buf != b"HTTP/" {
            return Some(&buf == b"HTTP/");
        }
        let mut rest = [0u8; 8];
        c.read_exact(&mut rest).await.ok()?;
        if mode == HttpMode::Default {
            let code = std::str::from_utf8(&rest[4..7]).ok()?.parse::<u16>().ok()?;
            return Some((&rest[..4] == b"1.1 " || &rest[..4] == b"1.0 ") && rest[7] == b' ' && matches!(code, 200..=399 | 401 | 403));
        }
        Some(&rest == b"1.1 200 " || &rest == b"1.0 200 ")
    };
    tokio::time::timeout(Duration::from_secs(10), job)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

/// Info: (20261219 - Luphia) 控制面重新啟動後等 agent 重新連線的上限（ADR 0036）；之後照常開始健康檢查
const RESUME_WAIT_SECS: u64 = 180;

/// Info: (20261219 - Luphia) ADR 0036：健康檢查由控制面的背景任務執行，重新啟動後沒有人接手。
/// Info: (20261219 - Luphia) 啟動時對停在 `health` 的環境重新開始健康檢查（等待時間重新計算），回傳筆數。
pub async fn resume_health_checks(s: &AppState) -> ApiResult<usize> {
    let rows: Vec<(String, String, Option<String>, bool)> = sqlx::query_as(
        "SELECT subdomain,COALESCE(candidate_ip,public_ip),switch_id,writer_hold IS NOT NULL FROM environments WHERE project IS NOT NULL AND stage = 'health' AND error IS NULL \
         AND status IN ('deploying', 'running') AND public_ip IS NOT NULL",
    )
    .fetch_all(&s.db)
    .await?;
    let count = rows.len();
    for (sub, ip, switch_id, writer) in rows {
        let env = envs::get(s, &sub).await?;
        let s = s.clone();
        let target = format!("{ip}:{}", env.public_port);
        tokio::spawn(async move {
            // Info: (20270101 - Luphia) FR-ENV-26 寫入者一定要探測。控制與資料通道各自重連，不能只等前者。
            let wait = if writer || s.cfg.deploy_health_secs > 0 {
                RESUME_WAIT_SECS
            } else {
                0
            };
            let deadline = tokio::time::Instant::now() + Duration::from_secs(wait);
            while (!s.agents.is_connected(&env.node) || (writer && !s.tunnels.contains(&env.node)))
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            let _ = envs::add_log(&s, None, &env.subdomain, "health", "Caloud 重新啟動，重新開始健康檢查").await;
            spawn_health(s, env, target, switch_id);
        });
    }
    Ok(count)
}

/// Info: (20261219 - Luphia) 健康檢查（ADR 0018 §1.5）：通過後 running 並開放路由，逾時則 failed
pub(crate) fn spawn_health(s: AppState, env: Environment, target: String, switch_id: Option<String>) {
    tokio::spawn(async move {
        let log = |line: String| {
            let s = s.clone();
            let id = env.subdomain.clone();
            async move {
                let _ = envs::add_log(&s, None, &id, "health", &line).await;
            }
        };
        let mode = sqlx::query_scalar::<_, String>("SELECT compose FROM environments WHERE subdomain=?")
            .bind(&env.subdomain)
            .fetch_one(&s.db)
            .await
            .ok()
            .and_then(|yaml| HttpMode::parse(&yaml));
        // Info: (20261231 - Luphia) FR-ENV-25 Reject delayed health results from an earlier slot.
        let pending = sqlx::query_scalar::<_, bool>(
            "SELECT writer_hold IS NOT NULL FROM environments WHERE subdomain=? AND stage='health'
             AND node=? AND COALESCE(candidate_ip,public_ip)||':'||public_port=? AND switch_id IS ? AND error IS NULL
             AND (writer_hold IS NULL OR (writer_previous IS NOT NULL AND writer_hold=switch_id AND candidate_ip IS NOT NULL))",
        )
        .bind(&env.subdomain)
        .bind(&env.node)
        .bind(&target)
        .bind(&switch_id)
        .fetch_optional(&s.db)
        .await;
        let writer = match pending {
            Ok(Some(flag)) => flag,
            Ok(None) => return,
            Err(error) => {
                tracing::error!(%error,"cannot read rollout state");
                return;
            }
        };
        let secs = if writer {
            s.cfg.deploy_health_secs.clamp(1, 15)
        } else {
            s.cfg.deploy_health_secs
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        let ok = if let Some(mode) = mode {
            if secs == 0 && mode == HttpMode::Default {
                true
            } else {
                log(format!("等待 {} 回應 HTTP（最多 {secs} 秒）", env.public_service)).await;
                loop {
                    if probe_http(&s.tunnels, Some(&env.node), &target, &env.hostname, mode, writer).await {
                        break true;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break false;
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        } else {
            false
        };
        let res = if ok {
            log("部署健康檢查通過".into()).await;
            // Info: (20261219 - Luphia) ADR 0023：執行中的版本只在這裡更新
            sqlx::query(
                "UPDATE environments SET status = 'running', stage = 'done', public_ip=COALESCE(candidate_ip,public_ip), services=COALESCE(candidate_services,services), candidate_ip=NULL, candidate_services=NULL, switch_id=NULL, slot_budget=CASE WHEN slot_cleanup IS NOT NULL THEN slot_budget END, writer_previous=NULL, writer_hold=NULL, running_commit = commit_sha, deployed_at = ?1, updated_at = ?1, last_request_at = ?1 \
                 WHERE subdomain = ?2 AND switch_id IS ?3 AND stage = 'health' AND status IN ('deploying', 'running') AND error IS NULL \
                 AND node=?4 AND COALESCE(candidate_ip,public_ip)||':'||public_port=?5 AND (writer_hold IS NULL OR writer_hold=switch_id)",
            )
            .bind(now())
            .bind(&env.subdomain)
            .bind(&switch_id)
            .bind(&env.node)
            .bind(&target)
            .execute(&s.db)
            .await
        } else {
            let msg = format!(
                "{secs} 秒內服務 `{}` 沒有在 port {} 回應 HTTP，請確認服務有監聽 0.0.0.0 與正確的連接埠。",
                env.public_service, env.public_port
            );
            log(msg.clone()).await;
            sqlx::query(
                "UPDATE environments SET status = CASE WHEN switch_id IS NULL THEN 'failed' ELSE 'running' END, candidate_ip=NULL, candidate_services=NULL, slot_published=CASE WHEN slot_cleanup=switch_id THEN 0 END, switch_id=NULL, error = ?, updated_at = ? WHERE subdomain = ? AND switch_id IS ? AND stage = 'health' AND status IN ('deploying', 'running') AND error IS NULL \
                 AND node=? AND COALESCE(candidate_ip,public_ip)||':'||public_port=? AND (writer_hold IS NULL OR writer_hold=switch_id)",
            )
            .bind(&msg)
            .bind(now())
            .bind(&env.subdomain)
            .bind(&switch_id)
            .bind(&env.node)
            .bind(&target)
            .execute(&s.db)
            .await
        };
        match res {
            Ok(r) if r.rows_affected() > 0 => {
                let kept = !ok && switch_id.is_some();
                if let Some(switch_id) = switch_id {
                    if !ok {
                        s.agents.send(&env.node, ServerMsg::RouteRejected { switch_id });
                    } else if s.routes.reload(&s.db).await.is_ok()
                        && super::slot::published(
                            &s,
                            &env.node,
                            &env.subdomain,
                            &env.hostname,
                            &format!("http://{target}"),
                            &switch_id,
                            false,
                        )
                        .await
                    {
                        s.routes.release_writer(&env.node, &switch_id, &format!("http://{target}"));
                        s.agents.send(&env.node, ServerMsg::RoutePublished { switch_id });
                    }
                }
                let err = (!ok).then(|| format!("{secs} 秒內服務 `{}` 沒有回應 HTTP", env.public_service));
                finish(&s, &env.subdomain, ok, Some("health"), err.as_deref(), kept).await;
            }
            Ok(_) => {}
            Err(e) => tracing::error!(error = %e, "health result not saved"),
        }
        envs::reload_routes(&s).await;
    });
}

#[cfg(test)]
mod tests {
    use super::{image_commit, platform_vars, probe, probe_mode, HttpMode};

    // Info: (20261219 - Luphia) ADR 0023
    #[test]
    fn reads_commit_from_platform_images_and_builds_platform_vars() {
        assert_eq!(image_commit("caloud-env/k2m9/web:98b705d01234").as_deref(), Some("98b705d01234"));
        assert_eq!(image_commit("postgres:16"), None);
        assert_eq!(image_commit("caloud-env/k2m9/web:latest"), None);
        assert_eq!(image_commit("caloud-env/k2m9/web"), None);
        let v = platform_vars("98b705d0123456789abcdef0123456789abcdef0", "main", "production", "shop.example.com");
        let get = |n: &str| v.iter().find(|x| x.name == n).map(|x| x.value.clone()).unwrap();
        assert_eq!(get("CALOUD_COMMIT_SHORT"), "98b705d");
        assert_eq!((get("CALOUD_BRANCH").as_str(), get("CALOUD_ENV").as_str()), ("main", "production"));
        assert!(get("CALOUD_DEPLOYED_AT").ends_with('Z'));
    }
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Info: (20261219 - Luphia) ADR 0018：任何 HTTP 回應即通過；非 HTTP 或連不上則不通過
    // Info: (20261219 - Luphia) FR-ENV-24：需求增加且原節點扣掉自己之後放不下才算不足；沒有增加時不檢查
    #[test]
    fn short_resources_only_when_need_grows_beyond_node() {
        use super::{short_resources, short_text, Short};
        use caloud_core::placement::Resources as R;
        let r = |c, m| R {
            cpu_millis: c,
            memory_bytes: m,
        };
        let gib = 1u64 << 30;
        // Info: (20261219 - Luphia) 節點 4 核 8 GB，已配置 3 核 6 GB，其中自己 1 核 1 GB
        let (cap, used, own) = (r(4000, 8 * gib), r(3000, 6 * gib), r(1000, gib));
        assert_eq!(short_resources(cap, used, own, r(2000, 3 * gib)), vec![]);
        assert_eq!(short_resources(cap, used, own, r(2001, 3 * gib)), vec![Short::Cpu]);
        assert_eq!(short_resources(cap, used, own, r(2000, 3 * gib + 1)), vec![Short::Memory]);
        assert_eq!(short_resources(cap, used, own, r(4000, 8 * gib)), vec![Short::Cpu, Short::Memory]);
        // Info: (20261219 - Luphia) 原本就超額配置：需求沒有增加時照舊可以部署
        let over = r(9000, 20 * gib);
        assert_eq!(short_resources(cap, over, own, own), vec![]);
        assert_eq!(short_resources(cap, over, own, r(1001, gib)), vec![Short::Cpu]);
        assert_eq!(short_text(&[Short::Gpu, Short::Memory]), "GPU 顯示記憶體、記憶體");
    }

    #[tokio::test]
    async fn probe_accepts_any_http_response() {
        let serve = |reply: &'static [u8]| async move {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            tokio::spawn(async move {
                while let Ok((mut c, _)) = l.accept().await {
                    let mut buf = [0u8; 256];
                    let n = c.read(&mut buf).await.unwrap_or(0);
                    assert!(String::from_utf8_lossy(&buf[..n]).contains("Host: abc.caloud.tw"));
                    let _ = c.write_all(reply).await;
                }
            });
            addr.to_string()
        };
        let t = caloud_proxy::TunnelRegistry::default();
        let a = serve(b"HTTP/1.1 500 Internal Server Error\r\n\r\n").await;
        assert!(probe(&t, None, &a, "abc.caloud.tw").await);
        // Info: (20261229 - Luphia) FR-OPS-44
        let unavailable = serve(b"HTTP/1.1 503 Unavailable\r\n\r\n").await;
        let ready = serve(b"HTTP/1.0 200 OK\r\n\r\n").await;
        for mode in [HttpMode::Private, HttpMode::Ready] {
            assert!(!probe_mode(&t, None, &unavailable, "abc.caloud.tw", mode).await);
            assert!(probe_mode(&t, None, &ready, "abc.caloud.tw", mode).await);
        }
        let b = serve(b"SSH-2.0-OpenSSH\r\n").await;
        assert!(!probe(&t, None, &b, "abc.caloud.tw").await);
        assert!(!probe(&t, None, "127.0.0.1:1", "abc.caloud.tw").await);
        assert!(!probe(&t, Some("offline-node"), &a, "abc.caloud.tw").await);
    }
}
