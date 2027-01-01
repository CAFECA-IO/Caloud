use crate::pages::{self, Page};
use crate::{CertStore, RouteTable, TunnelRegistry, Upstream};
use http_body_util::{combinators::BoxBody, BodyExt, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, ACCEPT, CONNECTION, CONTENT_TYPE, HOST, LOCATION, RETRY_AFTER, UPGRADE};
use hyper::{Request, Response, StatusCode, Uri, Version};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use std::net::{IpAddr, SocketAddr};
use tokio::net::TcpListener;

type Body = BoxBody<Bytes, hyper::Error>;

/// Info: (20261219 - Luphia) 共用的轉發狀態（`:80` 與 `:443` 終結後的連線）
#[derive(Clone)]
pub(crate) struct Proxy {
    pub routes: RouteTable,
    pub tunnels: TunnelRegistry,
    pub certs: CertStore,
    client: Client<HttpConnector, Incoming>,
}

impl Proxy {
    pub(crate) fn new(routes: RouteTable, tunnels: TunnelRegistry, certs: CertStore) -> Self {
        tunnels.start_http();
        Self {
            routes,
            tunnels,
            certs,
            client: Client::builder(TokioExecutor::new()).build_http(),
        }
    }

    /// Info: (20261219 - Luphia) 以 HTTP/1 或 h2 服務一條連線；`https` 為 Edge 終結 TLS 後的連線；
    /// Info: (20261219 - Luphia) `dst` 為訪客連到的 IP（經轉接容器進來時才有，ADR 0040）
    pub(crate) async fn serve_conn<I>(self, io: I, peer: SocketAddr, https: bool, dst: Option<IpAddr>)
    where
        I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let svc = hyper::service::service_fn(move |req| handle(req, peer, https, dst, self.clone()));
        if let Err(e) = auto::Builder::new(TokioExecutor::new())
            .serve_connection_with_upgrades(TokioIo::new(io), svc)
            .await
        {
            tracing::debug!(error = %e, "connection closed");
        }
    }
}

/// Info: (20261219 - Luphia) HTTP 反向代理（`:80`）。TLS 見 `passthrough::serve_tls`。
///
/// Info: (20261219 - Luphia) 上游在 Runner 節點上時經 `tunnels` 轉發（M4-07）；WebSocket／HTTP Upgrade 兩種上游都支援（FR-DOM-06）。
/// Info: (20261219 - Luphia) host 有 Edge 憑證時回 308 轉 HTTPS（FR-DOM-05，ADR 0016）。
pub async fn serve_http(addr: SocketAddr, routes: RouteTable, tunnels: TunnelRegistry, certs: CertStore) -> anyhow::Result<()> {
    serve_listener(TcpListener::bind(addr).await?, routes, tunnels, certs).await
}

/// Info: (20261219 - Luphia) 同 [`serve_http`]，但使用已綁定的 listener（測試用 port 0）
pub async fn serve_listener(listener: TcpListener, routes: RouteTable, tunnels: TunnelRegistry, certs: CertStore) -> anyhow::Result<()> {
    let proxy = Proxy::new(routes, tunnels, certs);
    tracing::info!(addr = %listener.local_addr()?, "proxy listening");
    loop {
        let (stream, peer) = listener.accept().await?;
        tokio::spawn(proxy.clone().serve_conn(stream, peer, false, None));
    }
}

/// Info: (20261219 - Luphia) 轉接容器連進來的內部 HTTP port（ADR 0040）：每條連線以 PROXY protocol v2 標頭開頭，來源必須在 `trusted` 內
pub async fn serve_relay_http_listener(
    listener: TcpListener,
    routes: RouteTable,
    tunnels: TunnelRegistry,
    certs: CertStore,
    trusted: Vec<IpAddr>,
) -> anyhow::Result<()> {
    let proxy = Proxy::new(routes, tunnels, certs);
    tracing::info!(addr = %listener.local_addr()?, "proxy listening for relay");
    loop {
        let (mut stream, peer) = listener.accept().await?;
        let (proxy, trusted) = (proxy.clone(), trusted.clone());
        tokio::spawn(async move {
            match crate::relay::accept(&mut stream, peer, &trusted).await {
                Ok(p) => proxy.serve_conn(stream, p.source, false, Some(p.destination.ip())).await,
                Err(e) => tracing::warn!(%peer, error = %e, "relay connection rejected"),
            }
        });
    }
}

