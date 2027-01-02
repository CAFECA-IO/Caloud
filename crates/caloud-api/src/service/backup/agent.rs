//! Info: (20261231 - Luphia) FR-ENV-06 綁定實際 production，重用 XFER，不可指定目標主機或卷。
use super::{
    super::{admin, deploy, environments::Environment, migrate},
    archive::Draft,
    sha, Checked, DB,
};
use crate::AppState;
use caloud_core::{
    agent::{AgentMsg, BackupCapacity, BackupService, EnvService, ServerMsg, TransferItem, TransferRole, TransferSpec, CAP_RECOVERY},
    now,
};
use caloud_orchestrator::{transfer::valid_volume_key, validate_with, Policy};
use serde_yaml::Value;
use std::{collections::BTreeSet, time::Duration};
use tokio::sync::mpsc::UnboundedReceiver;

const OFFLINE: &str = "AGENT_OFFLINE";
const INVALID: &str = "SOURCE_MISMATCH";
const UNSUPPORTED: &str = "UNSUPPORTED_VOLUME";

pub(super) struct Source {
    pub services: Vec<BackupService>,
    pub volumes: Vec<String>,
    pub fingerprint: String,
}

impl Source {
    // Info: (20270102 - Luphia) FR-ENV-06 A pair identifies measurement candidates only. It never authorizes transfer.
    pub fn pair(&self) -> bool {
        ["borg-producer", "borg-reader"]
            .iter()
            .all(|name| self.services.iter().any(|s| s.name == *name))
    }

    pub fn policy_capacity(&self, s: &AppState, e: &Environment) -> BackupCapacity {
        s.backup_borg
            .as_deref()
            .filter(|p| Some(&p.project) == e.project.as_ref())
            .and_then(|p| p.bind(&self.services))
            .map(|p| p.policy.capacity_gib)
            .unwrap_or_default()
    }
}

fn mount(item: &Value) -> Checked<(String, String, bool)> {
    let (key, path, ro) = if let Some(short) = item.as_str() {
        let mut parts = short.split(':');
        let key = parts.next().ok_or(UNSUPPORTED)?;
        let path = parts.next().ok_or(UNSUPPORTED)?;
        let modes = parts.next().unwrap_or_default();
        if parts.next().is_some() || !modes.split(',').all(|s| matches!(s, "" | "ro" | "rw")) {
            return Err(UNSUPPORTED);
        }
        (key, path, modes.split(',').any(|s| s == "ro"))
    } else {
        if item["type"].as_str().unwrap_or("volume") != "volume" || item["volume"].get("subpath").is_some() {
            return Err(UNSUPPORTED);
        }
        (
            item["source"].as_str().ok_or(UNSUPPORTED)?,
            item["target"].as_str().ok_or(UNSUPPORTED)?,
            item["read_only"].as_bool().unwrap_or(false),
        )
    };
    if !valid_volume_key(key)
        || !key.as_bytes()[0].is_ascii_alphanumeric()
        || !path.starts_with('/')
        || path.contains('$')
        || path.len() > 2048
        || path.split('/').any(|s| s == "..")
    {
        return Err(UNSUPPORTED);
    }
    Ok((key.into(), path.into(), ro))
}

