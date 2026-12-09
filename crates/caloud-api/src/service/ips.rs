//! 固定 IP 池與分配（FR-OPS-16、FR-OPS-17，[ADR 0037](../../../../docs/adr/0037-ip-pool.md)、
//! [ADR 0040](../../../../docs/adr/0040-edge-ip-relay.md)）。
//!
//! IP 是後台資源：共用 IP 給所有網域使用；專屬 IP 分配給一個系統服務、一個專案的 production 環境或一個網域，
//! Edge 在專屬 IP 上只服務分配對象的網域（`db::load_ip_rules`）。
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::db::audit;
use caloud_core::now;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::IpAddr;
use std::time::Duration;

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

fn conflict(msg: impl Into<String>) -> ApiError {
    ApiError::Conflict(msg.into())
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct IpAddress {
    pub address: String,
    pub location: String,
    pub bind_address: Option<String>,
    /// `shared`（共用）或 `dedicated`（專屬）
    pub usage: String,
    /// `pending`（尚未檢查）｜`ready`｜`unreachable`
    pub status: String,
    pub note: String,
    pub checked_at: Option<i64>,
    pub created_at: i64,
    // 分配（LEFT JOIN）
    pub target_kind: Option<String>,
    pub target: Option<String>,
    pub assigned_at: Option<i64>,
    /// 分配對象的顯示名稱；對象已不存在時為 None
    pub target_label: Option<String>,
    /// Cloudflare A／AAAA 記錄：`none`｜`pending`｜`ok`｜`error`（ADR 0037 §5）；未分配時為 None
    pub dns_status: Option<String>,
    pub dns_error: Option<String>,
    /// 分配給特權系統服務，但最近一次成功部署還沒有把主機 port 綁到這個 IP
    pub redeploy_needed: bool,
    /// TCP port 轉發的筆數（ADR 0041）
    pub forwards: i64,
}

const SELECT: &str = "SELECT i.address, i.location, i.bind_address, i.usage, i.status, i.note, i.checked_at, i.created_at, \
     a.target_kind, a.target, a.assigned_at, \
     CASE a.target_kind \
       WHEN 'app' THEN (SELECT name FROM apps WHERE id = a.target) \
       WHEN 'environment' THEN (SELECT COALESCE(p.name || '（' || e.hostname || '）', e.hostname) FROM environments e LEFT JOIN projects p ON p.id = e.project WHERE e.subdomain = a.target) \
       WHEN 'domain' THEN (SELECT hostname FROM domains WHERE hostname = a.target) \
     END AS target_label, a.dns_status, a.dns_error, \
     COALESCE(CASE WHEN a.target_kind = 'app' THEN (SELECT privileged AND instr(',' || bind_ips || ',', ',' || COALESCE(i.bind_address, i.address) || ',') = 0 FROM apps WHERE id = a.target) END, 0) AS redeploy_needed, \
     (SELECT COUNT(*) FROM ip_forwards f WHERE f.address = i.address) AS forwards \
     FROM ip_addresses i LEFT JOIN ip_assignments a ON a.address = i.address";

#[derive(Debug, Default, Deserialize)]
pub struct IpInput {
    pub address: Option<String>,
    pub usage: Option<String>,
    pub note: Option<String>,
    pub bind_address: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AssignInput {
    /// `app`｜`environment`｜`domain`
    pub kind: String,
    /// App ID、環境子網域 ID 或主機名稱
    pub target: String,
}

/// 正規化位址文字（`::ffff:1.2.3.4` 還原為 IPv4）；拒絕不能對外使用的位址
fn parse_address(raw: &str) -> ApiResult<IpAddr> {
    let ip: IpAddr = raw
        .trim()
        .parse()
        .map_err(|_| bad("IP 位址格式錯誤，請輸入 IPv4 或 IPv6 位址，例如 203.0.113.10。"))?;
    let ip = ip.to_canonical();
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return Err(bad("這個位址不能作為對外的固定 IP。"));
    }
    Ok(ip)
}

fn check_usage(u: &str) -> ApiResult<&str> {
    matches!(u, "shared" | "dedicated")
        .then_some(u)
        .ok_or_else(|| bad("usage 需為 shared（共用）或 dedicated（專屬）。"))
}

fn check_note(n: &str) -> ApiResult<String> {
    let n = n.trim();
    (n.chars().count() <= 200)
        .then(|| n.to_string())
        .ok_or_else(|| bad("備註最多 200 字。"))
}

async fn get(s: &AppState, address: &str) -> ApiResult<IpAddress> {
    sqlx::query_as(&format!("{SELECT} WHERE i.address = ?"))
        .bind(address)
        .fetch_optional(&s.db)
        .await?
        .ok_or(ApiError::NotFound)
}

fn key(address: &str) -> String {
    address
        .trim()
        .parse::<IpAddr>()
        .map(|ip| ip.to_canonical().to_string())
        .unwrap_or_else(|_| address.trim().to_string())
}

/// `GET /api/admin/ips`
pub async fn list(s: &AppState, me: &CurrentUser) -> ApiResult<Vec<IpAddress>> {
    me.require_admin()?;
    Ok(sqlx::query_as(&format!("{SELECT} ORDER BY i.usage DESC, i.created_at, i.address"))
        .fetch_all(&s.db)
        .await?)
}

/// `POST /api/admin/ips`（FR-OPS-16）
pub async fn create(s: &AppState, me: &CurrentUser, input: IpInput) -> ApiResult<IpAddress> {
    me.require_admin()?;
    let ip = parse_address(input.address.as_deref().unwrap_or_default())?;
    let usage = check_usage(input.usage.as_deref().unwrap_or("shared"))?.to_string();
    let note = check_note(input.note.as_deref().unwrap_or_default())?;
    let bind = match input.bind_address.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
        Some(b) => Some(parse_address(b)?.to_string()),
        None => None,
    };
    let address = ip.to_string();
    sqlx::query("INSERT INTO ip_addresses (address, bind_address, usage, note, created_by, created_at) VALUES (?, ?, ?, ?, ?, ?)")
        .bind(&address)
        .bind(&bind)
        .bind(&usage)
        .bind(&note)
        .bind(&me.0.account)
        .bind(now())
        .execute(&s.db)
        .await
        .map_err(|_| conflict("這個 IP 已經登記過了。"))?;
    s.routes.reload(&s.db).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "ip_create",
        Some(&address),
        me.audit_detail(Some(&usage)).as_deref(),
    )
    .await;
    get(s, &address).await
}