/// Info: (20261219 - Luphia) 回應訪客連到的 IP，供後台檢查固定 IP 是否經轉接容器送達（FR-OPS-16）
pub const IP_CHECK_PATH: &str = "/.well-known/caloud-ip";

async fn handle(
    mut req: Request<Incoming>,
    peer: SocketAddr,
    https: bool,
    dst: Option<IpAddr>,
    p: Proxy,
) -> Result<Response<Body>, hyper::Error> {
    if req.uri().path() == IP_CHECK_PATH {
        return Ok(text(StatusCode::OK, dst.map_or_else(|| "unknown".to_string(), |ip| ip.to_string())));
    }
    // Info: (20261219 - Luphia) ACME HTTP-01：Caloud 自己的 token 優先；不認得的 token 依 Host 轉給 App（App 自行申請憑證，ADR 0009）
    if let Some(token) = req.uri().path().strip_prefix("/.well-known/acme-challenge/") {
        if let Some(k) = p.routes.acme_challenge(token) {
            return Ok(text(StatusCode::OK, k));
        }
    }

    let host = req
        .headers()
        .get(HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| req.uri().authority().map(|a| a.as_str()))
        .unwrap_or_default()
        .to_string();
    // Info: (20261219 - Luphia) 瀏覽器拿到狀態頁，API 與 curl 維持純文字（pages.rs）
    let html = pages::wants_html(req.headers().get(ACCEPT).and_then(|v| v.to_str().ok()));

    // Info: (20261219 - Luphia) FR-OPS-18：專屬 IP 只服務分配對象的網域
    if !p.routes.ip_allows(dst, &host) {
        let plain = text(StatusCode::NOT_FOUND, format!("這個 IP 不提供此網域：{host}"));
        return Ok(page_or(html, Page::NotFound, &host, plain));
    }
    // Info: (20261219 - Luphia) FR-DOM-05：有 Edge 憑證的網域一律走 HTTPS
    if !https && p.certs.has_cert(&host) {
        return Ok(redirect_https(&host, &req));
    }

    let Some(mut up) = p.routes.lookup_route(&host) else {
        // Info: (20261219 - Luphia) FR-DOM-07
        let plain = text(StatusCode::NOT_FOUND, format!("此網域尚未綁定運作中的 App：{host}"));
        return Ok(page_or(html, Page::NotFound, &host, plain));
    };
    // Info: (20261219 - Luphia) ADR 0039：節點離線、正在其他節點重建
    // Info: (20261219 - Luphia) FR-OPS-24：瀏覽器看到「服務遷移中」頁（ADR 0049）
    if up.moving {
        let mut r = text(StatusCode::SERVICE_UNAVAILABLE, "服務搬移中，請稍後再試。".into());
        r.headers_mut()
            .insert(hyper::header::RETRY_AFTER, hyper::header::HeaderValue::from_static("15"));
        return Ok(page_or(html, Page::Migrating(up.moving_progress), &host, r));
    }
    p.routes.touch(&host);
    // Info: (20261219 - Luphia) ADR 0032：休眠中的 staging——通知喚醒，最多等 25 秒
    if up.sleeping {
        p.routes.wake(&host);
        let deadline = tokio::time::Instant::now() + WAKE_WAIT;
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            match p.routes.lookup_route(&host) {
                Some(u) if !u.sleeping => {
                    up = u;
                    break;
                }
                Some(_) if tokio::time::Instant::now() < deadline => continue,
                _ => return Ok(waking_page()),
            }
        }
        // Info: (20261219 - Luphia) 容器啟動後 App 可能還沒開始監聽：等到連得上
        let target = host_port(&up.target);
        while p.tunnels.dial(up.node.as_deref(), &target).await.is_err() {
            if tokio::time::Instant::now() >= deadline {
                return Ok(waking_page());
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    // Info: (20261219 - Luphia) ADR 0026：專案暫停中
    if up.paused {
        let mut r = text(StatusCode::SERVICE_UNAVAILABLE, "此服務暫停中，請稍後再試。".into());
        r.headers_mut().insert(RETRY_AFTER, HeaderValue::from_static("3600"));
        return Ok(page_or(html, Page::Paused, &host, r));
    }

    // Info: (20261219 - Luphia) h2 進來的請求一律以 HTTP/1.1 轉給上游（:authority → Host）
    *req.version_mut() = Version::HTTP_11;
    let h = req.headers_mut();
    if !h.contains_key(HOST) {
        if let Ok(v) = HeaderValue::from_str(&host) {
            h.insert(HOST, v);
        }
    }
    if let Ok(v) = HeaderValue::from_str(&peer.ip().to_string()) {
        h.append("x-forwarded-for", v);
    }
    if let Ok(v) = HeaderValue::from_str(&host) {
        h.insert("x-forwarded-host", v);
    }
    h.insert("x-forwarded-proto", HeaderValue::from_static(if https { "https" } else { "http" }));

    if up.node.is_some() || is_upgrade(&req) {
        // Info: (20261220 - Luphia) FR-OPS-39 只計量轉發至 Runner 的請求，包含代理產生的 502。
        let start = std::time::Instant::now();
        if let Some(node) = &up.node {
            if p.tunnels.waited_for_http(node).await {
                // Info: (20270101 - Luphia) FR-DOM-04 等待期間若移轉了網域，絕不把原請求送到另一個應用。
                if !p.routes.ip_allows(dst, &host) || p.routes.lookup_route(&host).as_ref() != Some(&up) {
                    let mut response = text(StatusCode::SERVICE_UNAVAILABLE, "服務狀態已變更，請重新確認。".into());
                    response.headers_mut().insert(RETRY_AFTER, HeaderValue::from_static("1"));
                    return Ok(response);
                }
                if !https && p.certs.has_cert(&host) {
                    return Ok(redirect_https(&host, &req));
                }
            }
        }
        let Ok(permit) = p.routes.admit_writer(&host, &mut up).await else {
            let mut response = text(StatusCode::SERVICE_UNAVAILABLE, "入口交接中或服務狀態已變更，請稍後再試。".into());
            response.headers_mut().insert(RETRY_AFTER, HeaderValue::from_static("1"));
            return Ok(response);
        };
        if !p.routes.ip_allows(dst, &host) {
            return Ok(text(StatusCode::SERVICE_UNAVAILABLE, "入口已變更，請重新確認。".into()));
        }
        if !https && p.certs.has_cert(&host) {
            return Ok(redirect_https(&host, &req));
        }
        let res = forward_conn(req, &up, &p.tunnels, permit).await;
        if let Some(node) = &up.node {
            p.routes
                .observe(node, &up.target, start.elapsed().as_millis() as u64, res.status().is_server_error());
        }
        return Ok(with_commit(edge_failure_page(res, html, &host), &up));
    }

    let path = req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let Ok(uri) = format!("{}{path}", up.target).parse::<Uri>() else {
        return Ok(edge_failure_page(bad_gateway(), html, &host));
    };
    *req.uri_mut() = uri;
    match p.client.request(req).await {
        Ok(res) => Ok(with_commit(res.map(|b| b.boxed()), &up)),
        Err(e) => {
            tracing::warn!(error = %e, upstream = %up.target, "upstream error");
            Ok(edge_failure_page(bad_gateway(), html, &host))
        }
    }
}

/// Info: (20261219 - Luphia) ADR 0023：專案環境的回應帶執行中的 commit（覆寫 App 自己送的同名標頭）
fn with_commit(mut res: Response<Body>, up: &Upstream) -> Response<Body> {
    if let Some(v) = up.commit.as_deref().and_then(|c| HeaderValue::from_str(c).ok()) {
        res.headers_mut().insert("x-caloud-commit", v);
    }
    res
}

/// Info: (20261219 - Luphia) 308 到 `https://<host 去掉 port><path>`
fn redirect_https<B>(host: &str, req: &Request<B>) -> Response<Body> {
    let bare = host
        .rsplit_once(':')
        .map_or(host, |(h, port)| if port.parse::<u16>().is_ok() { h } else { host });
    let path = req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let mut r = text(StatusCode::PERMANENT_REDIRECT, String::new());
    if let Ok(v) = HeaderValue::from_str(&format!("https://{bare}{path}")) {
        r.headers_mut().insert(LOCATION, v);
    }
    r
}

fn is_upgrade<B>(req: &Request<B>) -> bool {
    req.headers().contains_key(UPGRADE)
        && req
            .headers()
            .get_all(CONNECTION)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade")))
}

/// Info: (20261219 - Luphia) `http://host:port[/]` → `host:port`（沒寫 port 時補 80）
fn host_port(target: &str) -> String {
    let t = target.strip_prefix("http://").unwrap_or(target);
    let t = t.split('/').next().unwrap_or(t);
    if t.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
        t.to_string()
    } else {
        format!("{t}:80")
    }
}

/// Info: (20261219 - Luphia) 自建單一 HTTP/1 連線轉發（經通道或直接 TCP），支援 Upgrade。
async fn forward_conn(
    mut req: Request<Incoming>,
    up: &Upstream,
    tunnels: &TunnelRegistry,
    permit: Option<std::sync::Arc<crate::writer::InFlight>>,
) -> Response<Body> {
    let target = host_port(&up.target);
    let io = match tunnels.dial(up.node.as_deref(), &target).await {
        Ok(io) => io,
        Err(e) => {
            tracing::warn!(error = %e, %target, node = ?up.node, "upstream dial failed");
            return bad_gateway();
        }
    };
    let (mut sender, conn) = match hyper::client::conn::http1::handshake::<_, Incoming>(TokioIo::new(io)).await {
        Ok(x) => x,
        Err(e) => {
            tracing::warn!(error = %e, %target, "upstream handshake failed");
            return bad_gateway();
        }
    };
    let connection = permit.clone();
    tokio::spawn(async move {
        let _connection = connection;
        if let Err(e) = conn.with_upgrades().await {
            tracing::debug!(error = %e, "upstream connection closed");
        }
    });

    let path = req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/").to_string();
    *req.uri_mut() = match path.parse() {
        Ok(u) => u,
        Err(_) => return text(StatusCode::BAD_REQUEST, "bad path".into()),
    };

    let upgrade = is_upgrade(&req);
    let client_upgrade = upgrade.then(|| hyper::upgrade::on(&mut req));
    let mut res = match sender.send_request(req).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, %target, "upstream error");
            return bad_gateway();
        }
    };

    if res.status() == StatusCode::SWITCHING_PROTOCOLS {
        if let Some(client_upgrade) = client_upgrade {
            let upstream_upgrade = hyper::upgrade::on(&mut res);
            tokio::spawn(async move {
                let _upgrade = permit;
                match tokio::try_join!(client_upgrade, upstream_upgrade) {
                    Ok((c, u)) => {
                        let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(c), &mut TokioIo::new(u)).await;
                    }
                    Err(e) => tracing::debug!(error = %e, "upgrade failed"),
                }
            });
            let mut out = Response::new(Empty::new().map_err(|never| match never {}).boxed());
            *out.status_mut() = res.status();
            *out.headers_mut() = res.headers().clone();
            return out;
        }
    }
    res.map(|b| b.boxed())
}

