//! Info: (20261219 - Luphia) 連線控制面（ADR 0011、docs/06 §6）：register → ack → 定期心跳；斷線以指數退避重連。
use crate::envs::EnvRunner;
use crate::selfcheck::SelfCheck;
use crate::specs::{self, Usage};
use crate::state::{self, NodeState};
use caloud_core::agent::{AgentMsg, ServerMsg, CONNECT_PATH};
use futures_util::{SinkExt, StreamExt};
use std::path::PathBuf;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

/// Info: (20261219 - Luphia) 重連退避上限
const MAX_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
pub struct Options {
    /// Info: (20261219 - Luphia) 控制面網址，例如 `https://caloud.cafeca.io`
    pub server: String,
    /// Info: (20261219 - Luphia) 一次性加入權杖（尚未註冊時需要）
    pub join_token: Option<String>,
    pub name: String,
    pub state_dir: PathBuf,
    /// Info: (20261219 - Luphia) 環境部署（FR-OPS-13）
    pub envs: EnvRunner,
    /// Info: (20261219 - Luphia) 啟動時的自我檢查結果（FR-OPS-12）
    pub check: SelfCheck,
    /// Info: (20261219 - Luphia) 直連的專屬 IP（FR-OPS-19，ADR 0042）
    pub ips: crate::ips::IpManager,
    /// Info: (20261219 - Luphia) 遠端更新（FR-OPS-28，ADR 0051）
    pub upgrader: crate::upgrade::Upgrader,
}

/// Info: (20261219 - Luphia) 由控制面網址算出 WebSocket 位址
pub fn ws_url(server: &str) -> anyhow::Result<String> {
    let s = server.trim_end_matches('/');
    let rest = if let Some(r) = s.strip_prefix("https://") {
        format!("wss://{r}")
    } else if let Some(r) = s.strip_prefix("http://") {
        format!("ws://{r}")
    } else {
        anyhow::bail!("控制面網址需以 https:// 開頭（測試可用 http://）");
    };
    Ok(format!("{rest}{CONNECT_PATH}"))
}

/// Info: (20261219 - Luphia) 一次連線的結果
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Info: (20261219 - Luphia) 連線中斷，應重連
    Disconnected { registered: bool },
    /// Info: (20261219 - Luphia) 權杖被拒或節點被移除，不應再重連
    Rejected(String),
}

/// Info: (20261219 - Luphia) 回報控制面的訊息（部署階段與結果、log、驗證）。跨重新連線保留（ADR 0036）：
/// Info: (20261219 - Luphia) 斷線期間的回報暫存在通道裡，重新連線並註冊後依序送出。
pub struct Reports {
    tx: tokio::sync::mpsc::UnboundedSender<AgentMsg>,
    rx: tokio::sync::mpsc::UnboundedReceiver<AgentMsg>,
    /// Info: (20261219 - Luphia) 上次連線送出失敗的那一則，下次連線先送
    pending: Option<AgentMsg>,
}

impl Default for Reports {
    fn default() -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self { tx, rx, pending: None }
    }
}

impl Reports {
    /// Info: (20261219 - Luphia) 尚未送出的回報數（測試用）
    pub fn queued(&self) -> usize {
        self.rx.len() + usize::from(self.pending.is_some())
    }

    pub fn sender(&self) -> tokio::sync::mpsc::UnboundedSender<AgentMsg> {
        self.tx.clone()
    }
}

/// Info: (20261219 - Luphia) 連線並維持到中斷為止（每次使用新的回報通道；常駐執行請用 `run`）
pub async fn run_once(opts: &Options) -> anyhow::Result<Outcome> {
    run_session(opts, &mut Reports::default()).await
}

