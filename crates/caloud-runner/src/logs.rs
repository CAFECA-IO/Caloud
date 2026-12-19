//! Info: (20261219 - Luphia) 容器 log（FR-APP-19，docs/06 §6.1 `LOGS`）：控制面經通道開 stream 查詢環境的容器與 log。
//!
//! Info: (20261219 - Luphia) 只讀取屬於這個環境（compose 專案 `caloud-env-<id>`，藍綠時為目前的 slot）的容器。
use crate::envs::EnvRunner;
use caloud_core::agent::{ContainerLogs, LogsRequest};
use caloud_orchestrator::sandbox;

impl EnvRunner {
    /// Info: (20261219 - Luphia) 環境的容器與 log（只限這個節點上的環境）
    pub async fn container_logs(&self, req: &LogsRequest) -> anyhow::Result<ContainerLogs> {
        if !self.dir.join(&req.env_id).is_dir() {
            anyhow::bail!("這個節點上沒有這個環境");
        }
        let project = if self.slot_b_active(&req.env_id) {
            sandbox::project_b(&req.env_id)
        } else {
            sandbox::project(&req.env_id)
        };
        caloud_orchestrator::logs::collect(&self.docker_bin, &project, req.service.as_deref(), req.tail, req.since).await
    }
}