/// `PUT /api/admin/ips/{address}`：改用途或備註
pub async fn update(s: &AppState, me: &CurrentUser, address: &str, input: IpInput) -> ApiResult<IpAddress> {
    me.require_admin()?;
    let cur = get(s, &key(address)).await?;
    let usage = match input.usage.as_deref() {
        Some(u) => check_usage(u)?.to_string(),
        None => cur.usage.clone(),
    };
    let note = match input.note.as_deref() {
        Some(n) => check_note(n)?,
        None => cur.note.clone(),
    };
    if usage != cur.usage {
        if usage == "shared" && cur.target.is_some() {
            return Err(conflict("這個 IP 已分配給特定對象，請先收回再改為共用。"));
        }
        if usage == "dedicated" {
            ensure_shared_remains(s, &cur.address).await?;
        }
    }
    sqlx::query("UPDATE ip_addresses SET usage = ?, note = ? WHERE address = ?")
        .bind(&usage)
        .bind(&note)
        .bind(&cur.address)
        .execute(&s.db)
        .await?;
    s.routes.reload(&s.db).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "ip_update",
        Some(&cur.address),
        me.audit_detail(Some(&usage)).as_deref(),
    )
    .await;
    get(s, &cur.address).await
}

/// FR-OPS-16：至少保留一個共用 IP（`except` 是即將移除或改為專屬的那一個）
async fn ensure_shared_remains(s: &AppState, except: &str) -> ApiResult<()> {
    let (shared, others): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM ip_addresses WHERE usage = 'shared' AND address != ?1), (SELECT COUNT(*) FROM ip_addresses WHERE address != ?1)",
    )
    .bind(except)
    .fetch_one(&s.db)
    .await?;
    if shared == 0 && others > 0 {
        return Err(conflict("至少要保留一個共用 IP，沒有專屬 IP 的網域才有位址可以指向。"));
    }
    Ok(())
}

