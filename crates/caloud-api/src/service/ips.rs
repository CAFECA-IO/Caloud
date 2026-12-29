//! Info: (20261219 - Luphia) 固定 IP 池與分配（FR-OPS-16、FR-OPS-17，[ADR 0037](../../../../docs/adr/0037-ip-pool.md)、
//! Info: (20261219 - Luphia) [ADR 0040](../../../../docs/adr/0040-edge-ip-relay.md)）。
//!
//! Info: (20261219 - Luphia) IP 是後台資源：共用 IP 給所有網域使用；專屬 IP 分配給一個系統服務、一個專案的 production 環境或一個網域，
//! Info: (20261219 - Luphia) Edge 在專屬 IP 上只服務分配對象的網域（`db::load_ip_rules`）。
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
    /// Info: (20261219 - Luphia) `shared`（共用）或 `dedicated`（專屬）
    pub usage: String,
    /// Info: (20261219 - Luphia) `pending`（尚未檢查）｜`ready`｜`unreachable`
    pub status: String,
    pub note: String,
    pub checked_at: Option<i64>,
    pub created_at: i64,
    // Info: (20261219 - Luphia) 分配（LEFT JOIN）
    pub target_kind: Option<String>,
    pub target: Option<String>,
    pub assigned_at: Option<i64>,
    /// Info: (20261219 - Luphia) 分配對象的顯示名稱；對象已不存在時為 None
    pub target_label: Option<String>,
    /// Info: (20261219 - Luphia) Cloudflare A／AAAA 記錄：`none`｜`pending`｜`ok`｜`error`（ADR 0037 §5）；未分配時為 None
    pub dns_status: Option<String>,
    pub dns_error: Option<String>,
    /// Info: (20261219 - Luphia) 分配給特權系統服務，但最近一次成功部署還沒有把主機 port 綁到這個 IP
    pub redeploy_needed: bool,
    /// Info: (20261219 - Luphia) TCP port 轉發的筆數（ADR 0041）
    pub forwards: i64,
    /// Info: (20261219 - Luphia) 直連 IP 是否也作為環境的出站 IP（ADR 0042）
    pub egress: bool,
    /// Info: (20261219 - Luphia) 直連 IP 由節點回報的錯誤
    pub error: Option<String>,
    /// Info: (20261219 - Luphia) 直連 IP 目前掛在哪個節點
    pub node_name: Option<String>,
}

impl IpAddress {
    /// Info: (20261219 - Luphia) Runner 直連（位置是網段群組）
    fn direct(&self) -> bool {
        self.location != "edge"
    }
}

const SELECT: &str = "SELECT i.address, i.location, i.bind_address, i.usage, i.status, i.note, i.checked_at, i.created_at, \
     a.target_kind, a.target, a.assigned_at, \
     CASE a.target_kind \
       WHEN 'app' THEN (SELECT name FROM apps WHERE id = a.target) \
       WHEN 'environment' THEN (SELECT COALESCE(p.name || '（' || e.hostname || '）', e.hostname) FROM environments e LEFT JOIN projects p ON p.id = e.project WHERE e.subdomain = a.target) \
       WHEN 'domain' THEN (SELECT hostname FROM domains WHERE hostname = a.target) \
     END AS target_label, a.dns_status, a.dns_error, \
     COALESCE(CASE WHEN a.target_kind = 'app' THEN (SELECT privileged AND instr(',' || bind_ips || ',', ',' || COALESCE(i.bind_address, i.address) || ',') = 0 FROM apps WHERE id = a.target) END, 0) AS redeploy_needed, \
     (SELECT COUNT(*) FROM ip_forwards f WHERE f.address = i.address) AS forwards, \
     COALESCE(a.egress, 0) AS egress, i.error, \
     CASE WHEN i.location != 'edge' AND a.target_kind = 'environment' THEN \
       (SELECT n.name FROM environments e JOIN nodes n ON n.id = e.node WHERE e.subdomain = a.target AND n.segment = i.location) END AS node_name \
     FROM ip_addresses i LEFT JOIN ip_assignments a ON a.address = i.address";

