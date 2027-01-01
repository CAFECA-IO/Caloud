//! Info: (20261219 - Luphia) 在 Runner 上部署與刪除環境（FR-OPS-13，ADR 0015）。
//!
//! Info: (20261219 - Luphia) 每個環境的檔案在 `<state>/envs/<id>/`：`compose.yml`、`caloud.override.yml`、`resolv.conf`；
//! Info: (20261219 - Luphia) 以 `docker compose -p caloud-env-<id>` 執行，容器跑在 gVisor 與環境自己的網段。
use crate::build::{self, Log, BUILD_TIMEOUT};
use caloud_core::agent::{valid_env_id, AgentMsg, EnvService, EnvSource, EnvSpec, EnvValue, Orphan, ORPHAN_TTL_SECS, STRATEGY_BLUE_GREEN};
use caloud_orchestrator::sandbox::{self, EnvNet, Limits};
use caloud_orchestrator::{validate_with, Policy};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;
mod slot;
mod writer;

/// Info: (20261219 - Luphia) 發布前任務的逾時（ADR 0021）
const RELEASE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Info: (20261219 - Luphia) 一次部署的逾時
const DEPLOY_TIMEOUT: Duration = Duration::from_secs(600);
/// Info: (20261219 - Luphia) 藍綠：新 slot 的對外服務最多等多久接受連線（ADR 0031）
const SWITCH_PROBE: Duration = Duration::from_secs(300);
/// Info: (20261219 - Luphia) 預設外部 DNS（ADR 0015）
pub const DEFAULT_DNS: [&str; 2] = ["1.1.1.1", "8.8.8.8"];

#[derive(Clone)]
pub struct EnvRunner {
    pub docker_bin: String,
    pub dir: PathBuf,
    pub dns: Vec<String>,
    /// Info: (20261219 - Luphia) git CLI（從原始碼部署，ADR 0018）
    pub git_bin: String,
    /// Info: (20261219 - Luphia) 建置用的 BuildKit 映像
    pub buildkit_image: String,
    /// Info: (20261219 - Luphia) 漏洞掃描映像（ADR 0020）
    pub osv_image: String,
    /// Info: (20261219 - Luphia) 測試用：覆寫煙霧測試與藍綠探測的目標（`host:port`）
    pub smoke_target: Option<String>,
    pub(crate) subnets: crate::network::Assignments,
    locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// Info: (20261219 - Luphia) 進行中的驗證：ID → 取消訊號
    pub(crate) runs: Arc<Mutex<HashMap<String, tokio::sync::watch::Sender<bool>>>>,
    /// Info: (20261219 - Luphia) 建置與沙箱的累計秒數（ADR 0021）：環境 ID → 秒
    usage: Arc<Mutex<HashMap<String, u64>>>,
    /// Info: (20261219 - Luphia) 建置工作目錄（原始碼、匯出的映像、建置快取）；None 時建置目錄在狀態目錄、快取用 Docker volume（ADR 0018 補充）
    pub work_dir: Option<PathBuf>,
    /// Info: (20261219 - Luphia) 藍綠：切換路由後移除舊 slot 前的寬限（ADR 0031）
    pub switch_grace: Duration,
    /// Info: (20261219 - Luphia) 藍綠：新 slot 最多等多久接受連線
    pub switch_probe: Duration,
    // Info: (20261231 - Luphia) FR-ENV-25 Only the matching publication can start draining.
    switches: Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<bool>>>>,
    /// Info: (20261219 - Luphia) 帶資料遷移的傳輸（FR-OPS-23，ADR 0049）
    pub transfers: crate::transfer::Transfers,
}

impl Default for EnvRunner {
    fn default() -> Self {
        Self::new(
            "docker".into(),
            crate::state::default_dir(),
            DEFAULT_DNS.iter().map(|s| s.to_string()).collect(),
        )
    }
}

fn status(env_id: &str, status: &str, error: Option<String>, services: Vec<EnvService>) -> AgentMsg {
    AgentMsg::EnvStatus {
        env_id: env_id.to_string(),
        status: status.to_string(),
        stage: None,
        error,
        services,
    }
}

/// Info: (20261219 - Luphia) 部署失敗：附上失敗的階段
fn failed_at(env_id: &str, stage: Option<&str>, error: String) -> AgentMsg {
    AgentMsg::EnvStatus {
        env_id: env_id.to_string(),
        status: "failed".into(),
        stage: stage.map(str::to_string),
        error: Some(error),
        services: vec![],
    }
}

/// Info: (20261219 - Luphia) 錯誤訊息只取最後幾行，避免過長
pub(crate) fn short(err: &str) -> String {
    // Info: (20261219 - Luphia) FR-RPT-05：Compose 和 daemon 可能同時回報同一個錯誤。
    let mut lines = Vec::new();
    for line in err.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if lines.iter().any(|s: &&str| s.ends_with(line)) {
            continue;
        }
        lines.push(line);
        if lines.len() > 5 {
            lines.remove(0);
        }
    }
    let tail = lines.join("\n");
    tail.chars().take(1000).collect()
}

/// Info: (20261219 - Luphia) 注入建置服務 `environment` 的變數名稱：用戶變數（ADR 0019）與平臺變數（ADR 0023）
pub(crate) fn inject_names(env: &EnvSpec) -> Vec<String> {
    env.vars
        .iter()
        .filter(|v| v.user)
        .map(|v| v.name.clone())
        .chain(env.platform_vars.iter().map(|v| v.name.clone()))
        .collect()
}

/// Info: (20261219 - Luphia) `docker compose` 的行程環境變數：秘密變數與平臺變數
pub(crate) fn proc_env(env: &EnvSpec) -> Vec<EnvValue> {
    env.vars
        .iter()
        .cloned()
        .chain(env.platform_vars.iter().map(|v| EnvValue {
            name: v.name.clone(),
            value: v.value.clone(),
            user: false,
        }))
        .collect()
}

/// Info: (20261219 - Luphia) `docker compose ps --format json`（每行一個 JSON，或一個陣列）→ 服務 → 映像
pub(crate) fn container_images(out: &str) -> std::collections::HashMap<String, String> {
    let mut m = std::collections::HashMap::new();
    let mut add = |v: &serde_json::Value| {
        if let (Some(s), Some(i)) = (v["Service"].as_str(), v["Image"].as_str()) {
            m.insert(s.to_string(), i.to_string());
        }
    };
    for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(serde_json::Value::Array(list)) => list.iter().for_each(&mut add),
            Ok(v) => add(&v),
            Err(_) => {}
        }
    }
    m
}

impl EnvRunner {
    pub fn new(docker_bin: String, state_dir: PathBuf, dns: Vec<String>) -> Self {
        let transfers = crate::transfer::Transfers::new(crate::transfer::TransferConfig {
            docker_bin: docker_bin.clone(),
            iptables_bin: "iptables".into(),
            helper_image: crate::transfer::HELPER_IMAGE.into(),
            state_dir: state_dir.join("xfer"),
            lan_addr: None,
        });
        Self {
            transfers,
            docker_bin,
            dir: state_dir.join("envs"),
            dns,
            git_bin: "git".into(),
            buildkit_image: build::BUILDKIT_IMAGE.into(),
            osv_image: crate::verify::OSV_IMAGE.into(),
            smoke_target: None,
            subnets: Default::default(),
            locks: Default::default(),
            runs: Default::default(),
            usage: Default::default(),
            work_dir: None,
            switch_grace: Duration::from_secs(20),
            switch_probe: SWITCH_PROBE,
            switches: Default::default(),
        }
    }

    /// Info: (20261219 - Luphia) 記錄建置與沙箱的時間
    pub(crate) fn add_usage(&self, env_id: &str, d: Duration) {
        *self
            .usage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(env_id.to_string())
            .or_default() += d.as_secs().max(1);
    }

    /// Info: (20261219 - Luphia) 取出並清除累計秒數
    pub(crate) fn take_usage(&self, env_id: &str) -> u64 {
        self.usage.lock().unwrap_or_else(|e| e.into_inner()).remove(env_id).unwrap_or(0)
    }

    pub(crate) fn builds_dir(&self, env_id: &str) -> PathBuf {
        match &self.work_dir {
            Some(w) => w.join("builds").join(env_id),
            None => self.dir.with_file_name("builds").join(env_id),
        }
    }

    /// Info: (20261219 - Luphia) 建置快取：有工作目錄時為 `<工作目錄>/bkcache/<環境>`，否則為 Docker volume
    pub(crate) fn cache_source(&self, env_id: &str) -> String {
        match &self.work_dir {
            Some(w) => w.join("bkcache").join(env_id).display().to_string(),
            None => build::cache_volume(env_id),
        }
    }

    /// Info: (20261219 - Luphia) 快取目錄給 rootless BuildKit（uid 1000）寫入；上層工作目錄只有 root 可進入
    async fn prepare_cache(&self, env_id: &str) -> anyhow::Result<()> {
        let Some(w) = &self.work_dir else { return Ok(()) };
        let d = w.join("bkcache").join(env_id);
        tokio::fs::create_dir_all(&d).await?;
        #[cfg(unix)]
        if let Err(e) = std::os::unix::fs::chown(&d, Some(1000), Some(1000)) {
            tracing::warn!(error = %e, dir = %d.display(), "chown build cache failed");
        }
        Ok(())
    }

    /// Info: (20261219 - Luphia) 移除環境的建置快取（目錄與舊的 Docker volume）
    pub(crate) async fn remove_cache(&self, env_id: &str) {
        if let Some(w) = &self.work_dir {
            let _ = tokio::fs::remove_dir_all(w.join("bkcache").join(env_id)).await;
        }
        let _ = self
            .docker(&["volume", "rm", "-f", &build::cache_volume(env_id)], Duration::from_secs(60))
            .await;
    }

    /// Info: (20261219 - Luphia) 進行中驗證的標記（ADR 0018 補充）：agent 啟動時，有標記的驗證環境已中斷
    pub(crate) fn verify_marker(&self, env_id: &str) -> PathBuf {
        self.builds_dir(env_id).join(".caloud-verify-running")
    }

    /// Info: (20261219 - Luphia) 建置前的磁碟檢查：Docker 資料目錄（映像、建置快取）與建置目錄都要有 `MIN_FREE_MB`；
    /// Info: (20261219 - Luphia) 查不到 Docker 資料目錄時不檢查
    async fn check_disk(&self, work: &std::path::Path) -> anyhow::Result<()> {
        let Some(root) = self
            .docker(&["info", "--format", "{{.DockerRootDir}}"], Duration::from_secs(30))
            .await
            .ok()
            .map(|s| PathBuf::from(s.trim()))
            .filter(|r| r.is_absolute())
        else {
            return Ok(());
        };
        let mut free = build::free_mb(&root).await;
        if let Some(f) = build::free_mb(work).await {
            free = Some(free.map_or(f, |x| x.min(f)));
        }
        match free {
            Some(f) if f < build::MIN_FREE_MB => anyhow::bail!(
                "Runner 磁碟空間不足：剩 {:.1} GB，每次建置至少需要 {} GB 可用空間。請 Admin 清理這個節點的磁碟（例如 docker system df）後重試。",
                f as f64 / 1024.0,
                build::MIN_FREE_MB / 1024
            ),
            _ => Ok(()),
        }
    }

    /// Info: (20261219 - Luphia) agent 啟動時：銷毀中斷的驗證環境，移除沒有環境的建置快取與映像；回傳清除的環境
    pub async fn cleanup_interrupted(&self) -> Vec<String> {
        self.reap_caches().await;
        let mut gone = Vec::new();
        if let Ok(mut rd) = tokio::fs::read_dir(self.builds_dir("")).await {
            while let Ok(Some(e)) = rd.next_entry().await {
                let id = e.file_name().to_string_lossy().into_owned();
                if valid_env_id(&id)
                    && tokio::fs::try_exists(self.verify_marker(&id)).await.unwrap_or(false)
                    && matches!(self.destroy(&id).await, AgentMsg::EnvStatus { status, .. } if status == "destroyed")
                {
                    gone.push(id);
                }
            }
        }
        let known = |id: &str| self.dir.join(id).exists() || self.builds_dir(id).exists();
        if let Ok(list) = self
            .docker(&["volume", "ls", "-q", "--filter", "name=caloud-bkcache-"], Duration::from_secs(30))
            .await
        {
            for v in list.split_whitespace() {
                let Some(id) = v.strip_prefix("caloud-bkcache-") else { continue };
                // Info: (20261219 - Luphia) 改用工作目錄後，舊的 Docker volume 快取一律移除
                if valid_env_id(id) && (self.work_dir.is_some() || !known(id)) && !gone.iter().any(|g| g == id) {
                    let _ = self.docker(&["volume", "rm", "-f", v], Duration::from_secs(60)).await;
                    gone.push(id.to_string());
                }
            }
        }
        if let Some(w) = &self.work_dir {
            if let Ok(mut rd) = tokio::fs::read_dir(w.join("bkcache")).await {
                while let Ok(Some(e)) = rd.next_entry().await {
                    let id = e.file_name().to_string_lossy().into_owned();
                    if valid_env_id(&id) && !known(&id) {
                        let _ = tokio::fs::remove_dir_all(e.path()).await;
                        if !gone.iter().any(|g| g == &id) {
                            gone.push(id);
                        }
                    }
                }
            }
        }
        let filter = format!("reference={}*/*", build::IMAGE_PREFIX);
        if let Ok(list) = self
            .docker(
                &["image", "ls", "--format", "{{.Repository}}:{{.Tag}}", "--filter", &filter],
                Duration::from_secs(30),
            )
            .await
        {
            for img in list.split_whitespace() {
                if let Some(id) = image_owner(img).filter(|id| !known(id)) {
                    let _ = self.docker(&["rmi", img], Duration::from_secs(120)).await;
                    if !gone.iter().any(|g| g == id) {
                        gone.push(id.to_string());
                    }
                }
            }
        }
        gone
    }

