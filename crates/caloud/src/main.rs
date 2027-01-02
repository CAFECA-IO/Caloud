//! Info: (20261219 - Luphia) Caloud：單一執行檔，同時提供
//! Info: (20261219 - Luphia) - 管理介面與 API（`CALOUD_API_LISTEN`，預設 :8080）
//! Info: (20261219 - Luphia) - 依網域轉發到容器的反向代理（`CALOUD_HTTP_LISTEN` :80、`CALOUD_HTTPS_LISTEN` :443，ADR 0016）
#![forbid(unsafe_code)]
use caloud_api::AppState;
use caloud_auth::CafecaVerifier;
use caloud_core::config::Config;
use caloud_orchestrator::ComposeRunner;
use caloud_proxy::RouteTable;
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,caloud=debug".into()))
        .init();

    // Info: (20261219 - Luphia) ADR 0040：`caloud relay` 只做轉接，不需要資料庫與其他設定
    if std::env::args().nth(1).as_deref() == Some("relay") {
        return relay().await;
    }

    // Info: (20270101 - Luphia) FR-ENV-06 錯誤設定在開啟資料庫及 Docker 之前停止，檢查模式不啟動任何服務。
    let master_key = caloud_core::secret::MasterKey::from_env()?.map(Arc::new);
    let backup_key = caloud_core::secret::MasterKey::backup_from_env()?.map(Arc::new);
    let backup_access = caloud_api::service::backup::Access::from_env().map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        !backup_access.needs_storage() || (master_key.is_some() && backup_key.is_some()),
        "備份授權需要主金鑰和獨立復原鑰"
    );
    let backup_borg = caloud_api::service::backup::borg_policy()
        .map_err(anyhow::Error::msg)?
        .map(Arc::new);
    let backup_identity = caloud_api::service::backup::BackupIdentity::from_env()
        .map_err(anyhow::Error::msg)?
        .map(Arc::new);
    let backup_sts = caloud_api::service::backup::StsProfile::from_env(&backup_access, backup_identity.clone())
        .map_err(anyhow::Error::msg)?
        .map(Arc::new);
    if std::env::args().nth(1).as_deref() == Some("--check-backup-config") {
        println!(
            "BACKUP_CONFIG_OK recovery={} storage={}",
            backup_key.is_some(),
            backup_access.needs_storage()
        );
        return Ok(());
    }

    let cfg = Arc::new(Config::from_env()?);
    tracing::info!(origin = %cfg.public_origin, wallet = %cfg.cafeca_wallet, "starting caloud");

    let db = caloud_core::db::connect(&cfg.data_dir).await?;
    // Info: (20261219 - Luphia) FR-APP-09：上次執行時還沒完成的部署已隨程序結束；在載入路由與接受請求之前修正狀態
    match caloud_api::service::fail_interrupted_deploys(&db).await {
        Ok(0) => {}
        Ok(n) => tracing::warn!(apps = n, "deployments interrupted by restart marked as failed"),
        Err(e) => tracing::error!(error = %e, "could not mark interrupted deployments as failed"),
    }
    let runner = ComposeRunner::new(
        cfg.data_dir.join("apps"),
        cfg.edge_network.clone(),
        cfg.docker_bin.clone(),
        cfg.git_bin.clone(),
    );
    if let Err(e) = runner.ensure_edge_network().await {
        tracing::error!(error = %e, "docker unavailable; deployments will fail until it is reachable");
    }

    let routes = RouteTable::default();
    // Info: (20261219 - Luphia) ADR 0017：管理介面網域轉到本機 API
    if let (Some(host), Some(port)) = (cfg.public_host(), cfg.api_port()) {
        tracing::info!(%host, "console served through edge");
        routes.set_fixed(vec![caloud_core::model::Route {
            hostname: host,
            upstream: format!("http://127.0.0.1:{port}"),
            passthrough: None,
            node: None,
            commit: None,
            paused: false,
            sleeping: false,
            moving: false,
            moving_progress: None,
        }]);
    }
    routes.reload(&db).await?;

    let tunnels = caloud_proxy::TunnelRegistry::default();
    let certs = caloud_proxy::CertStore::default();
    if master_key.is_none() {
        tracing::warn!("CALOUD_MASTER_KEY is not set; secrets (Cloudflare tokens) cannot be stored");
    }
    let state = AppState {
        verifier: Arc::new(
            CafecaVerifier::new(cfg.cafeca_wallet.clone(), cfg.cafeca_rpc.clone()).with_fallbacks(cfg.cafeca_rpc_fallbacks.clone()),
        ),
        runner,
        routes: routes.clone(),
        db,
        http: reqwest::Client::new(),
        cfg: cfg.clone(),
        agents: Default::default(),
        tunnels: tunnels.clone(),
        certs: certs.clone(),
        master_key,
        backup_key,
        backup_access,
        backup_sts,
        backup_identity,
        backup_borg,
        github: Default::default(),
        limiter: Default::default(),
        app_deploys: Default::default(),
    };
    // Info: (20261219 - Luphia) ADR 0036：重新啟動前停在健康檢查的專案環境
    match caloud_api::service::deploy::resume_health_checks(&state).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(count = n, "resumed health checks"),
        Err(e) => tracing::warn!(error = %e, "resume health checks failed"),
    }
    caloud_api::spawn_offline_sweeper(state.clone());
    caloud_api::certs::spawn(state.clone());
    caloud_api::service::verify::spawn_sweeper(state.clone());
    caloud_api::service::monitor::spawn(state.clone());
    caloud_api::service::staging::spawn(state.clone());
    caloud_api::service::user_domains::spawn(state.clone());
    caloud_api::service::failover::spawn(state.clone());
    caloud_api::service::upgrade::spawn(state.clone());
    // Info: (20261219 - Luphia) ADR 0049：上次沒有結束的遷移
    caloud_api::service::migrate::recover(&state).await;
    caloud_api::service::handover::recover(&state).await;
    caloud_api::service::backup::spawn(state.clone());

    let api = tokio::net::TcpListener::bind(&cfg.api_listen).await?;
    tracing::info!(addr = %cfg.api_listen, "api listening");
    let api = axum::serve(
        api,
        caloud_api::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    );
    // Info: (20261219 - Luphia) ADR 0040：轉接容器連進來的內部 port（連線以 PROXY protocol 開頭）
    let trusted = caloud_proxy::relay::trusted_sources();
    if let Some(addr) = &cfg.relay_http_addr {
        let l = tokio::net::TcpListener::bind(addr).await?;
        let (r, t, c, tr) = (routes.clone(), tunnels.clone(), certs.clone(), trusted.clone());
        tokio::spawn(async move {
            if let Err(e) = caloud_proxy::serve_relay_http_listener(l, r, t, c, tr).await {
                tracing::error!(error = %e, "relay http listener stopped");
            }
        });
    }
    if let Some(addr) = &cfg.relay_tls_addr {
        let l = tokio::net::TcpListener::bind(addr).await?;
        let (r, t, c, tr) = (routes.clone(), tunnels.clone(), certs.clone(), trusted.clone());
        tokio::spawn(async move {
            if let Err(e) = caloud_proxy::serve_tls_relay_listener(l, r, t, c, tr).await {
                tracing::error!(error = %e, "relay tls listener stopped");
            }
        });
    }
    // Info: (20261219 - Luphia) ADR 0041：專屬 IP 的 TCP port 轉發
    if let Some(addr) = &cfg.relay_tcp_addr {
        let l = tokio::net::TcpListener::bind(addr).await?;
        let (r, t, tr) = (routes.clone(), tunnels.clone(), trusted.clone());
        tokio::spawn(async move {
            if let Err(e) = caloud_proxy::serve_tcp_relay_listener(l, r, t, tr).await {
                tracing::error!(error = %e, "relay tcp listener stopped");
            }
        });
    }
    let proxy = caloud_proxy::serve_http(cfg.http_listen.parse()?, routes.clone(), tunnels.clone(), certs.clone());
    let tls = caloud_proxy::serve_tls(cfg.https_listen.parse()?, routes, tunnels, certs);

    tokio::select! {
        r = async { api.await } => r?,
        r = proxy => r?,
        r = tls => r?,
        _ = tokio::signal::ctrl_c() => tracing::info!("shutting down"),
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 轉接模式（ADR 0040）：以 host 網路監聽主機的所有位址，加上 PROXY protocol 標頭後轉給本體
async fn relay() -> anyhow::Result<()> {
    let cfg = caloud_core::config::RelayConfig::from_env();
    tracing::info!(http = %cfg.listen_http, tls = %cfg.listen_tls, "starting caloud relay");
    let http = caloud_proxy::serve_relay(cfg.listen_http.parse()?, cfg.http_target.parse()?);
    let tls = caloud_proxy::serve_relay(cfg.listen_tls.parse()?, cfg.tls_target.parse()?);
    // Info: (20261219 - Luphia) ADR 0041：專屬 IP 的 TCP port 轉發，監聽的位址由本體決定
    let forwards = caloud_proxy::serve_forwards(cfg.tcp_target.parse()?);
    tokio::select! {
        r = http => r?,
        r = tls => r?,
        r = forwards => r?,
        _ = tokio::signal::ctrl_c() => tracing::info!("shutting down"),
    }
    Ok(())
}
