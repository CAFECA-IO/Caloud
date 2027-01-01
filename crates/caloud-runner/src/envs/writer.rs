//! Info: (20270101 - Luphia) FR-ENV-26 舊寫入者確實離開後才允許建立新版，回退時套用同一規則。
use super::*;
use anyhow::ensure;
use caloud_orchestrator::handoff::WriterPlan;
use std::collections::{BTreeMap, BTreeSet};

const CHECK: Duration = Duration::from_secs(8);
// Info: (20270101 - Luphia) 只要求必要欄位，不讀容器環境變數、啟動命令或主機路徑。
const FIELDS: &str = r#"[{{json .Id}},{{json (or (index .Config.Labels "com.docker.compose.project") "")}},{{json (or (index .Config.Labels "com.docker.compose.service") "")}},{{json (or (index .Config.Labels "io.caloud.env") "")}},{{json .State.Status}},{{json .HostConfig.RestartPolicy.Name}},{{json .State.ExitCode}},{{json .State.OOMKilled}},{{json .State.StartedAt}},[{{range $i,$m := .Mounts}}{{if $i}},{{end}}[{{json $m.Type}},{{if eq $m.Type "volume"}}{{json $m.Name}}{{else}}""{{end}},{{json $m.Destination}},{{json $m.RW}}]{{end}}]]"#;
type Inspect = (
    String,
    String,
    String,
    String,
    String,
    String,
    i32,
    bool,
    String,
    Vec<(String, String, String, bool)>,
);
type Instances = BTreeMap<String, String>;

// Info: (20270101 - Luphia) FR-ENV-26 僅在啟用 init 的首次交接考慮舊休眠副本。入口永遠不得使用此判斷。
fn adopting_init(old: &serde_yaml::Value, new: &serde_yaml::Value) -> bool {
    let pinned = old["image"]
        .as_str()
        .and_then(|v| v.rsplit_once("@sha256:"))
        .is_some_and(|(name, digest)| !name.is_empty() && digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()));
    let command = &old["command"];
    let idle = |s: &str| {
        s.split_ascii_whitespace()
            .collect::<Vec<_>>()
            .windows(2)
            .any(|w| w[0] == "sleep" && matches!(w[1], "infinity" | "infinity;"))
    };
    pinned
        && old["image"] == new["image"]
        && old["init"].as_bool() != Some(true)
        && new["init"].as_bool() == Some(true)
        && new["x-caloud"]["follow_slot"].as_bool() == Some(true)
        && (command.as_str().is_some_and(idle)
            || command
                .as_sequence()
                .is_some_and(|v| v.iter().filter_map(serde_yaml::Value::as_str).any(idle)))
}

// Info: (20270101 - Luphia) FR-ENV-26 固定唯讀探針。只比對 PID 1 與同一個 PID namespace 中的行程數。
// Info: (20270101 - Luphia) FR-ENV-26 不透過 shell 組合 Docker 參數，無法取得肯定結果時仍要求正常退出。
const IDLE: &str = r#"set -eu
for task in /proc/[0-9]*; do
  case "$task" in /proc/1|/proc/$$) ;; *) exit 1 ;; esac
done
IFS= read -r task < /proc/1/comm
[ "$task" = sleep ]
[ "$(tr '\000' ':' < /proc/1/cmdline)" = 'sleep:infinity:' ]
"#;

async fn idle(r: &EnvRunner, id: &str) -> bool {
    let mut cmd = Command::new(&r.docker_bin);
    cmd.args(["exec", id, "/bin/sh", "-c", IDLE])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    matches!(tokio::time::timeout(Duration::from_secs(3),cmd.status()).await,Ok(Ok(status)) if status.success())
}

fn stopped(code: i32, oom: bool, dormant: bool) -> bool {
    !oom && (matches!(code, 0 | 143) || code == 137 && dormant)
}