/// `DELETE /api/admin/ips/{address}`
pub async fn delete(s: &AppState, me: &CurrentUser, address: &str) -> ApiResult<()> {
    me.require_admin()?;
    let cur = get(s, &key(address)).await?;
    if cur.target.is_some() {
        return Err(conflict("這個 IP 還分配給其他對象，請先收回。"));
    }
    if cur.usage == "shared" {
        ensure_shared_remains(s, &cur.address).await?;
    }
    sqlx::query("DELETE FROM ip_addresses WHERE address = ?")
        .bind(&cur.address)
        .execute(&s.db)
        .await?;
    s.routes.reload(&s.db).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "ip_delete",
        Some(&cur.address),
        me.audit_detail(None).as_deref(),
    )
    .await;
    Ok(())
}

/// `PUT /api/admin/ips/{address}/assignment`（FR-OPS-17）：`None` 為收回
pub async fn assign(s: &AppState, me: &CurrentUser, address: &str, input: Option<AssignInput>) -> ApiResult<IpAddress> {
    me.require_admin()?;
    let cur = get(s, &key(address)).await?;
    // 原本的對象有 Cloudflare 記錄時先刪除；刪不掉就不變更（ADR 0037 §5）。對象沒變時不動記錄
    let same = input.as_ref().is_some_and(|a| {
        cur.target_kind.as_deref() == Some(a.kind.as_str()) && cur.target.as_deref() == Some(a.target.trim().to_ascii_lowercase().as_str())
    });
    if !same {
        remove_dns(s, me, &cur).await?;
        // 轉發表指的是原對象的 service，對新對象沒有意義（ADR 0041）
        sqlx::query("DELETE FROM ip_forwards WHERE address = ?")
            .bind(&cur.address)
            .execute(&s.db)
            .await?;
    }
    let Some(a) = input else {
        sqlx::query("DELETE FROM ip_assignments WHERE address = ?")
            .bind(&cur.address)
            .execute(&s.db)
            .await?;
        s.routes.reload(&s.db).await?;
        audit(
            &s.db,
            Some(&me.0.account),
            "ip_release",
            Some(&cur.address),
            me.audit_detail(cur.target.as_deref()).as_deref(),
        )
        .await;
        return get(s, &cur.address).await;
    };
    if cur.usage != "dedicated" {
        return Err(bad("只有專屬 IP 可以分配；共用 IP 給所有網域使用。"));
    }
    let target = a.target.trim().to_ascii_lowercase();
    let exists: i64 = match a.kind.as_str() {
        "app" => sqlx::query_scalar("SELECT COUNT(*) FROM apps WHERE id = ?"),
        // 只有專案或維運者開出的 production 環境
        "environment" => sqlx::query_scalar("SELECT COUNT(*) FROM environments WHERE subdomain = ? AND kind = 'production'"),
        "domain" => sqlx::query_scalar("SELECT COUNT(*) FROM domains WHERE hostname = ?"),
        _ => return Err(bad("kind 需為 app、environment 或 domain。")),
    }
    .bind(&target)
    .fetch_one(&s.db)
    .await?;
    if exists == 0 {
        return Err(bad(match a.kind.as_str() {
            "app" => "找不到這個系統服務。",
            "environment" => "找不到這個 production 環境。",
            _ => "找不到這個網域，請先在平臺上新增。",
        }));
    }
    sqlx::query(
        "INSERT INTO ip_assignments (address, target_kind, target, assigned_by, assigned_at) VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT(address) DO UPDATE SET target_kind = excluded.target_kind, target = excluded.target, \
         assigned_by = excluded.assigned_by, assigned_at = excluded.assigned_at",
    )
    .bind(&cur.address)
    .bind(&a.kind)
    .bind(&target)
    .bind(&me.0.account)
    .bind(now())
    .execute(&s.db)
    .await?;
    s.routes.reload(&s.db).await?;
    let detail = format!("{}:{target}", a.kind);
    audit(
        &s.db,
        Some(&me.0.account),
        "ip_assign",
        Some(&cur.address),
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    sync_dns(s, me, &get(s, &cur.address).await?).await?;
    get(s, &cur.address).await
}

fn record_kind(address: &str) -> &'static str {
    if address.contains(':') {
        "AAAA"
    } else {
        "A"
    }
}

