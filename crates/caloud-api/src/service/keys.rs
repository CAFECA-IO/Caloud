//! Info: (20261219 - Luphia) 專案唯讀金鑰（FR-MCP-13，[ADR 0028](../../../../docs/adr/0028-agent-read-keys.md)）：
//! Info: (20261219 - Luphia) 給 AI Agent 經 MCP 讀取專案的驗證結果；不代表任何使用者，不能寫入或部署。
use super::projects::owned;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::db::audit;
use caloud_core::now;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Info: (20261219 - Luphia) 金鑰前綴（與使用者權杖 `cld_` 區分）
pub const KEY_PREFIX: &str = "cld_ro_";
/// Info: (20261219 - Luphia) 每個專案的上限
pub const MAX_KEYS: i64 = 10;
const DAY: i64 = 86_400;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ProjectKey {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub created_by: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_used_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct KeyInput {
    pub name: String,
    #[serde(default)]
    pub days: Option<i64>,
}

fn hash(key: &str) -> String {
    crate::auth::hash_token(key)
}

/// Info: (20261219 - Luphia) `GET /api/projects/{id}/keys`
pub async fn list(s: &AppState, me: &CurrentUser, id: &str) -> ApiResult<Vec<ProjectKey>> {
    owned(s, me, id).await?;
    Ok(sqlx::query_as(
        "SELECT id, name, prefix, created_by, created_at, expires_at, last_used_at FROM project_keys WHERE project = ? ORDER BY created_at DESC",
    )
    .bind(id)
    .fetch_all(&s.db)
    .await?)
}

/// Info: (20261219 - Luphia) `POST /api/projects/{id}/keys`：金鑰只在此時回傳；只能從網頁建立
pub async fn create(s: &AppState, me: &CurrentUser, id: &str, input: KeyInput) -> ApiResult<Value> {
    owned(s, me, id).await?;
    if me.1 != "web" {
        return Err(ApiError::Forbidden);
    }
    let name = input.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(ApiError::BadRequest("請輸入 1 到 64 字的名稱，例如 Claude Code。".into()));
    }
    let days = input.days.unwrap_or(30);
    if !(1..=365).contains(&days) {
        return Err(ApiError::BadRequest("有效天數需介於 1 到 365 天。".into()));
    }
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM project_keys WHERE project = ? AND expires_at > ?")
        .bind(id)
        .bind(now())
        .fetch_one(&s.db)
        .await?;
    if n >= MAX_KEYS {
        return Err(ApiError::Conflict(format!(
            "每個專案最多 {MAX_KEYS} 把有效的金鑰，請先撤銷不用的。"
        )));
    }
    let key = format!("{KEY_PREFIX}{}", caloud_auth::new_token());
    let kid = uuid::Uuid::new_v4().to_string();
    let t = now();
    let prefix: String = key.chars().take(12).collect();
    sqlx::query(
        "INSERT INTO project_keys (id, project, name, key_hash, prefix, created_by, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&kid)
    .bind(id)
    .bind(&name)
    .bind(hash(&key))
    .bind(&prefix)
    .bind(&me.0.account)
    .bind(t)
    .bind(t + days * DAY)
    .execute(&s.db)
    .await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "project_key_create",
        Some(id),
        me.audit_detail(Some(&format!("{name} ({prefix}) {days}d"))).as_deref(),
    )
    .await;
    let url = format!("{}/mcp", s.cfg.public_origin.trim_end_matches('/'));
    Ok(json!({
        "key": key,
        "id": kid,
        "name": name,
        "prefix": prefix,
        "expires_at": t + days * DAY,
        "mcp": {
            "url": url,
            "claude_code": format!("claude mcp add --transport http caloud {url} --header \"Authorization: Bearer {key}\""),
        },
    }))
}

/// Info: (20261219 - Luphia) `DELETE /api/projects/{id}/keys/{kid}`
pub async fn revoke(s: &AppState, me: &CurrentUser, id: &str, kid: &str) -> ApiResult<()> {
    owned(s, me, id).await?;
    let n = sqlx::query("DELETE FROM project_keys WHERE id = ? AND project = ?")
        .bind(kid)
        .bind(id)
        .execute(&s.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(ApiError::NotFound);
    }
    audit(
        &s.db,
        Some(&me.0.account),
        "project_key_revoke",
        Some(id),
        me.audit_detail(Some(kid)).as_deref(),
    )
    .await;
    Ok(())
}

/// Info: (20261219 - Luphia) MCP：有效的金鑰 → (專案, 金鑰名稱)；更新最後使用時間
pub(crate) async fn authenticate(s: &AppState, key: &str) -> ApiResult<(String, String)> {
    let row: Option<(String, String, String)> =
        sqlx::query_as("SELECT id, project, name FROM project_keys WHERE key_hash = ? AND expires_at > ?")
            .bind(hash(key))
            .bind(now())
            .fetch_optional(&s.db)
            .await?;
    let (kid, project, name) = row.ok_or(ApiError::Unauthorized)?;
    if let Err(e) = sqlx::query("UPDATE project_keys SET last_used_at = ? WHERE id = ?")
        .bind(now())
        .bind(&kid)
        .execute(&s.db)
        .await
    {
        tracing::warn!(error = %e, "update key last_used_at failed");
    }
    Ok((project, name))
}