    pub(crate) fn lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(id.to_string())
            .or_default()
            .clone()
    }

    pub(crate) async fn docker(&self, args: &[&str], timeout: Duration) -> anyhow::Result<String> {
        self.docker_env(args, timeout, &[]).await
    }

    /// Info: (20261219 - Luphia) 帶入行程環境變數（秘密變數，ADR 0019）；值不出現在參數或檔案中
    async fn docker_env(&self, args: &[&str], timeout: Duration, vars: &[EnvValue]) -> anyhow::Result<String> {
        let mut c = Command::new(&self.docker_bin);
        c.args(args).stdin(Stdio::null()).kill_on_drop(true);
        for v in vars {
            c.env(&v.name, &v.value);
        }
        let out = tokio::time::timeout(timeout, c.output())
            .await
            .map_err(|_| anyhow::anyhow!("docker {} 逾時", args.first().unwrap_or(&"")))??;
        if !out.status.success() {
            anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Info: (20261219 - Luphia) `docker compose -p <project> --project-directory <dir> -f compose.yml -f caloud.override.yml <args>`
    pub(crate) async fn compose(&self, env_id: &str, args: &[&str], timeout: Duration) -> anyhow::Result<String> {
        self.compose_env(env_id, args, timeout, &[]).await
    }

    pub(crate) async fn compose_env(&self, env_id: &str, args: &[&str], timeout: Duration, vars: &[EnvValue]) -> anyhow::Result<String> {
        self.compose_files(env_id, false, args, timeout, vars).await
    }

    /// Info: (20261219 - Luphia) slot B 的檔案（ADR 0031）
    fn files_b(&self, env_id: &str) -> (String, String) {
        let dir = self.dir.join(env_id);
        (
            dir.join("compose.b.yml").display().to_string(),
            dir.join("caloud.override.b.yml").display().to_string(),
        )
    }

    /// Info: (20261219 - Luphia) 目前執行中的 slot（ADR 0031）：`b` 或 `a`（沒有記錄）
    pub(crate) fn slot_b_active(&self, env_id: &str) -> bool {
        std::fs::read_to_string(self.dir.join(env_id).join("slot")).is_ok_and(|s| s.trim() == "b")
    }

    fn set_slot(&self, env_id: &str, b: bool) -> std::io::Result<()> {
        let dir = self.dir.join(env_id);
        std::fs::write(dir.join("slot.new"), if b { "b\n" } else { "a\n" })?;
        std::fs::rename(dir.join("slot.new"), dir.join("slot"))
    }
    pub(crate) fn switch_result(&self, id: &str, published: bool) {
        if let Some(notify) = self.switches.lock().unwrap_or_else(|e| e.into_inner()).remove(id) {
            let _ = notify.send(published);
        }
    }

    /// Info: (20261219 - Luphia) `docker compose -p <專案>-b … <args>`（slot B，ADR 0031）
    async fn compose_b(&self, env_id: &str, args: &[&str], timeout: Duration, vars: &[EnvValue]) -> anyhow::Result<String> {
        let dir = self.dir.join(env_id).display().to_string();
        let project = sandbox::project_b(env_id);
        let (c, o) = self.files_b(env_id);
        let mut full = vec!["compose", "-p", &project, "--project-directory", &dir, "-f", &c, "-f", &o];
        full.extend_from_slice(args);
        self.docker_env(&full, timeout, vars).await
    }

    /// Info: (20261219 - Luphia) slot B 的檔案存在時（曾經切到 B）
    fn has_slot_b(&self, env_id: &str) -> bool {
        std::path::Path::new(&self.files_b(env_id).0).exists()
    }

    /// Info: (20261219 - Luphia) `next`：使用 `compose.next.yml`／`caloud.override.next.yml`（發布前任務，ADR 0021）
    fn files(&self, env_id: &str, next: bool) -> (String, String) {
        let dir = self.dir.join(env_id);
        let sfx = if next { ".next" } else { "" };
        (
            dir.join(format!("compose{sfx}.yml")).display().to_string(),
            dir.join(format!("caloud.override{sfx}.yml")).display().to_string(),
        )
    }

    async fn compose_files(&self, env_id: &str, next: bool, args: &[&str], timeout: Duration, vars: &[EnvValue]) -> anyhow::Result<String> {
        let dir = self.dir.join(env_id);
        let project = sandbox::project(env_id);
        let d = dir.display().to_string();
        let (compose_file, override_file) = self.files(env_id, next);
        let mut full = vec![
            "compose",
            "-p",
            &project,
            "--project-directory",
            &d,
            "-f",
            &compose_file,
            "-f",
            &override_file,
        ];
        full.extend_from_slice(args);
        self.docker_env(&full, timeout, vars).await
    }

    /// Info: (20261219 - Luphia) 由控制面送來的部署；索引不可使用自我檢查保留的範圍
    pub async fn deploy(&self, env: &EnvSpec) -> AgentMsg {
        self.deploy_with(env, None).await
    }

    /// Info: (20261219 - Luphia) 同 [`deploy`](Self::deploy)，並把階段與 log 送到 `tx`（ADR 0018）
    pub async fn deploy_with(&self, env: &EnvSpec, tx: Option<&UnboundedSender<AgentMsg>>) -> AgentMsg {
        if env.subnet_index > sandbox::MAX_ALLOC_INDEX {
            return status(&env.id, "failed", Some("網段索引超出範圍。".into()), vec![]);
        }
        self.deploy_inner(env, tx).await
    }

    pub(crate) async fn deploy_unchecked(&self, env: &EnvSpec) -> AgentMsg {
        self.deploy_inner(env, None).await
    }

    async fn deploy_inner(&self, env: &EnvSpec, tx: Option<&UnboundedSender<AgentMsg>>) -> AgentMsg {
        if !valid_env_id(&env.id) {
            return status(&env.id, "failed", Some("環境 ID 格式錯誤。".into()), vec![]);
        }
        let lock = self.lock(&env.id);
        let _guard = lock.lock().await;
        // Info: (20261219 - Luphia) ADR 0039：環境又被派回這個節點，不再是殘留
        let _ = tokio::fs::remove_file(self.fenced_marker(&env.id)).await;
        let stage = |s: &str| {
            if let Some(tx) = tx {
                let _ = tx.send(AgentMsg::EnvStatus {
                    env_id: env.id.clone(),
                    status: "deploying".into(),
                    stage: Some(s.into()),
                    error: None,
                    services: vec![],
                });
            }
        };
        let secrets: Vec<String> = env.vars.iter().map(|v| v.value.clone()).collect();
        let (compose, built) = match &env.source {
            // Info: (20261219 - Luphia) ADR 0049：遷移時沿用搬過來的建置映像，原本建置的服務照樣注入變數
            None => (env.compose.clone(), env.prebuilt.clone()),
            Some(src) => match self.build_source(env, src, tx, &stage).await {
                Ok(c) => c,
                Err((st, e)) => {
                    tracing::warn!(env = %env.id, stage = st, "build failed");
                    let _ = tokio::fs::remove_dir_all(self.builds_dir(&env.id)).await;
                    self.send_usage(tx, "deploy", &env.id, &env.id);
                    return failed_at(&env.id, Some(st), build::mask(&short(&e.to_string()), &secrets));
                }
            },
        };
        // Info: (20261219 - Luphia) ADR 0019：用戶變數只注入從儲存庫建置的服務；ADR 0023：平臺變數也一樣
        let names = inject_names(env);
        let built_names = built.clone();
        let inject: Vec<(String, Vec<String>)> = built.into_iter().map(|s| (s, names.clone())).collect();
        // Info: (20261219 - Luphia) ADR 0021：發布前任務以新設定執行，成功才切換；失敗時舊版繼續執行
        if !env.release.is_empty()
            && validate_with(&compose, Policy::platform(0)).is_ok_and(|doc| {
                !matches!(
                    caloud_orchestrator::handoff::single_writer(&doc, &built_names, &env.public_service),
                    Ok(None)
                )
            })
        {
            return failed_at(&env.id, Some("release"), "單一寫入者交接不可執行發布前任務".into());
        }
        if env.source.is_some() && !env.release.is_empty() {
            stage("release");
            let mut log = Log::new(tx, &env.id, "release").masking(&secrets);
            let res = async {
                self.prepare(env, &compose, &inject, true).await?;
                self.run_release(env, true, &mut log).await
            }
            .await;
            // Info: (20261219 - Luphia) 成功後由 try_deploy 寫入正式檔；next 檔不再需要
            let (c, o) = self.files(&env.id, true);
            let _ = tokio::fs::remove_file(c).await;
            let _ = tokio::fs::remove_file(o).await;
            if let Err(e) = res {
                self.send_usage(tx, "deploy", &env.id, &env.id);
                return failed_at(&env.id, Some("release"), build::mask(&short(&e.to_string()), &secrets));
            }
        }
        if env.source.is_some() || !env.switch_id.is_empty() {
            stage("start");
        }
        self.send_usage(tx, "deploy", &env.id, &env.id);
        // Info: (20261219 - Luphia) ADR 0031：藍綠只在已有執行中的環境、且有建置的服務時
        let blue_green = env.strategy == STRATEGY_BLUE_GREEN;
        if blue_green && (built_names.is_empty() || !self.dir.join(&env.id).join("compose.yml").is_file()) {
            return failed_at(&env.id, Some("start"), "缺少藍綠切換所需的服務或原槽設定，保留舊版".into());
        }
        let res = if blue_green {
            let mut log = Log::new(tx, &env.id, "start").masking(&secrets);
            let mut touched = false;
            let result = self.blue_green(env, &compose, &inject, &built_names, &mut log, &mut touched).await;
            // Info: (20270102 - Luphia) FR-OPS-51 前置條件不符且沒有異動，或已核實回復。失敗狀態送達後才補報。
            if result.is_err() && !touched && tx.is_some() {
                self.record_slot(&env.id, &env.switch_id, false, None).await;
            }
            result
        } else {
            self.deploy_with_subnet(env, &compose, &inject, tx).await
        };
        match res {
            Ok(services) => {
                if let Some(source) = &env.source {
                    self.trim_images(&env.id, Some(&source.commit)).await;
                }
                status(&env.id, "running", None, services)
            }
            Err(e) => {
                let msg = build::mask(&short(&e.to_string()), &secrets);
                tracing::warn!(env = %env.id, error = %msg, "deploy failed");
                failed_at(&env.id, (env.source.is_some() || !env.switch_id.is_empty()).then_some("start"), msg)
            }
        }
    }

    /// Info: (20261219 - Luphia) fetch → build；回傳改寫成 image 的 compose
    async fn build_source(
        &self,
        env: &EnvSpec,
        src: &EnvSource,
        tx: Option<&UnboundedSender<AgentMsg>>,
        stage: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<(String, Vec<String>), (&'static str, anyhow::Error)> {
        self.build_source_with(env, src, tx, stage, None).await
    }

    /// Info: (20261219 - Luphia) `verify`：驗證 ID；log 改送 `VerifyLog`，原始碼保留給之後的階段（ADR 0020）
    pub(crate) async fn build_source_with(
        &self,
        env: &EnvSpec,
        src: &EnvSource,
        tx: Option<&UnboundedSender<AgentMsg>>,
        stage: &(dyn Fn(&str) + Send + Sync),
        verify: Option<&str>,
    ) -> Result<(String, Vec<String>), (&'static str, anyhow::Error)> {
        let work = self.builds_dir(&env.id);
        let repo = work.join("src");
        stage("fetch");
        let secrets: Vec<String> = env.vars.iter().map(|v| v.value.clone()).collect();
        let mut log = Log::new(tx, &env.id, "fetch").for_verify(verify).masking(&secrets);
        log.line(&format!(
            "取得 {} @ {}",
            src.repo_url,
            src.commit.chars().take(12).collect::<String>()
        ));
        self.fetch(src, &repo).await.map_err(|e| ("fetch", e))?;
        log.line("完成");

        stage("build");
        let keep: Vec<String> = env.release.iter().map(|r| r.service.clone()).collect();
        let (mut jobs, compose) = build::plan(&env.compose, &repo, src, &env.id, &keep).map_err(|e| ("build", e))?;
        let mut log = Log::new(tx, &env.id, "build").for_verify(verify).masking(&secrets);
        // Info: (20261219 - Luphia) ADR 0019：build args 的 `${NAME}` 以秘密變數內插
        let values: std::collections::HashMap<String, String> = env.vars.iter().map(|v| (v.name.clone(), v.value.clone())).collect();
        let explicit: Vec<_> = jobs.iter().map(|j| j.args.len()).collect();
        for j in &mut jobs {
            for (k, v) in &mut j.args {
                let (out, missing) = build::interpolate(v, &values);
                for m in missing {
                    log.line(&format!(
                        "⚠ `{}` 的 build arg `{k}` 用到未設定的變數 `{m}`，以空字串建置",
                        j.service
                    ));
                }
                *v = out;
            }
            // Info: (20261219 - Luphia) ADR 0023：平臺變數作為 build arg（Dockerfile 沒有宣告 ARG 時不影響建置）
            for pv in &env.platform_vars {
                if !j.args.iter().any(|(k, _)| k == &pv.name) {
                    j.args.push((pv.name.clone(), pv.value.clone()));
                }
            }
        }
        let authorized = crate::artifacts::permission(src);
        let trusted = authorized.filter(|_| verify.is_some());
        let cache_id = trusted.map_or_else(|| env.id.clone(), |c| format!("trusted-{}", c.scope));
        let approved = self.approved(src).await;
        let mut candidate = crate::artifacts::Manifest {
            commit: src.commit.clone(),
            ..Default::default()
        };
        let mut local = HashMap::<String, String>::new();
        let root_context = repo.canonicalize().map_err(|e| ("build", anyhow::Error::from(e)))?;
        let mut used_caches = std::collections::BTreeSet::new();
        let built: Vec<String> = jobs.iter().map(|j| j.service.clone()).collect();
        let limits = env.build.unwrap_or_default().fit(build::host_cpus());
        let started = std::time::Instant::now();
        let job = async {
            let resolv = work.join("resolv.conf");
            tokio::fs::write(&resolv, sandbox::resolv_conf(&self.dns)).await?;
            for (j, argc) in jobs.iter().zip(explicit) {
                let since = std::time::Instant::now();
                let (input, base, rev, kit) = (j.clone(), repo.clone(), src.commit.clone(), self.buildkit_image.clone());
                let key = tokio::task::spawn_blocking(move || crate::artifacts::fingerprint(&base, &rev, &input, argc, &kit))
                    .await
                    .ok()
                    .and_then(Result::ok);
                let prior = key.as_ref().and_then(|k| approved.images.get(k));
                if let Some(k) = &key {
                    if let Some(id) = local.get(k) {
                        if self.retag(id, &j.tag).await {
                            log.line(&format!("▶ {} · 相同輸入共用映像 {id}", j.service));
                            continue;
                        }
                    }
                }
                // Info: (20261227 - Luphia) FR-CI-12 只核對本機存在且基底可變的候選，遺失時直接建置一次。
                let mut resolve = None;
                let mut missing = false;
                if let (Some(k), Some(id)) = (&key, prior) {
                    let verifying = verify.is_some();
                    if (verifying || approved.commit == src.commit) && self.image_id(id).await.as_deref() != Some(id) {
                        missing = true;
                    } else if verifying && !crate::artifacts::pinned(j) {
                        resolve = Some(id);
                    } else if (verifying || approved.commit == src.commit) && self.retag(id, &j.tag).await {
                        let action = if verifying {
                            "沿用固定基底映像"
                        } else {
                            "晉升已驗證映像"
                        };
                        log.line(&format!("▶ {} · {action} {id} → {}", j.service, j.tag));
                        local.insert(k.clone(), id.clone());
                        continue;
                    }
                }
                let reason = match authorized {
                    None => "本節點無可用驗證授權",
                    Some(c) if c.run.is_none() => "尚無核准的驗證紀錄",
                    _ if approved.images.is_empty() => "本機無驗證索引或索引已過期",
                    _ if key.is_none() => "無法取得建置指紋",
                    _ if prior.is_none() => "輸入指紋未命中",
                    _ if verify.is_none() && approved.commit != src.commit => "驗證版本不符",
                    _ if missing => "本機映像已遺失，略過摘要核對",
                    _ if resolve.is_some() => "需核對可變基底",
                    _ => "映像重新標記失敗",
                };
                log.line(&format!("▶ {} · {reason}，進入建置流程", j.service));
                // Info: (20261219 - Luphia) ADR 0018 補充：空間不足時先說清楚，不讓 apt 等工具在建置中途報錯
                self.check_disk(&work).await?;
                log.line(&format!("▶ 建置 {} → {}", j.service, j.tag));
                let out = work.join("out");
                let _ = tokio::fs::remove_dir_all(&out).await;
                tokio::fs::create_dir_all(&out).await?;
                set_mode(&out, 0o777).await;
                let (df_dir, df_name) = match (&j.inline, &j.dockerfile) {
                    (Some(text), _) => {
                        let d = work.join("inline").join(build::container_name(&env.id, &j.service));
                        tokio::fs::create_dir_all(&d).await?;
                        tokio::fs::write(d.join("Dockerfile"), text).await?;
                        (d, "Dockerfile".to_string())
                    }
                    (None, Some((d, f))) => (d.clone(), f.clone()),
                    (None, None) => anyhow::bail!("service `{}` 沒有 Dockerfile", j.service),
                };
                // Info: (20261227 - Luphia) FR-CI-12 大型子目錄映像不得擠出主程式的編譯快取。
                let cache_id = if trusted.is_some() && j.context != root_context {
                    format!("{cache_id}-sub")
                } else {
                    cache_id.clone()
                };
                used_caches.insert(cache_id.clone());
                self.prepare_cache(&cache_id).await?;
                let cache = self.cache_source(&cache_id);
                let args = build::build_command(limits, j, &env.id, &cache, &self.buildkit_image, &resolv, &df_dir, &df_name, &out);
                if let (Some(_), Some(id), Some(k)) = (trusted, resolve, &key) {
                    log.line(&format!("▶ {} · 核對可變基底與建置結果", j.service));
                    let same = crate::artifacts::resolved(&self.docker_bin, &args, &out, id, &mut log).await;
                    tokio::fs::remove_dir_all(&out).await?;
                    if same && self.retag(id, &j.tag).await {
                        local.insert(k.clone(), id.clone());
                        log.line(&format!(
                            "▶ {} · 快取命中，略過匯出及載入 · {}s",
                            j.service,
                            since.elapsed().as_secs()
                        ));
                        continue;
                    }
                    tokio::fs::create_dir_all(&out).await?;
                    set_mode(&out, 0o777).await;
                    log.line(&format!("▶ {} · 未命中或無法核對，重新匯出", j.service));
                }
                let mut cmd = Command::new(&self.docker_bin);
                cmd.args(&args);
                build::run_progress(cmd, &mut log, Some((&j.service, &out))).await?;
                let tar = out.join("image.tar").display().to_string();
                let mut load = Command::new(&self.docker_bin);
                load.args(["load", "-i", &tar]);
                log.line(&format!("▶ {} · 載入映像", j.service));
                build::run_progress(load, &mut log, Some((&j.service, &out))).await?;
                if let (Some(k), Some(id)) = (key, self.image_id(&j.tag).await) {
                    local.insert(k, id);
                }
                log.line(&format!("▶ {} · 建置完成 · {}s", j.service, since.elapsed().as_secs()));
                let _ = tokio::fs::remove_dir_all(&out).await;
            }
            anyhow::Ok(())
        };
        let res = tokio::time::timeout(BUILD_TIMEOUT, job).await;
        self.add_usage(&env.id, started.elapsed());
        // Info: (20261219 - Luphia) 逾時時 docker CLI 已被終止，建置容器要另外移除
        if res.is_err() {
            for j in &jobs {
                let _ = self
                    .docker(&["rm", "-f", &build::container_name(&env.id, &j.service)], Duration::from_secs(30))
                    .await;
            }
        }
        if verify.is_none() {
            let _ = tokio::fs::remove_dir_all(&work).await;
        } else {
            if trusted.is_some() && res.as_ref().is_ok_and(|r| r.is_ok()) {
                candidate.images = local.into_iter().collect();
                if let Ok(bytes) = serde_json::to_vec(&candidate) {
                    let _ = tokio::fs::write(work.join("candidate.json"), bytes).await;
                }
            }
            let _ = tokio::fs::remove_dir_all(work.join("out")).await;
            let _ = tokio::fs::remove_dir_all(work.join("inline")).await;
        }
        // Info: (20261220 - Luphia) FR-CI-09 未動用 BuildKit 時不需整理。
        for cache_id in used_caches.into_iter().filter(|_| verify.is_none() || trusted.is_some()) {
            let keep = if trusted.is_some() { 17180 } else { build::CACHE_KEEP_MB };
            let pool = if cache_id.ends_with("-sub") { "子目錄" } else { "主要" };
            log.line(&format!("▶ 整理{pool}建置快取（保留 {keep} MB）"));
            let args = build::prune_command(&self.cache_source(&cache_id), &self.buildkit_image, keep);
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            if let Err(e) = self.docker(&refs, Duration::from_secs(300)).await {
                log.line(&format!("⚠ 整理建置快取失敗：{}", short(&e.to_string())));
            }
        }
        match res {
            Err(_) => Err(("build", anyhow::anyhow!("建置超過 20 分鐘，已中止。"))),
            Ok(Err(e)) => Err(("build", e)),
            Ok(Ok(())) => {
                if jobs.is_empty() {
                    log.line("沒有需要建置的服務");
                }
                Ok((compose, built))
            }
        }
    }

    pub(crate) async fn fetch(&self, src: &EnvSource, repo: &std::path::Path) -> anyhow::Result<()> {
        use caloud_orchestrator::git::{fetch_repo, fetch_repo_with_auth};
        let get = |r: Option<String>| {
            let r = r.clone();
            async move {
                match &src.auth_header {
                    Some(h) => fetch_repo_with_auth(&self.git_bin, repo, &src.repo_url, r.as_deref(), h).await,
                    None => fetch_repo(&self.git_bin, repo, &src.repo_url, r.as_deref()).await,
                }
            }
        };
        // Info: (20261219 - Luphia) 先以 commit 取得；不支援時改取分支再比對
        let fetched = match get(Some(src.commit.clone())).await {
            Ok(f) => f,
            Err(e) if src.git_ref.is_some() => {
                tracing::debug!(error = %e, "fetch by commit failed, trying ref");
                get(src.git_ref.clone()).await?
            }
            Err(e) => return Err(e),
        };
        if !fetched.commit.is_empty() && !src.commit.is_empty() && fetched.commit != src.commit {
            anyhow::bail!(
                "取得的版本 {} 與預期的 {} 不同，請重新部署。",
                fetched.commit.chars().take(12).collect::<String>(),
                src.commit.chars().take(12).collect::<String>()
            );
        }
        Ok(())
    }

    /// Info: (20261219 - Luphia) 每個服務只保留最近的映像（ADR 0018）
    async fn trim_images(&self, env_id: &str, current: Option<&str>) {
        let filter = format!("reference={}{env_id}/*", build::IMAGE_PREFIX);
        let Ok(out) = self
            .docker(
                &["image", "ls", "--filter", &filter, "--format", "{{.Repository}}:{{.Tag}}"],
                Duration::from_secs(30),
            )
            .await
        else {
            return;
        };
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut tags: Vec<_> = out.lines().map(str::trim).filter(|l| image_owner(l) == Some(env_id)).collect();
        // Info: (20261226 - Luphia) FR-CI-09 晉升或回退後，目前版本的映像建立時間可能較早。
        let keep = if let Some(commit) = current {
            let tag = build::image_tag(env_id, "svc", commit);
            let suffix = &tag[tag.rfind(':').expect("image tag")..];
            tags.sort_by_key(|name| !name.ends_with(suffix));
            build::KEEP_IMAGES
        } else {
            0
        };
        for img in tags {
            let repo = img.rsplit_once(':').map(|(r, _)| r).unwrap_or(img).to_string();
            let n = seen.entry(repo).or_default();
            *n += 1;
            if *n > keep {
                let _ = self.docker(&["rmi", img], Duration::from_secs(60)).await;
            }
        }
    }

    pub(crate) async fn try_deploy(
        &self,
        env: &EnvSpec,
        compose_yaml: &str,
        inject: &[(String, Vec<String>)],
    ) -> anyhow::Result<Vec<EnvService>> {
        let mut services = self.prepare(env, compose_yaml, inject, false).await?;
        // Info: (20261219 - Luphia) ADR 0031：先停後啟一律回到 slot A
        if self.has_slot_b(&env.id) {
            let _ = self.compose_b(&env.id, &["down", "--remove-orphans"], DEPLOY_TIMEOUT, &[]).await;
            self.set_slot(&env.id, false)?;
        }
        self.compose_env(&env.id, &["up", "-d", "--wait", "--remove-orphans"], DEPLOY_TIMEOUT, &proc_env(env))
            .await?;
        self.fill_images(&env.id, &mut services).await;
        Ok(services)
    }

    /// Info: (20261219 - Luphia) ADR 0023：容器實際的映像；slot B 的服務以 B 專案為準（ADR 0031）
    async fn fill_images(&self, env_id: &str, services: &mut [EnvService]) {
        let mut images = HashMap::new();
        if let Ok(out) = self
            .compose(env_id, &["ps", "-a", "--format", "json"], Duration::from_secs(30))
            .await
        {
            images.extend(container_images(&out));
        }
        if self.slot_b_active(env_id) {
            if let Ok(out) = self
                .compose_b(env_id, &["ps", "-a", "--format", "json"], Duration::from_secs(30), &[])
                .await
            {
                images.extend(container_images(&out));
            }
        }
        for s in services {
            s.image = images.get(&s.name).cloned();
        }
    }

    // Info: (20261227 - Luphia) FR-ENV-10 每次操作明確指向 A 或 B，切換前不改 active slot。
    async fn slot_command(&self, id: &str, b: bool, args: &[&str], vars: &[EnvValue]) -> anyhow::Result<()> {
        if b {
            self.compose_b(id, args, DEPLOY_TIMEOUT, vars).await?;
        } else {
            self.compose_env(id, args, DEPLOY_TIMEOUT, vars).await?;
        }
        Ok(())
    }

    /// Info: (20261219 - Luphia) 藍綠（ADR 0031）：建置的服務在另一個 slot 啟動、探測成功後回報（控制面隨即切換路由），
    /// Info: (20261219 - Luphia) 寬限後移除舊 slot。失敗時移除新 slot，舊版不受影響
    async fn blue_green(
        &self,
        env: &EnvSpec,
        compose_yaml: &str,
        inject: &[(String, Vec<String>)],
        built: &[String],
        log: &mut Log<'_>,
        touched: &mut bool,
    ) -> anyhow::Result<Vec<EnvService>> {
        let to_b = !self.slot_b_active(&env.id);
        log.line(&format!(
            "▶ 藍綠：在 slot {} 啟動 {}",
            if to_b { "B" } else { "A" },
            built.join("、")
        ));
        let vars = proc_env(env);
        let (main_c, main_o) = self.files(&env.id, false);
        let backup = (tokio::fs::read(&main_c).await.ok(), tokio::fs::read(&main_o).await.ok());
        // Info: (20261227 - Luphia) FR-ENV-10 單例必須跟著新槽位的 extra_hosts，探測前不可啟動第二份。
        let validated = validate_with(compose_yaml, Policy::platform(0)).map_err(|e| anyhow::anyhow!(e))?;
        use caloud_orchestrator::handoff;
        let mut solo = sandbox::singletons(&validated, &env.public_service).map_err(anyhow::Error::msg)?;
        let followers = handoff::followers(&validated, built, &env.public_service).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(followers.is_empty() || !env.switch_id.is_empty(), "背景交接需要路由確認");
        solo.extend(followers);
        anyhow::ensure!(
            solo.is_empty() || (env.public_port > 0 && built.contains(&env.public_service) && solo.iter().all(|s| !built.contains(s))),
            "交接單例需要可探測的建置入口"
        );
        let mut moving = built.to_vec();
        moving.extend(solo.iter().cloned());
        // Info: (20261231 - Luphia) FR-ENV-26 直接檢查目前在使用的槽位，不能把已經切到 B 的服務當成固定服務留下。
        let main = backup.0.as_deref().ok_or_else(|| anyhow::anyhow!("缺少原槽版本"))?;
        let old = validate_with(std::str::from_utf8(main)?, Policy::platform(0)).map_err(anyhow::Error::msg)?;
        handoff::check_fixed(&old, &validated, &moving).map_err(anyhow::Error::msg)?;
        let fixed: Vec<_> = old.services.iter().filter(|s| !moving.contains(s)).cloned().collect();
        // Info: (20261231 - Luphia) FR-ENV-25 只接受已發布入口本身的 IP。漏收回覆時，不能覆蓋仍在接收流量的槽位。
        if !env.switch_id.is_empty() {
            let net = EnvNet::new(env.subnet_index).ok_or_else(|| anyhow::anyhow!("網段索引超出範圍"))?;
            let ip = env.published_ip.parse::<std::net::Ipv4Addr>()?;
            let index = old
                .services
                .iter()
                .position(|s| s == &env.public_service)
                .ok_or_else(|| anyhow::anyhow!("找不到原入口"))?;
            let active = if !to_b && moving.contains(&env.public_service) {
                net.service_ip_b(index)
            } else {
                net.service_ip(index)
            };
            if active != Some(ip) {
                *touched = true;
                anyhow::bail!("已發布的 IP 與本機執行槽位不一致，保留兩槽，請確認路由");
            }
        }
        if !to_b {
            let active: serde_yaml::Value = serde_yaml::from_slice(&tokio::fs::read(self.files_b(&env.id).0).await?)?;
            let services = active["services"].as_mapping().ok_or_else(|| anyhow::anyhow!("缺少 B 槽服務"))?;
            anyhow::ensure!(
                services.len() == moving.len() && moving.iter().all(|s| services.contains_key(s.as_str())),
                "B 槽服務清單不符，保留原版"
            );
        }
        let mut writer = match handoff::single_writer(&validated, built, &env.public_service).map_err(anyhow::Error::msg)? {
            Some(plan) => {
                handoff::writer_transition(&old, &validated, &moving, &env.public_service, &plan).map_err(anyhow::Error::msg)?;
                Some(
                    writer::Writer::new(self, env, log, plan, &moving, to_b)
                        .await?
                        .legacy(&old.doc, &validated.doc, &env.kind),
                )
            }
            None => None,
        };
        for doc in [&old.doc, &validated.doc] {
            anyhow::ensure!(handoff::fixed_dependencies(doc, &moving).is_empty(), "固定服務仍相依於切換服務");
            anyhow::ensure!(
                writer.is_some() || handoff::writer(doc, built).is_none(),
                "建置服務的具名卷不可同時寫入"
            );
        }
        let mut stopped = false;
        *touched = true;
        let started = async {
            let services = if to_b {
                self.prepare_slot(env, compose_yaml, inject, Some(&moving)).await?
            } else {
                self.prepare(env, compose_yaml, inject, false).await?
            };
            let mut args = vec!["up", "-d", "--wait", "--no-deps"];
            if let Some(w) = &mut writer {
                self.slot_command(&env.id, to_b, &["config", "--quiet"], &vars).await?;
                // Info: (20270101 - Luphia) FR-ENV-26 冷拉取和驗證必須早於排空。建置映像已由 Runner 產生。
                for name in &moving {
                    let image = validated.doc["services"][name.as_str()]["image"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("無法辨識交接映像"))?;
                    if self
                        .docker(&["image", "inspect", "--format", "{{.Id}}", image], Duration::from_secs(8))
                        .await
                        .is_err()
                    {
                        anyhow::ensure!(!built.contains(name), "找不到已建置映像");
                        self.slot_command(&env.id, to_b, &["pull", name], &vars).await?;
                    }
                }
                log.line("排空入口，確認原寫入者退出後才啟動新版");
                stopped = true;
                w.stop(self, &vars).await?;
                args.extend(["--wait-timeout", "20", "--pull", "never", "--no-build", env.public_service.as_str()]);
            } else if to_b && solo.is_empty() {
                args = vec!["up", "-d", "--wait", "--remove-orphans"];
            } else {
                args.extend(built.iter().map(String::as_str));
            }
            self.slot_command(&env.id, to_b, &args, &vars).await?;
            let candidate = if env.public_port > 0 && built.contains(&env.public_service) {
                let ip = services
                    .iter()
                    .find(|s| s.name == env.public_service)
                    .map(|s| s.ip.clone())
                    .unwrap_or_default();
                anyhow::ensure!(!ip.is_empty(), "候選入口沒有 IP");
                let path = if env.switch_path.is_empty() { "/" } else { &env.switch_path };
                let host = env
                    .platform_vars
                    .iter()
                    .find(|v| v.name == "CALOUD_HOST")
                    .map_or("localhost", |v| v.value.as_str());
                let target = self.smoke_target.clone().unwrap_or_else(|| format!("{ip}:{}", env.public_port));
                log.line(&format!("等待 {} 的 HTTP 入口連續兩次就緒", env.public_service));
                let within = if writer.is_some() {
                    self.switch_probe.min(Duration::from_secs(15))
                } else {
                    self.switch_probe
                };
                probe_switch(&target, host, path, within).await?;
                Some((target, host, path))
            } else {
                None
            };
            if !solo.is_empty() {
                log.line("入口探測通過，交接背景單例");
                if writer.is_none() {
                    let mut stop = vec!["stop"];
                    stop.extend(solo.iter().rev().map(String::as_str));
                    stopped = true;
                    self.slot_command(&env.id, !to_b, &stop, &vars).await?;
                }
                for service in &solo {
                    let mut args = vec!["up", "-d", "--wait", "--no-deps"];
                    if writer.is_some() {
                        args.extend(["--wait-timeout", "15", "--pull", "never", "--no-build"]);
                    }
                    args.push(service);
                    self.slot_command(&env.id, to_b, &args, &vars).await?;
                }
                // Info: (20261231 - Luphia) FR-ENV-26 交接期間入口也可能失效。只有新背景服務啟動後仍連續就緒才能通知發布。
                if let Some((target, host, path)) = candidate {
                    log.line("背景單例已啟動，再次核對候選入口");
                    probe_switch(&target, host, path, self.switch_probe.min(Duration::from_secs(10))).await?;
                }
            }
            let dir = self.dir.join(&env.id);
            if let Some(w) = &writer {
                w.check_new(self).await?;
            }
            std::fs::write(dir.join("switch-id"), &env.switch_id)?;
            self.set_slot(&env.id, to_b)?;
            anyhow::Ok(services)
        }
        .await;
        let mut services = match started {
            Ok(s) => s,
            Err(e) => {
                log.line("✗ 新版沒有啟動，清除候選槽位並保留舊入口");
                let mut clean = if to_b {
                    vec!["down", "--remove-orphans"]
                } else {
                    vec!["rm", "-sf"]
                };
                if !to_b {
                    clean.extend(moving.iter().map(String::as_str));
                }
                let cleanup = self.slot_command(&env.id, to_b, &clean, &vars).await;
                let removed = cleanup.is_ok();
                if !to_b {
                    if let (Some(c), Some(o)) = backup {
                        tokio::fs::write(&main_c, c).await?;
                        tokio::fs::write(&main_o, o).await?;
                    }
                }
                if stopped {
                    cleanup.map_err(|err| anyhow::anyhow!("{e}；候選單例清除失敗，避免重複啟動：{err}"))?;
                    if let Some(w) = &writer {
                        w.restore(self)
                            .await
                            .map_err(|err| anyhow::anyhow!("{e}；原寫入者回復待確認：{err}"))?;
                        return Err(e);
                    }
                    let mut restore = vec!["start"];
                    restore.extend(solo.iter().map(String::as_str));
                    self.slot_command(&env.id, !to_b, &restore, &vars)
                        .await
                        .map_err(|err| anyhow::anyhow!("{e}；原單例恢復失敗：{err}"))?;
                }
                if removed
                    && writer.is_none()
                    && !env.switch_id.is_empty()
                    && log.tx.is_some()
                    && self.slot_absent(&env.id, to_b, &fixed).await
                {
                    *touched = false;
                }
                return Err(e);
            }
        };
        let switch_id = env.switch_id.clone();
        let ack = if switch_id.is_empty() {
            None
        } else {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.switches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(switch_id.clone(), tx);
            Some(rx)
        };
        if writer.is_some() {
            log.line("✓ 新寫入者已就緒，等待入口確認後移除舊容器");
        } else {
            log.line(&format!("✓ 新版已就緒，路由切換後保留舊版 {} 秒", self.switch_grace.as_secs()));
        }
        self.fill_images(&env.id, &mut services).await;
        // Info: (20261219 - Luphia) 回報後（路由切換）再移除舊 slot；排在這次部署的鎖之後，下一個操作之前
        let runner = self.clone();
        let id = env.id.clone();
        let old = moving;
        let lock = self.lock(&env.id);
        let receipt = log.tx.cloned().filter(|_| !switch_id.is_empty() && writer.is_none());
        tokio::spawn(async move {
            let published = if let Some(rx) = ack {
                match tokio::time::timeout(Duration::from_secs(900), rx).await {
                    Ok(Ok(value)) => value,
                    _ => {
                        runner.switches.lock().unwrap_or_else(|e| e.into_inner()).remove(&switch_id);
                        tracing::warn!(env=%id,"route publication unconfirmed, retaining previous slot");
                        return;
                    }
                }
            } else {
                true
            };
            if published && writer.is_none() {
                tokio::time::sleep(runner.switch_grace).await;
            }
            let _guard = lock.lock().await;
            // Info: (20261219 - Luphia) 期間又部署過（slot 已改變）就不動
            if runner.slot_b_active(&id) != to_b
                || std::fs::read_to_string(runner.dir.join(&id).join("switch-id")).ok().as_ref() != Some(&switch_id)
            {
                return;
            }
            // Info: (20261231 - Luphia) FR-ENV-25 A negative acknowledgement never retires the live slot.
            if !published {
                let mut clean = if to_b {
                    vec!["down", "--remove-orphans"]
                } else {
                    vec!["rm", "-sf"]
                };
                if !to_b {
                    clean.extend(old.iter().map(String::as_str));
                }
                if let Err(error) = runner.slot_command(&id, to_b, &clean, &vars).await {
                    tracing::error!(%error,"candidate cleanup failed");
                    return;
                }
                if !to_b {
                    if let (Some(c), Some(o)) = backup {
                        if tokio::fs::write(&main_c, c).await.is_err() || tokio::fs::write(&main_o, o).await.is_err() {
                            tracing::error!("original compose restore failed");
                            return;
                        }
                    }
                }
                if let Some(w) = &writer {
                    if let Err(error) = w.restore(&runner).await {
                        tracing::error!(%error,"rollback unconfirmed");
                    }
                    return;
                }
                if stopped {
                    let mut restore = vec!["start"];
                    restore.extend(solo.iter().map(String::as_str));
                    if let Err(error) = runner.slot_command(&id, !to_b, &restore, &vars).await {
                        tracing::error!(%error,"singleton restore failed");
                        return;
                    }
                }
                if let Err(error) = runner.set_slot(&id, !to_b) {
                    tracing::error!(%error,"slot restore failed");
                    return;
                }
            } else {
                let mut args = if to_b {
                    vec!["rm", "-sf"]
                } else {
                    vec!["down", "--remove-orphans"]
                };
                if to_b {
                    args.extend(old.iter().map(String::as_str));
                }
                if runner.slot_command(&id, !to_b, &args, &vars).await.is_err() {
                    tracing::error!(env=%id,"previous slot cleanup failed");
                    return;
                }
            }
            // Info: (20270102 - Luphia) FR-OPS-51 晚到的發布、清理錯誤及遺留容器均不得回報成功。
            if let Some(tx) = receipt {
                if runner.slot_absent(&id, if published { !to_b } else { to_b }, &fixed).await {
                    runner.record_slot(&id, &switch_id, published, Some(&tx)).await;
                }
            }
        });
        Ok(services)
    }

    /// Info: (20261219 - Luphia) 送出建置用量（ADR 0021）
    pub(crate) fn send_usage(&self, tx: Option<&UnboundedSender<AgentMsg>>, kind: &str, env_id: &str, id: &str) {
        let secs = self.take_usage(env_id);
        if let (Some(tx), true) = (tx, secs > 0) {
            let _ = tx.send(AgentMsg::BuildUsage {
                kind: kind.into(),
                id: id.into(),
                secs,
            });
        }
    }

    /// Info: (20261219 - Luphia) 發布前任務：`docker compose run --rm -T <service> [sh -c <command>]`，逾時 10 分鐘（ADR 0021）
    pub(crate) async fn run_release(&self, env: &EnvSpec, next: bool, log: &mut Log<'_>) -> anyhow::Result<()> {
        let dir = self.dir.join(&env.id);
        let project = sandbox::project(&env.id);
        let (c, o) = self.files(&env.id, next);
        // Info: (20261226 - Luphia) FR-CI-11 不修改正在服務或供銷毀使用的 override。
        let original = tokio::fs::read_to_string(&o).await?;
        let job = dir.join("caloud.release.yml");
        for t in &env.release {
            let overlay = sandbox::release_override(&original, &t.service).map_err(anyhow::Error::msg)?;
            tokio::fs::write(&job, overlay).await?;
            log.line(&format!(
                "▶ {}{}",
                t.service,
                t.command.as_deref().map(|c| format!("：{c}")).unwrap_or_default()
            ));
            let mut cmd = Command::new(&self.docker_bin);
            cmd.args(["compose", "-p", &project, "--project-directory"])
                .arg(&dir)
                .args(["-f", &c, "-f"])
                .arg(&job)
                .args(["run", "--rm", "-T"]);
            // Info: (20261231 - Luphia) FR-ENV-26 禁止發布任務不經交接便啟動相依服務。
            if next && env.strategy == STRATEGY_BLUE_GREEN {
                cmd.arg("--no-deps");
            }
            cmd.arg(&t.service);
            if let Some(command) = &t.command {
                cmd.args(["sh", "-c", command]);
            }
            for v in proc_env(env) {
                cmd.env(&v.name, &v.value);
            }
            let result = tokio::time::timeout(RELEASE_TIMEOUT, build::run_logged(cmd, log)).await;
            let _ = tokio::fs::remove_file(&job).await;
            result
                .map_err(|_| anyhow::anyhow!("發布前任務 `{}` 超過 10 分鐘，已中止。", t.service))?
                .map_err(|e| anyhow::anyhow!("發布前任務 `{}` 失敗：{e}", t.service))?;
        }
        Ok(())
    }

    /// Info: (20261219 - Luphia) 檢查並寫入 compose、override、resolv.conf；`next` 時寫到 `*.next.yml`
    pub(crate) async fn prepare(
        &self,
        env: &EnvSpec,
        compose_yaml: &str,
        inject: &[(String, Vec<String>)],
        next: bool,
    ) -> anyhow::Result<Vec<EnvService>> {
        self.prepare_files(env, compose_yaml, inject, next, None).await
    }

    /// Info: (20261219 - Luphia) slot B（ADR 0031）：寫入 `compose.b.yml`、`caloud.override.b.yml`
    async fn prepare_slot(
        &self,
        env: &EnvSpec,
        compose_yaml: &str,
        inject: &[(String, Vec<String>)],
        slot_b: Option<&[String]>,
    ) -> anyhow::Result<Vec<EnvService>> {
        self.prepare_files(env, compose_yaml, inject, false, slot_b).await
    }

    async fn prepare_files(
        &self,
        env: &EnvSpec,
        compose_yaml: &str,
        inject: &[(String, Vec<String>)],
        next: bool,
        slot_b: Option<&[String]>,
    ) -> anyhow::Result<Vec<EnvService>> {
        // Info: (20261219 - Luphia) 控制面已檢查過；agent 再以同一份平臺政策檢查一次（docs/07）
        let compose = validate_with(compose_yaml, Policy::platform(0)).map_err(|e| anyhow::anyhow!("{e}"))?;
        if !compose.services.contains(&env.public_service) {
            anyhow::bail!("compose 中沒有服務 `{}`", env.public_service);
        }
        let net = EnvNet::new(env.subnet_index).ok_or_else(|| anyhow::anyhow!("網段索引超出範圍"))?;
        // Info: (20261219 - Luphia) ADR 0025：控制面依專案上限決定的各服務資源
        let mut per: Vec<(String, Limits)> = env
            .limits
            .iter()
            .map(|l| {
                (
                    l.service.clone(),
                    Limits {
                        memory_mb: l.memory_mb.max(64),
                        cpus: (l.cpu_millis.max(100) as f64) / 1000.0,
                        gpu: gpu_of(env, &l.service),
                        ..Limits::default()
                    },
                )
            })
            .collect();
        // Info: (20261219 - Luphia) ADR 0047：分到卡、但沒有列在 limits 的 GPU 服務
        let missing: Vec<_> = env.gpus.iter().filter(|g| !per.iter().any(|(s, _)| *s == g.service)).collect();
        for g in missing {
            per.push((
                g.service.clone(),
                Limits {
                    gpu: Some((g.index, g.memory_mb)),
                    ..Limits::default()
                },
            ));
        }
        let overlay =
            sandbox::env_override_slot(&env.id, &compose, &net, Limits::default(), &per, inject, slot_b).map_err(|e| anyhow::anyhow!(e))?;
        let overlay = crate::tpm::overlay(env, &compose, overlay).await?;
        crate::tpm::pull_approved(self, env, &compose).await?;
        let dir = self.dir.join(&env.id);
        tokio::fs::create_dir_all(&dir).await?;
        let (c, o) = match slot_b {
            Some(_) => self.files_b(&env.id),
            None => self.files(&env.id, next),
        };
        let base = match slot_b {
            Some(b) => sandbox::slot_b_compose(&env.id, &compose, b).map_err(|e| anyhow::anyhow!(e))?,
            None => compose_yaml.to_string(),
        };
        tokio::fs::write(&c, base).await?;
        tokio::fs::write(&o, overlay).await?;
        tokio::fs::write(dir.join("resolv.conf"), sandbox::resolv_conf(&self.dns)).await?;
        Ok(sandbox::slot_ips(&compose, &net, slot_b)
            .into_iter()
            .map(|(name, ip)| EnvService {
                name,
                ip: ip.to_string(),
                image: None,
            })
            .collect())
    }

    /// Info: (20261219 - Luphia) 停止並刪除環境與其 volume
    /// Info: (20261219 - Luphia) 殘留標記：內容為停止時間（Unix 秒），ADR 0039
    fn fenced_marker(&self, env_id: &str) -> PathBuf {
        self.dir.join(env_id).join("fenced")
    }

    /// Info: (20261219 - Luphia) 節點上有 compose 檔的環境
    async fn local_envs(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(mut rd) = tokio::fs::read_dir(&self.dir).await {
            while let Ok(Some(e)) = rd.next_entry().await {
                let id = e.file_name().to_string_lossy().into_owned();
                if valid_env_id(&id) && tokio::fs::try_exists(self.dir.join(&id).join("compose.yml")).await.unwrap_or(false) {
                    out.push(id);
                }
            }
        }
        out.sort();
        out
    }

    /// Info: (20261219 - Luphia) FR-OPS-21：停止不在 `keep` 清單內的環境（已搬到其他節點，或控制面已沒有紀錄），保留 volume 並記下時間。
    /// Info: (20261219 - Luphia) 進行中的驗證不動。回傳目前所有殘留環境
    pub async fn fence(&self, keep: &[String]) -> Vec<Orphan> {
        for id in self.local_envs().await {
            if keep.contains(&id)
                || tokio::fs::try_exists(self.verify_marker(&id)).await.unwrap_or(false)
                || tokio::fs::try_exists(self.fenced_marker(&id)).await.unwrap_or(false)
            {
                continue;
            }
            self.fence_one(&id).await;
        }
        self.orphans().await
    }

    /// Info: (20261219 - Luphia) 停止一個不再屬於這個節點的環境並記下時間；沒停成功就不標記，下次連線再試
    async fn fence_one(&self, id: &str) {
        let lock = self.lock(id);
        let _guard = lock.lock().await;
        let mut res = self.compose(id, &["stop"], DEPLOY_TIMEOUT).await;
        if res.is_ok() && self.has_slot_b(id) {
            res = self.compose_b(id, &["stop"], DEPLOY_TIMEOUT, &[]).await;
        }
        match res {
            Ok(_) => {
                tracing::warn!(env = %id, "environment no longer belongs to this node; stopped");
                let _ = tokio::fs::write(self.fenced_marker(id), caloud_core::now().to_string()).await;
            }
            Err(e) => tracing::error!(env = %id, error = %e, "failed to stop orphan environment"),
        }
    }

    /// Info: (20261219 - Luphia) FR-OPS-22：環境已遷移到其他節點（ADR 0048）：停止並標為殘留環境（保留 volume），回傳目前所有殘留環境
    pub async fn release(&self, env_id: &str) -> Vec<Orphan> {
        if valid_env_id(env_id)
            && tokio::fs::try_exists(self.dir.join(env_id).join("compose.yml"))
                .await
                .unwrap_or(false)
            && !tokio::fs::try_exists(self.fenced_marker(env_id)).await.unwrap_or(false)
        {
            self.fence_one(env_id).await;
        }
        self.orphans().await
    }

    /// Info: (20261219 - Luphia) 目前的殘留環境與停止時間
    pub async fn orphans(&self) -> Vec<Orphan> {
        let mut out = Vec::new();
        for id in self.local_envs().await {
            if let Ok(t) = tokio::fs::read_to_string(self.fenced_marker(&id)).await {
                out.push(Orphan {
                    env_id: id,
                    stopped_at: t.trim().parse().unwrap_or_default(),
                });
            }
        }
        out
    }

    /// Info: (20261219 - Luphia) 刪除停止超過 7 天的殘留環境（含 volume）；回傳（是否有刪除、剩下的殘留）
    pub async fn purge_orphans(&self, now: i64) -> (bool, Vec<Orphan>) {
        let mut removed = false;
        for o in self.orphans().await {
            if now - o.stopped_at >= ORPHAN_TTL_SECS {
                tracing::info!(env = %o.env_id, "orphan environment expired; removing");
                self.destroy(&o.env_id).await;
                removed = true;
            }
        }
        (removed, self.orphans().await)
    }

    /// Info: (20261219 - Luphia) 暫停（ADR 0026）：停止容器，保留容器與 volume
    pub async fn stop(&self, env_id: &str) -> AgentMsg {
        self.stop_start(env_id, true).await
    }

    /// Info: (20261219 - Luphia) 恢復（ADR 0026）：以原容器啟動，不重建
    pub async fn start(&self, env_id: &str) -> AgentMsg {
        self.stop_start(env_id, false).await
    }

    async fn stop_start(&self, env_id: &str, stop: bool) -> AgentMsg {
        let stage = if stop { "pause" } else { "resume" };
        if !valid_env_id(env_id) {
            return failed_at(env_id, Some(stage), "環境 ID 格式錯誤。".into());
        }
        let lock = self.lock(env_id);
        let _guard = lock.lock().await;
        if !tokio::fs::try_exists(self.dir.join(env_id).join("compose.yml"))
            .await
            .unwrap_or(false)
        {
            return failed_at(env_id, Some(stage), "節點上找不到這個環境。".into());
        }
        let verb = if stop { "stop" } else { "start" };
        let mut res = self.compose(env_id, &[verb], DEPLOY_TIMEOUT).await;
        // Info: (20261219 - Luphia) ADR 0031：slot B 的建置服務也一起停止、啟動
        if res.is_ok() && self.slot_b_active(env_id) {
            res = self.compose_b(env_id, &[verb], DEPLOY_TIMEOUT, &[]).await;
        }
        match res {
            Ok(_) => status(env_id, if stop { "paused" } else { "resumed" }, None, vec![]),
            Err(e) => failed_at(env_id, Some(stage), short(&e.to_string())),
        }
    }

    // Info: (20261228 - Luphia) FR-OPS-42 Old drafts cannot be interpolated even for down.
    async fn destroy_compose(&self, env_id: &str) -> anyhow::Result<String> {
        let dir = self.dir.join(env_id);
        let raw = tokio::fs::read_to_string(dir.join("compose.yml")).await?;
        let down = ["down", "-v", "--remove-orphans"];
        if let Some(plan) = teardown_plan(&raw)? {
            let file = dir.join("teardown.yml");
            tokio::fs::write(&file, plan).await?;
            let (_, overlay) = self.files(env_id, false);
            let project = sandbox::project(env_id);
            let mut args = vec![
                "compose",
                "-p",
                &project,
                "-f",
                file.to_str().ok_or_else(|| anyhow::anyhow!("invalid teardown path"))?,
                "-f",
                &overlay,
            ];
            args.extend(down);
            let result = self.docker(&args, DEPLOY_TIMEOUT).await?;
            let filter = format!("label=com.docker.compose.project={project}");
            let remaining = self
                .docker(&["volume", "ls", "-q", "--filter", &filter], Duration::from_secs(10))
                .await?;
            anyhow::ensure!(remaining.trim().is_empty(), "TPM 環境仍有未移除的資料卷");
            return Ok(result);
        }
        self.compose(env_id, &down, DEPLOY_TIMEOUT).await
    }

    pub async fn destroy(&self, env_id: &str) -> AgentMsg {
        if !valid_env_id(env_id) {
            return status(env_id, "failed", Some("環境 ID 格式錯誤。".into()), vec![]);
        }
        let lock = self.lock(env_id);
        let _guard = lock.lock().await;
        let dir = self.dir.join(env_id);
        // Info: (20261219 - Luphia) ADR 0031：slot B 先移除（volume 屬於主專案，主專案 down -v 時刪除）
        if self.has_slot_b(env_id) {
            let _ = self.compose_b(env_id, &["down", "--remove-orphans"], DEPLOY_TIMEOUT, &[]).await;
        }
        let res = match tokio::fs::try_exists(dir.join("compose.yml")).await {
            Err(e) => Err(e.into()),
            Ok(true) => self.destroy_compose(env_id).await,
            Ok(false) => {
                let p = sandbox::project(env_id);
                self.docker(&["compose", "-p", &p, "down", "-v", "--remove-orphans"], DEPLOY_TIMEOUT)
                    .await
            }
        };
        match res {
            Ok(_) => {
                if let Err(e) = self.confirm_network_removed(env_id).await {
                    return status(env_id, "failed", Some(short(&e.to_string())), vec![]);
                }
                for path in [self.builds_dir(env_id), dir] {
                    if let Err(e) = tokio::fs::remove_dir_all(path).await {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            return status(env_id, "failed", Some(short(&e.to_string())), vec![]);
                        }
                    }
                }
                // Info: (20261226 - Luphia) FR-CI-09 禁止按 ID 強制刪除，避免一併清掉已驗證與正式標籤。
                self.trim_images(env_id, None).await;
                self.remove_cache(env_id).await;
                status(env_id, "destroyed", None, vec![])
            }
            Err(e) => status(env_id, "failed", Some(short(&e.to_string())), vec![]),
        }
    }
}

// Info: (20261228 - Luphia) FR-OPS-42 Only retain static, project-scoped volume references.
fn teardown_plan(raw: &str) -> anyhow::Result<Option<String>> {
    use serde_yaml::Value;
    if !caloud_orchestrator::policy::requires_tpm(raw)? {
        return Ok(None);
    }
    let mut doc: Value = serde_yaml::from_str(raw)?;
    doc.apply_merge()?;
    let services = doc["services"].as_mapping().ok_or_else(|| anyhow::anyhow!("missing services"))?;
    anyhow::ensure!(services.len() == 1, "invalid TPM service count");
    let (name, service) = services.iter().next().unwrap();
    let mut plan = Value::Mapping(Default::default());
    plan["services"][name.clone()]["image"] = "scratch".into();
    if let Some(mounts) = service.get("volumes") {
        plan["services"][name.clone()]["volumes"] = mounts.clone();
    }
    if let Some(volumes) = doc.get("volumes") {
        for (key, config) in volumes.as_mapping().ok_or_else(|| anyhow::anyhow!("invalid volumes"))? {
            anyhow::ensure!(
                config.get("name").is_none() && config.get("external").is_none(),
                "non-local TPM volume"
            );
            plan["volumes"][key.clone()] = Value::Mapping(Default::default());
        }
    }
    let yaml = serde_yaml::to_string(&plan)?;
    anyhow::ensure!(!yaml.contains('$'), "dynamic TPM resource name");
    Ok(Some(yaml))
}

#[test]
fn draft_teardown_is_scoped() {
    // Info: (20261228 - Luphia) FR-OPS-42
    let draft = "x-caloud-tpm: required\nservices:\n  node:\n    image: borg@sha256:${IMAGE:?render}\n    volumes: [data:/data]\nvolumes: {data: {}}";
    let plan = teardown_plan(draft).unwrap().unwrap();
    assert!(!plan.contains('$'));
    assert!(plan.contains("data:/data"));
    assert!(teardown_plan(&draft.replace("data: {}", "data: {name: shared}")).is_err());
    assert!(teardown_plan(&draft.replace("x-caloud-tpm: required", "")).unwrap().is_none());
}

// Info: (20261231 - Luphia) FR-ENV-25 Keep the old slot until HTTP initialization settles.
async fn probe_switch(target: &str, host: &str, path: &str, within: Duration) -> anyhow::Result<()> {
    let mut ready = false;
    let mut last = None;
    let result = tokio::time::timeout(within, async {
        loop {
            last = crate::verify::http_status_at(target, path, host).await;
            let ok = matches!(last, Some(200..=399 | 401 | 403));
            if ready && ok {
                return;
            }
            ready = ok;
            tokio::time::sleep(Duration::from_millis(if ok { 200 } else { 1000 })).await;
        }
    })
    .await;
    if result.is_err() {
        let reason = last.map_or_else(|| "沒有接受連線或未回應 HTTP".into(), |c| format!("HTTP {c}"));
        anyhow::bail!("新版 {target} 在 {} 秒內未連續就緒（{reason}），保留舊版", within.as_secs());
    }
    Ok(())
}

async fn set_mode(p: &std::path::Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).await;
    }
    #[cfg(not(unix))]
    let _ = (p, mode);
}