/// 這個分配要管理的 Cloudflare 記錄：（主機名稱, 網域池）。
/// 只有分配給環境、而且環境的平臺子網域屬於設有 Cloudflare 權杖的網域池時才有
async fn dns_target(s: &AppState, ip: &IpAddress) -> ApiResult<Option<(String, String)>> {
    if ip.target_kind.as_deref() != Some("environment") {
        return Ok(None);
    }
    let Some(hostname): Option<String> = sqlx::query_scalar("SELECT hostname FROM environments WHERE subdomain = ?")
        .bind(&ip.target)
        .fetch_optional(&s.db)
        .await?
    else {
        return Ok(None);
    };
    let roots: Vec<String> =
        sqlx::query_scalar("SELECT root FROM domain_pools WHERE cloudflare_token_enc IS NOT NULL AND cloudflare_zone_id IS NOT NULL")
            .fetch_all(&s.db)
            .await?;
    Ok(roots
        .into_iter()
        .filter(|r| hostname.strip_suffix(r.as_str()).is_some_and(|p| p.ends_with('.')))
        .max_by_key(String::len)
        .map(|root| (hostname, root)))
}

/// FR-OPS-17：為取得專屬 IP 的平臺子網域建立 A／AAAA 記錄（覆蓋 wildcard）。
/// IP 檢查通過才建立；失敗只記錄狀態，不影響分配
async fn sync_dns(s: &AppState, me: &CurrentUser, ip: &IpAddress) -> ApiResult<()> {
    if ip.target.is_none() {
        return Ok(());
    }
    let (status, error) = match dns_target(s, ip).await? {
        None => ("none", None),
        Some(_) if ip.status != "ready" => ("pending", None),
        Some((hostname, root)) => {
            let kind = record_kind(&ip.address);
            let r = async {
                let (token, zone) = crate::certs::pool_token(s, &root).await?;
                let cf = crate::cloudflare::Cloudflare {
                    http: &s.http,
                    base: &s.cfg.cloudflare_api,
                    token: &token,
                };
                if cf.find_records(&zone, kind, &hostname, &ip.address).await?.is_empty() {
                    cf.create_address(&zone, kind, &hostname, &ip.address).await?;
                    return Ok(true);
                }
                anyhow::Ok(false)
            }
            .await;
            match r {
                Ok(created) => {
                    if created {
                        let detail = format!("{kind} {hostname}");
                        audit(
                            &s.db,
                            Some(&me.0.account),
                            "ip_dns_create",
                            Some(&ip.address),
                            me.audit_detail(Some(&detail)).as_deref(),
                        )
                        .await;
                    }
                    ("ok", None)
                }
                Err(e) => {
                    tracing::warn!(address = %ip.address, error = %e, "failed to create DNS record for dedicated IP");
                    ("error", Some(e.to_string()))
                }
            }
        }
    };
    sqlx::query("UPDATE ip_assignments SET dns_status = ?, dns_error = ? WHERE address = ?")
        .bind(status)
        .bind(error)
        .bind(&ip.address)
        .execute(&s.db)
        .await?;
    Ok(())
}

