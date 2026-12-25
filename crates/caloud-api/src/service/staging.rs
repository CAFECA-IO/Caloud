//! Info: (20261219 - Luphia) Staging 環境（FR-ENV-02，[ADR 0032](../../../../docs/adr/0032-staging.md)）：
//! Info: (20261219 - Luphia) 部署通過驗證的版本、閒置休眠、下一個請求喚醒。
use super::deploy::{self, analysis_for_commit, confirmed, env_of, in_progress, target_for};
use super::environments::{self as envs, Environment};
use super::projects::owned;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::agent::ServerMsg;
use caloud_core::db::audit;
use caloud_core::model::Project;
use caloud_core::now;
use caloud_core::subdomain::EnvKind;
use serde_json::{json, Value};
use std::time::Duration;

/// Info: (20261219 - Luphia) `POST /api/projects/{id}/staging` 的內容
#[derive(Debug, Default, serde::Deserialize)]
pub struct StagingInput {
    #[serde(default)]
    pub trial: Option<Trial>,
    pub commit: String,
    /// Info: (20261219 - Luphia) admin+：部署未通過驗證的版本（使用目前確認的設定）
    #[serde(default)]
    pub force: bool,
    /// Info: (20261219 - Luphia) 原節點放不下、需要遷移時的確認（FR-ENV-24，ADR 0053）
    #[serde(default)]
    pub confirm_migration: bool,
}

// Info: (20261225 - Luphia) FR-OPS-40 重算整份 compose 的配額與預留量，只在此次 staging 使用。
#[derive(Debug, serde::Deserialize)]
pub struct Trial {
    pub service: String,
    pub from_mb: u64,
    pub memory_mb: u64,
}

fn trial_compose(compose: &str, trial: &Trial) -> ApiResult<String> {
    if !(64..=131072).contains(&trial.memory_mb) {
        return Err(ApiError::BadRequest("記憶體範圍為 64 至 131072 MiB".into()));
    }
    let mut doc: serde_yaml::Value = serde_yaml::from_str(compose).map_err(|e| ApiError::Conflict(e.to_string()))?;
    let svc = doc["services"]
        .get_mut(trial.service.as_str())
        .filter(|s| s.is_mapping())
        .ok_or_else(|| ApiError::Conflict("找不到服務".into()))?;
    let value = serde_yaml::Value::String(format!("{}m", trial.memory_mb));
    if svc["deploy"]["resources"]["limits"].get("memory").is_some() {
        svc["deploy"]["resources"]["limits"]["memory"] = value.clone();
    }
    svc["mem_limit"] = value;
    serde_yaml::to_string(&doc).map_err(|e| ApiError::Conflict(e.to_string()))
}

pub(crate) async fn staging(s: &AppState, project: &str) -> ApiResult<Option<Environment>> {
    env_of(s, project, EnvKind::Staging).await
}

