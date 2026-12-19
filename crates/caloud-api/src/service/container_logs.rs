//! Info: (20261219 - Luphia) 專案環境的容器 log（FR-APP-19）：經節點通道送 `LOGS` 請求（docs/06 §6.1），只讀不留存。
use super::deploy::env_of;
use super::projects::owned;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, CurrentUser};
use caloud_core::agent::{ContainerLogs, LogsRequest, LOGS_MAX_TAIL};
use caloud_core::subdomain::EnvKind;
use std::time::Duration;
use tokio::io::AsyncReadExt;

/// Info: (20261219 - Luphia) 回應大小上限（agent 端限制 4 MB log，另加 JSON 與容器清單）
const MAX_RESPONSE: u64 = 8 * 1024 * 1024;

#[derive(Debug, Default, serde::Deserialize)]
pub struct LogsQuery {
    /// Info: (20261219 - Luphia) `production`（預設）或 `staging`
    pub env: Option<String>,
    /// Info: (20261219 - Luphia) 只看這個服務；省略為全部容器
    pub service: Option<String>,
    /// Info: (20261219 - Luphia) 行數，預設 500，上限 5000
    pub tail: Option<u32>,
    /// Info: (20261219 - Luphia) 只取這個時間（Unix 秒）之後的 log
    pub since: Option<i64>,
}

fn conflict(m: impl Into<String>) -> ApiError {
    ApiError::Conflict(m.into())
}

/// Info: (20261219 - Luphia) `GET /api/projects/{id}/logs`
pub async fn logs(s: &AppState, me: &CurrentUser, id: &str, q: LogsQuery) -> ApiResult<ContainerLogs> {
    let p = owned(s, me, id).await?;
    let kind = match q.env.as_deref() {
        None | Some("production") => EnvKind::Production,
        Some("staging") => EnvKind::Staging,
        Some(_) => return Err(ApiError::BadRequest("env 只能是 production 或 staging。".into())),
    };
    if let Some(svc) = &q.service {
        if !caloud_core::agent::valid_service_name(svc) {
            return Err(ApiError::BadRequest("服務名稱不正確。".into()));
        }
    }
    let e = env_of(s, &p.id, kind).await?.ok_or_else(|| {
        conflict(match kind {
            EnvKind::Staging => "還沒有部署 staging。",
            _ => "專案還沒有部署。",
        })
    })?;
    if e.node.is_empty() || !s.tunnels.contains(&e.node) {
        return Err(conflict("環境所在的 Runner 節點離線，暫時無法讀取 log。"));
    }
    let req = LogsRequest {
        env_id: e.subdomain.clone(),
        service: q.service,
        tail: q.tail.unwrap_or(500).clamp(1, LOGS_MAX_TAIL),
        since: q.since.filter(|x| *x > 0),
    };
    let mut stream = s
        .tunnels
        .open_line(&e.node, &req.line(), Duration::from_secs(25))
        .await
        .map_err(|err| {
            let m = err.to_string();
            // Info: (20261219 - Luphia) 不認得 LOGS 的舊版 agent 會把它當成 CONNECT 解析
            if m.contains("CONNECT") {
                conflict("Runner 的 agent 版本較舊，不支援讀取容器 log；請在「Runner 節點」頁更新。")
            } else {
                conflict(format!("無法讀取 log：{m}"))
            }
        })?;
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), (&mut stream).take(MAX_RESPONSE).read_to_end(&mut buf))
        .await
        .map_err(|_| conflict("讀取 log 逾時，請稍後再試。"))?
        .map_err(|err| conflict(format!("無法讀取 log：{err}")))?;
    serde_json::from_slice(&buf).map_err(|_| conflict("Runner 回傳的 log 格式不正確。"))
}
