//! Info: (20261219 - Luphia) 環境的主要網址（FR-DOM-18，[ADR 0045](../../../../docs/adr/0045-primary-host.md)）。
//!
//! Info: (20261219 - Luphia) 主要主機名稱：用戶指定且可用 → 最早指向且可用 → 平臺子網域。
//! Info: (20261219 - Luphia) 可用＝指到這個環境、托管網域已驗證、DNS 已指到 Edge、擁有者未停用、不在封鎖清單。
//! Info: (20261219 - Luphia) 主要網址改變時改寫這個環境用戶變數值中的舊主機名稱（`vars::rewrite_host`）。
use super::projects::owned;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::db::audit;
use serde::Deserialize;
use serde_json::{json, Value};

/// Info: (20261219 - Luphia) 指到這個環境、可以成為主要網址的主機名稱，依最早指向排序
pub async fn eligible(s: &AppState, env: &str) -> ApiResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT d.hostname FROM domains d \
         JOIN domains r ON r.hostname = COALESCE(d.parent, d.hostname) \
         JOIN users u ON u.account = d.owner \
         WHERE d.scope = 'user' AND d.env_subdomain = ? AND r.verified = 1 AND d.dns_ok = 1 AND u.role != 'disabled' \
           AND NOT EXISTS (SELECT 1 FROM blocked_hosts b WHERE b.hostname = d.hostname OR b.hostname = r.hostname) \
         ORDER BY COALESCE(d.bound_at, d.created_at), d.hostname",
    )
    .bind(env)
    .fetch_all(&s.db)
    .await?)
}

/// Info: (20261219 - Luphia) 生效中的自訂主要主機名稱；沒有時為 None（主要網址為平臺子網域）
pub async fn custom(s: &AppState, env: &str) -> ApiResult<Option<String>> {
    let preferred: Option<String> = sqlx::query_scalar("SELECT primary_host FROM environments WHERE subdomain = ?")
        .bind(env)
        .fetch_optional(&s.db)
        .await?
        .flatten();
    let list = eligible(s, env).await?;
    Ok(match preferred {
        Some(p) if list.contains(&p) => Some(p),
        _ => list.into_iter().next(),
    })
}

/// Info: (20261219 - Luphia) 主要主機名稱（自訂或平臺子網域）
pub async fn public_host(s: &AppState, env: &str, system: &str) -> ApiResult<String> {
    Ok(custom(s, env).await?.unwrap_or_else(|| system.to_string()))
}

/// Info: (20261219 - Luphia) 部署與 staging 回應的網址欄位
pub async fn url_fields(s: &AppState, env: &str, system: &str) -> ApiResult<Value> {
    let custom = custom(s, env).await?;
    let host = custom.clone().unwrap_or_else(|| system.to_string());
    Ok(json!({
        "url": format!("https://{host}"),
        "public_host": host,
        "primary_host": custom,
        "system_url": format!("https://{system}"),
    }))
}

/// Info: (20261219 - Luphia) 主要網址改變時改寫用戶變數；回傳改寫的變數名稱。不是專案環境（驗證、系統服務）時不做事
pub async fn sync(s: &AppState, env: &str) -> ApiResult<Vec<String>> {
    let row: Option<(Option<String>, String, String, Option<String>)> =
        sqlx::query_as("SELECT project, kind, hostname, origin_host FROM environments WHERE subdomain = ?")
            .bind(env)
            .fetch_optional(&s.db)
            .await?;
    let Some((Some(project), kind, system, origin)) = row else {
        return Ok(vec![]);
    };
    if kind != "production" && kind != "staging" {
        return Ok(vec![]);
    }
    let custom = custom(s, env).await?;
    if custom == origin {
        return Ok(vec![]);
    }
    let old = origin.unwrap_or_else(|| system.clone());
    let new = custom.clone().unwrap_or(system);
    let changed = super::vars::rewrite_host(s, &project, &kind, &old, &new).await?;
    sqlx::query("UPDATE environments SET origin_host = ? WHERE subdomain = ?")
        .bind(&custom)
        .bind(env)
        .execute(&s.db)
        .await?;
    Ok(changed)
}

/// Info: (20261219 - Luphia) 多個環境：忽略單一環境的錯誤（背景任務與網域操作的後續處理）
pub async fn sync_all(s: &AppState, envs: impl IntoIterator<Item = String>) {
    for env in envs {
        if let Err(e) = sync(s, &env).await {
            tracing::warn!(%env, error = %e, "primary host sync failed");
        }
    }
}

/// Info: (20261219 - Luphia) 背景任務：有自訂網域、指定過主要網址或改寫過變數的環境
pub async fn sweep(s: &AppState) -> ApiResult<()> {
    let envs: Vec<String> = sqlx::query_scalar(
        "SELECT env_subdomain FROM domains WHERE scope = 'user' AND env_subdomain IS NOT NULL \
         UNION SELECT subdomain FROM environments WHERE origin_host IS NOT NULL OR primary_host IS NOT NULL",
    )
    .fetch_all(&s.db)
    .await?;
    sync_all(s, envs).await;
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct PrimaryInput {
    #[serde(default = "default_env")]
    pub env: String,
    /// Info: (20261219 - Luphia) None：恢復自動
    #[serde(default)]
    pub hostname: Option<String>,
}

fn default_env() -> String {
    "production".into()
}

/// Info: (20261219 - Luphia) `PUT /api/projects/{id}/primary-host`
pub async fn set(s: &AppState, me: &CurrentUser, id: &str, input: PrimaryInput) -> ApiResult<Value> {
    owned(s, me, id).await?;
    if input.env != "production" && input.env != "staging" {
        return Err(ApiError::BadRequest("env 需為 production 或 staging。".into()));
    }
    let env: Option<String> = sqlx::query_scalar("SELECT subdomain FROM environments WHERE project = ? AND kind = ?")
        .bind(id)
        .bind(&input.env)
        .fetch_optional(&s.db)
        .await?;
    let env = env.ok_or_else(|| ApiError::BadRequest(format!("這個專案還沒有 {} 環境。", input.env)))?;
    let host = input
        .hostname
        .as_deref()
        .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|h| !h.is_empty());
    if let Some(h) = &host {
        let points: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM domains WHERE scope = 'user' AND hostname = ? AND env_subdomain = ?")
            .bind(h)
            .bind(&env)
            .fetch_one(&s.db)
            .await?;
        if points == 0 {
            return Err(ApiError::BadRequest(format!("{h} 沒有指到這個專案的 {} 環境。", input.env)));
        }
    }
    sqlx::query("UPDATE environments SET primary_host = ? WHERE subdomain = ?")
        .bind(&host)
        .bind(&env)
        .execute(&s.db)
        .await?;
    let rewritten = sync(s, &env).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "project_primary_host",
        Some(id),
        me.audit_detail(Some(&format!("{}: {}", input.env, host.as_deref().unwrap_or("auto"))))
            .as_deref(),
    )
    .await;
    let system: String = sqlx::query_scalar("SELECT hostname FROM environments WHERE subdomain = ?")
        .bind(&env)
        .fetch_one(&s.db)
        .await?;
    let current = custom(s, &env).await?;
    Ok(json!({
        "env": input.env,
        "primary_host": current,
        "url": format!("https://{}", current.clone().unwrap_or(system)),
        "rewritten": rewritten,
    }))
}