fn plan(compose: &str, running: &[EnvService]) -> Checked<(Vec<BackupService>, Vec<String>)> {
    let validated = validate_with(compose, Policy::platform(0)).map_err(|_| INVALID)?;
    let doc = &validated.doc;
    if doc.get("x-caloud-tpm").is_some() {
        return Err("TPM_BOUND");
    }
    if validated.services.len() != running.len() {
        return Err(INVALID);
    }
    let declared = doc["volumes"].as_mapping().ok_or("NO_VOLUMES")?;
    let mut volumes = BTreeSet::new();
    let mut ips = BTreeSet::new();
    let mut services = Vec::new();
    for name in &validated.services {
        let active = running.iter().find(|s| &s.name == name).ok_or(INVALID)?;
        let image = active.image.clone().filter(|s| !s.is_empty()).ok_or(INVALID)?;
        let ip = active.ip.parse::<std::net::Ipv4Addr>().map_err(|_| INVALID)?;
        if !ip.is_private() || !ips.insert(ip) {
            return Err(INVALID);
        }
        let mut mounts = Vec::new();
        if let Some(items) = doc["services"][name.as_str()].get("volumes") {
            for value in items.as_sequence().ok_or(UNSUPPORTED)? {
                if value["type"].as_str() == Some("tmpfs") {
                    continue;
                }
                let m = mount(value)?;
                let v = declared.get(m.0.as_str()).ok_or(UNSUPPORTED)?;
                if ["name", "driver", "driver_opts", "external"]
                    .iter()
                    .any(|key| v.get(*key).is_some())
                {
                    return Err(UNSUPPORTED);
                }
                volumes.insert(m.0.clone());
                mounts.push(m);
            }
        }
        services.push(BackupService {
            name: name.clone(),
            image,
            ip,
            mounts,
        });
    }
    if volumes.is_empty() {
        return Err("NO_VOLUMES");
    }
    if volumes.len() != declared.len() || volumes.len() > 64 {
        return Err(UNSUPPORTED);
    }
    Ok((services, volumes.into_iter().collect()))
}

pub(super) async fn ready(s: &AppState, e: &Environment) -> Checked<()> {
    ready_at(s, e, BackupCapacity::Standard).await
}

// Info: (20270102 - Luphia) FR-ENV-06 A reservation is reusable only for this environment and sufficient memory.
pub(super) async fn ready_at(s: &AppState, e: &Environment, capacity: BackupCapacity) -> Checked<()> {
    if e.kind != "production"
        || e.status != "running"
        || deploy::in_progress(e)
        || e.running_commit != e.commit_sha
        || !e
            .running_commit
            .as_ref()
            .is_some_and(|x| x.len() == 40 && x.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("NOT_STABLE");
    }
    if sqlx::query_scalar::<_, bool>("SELECT slot_cleanup IS NOT NULL FROM environments WHERE subdomain=?")
        .bind(&e.subdomain)
        .fetch_one(&s.db)
        .await
        .map_err(|_| DB)?
    {
        return Err("NOT_STABLE");
    }
    if deploy::bound_tpm(s, &e.subdomain).await.map_err(|_| INVALID)? {
        return Err("TPM_BOUND");
    }
    let node = admin::get_node(s, &e.node).await.map_err(|_| OFFLINE)?;
    if node.status != "active" || !s.agents.is_connected(&e.node) || !s.tunnels.contains(&e.node) {
        return Err(OFFLINE);
    }
    if !node.specs.isolation || !node.specs.capabilities.iter().any(|c| c == CAP_RECOVERY) {
        return Err("UPGRADE_REQUIRED");
    }
    let memory = capacity.memory();
    if !capacity.standard()
        && ![
            caloud_core::agent::CAP_BORG_CHECKPOINT,
            caloud_core::agent::CAP_BORG_CAPACITY,
            caloud_core::agent::CAP_MEASURE,
        ]
        .iter()
        .all(|c| node.specs.capabilities.iter().any(|item| item == c))
    {
        return Err("UPGRADE_REQUIRED");
    }
    let reserved: Option<(String, i64)> = sqlx::query_as("SELECT env,reserved_bytes FROM backup_jobs WHERE node=? AND finished_at IS NULL")
        .bind(&e.node)
        .fetch_optional(&s.db)
        .await
        .map_err(|_| DB)?;
    if let Some((sub, budget)) = reserved {
        if sub != e.subdomain {
            return Err("BACKUP_BUSY");
        }
        if budget < memory as i64 {
            return Err("MEMORY_LIMIT");
        }
    } else {
        // Info: (20270102 - Luphia) FR-OPS-51 預檢與排程都先扣除保留額度。
        let (cpu, mem): (i64, i64) = sqlx::query_as("SELECT free_cpu,free_mem FROM backup_capacity WHERE node=?")
            .bind(&e.node)
            .fetch_one(&s.db)
            .await
            .map_err(|_| DB)?;
        if cpu < 1000 || mem < memory as i64 {
            return Err("MEMORY_LIMIT");
        }
    }
    // Info: (20261231 - Luphia) FR-ENV-06 排程作業已預留資源仍須核對節點回報的實際空閒記憶體。
    if node.specs.memory_bytes.saturating_sub(node.used.memory_bytes) < memory {
        return Err("MEMORY_LIMIT");
    }
    Ok(())
}