/// Info: (20261219 - Luphia) Edge 自己產生的 502（連不到 App）；App 自己回的 502 不帶這個標記，原樣轉給訪客
#[derive(Clone, Copy)]
struct EdgeFailure;

fn bad_gateway() -> Response<Body> {
    let mut r = text(StatusCode::BAD_GATEWAY, "App 沒有回應，請稍後再試。".into());
    r.headers_mut().insert(RETRY_AFTER, HeaderValue::from_static("30"));
    r.extensions_mut().insert(EdgeFailure);
    r
}

/// Info: (20261219 - Luphia) Edge 產生的 502 換成服務異常頁（FR-DOM-07）
fn edge_failure_page(res: Response<Body>, html: bool, host: &str) -> Response<Body> {
    if res.extensions().get::<EdgeFailure>().is_some() {
        page_or(html, Page::BadGateway, host, res)
    } else {
        res
    }
}

/// Info: (20261219 - Luphia) 瀏覽器回狀態頁（沿用純文字回應的狀態碼與標頭），其他回 `plain`
fn page_or(html: bool, page: Page, host: &str, plain: Response<Body>) -> Response<Body> {
    if !html {
        return plain;
    }
    let (parts, _) = plain.into_parts();
    let mut r = Response::from_parts(
        parts,
        Full::new(Bytes::from(pages::render(page, host)))
            .map_err(|never| match never {})
            .boxed(),
    );
    r.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    r.headers_mut()
        .insert(hyper::header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// Info: (20261219 - Luphia) 休眠中的 staging 最多等多久（ADR 0032）
const WAKE_WAIT: std::time::Duration = std::time::Duration::from_secs(25);

/// Info: (20261219 - Luphia) 喚醒中：不含環境的任何資訊，5 秒後自動重新整理
fn waking_page() -> Response<Body> {
    let html = "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta http-equiv=\"refresh\" content=\"5\"><title>正在喚醒</title><p>正在喚醒測試環境，通常在一分鐘內完成。這個頁面會自動重新整理。</p>";
    let mut r = text(StatusCode::SERVICE_UNAVAILABLE, html.into());
    r.headers_mut()
        .insert(hyper::header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    r.headers_mut().insert(hyper::header::RETRY_AFTER, HeaderValue::from_static("5"));
    r
}

fn text(status: StatusCode, body: String) -> Response<Body> {
    let mut r = Response::new(Full::new(Bytes::from(body)).map_err(|never| match never {}).boxed());
    *r.status_mut() = status;
    r
}

#[cfg(test)]
mod tests {
    use super::{host_port, text, with_commit, StatusCode, Upstream};

    // Info: (20261219 - Luphia) ADR 0023：專案環境的回應帶執行中版本
    #[test]
    fn adds_commit_header_for_project_environments() {
        let up = |commit: Option<&str>| Upstream {
            paused: false,
            sleeping: false,
            moving: false,
            moving_progress: None,
            target: "http://x:80".into(),
            node: None,
            commit: commit.map(Into::into),
        };
        let res = with_commit(text(StatusCode::OK, "ok".into()), &up(Some("98b705d")));
        assert_eq!(res.headers()["x-caloud-commit"], "98b705d");
        assert!(!with_commit(text(StatusCode::OK, "ok".into()), &up(None))
            .headers()
            .contains_key("x-caloud-commit"));
    }

    #[test]
    fn host_port_from_target() {
        assert_eq!(host_port("http://127.0.0.1:3000"), "127.0.0.1:3000");
        assert_eq!(host_port("http://web:8080/"), "web:8080");
        assert_eq!(host_port("http://web"), "web:80");
        assert_eq!(host_port("10.0.0.2:5000"), "10.0.0.2:5000");
    }
}
