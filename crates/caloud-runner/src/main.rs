//! Info: (20261219 - Luphia) `caloud-agent`：Runner 節點上的 agent（ADR 0012）。
//!
//! Info: (20261219 - Luphia) 用法：`caloud-agent --server https://caloud.cafeca.io --join caloud_join_…`
//! Info: (20261219 - Luphia) 註冊後節點權杖存在 `~/.caloud-agent/node.json`，之後不需要再帶 `--join`。
//! Info: (20261219 - Luphia) 啟動時先自我檢查（FR-OPS-12）；`caloud-agent --self-check` 只檢查並印出結果。
use caloud_runner::client::{self, Options};
use caloud_runner::envs::{EnvRunner, DEFAULT_DNS};
use caloud_runner::{selfcheck, specs, state};
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!(
        "用法：caloud-agent --server <https://控制面> [--join <加入權杖>] [--name <節點名稱>] [--state-dir <目錄>] [--work-dir <建置目錄>] \
         [--docker <docker 路徑>] [--iptables <iptables 路徑>] [--dns 1.1.1.1,8.8.8.8]\n      caloud-agent --self-check [--state-dir <目錄>]"
    );
    std::process::exit(2)
}

fn default_name() -> String {
    let raw = sysinfo::System::host_name().unwrap_or_else(|| "runner".into()).to_ascii_lowercase();
    let name: String = raw.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let name = name.trim_matches('-');
    if name.is_empty() {
        "runner".into()
    } else {
        name.chars().take(63).collect()
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let mut server = None;
    let mut join = std::env::var("CALOUD_AGENT_JOIN").ok();
    let mut name = None;
    let mut dir = None;
    let mut work = std::env::var("CALOUD_AGENT_WORK_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mut docker = "docker".to_string();
    let mut iptables = "iptables".to_string();
    let mut ip_bin = "ip".to_string();
    let mut dns: Vec<String> = DEFAULT_DNS.iter().map(|s| s.to_string()).collect();
    let mut bridge = None;
    let mut self_check_only = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_else(|| usage());
        match a.as_str() {
            "--upgrade-bridge" => bridge = Some(val()),
            "--server" => server = Some(val()),
            "--join" => join = Some(val()),
            "--name" => name = Some(val()),
            "--state-dir" => dir = Some(PathBuf::from(val())),
            "--work-dir" => work = Some(PathBuf::from(val())),
            "--docker" => docker = val(),
            "--iptables" => iptables = val(),
            "--ip" => ip_bin = val(),
            "--dns" => dns = val().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            "--self-check" => self_check_only = true,
            _ => usage(),
        }
    }
    let state_dir = dir.unwrap_or_else(state::default_dir);
    let ips = caloud_runner::ips::IpManager::new(state_dir.clone(), ip_bin, iptables.clone());
    let mut envs = EnvRunner::new(docker, state_dir.clone(), dns);
    // Info: (20261219 - Luphia) ADR 0018 補充：建置目錄與快取放到較大的磁碟（例如 /workspace/caloud）；只有 root 可進入
    if let Some(w) = work {
        std::fs::create_dir_all(&w)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&w, std::fs::Permissions::from_mode(0o700))?;
        }
        tracing::info!(dir = %w.display(), "build work dir");
        envs.work_dir = Some(w);
    }
    if let Some(id) = bridge {
        return caloud_runner::tunnel::bridge(&state_dir, &id, envs).await;
    }
    let sp = specs::detect();
    // Info: (20261219 - Luphia) ADR 0049：帶資料遷移的傳輸（同網段直傳需要網段位址與防火牆）
    envs.transfers = caloud_runner::transfer::Transfers::new(caloud_runner::transfer::TransferConfig {
        docker_bin: envs.docker_bin.clone(),
        iptables_bin: iptables.clone(),
        helper_image: std::env::var("CALOUD_HELPER_IMAGE").unwrap_or_else(|_| caloud_runner::transfer::HELPER_IMAGE.into()),
        state_dir: state_dir.join("xfer"),
        lan_addr: sp.lan_addr.as_deref().and_then(|a| a.parse().ok()),
    });
    let mut check = selfcheck::check(&envs, &iptables, sp.disk_free_bytes).await;
    match &check.reason {
        None => tracing::info!("self-check passed: gVisor and environment isolation verified"),
        Some(r) => tracing::warn!(reason = %r, "self-check failed; this node will not accept platform environments"),
    }
    // Info: (20261219 - Luphia) ADR 0022：GPU 只在隔離通過時檢查
    if check.isolation && sp.gpu_driver.is_some() {
        let runsc = if std::path::Path::new(specs::GVISOR_RUNSC).exists() {
            specs::GVISOR_RUNSC
        } else {
            "runsc"
        };
        (check.gpu_ready, check.gpu_check) =
            selfcheck::gpu(&envs, runsc, sp.gpu_driver.as_deref(), std::path::Path::new(selfcheck::CDI_SPEC)).await;
        match &check.gpu_check {
            None => tracing::info!(gpus = sp.gpus.len(), "GPU self-check passed (nvproxy)"),
            Some(r) => tracing::warn!(reason = %r, "GPU self-check failed; GPU environments will not be scheduled here"),
        }
    }
    if self_check_only {
        let tpm_ready = check.isolation && caloud_runner::tpm::ready(&envs).await;
        println!("tpm_ready={tpm_ready} buildkit={}", check.buildkit);
        println!(
            "gvisor={} isolation={} gpu_ready={}",
            check.gvisor, check.isolation, check.gpu_ready
        );
        if let Some(r) = &check.gpu_check {
            println!("gpu_check={r}");
        }
        if let Some(r) = &check.reason {
            println!("reason={r}");
        }
        std::process::exit(if check.isolation { 0 } else { 1 });
    }
    let Some(server) = server.or_else(|| std::env::var("CALOUD_AGENT_SERVER").ok()) else {
        usage()
    };
    // Info: (20261219 - Luphia) ADR 0018 補充：上次執行中斷的驗證環境與沒有環境的建置快取
    let gone = envs.cleanup_interrupted().await;
    if !gone.is_empty() {
        tracing::info!(envs = ?gone, "cleaned up interrupted verifications and orphaned build caches");
    }
    client::run(Options {
        server,
        join_token: join,
        name: name.unwrap_or_else(default_name),
        state_dir,
        envs,
        check,
        ips,
        upgrader: Default::default(),
    })
    .await
}
