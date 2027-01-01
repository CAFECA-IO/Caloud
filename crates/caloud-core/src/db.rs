use crate::model::{Role, Route, User};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::SqlitePool;
use std::path::Path;
use std::str::FromStr;

pub type Db = SqlitePool;

// Info: (20261229 - Luphia) FR-OPS-44
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpMode {
    Default,
    Private,
    Ready,
}

impl HttpMode {
    pub fn parse(yaml: &str) -> Option<Self> {
        let mut doc: serde_yaml::Value = serde_yaml::from_str(yaml).ok()?;
        doc.apply_merge().ok()?;
        Self::from_doc(&doc)
    }

    pub fn from_doc(doc: &serde_yaml::Value) -> Option<Self> {
        match doc.get("x-caloud-http") {
            None => Some(Self::Default),
            Some(_) if doc.get("x-caloud-tpm")?.as_str()? != "required" => None,
            Some(v) => match v.as_str()? {
                "private" => Some(Self::Private),
                "ready" => Some(Self::Ready),
                _ => None,
            },
        }
    }

    fn published(yaml: &str) -> bool {
        matches!(Self::parse(yaml), Some(Self::Default | Self::Ready))
    }
}

#[test]
fn tpm_route_visibility() {
    assert!(!HttpMode::published("x-caloud-tpm: required\nx-caloud-http: private"));
    assert!(!HttpMode::published("x-caloud-http: ready"));
    assert!(HttpMode::published("x-caloud-tpm: required\nx-caloud-http: ready"));
    assert!(HttpMode::published("services: {}"));
}

pub async fn connect(data_dir: &Path) -> anyhow::Result<Db> {
    tokio::fs::create_dir_all(data_dir).await?;
    let url = format!("sqlite://{}", data_dir.join("caloud.db").display());
    let opts = SqliteConnectOptions::from_str(&url)?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new().max_connections(8).connect_with(opts).await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    backfill_pins(&pool).await?;
    Ok(pool)
}

// Info: (20270101 - Luphia) FR-OPS-51 Only backfill legacy rows. Never evict an existing workload.
async fn backfill_pins(pool: &Db) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    let rows: Vec<(String, String)> = sqlx::query_as("SELECT subdomain,compose FROM environments WHERE pinned_tpm IS NULL")
        .fetch_all(&mut *tx)
        .await?;
    for (id, compose) in rows {
        let pinned = serde_yaml::from_str::<serde_yaml::Value>(&compose)
            .and_then(|mut doc| {
                doc.apply_merge()?;
                Ok(doc.get("x-caloud-runner").is_some())
            })
            .unwrap_or(true);
        sqlx::query("UPDATE environments SET pinned_tpm=? WHERE subdomain=? AND pinned_tpm IS NULL")
            .bind(pinned)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Info: (20261219 - Luphia) FR-AUTH-03／04：登入成功後建立或更新使用者（ADR 0004）。
///
/// Info: (20261219 - Luphia) **第一位登入者即為 super admin**：角色在單一 INSERT 陳述式內以子查詢決定，
/// Info: (20261219 - Luphia) SQLite 一次只允許一個寫入者，因此兩人同時登入也只會有一位拿到 super_admin。
pub async fn upsert_login(db: &Db, account: &str, handle: Option<&str>, default_role: Role) -> anyhow::Result<User> {
    let now = crate::now();
    let user: User = sqlx::query_as(
        "INSERT INTO users (account, handle, role, created_at, last_login)
         VALUES (?1, ?2, CASE WHEN (SELECT COUNT(*) FROM users) = 0 THEN 'super_admin' ELSE ?3 END, ?4, ?4)
         ON CONFLICT(account) DO UPDATE SET last_login = excluded.last_login,
                                            handle = COALESCE(excluded.handle, users.handle)
         RETURNING *",
    )
    .bind(account)
    .bind(handle)
    .bind(default_role.as_str())
    .bind(now)
    .fetch_one(db)
    .await?;
    if user.role == Role::SuperAdmin.as_str() && user.created_at == now && user.last_login == now {
        tracing::warn!(%account, "first login: granted super_admin");
    }
    Ok(user)
}

/// Info: (20261219 - Luphia) 目前所有可用路由（已驗證網域 + 綁定到 running 的 App）
pub async fn load_routes(db: &Db) -> anyhow::Result<Vec<Route>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        hostname: String,
        app_id: String,
        service: String,
        port: i64,
        tls_mode: String,
        tls_port: Option<i64>,
        target_host: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT d.hostname, d.app_id, d.service, d.port, d.tls_mode, d.tls_port, d.target_host FROM domains d
         JOIN apps a ON a.id = d.app_id
         WHERE d.scope = 'system' AND d.verified = 1 AND a.status = 'running' AND d.service IS NOT NULL AND d.port IS NOT NULL",
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            // Info: (20261219 - Luphia) FR-DOM-10：host 網路 service 以主機轉發；其餘使用 edge 網路 alias
            let host = r.target_host.unwrap_or_else(|| crate::model_upstream_host(&r.app_id, &r.service));
            Route {
                upstream: format!("http://{host}:{}", r.port),
                passthrough: (r.tls_mode == "passthrough")
                    .then(|| r.tls_port.map(|p| format!("{host}:{p}")))
                    .flatten(),
                hostname: r.hostname,
                // Info: (20261219 - Luphia) 單機 App 直接在控制面主機上
                node: None,
                commit: None,
                paused: false,
                sleeping: false,
                moving: false,
                moving_progress: None,
            }
        })
        .chain(load_env_routes(db).await?)
        .chain(load_user_routes(db).await?)
        .collect())
}

