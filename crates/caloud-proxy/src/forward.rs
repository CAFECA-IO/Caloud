//! Info: (20261219 - Luphia) 專屬 IP 的 TCP port 轉發（FR-OPS-18，[ADR 0041](../../../docs/adr/0041-ip-port-forwards.md)）。
//!
//! Info: (20261219 - Luphia) 兩端都在這裡：
//! Info: (20261219 - Luphia) - 本體的內部 TCP port（[`serve_tcp_relay_listener`]）：連線以 PROXY protocol v2 標頭開頭。
//! Info: (20261219 - Luphia)   目的位址為 `127.0.0.1:0` 是轉接容器的查詢，回應要監聽的位址；其他目的位址依轉發表原封轉送。
//! Info: (20261219 - Luphia) - 轉接容器（[`serve_forwards`]）：每 3 秒取清單，只在 `<專屬 IP>:<port>` 上監聽，綁不上的位址下一輪回報。
use crate::relay::{accept, encode, serve_relay_listener, Proxied};
use crate::{RouteTable, TunnelRegistry};
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::AbortHandle;

/// Info: (20261219 - Luphia) 轉接容器查詢時使用的 PROXY 標頭位址：訪客連線的目的位址不可能是這個值
const QUERY: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
/// Info: (20261219 - Luphia) 查詢與回應的大小上限
const MAX_LIST: u64 = 256 * 1024;
/// Info: (20261219 - Luphia) 轉接容器同步清單的間隔
pub const SYNC_EVERY: Duration = Duration::from_secs(3);

/// Info: (20261219 - Luphia) 本體的內部 TCP 轉發 port：來源必須在 `trusted` 內
pub async fn serve_tcp_relay_listener(
    listener: TcpListener,
    routes: RouteTable,
    tunnels: TunnelRegistry,
    trusted: Vec<IpAddr>,
) -> anyhow::Result<()> {
    tracing::info!(addr = %listener.local_addr()?, "tcp forward listening for relay");
    loop {
        let (mut stream, peer) = listener.accept().await?;
        let (routes, tunnels, trusted) = (routes.clone(), tunnels.clone(), trusted.clone());
        tokio::spawn(async move {
            let p = match accept(&mut stream, peer, &trusted).await {
                Ok(p) => p,
                Err(e) => return tracing::warn!(%peer, error = %e, "relay connection rejected"),
            };
            let res = if p.destination == QUERY {
                answer_query(stream, &routes).await
            } else {
                forward(stream, p, &routes, &tunnels).await
            };
            if let Err(e) = res {
                tracing::debug!(peer = %p.source, dst = %p.destination, error = %e, "tcp forward closed");
            }
        });
    }
}

/// Info: (20261219 - Luphia) 轉接容器的查詢：讀一行 `failed <位址> …`，回應要監聽的位址（每行一個）
async fn answer_query(stream: TcpStream, routes: &RouteTable) -> io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), (&mut stream).take(MAX_LIST).read_line(&mut line))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "relay query timeout"))??;
    let failed: HashSet<SocketAddr> = line
        .strip_prefix("failed")
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|a| a.parse().ok())
        .collect();
    routes.set_relay_report(failed);
    let body: String = routes.forward_listeners().iter().map(|a| format!("{a}\n")).collect();
    stream.get_mut().write_all(body.as_bytes()).await?;
    stream.get_mut().shutdown().await
}

/// Info: (20261219 - Luphia) 訪客連線：依目的位址查轉發表，連到目標後原封雙向轉送
async fn forward(mut client: TcpStream, p: Proxied, routes: &RouteTable, tunnels: &TunnelRegistry) -> io::Result<()> {
    let f = routes
        .lookup_forward(p.destination)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no forward for this address"))?;
    let target = f
        .target
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "forward target is not running"))?;
    let mut upstream = tunnels.dial(f.node.as_deref(), &target).await?;
    if f.proxy_protocol {
        upstream.write_all(&encode(p.source, p.destination)).await?;
    }
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

/// Info: (20261219 - Luphia) 轉接容器目前的監聽
#[derive(Default)]
pub struct ForwardListeners {
    active: HashMap<SocketAddr, AbortHandle>,
    failed: HashSet<SocketAddr>,
}

impl ForwardListeners {
    /// Info: (20261219 - Luphia) 監聽中的位址（排序後）
    pub fn active(&self) -> Vec<SocketAddr> {
        let mut v: Vec<SocketAddr> = self.active.keys().copied().collect();
        v.sort();
        v
    }

    /// Info: (20261219 - Luphia) 上一輪綁不上的位址
    pub fn failed(&self) -> Vec<SocketAddr> {
        let mut v: Vec<SocketAddr> = self.failed.iter().copied().collect();
        v.sort();
        v
    }

