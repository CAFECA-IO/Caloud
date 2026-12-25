//! Info: (20261219 - Luphia) MCP 的 OAuth 2.1 授權伺服器（FR-MCP-14，[ADR 0046](../../../docs/adr/0046-mcp-oauth.md)，規格見 docs/06 §3.9）。
//!
//! Info: (20261219 - Luphia) - 用戶端只以 Client ID Metadata Document（CIMD）識別，不開放動態註冊
//! Info: (20261219 - Luphia) - 授權頁由伺服器輸出、不含 JavaScript；登入沿用管理介面的 CAFECA 登入
//! Info: (20261219 - Luphia) - 一律 PKCE S256；access token 1 小時，refresh token 每次輪替並偵測重放；授權 30 天未使用即失效
//! Info: (20261219 - Luphia) - token 不透明，只存 keccak256 雜湊
use crate::auth::{hash_token, session_user};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use axum::extract::rejection::FormRejection;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use base64::Engine;
use caloud_core::db::audit;
use caloud_core::model::{Role, Scope, User};
use caloud_core::now;
use reqwest::Url;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

pub const ACCESS_PREFIX: &str = "cld_at_";
pub const REFRESH_PREFIX: &str = "cld_rt_";
const ACCESS_TTL: i64 = 3600;
const CODE_TTL: i64 = 600;
const GRANT_IDLE: i64 = 30 * 86_400;
const CLIENT_CACHE: i64 = 86_400;
const CIMD_MAX: usize = 16 * 1024;
const CIMD_TIMEOUT: Duration = Duration::from_secs(3);

fn origin(s: &AppState) -> &str {
    s.cfg.public_origin.trim_end_matches('/')
}

/// Info: (20261219 - Luphia) 受保護資源：使用者在 MCP 用戶端輸入的網址
pub fn resource(s: &AppState) -> String {
    format!("{}/mcp", origin(s))
}

/// Info: (20261219 - Luphia) `/mcp` 未授權時的 `WWW-Authenticate`
pub fn www_authenticate(s: &AppState) -> String {
    format!(
        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\", scope=\"{}\"",
        origin(s),
        Scope::Read.as_str()
    )
}

fn scopes_supported() -> Vec<&'static str> {
    Scope::ALL.iter().map(Scope::as_str).collect()
}

// Info: (20261219 - Luphia) ───────────────────────── 中繼資料 ─────────────────────────

fn public_json(v: Value) -> Response {
    let mut r = Json(v).into_response();
    let h = r.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600"));
    r
}

/// Info: (20261219 - Luphia) `GET /.well-known/oauth-protected-resource[/mcp]`（RFC 9728）
pub async fn protected_resource(State(s): State<AppState>) -> Response {
    public_json(json!({
        "resource": resource(&s),
        "authorization_servers": [origin(&s)],
        "scopes_supported": scopes_supported(),
        "bearer_methods_supported": ["header"],
        "resource_name": "Caloud MCP",
    }))
}

/// Info: (20261219 - Luphia) `GET /.well-known/oauth-authorization-server`（RFC 8414）；沒有 `registration_endpoint`
pub async fn authorization_server(State(s): State<AppState>) -> Response {
    let o = origin(&s);
    public_json(json!({
        "issuer": o,
        "authorization_endpoint": format!("{o}/oauth/authorize"),
        "token_endpoint": format!("{o}/oauth/token"),
        "revocation_endpoint": format!("{o}/oauth/revoke"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "client_id_metadata_document_supported": true,
        "authorization_response_iss_parameter_supported": true,
        "scopes_supported": scopes_supported(),
    }))
}

// Info: (20261219 - Luphia) ───────────────────────── 用戶端（CIMD） ─────────────────────────

#[derive(Debug, Clone)]
pub struct Client {
    pub client_id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
}

/// Info: (20261219 - Luphia) 開發模式（public origin 不是 https）允許 http 與本機位址的 CIMD，方便本機測試；正式環境一律 https 且只連公開位址
fn dev_mode(s: &AppState) -> bool {
    !s.cfg.public_origin.starts_with("https://")
}

/// Info: (20261219 - Luphia) CIMD 只連公開位址（防 SSRF）
pub fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public_ip(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            !(v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || (seg[0] & 0xfe00) == 0xfc00 || (seg[0] & 0xffc0) == 0xfe80)
        }
    }
}

/// Info: (20261219 - Luphia) `client_id` 必須是 https 網址（開發模式也接受 http），有路徑、沒有帳密與 fragment
fn parse_client_id(s: &AppState, client_id: &str) -> Result<Url, String> {
    let u = Url::parse(client_id).map_err(|_| "client_id 不是有效的網址。".to_string())?;
    let scheme_ok = u.scheme() == "https" || (dev_mode(s) && u.scheme() == "http");
    if !scheme_ok || u.host_str().is_none() || !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() {
        return Err("client_id 必須是 https 網址（Client ID Metadata Document）。Caloud 不支援動態註冊的用戶端。".into());
    }
    if u.path() == "/" || u.path().is_empty() {
        return Err("client_id 網址必須包含路徑。".into());
    }
    Ok(u)
}

#[derive(sqlx::FromRow)]
struct ClientRow {
    client_id: String,
    name: String,
    redirect_uris: String,
}