/// Info: (20261219 - Luphia) FR-DOM-14：用戶主機名稱 → 專案環境的服務（ADR 0038）。
///
/// Info: (20261219 - Luphia) 條件：托管網域已驗證、擁有者未停用、不在封鎖清單、環境在運作（或暫停、休眠）且服務有固定 IP。
async fn load_user_routes(db: &Db) -> anyhow::Result<Vec<Route>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        hostname: String,
        service: Option<String>,
        port: Option<i64>,
        tls_mode: String,
        tls_port: Option<i64>,
        public_service: String,
        compose: String,
        public_ip: Option<String>,
        public_port: i64,
        services: String,
        node: String,
        commit: Option<String>,
        status: String,
        moving: bool,
        moving_progress: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT d.hostname, d.service, d.port, d.tls_mode, d.tls_port, e.public_service, e.compose, e.public_ip, e.public_port, e.services, e.node, \
                CASE WHEN p.commit_header = 1 THEN e.running_commit END AS \"commit\", e.status, \
                (e.moving = 1 AND e.status = 'deploying') AS moving, e.moving_progress \
         FROM domains d \
         JOIN domains r ON r.hostname = COALESCE(d.parent, d.hostname) \
         JOIN users u ON u.account = d.owner \
         JOIN environments e ON e.subdomain = d.env_subdomain \
         LEFT JOIN projects p ON p.id = e.project \
         WHERE d.scope = 'user' AND r.verified = 1 AND u.role != 'disabled' \
           AND ((e.status IN ('running', 'paused', 'resuming', 'sleeping', 'waking') AND e.public_ip IS NOT NULL) \
                OR (e.moving = 1 AND e.status = 'deploying')) \
           AND NOT EXISTS (SELECT 1 FROM blocked_hosts b WHERE b.hostname = d.hostname OR b.hostname = r.hostname)",
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|r| HttpMode::published(&r.compose))
        .filter_map(|r| {
            // Info: (20261219 - Luphia) ADR 0039：搬移中還沒有服務 IP，只保留路由讓 Edge 回 503
            let ip = match r.service.as_deref() {
                _ if r.moving => String::new(),
                Some(svc) if svc != r.public_service => service_ip(&r.services, svc)?,
                _ => r.public_ip?,
            };
            let port = r.port.unwrap_or(r.public_port);
            Some(Route {
                hostname: r.hostname,
                upstream: format!("http://{ip}:{port}"),
                passthrough: (r.tls_mode == "passthrough")
                    .then(|| r.tls_port.map(|p| format!("{ip}:{p}")))
                    .flatten(),
                node: Some(r.node),
                commit: r.commit.map(|c| c.chars().take(7).collect()),
                paused: matches!(r.status.as_str(), "paused" | "resuming"),
                sleeping: matches!(r.status.as_str(), "sleeping" | "waking"),
                moving: r.moving,
                moving_progress: progress(r.moving, r.moving_progress.as_deref()),
            })
        })
        .collect())
}

/// Info: (20261219 - Luphia) 遷移中才帶進度（FR-OPS-24）；格式錯誤視為沒有估計時間
fn progress(moving: bool, json: Option<&str>) -> Option<crate::model::MoveProgress> {
    json.filter(|_| moving).and_then(|j| serde_json::from_str(j).ok())
}

/// Info: (20261219 - Luphia) `environments.services`（`[{name, ip}]`）中某個服務的固定 IP
fn service_ip(services: &str, name: &str) -> Option<String> {
    let list: Vec<serde_json::Value> = serde_json::from_str(services).ok()?;
    list.iter()
        .find(|x| x["name"].as_str() == Some(name))
        .and_then(|x| x["ip"].as_str())
        .filter(|ip| !ip.is_empty())
        .map(str::to_string)
}

