//! Info: (20261219 - Luphia) 管理介面 HTTP API（axum）與內嵌的 Web UI。
#![forbid(unsafe_code)]
mod admin;
mod agent;
mod apps;
mod assets;
mod auth;
mod backups;
pub mod certs;
mod cloudflare;
mod domains;
mod error;
pub mod github;
pub mod guard;
mod mcp;
mod my_domains;
pub mod oauth;
mod projects;
pub mod service;
mod tokens;
mod users;

use axum::routing::{delete, get, post, put};
use axum::Router;
use caloud_auth::CafecaVerifier;
use caloud_core::{config::Config, db::Db};
use caloud_orchestrator::ComposeRunner;
use caloud_proxy::RouteTable;
use std::sync::Arc;

pub use agent::{spawn_offline_sweeper, AgentHub};
pub use auth::CurrentUser;
pub use error::ApiError;
pub use mcp::PROTOCOL_VERSIONS as MCP_PROTOCOL_VERSIONS;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub db: Db,
    pub verifier: Arc<CafecaVerifier>,
    pub runner: ComposeRunner,
    pub routes: RouteTable,
    pub http: reqwest::Client,
    /// Info: (20261219 - Luphia) 已連線的 Runner agent（ADR 0011）
    pub agents: AgentHub,
    /// Info: (20261219 - Luphia) Runner 通道（docs/06 §6.1）；與 Edge 共用同一個
    pub tunnels: caloud_proxy::TunnelRegistry,
    /// Info: (20261219 - Luphia) Edge 憑證（ADR 0016）；與 `:443` 共用同一個
    pub certs: caloud_proxy::CertStore,
    /// Info: (20261219 - Luphia) 祕密加密主金鑰（FR-OPS-14）；未設定時拒絕設定祕密
    pub master_key: Option<Arc<caloud_core::secret::MasterKey>>,
    /// Info: (20261231 - Luphia) FR-ENV-06 控制面專用復原鑰，不傳至 Runner 或專案工作階段。
    pub backup_key: Option<Arc<caloud_core::secret::MasterKey>>,
    /// Info: (20270101 - Luphia) FR-ENV-06 只信任本機控制面啟動時的授權。
    pub backup_access: service::backup::Access,
    // Info: (20270101 - Luphia) FR-ENV-06 僅保存角色和輪替檔位置，工作階段只存在當輪作業。
    pub backup_sts: Option<Arc<service::backup::StsProfile>>,
    /// Info: (20270102 - Luphia) FR-ENV-06 只供讀取的工作負載公開驗章資料。
    pub backup_identity: Option<Arc<service::backup::BackupIdentity>>,
    /// Info: (20270101 - Luphia) FR-ENV-06 independent, operator-pinned CAFECA checkpoint.
    pub backup_borg: Option<Arc<caloud_core::agent::BorgPolicy>>,
    /// Info: (20261219 - Luphia) GitHub App 的記憶體狀態：安裝 state、installation token（ADR 0017）
    pub github: Arc<github::Runtime>,
    /// Info: (20261219 - Luphia) 速率限制（M2-07）
    pub limiter: Arc<guard::Limiter>,
    /// Info: (20261219 - Luphia) 執行中的系統服務部署任務，停止、刪除時中止（ADR 0036）
    pub app_deploys: service::AppDeploys,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(assets::index))
        .route("/styleguide", get(assets::styleguide))
        .route("/assets/{*path}", get(assets::serve))
        .route("/favicon.ico", get(assets::favicon))
        .route("/runner-setup.sh", get(assets::runner_setup))
        .route("/runner/caloud-agent", get(assets::runner_agent))
        .route("/backup-identity/{kid}/.well-known/openid-configuration", get(backups::identity))
        .route("/backup-identity/{kid}/jwks.json", get(backups::identity))
        // Info: (20261219 - Luphia) 登入
        .route("/api/auth/config", get(auth::config))
        .route("/api/auth/nonce", post(auth::nonce))
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/logout", post(auth::logout))
        .route("/api/auth/relay", post(auth::relay_start))
        .route("/api/auth/relay/callback", post(auth::relay_callback))
        .route("/api/auth/relay/{id}/link", put(auth::relay_link))
        .route("/api/auth/relay/{id}/go", get(auth::relay_go))
        .route("/api/auth/relay/{id}/poll", post(auth::relay_poll))
        .route("/api/me", get(auth::me))
        // Info: (20261219 - Luphia) 使用者管理（admin）
        .route("/api/users", get(users::list))
        .route("/api/users/{account}", put(users::set_role))
        // Info: (20261219 - Luphia) 網域
        .route("/api/domains", get(domains::list).post(domains::create))
        .route("/api/domains/{hostname}", delete(domains::remove))
        .route("/api/domains/{hostname}/verify", post(domains::verify))
        .route("/api/domains/{hostname}/bind", put(domains::bind))
        .route("/api/domains/{hostname}/claimable", put(domains::set_claimable))
        .route("/api/admin/claimable-domains", get(domains::claimable_list))
        .route("/api/admin/claimable-domains/{hostname}", get(domains::claimable_get))
        // Info: (20261219 - Luphia) 用戶托管網域（ADR 0038）
        .route("/api/my/domains", get(my_domains::list).post(my_domains::create))
        .route("/api/my/domains/{domain}", delete(my_domains::remove))
        .route("/api/my/domains/{domain}/verify", post(my_domains::verify))
        .route("/api/my/domains/{domain}/hosts", post(my_domains::create_host))
        .route(
            "/api/my/hosts/{hostname}",
            put(my_domains::set_host).delete(my_domains::remove_host),
        )
        .route("/api/my/hosts/{hostname}/targets", get(my_domains::targets))
        .route("/api/my/hosts/{hostname}/check", post(my_domains::check_host))
        // Info: (20261219 - Luphia) 申請平臺子網域（ADR 0043）
        .route("/api/my/claims", post(my_domains::claim))
        .route("/api/my/claims/check", get(my_domains::check_claim))
        // Info: (20261219 - Luphia) App（docker compose）
        .route("/api/apps", get(apps::list).post(apps::create))
        .route("/api/apps/{id}", get(apps::get).put(apps::update).delete(apps::remove))
        .route("/api/apps/{id}/deploy", post(apps::deploy))
        .route("/api/apps/{id}/stop", post(apps::stop))
        .route("/api/apps/{id}/logs", get(apps::logs))
        .route("/api/apps/{id}/container-logs", get(apps::container_logs))
        // Info: (20261219 - Luphia) API 權杖與 MCP（ADR 0008）
        // Info: (20261219 - Luphia) 平臺專案（docs/06 §3.7）
        .route("/api/projects", get(projects::list).post(projects::create))
        .route(
            "/api/projects/{id}",
            get(projects::get).patch(projects::update).delete(projects::remove),
        )
        .route("/api/projects/{id}/analysis", post(projects::reanalyze).put(projects::confirm))
        .route("/api/projects/{id}/deploy", post(projects::deploy))
        .route("/api/projects/{id}/vars", get(projects::vars).put(projects::set_vars))
        .route("/api/projects/{id}/vars/generate", post(projects::generate_var))
        .route("/api/projects/{id}/primary-host", put(projects::set_primary_host))
        .route("/api/projects/{id}/verify", post(projects::verify))
        .route("/api/projects/{id}/verifications", get(projects::verifications))
        .route("/api/projects/{id}/deployments", get(projects::deployments))
        .route("/api/projects/{id}/monitor", get(projects::monitor))
        .route("/api/projects/{id}/recovery", put(projects::recovery))
        .route("/api/admin/backups", get(backups::destination).put(backups::configure))
        .route("/api/admin/projects/{id}/backups/preflight", post(backups::admin_preflight))
        .route("/api/projects/{id}/backups", get(backups::status).put(backups::schedule))
        .route("/api/projects/{id}/backups/preflight", post(backups::preflight))
        .route("/api/projects/{id}/backups/checks", post(backups::create))
        .route("/api/projects/{id}/backups/checks/{job}", get(backups::details))
        .route("/api/projects/{id}/backups/checks/{job}/verify", post(backups::verify))
        .route("/api/projects/{id}/deployments/{run}/logs", get(projects::release_output))
        .route("/api/projects/{id}/logs", get(projects::container_logs))
        .route(
            "/api/projects/{id}/volume-fix",
            get(projects::volume_preview).post(projects::volume_apply),
        )
        .route("/api/projects/{id}/limits", put(projects::set_limits))
        .route("/api/projects/{id}/gpu", put(projects::set_gpu))
        .route("/api/projects/{id}/pause", post(projects::pause))
        .route("/api/projects/{id}/resume", post(projects::resume))
        .route(
            "/api/projects/{id}/staging",
            post(projects::deploy_staging).delete(projects::delete_staging),
        )
        .route("/api/projects/{id}/keys", get(projects::keys).post(projects::create_key))
        .route("/api/projects/{id}/keys/{kid}", delete(projects::revoke_key))
        .route("/api/version", get(assets::version))
        .route("/api/verifications/{id}", get(projects::verification))
        .route("/api/verifications/{id}/cancel", post(projects::cancel_verification))
        .route("/api/verifications/{id}/report", get(projects::report))
        .route("/api/tokens", get(tokens::list).post(tokens::create))
        .route("/api/tokens/{id}", delete(tokens::remove))
        .route("/mcp", post(mcp::post).get(mcp::method_not_allowed).delete(mcp::method_not_allowed))
        // Info: (20261219 - Luphia) MCP OAuth 2.1 授權伺服器（ADR 0046，docs/06 §3.9）
        .route("/.well-known/oauth-protected-resource", get(oauth::protected_resource))
        .route("/.well-known/oauth-protected-resource/mcp", get(oauth::protected_resource))
        .route("/.well-known/oauth-authorization-server", get(oauth::authorization_server))
        .route("/oauth/authorize", get(oauth::authorize_page).post(oauth::authorize_submit))
        .route("/oauth/token", post(oauth::token))
        .route("/oauth/revoke", post(oauth::revoke))
        .route("/api/oauth/scopes", get(mcp::scopes))
        .route("/api/oauth/grants", get(oauth::list_grants))
        .route("/api/oauth/grants/{id}", delete(oauth::delete_grant))
        // Info: (20261219 - Luphia) 後台（ADR 0010）
        .route("/api/admin/domain-pools", get(admin::list_pools).post(admin::create_pool))
        .route("/api/admin/domain-pools/{root}", put(admin::update_pool).delete(admin::delete_pool))
        .route("/api/admin/reserved-names", get(admin::list_reserved).post(admin::add_reserved))
        .route("/api/admin/reserved-names/{name}", delete(admin::remove_reserved))
        .route("/api/admin/blocked-hosts", get(admin::list_blocked).post(admin::block_host))
        .route("/api/admin/blocked-hosts/{hostname}", delete(admin::unblock_host))
        .route("/api/admin/subdomain-ids", post(admin::subdomain_id))
        .route(
            "/api/admin/domain-settings",
            get(my_domains::settings).put(my_domains::set_settings),
        )
        .route("/api/admin/domain-settings/users/{account}", put(my_domains::set_user_limit))
        .route("/api/admin/domain-settings/tiers", put(my_domains::set_tiers))
        .route(
            "/api/admin/domain-settings/users/{account}/claims",
            put(my_domains::set_user_claims),
        )
        .route("/api/admin/nodes", get(admin::list_nodes))
        .route(
            "/api/admin/build-settings",
            get(admin::build_settings).put(admin::set_build_settings),
        )
        .route("/api/admin/nodes/join-tokens", post(admin::join_token))
        .route("/api/admin/nodes/{id}", delete(admin::delete_node))
        .route("/api/admin/nodes/{id}/drain", post(admin::drain_node))
        // Info: (20261219 - Luphia) 固定 IP 池（ADR 0037、ADR 0040）
        .route("/api/admin/ips", get(admin::list_ips).post(admin::create_ip))
        .route("/api/admin/ips/{address}", put(admin::update_ip).delete(admin::delete_ip))
        .route(
            "/api/admin/ips/{address}/assignment",
            put(admin::assign_ip).delete(admin::release_ip),
        )
        .route("/api/admin/ips/{address}/check", post(admin::check_ip))
        .route("/api/admin/ips/{address}/forwards", get(admin::list_ip_forwards))
        .route(
            "/api/admin/ips/{address}/forwards/{port}",
            put(admin::set_ip_forward).delete(admin::delete_ip_forward),
        )
        // Info: (20261219 - Luphia) 自動搬移（ADR 0039）
        .route("/api/admin/failover", get(admin::failover).put(admin::set_failover))
        .route("/api/admin/nodes/{id}/failover", put(admin::set_node_failover))
        .route("/api/admin/nodes/{id}/segment", put(admin::set_node_segment))
        .route("/api/admin/nodes/{id}/orphans/{env}", delete(admin::delete_orphan))
        .route("/api/admin/nodes/{id}/activate", post(admin::activate_node))
        // Info: (20261219 - Luphia) ADR 0051：從管理介面更新 Runner
        .route("/api/admin/nodes/upgrade", post(admin::upgrade_all))
        .route(
            "/api/admin/nodes/{id}/upgrade",
            get(admin::upgrade_preflight).post(admin::upgrade_node),
        )
        .route("/api/admin/node-upgrades", get(admin::list_upgrades))
        .route("/api/admin/node-upgrades/{id}/cancel", post(admin::cancel_upgrade))
        .route(
            "/api/admin/upgrade-settings",
            get(admin::get_upgrade_settings).put(admin::set_upgrade_settings),
        )
        .route("/api/admin/environments", get(admin::list_envs).post(admin::create_env))
        .route("/api/admin/environments/{subdomain}", delete(admin::delete_env))
        .route(
            "/api/admin/environments/{subdomain}/migrate",
            get(admin::migrate_check).post(admin::migrate_env),
        )
        .route("/api/admin/environments/{subdomain}/migrations", get(admin::migrations))
        .route("/api/admin/migrations/{id}/cancel", post(admin::cancel_migration))
        .route("/api/admin/apps/{id}/handover/check", post(admin::handover_check))
        .route("/api/admin/apps/{id}/handover/clear-target", post(admin::handover_clear_target))
        .route("/api/admin/apps/{id}/handover", post(admin::handover_start))
        .route("/api/admin/apps/{id}/handovers", get(admin::handovers))
        .route("/api/admin/handovers/{id}/cancel", post(admin::handover_cancel))
        .route("/api/admin/handovers/{id}/clear", post(admin::handover_clear))
        .route("/api/admin/certificates", get(admin::list_certs))
        .route("/api/admin/github-app", get(github::admin_get).put(github::admin_put))
        // Info: (20261219 - Luphia) GitHub App（docs/06 §3.8，ADR 0017）
        .route("/api/github/install", get(github::install_url))
        .route("/api/github/callback", get(github::callback))
        .route("/api/github/complete", post(github::complete))
        .route("/api/github/installations", get(github::installations))
        .route("/api/github/installations/{id}/repositories", get(github::repositories))
        .route("/api/github/installations/{id}/link", delete(github::unlink))
        .route("/api/github/authorize", get(github::authorize_url))
        .route(
            "/api/github/webhook",
            post(github::webhook).layer(axum::extract::DefaultBodyLimit::max(github::webhook::MAX_BODY)),
        )
        // Info: (20261219 - Luphia) Runner agent（ADR 0011）
        .route(caloud_core::agent::CONNECT_PATH, get(agent::connect))
        .route(caloud_core::tunnel::TUNNEL_PATH, get(agent::tunnel))
        // Info: (20261219 - Luphia) M2-07：Origin、速率限制、安全標頭
        .layer(axum::middleware::from_fn_with_state(state.clone(), guard::guard))
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state)
}