/// Info: (20261219 - Luphia) 取得用戶端：24 小時內的快取，否則抓取 CIMD
pub async fn fetch_client(s: &AppState, client_id: &str) -> Result<Client, String> {
    let url = parse_client_id(s, client_id)?;
    let cached: Option<ClientRow> =
        sqlx::query_as("SELECT client_id, name, redirect_uris FROM oauth_clients WHERE client_id = ? AND fetched_at > ?")
            .bind(client_id)
            .bind(now() - CLIENT_CACHE)
            .fetch_optional(&s.db)
            .await
            .map_err(|_| "伺服器錯誤，請稍後再試。".to_string())?;
    if let Some(c) = cached {
        let redirect_uris = serde_json::from_str(&c.redirect_uris).unwrap_or_default();
        return Ok(Client {
            client_id: c.client_id,
            name: c.name,
            redirect_uris,
        });
    }
    let doc = download(s, &url).await?;
    let client = parse_metadata(client_id, &url, &doc)?;
    let uris = serde_json::to_string(&client.redirect_uris).unwrap_or_else(|_| "[]".into());
    sqlx::query(
        "INSERT INTO oauth_clients (client_id, name, redirect_uris, fetched_at) VALUES (?, ?, ?, ?)
         ON CONFLICT(client_id) DO UPDATE SET name = excluded.name, redirect_uris = excluded.redirect_uris, fetched_at = excluded.fetched_at",
    )
    .bind(client_id)
    .bind(&client.name)
    .bind(&uris)
    .bind(now())
    .execute(&s.db)
    .await
    .map_err(|_| "伺服器錯誤，請稍後再試。".to_string())?;
    Ok(client)
}

/// Info: (20261219 - Luphia) 下載 CIMD：先解析位址並檢查，再固定連到檢查過的位址（防 DNS rebinding）；不跟隨轉址、3 秒、16 KB
async fn download(s: &AppState, url: &Url) -> Result<Vec<u8>, String> {
    let fail = || "無法取得用戶端的 Client ID Metadata Document，請確認應用程式的設定。".to_string();
    let host = url.host_str().ok_or_else(fail)?.to_string();
    let port = url.port_or_known_default().ok_or_else(fail)?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<SocketAddr> = match bare.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => tokio::time::timeout(CIMD_TIMEOUT, tokio::net::lookup_host((host.as_str(), port)))
            .await
            .map_err(|_| fail())?
            .map_err(|_| fail())?
            .collect(),
    };
    let addr = *addrs.first().ok_or_else(fail)?;
    if !dev_mode(s) && addrs.iter().any(|a| !public_ip(a.ip())) {
        return Err("用戶端的 Client ID Metadata Document 位於不允許的位址。".into());
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(CIMD_TIMEOUT)
        .resolve(&host, addr)
        .build()
        .map_err(|_| fail())?;
    let mut res = client
        .get(url.clone())
        .header(header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| fail())?;
    if res.status() != reqwest::StatusCode::OK {
        return Err(fail());
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| fail())? {
        body.extend_from_slice(&chunk);
        if body.len() > CIMD_MAX {
            return Err("用戶端的 Client ID Metadata Document 太大。".into());
        }
    }
    Ok(body)
}

fn parse_metadata(client_id: &str, url: &Url, doc: &[u8]) -> Result<Client, String> {
    let bad = || "用戶端的 Client ID Metadata Document 格式不正確。".to_string();
    let v: Value = serde_json::from_slice(doc).map_err(|_| bad())?;
    if v.get("client_id").and_then(Value::as_str) != Some(client_id) {
        return Err("用戶端的 Client ID Metadata Document 中的 client_id 與網址不符。".into());
    }
    if let Some(m) = v.get("token_endpoint_auth_method").and_then(Value::as_str) {
        if m != "none" {
            return Err("Caloud 只支援公開用戶端（token_endpoint_auth_method 為 none）。".into());
        }
    }
    let redirect_uris: Vec<String> = v
        .get("redirect_uris")
        .and_then(Value::as_array)
        .ok_or_else(bad)?
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .take(20)
        .collect();
    if redirect_uris.is_empty() {
        return Err(bad());
    }
    let name = v
        .get("client_name")
        .and_then(Value::as_str)
        .map(|n| n.trim().chars().take(60).collect::<String>())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| url.host_str().unwrap_or("未命名的應用程式").to_string());
    Ok(Client {
        client_id: client_id.to_string(),
        name,
        redirect_uris,
    })
}

/// Info: (20261219 - Luphia) 回呼網址必須完全相同；loopback（`http://localhost`、`http://127.0.0.1`）比對時忽略埠號（RFC 8252 §7.3）
pub fn redirect_allowed(registered: &[String], given: &str) -> bool {
    let Ok(g) = Url::parse(given) else { return false };
    if g.fragment().is_some() {
        return false;
    }
    let loopback = |u: &Url| u.scheme() == "http" && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    registered.iter().any(|r| {
        if r == given {
            return g.scheme() == "https" || loopback(&g);
        }
        let Ok(r) = Url::parse(r) else { return false };
        loopback(&r) && loopback(&g) && r.host_str() == g.host_str() && r.path() == g.path() && r.query() == g.query()
    })
}

/// Info: (20261219 - Luphia) 授權頁 `form-action` 要允許的回呼 origin
fn redirect_origin(redirect_uri: &str) -> String {
    match Url::parse(redirect_uri) {
        Ok(u) if u.scheme() == "http" && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) => {
            "http://localhost:* http://127.0.0.1:* http://[::1]:*".into()
        }
        Ok(u) => u.origin().ascii_serialization(),
        Err(_) => String::new(),
    }
}

// Info: (20261219 - Luphia) ───────────────────────── 授權請求 ─────────────────────────

/// Info: (20261219 - Luphia) 驗證過的授權請求
struct AuthRequest {
    client: Client,
    redirect_uri: String,
    code_challenge: String,
    state: Option<String>,
    resource: String,
    /// Info: (20261219 - Luphia) 用戶端要求的範圍（未指定時為全部）；實際列出時再與角色取交集
    requested: Vec<Scope>,
}

