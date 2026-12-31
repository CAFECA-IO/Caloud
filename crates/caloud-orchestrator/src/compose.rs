use crate::policy::ValidatedCompose;
use serde::{Deserialize, Serialize};
use serde_yaml::value::{Tag, TaggedValue};
use serde_yaml::{Mapping, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

/// Info: (20261219 - Luphia) 以 `docker compose` CLI 管理每個 App（一個 App = 一個 compose project，ADR 0001）。
///
/// Info: (20261219 - Luphia) 目錄配置：`<data_dir>/apps/<app_id>/`
/// Info: (20261219 - Luphia) - 上傳的 compose：`compose.yml`、`.env`、`caloud.override.yml`
/// Info: (20261219 - Luphia) - Git 來源（ADR 0009）：`src/`（儲存庫）、`src/<path>/.env`、`caloud.override.yml`
#[derive(Clone)]
pub struct ComposeRunner {
    pub apps_dir: PathBuf,
    /// Info: (20261219 - Luphia) 被代理的容器加入的共用網路（Caloud 自己也在這個網路上）
    pub edge_network: String,
    /// Info: (20261219 - Luphia) docker CLI 路徑（`CALOUD_DOCKER_BIN`）
    pub docker_bin: String,
    /// Info: (20261219 - Luphia) git CLI 路徑（`CALOUD_GIT_BIN`）
    pub git_bin: String,
}

/// Info: (20261219 - Luphia) Git 來源（FR-APP-13）
#[derive(Debug, Clone)]
pub struct GitSource {
    pub url: String,
    pub git_ref: String,
    /// Info: (20261219 - Luphia) compose 所在目錄（相對儲存庫根目錄，"" 表示根目錄）
    pub path: String,
    pub compose_file: String,
}

/// Info: (20261219 - Luphia) 一次部署需要的設定
#[derive(Debug, Clone, Copy)]
pub struct DeploySpec<'a> {
    pub compose: &'a ValidatedCompose,
    pub git: Option<&'a GitSource>,
    /// Info: (20261219 - Luphia) `.env` 內容（FR-APP-14）
    pub env: Option<&'a str>,
    /// Info: (20261219 - Luphia) 只啟動這些 service（FR-APP-15）
    pub services: Option<&'a [String]>,
    /// Info: (20261219 - Luphia) 特權 App（FR-APP-16）
    pub privileged: bool,
    /// Info: (20261219 - Luphia) Caloud 保留的主機連接埠，會從特權 App 的 `ports` 移除
    pub reserved_ports: &'a [u16],
    /// Info: (20261219 - Luphia) 分配給這個 App 的專屬 IP（主機上實際綁定的位址）：主機 port 只綁在這些位址（FR-OPS-17，ADR 0037 §5）
    pub bind_ips: &'a [String],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceStatus {
    #[serde(rename = "Service")]
    pub service: String,
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "State")]
    pub state: String,
    #[serde(rename = "Health", default)]
    pub health: String,
}

impl ComposeRunner {
    pub fn new(apps_dir: PathBuf, edge_network: String, docker_bin: String, git_bin: String) -> Self {
        Self {
            apps_dir,
            edge_network,
            docker_bin,
            git_bin,
        }
    }

    /// Info: (20261219 - Luphia) 確保 edge 網路存在（啟動時呼叫一次）
    pub async fn ensure_edge_network(&self) -> anyhow::Result<()> {
        let ok = Command::new(&self.docker_bin)
            .args(["network", "inspect", &self.edge_network])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await?
            .success();
        if !ok {
            run(Command::new(&self.docker_bin).args(["network", "create", &self.edge_network])).await?;
        }
        Ok(())
    }

    fn app_dir(&self, app_id: &str) -> PathBuf {
        self.apps_dir.join(app_id)
    }

    /// Info: (20261219 - Luphia) compose 專案目錄：上傳的 compose 為 App 目錄；Git 來源為儲存庫中的指定目錄
    fn project_dir(&self, app_id: &str, git: Option<&GitSource>) -> PathBuf {
        match git {
            Some(g) => self.app_dir(app_id).join("src").join(&g.path),
            None => self.app_dir(app_id),
        }
    }

    fn compose_path(&self, app_id: &str, git: Option<&GitSource>) -> PathBuf {
        match git {
            Some(g) => self.project_dir(app_id, git).join(&g.compose_file),
            None => self.app_dir(app_id).join("compose.yml"),
        }
    }

