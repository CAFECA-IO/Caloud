//! Info: (20261219 - Luphia) 系統服務的 volume 交給專案（FR-OPS-30，ADR 0054）：控制面在主機上把系統服務的具名 volume 打成 tar 串流，
//! Info: (20261219 - Luphia) 經節點通道送給專案 production 環境所在的 agent（沿用帶資料遷移的接收流程，ADR 0049），
//! Info: (20261219 - Luphia) 兩端以資料流的 SHA-256 與檔案清單比對。只複製資料；來源不動，成功後不做任何自動的後續動作。
use super::admin::get_node;
use super::deploy;
use super::migrate::{ask, gb, issue, new_id, running_migration, Issue, MAX_BYTES, RELAY_BPS};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::agent::{AgentMsg, ServerMsg, TransferItem, TransferRole, TransferSpec};
use caloud_core::db::audit;
use caloud_core::model::App;
use caloud_core::now;
use caloud_core::subdomain::EnvKind;
use caloud_orchestrator::transfer::{valid_volume_key, HostVolumes};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Info: (20261219 - Luphia) 一次最多搬幾個 volume
const MAX_VOLUMES: usize = 16;

/// Info: (20261219 - Luphia) 來源（系統服務的 volume 名稱）與目標（專案 compose 裡的 volume 名稱）
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Pair {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct Input {
    pub project_id: String,
    #[serde(default)]
    pub volumes: Vec<Pair>,
}

/// Info: (20261219 - Luphia) 一個 volume 的對應與來源的大小
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Item {
    pub from: String,
    pub to: String,
    pub bytes: u64,
    pub files: u64,
}

/// Info: (20261219 - Luphia) 預檢結果
#[derive(Debug, Serialize)]
pub struct Check {
    /// Info: (20261219 - Luphia) 系統服務 compose 裡宣告的具名 volume
    pub app_volumes: Vec<String>,
    /// Info: (20261219 - Luphia) 專案 production 環境的 compose 裡宣告的具名 volume（沒有環境時為空）
    pub project_volumes: Vec<String>,
    /// Info: (20261219 - Luphia) 目標環境與節點（找得到時）
    pub env: Option<String>,
    pub node: Option<String>,
    pub volumes: Vec<Item>,
    pub total_bytes: u64,
    /// Info: (20261219 - Luphia) 預估傳輸時間（秒；經控制面轉送）
    pub eta_secs: u64,
    pub blockers: Vec<Issue>,
}

#[derive(Debug, Serialize)]
pub struct Handover {
    pub id: String,
    pub app: String,
    pub project: String,
    pub env: String,
    pub node: String,
    pub volumes: Vec<Item>,
    /// Info: (20261219 - Luphia) `prepare`｜`transfer`｜`verify`｜`clear`｜`done`
    pub phase: String,
    /// Info: (20261219 - Luphia) `running`｜`done`｜`failed`｜`canceled`
    pub status: String,
    pub bytes_total: i64,
    pub bytes_done: i64,
    /// Info: (20261219 - Luphia) 這次寫入過、失敗後尚未清空的目標 volume
    pub written: Vec<String>,
    pub error: Option<String>,
    pub created_by: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

/// Info: (20261219 - Luphia) 資料列：`volumes`、`written` 以 JSON 文字儲存
#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    app: String,
    project: String,
    env: String,
    node: String,
    volumes: String,
    phase: String,
    status: String,
    bytes_total: i64,
    bytes_done: i64,
    written: String,
    error: Option<String>,
    created_by: Option<String>,
    started_at: i64,
    finished_at: Option<i64>,
}

impl From<Row> for Handover {
    fn from(r: Row) -> Self {
        Handover {
            id: r.id,
            app: r.app,
            project: r.project,
            env: r.env,
            node: r.node,
            volumes: serde_json::from_str(&r.volumes).unwrap_or_default(),
            phase: r.phase,
            status: r.status,
            bytes_total: r.bytes_total,
            bytes_done: r.bytes_done,
            written: serde_json::from_str(&r.written).unwrap_or_default(),
            error: r.error,
            created_by: r.created_by,
            started_at: r.started_at,
            finished_at: r.finished_at,
        }
    }
}

const COLUMNS: &str =
    "id, app, project, env, node, volumes, phase, status, bytes_total, bytes_done, written, error, created_by, started_at, finished_at";

/// Info: (20261219 - Luphia) compose 頂層宣告的具名 volume
fn compose_volumes(compose: &str) -> Vec<String> {
    let doc: serde_yaml::Value = serde_yaml::from_str(compose).unwrap_or_default();
    doc.get("volumes")
        .and_then(|v| v.as_mapping())
        .map(|m| m.keys().filter_map(|k| k.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn host(s: &AppState) -> Option<HostVolumes> {
    s.cfg.helper_image.as_ref().map(|img| HostVolumes {
        docker_bin: s.cfg.docker_bin.clone(),
        helper_image: img.clone(),
    })
}

async fn get_app(s: &AppState, id: &str) -> ApiResult<App> {
    sqlx::query_as("SELECT * FROM apps WHERE id = ?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)
}

async fn running(s: &AppState) -> ApiResult<Option<String>> {
    Ok(sqlx::query_scalar("SELECT id FROM app_handovers WHERE status = 'running' LIMIT 1")
        .fetch_optional(&s.db)
        .await?)
}

/// Info: (20261219 - Luphia) 目標 volume 是否沒有任何檔案（不存在也算）：以 agent 的清單查詢；查不出來時回傳原因
async fn target_empty(s: &AppState, node: &str, env: &str, name: &str) -> Result<bool, String> {
    let req = new_id();
    let msg = ServerMsg::Manifest {
        req: req.clone(),
        env_id: env.into(),
        volume: name.into(),
    };
    match ask(s, node, &req, msg, Duration::from_secs(60)).await {
        Ok(AgentMsg::ManifestDone { error: Some(e), .. }) if e.contains("找不到 volume") => Ok(true),
        Ok(AgentMsg::ManifestDone { error: Some(e), .. }) => Err(e),
        Ok(AgentMsg::ManifestDone { files, .. }) => Ok(files == 0),
        Ok(_) => Err("回應格式錯誤。".into()),
        // Info: (20261219 - Luphia) 60 秒內算不完：裡面一定有資料
        Err(_) => Ok(false),
    }
}

struct Plan {
    check: Check,
    app: App,
    env: Option<String>,
    node: Option<String>,
}

async fn plan(s: &AppState, app_id: &str, input: &Input) -> ApiResult<Plan> {
    let app = get_app(s, app_id).await?;
    let project = super::projects::get_project(s, &input.project_id).await?;
    let app_volumes = compose_volumes(&app.compose_yaml);
    let mut blockers = Vec::new();
    let hv = host(s);
    if hv.is_none() {
        blockers.push(issue("config", "控制面沒有設定輔助映像（CALOUD_HELPER_IMAGE），不能搬 volume。"));
    }
    if app.status != "stopped" {
        blockers.push(issue("app_running", "系統服務必須先停止，資料才不會在複製時變動。"));
    }
    if let Some(b) = running(s).await? {
        blockers.push(issue("busy", format!("已有其他搬遷正在進行（{b}），同時只能進行一筆。")));
    }
    if running_migration(s).await?.is_some() {
        blockers.push(issue("busy", "有環境正在遷移，請等它完成。"));
    }

    // Info: (20261219 - Luphia) 目標：專案的 production 環境，已部署過而且暫停中
    let env = deploy::env_of(s, &project.id, EnvKind::Production).await?;
    let mut project_volumes = Vec::new();
    let mut node_name = None;
    let mut disk_free = None;
    let mut online = false;
    match &env {
        None => blockers.push(issue(
            "no_env",
            "專案還沒有 production 環境：請先部署一次（volume 從空的開始），再暫停專案。",
        )),
        Some(e) => {
            let compose: String = sqlx::query_scalar("SELECT compose FROM environments WHERE subdomain = ?")
                .bind(&e.subdomain)
                .fetch_one(&s.db)
                .await?;
            project_volumes = compose_volumes(&compose);
            if e.status != "paused" {
                blockers.push(issue(
                    "not_paused",
                    "專案必須是暫停中：容器停止後才能寫入它的 volume。請在專案頁暫停專案。",
                ));
            }
            match get_node(s, &e.node).await {
                Ok(n) => {
                    online = s.agents.is_connected(&e.node);
                    if !online {
                        blockers.push(issue("node_offline", format!("環境所在的節點 {} 離線，無法接收資料。", n.name)));
                    }
                    disk_free = Some(n.specs.disk_free_bytes);
                    node_name = Some(n.name);
                }
                Err(_) => blockers.push(issue("node_offline", "找不到環境所在的節點。")),
            }
        }
    }

    // Info: (20261219 - Luphia) volume 的對應
    let mut items = Vec::new();
    if input.volumes.is_empty() {
        blockers.push(issue("volumes", "請選擇要搬的 volume。"));
    }
    if input.volumes.len() > MAX_VOLUMES {
        blockers.push(issue("volumes", format!("一次最多搬 {MAX_VOLUMES} 個 volume。")));
    }
    let mut seen_from = HashSet::new();
    let mut seen_to = HashSet::new();
    for p in input.volumes.iter().take(MAX_VOLUMES) {
        if !valid_volume_key(&p.from) || !valid_volume_key(&p.to) {
            blockers.push(issue("volumes", format!("volume 名稱格式錯誤：`{}` → `{}`。", p.from, p.to)));
            continue;
        }
        if !seen_from.insert(p.from.clone()) || !seen_to.insert(p.to.clone()) {
            blockers.push(issue("volumes", format!("`{}` → `{}`：同一個 volume 不能出現兩次。", p.from, p.to)));
            continue;
        }
        if !app_volumes.contains(&p.from) {
            blockers.push(issue("source", format!("系統服務的 compose 沒有宣告 volume `{}`。", p.from)));
            continue;
        }
        if env.is_some() && !project_volumes.contains(&p.to) {
            blockers.push(issue(
                "target",
                format!("專案的 compose 沒有宣告 volume `{}`，搬過去也用不到。", p.to),
            ));
        }
        let mut item = Item {
            from: p.from.clone(),
            to: p.to.clone(),
            bytes: 0,
            files: 0,
        };
        if let Some(hv) = &hv {
            match hv.size(&caloud_core::project_name(&app.id), &p.from).await {
                Ok((bytes, files)) => (item.bytes, item.files) = (bytes, files),
                Err(m) => blockers.push(issue("source", format!("`{}`：{m}", p.from))),
            }
        }
        if let (Some(e), true) = (&env, online) {
            let name = format!("caloud-env-{}_{}", e.subdomain, p.to);
            match target_empty(s, &e.node, &e.subdomain, &name).await {
                Ok(true) => {}
                Ok(false) => blockers.push(issue(
                    "target_not_empty",
                    format!(
                        "專案的 volume `{}` 裡已經有資料（第一次部署時服務寫入的初始資料也算），不會覆寫。確定不需要後請先清空它。",
                        p.to
                    ),
                )),
                Err(m) => blockers.push(issue("target", format!("無法查詢專案的 volume `{}`：{m}", p.to))),
            }
        }
        items.push(item);
    }
    let total_bytes: u64 = items.iter().map(|v| v.bytes).sum();
    if total_bytes > MAX_BYTES {
        blockers.push(issue(
            "too_large",
            format!("volume 合計 {}，超過上限 {}。", gb(total_bytes), gb(MAX_BYTES)),
        ));
    }
    if let Some(free) = disk_free {
        if total_bytes > 0 && free < total_bytes / 5 * 6 {
            blockers.push(issue(
                "disk",
                format!(
                    "目標節點的磁碟剩餘 {}，需要至少 {}（資料的 1.2 倍）。",
                    gb(free),
                    gb(total_bytes / 5 * 6)
                ),
            ));
        }
    }
    let check = Check {
        app_volumes,
        project_volumes,
        env: env.as_ref().map(|e| e.subdomain.clone()),
        node: node_name,
        volumes: items,
        total_bytes,
        // Info: (20261219 - Luphia) 傳輸之外，每個 volume 兩端各算一次清單（以相同的速度估計）
        eta_secs: total_bytes / RELAY_BPS * 2 + 30,
        blockers,
    };
    Ok(Plan {
        check,
        app,
        node: env.as_ref().map(|e| e.node.clone()),
        env: env.map(|e| e.subdomain),
    })
}

/// Info: (20261219 - Luphia) `POST /api/admin/apps/{id}/handover/check`
pub async fn check(s: &AppState, me: &CurrentUser, app_id: &str, input: Input) -> ApiResult<Check> {
    me.require_admin()?;
    Ok(plan(s, app_id, &input).await?.check)
}

async fn get(s: &AppState, id: &str) -> ApiResult<Handover> {
    let row: Option<Row> = sqlx::query_as(&format!("SELECT {COLUMNS} FROM app_handovers WHERE id = ?"))
        .bind(id)
        .fetch_optional(&s.db)
        .await?;
    row.map(Handover::from).ok_or(ApiError::NotFound)
}

/// Info: (20261219 - Luphia) `GET /api/admin/apps/{id}/handovers`：最近的搬遷（新的在前，最多 20 筆）
pub async fn list(s: &AppState, me: &CurrentUser, app_id: &str) -> ApiResult<Vec<Handover>> {
    me.require_admin()?;
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM app_handovers WHERE app = ? ORDER BY started_at DESC, rowid DESC LIMIT 20"
    ))
    .bind(app_id)
    .fetch_all(&s.db)
    .await?;
    Ok(rows.into_iter().map(Handover::from).collect())
}

/// Info: (20261219 - Luphia) 進行中搬遷的取消旗標
static CANCELS: std::sync::LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = std::sync::LazyLock::new(Default::default);

/// Info: (20261219 - Luphia) `POST /api/admin/handovers/{id}/cancel`：取消進行中的搬遷（視為失敗，清空已寫入的目標）
pub async fn cancel(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Handover> {
    me.require_admin()?;
    let h = get(s, id).await?;
    if h.status != "running" {
        return Err(ApiError::Conflict("這筆搬遷已經結束。".into()));
    }
    match CANCELS.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
        Some(f) => f.store(true, Ordering::SeqCst),
        None => return Err(ApiError::Conflict("這筆搬遷已經結束。".into())),
    }
    get(s, id).await
}

/// Info: (20261219 - Luphia) `POST /api/admin/apps/{id}/handover`：預檢通過後在背景開始
pub async fn start(s: &AppState, me: &CurrentUser, app_id: &str, input: Input) -> ApiResult<Handover> {
    me.require_admin()?;
    let Plan { check, app, env, node } = plan(s, app_id, &input).await?;
    if let Some(b) = check.blockers.first() {
        return Err(ApiError::Conflict(b.text.clone()));
    }
    let (Some(env), Some(node), Some(hv)) = (env, node, host(s)) else {
        return Err(ApiError::Conflict("找不到目標環境。".into()));
    };
    let id = new_id();
    sqlx::query(
        "INSERT INTO app_handovers (id, app, project, env, node, volumes, phase, status, bytes_total, created_by, started_at) \
         VALUES (?, ?, ?, ?, ?, ?, 'prepare', 'running', ?, ?, ?)",
    )
    .bind(&id)
    .bind(&app.id)
    .bind(&input.project_id)
    .bind(&env)
    .bind(&node)
    .bind(serde_json::to_string(&check.volumes).unwrap_or_default())
    .bind(check.total_bytes as i64)
    .bind(&me.0.account)
    .bind(now())
    .execute(&s.db)
    .await?;
    let pairs: Vec<String> = check.volumes.iter().map(|v| format!("{}→{}", v.from, v.to)).collect();
    let note = format!(
        "{} → project {} ({env}); volumes={}; {}",
        app.name,
        input.project_id,
        pairs.join(","),
        gb(check.total_bytes)
    );
    audit(
        &s.db,
        Some(&me.0.account),
        "app_handover",
        Some(&app.id),
        me.audit_detail(Some(&note)).as_deref(),
    )
    .await;
    let flag = Arc::new(AtomicBool::new(false));
    CANCELS.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), flag.clone());
    let run = Run {
        s: s.clone(),
        id: id.clone(),
        app,
        env,
        node,
        hv,
        items: check.volumes,
        by: me.0.account.clone(),
        cancel: flag,
    };
    tokio::spawn(run.go());
    get(s, &id).await
}

/// Info: (20261219 - Luphia) `POST /api/admin/handovers/{id}/clear`：清空失敗或取消後留下的目標 volume
pub async fn clear(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Handover> {
    me.require_admin()?;
    let h = get(s, id).await?;
    if !matches!(h.status.as_str(), "failed" | "canceled") {
        return Err(ApiError::Conflict("只有失敗或取消的搬遷可以清空目標。".into()));
    }
    if h.written.is_empty() {
        return Ok(h);
    }
    let Some(hv) = host(s) else {
        return Err(ApiError::Conflict("控制面沒有設定輔助映像（CALOUD_HELPER_IMAGE）。".into()));
    };
    if !s.agents.is_connected(&h.node) {
        return Err(ApiError::Conflict("環境所在的節點離線，無法清空。".into()));
    }
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM environments WHERE subdomain = ?")
        .bind(&h.env)
        .fetch_optional(&s.db)
        .await?;
    if status.as_deref() != Some("paused") {
        return Err(ApiError::Conflict("專案必須是暫停中才能清空它的 volume。".into()));
    }
    let mut left = h.written.clone();
    for to in &h.written {
        clear_target(s, &hv, &h.node, &h.env, to)
            .await
            .map_err(|m| ApiError::Conflict(format!("清空 `{to}` 失敗：{m}")))?;
        left.retain(|x| x != to);
        set_written(s, id, &left).await;
    }
    audit(
        &s.db,
        Some(&me.0.account),
        "app_handover_clear",
        Some(&h.app),
        me.audit_detail(Some(&format!("{id}; volumes={}", h.written.join(",")))).as_deref(),
    )
    .await;
    get(s, id).await
}

#[derive(Debug, Default, Deserialize)]
pub struct ClearInput {
    pub project_id: String,
    /// Info: (20261219 - Luphia) 專案 compose 裡的 volume 名稱
    pub volume: String,
    #[serde(default)]
    pub confirm: bool,
}

/// Info: (20261219 - Luphia) `POST /api/admin/apps/{id}/handover/clear-target`：清空專案的一個 volume（刪除裡面全部的資料）。
/// Info: (20261219 - Luphia) 專案第一次部署時服務通常已經在 volume 裡寫了初始資料，搬遷前要先明確清空；需要 `confirm: true`。
pub async fn clear_volume(s: &AppState, me: &CurrentUser, app_id: &str, input: ClearInput) -> ApiResult<serde_json::Value> {
    me.require_admin()?;
    let app = get_app(s, app_id).await?;
    let project = super::projects::get_project(s, &input.project_id).await?;
    if !input.confirm {
        return Err(ApiError::BadRequest(
            "清空會刪除這個 volume 裡全部的資料，請帶 confirm: true 確認。".into(),
        ));
    }
    let Some(hv) = host(s) else {
        return Err(ApiError::Conflict("控制面沒有設定輔助映像（CALOUD_HELPER_IMAGE）。".into()));
    };
    if running(s).await?.is_some() {
        return Err(ApiError::Conflict("有搬遷正在進行，請等它完成。".into()));
    }
    let Some(e) = deploy::env_of(s, &project.id, EnvKind::Production).await? else {
        return Err(ApiError::Conflict("專案還沒有 production 環境。".into()));
    };
    if e.status != "paused" {
        return Err(ApiError::Conflict("專案必須是暫停中才能清空它的 volume。".into()));
    }
    if !s.agents.is_connected(&e.node) {
        return Err(ApiError::Conflict("環境所在的節點離線，無法清空。".into()));
    }
    let compose: String = sqlx::query_scalar("SELECT compose FROM environments WHERE subdomain = ?")
        .bind(&e.subdomain)
        .fetch_one(&s.db)
        .await?;
    if !valid_volume_key(&input.volume) || !compose_volumes(&compose).contains(&input.volume) {
        return Err(ApiError::BadRequest(format!("專案的 compose 沒有宣告 volume `{}`。", input.volume)));
    }
    clear_target(s, &hv, &e.node, &e.subdomain, &input.volume)
        .await
        .map_err(|m| ApiError::Conflict(format!("清空 `{}` 失敗：{m}", input.volume)))?;
    let note = format!(
        "project {} ({}); volume={}; for app {}",
        project.id, e.subdomain, input.volume, app.name
    );
    audit(
        &s.db,
        Some(&me.0.account),
        "app_handover_clear_target",
        Some(&app.id),
        me.audit_detail(Some(&note)).as_deref(),
    )
    .await;
    Ok(serde_json::json!({ "cleared": input.volume }))
}

async fn set_written(s: &AppState, id: &str, written: &[String]) {
    let _ = sqlx::query("UPDATE app_handovers SET written = ? WHERE id = ?")
        .bind(serde_json::to_string(written).unwrap_or_default())
        .bind(id)
        .execute(&s.db)
        .await;
}

/// Info: (20261219 - Luphia) 控制面 → agent 的一次傳輸：agent 以 `receive` 收下（level 0 先清空），兩端的位元組數與 SHA-256 必須一致。
/// Info: (20261219 - Luphia) `write` 把資料寫進 stream，回傳（位元組數, SHA-256）。
async fn send_to_agent<F, Fut>(s: &AppState, node: &str, env: &str, target: &str, write: F) -> Result<u64, String>
where
    F: FnOnce(caloud_core::tunnel::WriteOnly<tokio_yamux::StreamHandle>) -> Fut,
    Fut: std::future::Future<
        Output = (
            Result<(u64, String), String>,
            caloud_core::tunnel::WriteOnly<tokio_yamux::StreamHandle>,
        ),
    >,
{
    let id = new_id();
    let mut rx = s.agents.subscribe(&id);
    s.agents.send(
        node,
        ServerMsg::Transfer {
            spec: Box::new(TransferSpec {
                id: id.clone(),
                env_id: env.to_string(),
                item: TransferItem::Volume {
                    name: target.to_string(),
                    level: 0,
                },
                role: TransferRole::Receive,
                expires_at: now() + 600,
            }),
        },
    );
    let fail = |m: String| {
        s.agents.send(node, ServerMsg::CancelTransfer { id: id.clone() });
        s.agents.unsubscribe(&id);
        m
    };
    // Info: (20261219 - Luphia) agent 登記後才接得上：ERR 時稍候重試
    let mut stream = None;
    for _ in 0..50 {
        match s.tunnels.open_transfer(node, &id).await {
            Ok(st) => {
                stream = Some(st);
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    }
    let Some(stream) = stream else {
        return Err(fail("無法開啟到節點的資料流。".into()));
    };
    // Info: (20261219 - Luphia) 寫入端只寫不讀：要處理接收端的 window update（ADR 0049 補充）
    let (sent, mut w) = write(caloud_core::tunnel::WriteOnly(stream)).await;
    let _ = tokio::io::AsyncWriteExt::shutdown(&mut w).await;
    let (bytes, sha) = match sent {
        Ok(x) => x,
        Err(m) => return Err(fail(m)),
    };
    // Info: (20261219 - Luphia) 等 agent 收完；5 分鐘沒有消息視為中斷
    let got = loop {
        match tokio::time::timeout(Duration::from_secs(300), rx.recv()).await {
            Ok(Some((_, AgentMsg::TransferDone { bytes, sha256, error, .. }))) => break Ok((bytes, sha256, error)),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break Err("節點沒有回報接收結果。".to_string()),
        }
    };
    drop(w);
    let (rb, rsha, err) = match got {
        Ok(x) => x,
        Err(m) => return Err(fail(m)),
    };
    s.agents.unsubscribe(&id);
    if let Some(e) = err {
        return Err(e);
    }
    if rb != bytes || rsha != sha {
        return Err(format!("兩端資料不一致（送出 {bytes} 位元組、收到 {rb} 位元組）。"));
    }
    Ok(bytes)
}

/// Info: (20261219 - Luphia) 清空目標 volume：送一份空的 level 0 封存
async fn clear_target(s: &AppState, hv: &HostVolumes, node: &str, env: &str, to: &str) -> Result<(), String> {
    let target = format!("caloud-env-{env}_{to}");
    send_to_agent(s, node, env, &target, |mut w| async move {
        let r = hv.export_empty(&mut w).await;
        (r, w)
    })
    .await
    .map(|_| ())
}

/// Info: (20261219 - Luphia) 一筆進行中的搬遷
struct Run {
    s: AppState,
    id: String,
    app: App,
    env: String,
    node: String,
    hv: HostVolumes,
    items: Vec<Item>,
    by: String,
    cancel: Arc<AtomicBool>,
}

impl Run {
    async fn go(self) {
        let r = self.steps().await;
        CANCELS.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
        match r {
            Ok(()) => self.finish().await,
            Err(m) => self.fail(m).await,
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    async fn phase(&self, phase: &str) {
        let _ = sqlx::query("UPDATE app_handovers SET phase = ? WHERE id = ?")
            .bind(phase)
            .bind(&self.id)
            .execute(&self.s.db)
            .await;
    }

    async fn steps(&self) -> Result<(), String> {
        let s = &self.s;
        let project = caloud_core::project_name(&self.app.id);
        let mut written: Vec<String> = Vec::new();
        let mut done_bytes = 0u64;
        for item in &self.items {
            if self.cancelled() {
                return Err("已取消。".into());
            }
            // Info: (20261219 - Luphia) 狀態在這段期間不能改變：系統服務停止、專案暫停
            let app_status: Option<String> = sqlx::query_scalar("SELECT status FROM apps WHERE id = ?")
                .bind(&self.app.id)
                .fetch_optional(&s.db)
                .await
                .map_err(|e| e.to_string())?;
            let env_status: Option<String> = sqlx::query_scalar("SELECT status FROM environments WHERE subdomain = ?")
                .bind(&self.env)
                .fetch_optional(&s.db)
                .await
                .map_err(|e| e.to_string())?;
            if app_status.as_deref() != Some("stopped") || env_status.as_deref() != Some("paused") {
                return Err("搬遷期間系統服務被啟動或專案被恢復，已中止。".into());
            }

            self.phase("transfer").await;
            // Info: (20261219 - Luphia) 先記下會寫入的目標：之後任何失敗都知道要清空哪些
            written.push(item.to.clone());
            set_written(s, &self.id, &written).await;
            let target = format!("caloud-env-{}_{}", self.env, item.to);
            let sent = Arc::new(AtomicU64::new(0));
            // Info: (20261219 - Luphia) 進度：另一個工作每 2 秒把累計位元組數寫進資料庫
            let ticker = {
                let (db, id, sent) = (s.db.clone(), self.id.clone(), sent.clone());
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        let _ = sqlx::query("UPDATE app_handovers SET bytes_done = ? WHERE id = ?")
                            .bind((done_bytes + sent.load(Ordering::Relaxed)) as i64)
                            .bind(&id)
                            .execute(&db)
                            .await;
                    }
                })
            };
            let (hv, cancel, from) = (&self.hv, &self.cancel, &item.from);
            let project_ref = &project;
            let counter = sent.clone();
            let r = send_to_agent(s, &self.node, &self.env, &target, |mut w| async move {
                let r = hv
                    .export(project_ref, from, &mut w, |n| {
                        counter.store(n, Ordering::Relaxed);
                        !cancel.load(Ordering::SeqCst)
                    })
                    .await;
                (r, w)
            })
            .await;
            ticker.abort();
            let bytes = r.map_err(|m| format!("`{}` 傳輸失敗：{m}", item.from))?;
            done_bytes += bytes;
            let _ = sqlx::query("UPDATE app_handovers SET bytes_done = ? WHERE id = ?")
                .bind(done_bytes as i64)
                .bind(&self.id)
                .execute(&s.db)
                .await;

            // Info: (20261219 - Luphia) 兩端各算檔案清單摘要，一致才算完成
            self.phase("verify").await;
            let src = self
                .hv
                .manifest(&project, &item.from)
                .await
                .map_err(|m| format!("`{}`：{m}", item.from))?;
            let req = new_id();
            let msg = ServerMsg::Manifest {
                req: req.clone(),
                env_id: self.env.clone(),
                volume: target.clone(),
            };
            let dst = match ask(s, &self.node, &req, msg, Duration::from_secs(3600)).await? {
                AgentMsg::ManifestDone { error: Some(e), .. } => return Err(format!("`{}`：{e}", item.to)),
                AgentMsg::ManifestDone { files, bytes, digest, .. } => (files, bytes, digest),
                _ => return Err("回應格式錯誤。".into()),
            };
            if src != dst {
                return Err(format!(
                    "`{}` → `{}` 比對不一致（來源 {} 個檔案 {} 位元組，目標 {} 個檔案 {} 位元組）。",
                    item.from, item.to, src.0, src.1, dst.0, dst.1
                ));
            }
        }
        Ok(())
    }

    async fn finish(&self) {
        let s = &self.s;
        let _ = sqlx::query("UPDATE app_handovers SET status = 'done', phase = 'done', written = '[]', finished_at = ? WHERE id = ?")
            .bind(now())
            .bind(&self.id)
            .execute(&s.db)
            .await;
        tracing::info!(app = %self.app.id, env = %self.env, handover = %self.id, "app volumes handed over");
        audit(
            &s.db,
            Some(&self.by),
            "app_handover_done",
            Some(&self.app.id),
            Some(&format!("{}; {} volume(s)", self.id, self.items.len())),
        )
        .await;
    }

    /// Info: (20261219 - Luphia) 失敗或取消：清空這次寫入的目標 volume；來源不動
    async fn fail(&self, error: String) {
        let s = &self.s;
        let cancelled = self.cancelled();
        tracing::warn!(app = %self.app.id, env = %self.env, handover = %self.id, %error, "app volume handover failed");
        self.phase("clear").await;
        let written: Vec<String> = sqlx::query_scalar::<_, String>("SELECT written FROM app_handovers WHERE id = ?")
            .bind(&self.id)
            .fetch_optional(&s.db)
            .await
            .ok()
            .flatten()
            .and_then(|w| serde_json::from_str(&w).ok())
            .unwrap_or_default();
        let mut left = written.clone();
        let mut note = String::new();
        for to in &written {
            match clear_target(s, &self.hv, &self.node, &self.env, to).await {
                Ok(()) => left.retain(|x| x != to),
                Err(m) => note = format!("；目標 volume `{to}` 沒有清空（{m}），請在後台清空後再試"),
            }
        }
        set_written(s, &self.id, &left).await;
        let text: String = format!("{error}{note}").chars().take(1000).collect();
        let _ = sqlx::query("UPDATE app_handovers SET status = ?, error = ?, finished_at = ? WHERE id = ?")
            .bind(if cancelled { "canceled" } else { "failed" })
            .bind(&text)
            .bind(now())
            .bind(&self.id)
            .execute(&s.db)
            .await;
        audit(
            &s.db,
            Some(&self.by),
            if cancelled {
                "app_handover_canceled"
            } else {
                "app_handover_failed"
            },
            Some(&self.app.id),
            Some(&format!("{}; {text}", self.id)),
        )
        .await;
    }
}

/// Info: (20261219 - Luphia) 控制面啟動時：上次執行中的搬遷已經中斷，標為失敗；目標可能留有不完整的資料，由 Admin 在後台清空
pub async fn recover(s: &AppState) {
    let r = sqlx::query(
        "UPDATE app_handovers SET status = 'failed', error = '搬遷因 Caloud 重新啟動而中斷；目標 volume 可能留有不完整的資料，請清空後再試。', \
         finished_at = ? WHERE status = 'running'",
    )
    .bind(now())
    .execute(&s.db)
    .await;
    if let Err(e) = r {
        tracing::error!(error = %e, "handover recover failed");
    }
}

#[cfg(test)]
mod tests {
    use super::compose_volumes;

    // Info: (20261219 - Luphia) FR-OPS-30：只列出 compose 頂層宣告的具名 volume
    #[test]
    fn compose_volumes_lists_top_level_names() {
        let y = "services:\n  node:\n    image: x\n    volumes: [chain3:/data, ./host:/h]\nvolumes:\n  chain3:\n  drone2: {}\n";
        assert_eq!(compose_volumes(y), ["chain3", "drone2"]);
        assert!(compose_volumes("services: {a: {image: x}}").is_empty());
        assert!(compose_volumes("not: [valid").is_empty());
    }
}
