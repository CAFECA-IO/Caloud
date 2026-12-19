//! Info: (20261219 - Luphia) 用戶托管網域（FR-DOM-11～15，[ADR 0038](../../../../docs/adr/0038-user-domains.md)）。
//!
//! Info: (20261219 - Luphia) 網域屬於用戶：TXT 驗證一次涵蓋所有子網域；主機名稱可隨時指到自己專案的環境、服務與 port。
//! Info: (20261219 - Luphia) `domains` 表中 `scope = 'user'` 的列：`parent` 為 NULL 的是托管網域，其餘是它底下的主機名稱。
use super::normalize_hostname;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::db::audit;
use caloud_core::now;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

const DAY: i64 = 86_400;
/// Info: (20261219 - Luphia) FR-DOM-13：TXT 連續失效這麼久就停止路由
pub const SUSPEND_AFTER: i64 = 7 * DAY;
/// Info: (20261219 - Luphia) FR-DOM-13：停止路由後再過這麼久釋出
pub const RELEASE_AFTER: i64 = 30 * DAY;
/// Info: (20261219 - Luphia) 新增後一直沒有通過驗證的托管網域，這麼久後釋出
pub const PENDING_TTL: i64 = 7 * DAY;
/// Info: (20261219 - Luphia) 背景任務重新檢查「尚未指向」主機名稱的間隔
const DNS_RETRY: i64 = 300;
/// Info: (20261219 - Luphia) 手動檢查 DNS 的最短間隔
const DNS_MANUAL_EVERY: i64 = 10;
const SWEEP_EVERY: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct Row {
    hostname: String,
    owner: String,
    verify_token: String,
    verified: bool,
    service: Option<String>,
    port: Option<i64>,
    tls_status: String,
    tls_mode: String,
    tls_port: Option<i64>,
    created_at: i64,
    parent: Option<String>,
    project: Option<String>,
    env_subdomain: Option<String>,
    verify_failed_since: Option<i64>,
    dns_ok: bool,
    dns_checked_at: Option<i64>,
    /// Info: (20261219 - Luphia) 申請的平臺子網域：來源網域池（ADR 0043）
    pool: Option<String>,
    // Info: (20261219 - Luphia) 以下來自 JOIN
    /// Info: (20261219 - Luphia) 所屬托管網域（或本身）的來源網域池
    root_pool: Option<String>,
    project_name: Option<String>,
    env_kind: Option<String>,
    env_hostname: Option<String>,
    env_status: Option<String>,
}

const SELECT: &str =
    "SELECT d.hostname, d.owner, d.verify_token, d.verified, d.service, d.port, d.tls_status, d.tls_mode, d.tls_port, d.created_at, \
     d.parent, d.project, d.env_subdomain, d.verify_failed_since, d.dns_ok, d.dns_checked_at, d.pool, \
     (SELECT r2.pool FROM domains r2 WHERE r2.hostname = COALESCE(d.parent, d.hostname)) AS root_pool, \
     p.name AS project_name, e.kind AS env_kind, e.hostname AS env_hostname, e.status AS env_status \
     FROM domains d LEFT JOIN projects p ON p.id = d.project LEFT JOIN environments e ON e.subdomain = d.env_subdomain";

#[derive(Debug, Clone, Serialize)]
pub struct DnsRecord {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub name: String,
    pub value: String,
}

/// Info: (20261219 - Luphia) 主機名稱（托管網域本身或其下的子網域）
#[derive(Debug, Clone, Serialize)]
pub struct Host {
    pub hostname: String,
    pub parent: String,
    /// Info: (20261219 - Luphia) 可註冊網域本身：只能用 A／AAAA 記錄
    pub apex: bool,
    pub project: Option<String>,
    pub project_name: Option<String>,
    pub env: Option<String>,
    pub env_hostname: Option<String>,
    pub env_status: Option<String>,
    pub service: Option<String>,
    pub port: Option<i64>,
    pub tls_mode: String,
    pub tls_port: Option<i64>,
    pub tls_status: String,
    pub dns_ok: bool,
    pub dns_checked_at: Option<i64>,
    pub state: &'static str,
    pub dns_records: Vec<DnsRecord>,
}

/// Info: (20261219 - Luphia) 托管網域
#[derive(Debug, Clone, Serialize)]
pub struct HostedDomain {
    pub hostname: String,
    pub owner: String,
    pub verified: bool,
    pub state: &'static str,
    pub verify_failed_since: Option<i64>,
    pub created_at: i64,
    pub dns_records: Vec<DnsRecord>,
    pub hosts: Vec<Host>,
    /// Info: (20261219 - Luphia) 申請的平臺子網域：來源網域池；自己的網域為 None（ADR 0043）
    pub pool: Option<String>,
    /// Info: (20261219 - Luphia) 申請的平臺子網域依目前定義的等級
    pub tier: Option<Value>,
    /// Info: (20261219 - Luphia) 申請的名稱本身由平臺的萬用字元憑證涵蓋（網域池以 DNS-01 簽發）；系統服務網域底下的名稱為 false，以 HTTP-01 個別申請
    pub platform_cert: bool,
}

/// Info: (20261219 - Luphia) 主機名稱的指向（REST 與 MCP 共用）
#[derive(Debug, Default, Clone, Deserialize)]
pub struct HostTarget {
    /// Info: (20261219 - Luphia) None 表示解除指向
    #[serde(default)]
    pub project_id: Option<String>,
    /// Info: (20261219 - Luphia) `production`（預設）或 `staging`
    #[serde(default)]
    pub env: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    /// Info: (20261219 - Luphia) `none`（預設）或 `passthrough`
    #[serde(default)]
    pub tls_mode: Option<String>,
    #[serde(default)]
    pub tls_port: Option<u16>,
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

fn conflict(msg: impl Into<String>) -> ApiError {
    ApiError::Conflict(msg.into())
}

/// Info: (20261219 - Luphia) `sub` 是否為 `root` 的子網域（不含相等）
pub(super) fn is_under(sub: &str, root: &str) -> bool {
    sub.len() > root.len() + 1 && sub.ends_with(root) && sub.as_bytes()[sub.len() - root.len() - 1] == b'.'
}

/// Info: (20261219 - Luphia) 可註冊網域本身（例：example.com、example.com.tw）
pub(super) fn is_apex(host: &str) -> bool {
    psl::domain_str(host) == Some(host)
}

fn domain_state(r: &Row) -> &'static str {
    match (r.verified, r.verify_failed_since.is_some()) {
        (true, false) => "verified",
        (true, true) => "failing",
        (false, true) => "suspended",
        (false, false) => "pending",
    }
}

