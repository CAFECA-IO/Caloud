use crate::error::{ApiError, ApiResult};
use crate::AppState;
use alloy_primitives::keccak256;
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::Json;
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use caloud_auth::SignInResponse;
use caloud_core::model::{Role, User};
use caloud_core::now;
use serde_json::{json, Value};

const COOKIE: &str = "caloud_session";
const SESSION_TTL: i64 = 7 * 24 * 3600;
const NONCE_TTL: i64 = 5 * 60;

pub(crate) fn hash_token(t: &str) -> String {
    hex::encode(keccak256(t.as_bytes()))
}

/// Info: (20261219 - Luphia) 前端初始化 CafecaConnect 用；`first_user`：還沒有任何使用者（ADR 0024 登入頁說明）
pub async fn config(State(s): State<AppState>) -> Json<Value> {
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(&s.db).await.unwrap_or(1);
    Json(json!({ "wallet": s.verifier.wallet(), "domain": s.cfg.public_origin, "first_user": users == 0 }))
}

pub async fn nonce(State(s): State<AppState>) -> ApiResult<Json<Value>> {
    let n = caloud_auth::new_nonce();
    sqlx::query("DELETE FROM login_nonces WHERE expires_at < ?")
        .bind(now())
        .execute(&s.db)
        .await?;
    sqlx::query("INSERT INTO login_nonces (nonce, expires_at) VALUES (?, ?)")
        .bind(&n)
        .bind(now() + NONCE_TTL)
        .execute(&s.db)
        .await?;
    Ok(Json(json!({ "nonce": n })))
}

pub async fn login(State(s): State<AppState>, jar: CookieJar, Json(res): Json<SignInResponse>) -> ApiResult<(CookieJar, Json<User>)> {
    let (jar, user) = complete_login(&s, jar, &res, "web").await?;
    Ok((jar, Json(user)))
}

/// Info: (20261219 - Luphia) 驗證錢包回傳的登入結果並建立 session；`/api/auth/login` 與 QR 登入共用（ADR 0030）
async fn complete_login(s: &AppState, jar: CookieJar, res: &SignInResponse, via: &str) -> ApiResult<(CookieJar, User)> {
    if let Some(e) = &res.error {
        return Err(ApiError::BadRequest(format!("錢包回傳錯誤：{e}")));
    }
    let nonce = res
        .message
        .as_ref()
        .map(|m| m.nonce.clone())
        .ok_or_else(|| ApiError::BadRequest("缺少 message".into()))?;
    // Info: (20261219 - Luphia) FR-AUTH-02：不論成功與否都作廢，一個 nonce 只能用一次
    let valid: Option<i64> = sqlx::query_scalar("DELETE FROM login_nonces WHERE nonce = ? RETURNING expires_at")
        .bind(&nonce)
        .fetch_optional(&s.db)
        .await?;
    if !valid.is_some_and(|exp| exp >= now()) {
        return Err(ApiError::BadRequest("nonce 無效或已過期".into()));
    }

    let v = s
        .verifier
        .verify(res, &s.cfg.public_origin, &nonce, now() as u64)
        .await
        .map_err(|e| match e {
            // Info: (20261219 - Luphia) M7-36：CAFECA 服務無法使用時回 503
            caloud_auth::AuthError::Unavailable(_) => ApiError::Unavailable(e.to_string()),
            e => ApiError::BadRequest(e.to_string()),
        })?;

    // Info: (20261219 - Luphia) FR-AUTH-03／04：第一位登入者為 super_admin，其餘為預設角色
    let default_role = Role::parse(&s.cfg.default_role).unwrap_or(Role::Pending);
    let user = caloud_core::db::upsert_login(&s.db, &v.account, v.handle.as_deref(), default_role).await?;
    if user.role == "disabled" {
        return Err(ApiError::Forbidden);
    }

    // Info: (20261219 - Luphia) FR-AUTH-05：DB 只存 token 雜湊
    let token = caloud_auth::new_token();
    sqlx::query("INSERT INTO sessions (token_hash, account, created_at, expires_at) VALUES (?, ?, ?, ?)")
        .bind(hash_token(&token))
        .bind(&user.account)
        .bind(now())
        .bind(now() + SESSION_TTL)
        .execute(&s.db)
        .await?;
    let detail = if via == "web" {
        user.role.clone()
    } else {
        format!("{}; via={via}", user.role)
    };
    caloud_core::db::audit(&s.db, Some(&user.account), "user_login", None, Some(&detail)).await;

    let cookie = Cookie::build((COOKIE, token))
        .path("/")
        .http_only(true)
        .secure(s.cfg.public_origin.starts_with("https://"))
        .same_site(SameSite::Strict)
        .max_age(time_dur(SESSION_TTL))
        .build();
    Ok((jar.add(cookie), user))
}