pub(super) async fn source(s: &AppState, e: &Environment) -> Checked<Source> {
    ready(s, e).await?;
    let compose: String = sqlx::query_scalar(
        "SELECT compose FROM environments WHERE subdomain=? AND node=? AND project=?
         AND status='running' AND running_commit=? AND switch_id IS NULL AND slot_cleanup IS NULL",
    )
    .bind(&e.subdomain)
    .bind(&e.node)
    .bind(&e.project)
    .bind(&e.running_commit)
    .fetch_optional(&s.db)
    .await
    .map_err(|_| DB)?
    .ok_or(INVALID)?;
    let (services, volumes) = plan(&compose, &e.services)?;
    let fingerprint = sha(serde_json::to_vec(&(
        &e.project,
        &e.subdomain,
        &e.node,
        &e.running_commit,
        &e.deployed_at,
        sha(compose),
        &e.services,
        &services,
    ))
    .map_err(|_| INVALID)?);
    Ok(Source {
        services,
        volumes,
        fingerprint,
    })
}

// Info: (20261231 - Luphia) FR-ENV-06 逾時、提前回傳以及 future 被取消都會解除訂閱。
pub(super) struct Transfer<'a> {
    s: &'a AppState,
    node: &'a str,
    id: String,
    events: UnboundedReceiver<(String, AgentMsg)>,
    completed: bool,
}

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.s.agents.send(self.node, ServerMsg::CancelTransfer { id: self.id.clone() });
        }
        self.s.agents.unsubscribe(&self.id);
    }
}

impl<'a> Transfer<'a> {
    pub fn new(s: &'a AppState, node: &'a str, env: &str, item: TransferItem) -> Checked<Self> {
        let role = match &item {
            TransferItem::Backup { .. } | TransferItem::MeasureBackup { .. } => TransferRole::Send,
            TransferItem::VerifyBackup { .. } => TransferRole::Receive,
            _ => return Err(INVALID),
        };
        let id = migrate::new_id();
        let events = s.agents.subscribe(&id);
        let spec = TransferSpec {
            id: id.clone(),
            env_id: env.into(),
            item,
            role,
            expires_at: now() + 60,
        };
        s.agents.send(node, ServerMsg::Transfer { spec: Box::new(spec) });
        Ok(Self {
            s,
            node,
            id,
            events,
            completed: false,
        })
    }

    #[cfg(test)]
    pub(super) fn helper_tag(&self) -> String {
        sha(&self.id)
    }

