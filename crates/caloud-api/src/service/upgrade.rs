//! Info: (20261219 - Luphia) 從管理介面更新 Runner（FR-OPS-28、FR-OPS-29，[ADR 0051](../../../../docs/adr/0051-runner-upgrade.md)）。
//!
//! Info: (20261219 - Luphia) 一次只更新一台：`queued`（批次排隊）→ `waiting`（等節點上進行中的工作完成）→ `running`（已送出 `upgrade`）
//! Info: (20261219 - Luphia) → `done`／`failed`／`rolled_back`；`queued`、`waiting` 可取消。更新中的節點不接新工作。
//! Info: (20261219 - Luphia) 新 agent 以控制面的版本重新連線且隔離自我檢查通過即完成；agent 回報失敗、換回舊版或 10 分鐘內沒有完成即失敗，
//! Info: (20261219 - Luphia) 同一批次其餘節點停止。自動更新每天在設定的當地時間建立一個批次。
use super::admin::{get_node, Node};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::agent::{NodeSpecs, ServerMsg, CAP_UPGRADE};
use caloud_core::db::audit;
use caloud_core::{build, now};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// Info: (20261219 - Luphia) 送出更新後多久沒有完成視為失敗（腳本最多等 3 分鐘，另含下載與套用設定）
pub const RUNNING_TIMEOUT_SECS: i64 = 10 * 60;
const SWEEP_EVERY: Duration = Duration::from_secs(10);
/// Info: (20261219 - Luphia) 自動更新只在設定時間後的這段時間內開始（控制面停機錯過時，隔天再做）
const AUTO_WINDOW_SECS: i64 = 3 * 3600;

const ACTIVE: &str = "('queued', 'waiting', 'running')";

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct NodeUpgrade {
    pub id: String,
    pub node: String,
    pub from_commit: Option<String>,
    pub to_commit: String,
    pub status: String,
    pub trigger: String,
    pub batch: Option<String>,
    pub seq: i64,
    pub waiting_reason: Option<String>,
    pub error: Option<String>,
    pub created_by: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

/// Info: (20261219 - Luphia) 控制面提供給 Runner 的 agent 執行檔（ADR 0018 補充）
pub fn agent_binary(s: &AppState) -> Option<PathBuf> {
    if let Some(p) = &s.cfg.agent_binary {
        return Some(p.clone());
    }
    Some(std::env::current_exe().ok()?.parent()?.join("caloud-agent"))
}

pub fn script_sha256() -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, crate::assets::RUNNER_SETUP.as_bytes()))
}

async fn agent_sha256(s: &AppState) -> Option<String> {
    let bytes = tokio::fs::read(agent_binary(s)?).await.ok()?;
    (bytes.starts_with(b"\x7fELF")).then(|| hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes)))
}

/// Info: (20261219 - Luphia) 節點的 agent 是否與控制面同版
pub fn up_to_date(specs: &NodeSpecs) -> bool {
    specs.agent_commit.as_deref() == Some(build::COMMIT)
}

fn capable(specs: &NodeSpecs) -> bool {
    specs.capabilities.iter().any(|c| c == CAP_UPGRADE)
}

// Info: (20261219 - Luphia) ───────────────────────── 前置檢查 ─────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct Blocker {
    pub code: String,
    pub message: String,
}

