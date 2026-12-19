//! Info: (20261219 - Luphia) Runner 離線時自動搬移 production（FR-OPS-20、FR-OPS-21、FR-ENV-18，
//! Info: (20261219 - Luphia) [ADR 0039](../../../../docs/adr/0039-auto-failover.md)）。
//!
//! Info: (20261219 - Luphia) 第一級：沒有 volume 的專案在其他平臺節點以執行中的版本重建（沿用 ADR 0035 的重建流程）。
//! Info: (20261219 - Luphia) 有 volume 的專案預設不自動搬移；還原式搬移是 M7-47。
use super::{deploy, environments as envs};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::agent::{Orphan, ServerMsg, OFFLINE_AFTER_SECS};
use caloud_core::db::audit;
use caloud_core::model::Project;
use caloud_core::now;
use serde_json::{json, Value};
use std::time::Duration;

/// Info: (20261219 - Luphia) 同一個環境多久內只自動處理一次（FR-OPS-21）
pub const COOLDOWN_SECS: i64 = 30 * 60;
/// Info: (20261219 - Luphia) 搬移失敗（例如容量不足）後多久重試
pub const RETRY_SECS: i64 = 5 * 60;
const SWEEP_EVERY: Duration = Duration::from_secs(30);
/// Info: (20261219 - Luphia) 一個節點最多記錄的殘留環境數
const MAX_ORPHANS: usize = 200;

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

/// Info: (20261219 - Luphia) compose 是否宣告了資料 volume（頂層 `volumes` 或任一服務的 `volumes`）
pub fn has_volumes(compose: &str) -> bool {
    let Ok(v) = serde_yaml::from_str::<serde_yaml::Value>(compose) else {
        return false;
    };
    let top = v.get("volumes").and_then(|x| x.as_mapping()).is_some_and(|m| !m.is_empty());
    let services = v.get("services").and_then(|x| x.as_mapping()).is_some_and(|m| {
        m.values()
            .any(|svc| svc.get("volumes").and_then(|x| x.as_sequence()).is_some_and(|l| !l.is_empty()))
    });
    top || services
}

/// Info: (20261219 - Luphia) 專案實際採用的搬移方式（FR-ENV-18）：沒有設定時，沒有 volume 為 `auto`、有 volume 為 `restore`
pub fn effective_mode(mode: Option<&str>, has_volumes: bool) -> &'static str {
    match mode {
        Some("auto") => "auto",
        Some("manual") => "manual",
        Some("restore") => "restore",
        _ if has_volumes => "restore",
        _ => "auto",
    }
}

/// Info: (20261219 - Luphia) `GET /api/projects/{id}` 的 `failover`
pub fn project_view(p: &Project, compose: Option<&str>) -> Value {
    let vol = compose.is_some_and(has_volumes);
    json!({ "mode": p.failover, "effective": effective_mode(p.failover.as_deref(), vol), "has_volumes": vol })
}

/// Info: (20261219 - Luphia) 把最近一次自動搬移的紀錄加到 `deployment`
pub async fn annotate(s: &AppState, deployment: &mut Value) -> ApiResult<()> {
    let Some(sub) = deployment.get("subdomain").and_then(Value::as_str).map(str::to_string) else {
        return Ok(());
    };
    #[derive(sqlx::FromRow)]
    struct Row {
        failover_at: Option<i64>,
        failover_from: Option<String>,
        failover_note: Option<String>,
        moving: bool,
        status: String,
    }
    let row: Option<Row> =
        sqlx::query_as("SELECT failover_at, failover_from, failover_note, moving, status FROM environments WHERE subdomain = ?")
            .bind(&sub)
            .fetch_optional(&s.db)
            .await?;
    if let Some(r) = row {
        deployment["failover_at"] = json!(r.failover_at);
        deployment["failover_from"] = json!(r.failover_from);
        deployment["failover_note"] = json!(r.failover_note);
        deployment["moving"] = json!(r.moving && r.status == "deploying");
    }
    // Info: (20261219 - Luphia) FR-OPS-23（ADR 0049）：進行中或最近 7 天的遷移，給擁有者看狀態與停機時間（不含節點資訊）
    let m: Option<MigrationRow> = sqlx::query_as(
        "SELECT status, phase, started_at, frozen_at, finished_at FROM env_migrations WHERE env = ? AND (status = 'running' OR finished_at > ?) \
         ORDER BY started_at DESC, rowid DESC LIMIT 1",
    )
    .bind(&sub)
    .bind(now() - 7 * 86_400)
    .fetch_optional(&s.db)
    .await?;
    deployment["migration"] = match m {
        Some((status, phase, started_at, frozen_at, finished_at)) => json!({
            "status": status, "phase": phase, "started_at": started_at, "frozen_at": frozen_at, "finished_at": finished_at,
        }),
        None => Value::Null,
    };
    Ok(())
}