/// Info: (20261219 - Luphia) `POST /api/projects/{id}/staging`：部署通過驗證（或曾上線）的版本
pub async fn deploy(s: &AppState, me: &CurrentUser, id: &str, input: StagingInput) -> ApiResult<Value> {
    let p = owned(s, me, id).await?;
    let commit = input.commit.trim().to_ascii_lowercase();
    if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ApiError::BadRequest("commit 需為 40 碼的 sha。".into()));
    }
    let mut row = if input.force {
        me.require_admin()?;
        confirmed(s, &p).await?
    } else {
        analysis_for_commit(s, &p.id, &commit).await?.0
    };
    let mut t = target_for(&p, &row, commit.clone(), false)?;
    let mut change = String::new();
    if let Some(trial) = input.trial {
        let live = deploy::production(s, id).await?.ok_or(ApiError::NotFound)?;
        if input.force
            || live.status != "running"
            || in_progress(&live)
            || live.running_commit.as_ref() != Some(&commit)
            || !t.limits.iter().any(|l| l.service == trial.service && l.memory_mb == trial.from_mb)
        {
            return Err(ApiError::Conflict("版本或設定已變更，請重新載入。".into()));
        }
        row.compose = Some(trial_compose(&t.compose, &trial)?);
        t = target_for(&p, &row, commit.clone(), false)?;
        if !t
            .limits
            .iter()
            .any(|l| l.service == trial.service && l.memory_mb == trial.memory_mb)
        {
            return Err(ApiError::Conflict("無法套用試驗記憶體。".into()));
        }
        change = format!(" trial={} {}->{}MiB", trial.service, trial.from_mb, trial.memory_mb);
    }
    t.confirm_migration = input.confirm_migration;
    let env = deploy::start_target_kind(
        s,
        &p,
        t,
        if input.force { "forced" } else { "manual" },
        Some(&me.0.account),
        EnvKind::Staging,
    )
    .await?;
    let detail = format!(
        "{} {}{}{change}",
        env.hostname,
        &commit[..12],
        if input.force { " forced" } else { "" }
    );
    audit(
        &s.db,
        Some(&me.0.account),
        "project_staging_deploy",
        Some(id),
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    Ok(info(s, &p).await?.unwrap_or(Value::Null))
}

/// Info: (20261219 - Luphia) `DELETE /api/projects/{id}/staging`：刪除環境與資料
pub async fn delete(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<()> {
    let p = owned(s, me, id).await?;
    let e = staging(s, &p.id).await?.ok_or(ApiError::NotFound)?;
    envs::destroy(s, &e).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "project_staging_delete",
        Some(id),
        me.audit_detail(Some(&e.hostname)).as_deref(),
    )
    .await;
    Ok(())
}

/// Info: (20261219 - Luphia) 專案頁的 `staging` 區塊（未建立為 None）
pub(crate) async fn info(s: &AppState, p: &Project) -> ApiResult<Option<Value>> {
    let Some(e) = staging(s, &p.id).await? else {
        return Ok(None);
    };
    let mut logs: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT stage, line, at FROM deploy_logs WHERE env = ? ORDER BY id DESC LIMIT ?")
            .bind(&e.subdomain)
            .bind(deploy::SHOW_LOGS)
            .fetch_all(&s.db)
            .await?;
    logs.reverse();
    let last_request_at: Option<i64> = sqlx::query_scalar("SELECT last_request_at FROM environments WHERE subdomain = ?")
        .bind(&e.subdomain)
        .fetch_one(&s.db)
        .await?;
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
        "in_progress": in_progress(&e),
        "error": e.error,
        "commit": e.commit_sha,
        "running_commit": e.running_commit,
        "deployed_at": e.deployed_at,
        "last_request_at": last_request_at,
        "logs": logs.into_iter().map(|(stage, line, at)| json!({ "stage": stage, "line": line, "at": at })).collect::<Vec<_>>(),
    })))
}

/// Info: (20261219 - Luphia) Edge 收到休眠中主機名稱的請求：改為 waking 並送出 Start
pub async fn wake(s: &AppState, host: &str) -> ApiResult<bool> {
    let row: Option<(String, String)> = sqlx::query_as(
        // Info: (20261219 - Luphia) FR-DOM-14：指到 staging 的用戶主機名稱也能喚醒
        "SELECT subdomain, node FROM environments WHERE kind = 'staging' AND status = 'sleeping' \
             AND (hostname = ?1 OR subdomain = (SELECT env_subdomain FROM domains WHERE hostname = ?1 AND scope = 'user'))",
    )
    .bind(host)
    .fetch_optional(&s.db)
    .await?;
    let Some((sub, node)) = row else { return Ok(false) };
    if !s.agents.is_connected(&node) {
        return Ok(false);
    }
    let t = now();
    let done = sqlx::query(
        "UPDATE environments SET status = 'waking', error = NULL, updated_at = ?, last_request_at = ? WHERE subdomain = ? AND status = 'sleeping'",
    )
    .bind(t)
    .bind(t)
    .bind(&sub)
    .execute(&s.db)
    .await?
    .rows_affected();
    if done == 0 {
        return Ok(false);
    }
    envs::reload_routes(s).await;
    s.agents.send(&node, ServerMsg::Start { env_id: sub.clone() });
    audit(&s.db, None, "staging_wake", None, Some(host)).await;
    Ok(true)
}