pub(super) struct Writer {
    id: String,
    project: String,
    next: String,
    old: String,
    deployment: String,
    tx: UnboundedSender<AgentMsg>,
    moving: Vec<String>,
    original: Instances,
    legacy: Instances,
    sleeping: Instances,
    plan: WriterPlan,
    to_b: bool,
    target: String,
    host: String,
    path: String,
}

impl Writer {
    pub(super) async fn new(
        r: &EnvRunner,
        env: &EnvSpec,
        log: &Log<'_>,
        plan: WriterPlan,
        moving: &[String],
        to_b: bool,
    ) -> anyhow::Result<Self> {
        ensure!(
            !env.switch_id.is_empty() && env.release.is_empty() && env.public_port > 0 && plan.owners.len() <= 64,
            "單一寫入者需要 HTTP 交接與最多 64 個可寫卷"
        );
        // Info: (20270101 - Luphia) FR-ENV-26 與控制面的正式環境相依檢查使用同一個平台值。
        let mut kinds = env.platform_vars.iter().filter(|v| v.name == "CALOUD_ENV");
        anyhow::ensure!(
            env.kind == "production"
                && kinds.next().is_some_and(|v| v.value == "production")
                && kinds.next().is_none()
                && !env.vars.iter().any(|v| v.name == "CALOUD_ENV"),
            "無法核對正式環境的單一寫入者設定"
        );
        let project = sandbox::project(&env.id);
        let b = sandbox::project_b(&env.id);
        let (old, next) = if to_b { (project.clone(), b) } else { (b, project.clone()) };
        let mut w = Self {
            id: env.id.clone(),
            project,
            next,
            old,
            deployment: env.switch_id.clone(),
            tx: log.tx.cloned().ok_or_else(|| anyhow::anyhow!("缺少入口排空通道"))?,
            moving: moving.to_owned(),
            original: Instances::new(),
            legacy: Instances::new(),
            sleeping: Instances::new(),
            plan,
            to_b,
            target: r
                .smoke_target
                .clone()
                .unwrap_or_else(|| format!("{}:{}", env.published_ip, env.public_port)),
            host: env
                .platform_vars
                .iter()
                .find(|v| v.name == "CALOUD_HOST")
                .map_or("localhost", |v| v.value.as_str())
                .to_owned(),
            path: if env.switch_path.is_empty() {
                "/".to_owned()
            } else {
                env.switch_path.clone()
            },
        };
        let physical = w.physical();
        let mut args = vec![
            "volume",
            "inspect",
            "--format",
            r#"[{{json .Name}},{{json .Driver}},{{json .Options}}]"#,
        ];
        args.extend(physical.iter().map(String::as_str));
        let listing = r.docker(&args, CHECK).await?;
        let mut checked = BTreeSet::new();
        for line in listing.lines() {
            let (name, driver, options): (String, String, Option<BTreeMap<String, String>>) = serde_json::from_str(line)?;
            ensure!(driver == "local" && options.is_none_or(|m| m.is_empty()), "交接僅支援本機卷");
            checked.insert(name);
        }
        ensure!(checked == physical, "交接卷清單不符");
        w.original = w.inspect(r, Some(&w.old), false).await?;
        Ok(w)
    }

    pub(super) fn legacy(mut self, old: &serde_yaml::Value, new: &serde_yaml::Value, kind: &str) -> Self {
        if kind == "production" {
            for name in self.moving.iter().skip(1) {
                if self.plan.owners.values().any(|v| v == name)
                    && adopting_init(&old["services"][name.as_str()], &new["services"][name.as_str()])
                {
                    if let Some(image) = old["services"][name.as_str()]["image"].as_str() {
                        self.legacy.insert(name.clone(), image.to_owned());
                    }
                }
            }
        }
        self
    }