// Info: (20261219 - Luphia) ───────────── 跨裝置 QR 登入（FR-AUTH-09，ADR 0030） ─────────────

const RELAY_COOKIE: &str = "caloud_relay";
const RELAY_PATH: &str = "/api/auth/relay";
const RELAY_TTL: i64 = 10 * 60;
/// Info: (20261219 - Luphia) 錢包回傳本文上限
pub const RELAY_BODY_MAX: usize = 16 * 1024;

#[derive(sqlx::FromRow)]
struct Relay {
    secret_hash: String,
    link: Option<String>,
    response: Option<String>,
    expires_at: i64,
}

async fn relay(s: &AppState, id: &str) -> ApiResult<Relay> {
    sqlx::query_as("SELECT secret_hash, link, response, expires_at FROM login_relays WHERE id = ?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .filter(|r: &Relay| r.expires_at >= now())
        .ok_or(ApiError::NotFound)
}

/// Info: (20261219 - Luphia) 只有發起的瀏覽器（帶 `caloud_relay` cookie）可以操作
async fn own_relay(s: &AppState, jar: &CookieJar, id: &str) -> ApiResult<Relay> {
    let r = relay(s, id).await?;
    let secret = jar.get(RELAY_COOKIE).ok_or(ApiError::Forbidden)?;
    (hash_token(secret.value()) == r.secret_hash)
        .then_some(r)
        .ok_or(ApiError::Forbidden)
}

/// Info: (20261219 - Luphia) `POST /api/auth/relay`
pub async fn relay_start(State(s): State<AppState>, jar: CookieJar) -> ApiResult<(CookieJar, Json<Value>)> {
    let t = now();
    sqlx::query("DELETE FROM login_relays WHERE expires_at < ?")
        .bind(t)
        .execute(&s.db)
        .await?;
    sqlx::query("DELETE FROM login_nonces WHERE expires_at < ?")
        .bind(t)
        .execute(&s.db)
        .await?;
    let (id, nonce, secret) = (caloud_auth::new_nonce(), caloud_auth::new_nonce(), caloud_auth::new_token());
    sqlx::query("INSERT INTO login_nonces (nonce, expires_at) VALUES (?, ?)")
        .bind(&nonce)
        .bind(t + RELAY_TTL)
        .execute(&s.db)
        .await?;
    sqlx::query("INSERT INTO login_relays (id, nonce, secret_hash, created_at, expires_at) VALUES (?, ?, ?, ?, ?)")
        .bind(&id)
        .bind(&nonce)
        .bind(hash_token(&secret))
        .bind(t)
        .bind(t + RELAY_TTL)
        .execute(&s.db)
        .await?;
    let cookie = Cookie::build((RELAY_COOKIE, secret))
        .path(RELAY_PATH)
        .http_only(true)
        .secure(s.cfg.public_origin.starts_with("https://"))
        .same_site(SameSite::Strict)
        .max_age(time_dur(RELAY_TTL))
        .build();
    let origin = s.cfg.public_origin.trim_end_matches('/');
    Ok((
        jar.add(cookie),
        Json(json!({
            "id": id,
            "nonce": nonce,
            "response_uri": format!("{origin}{RELAY_PATH}/callback"),
            "short_url": format!("{origin}{RELAY_PATH}/{id}/go"),
            "expires_at": t + RELAY_TTL,
        })),
    ))
}

#[derive(serde::Deserialize)]
pub struct LinkInput {
    link: String,
}

/// Info: (20261219 - Luphia) `PUT /api/auth/relay/{id}/link`：只接受錢包的登入連結
pub async fn relay_link(
    State(s): State<AppState>,
    jar: CookieJar,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(b): Json<LinkInput>,
) -> ApiResult<axum::http::StatusCode> {
    own_relay(&s, &jar, &id).await?;
    let prefix = format!("{}/dl/auth?", s.verifier.wallet().trim_end_matches('/'));
    if !b.link.starts_with(&prefix) || b.link.len() > 8192 {
        return Err(ApiError::BadRequest("不是 CAFECA 錢包的登入連結。".into()));
    }
    sqlx::query("UPDATE login_relays SET link = ? WHERE id = ?")
        .bind(&b.link)
        .bind(&id)
        .execute(&s.db)
        .await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Info: (20261219 - Luphia) `GET /api/auth/relay/{id}/go`：QR 的短網址，導向錢包
pub async fn relay_go(State(s): State<AppState>, axum::extract::Path(id): axum::extract::Path<String>) -> axum::response::Response {
    use axum::response::IntoResponse;
    match relay(&s, &id).await.ok().and_then(|r| r.link) {
        Some(link) => axum::response::Redirect::to(&link).into_response(),
        None => (
            axum::http::StatusCode::NOT_FOUND,
            axum::response::Html(
                "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Caloud</title>\
                 <p>這個登入 QR code 已過期或不存在。請回到電腦上的 Caloud，按「用其他裝置登入」重新產生。</p>",
            ),
        )
            .into_response(),
    }
}

/// Info: (20261219 - Luphia) `POST /api/auth/relay/callback`：錢包以 text/plain 送出；一律 204
pub async fn relay_callback(State(s): State<AppState>, body: axum::body::Bytes) -> axum::http::StatusCode {
    let ok = axum::http::StatusCode::NO_CONTENT;
    if body.len() > RELAY_BODY_MAX {
        return ok;
    }
    let Ok(v) = serde_json::from_slice::<Value>(&body) else { return ok };
    let Some(id) = v.get("state").and_then(Value::as_str) else {
        return ok;
    };
    if let Err(e) = sqlx::query("UPDATE login_relays SET response = ? WHERE id = ? AND response IS NULL AND expires_at >= ?")
        .bind(String::from_utf8_lossy(&body).into_owned())
        .bind(id)
        .bind(now())
        .execute(&s.db)
        .await
    {
        tracing::warn!(error = %e, "relay callback failed");
    }
    ok
}

/// Info: (20261219 - Luphia) `POST /api/auth/relay/{id}/poll`
pub async fn relay_poll(
    State(s): State<AppState>,
    jar: CookieJar,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> ApiResult<(CookieJar, Json<Value>)> {
    let r = own_relay(&s, &jar, &id).await?;
    let Some(raw) = r.response else {
        return Ok((jar, Json(json!({ "status": "waiting" }))));
    };
    sqlx::query("DELETE FROM login_relays WHERE id = ?")
        .bind(&id)
        .execute(&s.db)
        .await?;
    let jar = jar.remove(Cookie::build(RELAY_COOKIE).path(RELAY_PATH));
    let res: SignInResponse = serde_json::from_str(&raw).map_err(|_| ApiError::BadRequest("錢包回傳的格式錯誤".into()))?;
    let (jar, user) = complete_login(&s, jar, &res, "qr").await?;
    Ok((jar, Json(json!({ "status": "done", "user": user }))))
}

fn time_dur(secs: i64) -> time::Duration {
    time::Duration::seconds(secs)
}

/// Info: (20261219 - Luphia) FR-AUTH-06
pub async fn logout(State(s): State<AppState>, jar: CookieJar) -> ApiResult<CookieJar> {
    if let Some(c) = jar.get(COOKIE) {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
            .bind(hash_token(c.value()))
            .execute(&s.db)
            .await?;
    }
    Ok(jar.remove(Cookie::build(COOKIE).path("/")))
}

pub async fn me(user: CurrentUser) -> Json<User> {
    Json(user.0)
}

/// Info: (20261219 - Luphia) 已登入的使用者與操作來源：`web`（session cookie）或 `mcp:<權杖名稱>`（API 權杖）
pub struct CurrentUser(pub User, pub String);

impl CurrentUser {
    /// Info: (20261219 - Luphia) FR-MCP-07、FR-OPS-01：稽核細節一律附上來源（`via=web`、`via=mcp:<權杖名稱>`；GitHub 觸發者為 `via=github`）
    pub fn audit_detail(&self, extra: Option<&str>) -> Option<String> {
        Some(match extra {
            Some(x) => format!("via={}; {x}", self.1),
            None => format!("via={}", self.1),
        })
    }
    pub fn role(&self) -> Role {
        Role::parse(&self.0.role).unwrap_or(Role::Disabled)
    }
    pub fn require_deploy(&self) -> ApiResult<()> {
        self.role().can_deploy().then_some(()).ok_or(ApiError::Forbidden)
    }
    pub fn require_admin(&self) -> ApiResult<()> {
        self.role().is_admin().then_some(()).ok_or(ApiError::Forbidden)
    }
    /// Info: (20261219 - Luphia) 資源擁有者或 admin
    pub fn can_manage(&self, owner: &str) -> bool {
        self.0.account == owner || self.role().is_admin()
    }
}

/// Info: (20261219 - Luphia) 由 session cookie 取得使用者（含 pending）與 session 的雜湊；OAuth 授權頁用（ADR 0046）
pub(crate) async fn session_user(s: &AppState, headers: &axum::http::HeaderMap) -> Option<(User, String)> {
    let jar = CookieJar::from_headers(headers);
    let hash = hash_token(jar.get(COOKIE)?.value());
    let user: Option<User> =
        sqlx::query_as("SELECT u.* FROM sessions s JOIN users u ON u.account = s.account WHERE s.token_hash = ? AND s.expires_at > ?")
            .bind(&hash)
            .bind(now())
            .fetch_optional(&s.db)
            .await
            .ok()
            .flatten();
    user.map(|u| (u, hash))
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, s: &AppState) -> Result<Self, Self::Rejection> {
        let jar = CookieJar::from_headers(&parts.headers);
        let token = jar.get(COOKIE).ok_or(ApiError::Unauthorized)?;
        let user: Option<User> =
            sqlx::query_as("SELECT u.* FROM sessions s JOIN users u ON u.account = s.account WHERE s.token_hash = ? AND s.expires_at > ?")
                .bind(hash_token(token.value()))
                .bind(now())
                .fetch_optional(&s.db)
                .await?;
        match user {
            Some(u) if u.role != "disabled" => Ok(CurrentUser(u, "web".into())),
            _ => Err(ApiError::Unauthorized),
        }
    }
}

/// Info: (20261231 - Luphia) FR-ENV-06 變更備份設定或建立工作要求同一份瀏覽器工作階段在 15 分鐘內完成登入。
pub(crate) struct RecentUser(pub CurrentUser);

impl FromRequestParts<AppState> for RecentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, s: &AppState) -> Result<Self, Self::Rejection> {
        let user = CurrentUser::from_request_parts(parts, s).await?;
        let jar = CookieJar::from_headers(&parts.headers);
        let cookie = jar.get(COOKIE).ok_or(ApiError::Unauthorized)?;
        let t = now();
        let recent: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE token_hash=? AND account=? AND expires_at>? AND created_at BETWEEN ? AND ?)",
        )
        .bind(hash_token(cookie.value()))
        .bind(&user.0.account)
        .bind(t)
        .bind(t - 900)
        .bind(t)
        .fetch_one(&s.db)
        .await?;
        recent
            .then_some(Self(user))
            .ok_or_else(|| ApiError::ForbiddenMsg("請重新登入後在 15 分鐘內執行備份操作。".into()))
    }
}