/// Info: (20261219 - Luphia) 寫入最近一次請求的時間；閒置超過 `idle_secs` 的 staging 休眠
pub async fn sweep(s: &AppState, idle_secs: i64, check_idle: bool) -> ApiResult<()> {
    for (host, at) in s.routes.take_last_seen() {
        sqlx::query(
            "UPDATE environments SET last_request_at = MAX(COALESCE(last_request_at, 0), ?1) WHERE kind = 'staging' \
             AND (hostname = ?2 OR subdomain = (SELECT env_subdomain FROM domains WHERE hostname = ?2 AND scope = 'user'))",
        )
        .bind(at)
        .bind(&host)
        .execute(&s.db)
        .await?;
    }
    if !check_idle {
        return Ok(());
    }
    let t = now();
    let idle: Vec<String> = sqlx::query_scalar(
        "SELECT subdomain FROM environments WHERE kind = 'staging' AND status = 'running' \
         AND COALESCE(last_request_at, deployed_at, updated_at) < ?",
    )
    .bind(t - idle_secs)
    .fetch_all(&s.db)
    .await?;
    let mut changed = false;
    for sub in idle {
        let e = envs::get(s, &sub).await?;
        if in_progress(&e) || !s.agents.is_connected(&e.node) {
            continue;
        }
        let n = sqlx::query(
            "UPDATE environments SET status = 'sleeping', error = NULL, updated_at = ? WHERE subdomain = ? AND status = 'running'",
        )
        .bind(t)
        .bind(&sub)
        .execute(&s.db)
        .await?
        .rows_affected();
        if n == 0 {
            continue;
        }
        changed = true;
        s.agents.send(&e.node, ServerMsg::Stop { env_id: sub.clone() });
        audit(&s.db, None, "staging_sleep", e.project.as_deref(), Some(&e.hostname)).await;
    }
    if changed {
        envs::reload_routes(s).await;
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 背景工作：處理 Edge 的喚醒通知；每分鐘寫入請求時間，每 5 分鐘檢查閒置
pub fn spawn(s: AppState) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    s.routes.set_waker(tx);
    let w = s.clone();
    tokio::spawn(async move {
        while let Some(host) = rx.recv().await {
            if let Err(e) = wake(&w, &host).await {
                tracing::warn!(%host, error = %e, "staging wake failed");
            }
        }
    });
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        let mut n: u64 = 0;
        loop {
            tick.tick().await;
            n += 1;
            let idle = s.cfg.staging_idle_secs as i64;
            if let Err(e) = sweep(&s, idle, n.is_multiple_of(5)).await {
                tracing::warn!(error = %e, "staging sweep failed");
            }
        }
    });
}

#[cfg(test)]
mod trial_tests {
    use super::*;
    // Info: (20261225 - Luphia) FR-OPS-40 同步兩種宣告並保留其他服務。
    #[test]
    fn memory_change_is_local() {
        let trial = Trial {
            service: "web".into(),
            from_mb: 128,
            memory_mb: 256,
        };
        let out = trial_compose(
            "services:\n  web: {image: x, deploy: {resources: {limits: {memory: 128m}}}}\n  worker: {image: x, mem_limit: 64m}",
            &trial,
        )
        .unwrap();
        let v: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(v["services"]["web"]["deploy"]["resources"]["limits"]["memory"], "256m");
        assert_eq!(v["services"]["worker"]["mem_limit"], "64m");
        assert!(trial_compose(&out, &Trial { memory_mb: 0, ..trial }).is_err());
    }
}
