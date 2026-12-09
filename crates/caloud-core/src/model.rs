use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    SuperAdmin,
    Admin,
    Member,
    Pending,
    Disabled,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::SuperAdmin => "super_admin",
            Role::Admin => "admin",
            Role::Member => "member",
            Role::Pending => "pending",
            Role::Disabled => "disabled",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "super_admin" => Role::SuperAdmin,
            "admin" => Role::Admin,
            "member" => Role::Member,
            "pending" => Role::Pending,
            "disabled" => Role::Disabled,
            _ => return None,
        })
    }
    /// 可以部署 App、管理自己的網域
    pub fn can_deploy(&self) -> bool {
        matches!(self, Role::SuperAdmin | Role::Admin | Role::Member)
    }
    /// 可以管理使用者與所有資源
    pub fn is_admin(&self) -> bool {
        matches!(self, Role::SuperAdmin | Role::Admin)
    }
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct User {
    pub account: String,
    pub handle: Option<String>,
    pub role: String,
    pub created_at: i64,
    pub last_login: i64,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct App {
    pub id: String,
    pub name: String,
    pub owner: String,
    #[serde(skip_serializing)]
    pub compose_yaml: String,
    pub status: String,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// `compose`（上傳）或 `git`（FR-APP-13）
    pub source: String,
    pub git_url: Option<String>,
    pub git_ref: Option<String>,
    pub git_path: Option<String>,
    pub compose_file: Option<String>,
    /// JSON 陣列；None = 全部 service（FR-APP-15）
    #[serde(serialize_with = "ser_json_list")]
    pub services: Option<String>,
    /// `.env` 內容；對外只輸出變數名稱（FR-APP-14）
    #[serde(rename = "env_keys", serialize_with = "ser_env_keys")]
    pub env: Option<String>,
    pub privileged: bool,
}

impl App {
    pub fn service_list(&self) -> Option<Vec<String>> {
        self.services.as_deref().and_then(|s| serde_json::from_str(s).ok())
    }
}

/// `.env` 內容中的變數名稱（忽略註解與空行）
pub fn env_keys(env: &str) -> Vec<String> {
    env.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            l.split_once('=')
                .map(|(k, _)| k.trim().trim_start_matches("export ").trim().to_string())
        })
        .filter(|k| !k.is_empty())
        .collect()
}

fn ser_env_keys<S: serde::Serializer>(env: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
    env_keys(env.as_deref().unwrap_or_default()).serialize(s)
}

fn ser_json_list<S: serde::Serializer>(v: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
    let list: Option<Vec<String>> = v.as_deref().and_then(|x| serde_json::from_str(x).ok());
    list.serialize(s)
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Domain {
    pub hostname: String,
    pub owner: String,
    pub verify_token: String,
    pub verified: bool,
    pub app_id: Option<String>,
    pub service: Option<String>,
    pub port: Option<i64>,
    pub tls_status: String,
    pub created_at: i64,
    /// `none` 或 `passthrough`（FR-DOM-09）
    pub tls_mode: String,
    pub tls_port: Option<i64>,
    #[serde(skip_serializing)]
    pub target_host: Option<String>,
}

/// 反向代理使用的一條路由：hostname → upstream
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub hostname: String,
    /// HTTP 轉發目標，例：http://caloud-<app>-web:3000
    pub upstream: String,
    /// TLS 直通目標（FR-DOM-09），例：caloud-<app>-relay:443
    pub passthrough: Option<String>,
    /// 環境所在的 Runner 節點；有值時經該節點的通道轉發（FR-OPS-09）
    pub node: Option<String>,
    /// 專案環境的執行中 commit（前 7 碼）；Edge 以 `X-Caloud-Commit` 回應（ADR 0023）
    pub commit: Option<String>,
    /// 專案已暫停：Edge 回 503（ADR 0026）
    pub paused: bool,
    /// Staging 休眠中：Edge 先喚醒再轉發（ADR 0032）
    pub sleeping: bool,
    /// 節點離線、正在其他節點重建：Edge 回 503「服務搬移中」（ADR 0039）
    pub moving: bool,
}

/// 專屬 IP 的一筆 TCP port 轉發（FR-OPS-18，ADR 0041）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpForward {
    /// 轉接容器監聽的位址（主機上實際綁定的 IP）與 port
    pub listen: std::net::SocketAddr,
    /// 轉發目標 `host:port`；None 表示目前沒有可用的目標（環境不在執行中）
    pub target: Option<String>,
    /// 環境所在的 Runner 節點；有值時經該節點的通道
    pub node: Option<String>,
    /// 先對服務送出 PROXY protocol v2 標頭
    pub proxy_protocol: bool,
}

/// host 網路 service 的轉發目標（FR-DOM-10）
pub const HOST_GATEWAY: &str = "host.docker.internal";

/// 個人 API 權杖（不含雜湊）
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ApiToken {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_used_at: Option<i64>,
}

/// 平臺專案（FR-GH-04、FR-AN-10，docs/06 §3.7）
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Project {
    pub id: String,
    pub owner: String,
    pub name: String,
    pub repo_url: String,
    pub git_ref: Option<String>,
    pub branch: Option<String>,
    pub root: String,
    /// `analyzing` | `needs_review` | `confirmed` | `error`
    pub status: String,
    pub error: Option<String>,
    pub confirmed_analysis: Option<String>,
    /// 以 GitHub App 安裝匯入時的安裝 id 與儲存庫全名（ADR 0017）
    pub installation_id: Option<i64>,
    pub repo_full_name: Option<String>,
    /// 專案環境的回應帶 `X-Caloud-Commit`（ADR 0023）
    pub commit_header: bool,
    pub created_at: i64,
    pub updated_at: i64,
    /// 記憶體與 CPU 的合計上限；None＝每個服務 1 GB、1 核（ADR 0025）
    pub memory_limit_mb: Option<i64>,
    pub cpu_limit: Option<f64>,
    /// 部署策略（ADR 0031）：`auto`（預設藍綠）或 `recreate`
    pub deploy_strategy: String,
    /// 節點離線時的搬移方式（ADR 0039）：`auto`｜`restore`｜`manual`；None＝依有無 volume
    pub failover: Option<String>,
}

/// 一次解析的紀錄；`result` 為 `caloud_analyzer::Analysis` JSON
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AnalysisRow {
    pub id: String,
    pub project: String,
    pub git_ref: String,
    pub commit_sha: String,
    pub result: String,
    pub compose: Option<String>,
    pub public_service: Option<String>,
    pub acknowledged: String,
    pub confirmed_by: Option<String>,
    pub confirmed_at: Option<i64>,
    pub created_at: i64,
    /// `user` | `auto`（ADR 0024）
    pub confirmed_via: Option<String>,
}
