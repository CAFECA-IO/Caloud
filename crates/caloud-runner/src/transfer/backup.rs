//! Info: (20261231 - Luphia) FR-ENV-06 只讀具名卷與隔離驗證。兩條路徑都不支援清空、匯入或執行專案程式。
use super::{pump, tail, Transfers};
use caloud_core::agent::{valid_service_name, AgentMsg, BackupCapacity, BackupService, BorgPlan, TransferItem, TransferRole, TransferSpec};
use caloud_orchestrator::{sandbox, transfer::valid_volume_key};
use ring::digest::{Context, SHA256};
use serde_json::Value;
use std::collections::BTreeSet;
use std::process::Stdio;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    process::Command,
    sync::mpsc::UnboundedSender,
};

// Info: (20261231 - Luphia) FR-ENV-06 官方 Python slim-bookworm 固定摘要。Borg 使用隨 Agent 封裝的固定讀取器。
const IMAGE: &str = "python@sha256:632b142d1919e68b62ff253ce73cec78dc0ea7ae7809f096f50e36311ac3d0b2";
const SCRIPT: &str = include_str!("snapshot.py");
const ACTIVE_SCRIPT: &str = concat!(include_str!("borg.py"), "\n", include_str!("snapshot.py"));
pub(crate) const READER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/reader.so"));

fn plan(item: &TransferItem) -> Option<&BorgPlan> {
    match item {
        TransferItem::Backup { borg, .. } | TransferItem::VerifyBackup { borg, .. } => borg.as_deref(),
        _ => None,
    }
}
const INVALID: &str = "BACKUP_SCOPE";
const SOURCE: &str = "SOURCE_MISMATCH";

// Info: (20261231 - Luphia) FR-ENV-06 主動取消須涵蓋已接通的串流。
pub(super) struct ActiveCheck<'a> {
    owner: &'a Transfers,
    id: String,
    pub(super) stop: tokio::sync::oneshot::Receiver<()>,
}

impl<'a> ActiveCheck<'a> {
    pub(super) fn begin(owner: &'a Transfers, spec: &TransferSpec) -> Option<Self> {
        if !matches!(
            spec.item,
            TransferItem::Backup { .. } | TransferItem::MeasureBackup { .. } | TransferItem::VerifyBackup { .. }
        ) {
            return None;
        }
        let (signal, stop) = tokio::sync::oneshot::channel();
        owner.checks.lock().unwrap().insert(spec.id.clone(), signal);
        Some(Self {
            owner,
            id: spec.id.clone(),
            stop,
        })
    }
}

impl Drop for ActiveCheck<'_> {
    fn drop(&mut self) {
        self.owner.checks.lock().unwrap().remove(&self.id);
    }
}

// Info: (20261231 - Luphia) FR-ENV-06 Docker 用戶端中斷不一定會停止容器。只回收同一個受管助手。
struct HelperGuard<'a> {
    owner: &'a Transfers,
    tag: String,
    exited: bool,
}

impl<'a> HelperGuard<'a> {
    fn new(owner: &'a Transfers, id: &str) -> Self {
        let hash = ring::digest::digest(&SHA256, id.as_bytes());
        Self {
            owner,
            tag: hex::encode(hash.as_ref()),
            exited: false,
        }
    }
}

fn cleanup_target<'a>(row: &'a str, tag: &str) -> Option<&'a str> {
    let mut parts = row.split_ascii_whitespace();
    let id = parts.next()?;
    (digest_id(id) && parts.next() == Some(tag) && parts.next() == Some(IMAGE) && parts.next().is_none()).then_some(id)
}

impl Drop for HelperGuard<'_> {
    fn drop(&mut self) {
        if self.exited {
            return;
        }
        let owner = self.owner.clone();
        let tag = self.tag.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            let name = format!("caloud-check-{tag}");
            let format = r#"{{.Id}} {{index .Config.Labels "io.caloud.backup"}} {{.Config.Image}}"#;
            for delay in [0, 350, 1500] {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                if let Ok(row) = owner
                    .safe_inspect(&["inspect", "--type", "container", "--format", format, &name])
                    .await
                {
                    if let Some(id) = cleanup_target(&row, &tag) {
                        if owner.safe_inspect(&["rm", "-f", id]).await.is_ok() {
                            return;
                        }
                    } else {
                        return;
                    }
                }
            }
        });
    }
}