/// 收回或改派前刪除記錄。記錄留著而 IP 已不服務這個網域，網站會變成 404，所以刪不掉就回報錯誤、不變更分配；
/// 記錄已經不存在視為成功
async fn remove_dns(s: &AppState, me: &CurrentUser, ip: &IpAddress) -> ApiResult<()> {
    if !matches!(ip.dns_status.as_deref(), Some("ok" | "error")) {
        return Ok(());
    }
    let Some((hostname, root)) = dns_target(s, ip).await? else {
        return Ok(());
    };
    let kind = record_kind(&ip.address);
    let r = async {
        let (token, zone) = crate::certs::pool_token(s, &root).await?;
        let cf = crate::cloudflare::Cloudflare {
            http: &s.http,
            base: &s.cfg.cloudflare_api,
            token: &token,
        };
        let ids = cf.find_records(&zone, kind, &hostname, &ip.address).await?;
        for id in &ids {
            cf.delete_record(&zone, id).await?;
        }
        anyhow::Ok(!ids.is_empty())
    }
    .await;
    match r {
        Ok(deleted) => {
            if deleted {
                let detail = format!("{kind} {hostname}");
                audit(
                    &s.db,
                    Some(&me.0.account),
                    "ip_dns_delete",
                    Some(&ip.address),
                    me.audit_detail(Some(&detail)).as_deref(),
                )
                .await;
            }
            Ok(())
        }
        Err(e) => Err(ApiError::Unavailable(format!(
            "無法刪除 {hostname} 的 {kind} 記錄，分配沒有變更：{e}。請稍後再試，或先在 Cloudflare 手動刪除這筆記錄。"
        ))),
    }
}

/// 分配給這個系統服務的專屬 IP 在主機上綁定的位址（FR-OPS-17）：部署時主機 port 只綁在這些位址
pub async fn bind_addresses(db: &caloud_core::db::Db, app_id: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(i.bind_address, i.address) FROM ip_addresses i JOIN ip_assignments a ON a.address = i.address \
         WHERE i.location = 'edge' AND a.target_kind = 'app' AND a.target = ? ORDER BY i.address",
    )
    .bind(app_id)
    .fetch_all(db)
    .await
}

/// `POST /api/admin/ips/{address}/check`：從平臺連到這個 IP 的 80 port，確認連線經轉接容器送達並帶著正確的目的位址；
/// 通過且分配給環境時一併建立 Cloudflare A／AAAA 記錄
pub async fn check(s: &AppState, me: &CurrentUser, address: &str) -> ApiResult<IpAddress> {
    me.require_admin()?;
    let cur = get(s, &key(address)).await?;
    let host = match cur.address.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => format!("[{v6}]"),
        _ => cur.address.clone(),
    };
    let url = format!("http://{host}{}", caloud_proxy::server::IP_CHECK_PATH);
    let seen = match s.http.get(&url).timeout(Duration::from_secs(5)).send().await {
        Ok(r) if r.status().is_success() => r.text().await.unwrap_or_default(),
        _ => String::new(),
    };
    let ok = seen
        .trim()
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().to_string() == cur.address);
    sqlx::query("UPDATE ip_addresses SET status = ?, checked_at = ? WHERE address = ?")
        .bind(if ok { "ready" } else { "unreachable" })
        .bind(now())
        .bind(&cur.address)
        .execute(&s.db)
        .await?;
    // 檢查通過後補建（或重試）Cloudflare 記錄
    sync_dns(s, me, &get(s, &cur.address).await?).await?;
    get(s, &cur.address).await
}

// ───────────────────────── TCP port 轉發（FR-OPS-18，ADR 0041） ─────────────────────────

/// 每個專屬 IP 的轉發筆數上限
pub const MAX_FORWARDS: i64 = 32;

#[derive(Debug, Deserialize)]
pub struct ForwardInput {
    pub service: String,
    pub target_port: u32,
    #[serde(default)]
    pub proxy_protocol: bool,
}