#[derive(Debug, Default, Deserialize)]
pub struct IpInput {
    pub address: Option<String>,
    pub usage: Option<String>,
    pub note: Option<String>,
    pub bind_address: Option<String>,
    /// Info: (20261219 - Luphia) `edge`（預設）或節點的網段群組（ADR 0042）；只在登記時使用
    pub location: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AssignInput {
    /// Info: (20261219 - Luphia) `app`｜`environment`｜`domain`
    pub kind: String,
    /// Info: (20261219 - Luphia) App ID、環境子網域 ID 或主機名稱
    pub target: String,
    /// Info: (20261219 - Luphia) 直連 IP：環境的出站流量也用這個 IP（ADR 0042）
    #[serde(default)]
    pub egress: bool,
}

/// Info: (20261219 - Luphia) 正規化位址文字（`::ffff:1.2.3.4` 還原為 IPv4）；拒絕不能對外使用的位址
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

/// Info: (20261219 - Luphia) `GET /api/admin/ips`
pub async fn list(s: &AppState, me: &CurrentUser) -> ApiResult<Vec<IpAddress>> {
    me.require_admin()?;
    Ok(sqlx::query_as(&format!("{SELECT} ORDER BY i.usage DESC, i.created_at, i.address"))
        .fetch_all(&s.db)
        .await?)
}

/// Info: (20261219 - Luphia) `POST /api/admin/ips`（FR-OPS-16）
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
    let location = input
        .location
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .unwrap_or("edge")
        .to_string();
    if location != "edge" {
        // Info: (20261219 - Luphia) FR-OPS-19：Runner 直連的 IP
        let nodes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE segment = ?")
            .bind(&location)
            .fetch_one(&s.db)
            .await?;
        if nodes == 0 {
            return Err(bad("沒有節點屬於這個網段群組，請先在「Runner 節點」頁設定節點的群組。"));
        }
        if !ip.is_ipv4() {
            return Err(bad("Runner 直連的 IP 只支援 IPv4。"));
        }
        // Info: (20261229 - Luphia) FR-OPS-46 外部 EIP 與既有 ENI 私址分開保存。
        if let Some(b) = &bind {
            if !matches!(ip, IpAddr::V4(v) if !v.is_private() && !v.is_link_local() && !v.is_broadcast())
                || !b.parse::<std::net::Ipv4Addr>().is_ok_and(|v| v.is_private())
            {
                return Err(bad("AWS EIP 需要外部 IPv4 與 ENI 的私有 IPv4。"));
            }
        }
        if usage != "dedicated" {
            return Err(bad("Runner 直連的 IP 只能是專屬 IP。"));
        }
    }
    sqlx::query(
        "INSERT INTO ip_addresses (address, location, bind_address, usage, note, created_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&address)
    .bind(&location)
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

/// Info: (20261219 - Luphia) `PUT /api/admin/ips/{address}`：改用途或備註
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
        if usage == "shared" && cur.direct() {
            return Err(bad("Runner 直連的 IP 只能是專屬 IP。"));
        }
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

/// Info: (20261219 - Luphia) FR-OPS-16：至少保留一個共用 IP（`except` 是即將移除或改為專屬的那一個）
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

/// Info: (20261219 - Luphia) `DELETE /api/admin/ips/{address}`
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

/// Info: (20261219 - Luphia) `PUT /api/admin/ips/{address}/assignment`（FR-OPS-17）：`None` 為收回
pub async fn assign(s: &AppState, me: &CurrentUser, address: &str, input: Option<AssignInput>) -> ApiResult<IpAddress> {
    me.require_admin()?;
    let cur = get(s, &key(address)).await?;
    // Info: (20261219 - Luphia) 原本的對象有 Cloudflare 記錄時先刪除；刪不掉就不變更（ADR 0037 §5）。對象沒變時不動記錄
    let same = input.as_ref().is_some_and(|a| {
        cur.target_kind.as_deref() == Some(a.kind.as_str()) && cur.target.as_deref() == Some(a.target.trim().to_ascii_lowercase().as_str())
    });
    // Info: (20261229 - Luphia) FR-OPS-46 拒絕無效改派時，保留原本的轉發與 DNS。
    let clear_previous = || async {
        remove_dns(s, me, &cur).await?;
        sqlx::query("DELETE FROM ip_forwards WHERE address = ?")
            .bind(&cur.address)
            .execute(&s.db)
            .await?;
        Ok::<(), ApiError>(())
    };
    let Some(a) = input else {
        clear_previous().await?;
        sqlx::query("DELETE FROM ip_assignments WHERE address = ?")
            .bind(&cur.address)
            .execute(&s.db)
            .await?;
        if cur.direct() {
            sqlx::query("UPDATE ip_addresses SET status = 'pending', error = NULL WHERE address = ?")
                .bind(&cur.address)
                .execute(&s.db)
                .await?;
        }
        s.routes.reload(&s.db).await?;
        push_nodes(s).await;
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
    if cur.direct() {
        // Info: (20261219 - Luphia) FR-OPS-19：直連 IP 只給 production 環境，而且環境要在這個群組的節點上
        if cur.bind_address.is_some() && a.egress {
            return Err(bad("AWS EIP 的出站由 AWS 處理。"));
        }
        if a.kind != "environment" {
            return Err(bad("Runner 直連的 IP 只能分配給專案的 production 環境。"));
        }
        let segment: Option<Option<String>> = sqlx::query_scalar(
            "SELECT n.segment FROM environments e JOIN nodes n ON n.id = e.node WHERE e.subdomain = ? AND e.kind = 'production'",
        )
        .bind(&target)
        .fetch_optional(&s.db)
        .await?;
        match segment {
            None => return Err(bad("找不到這個 production 環境。")),
            Some(g) if g.as_deref() != Some(cur.location.as_str()) => {
                return Err(conflict(format!(
                    "這個環境目前不在網段群組「{}」的節點上。請先把環境搬到這個群組的節點，再分配這個 IP。",
                    cur.location
                )))
            }
            Some(_) => {}
        }
    } else if a.egress {
        return Err(bad("只有 Runner 直連的 IP 可以作為出站 IP。"));
    }
    let exists: i64 = match a.kind.as_str() {
        "app" => sqlx::query_scalar("SELECT COUNT(*) FROM apps WHERE id = ?"),
        // Info: (20261219 - Luphia) 只有專案或維運者開出的 production 環境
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
    if !same {
        clear_previous().await?;
    }
    sqlx::query(
        "INSERT INTO ip_assignments (address, target_kind, target, egress, assigned_by, assigned_at) VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(address) DO UPDATE SET target_kind = excluded.target_kind, target = excluded.target, egress = excluded.egress, \
         assigned_by = excluded.assigned_by, assigned_at = excluded.assigned_at",
    )
    .bind(&cur.address)
    .bind(&a.kind)
    .bind(&target)
    .bind(a.egress)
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
    push_nodes(s).await;
    get(s, &cur.address).await
}

fn record_kind(address: &str) -> &'static str {
    if address.contains(':') {
        "AAAA"
    } else {
        "A"
    }
}

/// Info: (20261219 - Luphia) 這個分配要管理的 Cloudflare 記錄：（主機名稱, 網域池）。
/// Info: (20261219 - Luphia) 只有分配給環境、而且環境的平臺子網域屬於設有 Cloudflare 權杖的網域池時才有
async fn dns_target(s: &AppState, ip: &IpAddress) -> ApiResult<Option<(String, String)>> {
    // Info: (20261219 - Luphia) 直連 IP 不改 DNS：HTTP／HTTPS 仍經 Edge（ADR 0042）
    if ip.target_kind.as_deref() != Some("environment") || ip.direct() {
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

/// Info: (20261219 - Luphia) FR-OPS-17：為取得專屬 IP 的平臺子網域建立 A／AAAA 記錄（覆蓋 wildcard）。
/// Info: (20261219 - Luphia) IP 檢查通過才建立；失敗只記錄狀態，不影響分配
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

/// Info: (20261219 - Luphia) 收回或改派前刪除記錄。記錄留著而 IP 已不服務這個網域，網站會變成 404，所以刪不掉就回報錯誤、不變更分配；
/// Info: (20261219 - Luphia) 記錄已經不存在視為成功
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

/// Info: (20261219 - Luphia) 分配給這個系統服務的專屬 IP 在主機上綁定的位址（FR-OPS-17）：部署時主機 port 只綁在這些位址
pub async fn bind_addresses(db: &caloud_core::db::Db, app_id: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(i.bind_address, i.address) FROM ip_addresses i JOIN ip_assignments a ON a.address = i.address \
         WHERE i.location = 'edge' AND a.target_kind = 'app' AND a.target = ? ORDER BY i.address",
    )
    .bind(app_id)
    .fetch_all(db)
    .await
}

/// Info: (20261219 - Luphia) `POST /api/admin/ips/{address}/check`：從平臺連到這個 IP 的 80 port，確認連線經轉接容器送達並帶著正確的目的位址；
/// Info: (20261219 - Luphia) 通過且分配給環境時一併建立 Cloudflare A／AAAA 記錄
pub async fn check(s: &AppState, me: &CurrentUser, address: &str) -> ApiResult<IpAddress> {
    me.require_admin()?;
    let cur = get(s, &key(address)).await?;
    if cur.direct() {
        // Info: (20261219 - Luphia) 直連 IP 的狀態由節點回報：重新送出清單，節點會再套用並回報
        push_nodes(s).await;
        return Ok(cur);
    }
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
    // Info: (20261219 - Luphia) 檢查通過後補建（或重試）Cloudflare 記錄
    sync_dns(s, me, &get(s, &cur.address).await?).await?;
    get(s, &cur.address).await
}

// Info: (20261219 - Luphia) ───────────────────────── TCP port 轉發（FR-OPS-18，ADR 0041） ─────────────────────────

/// Info: (20261219 - Luphia) 每個專屬 IP 的轉發筆數上限
pub const MAX_FORWARDS: i64 = 32;

#[derive(Debug, Deserialize)]
pub struct ForwardInput {
    pub service: String,
    pub target_port: u32,
    #[serde(default)]
    pub proxy_protocol: bool,
    /// Info: (20261219 - Luphia) `tcp`（預設）或 `udp`（只限直連 IP，ADR 0042）
    pub protocol: Option<String>,
}

fn check_protocol(p: Option<&str>) -> ApiResult<&str> {
    match p.unwrap_or("tcp") {
        p @ ("tcp" | "udp") => Ok(p),
        _ => Err(bad("protocol 需為 tcp 或 udp。")),
    }
}

/// Info: (20261219 - Luphia) 分配對象的 service 名稱（compose 檔的 `services`）；沒有分配或分配給單一網域時為空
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
    let rows: Vec<(String, i64, String, i64, bool)> = sqlx::query_as(
        "SELECT protocol, port, service, target_port, proxy_protocol FROM ip_forwards WHERE address = ? ORDER BY port, protocol",
    )
    .bind(&ip.address)
    .fetch_all(&s.db)
    .await?;
    let listen: Option<IpAddr> = ip.bind_address.as_deref().unwrap_or(&ip.address).parse().ok();
    let forwards: Vec<Value> = rows
        .into_iter()
        .map(|(protocol, port, service, target_port, proxy_protocol)| {
            // Info: (20261219 - Luphia) 直連 IP 沒有轉接容器的回報，以 IP 的狀態為準
            let listening = listen
                .filter(|_| !ip.direct())
                .zip(u16::try_from(port).ok())
                .and_then(|(ip, p)| s.routes.forward_listening(std::net::SocketAddr::new(ip.to_canonical(), p)));
            json!({ "protocol": protocol, "port": port, "service": service, "target_port": target_port, "proxy_protocol": proxy_protocol, "listening": listening })
        })
        .collect();
    Ok(json!({ "forwards": forwards, "services": target_services(s, ip).await? }))
}

/// Info: (20261219 - Luphia) `GET /api/admin/ips/{address}/forwards`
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

/// Info: (20261219 - Luphia) `PUT /api/admin/ips/{address}/forwards/{port}`：新增或更新一筆轉發
pub async fn set_forward(s: &AppState, me: &CurrentUser, address: &str, port: u32, input: ForwardInput) -> ApiResult<Value> {
    me.require_admin()?;
    let cur = get(s, &key(address)).await?;
    if cur.usage != "dedicated" || !matches!(cur.target_kind.as_deref(), Some("app" | "environment")) {
        return Err(bad("只有已分配給系統服務或 production 環境的專屬 IP 可以設定 port 轉發。"));
    }
    let port = check_port(port, "對外 port ")?;
    let target_port = check_port(input.target_port, "服務的 port ")?;
    let protocol = check_protocol(input.protocol.as_deref())?;
    if cur.direct() {
        if cur.bind_address.is_some() && (protocol != "udp" || port != 4720 || target_port != 4720) {
            return Err(bad("AWS EIP 僅允許 UDP 4720 轉至服務的 UDP 4720。"));
        }
        if port == 25 {
            return Err(bad("不可轉發 25 port。"));
        }
        if input.proxy_protocol {
            return Err(bad("Runner 直連的 IP 不需要 PROXY protocol：服務直接看得到訪客的 IP。"));
        }
    } else if protocol != "tcp" {
        return Err(bad("Edge 上的 IP 只能轉發 TCP；UDP 需要 Runner 直連的 IP。"));
    } else if matches!(port, 25 | 80 | 443) || s.cfg.reserved_ports().contains(&port) {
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
        "SELECT (SELECT COUNT(*) FROM ip_forwards WHERE address = ?1), (SELECT COUNT(*) FROM ip_forwards WHERE address = ?1 AND port = ?2 AND protocol = ?3)",
    )
    .bind(&cur.address)
    .bind(port)
    .bind(protocol)
    .fetch_one(&s.db)
    .await?;
    if exists == 0 && count >= MAX_FORWARDS {
        return Err(conflict(format!("每個 IP 最多 {MAX_FORWARDS} 筆轉發。")));
    }
    sqlx::query(
        "INSERT INTO ip_forwards (address, protocol, port, service, target_port, proxy_protocol, created_by, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(address, protocol, port) DO UPDATE SET service = excluded.service, target_port = excluded.target_port, proxy_protocol = excluded.proxy_protocol",
    )
    .bind(&cur.address)
    .bind(protocol)
    .bind(port)
    .bind(&service)
    .bind(target_port)
    .bind(input.proxy_protocol)
    .bind(&me.0.account)
    .bind(now())
    .execute(&s.db)
    .await?;
    s.routes.reload(&s.db).await?;
    push_nodes(s).await;
    let detail = format!(
        "{protocol} {port} → {service}:{target_port}{}",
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

/// Info: (20261219 - Luphia) `DELETE /api/admin/ips/{address}/forwards/{port}`
pub async fn delete_forward(s: &AppState, me: &CurrentUser, address: &str, port: u32, protocol: Option<&str>) -> ApiResult<Value> {
    me.require_admin()?;
    let cur = get(s, &key(address)).await?;
    let protocol = check_protocol(protocol)?;
    let done = sqlx::query("DELETE FROM ip_forwards WHERE address = ? AND port = ? AND protocol = ?")
        .bind(&cur.address)
        .bind(port)
        .bind(protocol)
        .execute(&s.db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    s.routes.reload(&s.db).await?;
    push_nodes(s).await;
    audit(
        &s.db,
        Some(&me.0.account),
        "ip_forward_delete",
        Some(&cur.address),
        me.audit_detail(Some(&format!("{protocol} {port}"))).as_deref(),
    )
    .await;
    forwards_view(s, &cur).await
}

// Info: (20261219 - Luphia) ───────────────────────── Runner 直連（FR-OPS-19，ADR 0042） ─────────────────────────

/// Info: (20261219 - Luphia) 某個環境的直連 IP 所在的網段群組；有值時環境只能排在這個群組的節點
pub(crate) async fn segment_for_env(s: &AppState, env_subdomain: &str) -> ApiResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT i.location FROM ip_addresses i JOIN ip_assignments a ON a.address = i.address \
         WHERE i.location != 'edge' AND a.target_kind = 'environment' AND a.target = ? ORDER BY i.address LIMIT 1",
    )
    .bind(env_subdomain)
    .fetch_optional(&s.db)
    .await?)
}

/// Info: (20261219 - Luphia) 這個節點應該有的直連 IP：分配給節點上的環境、而且節點在該 IP 的網段群組
async fn node_ips(s: &AppState, node: &str) -> ApiResult<Vec<caloud_core::agent::NodeIp>> {
    use caloud_core::agent::{IpPort, NodeIp};
    #[derive(sqlx::FromRow)]
    struct Row {
        address: String,
        bind_address: Option<String>,
        env: String,
        egress: bool,
        subnet_index: i64,
        services: String,
        status: String,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT i.address, i.bind_address, e.subdomain AS env, a.egress, e.subnet_index, e.services, e.status \
         FROM ip_addresses i JOIN ip_assignments a ON a.address = i.address AND a.target_kind = 'environment' \
         JOIN environments e ON e.subdomain = a.target JOIN nodes n ON n.id = e.node \
         WHERE i.location != 'edge' AND n.segment = i.location AND e.node = ? ORDER BY i.address",
    )
    .bind(node)
    .fetch_all(&s.db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let services: Vec<Value> = serde_json::from_str(&r.services).unwrap_or_default();
        let forwards: Vec<(String, i64, String, i64)> =
            sqlx::query_as("SELECT protocol, port, service, target_port FROM ip_forwards WHERE address = ? ORDER BY port, protocol")
                .bind(&r.address)
                .fetch_all(&s.db)
                .await?;
        // Info: (20261219 - Luphia) 環境不在執行中時沒有服務 IP：位址照樣掛著，port 先不開
        let ports = forwards
            .into_iter()
            .filter(|_| r.status == "running")
            .filter_map(|(protocol, port, service, target_port)| {
                let ip = services.iter().find(|x| x["name"] == service.as_str())?["ip"].as_str()?;
                Some(IpPort {
                    protocol,
                    port: u16::try_from(port).ok()?,
                    target_ip: ip.to_string(),
                    target_port: u16::try_from(target_port).ok()?,
                })
            })
            .collect();
        let subnet = u16::try_from(r.subnet_index)
            .ok()
            .and_then(caloud_orchestrator::sandbox::EnvNet::new)
            .map(|n| n.subnet());
        out.push(NodeIp {
            address: r.address,
            bind_address: r.bind_address,
            env_id: r.env,
            egress_subnet: subnet.filter(|_| r.egress),
            ports,
        });
    }
    Ok(out)
}

/// Info: (20261219 - Luphia) 把清單送給一個節點（節點沒有網段群組或不在線時不送）
pub(crate) async fn push_node(s: &AppState, node: &str) -> ApiResult<()> {
    let segment: Option<Option<String>> = sqlx::query_scalar("SELECT segment FROM nodes WHERE id = ?")
        .bind(node)
        .fetch_optional(&s.db)
        .await?;
    if segment.flatten().is_none() || !s.agents.is_connected(node) {
        return Ok(());
    }
    // Info: (20261219 - Luphia) 失聯多久要自行釋放：與自動搬移的門檻相同（ADR 0042 §5）
    let threshold: i64 = sqlx::query_scalar("SELECT threshold_secs FROM failover_settings WHERE id = 1")
        .fetch_optional(&s.db)
        .await?
        .unwrap_or(300);
    use caloud_core::agent::ServerMsg;
    let ips = node_ips(s, node).await?;
    let release_after_secs = threshold.max(60) as u64;
    let message = if ips.iter().any(|ip| ip.bind_address.is_some()) {
        ServerMsg::MappedIps { release_after_secs, ips }
    } else {
        ServerMsg::Ips { release_after_secs, ips }
    };
    s.agents.send(node, message);
    Ok(())
}

/// Info: (20261219 - Luphia) 把清單送給所有有網段群組的節點；失敗只記錄
pub(crate) async fn push_nodes(s: &AppState) {
    let nodes: Vec<String> = match sqlx::query_scalar("SELECT id FROM nodes WHERE segment IS NOT NULL")
        .fetch_all(&s.db)
        .await
    {
        Ok(n) => n,
        Err(e) => return tracing::warn!(error = %e, "dedicated IP push failed"),
    };
    for n in nodes {
        if let Err(e) = push_node(s, &n).await {
            tracing::warn!(node = %n, error = ?e, "dedicated IP push failed");
        }
    }
}

/// Info: (20261227 - Luphia) FR-OPS-19 僅更新當下仍由回報節點負責的 IP，收回後的舊回報不得覆蓋 pending。
pub(crate) async fn on_status(s: &AppState, node: &str, reports: Vec<caloud_core::agent::IpReport>) -> ApiResult<()> {
    for r in reports {
        let error = r.error.map(|e| e.chars().take(300).collect::<String>());
        sqlx::query(
            "UPDATE ip_addresses SET status = ?, error = ?, checked_at = ? \
             WHERE address = ? AND location != 'edge' AND EXISTS ( \
             SELECT 1 FROM ip_assignments a JOIN environments e ON e.subdomain = a.target JOIN nodes n ON n.id = e.node \
             WHERE a.address = ip_addresses.address AND a.target_kind = 'environment' \
             AND n.segment = ip_addresses.location AND e.node = ?)",
        )
        .bind(if r.ok { "ready" } else { "unreachable" })
        .bind(if r.ok { None } else { error })
        .bind(now())
        .bind(key(&r.address))
        .bind(node)
        .execute(&s.db)
        .await?;
    }
    Ok(())
}

/// Info: (20261219 - Luphia) `PUT /api/admin/nodes/{id}/segment`：設定節點的網段群組；`None` 清除
pub async fn set_node_segment(s: &AppState, me: &CurrentUser, node: &str, segment: Option<String>) -> ApiResult<()> {
    me.require_admin()?;
    let segment = segment.map(|g| g.trim().to_ascii_lowercase()).filter(|g| !g.is_empty());
    if let Some(g) = &segment {
        let ok = g.len() <= 32
            && g != "edge"
            && !g.starts_with('-')
            && !g.ends_with('-')
            && g.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !ok {
            return Err(bad("群組名稱需為 1–32 字元的小寫英數與「-」，不可用 edge。"));
        }
    }
    let cur: Option<Option<String>> = sqlx::query_scalar("SELECT segment FROM nodes WHERE id = ? AND owner IS NULL")
        .bind(node)
        .fetch_optional(&s.db)
        .await?;
    let cur = cur.ok_or(ApiError::NotFound)?;
    if cur == segment {
        return Ok(());
    }
    if !node_ips(s, node).await?.is_empty() {
        return Err(conflict("這個節點上的環境正在使用這個群組的專屬 IP，請先收回再改群組。"));
    }
    sqlx::query("UPDATE nodes SET segment = ? WHERE id = ?")
        .bind(&segment)
        .bind(node)
        .execute(&s.db)
        .await?;
    audit(
        &s.db,
        Some(&me.0.account),
        "node_segment",
        Some(node),
        me.audit_detail(segment.as_deref()).as_deref(),
    )
    .await;
    push_nodes(s).await;
    Ok(())
}

/// Info: (20261219 - Luphia) 某個環境可以讓網域指向的位址：有專屬 IP 用專屬的，否則用共用 IP。
/// Info: (20261219 - Luphia) 只回傳檢查通過（`ready`）的位址：還沒確認連得到 Edge 的 IP 不能拿去請用戶設定 DNS。
/// Info: (20261219 - Luphia) 沒有可用的位址時回傳空清單，呼叫端退回解析環境的平臺子網域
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

/// Info: (20261219 - Luphia) 專案看得到自己 production 環境的專屬 IP（FR-OPS-17）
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

    // Info: (20261219 - Luphia) FR-OPS-16：位址正規化，拒絕不能對外使用的位址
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