    /// Info: (20261219 - Luphia) FR-APP-13：重新取得儲存庫的指定 ref（淺層），回傳 compose 檔內容
    pub async fn fetch_git(&self, app_id: &str, git: &GitSource) -> anyhow::Result<String> {
        let src = self.app_dir(app_id).join("src");
        crate::git::fetch_repo(&self.git_bin, &src, &git.url, Some(&git.git_ref)).await?;
        let path = self.compose_path(app_id, Some(git));
        tokio::fs::read_to_string(&path).await.map_err(|_| {
            anyhow::anyhow!(
                "儲存庫中找不到 {}，請確認目錄與檔名。",
                Path::new(&git.path).join(&git.compose_file).display()
            )
        })
    }

    /// Info: (20261219 - Luphia) 寫入 compose、`.env` 與 override，然後 `up -d --wait`（Git 來源加上 `--build`）。重複呼叫即為重新部署。
    pub async fn deploy(&self, app_id: &str, spec: DeploySpec<'_>) -> anyhow::Result<String> {
        let project = caloud_core::project_name(app_id);
        let dir = self.app_dir(app_id);
        tokio::fs::create_dir_all(&dir).await?;
        // Info: (20261219 - Luphia) Git 來源由呼叫端先以 fetch_git 取得並檢查（避免部署未經檢查的內容）
        if spec.git.is_none() {
            tokio::fs::write(dir.join("compose.yml"), serde_yaml::to_string(&spec.compose.doc)?).await?;
        }
        let env_path = self.project_dir(app_id, spec.git).join(".env");
        match spec.env {
            Some(env) => tokio::fs::write(&env_path, env).await?,
            None if spec.git.is_none() => {
                // Info: (20261219 - Luphia) 上傳的 compose 不保留舊的 .env；忽略不存在的情況
                let _ = tokio::fs::remove_file(&env_path).await;
            }
            None => {}
        }
        tokio::fs::write(dir.join("caloud.override.yml"), self.override_yaml(app_id, &spec)?).await?;

        let services: Vec<&str> = spec.services.unwrap_or_default().iter().map(String::as_str).collect();
        let log = self.deploy_log_path(app_id);
        let mut pull = vec!["pull", "--quiet", "--ignore-buildable"];
        pull.extend(&services);
        // Info: (20261219 - Luphia) 拉取失敗留給 up 回報
        let _ = self.compose_logged(app_id, spec.git, &pull, &log).await;
        let mut up = vec!["up", "-d", "--remove-orphans", "--wait", "--wait-timeout", "300"];
        if spec.git.is_some() {
            up.push("--build");
        }
        up.extend(&services);
        self.compose_logged(app_id, spec.git, &up, &log).await?;
        Ok(project)
    }

    /// Info: (20261219 - Luphia) 部署輸出檔（FR-APP-17、ADR 0036）：每次部署覆寫
    fn deploy_log_path(&self, app_id: &str) -> PathBuf {
        self.app_dir(app_id).join(DEPLOY_LOG)
    }

    /// Info: (20261219 - Luphia) 開始一次部署：清空部署輸出並寫入第一行
    pub async fn begin_deploy_log(&self, app_id: &str, line: &str) -> anyhow::Result<()> {
        tokio::fs::create_dir_all(self.app_dir(app_id)).await?;
        tokio::fs::write(self.deploy_log_path(app_id), format!("{line}\n")).await?;
        Ok(())
    }

