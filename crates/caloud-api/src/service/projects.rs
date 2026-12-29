//! Info: (20261219 - Luphia) 平臺專案：以公開儲存庫匯入、背景解析、確認（FR-GH-04、FR-AN-03、FR-AN-04、FR-AN-06、FR-AN-10）。
//!
//! Info: (20261219 - Luphia) 規格見 docs/06-api-spec.md §3.7。REST handler 只經由這裡操作專案。
use super::{check_git_ref, check_repo_path, check_repo_url};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_analyzer::{Analysis, Confidence};
use caloud_core::db::audit;
use caloud_core::model::{AnalysisRow, Project};
use caloud_core::now;
use caloud_orchestrator::{validate_with, Policy};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;

/// Info: (20261219 - Luphia) 每位用戶的專案上限（FR-AN-10）
pub const MAX_PROJECTS: i64 = 20;

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

/// Info: (20261219 - Luphia) 專案原始碼目錄
fn src_dir(s: &AppState, id: &str) -> PathBuf {
    s.cfg.data_dir.join("projects").join(id)
}

/// Info: (20261219 - Luphia) 從網址取儲存庫名稱：`https://github.com/a/b.git` → `b`
fn repo_name(url: &str) -> String {
    url.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .trim_end_matches(".git")
        .chars()
        .take(64)
        .collect()
}

fn check_name(name: &str) -> ApiResult<String> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > 64 {
        return Err(bad("專案名稱為 1–64 個字。"));
    }
    Ok(n.to_string())
}