/// Info: (20261219 - Luphia) 只能顯示在頁面上的錯誤（不轉址），或要轉址回用戶端的錯誤
enum AuthError {
    Page(String),
    Redirect {
        redirect_uri: String,
        state: Option<String>,
        error: &'static str,
        description: String,
    },
}

async fn validate(s: &AppState, q: &HashMap<String, String>) -> Result<AuthRequest, AuthError> {
    let get = |k: &str| q.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let client_id = get("client_id").ok_or_else(|| AuthError::Page("缺少 client_id。".into()))?;
    let client = fetch_client(s, client_id).await.map_err(AuthError::Page)?;
    let redirect_uri = get("redirect_uri").ok_or_else(|| AuthError::Page("缺少 redirect_uri。".into()))?;
    if !redirect_allowed(&client.redirect_uris, redirect_uri) {
        return Err(AuthError::Page(
            "回呼網址（redirect_uri）不在這個應用程式登錄的清單中，為了安全不會轉址。".into(),
        ));
    }
    let state = get("state").map(str::to_string);
    let fail = |error: &'static str, description: &str| AuthError::Redirect {
        redirect_uri: redirect_uri.to_string(),
        state: state.clone(),
        error,
        description: description.to_string(),
    };
    if get("response_type") != Some("code") {
        return Err(fail("unsupported_response_type", "只支援 response_type=code"));
    }
    if get("code_challenge_method") != Some("S256") {
        return Err(fail("invalid_request", "必須使用 PKCE（code_challenge_method=S256）"));
    }
    let code_challenge = get("code_challenge")
        .filter(|c| (43..=128).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        .ok_or_else(|| fail("invalid_request", "code_challenge 格式不正確"))?;
    let resource = resource(s);
    if let Some(r) = get("resource") {
        if r.trim_end_matches('/') != resource {
            return Err(fail("invalid_target", "resource 必須是這台 Caloud 的 MCP 端點"));
        }
    }
    let requested = match get("scope") {
        None => Scope::ALL.to_vec(),
        Some(sc) => {
            let v = Scope::parse_list(sc);
            if v.is_empty() {
                return Err(fail("invalid_scope", "沒有可授權的範圍"));
            }
            v
        }
    };
    Ok(AuthRequest {
        redirect_uri: redirect_uri.to_string(),
        code_challenge: code_challenge.to_string(),
        state,
        resource,
        requested,
        client,
    })
}

/// Info: (20261219 - Luphia) 這個使用者在授權頁可勾選的範圍：要求的 ∩ 角色可用的，且一定含 `caloud:read`
fn offered(req: &AuthRequest, role: Role) -> Vec<Scope> {
    let avail = Scope::available(role);
    let mut v: Vec<Scope> = req.requested.iter().copied().filter(|x| avail.contains(x)).collect();
    if !v.contains(&Scope::Read) {
        v.insert(0, Scope::Read);
    }
    v
}

