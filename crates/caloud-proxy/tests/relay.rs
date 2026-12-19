//! Info: (20261219 - Luphia) ADR 0049：控制面經 Runner 通道轉送遷移資料流（`XFER`）。資料量遠大於 yamux 預設視窗（256 KiB）時也要傳完。
//!
//! Info: (20261219 - Luphia) 2026-12-18：只寫不讀的 yamux stream 在送完一個視窗後停住（tokio-yamux 只在讀取時處理 window update），
//! Info: (20261219 - Luphia) 遷移的映像傳輸因此停在約 256 KB。送出端（agent）與轉送的寫入端（控制面）都要包 `WriteOnly`。
use caloud_core::tunnel::{read_line, write_line};
use caloud_proxy::TunnelRegistry;
use futures_util::StreamExt;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_yamux::{Config, Session};

const TOTAL: usize = 5 * 1024 * 1024;

/// Info: (20261219 - Luphia) 一台 Runner：agent 端 yamux server；`send` 時寫出 TOTAL 位元組，否則讀到結束並回報位元組數
fn runner(reg: &TunnelRegistry, node: &str, send: bool) -> tokio::sync::oneshot::Receiver<usize> {
    let (cp, agent) = tokio::io::duplex(64 * 1024);
    // Info: (20261219 - Luphia) 控制面端：登記並持續 poll（同 caloud-api::agent::tunnel_session）
    let mut client = Session::new_client(cp, Config::default());
    reg.register(node, client.control());
    tokio::spawn(async move { while let Some(Ok(_)) = client.next().await {} });
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut tx = Some(tx);
    let mut server = Session::new_server(agent, Config::default());
    tokio::spawn(async move {
        while let Some(Ok(mut s)) = server.next().await {
            let tx = tx.take();
            tokio::spawn(async move {
                let line = read_line(&mut s).await.unwrap();
                assert!(line.starts_with("XFER "));
                write_line(&mut s, "OK").await.unwrap();
                if send {
                    // Info: (20261219 - Luphia) 同 caloud-runner 的 Transfers::run（送出端）
                    let mut w = caloud_core::tunnel::WriteOnly(&mut s);
                    let chunk = vec![7u8; 64 * 1024];
                    for _ in 0..TOTAL / chunk.len() {
                        w.write_all(&chunk).await.unwrap();
                    }
                    w.shutdown().await.unwrap();
                } else {
                    let mut n = 0usize;
                    let mut buf = vec![0u8; 64 * 1024];
                    loop {
                        let k = s.read(&mut buf).await.unwrap();
                        if k == 0 {
                            break;
                        }
                        n += k;
                    }
                    if let Some(tx) = tx {
                        let _ = tx.send(n);
                    }
                }
            });
        }
    });
    rx
}

#[tokio::test]
async fn relay_moves_more_than_one_window() {
    let reg = TunnelRegistry::default();
    let _sent = runner(&reg, "from", true);
    let got = runner(&reg, "to", false);
    let (a, b) = tokio::join!(reg.open_transfer("from", "x"), reg.open_transfer("to", "x"));
    // Info: (20261219 - Luphia) 同 caloud-api::service::migrate 的轉送
    let (mut a, mut b) = (a.unwrap(), caloud_core::tunnel::WriteOnly(b.unwrap()));
    let copy = tokio::spawn(async move {
        let r = tokio::io::copy(&mut a, &mut b).await;
        let _ = b.shutdown().await;
        r
    });
    let n = tokio::time::timeout(Duration::from_secs(20), got)
        .await
        .expect("轉送停住了（沒有在 20 秒內傳完）")
        .unwrap();
    assert_eq!(n, TOTAL);
    assert_eq!(copy.await.unwrap().unwrap() as usize, TOTAL);
}
