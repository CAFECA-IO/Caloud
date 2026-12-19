//! Info: (20261219 - Luphia) FR-CI-08：盤點 Docker 已占用的 /24，控制面核准後才改寫新環境的網段。
use crate::envs::EnvRunner;
use caloud_core::agent::{AgentMsg, EnvService, EnvSpec};
use caloud_orchestrator::sandbox::{self, EnvNet, MAX_ALLOC_INDEX};
use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc::UnboundedSender, oneshot};

type Key = (String, u16);
type Replies = HashMap<Key, oneshot::Sender<Option<u16>>>;

#[derive(Default, Clone)]
pub(crate) struct Assignments(Arc<Mutex<Replies>>);

impl Assignments {
    pub(crate) fn resolve(&self, id: String, previous: u16, index: Option<u16>) {
        if let Some(reply) = self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&(id, previous)) {
            let _ = reply.send(index);
        }
    }
}

// Info: (20261219 - Luphia) FR-CI-08：取消驗證或逾時也要釋放等待中的請求。
struct Pending<'a> {
    replies: &'a Mutex<Replies>,
    key: Key,
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.replies.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
    }
}

pub(crate) fn overlap(message: &str) -> bool {
    message
        .to_ascii_lowercase()
        .contains("pool overlaps with other one on this address space")
}

fn include_cidr(used: &mut BTreeSet<u16>, cidr: &str) -> anyhow::Result<()> {
    let (ip, bits) = cidr.split_once('/').ok_or_else(|| anyhow::anyhow!("Docker 網段格式錯誤"))?;
    let IpAddr::V4(ip) = ip.parse()? else { return Ok(()) };
    let bits: u32 = bits.parse()?;
    anyhow::ensure!(bits <= 32, "Docker 網段長度錯誤");
    let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
    let first = (u32::from(ip) & mask) >> 8;
    let last = (u32::from(ip) | !mask) >> 8;
    let base = u32::from(EnvNet::new(0).expect("索引 0 屬於環境池").gateway()) >> 8;
    for block in first.max(base)..=last.min(base + u32::from(MAX_ALLOC_INDEX)) {
        used.insert((block - base) as u16);
    }
    Ok(())
}

impl EnvRunner {
    pub(crate) async fn occupied_subnets(&self) -> anyhow::Result<Vec<u16>> {
        let timeout = Duration::from_secs(5);
        let ids = self.docker(&["network", "ls", "-q", "--no-trunc"], timeout).await?;
        let mut used = BTreeSet::new();
        for batch in ids.split_whitespace().collect::<Vec<_>>().chunks(64) {
            anyhow::ensure!(
                batch.iter().all(|id| id.bytes().all(|b| b.is_ascii_hexdigit())),
                "Docker 網路 ID 格式錯誤"
            );
            let mut args = vec!["network", "inspect", "--format", "{{json .IPAM.Config}}"];
            args.extend_from_slice(batch);
            let text = self.docker(&args, timeout).await?;
            anyhow::ensure!(text.lines().count() == batch.len(), "Docker 網路盤點不完整");
            for line in text.lines() {
                let config: Option<Vec<serde_json::Value>> = serde_json::from_str(line)?;
                for entry in config.unwrap_or_default() {
                    if let Some(cidr) = entry["Subnet"].as_str().filter(|s| !s.is_empty()) {
                        include_cidr(&mut used, cidr)?;
                    }
                }
            }
        }
        Ok(used.into_iter().collect())
    }

    pub(crate) async fn confirm_network_removed(&self, id: &str) -> anyhow::Result<()> {
        let name = sandbox::project(id);
        let names = self
            .docker(
                &["network", "ls", "--format", "{{.Name}}", "--filter", &format!("name={name}")],
                Duration::from_secs(5),
            )
            .await?;
        anyhow::ensure!(
            !names.lines().any(|s| s.trim() == name),
            "環境網路 {name} 尚未移除，請檢查連線中的容器。"
        );
        Ok(())
    }

    async fn replacement(&self, env_id: &str, attempted: &[u16], tx: &UnboundedSender<AgentMsg>) -> Option<u16> {
        let occupied = self.occupied_subnets().await.ok()?;
        let previous = *attempted.last()?;
        let key = (env_id.to_owned(), previous);
        let (sender, receiver) = oneshot::channel();
        self.subnets.0.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), sender);
        let _pending = Pending {
            replies: &self.subnets.0,
            key,
        };
        tx.send(AgentMsg::SubnetConflict {
            env_id: env_id.into(),
            attempted: attempted.to_vec(),
            occupied,
        })
        .ok()?;
        let index = tokio::time::timeout(Duration::from_secs(10), receiver).await.ok()?.ok()??;
        (index <= MAX_ALLOC_INDEX && !attempted.contains(&index)).then_some(index)
    }

    pub(crate) async fn deploy_with_subnet(
        &self,
        env: &EnvSpec,
        yaml: &str,
        inject: &[(String, Vec<String>)],
        tx: Option<&UnboundedSender<AgentMsg>>,
    ) -> anyhow::Result<Vec<EnvService>> {
        let mut current = env.clone();
        let mut attempted = Vec::new();
        loop {
            attempted.push(current.subnet_index);
            match self.try_deploy(&current, yaml, inject).await {
                Err(e) if overlap(&e.to_string()) => {
                    if attempted.len() <= 2 {
                        if let Some(tx) = tx {
                            if let Some(index) = self.replacement(&env.id, &attempted, tx).await {
                                tracing::info!(env = %env.id, previous = current.subnet_index, index, "retrying with reassigned subnet");
                                current.subnet_index = index;
                                continue;
                            }
                        }
                    }
                    anyhow::bail!("平台網段衝突（infra/network_pool_overlap）：Docker 網段與既有網路重疊，已嘗試 {} 次。請管理員核對 Runner 網路後重試。",attempted.len());
                }
                result => return result,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-CI-08：大網段、部分占用、IPv6、相鄰網段和自檢保留位址。
    #[test]
    fn docker_ranges_intersect_environment_pool() {
        let mut used = BTreeSet::new();
        for cidr in ["10.240.2.0/23", "10.240.1.128/25", "10.239.0.0/16", "10.255.254.0/23", "fd00::/64"] {
            include_cidr(&mut used, cidr).unwrap();
        }
        assert_eq!(used, BTreeSet::from([1, 2, 3]));
        assert!(include_cidr(&mut used, "10.0.0.1/33").is_err());
        include_cidr(&mut used, "0.0.0.0/0").unwrap();
        assert_eq!(used.len(), usize::from(MAX_ALLOC_INDEX) + 1);
    }
}