/// Info: (20261219 - Luphia) FR-OPS-13：running 的平臺環境經所在節點的通道轉發到對外服務的固定 IP（ADR 0015）
async fn load_env_routes(db: &Db) -> anyhow::Result<Vec<Route>> {
    // Info: (20261219 - Luphia) ADR 0023：專案環境帶執行中的 commit（專案可關閉）
    // Info: (20261219 - Luphia) ADR 0026：暫停中的環境保留路由（憑證續期），Edge 回 503
    // Info: (20261219 - Luphia) ADR 0032：休眠中的 staging 也保留路由，Edge 先喚醒
    // Info: (20261219 - Luphia) ADR 0039：搬移中（moving 且 deploying）還沒有服務 IP，保留路由讓 Edge 回 503
    #[derive(sqlx::FromRow)]
    struct Row {
        hostname: String,
        compose: String,
        public_ip: Option<String>,
        public_port: i64,
        node: String,
        commit: Option<String>,
        status: String,
        moving: bool,
        moving_progress: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT e.hostname, e.compose, e.public_ip, e.public_port, e.node, CASE WHEN p.commit_header = 1 THEN e.running_commit END AS \"commit\", e.status, \
                (e.moving = 1 AND e.status = 'deploying') AS moving, e.moving_progress \
         FROM environments e LEFT JOIN projects p ON p.id = e.project \
         WHERE (e.status IN ('running', 'paused', 'resuming', 'sleeping', 'waking') AND e.public_ip IS NOT NULL) \
            OR (e.moving = 1 AND e.status = 'deploying')",
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|r| HttpMode::published(&r.compose))
        .map(|r| Route {
            hostname: r.hostname,
            upstream: format!("http://{}:{}", r.public_ip.unwrap_or_default(), r.public_port),
            passthrough: None,
            node: Some(r.node),
            commit: r.commit.map(|c| c.chars().take(7).collect()),
            paused: matches!(r.status.as_str(), "paused" | "resuming"),
            sleeping: matches!(r.status.as_str(), "sleeping" | "waking"),
            moving: r.moving,
            moving_progress: progress(r.moving, r.moving_progress.as_deref()),
        })
        .collect())
}

/// Info: (20261219 - Luphia) FR-OPS-18：每個專屬 IP 只服務哪些主機名稱（ADR 0037）。
///
/// Info: (20261219 - Luphia) 分配對象為系統服務 → 綁到該 App 的已驗證網域；環境 → 平臺子網域與指到它的用戶主機名稱；單一網域 → 該主機名稱。
/// Info: (20261219 - Luphia) 還沒分配的專屬 IP 回傳空清單（不服務任何網域）。
pub async fn load_ip_rules(db: &Db) -> anyhow::Result<Vec<(String, Vec<String>)>> {
    let ips: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT i.address, a.target_kind, a.target FROM ip_addresses i LEFT JOIN ip_assignments a ON a.address = i.address \
         WHERE i.usage = 'dedicated' AND i.location = 'edge'",
    )
    .fetch_all(db)
    .await?;
    let mut out = Vec::with_capacity(ips.len());
    for (address, kind, target) in ips {
        let hosts: Vec<String> = match (kind.as_deref(), target) {
            (Some("app"), Some(t)) => {
                sqlx::query_scalar(
                    "SELECT hostname FROM domains WHERE scope = 'system' AND app_id = ? AND verified = 1 ORDER BY created_at, hostname",
                )
                .bind(t)
                .fetch_all(db)
                .await?
            }
            (Some("environment"), Some(t)) => {
                sqlx::query_scalar(
                    "SELECT hostname FROM (SELECT hostname, 0 AS o FROM environments WHERE subdomain = ?1 \
                     UNION ALL SELECT hostname, 1 FROM domains WHERE scope = 'user' AND env_subdomain = ?1) ORDER BY o, hostname",
                )
                .bind(t)
                .fetch_all(db)
                .await?
            }
            (Some("domain"), Some(t)) => vec![t],
            _ => Vec::new(),
        };
        out.push((address, hosts));
    }
    Ok(out)
}

