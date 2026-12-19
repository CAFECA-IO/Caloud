//! Info: (20261219 - Luphia) 轉接容器與 PROXY protocol v2（[ADR 0040](../../../docs/adr/0040-edge-ip-relay.md)，FR-OPS-16～18）。
//!
//! Info: (20261219 - Luphia) Caloud 本體在 Docker bridge 網路內，看不到訪客原本連到主機的哪一個 IP。
//! Info: (20261219 - Luphia) `caloud relay` 以 host 網路監聽主機的所有位址，每條連線先送出 PROXY protocol v2 標頭
//! Info: (20261219 - Luphia) （來源＝訪客、目的＝訪客連到的 IP 與 port），再原封轉送給本體的內部 port。
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SIGNATURE: [u8; 12] = [0x0D, 0x0A, 0x0D, 0x0A, 0x00, 0x0D, 0x0A, 0x51, 0x55, 0x49, 0x54, 0x0A];
/// Info: (20261219 - Luphia) 版本 2、指令 PROXY
const VERSION_PROXY: u8 = 0x21;
const TCP4: u8 = 0x11;
const TCP6: u8 = 0x21;
/// Info: (20261219 - Luphia) 標頭位址區段的上限（之後的 TLV 一律略過）
const MAX_LEN: usize = 512;

/// Info: (20261219 - Luphia) 一條經轉接容器進來的連線
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proxied {
    /// Info: (20261219 - Luphia) 訪客位址
    pub source: SocketAddr,
    /// Info: (20261219 - Luphia) 訪客連到的位址（主機上的 IP 與 port）
    pub destination: SocketAddr,
}

/// Info: (20261219 - Luphia) 把 IPv4-mapped IPv6（`::ffff:a.b.c.d`）還原成 IPv4，兩端的位址族才會一致
fn canonical(a: SocketAddr) -> SocketAddr {
    SocketAddr::new(a.ip().to_canonical(), a.port())
}

/// Info: (20261219 - Luphia) 產生 PROXY protocol v2 標頭
pub fn encode(source: SocketAddr, destination: SocketAddr) -> Vec<u8> {
    let (source, destination) = (canonical(source), canonical(destination));
    let mut out = Vec::with_capacity(16 + 36);
    out.extend_from_slice(&SIGNATURE);
    out.push(VERSION_PROXY);
    match (source.ip(), destination.ip()) {
        (IpAddr::V4(s), IpAddr::V4(d)) => {
            out.push(TCP4);
            out.extend_from_slice(&12u16.to_be_bytes());
            out.extend_from_slice(&s.octets());
            out.extend_from_slice(&d.octets());
        }
        (s, d) => {
            let v6 = |ip: IpAddr| match ip {
                IpAddr::V4(v) => v.to_ipv6_mapped(),
                IpAddr::V6(v) => v,
            };
            out.push(TCP6);
            out.extend_from_slice(&36u16.to_be_bytes());
            out.extend_from_slice(&v6(s).octets());
            out.extend_from_slice(&v6(d).octets());
        }
    }
    out.extend_from_slice(&source.port().to_be_bytes());
    out.extend_from_slice(&destination.port().to_be_bytes());
    out
}

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Info: (20261219 - Luphia) 讀取並解析連線開頭的 PROXY protocol v2 標頭；只接受 PROXY 指令的 TCP4／TCP6
pub async fn decode<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Proxied> {
    let mut head = [0u8; 16];
    r.read_exact(&mut head).await?;
    if head[..12] != SIGNATURE || head[12] != VERSION_PROXY {
        return Err(invalid("not a PROXY protocol v2 header"));
    }
    let len = u16::from_be_bytes([head[14], head[15]]) as usize;
    if len > MAX_LEN {
        return Err(invalid("PROXY header too long"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    let port = |at: usize| u16::from_be_bytes([body[at], body[at + 1]]);
    let out = match head[13] {
        TCP4 if len >= 12 => {
            let ip = |at: usize| IpAddr::V4(Ipv4Addr::new(body[at], body[at + 1], body[at + 2], body[at + 3]));
            Proxied {
                source: SocketAddr::new(ip(0), port(8)),
                destination: SocketAddr::new(ip(4), port(10)),
            }
        }
        TCP6 if len >= 36 => {
            let ip = |at: usize| {
                let mut b = [0u8; 16];
                b.copy_from_slice(&body[at..at + 16]);
                IpAddr::V6(Ipv6Addr::from(b))
            };
            Proxied {
                source: SocketAddr::new(ip(0), port(32)),
                destination: SocketAddr::new(ip(16), port(34)),
            }
        }
        _ => return Err(invalid("unsupported PROXY address family")),
    };
    Ok(Proxied {
        source: canonical(out.source),
        destination: canonical(out.destination),
    })
}

/// Info: (20261219 - Luphia) 本體只接受這些來源送來的 PROXY 標頭：本機，以及容器的預設閘道（轉接容器經主機連進來時的來源）。
/// Info: (20261219 - Luphia) 同一個 Docker 網路上的其他容器不在其中，不能偽造標頭。
pub fn trusted_sources() -> Vec<IpAddr> {
    let mut out = vec![IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)];
    if let Ok(table) = std::fs::read_to_string("/proc/net/route") {
        out.extend(default_gateway(&table).map(IpAddr::V4));
    }
    out
}

/// Info: (20261219 - Luphia) 從 `/proc/net/route` 取出預設路由的閘道（欄位為小端序十六進位）
fn default_gateway(table: &str) -> Option<Ipv4Addr> {
    table.lines().skip(1).find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 3 || f[1] != "00000000" {
            return None;
        }
        let gw = u32::from_str_radix(f[2], 16).ok()?;
        (gw != 0).then(|| Ipv4Addr::from(gw.to_le_bytes()))
    })
}