fn redirect_with(redirect_uri: &str, pairs: &[(&str, &str)]) -> Response {
    let Ok(mut u) = Url::parse(redirect_uri) else {
        return page(StatusCode::BAD_REQUEST, "無法完成授權", &notice("回呼網址無效。"), "");
    };
    {
        let mut q = u.query_pairs_mut();
        for (k, v) in pairs {
            q.append_pair(k, v);
        }
    }
    let mut r = (StatusCode::FOUND, [(header::LOCATION, u.as_str().to_string())]).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn error_response(s: &AppState, e: AuthError) -> Response {
    match e {
        AuthError::Page(msg) => page(StatusCode::BAD_REQUEST, "無法完成授權", &notice(&msg), ""),
        AuthError::Redirect {
            redirect_uri,
            state,
            error,
            description,
        } => {
            let iss = origin(s).to_string();
            let mut pairs = vec![("error", error), ("error_description", description.as_str()), ("iss", iss.as_str())];
            if let Some(st) = state.as_deref() {
                pairs.push(("state", st));
            }
            redirect_with(&redirect_uri, &pairs)
        }
    }
}

/// Info: (20261219 - Luphia) 表單綁定 session 與這次授權參數的 CSRF 值；攻擊者不知道 session 就算不出來
fn csrf_value(session_hash: &str, req: &AuthRequest) -> String {
    hash_token(&format!(
        "caloud-oauth-csrf\n{session_hash}\n{}\n{}\n{}\n{}\n{}",
        req.client.client_id,
        req.redirect_uri,
        req.code_challenge,
        req.state.as_deref().unwrap_or(""),
        Scope::join(&req.requested)
    ))
}

/// Info: (20261219 - Luphia) `GET /oauth/authorize`
pub async fn authorize_page(State(s): State<AppState>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let req = match validate(&s, &q).await {
        Ok(r) => r,
        Err(e) => return error_response(&s, e),
    };
    let Some((user, session_hash)) = session_user(&s, &headers).await else {
        // Info: (20261219 - Luphia) session cookie 為 SameSite=Strict，從其他網站跳轉過來時不會帶上；交給管理介面確認登入後再導回
        let back = format!("/oauth/authorize?{}", encode_query(&q));
        let mut u = Url::parse(&format!("{}/", origin(&s))).expect("public origin");
        u.query_pairs_mut().append_pair("next", &back);
        let mut r = (StatusCode::FOUND, [(header::LOCATION, u.as_str().to_string())]).into_response();
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return r;
    };
    consent_page(&req, &user, &session_hash, &q)
}

fn encode_query(q: &HashMap<String, String>) -> String {
    let mut keys: Vec<&String> = q.keys().collect();
    keys.sort();
    let mut ser = reqwest::Url::parse("http://x/").expect("url");
    {
        let mut p = ser.query_pairs_mut();
        for k in keys {
            p.append_pair(k, &q[k]);
        }
    }
    ser.query().unwrap_or_default().to_string()
}

fn consent_page(req: &AuthRequest, user: &User, session_hash: &str, q: &HashMap<String, String>) -> Response {
    let role = Role::parse(&user.role).unwrap_or(Role::Disabled);
    let who = format!(
        "<p class=\"u-small u-muted\">目前登入：{}</p>",
        esc(user.handle.as_deref().unwrap_or(&user.account))
    );
    if !role.can_deploy() {
        let msg = if role == Role::Pending {
            "你的帳戶還在等待管理員核准，核准後才能授權應用程式。"
        } else {
            "你的帳戶已停用，無法授權應用程式。"
        };
        return page(StatusCode::FORBIDDEN, "無法授權", &format!("{}{who}", notice(msg)), "");
    }
    let host = Url::parse(&req.redirect_uri)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    let loopback = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]");
    let mut hidden = String::new();
    for k in [
        "client_id",
        "redirect_uri",
        "response_type",
        "code_challenge",
        "code_challenge_method",
        "state",
        "resource",
    ] {
        if let Some(v) = q.get(k) {
            hidden.push_str(&format!("<input type=\"hidden\" name=\"{k}\" value=\"{}\">", esc(v)));
        }
    }
    // Info: (20261219 - Luphia) 用戶端原本要求的範圍：送出時據此限制可勾選的範圍
    if let Some(v) = q.get("scope") {
        hidden.push_str(&format!("<input type=\"hidden\" name=\"requested_scope\" value=\"{}\">", esc(v)));
    }
    hidden.push_str(&format!(
        "<input type=\"hidden\" name=\"csrf\" value=\"{}\">",
        csrf_value(session_hash, req)
    ));
    let mut scopes = String::new();
    for sc in offered(req, role) {
        if sc == Scope::Read {
            hidden.push_str(&format!("<input type=\"hidden\" name=\"scope\" value=\"{}\">", sc.as_str()));
            scopes.push_str(&format!(
                "<label class=\"c-check\"><input type=\"checkbox\" checked disabled><span>{}<br><code class=\"c-code\">{}</code>（必選）</span></label>",
                esc(sc.label()),
                sc.as_str()
            ));
        } else {
            scopes.push_str(&format!(
                "<label class=\"c-check\"><input type=\"checkbox\" name=\"scope\" value=\"{0}\" checked><span>{1}<br><code class=\"c-code\">{0}</code></span></label>",
                sc.as_str(),
                esc(sc.label())
            ));
        }
    }
    let warn = if loopback {
        "<div class=\"c-banner c-banner--warning\"><div class=\"c-banner__body\"><strong>這個應用程式在你的電腦上執行</strong><span class=\"u-small\">請確認是你剛剛啟動的程式（例如 Claude Code）。不是的話請按「拒絕」。</span></div></div>"
    } else {
        ""
    };
    let body = format!(
        "<p class=\"c-login__desc\"><strong>{name}</strong> 要求存取你的 Caloud。</p>\
         <p class=\"u-small u-muted\">應用程式名稱由它自己提供，Caloud 未驗證。授權後會回到 <strong class=\"u-mono\">{host}</strong>。</p>\
         {warn}\
         <form method=\"post\" action=\"/oauth/authorize\" class=\"c-login__form\">{hidden}\
         <div class=\"c-login__alt\"><strong>允許的範圍</strong>{scopes}\
         <span class=\"u-small u-muted\">實際能做的事不會超過你目前的角色；可以在「連接 AI 助理」頁隨時撤銷。</span></div>\
         <button class=\"c-btn c-btn--primary\" type=\"submit\" name=\"decision\" value=\"allow\">允許</button>\
         <button class=\"c-btn\" type=\"submit\" name=\"decision\" value=\"deny\">拒絕</button></form>{who}",
        name = esc(&req.client.name),
        host = esc(&host),
    );
    page(StatusCode::OK, "授權應用程式", &body, &redirect_origin(&req.redirect_uri))
}

