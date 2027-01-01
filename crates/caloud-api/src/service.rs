//! Info: (20261219 - Luphia) 服務層：App、網域、使用者的業務操作（ADR 0008）。
//!
//! Info: (20261219 - Luphia) REST handler 與 MCP 工具都只能經由這裡操作資源；權限檢查、輸入驗證、稽核紀錄都在此完成，
//! Info: (20261219 - Luphia) 確保兩個入口的行為一致（docs/05-components.md §B）。
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::db::audit;
use caloud_core::model::{App, Domain, Role, User};
use caloud_core::now;
use caloud_orchestrator::{ComposeFailed, DeploySpec, GitSource, Policy, ValidatedCompose};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub mod admin;
pub mod agent;
pub mod backup;
pub mod build;
pub mod claims;
pub mod container_logs;
pub mod deploy;
pub mod environments;
pub mod failover;
pub mod gpu;
pub mod handover;
mod health;
pub mod ips;
pub mod keys;
pub mod limits;
pub mod migrate;
pub mod monitor;
pub mod primary;
pub mod projects;
pub mod recovery;
pub(crate) mod slot;
pub mod staging;
pub mod strategy;
pub mod upgrade;
pub mod user_domains;
pub mod vars;
pub mod verify;
pub mod volume;
pub(crate) mod writer;

// Info: (20261219 - Luphia) ───────────────────────── App ─────────────────────────

/// Info: (20261219 - Luphia) ADR 0033：建立、變更 App 與網域只給 Admin 以上（系統服務）
pub fn require_system(me: &CurrentUser) -> ApiResult<()> {
    me.require_deploy()?;
    if me.role().is_admin() {
        Ok(())
    } else {
        Err(ApiError::ForbiddenMsg("App 與網域只開放 Admin 管理，請改用專案部署。".into()))
    }
}

/// Info: (20261219 - Luphia) FR-APP-01：admin+ 看全部，其餘只看自己的
pub async fn list_apps(s: &AppState, me: &CurrentUser) -> ApiResult<Vec<App>> {
    me.require_deploy()?;
    let rows = if me.role().is_admin() {
        sqlx::query_as("SELECT * FROM apps ORDER BY created_at DESC")
            .fetch_all(&s.db)
            .await?
    } else {
        sqlx::query_as("SELECT * FROM apps WHERE owner = ? ORDER BY created_at DESC")
            .bind(&me.0.account)
            .fetch_all(&s.db)
            .await?
    };
    Ok(rows)
}