fn host_state(r: &Row, root_verified: bool) -> &'static str {
    if !root_verified {
        "unverified"
    } else if r.env_subdomain.is_none() {
        "unbound"
    } else if !r.dns_ok {
        "waiting_dns"
    } else if matches!(r.env_status.as_deref(), Some("running" | "sleeping" | "waking")) {
        "live"
    } else {
        "idle"
    }
}

fn txt_record(r: &Row) -> DnsRecord {
    DnsRecord {
        kind: "TXT",
        name: format!("_caloud-challenge.{}", r.hostname),
        value: r.verify_token.clone(),
    }
}

// Info: (20261219 - Luphia) ───────────────────────── DNS（DoH） ─────────────────────────

/// Info: (20261219 - Luphia) DoH JSON 查詢：回傳 `(type, data)`；HTTP 或解析失敗回 Err（不可當成「查無紀錄」）
async fn doh(s: &AppState, name: &str, kind: &str) -> anyhow::Result<Vec<(u64, String)>> {
    let v: Value = s
        .http
        .get(&s.cfg.doh_url)
        .query(&[("name", name), ("type", kind)])
        .header("accept", "application/dns-json")
        .timeout(Duration::from_secs(10))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(v["Answer"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| Some((r["type"].as_u64()?, r["data"].as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default())
}

/// Info: (20261219 - Luphia) FR-DOM-11：`_caloud-challenge.<網域>` 的 TXT 是否含驗證值
async fn txt_present(s: &AppState, hostname: &str, token: &str) -> anyhow::Result<bool> {
    let name = format!("_caloud-challenge.{hostname}");
    Ok(doh(s, &name, "TXT").await?.iter().any(|(_, data)| data.trim_matches('"') == token))
}

/// Info: (20261219 - Luphia) 主機名稱解析到的 A／AAAA 位址
pub(super) async fn addresses(s: &AppState, hostname: &str) -> anyhow::Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for (kind, code) in [("A", 1), ("AAAA", 28)] {
        for (t, data) in doh(s, hostname, kind).await? {
            if t == code {
                out.insert(data.to_ascii_lowercase());
            }
        }
    }
    Ok(out)
}

/// Info: (20261219 - Luphia) 這個環境的網域應該指到的位址：IP 池有登記時用環境的專屬 IP 或共用 IP（ADR 0037），
/// Info: (20261219 - Luphia) 還沒登記任何 IP 時退回環境平臺子網域目前解析到的位址
async fn edge_addresses(s: &AppState, env_subdomain: &str, env_hostname: &str) -> BTreeSet<String> {
    match super::ips::addresses_for_env(s, env_subdomain).await {
        Ok(list) if !list.is_empty() => list.into_iter().collect(),
        _ => addresses(s, env_hostname).await.unwrap_or_default(),
    }
}

/// Info: (20261219 - Luphia) FR-DOM-12：主機名稱的位址全部落在環境應指向的位址之內才算已指向
async fn points_to(s: &AppState, hostname: &str, env_subdomain: &str, env_hostname: &str) -> bool {
    let Ok(mine) = addresses(s, hostname).await else {
        return false;
    };
    !mine.is_empty() && mine.is_subset(&edge_addresses(s, env_subdomain, env_hostname).await)
}

/// Info: (20261219 - Luphia) 申請的平臺子網域底下的主機名稱，是否解析到與名稱本身相同的位址
async fn same_as_root(s: &AppState, r: &Row) -> bool {
    let Some(root) = r.parent.as_deref() else {
        return false;
    };
    match (addresses(s, &r.hostname).await, addresses(s, root).await) {
        (Ok(mine), Ok(theirs)) => !mine.is_empty() && mine.is_subset(&theirs),
        _ => false,
    }
}

/// Info: (20261219 - Luphia) 重新檢查一個主機名稱的 DNS 並寫回；回傳是否已指向
async fn refresh_dns(s: &AppState, r: &Row) -> ApiResult<bool> {
    let ok = match (r.env_subdomain.as_deref(), r.env_hostname.as_deref()) {
        // Info: (20261219 - Luphia) FR-DOM-16：申請的平臺子網域由萬用字元 DNS 指到 Edge（ADR 0043）
        (Some(_), Some(_)) if r.pool.is_some() => true,
        (Some(sub), Some(env_host)) if r.root_pool.is_some() => {
            // Info: (20261219 - Luphia) 底下的主機名稱：也接受與名稱本身相同的位址（同一筆萬用字元記錄）
            points_to(s, &r.hostname, sub, env_host).await || same_as_root(s, r).await
        }
        (Some(sub), Some(env_host)) => points_to(s, &r.hostname, sub, env_host).await,
        _ => false,
    };
    sqlx::query("UPDATE domains SET dns_ok = ?, dns_checked_at = ? WHERE hostname = ?")
        .bind(ok)
        .bind(now())
        .bind(&r.hostname)
        .execute(&s.db)
        .await?;
    if ok && !r.dns_ok {
        // Info: (20261219 - Luphia) 已指向：請憑證管理立即檢查（FR-DOM-12）
        crate::certs::kick(s);
    }
    if ok != r.dns_ok {
        // Info: (20261219 - Luphia) ADR 0045：可用的主機名稱改變，主要網址可能跟著改變
        super::primary::sync_all(s, r.env_subdomain.clone()).await;
    }
    Ok(ok)
}

// Info: (20261219 - Luphia) ───────────────────────── 查詢 ─────────────────────────

pub(super) async fn row(s: &AppState, hostname: &str) -> ApiResult<Option<Row>> {
    Ok(sqlx::query_as(&format!("{SELECT} WHERE d.scope = 'user' AND d.hostname = ?"))
        .bind(hostname)
        .fetch_optional(&s.db)
        .await?)
}

pub(super) fn clean(hostname: &str) -> String {
    hostname.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Info: (20261219 - Luphia) 取得用戶網域的一列並確認為擁有者或 admin+
async fn owned(s: &AppState, me: &CurrentUser, hostname: &str) -> ApiResult<Row> {
    me.require_deploy()?;
    let r = row(s, &clean(hostname)).await?.ok_or(ApiError::NotFound)?;
    me.can_manage(&r.owner).then_some(r).ok_or(ApiError::Forbidden)
}

/// Info: (20261219 - Luphia) 取得托管網域（`parent` 為 NULL）
async fn owned_root(s: &AppState, me: &CurrentUser, domain: &str) -> ApiResult<Row> {
    let r = owned(s, me, domain).await?;
    if r.parent.is_some() {
        return Err(ApiError::NotFound);
    }
    Ok(r)
}

async fn root_of(s: &AppState, r: &Row) -> ApiResult<Row> {
    match r.parent.as_deref() {
        None => Ok(r.clone()),
        Some(p) => row(s, p).await?.ok_or(ApiError::NotFound),
    }
}

/// Info: (20261219 - Luphia) 組出 Host；`edge` 快取各環境平臺子網域解析到的位址（根網域的 A／AAAA 記錄用）
async fn host_view(s: &AppState, r: &Row, root: &Row, edge: &mut HashMap<String, Vec<String>>) -> Host {
    let apex = is_apex(&r.hostname);
    let mut dns_records = Vec::new();
    // Info: (20261219 - Luphia) FR-DOM-16：申請的平臺子網域由平臺的萬用字元 DNS 指向，不需要用戶設定
    let platform_dns = root.pool.is_some();
    if let Some(env_host) = r.env_hostname.as_deref().filter(|_| !platform_dns) {
        if apex {
            if !edge.contains_key(env_host) {
                let sub = r.env_subdomain.as_deref().unwrap_or_default();
                let ips = edge_addresses(s, sub, env_host).await.into_iter().collect();
                edge.insert(env_host.to_string(), ips);
            }
            for ip in edge.get(env_host).into_iter().flatten() {
                dns_records.push(DnsRecord {
                    kind: if ip.contains(':') { "AAAA" } else { "A" },
                    name: r.hostname.clone(),
                    value: ip.clone(),
                });
            }
        } else {
            dns_records.push(DnsRecord {
                kind: "CNAME",
                name: r.hostname.clone(),
                value: env_host.to_string(),
            });
        }
    }
    Host {
        hostname: r.hostname.clone(),
        parent: root.hostname.clone(),
        apex,
        project: r.project.clone(),
        project_name: r.project_name.clone(),
        env: r.env_kind.clone(),
        env_hostname: r.env_hostname.clone(),
        env_status: r.env_status.clone(),
        service: r.service.clone(),
        port: r.port,
        tls_mode: r.tls_mode.clone(),
        tls_port: r.tls_port,
        tls_status: r.tls_status.clone(),
        dns_ok: r.dns_ok,
        dns_checked_at: r.dns_checked_at,
        state: host_state(r, root.verified),
        dns_records,
    }
}

pub(super) async fn domain_view(s: &AppState, root: &Row) -> ApiResult<HostedDomain> {
    let children: Vec<Row> = sqlx::query_as(&format!("{SELECT} WHERE d.scope = 'user' AND d.parent = ? ORDER BY d.hostname"))
        .bind(&root.hostname)
        .fetch_all(&s.db)
        .await?;
    let mut edge = HashMap::new();
    let mut hosts = vec![host_view(s, root, root, &mut edge).await];
    for c in &children {
        hosts.push(host_view(s, c, root, &mut edge).await);
    }
    Ok(HostedDomain {
        hostname: root.hostname.clone(),
        owner: root.owner.clone(),
        verified: root.verified,
        state: domain_state(root),
        verify_failed_since: root.verify_failed_since,
        created_at: root.created_at,
        dns_records: if root.pool.is_some() { Vec::new() } else { vec![txt_record(root)] },
        hosts,
        pool: root.pool.clone(),
        tier: match root.pool.as_deref() {
            Some(pool) => super::claims::tier_json(s, &root.hostname, pool).await?,
            None => None,
        },
        platform_cert: match root.pool.as_deref() {
            Some(pool) => super::claims::platform_cert(s, pool).await?,
            None => false,
        },
    })
}

async fn one_host(s: &AppState, hostname: &str) -> ApiResult<Host> {
    let r = row(s, hostname).await?.ok_or(ApiError::NotFound)?;
    let root = root_of(s, &r).await?;
    Ok(host_view(s, &r, &root, &mut HashMap::new()).await)
}

// Info: (20261219 - Luphia) ───────────────────────── 上限（FR-DOM-13） ─────────────────────────

/// Info: (20261219 - Luphia) `(每位用戶的托管網域數, 每個托管網域的主機名稱數)`
async fn limits_of(s: &AppState, account: &str) -> ApiResult<(i64, i64)> {
    let (max_domains, max_hosts): (i64, i64) = sqlx::query_as("SELECT max_domains, max_hosts FROM domain_settings WHERE id = 1")
        .fetch_one(&s.db)
        .await?;
    let own: Option<i64> = sqlx::query_scalar("SELECT max_domains FROM domain_limits WHERE account = ?")
        .bind(account)
        .fetch_optional(&s.db)
        .await?;
    Ok((own.unwrap_or(max_domains), max_hosts))
}

/// Info: (20261219 - Luphia) `GET /api/admin/domain-settings`
pub async fn settings(s: &AppState, me: &CurrentUser) -> ApiResult<Value> {
    me.require_admin()?;
    let (max_domains, max_hosts): (i64, i64) = sqlx::query_as("SELECT max_domains, max_hosts FROM domain_settings WHERE id = 1")
        .fetch_one(&s.db)
        .await?;
    let users: Vec<(String, i64)> = sqlx::query_as("SELECT account, max_domains FROM domain_limits ORDER BY account")
        .fetch_all(&s.db)
        .await?;
    Ok(json!({
        "max_domains": max_domains,
        "max_hosts": max_hosts,
        "users": users.into_iter().map(|(account, n)| json!({ "account": account, "max_domains": n })).collect::<Vec<_>>(),
        // Info: (20261219 - Luphia) FR-DOM-17（ADR 0043）
        "tiers": super::claims::tiers(s).await?,
        "claim_users": super::claims::user_quotas(s).await?,
    }))
}

fn check_limit(n: i64, what: &str) -> ApiResult<i64> {
    (1..=1000)
        .contains(&n)
        .then_some(n)
        .ok_or_else(|| bad(format!("{what}必須是 1 到 1000 的整數。")))
}

/// Info: (20261219 - Luphia) `PUT /api/admin/domain-settings`
pub async fn set_settings(s: &AppState, me: &CurrentUser, max_domains: i64, max_hosts: i64) -> ApiResult<Value> {
    me.require_admin()?;
    let d = check_limit(max_domains, "托管網域數上限")?;
    let h = check_limit(max_hosts, "主機名稱數上限")?;
    sqlx::query("UPDATE domain_settings SET max_domains = ?, max_hosts = ? WHERE id = 1")
        .bind(d)
        .bind(h)
        .execute(&s.db)
        .await?;
    let detail = format!("max_domains={d}; max_hosts={h}");
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_settings",
        None,
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    settings(s, me).await
}

/// Info: (20261219 - Luphia) `PUT /api/admin/domain-settings/users/{account}`：None 表示回到全站預設
pub async fn set_user_limit(s: &AppState, me: &CurrentUser, account: &str, max_domains: Option<i64>) -> ApiResult<Value> {
    me.require_admin()?;
    let account = account.trim().to_ascii_lowercase();
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE account = ?")
        .bind(&account)
        .fetch_one(&s.db)
        .await?;
    if exists == 0 {
        return Err(ApiError::NotFound);
    }
    match max_domains {
        Some(n) => {
            let n = check_limit(n, "托管網域數上限")?;
            sqlx::query("INSERT INTO domain_limits (account, max_domains) VALUES (?, ?) ON CONFLICT(account) DO UPDATE SET max_domains = excluded.max_domains")
                .bind(&account)
                .bind(n)
                .execute(&s.db)
                .await?;
        }
        None => {
            sqlx::query("DELETE FROM domain_limits WHERE account = ?")
                .bind(&account)
                .execute(&s.db)
                .await?;
        }
    }
    let detail = match max_domains {
        Some(n) => format!("max_domains={n}"),
        None => "max_domains=default".into(),
    };
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_settings",
        Some(&account),
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    settings(s, me).await
}

// Info: (20261219 - Luphia) ───────────────────────── 托管網域（FR-DOM-11） ─────────────────────────

/// Info: (20261219 - Luphia) `GET /api/my/domains`：自己的托管網域；admin+ 帶 `all` 看全部
pub async fn list(s: &AppState, me: &CurrentUser, all: bool) -> ApiResult<Value> {
    me.require_deploy()?;
    let admin = me.role().is_admin();
    let roots: Vec<Row> = if all && admin {
        sqlx::query_as(&format!("{SELECT} WHERE d.scope = 'user' AND d.parent IS NULL ORDER BY d.hostname"))
            .fetch_all(&s.db)
            .await?
    } else {
        sqlx::query_as(&format!(
            "{SELECT} WHERE d.scope = 'user' AND d.parent IS NULL AND d.owner = ? ORDER BY d.hostname"
        ))
        .bind(&me.0.account)
        .fetch_all(&s.db)
        .await?
    };
    let mut domains = Vec::with_capacity(roots.len());
    for r in &roots {
        domains.push(domain_view(s, r).await?);
    }
    let limits = if admin {
        Value::Null
    } else {
        let (d, h) = limits_of(s, &me.0.account).await?;
        json!({ "max_domains": d, "max_hosts": h })
    };
    let claim = super::claims::summary(s, me).await?;
    Ok(json!({ "limits": limits, "claim": claim, "domains": domains }))
}

/// Info: (20261219 - Luphia) 這個主機名稱能不能由 `owner` 登記；`as_root` 為托管網域（另檢查上下層）；
/// Info: (20261219 - Luphia) `claimed` 為申請的平臺子網域底下的主機名稱（ADR 0043），不受「平臺網域」限制
async fn check_available(s: &AppState, hostname: &str, as_root: bool, claimed: bool) -> ApiResult<()> {
    // Info: (20261219 - Luphia) 平臺網域池與主控台網域（含上下層）
    let mut platform: Vec<String> = sqlx::query_scalar("SELECT root FROM domain_pools").fetch_all(&s.db).await?;
    platform.extend(s.cfg.public_host());
    // Info: (20261219 - Luphia) 開放申請的系統服務網域：底下的名稱只能申請，不能另外托管
    platform.extend(super::claims::system_pools(s).await?);
    if !claimed
        && platform
            .iter()
            .any(|p| p == hostname || is_under(hostname, p) || is_under(p, hostname))
    {
        return Err(bad("這是平臺使用的網域，不能托管。"));
    }
    // Info: (20261219 - Luphia) 封鎖清單：本身或上層被封鎖
    let blocked: Vec<String> = sqlx::query_scalar("SELECT hostname FROM blocked_hosts").fetch_all(&s.db).await?;
    if blocked.iter().any(|b| b == hostname || is_under(hostname, b)) {
        return Err(bad("這個網域已被平臺封鎖，如有疑問請聯絡管理者。"));
    }
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as("SELECT hostname, scope, parent FROM domains")
        .fetch_all(&s.db)
        .await?;
    if rows.iter().any(|(h, _, _)| h == hostname) {
        return Err(conflict("這個網域已經有人使用，請改用其他主機名稱。"));
    }
    if as_root {
        // Info: (20261219 - Luphia) 上層已是托管網域：應在該托管網域下新增主機名稱
        if let Some((up, _, _)) = rows
            .iter()
            .find(|(h, scope, parent)| scope == "user" && parent.is_none() && is_under(hostname, h))
        {
            return Err(conflict(format!(
                "上層網域 {up} 已被托管。如果那是你的網域，請直接在它底下新增主機名稱。"
            )));
        }
        // Info: (20261219 - Luphia) 下層已有登記：避免接管別人正在使用的主機名稱
        if let Some((down, _, _)) = rows.iter().find(|(h, _, _)| is_under(h, hostname)) {
            return Err(conflict(format!(
                "{down} 已經登記在平臺上，請先移除它，或改為托管 {down} 以外的網域。"
            )));
        }
    }
    Ok(())
}

/// Info: (20261219 - Luphia) `POST /api/my/domains`（FR-DOM-11、FR-DOM-13）
pub async fn host_domain(s: &AppState, me: &CurrentUser, hostname: &str) -> ApiResult<HostedDomain> {
    me.require_deploy()?;
    let hostname = normalize_hostname(hostname)?;
    if psl::suffix_str(&hostname) == Some(hostname.as_str()) || psl::domain_str(&hostname).is_none() {
        return Err(bad("這是公共後綴（例如 com.tw、github.io），不能托管，請輸入你自己註冊的網域。"));
    }
    check_available(s, &hostname, true, false).await?;
    if !me.role().is_admin() {
        let (max, _) = limits_of(s, &me.0.account).await?;
        // Info: (20261219 - Luphia) 申請的平臺子網域另有等級配額，不計入（ADR 0043）
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM domains WHERE scope = 'user' AND parent IS NULL AND pool IS NULL AND owner = ?")
                .bind(&me.0.account)
                .fetch_one(&s.db)
                .await?;
        if n >= max {
            return Err(conflict(format!(
                "托管網域已達上限（{max} 個），請先移除不用的網域，或聯絡管理者提高上限。"
            )));
        }
    }
    let token = format!("caloud-{}", uuid::Uuid::new_v4().simple());
    sqlx::query("INSERT INTO domains (hostname, owner, verify_token, created_at, scope) VALUES (?, ?, ?, ?, 'user')")
        .bind(&hostname)
        .bind(&me.0.account)
        .bind(&token)
        .bind(now())
        .execute(&s.db)
        .await
        .map_err(|_| conflict("這個網域已經有人使用，請改用其他主機名稱。"))?;
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_host",
        Some(&hostname),
        me.audit_detail(None).as_deref(),
    )
    .await;
    let r = row(s, &hostname).await?.ok_or(ApiError::NotFound)?;
    domain_view(s, &r).await
}

/// Info: (20261219 - Luphia) `POST /api/my/domains/{domain}/verify`（FR-DOM-11）
pub async fn verify(s: &AppState, me: &CurrentUser, domain: &str) -> ApiResult<HostedDomain> {
    let r = owned_root(s, me, domain).await?;
    if r.pool.is_some() {
        // Info: (20261219 - Luphia) FR-DOM-16：申請的平臺子網域不需要驗證
        return domain_view(s, &r).await;
    }
    let found = txt_present(s, &r.hostname, &r.verify_token)
        .await
        .map_err(|_| bad("目前無法查詢 DNS，請稍後再試。"))?;
    if !found {
        return Err(bad(format!(
            "找不到 TXT 紀錄 _caloud-challenge.{} = {}。DNS 生效可能需要數分鐘，請稍後再試。",
            r.hostname, r.verify_token
        )));
    }
    let t = now();
    sqlx::query("UPDATE domains SET verified = 1, verify_failed_since = NULL, verify_checked_at = ? WHERE hostname = ?")
        .bind(t)
        .bind(&r.hostname)
        .execute(&s.db)
        .await?;
    s.routes.reload(&s.db).await?;
    super::primary::sync_all(s, envs_under(s, &r.hostname).await?).await;
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_verify",
        Some(&r.hostname),
        me.audit_detail(None).as_deref(),
    )
    .await;
    let r = row(s, &r.hostname).await?.ok_or(ApiError::NotFound)?;
    domain_view(s, &r).await
}

/// Info: (20261219 - Luphia) `DELETE /api/my/domains/{domain}`：其下主機名稱一併刪除
pub async fn release(s: &AppState, me: &CurrentUser, domain: &str) -> ApiResult<()> {
    let r = owned_root(s, me, domain).await?;
    let envs = envs_under(s, &r.hostname).await?;
    delete_root(s, &r.hostname).await?;
    s.routes.reload(&s.db).await?;
    super::primary::sync_all(s, envs).await;
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_release",
        Some(&r.hostname),
        me.audit_detail(None).as_deref(),
    )
    .await;
    Ok(())
}

