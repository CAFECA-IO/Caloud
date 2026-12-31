//! Info: (20261219 - Luphia) Design System 靜態檔（ADR 0006）：編譯時內嵌，經 `/assets/{*path}` 提供。
use axum::extract::{Path, RawQuery};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use caloud_core::build;
use std::sync::LazyLock;

/// Info: (20261219 - Luphia) 允許提供的檔案清單；新增檔案需同步更新 docs/06-api-spec.md §4
const FILES: &[(&str, &str, &[u8])] = &[
    (
        "ds/backups.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../../../web/ds/backups.js"),
    ),
    (
        "ds/operations.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../../../web/ds/operations.js"),
    ),
    (
        "ds/tokens.css",
        "text/css; charset=utf-8",
        include_bytes!("../../../web/ds/tokens.css"),
    ),
    (
        "ds/components.css",
        "text/css; charset=utf-8",
        include_bytes!("../../../web/ds/components.css"),
    ),
    (
        "ds/theme.css",
        "text/css; charset=utf-8",
        include_bytes!("../../../web/ds/theme.css"),
    ),
    (
        "ds/ui.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../../../web/ds/ui.js"),
    ),
    // Info: (20261219 - Luphia) ADR 0030：跨裝置 QR 登入（qrcode-generator 1.4.4，MIT）
    (
        "ds/qrcode.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../../../web/ds/qrcode.js"),
    ),
    // Info: (20261219 - Luphia) 品牌標誌（docs/04 §4.1）
    ("ds/logo.svg", "image/svg+xml", include_bytes!("../../../web/ds/logo.svg")),
    // Info: (20261219 - Luphia) 小尺寸（≤ 32px）用的簡化標誌：側欄
    (
        "ds/logo-small.svg",
        "image/svg+xml",
        include_bytes!("../../../web/ds/logo-small.svg"),
    ),
    // Info: (20261219 - Luphia) MCP 用戶端與瀏覽器分頁的標誌（由 logo.svg 產生）
    ("ds/logo-512.png", "image/png", include_bytes!("../../../web/ds/logo-512.png")),
    ("ds/favicon.svg", "image/svg+xml", include_bytes!("../../../web/ds/favicon.svg")),
    ("ds/favicon.ico", "image/x-icon", include_bytes!("../../../web/ds/favicon.ico")),
];

/// Info: (20261219 - Luphia) ADR 0023：網址帶目前的 `v=<commit>` 時長期快取；其他（含 `dev`）每次重新確認
pub async fn serve(Path(path): Path<String>, RawQuery(q): RawQuery) -> Response {
    let versioned = build::released() && q.as_deref() == Some(&format!("v={}", build::COMMIT));
    let cache = if versioned {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    match FILES.iter().find(|(p, _, _)| *p == path) {
        Some((_, ct, body)) => ([(header::CONTENT_TYPE, *ct), (header::CACHE_CONTROL, cache)], *body).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Info: (20261219 - Luphia) 管理介面：資源網址加上 `?v=<commit>`，並以 meta 標示載入的版本（ADR 0023）
static INDEX: LazyLock<String> = LazyLock::new(|| {
    let mut html = include_str!("../../../web/index.html").replace(
        "<head>",
        &format!("<head>\n<meta name=\"caloud-build\" content=\"{}\">", build::COMMIT),
    );
    for (p, _, _) in FILES {
        html = html.replace(&format!("/assets/{p}\""), &format!("/assets/{p}?v={}\"", build::COMMIT));
    }
    html
});

/// Info: (20261219 - Luphia) `index.html` 每次重新確認；ETag 為 commit，相符時回 304
pub async fn index(headers: HeaderMap) -> Response {
    let etag = format!("\"{}\"", build::COMMIT);
    let fresh = build::released()
        && headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(',').any(|t| t.trim() == etag));
    let h = [(header::CACHE_CONTROL, "no-cache".to_string()), (header::ETAG, etag)];
    if fresh {
        return (StatusCode::NOT_MODIFIED, h).into_response();
    }
    (h, Html(INDEX.as_str())).into_response()
}

/// Info: (20261219 - Luphia) `GET /api/version`（不需登入，FR-OPS-15）
pub async fn version() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "version": build::VERSION, "commit": build::COMMIT, "built_at": build::BUILT_AT }))
}

