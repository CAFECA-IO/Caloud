//! Info: (20261219 - Luphia) 容器 log（FR-APP-19，docs/06 §6.1 `LOGS`）：控制面經通道開 stream 查詢環境的容器與 log。
//!
//! Info: (20261219 - Luphia) 只讀取屬於這個環境（compose 專案 `caloud-env-<id>`，藍綠時為目前的 slot）的容器。
use crate::envs::EnvRunner;
use caloud_core::agent::{ContainerInfo, ContainerLogs, LogsRequest};
use caloud_orchestrator::sandbox;

impl EnvRunner {
    /// Info: (20261219 - Luphia) 環境的容器與 log（只限這個節點上的環境）
    pub async fn container_logs(&self, req: &LogsRequest) -> anyhow::Result<ContainerLogs> {
        let found = self.active_containers(&req.env_id).await?;
        caloud_orchestrator::logs::collect_from(&self.docker_bin, found, req.service.as_deref(), req.tail, req.since).await
    }

    // Info: (20261220 - Luphia) FR-OPS-39 藍綠部署僅替換建置服務，資料服務繼續在 A 運作。
    async fn active_containers(&self, id: &str) -> anyhow::Result<Vec<(String, ContainerInfo)>> {
        anyhow::ensure!(
            caloud_core::agent::valid_env_id(id) && self.dir.join(id).is_dir(),
            "invalid environment"
        );
        let mut found = caloud_orchestrator::logs::inventory(&self.docker_bin, &sandbox::project(id)).await?;
        if self.slot_b_active(id) {
            let b = caloud_orchestrator::logs::inventory(&self.docker_bin, &sandbox::project_b(id)).await?;
            found.retain(|(_, c)| !b.iter().any(|(_, v)| v.service == c.service));
            found.extend(b);
            found.sort_by(|a, b| a.1.service.cmp(&b.1.service).then(a.1.name.cmp(&b.1.name)));
        }
        Ok(found)
    }
}

// Info: (20261220 - Luphia) FR-OPS-39 Docker 原始百分比，未知或無效欄位保留為空。
fn percent(raw: &str) -> Option<f64> {
    raw.trim()
        .trim_end_matches('%')
        .parse::<f64>()
        .ok()
        .filter(|x| x.is_finite() && *x >= 0.)
}
impl EnvRunner {
    pub(crate) async fn stats(&self, req: &str) -> anyhow::Result<Vec<u8>> {
        use serde_json::json;
        use std::time::Duration;
        let (id, gpu) = req.split_once(' ').ok_or_else(|| anyhow::anyhow!("missing stats arguments"))?;
        let indexes = if gpu == "-" {
            vec![]
        } else {
            gpu.split(',').map(str::parse::<u32>).collect::<Result<Vec<_>, _>>()?
        };
        let found = self.active_containers(id).await?;
        let mut args = vec![
            "stats",
            "--no-stream",
            "--no-trunc",
            "--format",
            "{{.ID}}\t{{.CPUPerc}}\t{{.MemPerc}}",
        ];
        args.extend(found.iter().filter(|(_, c)| c.state == "running").map(|(key, _)| key.as_str()));
        let text = if args.len() > 5 {
            self.docker(&args, Duration::from_secs(8)).await?
        } else {
            String::new()
        };
        let mut details = std::collections::HashMap::new();
        if !found.is_empty() {
            let mut inspect = vec![
                "inspect",
                "--format",
                "{{.Id}} {{len .Mounts}} {{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}} {{.HostConfig.Runtime}}",
            ];
            inspect.extend(found.iter().map(|(id, _)| id.as_str()));
            if let Ok(raw) = self.docker(&inspect, Duration::from_secs(4)).await {
                for line in raw.lines() {
                    if let [key, mounts, health, runtime] = line.split_whitespace().collect::<Vec<_>>().as_slice() {
                        details.insert(
                            key.to_string(),
                            (*mounts == "0" && *runtime == sandbox::RUNTIME, health.to_string()),
                        );
                    }
                }
            }
        }
        let mut containers = vec![];
        for (key, c) in found {
            let usage = text.lines().find_map(|l| {
                let mut parts = l.split('\t');
                (parts.next()? == key).then(|| (parts.next().and_then(percent), parts.next().and_then(percent)))
            });
            let (cpu, memory) = usage.unwrap_or_default();
            let entry = details.get(&key);
            let recoverable = entry.is_some_and(|e| e.0) && c.state == "exited" && !c.oom_killed && (1..=125).contains(&c.exit_code);
            containers.push(json!({"id":key,"health":entry.map(|v|&v.1),"recoverable":recoverable,"service":c.service,"name":c.name,"state":c.state,"restarts":c.restarts,"oom":c.oom_killed,"started":c.started_at,"cpu":cpu,"memory":memory}));
        }
        let mut cards = vec![];
        if !indexes.is_empty() {
            // Info: (20261220 - Luphia) FR-OPS-39 舊驅動未提供忙碌率時不虛構零值。
            if let Ok(Ok(out)) = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::process::Command::new("nvidia-smi")
                    .args(["--query-gpu=index,utilization.gpu", "--format=csv,noheader,nounits"])
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            {
                for row in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some((idx, v)) = row.split_once(',') {
                        if idx.trim().parse::<u32>().is_ok_and(|n| indexes.contains(&n)) {
                            cards.extend(percent(v));
                        }
                    }
                }
            }
        }
        Ok(serde_json::to_vec(&json!({"containers":containers,"gpu":cards}))?)
    }
}

// Info: (20261225 - Luphia) FR-OPS-40 只啟動當前環境原有容器。鎖內重新查驗，不接受名稱替代 ID。
impl EnvRunner {
    pub(crate) async fn recover(&self, req: &str) -> anyhow::Result<()> {
        use std::time::Duration;
        let parts = req.split_whitespace().collect::<Vec<_>>();
        let [env, service, id] = parts.as_slice() else {
            anyhow::bail!("invalid recovery")
        };
        anyhow::ensure!(caloud_core::agent::valid_env_id(env) && id.len() == 64 && id.bytes().all(|x| x.is_ascii_hexdigit()));
        let lock = self.lock(env);
        let _guard = lock.try_lock()?;
        let found = self.active_containers(env).await?;
        anyhow::ensure!(found.iter().filter(|(_, c)| c.service == *service).count() == 1);
        anyhow::ensure!(found.iter().any(|(key, c)| key == id
            && c.service == *service
            && c.state == "exited"
            && !c.oom_killed
            && (1..=125).contains(&c.exit_code)));
        anyhow::ensure!(found.iter().all(|(key, c)| key == id || c.state == "running"));
        let raw = self
            .docker(
                &[
                    "inspect",
                    "--format",
                    "{{.State.Status}} {{.State.OOMKilled}} {{len .Mounts}} {{.HostConfig.Runtime}} {{.State.ExitCode}}",
                    id,
                ],
                Duration::from_secs(4),
            )
            .await?;
        let parts = raw.split_whitespace().collect::<Vec<_>>();
        anyhow::ensure!(
            matches!(parts.as_slice(),["exited","false","0",runtime,n] if *runtime == sandbox::RUNTIME && n.parse::<i32>().is_ok_and(|x|(1..=125).contains(&x)))
        );
        self.docker(&["start", id], Duration::from_secs(12)).await?;
        Ok(())
    }
}