/// Info: (20261219 - Luphia) 托管網域本身與其下主機名稱指向的環境（ADR 0045）
async fn envs_under(s: &AppState, root: &str) -> ApiResult<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT env_subdomain FROM domains WHERE scope = 'user' AND env_subdomain IS NOT NULL AND (hostname = ?1 OR parent = ?1)",
    )
    .bind(root)
    .fetch_all(&s.db)
    .await?)
}

async fn delete_root(s: &AppState, hostname: &str) -> ApiResult<()> {
    // Info: (20261219 - Luphia) 外鍵 ON DELETE CASCADE 會刪除主機名稱；明確先刪，不依賴連線的外鍵設定
    sqlx::query("DELETE FROM domains WHERE scope = 'user' AND parent = ?")
        .bind(hostname)
        .execute(&s.db)
        .await?;
    sqlx::query("DELETE FROM domains WHERE scope = 'user' AND hostname = ?")
        .bind(hostname)
        .execute(&s.db)
        .await?;
    Ok(())
}

// Info: (20261219 - Luphia) ───────────────────────── 主機名稱（FR-DOM-14） ─────────────────────────

#[derive(sqlx::FromRow)]
struct EnvRow {
    subdomain: String,
    kind: String,
    hostname: String,
    status: String,
    compose: String,
    public_service: String,
    public_port: i64,
    services: String,
}