/// Info: (20261219 - Luphia) 接受一條內部 port 的連線：來源必須可信，並在 5 秒內送出合法的標頭
pub(crate) async fn accept(stream: &mut TcpStream, peer: SocketAddr, trusted: &[IpAddr]) -> io::Result<Proxied> {
    if !trusted.contains(&peer.ip().to_canonical()) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "untrusted relay source"));
    }
    tokio::time::timeout(Duration::from_secs(5), decode(stream))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "PROXY header timeout"))?
}

/// Info: (20261219 - Luphia) `caloud relay`：監聽 `listen`，把每條連線加上 PROXY 標頭後轉給 `target`
pub async fn serve_relay(listen: SocketAddr, target: SocketAddr) -> anyhow::Result<()> {
    serve_relay_listener(TcpListener::bind(listen).await?, target).await
}

/// Info: (20261219 - Luphia) 同 [`serve_relay`]，但使用已綁定的 listener（測試用 port 0）
pub async fn serve_relay_listener(listener: TcpListener, target: SocketAddr) -> anyhow::Result<()> {
    tracing::info!(addr = %listener.local_addr()?, %target, "relay listening");
    loop {
        let (mut client, peer) = listener.accept().await?;
        tokio::spawn(async move {
            let res: io::Result<()> = async {
                let local = client.local_addr()?;
                let mut upstream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(target))
                    .await
                    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connect timeout"))??;
                let _ = client.set_nodelay(true);
                let _ = upstream.set_nodelay(true);
                upstream.write_all(&encode(peer, local)).await?;
                tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
                Ok(())
            }
            .await;
            if let Err(e) = res {
                tracing::debug!(%peer, error = %e, "relay connection closed");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-OPS-16：標頭帶著訪客位址與訪客連到的位址，IPv4 與 IPv6 都能還原
    #[tokio::test]
    async fn header_round_trips() {
        for (s, d) in [
            ("198.51.100.7:51234", "203.0.113.9:443"),
            ("[2001:db8::7]:51234", "[2001:db8::9]:80"),
            ("[::ffff:198.51.100.7]:1000", "203.0.113.9:443"),
        ] {
            let (s, d): (SocketAddr, SocketAddr) = (s.parse().unwrap(), d.parse().unwrap());
            let mut bytes = encode(s, d);
            bytes.extend_from_slice(b"GET / HTTP/1.1\r\n");
            let mut r = &bytes[..];
            let p = decode(&mut r).await.unwrap();
            assert_eq!(p.source, canonical(s));
            assert_eq!(p.destination, canonical(d));
            assert_eq!(r, b"GET / HTTP/1.1\r\n", "標頭之後的資料原封不動");
        }
    }

    // Info: (20261219 - Luphia) ADR 0040：不是 PROXY 標頭、過長或不支援的位址族一律拒絕
    #[tokio::test]
    async fn rejects_malformed_headers() {
        let mut plain = &b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"[..];
        assert!(decode(&mut plain).await.is_err());
        let mut long = encode("1.2.3.4:1".parse().unwrap(), "5.6.7.8:2".parse().unwrap());
        long[14..16].copy_from_slice(&2000u16.to_be_bytes());
        assert!(decode(&mut &long[..]).await.is_err());
        let mut unix = encode("1.2.3.4:1".parse().unwrap(), "5.6.7.8:2".parse().unwrap());
        unix[13] = 0x31;
        assert!(decode(&mut &unix[..]).await.is_err());
    }

    // Info: (20261219 - Luphia) ADR 0040：只信任容器預設閘道
    #[test]
    fn default_gateway_from_route_table() {
        let t = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                 eth0\t00000000\t010012AC\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
                 eth0\t000012AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n";
        assert_eq!(default_gateway(t), Some(Ipv4Addr::new(172, 18, 0, 1)));
        assert_eq!(default_gateway("Iface\tDestination\tGateway\n"), None);
    }
}
