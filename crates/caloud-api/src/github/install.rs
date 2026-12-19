//! Info: (20261219 - Luphia) GitHub App 安裝與擁有者確認（FR-GH-01，ADR 0017）。
//!
//! Info: (20261219 - Luphia) 1. `install_url`：一次性 state（綁定發起的 Caloud 帳號，10 分鐘）
//! Info: (20261219 - Luphia) 2. GitHub 回呼 `/api/github/callback` → 302 到主控台，由同站的頁面呼叫 `complete`
//! Info: (20261219 - Luphia)    （session cookie 為 SameSite=Strict，跨站導回時不會帶上）
//! Info: (20261219 - Luphia) 3. `complete`：確認 session 與 state 是同一個帳號，交換一次性 user token，
//! Info: (20261219 - Luphia)    以 `GET /user/installations` 確認安裝屬於這個 GitHub 使用者，再綁定
use super::app::{creds, gh_get, installation_token};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::db::audit;
use caloud_core::now;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Installation {
    pub id: i64,
    #[serde(skip)]
    pub owner: String,
    pub account_login: String,
    pub account_type: String,
    pub suspended: bool,
    pub created_at: i64,
}

#[derive(Debug, Serialize)]
pub struct Repo {
    pub full_name: String,
    pub private: bool,
    pub default_branch: String,
    /// Info: (20261219 - Luphia) GitHub 儲存庫說明（沒有時 null）
    pub description: Option<String>,
    /// Info: (20261219 - Luphia) 最近一次 push（Unix 秒；沒有時 null），匯入畫面依此排序
    pub pushed_at: Option<i64>,
}

/// Info: (20261219 - Luphia) GitHub 的 RFC 3339 時間 → Unix 秒
fn unix(v: &Value) -> Option<i64> {
    let t = time::OffsetDateTime::parse(v.as_str()?, &time::format_description::well_known::Rfc3339).ok()?;
    Some(t.unix_timestamp())
}

