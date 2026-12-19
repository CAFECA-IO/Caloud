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
    /// Info: (20261219 - Luphia) 可以部署 App、管理自己的網域
    pub fn can_deploy(&self) -> bool {
        matches!(self, Role::SuperAdmin | Role::Admin | Role::Member)
    }
    /// Info: (20261219 - Luphia) 可以管理使用者與所有資源
    pub fn is_admin(&self) -> bool {
        matches!(self, Role::SuperAdmin | Role::Admin)
    }
}

/// Info: (20261219 - Luphia) MCP 範圍（FR-MCP-09，[ADR 0046](../../../docs/adr/0046-mcp-oauth.md) §7）：OAuth 授權與個人權杖共用。
/// Info: (20261219 - Luphia) 實際權限為範圍與使用者目前角色的交集；工具歸屬只定義在 [`Scope::for_tool`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    Read,
    Deploy,
    Delete,
    Admin,
}

impl Scope {
    pub const ALL: [Scope; 4] = [Scope::Read, Scope::Deploy, Scope::Delete, Scope::Admin];

    pub fn as_str(&self) -> &'static str {
        match self {
            Scope::Read => "caloud:read",
            Scope::Deploy => "caloud:deploy",
            Scope::Delete => "caloud:delete",
            Scope::Admin => "caloud:admin",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Scope::ALL.into_iter().find(|x| x.as_str() == s)
    }
    /// Info: (20261219 - Luphia) 以空白分隔的範圍字串（OAuth `scope` 參數）；不認得的值略過，結果排序、去重
    pub fn parse_list(s: &str) -> Vec<Scope> {
        let mut v: Vec<Scope> = s.split_whitespace().filter_map(Scope::parse).collect();
        v.sort();
        v.dedup();
        v
    }
    /// Info: (20261219 - Luphia) 以空白連接（OAuth 回應與資料庫欄位）
    pub fn join(list: &[Scope]) -> String {
        list.iter().map(Scope::as_str).collect::<Vec<_>>().join(" ")
    }
    /// Info: (20261219 - Luphia) 授權頁與權杖頁的說明
    pub fn label(&self) -> &'static str {
        match self {
            Scope::Read => "讀取：身分、App、網域、專案狀態、驗證結果與 log",
            Scope::Deploy => "部署與設定：建立、更新、部署、停止 App，網域的新增、驗證與指向，部署 staging",
            Scope::Delete => "刪除：刪除 App、網域，移除或釋出托管網域（仍須確認）",
            Scope::Admin => "使用者管理：列出使用者、變更角色",
        }
    }
    /// Info: (20261219 - Luphia) 這個角色用得到的範圍（Member 沒有 `caloud:admin`）
    pub fn available(role: Role) -> Vec<Scope> {
        Scope::ALL.into_iter().filter(|s| *s != Scope::Admin || role.is_admin()).collect()
    }
    /// Info: (20261219 - Luphia) 工具所屬的範圍（docs/06 §5.3「範圍」欄）；未列出的工具不屬於任何範圍
    pub fn for_tool(tool: &str) -> Option<Scope> {
        Some(match tool {
            "whoami"
            | "list_apps"
            | "get_app"
            | "get_app_logs"
            | "list_domains"
            | "list_my_domains"
            | "get_project_status"
            | "list_verifications"
            | "get_verification"
            | "get_issues"
            | "get_logs"
            | "wait_for_verification"
            | "get_report" => Scope::Read,
            "create_app" | "create_git_app" | "update_app" | "deploy_app" | "stop_app" | "create_domain" | "verify_domain"
            | "bind_domain" | "host_domain" | "verify_my_domain" | "set_domain_host" | "claim_domain" | "deploy_staging" => Scope::Deploy,
            "delete_app" | "delete_domain" | "remove_domain_host" | "release_domain" => Scope::Delete,
            "list_users" | "set_user_role" => Scope::Admin,
            _ => return None,
        })
    }
    /// Info: (20261219 - Luphia) 這個範圍是否涵蓋工具
    pub fn allows(&self, tool: &str) -> bool {
        Scope::for_tool(tool) == Some(*self)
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
    /// Info: (20261219 - Luphia) `compose`（上傳）或 `git`（FR-APP-13）
    pub source: String,
    pub git_url: Option<String>,
    pub git_ref: Option<String>,
    pub git_path: Option<String>,
    pub compose_file: Option<String>,
    /// Info: (20261219 - Luphia) JSON 陣列；None = 全部 service（FR-APP-15）
    #[serde(serialize_with = "ser_json_list")]
    pub services: Option<String>,
    /// Info: (20261219 - Luphia) `.env` 內容；對外只輸出變數名稱（FR-APP-14）
    #[serde(rename = "env_keys", serialize_with = "ser_env_keys")]
    pub env: Option<String>,
    pub privileged: bool,
}

