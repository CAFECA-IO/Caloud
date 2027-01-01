//! Info: (20270102 - Luphia) FR-OPS-51 回執在環境鎖內產生。重查不改動容器或路由。
use super::{sandbox, valid_env_id, validate_with, AgentMsg, Duration, EnvNet, EnvRunner, Policy, UnboundedSender};
use caloud_core::agent::SlotAudit;

impl EnvRunner {
    pub(crate) async fn slot_status(&self, id: &str, switch_id: &str, tx: &UnboundedSender<AgentMsg>, audit: Option<&SlotAudit>) {
        if !valid_env_id(id) || switch_id.is_empty() || switch_id.len() > 128 {
            return;
        }
        let file = self.dir.join(id).join("slot-cleaned");
        match tokio::fs::read(file).await {
            Ok(bytes) => {
                let Ok((saved, published)) = serde_json::from_slice::<(String, bool)>(&bytes) else {
                    tracing::warn!(%id,"invalid slot receipt");
                    return;
                };
                if saved == switch_id {
                    send(tx, id, switch_id, published);
                    return;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(%id,%error,"cannot read slot receipt");
                return;
            }
        }
        // Info: (20270102 - Luphia) FR-OPS-51 沒有回執的舊工作，只有在同一已發布入口及原機容器盤點都相符才補發。
        let Some(route) = audit else { return };
        let lock = self.lock(id);
        let Ok(_guard) = lock.try_lock() else { return };
        if self.verify_removed(id, switch_id, route).await == Some(true) {
            self.record_slot(id, switch_id, true, Some(tx)).await;
        }
    }

    async fn verify_removed(&self, id: &str, switch_id: &str, route: &SlotAudit) -> Option<bool> {
        let dir = self.dir.join(id);
        if tokio::fs::read_to_string(dir.join("switch-id")).await.ok()? != switch_id {
            return None;
        }
        let b = match tokio::fs::read_to_string(dir.join("slot")).await.ok()?.trim() {
            "a" => false,
            "b" => true,
            _ => return None,
        };
        let main = tokio::fs::read_to_string(self.files(id, false).0).await.ok()?;
        let main = validate_with(&main, Policy::platform(0)).ok()?;
        let second = tokio::fs::read_to_string(self.files_b(id).0).await.ok()?;
        let second: serde_yaml::Value = serde_yaml::from_str(&second).ok()?;
        let moving = second["services"].as_mapping()?;
        if !moving.contains_key(route.service.as_str())
            || !moving
                .keys()
                .all(|k| k.as_str().is_some_and(|name| main.services.iter().any(|s| s == name)))
        {
            return None;
        }
        let net = EnvNet::new(route.subnet_index)?;
        let index = main.services.iter().position(|s| s == &route.service)?;
        let expected = if b { net.service_ip_b(index)? } else { net.service_ip(index)? };
        if expected != route.ip {
            return None;
        }
        let fixed: Vec<_> = main
            .services
            .into_iter()
            .filter(|name| !moving.contains_key(name.as_str()))
            .collect();
        Some(self.slot_absent(id, !b, &fixed).await)
    }

    // Info: (20270102 - Luphia) FR-OPS-51 僅保存最後一次決定，本機寫入失敗時仍經現行連線回報已核實的結果。
    pub(crate) async fn record_slot(&self, id: &str, switch_id: &str, published: bool, tx: Option<&UnboundedSender<AgentMsg>>) {
        if !valid_env_id(id) || switch_id.is_empty() || switch_id.len() > 128 {
            return;
        }
        let dir = self.dir.join(id);
        let store = async {
            let temp = dir.join("slot-cleaned.new");
            tokio::fs::write(&temp, serde_json::to_vec(&(switch_id, published))?).await?;
            tokio::fs::rename(temp, dir.join("slot-cleaned")).await?;
            anyhow::Ok(())
        }
        .await;
        if let Err(error) = store {
            tracing::warn!(%id,%error,"cannot persist slot receipt");
        }
        if let Some(tx) = tx {
            send(tx, id, switch_id, published);
        }
    }

    // Info: (20270102 - Luphia) FR-OPS-51 B 只包含移動服務，A 可保留資料庫等固定服務。停止的容器也要核對。
    pub(super) async fn slot_absent(&self, id: &str, b: bool, fixed: &[String]) -> bool {
        let project = if b { sandbox::project_b(id) } else { sandbox::project(id) };
        let filter = format!("label=com.docker.compose.project={project}");
        match self
            .docker(
                &[
                    "ps",
                    "-a",
                    "--filter",
                    &filter,
                    "--format",
                    r#"service={{.Label "com.docker.compose.service"}}"#,
                ],
                Duration::from_secs(10),
            )
            .await
        {
            Ok(list) if inactive(&list, b, fixed) => true,
            Ok(_) => {
                tracing::warn!(%id,b,"inactive slot still present");
                false
            }
            Err(_) => {
                tracing::warn!(%id,b,"cannot verify slot removal");
                false
            }
        }
    }
}

fn inactive(list: &str, b: bool, fixed: &[String]) -> bool {
    let mut remaining = fixed.iter().map(String::as_str).collect::<std::collections::HashSet<_>>();
    list.lines()
        .all(|s| !b && s.strip_prefix("service=").is_some_and(|name| remaining.remove(name)))
}

fn send(tx: &UnboundedSender<AgentMsg>, id: &str, switch_id: &str, published: bool) {
    if tx
        .send(AgentMsg::SlotCleaned {
            env_id: id.into(),
            switch_id: switch_id.into(),
            published,
        })
        .is_err()
    {
        tracing::warn!(%id,"slot result pending reconnect");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    // Info: (20270102 - Luphia) FR-OPS-51 停止的舊版、無標籤的容器及 Docker 失敗都不可產生回執。
    #[tokio::test]
    async fn reject_residual_or_unreadable_slot_without_replaying_docker() {
        let dir = std::env::temp_dir().join(format!("caloud-slot-check-{}-{}", std::process::id(), caloud_core::now()));
        let fixed = ["db".to_string(), "cache".to_string()];
        let id = "k2m9xq7a";
        assert!(inactive("service=db\nservice=cache\n", false, &fixed));
        assert!(inactive("", true, &fixed));
        for list in ["service=", "service=db\nservice=db", "service=web", "service=db\nservice=job"] {
            assert!(!inactive(list, false, &fixed));
        }
        let mut r = EnvRunner::new(super::super::tests::fake_docker(&dir, "echo service=db"), dir.join("state"), vec![]);
        assert!(r.slot_absent(id, false, &fixed).await);
        assert!(!r.slot_absent(id, true, &fixed).await);
        r.docker_bin = super::super::tests::fake_docker(&dir, "exit 1");
        assert!(!r.slot_absent(id, false, &fixed).await);
        let calls = || std::fs::read_to_string(dir.join("docker.log")).unwrap();
        let log = calls();
        assert!(log
            .lines()
            .all(|line| line.starts_with("ps -a --filter label=com.docker.compose.project=caloud-env-k2m9xq7a")));
        std::fs::create_dir_all(r.dir.join(id)).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        r.slot_status(id, "lost", &tx, None).await;
        r.record_slot(id, "old", true, None).await;
        r.record_slot(id, "new", false, None).await;
        r.slot_status(id, "old", &tx, None).await;
        assert!(rx.try_recv().is_err());
        r.slot_status(id, "new", &tx, None).await;
        assert!(
            matches!(rx.try_recv().unwrap(), AgentMsg::SlotCleaned{env_id,switch_id,published:false} if env_id==id && switch_id=="new")
        );
        std::fs::write(r.dir.join(id).join("slot-cleaned"), b"broken").unwrap();
        r.slot_status(id, "new", &tx, None).await;
        assert!(rx.try_recv().is_err());
        assert_eq!(log, calls());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