    async fn read_idle(&self, r: &EnvRunner, service: &str) -> Option<String> {
        let id = self.original.get(service)?;
        let image = self.legacy.get(service)?;
        if !idle(r, id).await {
            return None;
        }
        // Info: (20270101 - Luphia) FR-ENV-26 啟動時間不符或無法讀取時不承認休眠。
        let started = r
            .docker(
                &["container", "inspect", "--format", "{{.Config.Image}} {{.State.StartedAt}}", id],
                CHECK,
            )
            .await
            .ok()?;
        let started = started.trim().strip_prefix(image)?.strip_prefix(' ')?;
        (!started.is_empty() && started.ends_with('Z')).then(|| started.to_owned())
    }

    fn physical(&self) -> BTreeSet<String> {
        self.plan.owners.keys().map(|s| format!("{}_{s}", self.project)).collect()
    }

    // Info: (20270101 - Luphia) FR-ENV-26 一併查核非專案容器對相同卷的使用。不得將未啟動、暫停或重啟中當成已釋放。
    async fn inspect(&self, r: &EnvRunner, active: Option<&str>, allow_partial: bool) -> anyhow::Result<Instances> {
        let physical = self.physical();
        let mut lookups = tokio::task::JoinSet::new();
        for filter in physical
            .iter()
            .map(|vol| format!("volume={vol}"))
            .chain([format!("label=io.caloud.env={}", self.id)])
        {
            let r = r.clone();
            lookups.spawn(async move { r.docker(&["ps", "-aq", "--no-trunc", "--filter", &filter], CHECK).await });
        }
        let mut ids = BTreeSet::new();
        while let Some(job) = lookups.join_next().await {
            for id in job??.lines() {
                ensure!(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()), "無法核對容器識別");
                ids.insert(id.to_string());
            }
        }
        ensure!(!ids.is_empty() && ids.len() <= 512, "無法辨識交接容器");
        let mut args = vec!["container", "inspect", "--format", FIELDS];
        args.extend(ids.iter().map(String::as_str));
        let raw = r.docker(&args, CHECK).await?;
        let mut live = Instances::new();
        let mut previous = Instances::new();
        for line in raw.lines() {
            let (id, project, service, label, status, policy, code, oom, started, mounts): Inspect = serde_json::from_str(line)?;
            ensure!(ids.remove(&id), "交接容器清單變動");
            let slot = project == self.old || project == self.next;
            let expected = self.plan.mounts.get(&service).filter(|_| slot && label == self.id);
            if let Some(layout) = expected {
                ensure!(matches!(policy.as_str(), "no" | "" | "unless-stopped"), "交接容器重啟政策不安全");
                let mut found = BTreeMap::new();
                for (kind, source, path, rw) in mounts {
                    if kind == "bind" && path == "/etc/resolv.conf" && !rw {
                        continue;
                    }
                    ensure!(kind == "volume", "交接容器有額外的掛載");
                    let key = source
                        .strip_prefix(&format!("{}_", self.project))
                        .ok_or_else(|| anyhow::anyhow!("卷不屬於原環境"))?;
                    ensure!(found.insert(path, (key.to_owned(), rw)).is_none(), "卷路徑重複");
                }
                ensure!(layout == &found, "交接容器掛載與核准內容不符");
                if project == self.old {
                    ensure!(previous.insert(service.clone(), id.clone()).is_none(), "原服務不是單例");
                }
                if status == "exited" && project == self.old && (active != Some(self.old.as_str()) || allow_partial) {
                    if self.plan.owners.values().any(|v| v == &service) && !allow_partial {
                        ensure!(
                            stopped(code, oom, self.sleeping.get(&service) == Some(&started)),
                            "舊寫入者未正常退出，禁止啟動新版"
                        );
                    }
                    continue;
                }
                ensure!(
                    status == "running" && active == Some(project.as_str()) && live.insert(service, id).is_none(),
                    "舊槽或候選服務未完全釋放"
                );
            } else {
                ensure!(
                    !mounts.iter().any(|(_, source, _, rw)| *rw && physical.contains(source)),
                    "另有容器持有交接卷的可寫掛載"
                );
            }
        }
        ensure!(
            ids.is_empty() && (self.original.is_empty() || previous == self.original),
            "原槽實例發生變更"
        );
        if active.is_some() && !allow_partial {
            ensure!(live.keys().eq(self.plan.mounts.keys()), "交接服務不齊");
        }
        Ok(live)
    }

    pub(super) async fn stop(&mut self, r: &EnvRunner, vars: &[EnvValue]) -> anyhow::Result<()> {
        self.inspect(r, Some(&self.old), false).await?;
        for service in self.legacy.keys() {
            if let Some(started) = self.read_idle(r, service).await {
                self.sleeping.insert(service.clone(), started);
            }
        }
        let key = format!("writer/{}", self.deployment);
        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            let mut map = r.switches.lock().unwrap_or_else(|e| e.into_inner());
            ensure!(!map.contains_key(&key), "交接已進行中");
            map.insert(key.clone(), tx);
        }
        let sent = self
            .tx
            .send(AgentMsg::WriterDrain {
                env_id: self.id.clone(),
                switch_id: self.deployment.clone(),
            })
            .is_ok();
        let accepted = sent && matches!(tokio::time::timeout(Duration::from_secs(15), rx).await, Ok(Ok(true)));
        r.switches.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        ensure!(accepted, "入口尚未排空，保留原版");
        self.inspect(r, Some(&self.old), false).await?;
        for service in self.moving.iter().rev() {
            if self.sleeping.contains_key(service) && self.read_idle(r, service).await.as_ref() != self.sleeping.get(service) {
                self.sleeping.remove(service);
            }
            r.slot_command(&self.id, !self.to_b, &["stop", "--timeout", "10", service], vars)
                .await?;
        }
        self.inspect(r, None, false).await?;
        Ok(())
    }

    pub(super) async fn check_new(&self, r: &EnvRunner) -> anyhow::Result<()> {
        self.inspect(r, Some(&self.next), false).await.map(|_| ())
    }

    pub(super) async fn restore(&self, r: &EnvRunner) -> anyhow::Result<()> {
        let live = self.inspect(r, Some(&self.old), true).await?;
        for name in &self.moving {
            if !live.contains_key(name) {
                r.docker(&["start", &self.original[name]], Duration::from_secs(12)).await?;
            }
            if name == &self.moving[0] {
                probe_switch(&self.target, &self.host, &self.path, Duration::from_secs(20)).await?;
            }
        }
        self.inspect(r, Some(&self.old), false).await?;
        probe_switch(&self.target, &self.host, &self.path, Duration::from_secs(10)).await?;
        r.set_slot(&self.id, !self.to_b)?;
        self.tx
            .send(AgentMsg::WriterRestored {
                env_id: self.id.clone(),
                switch_id: self.deployment.clone(),
            })
            .map_err(|_| anyhow::anyhow!("原服務已回復但回報連線中斷"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_verified_sleep_during_init_adoption() {
        let old = format!("image: sample@sha256:{}\ncommand: ['exec sleep infinity']", "3".repeat(64));
        let new = format!("{old}\ninit: true\nx-caloud: {{follow_slot: true}}");
        let parse = |s: &str| serde_yaml::from_str::<serde_yaml::Value>(s).unwrap();
        let eligible = |a: &str, b: &str| adopting_init(&parse(a), &parse(b));
        assert!(eligible(&old, &new));
        assert!(!eligible(&new, &new));
        assert!(!eligible(&old, &old));
        assert!(!eligible(&old.replace("sleep infinity", "sleep 1"), &new));
        assert!(!eligible(&old, &new.replace("sample", "another")));
        assert!(!eligible(&old, &new.replace("follow_slot: true", "follow_slot: false")));
        for exit in [0, 1, 137, 139, 143] {
            assert!(!stopped(exit, true, true));
            assert_eq!(stopped(exit, false, false), matches!(exit, 0 | 143));
            assert_eq!(stopped(exit, false, true), matches!(exit, 0 | 143 | 137));
        }
    }
}