/// 分配對象的 service 名稱（compose 檔的 `services`）；沒有分配或分配給單一網域時為空
async fn target_services(s: &AppState, ip: &IpAddress) -> ApiResult<Vec<String>> {
    let yaml: Option<String> = match ip.target_kind.as_deref() {
        Some("app") => sqlx::query_scalar("SELECT compose_yaml FROM apps WHERE id = ?"),
        Some("environment") => sqlx::query_scalar("SELECT compose FROM environments WHERE subdomain = ?"),
        _ => return Ok(Vec::new()),
    }
    .bind(&ip.target)
    .fetch_optional(&s.db)
    .await?;
    let doc: serde_yaml::Value = serde_yaml::from_str(yaml.as_deref().unwrap_or_default()).unwrap_or_default();
    Ok(doc["services"]
        .as_mapping()
        .map(|m| m.keys().filter_map(|k| k.as_str().map(str::to_string)).collect())
        .unwrap_or_default())
}

async fn forwards_view(s: &AppState, ip: &IpAddress) -> ApiResult<Value> {
    let rows: Vec<(i64, String, i64, bool)> =
        sqlx::query_as("SELECT port, service, target_port, proxy_protocol FROM ip_forwards WHERE address = ? ORDER BY port")
            .bind(&ip.address)
            .fetch_all(&s.db)
            .await?;
    let listen: Option<IpAddr> = ip.bind_address.as_deref().unwrap_or(&ip.address).parse().ok();
    let forwards: Vec<Value> = rows
        .into_iter()
        .map(|(port, service, target_port, proxy_protocol)| {
            let listening = listen
                .zip(u16::try_from(port).ok())
                .and_then(|(ip, p)| s.routes.forward_listening(std::net::SocketAddr::new(ip.to_canonical(), p)));
            json!({ "port": port, "service": service, "target_port": target_port, "proxy_protocol": proxy_protocol, "listening": listening })
        })
        .collect();
    Ok(json!({ "forwards": forwards, "services": target_services(s, ip).await? }))
}

/// `GET /api/admin/ips/{address}/forwards`
pub async fn forwards(s: &AppState, me: &CurrentUser, address: &str) -> ApiResult<Value> {
    me.require_admin()?;
    forwards_view(s, &get(s, &key(address)).await?).await
}

fn check_port(port: u32, what: &str) -> ApiResult<u16> {
    u16::try_from(port)
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| bad(format!("{what}需在 1–65535 之間。")))
}

/// `PUT /api/admin/ips/{address}/forwards/{port}`：新增或更新一筆轉發
pub async fn set_forward(s: &AppState, me: &CurrentUser, address: &str, port: u32, input: ForwardInput) -> ApiResult<Value> {
    me.require_admin()?;
    let cur = get(s, &key(address)).await?;
    if cur.usage != "dedicated" || !matches!(cur.target_kind.as_deref(), Some("app" | "environment")) {
        return Err(bad("只有已分配給系統服務或 production 環境的專屬 IP 可以設定 port 轉發。"));
    }
    let port = check_port(port, "對外 port ")?;
    let target_port = check_port(input.target_port, "服務的 port ")?;
    if matches!(port, 25 | 80 | 443) || s.cfg.reserved_ports().contains(&port) {
        return Err(bad(match port {
            25 => "不可轉發 25 port。".to_string(),
            80 | 443 => format!("{port} 已由平臺的 HTTP／HTTPS 處理，請用網域綁定。"),
            _ => format!("{port} 是 Caloud 自己使用的 port，不可轉發。"),
        }));
    }
    let service = input.service.trim().to_string();
    if !target_services(s, &cur).await?.contains(&service) {
        return Err(bad("找不到這個服務，請從分配對象的 service 中選擇。"));
    }
    let (count, exists): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM ip_forwards WHERE address = ?1), (SELECT COUNT(*) FROM ip_forwards WHERE address = ?1 AND port = ?2)",
    )
    .bind(&cur.address)
    .bind(port)
    .fetch_one(&s.db)
    .await?;
    if exists == 0 && count >= MAX_FORWARDS {
        return Err(conflict(format!("每個 IP 最多 {MAX_FORWARDS} 筆轉發。")));
    }
    sqlx::query(
        "INSERT INTO ip_forwards (address, port, service, target_port, proxy_protocol, created_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(address, port) DO UPDATE SET service = excluded.service, target_port = excluded.target_port, proxy_protocol = excluded.proxy_protocol",
    )
    .bind(&cur.address)
    .bind(port)
    .bind(&service)
    .bind(target_port)
    .bind(input.proxy_protocol)
    .bind(&me.0.account)
    .bind(now())
    .execute(&s.db)
    .await?;
    s.routes.reload(&s.db).await?;
    let detail = format!(
        "{port} → {service}:{target_port}{}",
        if input.proxy_protocol { "（PROXY protocol）" } else { "" }
    );
    audit(
        &s.db,
        Some(&me.0.account),
        "ip_forward_set",
        Some(&cur.address),
        me.audit_detail(Some(&detail)).as_deref(),
    )
    .await;
    forwards_view(s, &cur).await
}