fn keys(services: &[BackupService]) -> Vec<String> {
    services
        .iter()
        .flat_map(|s| s.mounts.iter().map(|m| m.0.clone()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(super) fn check(spec: &TransferSpec) -> Result<(), String> {
    let volumes = match (&spec.item, &spec.role) {
        (TransferItem::Backup { services, .. } | TransferItem::MeasureBackup { services }, TransferRole::Send) => {
            let mut names = BTreeSet::new();
            let mut ips = BTreeSet::new();
            if services.len() > sandbox::MAX_SERVICES
                || services.iter().any(|s| {
                    !valid_service_name(&s.name)
                        || !names.insert(&s.name)
                        || !s.ip.is_private()
                        || !ips.insert(s.ip)
                        || s.image.is_empty()
                        || s.image.len() > 512
                        || s.mounts.len() > 64
                        || s.mounts
                            .iter()
                            .any(|(_, path, _)| !path.starts_with('/') || path.len() > 2048 || path.contains('\0'))
                })
            {
                return Err(INVALID.into());
            }
            keys(services)
        }
        (TransferItem::VerifyBackup { volumes, .. }, TransferRole::Receive) => volumes.clone(),
        _ => return Err(INVALID.into()),
    };
    if let Some(borg) = plan(&spec.item) {
        if READER.is_empty() || !borg.covers(&volumes) {
            return Err(INVALID.into());
        }
        if let TransferItem::Backup { services, .. } = &spec.item {
            if borg.policy.bind(services).as_ref() != Some(borg) {
                return Err(INVALID.into());
            }
        }
    }
    if !(1..=64).contains(&volumes.len())
        || volumes.windows(2).any(|p| p[0] >= p[1])
        || volumes
            .iter()
            .any(|k| !valid_volume_key(k) || !k.as_bytes()[0].is_ascii_alphanumeric())
    {
        return Err(INVALID.into());
    }
    Ok(())
}

fn digest_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn helper(
    bin: &str,
    env: &str,
    volumes: &[String],
    binding: Option<&str>,
    tag: &str,
    measure: bool,
    config: Option<(&str, BackupCapacity)>,
) -> Command {
    // Info: (20270102 - Luphia) FR-ENV-06 Only the validated v2 plan can select a larger isolated workspace.
    let capacity = config.map(|(_, capacity)| capacity).unwrap_or_default();
    let memory = format!("{}m", capacity.memory() >> 20);
    let work = format!("/work:rw,noexec,nosuid,nodev,mode=0700,size={}m", capacity.stream() >> 20);
    let mut cmd = Command::new(bin);
    cmd.args([
        "run",
        "--rm",
        "--name",
        &format!("caloud-check-{tag}"),
        "--label",
        &format!("io.caloud.backup={tag}"),
        "--network",
        "none",
        "--log-driver",
        "none",
        "--read-only",
        "--cap-drop",
        "ALL",
        "--cap-add",
        "DAC_OVERRIDE",
        "--security-opt",
        "no-new-privileges",
        "--pids-limit",
        "16",
        "--cpus",
        "1",
        "--memory",
        &memory,
        "--memory-swap",
        &memory,
        "--tmpfs",
        &work,
        "--user",
        "0:0",
        "--entrypoint",
        "/usr/local/bin/python3",
    ]);
    if binding.is_some() {
        for key in volumes {
            cmd.arg("--mount").arg(format!(
                "type=volume,source={}_{key},target=/source/{key},readonly,volume-nocopy",
                sandbox::project(env)
            ));
        }
    } else {
        cmd.args(["-i", "--cap-add", "FOWNER", "--cap-add", "CHOWN"]);
    }
    if config.is_some() {
        if binding.is_some() {
            cmd.arg("-i");
        }
        cmd.args(["--tmpfs", "/caloud-lib:rw,exec,nosuid,nodev,mode=0700,size=5m"]);
    }
    cmd.arg(IMAGE).args([
        "-I",
        "-B",
        "-c",
        if config.is_some() { ACTIVE_SCRIPT } else { SCRIPT },
        if measure {
            "measure"
        } else if binding.is_some() {
            "capture"
        } else {
            "verify"
        },
        binding.unwrap_or("-"),
    ]);
    if let Some((profile, _)) = config {
        cmd.arg("--borg")
            .arg(READER.len().to_string())
            .arg(hex::encode(ring::digest::digest(&SHA256, READER).as_ref()))
            .arg(profile);
    }
    cmd.args(volumes);
    cmd.kill_on_drop(true).stderr(Stdio::piped()).stdout(Stdio::piped());
    cmd
}

fn matches_mounts(actual: &Value, project: &str, expected: &BackupService) -> Result<(), String> {
    let mut volumes = Vec::new();
    for m in actual.as_array().ok_or(SOURCE)? {
        match m["Type"].as_str() {
            Some("volume") => {
                let name = m["Name"]
                    .as_str()
                    .and_then(|s| s.strip_prefix(&format!("{project}_")))
                    .ok_or(SOURCE)?;
                volumes.push((
                    name.to_string(),
                    m["Destination"].as_str().ok_or(SOURCE)?.to_owned(),
                    !m["RW"].as_bool().ok_or(SOURCE)?,
                ));
            }
            Some("tmpfs") => {}
            Some("bind") if m["Destination"] == "/etc/resolv.conf" && m["RW"] == false => {}
            _ => return Err(SOURCE.into()),
        }
    }
    let mut wanted = expected.mounts.clone();
    wanted.sort();
    volumes.sort();
    if volumes != wanted {
        return Err(SOURCE.into());
    }
    Ok(())
}

impl Transfers {
    async fn safe_inspect(&self, args: &[&str]) -> Result<String, String> {
        self.docker(args).await.map_err(|_| SOURCE.to_string())
    }

    // Info: (20261231 - Luphia) FR-ENV-06 使用選定欄位核對線上實體，禁止輸出環境變數或以卷前綴推測歸屬。
    async fn binding(&self, env: &str, services: &[BackupService]) -> Result<String, String> {
        let mut hash = Context::new(&SHA256);
        let project = sandbox::project(env);
        let project_b = sandbox::project_b(env);
        let list = self
            .safe_inspect(&["ps", "-q", "--no-trunc", "--filter", &format!("label=io.caloud.env={env}")])
            .await?;
        let ids: BTreeSet<_> = list.lines().collect();
        if ids.len() != services.len() || ids.iter().any(|s| !digest_id(s)) {
            return Err(SOURCE.into());
        }
        let mut seen = BTreeSet::new();
        for id in &ids {
            let inspect = concat!(
                "{{json .State.Running}} {{json .State.Paused}} ",
                r#"{{json (index .Config.Labels "com.docker.compose.project")}} "#,
                r#"{{json (index .Config.Labels "com.docker.compose.service")}} "#,
                "{{json .Config.Image}} {{json .Image}} ",
                r#"{{json (index .Config.Labels "com.docker.compose.config-hash")}} {{json .Mounts}} "#,
                r#"{{with (index .State "Health")}}{{json .Status}}{{else}}"none"{{end}}"#,
                "{{range $name,$cfg := .NetworkSettings.Networks}} {{json $name}} {{json $cfg.IPAddress}}{{end}}",
            );
            let row = self
                .safe_inspect(&["inspect", "--type", "container", "--format", inspect, id])
                .await?;
            let info = serde_json::Deserializer::from_str(&row)
                .into_iter::<Value>()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| SOURCE)?;
            if info.len() != 11
                || info[9] != project
                || !matches!(info[8].as_str(), Some("healthy" | "none"))
                || info[0] != true
                || info[1] != false
                || (info[2] != project && info[2] != project_b)
                || !info[5].as_str().and_then(|d| d.strip_prefix("sha256:")).is_some_and(digest_id)
                || !info[6].as_str().is_some_and(digest_id)
            {
                return Err(SOURCE.into());
            }
            let svc = services.iter().find(|s| info[3] == s.name && info[4] == s.image).ok_or(SOURCE)?;
            if info[10] != svc.ip.to_string() || !seen.insert(&svc.name) {
                return Err(SOURCE.into());
            }
            matches_mounts(&info[7], &project, svc)?;
            hash.update(id.as_bytes());
            hash.update(row.as_bytes());
        }
        for key in keys(services) {
            let volume = format!("{project}_{key}");
            let inspect = concat!(
                r#"{{.Driver}} {{index .Labels "com.docker.compose.project"}} "#,
                r#"{{index .Labels "com.docker.compose.volume"}} "#,
                "{{if .Options}}options{{else}}local{{end}} {{.CreatedAt}}",
            );
            let label = self.safe_inspect(&["volume", "inspect", "--format", inspect, &volume]).await?;
            if !label.starts_with(&format!("local {project} {key} local ")) {
                return Err(SOURCE.into());
            }
            let consumers = self
                .safe_inspect(&["ps", "--no-trunc", "-q", "--filter", &format!("volume={volume}")])
                .await?;
            if consumers.trim().is_empty() || consumers.lines().any(|id| !ids.contains(id)) {
                return Err(SOURCE.into());
            }
            hash.update(label.as_bytes());
        }
        Ok(hex::encode(hash.finish().as_ref()))
    }

    pub(super) async fn backup_stream<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        spec: &TransferSpec,
        io: &mut S,
        tx: &UnboundedSender<AgentMsg>,
    ) -> Result<(u64, String), String> {
        check(spec)?;
        let fail = "BACKUP_HELPER";
        let config = plan(&spec.item).map(serde_json::to_string).transpose().map_err(|_| INVALID)?;
        if config.as_ref().is_some_and(|v| v.len() > 16_384) {
            return Err(INVALID.into());
        }
        match &spec.item {
            TransferItem::Backup { services, .. } | TransferItem::MeasureBackup { services } => {
                let measure = matches!(spec.item, TransferItem::MeasureBackup { .. });
                let binding = self.binding(&spec.env_id, services).await?;
                let mut guard = HelperGuard::new(self, &spec.id);
                let mut child = helper(
                    &self.cfg.docker_bin,
                    &spec.env_id,
                    &keys(services),
                    Some(&binding),
                    &guard.tag,
                    measure,
                    config.as_deref().zip(plan(&spec.item).map(|p| p.policy.capacity_gib)),
                )
                .stdin(if config.is_some() { Stdio::piped() } else { Stdio::null() })
                .spawn()
                .map_err(|_| fail)?;
                let stderr = tail(child.stderr.take());
                if config.is_some() {
                    let mut input = child.stdin.take().ok_or(fail)?;
                    input.write_all(READER).await.map_err(|_| fail)?;
                    input.shutdown().await.map_err(|_| fail)?;
                }
                let mut out = child.stdout.take().ok_or(fail)?;
                let result = pump(&spec.id, &mut out, &mut caloud_core::tunnel::WriteOnly(io), tx)
                    .await
                    .map_err(|_| fail)?;
                let exit = child.wait().await.map_err(|_| fail)?;
                guard.exited = exit.success();
                if !exit.success() {
                    let message = stderr.await.map_err(|_| fail)?;
                    return Err(match message.lines().last() {
                        Some("SOURCE_CHANGED") => "SOURCE_CHANGED",
                        Some("INVALID_CONTENT") => "UNSUPPORTED_CONTENT",
                        Some("CHECKPOINT_MISMATCH") => "CHECKPOINT_MISMATCH",
                        Some("SIZE_LIMIT") => "SIZE_LIMIT",
                        _ => fail,
                    }
                    .into());
                }
                if self.binding(&spec.env_id, services).await? != binding {
                    return Err(SOURCE.into());
                }
                Ok(result)
            }
            TransferItem::VerifyBackup { volumes, .. } => {
                let mut guard = HelperGuard::new(self, &spec.id);
                let mut child = helper(
                    &self.cfg.docker_bin,
                    &spec.env_id,
                    volumes,
                    None,
                    &guard.tag,
                    false,
                    config.as_deref().zip(plan(&spec.item).map(|p| p.policy.capacity_gib)),
                )
                .stdin(Stdio::piped())
                .spawn()
                .map_err(|_| fail)?;
                let mut input = child.stdin.take().ok_or(fail)?;
                let stdout = tail(child.stdout.take());
                let _stderr = tail(child.stderr.take());
                if config.is_some() {
                    input.write_all(READER).await.map_err(|_| fail)?;
                }
                let result = pump(&spec.id, io, &mut input, tx).await.map_err(|_| fail)?;
                input.shutdown().await.map_err(|_| fail)?;
                drop(input);
                let exit = child.wait().await.map_err(|_| fail)?;
                guard.exited = exit.success();
                if !exit.success() || stdout.await.map_err(|_| fail)?.trim() != "VERIFIED" {
                    return Err("RESTORE_MISMATCH".into());
                }
                Ok(result)
            }
            _ => Err(INVALID.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Info: (20261231 - Luphia) FR-ENV-06 清理拒絕名稱相同但映像、標籤、ID 不同的服務。
    #[test]
    fn cleanup_only_matches_current_helper() {
        let id = "b".repeat(64);
        let row = format!("{id} job {IMAGE}");
        assert_eq!(cleanup_target(&row, "job"), Some(id.as_str()));
        assert!(cleanup_target(&row, "another").is_none());
        assert!(cleanup_target(&row.replace(IMAGE, "web"), "job").is_none());
        assert!(cleanup_target(&row[1..], "job").is_none());
        assert!(cleanup_target(&format!("{row} extra"), "job").is_none());
    }

    // Info: (20270102 - Luphia) FR-ENV-06 Capture and restore share the budget. Restore gets no source mount.
    #[test]
    fn large_workspace_is_bounded_and_private() {
        for (cap, memory, tmp) in [(BackupCapacity::Six, "6912m", "6400m"), (BackupCapacity::Eight, "8960m", "8448m")] {
            for binding in [Some("source"), None] {
                let cmd = helper("docker", "unused", &["data".to_owned()], binding, "lab", false, Some(("{}", cap)));
                let args = cmd.as_std().get_args().map(|s| s.to_str().unwrap()).collect::<Vec<_>>();
                assert!(args.windows(2).any(|pair| pair == ["--memory", memory]));
                assert!(args.windows(2).any(|pair| pair == ["--memory-swap", memory]));
                assert!(args
                    .iter()
                    .any(|v| v.starts_with("/work:rw,noexec,nosuid,nodev,mode=0700,size=") && v.ends_with(tmp)));
                assert!(args.windows(2).any(|pair| pair == ["--network", "none"]));
                assert!(args.contains(&"--read-only"));
                assert_eq!(args.contains(&"--mount"), binding.is_some());
            }
        }
    }
    fn svc() -> BackupService {
        BackupService {
            name: "web".into(),
            image: "controller".into(),
            ip: "10.240.1.10".parse().unwrap(),
            mounts: vec![("data".into(), "/data".into(), false)],
        }
    }
    // Info: (20261231 - Luphia) FR-ENV-06 封鎖傳輸方向交換與不受管的目標。
    #[test]
    fn backup_never_targets_existing_volume() {
        let mut spec = TransferSpec {
            env_id: "k2m9xq7a".into(),
            item: TransferItem::Backup {
                services: vec![svc()],
                borg: None,
            },
            id: "a".repeat(32),
            role: TransferRole::Send,
            expires_at: 100,
        };
        assert!(super::super::validate(&spec, 0).is_ok());
        spec.role = TransferRole::Receive;
        assert!(check(&spec).is_err());
        for v in [vec!["../prod"], vec![".abc"], vec!["db", "db"], vec![], vec!["x,target=/"]] {
            spec.item = TransferItem::VerifyBackup {
                borg: None,
                volumes: v.into_iter().map(String::from).collect(),
            };
            assert!(check(&spec).is_err());
        }
        spec.item = TransferItem::VerifyBackup {
            borg: None,
            volumes: vec!["data".into()],
        };
        assert!(check(&spec).is_ok());
        let args = |binding: Option<&str>, measure: bool| {
            helper("docker", &spec.env_id, &["data".to_owned()], binding, "fixture", measure, None)
                .as_std()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let verify = args(None, false);
        assert!(!verify.iter().any(|a| a == "--mount" || a == "-v" || a.contains("docker.sock")));
        assert!(verify.windows(2).any(|w| w == ["--network", "none"]));
        let capture = args(Some(&"a".repeat(64)), false);
        let metadata = args(Some(&"a".repeat(64)), true);
        assert!(metadata.contains(&"measure".to_owned()) && !metadata.contains(&"capture".to_owned()));
        assert!(metadata.iter().any(|s| s.ends_with(",readonly,volume-nocopy")));
        assert!(metadata.windows(2).any(|pair| pair == ["--network", "none"]));
        spec.item = TransferItem::MeasureBackup { services: vec![svc()] };
        assert!(check(&spec).is_err());
        spec.role = TransferRole::Send;
        assert!(super::super::validate(&spec, 0).is_ok());
        spec.item = TransferItem::VerifyBackup {
            borg: None,
            volumes: vec!["data".into()],
        };
        assert!(capture
            .iter()
            .any(|a| a == "type=volume,source=caloud-env-k2m9xq7a_data,target=/source/data,readonly,volume-nocopy"));
        spec.role = TransferRole::Send;
        assert!(check(&spec).is_err());
    }

    // Info: (20261231 - Luphia) FR-ENV-06 確認卷名稱、環境、掛載位置與讀寫模式全部一致。
    #[test]
    fn require_real_mounts() {
        let m = serde_json::json!([{"Type":"volume","Destination":"/data","Name":"p_data","RW":true}]);
        assert!(matches_mounts(&m, "p", &svc()).is_ok());
        assert!(matches_mounts(&m, "other", &svc()).is_err());
        for (k, value) in [
            ("RW", serde_json::json!(false)),
            ("Type", serde_json::json!("bind")),
            ("Destination", serde_json::json!("/tmp")),
        ] {
            let mut bad = m.clone();
            bad[0][k] = value;
            assert!(matches_mounts(&bad, "p", &svc()).is_err());
        }
    }
}