/// Info: (20261219 - Luphia) 環境 compose 中各服務宣告的 port（`expose` 與 `ports` 的容器端）
fn declared_ports(compose: &str) -> Vec<(String, Vec<u16>)> {
    let Ok(v) = serde_yaml::from_str::<serde_yaml::Value>(compose) else {
        return Vec::new();
    };
    let Some(map) = v.get("services").and_then(|x| x.as_mapping()) else {
        return Vec::new();
    };
    let port_of = |x: &serde_yaml::Value| -> Option<u16> {
        if let Some(n) = x.as_u64() {
            return u16::try_from(n).ok();
        }
        if let Some(t) = x.get("target").and_then(|t| t.as_u64()) {
            return u16::try_from(t).ok();
        }
        // Info: (20261219 - Luphia) "8080"、"80:8080"、"127.0.0.1:80:8080/tcp"：取容器端
        let s = x.as_str()?;
        s.split('/').next()?.rsplit(':').next()?.parse().ok()
    };
    map.iter()
        .filter_map(|(k, svc)| {
            let mut ports: Vec<u16> = ["expose", "ports"]
                .iter()
                .filter_map(|key| svc.get(*key).and_then(|x| x.as_sequence()))
                .flatten()
                .filter_map(port_of)
                .collect();
            ports.sort_unstable();
            ports.dedup();
            Some((k.as_str()?.to_string(), ports))
        })
        .collect()
}