/// Info: (20261219 - Luphia) 取得專案並確認為擁有者或 admin+
pub async fn owned(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Project> {
    me.require_deploy()?;
    let p: Project = sqlx::query_as("SELECT * FROM projects WHERE id = ?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)?;
    me.can_manage(&p.owner).then_some(p).ok_or(ApiError::Forbidden)
}

/// Info: (20261219 - Luphia) admin+ 看全部，其餘只看自己的
pub async fn list(s: &AppState, me: &CurrentUser) -> ApiResult<Vec<Project>> {
    me.require_deploy()?;
    let rows = if me.role().is_admin() {
        sqlx::query_as("SELECT * FROM projects ORDER BY created_at DESC")
            .fetch_all(&s.db)
            .await?
    } else {
        sqlx::query_as("SELECT * FROM projects WHERE owner = ? ORDER BY created_at DESC")
            .bind(&me.0.account)
            .fetch_all(&s.db)
            .await?
    };
    Ok(rows)
}

#[derive(Debug, Default, Deserialize)]
pub struct ProjectInput {
    pub repo_url: Option<String>,
    /// Info: (20261219 - Luphia) 以 GitHub App 安裝匯入私有儲存庫（取代 `repo_url`，ADR 0017）
    pub installation_id: Option<i64>,
    pub repo_full_name: Option<String>,
    pub git_ref: Option<String>,
    pub root: Option<String>,
    pub name: Option<String>,
    /// Info: (20261219 - Luphia) 專案環境的回應帶 `X-Caloud-Commit`（ADR 0023）
    pub commit_header: Option<bool>,
    /// Info: (20261219 - Luphia) 部署策略（ADR 0031）：`auto` 或 `recreate`
    pub deploy_strategy: Option<String>,
    /// Info: (20261219 - Luphia) 節點離線時的搬移方式（ADR 0039）：`auto`｜`restore`｜`manual`；明確傳 null 回到預設
    #[serde(default, deserialize_with = "present")]
    pub failover: Option<Option<String>>,
}

/// Info: (20261219 - Luphia) 區分「沒有帶這個欄位」與「帶了 null」
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

/// Info: (20261219 - Luphia) 空字串視為「未指定」
fn opt(v: &Option<String>) -> Option<String> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// Info: (20261219 - Luphia) FR-GH-04：建立專案並在背景解析
pub async fn create(s: &AppState, me: &CurrentUser, input: ProjectInput) -> ApiResult<Project> {
    me.require_deploy()?;
    // Info: (20261219 - Luphia) FR-GH-01：以安裝匯入時，安裝必須屬於自己
    let (url, installation_id, full_name) = match (input.installation_id, opt(&input.repo_full_name)) {
        (Some(inst), Some(full)) => {
            if !crate::github::install::valid_full_name(&full) {
                return Err(bad("儲存庫名稱格式為 owner/repo。"));
            }
            // Info: (20261219 - Luphia) ADR 0027：必須是安裝的成員，且儲存庫在自己可匯入的清單中
            let i = crate::github::install::can_import(s, me, inst, &full).await?;
            if i.suspended {
                return Err(ApiError::Conflict("這個 GitHub 安裝已暫停。".into()));
            }
            (format!("{}/{full}", s.cfg.github_web.trim_end_matches('/')), Some(inst), Some(full))
        }
        (None, None) => {
            let url = opt(&input.repo_url).ok_or_else(|| bad("請提供儲存庫網址。"))?;
            check_repo_url(&url)?;
            (url, None, None)
        }
        _ => return Err(bad("installation_id 與 repo_full_name 需同時提供。")),
    };
    let git_ref = opt(&input.git_ref);
    if let Some(r) = &git_ref {
        check_git_ref(r)?;
    }
    let root = opt(&input.root).unwrap_or_default().trim_matches('/').to_string();
    check_repo_path(&root)?;
    let name = check_name(&opt(&input.name).unwrap_or_else(|| repo_name(&url)))?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE owner = ?")
        .bind(&me.0.account)
        .fetch_one(&s.db)
        .await?;
    if count >= MAX_PROJECTS {
        return Err(ApiError::Conflict(format!(
            "每位用戶最多 {MAX_PROJECTS} 個專案，請先刪除不用的專案。"
        )));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let t = now();
    sqlx::query(
        "INSERT INTO projects (id, owner, name, repo_url, git_ref, root, status, installation_id, repo_full_name, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, 'analyzing', ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&me.0.account)
    .bind(&name)
    .bind(&url)
    .bind(&git_ref)
    .bind(&root)
    .bind(installation_id)
    .bind(&full_name)
    .bind(t)
    .bind(t)
    .execute(&s.db)
    .await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "project_create",
        Some(&id),
        me.audit_detail(Some(&url)).as_deref(),
    )
    .await;
    let p = get_project(s, &id).await?;
    spawn_analysis(s.clone(), p.clone(), false);
    Ok(p)
}

pub(crate) async fn get_project(s: &AppState, id: &str) -> ApiResult<Project> {
    Ok(sqlx::query_as("SELECT * FROM projects WHERE id = ?")
        .bind(id)
        .fetch_one(&s.db)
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

fn analysis_json(a: &AnalysisRow) -> Value {
    let result: Value = serde_json::from_str(&a.result).unwrap_or(Value::Null);
    let acknowledged: Value = serde_json::from_str(&a.acknowledged).unwrap_or_else(|_| json!([]));
    json!({
        "id": a.id, "git_ref": a.git_ref, "commit": a.commit_sha, "created_at": a.created_at,
        "result": result, "compose": a.compose, "public_service": a.public_service,
        "acknowledged": acknowledged, "confirmed_by": a.confirmed_by, "confirmed_at": a.confirmed_at,
        "confirmed_via": a.confirmed_via,
    })
}

/// Info: (20261219 - Luphia) 專案、最新一筆解析、已確認的解析
pub async fn get(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Value> {
    let p = owned(s, me, id).await?;
    let last = latest(s, id).await?;
    let confirmed: Option<AnalysisRow> = match &p.confirmed_analysis {
        Some(a) => {
            sqlx::query_as("SELECT * FROM analyses WHERE id = ?")
                .bind(a)
                .fetch_optional(&s.db)
                .await?
        }
        None => None,
    };
    // Info: (20261219 - Luphia) ADR 0024：最新解析未沿用確認時，與確認版本的 compose 差異
    let confirmed_diff = match (&last, &confirmed) {
        (Some(l), Some(c)) if l.id != c.id => {
            let parse = |a: &AnalysisRow| serde_json::from_str::<Analysis>(&a.result).ok();
            let before = parse(c).and_then(|r| effective_compose(c, &r));
            let after = parse(l).and_then(|r| r.compose);
            (before != after).then(|| json!({ "before": before, "after": after }))
        }
        _ => None,
    };
    let confirmed_compose = super::deploy::confirmed_compose(s, &p).await?;
    let limits = super::limits::view(&p, confirmed_compose.as_ref());
    // Info: (20261219 - Luphia) FR-ENV-21：GPU 顯示記憶體需求與分到的卡
    let gpu = super::gpu::view(s, &p, confirmed_compose.as_ref()).await?;
    let mut deployment = super::deploy::deployment(s, &p).await?;
    // Info: (20261219 - Luphia) ADR 0039：最近一次自動搬移的紀錄與專案的搬移方式
    if let Some(d) = deployment.as_mut() {
        super::failover::annotate(s, d).await?;
    }
    let env_compose: Option<String> = sqlx::query_scalar("SELECT compose FROM environments WHERE project = ? AND kind = 'production'")
        .bind(id)
        .fetch_optional(&s.db)
        .await?;
    // Info: (20261226 - Luphia) FR-CI-11 尚未部署時，以已確認的有效設定判斷資料卷。
    let failover_compose = env_compose.or_else(|| {
        let c = confirmed.as_ref()?;
        effective_compose(c, &serde_json::from_str(&c.result).ok()?)
    });
    let failover = super::failover::project_view(&p, failover_compose.as_deref());
    let staging = super::staging::info(s, &p).await?;
    let verification = super::verify::summary(s, &p).await?;
    let build_usage = json!({
        "minutes": super::build::minutes(s, &p.owner).await?,
        "limit": super::build::settings(s).await?.minutes_monthly,
    });
    Ok(json!({
        "project": p,
        "analysis": last.as_ref().map(analysis_json),
        "confirmed": confirmed.as_ref().map(analysis_json),
        // Info: (20261229 - Luphia) M9-43：目前的分析器修訂，以及確認的解析是否由舊版分析器產生
        "analyzer": json!({ "revision": caloud_analyzer::REVISION, "stale": confirmed.as_ref().or(last.as_ref()).is_some_and(stale) }),
        "confirmed_diff": confirmed_diff,
        "limits": limits,
        "gpu": gpu,
        "deployment": deployment,
        "staging": staging,
        "verification": verification,
        "operations": super::monitor::snapshot(s,&p).await?,
        "build_usage": build_usage,
        "failover": failover,
        // Info: (20261219 - Luphia) FR-OPS-17：這個專案 production 環境的專屬 IP
        "ips": super::ips::of_project(s, id).await?,
        // Info: (20261219 - Luphia) FR-DOM-15：指向這個專案的用戶主機名稱
        "hosts": super::user_domains::hosts_of_project(s, id).await?,
    }))
}

/// Info: (20261219 - Luphia) FR-AN-06：改名稱、ref 或根目錄；ref 或根目錄改變時重新解析
pub async fn update(s: &AppState, me: &CurrentUser, id: &str, input: ProjectInput) -> ApiResult<Project> {
    let p = owned(s, me, id).await?;
    let name = match &input.name {
        Some(n) => check_name(n)?,
        None => p.name.clone(),
    };
    let git_ref = match &input.git_ref {
        Some(_) => opt(&input.git_ref),
        None => p.git_ref.clone(),
    };
    if let Some(r) = &git_ref {
        check_git_ref(r)?;
    }
    let root = match &input.root {
        Some(r) => r.trim().trim_matches('/').to_string(),
        None => p.root.clone(),
    };
    check_repo_path(&root)?;
    let reanalyze = git_ref != p.git_ref || root != p.root;
    if reanalyze && p.status == "analyzing" {
        return Err(ApiError::Conflict("正在解析，請等這次完成後再修改。".into()));
    }
    let commit_header = input.commit_header.unwrap_or(p.commit_header);
    let deploy_strategy = match input.deploy_strategy.as_deref() {
        None => p.deploy_strategy.clone(),
        Some(v @ ("auto" | "recreate")) => v.to_string(),
        Some(_) => return Err(ApiError::BadRequest("deploy_strategy 需為 auto 或 recreate。".into())),
    };
    let failover = match &input.failover {
        None => p.failover.clone(),
        Some(None) => None,
        Some(Some(v)) if matches!(v.as_str(), "auto" | "restore" | "manual") => Some(v.clone()),
        Some(Some(_)) => return Err(ApiError::BadRequest("failover 需為 auto、restore、manual 或 null。".into())),
    };
    sqlx::query(
        "UPDATE projects SET name = ?, git_ref = ?, root = ?, commit_header = ?, deploy_strategy = ?, failover = ?, updated_at = ? WHERE id = ?",
    )
        .bind(&name)
        .bind(&git_ref)
        .bind(&root)
        .bind(commit_header)
        .bind(&deploy_strategy)
        .bind(&failover)
        .bind(now())
        .bind(id)
        .execute(&s.db)
        .await?;
    if commit_header != p.commit_header {
        crate::service::environments::reload_routes(s).await;
    }
    // Info: (20261219 - Luphia) ADR 0039：改了搬移方式就重新判斷，不受冷卻時間限制
    if failover != p.failover {
        sqlx::query("UPDATE environments SET failover_at = NULL WHERE project = ?")
            .bind(id)
            .execute(&s.db)
            .await?;
    }
    audit(
        &s.db,
        Some(&me.0.account),
        "project_update",
        Some(id),
        me.audit_detail(None).as_deref(),
    )
    .await;
    if reanalyze {
        start(s, id).await?;
    }
    get_project(s, id).await
}

/// Info: (20261219 - Luphia) 標為解析中並在背景解析
async fn start(s: &AppState, id: &str) -> ApiResult<()> {
    let n = sqlx::query("UPDATE projects SET status = 'analyzing', error = NULL, updated_at = ? WHERE id = ? AND status != 'analyzing'")
        .bind(now())
        .bind(id)
        .execute(&s.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(ApiError::Conflict("正在解析，請稍候。".into()));
    }
    spawn_analysis(s.clone(), get_project(s, id).await?, false);
    Ok(())
}

/// Info: (20261219 - Luphia) FR-AN-10：以目前設定重新解析
pub async fn reanalyze(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Project> {
    owned(s, me, id).await?;
    start(s, id).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "project_analyze",
        Some(id),
        me.audit_detail(None).as_deref(),
    )
    .await;
    get_project(s, id).await
}

pub async fn delete(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<()> {
    let p = owned(s, me, id).await?;
    // Info: (20261219 - Luphia) 專案的環境一併刪除（FR-ENV-12）
    let envs: Vec<String> = sqlx::query_scalar("SELECT subdomain FROM environments WHERE project = ?")
        .bind(id)
        .fetch_all(&s.db)
        .await?;
    for sub in envs {
        let env = super::environments::get(s, &sub).await?;
        super::environments::destroy(s, &env).await?;
    }
    sqlx::query("DELETE FROM analyses WHERE project = ?")
        .bind(id)
        .execute(&s.db)
        .await?;
    sqlx::query("DELETE FROM projects WHERE id = ?").bind(id).execute(&s.db).await?;
    let _ = tokio::fs::remove_dir_all(src_dir(s, id)).await;
    audit(
        &s.db,
        Some(&me.0.account),
        "project_delete",
        Some(id),
        me.audit_detail(Some(&p.name)).as_deref(),
    )
    .await;
    Ok(())
}

/// Info: (20261219 - Luphia) 背景：取得儲存庫 → 解析 → 寫入一筆 analyses；`deploy_after` 時解析成功後自動重新部署（GitHub push，ADR 0018）
pub(crate) fn spawn_analysis(s: AppState, p: Project, deploy_after: bool) {
    tokio::spawn(async move {
        let out = run_analysis(&s, &p).await;
        let deploy = deploy_after && out.is_ok();
        finish_analysis(&s, &p.id, &out).await;
        if deploy {
            super::deploy::verify_after_push(&s, &p.id).await;
        }
    });
}

/// Info: (20261219 - Luphia) 解析結束後更新專案狀態：最新一筆就是確認的那筆 → confirmed，否則 needs_review；失敗 → error
async fn finish_analysis(s: &AppState, project: &str, out: &Result<(), String>) {
    let t = now();
    let res = match out {
        Ok(()) => {
            sqlx::query(
                "UPDATE projects SET status = CASE WHEN confirmed_analysis = (SELECT id FROM analyses WHERE project=projects.id ORDER BY created_at DESC,rowid DESC LIMIT 1) THEN 'confirmed' ELSE 'needs_review' END, \
                 error = NULL, updated_at = ? WHERE id = ?",
            )
            .bind(t)
            .bind(project)
            .execute(&s.db)
            .await
        }
        Err(msg) => {
            tracing::warn!(project = %project, error = %msg, "analysis failed");
            sqlx::query("UPDATE projects SET status = 'error', error = ?, updated_at = ? WHERE id = ?")
                .bind(msg)
                .bind(t)
                .bind(project)
                .execute(&s.db)
                .await
        }
    };
    if let Err(e) = res {
        tracing::error!(project = %project, error = %e, "failed to record analysis");
    }
}

/// Info: (20261229 - Luphia) 這筆解析是舊版分析器產生的（M9-43）：修訂與目前的 [`caloud_analyzer::REVISION`] 不同，或沒有修訂（舊資料）
pub(crate) fn stale(a: &AnalysisRow) -> bool {
    serde_json::from_str::<Value>(&a.result)
        .ok()
        .and_then(|v| v.get("revision").and_then(|r| r.as_str()).map(str::to_string))
        .is_none_or(|r| r != caloud_analyzer::REVISION)
}

/// Info: (20261229 - Luphia) M9-43（FR-AN-10）：部署或驗證前，已確認的解析若是舊版分析器產生的，先以目前的分析器重新解析。
/// 結果相同時沿用確認（ADR 0024）並回傳更新後的專案；設定有變動或解析失敗時回 409，由用戶確認或修正。
/// 分析器的修正因此在下一次部署就套用到既有專案，不必靠人記得按「重新解析」。
pub(crate) async fn refresh_stale(s: &AppState, p: &Project) -> ApiResult<Project> {
    let Some(cid) = p.confirmed_analysis.as_deref() else {
        return Ok(p.clone());
    };
    let confirmed: Option<AnalysisRow> = sqlx::query_as("SELECT * FROM analyses WHERE id = ?")
        .bind(cid)
        .fetch_optional(&s.db)
        .await?;
    // Info: (20261229 - Luphia) 最新一筆已是目前的分析器產生（等待確認中）就不必重跑
    let newest_stale = latest(s, &p.id).await?.as_ref().is_none_or(stale);
    if !confirmed.as_ref().is_some_and(stale) || !newest_stale {
        return Ok(p.clone());
    }
    let n = sqlx::query("UPDATE projects SET status = 'analyzing', error = NULL, updated_at = ? WHERE id = ? AND status != 'analyzing'")
        .bind(now())
        .bind(&p.id)
        .execute(&s.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(ApiError::Conflict("正在解析，請稍候。".into()));
    }
    let out = run_analysis(s, p).await;
    finish_analysis(s, &p.id, &out).await;
    audit(
        &s.db,
        None,
        "project_analyze",
        Some(&p.id),
        Some("via=auto; 解析規則已更新，自動重新解析"),
    )
    .await;
    if let Err(msg) = out {
        return Err(ApiError::Conflict(format!("解析規則已更新，但自動重新解析失敗：{msg}")));
    }
    let fresh = get_project(s, &p.id).await?;
    if fresh.status != "confirmed" {
        return Err(ApiError::Conflict(
            "解析規則已更新，已自動重新解析，結果與先前確認的設定不同：請到專案頁確認新的解析設定後再試一次。".into(),
        ));
    }
    Ok(fresh)
}

/// Info: (20261219 - Luphia) 失敗時回傳給用戶看的訊息（NFR-SEC-03：不含主機路徑等內部細節）
async fn run_analysis(s: &AppState, p: &Project) -> Result<(), String> {
    let dir = src_dir(s, &p.id).join("src");
    let fetched = match p.installation_id {
        // Info: (20261219 - Luphia) ADR 0017：私有儲存庫以 installation token 取得，權杖只經 git 環境變數傳入
        Some(inst) => {
            let mut tries = 0;
            loop {
                let token = crate::github::app::installation_token(s, inst)
                    .await
                    .map_err(|e| format!("無法取得 GitHub 授權：{e}"))?;
                let auth = crate::github::app::git_auth_header(&token);
                let r =
                    caloud_orchestrator::git::fetch_repo_with_auth(&s.runner.git_bin, &dir, &p.repo_url, p.git_ref.as_deref(), &auth).await;
                // Info: (20261219 - Luphia) 快取的權杖可能是權限變更前簽發的：丟掉後以新權杖重試一次
                match r {
                    Err(e) if tries == 0 && e.to_string().contains("not found") => {
                        s.github.forget_token(inst);
                        tries += 1;
                    }
                    Err(e) if e.to_string().contains("not found") => {
                        break Err(anyhow::anyhow!(
                        "{}（GitHub App 需要 Contents 讀取權限，且這個儲存庫要在安裝的授權範圍內；變更權限後，組織需在 GitHub 接受新權限）",
                        e.to_string().lines().next().unwrap_or_default()
                    ))
                    }
                    r => break r,
                }
            }
        }
        None => caloud_orchestrator::git::fetch_repo(&s.runner.git_bin, &dir, &p.repo_url, p.git_ref.as_deref()).await,
    }
    .map_err(|e| {
        let msg = e.to_string();
        if p.installation_id.is_none() && needs_auth(&msg) {
            return PRIVATE_HINT.to_string();
        }
        let msg = msg.replace(&dir.display().to_string(), "…");
        format!("無法取得儲存庫：{}", msg.lines().next().unwrap_or_default())
    })?;
    let root = p.root.clone();
    let d = dir.clone();
    let analysis = tokio::task::spawn_blocking(move || caloud_analyzer::analyze(&d, &caloud_analyzer::Options { root }))
        .await
        .map_err(|_| "解析時發生錯誤，請稍後再試。".to_string())?;
    let result = serde_json::to_string(&analysis).map_err(|_| "解析結果無法保存。".to_string())?;
    let git_ref = p.git_ref.clone().unwrap_or_else(|| "HEAD".into());
    let t = now();
    let new_id = uuid::Uuid::new_v4().to_string();
    let ins = sqlx::query("INSERT INTO analyses (id, project, git_ref, commit_sha, result, created_at) VALUES (?, ?, ?, ?, ?, ?)")
        .bind(&new_id)
        .bind(&p.id)
        .bind(&git_ref)
        .bind(&fetched.commit)
        .bind(&result)
        .bind(t)
        .execute(&s.db)
        .await;
    let branch = sqlx::query("UPDATE projects SET branch = COALESCE(?, branch) WHERE id = ?")
        .bind(&fetched.branch)
        .bind(&p.id)
        .execute(&s.db)
        .await;
    ins.and(branch).map_err(|e| {
        tracing::error!(error = %e, "analysis insert failed");
        "解析結果無法保存。".to_string()
    })?;
    if let Err(e) = auto_confirm(s, &p.id, &new_id).await {
        tracing::warn!(project = %p.id, error = %e, "auto confirm failed");
    }
    Ok(())
}

/// Info: (20261219 - Luphia) ADR 0027：以網址匯入私有（或不存在的）儲存庫時，git 要求帳密
const PRIVATE_HINT: &str = "儲存庫不存在或是私有儲存庫。私有儲存庫請先連結 GitHub，再從「GitHub」匯入。";

fn needs_auth(git_error: &str) -> bool {
    ["could not read Username", "Authentication failed", "terminal prompts disabled"]
        .iter()
        .any(|k| git_error.contains(k))
}

/// Info: (20261219 - Luphia) 有效 compose：用戶編輯版，否則解析產生的版本
fn effective_compose(a: &AnalysisRow, r: &Analysis) -> Option<String> {
    a.compose.clone().or_else(|| r.compose.clone())
}

/// Info: (20261219 - Luphia) ADR 0024：新解析產生的設定與確認時相同、對外服務仍在、沒有新的低信心項目時，沿用上一份確認。
/// Info: (20261219 - Luphia) 回傳是否沿用
pub(crate) async fn auto_confirm(s: &AppState, project: &str, new_id: &str) -> ApiResult<bool> {
    let p = get_project(s, project).await?;
    let Some(cid) = p.confirmed_analysis.clone() else {
        return Ok(false);
    };
    if cid == new_id {
        return Ok(false);
    }
    let fetch = |id: String| async move {
        sqlx::query_as::<_, AnalysisRow>("SELECT * FROM analyses WHERE id = ?")
            .bind(id)
            .fetch_optional(&s.db)
            .await
    };
    let (Some(c), Some(n)) = (fetch(cid.clone()).await?, fetch(new_id.to_string()).await?) else {
        return Ok(false);
    };
    let parse = |a: &AnalysisRow| serde_json::from_str::<Analysis>(&a.result).ok();
    let (Some(ca), Some(na)) = (parse(&c), parse(&n)) else {
        return Ok(false);
    };
    if na.compose.is_none()
        || na.compose != ca.compose
        || na.compose_dir != ca.compose_dir
        || na.verify != ca.verify
        || na.verify_revision != ca.verify_revision
        || !na.errors.is_empty()
    {
        return Ok(false);
    }
    let Some(public) = c.public_service.clone() else { return Ok(false) };
    let Some(yaml) = effective_compose(&c, &na) else { return Ok(false) };
    let depth = na.compose_dir.split('/').filter(|x| !x.is_empty()).count();
    match validate_with(&yaml, Policy::platform(depth)) {
        Ok(v) if v.services.contains(&public) => {}
        _ => return Ok(false),
    }
    // Info: (20261219 - Luphia) 低信心項目：新的每一項都要在上次確認時勾選過（以訊息比對）
    let acked: Vec<usize> = serde_json::from_str(&c.acknowledged).unwrap_or_default();
    let acked_msgs: std::collections::HashSet<&str> = acked
        .iter()
        .filter_map(|i| ca.findings.get(*i))
        .map(|f| f.message.as_str())
        .collect();
    let mut ack = Vec::new();
    for (i, f) in na.findings.iter().enumerate().filter(|(_, f)| f.confidence == Confidence::Low) {
        if !acked_msgs.contains(f.message.as_str()) {
            return Ok(false);
        }
        ack.push(i);
    }
    sqlx::query(
        "UPDATE analyses SET compose = ?, public_service = ?, acknowledged = ?, confirmed_by = ?, confirmed_at = ?, confirmed_via = 'auto' WHERE id = ?",
    )
    .bind(&c.compose)
    .bind(&public)
    .bind(serde_json::to_string(&ack).unwrap_or_else(|_| "[]".into()))
    .bind(&c.confirmed_by)
    .bind(c.confirmed_at)
    .bind(new_id)
    .execute(&s.db)
    .await?;
    // Info: (20261219 - Luphia) 只在確認沒有被同時改掉時切換
    let switched = sqlx::query("UPDATE projects SET confirmed_analysis = ?, updated_at = ? WHERE id = ? AND confirmed_analysis = ?")
        .bind(new_id)
        .bind(now())
        .bind(project)
        .bind(&cid)
        .execute(&s.db)
        .await?
        .rows_affected();
    if switched == 0 {
        return Ok(false);
    }
    audit(
        &s.db,
        None,
        "project_confirm",
        Some(project),
        Some(&format!("via=auto; {} 設定相同，沿用確認", n_commit(&n))),
    )
    .await;
    Ok(true)
}

fn n_commit(a: &AnalysisRow) -> String {
    a.commit_sha.chars().take(12).collect()
}

#[derive(Debug, Deserialize)]
pub struct ConfirmInput {
    pub compose: Option<String>,
    pub public_service: Option<String>,
    #[serde(default)]
    pub acknowledged: Vec<usize>,
}

/// Info: (20261219 - Luphia) FR-AN-03、FR-AN-04：確認最新一筆解析（可附用戶編輯的 compose）
pub async fn confirm(s: &AppState, me: &CurrentUser, id: &str, input: ConfirmInput) -> ApiResult<Project> {
    let p = owned(s, me, id).await?;
    if p.status == "analyzing" {
        return Err(ApiError::Conflict("正在解析，請等這次完成後再確認。".into()));
    }
    let row = latest(s, id).await?.ok_or_else(|| ApiError::Conflict("還沒有解析結果。".into()))?;
    let analysis: Analysis = serde_json::from_str(&row.result).map_err(|e| ApiError::Internal(e.into()))?;

    super::deploy::check_plan(&analysis)?;
    // Info: (20261219 - Luphia) 低信心項目全部確認
    let missing: Vec<String> = analysis
        .findings
        .iter()
        .enumerate()
        .filter(|(i, f)| f.confidence == Confidence::Low && !input.acknowledged.contains(i))
        .map(|(i, f)| format!("#{i} {}", f.message))
        .collect();
    if !missing.is_empty() {
        return Err(bad(format!("以下低信心項目尚未確認：{}", missing.join("；"))));
    }

    // Info: (20261219 - Luphia) compose：用戶編輯版或產生的版本，都以平臺政策檢查
    let edited = input.compose.clone().filter(|c| !c.trim().is_empty());
    if let Some(c) = &edited {
        if c.len() > 256 * 1024 {
            return Err(bad("compose 過長（上限 256 KB）。"));
        }
    }
    // Info: (20261229 - Luphia) M9-42：有阻擋項時不能直接確認產生的 compose（例：找不到進入點），要修正儲存庫或編輯 compose
    if edited.is_none() && !analysis.errors.is_empty() {
        return Err(bad("解析有阻擋項，請先修正儲存庫後重新解析，或編輯 compose 解決後再確認。"));
    }
    let yaml = edited
        .clone()
        .or_else(|| analysis.compose.clone())
        .ok_or_else(|| bad("解析有阻擋項，請先編輯 compose 解決後再確認。"))?;
    let depth = analysis.compose_dir.split('/').filter(|c| !c.is_empty()).count();
    let compose = validate_with(&yaml, Policy::platform(depth)).map_err(|e| bad(e.to_string()))?;
    if analysis.verify.release.iter().any(|task| !compose.services.contains(&task.service)) {
        return Err(bad("發布前任務指定的服務不存在，請檢查 compose。"));
    }
    let public = opt(&input.public_service).ok_or_else(|| bad("請選擇對外服務。"))?;
    if !compose.services.contains(&public) {
        return Err(bad(format!("compose 中沒有服務 `{public}`。")));
    }
    // Info: (20261219 - Luphia) ADR 0025：宣告的資源不可超過專案上限
    super::limits::resolve(&compose, p.memory_limit_mb, p.cpu_limit).map_err(bad)?;

    let edited = edited.filter(|c| Some(c) != analysis.compose.as_ref());
    super::deploy::freeze_settings(s, &row).await?;
    let t = now();
    let ack = serde_json::to_string(&input.acknowledged).unwrap_or_else(|_| "[]".into());
    sqlx::query("UPDATE analyses SET compose = ?, public_service = ?, acknowledged = ?, confirmed_by = ?, confirmed_at = ?, confirmed_via = 'user' WHERE id = ?")
        .bind(&edited)
        .bind(&public)
        .bind(&ack)
        .bind(&me.0.account)
        .bind(t)
        .bind(&row.id)
        .execute(&s.db)
        .await?;
    sqlx::query("UPDATE projects SET status = 'confirmed', confirmed_analysis = ?, updated_at = ? WHERE id = ?")
        .bind(&row.id)
        .bind(t)
        .bind(id)
        .execute(&s.db)
        .await?;
    let detail = format!(
        "{}{}",
        row.commit_sha.chars().take(12).collect::<String>(),
        if edited.is_some() { " compose 已編輯" } else { "" }
    );
    audit(
        &s.db,
        Some(&me.0.account),
        "project_confirm",
        Some(id),
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    get_project(s, id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_repo_hint() {
        assert!(needs_auth(
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled"
        ));
        assert!(needs_auth(
            "remote: Invalid username or password.\nfatal: Authentication failed for"
        ));
        assert!(!needs_auth("fatal: unable to access: Could not resolve host"));
    }

    #[test]
    fn names_from_urls() {
        assert_eq!(repo_name("https://github.com/CAFECA-IO/SwarmStorage"), "SwarmStorage");
        assert_eq!(repo_name("https://github.com/a/b.git/"), "b");
    }
}
