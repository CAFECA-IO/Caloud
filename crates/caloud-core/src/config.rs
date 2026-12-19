use serde::Deserialize;
use std::path::PathBuf;

/// Info: (20261219 - Luphia) 由環境變數載入（前綴 `CALOUD_`），見 README「設定」。
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    /// Info: (20261219 - Luphia) 管理介面的 origin，必須與瀏覽器網址列完全相同（CAFECA 簽章綁定此網域）
    pub public_origin: String,
    /// Info: (20261219 - Luphia) 管理介面 / API 監聽位址
    pub api_listen: String,
    /// Info: (20261219 - Luphia) 反向代理 HTTP 監聽位址（ACME HTTP-01 與 308 轉 HTTPS）
    pub http_listen: String,
    /// Info: (20261219 - Luphia) 反向代理 HTTPS 監聽位址
    pub https_listen: String,
    /// Info: (20261219 - Luphia) 轉接容器連進來的內部 HTTP／TLS 監聽位址（連線以 PROXY protocol 開頭，ADR 0040）；未設定時不開啟
    pub relay_http_addr: Option<String>,
    pub relay_tls_addr: Option<String>,
    /// Info: (20261219 - Luphia) 轉接容器連進來的內部 TCP 轉發 port（`CALOUD_RELAY_TCP_ADDR`，ADR 0041）
    pub relay_tcp_addr: Option<String>,
    /// Info: (20261219 - Luphia) CAFECA 錢包網址，用來讀取 /.well-known/cafeca-configuration
    pub cafeca_wallet: String,
    /// Info: (20261219 - Luphia) 覆寫 RPC（建議自架節點）
    pub cafeca_rpc: Option<String>,
    /// Info: (20261219 - Luphia) 備用 RPC（`CALOUD_CAFECA_RPC_FALLBACKS`，逗號分隔，M7-36）
    pub cafeca_rpc_fallbacks: Vec<String>,
    /// Info: (20261219 - Luphia) 資料目錄：SQLite、compose 檔、憑證
    pub data_dir: PathBuf,
    /// Info: (20261219 - Luphia) ACME 聯絡信箱
    pub acme_email: Option<String>,
    /// Info: (20261219 - Luphia) 是否使用 Let's Encrypt staging
    pub acme_staging: bool,
    /// Info: (20261219 - Luphia) 覆寫 ACME directory（測試用 Pebble 等，ADR 0016）
    pub acme_directory: Option<String>,
    /// Info: (20261219 - Luphia) 覆寫 ACME 伺服器的 CA（PEM 檔；測試用）
    pub acme_ca_file: Option<PathBuf>,
    /// Info: (20261219 - Luphia) 所有被代理容器要加入的 docker 網路
    pub edge_network: String,
    /// Info: (20261219 - Luphia) 第一位以外的新使用者預設角色（pending 需 super admin 核准）
    pub default_role: String,
    /// Info: (20261219 - Luphia) docker CLI 路徑
    pub docker_bin: String,
    /// Info: (20261219 - Luphia) 控制面主機上的輔助映像（以 digest 指定）：把系統服務的 volume 交給專案時用（FR-OPS-30，ADR 0054）；未設定時不提供
    pub helper_image: Option<String>,
    /// Info: (20261219 - Luphia) 網域 TXT 驗證用的 DNS-over-HTTPS JSON 端點
    pub doh_url: String,
    /// Info: (20261219 - Luphia) git CLI 路徑（Git 來源 App，ADR 0009）
    pub git_bin: String,
    /// Info: (20261219 - Luphia) Cloudflare API 端點（ADR 0016；測試時指向 mock）
    pub cloudflare_api: String,
    /// Info: (20261219 - Luphia) GitHub API 與網站（ADR 0017；測試時指向 mock）
    pub github_api: String,
    pub github_web: String,
    /// Info: (20261219 - Luphia) 部署後健康檢查的等待秒數（ADR 0018）；0 表示不檢查（測試用）
    pub deploy_health_secs: u64,
    /// Info: (20261219 - Luphia) 系統服務（App）部署的總時限，包含拉取映像與建置（FR-APP-17、ADR 0036）
    pub app_deploy_timeout_secs: u64,
    /// Info: (20261219 - Luphia) Staging 閒置多久後休眠（ADR 0032）
    pub staging_idle_secs: u64,
    /// Info: (20261219 - Luphia) 提供給 Runner 的 agent 執行檔（ADR 0018 補充、ADR 0051）；None 時用與 `caloud` 同目錄的 `caloud-agent`
    pub agent_binary: Option<PathBuf>,
}

impl Config {
    /// Info: (20261219 - Luphia) 管理介面的 host（不含 scheme 與 port），作為 Edge 的系統路由（ADR 0017）
    pub fn public_host(&self) -> Option<String> {
        let rest = self.public_origin.split_once("://")?.1;
        let host = rest.split(['/', ':']).next()?.to_ascii_lowercase();
        (!host.is_empty() && host != "localhost" && host.parse::<std::net::IpAddr>().is_err()).then_some(host)
    }

    /// Info: (20261219 - Luphia) API 監聽的 port
    pub fn api_port(&self) -> Option<u16> {
        self.api_listen.rsplit(':').next()?.parse().ok()
    }