    /// Info: (20261219 - Luphia) 向本體取清單並增減監聽。取不到清單時回傳錯誤，現有的監聽不動
    pub async fn sync(&mut self, target: SocketAddr) -> io::Result<()> {
        let wanted = tokio::time::timeout(Duration::from_secs(5), query(target, &self.failed()))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "forward list timeout"))??;
        // Info: (20261219 - Luphia) 監聽任務自己結束的（listener 出錯）視為沒有在監聽，這一輪重新綁定
        self.active.retain(|_, h| !h.is_finished());
        let gone: Vec<SocketAddr> = self.active.keys().filter(|a| !wanted.contains(a)).copied().collect();
        for addr in gone {
            if let Some(handle) = self.active.remove(&addr) {
                handle.abort();
                tracing::info!(%addr, "tcp forward stopped");
            }
        }
        self.failed.clear();
        for addr in wanted {
            if self.active.contains_key(&addr) {
                continue;
            }
            match TcpListener::bind(addr).await {
                Ok(l) => {
                    let task = tokio::spawn(async move {
                        if let Err(e) = serve_relay_listener(l, target).await {
                            tracing::warn!(%addr, error = %e, "tcp forward listener stopped");
                        }
                    });
                    self.active.insert(addr, task.abort_handle());
                }
                Err(e) => {
                    tracing::warn!(%addr, error = %e, "cannot listen for tcp forward");
                    self.failed.insert(addr);
                }
            }
        }
        Ok(())
    }
}

impl Drop for ForwardListeners {
    fn drop(&mut self) {
        for h in self.active.values() {
            h.abort();
        }
    }
}

async fn query(target: SocketAddr, failed: &[SocketAddr]) -> io::Result<HashSet<SocketAddr>> {
    let mut s = TcpStream::connect(target).await?;
    let mut req = encode(QUERY, QUERY);
    req.extend_from_slice(b"failed");
    for a in failed {
        req.extend_from_slice(format!(" {a}").as_bytes());
    }
    req.push(b'\n');
    s.write_all(&req).await?;
    let mut body = String::new();
    s.take(MAX_LIST).read_to_string(&mut body).await?;
    Ok(body.lines().filter_map(|l| l.trim().parse().ok()).collect())
}