/// Info: (20261219 - Luphia) `POST /oauth/authorize`：授權頁的表單
pub async fn authorize_submit(
    State(s): State<AppState>,
    headers: HeaderMap,
    form: Result<Form<Vec<(String, String)>>, FormRejection>,
) -> Response {
    let forbidden = |msg: &str| page(StatusCode::FORBIDDEN, "無法完成授權", &notice(msg), "");
    let Ok(Form(fields)) = form else {
        return forbidden("表單格式不正確。");
    };
    // Info: (20261219 - Luphia) 跨站送出：來源必須是本站
    if !same_origin_form(&s, &headers) {
        return forbidden("不允許的來源，請從授權頁重新操作。");
    }
    let Some((user, session_hash)) = session_user(&s, &headers).await else {
        return forbidden("登入已失效，請回到應用程式重新連線。");
    };
    let mut q = HashMap::new();
    let mut chosen = Vec::new();
    for (k, v) in &fields {
        match k.as_str() {
            "scope" => chosen.extend(Scope::parse(v)),
            "requested_scope" => {
                q.insert("scope".into(), v.clone());
            }
            _ => {
                q.insert(k.clone(), v.clone());
            }
        }
    }
    let req = match validate(&s, &q).await {
        Ok(r) => r,
        Err(e) => return error_response(&s, e),
    };
    let csrf = q.get("csrf").cloned().unwrap_or_default();
    if csrf != csrf_value(&session_hash, &req) {
        return forbidden("授權表單已失效，請回到應用程式重新連線。");
    }
    let role = Role::parse(&user.role).unwrap_or(Role::Disabled);
    if !role.can_deploy() {
        return forbidden("你的帳戶目前無法授權應用程式。");
    }
    let iss = origin(&s).to_string();
    let mut pairs: Vec<(&str, &str)> = vec![("iss", iss.as_str())];
    if let Some(st) = req.state.as_deref() {
        pairs.push(("state", st));
    }
    if q.get("decision").map(String::as_str) != Some("allow") {
        pairs.insert(0, ("error", "access_denied"));
        return redirect_with(&req.redirect_uri, &pairs);
    }
    // Info: (20261219 - Luphia) 只接受授權頁列出的範圍；caloud:read 一定包含
    let offer = offered(&req, role);
    let mut granted: Vec<Scope> = offer.iter().copied().filter(|x| *x == Scope::Read || chosen.contains(x)).collect();
    granted.sort();
    granted.dedup();
    let code = caloud_auth::new_token();
    let r = sqlx::query(
        "INSERT INTO oauth_codes (code_hash, client_id, account, redirect_uri, code_challenge, scopes, resource, csrf_hash, expires_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(csrf_hash) DO NOTHING",
    )
    .bind(hash_token(&code))
    .bind(&req.client.client_id)
    .bind(&user.account)
    .bind(&req.redirect_uri)
    .bind(&req.code_challenge)
    .bind(Scope::join(&granted))
    .bind(&req.resource)
    .bind(hash_token(&csrf))
    .bind(now() + CODE_TTL)
    .execute(&s.db)
    .await;
    match r {
        Ok(r) if r.rows_affected() == 1 => {}
        Ok(_) => return forbidden("這份授權表單已經送出過，請回到應用程式重新連線。"),
        Err(e) => return ApiError::from(e).into_response(),
    }
    let detail = format!(
        "client={}; client_id={}; scopes={}",
        req.client.name,
        req.client.client_id,
        Scope::join(&granted)
    );
    audit(&s.db, Some(&user.account), "oauth_grant", None, Some(&detail)).await;
    pairs.insert(0, ("code", code.as_str()));
    redirect_with(&req.redirect_uri, &pairs)
}

/// Info: (20261219 - Luphia) 表單是否從本站送出：`Origin` 等於本站；瀏覽器送出 `Origin: null` 或沒帶時，
/// Info: (20261219 - Luphia) 改看 `Sec-Fetch-Site: same-origin`（瀏覽器設定、網頁無法偽造）
fn same_origin_form(s: &AppState, headers: &HeaderMap) -> bool {
    let get = |h: header::HeaderName| headers.get(h).and_then(|v| v.to_str().ok());
    match get(header::ORIGIN) {
        Some(o) if o != "null" => o == origin(s),
        _ => headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) == Some("same-origin"),
    }
}

// Info: (20261219 - Luphia) ───────────────────────── token ─────────────────────────

fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    let mut r = (status, Json(json!({ "error": error, "error_description": description }))).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn invalid_grant(description: &str) -> Response {
    oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", description)
}

#[derive(Serialize)]
struct TokenResponse {
    access_token: String,
    token_type: &'static str,
    expires_in: i64,
    refresh_token: String,
    scope: String,
}

fn pkce_ok(verifier: &str, challenge: &str) -> bool {
    if !(43..=128).contains(&verifier.len()) {
        return false;
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest.as_ref()) == challenge
}

/// Info: (20261219 - Luphia) 撤銷整個授權與它的所有 token
async fn revoke_grant(s: &AppState, grant_id: &str, reason: &str) {
    let r = sqlx::query("UPDATE oauth_grants SET revoked_at = ?, revoked_reason = ? WHERE id = ? AND revoked_at IS NULL")
        .bind(now())
        .bind(reason)
        .bind(grant_id)
        .execute(&s.db)
        .await;
    if let Err(e) = sqlx::query("UPDATE oauth_tokens SET revoked_at = ? WHERE grant_id = ? AND revoked_at IS NULL")
        .bind(now())
        .bind(grant_id)
        .execute(&s.db)
        .await
    {
        tracing::warn!(error = %e, "revoke oauth tokens failed");
    }
    if let Ok(r) = r {
        if r.rows_affected() > 0 {
            let account: Option<String> = sqlx::query_scalar("SELECT account FROM oauth_grants WHERE id = ?")
                .bind(grant_id)
                .fetch_optional(&s.db)
                .await
                .ok()
                .flatten();
            audit(
                &s.db,
                account.as_deref(),
                "oauth_revoke",
                Some(grant_id),
                Some(&format!("reason={reason}")),
            )
            .await;
        }
    }
}

