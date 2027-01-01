//! Info: (20261219 - Luphia) Runner 通道（FR-OPS-09，docs/06 §6.1）：節點 id → yamux Control。
//!
//! Info: (20261219 - Luphia) 控制面的 `/agent/v1/tunnel` 端點建立 yamux session 後登記到這裡；Edge 經 `dial` 開 stream 轉發。
use caloud_core::tunnel::{request_connect, request_line};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{Notify, Semaphore};
use tokio::time::Instant;
use tokio_yamux::Control;

/// Info: (20261219 - Luphia) 上游連線（TCP 或通道 stream）
pub trait IoStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IoStream for T {}

type Sessions = Arc<Mutex<HashMap<String, (u64, Control)>>>;

// Info: (20270101 - Luphia) FR-DOM-04 只有控制面初次接受 HTTP 的八秒內可等候，所有入口共用名額。
struct Startup {
    deadline: std::sync::OnceLock<Instant>,
    capacity: Semaphore,
    connected: Notify,
}

impl Default for Startup {
    fn default() -> Self {
        Self {
            deadline: Default::default(),
            capacity: Semaphore::new(128),
            connected: Notify::new(),
        }
    }
}

#[derive(Clone, Default)]
pub struct TunnelRegistry {
    startup: Arc<Startup>,
    map: Sessions,
    bridges: Sessions,
    gen: Arc<AtomicU64>,
}

impl TunnelRegistry {
    pub(crate) fn start_http(&self) {
        self.startup.deadline.get_or_init(|| Instant::now() + Duration::from_secs(8));
    }

    // Info: (20270101 - Luphia) FR-DOM-04 不開啟串流或讀取 request body。等待過就要求呼叫端重新核對路由。
    pub(crate) async fn waited_for_http(&self, node: &str) -> bool {
        let Some(&deadline) = self.startup.deadline.get() else {
            return false;
        };
        if Instant::now() >= deadline || self.contains(node) || self.has_bridge(node) {
            return false;
        }
        let Ok(_permit) = self.startup.capacity.try_acquire() else {
            return false;
        };
        loop {
            let connected = self.startup.connected.notified();
            if self.contains(node) || self.has_bridge(node) || Instant::now() >= deadline {
                break;
            }
            if tokio::time::timeout_at(deadline, connected).await.is_err() {
                break;
            }
        }
        true
    }

    /// Info: (20261219 - Luphia) 登記節點的通道，回傳代號（移除時用來確認是同一條）
    pub fn register(&self, node: &str, control: Control) -> u64 {
        let gen = self.gen.fetch_add(1, Ordering::Relaxed) + 1;
        let old = self
            .map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(node.to_string(), (gen, control));
        if let Some((_, mut c)) = old {
            tokio::spawn(async move { c.close().await });
        }
        self.startup.connected.notify_waiters();
        gen
    }

    /// Info: (20261219 - Luphia) 移除通道；`gen` 為 Some 時只在仍是同一條時移除
    pub fn remove(&self, node: &str, gen: Option<u64>) {
        if gen.is_none() {
            Self::close(&self.bridges, node, None);
        }
        Self::close(&self.map, node, gen);
    }

    // Info: (20261231 - Luphia) FR-OPS-28 更新程序只能交接入口，不接管管理工作。
    pub fn register_bridge(&self, node: &str, control: Control) -> Option<u64> {
        let mut bridges = self.bridges.lock().unwrap_or_else(|e| e.into_inner());
        if bridges.contains_key(node) {
            return None;
        }
        let gen = self.gen.fetch_add(1, Ordering::Relaxed) + 1;
        bridges.insert(node.into(), (gen, control));
        drop(bridges);
        self.startup.connected.notify_waiters();
        Some(gen)
    }

    pub fn remove_bridge(&self, node: &str, gen: u64) {
        Self::close(&self.bridges, node, Some(gen));
    }