// Info: (20261226 - Luphia) FR-CI-09 只接受平臺產生的環境標籤，拒絕 ID、快取與其他命名空間。
fn image_owner(reference: &str) -> Option<&str> {
    let (owner, rest) = reference.strip_prefix(build::IMAGE_PREFIX)?.split_once('/')?;
    let (service, tag) = rest.split_once(':')?;
    (valid_env_id(owner)
        && !service.is_empty()
        && service.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && (tag == "latest" || (1..=12).contains(&tag.len()) && tag.bytes().all(|c| c.is_ascii_hexdigit())))
    .then_some(owner)
}

/// Info: (20261219 - Luphia) GPU 服務分到的卡與配置量（FR-ENV-21，ADR 0047）
fn gpu_of(env: &EnvSpec, service: &str) -> Option<(u32, u64)> {
    env.gpus.iter().find(|g| g.service == service).map(|g| (g.index, g.memory_mb))
}

#[cfg(test)]
mod slot_lab;

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261231 - Luphia) FR-ENV-25 TCP is open throughout initialization.
    #[tokio::test]
    async fn switch_requires_consecutive_http_success() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = listener.local_addr().unwrap().to_string();
        let task = tokio::spawn(async move {
            for status in [404, 200, 503, 200, 200] {
                let (mut c, _) = listener.accept().await.unwrap();
                let mut req = [0; 512];
                let n = c.read(&mut req).await.unwrap();
                assert!(req[..n].starts_with(b"GET /health HTTP/1.1\r\nHost: app.example\r\n"));
                c.write_all(format!("HTTP/1.1 {status} test\r\nContent-Length: 0\r\n\r\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        assert!(crate::verify::http_status_at(&target, "/\r\nBad: request", "app.example")
            .await
            .is_none());
        probe_switch(&target, "app.example", "/health", Duration::from_secs(6))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap();
    }

    // Info: (20261231 - Luphia) FR-OPS-48
    #[cfg(unix)]
    #[tokio::test]
    async fn scoped_pull_checks_digest_and_redacts_error() {
        let base = std::env::temp_dir().join(format!("caloud-approval-{}", std::process::id()));
        let image = format!("ghcr.io/org/pkg@sha256:{}", "b".repeat(64));
        let script = format!(
            r#"case "$*" in
        "--config /approved pull --quiet {image}") exit 0;;
        "image inspect "*) echo '["{image}"]';;
        *) echo FAKE_SECRET >&2; exit 1;;
        esac"#
        );
        let runner = EnvRunner::new(fake_docker(&base, &script), base.join("state"), vec![]);
        crate::tpm::pull_digest(&runner, "/approved", &image).await.unwrap();
        let err = crate::tpm::pull_digest(&runner, "/expired", &image).await.unwrap_err();
        assert!(!err.to_string().contains("FAKE_SECRET"));
        fake_docker(&base, "echo '[]'");
        let err = crate::tpm::pull_digest(&runner, "/approved", &image).await.unwrap_err();
        assert!(err.to_string().contains("digest mismatch"));
        std::fs::remove_dir_all(base).unwrap();
    }

    // Info: (20261226 - Luphia) FR-CI-09 即使 Docker 回傳超出篩選範圍的資料也不可跨環境刪除。
    #[cfg(unix)]
    #[tokio::test]
    async fn cleanup_only_removes_owned_tags() {
        let base = std::env::temp_dir().join(format!("caloud-tags-{}", std::process::id()));
        let script = r#"case "$*" in 'image ls'*) printf '%s\n' sha256:abcd caloud-env/verify123/web:abc caloud-env/verify1234/web:abc caloud-env/verify123/db:abc caloud-env/verify123/web:def caloud-env/verify123/web:123 caloud-env/cache-test/web:abc 'caloud-env/verify123/web:<none>'; esac"#;
        let runner = EnvRunner::new(fake_docker(&base, script), base.join("state"), vec![]);
        runner.trim_images("verify123", Some("123")).await;
        runner.trim_images("verify123", None).await;
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        std::fs::remove_dir_all(base).unwrap();
        assert_eq!(
            log.lines().filter(|l| l.starts_with("rmi")).collect::<Vec<_>>(),
            [
                "rmi caloud-env/verify123/web:def",
                "rmi caloud-env/verify123/web:abc",
                "rmi caloud-env/verify123/db:abc",
                "rmi caloud-env/verify123/web:def",
                "rmi caloud-env/verify123/web:123"
            ]
        );
    }

    // Info: (20261228 - Luphia) FR-OPS-42
    #[tokio::test]
    #[ignore = "requires Docker Compose"]
    async fn docker_destroy_unrendered_tpm() {
        let id = format!(
            "draft{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let base = std::env::temp_dir().join(&id);
        let r = EnvRunner::new("docker".into(), base.clone(), vec![]);
        let dir = r.dir.join(&id);
        std::fs::create_dir_all(&dir).unwrap();
        let project = sandbox::project(&id);
        let vol = format!("{project}_data");
        std::fs::write(dir.join("compose.yml"), "x-caloud-tpm: required\nservices:\n  node:\n    image: borg@sha256:${MISSING:?render}\n    volumes: [data:/data]\nvolumes: {data: {}}").unwrap();
        std::fs::write(
            dir.join("caloud.override.yml"),
            format!("services:\n  node:\n    networks: [caloud_env]\nnetworks:\n  caloud_env:\n    name: {project}\n"),
        )
        .unwrap();
        let filter = format!("com.docker.compose.project={project}");
        r.docker(
            &[
                "volume",
                "create",
                "--label",
                &filter,
                "--label",
                "com.docker.compose.volume=data",
                &vol,
            ],
            DEPLOY_TIMEOUT,
        )
        .await
        .unwrap();
        let result = r.destroy(&id).await;
        let leftover = r.docker(&["volume", "inspect", &vol], DEPLOY_TIMEOUT).await.is_ok();
        if leftover {
            let _ = r.docker(&["volume", "rm", &vol], DEPLOY_TIMEOUT).await;
        }
        let _ = std::fs::remove_dir_all(base);
        assert!(
            !leftover && matches!(&result, AgentMsg::EnvStatus {status,..} if status=="destroyed"),
            "{result:?}"
        );
    }

    // Info: (20261226 - Luphia) FR-CI-09 真實 Docker 共用同一映像，驗證環境銷毀後仍可晉升。
    #[tokio::test]
    #[ignore = "requires a local Docker daemon"]
    async fn docker_verified_image_survives_destroy() {
        let env = format!(
            "verify{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let base = std::env::temp_dir().join(&env);
        std::fs::create_dir(&base).unwrap();
        std::fs::write(base.join("Dockerfile"), format!("FROM scratch\nLABEL test={env}\n")).unwrap();
        let r = EnvRunner::new("docker".into(), base.join("state"), vec![]);
        let tags = [
            format!("caloud-env/{env}/web:abc"),
            format!("caloud-env/{env}/worker:abc"),
            format!("caloud-env/cache-{env}/run:abc"),
            format!("caloud-env/live{env}/web:abc"),
        ];
        let timeout = Duration::from_secs(90);
        r.docker(&["build", "-t", &tags[0], base.to_str().unwrap()], timeout).await.unwrap();
        let id = r.image_id(&tags[0]).await.unwrap();
        let saved = r.retag(&id, &tags[1]).await && r.retag(&id, &tags[2]).await;
        let destroyed = matches!(r.destroy(&env).await, AgentMsg::EnvStatus {status,..} if status=="destroyed");
        let retained =
            r.image_id(&tags[0]).await.is_none() && r.image_id(&tags[1]).await.is_none() && r.image_id(&tags[2]).await == Some(id.clone());
        let promoted = r.retag(&id, &tags[3]).await;
        for tag in tags {
            let _ = r.docker(&["rmi", &tag], timeout).await;
        }
        std::fs::remove_dir_all(base).unwrap();
        assert!(
            saved && destroyed && retained && promoted,
            "{saved} {destroyed} {retained} {promoted}"
        );
    }

    /// Info: (20261219 - Luphia) 替身 docker：記錄參數；compose 的 up 在 compose.yml 含 fail 時失敗
    #[cfg(unix)]
    pub(crate) fn fake_docker(dir: &std::path::Path, extra: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join("docker.sh");
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\n{extra}\ncase \"$*\" in *' up '*) f=$(echo \"$*\" | sed 's/.* -f \\([^ ]*compose.yml\\) .*/\\1/'); grep -q fail \"$f\" && {{ echo 'image not found' >&2; exit 1; }};; esac\nexit 0\n",
                log = dir.join("docker.log").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.display().to_string()
    }

    // Info: (20261225 - Luphia) FR-OPS-40 使用替身檢查授權對象與實際啟動命令。
    #[cfg(unix)]
    #[tokio::test]
    async fn recovery_only_starts_the_exact_stateless_container() {
        let base = std::env::temp_dir().join(format!("caloud-recovery-{}-{}", std::process::id(), caloud_core::now()));
        let key = "a".repeat(64);
        let extra = format!(
            r#"case "$*" in
          ps*) echo {key};;
          inspect*RestartCount*) printf '{key}\tweb\t/web\texited\t0\t1\tfalse\t-\tFalse\n';;
          inspect*ExitCode*) echo 'exited false 0 runsc 1';;
          inspect*) echo '{key} 0 none runsc';;
        esac"#
        );
        let runner = EnvRunner::new(fake_docker(&base, &extra), base.join("state"), vec![]);
        let env = "k2m9xq7a4tz1ab3c";
        std::fs::create_dir_all(runner.dir.join(env)).unwrap();
        let stats = runner.stats(&format!("{env} -")).await.unwrap();
        let data: serde_json::Value = serde_json::from_slice(&stats).unwrap();
        assert_eq!(data["containers"][0]["recoverable"], true, "{data}");
        assert!(runner.recover(&format!("{env} web {}", "b".repeat(64))).await.is_err());
        assert!(runner.recover(&format!("{env} db {key}")).await.is_err());
        runner.recover(&format!("{env} web {key}")).await.unwrap();
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        assert_eq!(
            log.lines().filter(|l| l.starts_with("start ")).collect::<Vec<_>>(),
            [format!("start {key}")]
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    // Info: (20261219 - Luphia) ADR 0018 補充：agent 啟動時清除中斷的驗證、沒有環境的建置快取與映像；保留現有環境的
    #[cfg(unix)]
    #[tokio::test]
    async fn cleans_up_interrupted_verifications_and_orphans() {
        let base = std::env::temp_dir().join(format!("caloud-orphans-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let extra = "case \"$*\" in 'volume ls'*) printf 'caloud-bkcache-live1234\\ncaloud-bkcache-gone5678\\ncaloud-bkcache-verify12345678ab\\n'; exit 0;; 'image ls --format'*) printf 'caloud-env/live1234/web:1\\ncaloud-env/gone5678/web:1\\n'; exit 0;; esac";
        let r = EnvRunner::new(fake_docker(&base, extra), base.join("state").join("envs"), vec![]);
        std::fs::create_dir_all(r.dir.join("live1234")).unwrap();
        std::fs::create_dir_all(r.builds_dir("verify12345678ab")).unwrap();
        std::fs::write(r.verify_marker("verify12345678ab"), "v1").unwrap();
        let mut gone = r.cleanup_interrupted().await;
        gone.sort();
        assert_eq!(gone, ["gone5678", "verify12345678ab"]);
        assert!(!r.builds_dir("verify12345678ab").exists());
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        assert!(log.contains("compose -p caloud-env-verify12345678ab down -v"), "{log}");
        assert!(log.contains("volume rm -f caloud-bkcache-verify12345678ab"), "{log}");
        assert!(
            log.contains("volume rm -f caloud-bkcache-gone5678") && log.contains("rmi caloud-env/gone5678/web:1"),
            "{log}"
        );
        assert!(
            !log.contains("caloud-bkcache-live1234 ") && !log.contains("rmi caloud-env/live1234"),
            "{log}"
        );

        // Info: (20261219 - Luphia) 工作目錄：快取改用目錄；舊的 volume 一律移除，沒有環境的快取目錄也移除
        let mut w = EnvRunner::new(fake_docker(&base.join("w"), extra), base.join("state2"), vec![]);
        w.work_dir = Some(base.join("work"));
        std::fs::create_dir_all(w.dir.join("live1234")).unwrap();
        assert_eq!(w.cache_source("live1234"), base.join("work/bkcache/live1234").display().to_string());
        assert_eq!(w.builds_dir("live1234"), base.join("work/builds/live1234"));
        w.prepare_cache("live1234").await.unwrap();
        std::fs::create_dir_all(base.join("work/bkcache/old99999")).unwrap();
        let gone = w.cleanup_interrupted().await;
        assert!(
            gone.contains(&"old99999".to_string()) && gone.contains(&"live1234".to_string()),
            "{gone:?}"
        );
        assert!(base.join("work/bkcache/live1234").exists() && !base.join("work/bkcache/old99999").exists());
        let log = std::fs::read_to_string(base.join("w/docker.log")).unwrap();
        assert!(log.contains("volume rm -f caloud-bkcache-live1234"), "{log}");
        let _ = std::fs::remove_dir_all(&base);
    }

    // Info: (20261219 - Luphia) ADR 0023：`docker compose ps --format json` 的兩種格式
    #[test]
    fn parses_container_images() {
        let lines = "{\"Service\":\"web\",\"Image\":\"caloud-env/k1/web:98b705d01234\"}\n{\"Service\":\"db\",\"Image\":\"postgres:16\"}\nnot json\n";
        let m = container_images(lines);
        assert_eq!(m["web"], "caloud-env/k1/web:98b705d01234");
        assert_eq!(m["db"], "postgres:16");
        let arr = container_images("[{\"Service\":\"web\",\"Image\":\"x:1\"},{\"Service\":\"api\"}]");
        assert_eq!((arr.len(), arr["web"].as_str()), (1, "x:1"));
    }

    // Info: (20261219 - Luphia) FR-OPS-13、ADR 0015
    // Info: (20261227 - Luphia) FR-ENV-10 入口探測失敗不碰原節點，交接失敗先清除候選，最後恢復舊節點。
    #[cfg(unix)]
    #[tokio::test]
    async fn fr_env_10_singleton_handoff() {
        let base = std::env::temp_dir().join(format!("caloud-gpu-handoff-{}", std::process::id()));
        let mut r = EnvRunner::new(fake_docker(&base, ""), base.join("state"), vec![]);
        let spec=EnvSpec{
          switch_id: String::new(), switch_path: String::new(), published_ip: String::new(),
          id:"k2m9xq7a".into(),kind:"production".into(),subnet_index:7,
          compose:"services:\n  web: {image: w}\n  gpu:\n    image: g\n    depends_on: [web]\n    deploy: {resources: {reservations: {devices: [{capabilities: [gpu]}]}}}\n    x-caloud: {gpu_singleton: true}\n".into(),
          public_service:"web".into(),public_port:80,source:None,build:None,release:vec![],vars:vec![],platform_vars:vec![],limits:vec![],
          strategy:STRATEGY_BLUE_GREEN.into(),prebuilt:vec!["web".into()],gpus:vec![caloud_core::agent::GpuAssign{service:"gpu".into(),index:0,memory_mb:40960}]
        };
        r.prepare(&spec, &spec.compose, &[], false).await.unwrap();
        r.switch_probe = Duration::from_millis(100);
        r.smoke_target = Some("127.0.0.1:1".into());
        let path = base.join("docker.log");
        assert!(matches!(r.deploy_unchecked(&spec).await,AgentMsg::EnvStatus{status,..} if status=="failed"));
        assert!(!std::fs::read_to_string(&path).unwrap().contains(" stop gpu"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        r.smoke_target = Some(listener.local_addr().unwrap().to_string());
        r.switch_probe = Duration::from_secs(3);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.read(&mut [0; 512]).await;
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
            }
        });
        fake_docker(&base, "case \"$*\" in *'up -d --wait --no-deps gpu'*) exit 1;; esac");
        assert!(matches!(r.deploy_unchecked(&spec).await,AgentMsg::EnvStatus{status,..} if status=="failed"));
        let log = std::fs::read_to_string(&path).unwrap();
        let mut events = log.as_str();
        for cmd in [" stop gpu", " up -d --wait --no-deps gpu", " down --remove-orphans", " start gpu"] {
            events = events.split_once(cmd).unwrap_or_else(|| panic!("{cmd}: {log}")).1;
        }
        assert!(!r.slot_b_active(&spec.id));
        fake_docker(&base, "");
        for b in [true, false] {
            let result = r.deploy_unchecked(&spec).await;
            assert!(matches!(&result,AgentMsg::EnvStatus{status,..} if status=="running"), "{result:?}");
            assert_eq!(r.slot_b_active(&spec.id), b);
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    // Info: (20261231 - Luphia) FR-ENV-26 實際探測 HTTP，檢查五服務的啟停、IP、ACK 拒絕及交接回退。
    #[cfg(unix)]
    #[tokio::test]
    async fn fr_env_26_follow_slot() {
        let base = std::env::temp_dir().join(format!("caloud-follow-{}", std::process::id()));
        let path = base.join("docker.log");
        let mut r = EnvRunner::new(fake_docker(&base, ""), base.join("state"), vec![]);
        let mut spec = EnvSpec {
            switch_id: "candidate-b".into(),
            switch_path: "/ready".into(),
            published_ip: "10.240.7.10".into(),
            id: "k2m9xq7a".into(),
            kind: "production".into(),
            subnet_index: 7,
            compose: r#"services:
  app: {image: app:v2, depends_on: [borg-reader]}
  borg-producer: {image: engine, volumes: ['ledger:/data']}
  borg-reader: {image: engine, depends_on: [borg-producer]}
  borg-node: {image: dormant, depends_on: {app: {condition: service_healthy}}, x-caloud: {follow_slot: true}}
  cron: {image: helper, command: ['curl','http://app:3000/tick'], x-caloud: {follow_slot: true}}
volumes: {ledger: {}}
"#
            .into(),
            public_service: "app".into(),
            public_port: 3000,
            source: None,
            build: None,
            release: vec![],
            vars: vec![],
            platform_vars: vec![],
            limits: vec![],
            strategy: STRATEGY_BLUE_GREEN.into(),
            prebuilt: vec!["app".into()],
            gpus: vec![],
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        r.prepare(&spec, &spec.compose.replace("app:v2", "app:v1"), &[], false)
            .await
            .unwrap();
        // Info: (20261231 - Luphia) FR-ENV-26 拒絕過期路由、固定服務漂移與舊版仍在寫入的掛載，拒絕前不得啟停任何服務。
        for (ip, compose) in [
            ("10.240.7.11", spec.compose.clone()),
            ("10.240.7.10", spec.compose.replace("image: engine", "image: replacement")),
            (
                "10.240.7.10",
                spec.compose.replace("image: app:v2", "image: app:v2, volumes: ['ledger:/data']"),
            ),
        ] {
            let mut refused = spec.clone();
            refused.published_ip = ip.into();
            refused.compose = compose;
            std::fs::write(&path, "").unwrap();
            assert!(matches!(r.deploy_unchecked(&refused).await,AgentMsg::EnvStatus{status,..} if status=="failed"));
            assert!(std::fs::read_to_string(&path).unwrap().trim().is_empty());
            assert!(!r.slot_b_active(&spec.id));
        }
        r.switch_grace = Duration::ZERO;
        r.switch_probe = Duration::from_millis(90);
        r.smoke_target = Some("127.0.0.1:1".into());
        assert!(matches!(r.deploy_unchecked(&spec).await,AgentMsg::EnvStatus{status,..} if status=="failed"));
        assert!(!std::fs::read_to_string(&path).unwrap().contains(" stop "));
        // Info: (20261231 - Luphia) FR-ENV-26 只通過前兩次的入口不能發布，背景單例必須交還。
        let transient = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        r.smoke_target = Some(transient.local_addr().unwrap().to_string());
        r.switch_probe = Duration::from_secs(1);
        let two = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            for _ in 0..2 {
                let (mut stream, _) = transient.accept().await.unwrap();
                let mut buf = [0; 512];
                let mut read = 0;
                while !buf[..read].ends_with(b"\r\n\r\n") {
                    let next = stream.read(&mut buf[read..]).await.unwrap();
                    assert!(next > 0);
                    read += next;
                }
                assert!(buf[..read].starts_with(b"GET /ready "));
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
            }
        });
        std::fs::write(&path, "").unwrap();
        assert!(matches!(r.deploy_unchecked(&spec).await,AgentMsg::EnvStatus{status,..} if status=="failed"));
        tokio::time::timeout(Duration::from_secs(2), two).await.unwrap().unwrap();
        let attempts = std::fs::read_to_string(&path).unwrap();
        assert!(
            attempts.contains("up -d --wait --no-deps cron") && attempts.contains(" start borg-node cron"),
            "{attempts}"
        );
        assert!(!r.slot_b_active(&spec.id));
        r.smoke_target = Some(listener.local_addr().unwrap().to_string());
        r.switch_probe = Duration::from_secs(4);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0; 512];
                let n = stream.read(&mut buf).await.unwrap();
                assert!(buf[..n].starts_with(b"GET /ready "));
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
            }
        });
        fake_docker(&base, "case \"$*\" in *'up -d --wait --no-deps cron'*) exit 1;; esac");
        std::fs::write(&path, "").unwrap();
        assert!(matches!(r.deploy_unchecked(&spec).await,AgentMsg::EnvStatus{status,..} if status=="failed"));
        let log = std::fs::read_to_string(&path).unwrap();
        let mut tail = &log[..];
        for op in [
            " up -d --wait --no-deps app",
            " stop cron borg-node",
            " up -d --wait --no-deps borg-node",
            " up -d --wait --no-deps cron",
            " down --remove-orphans",
            " start borg-node cron",
        ] {
            tail = tail.split_once(op).unwrap_or_else(|| panic!("{op} missing: {log}")).1;
        }
        assert!(!r.slot_b_active(&spec.id));
        fake_docker(&base, "");
        for (next, b, ack) in [
            ("reject-b", true, false),
            ("approve-b", true, true),
            ("reject-a", false, false),
            ("approve-a", false, true),
        ] {
            spec.switch_id = next.into();
            spec.published_ip = if b { "10.240.7.10" } else { "10.240.7.132" }.into();
            std::fs::write(&path, "").unwrap();
            let state = r.deploy_unchecked(&spec).await;
            let AgentMsg::EnvStatus {
                ref status, ref services, ..
            } = state
            else {
                panic!()
            };
            assert_eq!(status, "running", "{state:?}");
            let ip = |who: &str| services.iter().find(|s| s.name == who).unwrap().ip.clone();
            assert_eq!(ip("app"), if b { "10.240.7.132" } else { "10.240.7.10" });
            assert_eq!(ip("cron"), if b { "10.240.7.136" } else { "10.240.7.14" });
            assert_eq!(ip("borg-reader"), "10.240.7.12");
            assert_eq!(ip("borg-producer"), "10.240.7.11");
            let files = if b { r.files_b(&spec.id) } else { r.files(&spec.id, false) };
            let overlay: serde_yaml::Value = serde_yaml::from_str(&std::fs::read_to_string(files.1).unwrap()).unwrap();
            for name in ["cron", "borg-node"] {
                let map = overlay["services"][name]["extra_hosts"].as_sequence().unwrap();
                assert!(
                    map.iter()
                        .any(|x| x.as_str().is_some_and(|s| s.starts_with("app") && s.ends_with(&ip("app")))),
                    "{map:?}"
                );
            }
            let before = std::fs::read_to_string(&path).unwrap();
            assert!(!before.contains(" rm -sf") && !before.contains(" down"));
            r.switch_result(next, ack);
            let expected = match (b, ack) {
                (true, true) => " rm -sf app borg-node cron",
                (false, true) => " down --remove-orphans",
                (_, false) => " start borg-node cron",
            };
            for _ in 0..150 {
                if std::fs::read_to_string(&path).unwrap().contains(expected) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let log = std::fs::read_to_string(&path).unwrap();
            assert!(log.contains(expected), "{log}");
            assert!(!log.contains("borg-reader") && !log.contains("borg-producer"), "{log}");
            // Info: (20261231 - Luphia) FR-ENV-26 假 Docker 先印命令，仍要等回復完成才確認槽位。
            let lock = r.lock(&spec.id);
            let _guard = tokio::time::timeout(Duration::from_secs(5), lock.lock()).await.unwrap();
            assert_eq!(r.slot_b_active(&spec.id), if ack { b } else { !b });
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deploys_and_destroys_environment() {
        let base = std::env::temp_dir().join(format!("caloud-envs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let r = EnvRunner::new(fake_docker(&base, ""), base.join("state"), vec!["1.1.1.1".into()]);
        let spec = |compose: &str, idx: u16| EnvSpec {
            switch_id: String::new(),
            switch_path: String::new(),
            published_ip: String::new(),
            id: "k2m9xq7a4tz1ab3c".into(),
            kind: "verify".into(),
            compose: compose.into(),
            subnet_index: idx,
            public_service: "web".into(),
            source: None,
            build: None,
            release: vec![],
            platform_vars: vec![],
            limits: vec![],
            vars: vec![],
            strategy: String::new(),
            public_port: 0,
            gpus: vec![],
            prebuilt: vec![],
        };
        let ok = "services:\n  web:\n    image: nginx:1.27\n  db:\n    image: postgres:16\n";
        match r.deploy(&spec(ok, 3)).await {
            AgentMsg::EnvStatus {
                status, services, error, ..
            } => {
                assert_eq!(status, "running", "{error:?}");
                assert_eq!(
                    services[0],
                    EnvService {
                        name: "web".into(),
                        ip: "10.240.3.10".into(),
                        image: None
                    }
                );
                assert_eq!(services[1].ip, "10.240.3.11");
            }
            m => panic!("{m:?}"),
        }
        let dir = base.join("state/envs/k2m9xq7a4tz1ab3c");
        assert!(std::fs::read_to_string(dir.join("caloud.override.yml"))
            .unwrap()
            .contains("runtime: runsc"));
        assert_eq!(
            std::fs::read_to_string(dir.join("resolv.conf")).unwrap(),
            "nameserver 1.1.1.1\noptions ndots:0\n"
        );
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        assert!(
            log.contains("compose -p caloud-env-k2m9xq7a4tz1ab3c") && log.contains("up -d --wait --remove-orphans"),
            "{log}"
        );

        // Info: (20261219 - Luphia) 拒絕：保留的探測索引、違反平臺政策、build、ID 格式
        for (compose, idx) in [
            (ok, 4094),
            ("services:\n  web:\n    image: x\n    privileged: true\n", 1),
            ("services:\n  web:\n    build: .\n", 1),
        ] {
            match r.deploy(&spec(compose, idx)).await {
                AgentMsg::EnvStatus { status, .. } => assert_eq!(status, "failed", "{compose}"),
                m => panic!("{m:?}"),
            }
        }
        let mut bad = spec(ok, 1);
        bad.id = "../etc".into();
        assert!(matches!(r.deploy(&bad).await, AgentMsg::EnvStatus { status, .. } if status == "failed"));
        // Info: (20261219 - Luphia) docker 失敗時回報錯誤
        match r.deploy(&spec("services:\n  web:\n    image: fail:1\n", 2)).await {
            AgentMsg::EnvStatus { status, error, .. } => {
                assert_eq!(status, "failed");
                assert!(error.unwrap().contains("image not found"));
            }
            m => panic!("{m:?}"),
        }

        match r.destroy("k2m9xq7a4tz1ab3c").await {
            AgentMsg::EnvStatus { status, .. } => assert_eq!(status, "destroyed"),
            m => panic!("{m:?}"),
        }
        assert!(!dir.exists());
        assert!(std::fs::read_to_string(base.join("docker.log"))
            .unwrap()
            .contains("down -v --remove-orphans"));
        let _ = std::fs::remove_dir_all(&base);
    }

    // Info: (20261219 - Luphia) FR-ENV-12、ADR 0018：fetch → build（gVisor BuildKit）→ start，回報階段與 log
    #[cfg(unix)]
    #[tokio::test]
    async fn deploys_from_source_with_stages_and_logs() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("caloud-envs-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("app")).unwrap();
        std::fs::write(repo.join("app/Dockerfile"), "FROM alpine\n").unwrap();
        let git = base.join("git.sh");
        std::fs::write(
            &git,
            format!(
                "#!/bin/sh\necho \"$* [auth=${{GIT_CONFIG_VALUE_0:-none}}]\" >> '{log}'\ncase \"$*\" in *' checkout '*) cp -R '{repo}/.' \"$2\";; *' rev-parse '*) echo 98b705d0123456789abcdef0123456789abcdef0;; esac\nexit 0\n",
                log = base.join("git.log").display(),
                repo = repo.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Info: (20261219 - Luphia) 建置失敗：buildctl 輸出含 boom
        let docker = fake_docker(
            &base,
            "case \"$*\" in *buildctl-daemonless*) echo '#5 RUN make'; echo \"#6 token=$SESSION_SECRET arg=$(echo \"$*\" | grep -o 'build-arg:A=[^ ]*')\"; case \"$*\" in *fail-me*) echo 'boom' >&2; exit 1;; esac;; esac\ncase \"$*\" in *' up '*) echo \"UPENV S=$SESSION_SECRET D=$CALOUD_DB_PASSWORD\" >> '{log}'; echo \"PLATFORM C=$CALOUD_COMMIT\" >> '{log}';; esac".replace("{log}", &base.join("docker.log").display().to_string()).as_str(),
        );
        let mut r = EnvRunner::new(docker, base.join("state"), vec!["1.1.1.1".into()]);
        r.git_bin = git.display().to_string();
        let mut spec = EnvSpec {
            switch_id: String::new(), switch_path: String::new(), published_ip: String::new(),
            id: "k2m9xq7a".into(),
            kind: "production".into(),
            compose: "services:\n  web:\n    build: {context: ./app, args: {A: '${NEXT_PUBLIC_X}', B: '${NOPE}'}}\n  db:\n    image: postgres:16\n    environment: {POSTGRES_PASSWORD: '${CALOUD_DB_PASSWORD}'}\n".into(),
            subnet_index: 5,
            public_service: "web".into(),
            build: None,
            release: vec![],
            limits: vec![],
            platform_vars: vec![caloud_core::agent::PlatformVar {
                name: "CALOUD_COMMIT".into(),
                value: "98b705d0123456789abcdef0123456789abcdef0".into(),
            }],
            vars: vec![
                EnvValue {
                    name: "SESSION_SECRET".into(),
                    value: "s3cr3t-value-123".into(),
                    user: true,
                },
                EnvValue {
                    name: "NEXT_PUBLIC_X".into(),
                    value: "https://x.example".into(),
                    user: true,
                },
                EnvValue {
                    name: "CALOUD_DB_PASSWORD".into(),
                    value: "dbpass-0000-1111".into(),
                    user: false,
                },
            ],
            source: Some(EnvSource {
                cache: None,
                repo_url: "https://github.com/a/b".into(),
                commit: "98b705d0123456789abcdef0123456789abcdef0".into(),
                git_ref: Some("main".into()),
                compose_dir: String::new(),
                auth_header: Some("AUTHORIZATION: basic c2VjcmV0".into()),
            }),
            strategy: String::new(),
            public_port: 0,
            gpus: vec![],
            prebuilt: vec![],
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let res = r.deploy_with(&spec, Some(&tx)).await;
        assert!(matches!(&res, AgentMsg::EnvStatus { status, .. } if status == "running"), "{res:?}");
        let mut stages = Vec::new();
        let mut logs = Vec::new();
        let mut usage = 0;
        while let Ok(m) = rx.try_recv() {
            match m {
                AgentMsg::EnvStatus { stage: Some(s), .. } => stages.push(s),
                AgentMsg::EnvLog { stage, line, .. } => logs.push(format!("{stage}: {line}")),
                AgentMsg::BuildUsage { kind, id, secs } => {
                    assert_eq!((kind.as_str(), id.as_str()), ("deploy", "k2m9xq7a"));
                    usage += secs;
                }
                m => panic!("{m:?}"),
            }
        }
        assert!(usage >= 1, "ADR 0021：回報建置秒數");
        assert_eq!(stages, ["fetch", "build", "start"]);
        assert!(logs.iter().any(|l| l == "build: #5 RUN make"), "{logs:?}");
        let compose = std::fs::read_to_string(base.join("state/envs/k2m9xq7a/compose.yml")).unwrap();
        assert!(compose.contains("image: caloud-env/k2m9xq7a/web:98b705d01234") && !compose.contains("build"));
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        assert!(
            log.contains(
                "run --rm --name caloud-build-k2m9xq7a-web --runtime runsc --security-opt seccomp=unconfined --network caloud-build"
            ),
            "{log}"
        );
        assert!(log.contains("load -i"));
        // Info: (20261219 - Luphia) ADR 0019：build arg 內插；值經行程環境給 compose；log 遮蔽；override 只列名稱
        assert!(log.contains("--opt build-arg:A=https://x.example --opt build-arg:B="), "{log}");
        assert!(logs.iter().any(|l| l.contains("未設定的變數 `NOPE`")), "{logs:?}");
        assert!(logs.iter().any(|l| l.contains("token= arg=build-arg:A=***")), "{logs:?}");
        assert!(!logs.iter().any(|l| l.contains("s3cr3t")));
        assert!(log.contains("UPENV S=s3cr3t-value-123 D=dbpass-0000-1111"), "{log}");
        let ov: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(base.join("state/envs/k2m9xq7a/caloud.override.yml")).unwrap()).unwrap();
        assert_eq!(
            ov["services"]["web"]["environment"],
            serde_yaml::from_str::<serde_yaml::Value>("[SESSION_SECRET, NEXT_PUBLIC_X, CALOUD_COMMIT]").unwrap()
        );
        // Info: (20261219 - Luphia) ADR 0023：平臺變數作為 build arg 與執行期變數，不遮蔽
        assert!(
            log.contains("--opt build-arg:CALOUD_COMMIT=98b705d0123456789abcdef0123456789abcdef0"),
            "{log}"
        );
        assert!(log.contains("PLATFORM C=98b705d0123456789abcdef0123456789abcdef0"), "{log}");
        assert!(ov["services"]["db"].get("environment").is_none());
        for f in ["compose.yml", "caloud.override.yml"] {
            let t = std::fs::read_to_string(base.join("state/envs/k2m9xq7a").join(f)).unwrap();
            assert!(!t.contains("s3cr3t") && !t.contains("dbpass"), "{f}");
        }
        assert!(!format!("{spec:?}").contains("s3cr3t"));
        // Info: (20261219 - Luphia) 權杖只經環境變數給 git，不在參數中
        let glog = std::fs::read_to_string(base.join("git.log")).unwrap();
        assert!(glog
            .contains("fetch -q --depth 1 --no-tags https://github.com/a/b 98b705d0123456789abcdef0123456789abcdef0 [auth=AUTHORIZATION"));
        assert!(!glog.lines().any(|l| l.split(" [auth=").next().unwrap().contains("c2VjcmV0")));
        assert!(!base.join("state/builds/k2m9xq7a").exists(), "原始碼建置後清除");
        assert!(!format!("{:?}", spec.source).contains("c2VjcmV0"));

        // Info: (20261219 - Luphia) ADR 0031：藍綠——第二次部署在 slot B 啟動、回報 B 的 IP、寬限後移除 slot A 的建置服務
        r.switch_grace = Duration::ZERO;
        spec.strategy = STRATEGY_BLUE_GREEN.into();
        spec.switch_id = "deployment-1".into();
        spec.published_ip = "10.240.5.132".into();
        assert!(
            matches!(r.deploy_with(&spec, None).await, AgentMsg::EnvStatus { status, error: Some(error), .. } if status == "failed" && error.contains("保留兩槽"))
        );
        assert!(!r.slot_b_active(&spec.id));
        spec.published_ip = "10.240.5.10".into();
        let _ = std::fs::write(base.join("docker.log"), "");
        let ip_of = |m: &AgentMsg| match m {
            AgentMsg::EnvStatus { status, services, .. } => {
                assert_eq!(status, "running", "{m:?}");
                services.iter().find(|s| s.name == "web").unwrap().ip.clone()
            }
            m => panic!("{m:?}"),
        };
        assert_eq!(ip_of(&r.deploy_with(&spec, None).await), "10.240.5.132");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        assert!(!log.contains("rm -sf web"));
        r.switch_result("deployment-1", true);
        spec.switch_id.clear();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        let up_b = log.find("-p caloud-env-k2m9xq7a-b").expect("slot B up");
        assert!(
            log[up_b..].lines().next().unwrap().contains("up -d --wait --remove-orphans"),
            "{log}"
        );
        let rm_a = log.find("rm -sf web").expect("移除 slot A 的 web");
        assert!(rm_a > up_b, "{log}");
        assert!(!log.contains(" down"), "db 不受影響：{log}");
        assert_eq!(std::fs::read_to_string(base.join("state/envs/k2m9xq7a/slot")).unwrap().trim(), "b");
        let b: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(base.join("state/envs/k2m9xq7a/compose.b.yml")).unwrap()).unwrap();
        assert!(b["services"].get("db").is_none() && b["services"].get("web").is_some());
        // Info: (20261219 - Luphia) 再一次：回到 slot A，只 up 建置的服務，之後 slot B down
        let _ = std::fs::write(base.join("docker.log"), "");
        assert_eq!(ip_of(&r.deploy_with(&spec, None).await), "10.240.5.10");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        assert!(log.contains("up -d --wait --no-deps web"), "{log}");
        assert!(
            log.contains("-p caloud-env-k2m9xq7a-b") && log.contains("caloud.override.b.yml down --remove-orphans"),
            "{log}"
        );
        assert_eq!(std::fs::read_to_string(base.join("state/envs/k2m9xq7a/slot")).unwrap().trim(), "a");
        // Info: (20261231 - Luphia) FR-ENV-25 Stale confirmations cannot release the previous slot.
        spec.switch_id = "deployment-3".into();
        assert_eq!(ip_of(&r.deploy_with(&spec, None).await), "10.240.5.132");
        r.switch_result("deployment-1", true);
        assert!(r.slot_b_active(&spec.id));
        r.switch_result("deployment-3", false);
        for _ in 0..100 {
            if !r.slot_b_active(&spec.id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!r.slot_b_active(&spec.id));
        spec.switch_id.clear();
        // Info: (20261219 - Luphia) 新版沒有接受連線：移除新 slot，slot 不變，回報 start 失敗
        r.switch_probe = Duration::from_millis(200);
        spec.public_port = 1;
        let _ = std::fs::write(base.join("docker.log"), "");
        match r.deploy_with(&spec, None).await {
            AgentMsg::EnvStatus { status, stage, error, .. } => {
                assert_eq!((status.as_str(), stage.as_deref()), ("failed", Some("start")));
                assert!(error.unwrap().contains("沒有接受連線"));
            }
            m => panic!("{m:?}"),
        }
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        assert!(log.contains("caloud.override.b.yml down --remove-orphans"), "{log}");
        assert_eq!(std::fs::read_to_string(base.join("state/envs/k2m9xq7a/slot")).unwrap().trim(), "a");
        spec.public_port = 0;
        spec.strategy = String::new();

        // Info: (20261219 - Luphia) 建置失敗：回報失敗階段與最後幾行 log，不動到 compose
        spec.compose = "services:\n  web:\n    build: {context: ./app, args: {X: fail-me}}\n".into();
        match r.deploy_with(&spec, None).await {
            AgentMsg::EnvStatus { status, stage, error, .. } => {
                assert_eq!((status.as_str(), stage.as_deref()), ("failed", Some("build")));
                assert!(error.unwrap().contains("boom"));
            }
            m => panic!("{m:?}"),
        }
        // Info: (20261219 - Luphia) 版本不符
        spec.source.as_mut().unwrap().commit = "1111111111111111111111111111111111111111".into();
        match r.deploy_with(&spec, None).await {
            AgentMsg::EnvStatus { stage, error, .. } => {
                assert_eq!(stage.as_deref(), Some("fetch"));
                assert!(error.unwrap().contains("不同"));
            }
            m => panic!("{m:?}"),
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    // Info: (20261226 - Luphia) FR-CI-11 真實 Docker Desktop 測試，僅替換測試檔的 runtime。
    #[tokio::test]
    #[ignore = "requires Docker Compose and node:24.22.1-bookworm-slim"]
    async fn docker_release_address_isolation() {
        let id = format!("job{}{}", std::process::id(), caloud_core::now());
        let base = std::env::temp_dir().join(&id);
        let runner = EnvRunner::new("docker".into(), base.clone(), vec![]);
        let yaml="services:\n  db:\n    image: node:24.22.1-bookworm-slim\n    command: sleep 300\n  app:\n    image: node:24.22.1-bookworm-slim\n    command: sleep 300\n    depends_on: [db]\n";
        let spec: EnvSpec = serde_json::from_value(serde_json::json!({
            "id":id,"kind":"verify","compose":yaml,"subnet_index":3721,"public_service":"app",
            "release":[{"service":"app","command":"getent hosts db && hostname -i"}]
        }))
        .unwrap();
        let services = runner.prepare(&spec, yaml, &[], false).await.unwrap();
        let (_, overlay) = runner.files(&id, false);
        let source = std::fs::read_to_string(&overlay)
            .unwrap()
            .replace("runtime: runsc", "runtime: runc");
        std::fs::write(&overlay, &source).unwrap();
        let check = async {
            let mut log = Log::new(None, &id, "release");
            runner.run_release(&spec, false, &mut log).await?;
            runner.compose(&id, &["up", "-d", "--wait"], DEPLOY_TIMEOUT).await?;
            runner.run_release(&spec, false, &mut log).await?;
            let ip = log.tail.last().ok_or_else(|| anyhow::anyhow!("missing job IP"))?;
            let addr = ip.trim().parse::<std::net::Ipv4Addr>()?;
            anyhow::ensure!(services.iter().all(|s| s.ip != addr.to_string()));
            anyhow::ensure!(std::fs::read_to_string(&overlay)? == source);
            Ok::<_, anyhow::Error>(())
        }
        .await;
        runner
            .compose(&id, &["down", "-v", "--remove-orphans"], DEPLOY_TIMEOUT)
            .await
            .unwrap();
        std::fs::remove_dir_all(base).unwrap();
        check.unwrap();
    }

    // Info: (20261219 - Luphia) ADR 0021：發布前任務以 next 設定執行，成功才 up；失敗時不動到正在執行的版本
    #[cfg(unix)]
    #[tokio::test]
    async fn release_runs_before_switch() {
        use caloud_core::agent::ReleaseTask;
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("caloud-envs-rel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("Dockerfile"), "FROM alpine\n").unwrap();
        let git = base.join("git.sh");
        std::fs::write(
            &git,
            format!(
                "#!/bin/sh\ncase \"$*\" in *' checkout '*) cp -R '{repo}/.' \"$2\";; *' rev-parse '*) echo 98b705d0123456789abcdef0123456789abcdef0;; esac\nexit 0\n",
                repo = repo.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
        let docker = fake_docker(
            &base,
            &format!(
                "case \"$*\" in *' run --rm -T migrate'*) echo \"migrating S=$S\"; [ -f '{f}' ] && {{ echo 'migration failed' >&2; exit 1; }};; esac",
                f = base.join("REL_FAIL").display()
            ),
        );
        let mut r = EnvRunner::new(docker, base.join("state"), vec!["1.1.1.1".into()]);
        r.git_bin = git.display().to_string();
        let spec = EnvSpec {
            switch_id: String::new(), switch_path: String::new(), published_ip: String::new(),
            id: "r1r2r3r4".into(),
            kind: "production".into(),
            compose: "services:\n  web:\n    build: .\n  migrate:\n    build: .\n    profiles: [tools]\n  debug:\n    image: busybox\n    profiles: [debug]\n".into(),
            subnet_index: 9,
            public_service: "web".into(),
            source: Some(EnvSource {
                cache: None,
                repo_url: "https://github.com/a/b".into(),
                commit: "98b705d0123456789abcdef0123456789abcdef0".into(),
                git_ref: None,
                compose_dir: String::new(),
                auth_header: None,
            }),
            build: Some(caloud_core::agent::BuildLimits { cpus: 2, memory_mb: 3072 }),
            release: vec![ReleaseTask { service: "migrate".into(), command: None }],
            platform_vars: vec![],
            limits: vec![],
            vars: vec![EnvValue {
                name: "S".into(),
                value: "secret-value".into(),
                user: true,
            }],
            strategy: String::new(),
            public_port: 0,
            gpus: vec![],
            prebuilt: vec![],
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let res = r.deploy_with(&spec, Some(&tx)).await;
        assert!(matches!(&res, AgentMsg::EnvStatus { status, .. } if status == "running"), "{res:?}");
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        let run_at = log.find("run --rm -T migrate").expect("release run");
        let up_at = log.find(" up -d --wait").expect("up");
        assert!(run_at < up_at, "先執行任務再切換：{log}");
        let cpus = 2.min(build::host_cpus());
        assert!(
            log.contains("compose.next.yml") && log.contains(&format!("--cpus {cpus} --memory 3072m")),
            "{log}"
        );
        let compose = std::fs::read_to_string(base.join("state/envs/r1r2r3r4/compose.yml")).unwrap();
        assert!(
            compose.contains("migrate:") && !compose.contains("debug:"),
            "release 服務保留、其他 profiles 移除：{compose}"
        );
        assert!(!base.join("state/envs/r1r2r3r4/compose.next.yml").exists(), "next 檔已換成正式檔");
        let mut stages = vec![];
        let mut lines = vec![];
        while let Ok(m) = rx.try_recv() {
            match m {
                AgentMsg::EnvStatus { stage: Some(s), .. } => stages.push(s),
                AgentMsg::EnvLog { line, .. } => lines.push(line),
                _ => {}
            }
        }
        assert_eq!(stages, ["fetch", "build", "release", "start"]);
        assert!(lines.iter().any(|l| l == "migrating S=***"), "{lines:?}");

        // Info: (20261219 - Luphia) 失敗：不 up、回報 release、正式檔不變
        std::fs::write(base.join("REL_FAIL"), "").unwrap();
        std::fs::write(base.join("docker.log"), "").unwrap();
        match r.deploy_with(&spec, None).await {
            AgentMsg::EnvStatus { status, stage, error, .. } => {
                assert_eq!((status.as_str(), stage.as_deref()), ("failed", Some("release")));
                assert!(error.unwrap().contains("migration failed"));
            }
            m => panic!("{m:?}"),
        }
        let log = std::fs::read_to_string(base.join("docker.log")).unwrap();
        assert!(!log.contains(" up -d"), "失敗時不切換：{log}");
        assert!(!base.join("state/envs/r1r2r3r4/compose.next.yml").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