/// Info: (20261219 - Luphia) 發一組 access／refresh token
async fn issue(s: &AppState, grant_id: &str, scopes: &str) -> ApiResult<Response> {
    let access = format!("{ACCESS_PREFIX}{}", caloud_auth::new_token());
    let refresh = format!("{REFRESH_PREFIX}{}", caloud_auth::new_token());
    let t = now();
    for (tok, kind, exp) in [(&access, "access", t + ACCESS_TTL), (&refresh, "refresh", t + GRANT_IDLE)] {
        sqlx::query("INSERT INTO oauth_tokens (token_hash, grant_id, kind, expires_at) VALUES (?, ?, ?, ?)")
            .bind(hash_token(tok))
            .bind(grant_id)
            .bind(kind)
            .bind(exp)
            .execute(&s.db)
            .await?;
    }
    let mut r = Json(TokenResponse {
        access_token: access,
        token_type: "Bearer",
        expires_in: ACCESS_TTL,
        refresh_token: refresh,
        scope: scopes.to_string(),
    })
    .into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

#[derive(sqlx::FromRow)]
struct CodeRow {
    client_id: String,
    account: String,
    redirect_uri: String,
    code_challenge: String,
    scopes: String,
    resource: String,
    expires_at: i64,
    used_at: Option<i64>,
    grant_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct GrantRow {
    id: String,
    account: String,
    client_id: String,
    scopes: String,
    last_used_at: i64,
    revoked_at: Option<i64>,
}

async fn active_role(s: &AppState, account: &str) -> bool {
    let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE account = ?")
        .bind(account)
        .fetch_optional(&s.db)
        .await
        .ok()
        .flatten();
    role.and_then(|r| Role::parse(&r)).is_some_and(|r| r.can_deploy())
}

/// Info: (20261219 - Luphia) `POST /oauth/token`（只接受 `application/x-www-form-urlencoded`）
pub async fn token(State(s): State<AppState>, form: Result<Form<HashMap<String, String>>, FormRejection>) -> Response {
    let Ok(Form(f)) = form else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "請以 application/x-www-form-urlencoded 送出",
        );
    };
    let get = |k: &str| f.get(k).map(String::as_str).unwrap_or_default();
    let out = match get("grant_type") {
        "authorization_code" => exchange_code(&s, &f).await,
        "refresh_token" => refresh(&s, &f).await,
        _ => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "只支援 authorization_code 與 refresh_token",
            )
        }
    };
    out.unwrap_or_else(|e| {
        tracing::warn!(error = ?e, "oauth token failed");
        oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "伺服器錯誤，請稍後再試")
    })
}

async fn exchange_code(s: &AppState, f: &HashMap<String, String>) -> ApiResult<Response> {
    let get = |k: &str| f.get(k).map(String::as_str).unwrap_or_default();
    let code_hash = hash_token(get("code"));
    let row: Option<CodeRow> = sqlx::query_as(
        "SELECT client_id, account, redirect_uri, code_challenge, scopes, resource, expires_at, used_at, grant_id FROM oauth_codes WHERE code_hash = ?",
    )
    .bind(&code_hash)
    .fetch_optional(&s.db)
    .await?;
    let Some(c) = row else {
        return Ok(invalid_grant("授權碼無效"));
    };
    if c.used_at.is_some() {
        // Info: (20261219 - Luphia) 授權碼重放：撤銷由它發出的授權
        if let Some(g) = &c.grant_id {
            revoke_grant(s, g, "replay").await;
        }
        return Ok(invalid_grant("授權碼已使用過"));
    }
    if c.expires_at <= now() {
        return Ok(invalid_grant("授權碼已過期"));
    }
    if get("client_id") != c.client_id || get("redirect_uri") != c.redirect_uri {
        return Ok(invalid_grant("client_id 或 redirect_uri 與授權時不同"));
    }
    if !pkce_ok(get("code_verifier"), &c.code_challenge) {
        return Ok(invalid_grant("code_verifier 不正確"));
    }
    if let Some(r) = f.get("resource").filter(|r| !r.is_empty()) {
        if r.trim_end_matches('/') != c.resource {
            return Ok(oauth_error(StatusCode::BAD_REQUEST, "invalid_target", "resource 與授權時不同"));
        }
    }
    if !active_role(s, &c.account).await {
        return Ok(invalid_grant("帳戶目前無法使用"));
    }
    // Info: (20261219 - Luphia) 標記已使用：只有第一個請求會成功
    let used = sqlx::query("UPDATE oauth_codes SET used_at = ? WHERE code_hash = ? AND used_at IS NULL")
        .bind(now())
        .bind(&code_hash)
        .execute(&s.db)
        .await?;
    if used.rows_affected() != 1 {
        return Ok(invalid_grant("授權碼已使用過"));
    }
    // Info: (20261219 - Luphia) 同一使用者對同一用戶端只保留最新的授權
    let old: Vec<String> = sqlx::query_scalar("SELECT id FROM oauth_grants WHERE account = ? AND client_id = ? AND revoked_at IS NULL")
        .bind(&c.account)
        .bind(&c.client_id)
        .fetch_all(&s.db)
        .await?;
    for g in old {
        revoke_grant(s, &g, "replaced").await;
    }
    let name: Option<String> = sqlx::query_scalar("SELECT name FROM oauth_clients WHERE client_id = ?")
        .bind(&c.client_id)
        .fetch_optional(&s.db)
        .await?;
    let grant_id = uuid::Uuid::new_v4().to_string();
    let t = now();
    sqlx::query(
        "INSERT INTO oauth_grants (id, account, client_id, client_name, scopes, created_at, last_used_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&grant_id)
    .bind(&c.account)
    .bind(&c.client_id)
    .bind(name.unwrap_or_else(|| c.client_id.clone()))
    .bind(&c.scopes)
    .bind(t)
    .bind(t)
    .execute(&s.db)
    .await?;
    sqlx::query("UPDATE oauth_codes SET grant_id = ? WHERE code_hash = ?")
        .bind(&grant_id)
        .bind(&code_hash)
        .execute(&s.db)
        .await?;
    sqlx::query("UPDATE oauth_clients SET last_used_at = ? WHERE client_id = ?")
        .bind(t)
        .bind(&c.client_id)
        .execute(&s.db)
        .await?;
    issue(s, &grant_id, &c.scopes).await
}

async fn refresh(s: &AppState, f: &HashMap<String, String>) -> ApiResult<Response> {
    let get = |k: &str| f.get(k).map(String::as_str).unwrap_or_default();
    let token_hash = hash_token(get("refresh_token"));
    let row: Option<(String, Option<i64>)> =
        sqlx::query_as("SELECT grant_id, revoked_at FROM oauth_tokens WHERE token_hash = ? AND kind = 'refresh'")
            .bind(&token_hash)
            .fetch_optional(&s.db)
            .await?;
    let Some((grant_id, revoked)) = row else {
        return Ok(invalid_grant("refresh token 無效"));
    };
    if revoked.is_some() {
        // Info: (20261219 - Luphia) 已輪替的 refresh token 再被使用：視為外洩
        revoke_grant(s, &grant_id, "replay").await;
        return Ok(invalid_grant("refresh token 已失效"));
    }
    let g: GrantRow = sqlx::query_as("SELECT id, account, client_id, scopes, last_used_at, revoked_at FROM oauth_grants WHERE id = ?")
        .bind(&grant_id)
        .fetch_one(&s.db)
        .await?;
    if g.revoked_at.is_some() {
        return Ok(invalid_grant("授權已撤銷"));
    }
    if g.last_used_at < now() - GRANT_IDLE {
        revoke_grant(s, &g.id, "idle").await;
        return Ok(invalid_grant("授權超過 30 天未使用，請重新連線"));
    }
    if get("client_id") != g.client_id {
        return Ok(invalid_grant("client_id 與授權時不同"));
    }
    if !active_role(s, &g.account).await {
        return Ok(invalid_grant("帳戶目前無法使用"));
    }
    let rotated = sqlx::query("UPDATE oauth_tokens SET revoked_at = ? WHERE token_hash = ? AND revoked_at IS NULL")
        .bind(now())
        .bind(&token_hash)
        .execute(&s.db)
        .await?;
    if rotated.rows_affected() != 1 {
        revoke_grant(s, &g.id, "replay").await;
        return Ok(invalid_grant("refresh token 已失效"));
    }
    sqlx::query("UPDATE oauth_grants SET last_used_at = ? WHERE id = ?")
        .bind(now())
        .bind(&g.id)
        .execute(&s.db)
        .await?;
    issue(s, &g.id, &g.scopes).await
}

/// Info: (20261219 - Luphia) `POST /oauth/revoke`（RFC 7009）：撤銷 token 所屬的整個授權；token 不存在也回 200
pub async fn revoke(State(s): State<AppState>, form: Result<Form<HashMap<String, String>>, FormRejection>) -> Response {
    let Ok(Form(f)) = form else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "請以 application/x-www-form-urlencoded 送出",
        );
    };
    let tok = f.get("token").map(String::as_str).unwrap_or_default();
    let grant: Option<String> = sqlx::query_scalar("SELECT grant_id FROM oauth_tokens WHERE token_hash = ?")
        .bind(hash_token(tok))
        .fetch_optional(&s.db)
        .await
        .ok()
        .flatten();
    if let Some(g) = grant {
        revoke_grant(&s, &g, "client").await;
    }
    StatusCode::OK.into_response()
}