fn env_services(e: &EnvRow) -> Vec<(String, Vec<u16>)> {
    let mut out = declared_ports(&e.compose);
    // Info: (20261219 - Luphia) 部署後回報的服務（`[{name, ip}]`）也算，避免 compose 轉換後名稱對不上
    if let Ok(list) = serde_json::from_str::<Vec<Value>>(&e.services) {
        for name in list.iter().filter_map(|x| x["name"].as_str()) {
            if !out.iter().any(|(n, _)| n == name) {
                out.push((name.to_string(), Vec::new()));
            }
        }
    }
    if !out.iter().any(|(n, _)| *n == e.public_service) {
        out.push((e.public_service.clone(), Vec::new()));
    }
    for (name, ports) in &mut out {
        if *name == e.public_service {
            if let Ok(p) = u16::try_from(e.public_port) {
                if !ports.contains(&p) {
                    ports.insert(0, p);
                }
            }
        }
    }
    out
}

async fn project_envs(s: &AppState, project: &str) -> ApiResult<Vec<EnvRow>> {
    Ok(sqlx::query_as(
        "SELECT subdomain, kind, hostname, status, compose, public_service, public_port, services FROM environments \
         WHERE project = ? AND kind IN ('production', 'staging') ORDER BY kind",
    )
    .bind(project)
    .fetch_all(&s.db)
    .await?)
}