    pub async fn stream(&self) -> Checked<tokio_yamux::StreamHandle> {
        for _ in 0..40 {
            if !self.s.agents.is_connected(self.node) {
                return Err(OFFLINE);
            }
            if let Ok(st) = self.s.tunnels.open_transfer(self.node, &self.id).await {
                return Ok(st);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(OFFLINE)
    }

    pub async fn answer(self, draft: Option<&Draft>) -> Checked<()> {
        self.checked_answer(|bytes, checksum| draft.is_some_and(|d| d.matches(bytes, checksum)))
            .await
    }

    async fn checked_answer(mut self, matches: impl Fn(u64, &str) -> bool) -> Checked<()> {
        let done = async {
            while let Some((node, event)) = self.events.recv().await {
                if node != self.node {
                    return Err(INVALID);
                }
                if let AgentMsg::TransferDone { id, bytes, sha256, error } = event {
                    if id != self.id {
                        return Err(INVALID);
                    }
                    self.completed = true;
                    return match error.as_deref() {
                        Some("SOURCE_MISMATCH") => Err(INVALID),
                        Some("SOURCE_CHANGED") => Err("SOURCE_CHANGED"),
                        Some("UNSUPPORTED_CONTENT") => Err("UNSUPPORTED_CONTENT"),
                        Some("RESTORE_MISMATCH") => Err("RESTORE_MISMATCH"),
                        Some("CHECKPOINT_MISMATCH") => Err("CHECKPOINT_MISMATCH"),
                        Some("SIZE_LIMIT") => Err("SIZE_LIMIT"),
                        Some(_) => Err("BACKUP_HELPER"),
                        None if matches(bytes, &sha256) => Ok(()),
                        None => Err("STREAM_FAILED"),
                    };
                }
            }
            Err(OFFLINE)
        };
        tokio::time::timeout(Duration::from_secs(300), done).await.map_err(|_| OFFLINE)?
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Measurement {
    pub volumes: i64,
    pub entries: i64,
    pub logical_bytes: i64,
    pub stream_upper: i64,
    pub stable: bool,
}

impl Measurement {
    fn parse(raw: &[u8], count: usize) -> Checked<Self> {
        let item: Self = serde_json::from_slice(raw).map_err(|_| INVALID)?;
        if !(1..=64).contains(&count)
            || item.volumes != count as i64
            || !(item.volumes..=50000).contains(&item.entries)
            || item.logical_bytes < 0
            || item.stream_upper.saturating_sub(item.logical_bytes) < 512
        {
            return Err(INVALID);
        }
        Ok(item)
    }

    // Info: (20270102 - Luphia) FR-ENV-06 A block may land between metadata scans. Never retry an oversize source.
    pub fn resample(&self, capacity: BackupCapacity, paired: bool, attempts: u8) -> bool {
        paired && attempts < 3 && self.eligible(capacity) == Err("SOURCE_CHANGED")
    }

    pub fn eligible(&self, capacity: BackupCapacity) -> Checked<()> {
        if !capacity.fits(self.logical_bytes as u64, self.stream_upper as u64) {
            Err("SIZE_LIMIT")
        } else if !self.stable {
            Err("SOURCE_CHANGED")
        } else {
            Ok(())
        }
    }
}

// Info: (20270101 - Luphia) FR-ENV-06 No silent downgrade to file-only for the live pair.
pub(super) async fn borg_plan(s: &AppState, e: &Environment, src: &Source) -> Checked<Option<Box<caloud_core::agent::BorgPlan>>> {
    let matched = s.backup_borg.as_deref().filter(|p| Some(&p.project) == e.project.as_ref());
    if matched.is_none()
        && !src
            .services
            .iter()
            .any(|v| matches!(v.name.as_str(), "borg-producer" | "borg-reader"))
    {
        return Ok(None);
    }
    let plan = matched.and_then(|p| p.bind(&src.services)).ok_or("BORG_POLICY")?;
    can_checkpoint(s, e).await?;
    if !plan.policy.capacity_gib.standard() {
        ready_at(s, e, plan.policy.capacity_gib).await?;
    }
    Ok(Some(Box::new(plan)))
}

pub(super) async fn can_checkpoint(s: &AppState, e: &Environment) -> Checked<()> {
    let node = admin::get_node(s, &e.node).await.map_err(|_| OFFLINE)?;
    if !node.specs.capabilities.iter().any(|c| c == caloud_core::agent::CAP_BORG_CHECKPOINT) {
        return Err("UPGRADE_REQUIRED");
    }
    Ok(())
}

pub(super) async fn measurement_node(s: &AppState, e: &Environment) -> Checked<String> {
    let node = admin::get_node(s, &e.node).await.map_err(|_| OFFLINE)?;
    if node.specs.capabilities.iter().any(|c| c == caloud_core::agent::CAP_MEASURE) {
        Ok(node.name)
    } else {
        Err("UPGRADE_REQUIRED")
    }
}

// Info: (20270101 - Luphia) FR-ENV-06 只接受本次來源預檢的四個總計與穩定旗標，長度和摘要需與獨立的 Agent 回覆一致。
pub(super) async fn measure(s: &AppState, e: &Environment, source: &Source) -> Checked<Measurement> {
    use tokio::io::AsyncReadExt;
    measurement_node(s, e).await?;
    let transfer = Transfer::new(
        s,
        &e.node,
        &e.subdomain,
        TransferItem::MeasureBackup {
            services: source.services.clone(),
        },
    )?;
    let mut raw = Vec::new();
    transfer
        .stream()
        .await?
        .take(513)
        .read_to_end(&mut raw)
        .await
        .map_err(|_| OFFLINE)?;
    if raw.len() > 512 {
        return Err(INVALID);
    }
    transfer.checked_answer(|n, sum| n == raw.len() as u64 && sha(&raw) == sum).await?;
    Measurement::parse(&raw, source.volumes.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    // Info: (20261231 - Luphia) FR-ENV-06 只有目前環境確實使用的受管卷能加入同一復原點。
    #[test]
    fn measurement_respects_limits_and_schema() {
        let mut raw = serde_json::json!({"volumes":2,"entries":5,"logical_bytes":0,"stream_upper":800,"stable":true});
        let parse = |r: &serde_json::Value| Measurement::parse(r.to_string().as_bytes(), 2);
        assert!(parse(&raw).unwrap().eligible(BackupCapacity::Standard).is_ok());
        for (name, value) in [
            ("path", 1),
            ("entries", 50001),
            ("entries", 1),
            ("stream_upper", 511),
            ("logical_bytes", -2),
            ("volumes", 3),
        ] {
            let mut bad = raw.clone();
            bad[name] = value.into();
            assert!(parse(&bad).is_err());
        }
        raw["stable"] = false.into();
        let unstable = parse(&raw).unwrap();
        assert_eq!(unstable.eligible(BackupCapacity::Standard), Err("SOURCE_CHANGED"));
        assert!(unstable.resample(BackupCapacity::Six, true, 1));
        assert!(unstable.resample(BackupCapacity::Eight, true, 2));
        assert!(!unstable.resample(BackupCapacity::Six, true, 3));
        assert!(!unstable.resample(BackupCapacity::Six, false, 1));
        raw["stream_upper"] = ((2304_i64 << 20) + 1).into();
        let large = serde_json::json!({"volumes":16,"entries":1357,"logical_bytes":5_819_931_302u64,
            "stream_upper":5_820_081_498u64,"stable":true});
        let m = Measurement::parse(large.to_string().as_bytes(), 16).unwrap();
        assert_eq!(m.eligible(BackupCapacity::Standard), Err("SIZE_LIMIT"));
        assert_eq!(m.eligible(BackupCapacity::Six), Ok(()));
        assert!(!m.resample(BackupCapacity::Six, true, 1));
        assert!(!parse(&raw).unwrap().resample(BackupCapacity::Standard, true, 1));
        assert_eq!(m.eligible(BackupCapacity::Eight), Ok(()));
        assert_eq!(parse(&raw).unwrap().eligible(BackupCapacity::Standard), Err("SIZE_LIMIT"));
    }

    // Info: (20261231 - Luphia) FR-ENV-06 只有目前環境確實使用的受管卷能加入同一復原點。
    #[test]
    fn current_mounts_only() {
        let active = |name: &str| EnvService {
            name: name.into(),
            image: Some("x".into()),
            ip: if name == "app" { "10.0.0.2" } else { "10.0.0.3" }.into(),
        };
        let services = [active("app"), active("reader")];
        let y="services:\n  app: {image: x, volumes: ['control:/data:ro','site:/app']}\n  reader: {image: x, volumes: [{type: volume, source: ledger, target: /data},'control:/check:ro']}\nvolumes: {control: {}, site: {}, ledger: {}}";
        let (s, v) = plan(y, &services).unwrap();
        assert_eq!(v, ["control", "ledger", "site"]);
        assert_eq!(s[0].mounts[0], ("control".into(), "/data".into(), true));
        assert!(plan(y, &services[..1]).is_err());
        for wrong in ["10.0.0.2", "127.0.0.1", "invalid"] {
            let mut other = services.clone();
            other[1].ip = wrong.into();
            assert!(plan(y, &other).is_err());
        }
        for bad in [
            y.replace("site: {}", "site: {name: foreign}"),
            y.replace("site: {}", "site: {driver: cifs}"),
            y.replace("site: {}", "site: {}, hidden: {}"),
            y.replace("site:/app", "../db:/app"),
            y.replace("site:/app", "/app"),
            y.replace("site:/app", "site:/app:Z"),
        ] {
            assert!(plan(&bad, &services).is_err());
        }
    }
}