// Info: (20261219 - Luphia) ───────────────────────── /mcp 驗證 ─────────────────────────

#[derive(sqlx::FromRow)]
struct AccessOwner {
    grant_id: String,
    client_name: String,
    scopes: String,
    #[sqlx(flatten)]
    user: User,
}

/// Info: (20261219 - Luphia) 驗證 `Bearer cld_at_…`：回傳使用者與授權的範圍；授權 30 天未使用、撤銷或帳戶停用時無效
pub async fn authenticate(s: &AppState, token: &str) -> ApiResult<(CurrentUser, Vec<Scope>)> {
    let t = now();
    let row: Option<AccessOwner> = sqlx::query_as(
        "SELECT g.id AS grant_id, g.client_name, g.scopes, u.* FROM oauth_tokens k
         JOIN oauth_grants g ON g.id = k.grant_id
         JOIN users u ON u.account = g.account
         WHERE k.token_hash = ? AND k.kind = 'access' AND k.revoked_at IS NULL AND k.expires_at > ?
           AND g.revoked_at IS NULL AND g.last_used_at > ?",
    )
    .bind(hash_token(token))
    .bind(t)
    .bind(t - GRANT_IDLE)
    .fetch_optional(&s.db)
    .await?;
    let AccessOwner {
        grant_id,
        client_name,
        scopes,
        user,
    } = row.ok_or(ApiError::Unauthorized)?;
    if !Role::parse(&user.role).is_some_and(|r| r.can_deploy()) {
        return Err(ApiError::Unauthorized);
    }
    if let Err(e) = sqlx::query("UPDATE oauth_grants SET last_used_at = ? WHERE id = ?")
        .bind(t)
        .bind(&grant_id)
        .execute(&s.db)
        .await
    {
        tracing::warn!(error = %e, "update grant last_used_at failed");
    }
    let short = grant_id.get(..8).unwrap_or(&grant_id);
    Ok((
        CurrentUser(user, format!("mcp:oauth:{client_name}:{short}")),
        Scope::parse_list(&scopes),
    ))
}

// Info: (20261219 - Luphia) ───────────────────────── 授權管理（FR-MCP-15） ─────────────────────────

#[derive(Serialize, sqlx::FromRow)]
pub struct Grant {
    id: String,
    client_id: String,
    client_name: String,
    #[sqlx(skip)]
    client_host: String,
    #[sqlx(skip)]
    scopes: Vec<&'static str>,
    #[serde(skip)]
    scopes_raw: String,
    created_at: i64,
    last_used_at: i64,
}