/// Info: (20261219 - Luphia) `owner` 可以指向的專案、環境與服務
pub async fn targets_for(s: &AppState, owner: &str) -> ApiResult<Value> {
    let projects: Vec<(String, String)> = sqlx::query_as("SELECT id, name FROM projects WHERE owner = ? ORDER BY name")
        .bind(owner)
        .fetch_all(&s.db)
        .await?;
    let mut out = Vec::new();
    for (id, name) in projects {
        let envs: Vec<Value> = project_envs(s, &id)
            .await?
            .iter()
            .map(|e| {
                json!({
                    "env": e.kind,
                    "hostname": e.hostname,
                    "status": e.status,
                    "public_service": e.public_service,
                    "public_port": e.public_port,
                    "services": env_services(e).into_iter().map(|(name, ports)| json!({ "name": name, "ports": ports })).collect::<Vec<_>>(),
                })
            })
            .collect();
        out.push(json!({ "id": id, "name": name, "envs": envs }));
    }
    Ok(json!({ "projects": out }))
}

/// Info: (20261219 - Luphia) `GET /api/my/hosts/{hostname}/targets`
pub async fn targets(s: &AppState, me: &CurrentUser, hostname: &str) -> ApiResult<Value> {
    let r = owned(s, me, hostname).await?;
    targets_for(s, &r.owner).await
}

/// Info: (20261219 - Luphia) 檢查指向並寫入；回傳稽核用的說明
async fn apply_target(s: &AppState, r: &Row, t: &HostTarget) -> ApiResult<String> {
    let Some(pid) = t.project_id.as_deref() else {
        sqlx::query(
            "UPDATE domains SET project = NULL, env_subdomain = NULL, service = NULL, port = NULL, tls_mode = 'none', tls_port = NULL, \
             tls_status = 'none', dns_ok = 0, dns_checked_at = NULL, bound_at = NULL WHERE hostname = ?",
        )
        .bind(&r.hostname)
        .execute(&s.db)
        .await?;
        return Ok("unbind".into());
    };
    // Info: (20261219 - Luphia) 只能指到網域擁有者自己的專案
    let owner: Option<String> = sqlx::query_scalar("SELECT owner FROM projects WHERE id = ?")
        .bind(pid)
        .fetch_optional(&s.db)
        .await?;
    if owner.as_deref() != Some(r.owner.as_str()) {
        return Err(bad("找不到這個專案，或專案不屬於網域的擁有者。"));
    }
    let kind = t.env.as_deref().unwrap_or("production");
    if kind != "production" && kind != "staging" {
        return Err(bad("env 只能是 production 或 staging。"));
    }
    let envs = project_envs(s, pid).await?;
    let Some(env) = envs.iter().find(|e| e.kind == kind) else {
        return Err(bad(format!("這個專案還沒有 {kind} 環境，請先部署再指向。")));
    };
    let tls_mode = t.tls_mode.as_deref().unwrap_or("none");
    if tls_mode != "none" && tls_mode != "passthrough" {
        return Err(bad("tls_mode 只能是 none 或 passthrough。"));
    }
    if tls_mode == "passthrough" && t.tls_port.is_none_or(|p| p == 0) {
        return Err(bad("TLS 直通需要指定服務終結 TLS 的 port，例如 443。"));
    }
    let service = t.service.as_deref().map(str::trim).filter(|x| !x.is_empty());
    let other = service.filter(|x| *x != env.public_service);
    if let Some(svc) = other {
        let names: Vec<String> = env_services(env).into_iter().map(|(n, _)| n).collect();
        if !names.iter().any(|n| n == svc) {
            return Err(bad(format!("環境中沒有 service `{svc}`，可用的 service：{}。", names.join("、"))));
        }
        if t.port.is_none_or(|p| p == 0) {
            return Err(bad("指到對外服務以外的 service 時需要指定 port。"));
        }
    }
    if t.port == Some(0) {
        return Err(bad("port 必須是 1 到 65535。"));
    }
    let passthrough = tls_mode == "passthrough";
    // Info: (20261219 - Luphia) 換了環境或改成直通：DNS 與憑證狀態重新開始
    let same_env = r.env_subdomain.as_deref() == Some(env.subdomain.as_str());
    sqlx::query(
        "UPDATE domains SET project = ?, env_subdomain = ?, service = ?, port = ?, tls_mode = ?, tls_port = ?, \
         tls_status = CASE WHEN ?7 THEN 'none' ELSE tls_status END, dns_ok = CASE WHEN ?8 THEN dns_ok ELSE 0 END, \
         bound_at = CASE WHEN ?8 THEN bound_at ELSE ?10 END WHERE hostname = ?9",
    )
    .bind(pid)
    .bind(&env.subdomain)
    .bind(other)
    .bind(t.port.map(i64::from))
    .bind(tls_mode)
    .bind(if passthrough { t.tls_port.map(i64::from) } else { None })
    .bind(passthrough)
    .bind(same_env)
    .bind(&r.hostname)
    .bind(now())
    .execute(&s.db)
    .await?;
    let mut detail = format!("{pid}/{kind}");
    if let Some(svc) = other {
        detail.push_str(&format!("; service={svc}"));
    }
    if let Some(p) = t.port {
        detail.push_str(&format!("; port={p}"));
    }
    if passthrough {
        detail.push_str("; tls=passthrough");
    }
    Ok(detail)
}

async fn finish_target(s: &AppState, me: &CurrentUser, hostname: &str, detail: &str, old_env: Option<String>) -> ApiResult<Host> {
    s.routes.reload(&s.db).await?;
    let action = if detail == "unbind" { "domain_unbind" } else { "domain_bind" };
    audit(
        &s.db,
        Some(&me.0.account),
        action,
        Some(hostname),
        me.audit_detail((detail != "unbind").then_some(detail)).as_deref(),
    )
    .await;
    // Info: (20261219 - Luphia) 指向後立即檢查一次 DNS（FR-DOM-12）
    let mut envs: Vec<String> = old_env.into_iter().collect();
    if let Some(r) = row(s, hostname).await? {
        if r.env_subdomain.is_some() {
            refresh_dns(s, &r).await?;
        }
        envs.extend(r.env_subdomain);
    }
    // Info: (20261219 - Luphia) ADR 0045：原本與現在指向的環境，主要網址可能改變
    envs.dedup();
    super::primary::sync_all(s, envs).await;
    one_host(s, hostname).await
}