/// Info: (20261219 - Luphia) Runner 安裝腳本（ADR 0018 補充、ADR 0051），與控制面同一版本
pub const RUNNER_SETUP: &str = include_str!("../../../scripts/runner-setup.sh");

/// Info: (20261219 - Luphia) `GET /runner-setup.sh`（不需登入，ADR 0018 補充）
pub async fn runner_setup() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/x-shellscript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        RUNNER_SETUP,
    )
        .into_response()
}

/// Info: (20261219 - Luphia) `GET /runner/caloud-agent`（不需登入，ADR 0018 補充）：與控制面同一版本的 agent 執行檔；
/// Info: (20261219 - Luphia) `X-Caloud-Agent-Sha256` 供安裝腳本核對
pub async fn runner_agent(axum::extract::State(s): axum::extract::State<crate::AppState>) -> Response {
    let Some(path) = crate::service::upgrade::agent_binary(&s) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let sum = hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes));
            (
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                    (header::CACHE_CONTROL, "no-cache".to_string()),
                    (header::HeaderName::from_static("x-caloud-agent-sha256"), sum),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "此控制面沒有附帶 caloud-agent 執行檔").into_response(),
    }
}

/// Info: (20261219 - Luphia) 元件總覽頁（Design System 參考，FR-UI-12）
pub async fn styleguide() -> Html<&'static str> {
    Html(include_str!("../../../web/styleguide.html"))
}

/// Info: (20261219 - Luphia) `GET /favicon.ico`：網域圖示（瀏覽器、MCP 用戶端）
pub async fn favicon() -> Response {
    let body: &'static [u8] = include_bytes!("../../../web/ds/favicon.ico");
    (
        [
            (header::CONTENT_TYPE, "image/x-icon"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261225 - Luphia) FR-UI-04 網頁、分頁與 MCP 使用同源向量，ICO 保留三個獨立尺寸。
    #[test]
    fn brand_assets_match_sources() {
        for (name, source) in [
            ("ds/logo.svg", include_str!("../../../docs/images/brand/caloud-mark.svg")),
            (
                "ds/logo-small.svg",
                include_str!("../../../docs/images/brand/caloud-favicon-32.svg"),
            ),
            ("ds/favicon.svg", include_str!("../../../docs/images/brand/caloud-favicon-16.svg")),
        ] {
            let (_, mime, bytes) = FILES.iter().find(|(path, _, _)| *path == name).unwrap();
            assert_eq!(*mime, "image/svg+xml");
            assert_eq!(*bytes, source.as_bytes());
            assert!(source.contains("prefers-color-scheme:dark") && source.contains("prefers-color-scheme:light"));
            assert!(INDEX.contains(name));
        }
        let ico = include_bytes!("../../../web/ds/favicon.ico");
        assert_eq!(&ico[..6], &[0, 0, 1, 0, 3, 0]);
        for (entry, size) in ico[6..54].as_chunks::<16>().0.iter().zip([16, 32, 48]) {
            assert_eq!(&entry[..2], &[size, size]);
        }
    }

    // Info: (20261219 - Luphia) ADR 0023：index 的資源都帶版本，並標示載入的版本
    #[test]
    fn index_references_are_versioned() {
        let v = format!("?v={}", build::COMMIT);
        assert!(INDEX.contains(&format!("<meta name=\"caloud-build\" content=\"{}\">", build::COMMIT)));
        for part in INDEX.split("/assets/").skip(1) {
            let path = part.split('"').next().unwrap();
            assert!(path.ends_with(&v), "unversioned asset {path}");
        }
    }

    // Info: (20261219 - Luphia) FR-UI-04：每個 Design System 檔案都有內容，且 index.html 引用的資源都在清單中
    #[test]
    fn index_assets_are_embedded() {
        let html = include_str!("../../../web/index.html");
        for part in html.split("/assets/").skip(1) {
            let path = part.split('"').next().unwrap();
            assert!(FILES.iter().any(|(p, _, b)| *p == path && !b.is_empty()), "missing asset {path}");
        }
    }
}
