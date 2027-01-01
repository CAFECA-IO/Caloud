//! Info: (20270101 - Luphia) FR-OPS-09、FR-OPS-28、FR-DOM-04、FR-DOM-07。
//! 僅連本機，從 HTTP 到 yamux 使用該版 Caloud 實作，應用與 Agent 端為合成替身。
use caloud_core::{
    model::Route,
    tunnel::{read_line, write_line},
};
use caloud_proxy::{serve_listener, RouteTable, TunnelRegistry};
use futures_util::StreamExt;
use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_yamux::{Config, Session};

const NODE: &str = "local-node";
const HOST: &str = "trial.invalid";
const PAYLOAD: &str = "synthetic-once=一";
fn add(reg: &TunnelRegistry, bridge: bool, seen: Arc<AtomicUsize>) -> u64 {
    let (a, b) = tokio::io::duplex(64 * 1024);
    let mut client = Session::new_client(a, Config::default());
    let n = if bridge {
        reg.register_bridge(NODE, client.control()).unwrap()
    } else {
        reg.register(NODE, client.control())
    };
    tokio::spawn(async move { while let Some(Ok(_)) = client.next().await {} });
    let mut server = Session::new_server(b, Config::default());
    tokio::spawn(async move {
        while let Some(Ok(mut s)) = server.next().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                assert_eq!(read_line(&mut s).await.unwrap(), "CONNECT app:10003");
                write_line(&mut s, "OK").await.unwrap();
                let mut req = Vec::new();
                while !req.ends_with(b"\r\n\r\n") && req.len() < 8192 {
                    req.push(s.read_u8().await.unwrap());
                }
                assert!(req.ends_with(b"\r\n\r\n"));
                if req.starts_with(b"POST /submit ") {
                    let mut bytes = [0u8; PAYLOAD.len()];
                    s.read_exact(&mut bytes).await.unwrap();
                    assert_eq!(&bytes, PAYLOAD.as_bytes());
                }
                seen.fetch_add(1, Ordering::SeqCst);
                let reply = if req.starts_with(b"GET /from-app ") {
                    "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 3\r\nConnection: close\r\n\r\napp"
                } else if bridge {
                    "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nbridge"
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nprimary"
                };
                s.write_all(reply.as_bytes()).await.unwrap();
                s.shutdown().await.unwrap();
            });
        }
    });
    n
}
async fn edge(reg: &TunnelRegistry) -> (SocketAddr, RouteTable) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let rt = RouteTable::default();
    rt.replace(vec![Route {
        hostname: HOST.into(),
        upstream: "http://app:10003".into(),
        node: Some(NODE.into()),
        commit: Some("abcd123".into()),
        passthrough: None,
        paused: false,
        sleeping: false,
        moving: false,
        moving_progress: None,
    }]);
    tokio::spawn(serve_listener(listener, rt.clone(), reg.clone(), Default::default()));
    (addr, rt)
}
async fn fetch(addr: SocketAddr, path: &str, code: u16, body: &str, retry: bool) {
    tokio::time::timeout(Duration::from_secs(12), async move {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let (method, payload) = if path == "/submit" { ("POST", PAYLOAD) } else { ("GET", "") };
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\nAccept: text/plain\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        s.write_all(request.as_bytes()).await.unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        let (head, content) = resp.split_once("\r\n\r\n").unwrap();
        let h = head.to_lowercase();
        assert!(h.starts_with(&format!("http/1.1 {code} ")), "{h}");
        assert_eq!(h.contains("\r\nx-caloud-commit: abcd123"), code != 503);
        assert_eq!(h.contains("\r\nretry-after: 30"), retry);
        assert_eq!(content, body);
    })
    .await
    .expect("local request deadline");
}
#[tokio::test]
async fn compare_control_start_with_agent_handoff() {
    let seen = Arc::new(AtomicUsize::new(0));
    let old = TunnelRegistry::default();
    let generation = add(&old, false, seen.clone());
    let (a, r) = edge(&old).await;
    fetch(a, "/", 200, "primary", false).await;
    let helper = add(&old, true, seen.clone());
    old.remove(NODE, Some(generation));
    fetch(a, "/", 200, "bridge", false).await;
    add(&old, false, seen.clone());
    old.remove_bridge(NODE, helper);
    fetch(a, "/", 200, "primary", false).await;
    assert_eq!(seen.load(Ordering::SeqCst), 3);
    let fresh = TunnelRegistry::default();
    let (b, t) = edge(&fresh).await;
    assert_eq!(r.lookup(HOST), t.lookup(HOST));
    let pending = tokio::spawn(fetch(b, "/submit", 200, "primary", false));
    wait_for_request(&t).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!pending.is_finished());
    assert_eq!(seen.load(Ordering::SeqCst), 3);
    add(&fresh, false, seen.clone());
    pending.await.unwrap();
    fetch(b, "/", 200, "primary", false).await;
    fetch(b, "/from-app", 502, "app", false).await;
    assert_eq!(seen.load(Ordering::SeqCst), 6);
    let traffic = t.take_traffic();
    let sample = traffic.values().next().unwrap();
    assert_eq!(sample.total(), 3);
    assert_eq!(sample.errors, 1);
}

async fn wait_for_request(table: &RouteTable) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !table.take_last_seen().contains_key(HOST) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("request waiting for the Agent");
}

// Info: (20270101 - Luphia) FR-DOM-04 代理等候期間移除網域，不可誤送原始請求。
#[tokio::test]
async fn no_post_after_unbinding_during_reconnect() {
    let fresh = TunnelRegistry::default();
    let seen = Arc::new(AtomicUsize::new(0));
    let (addr, table) = edge(&fresh).await;
    let pending = tokio::spawn(fetch(addr, "/submit", 503, "服務狀態已變更，請重新確認。", false));
    wait_for_request(&table).await;
    table.replace(vec![]);
    add(&fresh, false, seen.clone());
    pending.await.unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 0);
}

// Info: (20270101 - Luphia) FR-DOM-07 等待上限由所有 HTTP 請求共用。過期不延長，不吞掉真正的 502。
#[tokio::test]
async fn sustained_outage_has_one_shared_startup_deadline() {
    let fresh = TunnelRegistry::default();
    let (addr, table) = edge(&fresh).await;
    let begin = std::time::Instant::now();
    fetch(addr, "/", 502, "App 沒有回應，請稍後再試。", true).await;
    assert!(begin.elapsed() >= Duration::from_secs(7));
    let (other, _) = edge(&fresh).await;
    tokio::time::timeout(Duration::from_secs(2), fetch(other, "/", 502, "App 沒有回應，請稍後再試。", true))
        .await
        .unwrap();
    let traffic = table.take_traffic();
    assert_eq!(traffic.values().next().unwrap().errors, 1);
}