/// Info: (20261219 - Luphia) `POST /api/my/domains/{domain}/hosts`（FR-DOM-14、FR-DOM-13）
pub async fn create_host(s: &AppState, me: &CurrentUser, domain: &str, hostname: &str, target: HostTarget) -> ApiResult<Host> {
    let root = owned_root(s, me, domain).await?;
    let hostname = normalize_hostname(hostname)?;
    // Info: (20261219 - Luphia) 根網域（托管網域本身）一直在主機名稱列表中，「新增」它就是設定它的指向
    if hostname == root.hostname {
        if root.project.is_some() {
            return Err(conflict(format!(
                "{} 已經指向專案；要改指請在主機名稱列表中點選它。",
                root.hostname
            )));
        }
        if target.project_id.is_none() {
            return Err(bad("請選擇要指到的專案環境。"));
        }
        return set_host(s, me, &root.hostname, target).await;
    }
    if !is_under(&hostname, &root.hostname) {
        return Err(bad(format!(
            "主機名稱必須是 {0} 本身或它的子網域，例如 {0} 或 app.{0}。",
            root.hostname
        )));
    }
    check_available(s, &hostname, false, root.pool.is_some()).await?;
    if !me.role().is_admin() {
        let (_, max) = limits_of(s, &root.owner).await?;
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM domains WHERE scope = 'user' AND parent = ?")
            .bind(&root.hostname)
            .fetch_one(&s.db)
            .await?;
        if n >= max {
            return Err(conflict(format!(
                "{} 的主機名稱已達上限（{max} 個），請先移除不用的主機名稱。",
                root.hostname
            )));
        }
    }
    sqlx::query("INSERT INTO domains (hostname, owner, verify_token, created_at, scope, parent) VALUES (?, ?, '', ?, 'user', ?)")
        .bind(&hostname)
        .bind(&root.owner)
        .bind(now())
        .bind(&root.hostname)
        .execute(&s.db)
        .await
        .map_err(|_| conflict("這個主機名稱已經有人使用。"))?;
    let r = row(s, &hostname).await?.ok_or(ApiError::NotFound)?;
    let detail = if target.project_id.is_some() {
        match apply_target(s, &r, &target).await {
            Ok(d) => d,
            Err(e) => {
                // Info: (20261219 - Luphia) 指向不合法：不留下半成品
                sqlx::query("DELETE FROM domains WHERE hostname = ?")
                    .bind(&hostname)
                    .execute(&s.db)
                    .await?;
                return Err(e);
            }
        }
    } else {
        "created".into()
    };
    finish_target(s, me, &hostname, &detail, None).await
}

/// Info: (20261219 - Luphia) `PUT /api/my/hosts/{hostname}`（FR-DOM-14、FR-DOM-12）
pub async fn set_host(s: &AppState, me: &CurrentUser, hostname: &str, target: HostTarget) -> ApiResult<Host> {
    let r = owned(s, me, hostname).await?;
    let detail = apply_target(s, &r, &target).await?;
    finish_target(s, me, &r.hostname, &detail, r.env_subdomain.clone()).await
}

/// Info: (20261219 - Luphia) MCP `set_domain_host`：主機名稱不存在時，在所屬的托管網域下建立
pub async fn upsert_host(s: &AppState, me: &CurrentUser, hostname: &str, target: HostTarget) -> ApiResult<Host> {
    me.require_deploy()?;
    let hostname = normalize_hostname(hostname)?;
    if row(s, &hostname).await?.is_some() {
        return set_host(s, me, &hostname, target).await;
    }
    let roots: Vec<(String, String)> = sqlx::query_as("SELECT hostname, owner FROM domains WHERE scope = 'user' AND parent IS NULL")
        .fetch_all(&s.db)
        .await?;
    let root = roots
        .iter()
        .find(|(h, owner)| is_under(&hostname, h) && me.can_manage(owner))
        .ok_or_else(|| bad("找不到涵蓋這個主機名稱的托管網域，請先以 host_domain 托管並驗證網域。"))?;
    create_host(s, me, &root.0, &hostname, target).await
}

/// Info: (20261219 - Luphia) `POST /api/my/hosts/{hostname}/check`：立即重新檢查 DNS（每個主機名稱 10 秒一次）
pub async fn check_host(s: &AppState, me: &CurrentUser, hostname: &str) -> ApiResult<Host> {
    let r = owned(s, me, hostname).await?;
    let recent = r.dns_checked_at.is_some_and(|t| now() - t < DNS_MANUAL_EVERY);
    if r.env_subdomain.is_some() && !recent {
        refresh_dns(s, &r).await?;
    }
    one_host(s, &r.hostname).await
}

/// Info: (20261219 - Luphia) `DELETE /api/my/hosts/{hostname}`
pub async fn delete_host(s: &AppState, me: &CurrentUser, hostname: &str) -> ApiResult<()> {
    let r = owned(s, me, hostname).await?;
    if r.parent.is_none() {
        return Err(bad(
            "這是托管網域本身，不能單獨刪除。要停止轉發請解除指向，要移除整個網域請刪除托管網域。",
        ));
    }
    sqlx::query("DELETE FROM domains WHERE scope = 'user' AND hostname = ?")
        .bind(&r.hostname)
        .execute(&s.db)
        .await?;
    s.routes.reload(&s.db).await?;
    super::primary::sync_all(s, r.env_subdomain.clone()).await;
    audit(
        &s.db,
        Some(&me.0.account),
        "domain_unbind",
        Some(&r.hostname),
        me.audit_detail(Some("deleted")).as_deref(),
    )
    .await;
    Ok(())
}

/// Info: (20261219 - Luphia) （生效中的自訂主要主機名稱, 可用的主機名稱, 用戶指定的主機名稱）（ADR 0045）
type PrimaryInfo = (Option<String>, Vec<String>, Option<String>);

/// Info: (20261219 - Luphia) 指向某個專案的主機名稱（專案頁顯示，FR-DOM-15）
pub async fn hosts_of_project(s: &AppState, project: &str) -> ApiResult<Vec<Value>> {
    let rows: Vec<Row> = sqlx::query_as(&format!("{SELECT} WHERE d.scope = 'user' AND d.project = ? ORDER BY d.hostname"))
        .bind(project)
        .fetch_all(&s.db)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    let mut primary: HashMap<String, PrimaryInfo> = HashMap::new();
    for r in &rows {
        let root = root_of(s, r).await?;
        let (current, eligible, preferred) = match r.env_subdomain.as_deref() {
            Some(env) => {
                if !primary.contains_key(env) {
                    let preferred: Option<String> = sqlx::query_scalar("SELECT primary_host FROM environments WHERE subdomain = ?")
                        .bind(env)
                        .fetch_optional(&s.db)
                        .await?
                        .flatten();
                    let v = (
                        super::primary::custom(s, env).await?,
                        super::primary::eligible(s, env).await?,
                        preferred,
                    );
                    primary.insert(env.to_string(), v);
                }
                primary[env].clone()
            }
            None => (None, vec![], None),
        };
        out.push(json!({
            "primary": current.as_deref() == Some(r.hostname.as_str()),
            "eligible": eligible.contains(&r.hostname),
            "preferred": preferred.as_deref() == Some(r.hostname.as_str()),
            "hostname": r.hostname,
            "env": r.env_kind,
            "service": r.service,
            "port": r.port,
            "tls_mode": r.tls_mode,
            "tls_status": r.tls_status,
            "state": host_state(r, root.verified),
        }));
    }
    Ok(out)
}