/// Info: (20261219 - Luphia) FR-OPS-18：專屬 IP 的 TCP port 轉發表（ADR 0041）。
///
/// Info: (20261219 - Luphia) 目標依分配對象決定：環境 → 服務在環境網段的固定 IP，經所在節點的通道；系統服務 → Docker 網路別名。
/// Info: (20261219 - Luphia) 環境不在執行中或找不到服務時 `target` 為 None：位址照樣監聽，連線進來直接關閉。
pub async fn load_ip_forwards(db: &Db) -> anyhow::Result<Vec<crate::model::IpForward>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        listen: String,
        port: i64,
        service: String,
        target_port: i64,
        proxy_protocol: bool,
        target_kind: String,
        target: String,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT COALESCE(i.bind_address, i.address) AS listen, f.port, f.service, f.target_port, f.proxy_protocol, a.target_kind, a.target \
         FROM ip_forwards f JOIN ip_addresses i ON i.address = f.address JOIN ip_assignments a ON a.address = f.address \
         WHERE i.usage = 'dedicated' AND i.location = 'edge' AND f.protocol = 'tcp' AND a.target_kind IN ('app', 'environment')",
    )
    .fetch_all(db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let (Ok(ip), Ok(port)) = (r.listen.parse::<std::net::IpAddr>(), u16::try_from(r.port)) else {
            continue;
        };
        let (target, node) = if r.target_kind == "app" {
            (
                Some(format!("{}:{}", crate::model_upstream_host(&r.target, &r.service), r.target_port)),
                None,
            )
        } else {
            let env: Option<(String, String)> =
                sqlx::query_as("SELECT node, services FROM environments WHERE subdomain = ? AND status = 'running'")
                    .bind(&r.target)
                    .fetch_optional(db)
                    .await?;
            match env {
                Some((node, services)) => {
                    let list: Vec<serde_json::Value> = serde_json::from_str(&services).unwrap_or_default();
                    let ip = list
                        .iter()
                        .find(|s| s["name"] == r.service.as_str())
                        .and_then(|s| s["ip"].as_str().map(str::to_string));
                    (ip.map(|ip| format!("{ip}:{}", r.target_port)), Some(node))
                }
                None => (None, None),
            }
        };
        out.push(crate::model::IpForward {
            listen: std::net::SocketAddr::new(ip.to_canonical(), port),
            target,
            node,
            proxy_protocol: r.proxy_protocol,
        });
    }
    Ok(out)
}

/// Info: (20261219 - Luphia) FR-AUD-01
pub async fn audit(db: &Db, account: Option<&str>, action: &str, target: Option<&str>, detail: Option<&str>) {
    let r = sqlx::query("INSERT INTO audit_log (account, action, target, detail, at) VALUES (?, ?, ?, ?, ?)")
        .bind(account)
        .bind(action)
        .bind(target)
        .bind(detail)
        .bind(crate::now())
        .execute(db)
        .await;
    if let Err(e) = r {
        tracing::error!(error = %e, "audit log write failed");
    }
}

/// Info: (20261219 - Luphia) FR-OPS-04：把超過 `OFFLINE_AFTER_SECS` 沒有心跳的 active 節點標為離線，回傳筆數。
/// Info: (20261219 - Luphia) 排空中的節點維持 `draining`，以免重連後又開始接工作。
pub async fn mark_offline_nodes(db: &Db, now: i64) -> sqlx::Result<u64> {
    let r = sqlx::query("UPDATE nodes SET status = 'offline' WHERE status = 'active' AND last_seen < ?")
        .bind(now - crate::agent::OFFLINE_AFTER_SECS)
        .execute(db)
        .await?;
    Ok(r.rows_affected())
}

/// Info: (20270101 - Luphia) FR-ENV-26 控制面重啟時仍保留待交接的原入口隔離。
pub async fn writer_holds(db: &Db) -> anyhow::Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT node, 'http://'||public_ip||':'||public_port FROM environments WHERE writer_hold IS NOT NULL AND public_ip IS NOT NULL",
    )
    .fetch_all(db)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-AUTH-03
    #[tokio::test]
    async fn first_login_becomes_super_admin() {
        let dir = std::env::temp_dir().join(format!("caloud-test-{}", uuid::Uuid::new_v4()));
        let db = connect(&dir).await.unwrap();
        let a = upsert_login(&db, "0xaaa", None, Role::Pending).await.unwrap();
        let b = upsert_login(&db, "0xbbb", Some("bob"), Role::Pending).await.unwrap();
        let a2 = upsert_login(&db, "0xaaa", Some("alice"), Role::Pending).await.unwrap();
        assert_eq!(a.role, "super_admin");
        assert_eq!(b.role, "pending");
        assert_eq!(a2.role, "super_admin");
        assert_eq!(a2.handle.as_deref(), Some("alice"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
#[cfg(test)]
mod pinned_tests;