/// Info: (20261219 - Luphia) 連線並維持到中斷為止；`reports` 在多次連線間共用
pub async fn run_session(opts: &Options, reports: &mut Reports) -> anyhow::Result<Outcome> {
    let saved = state::load(&opts.state_dir)?.filter(|s| s.server == opts.server);
    let (join_token, node_token) = match &saved {
        Some(s) => (None, Some(s.node_token.clone())),
        None => match &opts.join_token {
            Some(j) => (Some(j.clone()), None),
            None => anyhow::bail!("尚未註冊，請以 --join 提供後台產生的加入權杖"),
        },
    };
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_url(&opts.server)?).await?;
    let register = AgentMsg::Register {
        join_token,
        node_token,
        name: opts.name.clone(),
        specs: {
            let mut s = specs::detect();
            s.gvisor |= opts.check.gvisor;
            s.isolation = opts.check.isolation;
            // Info: (20261219 - Luphia) ADR 0018：建置網路與 BuildKit 映像就緒
            s.buildkit = opts.check.buildkit;
            s.self_check = opts.check.reason.clone();
            // Info: (20261219 - Luphia) ADR 0022
            s.gpu_ready = opts.check.gpu_ready;
            s.gpu_check = opts.check.gpu_check.clone();
            // Info: (20261219 - Luphia) ADR 0051
            s.capabilities = vec![
                caloud_core::agent::CAP_UPGRADE.to_string(),
                caloud_core::agent::CAP_HTTP_SWITCH.to_string(),
                caloud_core::agent::CAP_SLOT_CLEANUP.to_string(),
                caloud_core::agent::CAP_SLOT_FOLLOW.to_string(),
                caloud_core::agent::CAP_SINGLE_WRITER.to_string(),
                caloud_core::agent::CAP_RECOVERY.to_string(),
                caloud_core::agent::CAP_MEASURE.to_string(),
                caloud_orchestrator::sandbox::GPU_SINGLETON.into(),
            ];
            if s.isolation && crate::transfer::supports_borg() {
                s.capabilities.push(caloud_core::agent::CAP_BORG_CHECKPOINT.into());
                s.capabilities.push(caloud_core::agent::CAP_BORG_CAPACITY.into());
            }
            if s.isolation && crate::tpm::ready(&opts.envs).await {
                s.capabilities.push(caloud_core::agent::CAP_TPM.into());
            }
            s.upgrade = crate::upgrade::report(&opts.state_dir).map(Box::new);
            s
        },
    };
    ws.send(Message::Text(serde_json::to_string(&register)?.into())).await?;

    let ack = loop {
        match ws.next().await {
            Some(Ok(Message::Text(t))) => break serde_json::from_str::<ServerMsg>(&t)?,
            Some(Ok(Message::Close(_))) | None => return Ok(Outcome::Disconnected { registered: false }),
            Some(Ok(_)) => continue,
            Some(Err(e)) => return Err(e.into()),
        }
    };
    let (node_id, heartbeat_secs, node_token, expected) = match ack {
        ServerMsg::Ack {
            node_id,
            node_token,
            status,
            heartbeat_secs,
            envs,
        } => {
            let token = match (node_token, &saved) {
                (Some(token), _) => {
                    state::save(
                        &opts.state_dir,
                        &NodeState {
                            server: opts.server.clone(),
                            node_id: node_id.clone(),
                            node_token: token.clone(),
                        },
                    )?;
                    token
                }
                (None, Some(s)) => s.node_token.clone(),
                (None, None) => anyhow::bail!("控制面未發給節點權杖"),
            };
            tracing::info!(node = %node_id, %status, "registered");
            opts.ips.touch();
            // Info: (20261219 - Luphia) ADR 0051：遠端更新的腳本以這個檔案確認新 agent 已連上
            if let Err(e) = crate::upgrade::write_session(&opts.state_dir, opts.check.isolation) {
                tracing::warn!(error = %e, "session file write failed");
            }
            (node_id, heartbeat_secs.max(1), token, envs)
        }
        ServerMsg::Error { message } => return Ok(Outcome::Rejected(message)),
        _ => anyhow::bail!("控制面回應順序錯誤"),
    };

    // Info: (20261219 - Luphia) 通道與控制連線同生共死：任一條斷線就整個重連（docs/06 §6.1）
    let server = opts.server.clone();
    let envs = opts.envs.clone();
    let mut tunnel = AbortOnDrop(tokio::spawn(async move { crate::tunnel::run(&server, &node_token, envs).await }));

    // Info: (20261219 - Luphia) 環境部署的結果經這個通道送回控制面；先補送上次連線沒送出的回報
    let results_tx = reports.tx.clone();
    let (results, pending) = (&mut reports.rx, &mut reports.pending);
    if let Some(msg) = pending.take() {
        if ws.send(Message::Text(serde_json::to_string(&msg)?.into())).await.is_err() {
            *pending = Some(msg);
            return Ok(Outcome::Disconnected { registered: true });
        }
    }

    // Info: (20261219 - Luphia) FR-OPS-21：先停止已不屬於這個節點的環境，再開始心跳與接工作（ADR 0039）
    if let Some(keep) = expected {
        let orphans = AgentMsg::Orphans {
            envs: opts.envs.fence(&keep).await,
        };
        if ws.send(Message::Text(serde_json::to_string(&orphans)?.into())).await.is_err() {
            return Ok(Outcome::Disconnected { registered: true });
        }
    }

    // Info: (20261219 - Luphia) FR-CI-08：獨立盤點，不阻塞心跳；斷線時終止該連線的盤點。
    let networks = opts.envs.clone();
    let network_tx = results_tx.clone();
    let _inventory = AbortOnDrop(tokio::spawn(async move {
        loop {
            match networks.occupied_subnets().await {
                Ok(occupied) => {
                    if network_tx.send(AgentMsg::NetworkUsage { occupied }).is_err() {
                        break;
                    }
                }
                Err(e) => tracing::warn!(error = %e, "Docker network inventory unavailable"),
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }));
    let mut usage = Usage::new();
    let mut tick = tokio::time::interval(Duration::from_secs(heartbeat_secs));
    // Info: (20261219 - Luphia) 每小時清除超過保留期的殘留環境
    let mut purge = tokio::time::interval(Duration::from_secs(3600));
    loop {
        tokio::select! {
            _ = purge.tick() => {
                let (removed, left) = opts.envs.purge_orphans(caloud_core::now()).await;
                if removed {
                    let msg = AgentMsg::Orphans { envs: left };
                    if ws.send(Message::Text(serde_json::to_string(&msg)?.into())).await.is_err() {
                        break;
                    }
                }
            }
            _ = tick.tick() => {
                let hb = AgentMsg::Heartbeat { used: usage.sample() };
                if ws.send(Message::Text(serde_json::to_string(&hb)?.into())).await.is_err() {
                    break;
                }
                // Info: (20261219 - Luphia) ADR 0042 §5：控制面回 Pong，agent 才知道連線還活著（直連 IP 的失聯判斷）
                if ws.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            incoming = ws.next() => match incoming.inspect(|m| if m.is_ok() { opts.ips.touch() }) {
                Some(Ok(Message::Text(t))) => match serde_json::from_str::<ServerMsg>(&t) {
                    // Info: (20261229 - Luphia) FR-OPS-46 舊 agent 不得把 EIP 當成要新增的網卡位址。
                    Ok(ServerMsg::Ips { release_after_secs, ips } | ServerMsg::MappedIps { release_after_secs, ips }) => {
                        let (mgr, tx) = (opts.ips.clone(), results_tx.clone());
                        tokio::spawn(async move {
                            let _ = tx.send(AgentMsg::IpStatus { ips: mgr.apply(release_after_secs, ips).await });
                        });
                    }
                    Ok(ServerMsg::Status { status }) => tracing::info!(node = %node_id, %status, "status changed"),
                    Ok(ServerMsg::Error { message }) => return Ok(Outcome::Rejected(message)),
                    Ok(ServerMsg::WriterDrained { switch_id, ok }) => opts.envs.switch_result(&format!("writer/{switch_id}"),ok),
                    Ok(ServerMsg::SlotStatus { env_id,switch_id,audit }) => {
                        let (runner,tx)=(opts.envs.clone(),results_tx.clone());
                        tokio::spawn(async move {runner.slot_status(&env_id,&switch_id,&tx,audit.as_ref()).await;});
                    }
                    Ok(ServerMsg::RoutePublished { switch_id }) => opts.envs.switch_result(&switch_id,true),
                    Ok(ServerMsg::RouteRejected { switch_id }) => opts.envs.switch_result(&switch_id,false),
                    Ok(ServerMsg::Deploy { env }) => {
                        let (runner, tx, isolated) = (opts.envs.clone(), results_tx.clone(), opts.check.isolation);
                        tokio::spawn(async move {
                            let msg = if isolated {
                                runner.deploy_with(&env, Some(&tx)).await
                            } else {
                                AgentMsg::EnvStatus { env_id: env.id.clone(), status: "failed".into(), stage: None, error: Some("節點未通過自我檢查，不接平臺環境。".into()), services: vec![] }
                            };
                            // Info: (20270102 - Luphia) FR-OPS-51 必須先送失敗狀態，啟動後的失敗只可補送已核實的回執。
                            let failed=matches!(&msg,AgentMsg::EnvStatus{status,..} if status=="failed");
                            let early=matches!(&msg,AgentMsg::EnvStatus{stage:Some(stage),..} if matches!(stage.as_str(),"fetch"|"build"|"release"));
                            if tx.send(msg).is_err() {
                                tracing::warn!(env=%env.id,"deployment report channel closed");
                            }
                            if failed && !env.switch_id.is_empty() {
                                if early || !isolated {
                                    let lock=runner.lock(&env.id);
                                    let _guard=lock.lock().await;
                                    runner.record_slot(&env.id,&env.switch_id,false,Some(&tx)).await;
                                } else {
                                    runner.slot_status(&env.id,&env.switch_id,&tx,None).await;
                                }
                            }
                        });
                    }
                    Ok(ServerMsg::Verify { run }) => {
                        let (runner, tx, isolated) = (opts.envs.clone(), results_tx.clone(), opts.check.isolation);
                        tokio::spawn(async move {
                            if isolated {
                                runner.verify(&run, &tx).await;
                            } else {
                                let _ = tx.send(AgentMsg::VerifyDone { id: run.id.clone(), error: Some("節點未通過自我檢查，不接驗證。".into()), kept: false });
                            }
                        });
                    }
                    Ok(ServerMsg::SubnetAssigned { env_id, previous, index }) => opts.envs.subnets.resolve(env_id, previous, index),
                    Ok(ServerMsg::CancelVerify { id }) => opts.envs.cancel_verify(&id),
                    Ok(ServerMsg::Stop { env_id }) => {
                        let (runner, tx) = (opts.envs.clone(), results_tx.clone());
                        tokio::spawn(async move {
                            let _ = tx.send(runner.stop(&env_id).await);
                        });
                    }
                    Ok(ServerMsg::Start { env_id }) => {
                        let (runner, tx) = (opts.envs.clone(), results_tx.clone());
                        tokio::spawn(async move {
                            let _ = tx.send(runner.start(&env_id).await);
                        });
                    }
                    // Info: (20261219 - Luphia) ADR 0049：帶資料遷移
                    Ok(ServerMsg::Transfer { spec }) => opts.envs.transfers.register(*spec, results_tx.clone()),
                    Ok(ServerMsg::CancelTransfer { id }) => opts.envs.transfers.cancel(&id),
                    Ok(ServerMsg::Inspect { req, env_id }) => {
                        let (t, tx) = (opts.envs.transfers.clone(), results_tx.clone());
                        tokio::spawn(async move {
                            let msg = match t.inspect(&env_id).await {
                                Ok((volumes, images)) => AgentMsg::Inspected { req, env_id, volumes, images, error: None },
                                Err(e) => AgentMsg::Inspected { req, env_id, volumes: vec![], images: vec![], error: Some(e) },
                            };
                            let _ = tx.send(msg);
                        });
                    }
                    Ok(ServerMsg::Manifest { req, env_id, volume }) => {
                        let (t, tx) = (opts.envs.transfers.clone(), results_tx.clone());
                        tokio::spawn(async move {
                            let msg = match t.manifest(&env_id, &volume).await {
                                Ok((files, bytes, digest)) => AgentMsg::ManifestDone { req, volume, files, bytes, digest, error: None },
                                Err(e) => AgentMsg::ManifestDone { req, volume, files: 0, bytes: 0, digest: String::new(), error: Some(e) },
                            };
                            let _ = tx.send(msg);
                        });
                    }
                    Ok(ServerMsg::Release { env_id }) => {
                        let (runner, tx) = (opts.envs.clone(), results_tx.clone());
                        tokio::spawn(async move {
                            let _ = tx.send(AgentMsg::Orphans { envs: runner.release(&env_id).await });
                        });
                    }
                    Ok(ServerMsg::Upgrade { id, commit, script_sha256, agent_sha256 }) => {
                        let (u, server, dir, tx) = (opts.upgrader.clone(), opts.server.clone(), opts.state_dir.clone(), results_tx.clone());
                        tokio::spawn(async move {
                            let r = crate::upgrade::Request { id: id.clone(), commit, script_sha256, agent_sha256 };
                            let msg = match crate::upgrade::start(&u, &server, &dir, &r).await {
                                Ok(()) => {
                                    tracing::info!(%id, "upgrade started");
                                    AgentMsg::UpgradeStatus { id, status: "started".into(), error: None }
                                }
                                Err(e) => {
                                    tracing::warn!(%id, error = %e, "upgrade failed to start");
                                    AgentMsg::UpgradeStatus { id, status: "failed".into(), error: Some(e) }
                                }
                            };
                            let _ = tx.send(msg);
                        });
                    }
                    Ok(ServerMsg::Destroy { env_id }) => {
                        let (runner, tx) = (opts.envs.clone(), results_tx.clone());
                        tokio::spawn(async move {
                            let _ = tx.send(runner.destroy(&env_id).await);
                        });
                    }
                    _ => {}
                },
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
            Some(msg) = results.recv() => {
                if ws.send(Message::Text(serde_json::to_string(&msg)?.into())).await.is_err() {
                    *pending = Some(msg);
                    break;
                }
            }
            r = &mut tunnel.0 => {
                match r {
                    Ok(Err(e)) => tracing::warn!(error = %e, "tunnel failed"),
                    _ => tracing::warn!("tunnel closed"),
                }
                break;
            }
        }
    }
    Ok(Outcome::Disconnected { registered: true })
}

/// Info: (20261219 - Luphia) 離開 `run_once` 時一併結束通道
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Info: (20261219 - Luphia) 下一次重連前等待的時間：1、2、4… 秒，上限 60 秒
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1u64 << attempt.min(6)).min(MAX_BACKOFF)
}

/// Info: (20261219 - Luphia) 持續連線；權杖被拒時回傳錯誤（不無限重試）
pub async fn run(opts: Options) -> anyhow::Result<()> {
    // Info: (20261220 - Luphia) FR-CI-09 長時間運轉的節點也回收過期快取，重連時沿用原排程。
    let runner = opts.envs.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            runner.reap_caches().await;
        }
    });
    let mut attempt = 0u32;
    let mut reports = Reports::default();
    // Info: (20261219 - Luphia) ADR 0042 §5：與控制面失聯超過門檻時釋放直連的專屬 IP
    opts.ips.spawn_watchdog();
    loop {
        match run_session(&opts, &mut reports).await {
            Ok(Outcome::Rejected(msg)) => anyhow::bail!("控制面拒絕連線：{msg}"),
            Ok(Outcome::Disconnected { registered }) => {
                if registered {
                    attempt = 0;
                }
                tracing::warn!("disconnected, reconnecting");
            }
            Err(e) => tracing::warn!(error = %e, "connect failed"),
        }
        tokio::time::sleep(backoff(attempt)).await;
        attempt = attempt.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) ADR 0036：回報通道在連線之間保留，斷線期間送出的回報留在佇列中
    #[test]
    fn reports_survive_between_sessions() {
        let r = Reports::default();
        let tx = r.sender();
        assert_eq!(r.queued(), 0);
        tx.send(AgentMsg::EnvLog {
            env_id: "abcdef".into(),
            stage: "build".into(),
            line: "x".into(),
        })
        .unwrap();
        drop(tx);
        // Info: (20261219 - Luphia) 任務持有的 sender 結束後，佇列內容仍在
        assert_eq!(r.queued(), 1);
    }

    // Info: (20261219 - Luphia) FR-OPS-04
    #[test]
    fn builds_ws_url_and_backoff() {
        assert_eq!(
            ws_url("https://caloud.cafeca.io/").unwrap(),
            "wss://caloud.cafeca.io/agent/v1/connect"
        );
        assert_eq!(ws_url("http://127.0.0.1:8080").unwrap(), "ws://127.0.0.1:8080/agent/v1/connect");
        assert!(ws_url("caloud.cafeca.io").is_err());
        assert_eq!(backoff(0), Duration::from_secs(1));
        assert_eq!(backoff(3), Duration::from_secs(8));
        assert_eq!(backoff(20), Duration::from_secs(60));
    }
}