fn blocker(code: &str, message: impl Into<String>) -> Blocker {
    Blocker {
        code: code.into(),
        message: message.into(),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Preflight {
    pub node: String,
    pub name: String,
    pub current: Option<String>,
    pub target: String,
    /// Info: (20261219 - Luphia) 不能更新的原因
    pub blockers: Vec<Blocker>,
    /// Info: (20261219 - Luphia) 節點上進行中的工作：更新會等它們完成
    pub busy: Vec<String>,
    /// Info: (20261219 - Luphia) 舊版 agent：在主機上手動執行的指令
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual_command: Option<String>,
}

/// Info: (20261219 - Luphia) 節點上進行中的工作（部署、驗證、遷移）；更新要等它們完成
pub async fn busy(s: &AppState, node: &str) -> ApiResult<Vec<String>> {
    let mut out = Vec::new();
    let deploys: Vec<(String, String)> = sqlx::query_as(
        "SELECT d.env, e.kind FROM deployments d JOIN environments e ON e.subdomain = d.env \
         WHERE d.status = 'in_progress' AND e.node = ?",
    )
    .bind(node)
    .fetch_all(&s.db)
    .await?;
    out.extend(deploys.into_iter().map(|(env, kind)| format!("部署 {env}（{kind}）")));
    // Info: (20270102 - Luphia) FR-OPS-51 寬限期內禁止升級中斷舊槽回收。
    let slots: Vec<String> = sqlx::query_scalar("SELECT subdomain FROM slot_upgrade_blockers WHERE node=?")
        .bind(node)
        .fetch_all(&s.db)
        .await?;
    out.extend(slots.into_iter().map(|id| format!("槽位回收 {id}")));
    let verifies: Vec<String> = sqlx::query_scalar("SELECT id FROM verifications WHERE status IN ('queued', 'running') AND node = ?")
        .bind(node)
        .fetch_all(&s.db)
        .await?;
    out.extend(verifies.into_iter().map(|v| format!("驗證 {}", &v[..v.len().min(8)])));
    let migrations: Vec<String> =
        sqlx::query_scalar("SELECT env FROM env_migrations WHERE status = 'running' AND (from_node = ?1 OR to_node = ?1)")
            .bind(node)
            .fetch_all(&s.db)
            .await?;
    out.extend(migrations.into_iter().map(|e| format!("遷移 {e}")));
    // Info: (20261231 - Luphia) FR-ENV-06 更新必須等待擷取與還原完成，避免丟失傳輸串流。
    let checks: Vec<String> = sqlx::query_scalar("SELECT env FROM backup_jobs WHERE node = ? AND finished_at IS NULL")
        .bind(node)
        .fetch_all(&s.db)
        .await?;
    out.extend(checks.into_iter().map(|e| format!("備份查核 {e}")));
    Ok(out)
}

async fn active_for(s: &AppState, node: &str) -> ApiResult<Option<NodeUpgrade>> {
    Ok(sqlx::query_as(&format!(
        "SELECT * FROM node_upgrades WHERE node = ? AND status IN {ACTIVE} ORDER BY created_at DESC LIMIT 1"
    ))
    .bind(node)
    .fetch_optional(&s.db)
    .await?)
}

/// Info: (20261219 - Luphia) 節點是否正在更新（`running`）：不接新工作
pub(crate) async fn upgrading(s: &AppState, node: &str) -> ApiResult<bool> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM node_upgrades WHERE node = ? AND status = 'running'")
        .bind(node)
        .fetch_one(&s.db)
        .await?;
    Ok(n > 0)
}

async fn check(s: &AppState, n: &Node, have_agent: bool) -> ApiResult<Preflight> {
    let mut blockers = Vec::new();
    let mut manual = None;
    if up_to_date(&n.specs) {
        blockers.push(blocker("up_to_date", "agent 已是控制面的版本。"));
    } else if !capable(&n.specs) {
        let cmd = format!(
            "sudo /usr/local/lib/caloud/runner-setup.sh install --server {}",
            s.cfg.public_origin.trim_end_matches('/')
        );
        blockers.push(blocker(
            "unsupported",
            "這台的 agent 版本不支援從管理介面更新，請在主機上執行一次下方指令；之後就能從這裡更新。",
        ));
        manual = Some(cmd);
    }
    if !s.agents.is_connected(&n.id) {
        blockers.push(blocker("offline", "節點目前離線。"));
    }
    if !have_agent {
        blockers.push(blocker("no_agent", "控制面沒有附帶 caloud-agent 執行檔。"));
    }
    if let Some(u) = active_for(s, &n.id).await? {
        blockers.push(blocker(
            "active",
            match u.status.as_str() {
                "running" => "這台正在更新。",
                "waiting" => "這台已排定更新，正在等待進行中的工作完成。",
                _ => "這台已在更新佇列中。",
            },
        ));
    }
    Ok(Preflight {
        node: n.id.clone(),
        name: n.name.clone(),
        current: n.specs.agent_commit.clone(),
        target: build::COMMIT.to_string(),
        blockers,
        busy: busy(s, &n.id).await?,
        manual_command: manual,
    })
}

/// Info: (20261219 - Luphia) `GET /api/admin/nodes/{id}/upgrade`
pub async fn preflight(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Preflight> {
    me.require_admin()?;
    let n = get_node(s, id).await?;
    let have = agent_sha256(s).await.is_some();
    check(s, &n, have).await
}

async fn insert(
    s: &AppState,
    n: &Node,
    status: &str,
    trigger: &str,
    batch: Option<&str>,
    seq: i64,
    by: Option<&str>,
) -> ApiResult<NodeUpgrade> {
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO node_upgrades (id, node, from_commit, to_commit, status, trigger, batch, seq, created_by, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&n.id)
    .bind(&n.specs.agent_commit)
    .bind(build::COMMIT)
    .bind(status)
    .bind(trigger)
    .bind(batch)
    .bind(seq)
    .bind(by)
    .bind(now())
    .execute(&s.db)
    .await?;
    get(s, &id).await
}

pub async fn get(s: &AppState, id: &str) -> ApiResult<NodeUpgrade> {
    sqlx::query_as("SELECT * FROM node_upgrades WHERE id = ?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)
}

pub(crate) fn kick(s: &AppState) {
    let s = s.clone();
    tokio::spawn(async move {
        if let Err(e) = advance(&s, now()).await {
            tracing::warn!(error = %e, "node upgrade advance failed");
        }
    });
}

/// Info: (20261219 - Luphia) `POST /api/admin/nodes/{id}/upgrade`：有進行中的工作時等它們完成
pub async fn request(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<NodeUpgrade> {
    me.require_admin()?;
    let n = get_node(s, id).await?;
    let p = check(s, &n, agent_sha256(s).await.is_some()).await?;
    if let Some(b) = p.blockers.first() {
        return Err(ApiError::Conflict(b.message.clone()));
    }
    let u = insert(s, &n, "waiting", "manual", None, 0, Some(&me.0.account)).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "node_upgrade",
        Some(&n.id),
        me.audit_detail(Some(&format!(
            "{} {} → {}",
            n.name,
            n.specs.agent_commit.as_deref().unwrap_or("?"),
            build::COMMIT
        )))
        .as_deref(),
    )
    .await;
    kick(s);
    Ok(u)
}

/// Info: (20261219 - Luphia) 批次更新的節點順序：沒有環境的先，環境少的先，有 GPU 的最後
async fn batch_order(s: &AppState) -> ApiResult<Vec<Node>> {
    let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM nodes WHERE owner IS NULL")
        .fetch_all(&s.db)
        .await?;
    let have = agent_sha256(s).await.is_some();
    let mut out: Vec<(bool, i64, String, Node)> = Vec::new();
    for id in ids {
        let n = get_node(s, &id).await?;
        if !check(s, &n, have).await?.blockers.is_empty() {
            continue;
        }
        let envs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM environments WHERE node = ?")
            .bind(&id)
            .fetch_one(&s.db)
            .await?;
        out.push((!n.specs.gpus.is_empty(), envs, n.name.clone(), n));
    }
    out.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    Ok(out.into_iter().map(|x| x.3).collect())
}

async fn create_batch(s: &AppState, trigger: &str, by: Option<&str>) -> ApiResult<Vec<NodeUpgrade>> {
    let nodes = batch_order(s).await?;
    let batch = uuid::Uuid::new_v4().to_string();
    let mut out = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        out.push(insert(s, n, "queued", trigger, Some(&batch), i as i64, by).await?);
    }
    Ok(out)
}

/// Info: (20261219 - Luphia) `POST /api/admin/nodes/upgrade`：依序更新全部需要更新的平臺節點
pub async fn request_all(s: &AppState, me: &CurrentUser) -> ApiResult<Vec<NodeUpgrade>> {
    me.require_admin()?;
    let list = create_batch(s, "batch", Some(&me.0.account)).await?;
    if list.is_empty() {
        return Err(ApiError::Conflict(
            "沒有可以更新的節點：都已是控制面的版本、離線、已在更新，或需要先手動更新一次。".into(),
        ));
    }
    audit(
        &s.db,
        Some(&me.0.account),
        "node_upgrade_all",
        None,
        me.audit_detail(Some(&format!("{} 台 → {}", list.len(), build::COMMIT))).as_deref(),
    )
    .await;
    kick(s);
    Ok(list)
}

/// Info: (20261219 - Luphia) `POST /api/admin/node-upgrades/{id}/cancel`：只能取消尚未送出的更新
pub async fn cancel(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<NodeUpgrade> {
    me.require_admin()?;
    let u = get(s, id).await?;
    let r = sqlx::query(
        "UPDATE node_upgrades SET status = 'canceled', error = '已取消', finished_at = ? WHERE id = ? AND status IN ('queued', 'waiting')",
    )
    .bind(now())
    .bind(id)
    .execute(&s.db)
    .await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::Conflict("更新已開始或已結束，無法取消。".into()));
    }
    audit(
        &s.db,
        Some(&me.0.account),
        "node_upgrade_cancel",
        Some(&u.node),
        me.audit_detail(None).as_deref(),
    )
    .await;
    get(s, id).await
}

/// Info: (20261219 - Luphia) `GET /api/admin/node-upgrades`：進行中的與最近 50 筆
pub async fn list(s: &AppState, me: &CurrentUser) -> ApiResult<Vec<NodeUpgrade>> {
    me.require_admin()?;
    Ok(sqlx::query_as(&format!(
        "SELECT * FROM node_upgrades ORDER BY status IN {ACTIVE} DESC, created_at DESC, seq DESC LIMIT 50"
    ))
    .fetch_all(&s.db)
    .await?)
}

/// Info: (20261219 - Luphia) 節點列表用：進行中的或 24 小時內最近一筆
pub(crate) async fn latest_for(s: &AppState, node: &str) -> ApiResult<Option<NodeUpgrade>> {
    if let Some(u) = active_for(s, node).await? {
        return Ok(Some(u));
    }
    Ok(
        sqlx::query_as("SELECT * FROM node_upgrades WHERE node = ? AND created_at > ? ORDER BY created_at DESC LIMIT 1")
            .bind(node)
            .bind(now() - 86_400)
            .fetch_optional(&s.db)
            .await?,
    )
}

// Info: (20261219 - Luphia) ───────────────────────── 進行 ─────────────────────────

async fn finish(s: &AppState, u: &NodeUpgrade, status: &str, error: Option<&str>) -> ApiResult<()> {
    // Info: (20261228 - Luphia) FR-OPS-28 Never expose a rolled-back batch with dispatchable successors.
    let mut tx = s.db.begin().await?;
    let r = sqlx::query("UPDATE node_upgrades SET status = ?, error = ?, finished_at = ? WHERE id = ? AND status = 'running'")
        .bind(status)
        .bind(error)
        .bind(now())
        .bind(&u.id)
        .execute(&mut *tx)
        .await?;
    if r.rows_affected() == 0 {
        tx.rollback().await?;
        return Ok(());
    }
    if status != "done" {
        tracing::warn!(node = %u.node, upgrade = %u.id, %status, error = ?error, "node upgrade did not complete");
        if let Some(b) = &u.batch {
            sqlx::query(
                "UPDATE node_upgrades SET status = 'canceled', error = '同一批次的前一台更新失敗，已停止', finished_at = ? \
                 WHERE batch = ? AND status IN ('queued', 'waiting')",
            )
            .bind(now())
            .bind(b)
            .execute(&mut *tx)
            .await?;
        }
    } else {
        tracing::info!(node = %u.node, upgrade = %u.id, "node upgrade done");
    }
    tx.commit().await?;
    let detail = match error {
        Some(e) => format!("{status}: {e}"),
        None => status.to_string(),
    };
    audit(&s.db, None, "node_upgrade_result", Some(&u.node), Some(&detail)).await;
    Ok(())
}

async fn running(s: &AppState) -> ApiResult<Option<NodeUpgrade>> {
    Ok(
        sqlx::query_as("SELECT * FROM node_upgrades WHERE status = 'running' ORDER BY started_at LIMIT 1")
            .fetch_optional(&s.db)
            .await?,
    )
}

/// Info: (20261219 - Luphia) 同一時間只有一個 `advance`：背景掃描與請求後的推進同時執行時，可能各自把不同的節點送出更新
static ADVANCE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Info: (20261219 - Luphia) 推進佇列：一次只有一台在更新；等待中的節點沒有進行中的工作時送出更新
pub async fn advance(s: &AppState, t: i64) -> ApiResult<()> {
    let _one = ADVANCE.lock().await;
    advance_locked(s, t).await
}

async fn advance_locked(s: &AppState, t: i64) -> ApiResult<()> {
    if let Some(u) = running(s).await? {
        let n = get_node(s, &u.node).await?;
        if s.agents.is_connected(&n.id)
            && up_to_date(&n.specs)
            && n.specs.isolation
            && !s.tunnels.has_bridge(&n.id)
            && s.tunnels.contains(&n.id)
        {
            return finish(s, &u, "done", None).await;
        }
        if u.started_at.unwrap_or(t) + RUNNING_TIMEOUT_SECS <= t {
            return finish(
                s,
                &u,
                "failed",
                Some("逾時：新 agent 沒有在 10 分鐘內以控制面的版本連上並通過自我檢查"),
            )
            .await;
        }
        return Ok(());
    }
    let next: Option<NodeUpgrade> = sqlx::query_as("SELECT * FROM node_upgrades WHERE status = 'waiting' ORDER BY created_at, seq LIMIT 1")
        .fetch_optional(&s.db)
        .await?;
    let next = match next {
        Some(u) => u,
        None => {
            let q: Option<NodeUpgrade> =
                sqlx::query_as("SELECT * FROM node_upgrades WHERE status = 'queued' ORDER BY created_at, seq LIMIT 1")
                    .fetch_optional(&s.db)
                    .await?;
            let Some(q) = q else { return Ok(()) };
            sqlx::query("UPDATE node_upgrades SET status = 'waiting' WHERE id = ? AND status = 'queued'")
                .bind(&q.id)
                .execute(&s.db)
                .await?;
            get(s, &q.id).await?
        }
    };
    let n = match get_node(s, &next.node).await {
        Ok(n) => n,
        Err(ApiError::NotFound) => {
            sqlx::query("UPDATE node_upgrades SET status = 'canceled', error = '節點已移除', finished_at = ? WHERE id = ?")
                .bind(t)
                .bind(&next.id)
                .execute(&s.db)
                .await?;
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    if up_to_date(&n.specs) {
        sqlx::query("UPDATE node_upgrades SET status = 'done', waiting_reason = NULL, finished_at = ? WHERE id = ?")
            .bind(t)
            .bind(&next.id)
            .execute(&s.db)
            .await?;
        return Ok(());
    }
    // Info: (20261219 - Luphia) 控制面重新部署後版本變了：以目前版本為目標
    if next.to_commit != build::COMMIT {
        sqlx::query("UPDATE node_upgrades SET to_commit = ? WHERE id = ?")
            .bind(build::COMMIT)
            .bind(&next.id)
            .execute(&s.db)
            .await?;
    }
    let reason = if !s.agents.is_connected(&n.id) {
        Some("節點離線，重新連線後更新".to_string())
    } else if !capable(&n.specs) {
        Some("agent 不支援遠端更新，請先在主機上手動更新一次".to_string())
    } else {
        let b = busy(s, &n.id).await?;
        (!b.is_empty()).then(|| format!("等待進行中的工作完成：{}", b.join("、")))
    };
    if let Some(r) = reason {
        if next.waiting_reason.as_deref() != Some(r.as_str()) {
            sqlx::query("UPDATE node_upgrades SET waiting_reason = ? WHERE id = ?")
                .bind(&r)
                .bind(&next.id)
                .execute(&s.db)
                .await?;
        }
        return Ok(());
    }
    let Some(agent_sha) = agent_sha256(s).await else {
        sqlx::query(
            "UPDATE node_upgrades SET status = 'failed', error = '控制面沒有附帶 caloud-agent 執行檔', finished_at = ? WHERE id = ?",
        )
        .bind(t)
        .bind(&next.id)
        .execute(&s.db)
        .await?;
        return Ok(());
    };
    let r = sqlx::query(
        "UPDATE node_upgrades SET status = 'running', waiting_reason = NULL, started_at = ?, from_commit = ? WHERE id = ? AND status = 'waiting'
         AND NOT EXISTS(SELECT 1 FROM environments WHERE node=node_upgrades.node AND (writer_previous IS NOT NULL OR writer_hold IS NOT NULL))
         AND NOT EXISTS(SELECT 1 FROM slot_upgrade_blockers WHERE node=node_upgrades.node)
         AND NOT EXISTS(SELECT 1 FROM backup_jobs WHERE node=node_upgrades.node AND finished_at IS NULL)",
    )
    .bind(t)
    .bind(&n.specs.agent_commit)
    .bind(&next.id)
    .execute(&s.db)
    .await?;
    if r.rows_affected() == 0 {
        return Ok(());
    }
    tracing::info!(node = %n.name, upgrade = %next.id, to = build::COMMIT, "sending node upgrade");
    s.agents.send(
        &n.id,
        ServerMsg::Upgrade {
            id: next.id.clone(),
            commit: build::COMMIT.to_string(),
            script_sha256: script_sha256(),
            agent_sha256: agent_sha,
        },
    );
    Ok(())
}

/// Info: (20261219 - Luphia) agent 回報更新已啟動或無法啟動
pub async fn on_status(s: &AppState, node: &str, id: &str, status: &str, error: Option<String>) -> ApiResult<()> {
    let Ok(u) = get(s, id).await else { return Ok(()) };
    if u.node != node || u.status != "running" {
        return Ok(());
    }
    if status == "failed" {
        finish(s, &u, "failed", Some(error.as_deref().unwrap_or("agent 無法啟動更新"))).await?;
        kick(s);
    }
    Ok(())
}

/// Info: (20261219 - Luphia) agent 重新註冊：新版且自我檢查通過即完成；舊版帶著這次更新的結果時依結果結束
pub async fn on_register(s: &AppState, node: &str, specs: &NodeSpecs) -> ApiResult<()> {
    let u: Option<NodeUpgrade> = sqlx::query_as("SELECT * FROM node_upgrades WHERE node = ? AND status = 'running'")
        .bind(node)
        .fetch_optional(&s.db)
        .await?;
    let Some(u) = u else {
        kick(s);
        return Ok(());
    };
    if up_to_date(specs) {
        if specs.isolation && !s.tunnels.has_bridge(node) {
            finish(s, &u, "done", None).await?;
        }
    } else if let Some(r) = specs.upgrade.as_ref().filter(|r| r.id == u.id) {
        let status = if r.status == "rolled_back" { "rolled_back" } else { "failed" };
        finish(s, &u, status, Some(r.error.as_deref().unwrap_or("更新沒有完成"))).await?;
    }
    kick(s);
    Ok(())
}

// Info: (20261219 - Luphia) ───────────────────────── 自動更新 ─────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Settings {
    pub auto_enabled: bool,
    /// Info: (20261219 - Luphia) 當地時間 `HH:MM`
    pub auto_time: String,
    pub utc_offset_minutes: i64,
    pub last_auto_date: Option<String>,
}

async fn settings(s: &AppState) -> ApiResult<Settings> {
    Ok(
        sqlx::query_as("SELECT auto_enabled, auto_time, utc_offset_minutes, last_auto_date FROM upgrade_settings WHERE id = 1")
            .fetch_one(&s.db)
            .await?,
    )
}

/// Info: (20261219 - Luphia) `GET /api/admin/upgrade-settings`
pub async fn get_settings(s: &AppState, me: &CurrentUser) -> ApiResult<Settings> {
    me.require_admin()?;
    settings(s).await
}

#[derive(Debug, Deserialize)]
pub struct SettingsBody {
    pub auto_enabled: bool,
    pub auto_time: String,
    #[serde(default)]
    pub utc_offset_minutes: Option<i64>,
}

/// Info: (20261219 - Luphia) `HH:MM` → 當天第幾分鐘
pub fn parse_time(v: &str) -> Option<i64> {
    if v.len() != 5 {
        return None;
    }
    let (h, m) = v.split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some(h * 60 + m)
}

/// Info: (20261219 - Luphia) `PUT /api/admin/upgrade-settings`
pub async fn set_settings(s: &AppState, me: &CurrentUser, b: SettingsBody) -> ApiResult<Settings> {
    me.require_admin()?;
    if parse_time(&b.auto_time).is_none() {
        return Err(bad("時間格式為 HH:MM（24 小時制）。"));
    }
    let off = b.utc_offset_minutes.unwrap_or(settings(s).await?.utc_offset_minutes);
    if !(-12 * 60..=14 * 60).contains(&off) {
        return Err(bad("時區位移需介於 UTC-12 與 UTC+14。"));
    }
    sqlx::query("UPDATE upgrade_settings SET auto_enabled = ?, auto_time = ?, utc_offset_minutes = ? WHERE id = 1")
        .bind(b.auto_enabled)
        .bind(&b.auto_time)
        .bind(off)
        .execute(&s.db)
        .await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "upgrade_settings",
        None,
        me.audit_detail(Some(&format!("auto={} {} UTC{:+}", b.auto_enabled, b.auto_time, off as f64 / 60.0)))
            .as_deref(),
    )
    .await;
    settings(s).await
}

/// Info: (20261219 - Luphia) 當地日期（YYYY-MM-DD）與當天第幾秒
pub fn local_day(t: i64, offset_minutes: i64) -> (String, i64) {
    let local = t + offset_minutes * 60;
    let days = local.div_euclid(86_400);
    // Info: (20261219 - Luphia) Howard Hinnant 的 civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (format!("{y:04}-{m:02}-{d:02}"), local.rem_euclid(86_400))
}

/// Info: (20261219 - Luphia) 到了設定時間（之後 3 小時內）且今天還沒做過：建立自動更新批次
pub async fn auto(s: &AppState, t: i64) -> ApiResult<Option<usize>> {
    let st = settings(s).await?;
    let Some(at) = parse_time(&st.auto_time) else { return Ok(None) };
    let (date, secs) = local_day(t, st.utc_offset_minutes);
    if !st.auto_enabled || st.last_auto_date.as_deref() == Some(date.as_str()) {
        return Ok(None);
    }
    if secs < at * 60 || secs >= at * 60 + AUTO_WINDOW_SECS {
        return Ok(None);
    }
    let r = sqlx::query("UPDATE upgrade_settings SET last_auto_date = ? WHERE id = 1 AND (last_auto_date IS NULL OR last_auto_date != ?)")
        .bind(&date)
        .bind(&date)
        .execute(&s.db)
        .await?;
    if r.rows_affected() == 0 {
        return Ok(None);
    }
    let list = create_batch(s, "auto", None).await?;
    if !list.is_empty() {
        tracing::info!(count = list.len(), to = build::COMMIT, "scheduled automatic node upgrades");
        audit(
            &s.db,
            None,
            "node_upgrade_auto",
            None,
            Some(&format!("{} 台 → {}", list.len(), build::COMMIT)),
        )
        .await;
    }
    Ok(Some(list.len()))
}

/// Info: (20261219 - Luphia) 控制面重新啟動：送出中的更新無法確認是否完成，由 `advance` 依節點回報的版本判斷（逾時則失敗）
pub fn spawn(s: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP_EVERY);
        loop {
            tick.tick().await;
            let t = now();
            if let Err(e) = auto(&s, t).await {
                tracing::warn!(error = %e, "automatic node upgrade failed");
            }
            if let Err(e) = advance(&s, t).await {
                tracing::warn!(error = %e, "node upgrade advance failed");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-OPS-29：當地時間與日期
    #[test]
    fn local_time_and_date() {
        assert_eq!(parse_time("03:00"), Some(180));
        assert_eq!(parse_time("23:59"), Some(1439));
        assert_eq!(parse_time("3:00"), None);
        assert_eq!(parse_time("24:00"), None);
        assert_eq!(parse_time("ab:cd"), None);
        // Info: (20261219 - Luphia) 2026-12-13T19:00:00Z = 台北 2026-12-14 03:00
        let t = 1_797_188_400;
        assert_eq!(local_day(t, 480), ("2026-12-14".to_string(), 3 * 3600));
        assert_eq!(local_day(t, 0).0, "2026-12-13");
        assert_eq!(local_day(0, 0), ("1970-01-01".to_string(), 0));
        assert_eq!(local_day(951_782_400, 0).0, "2000-02-29");
    }
}