#[derive(Debug, Deserialize)]
pub struct CompleteInput {
    pub code: String,
    #[serde(default)]
    pub installation_id: Option<i64>,
    pub state: String,
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

/// Info: (20261219 - Luphia) FR-GH-01：安裝網址（state 一次性、綁定帳號、10 分鐘）
pub async fn install_url(s: &AppState, me: &CurrentUser) -> ApiResult<String> {
    me.require_deploy()?;
    let c = creds(s)
        .await?
        .ok_or_else(|| ApiError::Conflict("GitHub App 尚未設定，請洽管理員。".into()))?;
    let state = caloud_auth::new_token();
    s.github.put_state(state.clone(), me.0.account.clone());
    Ok(format!("{}/apps/{}/installations/new?state={state}", s.cfg.github_web, c.slug))
}

/// Info: (20261219 - Luphia) ADR 0027：連結已安裝的組織（OAuth 授權，回到同一個 callback）
pub async fn authorize_url(s: &AppState, me: &CurrentUser) -> ApiResult<String> {
    me.require_deploy()?;
    let c = creds(s)
        .await?
        .ok_or_else(|| ApiError::Conflict("GitHub App 尚未設定，請洽管理員。".into()))?;
    let state = caloud_auth::new_token();
    s.github.put_state(state.clone(), me.0.account.clone());
    Ok(format!(
        "{}/login/oauth/authorize?client_id={}&state={state}",
        s.cfg.github_web, c.client_id
    ))
}

/// Info: (20261219 - Luphia) 這位 GitHub 使用者在安裝中可存取的儲存庫（最多 500 個）
async fn user_repos(s: &AppState, user_auth: &str, id: i64) -> ApiResult<Vec<String>> {
    let mut out = Vec::new();
    for page in 1..=5 {
        let v = gh_get(
            s,
            &format!("/user/installations/{id}/repositories?per_page=100&page={page}"),
            user_auth,
        )
        .await
        .map_err(|e| bad(e.to_string()))?;
        let repos = v["repositories"].as_array().cloned().unwrap_or_default();
        let n = repos.len();
        out.extend(repos.iter().filter_map(|r| r["full_name"].as_str().map(str::to_string)));
        if n < 100 {
            break;
        }
    }
    out.sort();
    Ok(out)
}

/// Info: (20261219 - Luphia) FR-GH-01、ADR 0027：確認 GitHub 使用者可存取的安裝並加入成員
pub async fn complete(s: &AppState, me: &CurrentUser, input: CompleteInput) -> ApiResult<Vec<Installation>> {
    me.require_deploy()?;
    let account = s
        .github
        .take_state(&input.state)
        .ok_or_else(|| bad("授權已過期或無效，請重新連結 GitHub。"))?;
    if account != me.0.account {
        return Err(ApiError::Forbidden);
    }
    let c = creds(s).await?.ok_or_else(|| ApiError::Conflict("GitHub App 尚未設定。".into()))?;
    // Info: (20261219 - Luphia) 一次性 user token：只用於確認身分與可存取的儲存庫，不保存
    let res: Value = s
        .http
        .post(format!("{}/login/oauth/access_token", s.cfg.github_web))
        .header("accept", "application/json")
        .header("user-agent", "Caloud")
        .form(&[
            ("client_id", c.client_id.as_str()),
            ("client_secret", c.client_secret.as_str()),
            ("code", input.code.as_str()),
        ])
        .send()
        .await
        .map_err(|e| bad(format!("無法連線 GitHub：{}", e.without_url())))?
        .json()
        .await
        .map_err(|_| bad("GitHub 回應格式錯誤。"))?;
    let user_token = res["access_token"].as_str().ok_or_else(|| {
        bad(format!(
            "GitHub 授權失敗：{}",
            res["error_description"].as_str().unwrap_or("未知錯誤")
        ))
    })?;
    let user_auth = format!("Bearer {user_token}");
    let github_login = gh_get(s, "/user", &user_auth)
        .await
        .ok()
        .and_then(|u| u["login"].as_str().map(str::to_string));
    let list = gh_get(s, "/user/installations?per_page=100", &user_auth)
        .await
        .map_err(|e| bad(e.to_string()))?;
    let all = list["installations"].as_array().cloned().unwrap_or_default();
    let picked: Vec<&Value> = match input.installation_id {
        Some(id) => vec![all.iter().find(|i| i["id"].as_i64() == Some(id)).ok_or(ApiError::Forbidden)?],
        None => all.iter().collect(),
    };
    if picked.is_empty() {
        return Err(ApiError::Conflict(
            "你的 GitHub 帳號沒有可存取的 Caloud App 安裝；請組織管理者先安裝 App，或改按「安裝到其他帳號或組織」。".into(),
        ));
    }
    let mut ids = Vec::new();
    for inst in picked {
        let Some(id) = inst["id"].as_i64() else { continue };
        let login = inst["account"]["login"].as_str().unwrap_or_default().to_string();
        let kind = inst["account"]["type"].as_str().unwrap_or("User").to_string();
        let repos = user_repos(s, &user_auth, id).await?;
        let t = now();
        sqlx::query(
            "INSERT INTO github_installations (id, owner, account_login, account_type, suspended, created_at) VALUES (?, ?, ?, ?, 0, ?)
             ON CONFLICT(id) DO UPDATE SET account_login = excluded.account_login, account_type = excluded.account_type",
        )
        .bind(id)
        .bind(&me.0.account)
        .bind(&login)
        .bind(&kind)
        .bind(t)
        .execute(&s.db)
        .await?;
        sqlx::query(
            "INSERT INTO github_installation_members (installation, account, github_login, repos, linked_at) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(installation, account) DO UPDATE SET github_login = excluded.github_login, repos = excluded.repos, linked_at = excluded.linked_at",
        )
        .bind(id)
        .bind(&me.0.account)
        .bind(&github_login)
        .bind(serde_json::to_string(&repos).unwrap_or_else(|_| "[]".into()))
        .bind(t)
        .execute(&s.db)
        .await?;
        audit(
            &s.db,
            Some(&me.0.account),
            "github_link",
            Some(&id.to_string()),
            Some(&format!(
                "{login} as {}; {} repos",
                github_login.as_deref().unwrap_or("?"),
                repos.len()
            )),
        )
        .await;
        ids.push(id);
    }
    let mut out = Vec::new();
    for id in ids {
        out.push(member(s, me, id).await?.0);
    }
    Ok(out)
}

/// Info: (20261219 - Luphia) 自己連結的安裝（admin+ 看全部）
pub async fn list(s: &AppState, me: &CurrentUser) -> ApiResult<Vec<Installation>> {
    me.require_deploy()?;
    let q = if me.role().is_admin() {
        sqlx::query_as("SELECT * FROM github_installations ORDER BY account_login")
    } else {
        sqlx::query_as(
            "SELECT i.* FROM github_installations i JOIN github_installation_members m ON m.installation = i.id \
             WHERE m.account = ? ORDER BY i.account_login",
        )
        .bind(&me.0.account)
    };
    Ok(q.fetch_all(&s.db).await?)
}

/// Info: (20261219 - Luphia) 必須是安裝的成員（或 admin+）；回傳安裝與可匯入的儲存庫（None＝全部）
pub async fn member(s: &AppState, me: &CurrentUser, id: i64) -> ApiResult<(Installation, Option<Vec<String>>)> {
    me.require_deploy()?;
    let i: Installation = sqlx::query_as("SELECT * FROM github_installations WHERE id = ?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)?;
    let row: Option<(Option<String>,)> =
        sqlx::query_as("SELECT repos FROM github_installation_members WHERE installation = ? AND account = ?")
            .bind(id)
            .bind(&me.0.account)
            .fetch_optional(&s.db)
            .await?;
    match row {
        Some((repos,)) => Ok((i, repos.and_then(|r| serde_json::from_str(&r).ok()))),
        None if me.role().is_admin() => Ok((i, None)),
        None => Err(ApiError::Forbidden),
    }
}

/// Info: (20261219 - Luphia) 可匯入的儲存庫（最多 500 個；成員只看到自己在 GitHub 有權限的）
pub async fn repositories(s: &AppState, me: &CurrentUser, id: i64) -> ApiResult<Vec<Repo>> {
    let (inst, allowed) = member(s, me, id).await?;
    if inst.suspended {
        return Err(ApiError::Conflict("這個 GitHub 安裝已暫停。".into()));
    }
    let token = installation_token(s, id).await.map_err(|e| bad(e.to_string()))?;
    let mut out = Vec::new();
    for page in 1..=5 {
        let v = gh_get(
            s,
            &format!("/installation/repositories?per_page=100&page={page}"),
            &format!("Bearer {token}"),
        )
        .await
        .map_err(|e| bad(e.to_string()))?;
        let repos = v["repositories"].as_array().cloned().unwrap_or_default();
        let n = repos.len();
        out.extend(repos.into_iter().filter_map(|r| {
            Some(Repo {
                full_name: r["full_name"].as_str()?.to_string(),
                private: r["private"].as_bool().unwrap_or(false),
                default_branch: r["default_branch"].as_str().unwrap_or("main").to_string(),
                description: r["description"]
                    .as_str()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                    .map(str::to_string),
                pushed_at: unix(&r["pushed_at"]),
            })
        }));
        if n < 100 {
            break;
        }
    }
    if let Some(a) = &allowed {
        out.retain(|r| a.iter().any(|x| x.eq_ignore_ascii_case(&r.full_name)));
    }
    out.sort_by(|a, b| a.full_name.cmp(&b.full_name));
    Ok(out)
}

/// Info: (20261219 - Luphia) 匯入前檢查：成員可匯入這個儲存庫（ADR 0027）
pub async fn can_import(s: &AppState, me: &CurrentUser, id: i64, full_name: &str) -> ApiResult<Installation> {
    let (inst, allowed) = member(s, me, id).await?;
    if let Some(a) = allowed {
        if !a.iter().any(|x| x.eq_ignore_ascii_case(full_name)) {
            return Err(ApiError::Conflict(
                "你在 GitHub 沒有這個儲存庫的權限；請在 GitHub 取得權限後，於匯入畫面按「重新整理權限」。".into(),
            ));
        }
    }
    Ok(inst)
}

/// Info: (20261219 - Luphia) `DELETE /api/github/installations/{id}/link`：移除連結（admin+ 可指定他人）
pub async fn unlink(s: &AppState, me: &CurrentUser, id: i64, account: Option<&str>) -> ApiResult<()> {
    me.require_deploy()?;
    let target = match account {
        Some(a) if a != me.0.account => {
            me.require_admin()?;
            a.to_string()
        }
        _ => me.0.account.clone(),
    };
    let n = sqlx::query("DELETE FROM github_installation_members WHERE installation = ? AND account = ?")
        .bind(id)
        .bind(&target)
        .execute(&s.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(ApiError::NotFound);
    }
    audit(&s.db, Some(&me.0.account), "github_unlink", Some(&id.to_string()), Some(&target)).await;
    Ok(())
}

/// Info: (20261219 - Luphia) `owner/repo` 格式
pub fn valid_full_name(s: &str) -> bool {
    let mut parts = s.split('/');
    let ok = |p: Option<&str>| {
        p.is_some_and(|p| {
            !p.is_empty()
                && p.len() <= 100
                && p != "."
                && p != ".."
                && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    };
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

#[cfg(test)]
mod tests {
    #[test]
    fn full_name_rules() {
        assert!(super::valid_full_name("CAFECA-IO/iSunFA"));
        assert!(super::valid_full_name("a/b.c_d"));
        assert!(!super::valid_full_name("a"));
        assert!(!super::valid_full_name("a/b/c"));
        assert!(!super::valid_full_name("a/.."));
        assert!(!super::valid_full_name("a/b?x=1"));
    }
}