    /// Info: (20261219 - Luphia) Caloud 自己佔用的主機連接埠（HTTP、HTTPS、API），特權 App 的 `ports` 會移除這些（FR-APP-16）
    pub fn reserved_ports(&self) -> Vec<u16> {
        [
            Some(&self.http_listen),
            Some(&self.https_listen),
            Some(&self.api_listen),
            self.relay_http_addr.as_ref(),
            self.relay_tls_addr.as_ref(),
            self.relay_tcp_addr.as_ref(),
        ]
        .iter()
        .flatten()
        .filter_map(|a| a.rsplit(':').next().and_then(|p| p.parse().ok()))
        .collect()
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let get = |k: &str, d: &str| std::env::var(format!("CALOUD_{k}")).unwrap_or_else(|_| d.to_string());
        let opt = |k: &str| std::env::var(format!("CALOUD_{k}")).ok().filter(|s| !s.is_empty());
        Ok(Self {
            public_origin: get("PUBLIC_ORIGIN", "http://localhost:8080"),
            api_listen: get("API_LISTEN", "0.0.0.0:8080"),
            http_listen: get("HTTP_LISTEN", "0.0.0.0:80"),
            https_listen: get("HTTPS_LISTEN", "0.0.0.0:443"),
            relay_http_addr: opt("RELAY_HTTP_ADDR"),
            relay_tls_addr: opt("RELAY_TLS_ADDR"),
            relay_tcp_addr: opt("RELAY_TCP_ADDR"),
            cafeca_wallet: get("CAFECA_WALLET", "https://cafeca.io"),
            cafeca_rpc: opt("CAFECA_RPC"),
            cafeca_rpc_fallbacks: opt("CAFECA_RPC_FALLBACKS")
                .map(|v| v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
                .unwrap_or_default(),
            data_dir: get("DATA_DIR", "./data").into(),
            acme_email: opt("ACME_EMAIL"),
            acme_staging: get("ACME_STAGING", "false") == "true",
            acme_directory: opt("ACME_DIRECTORY"),
            acme_ca_file: opt("ACME_CA_FILE").map(PathBuf::from),
            edge_network: get("EDGE_NETWORK", "caloud-edge"),
            default_role: get("DEFAULT_ROLE", "pending"),
            docker_bin: get("DOCKER_BIN", "docker"),
            helper_image: opt("HELPER_IMAGE").filter(|v| !v.trim().is_empty()),
            doh_url: get("DOH_URL", "https://cloudflare-dns.com/dns-query"),
            git_bin: get("GIT_BIN", "git"),
            cloudflare_api: get("CLOUDFLARE_API", "https://api.cloudflare.com/client/v4"),
            github_api: get("GITHUB_API", "https://api.github.com"),
            github_web: get("GITHUB_WEB", "https://github.com"),
            deploy_health_secs: get("DEPLOY_HEALTH_SECS", "60").parse().unwrap_or(60),
            app_deploy_timeout_secs: get("APP_DEPLOY_TIMEOUT_SECS", "1800").parse().unwrap_or(1800).max(60),
            staging_idle_secs: get("STAGING_IDLE_SECS", "7200").parse().unwrap_or(7200),
            agent_binary: opt("AGENT_BINARY").map(PathBuf::from),
        })
    }
}

/// Info: (20261219 - Luphia) `caloud relay` 的設定（ADR 0040）：監聽主機的位址，轉給本體的內部 port
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayConfig {
    pub listen_http: String,
    pub listen_tls: String,
    pub http_target: String,
    pub tls_target: String,
    /// Info: (20261219 - Luphia) 本體的內部 TCP 轉發 port（ADR 0041）：向它取得要監聽的位址，並把連線轉給它
    pub tcp_target: String,
}

impl RelayConfig {
    pub fn from_env() -> Self {
        let get = |k: &str, d: &str| {
            std::env::var(format!("CALOUD_{k}"))
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| d.to_string())
        };
        Self {
            listen_http: get("RELAY_LISTEN_HTTP", "0.0.0.0:80"),
            listen_tls: get("RELAY_LISTEN_TLS", "0.0.0.0:443"),
            http_target: get("RELAY_HTTP_TARGET", "127.0.0.1:8081"),
            tls_target: get("RELAY_TLS_TARGET", "127.0.0.1:8444"),
            tcp_target: get("RELAY_TCP_TARGET", "127.0.0.1:8445"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    // Info: (20261219 - Luphia) ADR 0017：只有網域形式的 public origin 會成為 Edge 的系統路由
    #[test]
    fn public_host_and_api_port() {
        let mut c = Config::from_env().unwrap();
        for (origin, want) in [
            ("https://Caloud.CAFECA.io", Some("caloud.cafeca.io")),
            ("https://caloud.cafeca.io:8443/x", Some("caloud.cafeca.io")),
            ("http://localhost:8080", None),
            ("http://127.0.0.1:3000", None),
        ] {
            c.public_origin = origin.into();
            assert_eq!(c.public_host().as_deref(), want, "{origin}");
        }
        c.api_listen = "0.0.0.0:8080".into();
        assert_eq!(c.api_port(), Some(8080));
    }
}