/// Info: (20261219 - Luphia) env_migrations 摘要列：status, phase, started_at, frozen_at, finished_at
type MigrationRow = (String, String, i64, Option<i64>, Option<i64>);

// Info: (20261219 - Luphia) ───────────────────────── 後台設定 ─────────────────────────

/// Info: (20261219 - Luphia) `GET /api/admin/failover`
pub async fn view(s: &AppState, me: &CurrentUser) -> ApiResult<Value> {
    me.require_admin()?;
    let (enabled, threshold, paused): (bool, i64, Option<String>) =
        sqlx::query_as("SELECT enabled, threshold_secs, paused_reason FROM failover_settings WHERE id = 1")
            .fetch_one(&s.db)
            .await?;
    let t = now();
    let nodes: Vec<(String, String, String, i64, bool)> =
        sqlx::query_as("SELECT id, name, status, last_seen, failover FROM nodes WHERE owner IS NULL ORDER BY name")
            .fetch_all(&s.db)
            .await?;
    let orphans: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT o.node, n.name, o.env, o.stopped_at FROM node_orphans o JOIN nodes n ON n.id = o.node ORDER BY o.stopped_at DESC",
    )
    .fetch_all(&s.db)
    .await?;
    Ok(json!({
        "enabled": enabled,
        "threshold_minutes": threshold / 60,
        "paused_reason": paused,
        "nodes": nodes.into_iter().map(|(id, name, status, last_seen, failover)| json!({
            "id": id, "name": name, "failover": failover,
            "offline_secs": if status == "offline" { (t - last_seen).max(0) } else { 0 },
            "status": status,
        })).collect::<Vec<_>>(),
        "orphans": orphans.into_iter().map(|(node, node_name, env, stopped_at)| json!({
            "node": node, "node_name": node_name, "env": env, "stopped_at": stopped_at,
        })).collect::<Vec<_>>(),
    }))
}

