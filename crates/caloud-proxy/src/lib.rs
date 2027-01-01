//! Info: (20261219 - Luphia) 內建反向代理：依 Host header 把流量轉到對應容器。
//!
//! Info: (20261219 - Luphia) - 路由表存在 [`RouteTable`]（`ArcSwap`），API 改動網域或 App 狀態後呼叫 `reload` 即時生效，不中斷連線
//! Info: (20261219 - Luphia) - `:80` 依 Host 轉發；Caloud 自己的 ACME HTTP-01 token 優先，其餘交給 App
//! Info: (20261219 - Luphia) - 路由帶 Runner 節點時經 [`tunnel`] 轉發（FR-OPS-09）；WebSocket／Upgrade 雙向轉接（FR-DOM-06）
//! Info: (20261219 - Luphia) - 經轉接容器進來的連線帶 PROXY protocol 標頭（[`relay`]，ADR 0040）：專屬 IP 只服務分配對象的網域（ADR 0037）
//! Info: (20261219 - Luphia) - 專屬 IP 的 TCP port 轉發（[`forward`]，ADR 0041）：轉接容器依本體的清單動態監聽，本體依目的位址原封轉送
//! Info: (20261219 - Luphia) - `:443` 依 SNI 分流：直通（[`passthrough`]，ADR 0009）或以 [`tls::CertStore`] 終結 TLS（ADR 0016）；有憑證的網域 `:80` 回 308
#![forbid(unsafe_code)]
pub mod forward;
pub mod pages;
pub mod passthrough;
pub mod relay;
pub mod routes;
pub mod server;
pub mod tls;
pub mod tunnel;
mod writer;

pub use forward::{serve_forwards, serve_tcp_relay_listener};
pub use passthrough::{serve_tls, serve_tls_listener, serve_tls_relay_listener};
pub use relay::{serve_relay, serve_relay_listener};
pub use routes::{RouteTable, Upstream};
pub use server::{serve_http, serve_listener, serve_relay_http_listener};
pub use tls::CertStore;
pub use tunnel::TunnelRegistry;