/// `DELETE /api/admin/ips/{address}/forwards/{port}`
pub async fn delete_forward(s: &AppState, me: &CurrentUser, address: &str, port: u32) -> ApiResult<Value> {
    me.require_admin()?;
    let cur = get(s, &key(address)).await?;
    let done = sqlx::query("DELETE FROM ip_forwards WHERE address = ? AND port = ?")
        .bind(&cur.address)
        .bind(port)
        .execute(&s.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    s.routes.reload(&s.db).await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "ip_forward_delete",
        Some(&cur.address),
        me.audit_detail(Some(&port.to_string())).as_deref(),
    )
    .await;
    forwards_view(s, &cur).await
}

/// 某個環境可以讓網域指向的位址：有專屬 IP 用專屬的，否則用共用 IP。
/// 只回傳檢查通過（`ready`）的位址：還沒確認連得到 Edge 的 IP 不能拿去請用戶設定 DNS。
/// 沒有可用的位址時回傳空清單，呼叫端退回解析環境的平臺子網域
pub async fn addresses_for_env(s: &AppState, env_subdomain: &str) -> ApiResult<Vec<String>> {
    let dedicated: Vec<String> = sqlx::query_scalar(
        "SELECT i.address FROM ip_addresses i JOIN ip_assignments a ON a.address = i.address \
         WHERE i.location = 'edge' AND i.status = 'ready' AND a.target_kind = 'environment' AND a.target = ? ORDER BY i.address",
    )
    .bind(env_subdomain)
    .fetch_all(&s.db)
    .await?;
    if !dedicated.is_empty() {
        return Ok(dedicated);
    }
    Ok(sqlx::query_scalar(
        "SELECT address FROM ip_addresses WHERE location = 'edge' AND usage = 'shared' AND status = 'ready' ORDER BY address",
    )
    .fetch_all(&s.db)
    .await?)
}

/// 專案看得到自己 production 環境的專屬 IP（FR-OPS-17）
pub async fn of_project(s: &AppState, project: &str) -> ApiResult<Value> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT i.address FROM ip_addresses i JOIN ip_assignments a ON a.address = i.address \
         JOIN environments e ON e.subdomain = a.target AND a.target_kind = 'environment' \
         WHERE e.project = ? AND e.kind = 'production' ORDER BY i.address",
    )
    .bind(project)
    .fetch_all(&s.db)
    .await?;
    Ok(json!(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    // FR-OPS-16：位址正規化，拒絕不能對外使用的位址
    #[test]
    fn addresses_are_normalized() {
        assert_eq!(parse_address(" 203.0.113.10 ").unwrap().to_string(), "203.0.113.10");
        assert_eq!(parse_address("::ffff:203.0.113.10").unwrap().to_string(), "203.0.113.10");
        assert_eq!(parse_address("2001:DB8::1").unwrap().to_string(), "2001:db8::1");
        for bad in ["", "203.0.113", "example.com", "0.0.0.0", "127.0.0.1", "::1", "224.0.0.1"] {
            assert!(parse_address(bad).is_err(), "{bad}");
        }
        assert_eq!(key("::ffff:203.0.113.10"), "203.0.113.10");
    }
}