/// Info: (20261219 - Luphia) `PUT /api/admin/failover`
pub async fn set(s: &AppState, me: &CurrentUser, enabled: bool, threshold_minutes: i64) -> ApiResult<Value> {
    me.require_admin()?;
    if !(1..=60).contains(&threshold_minutes) {
        return Err(bad("搬移門檻必須是 1 到 60 分鐘。"));
    }
    sqlx::query("UPDATE failover_settings SET enabled = ?, threshold_secs = ?, paused_reason = CASE WHEN ? THEN paused_reason ELSE NULL END WHERE id = 1")
        .bind(enabled)
        .bind(threshold_minutes * 60)
        .bind(enabled)
        .execute(&s.db)
        .await?;
    let detail = format!("enabled={enabled}; threshold_minutes={threshold_minutes}");
    audit(
        &s.db,
        Some(&me.0.account),
        "failover_settings",
        None,
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    view(s, me).await
}

/// Info: (20261219 - Luphia) `PUT /api/admin/nodes/{id}/failover`：個別平臺節點的開關
pub async fn set_node(s: &AppState, me: &CurrentUser, node: &str, enabled: bool) -> ApiResult<Value> {
    me.require_admin()?;
    let n = sqlx::query("UPDATE nodes SET failover = ? WHERE id = ? AND owner IS NULL")
        .bind(enabled)
        .bind(node)
        .execute(&s.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(ApiError::NotFound);
    }
    let detail = format!("enabled={enabled}");
    audit(
        &s.db,
        Some(&me.0.account),
        "failover_settings",
        Some(node),
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    view(s, me).await
}

// Info: (20261219 - Luphia) ───────────────────────── 殘留環境（FR-OPS-21） ─────────────────────────

/// Info: (20261219 - Luphia) 這個節點應該有的環境：`ack` 帶給 agent，清單以外的會被停下
pub async fn expected_envs(s: &AppState, node: &str) -> ApiResult<Vec<String>> {
    Ok(
        sqlx::query_scalar("SELECT subdomain FROM environments WHERE node = ? ORDER BY subdomain")
            .bind(node)
            .fetch_all(&s.db)
            .await?,
    )
}

/// Info: (20261219 - Luphia) agent 回報的殘留環境：整批取代這個節點的紀錄
pub async fn set_orphans(s: &AppState, node: &str, list: Vec<Orphan>) -> ApiResult<()> {
    let mut tx = s.db.begin().await?;
    sqlx::query("DELETE FROM node_orphans WHERE node = ?")
        .bind(node)
        .execute(&mut *tx)
        .await?;
    for o in list
        .iter()
        .filter(|o| !o.env_id.is_empty() && o.env_id.len() <= 64 && o.env_id.bytes().all(|b| b.is_ascii_alphanumeric()))
        .take(MAX_ORPHANS)
    {
        sqlx::query("INSERT INTO node_orphans (node, env, stopped_at) VALUES (?, ?, ?) ON CONFLICT(node, env) DO NOTHING")
            .bind(node)
            .bind(&o.env_id)
            .bind(o.stopped_at)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Info: (20261219 - Luphia) `DELETE /api/admin/nodes/{id}/orphans/{env}`：要求 agent 立即刪除殘留環境與其 volume
pub async fn delete_orphan(s: &AppState, me: &CurrentUser, node: &str, env: &str) -> ApiResult<()> {
    me.require_admin()?;
    let found: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM node_orphans WHERE node = ? AND env = ?")
        .bind(node)
        .bind(env)
        .fetch_one(&s.db)
        .await?;
    if found == 0 {
        return Err(ApiError::NotFound);
    }
    // Info: (20261219 - Luphia) 環境若又被派回這個節點，就不是殘留了
    let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM environments WHERE subdomain = ? AND node = ?")
        .bind(env)
        .bind(node)
        .fetch_one(&s.db)
        .await?;
    if live > 0 {
        return Err(ApiError::Conflict("這個環境目前就在這個節點上執行，不是殘留資料。".into()));
    }
    if !s.agents.is_connected(node) {
        return Err(ApiError::Conflict("節點離線，連線後才能刪除殘留資料。".into()));
    }
    s.agents.send(node, ServerMsg::Destroy { env_id: env.to_string() });
    sqlx::query("DELETE FROM node_orphans WHERE node = ? AND env = ?")
        .bind(node)
        .bind(env)
        .execute(&s.db)
        .await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "node_orphan_delete",
        Some(node),
        me.audit_detail(Some(env)).as_deref(),
    )
    .await;
    Ok(())
}

// Info: (20261219 - Luphia) ───────────────────────── 自動搬移（FR-OPS-20、FR-OPS-21） ─────────────────────────

async fn note(s: &AppState, sub: &str, at: i64, from: &str, text: &str) -> ApiResult<bool> {
    let old: Option<String> = sqlx::query_scalar("SELECT failover_note FROM environments WHERE subdomain = ?")
        .bind(sub)
        .fetch_optional(&s.db)
        .await?
        .flatten();
    sqlx::query("UPDATE environments SET failover_at = ?, failover_from = ?, failover_note = ? WHERE subdomain = ?")
        .bind(at)
        .bind(from)
        .bind(text)
        .bind(sub)
        .execute(&s.db)
        .await?;
    Ok(old.as_deref() != Some(text))
}

/// Info: (20261219 - Luphia) 處理離線節點上的一個 production 環境
async fn handle(s: &AppState, sub: &str, node_name: &str, last_seen: i64, handled_at: Option<i64>, t: i64) -> ApiResult<()> {
    let e = envs::get(s, sub).await?;
    let Some(pid) = e.project.clone() else { return Ok(()) };
    let p: Project = sqlx::query_as("SELECT * FROM projects WHERE id = ?")
        .bind(&pid)
        .fetch_one(&s.db)
        .await?;
    let compose: String = sqlx::query_scalar("SELECT compose FROM environments WHERE subdomain = ?")
        .bind(sub)
        .fetch_one(&s.db)
        .await?;
    let mode = effective_mode(p.failover.as_deref(), has_volumes(&compose));
    if mode != "auto" {
        // Info: (20261219 - Luphia) 這次離線已經記錄過就不重複
        if handled_at.is_some_and(|x| x >= last_seen) {
            return Ok(());
        }
        let text = if mode == "manual" {
            format!("節點 {node_name} 離線；這個專案設定為不自動搬移。節點恢復前可以手動重新部署到其他節點。")
        } else {
            format!("節點 {node_name} 離線；這個專案有資料 volume，沒有自動搬移。手動重新部署會在其他節點以空的 volume 重建。")
        };
        note(s, sub, t, node_name, &text).await?;
        audit(
            &s.db,
            None,
            "env_failover_skip",
            Some(&pid),
            Some(&format!("via=system; {} {mode}", e.hostname)),
        )
        .await;
        return Ok(());
    }
    let Some(commit) = e.running_commit.clone().or(e.commit_sha.clone()) else {
        return Ok(());
    };
    let started = async {
        // Info: (20261219 - Luphia) 以這個版本上線時的設定重建；找不到時用目前確認的設定
        let row = match deploy::analysis_for_commit(s, &pid, &commit).await {
            Ok((row, _)) => row,
            Err(_) => deploy::confirmed(s, &p).await?,
        };
        let target = deploy::target_for(&p, &row, commit.clone(), false)?;
        deploy::start_target(s, &p, target, "failover", None).await
    }
    .await;
    match started {
        Ok(env) => {
            let to: String = sqlx::query_scalar("SELECT name FROM nodes WHERE id = ?")
                .bind(&env.node)
                .fetch_one(&s.db)
                .await?;
            let text = format!("節點 {node_name} 離線，已自動搬到 {to} 重建。");
            sqlx::query("UPDATE environments SET moving = 1, failover_at = ?, failover_from = ?, failover_note = ? WHERE subdomain = ?")
                .bind(t)
                .bind(node_name)
                .bind(&text)
                .bind(sub)
                .execute(&s.db)
                .await?;
            envs::reload_routes(s).await;
            tracing::warn!(env = %sub, from = %node_name, %to, "environment failed over");
            audit(
                &s.db,
                None,
                "env_failover",
                Some(&pid),
                Some(&format!("via=system; {} {node_name} → {to}", e.hostname)),
            )
            .await;
        }
        Err(err) => {
            let msg = err.public_message();
            let text = format!("節點 {node_name} 離線，自動搬移尚未成功：{msg}（5 分鐘後重試）");
            // Info: (20261219 - Luphia) 冷卻時間設成 5 分鐘後到期
            if note(s, sub, t - COOLDOWN_SECS + RETRY_SECS, node_name, &text).await? {
                tracing::warn!(env = %sub, error = %msg, "failover waiting");
                audit(
                    &s.db,
                    None,
                    "env_failover_wait",
                    Some(&pid),
                    Some(&format!("via=system; {} {msg}", e.hostname)),
                )
                .await;
            }
        }
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 掃描一次；`t` 為目前時間（測試可指定）
pub async fn sweep(s: &AppState, t: i64) -> ApiResult<()> {
    let (enabled, threshold, paused): (bool, i64, Option<String>) =
        sqlx::query_as("SELECT enabled, threshold_secs, paused_reason FROM failover_settings WHERE id = 1")
            .fetch_one(&s.db)
            .await?;
    if !enabled {
        return Ok(());
    }
    let nodes: Vec<(String, String, String, i64, bool)> =
        sqlx::query_as("SELECT id, name, status, last_seen, failover FROM nodes WHERE owner IS NULL")
            .fetch_all(&s.db)
            .await?;
    let offline = nodes.iter().filter(|n| n.2 == "offline").count();
    // Info: (20261219 - Luphia) FR-OPS-21：離線節點超過半數，多半是控制面這一側的網路問題
    if offline > 0 && offline * 2 > nodes.len() {
        if paused.is_none() {
            let reason = format!(
                "{offline} / {} 個平臺節點同時離線，自動搬移已暫停。請確認是節點故障還是控制面的網路問題。",
                nodes.len()
            );
            sqlx::query("UPDATE failover_settings SET paused_reason = ? WHERE id = 1")
                .bind(&reason)
                .execute(&s.db)
                .await?;
            tracing::error!(offline, total = nodes.len(), "failover paused: too many nodes offline");
            audit(
                &s.db,
                None,
                "failover_pause",
                None,
                Some(&format!("via=system; {offline}/{}", nodes.len())),
            )
            .await;
        }
        return Ok(());
    }
    if paused.is_some() {
        sqlx::query("UPDATE failover_settings SET paused_reason = NULL WHERE id = 1")
            .execute(&s.db)
            .await?;
        audit(&s.db, None, "failover_resume", None, Some("via=system")).await;
    }
    for (id, name, status, last_seen, on) in &nodes {
        if status != "offline" || !*on || t - last_seen < OFFLINE_AFTER_SECS + threshold {
            continue;
        }
        let list: Vec<(String, Option<i64>)> = sqlx::query_as(
            "SELECT subdomain, failover_at FROM environments WHERE node = ? AND kind = 'production' AND project IS NOT NULL AND status = 'running' \
             ORDER BY created_at",
        )
        .bind(id)
        .fetch_all(&s.db)
        .await?;
        for (sub, at) in list {
            // Info: (20261219 - Luphia) FR-OPS-21：同一個環境 30 分鐘內只處理一次（失敗重試時冷卻時間較短，見 handle）
            if at.is_some_and(|x| t - x < COOLDOWN_SECS) {
                continue;
            }
            if let Err(e) = handle(s, &sub, name, *last_seen, at, t).await {
                tracing::warn!(env = %sub, error = %e, "failover failed");
            }
        }
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 背景工作：每 30 秒掃描一次
pub fn spawn(s: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP_EVERY);
        loop {
            tick.tick().await;
            if let Err(e) = sweep(&s, now()).await {
                tracing::warn!(error = %e, "failover sweep failed");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-ENV-18：沒有 volume 預設自動搬移，有 volume 預設還原式；專案設定優先
    #[test]
    fn default_mode_follows_volumes() {
        let stateless = "services:\n  web:\n    image: nginx\n";
        let named = "services:\n  db:\n    image: postgres\n    volumes: [\"data:/var/lib/postgresql/data\"]\nvolumes:\n  data: {}\n";
        assert!(!has_volumes(stateless));
        assert!(has_volumes(named));
        assert!(has_volumes("services:\n  web:\n    volumes:\n      - cache:/cache\n"));
        assert!(!has_volumes("not: [yaml"));
        assert_eq!(effective_mode(None, false), "auto");
        assert_eq!(effective_mode(None, true), "restore");
        assert_eq!(effective_mode(Some("auto"), true), "auto");
        assert_eq!(effective_mode(Some("manual"), false), "manual");
    }
}