/// Info: (20261219 - Luphia) 取得 App 並確認為擁有者或 admin+
pub async fn owned_app(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<App> {
    me.require_deploy()?;
    let app: App = sqlx::query_as("SELECT * FROM apps WHERE id = ?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)?;
    me.can_manage(&app.owner).then_some(app).ok_or(ApiError::Forbidden)
}

/// Info: (20261219 - Luphia) 建立或更新 App 的輸入（REST 與 MCP 共用，docs/06-api-spec.md §3.4）
#[derive(Debug, Default, Clone, serde::Deserialize)]
pub struct AppInput {
    pub name: Option<String>,
    /// Info: (20261219 - Luphia) `compose`（預設）或 `git`
    pub source: Option<String>,
    pub compose_yaml: Option<String>,
    pub git_url: Option<String>,
    pub git_ref: Option<String>,
    pub git_path: Option<String>,
    pub compose_file: Option<String>,
    pub services: Option<Vec<String>>,
    pub env: Option<String>,
    pub privileged: Option<bool>,
    #[serde(default = "yes")]
    pub deploy: bool,
}

fn yes() -> bool {
    true
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

/// Info: (20261219 - Luphia) Git 網址：`https://`、不含帳密與空白（docs/07-security.md §1、§3.5）
pub(crate) fn check_repo_url(url: &str) -> ApiResult<()> {
    let rest = url.strip_prefix("https://").ok_or_else(|| bad("Git 網址必須以 https:// 開頭。"))?;
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || url.chars().any(char::is_whitespace) || url.len() > 512 {
        return Err(bad("Git 網址格式錯誤，且不可包含帳號密碼；目前只支援公開儲存庫。"));
    }
    Ok(())
}

fn git_word(v: &str) -> bool {
    !v.is_empty() && v.len() <= 200 && !v.starts_with('-') && v.chars().all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c))
}

/// Info: (20261219 - Luphia) 分支、標籤或 commit
pub(crate) fn check_git_ref(git_ref: &str) -> ApiResult<()> {
    if !git_word(git_ref) || git_ref.contains("..") {
        return Err(bad("ref 只能包含英數字與 . _ / -，例如 main 或 v1.2.0。"));
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 儲存庫內的相對目錄（"" 為根目錄）
pub(crate) fn check_repo_path(path: &str) -> ApiResult<()> {
    if !path.is_empty() && (!git_word(path) || path.starts_with('/') || path.split('/').any(|c| c == "..")) {
        return Err(bad("目錄必須是儲存庫內的相對路徑，例如 deploy/livekit。"));
    }
    Ok(())
}

/// Info: (20261219 - Luphia) Git 來源的設定檢查（docs/07-security.md §3.5）
fn check_git(url: &str, git_ref: &str, path: &str, file: &str) -> ApiResult<()> {
    check_repo_url(url)?;
    check_git_ref(git_ref)?;
    check_repo_path(path)?;
    if !git_word(file) || file.contains('/') {
        return Err(bad("compose 檔名格式錯誤，例如 docker-compose.yml。"));
    }
    Ok(())
}

/// Info: (20261219 - Luphia) FR-APP-14：`.env` 內容檢查
fn check_env(env: &str) -> ApiResult<()> {
    if env.len() > 64 * 1024 {
        return Err(bad("環境變數內容過長（上限 64 KB）。"));
    }
    for (i, line) in env.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let key = l
            .split_once('=')
            .map(|(k, _)| k.trim().trim_start_matches("export ").trim())
            .unwrap_or_default();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || key.starts_with(|c: char| c.is_ascii_digit()) {
            return Err(bad(format!("環境變數第 {} 行格式錯誤，請使用 KEY=value。", i + 1)));
        }
    }
    Ok(())
}

pub fn git_source(app: &App) -> Option<GitSource> {
    (app.source == "git").then(|| GitSource {
        url: app.git_url.clone().unwrap_or_default(),
        git_ref: app.git_ref.clone().unwrap_or_else(|| "main".into()),
        path: app.git_path.clone().unwrap_or_default(),
        compose_file: app.compose_file.clone().unwrap_or_else(|| "docker-compose.yml".into()),
    })
}

fn policy(privileged: bool, git: Option<&GitSource>) -> Policy {
    Policy {
        privileged,
        repo_depth: git.map(|g| g.path.split('/').filter(|c| !c.is_empty() && *c != ".").count()),
        ..Default::default()
    }
}

fn validate_compose(yaml: &str, privileged: bool, git: Option<&GitSource>) -> ApiResult<ValidatedCompose> {
    caloud_orchestrator::validate_with(yaml, policy(privileged, git)).map_err(|e| ApiError::BadRequest(e.to_string()))
}

fn check_services(compose: &ValidatedCompose, services: &Option<Vec<String>>) -> ApiResult<()> {
    for s in services.iter().flatten() {
        if !compose.services.contains(s) {
            return Err(bad(format!(
                "compose 中沒有 service `{s}`，可用的 service：{}。",
                compose.services.join("、")
            )));
        }
    }
    Ok(())
}

/// Info: (20261219 - Luphia) FR-APP-13：取得 Git 來源並依政策檢查，回傳 compose 原文與檢查結果
async fn fetch_and_validate(s: &AppState, app_id: &str, git: &GitSource, privileged: bool) -> ApiResult<(String, ValidatedCompose)> {
    let yaml = s.runner.fetch_git(app_id, git).await.map_err(|e| bad(e.to_string()))?;
    let compose = validate_compose(&yaml, privileged, Some(git))?;
    Ok((yaml, compose))
}

/// Info: (20261219 - Luphia) 綁定目標主機：host 網路 service 走主機閘道，其餘走 edge 網路 alias（FR-DOM-10）
fn target_host(app: &App, service: &str) -> String {
    let host_network = caloud_orchestrator::validate_with(&app.compose_yaml, policy(app.privileged, git_source(app).as_ref()))
        .ok()
        .and_then(|c| c.doc["services"][service]["network_mode"].as_str().map(|m| m == "host"))
        .unwrap_or(false);
    if host_network {
        caloud_core::model::HOST_GATEWAY.to_string()
    } else {
        caloud_core::model_upstream_host(&app.id, service)
    }
}

/// Info: (20261219 - Luphia) FR-APP-02：App、compose 原文、service 清單與容器狀態
pub async fn get_app(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Value> {
    let app = owned_app(s, me, id).await?;
    let git = git_source(&app);
    let containers = s.runner.status(id, git.as_ref()).await.unwrap_or_default();
    let services = caloud_orchestrator::validate_with(&app.compose_yaml, policy(app.privileged, git.as_ref()))
        .map(|c| c.services)
        .unwrap_or_default();
    Ok(json!({ "app": app, "compose_yaml": app.compose_yaml, "services": services, "containers": containers }))
}

/// Info: (20261219 - Luphia) FR-APP-01～03、FR-APP-13～16：建立 App；`deploy` 為 true 時立即在背景部署
pub async fn create_app(s: &AppState, me: &CurrentUser, input: AppInput) -> ApiResult<App> {
    require_system(me)?;
    let source = input
        .source
        .clone()
        .unwrap_or_else(|| if input.git_url.is_some() { "git".into() } else { "compose".into() });
    let privileged = input.privileged.unwrap_or(false);
    if source == "git" || privileged {
        me.require_admin()?;
    }
    if let Some(env) = &input.env {
        check_env(env)?;
    }
    let id = uuid::Uuid::new_v4().to_string();
    let (yaml, compose, git) = match source.as_str() {
        "compose" => {
            let yaml = input.compose_yaml.clone().ok_or_else(|| bad("請提供 compose 內容。"))?;
            let compose = validate_compose(&yaml, privileged, None)?;
            (yaml, compose, None)
        }
        "git" => {
            let git = GitSource {
                url: input
                    .git_url
                    .clone()
                    .ok_or_else(|| bad("請提供 Git 儲存庫網址。"))?
                    .trim()
                    .to_string(),
                git_ref: input
                    .git_ref
                    .clone()
                    .filter(|r| !r.trim().is_empty())
                    .unwrap_or_else(|| "main".into()),
                path: input.git_path.clone().unwrap_or_default().trim().trim_matches('/').to_string(),
                compose_file: input
                    .compose_file
                    .clone()
                    .filter(|f| !f.trim().is_empty())
                    .unwrap_or_else(|| "docker-compose.yml".into()),
            };
            check_git(&git.url, &git.git_ref, &git.path, &git.compose_file)?;
            let (yaml, compose) = fetch_and_validate(s, &id, &git, privileged).await?;
            (yaml, compose, Some(git))
        }
        _ => return Err(bad("source 只能是 compose 或 git。")),
    };
    check_services(&compose, &input.services)?;
    let name = input
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| compose.services[0].clone());
    let services = input
        .services
        .filter(|v| !v.is_empty())
        .map(|v| serde_json::to_string(&v).unwrap_or_default());
    let app: App = sqlx::query_as(
        "INSERT INTO apps (id, name, owner, compose_yaml, status, created_at, updated_at, source, git_url, git_ref, git_path, compose_file, services, env, privileged)
         VALUES (?, ?, ?, ?, 'stopped', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING *",
    )
    .bind(&id)
    .bind(&name)
    .bind(&me.0.account)
    .bind(&yaml)
    .bind(now())
    .bind(now())
    .bind(&source)
    .bind(git.as_ref().map(|g| g.url.clone()))
    .bind(git.as_ref().map(|g| g.git_ref.clone()))
    .bind(git.as_ref().map(|g| g.path.clone()))
    .bind(git.as_ref().map(|g| g.compose_file.clone()))
    .bind(services)
    .bind(input.env.filter(|e| !e.trim().is_empty()))
    .bind(privileged)
    .fetch_one(&s.db)
    .await?;
    let detail = format!(
        "{name}{}{}",
        if source == "git" { "; source=git" } else { "" },
        if privileged { "; privileged" } else { "" }
    );
    audit(
        &s.db,
        Some(&me.0.account),
        "app_create",
        Some(&id),
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    if input.deploy {
        claim_deploy(s, &app.id).await?;
        spawn_deploy(s.clone(), app.clone(), Some(compose));
    }
    Ok(app)
}

/// Info: (20261219 - Luphia) FR-APP-04、FR-APP-13～16：更新 App；省略的欄位維持原值；`deploy` 為 true 時立即重新部署
pub async fn update_app(s: &AppState, me: &CurrentUser, id: &str, input: AppInput) -> ApiResult<App> {
    require_system(me)?;
    let old = owned_app(s, me, id).await?;
    // Info: (20261219 - Luphia) FR-APP-08：部署中不能改設定（Git 來源會在建置中被重新取得）
    if old.status == "deploying" {
        return Err(ApiError::Conflict(APP_DEPLOYING.into()));
    }
    let privileged = input.privileged.unwrap_or(old.privileged);
    if old.source == "git" || privileged || old.privileged {
        me.require_admin()?;
    }
    if let Some(env) = &input.env {
        check_env(env)?;
    }
    let mut git = git_source(&old);
    if let Some(g) = git.as_mut() {
        if let Some(r) = input.git_ref.clone().filter(|r| !r.trim().is_empty()) {
            g.git_ref = r;
        }
        if let Some(p) = input.git_path.clone() {
            g.path = p.trim().trim_matches('/').to_string();
        }
        if let Some(f) = input.compose_file.clone().filter(|f| !f.trim().is_empty()) {
            g.compose_file = f;
        }
        check_git(&g.url, &g.git_ref, &g.path, &g.compose_file)?;
    }
    let (yaml, compose) = match &git {
        Some(g) => fetch_and_validate(s, id, g, privileged).await?,
        None => {
            let yaml = input.compose_yaml.clone().unwrap_or_else(|| old.compose_yaml.clone());
            let compose = validate_compose(&yaml, privileged, None)?;
            (yaml, compose)
        }
    };
    let services = match &input.services {
        Some(v) => {
            check_services(&compose, &input.services)?;
            (!v.is_empty()).then(|| serde_json::to_string(v).unwrap_or_default())
        }
        None => old.services.clone(),
    };
    let env = match &input.env {
        Some(e) => (!e.trim().is_empty()).then(|| e.clone()),
        None => old.env.clone(),
    };
    let app: App = sqlx::query_as(
        "UPDATE apps SET compose_yaml = ?, name = COALESCE(?, name), git_ref = ?, git_path = ?, compose_file = ?, services = ?, env = ?, privileged = ?, updated_at = ?
         WHERE id = ? RETURNING *",
    )
    .bind(&yaml)
    .bind(input.name.filter(|n| !n.trim().is_empty()))
    .bind(git.as_ref().map(|g| g.git_ref.clone()))
    .bind(git.as_ref().map(|g| g.path.clone()))
    .bind(git.as_ref().map(|g| g.compose_file.clone()))
    .bind(services)
    .bind(env)
    .bind(privileged)
    .bind(now())
    .bind(id)
    .fetch_one(&s.db)
    .await?;
    // Info: (20261219 - Luphia) 綁定到此 App 的網域重新解析轉發目標（service 可能改為 host 網路）
    let bound: Vec<(String, String)> = sqlx::query_as("SELECT hostname, service FROM domains WHERE app_id = ? AND service IS NOT NULL")
        .bind(id)
        .fetch_all(&s.db)
        .await?;
    for (host, svc) in bound {
        sqlx::query("UPDATE domains SET target_host = ? WHERE hostname = ?")
            .bind(target_host(&app, &svc))
            .bind(&host)
            .execute(&s.db)
            .await?;
    }
    s.routes.reload(&s.db).await?;
    let detail = input.env.is_some().then_some("env changed");
    audit(
        &s.db,
        Some(&me.0.account),
        "app_update",
        Some(id),
        me.audit_detail(detail).as_deref(),
    )
    .await;
    if input.deploy {
        claim_deploy(s, id).await?;
        spawn_deploy(s.clone(), app.clone(), Some(compose));
    }
    Ok(app)
}

/// Info: (20261219 - Luphia) FR-APP-03：重新部署（背景執行；Git 來源會重新取得指定 ref）
pub async fn deploy_app(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<()> {
    require_system(me)?;
    let app = owned_app(s, me, id).await?;
    let compose = match git_source(&app) {
        Some(_) => None,
        None => Some(validate_compose(&app.compose_yaml, app.privileged, None)?),
    };
    claim_deploy(s, id).await?;
    audit(&s.db, Some(&me.0.account), "app_deploy", Some(id), me.audit_detail(None).as_deref()).await;
    spawn_deploy(s.clone(), app, compose);
    Ok(())
}

/// Info: (20261219 - Luphia) FR-APP-05
pub async fn stop_app(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<()> {
    let app = owned_app(s, me, id).await?;
    // Info: (20261219 - Luphia) FR-APP-08：先中止執行中的部署，避免停止後又被部署任務啟動
    s.app_deploys.cancel(id);
    s.runner.stop(id, git_source(&app).as_ref()).await?;
    set_status(s, id, "stopped", None).await?;
    s.routes.reload(&s.db).await?;
    audit(&s.db, Some(&me.0.account), "app_stop", Some(id), me.audit_detail(None).as_deref()).await;
    Ok(())
}

/// Info: (20261219 - Luphia) FR-APP-05：預設保留 volume
pub async fn delete_app(s: &AppState, me: &CurrentUser, id: &str, purge_volumes: bool) -> ApiResult<()> {
    let app = owned_app(s, me, id).await?;
    s.app_deploys.cancel(id);
    s.runner.remove(id, git_source(&app).as_ref(), purge_volumes).await?;
    sqlx::query("DELETE FROM apps WHERE id = ?").bind(id).execute(&s.db).await?;
    s.routes.reload(&s.db).await?;
    let detail = purge_volumes.then_some("purge_volumes");
    audit(
        &s.db,
        Some(&me.0.account),
        "app_delete",
        Some(id),
        me.audit_detail(detail).as_deref(),
    )
    .await;
    Ok(())
}

/// Info: (20261219 - Luphia) FR-APP-06：tail 預設 200、上限 5000；FR-APP-17：`source` 為 `deploy` 時回傳最近一次部署的輸出
pub async fn app_logs(
    s: &AppState,
    me: &CurrentUser,
    id: &str,
    service: Option<&str>,
    tail: Option<u32>,
    source: Option<&str>,
) -> ApiResult<String> {
    let app = owned_app(s, me, id).await?;
    let tail = tail.unwrap_or(200).clamp(1, 5000);
    match source.unwrap_or("containers") {
        "containers" => Ok(s.runner.logs(id, git_source(&app).as_ref(), service, tail).await?),
        "deploy" => Ok(s.runner.deploy_log(id, tail).await?),
        _ => Err(ApiError::BadRequest("source 只能是 containers 或 deploy。".into())),
    }
}

/// Info: (20261219 - Luphia) FR-APP-19：系統服務的容器與結構化 log
pub async fn app_container_logs(
    s: &AppState,
    me: &CurrentUser,
    id: &str,
    q: container_logs::LogsQuery,
) -> ApiResult<caloud_core::agent::ContainerLogs> {
    owned_app(s, me, id).await?;
    if let Some(svc) = &q.service {
        if !caloud_core::agent::valid_service_name(svc) {
            return Err(ApiError::BadRequest("服務名稱不正確。".into()));
        }
    }
    let tail = q.tail.unwrap_or(500).clamp(1, caloud_core::agent::LOGS_MAX_TAIL);
    Ok(s.runner
        .container_logs(id, q.service.as_deref(), tail, q.since.filter(|x| *x > 0))
        .await?)
}

async fn set_status(s: &AppState, id: &str, status: &str, err: Option<&str>) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE apps SET status = ?, last_error = ?, updated_at = ? WHERE id = ?")
        .bind(status)
        .bind(err)
        .bind(now())
        .bind(id)
        .execute(&s.db)
        .await?;
    Ok(())
}

/// Info: (20261219 - Luphia) 部署中 Caloud 重新啟動時寫入 `last_error` 的訊息（FR-APP-09）
pub const DEPLOY_INTERRUPTED: &str = "部署因 Caloud 重新啟動而中斷，請重新部署。";

/// Info: (20261219 - Luphia) FR-APP-09：部署是背景任務，Caloud 重新啟動後不會繼續，也沒有人寫回結果；
/// Info: (20261219 - Luphia) 把留在 `deploying` 的 App 改為 `failed`，回傳筆數。
/// Info: (20261219 - Luphia) 只能在啟動時、開始接受請求之前呼叫：執行中呼叫會把進行中的部署也判為失敗。
pub async fn fail_interrupted_deploys(db: &caloud_core::db::Db) -> Result<u64, sqlx::Error> {
    let done = sqlx::query("UPDATE apps SET status = 'failed', last_error = ?, updated_at = ? WHERE status = 'deploying'")
        .bind(DEPLOY_INTERRUPTED)
        .bind(now())
        .execute(db)
        .await?;
    Ok(done.rows_affected())
}

/// Info: (20261219 - Luphia) 部署中再部署或更新設定時的訊息（FR-APP-08）
pub const APP_DEPLOYING: &str = "App 正在部署，請等目前的部署完成，或先停止 App。";

/// Info: (20261219 - Luphia) FR-APP-08：取得部署權。以條件更新把狀態改為 `deploying`，已在部署中回 409。
/// Info: (20261219 - Luphia) 重新啟動時由 `fail_interrupted_deploys` 釋放（FR-APP-09）。
async fn claim_deploy(s: &AppState, id: &str) -> ApiResult<()> {
    let n = sqlx::query("UPDATE apps SET status = 'deploying', last_error = NULL, updated_at = ? WHERE id = ? AND status != 'deploying'")
        .bind(now())
        .bind(id)
        .execute(&s.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(ApiError::Conflict(APP_DEPLOYING.into()));
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 執行中的系統服務部署任務（ADR 0036）：停止、刪除 App 時中止，`docker compose` 隨之結束
#[derive(Clone, Default)]
pub struct AppDeploys(Arc<Mutex<HashMap<String, tokio::task::AbortHandle>>>);

impl AppDeploys {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, tokio::task::AbortHandle>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Info: (20261219 - Luphia) 中止 App 執行中的部署；沒有時回傳 false
    pub fn cancel(&self, app_id: &str) -> bool {
        match self.map().remove(app_id) {
            Some(h) => {
                h.abort();
                true
            }
            None => false,
        }
    }

    /// Info: (20261219 - Luphia) 部署任務結束時移除自己（同一個 App 已換成新的任務時不動）
    fn done(&self, app_id: &str, task: tokio::task::Id) {
        let mut map = self.map();
        if map.get(app_id).map(|h| h.id()) == Some(task) {
            map.remove(app_id);
        }
    }
}

/// Info: (20261219 - Luphia) FR-APP-03、FR-DOM-04：背景部署 deploying → running / failed，完成後即時更新路由表。
/// Info: (20261219 - Luphia) 呼叫前須先以 `claim_deploy` 取得部署權（FR-APP-08）。
/// Info: (20261219 - Luphia) Git 來源未傳入 `compose` 時，先重新取得並檢查（FR-APP-13）。
/// Info: (20261219 - Luphia) 整個部署超過 `app_deploy_timeout_secs` 時中止（FR-APP-17）。
fn spawn_deploy(s: AppState, app: App, compose: Option<ValidatedCompose>) {
    let deploys = s.app_deploys.clone();
    // Info: (20261219 - Luphia) 先鎖住再啟動任務，確保任務結束時一定看得到自己的登錄
    let mut map = deploys.map();
    let id = app.id.clone();
    let tasks = deploys.clone();
    let handle = tokio::spawn(async move {
        if let Err(e) = s.runner.begin_deploy_log(&app.id, "▶ 開始部署").await {
            tracing::warn!(app = %app.id, error = %e, "deploy log failed");
        }
        let limit = Duration::from_secs(s.cfg.app_deploy_timeout_secs);
        let git = git_source(&app);
        let job = async {
            let compose = match (compose, &git) {
                (Some(c), _) => c,
                (None, Some(g)) => {
                    let (yaml, c) = fetch_and_validate(&s, &app.id, g, app.privileged)
                        .await
                        .map_err(|e| anyhow::anyhow!(e.public_message()))?;
                    sqlx::query("UPDATE apps SET compose_yaml = ? WHERE id = ?")
                        .bind(&yaml)
                        .bind(&app.id)
                        .execute(&s.db)
                        .await?;
                    c
                }
                (None, None) => {
                    validate_compose(&app.compose_yaml, app.privileged, None).map_err(|e| anyhow::anyhow!(e.public_message()))?
                }
            };
            let services = app.service_list();
            let reserved = s.cfg.reserved_ports();
            // Info: (20261219 - Luphia) FR-OPS-17：特權 App 的主機 port 只綁在分配給它的專屬 IP
            let bind_ips = if app.privileged {
                ips::bind_addresses(&s.db, &app.id).await?
            } else {
                Vec::new()
            };
            let spec = DeploySpec {
                compose: &compose,
                git: git.as_ref(),
                env: app.env.as_deref(),
                services: services.as_deref(),
                privileged: app.privileged,
                reserved_ports: &reserved,
                bind_ips: &bind_ips,
            };
            let project = s.runner.deploy(&app.id, spec).await?;
            // Info: (20261219 - Luphia) 記下這次部署套用的位址，後台據此標示分配是否已生效（ADR 0037 §5）
            sqlx::query("UPDATE apps SET bind_ips = ? WHERE id = ?")
                .bind(bind_ips.join(","))
                .bind(&app.id)
                .execute(&s.db)
                .await?;
            Ok(project)
        };
        let result = match tokio::time::timeout(limit, job).await {
            Ok(r) => r,
            Err(_) => Err(anyhow::anyhow!("部署超過 {} 分鐘沒有完成，已中止。", limit.as_secs().div_ceil(60))),
        };
        let (status, err, line) = match &result {
            Ok(project) => {
                tracing::info!(app = %app.id, %project, "deployed");
                ("running", None, "▶ 部署完成".to_string())
            }
            Err(e) => {
                tracing::warn!(app = %app.id, error = %e, "deploy failed");
                // Info: (20261219 - Luphia) docker compose 的輸出已在部署輸出中，不重複寫入
                let line = match e.downcast_ref::<ComposeFailed>() {
                    Some(_) => "▶ 部署失敗".to_string(),
                    None => format!("▶ 部署失敗：{e}"),
                };
                ("failed", Some(e.to_string()), line)
            }
        };
        let _ = s.runner.append_deploy_log(&app.id, &line).await;
        // Info: (20261219 - Luphia) 狀態寫入失敗只影響顯示；錯誤寫入 log
        if let Err(e) = set_status(&s, &app.id, status, err.as_deref()).await {
            tracing::error!(error = %e, "set status failed");
        }
        if let Err(e) = s.routes.reload(&s.db).await {
            tracing::error!(error = %e, "route reload failed");
        }
        if let Some(task) = tokio::task::try_id() {
            tasks.done(&app.id, task);
        }
    });
    if let Some(old) = map.insert(id, handle.abort_handle()) {
        // Info: (20261219 - Luphia) 正常情況下不會發生（claim_deploy 已互斥）；保險起見中止舊任務
        old.abort();
    }
}

// Info: (20261219 - Luphia) ───────────────────────── 網域 ─────────────────────────

/// Info: (20261219 - Luphia) FR-DOM-01：admin+ 看全部，其餘只看自己的
pub async fn list_domains(s: &AppState, me: &CurrentUser) -> ApiResult<Vec<Domain>> {
    me.require_deploy()?;
    let rows = if me.role().is_admin() {
        sqlx::query_as("SELECT * FROM domains WHERE scope = 'system' ORDER BY hostname")
            .fetch_all(&s.db)
            .await?
    } else {
        sqlx::query_as("SELECT * FROM domains WHERE scope = 'system' AND owner = ? ORDER BY hostname")
            .bind(&me.0.account)
            .fetch_all(&s.db)
            .await?
    };
    Ok(rows)
}

/// Info: (20261219 - Luphia) FR-DOM-01：小寫、去結尾點、驗證 label 格式
pub fn normalize_hostname(h: &str) -> ApiResult<String> {
    let h = h.trim().trim_end_matches('.').to_ascii_lowercase();
    let ok = h.len() <= 253
        && h.contains('.')
        && h.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    ok.then_some(h)
        .ok_or_else(|| ApiError::BadRequest("網域格式錯誤，請輸入完整主機名稱，例如 app.example.com。".into()))
}

/// Info: (20261219 - Luphia) 需要使用者設定的 DNS 紀錄（FR-DOM-02）
pub fn dns_records(d: &Domain) -> Value {
    json!([
        { "type": "A", "name": d.hostname, "value": "Caloud 主機的 IP" },
        { "type": "TXT", "name": format!("_caloud-challenge.{}", d.hostname), "value": d.verify_token },
    ])
}

/// Info: (20261219 - Luphia) FR-DOM-01、FR-DOM-02
pub async fn create_domain(s: &AppState, me: &CurrentUser, hostname: &str) -> ApiResult<Domain> {
    require_system(me)?;
    let hostname = normalize_hostname(hostname)?;
    let token = format!("caloud-{}", uuid::Uuid::new_v4().simple());
    let d: Domain = sqlx::query_as("INSERT INTO domains (hostname, owner, verify_token, created_at) VALUES (?, ?, ?, ?) RETURNING *")
        .bind(&hostname)
        .bind(&me.0.account)
        .bind(&token)
        .bind(now())
        .fetch_one(&s.db)
        .await
        .map_err(|_| ApiError::Conflict("網域已存在，請改用其他主機名稱。".into()))?;
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_create",
        Some(&hostname),
        me.audit_detail(None).as_deref(),
    )
    .await;
    Ok(d)
}

async fn owned_domain(s: &AppState, me: &CurrentUser, hostname: &str) -> ApiResult<Domain> {
    me.require_deploy()?;
    let hostname = hostname.trim().trim_end_matches('.').to_ascii_lowercase();
    // Info: (20261219 - Luphia) 用戶托管網域（scope = user）由 `user_domains` 管理
    let d: Domain = sqlx::query_as("SELECT * FROM domains WHERE scope = 'system' AND hostname = ?")
        .bind(&hostname)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)?;
    me.can_manage(&d.owner).then_some(d).ok_or(ApiError::Forbidden)
}

/// Info: (20261219 - Luphia) FR-DOM-02：透過 DNS-over-HTTPS 查詢 TXT 紀錄驗證擁有權
pub async fn verify_domain(s: &AppState, me: &CurrentUser, hostname: &str) -> ApiResult<Domain> {
    require_system(me)?;
    let d = owned_domain(s, me, hostname).await?;
    let name = format!("_caloud-challenge.{}", d.hostname);
    let v: Value = s
        .http
        .get(&s.cfg.doh_url)
        .query(&[("name", name.as_str()), ("type", "TXT")])
        .header("accept", "application/dns-json")
        .send()
        .await
        .map_err(anyhow::Error::from)?
        .json()
        .await
        .map_err(anyhow::Error::from)?;
    let found = v["Answer"].as_array().is_some_and(|a| {
        a.iter()
            .any(|r| r["data"].as_str().is_some_and(|t| t.trim_matches('"') == d.verify_token))
    });
    if !found {
        return Err(ApiError::BadRequest(format!(
            "找不到 TXT 紀錄 {name} = {}。DNS 生效可能需要數分鐘，請稍後再試。",
            d.verify_token
        )));
    }
    let d = sqlx::query_as("UPDATE domains SET verified = 1 WHERE hostname = ? RETURNING *")
        .bind(&d.hostname)
        .fetch_one(&s.db)
        .await?;
    s.routes.reload(&s.db).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_verify",
        Some(hostname),
        me.audit_detail(None).as_deref(),
    )
    .await;
    // Info: (20261219 - Luphia) FR-DOM-05：路由表重新載入會觸發憑證管理檢查（ADR 0016）
    Ok(d)
}

/// Info: (20261219 - Luphia) 綁定設定（FR-DOM-03、FR-DOM-09）
#[derive(Debug, Default, Clone, serde::Deserialize)]
pub struct BindInput {
    pub app_id: Option<String>,
    pub service: Option<String>,
    pub port: Option<u16>,
    /// Info: (20261219 - Luphia) `none`（預設）或 `passthrough`
    pub tls_mode: Option<String>,
    pub tls_port: Option<u16>,
}

/// Info: (20261219 - Luphia) FR-DOM-03、FR-DOM-09、FR-DOM-10：將網域轉向某個 App 的 service:port；`app_id` 為 None 表示解除綁定
pub async fn bind_domain(s: &AppState, me: &CurrentUser, hostname: &str, b: BindInput) -> ApiResult<Domain> {
    require_system(me)?;
    let d = owned_domain(s, me, hostname).await?;
    let tls_mode = b.tls_mode.clone().unwrap_or_else(|| "none".into());
    if tls_mode != "none" && tls_mode != "passthrough" {
        return Err(bad("tls_mode 只能是 none 或 passthrough。"));
    }
    let mut target = None;
    if let Some(app_id) = b.app_id.as_deref() {
        let app = owned_app(s, me, app_id).await?;
        let svc = b
            .service
            .as_deref()
            .ok_or_else(|| bad("缺少 service，請指定要轉發的 service 名稱。"))?;
        let compose = caloud_orchestrator::validate_with(&app.compose_yaml, policy(app.privileged, git_source(&app).as_ref()))
            .map_err(|e| bad(e.to_string()))?;
        if !compose.services.iter().any(|x| x == svc) {
            return Err(bad(format!(
                "App 中沒有 service `{svc}`，可用的 service：{}。",
                compose.services.join("、")
            )));
        }
        if b.port.is_none_or(|p| p == 0) {
            return Err(bad("缺少 port，請指定容器內監聽的 port。"));
        }
        if tls_mode == "passthrough" && b.tls_port.is_none_or(|p| p == 0) {
            return Err(bad("TLS 直通需要指定 App 終結 TLS 的 port，例如 443。"));
        }
        target = Some(target_host(&app, svc));
    }
    let bound = b.app_id.is_some();
    let d: Domain = sqlx::query_as(
        "UPDATE domains SET app_id = ?, service = ?, port = ?, tls_mode = ?, tls_port = ?, target_host = ? WHERE hostname = ? RETURNING *",
    )
    .bind(&b.app_id)
    .bind(if bound { b.service.clone() } else { None })
    .bind(if bound { b.port.map(i64::from) } else { None })
    .bind(if bound { tls_mode.as_str() } else { "none" })
    .bind(if bound && tls_mode == "passthrough" {
        b.tls_port.map(i64::from)
    } else {
        None
    })
    .bind(&target)
    .bind(&d.hostname)
    .fetch_one(&s.db)
    .await?;
    s.routes.reload(&s.db).await?;
    let detail = b.app_id.as_deref().map(|a| {
        if tls_mode == "passthrough" {
            format!("{a}; tls=passthrough")
        } else {
            a.to_string()
        }
    });
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_bind",
        Some(&d.hostname),
        me.audit_detail(detail.as_deref()).as_deref(),
    )
    .await;
    Ok(d)
}

/// Info: (20261219 - Luphia) Edge 對外的位址：IP 池中可用的共用 IP；沒有登記時取網域池萬用字元 DNS 解析到的位址
async fn edge_addresses(s: &AppState) -> std::collections::BTreeSet<String> {
    let shared: Vec<String> = sqlx::query_scalar(
        "SELECT address FROM ip_addresses WHERE location = 'edge' AND usage = 'shared' AND status = 'ready' ORDER BY address",
    )
    .fetch_all(&s.db)
    .await
    .unwrap_or_default();
    if !shared.is_empty() {
        return shared.into_iter().collect();
    }
    let roots: Vec<String> = sqlx::query_scalar("SELECT root FROM domain_pools ORDER BY root")
        .fetch_all(&s.db)
        .await
        .unwrap_or_default();
    for root in roots {
        let probe = format!("caloud-edge-{}.{root}", caloud_auth::new_token()[..8].to_ascii_lowercase());
        if let Ok(a) = user_domains::addresses(s, &probe).await {
            if !a.is_empty() {
                return a;
            }
        }
    }
    Default::default()
}

/// Info: (20261219 - Luphia) 系統服務網域不能開放申請的原因（FR-DOM-16）：只有主網域（例：example.com、example.com.tw）、
/// Info: (20261219 - Luphia) 且不與平臺網域池或主控台網域重疊才行；`None` 表示可以開放（仍需驗證與萬用字元 DNS）
async fn claim_blocker(s: &AppState, hostname: &str) -> ApiResult<Option<String>> {
    let platform: Vec<String> = sqlx::query_scalar("SELECT root FROM domain_pools").fetch_all(&s.db).await?;
    if let Some(p) = platform
        .iter()
        .chain(s.cfg.public_host().iter())
        .find(|p| *p == hostname || user_domains::is_under(hostname, p) || user_domains::is_under(p, hostname))
    {
        return Ok(Some(if p == hostname {
            "這是平臺網域池，請在上方設定".to_string()
        } else {
            format!("與平臺網域 {p} 重疊")
        }));
    }
    if !user_domains::is_apex(hostname) {
        return Ok(Some("子網域不能開放，只有主網域（例如 example.com）可以".into()));
    }
    Ok(None)
}

/// Info: (20261219 - Luphia) 萬用字元 DNS 未就緒
struct DnsIssue {
    /// Info: (20261219 - Luphia) `*.<網域>` 應指向的位址說明
    want: String,
    /// Info: (20261219 - Luphia) 查到的是 Cloudflare 代理位址（紀錄開著橘色雲朵）
    proxied: bool,
}

impl DnsIssue {
    fn message(&self, hostname: &str) -> String {
        if self.proxied {
            format!(
                "*.{hostname} 開著 Cloudflare 代理（橘色雲朵），查到的是 Cloudflare 的位址：請把這筆紀錄改成 DNS only（A／AAAA → {}），生效後再開放。",
                self.want
            )
        } else {
            format!(
                "*.{hostname} 還沒有指到平臺：請在 DNS 新增萬用字元紀錄 *.{hostname}（A／AAAA → {}），生效後再開放。",
                self.want
            )
        }
    }
}

/// Info: (20261219 - Luphia) 萬用字元 DNS：隨機名稱 `caloud-check-<rand>.<網域>` 必須解析到 Edge；就緒時回傳應指向的位址說明
async fn wildcard_dns(s: &AppState, hostname: &str) -> Result<String, DnsIssue> {
    let probe = format!("caloud-check-{}.{hostname}", caloud_auth::new_token()[..8].to_ascii_lowercase());
    let got = user_domains::addresses(s, &probe).await.unwrap_or_default();
    let edge = edge_addresses(s).await;
    let want = if edge.is_empty() {
        "平臺的對外 IP".to_string()
    } else {
        edge.iter().cloned().collect::<Vec<_>>().join("、")
    };
    if !got.is_empty() && (edge.is_empty() || got.is_subset(&edge)) {
        return Ok(want);
    }
    let proxied = !got.is_empty() && got.iter().all(|a| caloud_core::cdn::is_cloudflare(a));
    Err(DnsIssue { want, proxied })
}

/// Info: (20261219 - Luphia) `GET /api/admin/claimable-domains` 的一列：平臺網域池或系統服務網域
#[derive(serde::Serialize)]
pub struct ClaimableDomain {
    pub hostname: String,
    /// Info: (20261219 - Luphia) `pool`（平臺網域池，萬用字元 DNS 與憑證由 Cloudflare 管理）或 `system`（系統服務網域）
    pub source: &'static str,
    pub verified: bool,
    /// Info: (20261219 - Luphia) 開放申請中（網域池：用途含 `claim`；系統服務網域：`domains.claimable`）
    pub claimable: bool,
    /// Info: (20261219 - Luphia) 不能開放的原因；`null` 表示可以開放
    pub blocked: Option<String>,
    /// Info: (20261219 - Luphia) 萬用字元 DNS 是否已指到平臺；清單不查（`null`），單一網域的檢查才查
    pub dns_ok: Option<bool>,
    /// Info: (20261219 - Luphia) 檢查過 DNS 時，`*.<網域>` 應指向的位址
    pub dns_want: Option<String>,
    /// Info: (20261219 - Luphia) 萬用字元紀錄開著 Cloudflare 代理（查到的是 Cloudflare 位址），應改成 DNS only
    pub dns_proxied: bool,
    /// Info: (20261219 - Luphia) 用戶已申請的子網域數
    pub claims: i64,
}

/// Info: (20261219 - Luphia) `GET /api/admin/claimable-domains` 的回應
#[derive(serde::Serialize)]
pub struct ClaimableOverview {
    pub domains: Vec<ClaimableDomain>,
    /// Info: (20261219 - Luphia) 已申請的名稱總數
    pub claimed: i64,
    /// Info: (20261219 - Luphia) 申請過名稱的用戶數
    pub users: i64,
}

async fn claim_counts(s: &AppState) -> ApiResult<HashMap<String, i64>> {
    Ok(
        sqlx::query_as::<_, (String, i64)>("SELECT pool, COUNT(*) FROM domains WHERE scope = 'user' AND pool IS NOT NULL GROUP BY pool")
            .fetch_all(&s.db)
            .await?
            .into_iter()
            .collect(),
    )
}

/// Info: (20261219 - Luphia) 網域池與系統服務網域的列（不查 DNS）
async fn claimable_rows(s: &AppState) -> ApiResult<Vec<ClaimableDomain>> {
    let counts = claim_counts(s).await?;
    let pools: Vec<(String, String)> = sqlx::query_as("SELECT root, purposes FROM domain_pools ORDER BY root")
        .fetch_all(&s.db)
        .await?;
    let mut out: Vec<ClaimableDomain> = pools
        .into_iter()
        .map(|(root, purposes)| ClaimableDomain {
            claimable: serde_json::from_str::<Vec<String>>(&purposes)
                .unwrap_or_default()
                .iter()
                .any(|p| p == claims::PURPOSE),
            claims: counts.get(&root).copied().unwrap_or(0),
            hostname: root,
            source: "pool",
            verified: true,
            blocked: None,
            dns_ok: None,
            dns_want: None,
            dns_proxied: false,
        })
        .collect();
    let rows: Vec<(String, bool, bool)> =
        sqlx::query_as("SELECT hostname, verified, claimable FROM domains WHERE scope = 'system' ORDER BY hostname")
            .fetch_all(&s.db)
            .await?;
    for (hostname, verified, claimable) in rows {
        out.push(ClaimableDomain {
            blocked: claim_blocker(s, &hostname).await?,
            claims: counts.get(&hostname).copied().unwrap_or(0),
            hostname,
            source: "system",
            verified,
            claimable,
            dns_ok: None,
            dns_want: None,
            dns_proxied: false,
        });
    }
    Ok(out)
}

/// Info: (20261219 - Luphia) `GET /api/admin/claimable-domains`（FR-DOM-16）：可開放申請子網域的網域（網域池與系統服務網域）、
/// Info: (20261219 - Luphia) 不能開放的原因與已申請數。不查 DNS，頁面不必等；萬用字元 DNS 用單一網域的檢查。
pub async fn claimable_domains(s: &AppState, me: &CurrentUser) -> ApiResult<ClaimableOverview> {
    require_system(me)?;
    let (claimed, users): (i64, i64) =
        sqlx::query_as("SELECT COUNT(*), COUNT(DISTINCT owner) FROM domains WHERE scope = 'user' AND pool IS NOT NULL")
            .fetch_one(&s.db)
            .await?;
    Ok(ClaimableOverview {
        domains: claimable_rows(s).await?,
        claimed,
        users,
    })
}

/// Info: (20261219 - Luphia) `GET /api/admin/claimable-domains/{hostname}`（FR-DOM-16）：單一網域，並檢查系統服務網域的萬用字元 DNS
pub async fn claimable_domain(s: &AppState, me: &CurrentUser, hostname: &str) -> ApiResult<ClaimableDomain> {
    require_system(me)?;
    let mut d = claimable_rows(s)
        .await?
        .into_iter()
        .find(|d| d.hostname == hostname)
        .ok_or(ApiError::NotFound)?;
    if d.source == "system" && d.verified && (d.blocked.is_none() || d.claimable) {
        match wildcard_dns(s, &d.hostname).await {
            Ok(want) => {
                d.dns_ok = Some(true);
                d.dns_want = Some(want);
            }
            Err(e) => {
                d.dns_ok = Some(false);
                d.dns_want = Some(e.want);
                d.dns_proxied = e.proxied;
            }
        }
    }
    Ok(d)
}

/// Info: (20261219 - Luphia) `PUT /api/domains/{hostname}/claimable`（FR-DOM-16，ADR 0043 補充）：系統服務網域開放用戶申請一層子網域。
/// Info: (20261219 - Luphia) 只有主網域可以開放；開放前確認萬用字元 DNS（`*.<網域>`）已指到 Edge；關閉只停止新的申請，已申請的名稱照常運作。
pub async fn set_domain_claimable(s: &AppState, me: &CurrentUser, hostname: &str, on: bool) -> ApiResult<Domain> {
    require_system(me)?;
    let d = owned_domain(s, me, hostname).await?;
    if on && !d.claimable {
        if let Some(why) = claim_blocker(s, &d.hostname).await? {
            return Err(ApiError::Conflict(format!("{} 不能開放申請子網域：{why}。", d.hostname)));
        }
        if !d.verified {
            return Err(ApiError::Conflict("請先完成網域驗證，再開放申請子網域。".into()));
        }
        if let Err(e) = wildcard_dns(s, &d.hostname).await {
            return Err(ApiError::Conflict(e.message(&d.hostname)));
        }
    }
    sqlx::query("UPDATE domains SET claimable = ? WHERE scope = 'system' AND hostname = ?")
        .bind(on)
        .bind(&d.hostname)
        .execute(&s.db)
        .await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_claimable",
        Some(&d.hostname),
        me.audit_detail(Some(if on { "on" } else { "off" })).as_deref(),
    )
    .await;
    owned_domain(s, me, &d.hostname).await
}

/// Info: (20261219 - Luphia) FR-DOM-01
pub async fn delete_domain(s: &AppState, me: &CurrentUser, hostname: &str) -> ApiResult<()> {
    let d = owned_domain(s, me, hostname).await?;
    // Info: (20261219 - Luphia) 用戶申請的子網域仍在使用：先由用戶釋放，或 Admin 在「用戶網域」移除
    let claimed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM domains WHERE scope = 'user' AND pool = ?")
        .bind(&d.hostname)
        .fetch_one(&s.db)
        .await?;
    if claimed > 0 {
        return Err(ApiError::Conflict(format!(
            "還有 {claimed} 個用戶申請的 {} 子網域，請先關閉開放申請並移除這些名稱。",
            d.hostname
        )));
    }
    sqlx::query("DELETE FROM domains WHERE hostname = ?")
        .bind(&d.hostname)
        .execute(&s.db)
        .await?;
    s.routes.reload(&s.db).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_delete",
        Some(&d.hostname),
        me.audit_detail(None).as_deref(),
    )
    .await;
    Ok(())
}

// Info: (20261219 - Luphia) ───────────────────────── 使用者 ─────────────────────────

/// Info: (20261219 - Luphia) FR-USER-01
pub async fn list_users(s: &AppState, me: &CurrentUser) -> ApiResult<Vec<User>> {
    me.require_admin()?;
    Ok(sqlx::query_as("SELECT * FROM users ORDER BY created_at").fetch_all(&s.db).await?)
}

/// Info: (20261219 - Luphia) FR-USER-02：super_admin 不可被修改、也不可被授予（全站唯一）；只有 super_admin 能授予或撤銷 admin；不可修改自己
/// Info: (20261219 - Luphia) FR-USER-03：停用即撤銷所有 session
pub async fn set_user_role(s: &AppState, me: &CurrentUser, account: &str, role: Role) -> ApiResult<User> {
    me.require_admin()?;
    let account = account.trim().to_ascii_lowercase();
    if account == me.0.account {
        return Err(ApiError::Forbidden);
    }
    let target: User = sqlx::query_as("SELECT * FROM users WHERE account = ?")
        .bind(&account)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)?;
    if target.role == "super_admin" || role == Role::SuperAdmin {
        return Err(ApiError::Forbidden);
    }
    if (target.role == "admin" || role == Role::Admin) && me.role() != Role::SuperAdmin {
        return Err(ApiError::Forbidden);
    }
    let user = sqlx::query_as("UPDATE users SET role = ? WHERE account = ? RETURNING *")
        .bind(role.as_str())
        .bind(&account)
        .fetch_one(&s.db)
        .await?;
    if role == Role::Disabled {
        sqlx::query("DELETE FROM sessions WHERE account = ?")
            .bind(&account)
            .execute(&s.db)
            .await?;
    }
    // Info: (20261219 - Luphia) FR-DOM-13：停用即停止用戶網域的路由，恢復後重新載入
    s.routes.reload(&s.db).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "user_set_role",
        Some(&account),
        me.audit_detail(Some(role.as_str())).as_deref(),
    )
    .await;
    Ok(user)
}