    pub fn has_bridge(&self, node: &str) -> bool {
        self.bridges.lock().unwrap_or_else(|e| e.into_inner()).contains_key(node)
    }

    pub fn primary_newer(&self, node: &str, gen: u64) -> bool {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(node)
            .is_some_and(|(g, _)| *g > gen)
    }

    fn close(sessions: &Sessions, node: &str, gen: Option<u64>) {
        let mut map = sessions.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(node).is_some_and(|(g, _)| gen.is_none_or(|x| x == *g)) {
            if let Some((_, mut c)) = map.remove(node) {
                tokio::spawn(async move { c.close().await });
            }
        }
    }

    pub fn contains(&self, node: &str) -> bool {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).contains_key(node)
    }

    /// Info: (20261219 - Luphia) 經節點通道連到 `target`（host:port）
    pub async fn open(&self, node: &str, target: &str) -> io::Result<tokio_yamux::StreamHandle> {
        let control = {
            let bridges = self.bridges.lock().unwrap_or_else(|e| e.into_inner());
            let map = self.map.lock().unwrap_or_else(|e| e.into_inner());
            map.get(node)
                .into_iter()
                .chain(bridges.get(node))
                .max_by_key(|(g, _)| *g)
                .map(|(_, c)| c.clone())
        };
        let mut control = control.ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "node tunnel not connected"))?;
        let mut stream = control.open_stream().await.map_err(io::Error::other)?;
        tokio::time::timeout(Duration::from_secs(10), request_connect(&mut stream, target))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "tunnel connect timed out"))??;
        Ok(stream)
    }

    /// Info: (20261219 - Luphia) 帶資料遷移的資料流（ADR 0049）：在節點通道開 stream 送 `XFER <id>`
    pub async fn open_transfer(&self, node: &str, id: &str) -> io::Result<tokio_yamux::StreamHandle> {
        self.open_line(node, &format!("XFER {id}"), Duration::from_secs(10)).await
    }

    /// Info: (20261219 - Luphia) 在節點通道開 stream 送一行請求（`XFER`、`LOGS`），等到 `OK` 才回傳
    pub async fn open_line(&self, node: &str, line: &str, wait: Duration) -> io::Result<tokio_yamux::StreamHandle> {
        let control = self.map.lock().unwrap_or_else(|e| e.into_inner()).get(node).map(|(_, c)| c.clone());
        let mut control = control.ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "node tunnel not connected"))?;
        let mut stream = control.open_stream().await.map_err(io::Error::other)?;
        tokio::time::timeout(wait, request_line(&mut stream, line))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "tunnel request timed out"))??;
        Ok(stream)
    }

    /// Info: (20261219 - Luphia) 連到上游：有節點走通道，否則直接 TCP
    pub async fn dial(&self, node: Option<&str>, target: &str) -> io::Result<Box<dyn IoStream>> {
        match node {
            Some(n) => Ok(Box::new(self.open(n, target).await?)),
            None => {
                let s = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(target))
                    .await
                    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connect timed out"))??;
                Ok(Box::new(s))
            }
        }
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    // Info: (20270101 - Luphia) FR-DOM-04 所有入口共用同一個上限，取消等待時立即歸還。
    #[tokio::test]
    async fn bounded_across_listeners_and_cancellation_safe() {
        let reg = TunnelRegistry::default();
        let other = reg.clone();
        assert!(!reg.waited_for_http("waiting").await);
        reg.start_http();
        let first = reg.startup.deadline.get().copied();
        other.start_http();
        assert_eq!(first, other.startup.deadline.get().copied());
        let reserve = reg.startup.capacity.try_acquire_many(127).unwrap();
        {
            let pending = other.waited_for_http("one");
            tokio::pin!(pending);
            assert!(futures_util::poll!(&mut pending).is_pending());
            assert!(!reg.waited_for_http("two").await);
        }
        assert_eq!(reg.startup.capacity.available_permits(), 1);
        drop(reserve);
        assert_eq!(reg.startup.capacity.available_permits(), 128);
    }
}