/// Info: (20261219 - Luphia) `caloud relay`：持續與本體同步要監聽的轉發位址（ADR 0041）
pub async fn serve_forwards(target: SocketAddr) -> anyhow::Result<()> {
    let mut listeners = ForwardListeners::default();
    let mut reachable = true;
    loop {
        match listeners.sync(target).await {
            Ok(()) => {
                if !reachable {
                    tracing::info!(%target, "tcp forward list is reachable again");
                }
                reachable = true;
            }
            // Info: (20261219 - Luphia) 本體沒有開內部 TCP port（未設定 CALOUD_RELAY_TCP_ADDR）或正在重啟：只在狀態改變時記錄
            Err(e) if reachable => {
                tracing::warn!(%target, error = %e, "cannot fetch tcp forward list; keeping current listeners");
                reachable = false;
            }
            Err(_) => {}
        }
        tokio::time::sleep(SYNC_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use caloud_core::model::IpForward;

    /// Info: (20261219 - Luphia) 回應收到的前 `n` 個位元組的上游
    async fn echo_head(n: usize) -> (SocketAddr, tokio::task::JoinHandle<Vec<u8>>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let h = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut got = vec![0u8; n];
            s.read_exact(&mut got).await.unwrap();
            s.write_all(b"pong").await.unwrap();
            got
        });
        (addr, h)
    }

    // Info: (20261219 - Luphia) FR-OPS-18：轉接容器取清單後只在指定位址監聽，連線依目的位址原封轉送；
    // Info: (20261219 - Luphia) 可選擇對服務送出 PROXY 標頭；移除轉發後停止監聽；綁不上的位址會回報
    #[tokio::test]
    async fn relay_listens_for_forwards_and_reports_failures() {
        let routes = RouteTable::default();
        let main = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let main_addr = main.local_addr().unwrap();
        tokio::spawn(serve_tcp_relay_listener(
            main,
            routes.clone(),
            TunnelRegistry::default(),
            vec!["127.0.0.1".parse().unwrap()],
        ));

        let (up1, got1) = echo_head(4).await;
        // Info: (20261219 - Luphia) PROXY 標頭（TCP4）28 位元組 + 資料 4 位元組
        let (up2, got2) = echo_head(32).await;
        // Info: (20261219 - Luphia) 已被占用的位址：綁不上
        let busy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let busy_addr = busy.local_addr().unwrap();
        // Info: (20270101 - Luphia) FR-OPS-18 同時保留三個埠，避免上游或其他測試監聽器取得剛釋放的埠。
        let reserved = [
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
        ];
        let [plain, with_header, stopped] = reserved.each_ref().map(|l| l.local_addr().unwrap());
        let fwd = |listen, target: Option<SocketAddr>, proxy_protocol| IpForward {
            listen,
            target: target.map(|t| t.to_string()),
            node: None,
            proxy_protocol,
        };
        routes.set_forwards(vec![
            fwd(plain, Some(up1), false),
            fwd(with_header, Some(up2), true),
            fwd(stopped, None, false),
            fwd(busy_addr, Some(up1), false),
        ]);
        assert_eq!(routes.forward_listening(plain), None, "轉接容器還沒有回報");

        let mut relay = ForwardListeners::default();
        drop(reserved);
        relay.sync(main_addr).await.unwrap();
        let mut expect = vec![plain, with_header, stopped];
        expect.sort();
        assert_eq!(relay.active(), expect);
        assert_eq!(relay.failed(), [busy_addr]);
        // Info: (20261219 - Luphia) 第二輪把綁不上的位址回報給本體
        relay.sync(main_addr).await.unwrap();
        assert_eq!(routes.forward_listening(plain), Some(true));
        assert_eq!(routes.forward_listening(busy_addr), Some(false));

        let mut c = TcpStream::connect(plain).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        let mut pong = [0u8; 4];
        c.read_exact(&mut pong).await.unwrap();
        assert_eq!(&pong, b"pong");
        assert_eq!(got1.await.unwrap(), b"ping", "沒有開啟時不加標頭");

        let mut c = TcpStream::connect(with_header).await.unwrap();
        let visitor = c.local_addr().unwrap();
        c.write_all(b"ping").await.unwrap();
        c.read_exact(&mut pong).await.unwrap();
        let got = got2.await.unwrap();
        let p = crate::relay::decode(&mut &got[..28]).await.unwrap();
        assert_eq!((p.source, p.destination), (visitor, with_header), "服務看得到訪客位址與專屬 IP");
        assert_eq!(&got[28..], b"ping");

        // Info: (20261219 - Luphia) 環境不在執行中：照樣監聽，連線直接關閉
        let mut c = TcpStream::connect(stopped).await.unwrap();
        let mut b = [0u8; 1];
        assert_eq!(c.read(&mut b).await.unwrap_or(0), 0);

        // Info: (20261219 - Luphia) 移除轉發後停止監聽；取不到清單時現有的監聽不動
        routes.set_forwards(vec![fwd(plain, Some(up1), false)]);
        relay.sync(main_addr).await.unwrap();
        assert_eq!(relay.active(), [plain]);
        assert!(relay.failed().is_empty());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(TcpStream::connect(with_header).await.is_err());
        // Info: (20270101 - Luphia) FR-OPS-18 用剛確認已停止監聽的位址，檢查同步失敗仍保留轉發。
        assert!(relay.sync(with_header).await.is_err());
        assert_eq!(relay.active(), [plain]);
    }

    // Info: (20261219 - Luphia) ADR 0041：查不到轉發的目的位址直接關閉；不可信的來源不能查詢
    #[tokio::test]
    async fn unknown_destinations_and_untrusted_sources_are_closed() {
        let routes = RouteTable::default();
        routes.set_forwards(vec![IpForward {
            listen: "203.0.113.9:5432".parse().unwrap(),
            target: Some("127.0.0.1:1".into()),
            node: None,
            proxy_protocol: false,
        }]);
        let serve = |trusted: Vec<IpAddr>| {
            let routes = routes.clone();
            async move {
                let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = l.local_addr().unwrap();
                tokio::spawn(serve_tcp_relay_listener(l, routes, TunnelRegistry::default(), trusted));
                addr
            }
        };
        let main = serve(vec!["127.0.0.1".parse().unwrap()]).await;
        let mut c = TcpStream::connect(main).await.unwrap();
        c.write_all(&encode("198.51.100.7:40000".parse().unwrap(), "203.0.113.9:6379".parse().unwrap()))
            .await
            .unwrap();
        let mut b = [0u8; 1];
        assert_eq!(c.read(&mut b).await.unwrap_or(0), 0);

        let closed = serve(vec!["192.0.2.1".parse().unwrap()]).await;
        let mut relay = ForwardListeners::default();
        // Info: (20261219 - Luphia) 本體直接關閉連線：依時機是空清單或連線錯誤，兩者都不會開始監聽
        let _ = relay.sync(closed).await;
        assert!(relay.active().is_empty(), "不可信的來源拿不到清單");
        assert_eq!(routes.forward_listening("203.0.113.9:5432".parse().unwrap()), None);
    }
}