impl App {
    pub fn service_list(&self) -> Option<Vec<String>> {
        self.services.as_deref().and_then(|s| serde_json::from_str(s).ok())
    }
}

/// Info: (20261219 - Luphia) `.env` 內容中的變數名稱（忽略註解與空行）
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
    /// Info: (20261219 - Luphia) `none` 或 `passthrough`（FR-DOM-09）
    pub tls_mode: String,
    pub tls_port: Option<i64>,
    #[serde(skip_serializing)]
    pub target_host: Option<String>,
    /// Info: (20261219 - Luphia) 開放用戶申請一層子網域（系統服務網域，ADR 0043 補充）
    #[sqlx(default)]
    pub claimable: bool,
}

/// Info: (20261219 - Luphia) 反向代理使用的一條路由：hostname → upstream
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub hostname: String,
    /// Info: (20261219 - Luphia) HTTP 轉發目標，例：http://caloud-<app>-web:3000
    pub upstream: String,
    /// Info: (20261219 - Luphia) TLS 直通目標（FR-DOM-09），例：caloud-<app>-relay:443
    pub passthrough: Option<String>,
    /// Info: (20261219 - Luphia) 環境所在的 Runner 節點；有值時經該節點的通道轉發（FR-OPS-09）
    pub node: Option<String>,
    /// Info: (20261219 - Luphia) 專案環境的執行中 commit（前 7 碼）；Edge 以 `X-Caloud-Commit` 回應（ADR 0023）
    pub commit: Option<String>,
    /// Info: (20261219 - Luphia) 專案已暫停：Edge 回 503（ADR 0026）
    pub paused: bool,
    /// Info: (20261219 - Luphia) Staging 休眠中：Edge 先喚醒再轉發（ADR 0032）
    pub sleeping: bool,
    /// Info: (20261219 - Luphia) 節點離線、正在其他節點重建：Edge 回 503「服務搬移中」（ADR 0039）
    pub moving: bool,
    /// Info: (20261219 - Luphia) 遷移進度（FR-OPS-24，ADR 0049）；None＝沒有估計時間
    pub moving_progress: Option<MoveProgress>,
}

/// Info: (20261219 - Luphia) 遷移進度（FR-OPS-24，ADR 0049）：`environments.moving_progress` 的 JSON
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MoveProgress {
    /// Info: (20261219 - Luphia) 0 停止舊主機、1 同步資料、2 在新主機啟動
    pub stage: u8,
    /// Info: (20261219 - Luphia) 0–100
    pub percent: u8,
    /// Info: (20261219 - Luphia) 預計完成時間（Unix 秒）
    pub eta_at: i64,
}

/// Info: (20261219 - Luphia) 專屬 IP 的一筆 TCP port 轉發（FR-OPS-18，ADR 0041）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpForward {
    /// Info: (20261219 - Luphia) 轉接容器監聽的位址（主機上實際綁定的 IP）與 port
    pub listen: std::net::SocketAddr,
    /// Info: (20261219 - Luphia) 轉發目標 `host:port`；None 表示目前沒有可用的目標（環境不在執行中）
    pub target: Option<String>,
    /// Info: (20261219 - Luphia) 環境所在的 Runner 節點；有值時經該節點的通道
    pub node: Option<String>,
    /// Info: (20261219 - Luphia) 先對服務送出 PROXY protocol v2 標頭
    pub proxy_protocol: bool,
}