// Info: (20261219 - Luphia) ───────────────────────── 背景任務（FR-DOM-13、FR-DOM-12） ─────────────────────────

/// Info: (20261219 - Luphia) 每日重驗、釋出，以及重新檢查尚未指向的主機名稱。`t` 為目前時間（測試可指定）
pub async fn sweep(s: &AppState, t: i64) -> ApiResult<()> {
    let mut changed = false;
    // Info: (20261219 - Luphia) 新增後一直沒有通過驗證的托管網域：釋出，避免占住名稱
    let stale: Vec<String> = sqlx::query_scalar(
        "SELECT hostname FROM domains WHERE scope = 'user' AND parent IS NULL AND pool IS NULL AND verified = 0 AND verify_failed_since IS NULL \
         AND created_at < ?",
    )
    .bind(t - PENDING_TTL)
    .fetch_all(&s.db)
    .await?;
    for host in stale {
        delete_root(s, &host).await?;
        audit(&s.db, None, "domain_release", Some(&host), Some("via=system; unverified")).await;
        changed = true;
    }
    // Info: (20261219 - Luphia) 每個托管網域每 24 小時重新檢查一次 TXT
    let due: Vec<(String, String, bool, Option<i64>)> = sqlx::query_as(
        "SELECT hostname, verify_token, verified, verify_failed_since FROM domains \
         WHERE scope = 'user' AND parent IS NULL AND pool IS NULL AND (verified = 1 OR verify_failed_since IS NOT NULL) \
           AND COALESCE(verify_checked_at, 0) <= ?",
    )
    .bind(t - DAY)
    .fetch_all(&s.db)
    .await?;
    for (host, token, verified, failed_since) in due {
        let found = match txt_present(s, &host, &token).await {
            Ok(v) => v,
            Err(e) => {
                // Info: (20261219 - Luphia) 查詢本身失敗不算失效
                tracing::warn!(%host, error = %e, "domain re-verify lookup failed");
                continue;
            }
        };
        if found {
            sqlx::query("UPDATE domains SET verified = 1, verify_failed_since = NULL, verify_checked_at = ? WHERE hostname = ?")
                .bind(t)
                .bind(&host)
                .execute(&s.db)
                .await?;
            if !verified {
                audit(&s.db, None, "domain_verify", Some(&host), Some("via=system; restored")).await;
                changed = true;
            }
            continue;
        }
        let since = failed_since.unwrap_or(t);
        if t - since >= SUSPEND_AFTER + RELEASE_AFTER {
            delete_root(s, &host).await?;
            audit(&s.db, None, "domain_release", Some(&host), Some("via=system; txt missing")).await;
            changed = true;
            continue;
        }
        let suspend = verified && t - since >= SUSPEND_AFTER;
        sqlx::query("UPDATE domains SET verified = CASE WHEN ? THEN 0 ELSE verified END, verify_failed_since = ?, verify_checked_at = ? WHERE hostname = ?")
            .bind(suspend)
            .bind(since)
            .bind(t)
            .bind(&host)
            .execute(&s.db)
            .await?;
        if suspend {
            audit(&s.db, None, "domain_suspend", Some(&host), Some("via=system; txt missing")).await;
            changed = true;
        }
    }
    if changed {
        s.routes.reload(&s.db).await?;
    }
    // Info: (20261219 - Luphia) 尚未指向的主機名稱：每 5 分鐘再查一次
    let pending: Vec<Row> = sqlx::query_as(&format!(
        "{SELECT} WHERE d.scope = 'user' AND d.env_subdomain IS NOT NULL AND d.dns_ok = 0 AND COALESCE(d.dns_checked_at, 0) <= ? \
         ORDER BY COALESCE(d.dns_checked_at, 0) LIMIT 50"
    ))
    .bind(t - DNS_RETRY)
    .fetch_all(&s.db)
    .await?;
    for r in &pending {
        refresh_dns(s, r).await?;
    }
    // Info: (20261219 - Luphia) ADR 0045：失效、停用、封鎖後主要網址可能改變
    super::primary::sweep(s).await?;
    Ok(())
}

/// Info: (20261219 - Luphia) 背景工作：每 5 分鐘執行一次 `sweep`
pub fn spawn(s: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP_EVERY);
        loop {
            tick.tick().await;
            if let Err(e) = sweep(&s, now()).await {
                tracing::warn!(error = %e, "user domain sweep failed");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-DOM-11：上下層判斷不會把字尾相同的其他網域當成子網域
    #[test]
    fn subdomain_check_requires_label_boundary() {
        assert!(is_under("api.example.com", "example.com"));
        assert!(is_under("a.b.example.com", "example.com"));
        assert!(!is_under("example.com", "example.com"));
        assert!(!is_under("notexample.com", "example.com"));
        assert!(!is_under("example.com", "api.example.com"));
    }

    // Info: (20261219 - Luphia) FR-DOM-14：根網域用 A 記錄，子網域用 CNAME
    #[test]
    fn apex_is_the_registrable_domain() {
        assert!(is_apex("example.com"));
        assert!(is_apex("example.com.tw"));
        assert!(!is_apex("www.example.com"));
        assert!(!is_apex("com.tw"));
    }

    // Info: (20261219 - Luphia) FR-DOM-14：可指向的 port 取自 compose 的 expose 與 ports（容器端）
    #[test]
    fn declared_ports_read_expose_and_ports() {
        let c = "services:\n  web:\n    expose: [3000]\n  api:\n    ports: [\"8080\", \"127.0.0.1:9000:9001/tcp\", { target: 7000 }]\n  db:\n    image: postgres\n";
        let got = declared_ports(c);
        let of = |n: &str| got.iter().find(|(x, _)| x == n).map(|(_, p)| p.clone()).unwrap();
        assert_eq!(of("web"), vec![3000]);
        assert_eq!(of("api"), vec![7000, 8080, 9001]);
        assert!(of("db").is_empty());
        assert!(declared_ports("not: [yaml").is_empty());
    }
}
