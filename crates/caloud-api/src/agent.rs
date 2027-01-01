//! Info: (20261219 - Luphia) Runner agent 的 WebSocket 端點與連線表（docs/06 §6，ADR 0011）。
//!
//! Info: (20261219 - Luphia) FR-OPS-04：第一則訊息必須是 `register`；之後接收心跳，並把維運者的狀態變更推給 agent。
use crate::service::admin;
use crate::AppState;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{header::AUTHORIZATION, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use caloud_core::agent::{AgentMsg, ServerMsg, HEARTBEAT_SECS, REGISTER_TIMEOUT_SECS};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

/// Info: (20261219 - Luphia) 單則訊息上限
const MAX_MESSAGE: usize = 64 * 1024;

/// Info: (20261219 - Luphia) 已連線的 agent：節點 id → 推送通道；另有等待 agent 回應的訂閱（帶資料遷移，ADR 0049）
#[derive(Clone, Default)]
pub struct AgentHub(Arc<Mutex<HashMap<String, Connection>>>, Waiters);

/// Info: (20261219 - Luphia) 訂閱鍵 → 收到的（節點, 訊息）
type Waiters = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<(String, AgentMsg)>>>>;

struct Connection {
    tx: mpsc::UnboundedSender<ServerMsg>,
    occupied: Vec<u16>,
}

impl AgentHub {
    // Info: (20261219 - Luphia) FR-OPS-11：重連後舊連線的回報不能覆蓋新清單
    fn update_subnets(&self, id: &str, tx: &mpsc::UnboundedSender<ServerMsg>, mut indexes: Vec<u16>) -> bool {
        indexes.retain(|i| *i <= caloud_orchestrator::sandbox::MAX_ALLOC_INDEX);
        indexes.sort_unstable();
        indexes.dedup();
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conn) = map.get_mut(id).filter(|c| c.tx.same_channel(tx)) {
            conn.occupied = indexes;
            return true;
        }
        false
    }

    // Info: (20270102 - Luphia) FR-OPS-51 同一節點舊連線的回收回執失效。
    fn current(&self, id: &str, tx: &mpsc::UnboundedSender<ServerMsg>) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .is_some_and(|c| c.tx.same_channel(tx))
    }

    pub(crate) fn occupied_subnets(&self, id: &str) -> Vec<u16> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|c| c.occupied.clone())
            .unwrap_or_default()
    }

    // Info: (20261231 - Luphia) FR-ENV-06 僅測試程式可在記憶體內接上合成 Agent。
    #[cfg(test)]
    pub(crate) fn test_link(&self, id: &str) -> mpsc::UnboundedReceiver<ServerMsg> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.insert(id, tx);
        rx
    }

    fn insert(&self, id: &str, tx: mpsc::UnboundedSender<ServerMsg>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), Connection { tx, occupied: Vec::new() });
    }

    /// Info: (20261219 - Luphia) 只移除同一條連線（同一節點可能已有較新的連線）
    fn remove(&self, id: &str, tx: &mpsc::UnboundedSender<ServerMsg>) {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(id).is_some_and(|cur| cur.tx.same_channel(tx)) {
            map.remove(id);
        }
    }

    pub fn is_connected(&self, id: &str) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).contains_key(id)
    }

    pub fn send(&self, id: &str, msg: ServerMsg) {
        let _ = self.try_send(id, msg);
    }

    // Info: (20270101 - Luphia) FR-ENV-26 區分未派工與訊息入列後的未知結果。
    pub(crate) fn try_send(&self, id: &str, msg: ServerMsg) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .is_some_and(|c| c.tx.send(msg).is_ok())
    }

    /// Info: (20261219 - Luphia) 訂閱某個鍵的 agent 回應（傳輸 ID、`req`、`env:<環境>@<節點>`）；同一個鍵只保留最新的訂閱
    pub fn subscribe(&self, key: &str) -> mpsc::UnboundedReceiver<(String, AgentMsg)> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.1.lock().unwrap_or_else(|e| e.into_inner()).insert(key.to_string(), tx);
        rx
    }

    pub fn unsubscribe(&self, key: &str) {
        self.1.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
    }

    /// Info: (20261219 - Luphia) 有訂閱時交給訂閱者並回傳 true
    pub fn deliver(&self, key: &str, node: &str, msg: AgentMsg) -> bool {
        let map = self.1.lock().unwrap_or_else(|e| e.into_inner());
        map.get(key).is_some_and(|tx| tx.send((node.to_string(), msg)).is_ok())
    }

    /// Info: (20261219 - Luphia) 中斷連線（節點被移除）：通知 agent 不要再重連
    pub fn disconnect(&self, id: &str) {
        if let Some(Connection { tx, .. }) = self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(id) {
            let _ = tx.send(ServerMsg::Error {
                message: "節點已被移除。".into(),
            });
        }
    }
}