/// Info: (20261219 - Luphia) host 網路 service 的轉發目標（FR-DOM-10）
pub const HOST_GATEWAY: &str = "host.docker.internal";

/// Info: (20261219 - Luphia) 個人 API 權杖（不含雜湊）
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ApiToken {
    pub id: String,
    pub name: String,
    pub prefix: String,
    /// Info: (20261219 - Luphia) FR-MCP-09：以空白分隔；NULL＝範圍功能之前建立的權杖（全部範圍），API 回傳時展開
    #[serde(skip)]
    pub scopes: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_used_at: Option<i64>,
}

impl ApiToken {
    /// Info: (20261219 - Luphia) 權杖的範圍；舊權杖為全部範圍
    pub fn scope_list(&self) -> Vec<Scope> {
        self.scopes.as_deref().map(Scope::parse_list).unwrap_or_else(|| Scope::ALL.to_vec())
    }
}

/// Info: (20261219 - Luphia) 平臺專案（FR-GH-04、FR-AN-10，docs/06 §3.7）
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Project {
    pub id: String,
    pub owner: String,
    pub name: String,
    pub repo_url: String,
    pub git_ref: Option<String>,
    pub branch: Option<String>,
    pub root: String,
    /// Info: (20261219 - Luphia) `analyzing` | `needs_review` | `confirmed` | `error`
    pub status: String,
    pub error: Option<String>,
    pub confirmed_analysis: Option<String>,
    /// Info: (20261219 - Luphia) 以 GitHub App 安裝匯入時的安裝 id 與儲存庫全名（ADR 0017）
    pub installation_id: Option<i64>,
    pub repo_full_name: Option<String>,
    /// Info: (20261219 - Luphia) 專案環境的回應帶 `X-Caloud-Commit`（ADR 0023）
    pub commit_header: bool,
    pub created_at: i64,
    pub updated_at: i64,
    /// Info: (20261219 - Luphia) 記憶體與 CPU 的合計上限；None＝每個服務 1 GB、1 核（ADR 0025）
    pub memory_limit_mb: Option<i64>,
    pub cpu_limit: Option<f64>,
    /// Info: (20261219 - Luphia) 部署策略（ADR 0031）：`auto`（預設藍綠）或 `recreate`
    pub deploy_strategy: String,
    /// Info: (20261219 - Luphia) 節點離線時的搬移方式（ADR 0039）：`auto`｜`restore`｜`manual`；None＝依有無 volume
    pub failover: Option<String>,
}

/// Info: (20261219 - Luphia) 一次解析的紀錄；`result` 為 `caloud_analyzer::Analysis` JSON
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
    /// Info: (20261219 - Luphia) `user` | `auto`（ADR 0024）
    pub confirmed_via: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-MCP-09：範圍解析、角色可用範圍、工具歸屬
    #[test]
    fn scopes_parse_and_cover_tools() {
        assert_eq!(
            Scope::parse_list("caloud:deploy caloud:read  unknown caloud:read"),
            vec![Scope::Read, Scope::Deploy]
        );
        assert_eq!(Scope::join(&[Scope::Read, Scope::Delete]), "caloud:read caloud:delete");
        assert!(!Scope::available(Role::Member).contains(&Scope::Admin));
        assert_eq!(Scope::available(Role::Admin), Scope::ALL.to_vec());
        assert!(Scope::Read.allows("get_issues"));
        assert!(!Scope::Read.allows("delete_app"));
        assert!(Scope::Delete.allows("delete_app"));
        assert_eq!(Scope::for_tool("nope"), None);
    }
}