/// Info: (20261219 - Luphia) `GET /api/oauth/grants`：自己仍有效的授權
pub async fn list_grants(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<Grant>>> {
    let mut rows: Vec<Grant> = sqlx::query_as(
        "SELECT id, client_id, client_name, scopes AS scopes_raw, created_at, last_used_at FROM oauth_grants
         WHERE account = ? AND revoked_at IS NULL AND last_used_at > ? ORDER BY last_used_at DESC",
    )
    .bind(&me.0.account)
    .bind(now() - GRANT_IDLE)
    .fetch_all(&s.db)
    .await?;
    for g in &mut rows {
        g.client_host = Url::parse(&g.client_id)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();
        g.scopes = Scope::parse_list(&g.scopes_raw).iter().map(Scope::as_str).collect();
    }
    Ok(Json(rows))
}

/// Info: (20261219 - Luphia) `DELETE /api/oauth/grants/{id}`
pub async fn delete_grant(State(s): State<AppState>, me: CurrentUser, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let owned: Option<String> = sqlx::query_scalar("SELECT id FROM oauth_grants WHERE id = ? AND account = ? AND revoked_at IS NULL")
        .bind(&id)
        .bind(&me.0.account)
        .fetch_optional(&s.db)
        .await?;
    if owned.is_none() {
        return Err(ApiError::NotFound);
    }
    revoke_grant(&s, &id, "user").await;
    Ok(StatusCode::NO_CONTENT)
}

// Info: (20261219 - Luphia) ───────────────────────── 授權頁 HTML ─────────────────────────

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn notice(msg: &str) -> String {
    format!(
        "<div class=\"c-banner c-banner--danger\"><div class=\"c-banner__body\"><span class=\"u-small\">{}</span></div></div>",
        esc(msg)
    )
}

/// Info: (20261219 - Luphia) 伺服器輸出的精簡頁面：只用設計系統的 CSS，不含 JavaScript
fn page(status: StatusCode, title: &str, body: &str, form_target: &str) -> Response {
    let html = format!(
        "<!doctype html><html lang=\"zh-Hant\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{t} · Caloud</title><link rel=\"icon\" href=\"/favicon.ico\" sizes=\"16x16 32x32 48x48\"><link rel=\"icon\" type=\"image/svg+xml\" sizes=\"any\" href=\"/assets/ds/favicon.svg\">\
         <link rel=\"stylesheet\" href=\"/assets/ds/tokens.css\"><link rel=\"stylesheet\" href=\"/assets/ds/theme.css\"><link rel=\"stylesheet\" href=\"/assets/ds/components.css\"></head>\
         <body><main class=\"c-login\"><section class=\"c-login__panel\"><img class=\"c-login__mark\" src=\"/assets/ds/logo.svg\" alt=\"\" aria-hidden=\"true\">\
         <h1 class=\"c-login__title\">{t}</h1>{body}</section></main></body></html>",
        t = esc(title)
    );
    let mut r = (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response();
    let h = r.headers_mut();
    let csp = format!(
        "default-src 'none'; style-src 'self'; img-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self' {form_target}"
    );
    if let Ok(v) = HeaderValue::from_str(csp.trim_end()) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // Info: (20261219 - Luphia) 不可用 no-referrer：瀏覽器會把表單的 Origin 送成 null；same-origin 同樣不會把網址帶給回呼網站
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-MCP-14：CIMD 只連公開位址
    #[test]
    fn screens_private_addresses() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "160.79.104.10", "2606:4700::1111"] {
            assert!(public_ip(ip.parse().unwrap()), "{ip}");
        }
    }

    // Info: (20261219 - Luphia) FR-MCP-14：回呼網址完全比對；loopback 忽略埠號
    #[test]
    fn matches_redirect_uris() {
        let reg = vec![
            "https://claude.ai/api/mcp/auth_callback".to_string(),
            "http://localhost/callback".to_string(),
            "http://127.0.0.1/callback".to_string(),
        ];
        assert!(redirect_allowed(&reg, "https://claude.ai/api/mcp/auth_callback"));
        assert!(!redirect_allowed(&reg, "https://claude.ai/api/mcp/auth_callback/x"));
        assert!(!redirect_allowed(&reg, "https://evil.example/api/mcp/auth_callback"));
        assert!(redirect_allowed(&reg, "http://localhost:53122/callback"));
        assert!(redirect_allowed(&reg, "http://127.0.0.1:9/callback"));
        assert!(!redirect_allowed(&reg, "http://localhost:53122/other"));
        assert!(
            !redirect_allowed(&["http://example.com/cb".to_string()], "http://example.com/cb"),
            "非 loopback 的 http 不接受"
        );
        assert_eq!(redirect_origin("https://claude.ai/api/mcp/auth_callback"), "https://claude.ai");
        assert!(redirect_origin("http://localhost:3118/callback").contains("http://localhost:*"));
    }

    // Info: (20261219 - Luphia) FR-MCP-14：PKCE S256（RFC 7636 附錄 B 的範例）
    #[test]
    fn verifies_pkce() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert!(pkce_ok(verifier, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(!pkce_ok(verifier, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cX"));
        assert!(!pkce_ok("short", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
    }

    #[test]
    fn parses_metadata() {
        let url = Url::parse("https://app.example/meta.json").unwrap();
        let ok = br#"{"client_id":"https://app.example/meta.json","client_name":"App","redirect_uris":["https://app.example/cb"]}"#;
        let c = parse_metadata("https://app.example/meta.json", &url, ok).unwrap();
        assert_eq!(c.name, "App");
        assert!(
            parse_metadata("https://other.example/meta.json", &url, ok).is_err(),
            "client_id 不符"
        );
        let secret = br#"{"client_id":"https://app.example/meta.json","redirect_uris":["https://app.example/cb"],"token_endpoint_auth_method":"client_secret_basic"}"#;
        assert!(parse_metadata("https://app.example/meta.json", &url, secret).is_err());
        let unnamed = br#"{"client_id":"https://app.example/meta.json","redirect_uris":["https://app.example/cb"]}"#;
        assert_eq!(
            parse_metadata("https://app.example/meta.json", &url, unnamed).unwrap().name,
            "app.example"
        );
    }
}