pub async fn connect(State(s): State<AppState>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |sock| session(s, sock))
}

async fn send(sock: &mut WebSocket, msg: &ServerMsg) -> bool {
    match serde_json::to_string(msg) {
        Ok(text) => sock.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => false,
    }
}

async fn reject(mut sock: WebSocket, message: &str) {
    let _ = send(
        &mut sock,
        &ServerMsg::Error {
            message: message.to_string(),
        },
    )
    .await;
    let _ = sock.send(Message::Close(None)).await;
}

/// Info: (20261219 - Luphia) 等第一則文字訊息
async fn first_text(sock: &mut WebSocket) -> Option<String> {
    while let Some(Ok(m)) = sock.recv().await {
        match m {
            Message::Text(t) => return Some(t.to_string()),
            Message::Close(_) => return None,
            _ => {}
        }
    }
    None
}

async fn session(s: AppState, mut sock: WebSocket) {
    let first = tokio::time::timeout(Duration::from_secs(REGISTER_TIMEOUT_SECS), first_text(&mut sock)).await;
    let Ok(Some(text)) = first else {
        return reject(sock, "請先送出 register。").await;
    };
    let Ok(AgentMsg::Register {
        join_token,
        node_token,
        name,
        specs,
    }) = serde_json::from_str::<AgentMsg>(&text)
    else {
        return reject(sock, "第一則訊息必須是 register。").await;
    };
    let (node, token) = match admin::register_node(&s, join_token.as_deref(), node_token.as_deref(), &name, &specs).await {
        Ok(v) => v,
        Err(crate::ApiError::Unauthorized) => return reject(sock, "權杖無效、已使用或已過期。").await,
        Err(e) => return reject(sock, &e.public_message()).await,
    };
    // Info: (20261219 - Luphia) FR-OPS-21：告訴 agent 這個節點應該有哪些環境，其餘的由 agent 停止（ADR 0039）
    let envs = match crate::service::failover::expected_envs(&s, &node.id).await {
        Ok(list) => Some(list),
        Err(e) => {
            // Info: (20261219 - Luphia) 查不到清單時不要求隔離，避免誤停環境
            tracing::warn!(error = %e, "expected environments lookup failed");
            None
        }
    };
    let ack = ServerMsg::Ack {
        node_id: node.id.clone(),
        node_token: token,
        status: node.status.clone(),
        heartbeat_secs: HEARTBEAT_SECS,
        envs,
    };
    if !send(&mut sock, &ack).await {
        return;
    }
    tracing::info!(node = %node.id, name = %node.name, "agent connected");

    let (tx, mut rx) = mpsc::unbounded_channel();
    s.agents.insert(&node.id, tx.clone());
    let receipts = specs.capabilities.iter().any(|c| c == caloud_core::agent::CAP_SLOT_CLEANUP);
    if receipts {
        if let Err(e) = crate::service::slot::resume(&s, &node.id).await {
            tracing::warn!(error=%e,"cannot resume slot acknowledgements");
        }
    }
    if let Err(e) = crate::service::writer::resume_rejections(&s, &node.id).await {
        tracing::warn!(error = %e, "cannot resume rejected writer handoff");
    }
    // Info: (20261219 - Luphia) ADR 0051：更新後重新連線的結果
    if let Err(e) = crate::service::upgrade::on_register(&s, &node.id, &specs).await {
        tracing::warn!(error = %e, "node upgrade check failed");
    }
    // Info: (20261219 - Luphia) FR-OPS-19：這個節點應該有的直連 IP（ADR 0042）
    if let Err(e) = crate::service::ips::push_node(&s, &node.id).await {
        tracing::warn!(error = ?e, "dedicated IP push failed");
    }
    loop {
        tokio::select! {
            out = rx.recv() => match out {
                Some(msg) => {
                    let last = matches!(msg, ServerMsg::Error { .. });
                    if !send(&mut sock, &msg).await || last {
                        break;
                    }
                }
                None => break,
            },
            incoming = sock.recv() => match incoming {
                Some(Ok(Message::Text(t))) => match serde_json::from_str::<AgentMsg>(&t) {
                    Ok(AgentMsg::NetworkUsage { occupied }) => {
                        if !s.agents.update_subnets(&node.id, &tx, occupied) { break; }
                        if receipts {
                            if let Err(e)=crate::service::slot::resume(&s,&node.id).await {
                                tracing::warn!(error=%e,"cannot reconcile slot acknowledgements");
                            }
                        }
                    }
                    Ok(AgentMsg::SlotCleaned {env_id,switch_id,published}) if receipts => {
                        if !s.agents.current(&node.id,&tx) { break; }
                        if let Err(e)=crate::service::slot::cleaned(&s.db,&node.id,&env_id,&switch_id,published).await {
                            tracing::warn!(error=%e,"cannot record slot cleanup");
                        }
                    }
                    Ok(AgentMsg::SubnetConflict { env_id, attempted, occupied }) => {
                        let Some(&previous) = attempted.last() else { continue };
                        if !s.agents.update_subnets(&node.id, &tx, occupied) { break; }
                        let index = match crate::service::environments::reassign(&s, &node.id, &env_id, &attempted).await {
                            Ok(index) => index,
                            Err(e) => {
                                tracing::warn!(error = ?e, %env_id, "subnet reassignment failed");
                                None
                            }
                        };
                        if !send(&mut sock, &ServerMsg::SubnetAssigned { env_id, previous, index }).await { break; }
                    }
                    Ok(AgentMsg::Heartbeat { used }) => match admin::heartbeat(&s, &node.id, used).await {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(e) => tracing::warn!(error = %e, "heartbeat failed"),
                    },
                    Ok(AgentMsg::WriterDrain { env_id, switch_id }) => {
                        let (s,node)=(s.clone(),node.id.clone());
                        tokio::spawn(async move {crate::service::writer::drain(&s,&node,&env_id,switch_id).await;});
                    }
                    Ok(AgentMsg::WriterRestored {env_id,switch_id}) if !switch_id.is_empty() => {
                        if let Err(e)=crate::service::writer::restored(&s,&node.id,&env_id,&switch_id).await {
                            tracing::warn!(error=%e,"writer restore confirmation failed");
                        }
                    }
                    Ok(AgentMsg::EnvStatus { env_id, status, stage, error, services }) => {
                        if let Err(e) = crate::service::environments::report(&s, &node.id, &env_id, &status, stage, error, services).await {
                            tracing::warn!(error = %e, "environment status failed");
                        }
                    }
                    Ok(AgentMsg::VerifyStage { id, stage, status }) => {
                        if let Err(e) = crate::service::verify::on_stage(&s, &node.id, &id, &stage, &status).await {
                            tracing::warn!(error = %e, "verify stage failed");
                        }
                    }
                    Ok(AgentMsg::VerifyIssue { id, issue }) => {
                        if let Err(e) = crate::service::verify::on_issue(&s, &node.id, &id, issue).await {
                            tracing::warn!(error = %e, "verify issue failed");
                        }
                    }
                    Ok(AgentMsg::VerifyLog { id, stage, line }) => {
                        if let Err(e) = crate::service::verify::on_log(&s, &node.id, &id, &stage, &line).await {
                            tracing::warn!(error = %e, "verify log failed");
                        }
                    }
                    Ok(AgentMsg::BuildUsage { kind, id, secs }) => {
                        if let Err(e) = crate::service::build::record(&s, &node.id, &kind, &id, secs).await {
                            tracing::warn!(error = %e, "build usage failed");
                        }
                    }
                    Ok(AgentMsg::VerifyDone { id, error, kept }) => {
                        if let Err(e) = crate::service::verify::on_done(&s, &node.id, &id, error, kept).await {
                            tracing::warn!(error = %e, "verify done failed");
                        }
                    }
                    Ok(AgentMsg::IpStatus { ips }) => {
                        if let Err(e) = crate::service::ips::on_status(&s, &node.id, ips).await {
                            tracing::warn!(error = ?e, "dedicated IP status failed");
                        }
                    }
                    Ok(AgentMsg::UpgradeStatus { id, status, error }) => {
                        if let Err(e) = crate::service::upgrade::on_status(&s, &node.id, &id, &status, error).await {
                            tracing::warn!(error = %e, "node upgrade status failed");
                        }
                    }
                    Ok(AgentMsg::Orphans { envs }) => {
                        if let Err(e) = crate::service::failover::set_orphans(&s, &node.id, envs).await {
                            tracing::warn!(error = %e, "orphans report failed");
                        }
                    }
                    // Info: (20261219 - Luphia) ADR 0049：帶資料遷移的回應交給等待中的遷移
                    Ok(m @ (AgentMsg::TransferListening { .. } | AgentMsg::TransferProgress { .. } | AgentMsg::TransferDone { .. })) => {
                        let key = match &m {
                            AgentMsg::TransferListening { id, .. } | AgentMsg::TransferProgress { id, .. } | AgentMsg::TransferDone { id, .. } => id.clone(),
                            _ => String::new(),
                        };
                        if !s.agents.deliver(&key, &node.id, m) {
                            tracing::debug!(node = %node.id, %key, "transfer message without waiter");
                        }
                    }
                    Ok(m @ (AgentMsg::Inspected { .. } | AgentMsg::ManifestDone { .. })) => {
                        let key = match &m {
                            AgentMsg::Inspected { req, .. } | AgentMsg::ManifestDone { req, .. } => req.clone(),
                            _ => String::new(),
                        };
                        s.agents.deliver(&key, &node.id, m);
                    }
                    Ok(AgentMsg::EnvLog { env_id, stage, line }) => {
                        if let Err(e) = crate::service::environments::add_log(&s, Some(&node.id), &env_id, &stage, &line).await {
                            tracing::warn!(error = %e, "deploy log failed");
                        }
                    }
                    _ => tracing::debug!(node = %node.id, "unexpected agent message"),
                },
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
    s.agents.remove(&node.id, &tx);
    let _ = sock.send(Message::Close(None)).await;
    tracing::info!(node = %node.id, "agent disconnected");
}

/// Info: (20261219 - Luphia) Runner 通道（docs/06 §6.1）：Bearer 節點權杖；binary frame 承載 yamux，控制面為 client。
pub async fn tunnel(State(s): State<AppState>, headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    let token = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    let node = match admin::node_by_token(&s, token).await {
        Ok(id) => id,
        Err(crate::ApiError::Unauthorized) => return StatusCode::UNAUTHORIZED.into_response(),
        Err(e) => return e.into_response(),
    };
    let bridge = if let Some(header) = headers.get("x-caloud-upgrade") {
        let Ok(id) = header.to_str() else {
            return StatusCode::FORBIDDEN.into_response();
        };
        if !matches!(crate::service::upgrade::get(&s,id).await, Ok(u) if u.node==node && u.status=="running") {
            return StatusCode::FORBIDDEN.into_response();
        }
        true
    } else {
        false
    };
    ws.max_message_size(TUNNEL_FRAME)
        .max_frame_size(TUNNEL_FRAME)
        .on_upgrade(move |sock| tunnel_session(s, node, sock, bridge))
}

/// Info: (20261219 - Luphia) 通道單一 frame 上限（yamux 預設視窗 256 KiB）
const TUNNEL_FRAME: usize = 1024 * 1024;

async fn tunnel_session(s: AppState, node: String, sock: WebSocket, bridge: bool) {
    let (sink, stream) = sock.split();
    let stream = stream
        .take_while(|m| std::future::ready(!matches!(m, Ok(Message::Close(_)))))
        .filter_map(|m| {
            std::future::ready(match m {
                Ok(Message::Binary(b)) => Some(Ok::<Bytes, std::io::Error>(b)),
                Ok(_) => None,
                Err(e) => Some(Err(std::io::Error::other(e))),
            })
        });
    let sink = sink
        .sink_map_err(std::io::Error::other)
        .with(|b: Bytes| std::future::ready(Ok::<_, std::io::Error>(Message::Binary(b))));
    let io = caloud_core::tunnel::ws_io(stream, sink);
    let mut session = tokio_yamux::Session::new_client(io, tokio_yamux::Config::default());
    // Info: (20261231 - Luphia) FR-OPS-28 等待雙向握手與新版主通道，結束時只移除自己的世代。
    if bridge {
        let mut ctl = session.control();
        let mut generation = None;
        let notify = async {
            for line in ["BRIDGE_PROBE", "BRIDGE_READY", "BRIDGE_DRAIN"] {
                if line == "BRIDGE_DRAIN" {
                    let mut since = None;
                    loop {
                        if s.tunnels.primary_newer(&node, generation.unwrap()) {
                            if since.get_or_insert_with(tokio::time::Instant::now).elapsed() >= Duration::from_secs(20) {
                                break;
                            }
                        } else {
                            since = None;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
                let mut stream = ctl.open_stream().await.map_err(std::io::Error::other)?;
                caloud_core::tunnel::request_line(&mut stream, line).await?;
                if line == "BRIDGE_PROBE" {
                    generation = s.tunnels.register_bridge(&node, ctl.clone());
                    if generation.is_none() {
                        return Ok(());
                    }
                }
            }
            std::future::pending::<std::io::Result<()>>().await
        };
        tokio::select! {
            _=async {while let Some(Ok(_))=session.next().await {}}=>{},
            _=tokio::time::timeout(Duration::from_secs(300),notify)=>{}
        }
        let Some(gen) = generation else { return };
        s.tunnels.remove_bridge(&node, gen);
        crate::service::upgrade::kick(&s);
        return;
    }
    let gen = s.tunnels.register(&node, session.control());
    tracing::info!(%node, "runner tunnel connected");
    // Info: (20261219 - Luphia) 控制面不接受 agent 開的 stream；持續 poll 以驅動 session
    while let Some(r) = session.next().await {
        if r.is_err() {
            break;
        }
    }
    s.tunnels.remove(&node, Some(gen));
    tracing::info!(%node, "runner tunnel disconnected");
}

/// Info: (20261219 - Luphia) FR-OPS-04：背景任務，定期把太久沒心跳的節點標為離線
pub fn spawn_offline_sweeper(s: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(HEARTBEAT_SECS));
        loop {
            tick.tick().await;
            match caloud_core::db::mark_offline_nodes(&s.db, caloud_core::now()).await {
                Ok(n) if n > 0 => tracing::warn!(count = n, "nodes marked offline"),
                Ok(_) => {}
                Err(e) => tracing::error!(error = %e, "offline sweep failed"),
            }
        }
    });
}

#[cfg(test)]
mod subnet_tests {
    use super::*;
    // Info: (20261219 - Luphia) FR-OPS-11：不同節點與重連隔離，網路釋放後可再分配
    #[test]
    fn subnet_inventory_belongs_to_the_live_connection() {
        let hub = AgentHub::default();
        let (old, _) = mpsc::unbounded_channel();
        let (new, _) = mpsc::unbounded_channel();
        hub.insert("a", old.clone());
        hub.update_subnets("a", &old, vec![2, 0, 2, 4094]);
        assert_eq!(hub.occupied_subnets("a"), [0, 2]);
        assert!(hub.occupied_subnets("b").is_empty());
        hub.insert("a", new.clone());
        assert!(!hub.current("a", &old));
        assert!(hub.current("a", &new));
        hub.update_subnets("a", &old, vec![1]);
        assert!(hub.occupied_subnets("a").is_empty());
        hub.update_subnets("a", &new, vec![1]);
        hub.update_subnets("a", &new, vec![]);
        assert!(hub.occupied_subnets("a").is_empty());
    }
}