    /// Info: (20261219 - Luphia) 在部署輸出最後加一行（部署結果）；App 目錄不存在（已刪除）時略過
    pub async fn append_deploy_log(&self, app_id: &str, line: &str) -> anyhow::Result<()> {
        use tokio::io::AsyncWriteExt;
        let dir = self.app_dir(app_id);
        if !tokio::fs::try_exists(&dir).await.unwrap_or(false) {
            return Ok(());
        }
        let mut f = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.deploy_log_path(app_id))
            .await?;
        f.write_all(format!("{line}\n").as_bytes()).await?;
        Ok(())
    }

    /// Info: (20261219 - Luphia) 最近一次部署輸出的最後 `tail` 行；從未部署時為空字串
    pub async fn deploy_log(&self, app_id: &str, tail: u32) -> anyhow::Result<String> {
        match tokio::fs::read(self.deploy_log_path(app_id)).await {
            Ok(b) => Ok(tail_lines(&String::from_utf8_lossy(&b), tail as usize, usize::MAX)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn stop(&self, app_id: &str, git: Option<&GitSource>) -> anyhow::Result<()> {
        self.compose(app_id, git, &["stop"]).await.map(|_| ())
    }

    /// Info: (20261219 - Luphia) 移除容器與網路；`purge_volumes` 為 true 時一併刪除資料
    pub async fn remove(&self, app_id: &str, git: Option<&GitSource>, purge_volumes: bool) -> anyhow::Result<()> {
        let mut args = vec!["down", "--remove-orphans"];
        if purge_volumes {
            args.push("--volumes");
        }
        self.compose(app_id, git, &args).await?;
        // Info: (20261219 - Luphia) App 目錄可能不存在（從未部署）
        let _ = tokio::fs::remove_dir_all(self.app_dir(app_id)).await;
        Ok(())
    }

    pub async fn status(&self, app_id: &str, git: Option<&GitSource>) -> anyhow::Result<Vec<ServiceStatus>> {
        let out = self.compose(app_id, git, &["ps", "--all", "--format", "json"]).await?;
        // Info: (20261219 - Luphia) 新版輸出 NDJSON，舊版輸出 JSON 陣列，兩者都接受
        if let Ok(v) = serde_json::from_str::<Vec<ServiceStatus>>(&out) {
            return Ok(v);
        }
        Ok(out
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect())
    }

    pub async fn logs(&self, app_id: &str, git: Option<&GitSource>, service: Option<&str>, tail: u32) -> anyhow::Result<String> {
        let tail = tail.to_string();
        let mut args = vec!["logs", "--no-color", "--timestamps", "--tail", &tail];
        if let Some(s) = service {
            args.push(s);
        }
        self.compose(app_id, git, &args).await
    }

    /// Info: (20261219 - Luphia) FR-APP-19：容器清單與依時間合併的 log（結構化，log 檢視器用）
    pub async fn container_logs(
        &self,
        app_id: &str,
        service: Option<&str>,
        tail: u32,
        since: Option<i64>,
    ) -> anyhow::Result<caloud_core::agent::ContainerLogs> {
        crate::logs::collect(&self.docker_bin, &caloud_core::project_name(app_id), service, tail, since).await
    }

    /// Info: (20261219 - Luphia) FR-APP-07、FR-APP-16：Caloud 加入的設定（docs/07-security.md §3.4、§3.5）
    pub fn override_yaml(&self, app_id: &str, spec: &DeploySpec<'_>) -> anyhow::Result<String> {
        let project = caloud_core::project_name(app_id);
        let mut services = Mapping::new();
        for name in &spec.compose.services {
            let orig = spec.compose.doc["services"][name.as_str()]
                .as_mapping()
                .cloned()
                .unwrap_or_default();
            let host_network = orig.get("network_mode").and_then(Value::as_str) == Some("host");
            let mut svc = Mapping::new();

            // Info: (20261219 - Luphia) host 網路的 service 不能加入其他網路；其餘接上 edge 網路並以 <project>-<service> 為 alias
            if !host_network {
                let mut edge = Mapping::new();
                edge.insert(
                    "aliases".into(),
                    Value::Sequence(vec![caloud_core::model_upstream_host(app_id, name).into()]),
                );
                let mut nets = Mapping::new();
                nets.insert("default".into(), Value::Mapping(Mapping::new()));
                nets.insert(self.edge_network.clone().into(), Value::Mapping(edge));
                svc.insert("networks".into(), Value::Mapping(nets));
            }
            let mut labels = Mapping::new();
            labels.insert("io.caloud.app".into(), app_id.into());
            labels.insert("io.caloud.project".into(), project.clone().into());
            svc.insert("labels".into(), Value::Mapping(labels));
            // Info: (20261219 - Luphia) 已設定的 restart 一律保留（例如一次性的初始化 service 為 "no"）
            if !orig.contains_key("restart") {
                svc.insert("restart".into(), "unless-stopped".into());
            }
            if !spec.privileged {
                // Info: (20261219 - Luphia) 預設資源上限，避免單一 App 拖垮主機（之後可改為依使用者配額）
                svc.insert("mem_limit".into(), "1g".into());
                svc.insert("pids_limit".into(), 512.into());
            }
            // Info: (20261219 - Luphia) 特權 App：移除 Caloud 保留的主機連接埠，改由網域轉發；有專屬 IP 時其餘的 port 只綁在該 IP
            if let Some(ports) = orig.get("ports").and_then(Value::as_sequence) {
                let kept: Vec<Value> = ports
                    .iter()
                    .filter(|p| !host_port(p).is_some_and(|h| spec.reserved_ports.contains(&h)))
                    .flat_map(|p| bind_port(p, spec.bind_ips))
                    .collect();
                if &kept != ports {
                    svc.insert(
                        "ports".into(),
                        Value::Tagged(Box::new(TaggedValue {
                            tag: Tag::new("override"),
                            value: Value::Sequence(kept),
                        })),
                    );
                }
            }
            // Info: (20261219 - Luphia) host 網路的服務無法由 Docker 限制位址：交給服務自行綁定
            if let Some(first) = spec.bind_ips.iter().find(|i| !i.contains(':')).or(spec.bind_ips.first()) {
                let mut env = Mapping::new();
                env.insert("CALOUD_BIND_IP".into(), first.clone().into());
                env.insert("CALOUD_BIND_IPS".into(), spec.bind_ips.join(",").into());
                svc.insert("environment".into(), Value::Mapping(env));
            }
            services.insert(name.clone().into(), Value::Mapping(svc));
        }
        let mut edge_def = Mapping::new();
        edge_def.insert("external".into(), true.into());
        edge_def.insert("name".into(), self.edge_network.clone().into());
        let mut networks = Mapping::new();
        networks.insert(self.edge_network.clone().into(), Value::Mapping(edge_def));
        let mut root = Mapping::new();
        root.insert("services".into(), Value::Mapping(services));
        root.insert("networks".into(), Value::Mapping(networks));
        Ok(serde_yaml::to_string(&Value::Mapping(root))?)
    }

    /// Info: (20261219 - Luphia) 有 compose 檔時帶入檔案；沒有時（從未部署或已刪除）只以專案名稱操作既有容器
    async fn compose(&self, app_id: &str, git: Option<&GitSource>, args: &[&str]) -> anyhow::Result<String> {
        run(&mut self.compose_cmd(app_id, git, args).await).await
    }

    /// Info: (20261219 - Luphia) 同 `compose`，但 stdout 與 stderr 附加到部署輸出 `log`；失敗時錯誤訊息為輸出的最後幾行（ADR 0036）
    async fn compose_logged(&self, app_id: &str, git: Option<&GitSource>, args: &[&str], log: &Path) -> anyhow::Result<()> {
        let mut cmd = self.compose_cmd(app_id, git, args).await;
        let out = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
        // Info: (20261219 - Luphia) 部署任務被中止或逾時（future 被丟棄）時一併結束 docker compose
        let status = cmd
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out)
            .kill_on_drop(true)
            .status()
            .await?;
        if !status.success() {
            let text = tokio::fs::read(log).await.unwrap_or_default();
            let tail = tail_lines(&String::from_utf8_lossy(&text), ERROR_LINES, ERROR_CHARS);
            let msg = if tail.trim().is_empty() {
                format!("docker compose 失敗（{status}）")
            } else {
                tail
            };
            return Err(ComposeFailed(msg).into());
        }
        Ok(())
    }

    async fn compose_cmd(&self, app_id: &str, git: Option<&GitSource>, args: &[&str]) -> Command {
        let dir = self.app_dir(app_id);
        let project = caloud_core::project_name(app_id);
        let compose_path = self.compose_path(app_id, git);
        let mut cmd = Command::new(&self.docker_bin);
        // Info: (20261231 - Luphia) FR-ENV-06 不將控制面保護鑰交給系統服務的 Compose 插值。
        cmd.env_remove("CALOUD_BACKUP_KEY").env_remove("CALOUD_MASTER_KEY");
        cmd.arg("compose").args(["-p", &project]);
        if tokio::fs::try_exists(&compose_path).await.unwrap_or(false) {
            cmd.arg("--project-directory")
                .arg(self.project_dir(app_id, git))
                .arg("-f")
                .arg(&compose_path)
                .arg("-f")
                .arg(dir.join("caloud.override.yml"));
        }
        cmd.args(args);
        if tokio::fs::try_exists(&dir).await.unwrap_or(false) {
            cmd.current_dir(&dir);
        }
        cmd
    }
}

/// Info: (20261219 - Luphia) `docker compose` 部署失敗，訊息為部署輸出的最後幾行（已寫在部署輸出中，FR-APP-17）
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ComposeFailed(pub String);

const DEPLOY_LOG: &str = "deploy.log";
/// Info: (20261219 - Luphia) 部署失敗時錯誤訊息保留的輸出行數與字數（FR-APP-17）
const ERROR_LINES: usize = 20;
const ERROR_CHARS: usize = 2000;

/// Info: (20261219 - Luphia) 最後 `lines` 行，總長超過 `max_chars` 時從前面截掉
fn tail_lines(text: &str, lines: usize, max_chars: usize) -> String {
    let all: Vec<&str> = text.trim_end().lines().collect();
    let out = all[all.len().saturating_sub(lines)..].join("\n");
    let n = out.chars().count();
    if n <= max_chars {
        return out;
    }
    out.chars().skip(n - max_chars).collect()
}

/// Info: (20261219 - Luphia) ports 項目的主機埠；無法判斷（只有容器埠、變數、範圍）時回傳 None
fn host_port(p: &Value) -> Option<u16> {
    match p {
        Value::String(s) => {
            let spec = s.split('/').next().unwrap_or_default();
            let parts: Vec<&str> = spec.split(':').collect();
            let host = match parts.len() {
                2 => parts[0],
                3 => parts[1],
                _ => return None,
            };
            host.parse().ok()
        }
        Value::Mapping(m) => match m.get("published") {
            Some(Value::Number(n)) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
            Some(Value::String(s)) => s.parse().ok(),
            _ => None,
        },
        _ => None,
    }
}

/// Info: (20261219 - Luphia) 把沒有指定主機位址的 port 改綁到每個專屬 IP；已寫明位址、只有容器埠或含變數的項目不動
fn bind_port(p: &Value, ips: &[String]) -> Vec<Value> {
    if ips.is_empty() {
        return vec![p.clone()];
    }
    match p {
        Value::String(s) if !s.contains('$') && !s.starts_with('[') => {
            let (spec, proto) = match s.split_once('/') {
                Some((a, b)) => (a, format!("/{b}")),
                None => (s.as_str(), String::new()),
            };
            match spec.split(':').collect::<Vec<_>>()[..] {
                [host, container] => ips
                    .iter()
                    .map(|ip| {
                        let ip = if ip.contains(':') { format!("[{ip}]") } else { ip.clone() };
                        Value::String(format!("{ip}:{host}:{container}{proto}"))
                    })
                    .collect(),
                _ => vec![p.clone()],
            }
        }
        Value::Mapping(m) if m.contains_key("published") && !m.contains_key("host_ip") => ips
            .iter()
            .map(|ip| {
                let mut m = m.clone();
                m.insert("host_ip".into(), ip.clone().into());
                Value::Mapping(m)
            })
            .collect(),
        _ => vec![p.clone()],
    }
}

async fn run(cmd: &mut Command) -> anyhow::Result<String> {
    let out = cmd.stdin(Stdio::null()).kill_on_drop(true).output().await?;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{validate_with, Policy};

    fn runner() -> ComposeRunner {
        ComposeRunner::new("/tmp".into(), "edge".into(), "docker".into(), "git".into())
    }

    // Info: (20261219 - Luphia) FR-APP-17：錯誤訊息只取部署輸出的最後幾行
    #[test]
    fn tail_lines_keeps_last_lines_and_chars() {
        let text = (1..=30).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n") + "\n";
        let t = tail_lines(&text, 20, usize::MAX);
        assert!(t.starts_with("line 11\n") && t.ends_with("line 30"), "{t}");
        assert_eq!(tail_lines(&text, 20, 7), "line 30");
        assert_eq!(tail_lines("", 20, 100), "");
        assert_eq!(tail_lines("一二三四", 5, 2), "三四");
    }

    // Info: (20261219 - Luphia) FR-APP-16：特權 App 移除保留連接埠、保留 restart、host 網路不加入 edge、不設資源上限
    #[test]
    fn privileged_override_strips_reserved_ports() {
        let y = "services:\n  relay:\n    build: .\n    ports: ['80:80', '443:443', '7842:7842/udp']\n  init:\n    build: .\n    restart: 'no'\n  lk:\n    build: .\n    network_mode: host\n";
        let c = validate_with(
            y,
            Policy {
                privileged: true,
                repo_depth: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        let spec = DeploySpec {
            compose: &c,
            git: None,
            env: None,
            services: None,
            privileged: true,
            reserved_ports: &[80, 443, 8080],
            bind_ips: &[],
        };
        let out = runner().override_yaml("12345678-aaaa-bbbb-cccc-000000000000", &spec).unwrap();
        let v: Value = serde_yaml::from_str(&out).unwrap();
        let relay = &v["services"]["relay"];
        let Value::Tagged(t) = &relay["ports"] else {
            panic!("ports 應為 !override：{out}")
        };
        assert_eq!(t.tag, Tag::new("override"));
        assert_eq!(t.value, Value::Sequence(vec!["7842:7842/udp".into()]));
        assert!(out.contains("!override"));
        assert!(v["services"]["init"].get("restart").is_none(), "已設定的 restart 不覆寫");
        assert!(v["services"]["lk"].get("networks").is_none(), "host 網路不加入 edge");
        assert!(relay.get("mem_limit").is_none());
    }

    // Info: (20261219 - Luphia) FR-APP-07：一般 App 維持原本的隔離與上限
    #[test]
    fn regular_override_keeps_limits() {
        let c = crate::validate("services: {web: {image: nginx}}").unwrap();
        let spec = DeploySpec {
            compose: &c,
            git: None,
            env: None,
            services: None,
            privileged: false,
            reserved_ports: &[80],
            bind_ips: &[],
        };
        let v: Value = serde_yaml::from_str(&runner().override_yaml("12345678-aaaa-bbbb-cccc-000000000000", &spec).unwrap()).unwrap();
        assert_eq!(v["services"]["web"]["mem_limit"], "1g");
        assert_eq!(v["services"]["web"]["restart"], "unless-stopped");
        assert!(v["services"]["web"]["networks"].get("edge").is_some());
    }

    // Info: (20261219 - Luphia) FR-OPS-17：有專屬 IP 時主機 port 只綁在該 IP，host 網路的服務取得 CALOUD_BIND_IP
    #[test]
    fn dedicated_ips_bind_host_ports() {
        let y = "services:\n  relay:\n    build: .\n    ports: ['80:80', '7842:7842/udp', '127.0.0.1:9000:9000', '3000', {target: 5349, published: 5349}]\n  lk:\n    build: .\n    network_mode: host\n";
        let c = validate_with(
            y,
            Policy {
                privileged: true,
                repo_depth: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        let ips = vec!["2001:db8::9".to_string(), "203.0.113.9".to_string()];
        let spec = DeploySpec {
            compose: &c,
            git: None,
            env: None,
            services: None,
            privileged: true,
            reserved_ports: &[80, 443],
            bind_ips: &ips,
        };
        let out = runner().override_yaml("12345678-aaaa-bbbb-cccc-000000000000", &spec).unwrap();
        let v: Value = serde_yaml::from_str(&out).unwrap();
        let Value::Tagged(t) = &v["services"]["relay"]["ports"] else {
            panic!("ports 應為 !override：{out}")
        };
        let ports = t.value.as_sequence().unwrap();
        assert_eq!(ports[0], Value::from("[2001:db8::9]:7842:7842/udp"));
        assert_eq!(ports[1], Value::from("203.0.113.9:7842:7842/udp"));
        assert_eq!(ports[2], Value::from("127.0.0.1:9000:9000"), "已寫明位址的不動");
        assert_eq!(ports[3], Value::from("3000"));
        assert_eq!(ports[4]["host_ip"], "2001:db8::9");
        assert_eq!(ports[5]["host_ip"], "203.0.113.9");
        assert_eq!(ports.len(), 6);
        let env = &v["services"]["lk"]["environment"];
        assert_eq!(env["CALOUD_BIND_IP"], "203.0.113.9", "優先 IPv4");
        assert_eq!(env["CALOUD_BIND_IPS"], "2001:db8::9,203.0.113.9");
        assert_eq!(bind_port(&"7842:7842".into(), &[]), vec![Value::from("7842:7842")]);
        assert_eq!(
            bind_port(&"${PORT:-7843}:7843/udp".into(), &ips),
            vec![Value::from("${PORT:-7843}:7843/udp")]
        );
    }

    #[test]
    fn host_port_parsing() {
        assert_eq!(host_port(&"80:80".into()), Some(80));
        assert_eq!(host_port(&"127.0.0.1:8080:80".into()), Some(8080));
        assert_eq!(host_port(&"7842:7842/udp".into()), Some(7842));
        assert_eq!(host_port(&"3000".into()), None);
        assert_eq!(host_port(&"${PORT:-7843}:7843/udp".into()), None);
    }
}
