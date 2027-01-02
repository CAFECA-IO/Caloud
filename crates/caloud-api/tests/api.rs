//! Info: (20261219 - Luphia) API 整合測試（M1-14）：啟動真實 router，外部依賴以替身取代（docs/08-coding-standards.md §2）。
//!
//! Info: (20261219 - Luphia) - 模擬 CAFECA 錢包：`/.well-known/cafeca-configuration`、JSON-RPC `eth_call`、`/api/profile`
//! Info: (20261219 - Luphia) - 模擬 DoH：`/dns-query`，TXT 紀錄由測試設定
//! Info: (20261219 - Luphia) - 模擬 docker：`CALOUD_DOCKER_BIN` 指向替身腳本，記錄參數並可指定失敗
//!
//! Info: (20261219 - Luphia) 替身 RPC 只在「簽章 == 正確的 EIP-712 SignIn 雜湊」時回傳 ERC-1271 magic，
//! Info: (20261219 - Luphia) 因此能驗證後端算出的雜湊與送出的參數都正確。
#![forbid(unsafe_code)]

use alloy_primitives::{Address, Bytes};
use alloy_sol_types::{sol, SolCall};
use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use caloud_api::AppState;
use caloud_auth::{CafecaVerifier, SignInMessage};
use caloud_core::config::Config;
use caloud_orchestrator::ComposeRunner;
use caloud_proxy::RouteTable;
use reqwest::StatusCode;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

sol! {
    function isValidSignature(bytes32 hash, bytes signature) external view returns (bytes4);
}

const CHAIN_ID: u64 = 8018;

/// Info: (20261219 - Luphia) 竄改錢包回應的函式（測試失敗情境用）
type Tamper = Box<dyn FnOnce(&mut SignInMessage, &mut u64) + Send>;

// Info: (20261219 - Luphia) ───────────────────────── 替身：CAFECA 錢包 + DoH ─────────────────────────

#[derive(Clone, Default)]
struct MockState {
    base: Arc<Mutex<String>>,
    txt: Arc<Mutex<HashMap<String, String>>>,
    /// Info: (20261219 - Luphia) DoH 的 A 紀錄：主機名稱 → 位址（每行一個）
    a: Arc<Mutex<HashMap<String, String>>>,
    /// Info: (20261219 - Luphia) 替身 Cloudflare 的 A／AAAA 記錄：(類型, 名稱, 內容)
    records: Arc<Mutex<Vec<(String, String, String)>>>,
    /// Info: (20261219 - Luphia) 替身 Cloudflare 刪除記錄時回報失敗
    cf_delete_fails: Arc<Mutex<bool>>,
    /// Info: (20261219 - Luphia) 替身 GitHub 收到的 Checks 與留言呼叫：(方法, 路徑, 內容)
    gh: Arc<Mutex<Vec<(String, String, Value)>>>,
    // Info: (20261231 - Luphia) FR-GH-03 Hold the first PR check response until the verification is finished.
    check_gate: Arc<Mutex<Option<Arc<tokio::sync::Notify>>>>,
    /// Info: (20261219 - Luphia) 替身 GitHub 收到的 Deployments 呼叫（ADR 0023）：(路徑, 內容)
    deploys: Arc<Mutex<Vec<(String, Value)>>>,
}

async fn spawn_mock() -> (String, MockState) {
    let st = MockState::default();
    let app = Router::new()
        .route(
            "/.well-known/cafeca-configuration",
            get(|State(s): State<MockState>| async move {
                let base = s.base.lock().unwrap().clone();
                Json(json!({ "issuer": base, "chain": { "id": CHAIN_ID, "rpc": format!("{base}/rpc") }, "contracts": null }))
            }),
        )
        .route(
            "/rpc",
            post(|Json(req): Json<Value>| async move {
                let data = req["params"][0]["data"].as_str().unwrap_or_default();
                let bytes = hex::decode(data.trim_start_matches("0x")).unwrap_or_default();
                let ok = isValidSignatureCall::abi_decode(&bytes)
                    .map(|c| c.signature.as_ref() == c.hash.as_slice())
                    .unwrap_or(false);
                let result = if ok {
                    format!("0x1626ba7e{}", "0".repeat(56))
                } else {
                    format!("0xffffffff{}", "0".repeat(56))
                };
                Json(json!({ "jsonrpc": "2.0", "id": req["id"], "result": result }))
            }),
        )
        // Info: (20261219 - Luphia) M7-36：故障的 RPC（HTTP 500、空內容）與節點錯誤
        .route("/rpc-500", post(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }))
        .route(
            "/rpc-err",
            post(|| async { Json(json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32603, "message": "internal error" } })) }),
        )
        .route(
            "/api/profile",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let a = q.get("q").cloned().unwrap_or_default();
                Json(json!({ "handle": format!("user_{}", &a[a.len() - 4..]) }))
            }),
        )
        // Info: (20261219 - Luphia) 替身 Cloudflare API（ADR 0016）：權杖 cf-good 看得到 caloud.tw
        .route(
            "/cf/zones",
            get(|h: axum::http::HeaderMap, Query(q): Query<HashMap<String, String>>| async move {
                let auth = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default();
                if auth != "Bearer cf-good" {
                    return Json(json!({ "success": false, "errors": [{ "code": 1000, "message": "Invalid API Token" }] }));
                }
                let result = if q.get("name").map(String::as_str) == Some("caloud.tw") {
                    json!([{ "id": "zone-caloud", "name": "caloud.tw" }])
                } else {
                    json!([])
                };
                Json(json!({ "success": true, "errors": [], "result": result }))
            }),
        )
        // Info: (20261219 - Luphia) 替身 GitHub（ADR 0017）：App 5826601、安裝 42 屬於使用者 octo
        .route(
            "/gh/app",
            get(|h: axum::http::HeaderMap| async move {
                let auth = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default();
                if auth.starts_with("Bearer ") && auth.matches('.').count() == 2 {
                    (StatusCode::OK, Json(json!({ "id": 5826601, "slug": "caloud-test" })))
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({ "message": "A JSON web token could not be decoded" })))
                }
            }),
        )
        .route(
            "/ghweb/login/oauth/access_token",
            post(|axum::extract::Form(f): axum::extract::Form<HashMap<String, String>>| async move {
                // Info: (20261219 - Luphia) ADR 0027：good-code-b／good-code-c 是組織的其他成員
                let tok = match f.get("code").map(String::as_str) {
                    Some("good-code") => Some("user-tok"),
                    Some("good-code-b") => Some("user-tok-b"),
                    Some("good-code-c") => Some("user-tok-c"),
                    _ => None,
                };
                if let (Some(tok), Some("cs-secret")) = (tok, f.get("client_secret").map(String::as_str)) {
                    Json(json!({ "access_token": tok, "token_type": "bearer" }))
                } else {
                    Json(json!({ "error": "bad_verification_code", "error_description": "The code passed is incorrect or expired." }))
                }
            }),
        )
        .route(
            "/gh/user/installations",
            get(|h: axum::http::HeaderMap| async move {
                let auth = h.get("authorization").unwrap().to_str().unwrap().to_string();
                assert!(auth.starts_with("Bearer user-tok"));
                if auth == "Bearer user-tok-c" {
                    return Json(json!({ "total_count": 0, "installations": [] }));
                }
                Json(json!({ "total_count": 1, "installations": [ { "id": 42, "account": { "login": "CAFECA-IO", "type": "Organization" } } ] }))
            }),
        )
        .route(
            "/gh/user",
            get(|h: axum::http::HeaderMap| async move {
                let auth = h.get("authorization").unwrap().to_str().unwrap().to_string();
                Json(json!({ "login": if auth.ends_with("-b") { "bob" } else { "alice" } }))
            }),
        )
        // Info: (20261219 - Luphia) ADR 0027：使用者在安裝中可存取的儲存庫
        .route(
            "/gh/user/installations/{id}/repositories",
            get(|h: axum::http::HeaderMap| async move {
                let auth = h.get("authorization").unwrap().to_str().unwrap().to_string();
                if auth == "Bearer user-tok-b" {
                    Json(json!({ "total_count": 1, "repositories": [ { "full_name": "CAFECA-IO/docs" } ] }))
                } else {
                    Json(json!({ "total_count": 2, "repositories": [ { "full_name": "CAFECA-IO/secret-app" }, { "full_name": "CAFECA-IO/docs" } ] }))
                }
            }),
        )
        .route(
            "/gh/app/installations/{id}/access_tokens",
            post(|axum::extract::Path(id): axum::extract::Path<i64>| async move {
                Json(json!({ "token": format!("inst-tok-{id}"), "expires_at": "2099-01-01T00:00:00Z" }))
            }),
        )
        .route(
            "/gh/installation/repositories",
            get(|h: axum::http::HeaderMap| async move {
                assert_eq!(h.get("authorization").unwrap(), "Bearer inst-tok-42");
                Json(json!({ "total_count": 2, "repositories": [
                    { "full_name": "CAFECA-IO/secret-app", "private": true, "default_branch": "main", "description": " 內部工具 ", "pushed_at": "2026-12-01T08:00:00Z" },
                    { "full_name": "CAFECA-IO/docs", "private": false, "default_branch": "trunk" } ] }))
            }),
        )
        // Info: (20261219 - Luphia) Checks 與 PR 留言（ADR 0021）
        .route(
            "/gh/repos/{o}/{r}/check-runs",
            post(|State(s): State<MockState>, uri: axum::http::Uri, Json(b): Json<Value>| async move {
                s.gh.lock().unwrap().push(("POST".into(), uri.path().into(), b));
                let gate = s.check_gate.lock().unwrap().take();
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                Json(json!({ "id": 7001 }))
            }),
        )
        .route(
            "/gh/repos/{o}/{r}/check-runs/{id}",
            axum::routing::patch(|State(s): State<MockState>, uri: axum::http::Uri, Json(b): Json<Value>| async move {
                s.gh.lock().unwrap().push(("PATCH".into(), uri.path().into(), b));
                Json(json!({ "id": 7001 }))
            }),
        )
        .route(
            "/gh/repos/{o}/{r}/issues/{n}/comments",
            post(|State(s): State<MockState>, uri: axum::http::Uri, Json(b): Json<Value>| async move {
                s.gh.lock().unwrap().push(("POST".into(), uri.path().into(), b));
                Json(json!({ "id": 9001 }))
            }),
        )
        .route(
            "/gh/repos/{o}/{r}/issues/comments/{id}",
            axum::routing::patch(|State(s): State<MockState>, uri: axum::http::Uri, Json(b): Json<Value>| async move {
                s.gh.lock().unwrap().push(("PATCH".into(), uri.path().into(), b));
                Json(json!({ "id": 9001 }))
            }),
        )
        // Info: (20261219 - Luphia) Deployments（ADR 0023）
        .route(
            "/gh/repos/{o}/{r}/deployments",
            post(|State(s): State<MockState>, uri: axum::http::Uri, Json(b): Json<Value>| async move {
                s.deploys.lock().unwrap().push((uri.path().into(), b));
                (StatusCode::CREATED, Json(json!({ "id": 5001 })))
            }),
        )
        .route(
            "/gh/repos/{o}/{r}/deployments/{id}/statuses",
            post(|State(s): State<MockState>, uri: axum::http::Uri, Json(b): Json<Value>| async move {
                s.deploys.lock().unwrap().push((uri.path().into(), b));
                (StatusCode::CREATED, Json(json!({ "id": 1 })))
            }),
        )
        // Info: (20261219 - Luphia) TXT 寫入替身 DoH（同名多筆以換行分隔）
        .route(
            "/cf/zones/{zone}/dns_records",
            post(|State(s): State<MockState>, Json(b): Json<Value>| async move {
                let name = b["name"].as_str().unwrap_or_default().to_string();
                let value = b["content"].as_str().unwrap_or_default().to_string();
                let kind = b["type"].as_str().unwrap_or_default().to_string();
                if kind != "TXT" {
                    assert_eq!(b["proxied"], false, "專屬 IP 的記錄不經代理");
                    s.records.lock().unwrap().push((kind, name.clone(), value.clone()));
                    return Json(json!({ "success": true, "result": { "id": format!("{name}|{value}") } }));
                }
                let mut txt = s.txt.lock().unwrap();
                let e = txt.entry(name.clone()).or_default();
                if !e.is_empty() {
                    e.push('\n');
                }
                e.push_str(&value);
                Json(json!({ "success": true, "result": { "id": format!("{name}|{value}") } }))
            })
            .get(|State(s): State<MockState>, Query(q): Query<HashMap<String, String>>| async move {
                let want = |k: &str| q.get(k).cloned().unwrap_or_default();
                let result: Vec<Value> = s
                    .records
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(t, n, c)| *t == want("type") && *n == want("name") && *c == want("content"))
                    .map(|(_, n, c)| json!({ "id": format!("{n}|{c}") }))
                    .collect();
                Json(json!({ "success": true, "errors": [], "result": result }))
            }),
        )
        .route(
            "/cf/zones/{zone}/dns_records/{id}",
            axum::routing::delete(
                |State(s): State<MockState>, axum::extract::Path((_, id)): axum::extract::Path<(String, String)>| async move {
                    let (name, value) = id.split_once('|').unwrap_or_default();
                    if *s.cf_delete_fails.lock().unwrap() {
                        return Json(json!({ "success": false, "errors": [{ "code": 7003, "message": "Could not route" }] }));
                    }
                    s.records.lock().unwrap().retain(|(_, n, c)| !(n == name && c == value));
                    let mut txt = s.txt.lock().unwrap();
                    if let Some(e) = txt.get_mut(name) {
                        *e = e.lines().filter(|l| *l != value).collect::<Vec<_>>().join("\n");
                    }
                    Json(json!({ "success": true, "result": { "id": id } }))
                },
            ),
        )
        .route(
            "/dns-query",
            get(|State(s): State<MockState>, Query(q): Query<HashMap<String, String>>| async move {
                let name = q.get("name").cloned().unwrap_or_default();
                let kind = q.get("type").cloned().unwrap_or_default();
                if kind == "A" || kind == "AAAA" {
                    let answer: Vec<Value> = match kind.as_str() {
                        "A" => {
                            // Info: (20261219 - Luphia) 萬用字元紀錄：`*.<上層>` 涵蓋沒有自己紀錄的名稱
                            let a = s.a.lock().unwrap();
                            a.get(&name)
                                .or_else(|| name.split_once('.').and_then(|(_, rest)| a.get(&format!("*.{rest}"))))
                                .map(|v| v.lines().map(|ip| json!({ "name": name, "type": 1, "data": ip })).collect())
                                .unwrap_or_default()
                        }
                        _ => Vec::new(),
                    };
                    return Json(json!({ "Status": 0, "Answer": answer }));
                }
                let answer: Vec<Value> = s
                    .txt
                    .lock()
                    .unwrap()
                    .get(&name)
                    .map(|v| {
                        v.lines()
                            .map(|v| json!({ "name": name, "type": 16, "data": format!("\"{v}\"") }))
                            .collect()
                    })
                    .unwrap_or_default();
                Json(json!({ "Status": 0, "Answer": answer }))
            }),
        )
        .with_state(st.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    *st.base.lock().unwrap() = base.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, st)
}

// Info: (20261219 - Luphia) ───────────────────────── 測試環境 ─────────────────────────

struct Env {
    base: String,
    origin: String,
    mock: MockState,
    routes: RouteTable,
    db: caloud_core::db::Db,
    dir: PathBuf,
    http: reqwest::Client,
    tunnels: caloud_proxy::TunnelRegistry,
    state: AppState,
}

impl Env {
    async fn new() -> Self {
        Self::with_master_key(true).await
    }

    async fn with_master_key(master_key: bool) -> Self {
        let (mock_base, mock) = spawn_mock().await;
        let dir = std::env::temp_dir().join(format!("caloud-it-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // Info: (20261219 - Luphia) 替身 docker：記錄每次呼叫；存在 fail 檔時以錯誤結束；ps 回傳一個容器
        let docker = dir.join("fake-docker.sh");
        std::fs::write(
            &docker,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\nif [ -f '{fail}' ]; then echo 'image pull failed: not found' >&2; exit 1; fi\n\
                 HV='{hostvols}'; vol=''; prev=''\nfor a in \"$@\"; do [ \"$prev\" = '-v' ] && [ -z \"$vol\" ] && vol=\"${{a%%:*}}\"; prev=\"$a\"; done\nlast=$(eval echo \\${{$#}})\n\
                 case \"$*\" in 'volume inspect --format'*) [ -f \"$HV/$last\" ] || exit 1; echo \"${{last%%_*}}\"; exit 0;; \
                 *'du -sb /data | cut'*) echo $(($(wc -c < \"$HV/$vol\"))); echo 1; exit 0;; \
                 *'mkdir -p /e'*) exit 0;; \
                 *'tar --create'*) cat \"$HV/$vol\"; exit 0;; \
                 *'cd /data'*) [ -s \"$HV/$vol\" ] && echo \"f 644 0:0 $(($(wc -c < \"$HV/$vol\"))) 0 ./data\"; sha256sum < \"$HV/$vol\"; exit 0;; esac\n\
                 case \"$*\" in 'ps -a --filter'*) while [ -f '{log}.hold' ]; do sleep 0.02; done;; 'ps -a -q --no-trunc --filter'*) echo cid-web; echo cid-worker;; \
                 'image inspect --format'*) [ -f '{log}.artifacts' ] && echo sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa;; 'stats --no-stream'*) printf 'cid-web\\t32.50%%\\t24.20%%\\n';; 'inspect --format'*) printf 'cid-web\\tweb\\t/caloud-env-x-web-1\\trunning\\t0\\t0\\tfalse\\t2026-12-18T06:00:00Z\\t\\ncid-worker\\tworker\\t/caloud-env-x-worker-1\\trestarting\\t3\\t137\\ttrue\\t2026-12-18T06:02:06Z\\t\\n';; \
                 'logs --timestamps'*) case \"$*\" in *cid-web) echo '2026-12-18T06:02:01.004Z GET / 200'; echo '2026-12-18T06:02:03Z warn: slow' >&2;; *) echo '2026-12-18T06:02:02Z Task received';; esac;; \
                 *' run --rm -T '*) echo \"RUNENV S=${{SESSION_SECRET:-}}\" >> '{log}'; [ -f '{rfail}' ] && {{ echo 'migration failed' >&2; exit 1; }};; *' ps '*) echo '{{\"Service\":\"web\",\"Name\":\"caloud-x-web-1\",\"Image\":\"caloud-env/x/web:98b705d01234\",\"State\":\"running\",\"Health\":\"\"}}';; \
                 *' logs '*) echo 'web-1 | ready';; *caloud-test-*) [ -f '{slow}' ] && sleep 5;; *' up '*) [ -f '{hang}' ] && sleep 30; echo \"UPENV P=$3 S=${{SESSION_SECRET:-}} D=${{CALOUD_DB_PASSWORD:-}}\" >> '{log}'; echo \"PLATFORM C=${{CALOUD_COMMIT:-}} E=${{CALOUD_ENV:-}}\" >> '{log}';; esac\nexit 0\n",
                log = dir.join("docker.log").display(),
                fail = dir.join("docker.fail").display(),
                slow = dir.join("docker.slow").display(),
                hang = dir.join("docker.hang").display(),
                rfail = dir.join("release.fail").display(),
                hostvols = dir.join("hostvols").display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        // Info: (20261219 - Luphia) 替身 git：checkout 時把 gitrepo/ 的內容複製到工作目錄；網址含 missing 時失敗
        let git = dir.join("fake-git.sh");
        std::fs::write(
            &git,
            format!(
                "#!/bin/sh\necho \"$* [auth=${{GIT_CONFIG_VALUE_0:-none}}]\" >> '{log}'\nsrc=$2\ncase \"$*\" in *missing*) echo 'repository not found' >&2; exit 128;; *' checkout '*) cp -R '{repo}/.' \"$src\";; \
                 *' rev-parse '*) cat '{head}' 2>/dev/null || echo 98b705d0123456789abcdef0123456789abcdef0;; *' ls-remote '*) printf 'ref: refs/heads/main\\tHEAD\\n';; esac\nexit 0\n",
                log = dir.join("git.log").display(),
                repo = dir.join("gitrepo").display(),
                head = dir.join("git.head").display()
            ),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("gitrepo")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");
        let cfg = Config {
            public_origin: origin.clone(),
            api_listen: addr.to_string(),
            // Info: (20261219 - Luphia) 測試只啟動 API router；代理埠用正式值，讓保留連接埠（FR-APP-16）與正式環境一致
            http_listen: "0.0.0.0:80".into(),
            https_listen: "0.0.0.0:443".into(),
            cafeca_wallet: mock_base.clone(),
            cafeca_rpc: None,
            cafeca_rpc_fallbacks: vec![],
            data_dir: dir.join("data"),
            // Info: (20261219 - Luphia) Pebble 測試（acme_issues_certificates_with_pebble）時才設定
            acme_email: std::env::var("PEBBLE_DIRECTORY").ok().map(|_| "ops@caloud.test".into()),
            acme_staging: true,
            acme_directory: std::env::var("PEBBLE_DIRECTORY").ok(),
            acme_ca_file: std::env::var("PEBBLE_CA").ok().map(PathBuf::from),
            edge_network: "caloud-edge-test".into(),
            default_role: "pending".into(),
            docker_bin: docker.display().to_string(),
            helper_image: Some("helper@sha256:test".into()),
            doh_url: format!("{mock_base}/dns-query"),
            relay_http_addr: None,
            relay_tls_addr: None,
            relay_tcp_addr: None,
            git_bin: git.display().to_string(),
            cloudflare_api: format!("{mock_base}/cf"),
            github_api: format!("{mock_base}/gh"),
            github_web: format!("{mock_base}/ghweb"),
            // Info: (20261219 - Luphia) 測試的服務 IP 不存在；健康檢查另以單元測試驗證
            deploy_health_secs: 0,
            app_deploy_timeout_secs: 1800,
            staging_idle_secs: 7200,
            agent_binary: Some(dir.join("caloud-agent")),
        };
        let db = caloud_core::db::connect(&cfg.data_dir).await.unwrap();
        let routes = RouteTable::default();
        let tunnels = caloud_proxy::TunnelRegistry::default();
        let state = AppState {
            verifier: Arc::new(CafecaVerifier::new(cfg.cafeca_wallet.clone(), None)),
            runner: ComposeRunner::new(
                cfg.data_dir.join("apps"),
                cfg.edge_network.clone(),
                cfg.docker_bin.clone(),
                cfg.git_bin.clone(),
            ),
            routes: routes.clone(),
            db: db.clone(),
            http: reqwest::Client::new(),
            cfg: Arc::new(cfg),
            agents: Default::default(),
            tunnels: tunnels.clone(),
            certs: Default::default(),
            master_key: master_key.then(|| Arc::new(caloud_core::secret::MasterKey::from_bytes(&[9u8; 32]).unwrap())),
            backup_access: caloud_api::service::backup::Access::Platform,
            backup_sts: None,
            backup_identity: None,
            backup_borg: None,
            backup_key: master_key.then(|| Arc::new(caloud_core::secret::MasterKey::from_bytes(&[8u8; 32]).unwrap())),
            github: Default::default(),
            limiter: Default::default(),
            app_deploys: Default::default(),
        };
        let app = caloud_api::router(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Env {
            base: origin.clone(),
            origin,
            mock,
            routes,
            db,
            dir,
            http: reqwest::Client::new(),
            tunnels,
            state,
        }
    }

    fn url(&self, p: &str) -> String {
        format!("{}{}", self.base, p)
    }

    /// Info: (20261219 - Luphia) 組出錢包回應；`tamper` 用來製造各種失敗情境
    async fn signin_response(&self, account: Address, tamper: impl FnOnce(&mut SignInMessage, &mut u64)) -> Value {
        let nonce: Value = self
            .http
            .post(self.url("/api/auth/nonce"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        self.sign_with(account, nonce["nonce"].as_str().unwrap(), tamper)
    }

    fn sign_with(&self, account: Address, nonce: &str, tamper: impl FnOnce(&mut SignInMessage, &mut u64)) -> Value {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut msg = SignInMessage {
            domain: self.origin.clone(),
            uri: format!("{}/", self.origin),
            nonce: nonce.to_string(),
            issued_at: now,
            expires_at: now + 300,
            statement: "登入 Caloud 管理介面".into(),
            claims: "handle".into(),
            channel: String::new(),
        };
        let mut chain = CHAIN_ID;
        let hash = caloud_auth::signin_hash(&msg, CHAIN_ID, account); // Info: (20261219 - Luphia) 以「正確」的內容簽署
        tamper(&mut msg, &mut chain);
        json!({ "v": 1, "type": "cafeca:auth", "account": account, "chainId": chain, "message": msg,
                "signature": Bytes::from(hash.to_vec()), "claims": {} })
    }

    /// Info: (20261219 - Luphia) 登入並回傳 session cookie
    async fn login(&self, account: Address) -> (String, Value) {
        let body = self.signin_response(account, |_, _| {}).await;
        let res = self.http.post(self.url("/api/auth/login")).json(&body).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "login failed: {:?}", res.text().await);
        let cookie = res.headers()["set-cookie"].to_str().unwrap().to_string();
        let user: Value = res.json().await.unwrap();
        (cookie.split(';').next().unwrap().to_string(), user)
    }

    async fn call(&self, method: &str, path: &str, cookie: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = self.http.request(method.parse().unwrap(), self.url(path)).header("cookie", cookie);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req.send().await.unwrap();
        let status = res.status();
        let text = res.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    fn docker_log(&self) -> String {
        std::fs::read_to_string(self.dir.join("docker.log")).unwrap_or_default()
    }

    async fn wait_app_status(&self, cookie: &str, id: &str, want: &str) -> Value {
        for _ in 0..50 {
            let (_, apps) = self.call("GET", "/api/apps", cookie, None).await;
            let app = apps.as_array().unwrap().iter().find(|a| a["id"] == id).cloned().unwrap();
            if app["status"] == want {
                return app;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("app {id} never reached {want}");
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn acct(b: u8) -> Address {
    Address::repeat_byte(b)
}

/// Info: (20261219 - Luphia) 建立 super admin 與一位已核准的 member
async fn admin_and_member(env: &Env) -> (String, String) {
    let (admin, _) = env.login(acct(0xa1)).await;
    let (member, m) = env.login(acct(0xb2)).await;
    let (st, _) = env
        .call(
            "PUT",
            &format!("/api/users/{}", m["account"].as_str().unwrap()),
            &admin,
            Some(json!({ "role": "member" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    (admin, member)
}

// Info: (20261219 - Luphia) ───────────────────────── 身分驗證 ─────────────────────────

// Info: (20261219 - Luphia) FR-AUTH-01、FR-AUTH-03、FR-AUTH-04、FR-AUTH-05、FR-AUTH-07
#[tokio::test]
async fn first_login_is_super_admin_and_session_cookie_is_hardened() {
    let env = Env::new().await;
    let body = env.signin_response(acct(0xa1), |_, _| {}).await;
    let res = env.http.post(env.url("/api/auth/login")).json(&body).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = res.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"), "{cookie}");
    let first: Value = res.json().await.unwrap();
    assert_eq!(first["role"], "super_admin");
    assert_eq!(first["account"], format!("{:#x}", acct(0xa1)));
    assert_eq!(first["handle"], "user_a1a1", "代稱需由錢包 API 查詢");

    let (_, second) = env.login(acct(0xb2)).await;
    assert_eq!(second["role"], "pending");

    // Info: (20261219 - Luphia) DB 只存 token 雜湊
    let raw = cookie.split(';').next().unwrap().split('=').nth(1).unwrap().to_string();
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE token_hash = ?")
        .bind(&raw)
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

// Info: (20261219 - Luphia) FR-AUTH-09（ADR 0030）：跨裝置 QR 登入——relay 綁定發起的瀏覽器、錢包回傳、一次性
#[tokio::test]
async fn qr_login_relays_through_wallet() {
    let env = Env::new().await;
    let wallet = env.state.verifier.wallet().trim_end_matches('/').to_string();
    let res = env.http.post(env.url("/api/auth/relay")).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let set = res.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(set.contains("HttpOnly") && set.contains("Path=/api/auth/relay"), "{set}");
    let relay = set.split(';').next().unwrap().to_string();
    let r: Value = res.json().await.unwrap();
    let id = r["id"].as_str().unwrap().to_string();
    assert!(r["short_url"].as_str().unwrap().ends_with(&format!("/api/auth/relay/{id}/go")));
    let link_url = env.url(&format!("/api/auth/relay/{id}/link"));
    let put = |cookie: Option<String>, link: String| {
        let mut q = env.http.put(link_url.clone()).json(&json!({ "link": link }));
        if let Some(c) = cookie {
            q = q.header("cookie", c);
        }
        q.send()
    };
    let good = format!("{wallet}/dl/auth?v=1&req=abc");
    assert_eq!(put(None, good.clone()).await.unwrap().status(), StatusCode::FORBIDDEN);
    assert_eq!(
        put(Some(relay.clone()), "https://evil.example/dl/auth?x".into())
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        put(Some(relay.clone()), good.clone()).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    let nofollow = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let go = nofollow.get(env.url(&format!("/api/auth/relay/{id}/go"))).send().await.unwrap();
    assert!(go.status().is_redirection(), "{}", go.status());
    assert_eq!(go.headers()["location"], good.as_str());
    let missing = nofollow.get(env.url("/api/auth/relay/nope/go")).send().await.unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let poll_url = env.url(&format!("/api/auth/relay/{id}/poll"));
    let poll = |cookie: Option<&str>| {
        let mut q = env.http.post(poll_url.clone());
        if let Some(c) = cookie {
            q = q.header("cookie", c);
        }
        q.send()
    };
    assert_eq!(poll(None).await.unwrap().status(), StatusCode::FORBIDDEN);
    let w: Value = poll(Some(&relay)).await.unwrap().json().await.unwrap();
    assert_eq!(w["status"], "waiting");

    // Info: (20261219 - Luphia) 錢包回傳：其他網站的 Origin 被擋；錢包網域可以；錯誤的 state 被忽略
    let mut body = env.sign_with(acct(0xc3), r["nonce"].as_str().unwrap(), |_, _| {});
    body["state"] = json!(id);
    let cb = |origin: &str, b: String| {
        env.http
            .post(env.url("/api/auth/relay/callback"))
            .header("origin", origin)
            .header("content-type", "text/plain")
            .body(b)
            .send()
    };
    assert_eq!(
        cb("https://evil.example", body.to_string()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let mut other = body.clone();
    other["state"] = json!("not-a-relay");
    assert_eq!(cb(&wallet, other.to_string()).await.unwrap().status(), StatusCode::NO_CONTENT);
    let w: Value = poll(Some(&relay)).await.unwrap().json().await.unwrap();
    assert_eq!(w["status"], "waiting");
    assert_eq!(cb(&wallet, body.to_string()).await.unwrap().status(), StatusCode::NO_CONTENT);

    let done = poll(Some(&relay)).await.unwrap();
    assert_eq!(done.status(), StatusCode::OK);
    let session = done
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .find(|c| c.starts_with("caloud_session="))
        .unwrap();
    let d: Value = done.json().await.unwrap();
    assert_eq!(
        (d["status"].as_str(), d["user"]["account"].as_str()),
        (Some("done"), Some(format!("{:#x}", acct(0xc3)).as_str()))
    );
    let (st, me) = env.call("GET", "/api/me", session.split(';').next().unwrap(), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(me["account"], format!("{:#x}", acct(0xc3)));
    // Info: (20261219 - Luphia) 一次性：relay 與 nonce 都不能再用
    assert_eq!(poll(Some(&relay)).await.unwrap().status(), StatusCode::NOT_FOUND);
    let again = env.http.post(env.url("/api/auth/login")).json(&body).send().await.unwrap();
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);
    let audit: String = sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'user_login' ORDER BY rowid DESC LIMIT 1")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert!(audit.contains("via=qr"), "{audit}");

    // Info: (20261219 - Luphia) 錢包拒絕 → 400
    let r2: reqwest::Response = env.http.post(env.url("/api/auth/relay")).send().await.unwrap();
    let relay2 = r2.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let id2 = r2.json::<Value>().await.unwrap()["id"].as_str().unwrap().to_string();
    cb(
        &wallet,
        json!({ "v": 1, "type": "cafeca:auth", "error": "rejected", "state": id2 }).to_string(),
    )
    .await
    .unwrap();
    let rej = env
        .http
        .post(env.url(&format!("/api/auth/relay/{id2}/poll")))
        .header("cookie", &relay2)
        .send()
        .await
        .unwrap();
    assert_eq!(rej.status(), StatusCode::BAD_REQUEST);
}

// Info: (20261219 - Luphia) FR-AUTH-01：網域、chainId、有效期、簽章任一不符都拒絕
#[tokio::test]
async fn login_rejects_tampered_responses() {
    let env = Env::new().await;
    let cases: Vec<(&str, Tamper)> = vec![
        ("網域", Box::new(|m, _| m.domain = "https://evil.example".into())),
        ("chainId", Box::new(|_, c| *c = 1)),
        ("過期", Box::new(|m, _| m.expires_at = 1)),
        ("簽章", Box::new(|m, _| m.statement = "被竄改".into())),
    ];
    for (name, tamper) in cases {
        let body = env.signin_response(acct(0xa1), tamper).await;
        let res = env.http.post(env.url("/api/auth/login")).json(&body).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "case {name}");
    }
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(&env.db).await.unwrap();
    assert_eq!(n, 0, "失敗的登入不可建立使用者");
}

// Info: (20261219 - Luphia) FR-AUTH-02：nonce 只能用一次
#[tokio::test]
async fn nonce_is_single_use() {
    let env = Env::new().await;
    let body = env.signin_response(acct(0xa1), |_, _| {}).await;
    let first = env.http.post(env.url("/api/auth/login")).json(&body).send().await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let replay = env.http.post(env.url("/api/auth/login")).json(&body).send().await.unwrap();
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
}

// Info: (20261219 - Luphia) FR-AUTH-06
#[tokio::test]
async fn logout_invalidates_session() {
    let env = Env::new().await;
    let (cookie, _) = env.login(acct(0xa1)).await;
    assert_eq!(env.call("GET", "/api/me", &cookie, None).await.0, StatusCode::OK);
    assert_eq!(env.call("POST", "/api/auth/logout", &cookie, None).await.0, StatusCode::OK);
    assert_eq!(env.call("GET", "/api/me", &cookie, None).await.0, StatusCode::UNAUTHORIZED);
}

// Info: (20261219 - Luphia) ───────────────────────── 使用者與權限 ─────────────────────────

// Info: (20261219 - Luphia) FR-USER-01、FR-USER-02、FR-USER-04、NFR-SEC-02
#[tokio::test]
async fn role_rules_are_enforced() {
    let env = Env::new().await;
    let (admin, a) = env.login(acct(0xa1)).await;
    let (pending, p) = env.login(acct(0xb2)).await;
    let admin_acc = a["account"].as_str().unwrap().to_string();
    let pending_acc = p["account"].as_str().unwrap().to_string();

    // Info: (20261219 - Luphia) pending 不能看使用者、不能建立資源
    assert_eq!(env.call("GET", "/api/users", &pending, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        env.call(
            "POST",
            "/api/apps",
            &pending,
            Some(json!({ "compose_yaml": "services: {web: {image: nginx}}" }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        env.call("POST", "/api/domains", &pending, Some(json!({ "hostname": "a.example.com" })))
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    // Info: (20261219 - Luphia) super admin 不可被變更、不可授予 super_admin、不可改自己
    assert_eq!(
        env.call("PUT", &format!("/api/users/{admin_acc}"), &admin, Some(json!({ "role": "member" })))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        env.call(
            "PUT",
            &format!("/api/users/{pending_acc}"),
            &admin,
            Some(json!({ "role": "super_admin" }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // Info: (20261219 - Luphia) super admin 授予 admin；admin 不能撤銷其他 admin
    let (st, u) = env
        .call(
            "PUT",
            &format!("/api/users/{pending_acc}"),
            &admin,
            Some(json!({ "role": "admin" })),
        )
        .await;
    assert_eq!((st, u["role"].as_str()), (StatusCode::OK, Some("admin")));
    let (_, c) = env.login(acct(0xc3)).await;
    let c_acc = c["account"].as_str().unwrap();
    assert_eq!(
        env.call("PUT", &format!("/api/users/{c_acc}"), &pending, Some(json!({ "role": "admin" })))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        env.call("PUT", &format!("/api/users/{c_acc}"), &pending, Some(json!({ "role": "member" })))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        env.call(
            "PUT",
            &format!("/api/users/{pending_acc}"),
            &pending,
            Some(json!({ "role": "member" }))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    let (st, list) = env.call("GET", "/api/users", &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 3);
}

// Info: (20261219 - Luphia) FR-USER-03
#[tokio::test]
async fn disabling_user_revokes_sessions() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (other, o) = env.login(acct(0xb2)).await;
    assert_eq!(env.call("GET", "/api/me", &other, None).await.0, StatusCode::OK);
    let path = format!("/api/users/{}", o["account"].as_str().unwrap());
    assert_eq!(
        env.call("PUT", &path, &admin, Some(json!({ "role": "disabled" }))).await.0,
        StatusCode::OK
    );
    assert_eq!(env.call("GET", "/api/me", &other, None).await.0, StatusCode::UNAUTHORIZED);
    // Info: (20261219 - Luphia) 停用者重新登入也被拒絕
    let body = env.signin_response(acct(0xb2), |_, _| {}).await;
    assert_eq!(
        env.http.post(env.url("/api/auth/login")).json(&body).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

// Info: (20261219 - Luphia) ───────────────────────── App ─────────────────────────

// Info: (20261219 - Luphia) FR-APP-02
#[tokio::test]
async fn unsafe_compose_is_rejected_with_reason() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (st, err) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "compose_yaml": "services:\n  web:\n    image: nginx\n    ports: ['80:80']\n" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let msg = err["error"].as_str().unwrap();
    assert!(msg.contains("`web`") && msg.contains("`ports`"), "{msg}");
    assert!(env.docker_log().is_empty(), "不合規的 compose 不可呼叫 docker");
}

// Info: (20261219 - Luphia) FR-APP-01、FR-APP-03、FR-APP-05、FR-APP-06、FR-APP-07、FR-AUD-01
#[tokio::test]
async fn app_lifecycle_runs_compose_with_isolated_project() {
    let env = Env::new().await;
    let (admin, _) = admin_and_member(&env).await;
    let yaml = "services:\n  web:\n    image: nginx:alpine\n  db:\n    image: postgres:17\n";
    let (st, app) = env
        .call("POST", "/api/apps", &admin, Some(json!({ "name": "blog", "compose_yaml": yaml })))
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let id = app["id"].as_str().unwrap().to_string();
    env.wait_app_status(&admin, &id, "running").await;

    let project = caloud_core::project_name(&id);
    let log = env.docker_log();
    assert!(log.contains(&format!("compose -p {project} --project-directory")), "{log}");
    assert!(log.contains("up -d --remove-orphans --wait"), "{log}");

    // Info: (20261219 - Luphia) override 讓每個 service 加入 edge 網路並設 alias（FR-APP-07）
    let ov = std::fs::read_to_string(env.dir.join("data/apps").join(&id).join("caloud.override.yml")).unwrap();
    assert!(
        ov.contains("caloud-edge-test") && ov.contains(&caloud_core::model_upstream_host(&id, "db")),
        "{ov}"
    );

    let (st, detail) = env.call("GET", &format!("/api/apps/{id}"), &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["services"], json!(["web", "db"]));
    assert_eq!(detail["containers"][0]["State"], "running");

    let (st, logs) = env.call("GET", &format!("/api/apps/{id}/logs?tail=999999"), &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(logs.as_str().unwrap().contains("ready"));
    assert!(env.docker_log().contains("--tail 5000"), "tail 上限 5000（FR-APP-06）");

    assert_eq!(
        env.call("POST", &format!("/api/apps/{id}/stop"), &admin, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        env.call("DELETE", &format!("/api/apps/{id}"), &admin, None).await.0,
        StatusCode::NO_CONTENT
    );
    let log = env.docker_log();
    assert!(
        log.contains("down --remove-orphans") && !log.contains("--volumes"),
        "刪除預設保留 volume（FR-APP-05）：{log}"
    );

    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log ORDER BY id")
        .fetch_all(&env.db)
        .await
        .unwrap();
    for a in ["user_login", "user_set_role", "app_create", "app_delete"] {
        assert!(actions.iter().any(|x| x == a), "缺少稽核 {a}：{actions:?}");
    }
}

// Info: (20261219 - Luphia) FR-APP-03：部署失敗保存錯誤訊息
#[tokio::test]
async fn failed_deploy_records_error() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    std::fs::write(env.dir.join("docker.fail"), "").unwrap();
    let (_, app) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "compose_yaml": "services: {web: {image: nope}}" })),
        )
        .await;
    let app = env.wait_app_status(&admin, app["id"].as_str().unwrap(), "failed").await;
    assert!(app["last_error"].as_str().unwrap().contains("image pull failed"), "{app}");
}

// Info: (20261219 - Luphia) FR-APP-09：部署中 Caloud 重新啟動，啟動時把留在 deploying 的 App 改為 failed；其他狀態不變
#[tokio::test]
async fn interrupted_deploy_is_failed_on_startup() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let mut ids = vec![];
    for name in ["stuck", "fine"] {
        let (_, app) = env
            .call(
                "POST",
                "/api/apps",
                &admin,
                Some(json!({ "name": name, "compose_yaml": "services: {web: {image: nginx:alpine}}" })),
            )
            .await;
        let id = app["id"].as_str().unwrap().to_string();
        env.wait_app_status(&admin, &id, "running").await;
        ids.push(id);
    }
    // Info: (20261219 - Luphia) 沒有中斷的部署時不改任何資料
    assert_eq!(caloud_api::service::fail_interrupted_deploys(&env.db).await.unwrap(), 0);

    // Info: (20261219 - Luphia) 模擬部署到一半程序結束：狀態停在 deploying，沒有背景任務會寫回結果
    sqlx::query("UPDATE apps SET status = 'deploying', last_error = NULL, updated_at = 1 WHERE id = ?")
        .bind(&ids[0])
        .execute(&env.db)
        .await
        .unwrap();
    assert_eq!(caloud_api::service::fail_interrupted_deploys(&env.db).await.unwrap(), 1);

    let stuck = env.wait_app_status(&admin, &ids[0], "failed").await;
    assert_eq!(stuck["last_error"], caloud_api::service::DEPLOY_INTERRUPTED, "{stuck}");
    assert!(stuck["updated_at"].as_i64().unwrap() > 1, "{stuck}");
    let fine = env.wait_app_status(&admin, &ids[1], "running").await;
    assert!(fine["last_error"].is_null(), "{fine}");

    // Info: (20261219 - Luphia) 可再部署（02 狀態機：failed → deploy）
    let (st, _) = env.call("POST", &format!("/api/apps/{}/deploy", ids[0]), &admin, None).await;
    assert!(st.is_success(), "{st}");
    let again = env.wait_app_status(&admin, &ids[0], "running").await;
    assert!(again["last_error"].is_null(), "{again}");
}

// Info: (20261219 - Luphia) FR-APP-08（ADR 0036）：部署中再部署或更新回 409；停止會中止部署，之後不會被部署任務改回 running
#[tokio::test]
async fn app_deploy_is_exclusive_and_stop_cancels() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    std::fs::write(env.dir.join("docker.hang"), "").unwrap();
    let (st, app) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "name": "slow", "compose_yaml": "services: {web: {image: nginx:alpine}}" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{app}");
    let id = app["id"].as_str().unwrap().to_string();
    env.wait_app_status(&admin, &id, "deploying").await;

    let (st, e) = env.call("POST", &format!("/api/apps/{id}/deploy"), &admin, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("正在部署"), "{e}");
    let (st, _) = env
        .call("PUT", &format!("/api/apps/{id}"), &admin, Some(json!({ "name": "renamed" })))
        .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Info: (20261219 - Luphia) 停止：中止部署任務並停止容器
    let (st, _) = env.call("POST", &format!("/api/apps/{id}/stop"), &admin, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    std::fs::remove_file(env.dir.join("docker.hang")).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stopped = env.wait_app_status(&admin, &id, "stopped").await;
    assert_eq!(stopped["name"], "slow", "{stopped}");
    assert!(!env.state.app_deploys.cancel(&id), "部署任務應已移除");

    // Info: (20261219 - Luphia) 停止後可以再部署
    let (st, _) = env.call("POST", &format!("/api/apps/{id}/deploy"), &admin, None).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    env.wait_app_status(&admin, &id, "running").await;
}

// Info: (20261219 - Luphia) FR-APP-17（ADR 0036）：部署輸出可以讀取；失敗訊息只取輸出最後幾行
#[tokio::test]
async fn app_deploy_output_is_kept() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    std::fs::write(env.dir.join("docker.fail"), "").unwrap();
    let (_, app) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "compose_yaml": "services: {web: {image: nope}}" })),
        )
        .await;
    let id = app["id"].as_str().unwrap().to_string();
    let failed = env.wait_app_status(&admin, &id, "failed").await;
    assert!(failed["last_error"].as_str().unwrap().contains("image pull failed"), "{failed}");

    let (st, out) = env.call("GET", &format!("/api/apps/{id}/logs?source=deploy"), &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    let out = out.as_str().unwrap().to_string();
    assert!(out.starts_with("▶ 開始部署\n"), "{out}");
    assert!(out.contains("image pull failed"), "{out}");
    assert!(out.trim_end().ends_with("▶ 部署失敗"), "{out}");
    let (st, _) = env.call("GET", &format!("/api/apps/{id}/logs?source=nope"), &admin, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Info: (20261219 - Luphia) 重新部署會覆寫部署輸出
    std::fs::remove_file(env.dir.join("docker.fail")).unwrap();
    let (st, _) = env.call("POST", &format!("/api/apps/{id}/deploy"), &admin, None).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    env.wait_app_status(&admin, &id, "running").await;
    let (_, out) = env
        .call("GET", &format!("/api/apps/{id}/logs?source=deploy&tail=1"), &admin, None)
        .await;
    assert_eq!(out.as_str().unwrap().trim(), "▶ 部署完成");
    let (_, out) = env.call("GET", &format!("/api/apps/{id}/logs?source=deploy"), &admin, None).await;
    assert!(!out.as_str().unwrap().contains("image pull failed"), "{out}");

    // Info: (20261219 - Luphia) FR-APP-19：系統服務的容器與結構化 log
    let (st, lg) = env
        .call("GET", &format!("/api/apps/{id}/container-logs?service=worker"), &admin, None)
        .await;
    assert_eq!(st, StatusCode::OK, "{lg}");
    assert_eq!(lg["containers"].as_array().unwrap().len(), 2);
    assert_eq!(lg["lines"][0]["line"], "Task received", "{lg}");
    assert!(env
        .docker_log()
        .contains(&format!("label=com.docker.compose.project={}", caloud_core::project_name(&id))));
    let (st, _) = env
        .call("GET", &format!("/api/apps/{id}/container-logs?service=../x"), &admin, None)
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

// Info: (20261219 - Luphia) ADR 0036：控制面重新啟動後，停在健康檢查的專案環境重新開始檢查
#[tokio::test]
async fn health_checks_resume_on_startup() {
    let env = Env::new().await;
    env.login(acct(0xa1)).await;
    let account = format!("{:#x}", acct(0xa1));
    sqlx::query(
        "INSERT INTO nodes (id, name, specs, alloc_cpu, alloc_mem, token_hash, last_seen, created_at) VALUES ('n-resume', 'n', '{}', 1000, 1000, 'h-resume', 0, 0)",
    )
    .execute(&env.db)
    .await
    .unwrap();
    for (sub, stage, status, ip) in [
        ("resumeok", "health", "deploying", Some("10.240.9.10")),
        ("resumebg", "health", "running", Some("10.240.9.11")),
        ("resumenoip", "health", "deploying", None),
        ("resumebuild", "build", "deploying", Some("10.240.9.12")),
    ] {
        sqlx::query("INSERT INTO projects (id, owner, name, repo_url, status, created_at, updated_at) VALUES (?, ?, 'x', 'https://x/y', 'ready', 0, 0)")
            .bind(format!("p-{sub}"))
            .bind(&account)
            .execute(&env.db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO environments (subdomain, hostname, kind, node, subnet_index, compose, public_service, public_port, public_ip, cpu_millis, memory_bytes, \
             status, created_by, created_at, updated_at, project, commit_sha, stage) \
             VALUES (?, ?, 'production', 'n-resume', (SELECT COUNT(*) FROM environments), '{}', 'web', 80, ?, 100, 100, ?, ?, 0, 0, ?, 'abc', ?)",
        )
        .bind(sub)
        .bind(format!("{sub}.caloud.tw"))
        .bind(ip)
        .bind(status)
        .bind(&account)
        .bind(format!("p-{sub}"))
        .bind(stage)
        .execute(&env.db)
        .await
        .unwrap();
    }
    // Info: (20261231 - Luphia) FR-ENV-25 Resume probes against the candidate without withdrawing the published target.
    sqlx::query(
        "UPDATE environments SET switch_id='resume-1', candidate_ip='10.240.9.133', candidate_services='[]' WHERE subdomain='resumebg'",
    )
    .execute(&env.db)
    .await
    .unwrap();
    env.routes.reload(&env.db).await.unwrap();
    assert_eq!(env.routes.lookup("resumebg.caloud.tw").as_deref(), Some("http://10.240.9.11:80"));
    assert_eq!(caloud_api::service::deploy::resume_health_checks(&env.state).await.unwrap(), 2);

    // Info: (20261219 - Luphia) 測試的健康檢查等待為 0：直接通過
    let mut rows: Vec<(String, String, String)> = vec![];
    for _ in 0..50 {
        rows = sqlx::query_as("SELECT subdomain, status, stage FROM environments ORDER BY subdomain")
            .fetch_all(&env.db)
            .await
            .unwrap();
        if rows.iter().filter(|r| r.2 == "done").count() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let get = |s: &str| rows.iter().find(|r| r.0 == s).map(|r| (r.1.as_str(), r.2.as_str())).unwrap();
    assert_eq!(get("resumeok"), ("running", "done"), "{rows:?}");
    assert_eq!(get("resumebg"), ("running", "done"), "{rows:?}");
    assert_eq!(get("resumenoip"), ("deploying", "health"), "{rows:?}");
    assert_eq!(get("resumebuild"), ("deploying", "build"), "{rows:?}");
    env.routes.reload(&env.db).await.unwrap();
    assert_eq!(env.routes.lookup("resumebg.caloud.tw").as_deref(), Some("http://10.240.9.133:80"));
    // Info: (20261231 - Luphia) FR-ENV-25 A private probe without a tunnel must fail, leaving the previous address intact.
    sqlx::query("UPDATE environments SET stage='health', switch_id='resume-2', candidate_ip='10.240.9.11', candidate_services='[]',compose='x-caloud-tpm: required
x-caloud-http: ready' WHERE subdomain='resumebg'").execute(&env.db).await.unwrap();
    assert_eq!(caloud_api::service::deploy::resume_health_checks(&env.state).await.unwrap(), 1);
    for _ in 0..100 {
        if sqlx::query_scalar::<_, bool>("SELECT error IS NOT NULL FROM environments WHERE subdomain='resumebg'")
            .fetch_one(&env.db)
            .await
            .unwrap()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(sqlx::query_scalar::<_,bool>("SELECT error IS NOT NULL AND status='running' AND switch_id IS NULL AND candidate_ip IS NULL FROM environments WHERE subdomain='resumebg'").fetch_one(&env.db).await.unwrap());
    env.routes.reload(&env.db).await.unwrap();
    assert_eq!(env.routes.lookup("resumebg.caloud.tw").as_deref(), Some("http://10.240.9.133:80"));
}

// Info: (20261219 - Luphia) NFR-SEC-02：member 不能操作他人的 App
#[tokio::test]
async fn member_cannot_touch_others_apps() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let (_, app) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "compose_yaml": "services: {web: {image: nginx}}", "deploy": false })),
        )
        .await;
    let id = app["id"].as_str().unwrap();
    for (m, p) in [
        ("GET", format!("/api/apps/{id}")),
        ("POST", format!("/api/apps/{id}/deploy")),
        ("DELETE", format!("/api/apps/{id}")),
    ] {
        assert_eq!(env.call(m, &p, &member, None).await.0, StatusCode::FORBIDDEN, "{m} {p}");
    }
    let (_, list) = env.call("GET", "/api/apps", &member, None).await;
    assert!(list.as_array().unwrap().is_empty(), "member 只看得到自己的 App");
}

// Info: (20261219 - Luphia) ADR 0033：App 與網域只給 Admin 建立與變更；member 既有的 App 可檢視、停止、刪除
#[tokio::test]
async fn apps_and_domains_are_admin_only() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let yaml = "services: {web: {image: nginx}}";
    let (st, e) = env
        .call("POST", "/api/apps", &member, Some(json!({ "compose_yaml": yaml, "deploy": false })))
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(e["error"].as_str().unwrap().contains("改用專案"), "{e}");
    let (st, _) = env
        .call("POST", "/api/domains", &member, Some(json!({ "hostname": "m.example.com" })))
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Info: (20261219 - Luphia) 自架部署的既有資料：admin 建立後把擁有者改為 member
    let (_, app) = env
        .call("POST", "/api/apps", &admin, Some(json!({ "compose_yaml": yaml, "deploy": false })))
        .await;
    let id = app["id"].as_str().unwrap().to_string();
    let (_, d) = env
        .call("POST", "/api/domains", &admin, Some(json!({ "hostname": "legacy.example.com" })))
        .await;
    assert!(d["hostname"].is_string());
    let (_, me) = env.call("GET", "/api/me", &member, None).await;
    for t in ["apps", "domains"] {
        sqlx::query(&format!("UPDATE {t} SET owner = ?"))
            .bind(me["account"].as_str().unwrap())
            .execute(&env.db)
            .await
            .unwrap();
    }
    let (st, list) = env.call("GET", "/api/apps", &member, None).await;
    assert_eq!((st, list.as_array().unwrap().len()), (StatusCode::OK, 1));
    assert_eq!(env.call("GET", &format!("/api/apps/{id}"), &member, None).await.0, StatusCode::OK);
    for (m, p, body) in [
        ("POST", format!("/api/apps/{id}/deploy"), None),
        ("PUT", format!("/api/apps/{id}"), Some(json!({ "compose_yaml": yaml }))),
        ("POST", "/api/domains/legacy.example.com/verify".to_string(), None),
        (
            "PUT",
            "/api/domains/legacy.example.com/bind".to_string(),
            Some(json!({ "app_id": id, "service": "web", "port": 80 })),
        ),
    ] {
        assert_eq!(env.call(m, &p, &member, body).await.0, StatusCode::FORBIDDEN, "{m} {p}");
    }
    assert_eq!(
        env.call("POST", &format!("/api/apps/{id}/stop"), &member, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        env.call("DELETE", "/api/domains/legacy.example.com", &member, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        env.call("DELETE", &format!("/api/apps/{id}"), &member, None).await.0,
        StatusCode::NO_CONTENT
    );
}

// Info: (20261219 - Luphia) ───────────────────────── 網域與路由 ─────────────────────────

// Info: (20261219 - Luphia) FR-DOM-01
#[tokio::test]
async fn domain_is_normalized_and_unique() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (st, d) = env
        .call("POST", "/api/domains", &admin, Some(json!({ "hostname": " Blog.Example.COM. " })))
        .await;
    assert_eq!((st, d["hostname"].as_str()), (StatusCode::CREATED, Some("blog.example.com")));
    assert_eq!(
        env.call("POST", "/api/domains", &admin, Some(json!({ "hostname": "blog.example.com" })))
            .await
            .0,
        StatusCode::CONFLICT
    );
    for bad in ["localhost", "-a.example.com", "a..example.com", "a_b.example.com"] {
        assert_eq!(
            env.call("POST", "/api/domains", &admin, Some(json!({ "hostname": bad }))).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}

// Info: (20261219 - Luphia) FR-DOM-02、FR-DOM-03、FR-DOM-04
#[tokio::test]
async fn verified_and_bound_domain_enters_route_table() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (_, app) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "compose_yaml": "services: {web: {image: nginx}}" })),
        )
        .await;
    let id = app["id"].as_str().unwrap().to_string();
    env.wait_app_status(&admin, &id, "running").await;

    let (_, d) = env
        .call("POST", "/api/domains", &admin, Some(json!({ "hostname": "blog.example.com" })))
        .await;
    let token = d["verify_token"].as_str().unwrap().to_string();

    // Info: (20261219 - Luphia) 綁定不存在的 service → 400
    let (st, _) = env
        .call(
            "PUT",
            "/api/domains/blog.example.com/bind",
            &admin,
            Some(json!({ "app_id": id, "service": "db", "port": 80 })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = env
        .call(
            "PUT",
            "/api/domains/blog.example.com/bind",
            &admin,
            Some(json!({ "app_id": id, "service": "web", "port": 80 })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(env.routes.lookup("blog.example.com").is_none(), "未驗證的網域不可進入路由表");

    // Info: (20261219 - Luphia) 沒有 TXT → 400；設定 TXT 後 → 驗證成功並立即進入路由表
    assert_eq!(
        env.call("POST", "/api/domains/blog.example.com/verify", &admin, None).await.0,
        StatusCode::BAD_REQUEST
    );
    env.mock
        .txt
        .lock()
        .unwrap()
        .insert("_caloud-challenge.blog.example.com".into(), token);
    let (st, d) = env.call("POST", "/api/domains/blog.example.com/verify", &admin, None).await;
    assert_eq!((st, &d["verified"]), (StatusCode::OK, &json!(true)));
    let upstream = format!("http://{}:80", caloud_core::model_upstream_host(&id, "web"));
    assert_eq!(env.routes.lookup("Blog.Example.com:443").as_deref(), Some(upstream.as_str()));

    // Info: (20261219 - Luphia) App 停止 → 路由移除；解除綁定亦同
    env.call("POST", &format!("/api/apps/{id}/stop"), &admin, None).await;
    assert!(env.routes.lookup("blog.example.com").is_none());
    env.call("POST", &format!("/api/apps/{id}/deploy"), &admin, None).await;
    env.wait_app_status(&admin, &id, "running").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(env.routes.lookup("blog.example.com").is_some());
    env.call("PUT", "/api/domains/blog.example.com/bind", &admin, Some(json!({ "app_id": null })))
        .await;
    assert!(env.routes.lookup("blog.example.com").is_none());
}

// Info: (20261219 - Luphia) ───────────────────────── API 權杖與 MCP（ADR 0008） ─────────────────────────

impl Env {
    /// Info: (20261219 - Luphia) 建立個人權杖，範圍為角色用得到的全部範圍（FR-MCP-09）
    async fn create_token(&self, cookie: &str, name: &str) -> String {
        let (_, me) = self.call("GET", "/api/me", cookie, None).await;
        let mut scopes = vec!["caloud:read", "caloud:deploy", "caloud:delete"];
        if matches!(me["role"].as_str(), Some("admin" | "super_admin")) {
            scopes.push("caloud:admin");
        }
        let (st, v) = self
            .call("POST", "/api/tokens", cookie, Some(json!({ "name": name, "scopes": scopes })))
            .await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        v["token"].as_str().unwrap().to_string()
    }

    async fn mcp_raw(&self, token: Option<&str>, body: &str, extra: &[(&str, &str)]) -> (StatusCode, reqwest::header::HeaderMap, Value) {
        let mut req = self
            .http
            .post(self.url("/mcp"))
            .header("content-type", "application/json")
            .body(body.to_string());
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        let res = req.send().await.unwrap();
        let (st, h) = (res.status(), res.headers().clone());
        let text = res.text().await.unwrap();
        (st, h, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn rpc(&self, token: &str, method: &str, params: Value) -> Value {
        let body = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params }).to_string();
        let (st, _, v) = self.mcp_raw(Some(token), &body, &[]).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["id"], 7);
        v
    }

    async fn tool(&self, token: &str, name: &str, args: Value) -> Value {
        self.rpc(token, "tools/call", json!({ "name": name, "arguments": args })).await["result"].clone()
    }
}

// Info: (20261219 - Luphia) FR-MCP-02：權杖只顯示一次、列表不含權杖、可撤銷；pending 不能建立
#[tokio::test]
async fn api_tokens_are_shown_once_and_revocable() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (pending, _) = env.login(acct(0xb2)).await;
    assert_eq!(
        env.call("POST", "/api/tokens", &pending, Some(json!({ "name": "x" }))).await.0,
        StatusCode::FORBIDDEN
    );
    for bad in [
        json!({ "name": "" }),
        json!({ "name": "x", "expires_in_days": 0 }),
        json!({ "name": "x", "expires_in_days": 366 }),
    ] {
        assert_eq!(
            env.call("POST", "/api/tokens", &admin, Some(bad.clone())).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }

    let token = env.create_token(&admin, "Claude Desktop").await;
    assert!(token.starts_with("cld_") && token.len() > 40);
    let (_, list) = env.call("GET", "/api/tokens", &admin, None).await;
    let row = &list[0];
    assert_eq!(row["name"], "Claude Desktop");
    assert_eq!(row["prefix"], &token[..8]);
    assert!(!list.to_string().contains(&token), "列表不可包含權杖本身");
    assert!(row["last_used_at"].is_null());

    env.rpc(&token, "ping", json!({})).await;
    let (_, list) = env.call("GET", "/api/tokens", &admin, None).await;
    assert!(list[0]["last_used_at"].is_i64(), "使用後記錄最後使用時間");

    let id = row["id"].as_str().unwrap();
    assert_eq!(
        env.call("DELETE", &format!("/api/tokens/{id}"), &pending, None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        env.call("DELETE", &format!("/api/tokens/{id}"), &admin, None).await.0,
        StatusCode::NO_CONTENT
    );
    let (st, _, _) = env.mcp_raw(Some(&token), r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#, &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "撤銷後立即失效");
}

// Info: (20261219 - Luphia) FR-MCP-01、FR-MCP-03：驗證、Origin、協定錯誤與版本協商
#[tokio::test]
async fn mcp_transport_auth_and_protocol() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let token = env.create_token(&admin, "test").await;
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

    let (st, h, _) = env.mcp_raw(None, ping, &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert!(h["www-authenticate"].to_str().unwrap().starts_with("Bearer"));
    let (st, _, _) = env.mcp_raw(None, ping, &[("cookie", &admin)]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "/mcp 不接受 cookie");
    let (st, _, _) = env.mcp_raw(Some(&token), ping, &[("origin", "https://evil.example")]).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = env.mcp_raw(Some(&token), ping, &[("origin", &env.origin)]).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        env.http.get(env.url("/mcp")).send().await.unwrap().status(),
        StatusCode::METHOD_NOT_ALLOWED
    );

    let (st, _, v) = env.mcp_raw(Some(&token), "{not json", &[]).await;
    assert_eq!((st, v["error"]["code"].as_i64()), (StatusCode::BAD_REQUEST, Some(-32700)));
    let (_, _, v) = env
        .mcp_raw(Some(&token), r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#, &[])
        .await;
    assert_eq!(v["error"]["code"], -32600);
    let (st, _, _) = env
        .mcp_raw(Some(&token), r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, &[])
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(env.rpc(&token, "resources/list", json!({})).await["error"]["code"], -32601);

    let init = env
        .rpc(
            &token,
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "caloud");
    assert_eq!(init["result"]["serverInfo"]["title"], "Caloud MCP");
    let icons = init["result"]["serverInfo"]["icons"].as_array().unwrap();
    assert!(icons
        .iter()
        .any(|i| i["src"].as_str().unwrap().ends_with("/assets/ds/logo-512.png") && i["mimeType"] == "image/png"));
    let fav = env.http.get(env.url("/favicon.ico")).send().await.unwrap();
    assert_eq!(
        (fav.status(), fav.headers()["content-type"].to_str().unwrap().to_string()),
        (StatusCode::OK, "image/x-icon".to_string())
    );
    let png = env.http.get(env.url("/assets/ds/logo-512.png")).send().await.unwrap();
    assert_eq!(png.headers()["content-type"], "image/png");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    let init = env.rpc(&token, "initialize", json!({ "protocolVersion": "1999-01-01" })).await;
    assert_eq!(init["result"]["protocolVersion"], caloud_api::MCP_PROTOCOL_VERSIONS[0]);
}

// Info: (20261219 - Luphia) FR-MCP-03、FR-MCP-04：工具清單依角色過濾；權限隨角色即時變化
#[tokio::test]
async fn mcp_tools_follow_user_role() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (member, m) = env.login(acct(0xb2)).await;
    let m_path = format!("/api/users/{}", m["account"].as_str().unwrap());
    env.call("PUT", &m_path, &admin, Some(json!({ "role": "member" }))).await;
    let admin_token = env.create_token(&admin, "admin").await;
    let member_token = env.create_token(&member, "member").await;

    let names = |v: Value| {
        v["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let admin_tools = names(env.rpc(&admin_token, "tools/list", json!({})).await);
    let member_tools = names(env.rpc(&member_token, "tools/list", json!({})).await);
    assert!(admin_tools.contains(&"set_user_role".to_string()));
    // Info: (20261219 - Luphia) ADR 0033：App 與網域工具只列給 Admin 以上
    for t in [
        "list_users",
        "create_app",
        "list_apps",
        "get_app_logs",
        "list_domains",
        "bind_domain",
    ] {
        assert!(!member_tools.contains(&t.to_string()), "{t}");
        assert!(admin_tools.contains(&t.to_string()), "{t}");
    }
    assert!(member_tools.contains(&"deploy_staging".to_string()) && member_tools.contains(&"get_project_status".to_string()));
    let init = env
        .rpc(&member_token, "initialize", json!({ "protocolVersion": "2025-06-18" }))
        .await;
    let ins = init["result"]["instructions"].as_str().unwrap();
    assert!(ins.contains("deploy_staging") && !ins.contains("create_app"), "{ins}");
    let init = env
        .rpc(&admin_token, "initialize", json!({ "protocolVersion": "2025-06-18" }))
        .await;
    assert!(init["result"]["instructions"].as_str().unwrap().contains("create_app"));
    assert_eq!(
        env.rpc(&member_token, "tools/call", json!({ "name": "list_apps", "arguments": {} }))
            .await["error"]["code"],
        -32602
    );
    assert_eq!(
        env.rpc(&member_token, "tools/call", json!({ "name": "list_users" })).await["error"]["code"],
        -32602
    );

    let who = env.tool(&member_token, "whoami", json!({})).await;
    assert_eq!(who["structuredContent"]["role"], "member");

    // Info: (20261219 - Luphia) 角色改為 pending → 權杖立即失效；改回 member → 恢復
    env.call("PUT", &m_path, &admin, Some(json!({ "role": "pending" }))).await;
    let (st, _, _) = env
        .mcp_raw(Some(&member_token), r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#, &[])
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    env.call("PUT", &m_path, &admin, Some(json!({ "role": "member" }))).await;
    env.rpc(&member_token, "ping", json!({})).await;

    // Info: (20261219 - Luphia) admin 透過 MCP 變更角色，規則與 REST 相同
    let r = env
        .tool(
            &admin_token,
            "set_user_role",
            json!({ "account": m["account"], "role": "disabled" }),
        )
        .await;
    assert_eq!(r["structuredContent"]["role"], "disabled");
    let (st, _, _) = env
        .mcp_raw(Some(&member_token), r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#, &[])
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

// Info: (20261219 - Luphia) FR-MCP-04～07：App 與網域完整流程、錯誤回報、刪除確認、稽核
#[tokio::test]
async fn mcp_tools_manage_apps_and_domains() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let token = env.create_token(&admin, "Claude Code").await;

    // Info: (20261219 - Luphia) 參數錯誤 → 協定錯誤
    let v = env
        .rpc(
            &token,
            "tools/call",
            json!({ "name": "create_app", "arguments": { "compose": "x" } }),
        )
        .await;
    assert_eq!(v["error"]["code"], -32602);
    let v = env
        .rpc(&token, "tools/call", json!({ "name": "create_app", "arguments": {} }))
        .await;
    assert_eq!(v["error"]["code"], -32602);

    // Info: (20261219 - Luphia) 業務錯誤 → isError，訊息同 REST
    let r = env
        .tool(
            &token,
            "create_app",
            json!({ "compose_yaml": "services: {web: {image: nginx, privileged: true}}" }),
        )
        .await;
    assert_eq!(r["isError"], true);
    assert!(r["content"][0]["text"].as_str().unwrap().contains("`privileged`"));

    let r = env
        .tool(
            &token,
            "create_app",
            json!({ "name": "blog", "compose_yaml": "services: {web: {image: nginx}}" }),
        )
        .await;
    assert_eq!(r["isError"], false, "{r}");
    let id = r["structuredContent"]["id"].as_str().unwrap().to_string();
    assert!(r["content"][0]["text"].as_str().unwrap().contains(&id));
    env.wait_app_status(&admin, &id, "running").await;

    let r = env.tool(&token, "list_apps", json!({ "status": "running" })).await;
    assert_eq!(r["structuredContent"]["apps"][0]["name"], "blog");
    let r = env.tool(&token, "get_app_logs", json!({ "app_id": id, "tail": 10 })).await;
    assert!(r["structuredContent"]["logs"].as_str().unwrap().contains("ready"));

    let r = env.tool(&token, "create_domain", json!({ "hostname": "Blog.Example.com" })).await;
    let recs = &r["structuredContent"]["dns_records"];
    assert_eq!(recs[1]["name"], "_caloud-challenge.blog.example.com");
    env.mock.txt.lock().unwrap().insert(
        "_caloud-challenge.blog.example.com".into(),
        recs[1]["value"].as_str().unwrap().into(),
    );
    assert_eq!(
        env.tool(&token, "verify_domain", json!({ "hostname": "blog.example.com" })).await["structuredContent"]["verified"],
        true
    );
    let r = env
        .tool(
            &token,
            "bind_domain",
            json!({ "hostname": "blog.example.com", "app_id": id, "service": "web", "port": 8080 }),
        )
        .await;
    assert_eq!(r["isError"], false, "{r}");
    assert!(env.routes.lookup("blog.example.com").unwrap().ends_with(":8080"));

    // Info: (20261219 - Luphia) 刪除需確認
    let r = env
        .tool(&token, "delete_domain", json!({ "hostname": "blog.example.com", "confirm": false }))
        .await;
    assert_eq!(r["isError"], true);
    assert!(env.routes.lookup("blog.example.com").is_some());
    let r = env.tool(&token, "delete_app", json!({ "app_id": id, "confirm": true })).await;
    assert_eq!(r["structuredContent"]["deleted"], id.as_str());
    assert!(env.routes.lookup("blog.example.com").is_none());

    // Info: (20261219 - Luphia) FR-MCP-07：稽核標示來源與權杖名稱
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT action, detail FROM audit_log WHERE action IN ('app_create','app_delete','domain_bind','token_create')")
            .fetch_all(&env.db)
            .await
            .unwrap();
    for (action, detail) in &rows {
        if action != "token_create" {
            assert!(
                detail.as_deref().unwrap_or_default().contains("via=mcp:Claude Code"),
                "{action}: {detail:?}"
            );
        }
    }
    assert!(rows.iter().any(|(a, _)| a == "token_create"));
}

// Info: (20261219 - Luphia) ───────────────────────── Git 來源、特權 App、TLS 直通（ADR 0009） ─────────────────────────

const LIVEKIT_COMPOSE: &str = "services:
  init:
    build: .
    env_file: .env
    restart: 'no'
  caddy:
    image: caddy:2
    network_mode: host
  relay:
    build: {context: ., dockerfile: Dockerfile}
    ports: ['80:80', '443:443', '7842:7842/udp']
";

// Info: (20261219 - Luphia) FR-APP-13～16：Git 來源只限 Admin；特權政策；.env 只回傳名稱；指定 service；保留連接埠移除
#[tokio::test]
async fn git_privileged_app_builds_from_repo() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    std::fs::create_dir_all(env.dir.join("gitrepo/deploy/livekit")).unwrap();
    std::fs::write(env.dir.join("gitrepo/deploy/livekit/docker-compose.yml"), LIVEKIT_COMPOSE).unwrap();
    let body = json!({
        "source": "git", "git_url": "https://github.com/CAFECA-IO/SwarmStorage", "git_ref": "main", "git_path": "deploy/livekit",
        "env": "LIVEKIT_DOMAIN=livekit.cafeca.io\n# 註解\nACME_EMAIL=ops@example.com\n", "services": ["caddy", "relay"], "privileged": true,
    });

    // Info: (20261219 - Luphia) member 不可使用 Git 來源或特權
    assert_eq!(
        env.call("POST", "/api/apps", &member, Some(body.clone())).await.0,
        StatusCode::FORBIDDEN
    );
    let (st, _) = env
        .call(
            "POST",
            "/api/apps",
            &member,
            Some(json!({ "compose_yaml": "services: {a: {image: x, network_mode: host}}", "privileged": true })),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Info: (20261219 - Luphia) 非特權的 Git App 不可 build；不合法的網址被拒絕
    let mut plain = body.clone();
    plain["privileged"] = json!(false);
    let (st, err) = env.call("POST", "/api/apps", &admin, Some(plain)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");
    for url in ["http://github.com/x", "https://user:pw@github.com/x", "file:///etc"] {
        let mut b = body.clone();
        b["git_url"] = json!(url);
        assert_eq!(
            env.call("POST", "/api/apps", &admin, Some(b)).await.0,
            StatusCode::BAD_REQUEST,
            "{url}"
        );
    }
    let mut b = body.clone();
    b["git_url"] = json!("https://github.com/CAFECA-IO/missing");
    let (st, err) = env.call("POST", "/api/apps", &admin, Some(b)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(err["error"].as_str().unwrap().contains("無法取得"), "{err}");

    let (st, app) = env.call("POST", "/api/apps", &admin, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{app}");
    assert_eq!(app["env_keys"], json!(["LIVEKIT_DOMAIN", "ACME_EMAIL"]));
    assert!(!app.to_string().contains("ops@example.com"), "API 不可回傳環境變數值");
    assert_eq!(app["services"], json!(["caddy", "relay"]));
    assert_eq!((app["source"].as_str(), app["privileged"].as_bool()), (Some("git"), Some(true)));
    let id = app["id"].as_str().unwrap().to_string();
    env.wait_app_status(&admin, &id, "running").await;

    let proj = env.dir.join("data/apps").join(&id).join("src/deploy/livekit");
    assert!(std::fs::read_to_string(proj.join(".env"))
        .unwrap()
        .contains("ACME_EMAIL=ops@example.com"));
    let log = env.docker_log();
    assert!(log.contains(&format!("--project-directory {}", proj.display())), "{log}");
    assert!(
        log.contains("--build") && log.contains("--wait-timeout 300 --build caddy relay"),
        "{log}"
    );
    let ov = std::fs::read_to_string(env.dir.join("data/apps").join(&id).join("caloud.override.yml")).unwrap();
    assert!(
        ov.contains("!override") && ov.contains("7842:7842/udp") && !ov.contains("443:443"),
        "{ov}"
    );
    assert!(!ov.contains("mem_limit"), "特權 App 不設資源上限");

    // Info: (20261219 - Luphia) 更新只換 env，省略的欄位維持原值
    let (st, app) = env
        .call(
            "PUT",
            &format!("/api/apps/{id}"),
            &admin,
            Some(json!({ "env": "TURN_DOMAIN=turn.cafeca.io", "deploy": false })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{app}");
    assert_eq!(app["env_keys"], json!(["TURN_DOMAIN"]));
    assert_eq!(app["services"], json!(["caddy", "relay"]));
    assert_eq!(app["git_path"], "deploy/livekit");
}

// Info: (20261219 - Luphia) FR-DOM-09、FR-DOM-10：TLS 直通與 host 網路 service 的轉發目標
#[tokio::test]
async fn passthrough_domain_routes_by_sni_and_host_gateway() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    std::fs::create_dir_all(env.dir.join("gitrepo")).unwrap();
    std::fs::write(env.dir.join("gitrepo/docker-compose.yml"), LIVEKIT_COMPOSE).unwrap();
    let (_, app) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "git_url": "https://github.com/CAFECA-IO/x", "privileged": true })),
        )
        .await;
    let id = app["id"].as_str().unwrap().to_string();
    env.wait_app_status(&admin, &id, "running").await;

    for host in ["livekit.example.com", "relay.example.com"] {
        let (_, d) = env.call("POST", "/api/domains", &admin, Some(json!({ "hostname": host }))).await;
        env.mock
            .txt
            .lock()
            .unwrap()
            .insert(format!("_caloud-challenge.{host}"), d["verify_token"].as_str().unwrap().into());
        env.call("POST", &format!("/api/domains/{host}/verify"), &admin, None).await;
    }
    // Info: (20261219 - Luphia) 直通需要 tls_port
    let (st, _) = env
        .call(
            "PUT",
            "/api/domains/livekit.example.com/bind",
            &admin,
            Some(json!({ "app_id": id, "service": "caddy", "port": 8088, "tls_mode": "passthrough" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, d) = env
        .call(
            "PUT",
            "/api/domains/livekit.example.com/bind",
            &admin,
            Some(json!({ "app_id": id, "service": "caddy", "port": 8088, "tls_mode": "passthrough", "tls_port": 7443 })),
        )
        .await;
    assert_eq!(
        (st, d["tls_mode"].as_str(), d["tls_port"].as_i64()),
        (StatusCode::OK, Some("passthrough"), Some(7443))
    );
    // Info: (20261219 - Luphia) host 網路 service → 主機閘道
    assert_eq!(
        env.routes.lookup_passthrough("livekit.example.com").as_deref(),
        Some("host.docker.internal:7443")
    );
    assert_eq!(
        env.routes.lookup("livekit.example.com").as_deref(),
        Some("http://host.docker.internal:8088")
    );

    // Info: (20261219 - Luphia) 一般 service → edge 網路 alias
    env.call(
        "PUT",
        "/api/domains/relay.example.com/bind",
        &admin,
        Some(json!({ "app_id": id, "service": "relay", "port": 80, "tls_mode": "passthrough", "tls_port": 443 })),
    )
    .await;
    let alias = caloud_core::model_upstream_host(&id, "relay");
    assert_eq!(env.routes.lookup_passthrough("relay.example.com"), Some(format!("{alias}:443")));

    // Info: (20261219 - Luphia) 改回一般轉發 → 直通移除
    env.call(
        "PUT",
        "/api/domains/relay.example.com/bind",
        &admin,
        Some(json!({ "app_id": id, "service": "relay", "port": 80 })),
    )
    .await;
    assert!(env.routes.lookup_passthrough("relay.example.com").is_none());
    assert_eq!(env.routes.lookup("relay.example.com"), Some(format!("http://{alias}:80")));
}

// Info: (20261219 - Luphia) FR-MCP-04：create_git_app 只給 Admin，bind_domain 支援 TLS 直通
#[tokio::test]
async fn mcp_git_app_and_passthrough_tools() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    std::fs::write(env.dir.join("gitrepo/docker-compose.yml"), LIVEKIT_COMPOSE).unwrap();
    let admin_token = env.create_token(&admin, "admin").await;
    let member_token = env.create_token(&member, "member").await;
    let names = |v: Value| {
        v["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert!(!names(env.rpc(&member_token, "tools/list", json!({})).await).contains(&"create_git_app".to_string()));
    let r = env
        .tool(
            &admin_token,
            "create_git_app",
            json!({ "git_url": "https://github.com/CAFECA-IO/x", "privileged": true, "services": ["caddy"], "env": "A=1" }),
        )
        .await;
    assert_eq!(r["isError"], false, "{r}");
    assert_eq!(r["structuredContent"]["env_keys"], json!(["A"]));
    let id = r["structuredContent"]["id"].as_str().unwrap().to_string();
    env.wait_app_status(&admin, &id, "running").await;
    let (_, d) = env
        .call("POST", "/api/domains", &admin, Some(json!({ "hostname": "lk.example.com" })))
        .await;
    env.mock.txt.lock().unwrap().insert(
        "_caloud-challenge.lk.example.com".into(),
        d["verify_token"].as_str().unwrap().into(),
    );
    env.tool(&admin_token, "verify_domain", json!({ "hostname": "lk.example.com" }))
        .await;
    let r = env
        .tool(
            &admin_token,
            "bind_domain",
            json!({ "hostname": "lk.example.com", "app_id": id, "service": "caddy", "port": 8088, "tls_passthrough_port": 7443 }),
        )
        .await;
    assert_eq!(r["structuredContent"]["tls_mode"], "passthrough", "{r}");
    assert_eq!(
        env.routes.lookup_passthrough("lk.example.com").as_deref(),
        Some("host.docker.internal:7443")
    );
}

// Info: (20261219 - Luphia) ───────────────────────── 平臺後台（M4） ─────────────────────────

// Info: (20261219 - Luphia) FR-OPS-03、FR-ENV-07
#[tokio::test]
async fn admin_manages_domain_resources_and_ids() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;

    // Info: (20261219 - Luphia) 非 admin 不可用
    let (st, _) = env.call("GET", "/api/admin/domain-pools", &member, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Info: (20261219 - Luphia) 尚無網域池時無法產生 ID
    let (st, _) = env
        .call("POST", "/api/admin/subdomain-ids", &admin, Some(json!({ "kind": "production" })))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, pool) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "Caloud.TW.", "purposes": ["production", "staging", "verify"], "cloudflare_zone": "caloud.tw" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{pool}");
    assert_eq!(pool["root"], "caloud.tw");
    assert_eq!(pool["id_lengths"], json!({ "production": 8, "staging": 12, "verify": 16 }));

    // Info: (20261219 - Luphia) 同一環境用途只能屬於一個網域池；長度須不同；用途須合法
    let (st, _) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "caloud.app", "purposes": ["staging"] })),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "cafeca.io", "purposes": ["system"], "id_lengths": { "production": 8, "staging": 8, "verify": 16 } })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "cafeca.io", "purposes": ["mail"] })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "cafeca.io", "purposes": ["system"] })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);

    // Info: (20261219 - Luphia) 產生的 ID 符合規則（FR-ENV-07）
    let (_, reserved) = env.call("GET", "/api/admin/reserved-names", &admin, None).await;
    let reserved: Vec<String> = reserved
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect();
    assert!(reserved.contains(&"www".to_string()));
    let rules = caloud_core::subdomain::IdRules {
        lengths: Default::default(),
        reserved,
    };
    for (kind, len) in [("production", 8), ("staging", 12), ("verify", 16)] {
        for _ in 0..20 {
            let (st, v) = env
                .call("POST", "/api/admin/subdomain-ids", &admin, Some(json!({ "kind": kind })))
                .await;
            assert_eq!(st, StatusCode::OK);
            let id = v["id"].as_str().unwrap();
            assert_eq!(id.len(), len);
            assert_eq!(v["hostname"], format!("{id}.caloud.tw"));
            let k = caloud_core::subdomain::EnvKind::parse(kind).unwrap();
            assert_eq!(caloud_core::subdomain::validate_id(id, k, &rules), Ok(()));
        }
    }
    let (st, _) = env
        .call("POST", "/api/admin/subdomain-ids", &admin, Some(json!({ "kind": "prod" })))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Info: (20261219 - Luphia) 保留字
    let (st, _) = env
        .call("POST", "/api/admin/reserved-names", &admin, Some(json!({ "name": "Support" })))
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = env
        .call("POST", "/api/admin/reserved-names", &admin, Some(json!({ "name": "support" })))
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = env
        .call("POST", "/api/admin/reserved-names", &admin, Some(json!({ "name": "no spaces" })))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = env.call("DELETE", "/api/admin/reserved-names/support", &admin, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Info: (20261219 - Luphia) 封鎖清單
    let (st, b) = env
        .call(
            "POST",
            "/api/admin/blocked-hosts",
            &admin,
            Some(json!({ "hostname": "Q7V2M4KX.caloud.tw", "reason": "檢舉：仿冒登入頁" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(b["hostname"], "q7v2m4kx.caloud.tw");
    let (st, _) = env
        .call(
            "POST",
            "/api/admin/blocked-hosts",
            &admin,
            Some(json!({ "hostname": "x.caloud.tw", "reason": "" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (_, list) = env.call("GET", "/api/admin/blocked-hosts", &admin, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (st, _) = env
        .call("DELETE", "/api/admin/blocked-hosts/q7v2m4kx.caloud.tw", &admin, None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Info: (20261219 - Luphia) 修改與刪除網域池
    let (st, p) = env
        .call(
            "PUT",
            "/api/admin/domain-pools/caloud.tw",
            &admin,
            Some(
                json!({ "purposes": ["production", "staging", "verify"], "id_lengths": { "production": 10, "staging": 12, "verify": 16 } }),
            ),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p["id_lengths"]["production"], 10);
    let (_, v) = env
        .call("POST", "/api/admin/subdomain-ids", &admin, Some(json!({ "kind": "production" })))
        .await;
    assert_eq!(v["id"].as_str().unwrap().len(), 10);
    let (st, _) = env.call("DELETE", "/api/admin/domain-pools/caloud.tw", &admin, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = env.call("DELETE", "/api/admin/domain-pools/caloud.tw", &admin, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Info: (20261219 - Luphia) 稽核
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action LIKE 'domain_pool_%' OR action LIKE 'host_%'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert!(n >= 5);
}

/// Info: (20261219 - Luphia) 以原始 WebSocket 送出第一則訊息，回傳控制面的第一則回應
async fn raw_agent(env: &Env, first: Value) -> Value {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let url = format!("{}/agent/v1/connect", env.base.replacen("http://", "ws://", 1));
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws.send(Message::Text(first.to_string().into())).await.unwrap();
    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Text(t) => return serde_json::from_str(&t).unwrap(),
            _ => continue,
        }
    }
}

// Info: (20261219 - Luphia) ADR 0042 §5：agent 以 WebSocket Ping 確認控制面還活著（直連 IP 的失聯判斷），控制面必須回 Pong
#[tokio::test]
async fn control_plane_answers_agent_pings() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let env = Env::new().await;
    let (admin, _) = admin_and_member(&env).await;
    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let url = format!("{}/agent/v1/connect", env.base.replacen("http://", "ws://", 1));
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let register = json!({ "type": "register", "join_token": jt["token"], "name": "ping-node", "specs": test_specs() });
    ws.send(Message::Text(register.to_string().into())).await.unwrap();
    ws.send(Message::Ping(b"hi".to_vec().into())).await.unwrap();
    let pong = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Pong(p) = ws.next().await.unwrap().unwrap() {
                return p;
            }
        }
    })
    .await
    .expect("控制面沒有回 Pong");
    assert_eq!(&pong[..], b"hi");
}

fn test_specs() -> Value {
    json!({ "cpu_cores": 8, "arch": "x86_64", "memory_bytes": 34359738368u64, "disk_free_bytes": 1, "os": "test",
            "gvisor": true, "buildkit": true, "agent_version": "0.1.0" })
}

async fn wait_node(env: &Env, admin: &str, name: &str, want: &str) -> Value {
    for _ in 0..100 {
        let (_, nodes) = env.call("GET", "/api/admin/nodes", admin, None).await;
        // Info: (20261228 - Luphia) FR-OPS-06 Registration persists before the agent channel is installed.
        if let Some(n) = nodes.as_array().unwrap().iter().find(|n| {
            n["name"] == name && n["status"] == want && (want != "active" || env.state.agents.is_connected(n["id"].as_str().unwrap()))
        }) {
            return n.clone();
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    panic!("node {name} never reached {want}");
}

// Info: (20261219 - Luphia) FR-OPS-04、FR-OPS-06
#[tokio::test]
async fn runner_agent_joins_once_heartbeats_and_can_be_drained() {
    use caloud_runner::client::{run_once, Options, Outcome};
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;

    let (st, _) = env.call("POST", "/api/admin/nodes/join-tokens", &member, Some(json!({}))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = env
        .call(
            "POST",
            "/api/admin/nodes/join-tokens",
            &admin,
            Some(json!({ "expires_in_minutes": 90 })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    assert_eq!(st, StatusCode::CREATED);
    let join = jt["token"].as_str().unwrap().to_string();
    assert!(join.starts_with("caloud_join_"));

    // Info: (20261219 - Luphia) 真正的 caloud-agent 以加入權杖註冊
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(join.clone()),
        name: "runner-test-1".into(),
        state_dir: env.dir.join("agent1"),
        ..Default::default()
    };
    let o = opts.clone();
    let agent = tokio::spawn(async move { run_once(&o).await.unwrap() });
    let node = wait_node(&env, &admin, "runner-test-1", "active").await;
    let id = node["id"].as_str().unwrap().to_string();
    assert!(node["owner"].is_null());
    assert!(node["specs"]["cpu_cores"].as_u64().unwrap() >= 1);
    // Info: (20261219 - Luphia) 可配置量由控制面以偵測規格保留 10% 計算（FR-OPS-08）
    let cores = node["specs"]["cpu_cores"].as_u64().unwrap();
    assert_eq!(node["allocatable"]["cpu_millis"].as_u64().unwrap(), cores * 900);

    // Info: (20261219 - Luphia) 節點權杖存在本機，資料庫只存雜湊
    let saved = caloud_runner::state::load(&opts.state_dir).unwrap().unwrap();
    assert_eq!(saved.node_id, id);
    assert!(saved.node_token.starts_with("caloud_node_"));
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE token_hash = ?")
        .bind(&saved.node_token)
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(n, 0);

    // Info: (20261219 - Luphia) 心跳更新用量
    for _ in 0..100 {
        let (_, nodes) = env.call("GET", "/api/admin/nodes", &admin, None).await;
        if nodes[0]["used"]["memory_bytes"].as_u64().unwrap_or(0) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let (_, nodes) = env.call("GET", "/api/admin/nodes", &admin, None).await;
    assert!(nodes[0]["used"]["memory_bytes"].as_u64().unwrap() > 0);

    // Info: (20261219 - Luphia) 加入權杖只能用一次；格式錯誤的第一則訊息被拒
    let r = raw_agent(
        &env,
        json!({ "type": "register", "join_token": join, "name": "evil", "specs": test_specs() }),
    )
    .await;
    assert_eq!(r["type"], "error");
    let r = raw_agent(&env, json!({ "type": "heartbeat", "used": { "cpu_millis": 0, "memory_bytes": 0 } })).await;
    assert_eq!(r["type"], "error");
    let r = raw_agent(
        &env,
        json!({ "type": "register", "node_token": "caloud_node_nope", "name": "x", "specs": test_specs() }),
    )
    .await;
    assert_eq!(r["type"], "error");

    // Info: (20261219 - Luphia) 運作中的節點不可直接移除；排空、恢復、再排空後移除
    let (st, _) = env.call("DELETE", &format!("/api/admin/nodes/{id}"), &admin, None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, n) = env.call("POST", &format!("/api/admin/nodes/{id}/drain"), &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(n["status"], "draining");
    let (st, n) = env.call("POST", &format!("/api/admin/nodes/{id}/activate"), &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(n["status"], "active");
    env.call("POST", &format!("/api/admin/nodes/{id}/drain"), &admin, None).await;
    let (st, _) = env.call("DELETE", &format!("/api/admin/nodes/{id}"), &admin, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Info: (20261219 - Luphia) 移除後連線中斷，節點權杖失效，agent 不再重連
    let out = tokio::time::timeout(Duration::from_secs(5), agent).await.unwrap().unwrap();
    assert!(matches!(out, Outcome::Rejected(_)), "{out:?}");
    let again = run_once(&opts).await.unwrap();
    assert!(matches!(again, Outcome::Rejected(_)), "{again:?}");

    // Info: (20261219 - Luphia) 稽核
    let n: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action IN ('node_join', 'node_drain', 'node_activate', 'node_delete')")
            .fetch_one(&env.db)
            .await
            .unwrap();
    assert_eq!(n, 5);
}

// Info: (20261219 - Luphia) FR-OPS-04：60 秒沒有心跳的節點標為離線；以節點權杖重連後恢復
#[tokio::test]
async fn silent_node_goes_offline_and_returns_on_reconnect() {
    use caloud_runner::client::{run_once, Options};
    let env = Env::new().await;
    let (admin, _) = admin_and_member(&env).await;
    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: "runner-test-2".into(),
        state_dir: env.dir.join("agent2"),
        ..Default::default()
    };
    let o = opts.clone();
    let agent = tokio::spawn(async move { run_once(&o).await });
    let node = wait_node(&env, &admin, "runner-test-2", "active").await;
    let id = node["id"].as_str().unwrap().to_string();

    // Info: (20261219 - Luphia) 中斷 agent，並把最後心跳時間往前推
    agent.abort();
    let _ = agent.await;
    // Info: (20261219 - Luphia) 等控制面處理完這條連線上還在路上的心跳並察覺斷線，之後 last_seen 才不會再被更新
    for _ in 0..200 {
        if !env.state.agents.is_connected(&id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    sqlx::query("UPDATE nodes SET last_seen = last_seen - 120 WHERE id = ?")
        .bind(&id)
        .execute(&env.db)
        .await
        .unwrap();
    let n = caloud_core::db::mark_offline_nodes(&env.db, caloud_core::now()).await.unwrap();
    assert_eq!(n, 1);
    wait_node(&env, &admin, "runner-test-2", "offline").await;
    let (st, _) = env.call("POST", &format!("/api/admin/nodes/{id}/activate"), &admin, None).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Info: (20261219 - Luphia) 以保存的節點權杖重連（不需要加入權杖）
    let o = Options { join_token: None, ..opts };
    let agent = tokio::spawn(async move { run_once(&o).await });
    let back = wait_node(&env, &admin, "runner-test-2", "active").await;
    assert_eq!(back["id"], id);
    agent.abort();
}

// Info: (20261219 - Luphia) ───────────────────────── M4-07：Runner 通道與 Upgrade 轉發 ─────────────────────────

/// Info: (20261219 - Luphia) 節點上的 App 替身：回 Host、回聲 body、WebSocket 回聲
async fn spawn_echo_app() -> std::net::SocketAddr {
    use axum::extract::ws::{Message as WsMsg, WebSocketUpgrade};
    use axum::http::HeaderMap;
    let app = Router::new()
        .route(
            "/hello",
            get(|h: HeaderMap| async move {
                let host = h.get("host").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
                let fwd = h
                    .get("x-forwarded-host")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                format!("hi {host} {fwd}")
            }),
        )
        .route("/echo", post(|body: axum::body::Bytes| async move { body }))
        .route(
            "/ws",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut sock| async move {
                    while let Some(Ok(m)) = sock.recv().await {
                        match m {
                            WsMsg::Text(_) | WsMsg::Binary(_) => {
                                if sock.send(m).await.is_err() {
                                    break;
                                }
                            }
                            WsMsg::Close(_) => break,
                            _ => {}
                        }
                    }
                })
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    addr
}

/// Info: (20261219 - Luphia) 經 Edge 以指定 Host 開 WebSocket，送三則訊息確認回聲
async fn ws_echo_through(edge: std::net::SocketAddr, host: &str) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::Message;
    let mut req = format!("ws://{edge}/ws").into_client_request().unwrap();
    req.headers_mut().insert("host", host.parse().unwrap());
    let (mut ws, res) = tokio_tungstenite::connect_async(req).await.unwrap();
    assert_eq!(res.status(), 101);
    for i in 0..3 {
        let text = format!("ping {i} via {host}");
        ws.send(Message::Text(text.clone().into())).await.unwrap();
        let back = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(back.into_text().unwrap().as_str(), text);
    }
    let big = vec![7u8; 200 * 1024];
    ws.send(Message::Binary(big.clone().into())).await.unwrap();
    let back = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(back.into_data().as_ref(), big.as_slice());
    ws.close(None).await.unwrap();
}

// Info: (20261219 - Luphia) FR-OPS-09、FR-DOM-06：Edge 經 Runner 通道轉發 HTTP 與 WebSocket；節點移除後回 502
#[tokio::test]
async fn edge_forwards_through_runner_tunnel_and_upgrades() {
    use caloud_core::model::Route;
    use caloud_runner::client::{run_once, Options, Outcome};
    let env = Env::new().await;
    let (admin, _) = admin_and_member(&env).await;

    // Info: (20261219 - Luphia) 權杖無效時不升級
    let r = env
        .http
        .get(env.url("/agent/v1/tunnel"))
        .header("authorization", "Bearer caloud_node_nope")
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: "runner-tunnel".into(),
        state_dir: env.dir.join("agent-tunnel"),
        ..Default::default()
    };
    let o = opts.clone();
    let agent = tokio::spawn(async move { run_once(&o).await.unwrap() });
    let node = wait_node(&env, &admin, "runner-tunnel", "active").await;
    let id = node["id"].as_str().unwrap().to_string();
    for _ in 0..200 {
        if env.tunnels.contains(&id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(env.tunnels.contains(&id));

    let app = spawn_echo_app().await;
    let routes = RouteTable::default();
    let route = |host: &str, upstream: String, node: Option<String>| Route {
        hostname: host.into(),
        upstream,
        passthrough: None,
        node,
        commit: None,
        paused: host.starts_with("paused."),
        sleeping: host.starts_with("sleepy."),
        moving: false,
        moving_progress: None,
    };
    routes.replace(vec![
        route("tun.test", format!("http://{app}"), Some(id.clone())),
        route("direct.test", format!("http://{app}"), None),
        route("meta.test", "http://169.254.169.254:80".into(), Some(id.clone())),
        route("paused.test", format!("http://{app}"), Some(id.clone())),
        route("sleepy.test", format!("http://{app}"), Some(id.clone())),
    ]);
    // Info: (20261219 - Luphia) ADR 0032：休眠中的 staging 由 Edge 通知喚醒；控制面喚醒後照常轉發
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    routes.set_waker(tx);
    let (r2, node2) = (routes.clone(), id.clone());
    let woke = tokio::spawn(async move {
        let host = rx.recv().await.unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        r2.replace(vec![
            route("tun.test", format!("http://{app}"), Some(node2.clone())),
            route("direct.test", format!("http://{app}"), None),
            route("meta.test", "http://169.254.169.254:80".into(), Some(node2.clone())),
            route("paused.test", format!("http://{app}"), Some(node2.clone())),
            Route {
                sleeping: false,
                moving: false,
                moving_progress: None,
                ..route("sleepy.test", format!("http://{app}"), Some(node2))
            },
        ]);
        host
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let edge = l.local_addr().unwrap();
    let tunnels = env.tunnels.clone();
    let writer_routes = routes.clone();
    tokio::spawn(async move { caloud_proxy::serve_listener(l, routes, tunnels, Default::default()).await });
    let get = |host: &'static str, path: &'static str| env.http.get(format!("http://{edge}{path}")).header("host", host).send();

    // Info: (20261219 - Luphia) ADR 0026：暫停中的專案回 503
    let r = get("paused.test", "/").await.unwrap();
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.headers()["retry-after"], "3600");
    assert!(r.text().await.unwrap().contains("暫停中"));
    // Info: (20261219 - Luphia) 瀏覽器拿到狀態頁（HTML，狀態碼與 Retry-After 不變）；Host 經跳脫
    let page = |host: &'static str| {
        env.http
            .get(format!("http://{edge}/"))
            .header("host", host)
            .header("accept", "text/html,application/xhtml+xml,*/*;q=0.8")
            .send()
    };
    let r = page("paused.test").await.unwrap();
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.headers()["retry-after"], "3600");
    assert!(r.headers()["content-type"].to_str().unwrap().starts_with("text/html"));
    let body = r.text().await.unwrap();
    assert!(body.contains("這個服務暫停中") && body.contains("paused.test"));
    // Info: (20261219 - Luphia) FR-DOM-07：找不到服務
    let r = page("nobody.test").await.unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert!(r.text().await.unwrap().contains("找不到這個服務"));
    let r = get("nobody.test", "/").await.unwrap();
    assert!(r.text().await.unwrap().contains("尚未綁定"), "非瀏覽器維持純文字");

    let r = get("sleepy.test", "/hello").await.unwrap();
    assert_eq!(r.status(), StatusCode::OK, "喚醒後轉發");
    assert_eq!(r.text().await.unwrap(), "hi sleepy.test sleepy.test");
    assert_eq!(woke.await.unwrap(), "sleepy.test");

    // Info: (20261219 - Luphia) HTTP 經通道：Host 與 X-Forwarded-Host 保留
    let r = get("tun.test", "/hello").await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.text().await.unwrap(), "hi tun.test tun.test");
    let body = vec![b'x'; 300 * 1024];
    let r = env
        .http
        .post(format!("http://{edge}/echo"))
        .header("host", "tun.test")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.bytes().await.unwrap().as_ref(), body.as_slice());
    // Info: (20261219 - Luphia) 直接上游仍可用
    assert_eq!(
        get("direct.test", "/hello").await.unwrap().text().await.unwrap(),
        "hi direct.test direct.test"
    );

    // Info: (20261219 - Luphia) WebSocket：經通道與直接上游都能雙向轉接（FR-DOM-06）
    ws_echo_through(edge, "tun.test").await;
    ws_echo_through(edge, "direct.test").await;

    // Info: (20261219 - Luphia) agent 拒絕雲端 metadata
    assert_eq!(get("meta.test", "/").await.unwrap().status(), StatusCode::BAD_GATEWAY);
    assert_eq!(get("nope.test", "/").await.unwrap().status(), StatusCode::NOT_FOUND);

    // Info: (20270101 - Luphia) FR-ENV-26 升級後的連線阻擋入口排空；排隊中的 POST 只交付一次。
    {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let target = format!("http://{app}");
        let mut req = format!("ws://{edge}/ws").into_client_request().unwrap();
        req.headers_mut().insert("host", "tun.test".parse().unwrap());
        let (ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        assert!(!writer_routes.drain_writer(&id, &target, "long", Duration::from_millis(110)).await);
        writer_routes.release_writer(&id, "long", &target);
        drop(ws);
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        let new = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let next = format!("http://{}", new.local_addr().unwrap());
        let destination = Router::new().route(
            "/echo",
            post(move |bytes: axum::body::Bytes| async move {
                count.fetch_add(1, Ordering::SeqCst);
                bytes
            }),
        );
        let server = tokio::spawn(async move {
            axum::serve(new, destination).await.unwrap();
        });
        let replace = |up: &str| {
            writer_routes.replace(vec![
                route("tun.test", up.into(), Some(id.clone())),
                route("alias.test", up.into(), Some(id.clone())),
                route("meta.test", "http://169.254.169.254:80".into(), Some(id.clone())),
                route("direct.test", target.clone(), None),
            ])
        };
        replace(&target);
        assert!(writer_routes.drain_writer(&id, &target, "next", Duration::from_secs(4)).await);
        let pending = env
            .http
            .post(format!("http://{edge}/echo"))
            .header("host", "alias.test")
            .body(body.clone())
            .send();
        let mut pending = tokio::spawn(pending);
        assert!(tokio::time::timeout(Duration::from_millis(175), &mut pending).await.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(get("direct.test", "/hello").await.unwrap().status(), StatusCode::OK);
        replace(&next);
        writer_routes.release_writer(&id, "next", &next);
        let res = tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.bytes().await.unwrap().as_ref(), body.as_slice());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        replace(&target);
        server.abort();
    }
    // Info: (20261231 - Luphia) FR-OPS-28 真實 Edge、yamux、agent 交接，主程序不存在時仍可用。
    use caloud_runner::tunnel::bridge;
    assert!(bridge(&opts.state_dir, "missing", opts.envs.clone()).await.is_err());
    sqlx::query("INSERT INTO node_upgrades(id,node,to_commit,status,trigger,created_at,started_at) VALUES ('test-bridge',?,'candidate','running','manual',unixepoch(),unixepoch())")
        .bind(&id).execute(&env.db).await.unwrap();
    let o = opts.clone();
    let helper = tokio::spawn(async move { bridge(&o.state_dir, "test-bridge", o.envs).await });
    let wait_marker = |ext: &str| {
        let marker = opts.state_dir.join(format!("bridge-test-bridge.{ext}"));
        async move {
            for _ in 0..1500 {
                if marker.exists() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("missing {marker:?}");
        }
    };
    wait_marker("ready").await;
    assert!(env.tunnels.has_bridge(&id));
    agent.abort();
    let _ = agent.await;
    for _ in 0..100 {
        let r = get("tun.test", "/hello").await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.text().await.unwrap(), "hi tun.test tun.test");
    }
    assert!(!env.tunnels.contains(&id));
    assert!(env.tunnels.open_line(&id, "LOGS test", Duration::from_secs(1)).await.is_err());
    ws_echo_through(edge, "tun.test").await;
    assert_eq!(get("meta.test", "/").await.unwrap().status(), StatusCode::BAD_GATEWAY);
    let o = opts.clone();
    let agent = tokio::spawn(async move { run_once(&o).await.unwrap() });
    let during_drain = async {
        for _ in 0..100 {
            assert_eq!(get("tun.test", "/hello").await.unwrap().status(), StatusCode::OK);
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    };
    tokio::join!(wait_marker("connected"), during_drain);
    helper.abort();
    let _ = helper.await;
    assert_eq!(get("tun.test", "/hello").await.unwrap().status(), StatusCode::OK);
    sqlx::query("DELETE FROM node_upgrades WHERE id='test-bridge'")
        .execute(&env.db)
        .await
        .unwrap();

    // Info: (20261219 - Luphia) 節點移除：通道立即中斷，Edge 回 502
    env.call("POST", &format!("/api/admin/nodes/{id}/drain"), &admin, None).await;
    let (st, _) = env.call("DELETE", &format!("/api/admin/nodes/{id}"), &admin, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(!env.tunnels.contains(&id));
    assert_eq!(get("tun.test", "/hello").await.unwrap().status(), StatusCode::BAD_GATEWAY);
    let out = tokio::time::timeout(Duration::from_secs(5), agent).await.unwrap().unwrap();
    assert!(matches!(out, Outcome::Rejected(_)), "{out:?}");
}

// Info: (20261219 - Luphia) ───────────────────────── M5：平臺專案（docs/06 §3.7） ─────────────────────────

/// Info: (20261219 - Luphia) 把測試儲存庫內容換成 `files`
fn set_repo(env: &Env, files: &[(&str, &str)]) {
    let repo = env.dir.join("gitrepo");
    let _ = std::fs::remove_dir_all(&repo);
    for (f, body) in files {
        let p = repo.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    std::fs::create_dir_all(&repo).unwrap();
}

async fn wait_project(env: &Env, cookie: &str, id: &str) -> Value {
    for _ in 0..100 {
        let (st, v) = env.call("GET", &format!("/api/projects/{id}"), cookie, None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        if v["project"]["status"] != "analyzing" {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    panic!("project {id} still analyzing");
}

// Info: (20261219 - Luphia) FR-GH-04、FR-AN-03、FR-AN-04、FR-AN-06、FR-AN-10：匯入、解析、確認、重新解析
#[tokio::test]
async fn project_import_analysis_and_confirmation() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    set_repo(
        &env,
        &[
            ("package.json", "{\n  \"scripts\": {\n    \"build\": \"next build\",\n    \"start\": \"next start -p 4000\"\n  },\n  \"dependencies\": { \"next\": \"15\" }\n}\n"),
            ("package-lock.json", "{}"),
            ("src/a.ts", "export const k = process.env.STRIPE_KEY;\n"),
        ],
    );

    // Info: (20261219 - Luphia) 網址檢查
    for bad in ["http://github.com/a/b", "https://user:pw@github.com/a/b", "git@github.com:a/b.git"] {
        let (st, _) = env.call("POST", "/api/projects", &member, Some(json!({ "repo_url": bad }))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (st, _) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/a/b", "root": "../x" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{p}");
    assert_eq!(p["name"], "SwarmStorage");
    assert_eq!(p["status"], "analyzing");
    let id = p["id"].as_str().unwrap().to_string();

    let v = wait_project(&env, &member, &id).await;
    assert_eq!(v["project"]["status"], "needs_review", "{v}");
    assert_eq!(v["project"]["branch"], "main");
    let a = &v["analysis"];
    assert_eq!(a["commit"], "98b705d0123456789abcdef0123456789abcdef0");
    assert_eq!(a["git_ref"], "HEAD");
    assert_eq!(a["result"]["source"]["template"], "node/next");
    let web = &a["result"]["services"][0];
    assert_eq!(
        (web["name"].as_str(), web["port"].as_u64(), web["public"].as_bool()),
        (Some("web"), Some(4000), Some(true))
    );
    let port = a["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "port")
        .unwrap();
    assert_eq!(port["evidence"][0], json!({ "file": "package.json", "line": 4 }));
    assert!(a["result"]["env"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["name"] == "STRIPE_KEY" && e["provider"] == "user"));
    assert!(v["confirmed"].is_null());
    // Info: (20261219 - Luphia) git 以安全設定執行
    let git_log = std::fs::read_to_string(env.dir.join("git.log")).unwrap();
    assert!(git_log.contains("protocol.allow=never") && git_log.contains("core.symlinks=false"));

    // Info: (20261219 - Luphia) 其他 member 看不到也改不了；admin 可以
    let (other, o) = env.login(acct(0xc3)).await;
    env.call(
        "PUT",
        &format!("/api/users/{}", o["account"].as_str().unwrap()),
        &admin,
        Some(json!({ "role": "member" })),
    )
    .await;
    let (st, _) = env.call("GET", &format!("/api/projects/{id}"), &other, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (_, list) = env.call("GET", "/api/projects", &other, None).await;
    assert_eq!(list.as_array().unwrap().len(), 0);
    let (_, list) = env.call("GET", "/api/projects", &admin, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    // Info: (20261219 - Luphia) 確認：對外服務必須存在
    let (st, _) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "nope" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, p) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "web" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{p}");
    assert_eq!(p["status"], "confirmed");
    let first_confirmed = p["confirmed_analysis"].as_str().unwrap().to_string();

    // Info: (20261219 - Luphia) 儲存庫變成只有 Dockerfile（沒有 EXPOSE）→ 重新解析：新增一筆，確認版不變
    set_repo(&env, &[("Dockerfile", "FROM alpine\n")]);
    let (st, _) = env.call("POST", &format!("/api/projects/{id}/analysis"), &member, None).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let v = wait_project(&env, &member, &id).await;
    assert_eq!(v["project"]["status"], "needs_review", "保留舊版，最新解析仍需確認");
    assert_eq!(v["confirmed"]["id"], first_confirmed.as_str());
    assert_ne!(v["analysis"]["id"], first_confirmed.as_str());
    assert_eq!(v["analysis"]["result"]["needs_confirmation"], true);
    let lows: Vec<usize> = v["analysis"]["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, f)| f["confidence"] == "low")
        .map(|(i, _)| i)
        .collect();
    assert!(!lows.is_empty());

    // Info: (20261219 - Luphia) 低信心未確認 → 400
    let (st, e) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "web" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(e["error"].as_str().unwrap().contains("低信心"), "{e}");
    // Info: (20261219 - Luphia) 編輯版違反平臺政策 → 400
    let (st, _) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "web", "acknowledged": lows, "compose": "services:\n  web:\n    build: .\n    network_mode: host\n" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "web", "acknowledged": lows, "compose": "services:\n  web:\n    build: .\n    ports: ['80:8080']\n" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "編輯版不接受 ports");
    // Info: (20261219 - Luphia) 合法的編輯版
    let edited = "services:\n  web:\n    build: .\n    expose: ['8080']\n";
    let (st, p) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "web", "acknowledged": lows, "compose": edited })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{p}");
    let v = wait_project(&env, &member, &id).await;
    assert_eq!(v["confirmed"]["id"], v["analysis"]["id"]);
    assert_eq!(v["confirmed"]["compose"], edited);
    assert_eq!(v["confirmed"]["acknowledged"], json!(lows));

    // Info: (20261219 - Luphia) PATCH 根目錄 → 重新解析
    let (st, p) = env
        .call("PATCH", &format!("/api/projects/{id}"), &member, Some(json!({ "root": "app/" })))
        .await;
    assert_eq!(st, StatusCode::OK, "{p}");
    assert_eq!(p["root"], "app");
    let v = wait_project(&env, &member, &id).await;
    assert!(v["analysis"]["result"]["errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e.as_str().unwrap().contains("根目錄")));

    // Info: (20261219 - Luphia) 刪除：原始碼一併刪除
    let src = env.dir.join("data/projects").join(&id);
    assert!(src.exists());
    let (st, _) = env.call("DELETE", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(!src.exists());
    let (st, _) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Info: (20261219 - Luphia) 稽核
    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log WHERE action LIKE 'project_%' ORDER BY id")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert_eq!(
        actions,
        [
            "project_create",
            "project_confirm",
            "project_analyze",
            "project_confirm",
            "project_update",
            "project_delete"
        ]
    );
}

// Info: (20261219 - Luphia) FR-GH-04、FR-AN-10：取得失敗為 error；數量上限
#[tokio::test]
async fn project_fetch_errors_and_quota() {
    let env = Env::new().await;
    let (_, member) = admin_and_member(&env).await;
    let (st, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/a/missing", "git_ref": "dev" })),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let v = wait_project(&env, &member, p["id"].as_str().unwrap()).await;
    assert_eq!(v["project"]["status"], "error");
    let err = v["project"]["error"].as_str().unwrap();
    assert!(err.contains("無法取得儲存庫") && err.contains("repository not found"), "{err}");
    assert!(!err.contains(&env.dir.display().to_string()), "不洩漏主機路徑");
    assert!(v["analysis"].is_null());
    let (st, _) = env
        .call(
            "PUT",
            &format!("/api/projects/{}/analysis", p["id"].as_str().unwrap()),
            &member,
            Some(json!({ "public_service": "web" })),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let account = format!("{:#x}", acct(0xb2));
    for i in 0..19 {
        sqlx::query("INSERT INTO projects (id, owner, name, repo_url, status, created_at, updated_at) VALUES (?, ?, 'x', 'https://x/y', 'error', 0, 0)")
            .bind(format!("filler-{i}"))
            .bind(&account)
            .execute(&env.db)
            .await
            .unwrap();
    }
    let (st, e) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/a/b" })),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
}

// Info: (20261219 - Luphia) ───────────────────────── M4-09／M4-10：平臺環境（ADR 0015） ─────────────────────────

async fn wait_env(env: &Env, admin: &str, sub: &str, want: Option<&str>) -> Option<Value> {
    for _ in 0..200 {
        let (_, list) = env.call("GET", "/api/admin/environments", admin, None).await;
        let found = list.as_array().unwrap().iter().find(|e| e["subdomain"] == sub).cloned();
        match (&found, want) {
            (None, None) => return None,
            (Some(e), Some(w)) if e["status"] == w => return found,
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("environment {sub} never reached {want:?}");
}

// Info: (20261219 - Luphia) FR-OPS-12、FR-OPS-13：開出環境、經 agent 部署、路由帶節點、刪除
#[tokio::test]
async fn admin_opens_environment_on_isolated_runner() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    let compose = "services:\n  web:\n    image: nginx:1.27\n  cache:\n    image: redis:7\n";
    let body = json!({ "kind": "verify", "compose_yaml": compose, "public_service": "web", "public_port": 80 });

    // Info: (20261219 - Luphia) 沒有節點
    let (st, _) = env.call("POST", "/api/admin/environments", &admin, Some(body.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT);

    let docker = env.dir.join("fake-docker.sh").display().to_string();
    let start = |name: &'static str, check: SelfCheck| {
        let env_ref = &env;
        let docker = docker.clone();
        let admin = admin.clone();
        async move {
            let (_, jt) = env_ref.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
            let opts = Options {
                server: env_ref.base.clone(),
                join_token: Some(jt["token"].as_str().unwrap().to_string()),
                name: name.into(),
                state_dir: env_ref.dir.join(name),
                envs: EnvRunner::new(docker, env_ref.dir.join(name), vec!["1.1.1.1".into()]),
                check,
                ips: Default::default(),
                upgrader: Default::default(),
            };
            let agent = tokio::spawn(async move { run_once(&opts).await });
            let node = wait_node(env_ref, &admin, name, "active").await;
            (agent, node)
        }
    };

    // Info: (20261219 - Luphia) 未通過自我檢查的節點不接環境
    let (plain, node) = start(
        "runner-plain",
        SelfCheck {
            gvisor: true,
            isolation: false,
            buildkit: false,
            reason: Some("防火牆不完整".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(node["specs"]["isolation"], false);
    assert_eq!(node["specs"]["self_check"], "防火牆不完整");
    let (st, e) = env.call("POST", "/api/admin/environments", &admin, Some(body.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");

    let (agent, node) = start(
        "runner-iso",
        SelfCheck {
            gvisor: true,
            isolation: true,
            buildkit: false,
            reason: None,
            ..Default::default()
        },
    )
    .await;
    let node_id = node["id"].as_str().unwrap().to_string();
    assert_eq!(node["specs"]["isolation"], true);

    // Info: (20261219 - Luphia) 權限與輸入檢查
    let (st, _) = env.call("POST", "/api/admin/environments", &member, Some(body.clone())).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    for bad in [
        json!({ "kind": "verify", "compose_yaml": "services:\n  web:\n    build: .\n", "public_service": "web", "public_port": 80 }),
        json!({ "kind": "verify", "compose_yaml": "services:\n  web:\n    image: x\n    privileged: true\n", "public_service": "web", "public_port": 80 }),
        json!({ "kind": "verify", "compose_yaml": compose, "public_service": "nope", "public_port": 80 }),
        json!({ "kind": "dev", "compose_yaml": compose, "public_service": "web", "public_port": 80 }),
        json!({ "kind": "verify", "compose_yaml": compose, "public_service": "web", "public_port": 0 }),
    ] {
        let (st, _) = env.call("POST", "/api/admin/environments", &admin, Some(bad.clone())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
    }

    let (st, e1) = env.call("POST", "/api/admin/environments", &admin, Some(body.clone())).await;
    assert_eq!(st, StatusCode::CREATED, "{e1}");
    let sub = e1["subdomain"].as_str().unwrap().to_string();
    assert_eq!(sub.len(), 16, "verify 環境 16 字元");
    assert_eq!(e1["hostname"], format!("{sub}.caloud.tw"));
    assert_eq!(e1["node"], node_id.as_str());
    assert_eq!(e1["subnet_index"], 0);
    let running = wait_env(&env, &admin, &sub, Some("running")).await.unwrap();
    assert_eq!(
        running["services"],
        // Info: (20261219 - Luphia) ADR 0023：image 為 `up` 之後容器實際的映像（替身 docker 只回報 web）
        json!([{ "name": "web", "ip": "10.240.0.10", "image": "caloud-env/x/web:98b705d01234" }, { "name": "cache", "ip": "10.240.0.11" }])
    );

    // Info: (20261219 - Luphia) Edge 路由：經該節點通道到對外服務的固定 IP
    env.routes.reload(&env.db).await.unwrap();
    let up = env.routes.lookup_route(&format!("{sub}.caloud.tw")).expect("route");
    assert_eq!(up.target, "http://10.240.0.10:80");
    assert_eq!(up.node.as_deref(), Some(node_id.as_str()));
    // Info: (20261219 - Luphia) agent 以 gVisor override 執行 docker compose
    let override_file = env.dir.join(format!("runner-iso/envs/{sub}/caloud.override.yml"));
    assert!(std::fs::read_to_string(override_file).unwrap().contains("runtime: runsc"));
    assert!(env.docker_log().contains(&format!("compose -p caloud-env-{sub}")));

    // Info: (20261219 - Luphia) 第二個環境用下一個網段；production 為 8 字元
    let mut b2 = body.clone();
    b2["kind"] = json!("production");
    let (_, e2) = env.call("POST", "/api/admin/environments", &admin, Some(b2)).await;
    assert_eq!(e2["subnet_index"], 1);
    assert_eq!(e2["subdomain"].as_str().unwrap().len(), 8);
    let (_, nodes) = env.call("GET", "/api/admin/nodes", &admin, None).await;
    let n = nodes.as_array().unwrap().iter().find(|n| n["id"] == node_id.as_str()).unwrap();
    assert_eq!(n["allocated"]["cpu_millis"], 1000, "每個服務保留 250m");

    // Info: (20261219 - Luphia) 刪除：agent 清除後紀錄與路由消失
    let (st, _) = env.call("DELETE", &format!("/api/admin/environments/{sub}"), &admin, None).await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert!(wait_env(&env, &admin, &sub, None).await.is_none());
    assert!(env.routes.lookup_route(&format!("{sub}.caloud.tw")).is_none());
    assert!(env.docker_log().contains("down -v --remove-orphans"));
    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log WHERE action LIKE 'env_%' ORDER BY id")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert_eq!(actions, ["env_create", "env_create", "env_delete"]);
    agent.abort();
    plain.abort();
}

/// Info: (20261219 - Luphia) 驗證的煙霧測試目標（ADR 0020）：回 200
async fn smoke_server() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut c, _)) = l.accept().await {
            let mut buf = [0u8; 512];
            let _ = c.read(&mut buf).await;
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok").await;
        }
    });
    addr
}

async fn wait_deploy(env: &Env, cookie: &str, id: &str, done: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..300 {
        let (_, v) = env.call("GET", &format!("/api/projects/{id}"), cookie, None).await;
        if done(&v["deployment"]) {
            return v["deployment"].clone();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), cookie, None).await;
    panic!("deployment never finished: {}", v["deployment"]);
}

// Info: (20261219 - Luphia) FR-ENV-12（ADR 0018）：確認後部署 → agent 取得原始碼、gVisor BuildKit 建置、啟動 → 健康檢查 → 網址
#[tokio::test]
#[allow(clippy::async_yields_async)] // Info: (20261219 - Luphia) 回傳 agent 的 JoinHandle，測試結束時 abort
async fn project_deploys_to_production_through_runner() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[
            ("package.json", "{\n  \"scripts\": {\n    \"build\": \"next build\",\n    \"start\": \"next start -p 4000\"\n  },\n  \"dependencies\": { \"next\": \"15\" }\n}\n"),
            ("package-lock.json", "{}"),
        ],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    wait_project(&env, &member, &id).await;

    // Info: (20261219 - Luphia) 未確認 → 409
    let path = format!("/api/projects/{id}/deploy");
    let deploy = || env.call("POST", &path, &member, None);
    let (st, e) = deploy().await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("確認"));
    let (st, _) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "web" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    // Info: (20261219 - Luphia) 沒有具備建置環境的節點 → 409
    let start = |name: &'static str, buildkit: bool| {
        let env_ref = &env;
        let admin = admin.clone();
        async move {
            let (_, jt) = env_ref.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
            let mut runner = EnvRunner::new(
                env_ref.dir.join("fake-docker.sh").display().to_string(),
                env_ref.dir.join(name),
                vec!["1.1.1.1".into()],
            );
            runner.git_bin = env_ref.dir.join("fake-git.sh").display().to_string();
            runner.smoke_target = Some(smoke_server().await);
            runner.switch_grace = Duration::ZERO;
            let opts = Options {
                server: env_ref.base.clone(),
                join_token: Some(jt["token"].as_str().unwrap().to_string()),
                name: name.into(),
                state_dir: env_ref.dir.join(name),
                envs: runner,
                check: SelfCheck {
                    gvisor: true,
                    isolation: true,
                    buildkit,
                    reason: None,
                    ..Default::default()
                },
                ips: Default::default(),
                upgrader: Default::default(),
            };
            let agent = tokio::spawn(async move { run_once(&opts).await });
            wait_node(env_ref, &admin, name, "active").await;
            agent
        }
    };
    let nobuild = start("runner-nobuild", false).await;
    let (st, e) = deploy().await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("建置環境"), "{e}");
    let agent = start("runner-build", true).await;
    // Info: (20261220 - Luphia) FR-CI-09 模擬 Docker 提供完整 image ID。
    std::fs::write(env.dir.join("docker.log.artifacts"), "").unwrap();

    // Info: (20261219 - Luphia) ADR 0020：尚未驗證 → 先驗證，通過後部署
    let (st, d) = deploy().await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    assert_eq!(d["verification"]["trigger"], "deploy", "{d}");
    assert_eq!(d["verification"]["deploy_after"], true);

    // Info: (20261225 - Luphia) FR-ENV-12 環境狀態先於路由重載完成。
    let d = wait_deploy(&env, &member, &id, |d| {
        d["status"] == "running"
            && d["subdomain"]
                .as_str()
                .is_some_and(|sub| env.routes.lookup_route(&format!("{sub}.caloud.tw")).is_some())
    })
    .await;
    let sub = d["subdomain"].as_str().unwrap().to_string();
    assert_eq!(sub.len(), 8, "production 8 字元");
    assert_eq!(d["url"], format!("https://{sub}.caloud.tw"));
    assert_eq!(d["commit"], "98b705d0123456789abcdef0123456789abcdef0");
    assert_eq!(d["stage"], "done");
    assert!(d["error"].is_null());
    let stages: Vec<&str> = d["logs"].as_array().unwrap().iter().map(|l| l["stage"].as_str().unwrap()).collect();
    for s in ["fetch", "build", "health"] {
        assert!(stages.contains(&s), "{s}: {}", d["logs"]);
    }
    assert!(d["logs"].to_string().contains("caloud-env/"), "{}", d["logs"]);
    let docker_log = env.docker_log();
    assert!(
        docker_log.contains("--runtime runsc --security-opt seccomp=unconfined --network caloud-build"),
        "{docker_log}"
    );
    assert!(docker_log.contains("caloud-bkcache-trusted-"), "{docker_log}");
    assert!(docker_log.contains("tag sha256:"), "{docker_log}");
    assert!(d["logs"].to_string().contains("晉升已驗證映像"), "{}", d["logs"]);
    assert!(
        !docker_log.contains(&format!("run --rm --name caloud-build-{sub}-web ")),
        "{docker_log}"
    );
    std::fs::remove_file(env.dir.join("docker.log.artifacts")).unwrap();
    let compose = std::fs::read_to_string(env.dir.join(format!("runner-build/envs/{sub}/compose.yml"))).unwrap();
    assert!(compose.contains(&format!("image: caloud-env/{sub}/web:98b705d01234")), "{compose}");
    // Info: (20261219 - Luphia) 路由：經節點通道到對外服務
    let up = env.routes.lookup_route(&format!("{sub}.caloud.tw")).expect("route");
    assert_eq!(up.target, "http://10.240.0.10:4000");

    // Info: (20261220 - Luphia) FR-OPS-39 實際通道採樣，檢查無流量與部署紀錄分隔。
    caloud_api::service::monitor::sample(&env.state).await.unwrap();
    let mon = format!("/api/projects/{id}/monitor");
    let (status, m) = env.call("GET", &mon, &member, None).await;
    assert_eq!(status, StatusCode::OK, "{m}");
    assert_eq!(m["summary"]["samples"], 1, "{m}");
    assert!(m["summary"]["p95"].is_null());
    assert_eq!(m["containers"][1]["service"], "worker", "{m}");
    assert_eq!(m["health"], "degraded");
    // Info: (20261225 - Luphia) FR-OPS-40 實際通道、缺樣與授權邊界。
    assert_eq!(m["history"].as_array().unwrap().len(), 24);
    assert_eq!(m["history"][23], "degraded");
    assert_eq!(m["matrix"][0]["cells"].as_array().unwrap().len(), 24);
    assert_eq!(m["matrix"][0]["cells"][0]["health"], "unknown");
    assert!(m["matrix"].as_array().unwrap().iter().any(|v| v["service"] == "worker"));
    let policy = format!("/api/projects/{id}/recovery");
    let body = json!({"service":"web","enabled":true,"revision":"wrong"});
    assert_eq!(env.call("PUT", &policy, &member, Some(body.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(env.call("PUT", &policy, &admin, Some(body)).await.0, StatusCode::CONFLICT);
    assert_eq!(m["recovery"]["enabled"], false);
    for enabled in [true, false] {
        let body = json!({"service":m["recovery"]["service"],"enabled":enabled,"revision":m["live"]});
        let (code, reply) = env.call("PUT", &policy, &admin, Some(body)).await;
        assert_eq!(code, StatusCode::OK, "{reply}");
        assert_eq!(env.call("GET", &mon, &member, None).await.1["recovery"]["enabled"], enabled);
    }
    assert_eq!(m["summary"]["cpu"], 32.5, "{m}");
    assert_eq!(m["summary"]["memory"], 24.2);
    assert_eq!(m["containers"][0]["points"][47]["cpu"], 32.5);
    assert!(m["containers"][0]["points"][0]["cpu"].is_null());
    sqlx::query("UPDATE project_samples SET at=at-100 WHERE project=?")
        .bind(&id)
        .execute(&env.state.db)
        .await
        .unwrap();
    let (_, stale) = env.call("GET", &mon, &member, None).await;
    assert_eq!(stale["health"], "unknown");
    assert_eq!(stale["summary"]["samples"], 1);
    assert_eq!(
        env.call("GET", &format!("{mon}?hours=48"), &member, None).await.0,
        StatusCode::BAD_REQUEST
    );
    let run: String = sqlx::query_scalar("SELECT id FROM deployments WHERE project=?")
        .bind(&id)
        .fetch_one(&env.state.db)
        .await
        .unwrap();
    let (_, output) = env
        .call("GET", &format!("/api/projects/{id}/deployments/{run}/logs"), &member, None)
        .await;
    assert!(output.to_string().contains("caloud-env/"), "{output}");
    assert_eq!(
        env.call("GET", &format!("/api/projects/{id}/deployments/missing/logs"), &member, None)
            .await
            .1,
        json!([])
    );

    // Info: (20261219 - Luphia) FR-APP-19：容器 log 經節點通道讀取，依時間合併；可只看一個服務
    let logs_url = format!("/api/projects/{id}/logs");
    let (st, lg) = env.call("GET", &logs_url, &member, None).await;
    assert_eq!(st, StatusCode::OK, "{lg}");
    assert_eq!(lg["containers"].as_array().unwrap().len(), 2, "{lg}");
    let worker = &lg["containers"][1];
    assert_eq!(
        (
            worker["service"].as_str(),
            worker["state"].as_str(),
            worker["restarts"].as_u64(),
            worker["exit_code"].as_i64(),
            worker["oom_killed"].as_bool()
        ),
        (Some("worker"), Some("restarting"), Some(3), Some(137), Some(true)),
        "{lg}"
    );
    let text: Vec<&str> = lg["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["line"].as_str().unwrap())
        .collect();
    assert_eq!(text, ["GET / 200", "Task received", "warn: slow"], "{lg}");
    assert_eq!(lg["lines"][2]["stderr"], true);
    assert_eq!(lg["lines"][0]["at"], 1_797_573_721_004_i64);
    assert!(env.docker_log().contains(&format!(
        "ps -a -q --no-trunc --filter label=com.docker.compose.project=caloud-env-{sub}"
    )));
    let (_, lg) = env
        .call("GET", &format!("{logs_url}?service=web&tail=50&since=1797573000"), &member, None)
        .await;
    assert_eq!(lg["lines"].as_array().unwrap().len(), 2, "{lg}");
    assert!(env.docker_log().contains("logs --timestamps --tail 50 --since 1797573000 cid-web"));
    for (q, want) in [
        ("?service=a;b", StatusCode::BAD_REQUEST),
        ("?env=dev", StatusCode::BAD_REQUEST),
        ("?env=staging", StatusCode::CONFLICT),
    ] {
        let (st, e) = env.call("GET", &format!("{logs_url}{q}"), &member, None).await;
        assert_eq!(st, want, "{q}: {e}");
    }
    let (other, _) = env.login(acct(0xc3)).await;
    let (st, _) = env.call("GET", &logs_url, &other, None).await;
    assert!(st == StatusCode::FORBIDDEN || st == StatusCode::NOT_FOUND, "{st}");

    // Info: (20261219 - Luphia) 重新部署沿用同一個子網域；建置失敗時舊版繼續執行、路由不變
    std::fs::write(env.dir.join("docker.fail"), "").unwrap();
    let (st, d2) = deploy().await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(d2["subdomain"], sub.as_str());
    let d2 = wait_deploy(&env, &member, &id, |d| !d["error"].is_null()).await;
    assert_eq!(
        (d2["status"].as_str(), d2["stage"].as_str()),
        (Some("running"), Some("build")),
        "{d2}"
    );
    assert!(env.routes.lookup_route(&format!("{sub}.caloud.tw")).is_some());
    std::fs::remove_file(env.dir.join("docker.fail")).unwrap();
    let (_, before) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(before["deployment"]["strategy"]["mode"], "blue_green", "{}", before["deployment"]);
    // Info: (20270102 - Luphia) FR-OPS-51 第一次失敗須先收回候選槽。第二次刻意延遲掃描以觀察切換後的預留。
    wait_slot(&env, &sub, false).await;
    let hold = env.dir.join("docker.log.hold");
    std::fs::write(&hold, "").unwrap();
    // Info: (20261231 - Luphia) FR-ENV-25 Continuously sample the live route through a real slot handoff.
    let host = format!("{sub}.caloud.tw");
    let samples = async {
        let mut count = 0;
        loop {
            let target = env.routes.lookup(&host).expect("published route disappeared during rollout");
            match target.as_str() {
                "http://10.240.0.10:4000" => count += 1,
                "http://10.240.0.132:4000" => break,
                unexpected => panic!("unexpected deployment target {unexpected}"),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(count > 1);
        count
    };
    let rollout = async {
        assert_eq!(deploy().await.0, StatusCode::ACCEPTED);
        wait_deploy(&env, &member, &id, |d| d["stage"] == "done").await
    };
    let (count, _) = tokio::join!(tokio::time::timeout(Duration::from_secs(10), samples), rollout);
    eprintln!("continuous route samples {}", count.unwrap());
    // Info: (20261219 - Luphia) ADR 0031：藍綠——路由切到 slot B；第一次部署為先停後啟
    let up = env.routes.lookup_route(&format!("{sub}.caloud.tw")).expect("route");
    assert_eq!(up.target, "http://10.240.0.132:4000");
    wait_slot(&env, &sub, true).await;
    let (status, body) = deploy().await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().contains("平行槽"), "{body}");
    std::fs::remove_file(hold).unwrap();
    wait_slot(&env, &sub, false).await;
    let (_, hist) = env.call("GET", &format!("/api/projects/{id}/deployments"), &member, None).await;
    let h = hist.as_array().unwrap();
    assert_eq!(
        (h[0]["strategy"].as_str(), h[0]["status"].as_str()),
        (Some("blue_green"), Some("success")),
        "{hist}"
    );
    let first = h.last().unwrap();
    assert_eq!(
        (first["strategy"].as_str(), first["strategy_reason"].as_str()),
        (Some("recreate"), Some("第一次部署"))
    );
    // Info: (20261219 - Luphia) 設定為一律先停後啟：回到 slot A
    let (st, _) = env
        .call(
            "PATCH",
            &format!("/api/projects/{id}"),
            &member,
            Some(json!({ "deploy_strategy": "recreate" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = env
        .call(
            "PATCH",
            &format!("/api/projects/{id}"),
            &member,
            Some(json!({ "deploy_strategy": "nope" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    deploy().await;
    wait_deploy(&env, &member, &id, |d| d["stage"] == "done" && d["strategy"]["mode"] == "recreate").await;
    let up = env.routes.lookup_route(&format!("{sub}.caloud.tw")).expect("route");
    assert_eq!(up.target, "http://10.240.0.10:4000");
    let (_, hist) = env.call("GET", &format!("/api/projects/{id}/deployments"), &member, None).await;
    assert_eq!(hist[0]["strategy_reason"], "專案設定為一律先停後啟");

    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log WHERE action = 'project_deploy'")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert_eq!(actions.len(), 4);

    // Info: (20261219 - Luphia) 刪除專案：環境一併清除
    let (st, _) = env.call("DELETE", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(wait_env(&env, &admin, &sub, None).await.is_none());
    assert!(env.routes.lookup_route(&format!("{sub}.caloud.tw")).is_none());
    agent.abort();
    nobuild.abort();
}

// Info: (20261219 - Luphia) FR-ENV-05（ADR 0019）：秘密變數加密保存、只寫不讀、部署時以行程環境變數注入；資料庫密碼由平臺產生且不變
#[tokio::test]
async fn project_vars_are_encrypted_and_injected() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[
            (
                "package.json",
                "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\", \"@prisma/client\": \"6\" }\n}\n",
            ),
            ("prisma/schema.prisma", "datasource db {\n  provider = \"postgresql\"\n  url = env(\"PG_URL\")\n}\n"),
            ("src/a.ts", "const s = process.env.SESSION_SECRET;\nconst u = process.env.NEXT_PUBLIC_API_URL;\n"),
        ],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    let lows: Vec<usize> = v["analysis"]["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, f)| f["confidence"] == "low")
        .map(|(i, _)| i)
        .collect();
    let (st, e) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "web", "acknowledged": lows })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{e}");

    let vars = format!("/api/projects/{id}/vars");
    let (st, l) = env.call("GET", &vars, &member, None).await;
    assert_eq!(st, StatusCode::OK, "{l}");
    let item = |l: &Value, n: &str| l["items"].as_array().unwrap().iter().find(|i| i["name"] == n).cloned();
    let ss = item(&l, "SESSION_SECRET").expect("needed var");
    assert_eq!((ss["set"].as_bool(), ss["needed"].as_bool()), (Some(false), Some(true)));
    assert_eq!(item(&l, "NEXT_PUBLIC_API_URL").unwrap()["build_time"], true);

    // Info: (20261219 - Luphia) 權限與輸入檢查
    let (other, o) = env.login(acct(0xc7)).await;
    env.call(
        "PUT",
        &format!("/api/users/{}", o["account"].as_str().unwrap()),
        &admin,
        Some(json!({ "role": "member" })),
    )
    .await;
    let (st, _) = env.call("GET", &vars, &other, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    for bad in [
        json!({ "set": { "1BAD": "x" } }),
        json!({ "set": { "A-B": "x" } }),
        json!({ "set": { "CALOUD_DB_PASSWORD": "x" } }),
        json!({ "env": "dev", "set": { "A": "x" } }),
        json!({ "set": { "BIG": "x".repeat(33 * 1024) } }),
    ] {
        let (st, _) = env.call("PUT", &vars, &member, Some(bad.clone())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (st, l) = env
        .call(
            "PUT",
            &vars,
            &member,
            Some(json!({ "set": { "SESSION_SECRET": "supersecret-value-42", "SHORT": "abc" } })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{l}");
    assert!(!l.to_string().contains("supersecret") && !l.to_string().contains("\"abc\""), "{l}");
    assert_eq!(item(&l, "SESSION_SECRET").unwrap()["hint"], "…e-42");
    assert!(item(&l, "SHORT").unwrap()["hint"].is_null(), "短值不給提示");
    assert_eq!(l["rev"], 1);
    let stored: Vec<String> = sqlx::query_scalar("SELECT value_enc FROM project_vars")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert!(stored.iter().all(|v| v.starts_with("v1:") && !v.contains("supersecret")));

    // Info: (20261219 - Luphia) FR-ENV-20（ADR 0044）：確認的 compose 引用 CALOUD_GEN_*：部署前列為「平臺產生」、未設定
    sqlx::query(
        "UPDATE analyses SET compose = COALESCE(compose, json_extract(result, '$.compose')) || char(10) || '# JWT: ${CALOUD_GEN_JWT_SECRET}' || char(10) \
         WHERE id = (SELECT confirmed_analysis FROM projects WHERE id = ?)",
    )
    .bind(&id)
    .execute(&env.db)
    .await
    .unwrap();
    let (_, l) = env.call("GET", &vars, &member, None).await;
    let g = item(&l, "CALOUD_GEN_JWT_SECRET").expect("listed before first deploy");
    assert_eq!((g["source"].as_str(), g["set"].as_bool()), (Some("generated"), Some(false)));

    // Info: (20261219 - Luphia) Runner 與部署
    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let mut runner = EnvRunner::new(
        env.dir.join("fake-docker.sh").display().to_string(),
        env.dir.join("runner-vars"),
        vec!["1.1.1.1".into()],
    );
    runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
    runner.smoke_target = Some(smoke_server().await);
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: "runner-vars".into(),
        state_dir: env.dir.join("runner-vars"),
        envs: runner,
        check: SelfCheck {
            gvisor: true,
            isolation: true,
            buildkit: true,
            reason: None,
            ..Default::default()
        },
        ips: Default::default(),
        upgrader: Default::default(),
    };
    let agent = tokio::spawn(async move { run_once(&opts).await });
    wait_node(&env, &admin, "runner-vars", "active").await;
    let path = format!("/api/projects/{id}/deploy");
    let (st, d) = env.call("POST", &path, &member, None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    assert!(d["verification"].is_object(), "先驗證：{d}");
    let d = wait_deploy(&env, &member, &id, |d| d["stage"] == "done").await;
    let sub = d["subdomain"].as_str().unwrap().to_string();
    assert_eq!(d["vars_pending"], false);
    assert_eq!(d["missing_vars"], json!(["NEXT_PUBLIC_API_URL"]));
    // Info: (20261219 - Luphia) ADR 0031：第二次起以藍綠在 `<專案>-b` 啟動
    let upenv = |log: &str, project: &str| -> Vec<String> {
        log.lines()
            .filter_map(|l| {
                [format!("UPENV P=caloud-env-{project} "), format!("UPENV P=caloud-env-{project}-b ")]
                    .iter()
                    .find(|p| l.starts_with(p.as_str()))
                    .map(|p| format!("UPENV {}", &l[p.len()..]))
            })
            .collect()
    };
    let first = upenv(&env.docker_log(), &sub);
    assert_eq!(first.len(), 1, "{first:?}");
    let db_pw = first[0].split(" D=").nth(1).unwrap().to_string();
    assert!(
        first[0].starts_with("UPENV S=supersecret-value-42 D=") && db_pw.len() == 32,
        "{first:?}"
    );
    // Info: (20261219 - Luphia) 驗證環境：同樣的用戶變數、另外產生的資料庫密碼（ADR 0020）
    let verify_up: Vec<&str> = env
        .docker_log()
        .lines()
        .filter(|l| l.starts_with("UPENV") && !l.contains(&sub))
        .map(|_| "")
        .collect();
    assert_eq!(verify_up.len(), 1);
    assert!(env
        .docker_log()
        .lines()
        .any(|l| l.starts_with("UPENV") && !l.contains(&sub) && l.contains("S=supersecret-value-42") && !l.contains(&db_pw)));
    // Info: (20261219 - Luphia) override 只列名稱，只給建置的服務；檔案中沒有值
    let ov = std::fs::read_to_string(env.dir.join(format!("runner-vars/envs/{sub}/caloud.override.yml"))).unwrap();
    assert_eq!(ov.matches("environment:").count(), 1, "只有 web：{ov}");
    assert!(ov.contains("- SESSION_SECRET"), "{ov}");
    assert!(!ov.contains("supersecret") && !ov.contains(&db_pw));
    let (_, l) = env.call("GET", &vars, &member, None).await;
    let g = item(&l, "CALOUD_DB_PASSWORD").unwrap();
    assert_eq!((g["source"].as_str(), g["set"].as_bool()), (Some("generated"), Some(true)));
    assert!(g["hint"].is_null());

    // Info: (20261219 - Luphia) 變更後提示重新部署；資料庫密碼不變
    env.call(
        "PUT",
        &vars,
        &member,
        Some(json!({ "set": { "SESSION_SECRET": "rotated-secret-99" }, "unset": ["SHORT"] })),
    )
    .await;
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(v["deployment"]["vars_pending"], true);
    env.call("POST", &path, &member, None).await;
    let d = wait_deploy(&env, &member, &id, |d| d["stage"] == "done" && d["vars_pending"] == false).await;
    assert_eq!(d["vars_pending"], false);
    let second = upenv(&env.docker_log(), &sub);
    assert_eq!(second.last().unwrap(), &format!("UPENV S=rotated-secret-99 D={db_pw}"));

    // Info: (20261219 - Luphia) 稽核只有名稱
    let details: Vec<String> = sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'project_vars' ORDER BY id")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert_eq!(
        details,
        [
            "via=web; production: set SESSION_SECRET,SHORT",
            "via=web; production: set SESSION_SECRET; unset SHORT"
        ]
    );
    // Info: (20261219 - Luphia) FR-ENV-20：第一次部署時產生 CALOUD_GEN_*（平臺產生、加密、不給提示）
    let gen_enc = |name: &'static str| {
        sqlx::query_scalar::<_, String>("SELECT value_enc FROM project_vars WHERE env = 'production' AND name = ? AND generated = 1")
            .bind(name)
            .fetch_one(&env.db)
    };
    let before = gen_enc("CALOUD_GEN_JWT_SECRET").await.unwrap();
    let (_, l) = env.call("GET", &vars, &member, None).await;
    let g = item(&l, "CALOUD_GEN_JWT_SECRET").unwrap();
    assert_eq!((g["source"].as_str(), g["set"].as_bool()), (Some("generated"), Some(true)));
    assert!(g["hint"].is_null());

    // Info: (20261219 - Luphia) 產生隨機值：一般名稱存為用戶變數；CALOUD_GEN_* 重新產生；值不回傳
    let generate = format!("/api/projects/{id}/vars/generate");
    let rev = l["rev"].as_i64().unwrap();
    let (st, l) = env
        .call("POST", &generate, &member, Some(json!({ "name": "JWT_SECRET", "length": 48 })))
        .await;
    assert_eq!(st, StatusCode::OK, "{l}");
    let j = item(&l, "JWT_SECRET").unwrap();
    assert_eq!((j["source"].as_str(), j["set"].as_bool()), (Some("user"), Some(true)));
    assert_eq!(j["hint"].as_str().map(|h| h.chars().count()), Some(5), "末 4 碼提示");
    assert_eq!(l["rev"].as_i64(), Some(rev + 1));
    let (st, _) = env
        .call("POST", &generate, &member, Some(json!({ "name": "CALOUD_GEN_JWT_SECRET" })))
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_ne!(gen_enc("CALOUD_GEN_JWT_SECRET").await.unwrap(), before, "重新產生");
    for (body, why) in [
        (json!({ "name": "CALOUD_DB_PASSWORD" }), "資料庫密碼不可重新產生"),
        (json!({ "name": "CALOUD_OTHER" }), "其他 CALOUD_ 保留"),
        (json!({ "name": "1BAD" }), "名稱格式"),
        (json!({ "name": "A", "length": 8 }), "太短"),
        (json!({ "name": "A", "length": 200 }), "太長"),
        (json!({ "name": "A", "env": "dev" }), "環境"),
    ] {
        let (st, b) = env.call("POST", &generate, &member, Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{why}: {b}");
    }
    let (st, _) = env.call("POST", &generate, &other, Some(json!({ "name": "A" }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'project_vars' AND detail LIKE '%generate JWT_SECRET%'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(n, 1, "稽核只記名稱");

    // Info: (20261219 - Luphia) 刪除專案時一併刪除變數
    env.call("DELETE", &format!("/api/projects/{id}"), &member, None).await;
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM project_vars")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(n, 0);
    agent.abort();
}

// Info: (20261219 - Luphia) ADR 0019：沒有主金鑰時拒絕保存
#[tokio::test]
async fn project_vars_require_master_key() {
    let env = Env::with_master_key(false).await;
    let (_, member) = admin_and_member(&env).await;
    set_repo(&env, &[("index.html", "<h1>x</h1>")]);
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/a/b" })),
        )
        .await;
    let id = p["id"].as_str().unwrap();
    wait_project(&env, &member, id).await;
    let (st, e) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/vars"),
            &member,
            Some(json!({ "set": { "A": "x" } })),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("CALOUD_MASTER_KEY"));
}

async fn wait_verification(env: &Env, cookie: &str, vid: &str) -> Value {
    for _ in 0..400 {
        let (_, v) = env.call("GET", &format!("/api/verifications/{vid}"), cookie, None).await;
        if !["queued", "running"].contains(&v["verification"]["status"].as_str().unwrap_or("running")) {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("verification {vid} never finished");
}

// Info: (20261229 - Luphia) M9-42：Node 專案沒有 start、進入點也不存在 → 解析阻擋項；不能直接確認產生的 compose
#[tokio::test]
async fn analysis_blocks_missing_node_entrypoint() {
    let env = Env::new().await;
    let (_admin, member) = admin_and_member(&env).await;
    set_repo(
        &env,
        &[
            ("package.json", "{\n  \"scripts\": { \"test\": \"node --test\" }\n}\n"),
            ("src/app.js", "x"),
        ],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    let errors = v["analysis"]["result"]["errors"].to_string();
    assert!(errors.contains("index.js"), "{v}");
    let url = format!("/api/projects/{id}/analysis");
    let ack: Vec<usize> = v["analysis"]["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, f)| f["confidence"] == "low")
        .map(|(i, _)| i)
        .collect();
    let (st, e) = env
        .call("PUT", &url, &member, Some(json!({ "public_service": "web", "acknowledged": ack })))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    assert!(e["error"].as_str().unwrap().contains("阻擋項"), "{e}");
    // 編輯 compose（例如改啟動指令）後可以確認
    let compose = v["analysis"]["result"]["compose"]
        .as_str()
        .unwrap()
        .replace("index.js", "src/app.js");
    let (st, e) = env
        .call(
            "PUT",
            &url,
            &member,
            Some(json!({ "public_service": "web", "compose": compose, "acknowledged": ack })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{e}");
}

// Info: (20261229 - Luphia) M9-43：確認的解析是舊版分析器產生的 → 部署前自動重新解析；結果相同沿用確認，不同則要求確認
#[tokio::test]
async fn stale_analysis_is_refreshed_before_deploy() {
    let env = Env::new().await;
    let (_admin, member) = admin_and_member(&env).await;
    set_repo(&env, &[("index.html", "<h1>hi</h1>")]);
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    assert_eq!(v["analysis"]["result"]["revision"], v["analyzer"]["revision"], "{v}");
    let url = format!("/api/projects/{id}");
    let (st, e) = env
        .call("PUT", &format!("{url}/analysis"), &member, Some(json!({ "public_service": "web" })))
        .await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (_, v) = env.call("GET", &url, &member, None).await;
    assert_eq!(v["analyzer"]["stale"], false);
    let first = v["confirmed"]["id"].as_str().unwrap().to_string();
    let count = |env: &Env| {
        let (db, id) = (env.db.clone(), id.clone());
        async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM analyses WHERE project = ?")
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    let age = |env: &Env| {
        let (db, id) = (env.db.clone(), id.clone());
        async move {
            sqlx::query("UPDATE analyses SET result = json_set(result, '$.revision', 'old') WHERE project = ?")
                .bind(id)
                .execute(&db)
                .await
                .unwrap();
        }
    };

    // 1. 分析器更新、解析結果相同：部署前自動重新解析並沿用確認
    age(&env).await;
    let (_, v) = env.call("GET", &url, &member, None).await;
    assert_eq!(v["analyzer"]["stale"], true, "{v}");
    let (_, d) = env.call("POST", &format!("{url}/deploy"), &member, None).await;
    assert!(!d["error"].as_str().unwrap_or_default().contains("解析規則"), "{d}");
    let (_, v) = env.call("GET", &url, &member, None).await;
    assert_eq!(count(&env).await, 2, "{v}");
    assert_ne!(v["confirmed"]["id"].as_str(), Some(first.as_str()));
    assert_eq!(v["confirmed"]["id"], v["analysis"]["id"]);
    assert_eq!(v["confirmed"]["confirmed_via"], "auto");
    assert_eq!(v["analyzer"]["stale"], false);
    let audit: String = sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'project_analyze' ORDER BY rowid DESC LIMIT 1")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert!(audit.contains("via=auto"), "{audit}");
    // 修訂相同：不再重跑
    env.call("POST", &format!("{url}/verify"), &member, None).await;
    assert_eq!(count(&env).await, 2);

    // 2. 分析器更新、解析結果不同：停下來要求確認，舊設定不會被部署
    age(&env).await;
    set_repo(&env, &[("public/index.html", "<h1>hi</h1>")]);
    let (st, d) = env.call("POST", &format!("{url}/deploy"), &member, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{d}");
    assert!(d["error"].as_str().unwrap().contains("解析規則已更新"), "{d}");
    let (_, v) = env.call("GET", &url, &member, None).await;
    assert_eq!(v["project"]["status"], "needs_review");
    assert_ne!(v["confirmed"]["id"], v["analysis"]["id"]);
    assert!(v["analysis"]["result"]["compose"].as_str().unwrap().contains("COPY public/"));
    // 最新一筆已是新分析器產生：不重跑，照一般流程要求確認
    let (st, d) = env.call("POST", &format!("{url}/verify"), &member, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{d}");
    assert!(d["error"].as_str().unwrap().contains("請先確認最新解析設定"), "{d}");
    assert_eq!(count(&env).await, 3);
}

// Info: (20261219 - Luphia) FR-CI-01～04、FR-RPT-01～03、FR-ENV-12（ADR 0020）：驗證、報告、與前次比較、取消、部署關卡、稽核來源
#[tokio::test]
#[allow(clippy::async_yields_async)]
async fn verification_reports_gate_and_compare() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    let pkg = "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\", \"test\": \"jest\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n";
    let leaked = format!("const k = 'AKIA{}';\n", "ABCDEFGHIJKLMNOP");
    set_repo(
        &env,
        &[("package.json", pkg), ("package-lock.json", "{}"), ("src/a.ts", leaked.as_str())],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    assert_eq!(v["analysis"]["result"]["verify"]["test"]["command"], "npm run test");
    let verify = format!("/api/projects/{id}/verify");
    let (st, _) = env.call("POST", &verify, &member, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "未確認不能驗證");
    env.call(
        "PUT",
        &format!("/api/projects/{id}/analysis"),
        &member,
        Some(json!({ "public_service": "web" })),
    )
    .await;

    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    // Info: (20261219 - Luphia) FR-CI-08：首次 up 遇到新占用的 /23，經 WebSocket 改配後重試。
    let docker = env.dir.join("fake-docker.sh");
    let script = std::fs::read_to_string(&docker).unwrap();
    std::fs::write(
        &docker,
        script.replacen(
            "#!/bin/sh",
            r#"#!/bin/sh
dir=$(dirname "$0")
case "$*" in
  'network ls -q --no-trunc') [ -f "$dir/subnets" ] && echo abc; exit 0;;
  'network inspect '*) echo '[{"Subnet":"10.240.0.0/23"}]'; exit 0;;
  *' up -d --wait '*)
    for file in "$@"; do
      case "$file" in *caloud.override.yml) grep subnet "$file" >> "$dir/subnets";; esac
    done
    if [ ! -f "$dir/conflict" ]; then
      touch "$dir/conflict"
      echo 'invalid pool request: Pool overlaps with other one on this address space' >&2
      exit 1
    fi;;
esac"#,
            1,
        ),
    )
    .unwrap();
    let mut runner = EnvRunner::new(
        env.dir.join("fake-docker.sh").display().to_string(),
        env.dir.join("runner-v"),
        vec!["1.1.1.1".into()],
    );
    runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
    runner.smoke_target = Some(smoke_server().await);
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: "runner-v".into(),
        state_dir: env.dir.join("runner-v"),
        envs: runner,
        check: SelfCheck {
            gvisor: true,
            isolation: true,
            buildkit: true,
            reason: None,
            ..Default::default()
        },
        ips: Default::default(),
        upgrader: Default::default(),
    };
    let agent = tokio::spawn(async move { run_once(&opts).await });
    wait_node(&env, &admin, "runner-v", "active").await;

    // Info: (20261219 - Luphia) 1. 有秘密外洩 → 未通過
    let (st, v1) = env.call("POST", &verify, &member, None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v1}");
    assert_eq!((v1["status"].as_str(), v1["trigger"].as_str()), (Some("running"), Some("manual")));
    let vid1 = v1["id"].as_str().unwrap().to_string();
    let d1 = wait_verification(&env, &member, &vid1).await;
    let subnets = std::fs::read_to_string(env.dir.join("subnets")).unwrap();
    assert_eq!(subnets.lines().count(), 2, "{subnets}");
    assert!(subnets.contains("10.240.0.0/24") && subnets.contains("10.240.2.0/24"), "{subnets}");
    assert!(d1["logs"]
        .as_array()
        .unwrap()
        .windows(2)
        .all(|w| w[0]["id"].as_i64().unwrap() < w[1]["id"].as_i64().unwrap()));
    let r1 = &d1["verification"];
    assert_eq!(r1["status"], "failed", "{d1}");
    assert_eq!(r1["counts"]["high"], 1, "{d1}");
    for st in ["fetch", "analyze", "build", "start", "test", "smoke", "logs", "report", "destroy"] {
        assert_eq!(r1["stages"][st], "passed", "{st}: {}", r1["stages"]);
    }
    assert_eq!(r1["stages"]["static"], "failed");
    // Info: (20261220 - Luphia) FR-UI-17 完成後仍能定位失敗階段與該次報告。
    let (_, project) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    let release = &project["operations"]["release"];
    assert_eq!(release["stage"], "static", "{release}");
    assert_eq!(release["issue"]["id"], vid1);
    assert_eq!(release["issue"]["count"], 1);
    let issue = d1["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["rule"] == "secret/aws-access-key")
        .unwrap()
        .clone();
    assert_eq!(
        (issue["file"].as_str(), issue["line"].as_i64(), issue["change"].as_str()),
        (Some("src/a.ts"), Some(1), Some("new"))
    );
    assert!(!d1.to_string().contains("AKIAABCDEFGHIJKLMNOP"), "值遮蔽");
    assert!(
        d1["logs"].as_array().unwrap().iter().any(|l| l["stage"] == "test"),
        "{}",
        d1["logs"]
    );
    // Info: (20261219 - Luphia) 測試在 gVisor 沙箱執行；驗證環境已銷毀、紀錄刪除
    let log = env.docker_log();
    assert!(
        log.contains("--runtime runsc --network caloud-build") && log.contains("sh -c npm ci && npm run test"),
        "{log}"
    );
    let envs_left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM environments WHERE kind = 'verify'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(envs_left, 0);

    // Info: (20261219 - Luphia) 報告：JSON、Markdown（附件）
    let r = env
        .http
        .get(env.url(&format!("/api/verifications/{vid1}/report?format=md")))
        .header("cookie", &member)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.headers()["content-disposition"].to_str().unwrap().contains(".md"));
    let md = r.text().await.unwrap();
    assert!(
        md.contains("# 驗證報告：SwarmStorage") && md.contains("**failed**") && md.contains("AWS"),
        "{md}"
    );
    let r = env
        .http
        .get(env.url(&format!("/api/verifications/{vid1}/report")))
        .header("cookie", &member)
        .send()
        .await
        .unwrap();
    assert!(r.headers()["content-disposition"].to_str().unwrap().contains(".json"));

    // Info: (20261219 - Luphia) FR-MCP-13（ADR 0028）：專案唯讀金鑰讀取驗證結果
    let keys = format!("/api/projects/{id}/keys");
    let (st, k) = env
        .call("POST", &keys, &member, Some(json!({ "name": "Claude Code", "days": 7 })))
        .await;
    assert_eq!(st, StatusCode::CREATED, "{k}");
    let key = k["key"].as_str().unwrap().to_string();
    assert!(key.starts_with("cld_ro_") && k["mcp"]["claude_code"].as_str().unwrap().contains(&key));
    let (_, list) = env.call("GET", &keys, &member, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert!(!list.to_string().contains(&key), "列表不含金鑰");
    let (st, _) = env.call("POST", &keys, &admin, Some(json!({ "name": "x", "days": 0 }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let member_token = env.create_token(&member, "cli").await;
    let st = env
        .http
        .post(env.url(&keys))
        .header("authorization", format!("Bearer {member_token}"))
        .json(&json!({ "name": "x" }))
        .send()
        .await
        .unwrap()
        .status();
    assert!(
        st == StatusCode::FORBIDDEN || st == StatusCode::UNAUTHORIZED,
        "只能從網頁建立：{st}"
    );
    let init = env.rpc(&key, "initialize", json!({ "protocolVersion": "2025-06-18" })).await;
    assert!(init["result"]["instructions"].as_str().unwrap().contains("wait_for_verification"));
    let tl = env.rpc(&key, "tools/list", json!({})).await;
    let names: Vec<&str> = tl["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 7, "{names:?}");
    assert!(names.contains(&"get_issues") && !names.contains(&"list_apps"));
    let denied = env.rpc(&key, "tools/call", json!({ "name": "list_apps", "arguments": {} })).await;
    assert_eq!(denied["error"]["code"], -32602);
    let denied = env
        .rpc(
            &key,
            "tools/call",
            json!({ "name": "get_project_status", "arguments": { "project_id": id } }),
        )
        .await;
    assert_eq!(denied["error"]["code"], -32602, "金鑰不接受 project_id");
    let st = env.tool(&key, "get_project_status", json!({})).await;
    assert_eq!(st["isError"], false, "{st}");
    assert_eq!(st["structuredContent"]["verify_plan"]["test"]["command"], "npm run test", "{st}");
    let gv = env.tool(&key, "get_verification", json!({ "verification_id": vid1 })).await;
    assert_eq!(gv["structuredContent"]["verification"]["failed_stages"], json!(["static"]), "{gv}");
    assert_eq!(gv["structuredContent"]["compare"]["new"], 1, "{gv}");
    let is = env
        .tool(&key, "get_issues", json!({ "verification_id": vid1, "min_severity": "high" }))
        .await;
    let sec = &is["structuredContent"]["issues"][0];
    assert_eq!(sec["rule"], "secret/aws-access-key", "{is}");
    assert!(sec["snippet"].is_null(), "秘密外洩不附片段：{sec}");
    assert!(sec["hint"].as_str().unwrap().contains("撤銷"));
    let lg = env
        .tool(&key, "get_logs", json!({ "verification_id": vid1, "stage": "test", "tail": 5 }))
        .await;
    let lines = lg["structuredContent"]["logs"].as_array().unwrap();
    assert!(
        !lines.is_empty() && lines.len() <= 5 && lines.iter().all(|l| l["stage"] == "test"),
        "{lg}"
    );
    let commit = r1["commit"].as_str().unwrap();
    let w = env.tool(&key, "wait_for_verification", json!({ "commit": &commit[..7] })).await;
    assert_eq!(w["structuredContent"]["done"], true, "{w}");
    let w = env
        .tool(&key, "wait_for_verification", json!({ "commit": "deadbee", "timeout_secs": 1 }))
        .await;
    assert_eq!(w["structuredContent"]["done"], false, "{w}");
    let rp = env.tool(&key, "get_report", json!({ "verification_id": vid1 })).await;
    assert!(rp["structuredContent"]["markdown"].as_str().unwrap().contains("# 驗證報告"));
    // Info: (20261219 - Luphia) 使用者權杖：需帶 project_id，且只能讀自己的專案
    let ut = env
        .tool(&member_token, "list_verifications", json!({ "project_id": id, "limit": 5 }))
        .await;
    assert_eq!(ut["structuredContent"]["verifications"][0]["id"], vid1.as_str(), "{ut}");
    let missing = env
        .rpc(
            &member_token,
            "tools/call",
            json!({ "name": "get_project_status", "arguments": {} }),
        )
        .await;
    assert_eq!(missing["error"]["code"], -32602);
    // Info: (20261219 - Luphia) 撤銷後 401
    let kid = list[0]["id"].as_str().unwrap();
    let (st, _) = env.call("DELETE", &format!("{keys}/{kid}"), &member, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string();
    let (st, _, _) = env.mcp_raw(Some(&key), &body, &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Info: (20261219 - Luphia) 權限
    let (other, o) = env.login(acct(0xd1)).await;
    env.call(
        "PUT",
        &format!("/api/users/{}", o["account"].as_str().unwrap()),
        &admin,
        Some(json!({ "role": "member" })),
    )
    .await;
    let (st, _) = env.call("GET", &format!("/api/verifications/{vid1}"), &other, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = env.call("POST", &verify, &other, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Info: (20261219 - Luphia) 2. 部署關卡：未通過 → 部署改為先驗證；member 不能強制；admin 可強制並留稽核
    let deploy = format!("/api/projects/{id}/deploy");
    let (_, g) = env.call("POST", &deploy, &member, None).await;
    let vid2 = g["verification"]["id"].as_str().unwrap().to_string();
    assert_eq!(wait_verification(&env, &member, &vid2).await["verification"]["status"], "failed");
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert!(v["deployment"].is_null(), "未通過不部署");
    assert_eq!(v["verification"]["verified"], false);
    let (st, _) = env.call("POST", &deploy, &member, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, d) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    assert!(d["subdomain"].is_string(), "{d}");
    wait_deploy(&env, &member, &id, |d| d["stage"] == "done").await;

    // Info: (20261219 - Luphia) 3. 修正後通過：與前次比較 → 已修正
    set_repo(
        &env,
        &[
            ("package.json", pkg),
            ("package-lock.json", "{}"),
            ("src/a.ts", "export const ok = 1;\n"),
        ],
    );
    let (_, v3) = env.call("POST", &verify, &member, None).await;
    let d3 = wait_verification(&env, &member, v3["id"].as_str().unwrap()).await;
    assert_eq!(d3["verification"]["status"], "passed", "{d3}");
    assert_eq!(d3["previous"], vid2.as_str());
    assert!(
        d3["fixed"].as_array().unwrap().iter().any(|i| i["rule"] == "secret/aws-access-key"),
        "{d3}"
    );
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(v["verification"]["verified"], true);
    let (_, list) = env.call("GET", "/api/projects", &member, None).await;
    assert_eq!(list[0]["verify_status"], "passed");
    // Info: (20261219 - Luphia) 已通過 → 直接部署
    let (_, d) = env.call("POST", &deploy, &member, None).await;
    assert!(d["subdomain"].is_string(), "{d}");
    wait_deploy(&env, &member, &id, |d| d["stage"] == "done").await;

    // Info: (20261219 - Luphia) 4. 同分支的新驗證取消舊的；手動取消
    std::fs::write(env.dir.join("docker.slow"), "").unwrap();
    let (_, a) = env.call("POST", &verify, &member, None).await;
    let (_, b) = env.call("POST", &verify, &member, None).await;
    let da = wait_verification(&env, &member, a["id"].as_str().unwrap()).await;
    assert_eq!(da["verification"]["status"], "canceled");
    assert_eq!(da["verification"]["error"], "同分支有新的驗證");
    let bid = b["id"].as_str().unwrap();
    let (st, _) = env.call("POST", &format!("/api/verifications/{bid}/cancel"), &member, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(wait_verification(&env, &member, bid).await["verification"]["status"], "canceled");
    let (st, _) = env.call("POST", &format!("/api/verifications/{bid}/cancel"), &member, None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    // Info: (20261226 - Luphia) FR-CI-10 最新驗證取消，不沿用先前的通過紀錄。
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(v["verification"]["verified"], false);
    std::fs::remove_file(env.dir.join("docker.slow")).unwrap();
    // Info: (20261219 - Luphia) 取消的環境由 agent 清除
    for _ in 0..200 {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM environments WHERE kind = 'verify'")
            .fetch_one(&env.db)
            .await
            .unwrap();
        if n == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM environments WHERE kind = 'verify'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(n, 0);

    // Info: (20261219 - Luphia) 稽核來源（FR-OPS-01）
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT action, detail FROM audit_log WHERE action IN ('project_verify', 'project_deploy') ORDER BY id")
            .fetch_all(&env.db)
            .await
            .unwrap();
    assert!(
        rows.iter().all(|(_, d)| d.as_deref().unwrap_or_default().starts_with("via=")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|(a, d)| a == "project_deploy" && d.as_deref().unwrap_or_default().ends_with(" forced")),
        "{rows:?}"
    );
    agent.abort();
}

// Info: (20261219 - Luphia) ADR 0024（FR-AN-04、FR-AN-12、FR-ENV-15）：設定相同時沿用確認、驗證期間重新確認不影響自動部署、
// Info: (20261219 - Luphia) 部署指定版本與回滾、變數分類與「不需要」、加上 volume、驗證耗時
#[tokio::test]
#[allow(clippy::async_yields_async)]
async fn settings_carry_over_rollback_vars_and_volume() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    let pkg = "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\", \"test\": \"jest\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n";
    let code = "const k = process.env.API_KEY;\nconst m = process.env.MODE || 'dev';\nconst d = process.env.DATA_DIR;\n";
    let files = |extra: &'static str| -> Vec<(&'static str, String)> {
        vec![
            ("package.json", pkg.to_string()),
            ("package-lock.json", "{}".to_string()),
            ("src/a.ts", code.to_string()),
            ("README.md", extra.to_string()),
        ]
    };
    let put_repo = |f: Vec<(&'static str, String)>| {
        let v: Vec<(&str, &str)> = f.iter().map(|(a, b)| (*a, b.as_str())).collect();
        set_repo(&env, &v);
    };
    let head = |c: &str| std::fs::write(env.dir.join("git.head"), format!("{c}\n")).unwrap();
    let c1 = "1111111111111111111111111111111111111111";
    let c2 = "2222222222222222222222222222222222222222";
    let c3 = "3333333333333333333333333333333333333333";
    head(c1);
    put_repo(files("v1"));
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    let env_of = |v: &Value, n: &str| {
        v["analysis"]["result"]["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == n)
            .cloned()
            .unwrap_or_else(|| panic!("{n}"))
    };
    assert_eq!(env_of(&v, "MODE")["optional"], true);
    assert_eq!(env_of(&v, "API_KEY")["optional"], false);
    // Info: (20261219 - Luphia) 用戶在 compose 提供 DATA_DIR
    let mut doc: serde_yaml::Value = serde_yaml::from_str(v["analysis"]["result"]["compose"].as_str().unwrap()).unwrap();
    doc["services"]["web"]["environment"]["DATA_DIR"] = "/app/.data".into();
    doc["volumes"]["archive"] = serde_yaml::Mapping::new().into();
    let edited = serde_yaml::to_string(&doc).unwrap();
    let (st, e) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "web", "compose": edited })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{e}");

    // Info: (20261219 - Luphia) 變數分類：必填、選填、compose 提供；「不需要」
    let vars = format!("/api/projects/{id}/vars");
    let (_, l) = env.call("GET", &vars, &member, None).await;
    let item = |l: &Value, n: &str| l["items"].as_array().unwrap().iter().find(|i| i["name"] == n).cloned().unwrap();
    assert_eq!(item(&l, "MODE")["optional"], true);
    assert_eq!(
        (item(&l, "DATA_DIR")["source"].as_str(), item(&l, "DATA_DIR")["value"].as_str()),
        (Some("compose"), Some("/app/.data"))
    );
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(v["confirmed"]["confirmed_via"], "user");
    // Info: (20261226 - Luphia) FR-CI-11 首次部署前即依目前確認的掛載判斷資料卷。
    assert!(v["deployment"].is_null());
    assert_eq!(v["failover"]["has_volumes"], true);
    let (st, l) = env.call("PUT", &vars, &member, Some(json!({ "ignore": ["API_KEY"] }))).await;
    assert_eq!(st, StatusCode::OK, "{l}");
    assert_eq!(item(&l, "API_KEY")["ignored"], true);
    let (_, l) = env.call("PUT", &vars, &member, Some(json!({ "unignore": ["API_KEY"] }))).await;
    assert_eq!(item(&l, "API_KEY")["ignored"], false);
    let (st, _) = env.call("PUT", &vars, &member, Some(json!({ "ignore": ["1bad"] }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let mut runner = EnvRunner::new(
        env.dir.join("fake-docker.sh").display().to_string(),
        env.dir.join("runner-s"),
        vec!["1.1.1.1".into()],
    );
    runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
    runner.smoke_target = Some(smoke_server().await);
    runner.switch_grace = Duration::from_millis(75);
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: "runner-s".into(),
        state_dir: env.dir.join("runner-s"),
        envs: runner,
        check: SelfCheck {
            gvisor: true,
            isolation: true,
            buildkit: true,
            reason: None,
            ..Default::default()
        },
        ips: Default::default(),
        upgrader: Default::default(),
    };
    let agent = tokio::spawn(async move { run_once(&opts).await });
    wait_node(&env, &admin, "runner-s", "active").await;

    // Info: (20261219 - Luphia) 1. 第一次部署：先驗證，通過後自動部署 c1
    let deploy = format!("/api/projects/{id}/deploy");
    let (_, g) = env.call("POST", &deploy, &member, None).await;
    let vid = g["verification"]["id"].as_str().unwrap_or_else(|| panic!("先驗證 {g}")).to_string();
    let d = wait_verification(&env, &member, &vid).await;
    assert_eq!(d["verification"]["status"], "passed", "{d}");
    assert!(
        d["verification"]["stage_times"]["fetch"][0].is_i64(),
        "{}",
        d["verification"]["stage_times"]
    );
    let dep = wait_deploy(&env, &member, &id, |d| d["running_commit"] == c1).await;
    assert_eq!(dep["missing_vars"], json!(["API_KEY"]), "選填與 compose 提供的不算");

    // Info: (20261219 - Luphia) 2. push（相同設定）：自動沿用確認；驗證期間手動重新確認也不影響自動部署
    head(c2);
    put_repo(files("v2"));
    env.call("POST", &format!("/api/projects/{id}/analysis"), &member, None).await;
    let v = wait_project(&env, &member, &id).await;
    assert_eq!(v["confirmed"]["id"], v["analysis"]["id"], "沿用確認：{v}");
    assert_eq!(v["confirmed"]["confirmed_via"], "auto");
    assert_eq!(v["confirmed"]["compose"].as_str(), Some(edited.as_str()), "沿用編輯過的 compose");
    assert!(v["confirmed_diff"].is_null());
    assert_eq!(v["deployment"]["pending_changes"], false);
    assert!(v["verification"]["avg_secs"].is_i64(), "{}", v["verification"]);
    std::fs::write(env.dir.join("docker.slow"), "").unwrap();
    let (_, g) = env.call("POST", &deploy, &member, None).await;
    let vid2 = g["verification"]["id"].as_str().expect("c2 未驗證").to_string();
    let (st, e) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "web", "compose": edited })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (_, now) = env.call("GET", &format!("/api/verifications/{vid2}"), &member, None).await;
    assert_eq!(now["verification"]["status"], "running", "驗證期間重新確認");
    std::fs::remove_file(env.dir.join("docker.slow")).unwrap();
    let d = wait_verification(&env, &member, &vid2).await;
    assert_eq!(d["verification"]["status"], "passed", "{d}");
    assert!(d["verification"]["deploy_note"].is_null(), "{d}");
    wait_deploy(&env, &member, &id, |d| d["running_commit"] == c2 && d["stage"] == "done").await;
    // Info: (20270102 - Luphia) FR-OPS-51 等原槽回收後再驗版本限制，避免測到的是換版尚未結束。
    let sub = dep["subdomain"].as_str().unwrap();
    wait_slot(&env, sub, false).await;

    // Info: (20261219 - Luphia) 3. 回到 c1；不能部署沒驗證也沒上線過的版本
    let (st, e) = env.call("POST", &deploy, &member, Some(json!({ "commit": c3 }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    let (st, _) = env.call("POST", &deploy, &member, Some(json!({ "commit": "abc" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = env
        .call("POST", &deploy, &admin, Some(json!({ "commit": c1, "force": true })))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    head(c1); // Info: (20261219 - Luphia) 替身 git 只回傳 git.head
    let (st, e) = env.call("POST", &deploy, &member, Some(json!({ "commit": c1 }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{e}");
    wait_deploy(&env, &member, &id, |d| d["running_commit"] == c1 && d["stage"] == "done").await;
    wait_slot(&env, sub, false).await;
    head(c2);
    let (_, h) = env.call("GET", &format!("/api/projects/{id}/deployments"), &member, None).await;
    let rows = h.as_array().unwrap();
    assert!(
        rows.iter()
            .any(|r| r["commit"] == c2 && r["status"] == "success" && r["rollback"] == true),
        "{h}"
    );
    assert!(
        rows.iter().all(|r| !(r["commit"] == c1 && r["rollback"] == true)),
        "線上版本不顯示回到：{h}"
    );
    let analysis: Option<String> =
        sqlx::query_scalar("SELECT analysis FROM deployments WHERE project = ? ORDER BY created_at DESC, rowid DESC LIMIT 1")
            .bind(&id)
            .fetch_one(&env.db)
            .await
            .unwrap();
    assert!(analysis.is_some(), "部署記錄使用的解析");

    // Info: (20261219 - Luphia) 4. 加上 volume：預覽差異 → 寫入確認的 compose；設定改變，需要重新驗證
    let (st, pv) = env
        .call(
            "GET",
            &format!("/api/projects/{id}/volume-fix?service=web&target=/app/.data"),
            &member,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{pv}");
    assert_eq!(pv["volume"], "web-data");
    assert!(pv["after"].as_str().unwrap().contains("web-data:/app/.data") && !pv["before"].as_str().unwrap().contains("web-data"));
    let (st, _) = env
        .call(
            "GET",
            &format!("/api/projects/{id}/volume-fix?service=nope&target=/x"),
            &member,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, r) = env
        .call(
            "POST",
            &format!("/api/projects/{id}/volume-fix"),
            &member,
            Some(json!({ "service": "web", "target": "/app/.data" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert!(r["deployment"].is_null() && r["verification"].is_null(), "預設不部署");
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert!(v["confirmed"]["compose"].as_str().unwrap().contains("web-data:/app/.data"));
    assert_eq!(v["verification"]["verified"], false, "新設定尚未驗證");
    let (_, g) = env.call("POST", &deploy, &member, None).await;
    assert!(g["verification"].is_object(), "{g}");
    wait_verification(&env, &member, g["verification"]["id"].as_str().unwrap()).await;

    // Info: (20261226 - Luphia) FR-CI-10 僅調整驗證檔也要重新確認，禁止以舊設定啟動。
    std::fs::create_dir_all(env.dir.join("gitrepo/.caloud")).unwrap();
    std::fs::write(env.dir.join("gitrepo/.caloud/verify.yml"), "test: {image: node, command: jest}").unwrap();
    env.call("POST", &format!("/api/projects/{id}/analysis"), &member, None).await;
    let changed = wait_project(&env, &member, &id).await;
    assert_eq!(changed["project"]["status"], "needs_review");
    assert_eq!(changed["verification"]["verified"], false);
    assert_eq!(env.call("POST", &deploy, &member, None).await.0, StatusCode::CONFLICT);
    assert_eq!(
        env.call("POST", &format!("/api/projects/{id}/verify"), &member, None).await.0,
        StatusCode::CONFLICT
    );
    // Info: (20261219 - Luphia) 5. 設定改變的推送：不沿用確認，列出差異
    head(c3);
    put_repo(vec![
        (
            "package.json",
            "{\n  \"scripts\": { \"build\": \"vite build\" },\n  \"dependencies\": { \"vite\": \"5\" }\n}\n".to_string(),
        ),
        ("index.html", "<html></html>".to_string()),
    ]);
    env.call("POST", &format!("/api/projects/{id}/analysis"), &member, None).await;
    let v = wait_project(&env, &member, &id).await;
    assert_ne!(v["confirmed"]["id"], v["analysis"]["id"]);
    assert!(v["confirmed_diff"]["before"].is_string(), "{v}");
    assert_eq!(v["deployment"]["pending_changes"], true);

    let audit: Vec<String> =
        sqlx::query_scalar("SELECT COALESCE(detail, '') FROM audit_log WHERE action IN ('project_confirm', 'project_volume_fix')")
            .fetch_all(&env.db)
            .await
            .unwrap();
    assert!(audit.iter().any(|d| d.starts_with("via=auto")), "{audit:?}");
    agent.abort();
}

// Info: (20261219 - Luphia) FR-ENV-16（ADR 0025）：Admin 設專案上限、compose 宣告服務用量、套用到 override
#[tokio::test]
#[allow(clippy::async_yields_async)]
async fn project_resource_limits() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[(
            "package.json",
            "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n",
        )],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    let mut doc: serde_yaml::Value = serde_yaml::from_str(v["analysis"]["result"]["compose"].as_str().unwrap()).unwrap();
    doc["services"]["web"]["mem_limit"] = "2g".into();
    let compose = serde_yaml::to_string(&doc).unwrap();
    let confirm = format!("/api/projects/{id}/analysis");
    let body = json!({ "public_service": "web", "compose": compose });

    // Info: (20261219 - Luphia) 沒有放寬上限：每個服務最多 1 GB
    let (st, e) = env.call("PUT", &confirm, &member, Some(body.clone())).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    assert!(e["error"].as_str().unwrap().contains("聯絡 Admin"), "{e}");
    let limits = format!("/api/projects/{id}/limits");
    let (st, _) = env.call("PUT", &limits, &member, Some(json!({ "memory_mb": 4096 }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = env.call("PUT", &limits, &admin, Some(json!({ "memory_mb": 100 }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, l) = env.call("PUT", &limits, &admin, Some(json!({ "memory_mb": 4096 }))).await;
    assert_eq!(st, StatusCode::OK, "{l}");
    assert_eq!(l["memory_mb"], 4096);
    let (st, e) = env.call("PUT", &confirm, &member, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    let web = v["limits"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["service"] == "web")
        .unwrap()
        .clone();
    assert_eq!(
        (web["memory_mb"].as_u64(), web["declared"].as_bool()),
        (Some(2048), Some(true)),
        "{}",
        v["limits"]
    );
    assert!(v["limits"]["error"].is_null());

    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let mut runner = EnvRunner::new(
        env.dir.join("fake-docker.sh").display().to_string(),
        env.dir.join("runner-l"),
        vec!["1.1.1.1".into()],
    );
    runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
    runner.smoke_target = Some(smoke_server().await);
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: "runner-l".into(),
        state_dir: env.dir.join("runner-l"),
        envs: runner,
        check: SelfCheck {
            gvisor: true,
            isolation: true,
            buildkit: true,
            reason: None,
            ..Default::default()
        },
        ips: Default::default(),
        upgrader: Default::default(),
    };
    let agent = tokio::spawn(async move { run_once(&opts).await });
    wait_node(&env, &admin, "runner-l", "active").await;

    let deploy = format!("/api/projects/{id}/deploy");
    let (st, d) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let sub = d["subdomain"].as_str().unwrap().to_string();
    wait_deploy(&env, &member, &id, |d| d["stage"] == "done").await;
    let o = std::fs::read_to_string(env.dir.join("runner-l/envs").join(&sub).join("caloud.override.yml")).unwrap();
    let ov: serde_yaml::Value = serde_yaml::from_str(&o).unwrap();
    assert_eq!(ov["services"]["web"]["mem_limit"], "2048m", "{o}");
    // Info: (20261219 - Luphia) 排程預留：宣告的 2 GB
    let mem: i64 = sqlx::query_scalar("SELECT memory_bytes FROM environments WHERE subdomain = ?")
        .bind(&sub)
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(mem, 2048 * 1024 * 1024);

    // Info: (20261219 - Luphia) 上限調低後，部署回 409
    env.call("PUT", &limits, &admin, Some(json!({ "memory_mb": null }))).await;
    let (st, e) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert!(v["limits"]["error"].as_str().is_some_and(|e| e.contains("1 GB")), "{}", v["limits"]);
    agent.abort();
}

// Info: (20261219 - Luphia) FR-ENV-17（ADR 0026）：暫停與恢復；暫停期間不部署、路由回 503
#[tokio::test]
#[allow(clippy::async_yields_async)]
async fn project_pause_and_resume() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[(
            "package.json",
            "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n",
        )],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    wait_project(&env, &member, &id).await;
    env.call(
        "PUT",
        &format!("/api/projects/{id}/analysis"),
        &member,
        Some(json!({ "public_service": "web" })),
    )
    .await;
    let pause = format!("/api/projects/{id}/pause");
    let resume = format!("/api/projects/{id}/resume");
    let (st, _) = env.call("POST", &pause, &member, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "還沒有部署");

    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let mut runner = EnvRunner::new(
        env.dir.join("fake-docker.sh").display().to_string(),
        env.dir.join("runner-p"),
        vec!["1.1.1.1".into()],
    );
    runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
    runner.smoke_target = Some(smoke_server().await);
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: "runner-p".into(),
        state_dir: env.dir.join("runner-p"),
        envs: runner,
        check: SelfCheck {
            gvisor: true,
            isolation: true,
            buildkit: true,
            reason: None,
            ..Default::default()
        },
        ips: Default::default(),
        upgrader: Default::default(),
    };
    let agent = tokio::spawn(async move { run_once(&opts).await });
    wait_node(&env, &admin, "runner-p", "active").await;
    let deploy = format!("/api/projects/{id}/deploy");
    let (_, d) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    let host = d["hostname"].as_str().unwrap().to_string();
    let dep = wait_deploy(&env, &member, &id, |d| d["status"] == "running" && d["stage"] == "done").await;
    let commit = dep["running_commit"].as_str().unwrap().to_string();

    // Info: (20261219 - Luphia) 其他人不能暫停
    let (other, o) = env.login(acct(0xd7)).await;
    env.call(
        "PUT",
        &format!("/api/users/{}", o["account"].as_str().unwrap()),
        &admin,
        Some(json!({ "role": "member" })),
    )
    .await;
    let (st, _) = env.call("POST", &pause, &other, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Info: (20261219 - Luphia) 暫停：停止容器、路由標記暫停
    let (st, d) = env.call("POST", &pause, &member, None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    assert_eq!(d["status"], "paused");
    for _ in 0..200 {
        if env.docker_log().lines().any(|l| l.ends_with(" stop")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        env.docker_log().lines().any(|l| l.contains("compose") && l.ends_with(" stop")),
        "{}",
        env.docker_log()
    );
    assert!(env.routes.lookup_route(&host).expect("路由保留").paused);
    let (st, _) = env.call("POST", &pause, &member, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "已經暫停");

    // Info: (20261219 - Luphia) 暫停期間不部署
    let (st, e) = env.call("POST", &deploy, &member, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("暫停"));
    let (st, _) = env.call("POST", &deploy, &member, Some(json!({ "commit": commit }))).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Info: (20261219 - Luphia) 恢復：以原容器啟動
    let (st, d) = env.call("POST", &resume, &member, None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let d = wait_deploy(&env, &member, &id, |d| d["status"] == "running").await;
    assert_eq!(d["running_commit"].as_str(), Some(commit.as_str()));
    assert!(env.docker_log().lines().any(|l| l.contains("compose") && l.ends_with(" start")));
    assert!(!env.routes.lookup_route(&host).unwrap().paused);
    let (st, _) = env.call("POST", &resume, &member, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "沒有暫停");

    let audit: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_log WHERE action IN ('project_pause', 'project_resume') ORDER BY id")
            .fetch_all(&env.db)
            .await
            .unwrap();
    assert_eq!(audit, ["project_pause", "project_resume"]);
    agent.abort();
}

// Info: (20261219 - Luphia) FR-ENV-02（ADR 0032）：staging 部署通過驗證的版本、變數沿用 production 可覆寫、休眠與喚醒、MCP、刪除
#[tokio::test]
async fn staging_deploys_sleeps_and_wakes() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[
            (
                "package.json",
                "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n",
            ),
            ("src/a.ts", "const s = process.env.SESSION_SECRET;\n"),
        ],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    wait_project(&env, &member, &id).await;
    env.call(
        "PUT",
        &format!("/api/projects/{id}/analysis"),
        &member,
        Some(json!({ "public_service": "web" })),
    )
    .await;
    let vars = format!("/api/projects/{id}/vars");
    let (st, l) = env
        .call(
            "PUT",
            &vars,
            &member,
            Some(json!({ "set": { "SESSION_SECRET": "prod-secret-value-1" } })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{l}");

    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let mut runner = EnvRunner::new(
        env.dir.join("fake-docker.sh").display().to_string(),
        env.dir.join("runner-s"),
        vec!["1.1.1.1".into()],
    );
    runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
    runner.smoke_target = Some(smoke_server().await);
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: "runner-s".into(),
        state_dir: env.dir.join("runner-s"),
        envs: runner,
        check: SelfCheck {
            gvisor: true,
            isolation: true,
            buildkit: true,
            reason: None,
            ..Default::default()
        },
        ips: Default::default(),
        upgrader: Default::default(),
    };
    let agent = tokio::spawn(async move { run_once(&opts).await });
    wait_node(&env, &admin, "runner-s", "active").await;
    env.call(
        "POST",
        &format!("/api/projects/{id}/deploy"),
        &admin,
        Some(json!({ "force": true })),
    )
    .await;
    let dep = wait_deploy(&env, &member, &id, |d| d["status"] == "running" && d["stage"] == "done").await;
    let commit = dep["running_commit"].as_str().unwrap().to_string();

    let staging = format!("/api/projects/{id}/staging");
    let wait_staging = |want: &'static str| {
        let (env, member, id) = (&env, member.clone(), id.clone());
        async move {
            for _ in 0..300 {
                let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
                let s = &v["staging"];
                if s["status"] == want && (want != "running" || s["stage"] == "done") {
                    return s.clone();
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
            panic!("staging never {want}: {}", v["staging"]);
        }
    };
    // Info: (20261219 - Luphia) 輸入與版本檢查
    let (st, _) = env.call("POST", &staging, &member, Some(json!({ "commit": "xyz" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, e) = env
        .call("POST", &staging, &member, Some(json!({ "commit": "ab".repeat(20) })))
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "沒有通過驗證：{e}");
    let (st, _) = env
        .call("POST", &staging, &member, Some(json!({ "commit": "ab".repeat(20), "force": true })))
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "force 只給 admin");
    let (st, _) = env.call("DELETE", &staging, &member, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Info: (20261225 - Luphia) FR-ENV-02 強制部署需等歷史紀錄成功，才能以曾上線版本部署至 staging。
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let (_, history) = env.call("GET", &format!("/api/projects/{id}/deployments"), &member, None).await;
            if history[0]["commit"] == commit && history[0]["status"] == "success" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("production deployment history");

    // Info: (20261219 - Luphia) 部署曾上線的版本：12 字元子網域、先停後啟、沿用 production 的變數
    let (st, s) = env.call("POST", &staging, &member, Some(json!({ "commit": commit }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{s}");
    let sub = s["subdomain"].as_str().unwrap().to_string();
    assert_eq!(sub.len(), 12);
    assert_ne!(Some(sub.as_str()), dep["subdomain"].as_str());
    let s = wait_staging("running").await;
    let host = s["hostname"].as_str().unwrap().to_string();
    let ups: Vec<String> = env
        .docker_log()
        .lines()
        .filter(|l| l.starts_with(&format!("UPENV P=caloud-env-{sub} ")))
        .map(str::to_string)
        .collect();
    assert_eq!(ups.len(), 1, "{ups:?}");
    assert!(ups[0].contains("S=prod-secret-value-1"), "{ups:?}");
    assert!(env.docker_log().contains("PLATFORM C=") && env.docker_log().contains("E=staging"));
    let (_, h) = env.call("GET", &format!("/api/projects/{id}/deployments"), &member, None).await;
    let first = &h.as_array().unwrap()[0];
    assert_eq!(
        (first["kind"].as_str(), first["strategy"].as_str()),
        (Some("staging"), Some("recreate"))
    );

    // Info: (20261219 - Luphia) 變數：staging 列出沿用的值，覆寫後只影響 staging
    let item = |l: &Value, n: &str| l["items"].as_array().unwrap().iter().find(|i| i["name"] == n).cloned().unwrap();
    let (st, l) = env.call("GET", &format!("{vars}?env=staging"), &member, None).await;
    assert_eq!(st, StatusCode::OK, "{l}");
    assert_eq!(
        (
            item(&l, "SESSION_SECRET")["set"].as_bool(),
            item(&l, "SESSION_SECRET")["inherited"].as_bool()
        ),
        (Some(true), Some(true))
    );
    let (_, l) = env
        .call(
            "PUT",
            &vars,
            &member,
            Some(json!({ "env": "staging", "set": { "SESSION_SECRET": "staging-secret-value-2" } })),
        )
        .await;
    assert_eq!(item(&l, "SESSION_SECRET")["inherited"], false, "{l}");
    let (_, l) = env.call("GET", &vars, &member, None).await;
    assert_eq!(item(&l, "SESSION_SECRET")["hint"], "…ue-1", "production 不變");
    // Info: (20261219 - Luphia) 上次請求很久以前：重新部署後要重設，不會立刻休眠
    sqlx::query("UPDATE environments SET last_request_at = 1 WHERE kind = 'staging'")
        .execute(&env.db)
        .await
        .unwrap();
    env.call("POST", &staging, &member, Some(json!({ "commit": commit }))).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    wait_staging("running").await;
    let last = env
        .docker_log()
        .lines()
        .rfind(|l| l.starts_with(&format!("UPENV P=caloud-env-{sub} ")))
        .unwrap()
        .to_string();
    assert!(last.contains("S=staging-secret-value-2"), "{last}");

    // Info: (20261219 - Luphia) 休眠：停止容器、路由標記休眠
    caloud_api::service::staging::sweep(&env.state, 3600, true).await.unwrap();
    assert_eq!(wait_staging("running").await["status"], "running", "還沒閒置");
    caloud_api::service::staging::sweep(&env.state, -1, true).await.unwrap();
    wait_staging("sleeping").await;
    for _ in 0..200 {
        if env.docker_log().lines().any(|l| l.contains(&sub) && l.ends_with(" stop")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(env.docker_log().lines().any(|l| l.contains(&sub) && l.ends_with(" stop")));
    assert!(env.routes.lookup_route(&host).expect("路由保留").sleeping);
    assert!(
        !env.routes.lookup_route(dep["hostname"].as_str().unwrap()).unwrap().sleeping,
        "production 不受影響"
    );

    // Info: (20261219 - Luphia) 喚醒：以原容器啟動
    assert!(caloud_api::service::staging::wake(&env.state, &host).await.unwrap());
    assert!(!caloud_api::service::staging::wake(&env.state, &host).await.unwrap(), "只觸發一次");
    let s = wait_staging("running").await;
    assert!(s["last_request_at"].as_i64().is_some());
    assert!(!env.routes.lookup_route(&host).unwrap().sleeping);

    // Info: (20261219 - Luphia) MCP：個人權杖可部署 staging；get_project_status 有 staging
    let token = env.create_token(&member, "cli").await;
    let tl = env.rpc(&token, "tools/list", json!({})).await;
    assert!(tl["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "deploy_staging"));
    let r = env
        .tool(&token, "deploy_staging", json!({ "project_id": id, "commit": "ab".repeat(20) }))
        .await;
    assert_eq!(r["isError"], true, "{r}");
    let r = env
        .tool(&token, "deploy_staging", json!({ "project_id": id, "commit": commit }))
        .await;
    assert_eq!(r["isError"], false, "{r}");
    wait_staging("running").await;
    let st = env.tool(&token, "get_project_status", json!({ "project_id": id })).await;
    assert_eq!(st["structuredContent"]["staging"]["url"], format!("https://{host}"), "{st}");

    // Info: (20261219 - Luphia) 刪除 staging；production 不受影響
    let (st, _) = env.call("DELETE", &staging, &member, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert!(v["staging"].is_null() || v["staging"]["status"] == "destroying", "{}", v["staging"]);
    assert_eq!(v["deployment"]["status"], "running");

    let audit: Vec<(String, String)> = sqlx::query_as(
        "SELECT action, COALESCE(detail, '') FROM audit_log WHERE action LIKE 'project_staging%' OR action LIKE 'staging_%' ORDER BY id",
    )
    .fetch_all(&env.db)
    .await
    .unwrap();
    let actions: Vec<&str> = audit.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(
        actions,
        [
            "project_staging_deploy",
            "project_staging_deploy",
            "staging_sleep",
            "staging_wake",
            "project_staging_deploy",
            "project_staging_delete"
        ]
    );
    assert!(audit[4].1.starts_with("via=mcp"), "{:?}", audit[4]);
    agent.abort();
}

// Info: (20261219 - Luphia) ───────────────────────── Edge TLS 與憑證（ADR 0016） ─────────────────────────

// Info: (20261219 - Luphia) FR-OPS-03、FR-OPS-14：Cloudflare 權杖經驗證後加密保存，只回傳提示；FR-OPS-10、FR-DOM-05、FR-DOM-08：需要的憑證
#[tokio::test]
async fn admin_sets_cloudflare_token_and_certificates_follow_domains() {
    use caloud_api::certs::{wanted, Kind};
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let pool =
        |token: &str| json!({ "root": "caloud.tw", "purposes": ["verify"], "cloudflare_zone": "caloud.tw", "cloudflare_token": token });

    // Info: (20261219 - Luphia) 權杖無效、沒有 zone → 400；member → 403
    let (st, v) = env.call("POST", "/api/admin/domain-pools", &admin, Some(pool("cf-bad"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap_or_default().contains("Invalid API Token"), "{v}");
    let (st, _) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "caloud.tw", "purposes": ["verify"], "cloudflare_token": "cf-good" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = env.call("POST", "/api/admin/domain-pools", &member, Some(pool("cf-good"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(env
        .call("GET", "/api/admin/domain-pools", &admin, None)
        .await
        .1
        .as_array()
        .unwrap()
        .is_empty());

    // Info: (20261219 - Luphia) 設定成功：回應只有提示；資料庫存密文
    let (st, p) = env.call("POST", "/api/admin/domain-pools", &admin, Some(pool("cf-good"))).await;
    assert_eq!(st, StatusCode::CREATED, "{p}");
    assert_eq!(p["cloudflare_token_hint"], "…good");
    assert!(!p.to_string().contains("cf-good"));
    let (enc, zone_id): (String, String) =
        sqlx::query_as("SELECT cloudflare_token_enc, cloudflare_zone_id FROM domain_pools WHERE root = 'caloud.tw'")
            .fetch_one(&env.db)
            .await
            .unwrap();
    assert!(enc.starts_with("v1:") && !enc.contains("cf-good"));
    assert_eq!(zone_id, "zone-caloud");
    let key = env.state.master_key.as_ref().unwrap();
    assert_eq!(key.open("cloudflare_token", "caloud.tw", &enc).unwrap(), b"cf-good");

    // Info: (20261219 - Luphia) 網域池 wildcard（DNS-01）
    let w = wanted(&env.state).await.unwrap();
    assert_eq!(w.len(), 1);
    assert_eq!((w[0].name.as_str(), w[0].kind), ("caloud.tw", Kind::Dns01));
    assert_eq!(w[0].names, vec!["caloud.tw", "*.caloud.tw"]);

    // Info: (20261219 - Luphia) 憑證列表：admin 可看、member 不行
    let (st, certs) = env.call("GET", "/api/admin/certificates", &admin, None).await;
    assert_eq!((st, certs), (StatusCode::OK, json!([])));
    assert_eq!(
        env.call("GET", "/api/admin/certificates", &member, None).await.0,
        StatusCode::FORBIDDEN
    );

    // Info: (20261219 - Luphia) 同一 App 綁多個網域（FR-DOM-08）：已驗證、綁定運作中 App 的網域需要 HTTP-01 憑證；wildcard 涵蓋的不另外申請
    let (_, app) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "compose_yaml": "services: {web: {image: nginx}}" })),
        )
        .await;
    let id = app["id"].as_str().unwrap().to_string();
    env.wait_app_status(&admin, &id, "running").await;
    for host in ["shop.example.com", "www.example.com", "docs.caloud.tw"] {
        let (_, d) = env.call("POST", "/api/domains", &admin, Some(json!({ "hostname": host }))).await;
        env.mock
            .txt
            .lock()
            .unwrap()
            .insert(format!("_caloud-challenge.{host}"), d["verify_token"].as_str().unwrap().to_string());
        assert_eq!(
            env.call("POST", &format!("/api/domains/{host}/verify"), &admin, None).await.0,
            StatusCode::OK
        );
        let (st, _) = env
            .call(
                "PUT",
                &format!("/api/domains/{host}/bind"),
                &admin,
                Some(json!({ "app_id": id, "service": "web", "port": 80 })),
            )
            .await;
        assert_eq!(st, StatusCode::OK);
        assert!(env.routes.lookup(host).is_some(), "{host}");
    }
    let names: Vec<(String, Kind)> = wanted(&env.state).await.unwrap().into_iter().map(|w| (w.name, w.kind)).collect();
    assert_eq!(
        names,
        vec![
            ("caloud.tw".into(), Kind::Dns01),
            ("shop.example.com".into(), Kind::Http01),
            ("www.example.com".into(), Kind::Http01),
        ]
    );

    // Info: (20261219 - Luphia) App 停止 → 不再需要 HTTP-01 憑證
    env.call("POST", &format!("/api/apps/{id}/stop"), &admin, None).await;
    assert_eq!(wanted(&env.state).await.unwrap().len(), 1);

    // Info: (20261219 - Luphia) 換 zone 必須重新輸入權杖；清除權杖後不再申請 wildcard
    let (st, _) = env
        .call(
            "PUT",
            "/api/admin/domain-pools/caloud.tw",
            &admin,
            Some(json!({ "purposes": ["verify"], "cloudflare_zone": "other.tw" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, p) = env
        .call(
            "PUT",
            "/api/admin/domain-pools/caloud.tw",
            &admin,
            Some(json!({ "purposes": ["verify"], "cloudflare_zone": "caloud.tw" })),
        )
        .await;
    assert_eq!((st, &p["cloudflare_token_hint"]), (StatusCode::OK, &json!("…good")));
    let (st, p) = env
        .call(
            "PUT",
            "/api/admin/domain-pools/caloud.tw",
            &admin,
            Some(json!({ "purposes": ["verify"], "cloudflare_zone": "caloud.tw", "cloudflare_token": "" })),
        )
        .await;
    assert_eq!((st, &p["cloudflare_token_hint"]), (StatusCode::OK, &Value::Null));
    assert!(wanted(&env.state).await.unwrap().is_empty());
}

// Info: (20261219 - Luphia) FR-OPS-14：沒有主金鑰時拒絕保存權杖
#[tokio::test]
async fn cloudflare_token_requires_master_key() {
    let env = Env::with_master_key(false).await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (st, v) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "caloud.tw", "purposes": ["verify"], "cloudflare_zone": "caloud.tw", "cloudflare_token": "cf-good" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap_or_default().contains("CALOUD_MASTER_KEY"), "{v}");
    // Info: (20261219 - Luphia) 不帶權杖仍可建立
    let (st, p) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "caloud.tw", "purposes": ["verify"], "cloudflare_zone": "caloud.tw" })),
        )
        .await;
    assert_eq!((st, &p["cloudflare_token_hint"]), (StatusCode::CREATED, &Value::Null));
}

// Info: (20261219 - Luphia) FR-OPS-10、FR-DOM-05：以 Pebble 實際走一次 ACME（DNS-01 經 Cloudflare 替身、HTTP-01）。
// Info: (20261219 - Luphia) 需先啟動 Pebble（PEBBLE_VA_ALWAYS_VALID=1），並設定 PEBBLE_DIRECTORY、PEBBLE_CA：
// Info: (20261219 - Luphia)   PEBBLE_VA_ALWAYS_VALID=1 pebble -config pebble-config.json &
// Info: (20261219 - Luphia)   PEBBLE_DIRECTORY=https://localhost:14000/dir PEBBLE_CA=<pebble.minica.pem> cargo test -p caloud-api -- --ignored pebble
#[tokio::test]
#[ignore]
async fn acme_issues_certificates_with_pebble() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (st, _) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "caloud.test", "purposes": ["verify"], "cloudflare_zone": "caloud.tw", "cloudflare_token": "cf-good" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let (_, app) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "compose_yaml": "services: {web: {image: nginx}}" })),
        )
        .await;
    let id = app["id"].as_str().unwrap().to_string();
    env.wait_app_status(&admin, &id, "running").await;
    let (_, d) = env
        .call("POST", "/api/domains", &admin, Some(json!({ "hostname": "shop.example.test" })))
        .await;
    env.mock.txt.lock().unwrap().insert(
        "_caloud-challenge.shop.example.test".into(),
        d["verify_token"].as_str().unwrap().into(),
    );
    env.call("POST", "/api/domains/shop.example.test/verify", &admin, None).await;
    env.call(
        "PUT",
        "/api/domains/shop.example.test/bind",
        &admin,
        Some(json!({ "app_id": id, "service": "web", "port": 80 })),
    )
    .await;

    caloud_api::certs::scan(&env.state).await.unwrap();
    let (_, certs) = env.call("GET", "/api/admin/certificates", &admin, None).await;
    let certs = certs.as_array().unwrap();
    assert_eq!(certs.len(), 2, "{certs:?}");
    for c in certs {
        assert_eq!(c["status"], "issued", "{c}");
        assert!(c["not_after"].as_i64().unwrap() > caloud_core::now());
    }
    assert!(env.state.certs.resolve("abc.caloud.test").is_some());
    assert!(env.state.certs.resolve("caloud.test").is_some());
    assert!(env.state.certs.resolve("shop.example.test").is_some());
    let (_, doms) = env.call("GET", "/api/domains", &admin, None).await;
    assert_eq!(doms[0]["tls_status"], "issued");
    // Info: (20261219 - Luphia) ACME TXT 用完即刪；帳號金鑰與私鑰權限 0600
    assert!(env
        .mock
        .txt
        .lock()
        .unwrap()
        .get("_acme-challenge.caloud.test")
        .is_none_or(|v| v.is_empty()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let key = env.dir.join("data/certs/staging/caloud.test/key.pem");
        assert_eq!(std::fs::metadata(key).unwrap().permissions().mode() & 0o777, 0o600);
        let acct = env.dir.join("data/acme/staging/account.json");
        assert_eq!(std::fs::metadata(acct).unwrap().permissions().mode() & 0o777, 0o600);
    }

    // Info: (20261219 - Luphia) 已簽發且未近到期 → 不重簽
    let before = env.state.certs.resolve("abc.caloud.test").unwrap().not_after;
    caloud_api::certs::scan(&env.state).await.unwrap();
    assert_eq!(env.state.certs.resolve("abc.caloud.test").unwrap().not_after, before);
}

// Info: (20261219 - Luphia) ───────────────────────── GitHub App 與主控台防護（ADR 0017） ─────────────────────────

fn gh_sig(secret: &str, body: &str) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    format!("sha256={}", hex::encode(ring::hmac::sign(&key, body.as_bytes()).as_ref()))
}

impl Env {
    async fn webhook(&self, event: &str, delivery: &str, body: &Value, secret: &str) -> StatusCode {
        let b = body.to_string();
        self.http
            .post(self.url("/api/github/webhook"))
            .header("x-github-event", event)
            .header("x-github-delivery", delivery)
            .header("x-hub-signature-256", gh_sig(secret, &b))
            .header("content-type", "application/json")
            .body(b)
            .send()
            .await
            .unwrap()
            .status()
    }
}

// Info: (20261219 - Luphia) FR-GH-05、FR-GH-01、FR-GH-02
#[tokio::test]
async fn github_app_install_private_import_and_webhook() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let pem = include_str!("fixtures/github-app-test.pem");
    let wh = "whsec-0123456789abcdef";

    // Info: (20261219 - Luphia) 未設定時無法安裝
    let (st, _) = env.call("GET", "/api/github/install", &member, None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    // Info: (20261219 - Luphia) 後台設定：member 不行；首次缺機密 → 400；私鑰錯誤 → 400；成功只回提示
    let body =
        json!({ "app_id": 5826601, "client_id": "Iv23liTest", "client_secret": "cs-secret", "private_key": pem, "webhook_secret": wh });
    assert_eq!(
        env.call("PUT", "/api/admin/github-app", &member, Some(body.clone())).await.0,
        StatusCode::FORBIDDEN
    );
    let (st, _) = env
        .call(
            "PUT",
            "/api/admin/github-app",
            &admin,
            Some(json!({ "app_id": 5826601, "client_id": "Iv23liTest" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let mut wrong = body.clone();
    wrong["app_id"] = json!(999);
    let (st, v) = env.call("PUT", "/api/admin/github-app", &admin, Some(wrong)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    let (st, info) = env.call("PUT", "/api/admin/github-app", &admin, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{info}");
    assert_eq!(info["slug"], "caloud-test");
    assert_eq!(info["webhook_secret_hint"], "…cdef");
    assert!(!info.to_string().contains("cs-secret") && !info.to_string().contains("PRIVATE KEY"));
    let enc: String = sqlx::query_scalar("SELECT private_key_enc FROM github_app")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert!(enc.starts_with("v1:") && !enc.contains("PRIVATE"));
    // Info: (20261219 - Luphia) 更新時省略機密：維持原值
    let (st, _) = env
        .call(
            "PUT",
            "/api/admin/github-app",
            &admin,
            Some(json!({ "app_id": 5826601, "client_id": "Iv23liTest" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    // Info: (20261219 - Luphia) 安裝：state 一次性且綁定帳號
    let (_, v) = env.call("GET", "/api/github/install", &member, None).await;
    let url = v["url"].as_str().unwrap();
    assert!(url.contains("/ghweb/apps/caloud-test/installations/new?state="), "{url}");
    let state = url.split("state=").nth(1).unwrap().to_string();
    // Info: (20261219 - Luphia) 回呼只轉回主控台，不綁定
    let res = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(env.url(&format!(
            "/api/github/callback?code=good-code&installation_id=42&state={state}&setup_action=install"
        )))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        res.headers()["location"],
        format!("/#github-complete/code=good-code&installation_id=42&state={state}&setup_action=install").as_str()
    );
    // Info: (20261219 - Luphia) 別人不能用這個 state；用錯 code 失敗且 state 作廢
    let done = |code: &str, st: &str| json!({ "code": code, "installation_id": 42, "state": st });
    assert_eq!(
        env.call("POST", "/api/github/complete", &admin, Some(done("good-code", &state)))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        env.call("POST", "/api/github/complete", &member, Some(done("good-code", &state)))
            .await
            .0,
        StatusCode::BAD_REQUEST,
        "state 已作廢"
    );
    let (_, v) = env.call("GET", "/api/github/install", &member, None).await;
    let state = v["url"].as_str().unwrap().split("state=").nth(1).unwrap().to_string();
    let (st, v) = env
        .call("POST", "/api/github/complete", &member, Some(done("bad-code", &state)))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    // Info: (20261219 - Luphia) 安裝不屬於該 GitHub 使用者 → 403
    let (_, v) = env.call("GET", "/api/github/install", &member, None).await;
    let state = v["url"].as_str().unwrap().split("state=").nth(1).unwrap().to_string();
    let (st, _) = env
        .call(
            "POST",
            "/api/github/complete",
            &member,
            Some(json!({ "code": "good-code", "installation_id": 77, "state": state })),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    // Info: (20261219 - Luphia) 成功
    let (_, v) = env.call("GET", "/api/github/install", &member, None).await;
    let state = v["url"].as_str().unwrap().split("state=").nth(1).unwrap().to_string();
    let (st, inst) = env
        .call("POST", "/api/github/complete", &member, Some(done("good-code", &state)))
        .await;
    assert_eq!(st, StatusCode::OK, "{inst}");
    assert_eq!(inst[0]["account_login"], "CAFECA-IO");
    let (_, list) = env.call("GET", "/api/github/installations", &member, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    // Info: (20261219 - Luphia) ADR 0027：組織的其他成員以 OAuth 連結同一個安裝，只看得到自己有權限的儲存庫
    let (bob, b) = env.login(acct(0xb0)).await;
    env.call(
        "PUT",
        &format!("/api/users/{}", b["account"].as_str().unwrap()),
        &admin,
        Some(json!({ "role": "member" })),
    )
    .await;
    let (_, v) = env.call("GET", "/api/github/authorize", &bob, None).await;
    let url = v["url"].as_str().unwrap();
    assert!(url.contains("/ghweb/login/oauth/authorize?client_id=Iv23liTest&state="), "{url}");
    let state = url.split("state=").nth(1).unwrap().to_string();
    let (st, insts) = env
        .call(
            "POST",
            "/api/github/complete",
            &bob,
            Some(json!({ "code": "good-code-b", "state": state })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{insts}");
    assert_eq!(insts[0]["id"], 42);
    let (_, repos) = env.call("GET", "/api/github/installations/42/repositories", &bob, None).await;
    assert_eq!(repos.as_array().unwrap().len(), 1, "{repos}");
    assert_eq!(repos[0]["full_name"], "CAFECA-IO/docs");
    let (st, e) = env
        .call(
            "POST",
            "/api/projects",
            &bob,
            Some(json!({ "installation_id": 42, "repo_full_name": "CAFECA-IO/secret-app" })),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("沒有這個儲存庫的權限"));
    let (st, e) = env
        .call(
            "POST",
            "/api/projects",
            &bob,
            Some(json!({ "installation_id": 42, "repo_full_name": "CAFECA-IO/docs" })),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{e}");
    wait_project(&env, &bob, e["id"].as_str().unwrap()).await;
    // Info: (20261219 - Luphia) 沒有任何安裝的 GitHub 帳號
    let (carol, c) = env.login(acct(0xc0)).await;
    env.call(
        "PUT",
        &format!("/api/users/{}", c["account"].as_str().unwrap()),
        &admin,
        Some(json!({ "role": "member" })),
    )
    .await;
    let (_, v) = env.call("GET", "/api/github/authorize", &carol, None).await;
    let state = v["url"].as_str().unwrap().split("state=").nth(1).unwrap().to_string();
    let (st, _) = env
        .call(
            "POST",
            "/api/github/complete",
            &carol,
            Some(json!({ "code": "good-code-c", "state": state })),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (st, _) = env.call("GET", "/api/github/installations/42/repositories", &carol, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    // Info: (20261219 - Luphia) 移除自己的連結：只影響自己；不能移除他人的（admin 可以）
    let (st, _) = env
        .call(
            "DELETE",
            &format!("/api/github/installations/42/link?account={}", c["account"].as_str().unwrap()),
            &bob,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = env.call("DELETE", "/api/github/installations/42/link", &bob, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, list) = env.call("GET", "/api/github/installations", &bob, None).await;
    assert!(list.as_array().unwrap().is_empty());
    let (_, list) = env.call("GET", "/api/github/installations", &member, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "其他成員不受影響");

    // Info: (20261219 - Luphia) 儲存庫列表
    let (st, repos) = env.call("GET", "/api/github/installations/42/repositories", &member, None).await;
    assert_eq!(st, StatusCode::OK, "{repos}");
    assert_eq!(repos[0]["full_name"], "CAFECA-IO/docs");
    assert_eq!(repos[1]["private"], true);
    assert_eq!(repos[1]["description"], "內部工具");
    assert_eq!(repos[1]["pushed_at"], 1_796_112_000);
    assert!(repos[0]["description"].is_null() && repos[0]["pushed_at"].is_null(), "{repos}");

    // Info: (20261219 - Luphia) 以安裝匯入私有儲存庫：權杖只經環境變數給 git
    std::fs::write(env.dir.join("gitrepo/index.html"), "<h1>hi</h1>").unwrap();
    let (st, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "installation_id": 42, "repo_full_name": "CAFECA-IO/secret-app" })),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{p}");
    assert_eq!(p["repo_full_name"], "CAFECA-IO/secret-app");
    assert_eq!(p["name"], "secret-app");
    let pid = p["id"].as_str().unwrap().to_string();
    wait_project(&env, &member, &pid).await;
    let log = std::fs::read_to_string(env.dir.join("git.log")).unwrap();
    let fetch = log.lines().find(|l| l.contains(" fetch ") && l.contains("secret-app")).unwrap();
    assert!(
        fetch.ends_with("[auth=Authorization: Basic eC1hY2Nlc3MtdG9rZW46aW5zdC10b2stNDI=]"),
        "{fetch}"
    );
    assert!(
        !log.lines().any(|l| l.split(" [auth=").next().unwrap().contains("inst-tok")),
        "權杖不在參數中"
    );
    // Info: (20261219 - Luphia) 別人的安裝不能匯入
    let (st, _) = env
        .call(
            "POST",
            "/api/projects",
            &admin,
            Some(json!({ "installation_id": 999, "repo_full_name": "a/b" })),
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Info: (20261219 - Luphia) webhook：簽章錯誤 → 401；push 到預設分支 → 重新解析；重送不重複
    let push = json!({ "ref": "refs/heads/main", "installation": { "id": 42 },
        "repository": { "full_name": "CAFECA-IO/secret-app", "default_branch": "main" } });
    assert_eq!(
        env.webhook("push", "d-1", &push, "wrong-secret-0000").await,
        StatusCode::UNAUTHORIZED
    );
    let before = log.lines().filter(|l| l.contains(" fetch ")).count();
    assert_eq!(env.webhook("push", "d-1", &push, wh).await, StatusCode::OK);
    wait_project(&env, &member, &pid).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    wait_project(&env, &member, &pid).await;
    assert_eq!(env.webhook("push", "d-1", &push, wh).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let log = std::fs::read_to_string(env.dir.join("git.log")).unwrap();
    assert_eq!(log.lines().filter(|l| l.contains(" fetch ")).count(), before + 1, "重送不重複解析");
    // Info: (20261219 - Luphia) 其他分支的 push 不觸發
    let mut other = push.clone();
    other["ref"] = json!("refs/heads/feature");
    assert_eq!(env.webhook("push", "d-2", &other, wh).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let log = std::fs::read_to_string(env.dir.join("git.log")).unwrap();
    assert_eq!(log.lines().filter(|l| l.contains(" fetch ")).count(), before + 1);
    // Info: (20261219 - Luphia) 移除安裝
    let del = json!({ "action": "deleted", "installation": { "id": 42 } });
    assert_eq!(env.webhook("installation", "d-3", &del, wh).await, StatusCode::OK);
    let (_, list) = env.call("GET", "/api/github/installations", &member, None).await;
    assert!(list.as_array().unwrap().is_empty());
}

// Info: (20261219 - Luphia) M2-07（NFR-SEC-01）：Origin、速率限制、安全標頭
#[tokio::test]
async fn public_console_guard() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    // Info: (20261219 - Luphia) 跨站 Origin 的寫入 → 403；同源 → 正常
    let post = |origin: &str| {
        env.http
            .post(env.url("/api/tokens"))
            .header("cookie", &admin)
            .header("origin", origin)
            .json(&json!({ "name": "x" }))
            .send()
    };
    assert_eq!(post("https://evil.example").await.unwrap().status(), StatusCode::FORBIDDEN);
    assert_eq!(post(&env.origin).await.unwrap().status(), StatusCode::CREATED);
    // Info: (20261219 - Luphia) 速率限制：經 Edge（X-Forwarded-For）的登入 nonce 每分鐘 20 次
    let mut last = StatusCode::OK;
    for _ in 0..21 {
        last = env
            .http
            .post(env.url("/api/auth/nonce"))
            .header("x-forwarded-for", "203.0.113.50")
            .send()
            .await
            .unwrap()
            .status();
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    // Info: (20261219 - Luphia) 其他 IP 不受影響；本機直接連線不限速
    let ok = env
        .http
        .post(env.url("/api/auth/nonce"))
        .header("x-forwarded-for", "203.0.113.51")
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    // Info: (20261219 - Luphia) 安全標頭
    let res = env.http.get(env.url("/")).send().await.unwrap();
    let h = res.headers();
    assert_eq!(h["x-frame-options"], "DENY");
    assert_eq!(h["x-content-type-options"], "nosniff");
    let csp = h["content-security-policy"].to_str().unwrap();
    assert!(
        csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"),
        "{csp}"
    );
    let res = env.http.get(env.url("/api/me")).header("cookie", &admin).send().await.unwrap();
    assert!(res.headers().get("content-security-policy").is_none());
    assert_eq!(res.headers()["x-content-type-options"], "nosniff");
}

// Info: (20261219 - Luphia) ───────────────────────── Checks、PR 驗證、建置配額、發布前任務（ADR 0021） ─────────────────────────

async fn wait_deploys(env: &Env, n: usize) -> Vec<(String, Value)> {
    for _ in 0..400 {
        let v = env.mock.deploys.lock().unwrap().clone();
        if v.len() >= n {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("GitHub deployments: {:?}", env.mock.deploys.lock().unwrap());
}

async fn wait_gh(env: &Env, n: usize) -> Vec<(String, String, Value)> {
    for _ in 0..400 {
        let v = env.mock.gh.lock().unwrap().clone();
        if v.len() >= n {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("GitHub calls: {:?}", env.mock.gh.lock().unwrap());
}

// Info: (20261219 - Luphia) FR-GH-03、FR-CI-06、FR-CI-07、FR-ENV-08
#[tokio::test]
#[allow(clippy::async_yields_async)]
async fn checks_pr_quota_and_release_tasks() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    // Info: (20261219 - Luphia) GitHub App 與安裝
    let wh = "whsec-0123456789abcdef";
    let body = json!({ "app_id": 5826601, "client_id": "Iv23liTest", "client_secret": "cs-secret",
        "private_key": include_str!("fixtures/github-app-test.pem"), "webhook_secret": wh });
    assert_eq!(env.call("PUT", "/api/admin/github-app", &admin, Some(body)).await.0, StatusCode::OK);
    let (_, v) = env.call("GET", "/api/github/install", &member, None).await;
    let state = v["url"].as_str().unwrap().split("state=").nth(1).unwrap().to_string();
    let (st, inst) = env
        .call(
            "POST",
            "/api/github/complete",
            &member,
            Some(json!({ "code": "good-code", "installation_id": 42, "state": state })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{inst}");

    // Info: (20261219 - Luphia) Prisma 且有 migrations → 發布前任務
    set_repo(
        &env,
        &[
            (
                "package.json",
                "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\", \"@prisma/client\": \"6\" }\n}\n",
            ),
            ("package-lock.json", "{}"),
            ("prisma/schema.prisma", "datasource db {\n  provider = \"postgresql\"\n  url = env(\"PG_URL\")\n}\n"),
            ("prisma/migrations/0001_init/migration.sql", "CREATE TABLE a (id int);\n"),
            ("src/a.ts", "const s = process.env.SESSION_SECRET;\n"),
        ],
    );
    let (st, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "installation_id": 42, "repo_full_name": "CAFECA-IO/secret-app" })),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{p}");
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    let release = &v["analysis"]["result"]["verify"]["release"];
    assert_eq!(release[0]["command"], "npx prisma migrate deploy", "{release}");
    let lows: Vec<usize> = v["analysis"]["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, f)| f["confidence"] == "low")
        .map(|(i, _)| i)
        .collect();
    // Info: (20261231 - Luphia) FR-ENV-26 實際保留自訂相依設定，經確認、PR 驗證再由 main 推送觸發背景服務交接。
    let mut compose: serde_yaml::Value = serde_yaml::from_str(v["analysis"]["result"]["compose"].as_str().unwrap()).unwrap();
    compose["services"]["cron"] = serde_yaml::from_str("{image: helper:v1, depends_on: [web], x-caloud: {follow_slot: true}}").unwrap();
    let custom = serde_yaml::to_string(&compose).unwrap();
    let (st, e) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": "web", "acknowledged": lows,"compose":custom })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (st, l) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/vars"),
            &member,
            Some(json!({ "set": { "SESSION_SECRET": "supersecret-pr-guard" } })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{l}");

    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let mut runner = EnvRunner::new(
        env.dir.join("fake-docker.sh").display().to_string(),
        env.dir.join("runner-c"),
        vec!["1.1.1.1".into()],
    );
    runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
    runner.smoke_target = Some(smoke_server().await);
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: "runner-c".into(),
        state_dir: env.dir.join("runner-c"),
        envs: runner,
        check: SelfCheck {
            gvisor: true,
            isolation: true,
            buildkit: true,
            reason: None,
            ..Default::default()
        },
        ips: Default::default(),
        upgrader: Default::default(),
    };
    let agent = tokio::spawn(async move { run_once(&opts).await });
    wait_node(&env, &admin, "runner-c", "active").await;

    // Info: (20261219 - Luphia) 1. 專案分支驗證 → 建立並完成 Check；驗證時執行發布前任務（含用戶變數）
    let verify = format!("/api/projects/{id}/verify");
    let (st, v1) = env.call("POST", &verify, &member, None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v1}");
    let vid1 = v1["id"].as_str().unwrap().to_string();
    let d1 = wait_verification(&env, &member, &vid1).await;
    assert_eq!(d1["verification"]["status"], "passed", "{d1}");
    let calls = wait_gh(&env, 2).await;
    assert_eq!(calls[0].0, "POST");
    assert_eq!(calls[0].1, "/gh/repos/CAFECA-IO/secret-app/check-runs");
    assert_eq!(
        (
            calls[0].2["name"].as_str(),
            calls[0].2["status"].as_str(),
            calls[0].2["external_id"].as_str()
        ),
        (Some("Caloud 驗證"), Some("in_progress"), Some(vid1.as_str()))
    );
    assert!(calls[0].2["details_url"]
        .as_str()
        .unwrap()
        .ends_with(&format!("/verifications/{vid1}")));
    assert_eq!(
        (calls[1].0.as_str(), calls[1].1.as_str()),
        ("PATCH", "/gh/repos/CAFECA-IO/secret-app/check-runs/7001")
    );
    assert_eq!(calls[1].2["conclusion"], "success", "{:?}", calls[1]);
    let log = env.docker_log();
    assert!(
        log.contains("run --rm -T web sh -c npx prisma migrate deploy") && log.contains("RUNENV S=supersecret-pr-guard"),
        "{log}"
    );

    // Info: (20261219 - Luphia) 2. 部署：先以 next 設定執行發布前任務，成功才 up
    let deploy = format!("/api/projects/{id}/deploy");
    let (st, d) = env.call("POST", &deploy, &member, None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    wait_deploy(&env, &member, &id, |d| d["stage"] == "done").await;
    let log = env.docker_log();
    let lines: Vec<&str> = log.lines().collect();
    let run = lines
        .iter()
        .rposition(|l| l.contains("compose.next.yml") && l.contains(" run --rm -T web"))
        .expect("release with next files");
    let up = lines.iter().rposition(|l| l.contains(" up ")).unwrap();
    assert!(run < up, "{log}");
    // Info: (20261219 - Luphia) ADR 0023：執行中版本、實際映像、平臺變數、部署紀錄、Edge 標頭、GitHub Deployments
    let a = "98b705d0123456789abcdef0123456789abcdef0";
    let (_, pv) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    let d = &pv["deployment"];
    assert_eq!(
        (d["running_commit"].as_str(), d["target_commit"].as_str()),
        (Some(a), Some(a)),
        "{d}"
    );
    assert!(d["deployed_at"].as_i64().is_some(), "{d}");
    assert_eq!(d["services"][0]["commit"], "98b705d01234", "{d}");
    assert_eq!(d["branch_commit"], a);
    assert!(log.contains(&format!("PLATFORM C={a} E=production")), "{log}");
    let host = d["hostname"].as_str().unwrap().to_string();
    assert_eq!(env.routes.lookup_route(&host).unwrap().commit.as_deref(), Some("98b705d"));
    let (_, h) = env.call("GET", &format!("/api/projects/{id}/deployments"), &member, None).await;
    assert_eq!(
        (h[0]["status"].as_str(), h[0]["trigger"].as_str()),
        (Some("success"), Some("manual")),
        "{h}"
    );
    let calls = wait_deploys(&env, 3).await;
    assert_eq!(calls[0].0, "/gh/repos/CAFECA-IO/secret-app/deployments");
    assert_eq!(
        (calls[0].1["ref"].as_str(), calls[0].1["environment"].as_str()),
        (Some(a), Some("production"))
    );
    assert_eq!(calls[1].0, "/gh/repos/CAFECA-IO/secret-app/deployments/5001/statuses");
    assert_eq!(calls[1].1["state"], "in_progress");
    assert_eq!(calls[2].1["state"], "success");
    assert_eq!(calls[2].1["environment_url"], format!("https://{host}"));
    // Info: (20261219 - Luphia) 關閉版本標頭
    let (st, _) = env
        .call(
            "PATCH",
            &format!("/api/projects/{id}"),
            &member,
            Some(json!({ "commit_header": false })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(env.routes.lookup_route(&host).unwrap().commit.is_none());
    env.call(
        "PATCH",
        &format!("/api/projects/{id}"),
        &member,
        Some(json!({ "commit_header": true })),
    )
    .await;
    assert!(env.routes.lookup_route(&host).unwrap().commit.is_some());

    // Info: (20261219 - Luphia) 新 commit 的發布前任務失敗 → 回報 release 階段失敗，不 up，舊版繼續執行，執行中版本不變
    let b = "b".repeat(40);
    std::fs::write(env.dir.join("git.head"), &b).unwrap();
    env.call("POST", &format!("/api/projects/{id}/analysis"), &member, None).await;
    wait_project(&env, &member, &id).await;
    std::fs::write(env.dir.join("release.fail"), "").unwrap();
    let ups = env.docker_log().lines().filter(|l| l.contains(" up ")).count();
    let (st, r) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{r}");
    let d = wait_deploy(&env, &member, &id, |d| {
        d["stage"] == "release" && d["error"].is_string() && d["in_progress"] == false
    })
    .await;
    assert_eq!(d["status"], "running", "舊版繼續執行：{d}");
    assert!(d["error"].as_str().unwrap().contains("發布前任務"), "{d}");
    assert_eq!(
        (d["target_commit"].as_str(), d["running_commit"].as_str()),
        (Some(b.as_str()), Some(a)),
        "{d}"
    );
    assert_eq!(env.routes.lookup_route(&host).unwrap().commit.as_deref(), Some("98b705d"));
    let (_, h) = env.call("GET", &format!("/api/projects/{id}/deployments"), &member, None).await;
    assert_eq!(
        (
            h[0]["status"].as_str(),
            h[0]["stage"].as_str(),
            h[0]["trigger"].as_str(),
            h[0]["commit"].as_str()
        ),
        (Some("failure"), Some("release"), Some("forced"), Some(b.as_str())),
        "{h}"
    );
    let calls = wait_deploys(&env, 6).await;
    assert_eq!(calls[5].1["state"], "failure");
    assert!(calls[5].1["description"].as_str().unwrap().contains("仍執行舊版"), "{:?}", calls[5]);
    std::fs::remove_file(env.dir.join("git.head")).unwrap();
    assert_eq!(env.docker_log().lines().filter(|l| l.contains(" up ")).count(), ups);
    let prod: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM environments WHERE project = ? AND kind = 'production' AND status = 'running'")
            .bind(&id)
            .fetch_one(&env.db)
            .await
            .unwrap();
    assert_eq!(prod, 1, "舊版保留");
    std::fs::remove_file(env.dir.join("release.fail")).unwrap();

    // Info: (20261219 - Luphia) 3. PR webhook：base 為專案分支 → PR 驗證；不注入用戶變數、不部署；留言只新增一次
    let deploys: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM deploy_logs")
        .fetch_one(&env.db)
        .await
        .unwrap();
    let before = env.docker_log().len();
    let pr = |action: &str, sha: &str, base: &str| {
        json!({ "action": action, "number": 5, "installation": { "id": 42 },
            "repository": { "full_name": "CAFECA-IO/secret-app", "default_branch": "main" },
            "pull_request": { "number": 5, "head": { "sha": sha, "ref": "feature" }, "base": { "ref": base } } })
    };
    let gate = Arc::new(tokio::sync::Notify::new());
    *env.mock.check_gate.lock().unwrap() = Some(gate.clone());
    let sha1 = "1".repeat(40);
    // Info: (20261219 - Luphia) 其他 base 不觸發
    assert_eq!(
        env.webhook("pull_request", "p-0", &pr("opened", &sha1, "dev"), wh).await,
        StatusCode::OK
    );
    std::fs::write(env.dir.join("git.head"), &sha1).unwrap();
    assert_eq!(
        env.webhook("pull_request", "p-1", &pr("opened", &sha1, "main"), wh).await,
        StatusCode::OK
    );
    let pr_run = |n: usize| {
        let env = &env;
        let member = member.clone();
        let id = id.clone();
        async move {
            for _ in 0..400 {
                let (_, l) = env.call("GET", &format!("/api/projects/{id}/verifications"), &member, None).await;
                let runs: Vec<Value> = l.as_array().unwrap().iter().filter(|r| r["trigger"] == "pr").cloned().collect();
                if runs.len() >= n {
                    return runs[0].clone();
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("no PR verification");
        }
    };
    let r = pr_run(1).await;
    assert_eq!(r["branch"], "pr/5");
    assert_eq!(r["pr_number"], 5);
    assert_eq!(r["commit"], sha1.as_str());
    assert_eq!(r["deploy_after"], false);
    let dr = wait_verification(&env, &member, r["id"].as_str().unwrap()).await;
    assert_eq!(dr["verification"]["status"], "passed", "{dr}");
    gate.notify_one();
    let calls = wait_gh(&env, 5).await;
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.0 == "PATCH" && c.1.ends_with("/check-runs/7001") && c.2["conclusion"] == "success")
            .count(),
        2
    );
    let comment = calls.iter().find(|c| c.1.ends_with("/issues/5/comments")).expect("PR comment");
    assert_eq!(comment.0, "POST");
    assert!(
        comment.2["body"].as_str().unwrap().contains(r["id"].as_str().unwrap()),
        "{:?}",
        comment.2
    );
    let pr_log = env.docker_log()[before..].to_string();
    assert!(pr_log.contains("RUNENV S=\n"), "PR 驗證也執行發布前任務：{pr_log}");
    assert!(!pr_log.contains("bkcache-trusted-") && !pr_log.contains(":/caloud-cache") && !pr_log.contains("caloud-env/cache-"));
    assert!(!pr_log.contains("supersecret-pr-guard"), "PR 驗證不注入用戶變數：{pr_log}");
    // Info: (20261219 - Luphia) 新 commit：更新同一則留言
    let sha2 = "2".repeat(40);
    std::fs::write(env.dir.join("git.head"), &sha2).unwrap();
    assert_eq!(
        env.webhook("pull_request", "p-2", &pr("synchronize", &sha2, "main"), wh).await,
        StatusCode::OK
    );
    let r2 = pr_run(2).await;
    assert_eq!(r2["commit"], sha2.as_str());
    wait_verification(&env, &member, r2["id"].as_str().unwrap()).await;
    let calls = wait_gh(&env, 8).await;
    let comments: Vec<_> = calls.iter().filter(|c| c.1.contains("/issues/")).collect();
    assert_eq!(comments.iter().filter(|c| c.0 == "POST").count(), 1, "{comments:?}");
    assert!(comments.iter().any(|c| c.0 == "PATCH" && c.1.ends_with("/issues/comments/9001")));
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM deploy_logs")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(after, deploys, "PR 驗證不部署");

    // Info: (20261231 - Luphia) FR-ENV-25 Exercise push → verification → automatic handoff over the agent channel.
    let next = "c".repeat(40);
    std::fs::write(env.dir.join("git.head"), &next).unwrap();
    let push = json!({ "ref": "refs/heads/main", "after": next, "installation": { "id": 42 },
        "repository": { "full_name": "CAFECA-IO/secret-app", "default_branch": "main" } });
    assert_eq!(env.webhook("push", "switch-1", &push, wh).await, StatusCode::OK);
    let old = env.routes.lookup(&host).unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let route = env
                .routes
                .lookup_route(&host)
                .expect("automatic deployment withdrew the live route");
            if route.commit.as_deref() == Some("ccccccc") {
                assert_ne!(route.target, old);
                break;
            }
            assert_eq!(route.target, old);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("automatic blue-green deployment did not finish");
    let rollout = env.docker_log();
    let log = &rollout[before..];
    let (_, rest) = log.split_once(" stop cron").unwrap_or_else(|| panic!("missing handoff: {log}"));
    assert!(rest.contains(" up -d --wait --no-deps cron"), "{rest}");
    assert!(log.contains(" run --rm -T --no-deps web"), "{log}");
    let (_, active) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    let updated = &active["deployment"]["services"];
    assert!(
        updated.as_array().unwrap().iter().any(|service| service["name"] == "cron"),
        "{updated}"
    );
    std::fs::remove_file(env.dir.join("git.head")).unwrap();

    // Info: (20261219 - Luphia) 4. 建置配額：member 不能改；達上限 → verify、deploy 回 409
    let settings = json!({ "cpus": 2, "memory_mb": 4096, "minutes_monthly": 1 });
    assert_eq!(
        env.call("PUT", "/api/admin/build-settings", &member, Some(settings.clone()))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (st, _) = env
        .call(
            "PUT",
            "/api/admin/build-settings",
            &admin,
            Some(json!({ "cpus": 99, "memory_mb": 4096, "minutes_monthly": 1 })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, b) = env.call("PUT", "/api/admin/build-settings", &admin, Some(settings)).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let owner: String = sqlx::query_scalar("SELECT owner FROM projects WHERE id = ?")
        .bind(&id)
        .fetch_one(&env.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO build_usage (account, project, kind, ref_id, secs, at) VALUES (?, ?, 'verify', 'x', 90, strftime('%s','now'))",
    )
    .bind(&owner)
    .bind(&id)
    .execute(&env.db)
    .await
    .unwrap();
    let (_, pv) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(pv["build_usage"]["limit"], 1);
    assert!(pv["build_usage"]["minutes"].as_i64().unwrap() >= 2, "{}", pv["build_usage"]);
    let (_, b) = env.call("GET", "/api/admin/build-settings", &admin, None).await;
    assert!(b["usage"].as_array().unwrap().iter().any(|u| u["account"] == owner.as_str()), "{b}");
    assert_eq!(env.call("POST", &verify, &member, None).await.0, StatusCode::CONFLICT);
    assert_eq!(env.call("POST", &deploy, &member, None).await.0, StatusCode::CONFLICT);
    agent.abort();
}

// Info: (20261219 - Luphia) ───────────────────────── GPU（ADR 0022） ─────────────────────────

// Info: (20261219 - Luphia) FR-ENV-13：宣告 GPU 的專案只排到 GPU 就緒的節點，服務以 runsc-gpu 執行
#[tokio::test]
#[allow(clippy::async_yields_async)]
async fn gpu_projects_only_go_to_gpu_ready_nodes() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[(
            "Dockerfile",
            "FROM nvidia/cuda:12.4.1-runtime-ubuntu22.04\nEXPOSE 8000\nCMD [\"python3\", \"-m\", \"http.server\"]\n",
        )],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/infer" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    let a = &v["analysis"]["result"];
    assert_eq!(a["services"][0]["gpu"], true, "{a}");
    let lows: Vec<usize> = a["findings"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, f)| f["confidence"] == "low")
        .map(|(i, _)| i)
        .collect();
    let public = a["services"][0]["name"].as_str().unwrap().to_string();
    let (st, e) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": public, "acknowledged": lows })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{e}");

    let start = |name: &'static str, gpu_ready: bool| {
        let env_ref = &env;
        let admin = admin.clone();
        async move {
            let (_, jt) = env_ref.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
            let mut runner = EnvRunner::new(
                env_ref.dir.join("fake-docker.sh").display().to_string(),
                env_ref.dir.join(name),
                vec!["1.1.1.1".into()],
            );
            runner.git_bin = env_ref.dir.join("fake-git.sh").display().to_string();
            runner.smoke_target = Some(smoke_server().await);
            let opts = Options {
                server: env_ref.base.clone(),
                join_token: Some(jt["token"].as_str().unwrap().to_string()),
                name: name.into(),
                state_dir: env_ref.dir.join(name),
                envs: runner,
                check: SelfCheck {
                    gvisor: true,
                    isolation: true,
                    buildkit: true,
                    reason: None,
                    gpu_ready,
                    gpu_check: (!gpu_ready).then(|| "Docker 沒有 runsc-gpu runtime".into()),
                },
                ips: Default::default(),
                upgrader: Default::default(),
            };
            let agent = tokio::spawn(async move { run_once(&opts).await });
            wait_node(env_ref, &admin, name, "active").await;
            agent
        }
    };
    // Info: (20261219 - Luphia) 只有 CPU 節點 → 409
    let cpu = start("runner-cpu", false).await;
    let deploy = format!("/api/projects/{id}/deploy");
    let (st, d) = env.call("POST", &deploy, &member, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{d}");
    assert!(d.to_string().contains("GPU"), "{d}");
    let (_, nodes) = env.call("GET", "/api/admin/nodes", &admin, None).await;
    let n = nodes.as_array().unwrap().iter().find(|n| n["name"] == "runner-cpu").unwrap();
    assert_eq!(n["specs"]["gpu_ready"], false);
    assert!(n["specs"]["gpu_check"].as_str().unwrap().contains("runsc-gpu"));

    // Info: (20261219 - Luphia) GPU 就緒的節點 → 驗證與部署都排到它，服務以 runsc-gpu 執行
    let gpu = start("runner-gpu", true).await;
    // Info: (20261219 - Luphia) 測試主機沒有 nvidia-smi：補上一張 16 GB 的卡；nvidia-smi 回報的總量扣掉驅動保留，以 16 GB 計（ADR 0047）
    sqlx::query("UPDATE nodes SET specs = json_set(specs, '$.gpus', json('[{\"name\":\"NVIDIA L4\",\"memory_mb\":16376}]')) WHERE name = 'runner-gpu'")
        .execute(&env.db)
        .await
        .unwrap();
    // Info: (20261226 - Luphia) FR-CI-04、FR-ENV-21：同一張卡重複驗證沿用，改為部署時必須等候舊工作清理。
    let verify = format!("/api/projects/{id}/verify");
    std::fs::write(env.dir.join("docker.slow"), "").unwrap();
    let (_, first) = env.call("POST", &verify, &member, None).await;
    let (_, second) = env.call("POST", &verify, &member, None).await;
    assert!(first["id"].is_string(), "{first}");
    assert_eq!(first["id"], second["id"]);
    std::fs::remove_file(env.dir.join("docker.slow")).unwrap();
    let (st, d) = env.call("POST", &deploy, &member, None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let vid = d["verification"]["id"].as_str().unwrap().to_string();
    assert_ne!(first["id"], vid);
    let r = wait_verification(&env, &member, &vid).await;
    assert_eq!(r["verification"]["status"], "passed", "{r}");
    let d = wait_deploy(&env, &member, &id, |d| d["stage"] == "done").await;
    let sub = d["subdomain"].as_str().unwrap();
    let node: String = sqlx::query_scalar("SELECT n.name FROM environments e JOIN nodes n ON n.id = e.node WHERE e.subdomain = ?")
        .bind(sub)
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(node, "runner-gpu");
    let o = std::fs::read_to_string(env.dir.join(format!("runner-gpu/envs/{sub}/caloud.override.yml"))).unwrap();
    // Info: (20261219 - Luphia) FR-ENV-21：沒有宣告顯示記憶體 → 獨占第 0 張卡，只掛這張並注入配置量
    assert!(
        o.contains("runtime: runsc-gpu") && o.contains("caloud.dev/gpu=0") && o.contains("devices: !reset []"),
        "{o}"
    );
    assert!(o.contains("CALOUD_GPU_MEMORY_MB=16384"), "{o}");
    let (_, nodes) = env.call("GET", "/api/admin/nodes", &admin, None).await;
    let n = nodes.as_array().unwrap().iter().find(|n| n["name"] == "runner-gpu").unwrap();
    assert_eq!(n["gpu_usage"][0]["allocated_mb"], 16384, "{n}");
    assert_eq!(n["gpu_usage"][0]["envs"][0]["env"], sub, "{n}");
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(v["gpu"]["services"][0]["memory_mb"], Value::Null, "{v}");
    assert_eq!(v["gpu"]["assigned"][0]["card"], "NVIDIA L4", "{v}");
    assert_eq!(v["gpu"]["largest_card_mb"], 16384, "{v}");

    // Info: (20261219 - Luphia) 設定頁宣告需求：寫進確認的 compose；格式與服務檢查
    let gpu_url = format!("/api/projects/{id}/gpu");
    let (st, e) = env
        .call(
            "PUT",
            &gpu_url,
            &member,
            Some(json!({ "services": [{ "service": public, "memory_mb": 100 }] })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    let (st, e) = env
        .call(
            "PUT",
            &gpu_url,
            &member,
            Some(json!({ "services": [{ "service": "nope", "memory_mb": 1024 }] })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    let (st, g) = env
        .call(
            "PUT",
            &gpu_url,
            &member,
            Some(json!({ "services": [{ "service": public, "memory_mb": 32768 }] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{g}");
    assert_eq!(g["services"][0]["memory_mb"], 32768, "{g}");
    // Info: (20261219 - Luphia) 超過平臺上最大的一張卡 → 部署回 409
    let (st, e) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    // Info: (20261219 - Luphia) FR-ENV-24：原節點放不下時先找其他節點，都放不下才回錯誤
    assert!(e["error"].as_str().unwrap().contains("GPU 顯示記憶體"), "{e}");
    assert!(e["error"].as_str().unwrap().contains("也沒有其他放得下"), "{e}");
    assert!(e["error"].as_str().unwrap().contains("gpu_memory: 12g"), "{e}");
    // Info: (20261219 - Luphia) 宣告量剛好等於卡的容量（16 GB）→ 放得下
    let (st, g) = env
        .call(
            "PUT",
            &gpu_url,
            &member,
            Some(json!({ "services": [{ "service": public, "memory_mb": 16384 }] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{g}");
    let (st, d) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    wait_deploy(&env, &member, &id, |d| d["stage"] == "done").await;
    let (_, nodes) = env.call("GET", "/api/admin/nodes", &admin, None).await;
    let n = nodes.as_array().unwrap().iter().find(|n| n["name"] == "runner-gpu").unwrap();
    assert_eq!(n["gpu_usage"][0]["memory_mb"], 16384, "{n}");
    assert_eq!(n["gpu_usage"][0]["allocated_mb"], 16384, "{n}");
    let (st, g) = env
        .call(
            "PUT",
            &gpu_url,
            &member,
            Some(json!({ "services": [{ "service": public, "memory_mb": 4096 }] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{g}");
    let audits: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'project_gpu'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(audits, 3);
    cpu.abort();
    gpu.abort();
}

// Info: (20261219 - Luphia) FR-OPS-04（ADR 0018 補充）：Runner 安裝腳本與 agent 執行檔由控制面提供，不需登入
#[tokio::test]
async fn runner_setup_script_and_agent_are_served() {
    let env = Env::new().await;
    let r = env.http.get(env.url("/runner-setup.sh")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(r.headers()["content-type"].to_str().unwrap().starts_with("text/x-shellscript"));
    let body = r.text().await.unwrap();
    assert_eq!(body, include_str!("../../../scripts/runner-setup.sh"));
    assert!(body.starts_with("#!/usr/bin/env bash"));
    // Info: (20261219 - Luphia) 測試執行檔旁沒有 caloud-agent：回 404，而非其他檔案
    let r = env.http.get(env.url("/runner/caloud-agent")).send().await.unwrap();
    if r.status() == StatusCode::OK {
        let sum = r.headers()["x-caloud-agent-sha256"].to_str().unwrap().to_string();
        let bytes = r.bytes().await.unwrap();
        assert_eq!(sum, hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes)));
        assert_eq!(&bytes[..4], b"\x7fELF");
    } else {
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
    }
}

// Info: (20261219 - Luphia) FR-OPS-15（ADR 0023）：版本、回應標頭、管理介面快取
#[tokio::test]
async fn version_header_and_console_caching() {
    let env = Env::new().await;
    let r = env.http.get(env.url("/api/version")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["x-caloud-build"], caloud_core::build::COMMIT);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["commit"], caloud_core::build::COMMIT);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));

    let r = env.http.get(env.url("/")).send().await.unwrap();
    assert_eq!(r.headers()["cache-control"], "no-cache");
    let etag = r.headers()["etag"].to_str().unwrap().to_string();
    assert_eq!(etag, format!("\"{}\"", caloud_core::build::COMMIT));
    let html = r.text().await.unwrap();
    let v = format!("?v={}", caloud_core::build::COMMIT);
    assert!(html.contains(&format!("<meta name=\"caloud-build\" content=\"{}\">", caloud_core::build::COMMIT)));
    assert!(html.contains(&format!("/assets/ds/ui.js{v}\"")), "資源網址帶版本");
    // Info: (20261219 - Luphia) 本機建置（dev）不長期快取、不回 304
    let r = env.http.get(env.url("/")).header("if-none-match", &etag).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = env.http.get(env.url(&format!("/assets/ds/ui.js{v}"))).send().await.unwrap();
    assert_eq!(r.headers()["cache-control"], "no-cache");
    assert!(r.headers().contains_key("x-caloud-build"));
}

// Info: (20261219 - Luphia) M7-36（FR-AUTH-01）：RPC 回 HTTP 500 或節點錯誤時改用備用 RPC；都無法使用回明確的訊息
#[tokio::test]
async fn cafeca_rpc_falls_back_and_reports_outage() {
    let env = Env::new().await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let wallet = env.state.cfg.cafeca_wallet.clone();
    let res = |nonce: &str| -> caloud_auth::SignInResponse { serde_json::from_value(env.sign_with(acct(0xe1), nonce, |_, _| {})).unwrap() };
    // Info: (20261219 - Luphia) 只有故障的 RPC：明確的訊息
    for broken in ["rpc-500", "rpc-err"] {
        let v = CafecaVerifier::new(wallet.clone(), Some(format!("{wallet}/{broken}")));
        let e = v.verify(&res("n1"), &env.origin, "n1", now).await.unwrap_err();
        let msg = e.to_string();
        assert!(matches!(e, caloud_auth::AuthError::Unavailable(_)), "{msg}");
        assert!(msg.contains("CAFECA 驗證服務暫時無法使用"), "{msg}");
        assert!(!msg.contains("decoding"), "{msg}");
    }
    let v = CafecaVerifier::new(wallet.clone(), Some(format!("{wallet}/rpc-500")));
    assert!(v
        .verify(&res("n1"), &env.origin, "n1", now)
        .await
        .unwrap_err()
        .to_string()
        .contains("HTTP 500"));
    // Info: (20261219 - Luphia) 備用 RPC 正常：登入成功
    let v = CafecaVerifier::new(wallet.clone(), Some(format!("{wallet}/rpc-500")))
        .with_fallbacks(vec![format!("{wallet}/rpc-err"), format!("{wallet}/rpc")]);
    let ok = v.verify(&res("n2"), &env.origin, "n2", now).await.unwrap();
    assert_eq!(ok.account, format!("{:#x}", acct(0xe1)));
    // Info: (20261219 - Luphia) 簽章錯誤仍是「簽章無效」，不會改用備用 RPC 重試成功
    let mut bad: caloud_auth::SignInResponse = res("n3");
    bad.signature = Some(Bytes::from(vec![1u8; 32]));
    assert!(matches!(
        v.verify(&bad, &env.origin, "n3", now).await,
        Err(caloud_auth::AuthError::BadSignature)
    ));
}

// Info: (20261219 - Luphia) ADR 0035（FR-OPS-07）：原節點離線時，部署改在其他節點重建，子網域不變；節點上還有環境時不能移除
#[tokio::test]
async fn offline_node_envs_are_rebuilt_elsewhere() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[(
            "package.json",
            "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n",
        )],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    wait_project(&env, &member, &id).await;
    env.call(
        "PUT",
        &format!("/api/projects/{id}/analysis"),
        &member,
        Some(json!({ "public_service": "web" })),
    )
    .await;
    let smoke = smoke_server().await;
    let start = |name: &'static str| {
        let env = &env;
        let admin = admin.clone();
        let smoke = smoke.clone();
        async move {
            let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
            let mut runner = EnvRunner::new(
                env.dir.join("fake-docker.sh").display().to_string(),
                env.dir.join(name),
                vec!["1.1.1.1".into()],
            );
            runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
            runner.smoke_target = Some(smoke);
            let opts = Options {
                server: env.base.clone(),
                join_token: Some(jt["token"].as_str().unwrap().to_string()),
                name: name.into(),
                state_dir: env.dir.join(name),
                envs: runner,
                check: SelfCheck {
                    gvisor: true,
                    isolation: true,
                    buildkit: true,
                    reason: None,
                    ..Default::default()
                },
                ips: Default::default(),
                upgrader: Default::default(),
            };
            let agent = tokio::spawn(async move { run_once(&opts).await });
            let node = wait_node(env, &admin, name, "active").await;
            (agent, node["id"].as_str().unwrap().to_string())
        }
    };
    let (agent_a, node_a) = start("runner-a").await;
    let deploy = format!("/api/projects/{id}/deploy");
    env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    let d = wait_deploy(&env, &member, &id, |d| d["status"] == "running" && d["stage"] == "done").await;
    let sub = d["subdomain"].as_str().unwrap().to_string();
    assert_eq!(d["node"], node_a.as_str());

    // Info: (20261219 - Luphia) 節點 A 斷線但仍為 active：不重建
    agent_a.abort();
    let (_agent_b, node_b) = start("runner-b").await;
    for _ in 0..200 {
        if env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await.0 == StatusCode::CONFLICT {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (st, e) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("離線"), "{e}");

    // Info: (20261219 - Luphia) 節點 A 標為離線：移除被擋下，部署改在 B 重建
    sqlx::query("UPDATE nodes SET status = 'offline' WHERE id = ?")
        .bind(&node_a)
        .execute(&env.db)
        .await
        .unwrap();
    let (st, e) = env.call("DELETE", &format!("/api/admin/nodes/{node_a}"), &admin, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("還有 1 個環境"), "{e}");
    let (st, d) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let d = wait_deploy(&env, &member, &id, |d| {
        d["status"] == "running" && d["stage"] == "done" && d["node"] == node_b.as_str()
    })
    .await;
    assert_eq!(d["subdomain"], sub.as_str(), "子網域不變");
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    let logs = v["deployment"]["logs"].to_string();
    assert!(logs.contains("原節點離線") && logs.contains("runner-b"), "{logs}");
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'env_relocate'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(n, 1);
    let (st, _) = env.call("DELETE", &format!("/api/admin/nodes/{node_a}"), &admin, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

// Info: (20261219 - Luphia) FR-OPS-22、FR-OPS-23（ADR 0048、0049）：Admin 預檢後帶資料遷移；volume 與建置映像搬到新節點並比對；
// Info: (20261219 - Luphia) 比對不一致時回到原節點；原節點標為殘留環境
#[tokio::test]
async fn admin_migrates_environment_with_data() {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[(
            "package.json",
            "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n",
        )],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    wait_project(&env, &member, &id).await;
    env.call(
        "PUT",
        &format!("/api/projects/{id}/analysis"),
        &member,
        Some(json!({ "public_service": "web" })),
    )
    .await;
    // Info: (20261219 - Luphia) 每台 Runner 自己的替身 docker：volume 與映像存成檔案
    let fake = |name: &str| {
        let d = env.dir.join(format!("{name}-docker"));
        std::fs::create_dir_all(d.join("vols")).unwrap();
        std::fs::create_dir_all(d.join("images")).unwrap();
        let p = d.join("docker.sh");
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\nD='{d}'\necho \"$*\" >> \"$D/docker.log\"\nvol=''; prev=''\nfor a in \"$@\"; do [ \"$prev\" = '-v' ] && [ -z \"$vol\" ] && vol=\"${{a%%:*}}\"; prev=\"$a\"; done\nlast=$(eval echo \\${{$#}})\n\
                 case \"$*\" in\n\
                 'volume ls'*) ls \"$D/vols\";;\n\
                 'volume inspect'*) [ -f \"$D/vols/$last\" ] || exit 1; echo \"${{last%%_*}}\";;\n\
                 'volume create'*) touch \"$D/vols/$last\";;\n\
                 *'du -sb'*) for f in \"$D\"/vols/*; do echo \"$(wc -c < \"$f\") /v/$(basename \"$f\")\"; done;;\n\
                 *'tar --create'*) cat \"$D/vols/$vol\";;\n\
                 *'tar --extract'*) if [ -f \"$D/corrupt\" ]; then cat > /dev/null; echo broken > \"$D/vols/$vol\"; else cat > \"$D/vols/$vol\"; fi;;\n\
                 *'cd /data'*) sha256sum < \"$D/vols/$vol\";;\n\
                 'image ls --format {{{{.Repository}}}}:{{{{.Tag}}}} --filter'*) ls \"$D/images\" | sed 's#__#/#g';;\n\
                 'image inspect --format {{{{.Size}}}}'*) echo 1234;;\n\
                 'save '*) cat \"$D/images/$(echo \"$2\" | sed 's#/#__#g')\";;\n\
                 'load') cat > \"$D/img.tmp\"; n=$(head -1 \"$D/img.tmp\"); mv \"$D/img.tmp\" \"$D/images/$(echo \"$n\" | sed 's#/#__#g')\"; echo \"Loaded image: $n\";;\n\
                 *' ps '*) echo '{{\"Service\":\"web\",\"Name\":\"caloud-x-web-1\",\"Image\":\"img\",\"State\":\"running\",\"Health\":\"\"}}';;\n\
                 esac\nexit 0\n",
                d = d.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        (p.display().to_string(), d)
    };
    let smoke = smoke_server().await;
    let start = |name: &'static str| {
        let env = &env;
        let admin = admin.clone();
        let smoke = smoke.clone();
        let (docker, d) = fake(name);
        async move {
            let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
            let mut runner = EnvRunner::new(docker, env.dir.join(name), vec!["1.1.1.1".into()]);
            runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
            runner.smoke_target = Some(smoke);
            let opts = Options {
                server: env.base.clone(),
                join_token: Some(jt["token"].as_str().unwrap().to_string()),
                name: name.into(),
                state_dir: env.dir.join(name),
                envs: runner,
                check: SelfCheck {
                    gvisor: true,
                    isolation: true,
                    buildkit: true,
                    reason: None,
                    ..Default::default()
                },
                ips: Default::default(),
                upgrader: Default::default(),
            };
            let agent = tokio::spawn(async move { run_once(&opts).await });
            let node = wait_node(env, &admin, name, "active").await;
            (agent, node["id"].as_str().unwrap().to_string(), d)
        }
    };
    let (_agent_a, node_a, dir_a) = start("runner-a").await;
    let deploy = format!("/api/projects/{id}/deploy");
    env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    let d = wait_deploy(&env, &member, &id, |d| d["status"] == "running" && d["stage"] == "done").await;
    let sub = d["subdomain"].as_str().unwrap().to_string();
    assert_eq!(d["node"], node_a.as_str());
    let (_agent_b, node_b, dir_b) = start("runner-b").await;
    // Info: (20261219 - Luphia) 原節點上的資料：一個 volume、上線版本的建置映像
    let vol = format!("caloud-env-{sub}_web-data");
    std::fs::write(dir_a.join("vols").join(&vol), "user uploads and database pages").unwrap();
    let tag = format!("caloud-env/{sub}/web:98b705d01234");
    std::fs::write(dir_a.join("images").join(tag.replace('/', "__")), format!("{tag}\nlayers")).unwrap();

    let url = format!("/api/admin/environments/{sub}/migrate");
    let (st, _) = env.call("GET", &format!("{url}?node={node_b}"), &member, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, c) = env.call("GET", &format!("{url}?node={node_a}"), &admin, None).await;
    assert_eq!(st, StatusCode::OK, "{c}");
    assert_eq!(c["blockers"][0]["code"], "same_node", "{c}");
    let (st, _) = env.call("GET", &format!("{url}?node=nope"), &admin, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (_, c) = env.call("GET", &format!("{url}?node={node_b}"), &admin, None).await;
    assert_eq!(c["blockers"], json!([]), "{c}");
    assert_eq!(c["volumes"][0]["name"], vol.as_str(), "{c}");
    assert_eq!(c["images"][0]["name"], tag.as_str(), "{c}");
    assert_eq!(c["presync"], false, "1 GB 以下直接停機複製");
    assert_eq!(c["direct"], false);
    let codes: Vec<&str> = c["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["downtime"], "{c}");

    // Info: (20261219 - Luphia) 帶資料遷移（要求預同步，走過 level 0＋level 1）
    let (st, m) = env
        .call("POST", &url, &admin, Some(json!({ "node": node_b, "presync": true })))
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{m}");
    assert_eq!(m["status"], "running");
    let list = format!("/api/admin/environments/{sub}/migrations");
    let wait_migration = |want: &'static str| {
        let env = &env;
        let admin = admin.clone();
        let list = list.clone();
        async move {
            for _ in 0..600 {
                let (_, l) = env.call("GET", &list, &admin, None).await;
                if l[0]["status"] != "running" {
                    assert_eq!(l[0]["status"], want, "{l}");
                    return l[0].clone();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("migration did not finish");
        }
    };
    let m = wait_migration("done").await;
    assert_eq!(m["phase"], "done", "{m}");
    assert_eq!(
        std::fs::read_to_string(dir_b.join("vols").join(&vol)).unwrap(),
        "user uploads and database pages"
    );
    assert!(dir_b.join("images").join(tag.replace('/', "__")).exists(), "建置映像搬過去");
    // Info: (20261229 - Luphia) FR-OPS-23 狀態先完成，接著寫入部署紀錄，最後才寫入完成稽核。
    let actions = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log WHERE action LIKE 'env_migrate%' ORDER BY rowid")
                .fetch_all(&env.db)
                .await
                .unwrap();
            if actions.iter().any(|action| action == "env_migrate_done") {
                break actions;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("migration audit did not finish");
    assert_eq!(actions, ["env_migrate", "env_migrate_done"]);
    let d = wait_deploy(&env, &member, &id, |d| d["status"] == "running" && d["node"] == node_b.as_str()).await;
    assert_eq!(d["subdomain"], sub.as_str(), "子網域不變");
    let log_b = std::fs::read_to_string(dir_b.join("docker.log")).unwrap();
    assert!(!log_b.contains("buildx") && !log_b.contains("build "), "不重新建置：{log_b}");
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    let logs = v["deployment"]["logs"].to_string();
    assert!(logs.contains("遷移完成"), "{logs}");
    // Info: (20261219 - Luphia) 擁有者看到遷移結果（不含節點資訊）
    assert_eq!(v["deployment"]["migration"]["status"], "done", "{v}");
    assert!(v["deployment"]["migration"].get("to_node").is_none());
    // Info: (20261219 - Luphia) 原節點：停止並標為殘留環境（保留 volume）
    let fenced = env.dir.join(format!("runner-a/envs/{sub}/fenced"));
    for _ in 0..200 {
        if fenced.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(fenced.exists(), "原節點應標為殘留環境");

    // Info: (20261219 - Luphia) 遷回 A，但 A 寫入的資料損壞：比對不一致 → 回到 B 繼續服務
    std::fs::write(dir_a.join("corrupt"), "").unwrap();
    let (st, m) = env.call("POST", &url, &admin, Some(json!({ "node": node_a }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{m}");
    let m = wait_migration("failed").await;
    assert!(m["error"].as_str().unwrap().contains("比對不一致"), "{m}");
    let d = wait_deploy(&env, &member, &id, |d| d["status"] == "running").await;
    assert_eq!(d["node"], node_b.as_str(), "回到原節點");
    let e: (i64, Option<String>) = sqlx::query_as("SELECT moving, moving_progress FROM environments WHERE subdomain = ?")
        .bind(&sub)
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(e, (0, None), "清除遷移中標記");
    assert!(
        std::fs::read_to_string(dir_b.join("docker.log")).unwrap().contains(" start"),
        "原節點重新啟動"
    );
}

// Info: (20261219 - Luphia) FR-OPS-20、FR-OPS-21、FR-ENV-18：節點離線超過門檻後自動搬移、誤判防護、原節點重新連線時停止已搬走的環境
#[tokio::test]
async fn offline_node_production_fails_over_automatically() {
    use caloud_api::service::failover::sweep;
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[(
            "package.json",
            "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n",
        )],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    wait_project(&env, &member, &id).await;
    env.call(
        "PUT",
        &format!("/api/projects/{id}/analysis"),
        &member,
        Some(json!({ "public_service": "web" })),
    )
    .await;
    let smoke = smoke_server().await;
    // Info: (20261219 - Luphia) `join`：第一次以加入權杖註冊；之後以狀態目錄裡的節點權杖重新連線
    let start = |name: &'static str, join: bool| {
        let env = &env;
        let admin = admin.clone();
        let smoke = smoke.clone();
        async move {
            let join_token = if join {
                let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
                Some(jt["token"].as_str().unwrap().to_string())
            } else {
                None
            };
            let mut runner = EnvRunner::new(
                env.dir.join("fake-docker.sh").display().to_string(),
                env.dir.join(name),
                vec!["1.1.1.1".into()],
            );
            runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
            runner.smoke_target = Some(smoke);
            let opts = Options {
                server: env.base.clone(),
                join_token,
                name: name.into(),
                state_dir: env.dir.join(name),
                envs: runner,
                check: SelfCheck {
                    gvisor: true,
                    isolation: true,
                    buildkit: true,
                    reason: None,
                    ..Default::default()
                },
                ips: Default::default(),
                upgrader: Default::default(),
            };
            let agent = tokio::spawn(async move { run_once(&opts).await });
            let node = wait_node(env, &admin, name, "active").await;
            (agent, node["id"].as_str().unwrap().to_string())
        }
    };
    let (agent_a, node_a) = start("runner-a", true).await;
    let deploy = format!("/api/projects/{id}/deploy");
    env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    let d = wait_deploy(&env, &member, &id, |d| d["status"] == "running" && d["stage"] == "done").await;
    let sub = d["subdomain"].as_str().unwrap().to_string();
    let host = d["hostname"].as_str().unwrap().to_string();
    assert_eq!(d["node"], node_a.as_str());

    // Info: (20261219 - Luphia) 後台設定：預設啟用、門檻 5 分鐘；Member 不能看；門檻範圍 1～60
    let (st, f) = env.call("GET", "/api/admin/failover", &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(f["enabled"], true);
    assert_eq!(f["threshold_minutes"], 5);
    assert_eq!(env.call("GET", "/api/admin/failover", &member, None).await.0, StatusCode::FORBIDDEN);
    let (st, _) = env
        .call(
            "PUT",
            "/api/admin/failover",
            &admin,
            Some(json!({ "enabled": true, "threshold_minutes": 0 })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // Info: (20261219 - Luphia) 專案沒有 volume：預設自動搬移
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(v["failover"], json!({ "mode": null, "effective": "auto", "has_volumes": false }));

    // Info: (20261219 - Luphia) 節點 A 離線、B 加入
    agent_a.abort();
    let (_agent_b, node_b) = start("runner-b", true).await;
    let t = caloud_core::now();
    let offline_for = |secs: i64| {
        let (db, node_a) = (env.db.clone(), node_a.clone());
        async move {
            sqlx::query("UPDATE nodes SET status = 'offline', last_seen = ? WHERE id = ?")
                .bind(t - secs)
                .bind(&node_a)
                .execute(&db)
                .await
                .unwrap();
        }
    };
    let node_of = || async {
        sqlx::query_scalar::<_, String>("SELECT node FROM environments WHERE subdomain = ?")
            .bind(&sub)
            .fetch_one(&env.db)
            .await
            .unwrap()
    };
    let count = |action: &'static str| {
        let db = env.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_log WHERE action = ?")
                .bind(action)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };

    // Info: (20261219 - Luphia) 離線還沒超過門檻（心跳逾時 60 秒＋5 分鐘）：不動
    offline_for(200).await;
    sweep(&env.state, t).await.unwrap();
    assert_eq!(node_of().await, node_a);
    offline_for(400).await;
    // Info: (20261219 - Luphia) 整體關閉、或這個節點關閉：不動
    env.call(
        "PUT",
        "/api/admin/failover",
        &admin,
        Some(json!({ "enabled": false, "threshold_minutes": 5 })),
    )
    .await;
    sweep(&env.state, t).await.unwrap();
    assert_eq!(node_of().await, node_a);
    env.call(
        "PUT",
        "/api/admin/failover",
        &admin,
        Some(json!({ "enabled": true, "threshold_minutes": 5 })),
    )
    .await;
    let node_switch = format!("/api/admin/nodes/{node_a}/failover");
    let (st, f) = env.call("PUT", &node_switch, &admin, Some(json!({ "enabled": false }))).await;
    assert_eq!(st, StatusCode::OK);
    let a = f["nodes"].as_array().unwrap().iter().find(|n| n["id"] == node_a.as_str()).unwrap();
    assert_eq!(a["failover"], false);
    assert!(a["offline_secs"].as_i64().unwrap() >= 400);
    sweep(&env.state, t).await.unwrap();
    assert_eq!(node_of().await, node_a);
    env.call("PUT", &node_switch, &admin, Some(json!({ "enabled": true }))).await;

    // Info: (20261219 - Luphia) 專案設為不自動搬移：只記錄一次，不搬
    let patch = format!("/api/projects/{id}");
    let (st, _) = env.call("PATCH", &patch, &member, Some(json!({ "failover": "nope" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, pj) = env.call("PATCH", &patch, &member, Some(json!({ "failover": "manual" }))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pj["failover"], "manual");
    sweep(&env.state, t).await.unwrap();
    sweep(&env.state, t + 3600).await.unwrap();
    assert_eq!(node_of().await, node_a);
    assert_eq!(count("env_failover_skip").await, 1);
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert!(v["deployment"]["failover_note"].as_str().unwrap().contains("不自動搬移"), "{v}");

    // Info: (20261219 - Luphia) 大量離線保護：兩個平臺節點都離線 → 暫停，不搬移
    env.call("PATCH", &patch, &member, Some(json!({ "failover": null }))).await;
    sqlx::query("UPDATE nodes SET status = 'offline' WHERE id = ?")
        .bind(&node_b)
        .execute(&env.db)
        .await
        .unwrap();
    sweep(&env.state, t).await.unwrap();
    sweep(&env.state, t).await.unwrap();
    assert_eq!(node_of().await, node_a);
    assert_eq!(count("failover_pause").await, 1);
    let (_, f) = env.call("GET", "/api/admin/failover", &admin, None).await;
    assert!(f["paused_reason"].as_str().unwrap().contains("2 / 2"), "{f}");
    sqlx::query("UPDATE nodes SET status = 'active' WHERE id = ?")
        .bind(&node_b)
        .execute(&env.db)
        .await
        .unwrap();

    // Info: (20261219 - Luphia) 自動搬移：改在 B 以同一個版本重建，子網域不變
    sweep(&env.state, t).await.unwrap();
    assert_eq!(node_of().await, node_b);
    assert_eq!(count("failover_resume").await, 1);
    assert_eq!(count("env_failover").await, 1);
    let d = wait_deploy(&env, &member, &id, |d| {
        // Info: (20261220 - Luphia) FR-ENV-18 資料庫完成後才重載路由，等待兩者一致。
        d["status"] == "running"
            && d["stage"] == "done"
            && d["node"] == node_b.as_str()
            && env.routes.lookup_route(&host).is_some_and(|u| !u.moving)
    })
    .await;
    assert_eq!(d["subdomain"], sub.as_str());
    assert_eq!(d["moving"], false, "部署結束後清除搬移中標記");
    assert!(d["failover_note"].as_str().unwrap().contains("已自動搬到 runner-b"), "{d}");
    assert_eq!(d["failover_from"], "runner-a");
    assert!(env.routes.lookup_route(&host).is_some_and(|u| !u.moving));
    let trigger: String =
        sqlx::query_scalar("SELECT trigger FROM deployments WHERE project = ? ORDER BY created_at DESC, rowid DESC LIMIT 1")
            .bind(&id)
            .fetch_one(&env.db)
            .await
            .unwrap();
    assert_eq!(trigger, "failover");
    // Info: (20261219 - Luphia) 30 分鐘內不再處理同一個環境
    sweep(&env.state, t + 60).await.unwrap();
    assert_eq!(count("env_failover").await, 1);

    // Info: (20261219 - Luphia) 原節點重新連線：停止已搬走的環境、保留資料、回報殘留
    let (_agent_a2, node_a2) = start("runner-a", false).await;
    assert_eq!(node_a2, node_a, "以節點權杖重新連線，身分不變");
    let mut orphans = json!([]);
    for _ in 0..200 {
        let (_, f) = env.call("GET", "/api/admin/failover", &admin, None).await;
        orphans = f["orphans"].clone();
        if orphans.as_array().is_some_and(|o| !o.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(orphans[0]["env"], sub.as_str(), "{orphans}");
    assert_eq!(orphans[0]["node_name"], "runner-a");
    assert!(env.dir.join("runner-a/envs").join(&sub).join("fenced").exists());
    assert!(!env.dir.join("runner-b/envs").join(&sub).join("fenced").exists());
    // Info: (20261219 - Luphia) 在 B 上的環境不受影響
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(v["deployment"]["status"], "running");

    // Info: (20261219 - Luphia) Admin 刪除殘留資料
    let orphan = format!("/api/admin/nodes/{node_a}/orphans/{sub}");
    assert_eq!(env.call("DELETE", &orphan, &member, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        env.call("DELETE", &format!("/api/admin/nodes/{node_b}/orphans/{sub}"), &admin, None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(env.call("DELETE", &orphan, &admin, None).await.0, StatusCode::NO_CONTENT);
    for _ in 0..200 {
        if !env.dir.join("runner-a/envs").join(&sub).exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!env.dir.join("runner-a/envs").join(&sub).exists(), "殘留環境已從原節點刪除");
    let (_, f) = env.call("GET", "/api/admin/failover", &admin, None).await;
    assert_eq!(f["orphans"], json!([]));
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    assert_eq!(v["deployment"]["status"], "running", "刪除殘留不影響搬移後的環境");
}

// Info: (20261219 - Luphia) FR-ENV-18：搬移中的環境保留路由並回 503；有 volume 的專案預設不自動搬移
#[tokio::test]
async fn moving_route_and_volume_projects_stay_put() {
    use caloud_api::service::failover::sweep;
    let env = Env::new().await;
    let (_admin, member) = admin_and_member(&env).await;
    let owner = format!("{:#x}", acct(0xb2));
    seed_project_env(&env, &owner, "p-vol", "vo1ume5x", "n-dead", 6).await;
    seed_project_env(&env, &owner, "p-mov", "mo7ing3k", "n-live", 7).await;
    // Info: (20261219 - Luphia) 第三個平臺節點在線，離線的才不到半數
    sqlx::query(
        "INSERT INTO nodes (id, name, specs, alloc_cpu, alloc_mem, token_hash, last_seen, created_at) VALUES ('n-third', 'third', '{}', 1000, 1000, 'h-third', 0, 0)",
    )
    .execute(&env.db)
    .await
    .unwrap();
    let t = caloud_core::now();
    sqlx::query("UPDATE nodes SET status = 'offline', last_seen = ? WHERE id = 'n-dead'")
        .bind(t - 1000)
        .execute(&env.db)
        .await
        .unwrap();
    sqlx::query("UPDATE environments SET running_commit = 'abc', compose = ? WHERE subdomain = 'vo1ume5x'")
        .bind("services:\n  web:\n    expose: [3000]\n  db:\n    image: postgres\n    volumes: [\"data:/var/lib/postgresql/data\"]\nvolumes:\n  data: {}\n")
        .execute(&env.db)
        .await
        .unwrap();
    let (_, v) = env.call("GET", "/api/projects/p-vol", &member, None).await;
    assert_eq!(v["failover"], json!({ "mode": null, "effective": "restore", "has_volumes": true }));
    sweep(&env.state, t).await.unwrap();
    let (node, note): (String, Option<String>) =
        sqlx::query_as("SELECT node, failover_note FROM environments WHERE subdomain = 'vo1ume5x'")
            .fetch_one(&env.db)
            .await
            .unwrap();
    assert_eq!(node, "n-dead", "有 volume 的專案不自動搬移");
    assert!(note.unwrap().contains("有資料 volume"));

    // Info: (20261219 - Luphia) 搬移中：沒有服務 IP 也保留路由，並標示 moving（Edge 回 503）
    env.call("POST", "/api/my/domains", &member, Some(json!({ "hostname": "moving.dev" })))
        .await;
    sqlx::query("UPDATE domains SET verified = 1 WHERE hostname = 'moving.dev'")
        .execute(&env.db)
        .await
        .unwrap();
    env.call("PUT", "/api/my/hosts/moving.dev", &member, Some(json!({ "project_id": "p-mov" })))
        .await;
    sqlx::query("UPDATE environments SET status = 'deploying', public_ip = NULL, moving = 1 WHERE subdomain = 'mo7ing3k'")
        .execute(&env.db)
        .await
        .unwrap();
    env.routes.reload(&env.db).await.unwrap();
    assert!(env.routes.lookup_route("mo7ing3k.caloud.tw").unwrap().moving);
    assert!(env.routes.lookup_route("moving.dev").unwrap().moving, "用戶主機名稱同樣標示搬移中");
    assert_eq!(
        env.routes.lookup_route("mo7ing3k.caloud.tw").unwrap().moving_progress,
        None,
        "自動搬移沒有估計時間"
    );
    // Info: (20261219 - Luphia) FR-OPS-24：遷移進度帶到 Edge；格式錯誤視為沒有估計時間
    sqlx::query(
        "UPDATE environments SET moving_progress = '{\"stage\":1,\"percent\":40,\"eta_at\":1900000000}' WHERE subdomain = 'mo7ing3k'",
    )
    .execute(&env.db)
    .await
    .unwrap();
    env.routes.reload(&env.db).await.unwrap();
    for host in ["mo7ing3k.caloud.tw", "moving.dev"] {
        let p = env.routes.lookup_route(host).unwrap().moving_progress.unwrap();
        assert_eq!((p.stage, p.percent, p.eta_at), (1, 40, 1_900_000_000), "{host}");
    }
    sqlx::query("UPDATE environments SET moving_progress = 'nope' WHERE subdomain = 'mo7ing3k'")
        .execute(&env.db)
        .await
        .unwrap();
    env.routes.reload(&env.db).await.unwrap();
    assert_eq!(env.routes.lookup_route("mo7ing3k.caloud.tw").unwrap().moving_progress, None);
    // Info: (20261219 - Luphia) 一般的部署中（不是搬移）沒有路由
    sqlx::query("UPDATE environments SET moving = 0 WHERE subdomain = 'mo7ing3k'")
        .execute(&env.db)
        .await
        .unwrap();
    env.routes.reload(&env.db).await.unwrap();
    assert!(env.routes.lookup_route("mo7ing3k.caloud.tw").is_none());
}

// Info: (20261219 - Luphia) ───────────────────────── 固定 IP 池（ADR 0037、ADR 0040） ─────────────────────────

// Info: (20261219 - Luphia) FR-OPS-18、ADR 0040：轉接容器把訪客連到的 IP 帶給 Edge；專屬 IP 只服務分配對象的網域
#[tokio::test]
async fn relay_carries_destination_ip_and_dedicated_ip_filters_hosts() {
    use caloud_core::model::Route;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let app = spawn_echo_app().await;
    let routes = RouteTable::default();
    let route = |host: &str| Route {
        hostname: host.into(),
        upstream: format!("http://{app}"),
        passthrough: None,
        node: None,
        commit: None,
        paused: false,
        sleeping: false,
        moving: false,
        moving_progress: None,
    };
    routes.replace(vec![route("mine.test"), route("other.test")]);
    // Info: (20261219 - Luphia) 本體的內部 port：只信任 127.0.0.1 送來的 PROXY 標頭
    let inner = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inner_addr = inner.local_addr().unwrap();
    tokio::spawn(caloud_proxy::serve_relay_http_listener(
        inner,
        routes.clone(),
        Default::default(),
        Default::default(),
        vec!["127.0.0.1".parse().unwrap()],
    ));
    // Info: (20261219 - Luphia) FR-OPS-18：macOS 預設沒有 127.0.0.2，改用兩個內建回環位址。
    #[cfg(target_os = "macos")]
    let (shared, dedicated) = {
        let v4 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let v6 = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
        let addresses = (v4.local_addr().unwrap(), v6.local_addr().unwrap());
        tokio::spawn(caloud_proxy::serve_relay_listener(v4, inner_addr));
        tokio::spawn(caloud_proxy::serve_relay_listener(v6, inner_addr));
        addresses
    };
    #[cfg(not(target_os = "macos"))]
    let (shared, dedicated) = {
        let relay = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
        let port = relay.local_addr().unwrap().port();
        tokio::spawn(caloud_proxy::serve_relay_listener(relay, inner_addr));
        (
            std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            std::net::SocketAddr::from(([127, 0, 0, 2], port)),
        )
    };

    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let get = |address: std::net::SocketAddr, host: &'static str, path: &'static str| {
        let http = http.clone();
        async move {
            let r = http
                .get(format!("http://{address}{path}"))
                .header("host", host)
                .send()
                .await
                .unwrap();
            (r.status(), r.text().await.unwrap())
        }
    };
    // Info: (20261219 - Luphia) FR-OPS-18：確認兩個目的 IP 都經過 relay，分配前允許其他網域。
    for addr in [shared, dedicated] {
        assert_eq!(get(addr, "mine.test", "/.well-known/caloud-ip").await.1, addr.ip().to_string());
    }
    assert_eq!(get(dedicated, "other.test", "/hello").await.0, StatusCode::OK);

    routes.set_ip_rules(vec![(dedicated.ip().to_string(), vec!["mine.test".into()])]);
    let (st, body) = get(dedicated, "mine.test", "/hello").await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.starts_with("hi "), "{body}");
    let (st, body) = get(dedicated, "other.test", "/hello").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(body.contains("這個 IP 不提供此網域"), "{body}");
    assert_eq!(get(shared, "other.test", "/hello").await.0, StatusCode::OK);
    assert_eq!(get(shared, "mine.test", "/hello").await.0, StatusCode::OK);

    // Info: (20261219 - Luphia) FR-OPS-18：收回分配後，同一專屬 IP 連原本的網域也不能服務。
    routes.set_ip_rules(vec![(dedicated.ip().to_string(), vec![])]);
    assert_eq!(get(dedicated, "mine.test", "/hello").await.0, StatusCode::NOT_FOUND);

    // Info: (20261219 - Luphia) 直接連內部 port、沒有 PROXY 標頭：關閉連線，不當成 HTTP 處理
    let mut raw = tokio::net::TcpStream::connect(inner_addr).await.unwrap();
    raw.write_all(b"GET /hello HTTP/1.1\r\nHost: other.test\r\n\r\n").await.unwrap();
    let mut buf = Vec::new();
    let n = tokio::time::timeout(Duration::from_secs(8), raw.read_to_end(&mut buf))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(n, 0, "{}", String::from_utf8_lossy(&buf));

    // Info: (20261219 - Luphia) 來源不在信任清單：即使標頭合法也拒絕
    let strict = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let strict_addr = strict.local_addr().unwrap();
    tokio::spawn(caloud_proxy::serve_relay_http_listener(
        strict,
        routes.clone(),
        Default::default(),
        Default::default(),
        vec![],
    ));
    let mut raw = tokio::net::TcpStream::connect(strict_addr).await.unwrap();
    let mut bytes = caloud_proxy::relay::encode("198.51.100.7:1234".parse().unwrap(), "127.0.0.1:80".parse().unwrap());
    bytes.extend_from_slice(b"GET /hello HTTP/1.1\r\nHost: other.test\r\n\r\n");
    raw.write_all(&bytes).await.unwrap();
    let mut buf = Vec::new();
    let n = tokio::time::timeout(Duration::from_secs(8), raw.read_to_end(&mut buf))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(n, 0);
}

// Info: (20261219 - Luphia) FR-OPS-16、FR-OPS-17：登記、用途、分配與收回；專屬 IP 的規則即時生效；用戶網域改指專屬 IP
#[tokio::test]
async fn admin_manages_ip_pool_and_assignments() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let owner = format!("{:#x}", acct(0xb2));
    let ips = "/api/admin/ips";
    assert_eq!(env.call("GET", ips, &member, None).await.0, StatusCode::FORBIDDEN);
    for bad in [
        json!({ "address": "nope" }),
        json!({ "address": "127.0.0.1" }),
        json!({ "address": "203.0.113.1", "usage": "x" }),
    ] {
        assert_eq!(
            env.call("POST", ips, &admin, Some(bad.clone())).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    // Info: (20261219 - Luphia) 登記：位址正規化；重複登記 409
    let (st, ip) = env
        .call(
            "POST",
            ips,
            &admin,
            Some(json!({ "address": " ::ffff:203.0.113.1 ", "note": "Edge 主要位址" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{ip}");
    assert_eq!(ip["address"], "203.0.113.1");
    assert_eq!(ip["usage"], "shared");
    assert_eq!(ip["status"], "pending");
    assert_eq!(
        env.call("POST", ips, &admin, Some(json!({ "address": "203.0.113.1" }))).await.0,
        StatusCode::CONFLICT
    );
    let (st, _) = env
        .call("POST", ips, &admin, Some(json!({ "address": "203.0.113.9", "usage": "dedicated" })))
        .await;
    assert_eq!(st, StatusCode::CREATED);
    // Info: (20261219 - Luphia) 至少保留一個共用 IP
    assert_eq!(
        env.call("DELETE", "/api/admin/ips/203.0.113.1", &admin, None).await.0,
        StatusCode::CONFLICT
    );
    let (st, _) = env
        .call("PUT", "/api/admin/ips/203.0.113.1", &admin, Some(json!({ "usage": "dedicated" })))
        .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Info: (20261219 - Luphia) 還沒分配的專屬 IP 不服務任何網域；共用 IP 不限制
    let ip9 = Some("203.0.113.9".parse().unwrap());
    let ip1 = Some("203.0.113.1".parse().unwrap());
    assert!(!env.routes.ip_allows(ip9, "ip4envx9.caloud.tw"));
    assert!(env.routes.ip_allows(ip1, "ip4envx9.caloud.tw"));

    // Info: (20261219 - Luphia) 分配給專案的 production 環境：平臺子網域與指到它的用戶主機名稱都能用
    seed_project_env(&env, &owner, "p-ip", "ip4envx9", "n-ip", 8).await;
    env.call("POST", "/api/my/domains", &member, Some(json!({ "hostname": "fixed.dev" })))
        .await;
    sqlx::query("UPDATE domains SET verified = 1 WHERE hostname = 'fixed.dev'")
        .execute(&env.db)
        .await
        .unwrap();
    env.call("PUT", "/api/my/hosts/fixed.dev", &member, Some(json!({ "project_id": "p-ip" })))
        .await;
    let assign = "/api/admin/ips/203.0.113.9/assignment";
    for (body, why) in [
        (json!({ "kind": "environment", "target": "nope1234" }), "環境不存在"),
        (json!({ "kind": "app", "target": "nope" }), "系統服務不存在"),
        (json!({ "kind": "x", "target": "ip4envx9" }), "kind 不對"),
    ] {
        assert_eq!(
            env.call("PUT", assign, &admin, Some(body)).await.0,
            StatusCode::BAD_REQUEST,
            "{why}"
        );
    }
    let (st, _) = env
        .call(
            "PUT",
            "/api/admin/ips/203.0.113.1/assignment",
            &admin,
            Some(json!({ "kind": "environment", "target": "ip4envx9" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "共用 IP 不能分配");
    let (st, ip) = env
        .call("PUT", assign, &admin, Some(json!({ "kind": "environment", "target": "ip4envx9" })))
        .await;
    assert_eq!(st, StatusCode::OK, "{ip}");
    assert_eq!(ip["target_kind"], "environment");
    assert!(ip["target_label"].as_str().unwrap().contains("ip4envx9.caloud.tw"), "{ip}");
    assert!(env.routes.ip_allows(ip9, "ip4envx9.caloud.tw") && env.routes.ip_allows(ip9, "fixed.dev"));
    assert!(!env.routes.ip_allows(ip9, "elsewhere.dev"));
    // Info: (20261219 - Luphia) 分配中的 IP 不能移除、不能改為共用
    assert_eq!(
        env.call("DELETE", "/api/admin/ips/203.0.113.9", &admin, None).await.0,
        StatusCode::CONFLICT
    );
    let (st, _) = env
        .call("PUT", "/api/admin/ips/203.0.113.9", &admin, Some(json!({ "usage": "shared" })))
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    // Info: (20261219 - Luphia) 專案看得到自己的專屬 IP
    let (_, pj) = env.call("GET", "/api/projects/p-ip", &member, None).await;
    assert_eq!(pj["ips"], json!(["203.0.113.9"]));
    // Info: (20261219 - Luphia) 還沒檢查通過的 IP 不會拿來請用戶設定 DNS：退回環境平臺子網域解析到的位址
    env.mock
        .a
        .lock()
        .unwrap()
        .insert("ip4envx9.caloud.tw".into(), "198.51.100.50".into());
    let (_, l) = env.call("GET", "/api/my/domains", &member, None).await;
    assert_eq!(
        l["domains"][0]["hosts"][0]["dns_records"],
        json!([{ "type": "A", "name": "fixed.dev", "value": "198.51.100.50" }])
    );
    // Info: (20261219 - Luphia) 檢查通過後，根網域的 A 記錄改指專屬 IP
    sqlx::query("UPDATE ip_addresses SET status = 'ready'")
        .execute(&env.db)
        .await
        .unwrap();
    let (_, l) = env.call("GET", "/api/my/domains", &member, None).await;
    assert_eq!(
        l["domains"][0]["hosts"][0]["dns_records"],
        json!([{ "type": "A", "name": "fixed.dev", "value": "203.0.113.9" }])
    );
    // Info: (20261219 - Luphia) 「已指向」以 IP 池為準：指到專屬 IP 才算
    env.mock.a.lock().unwrap().insert("fixed.dev".into(), "203.0.113.1".into());
    sqlx::query("UPDATE domains SET dns_checked_at = 0").execute(&env.db).await.unwrap();
    let (_, h) = env.call("POST", "/api/my/hosts/fixed.dev/check", &member, None).await;
    assert_eq!(h["dns_ok"], false, "指到共用 IP，但這個環境有專屬 IP");
    env.mock.a.lock().unwrap().insert("fixed.dev".into(), "203.0.113.9".into());
    sqlx::query("UPDATE domains SET dns_checked_at = 0").execute(&env.db).await.unwrap();
    let (_, h) = env.call("POST", "/api/my/hosts/fixed.dev/check", &member, None).await;
    assert_eq!(h["dns_ok"], true);

    // Info: (20261219 - Luphia) 改派給單一網域：只剩那個主機名稱
    let (st, ip) = env
        .call("PUT", assign, &admin, Some(json!({ "kind": "domain", "target": "Fixed.dev" })))
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ip["target"], "fixed.dev");
    assert!(env.routes.ip_allows(ip9, "fixed.dev") && !env.routes.ip_allows(ip9, "ip4envx9.caloud.tw"));
    // Info: (20261219 - Luphia) 收回後可以改用途、移除
    let (st, ip) = env.call("DELETE", assign, &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ip["target"], Value::Null);
    // Info: (20261219 - Luphia) PUT null 同樣是收回
    env.call("PUT", assign, &admin, Some(json!({ "kind": "domain", "target": "fixed.dev" })))
        .await;
    let (st, ip) = env.call("PUT", assign, &admin, Some(Value::Null)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ip["target"], Value::Null);
    assert!(!env.routes.ip_allows(ip9, "fixed.dev"));
    let (st, ip) = env
        .call(
            "PUT",
            "/api/admin/ips/203.0.113.9",
            &admin,
            Some(json!({ "usage": "shared", "note": "備用" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ip["note"], "備用");
    assert!(env.routes.ip_allows(ip9, "elsewhere.dev"), "改為共用後不限制");
    assert_eq!(
        env.call("DELETE", "/api/admin/ips/203.0.113.9", &admin, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        env.call("DELETE", "/api/admin/ips/203.0.113.1", &admin, None).await.0,
        StatusCode::NO_CONTENT
    );
    let (_, list) = env.call("GET", ips, &admin, None).await;
    assert_eq!(list, json!([]));
    let actions: Vec<String> = sqlx::query_scalar("SELECT DISTINCT action FROM audit_log WHERE action LIKE 'ip_%' ORDER BY action")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert_eq!(actions, ["ip_assign", "ip_create", "ip_delete", "ip_release", "ip_update"]);
}

// Info: (20261219 - Luphia) FR-OPS-17（ADR 0037 §5）：取得專屬 IP 的平臺子網域自動建立 Cloudflare A 記錄，IP 檢查通過才建立；
// Info: (20261219 - Luphia) 收回時先刪除記錄，刪不掉就不收回
#[tokio::test]
async fn dedicated_ip_manages_cloudflare_records() {
    let env = Env::new().await;
    let (admin, _member) = admin_and_member(&env).await;
    let owner = format!("{:#x}", acct(0xb2));
    let (st, v) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "caloud.tw", "purposes": ["production"], "cloudflare_zone": "caloud.tw", "cloudflare_token": "cf-good" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    seed_project_env(&env, &owner, "p-dns", "dnsenv01", "n-dns", 9).await;
    seed_project_env(&env, &owner, "p-dns2", "dnsenv02", "n-dns", 10).await;
    for body in [
        json!({ "address": "203.0.113.1" }),
        json!({ "address": "203.0.113.9", "usage": "dedicated" }),
    ] {
        assert_eq!(env.call("POST", "/api/admin/ips", &admin, Some(body)).await.0, StatusCode::CREATED);
    }
    let assign = "/api/admin/ips/203.0.113.9/assignment";
    let records = || env.mock.records.lock().unwrap().clone();
    let to = |sub: &str| Some(json!({ "kind": "environment", "target": sub }));

    // Info: (20261219 - Luphia) IP 還沒檢查通過：不建立記錄，等待檢查
    let (st, ip) = env.call("PUT", assign, &admin, to("dnsenv01")).await;
    assert_eq!((st, &ip["dns_status"]), (StatusCode::OK, &json!("pending")), "{ip}");
    assert!(records().is_empty());
    // Info: (20261219 - Luphia) 檢查通過後建立 A 記錄（覆蓋 wildcard）；重複同步不會多建
    sqlx::query("UPDATE ip_addresses SET status = 'ready'")
        .execute(&env.db)
        .await
        .unwrap();
    for _ in 0..2 {
        let (st, ip) = env.call("PUT", assign, &admin, to("dnsenv01")).await;
        assert_eq!((st, &ip["dns_status"]), (StatusCode::OK, &json!("ok")), "{ip}");
    }
    assert_eq!(
        records(),
        [("A".to_string(), "dnsenv01.caloud.tw".to_string(), "203.0.113.9".to_string())]
    );
    // Info: (20261219 - Luphia) 刪除失敗：不收回、不改派，分配維持原狀
    *env.mock.cf_delete_fails.lock().unwrap() = true;
    for (method, body) in [("DELETE", None), ("PUT", to("dnsenv02"))] {
        let (st, e) = env.call(method, assign, &admin, body).await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{e}");
        let msg = e["error"].as_str().unwrap();
        assert!(msg.contains("dnsenv01.caloud.tw") && msg.contains("分配沒有變更"), "{msg}");
        assert!(!msg.contains("cf-good"), "{msg}");
    }
    let (_, list) = env.call("GET", "/api/admin/ips", &admin, None).await;
    let ip = list.as_array().unwrap().iter().find(|i| i["address"] == "203.0.113.9").unwrap();
    assert_eq!((&ip["target"], &ip["dns_status"]), (&json!("dnsenv01"), &json!("ok")));
    // Info: (20261219 - Luphia) 改派：先刪舊記錄再建新記錄
    *env.mock.cf_delete_fails.lock().unwrap() = false;
    let (st, ip) = env.call("PUT", assign, &admin, to("dnsenv02")).await;
    assert_eq!((st, &ip["dns_status"]), (StatusCode::OK, &json!("ok")), "{ip}");
    assert_eq!(
        records(),
        [("A".to_string(), "dnsenv02.caloud.tw".to_string(), "203.0.113.9".to_string())]
    );
    // Info: (20261219 - Luphia) 記錄已被手動刪除：收回照樣成功
    env.mock.records.lock().unwrap().clear();
    *env.mock.cf_delete_fails.lock().unwrap() = true;
    let (st, ip) = env.call("DELETE", assign, &admin, None).await;
    assert_eq!(
        (st, &ip["target"], &ip["dns_status"]),
        (StatusCode::OK, &Value::Null, &Value::Null),
        "{ip}"
    );
    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log WHERE action LIKE 'ip_dns_%' ORDER BY id")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert_eq!(actions, ["ip_dns_create", "ip_dns_delete", "ip_dns_create"]);
}

// Info: (20261219 - Luphia) FR-OPS-17（ADR 0037 §5）：系統服務的主機 port 在下一次部署時改綁到專屬 IP；還沒部署前標示尚未生效
#[tokio::test]
async fn system_service_binds_ports_to_dedicated_ip_on_next_deploy() {
    let env = Env::new().await;
    let (admin, _member) = admin_and_member(&env).await;
    let compose =
        "services:\n  relay:\n    image: x\n    ports: ['443:443', '7842:7842/udp']\n  lk:\n    image: y\n    network_mode: host\n";
    let (st, app) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "name": "relay", "compose_yaml": compose, "privileged": true })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{app}");
    let id = app["id"].as_str().unwrap().to_string();
    env.wait_app_status(&admin, &id, "running").await;
    let override_file = env.dir.join("data/apps").join(&id).join("caloud.override.yml");
    assert!(!std::fs::read_to_string(&override_file).unwrap().contains("CALOUD_BIND_IP"));

    for body in [
        json!({ "address": "203.0.113.1" }),
        json!({ "address": "203.0.113.9", "usage": "dedicated", "bind_address": "10.0.0.9" }),
    ] {
        assert_eq!(env.call("POST", "/api/admin/ips", &admin, Some(body)).await.0, StatusCode::CREATED);
    }
    let assign = "/api/admin/ips/203.0.113.9/assignment";
    let (st, ip) = env.call("PUT", assign, &admin, Some(json!({ "kind": "app", "target": id }))).await;
    assert_eq!(st, StatusCode::OK, "{ip}");
    assert_eq!(ip["redeploy_needed"], true, "分配後還沒部署");
    assert_eq!(ip["dns_status"], "none");

    // Info: (20261219 - Luphia) 重新部署：port 綁在主機上實際的位址（一對一 NAT 時是 bind_address），host 網路的服務取得環境變數
    let (st, _) = env.call("POST", &format!("/api/apps/{id}/deploy"), &admin, None).await;
    assert!(st.is_success(), "{st}");
    env.wait_app_status(&admin, &id, "running").await;
    let ov = std::fs::read_to_string(&override_file).unwrap();
    assert!(ov.contains("10.0.0.9:7842:7842/udp") && !ov.contains("443:443"), "{ov}");
    assert!(ov.contains("CALOUD_BIND_IP: 10.0.0.9"), "{ov}");
    let (_, list) = env.call("GET", "/api/admin/ips", &admin, None).await;
    let ip = list.as_array().unwrap().iter().find(|i| i["address"] == "203.0.113.9").unwrap();
    assert_eq!(ip["redeploy_needed"], false, "{ip}");

    // Info: (20261219 - Luphia) 收回後下一次部署解除綁定
    assert_eq!(env.call("DELETE", assign, &admin, None).await.0, StatusCode::OK);
    env.call("POST", &format!("/api/apps/{id}/deploy"), &admin, None).await;
    env.wait_app_status(&admin, &id, "running").await;
    let ov = std::fs::read_to_string(&override_file).unwrap();
    assert!(!ov.contains("10.0.0.9"), "{ov}");
}

// Info: (20261219 - Luphia) FR-OPS-18（ADR 0041）：專屬 IP 的 TCP port 轉發表：只能指到分配對象的 service、不可轉發的 port、
// Info: (20261219 - Luphia) 目標跟著環境狀態更新、改派時清除
#[tokio::test]
async fn admin_manages_ip_port_forwards() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let owner = format!("{:#x}", acct(0xb2));
    seed_project_env(&env, &owner, "p-fw", "fwenv001", "n-fw", 11).await;
    seed_project_env(&env, &owner, "p-fw2", "fwenv002", "n-fw", 12).await;
    for body in [
        json!({ "address": "203.0.113.1" }),
        json!({ "address": "203.0.113.9", "usage": "dedicated" }),
    ] {
        assert_eq!(env.call("POST", "/api/admin/ips", &admin, Some(body)).await.0, StatusCode::CREATED);
    }
    let fw = "/api/admin/ips/203.0.113.9/forwards";
    let db = json!({ "service": "db", "target_port": 5432 });
    assert_eq!(env.call("GET", fw, &member, None).await.0, StatusCode::FORBIDDEN);
    // Info: (20261219 - Luphia) 共用 IP、還沒分配的專屬 IP 都不能設定
    for path in ["/api/admin/ips/203.0.113.1/forwards/5432", &format!("{fw}/5432")] {
        assert_eq!(
            env.call("PUT", path, &admin, Some(db.clone())).await.0,
            StatusCode::BAD_REQUEST,
            "{path}"
        );
    }
    let assign = "/api/admin/ips/203.0.113.9/assignment";
    env.call("PUT", assign, &admin, Some(json!({ "kind": "environment", "target": "fwenv001" })))
        .await;
    let (st, v) = env.call("GET", fw, &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v, json!({ "forwards": [], "services": ["web", "api", "db"] }));

    // Info: (20261219 - Luphia) 不可轉發的 port、範圍外的 port、不是對象的 service
    for (port, body, why) in [
        (25, db.clone(), "25"),
        (80, db.clone(), "80"),
        (443, db.clone(), "443"),
        (0, db.clone(), "0"),
        (70000, db.clone(), "超出範圍"),
        (5432, json!({ "service": "db", "target_port": 0 }), "服務 port"),
        (5432, json!({ "service": "nope", "target_port": 5432 }), "service 不存在"),
    ] {
        let (st, e) = env.call("PUT", &format!("{fw}/{port}"), &admin, Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{why}: {e}");
    }
    let (st, v) = env.call("PUT", &format!("{fw}/5432"), &admin, Some(db.clone())).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(
        v["forwards"],
        json!([{ "protocol": "tcp", "port": 5432, "service": "db", "target_port": 5432, "proxy_protocol": false, "listening": null }])
    );
    // Info: (20261219 - Luphia) 路由立即生效：目標是服務在環境網段的固定 IP，經環境所在節點的通道
    let dst = "203.0.113.9:5432".parse().unwrap();
    let f = env.routes.lookup_forward(dst).unwrap();
    assert_eq!(
        (f.target.as_deref(), f.node.as_deref(), f.proxy_protocol),
        (Some("10.240.11.12:5432"), Some("n-fw"), false)
    );
    assert_eq!(env.routes.forward_listeners(), [dst]);
    // Info: (20261219 - Luphia) 更新同一個 port；轉接容器回報後顯示監聽狀態
    let (_, v) = env
        .call(
            "PUT",
            &format!("{fw}/5432"),
            &admin,
            Some(json!({ "service": "api", "target_port": 8080, "proxy_protocol": true })),
        )
        .await;
    assert_eq!(v["forwards"].as_array().unwrap().len(), 1);
    let f = env.routes.lookup_forward(dst).unwrap();
    assert_eq!((f.target.as_deref(), f.proxy_protocol), (Some("10.240.11.11:8080"), true));
    env.routes.set_relay_report(Default::default());
    let (_, v) = env.call("GET", fw, &admin, None).await;
    assert_eq!(v["forwards"][0]["listening"], true);
    env.routes.set_relay_report([dst].into_iter().collect());
    let (_, v) = env.call("GET", fw, &admin, None).await;
    assert_eq!(v["forwards"][0]["listening"], false);
    let (_, list) = env.call("GET", "/api/admin/ips", &admin, None).await;
    let ip = list.as_array().unwrap().iter().find(|i| i["address"] == "203.0.113.9").unwrap();
    assert_eq!(ip["forwards"], 1);

    // Info: (20261219 - Luphia) 環境不在執行中：位址照樣監聽，但沒有目標
    sqlx::query("UPDATE environments SET status = 'failed' WHERE subdomain = 'fwenv001'")
        .execute(&env.db)
        .await
        .unwrap();
    env.routes.reload(&env.db).await.unwrap();
    assert_eq!(env.routes.lookup_forward(dst).unwrap().target, None);

    // Info: (20261219 - Luphia) 每個 IP 最多 32 筆
    for port in 6000..6031 {
        sqlx::query("INSERT INTO ip_forwards (address, port, service, target_port, created_by, created_at) VALUES ('203.0.113.9', ?, 'web', 1, 'x', 0)")
            .bind(port)
            .execute(&env.db)
            .await
            .unwrap();
    }
    assert_eq!(
        env.call("PUT", &format!("{fw}/7000"), &admin, Some(db.clone())).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        env.call("PUT", &format!("{fw}/6000"), &admin, Some(db.clone())).await.0,
        StatusCode::OK,
        "更新既有的不受上限影響"
    );
    // Info: (20261219 - Luphia) 刪除；不存在回 404
    let (st, v) = env.call("DELETE", &format!("{fw}/6000"), &admin, None).await;
    assert_eq!((st, v["forwards"].as_array().unwrap().len()), (StatusCode::OK, 31));
    assert_eq!(
        env.call("DELETE", &format!("{fw}/6000"), &admin, None).await.0,
        StatusCode::NOT_FOUND
    );
    // Info: (20261219 - Luphia) 重複分配給同一個對象不動轉發表；改派到另一個對象時清除
    env.call("PUT", assign, &admin, Some(json!({ "kind": "environment", "target": "fwenv001" })))
        .await;
    let (_, v) = env.call("GET", fw, &admin, None).await;
    assert_eq!(v["forwards"].as_array().unwrap().len(), 31);
    env.call("PUT", assign, &admin, Some(json!({ "kind": "environment", "target": "fwenv002" })))
        .await;
    let (_, v) = env.call("GET", fw, &admin, None).await;
    assert_eq!(v["forwards"], json!([]));
    assert!(env.routes.forward_listeners().is_empty());
    let actions: Vec<String> = sqlx::query_scalar("SELECT DISTINCT action FROM audit_log WHERE action LIKE 'ip_forward_%' ORDER BY action")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert_eq!(actions, ["ip_forward_delete", "ip_forward_set"]);
}

// Info: (20261219 - Luphia) FR-OPS-19（ADR 0042）：Runner 直連的專屬 IP：網段群組、只給群組內節點上的 production 環境、
// Info: (20261219 - Luphia) TCP／UDP 轉發與出站、真正的 agent 套用清單並回報狀態、收回後移除
#[tokio::test]
async fn runner_direct_ip_is_bound_by_the_agent() {
    use caloud_runner::client::{run_once, Options};
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let owner = format!("{:#x}", acct(0xb2));

    // Info: (20261219 - Luphia) 替身 ip／iptables：記錄指令；`ip addr` 會反映加減過的位址
    let bin = env.dir.join("ipbin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = |name: &str, body: String| {
        let path = bin.join(name);
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", bin.join("cmd.log").display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    };
    let addrs = bin.join("addrs");
    std::fs::write(&addrs, "2: eno1    inet 211.22.118.146/29 scope global eno1\n").unwrap();
    let ip_bin = script(
        "ip",
        format!(
            "case \"$*\" in *'route show default') echo 'default via 211.22.118.145 dev eno1';; *'addr show dev eno1') cat '{a}';; \
             'addr add '*) echo \"2: eno1    inet $3 scope global eno1\" >> '{a}';; 'addr del '*) grep -v \" $3 \" '{a}' > '{a}.n'; mv '{a}.n' '{a}';; esac; exit 0",
            a = addrs.display()
        ),
    );
    let iptables = script("iptables", "exit 0".into());
    let cmds = || std::fs::read_to_string(bin.join("cmd.log")).unwrap_or_default();

    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let mut ips = caloud_runner::ips::IpManager::new(env.dir.join("agent-ip"), ip_bin, iptables);
    ips.arping_bin = "/nonexistent/arping".into();
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: "runner-ip".into(),
        state_dir: env.dir.join("agent-ip"),
        ips,
        ..Default::default()
    };
    let agent = tokio::spawn(async move { run_once(&opts).await });
    let node = wait_node(&env, &admin, "runner-ip", "active").await;
    let node_id = node["id"].as_str().unwrap().to_string();
    assert_eq!(node["segment"], Value::Null);

    // Info: (20261219 - Luphia) 群組還沒有節點：不能登記；設定群組（名稱檢查、權限）
    let direct = json!({ "address": "211.22.118.147", "usage": "dedicated", "location": "office" });
    assert_eq!(
        env.call("POST", "/api/admin/ips", &admin, Some(direct.clone())).await.0,
        StatusCode::BAD_REQUEST
    );
    let seg = format!("/api/admin/nodes/{node_id}/segment");
    assert_eq!(
        env.call("PUT", &seg, &member, Some(json!({ "segment": "office" }))).await.0,
        StatusCode::FORBIDDEN
    );
    for bad in ["Edge", "a b", "-x", &"x".repeat(33)] {
        assert_eq!(
            env.call("PUT", &seg, &admin, Some(json!({ "segment": bad }))).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    let (st, n) = env.call("PUT", &seg, &admin, Some(json!({ "segment": "Office" }))).await;
    assert_eq!((st, &n["segment"]), (StatusCode::OK, &json!("office")), "{n}");
    // Info: (20261219 - Luphia) 直連 IP：只能是專屬、IPv4
    for (body, why) in [
        (json!({ "address": "211.22.118.147", "location": "office" }), "共用"),
        (
            json!({ "address": "2001:db8::9", "usage": "dedicated", "location": "office" }),
            "IPv6",
        ),
    ] {
        assert_eq!(
            env.call("POST", "/api/admin/ips", &admin, Some(body)).await.0,
            StatusCode::BAD_REQUEST,
            "{why}"
        );
    }
    let (st, ip) = env.call("POST", "/api/admin/ips", &admin, Some(direct)).await;
    assert_eq!((st, &ip["location"]), (StatusCode::CREATED, &json!("office")), "{ip}");

    // Info: (20261219 - Luphia) 只能分配給這個群組節點上的 production 環境
    seed_project_env(&env, &owner, "p-dr", "drenv001", &node_id, 13).await;
    seed_project_env(&env, &owner, "p-dr2", "drenv002", "n-elsewhere", 14).await;
    let assign = "/api/admin/ips/211.22.118.147/assignment";
    let (st, _) = env
        .call("PUT", assign, &admin, Some(json!({ "kind": "domain", "target": "x.dev" })))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, e) = env
        .call("PUT", assign, &admin, Some(json!({ "kind": "environment", "target": "drenv002" })))
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("office"), "{e}");
    let (st, ip) = env
        .call(
            "PUT",
            assign,
            &admin,
            Some(json!({ "kind": "environment", "target": "drenv001", "egress": true })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{ip}");
    assert_eq!(
        (&ip["egress"], &ip["node_name"], &ip["dns_status"]),
        (&json!(true), &json!("runner-ip"), &json!("none"))
    );

    // Info: (20261219 - Luphia) 轉發表：UDP 可以、80 可以（直連不經平臺的 HTTP）、25 與 PROXY protocol 不行
    let fw = "/api/admin/ips/211.22.118.147/forwards";
    for (port, body, want) in [
        (
            7842,
            json!({ "service": "web", "target_port": 3000, "protocol": "udp" }),
            StatusCode::OK,
        ),
        (7842, json!({ "service": "api", "target_port": 8080 }), StatusCode::OK),
        (80, json!({ "service": "web", "target_port": 3000 }), StatusCode::OK),
        (25, json!({ "service": "web", "target_port": 25 }), StatusCode::BAD_REQUEST),
        (
            9000,
            json!({ "service": "web", "target_port": 1, "proxy_protocol": true }),
            StatusCode::BAD_REQUEST,
        ),
        (
            9000,
            json!({ "service": "web", "target_port": 1, "protocol": "sctp" }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (st, v) = env.call("PUT", &format!("{fw}/{port}"), &admin, Some(body.clone())).await;
        assert_eq!(st, want, "{port} {body}: {v}");
    }
    let (_, v) = env.call("GET", fw, &admin, None).await;
    assert_eq!(v["forwards"].as_array().unwrap().len(), 3, "同一個 port 的 tcp 與 udp 是兩筆：{v}");
    assert_eq!(v["forwards"][0]["listening"], Value::Null);
    assert!(env.routes.forward_listeners().is_empty(), "直連的轉發不經 Edge");

    // Info: (20261219 - Luphia) agent 套用：加位址、DNAT（TCP 與 UDP）、其餘丟棄、出站 SNAT；回報後狀態為可用
    // Info: (20261227 - Luphia) FR-OPS-19 macOS 逐次啟動替身命令時保留排程餘裕，仍逐項核對所有轉發。
    let mut ready = false;
    for _ in 0..500 {
        let (_, list) = env.call("GET", "/api/admin/ips", &admin, None).await;
        let applied = cmds();
        if list[0]["status"] == "ready"
            && applied.contains("--dport 80 ")
            && applied.contains("-p udp --dport 7842 ")
            && applied.contains("-p tcp --dport 7842 ")
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let log = cmds();
    assert!(ready, "{log}");
    assert!(log.contains("addr add 211.22.118.147/32 dev eno1"), "{log}");
    assert!(
        log.contains("-d 211.22.118.147 -p udp --dport 7842 -j DNAT --to-destination 10.240.13.10:3000"),
        "{log}"
    );
    assert!(
        log.contains("-d 211.22.118.147 -p tcp --dport 7842 -j DNAT --to-destination 10.240.13.11:8080"),
        "{log}"
    );
    assert!(log.contains("-A CALOUD-IP-IN -d 211.22.118.147 -j DROP"), "{log}");
    assert!(
        log.contains("-A CALOUD-IP-SNAT -s 10.240.0.0/24 ! -o cld+ -j SNAT --to-source 211.22.118.147"),
        "{log}"
    );
    // Info: (20261219 - Luphia) 使用中不能改群組；Edge 的 IP 不能轉 UDP、不能設出站
    assert_eq!(
        env.call("PUT", &seg, &admin, Some(json!({ "segment": null }))).await.0,
        StatusCode::CONFLICT
    );
    env.call("POST", "/api/admin/ips", &admin, Some(json!({ "address": "203.0.113.1" })))
        .await;
    env.call(
        "POST",
        "/api/admin/ips",
        &admin,
        Some(json!({ "address": "203.0.113.9", "usage": "dedicated" })),
    )
    .await;
    let edge = "/api/admin/ips/203.0.113.9";
    let (st, _) = env
        .call(
            "PUT",
            &format!("{edge}/assignment"),
            &admin,
            Some(json!({ "kind": "environment", "target": "drenv001", "egress": true })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    env.call(
        "PUT",
        &format!("{edge}/assignment"),
        &admin,
        Some(json!({ "kind": "environment", "target": "drenv001" })),
    )
    .await;
    let (st, _) = env
        .call(
            "PUT",
            &format!("{edge}/forwards/7000"),
            &admin,
            Some(json!({ "service": "web", "target_port": 3000, "protocol": "udp" })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Info: (20261219 - Luphia) 刪除一筆轉發（指定協定）；收回後 agent 移除位址，狀態回到尚未檢查，群組可以清除
    let (st, v) = env.call("DELETE", &format!("{fw}/7842?protocol=udp"), &admin, None).await;
    assert_eq!((st, v["forwards"].as_array().unwrap().len()), (StatusCode::OK, 2));
    let (st, ip) = env.call("DELETE", assign, &admin, None).await;
    assert_eq!(
        (st, &ip["status"], &ip["forwards"]),
        (StatusCode::OK, &json!("pending"), &json!(0)),
        "{ip}"
    );
    let mut gone = false;
    for _ in 0..500 {
        if cmds().contains("addr del 211.22.118.147/32 dev eno1") {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(gone, "{}", cmds());
    // Info: (20261219 - Luphia) 替身 ip 先記下指令才改寫位址檔：等檔案更新，避免在負載高時讀到舊內容
    for _ in 0..500 {
        if !std::fs::read_to_string(&addrs).unwrap().contains("211.22.118.147") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        std::fs::read_to_string(&addrs).unwrap(),
        "2: eno1    inet 211.22.118.146/29 scope global eno1\n",
        "主機原本的位址不動"
    );
    // Info: (20261229 - Luphia) FR-OPS-46 透過 WebSocket 核對既有私址轉送，拒絕改寫主機與其他連接埠。
    std::fs::write(&addrs, "2: eno1 inet 10.171.0.197/24 scope global eno1\n").unwrap();
    let eip = |addr: &str, bind: &str| json!({"address":addr,"usage":"dedicated","location":"office","bind_address":bind});
    for (addr, bind, status) in [
        ("203.0.113.11", "203.0.113.12", StatusCode::BAD_REQUEST),
        ("203.0.113.11", "10.171.0.197", StatusCode::CREATED),
        ("203.0.113.12", "10.171.0.197", StatusCode::CONFLICT),
    ] {
        assert_eq!(env.call("POST", "/api/admin/ips", &admin, Some(eip(addr, bind))).await.0, status);
    }
    let path = "/api/admin/ips/203.0.113.11/assignment";
    for (egress, status) in [(true, StatusCode::BAD_REQUEST), (false, StatusCode::OK)] {
        assert_eq!(
            env.call(
                "PUT",
                path,
                &admin,
                Some(json!({"kind":"environment","target":"drenv001","egress":egress}))
            )
            .await
            .0,
            status
        );
    }
    for (proto, port, target, status) in [
        ("tcp", 4720, 4720, StatusCode::BAD_REQUEST),
        ("udp", 443, 4720, StatusCode::BAD_REQUEST),
        ("udp", 4720, 22, StatusCode::BAD_REQUEST),
        ("udp", 4720, 4720, StatusCode::OK),
    ] {
        let body = json!({"service":"web","target_port":target,"protocol":proto});
        assert_eq!(
            env.call("PUT", &format!("/api/admin/ips/203.0.113.11/forwards/{port}"), &admin, Some(body))
                .await
                .0,
            status
        );
    }
    let rule = "-i eno1 -d 10.171.0.197 -p udp --dport 4720 -j DNAT --to-destination 10.240.13.10:4720";
    for _ in 0..500 {
        if cmds().contains(rule) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(cmds().contains(rule));
    assert!(!cmds().contains("addr add 203.0.113.11"));
    let invalid = json!({"kind":"environment","target":"drenv002"});
    assert_eq!(env.call("PUT", path, &admin, Some(invalid)).await.0, StatusCode::CONFLICT);
    let (_, table) = env.call("GET", "/api/admin/ips/203.0.113.11/forwards", &admin, None).await;
    assert_eq!(table["forwards"].as_array().unwrap().len(), 1);
    assert_eq!(env.call("DELETE", path, &admin, None).await.0, StatusCode::OK);
    let (st, n) = env.call("PUT", &seg, &admin, Some(json!({ "segment": null }))).await;
    assert_eq!((st, &n["segment"]), (StatusCode::OK, &Value::Null));
    agent.abort();
}

// Info: (20261219 - Luphia) ───────────────────────── 用戶托管網域（ADR 0038） ─────────────────────────

/// Info: (20261219 - Luphia) 建立一個節點、屬於 `owner` 的專案與運作中的 production 環境（web 為對外服務，另有 api）
async fn seed_project_env(env: &Env, owner: &str, pid: &str, sub: &str, node: &str, octet: u8) {
    sqlx::query(
        "INSERT INTO nodes (id, name, specs, alloc_cpu, alloc_mem, token_hash, last_seen, created_at) VALUES (?, 'n', '{}', 1000, 1000, ?, 0, 0) \
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(node)
    .bind(format!("h-{node}"))
    .execute(&env.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO projects (id, owner, name, repo_url, status, created_at, updated_at) VALUES (?, ?, ?, 'https://x/y', 'ready', 0, 0)",
    )
    .bind(pid)
    .bind(owner)
    .bind(format!("proj-{pid}"))
    .execute(&env.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO environments (subdomain, hostname, kind, node, subnet_index, compose, public_service, public_port, public_ip, cpu_millis, memory_bytes, \
         status, services, created_by, created_at, updated_at, project, commit_sha) \
         VALUES (?, ?, 'production', ?, (SELECT COUNT(*) FROM environments), ?, 'web', 3000, ?, 100, 100, 'running', ?, ?, 0, 0, ?, 'abc')",
    )
    .bind(sub)
    .bind(format!("{sub}.caloud.tw"))
    .bind(node)
    .bind("services:\n  web:\n    expose: [3000]\n  api:\n    expose: [8080]\n  db:\n    image: postgres\n")
    .bind(format!("10.240.{octet}.10"))
    .bind(json!([{ "name": "web", "ip": format!("10.240.{octet}.10") }, { "name": "api", "ip": format!("10.240.{octet}.11") }, { "name": "db", "ip": format!("10.240.{octet}.12") }]).to_string())
    .bind(owner)
    .bind(pid)
    .execute(&env.db)
    .await
    .unwrap();
}

async fn approve(env: &Env, admin: &str, user: &Value) {
    let (st, _) = env
        .call(
            "PUT",
            &format!("/api/users/{}", user["account"].as_str().unwrap()),
            admin,
            Some(json!({ "role": "member" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
}

// Info: (20261219 - Luphia) FR-DOM-11、FR-DOM-12、FR-DOM-14：托管、驗證、主機名稱指到自己專案的服務、DNS 指向後才申請憑證
#[tokio::test]
async fn user_hosts_domain_and_points_hosts_at_own_project() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (member, m) = env.login(acct(0xb2)).await;
    let (other, o) = env.login(acct(0xc3)).await;
    approve(&env, &admin, &m).await;
    approve(&env, &admin, &o).await;
    let owner = m["account"].as_str().unwrap().to_string();
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;

    // Info: (20261219 - Luphia) 托管：正規化、產生 TXT
    let (st, d) = env
        .call("POST", "/api/my/domains", &member, Some(json!({ "hostname": " Example.COM. " })))
        .await;
    assert_eq!(st, StatusCode::CREATED, "{d}");
    assert_eq!(d["hostname"], "example.com");
    assert_eq!(d["state"], "pending");
    assert_eq!(d["dns_records"][0]["type"], "TXT");
    assert_eq!(d["dns_records"][0]["name"], "_caloud-challenge.example.com");
    let token = d["dns_records"][0]["value"].as_str().unwrap().to_string();
    assert_eq!(d["hosts"][0]["hostname"], "example.com");
    assert_eq!(d["hosts"][0]["state"], "unverified");

    // Info: (20261219 - Luphia) 不能托管：公共後綴、平臺網域、格式錯誤
    for bad in ["com.tw", "github.io", "x.caloud.tw", "caloud.tw", "nodot"] {
        let (st, _) = env.call("POST", "/api/my/domains", &member, Some(json!({ "hostname": bad }))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}");
    }
    // Info: (20261219 - Luphia) 全站唯一，含上層與下層
    for taken in ["example.com", "shop.example.com"] {
        let (st, _) = env
            .call("POST", "/api/my/domains", &other, Some(json!({ "hostname": taken })))
            .await;
        assert_eq!(st, StatusCode::CONFLICT, "{taken}");
    }
    let (st, _) = env
        .call("POST", "/api/my/domains", &other, Some(json!({ "hostname": "deep.other.org" })))
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = env
        .call("POST", "/api/my/domains", &member, Some(json!({ "hostname": "other.org" })))
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "下層已被他人托管");

    // Info: (20261219 - Luphia) 驗證：TXT 不存在 → 400；設定後通過
    let (st, _) = env.call("POST", "/api/my/domains/example.com/verify", &member, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = env.call("POST", "/api/my/domains/example.com/verify", &other, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    env.mock.txt.lock().unwrap().insert("_caloud-challenge.example.com".into(), token);
    let (st, d) = env.call("POST", "/api/my/domains/example.com/verify", &member, None).await;
    assert_eq!(st, StatusCode::OK, "{d}");
    assert_eq!(d["state"], "verified");

    seed_project_env(&env, &owner, "p-mine", "zb0s9r4b", "n-ud", 1).await;
    seed_project_env(&env, o["account"].as_str().unwrap(), "p-theirs", "ab1cd2ef", "n-ud", 2).await;

    // Info: (20261219 - Luphia) 可以指向的目標：自己的專案、環境、服務與宣告的 port
    let (st, t) = env.call("GET", "/api/my/hosts/example.com/targets", &member, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(t["projects"].as_array().unwrap().len(), 1);
    let e = &t["projects"][0]["envs"][0];
    assert_eq!(e["env"], "production");
    assert_eq!(e["hostname"], "zb0s9r4b.caloud.tw");
    let ports = |name: &str| e["services"].as_array().unwrap().iter().find(|x| x["name"] == name).unwrap()["ports"].clone();
    assert_eq!(ports("web"), json!([3000]));
    assert_eq!(ports("api"), json!([8080]));

    // Info: (20261219 - Luphia) 主機名稱必須在托管網域之下；指向要合法，失敗時不留下半成品
    let hosts = "/api/my/domains/example.com/hosts";
    for (body, why) in [
        (json!({ "hostname": "api.elsewhere.com" }), "不在托管網域之下"),
        (json!({ "hostname": "example.com" }), "根網域要選擇專案"),
        (json!({ "hostname": "api.example.com", "project_id": "p-theirs" }), "別人的專案"),
        (
            json!({ "hostname": "api.example.com", "project_id": "p-mine", "env": "staging" }),
            "沒有 staging 環境",
        ),
        (
            json!({ "hostname": "api.example.com", "project_id": "p-mine", "service": "nope", "port": 80 }),
            "沒有這個 service",
        ),
        (
            json!({ "hostname": "api.example.com", "project_id": "p-mine", "service": "api" }),
            "其他 service 要指定 port",
        ),
        (
            json!({ "hostname": "api.example.com", "project_id": "p-mine", "tls_mode": "passthrough" }),
            "直通要指定 port",
        ),
    ] {
        let (st, b) = env.call("POST", hosts, &member, Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{why}: {b}");
    }
    let (st, _) = env
        .call("POST", hosts, &other, Some(json!({ "hostname": "api.example.com" })))
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Info: (20261219 - Luphia) 子網域指到 api 服務的 8080：經環境所在節點的通道，目標是該服務的固定 IP
    let (st, h) = env
        .call(
            "POST",
            hosts,
            &member,
            Some(json!({ "hostname": "API.example.com", "project_id": "p-mine", "service": "api", "port": 8080 })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{h}");
    assert_eq!(h["hostname"], "api.example.com");
    assert_eq!(h["env"], "production");
    assert_eq!(h["state"], "waiting_dns");
    assert_eq!(
        h["dns_records"],
        json!([{ "type": "CNAME", "name": "api.example.com", "value": "zb0s9r4b.caloud.tw" }])
    );
    let up = env.routes.lookup_route("api.example.com").unwrap();
    assert_eq!(up.target, "http://10.240.1.11:8080");
    assert_eq!(up.node.as_deref(), Some("n-ud"));
    // Info: (20261219 - Luphia) 托管網域本身（根網域）可從「新增主機名稱」指到對外服務
    let (st, h) = env
        .call(
            "POST",
            hosts,
            &member,
            Some(json!({ "hostname": "Example.com.", "project_id": "p-mine" })),
        )
        .await;
    assert!(st.is_success(), "{h}");
    assert_eq!(
        (h["hostname"].as_str(), h["apex"].as_bool()),
        (Some("example.com"), Some(true)),
        "{h}"
    );
    assert_eq!(env.routes.lookup("example.com").as_deref(), Some("http://10.240.1.10:3000"));
    // Info: (20261219 - Luphia) 已指向時再「新增」→ 409，改指用 PUT
    let (st, e) = env
        .call(
            "POST",
            hosts,
            &member,
            Some(json!({ "hostname": "example.com", "project_id": "p-mine" })),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    let (st, h) = env
        .call("PUT", "/api/my/hosts/example.com", &member, Some(json!({ "project_id": "p-mine" })))
        .await;
    assert_eq!(st, StatusCode::OK, "{h}");
    // Info: (20261219 - Luphia) 直通：443 依 SNI 轉到服務的 tls_port，80 仍照 port 轉發
    let (st, _) = env
        .call(
            "POST",
            hosts,
            &member,
            Some(json!({ "hostname": "tls.example.com", "project_id": "p-mine", "service": "api", "port": 8080, "tls_mode": "passthrough", "tls_port": 8443 })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(
        env.routes.lookup_passthrough("tls.example.com").as_deref(),
        Some("10.240.1.11:8443")
    );
    // Info: (20261219 - Luphia) 其他人不能改、不能看目標
    for (method, path) in [
        ("PUT", "/api/my/hosts/api.example.com"),
        ("GET", "/api/my/hosts/api.example.com/targets"),
        ("DELETE", "/api/my/hosts/api.example.com"),
        ("DELETE", "/api/my/domains/example.com"),
    ] {
        let body = (method == "PUT").then(|| json!({ "project_id": null }));
        assert_eq!(
            env.call(method, path, &other, body).await.0,
            StatusCode::FORBIDDEN,
            "{method} {path}"
        );
    }
    // Info: (20261219 - Luphia) 系統服務的網域 API 看不到用戶網域
    let (_, sys) = env.call("GET", "/api/domains", &admin, None).await;
    assert_eq!(sys, json!([]));
    assert_eq!(
        env.call("DELETE", "/api/domains/api.example.com", &admin, None).await.0,
        StatusCode::NOT_FOUND
    );

    // Info: (20261219 - Luphia) DNS 尚未指向：不申請憑證
    let wanted = || async {
        caloud_api::certs::wanted(&env.state)
            .await
            .unwrap()
            .into_iter()
            .map(|w| w.name)
            .collect::<Vec<_>>()
    };
    assert!(!wanted().await.iter().any(|n| n.ends_with("example.com")));
    // Info: (20261219 - Luphia) DNS 指到環境平臺子網域解析到的位址後：已指向、申請憑證；直通的主機名稱不申請
    {
        let mut a = env.mock.a.lock().unwrap();
        a.insert("zb0s9r4b.caloud.tw".into(), "203.0.113.9".into());
        a.insert("api.example.com".into(), "203.0.113.9".into());
        a.insert("example.com".into(), "198.51.100.7".into());
        a.insert("tls.example.com".into(), "203.0.113.9".into());
    }
    sqlx::query("UPDATE domains SET dns_checked_at = 0 WHERE scope = 'user'")
        .execute(&env.db)
        .await
        .unwrap();
    let (st, h) = env.call("POST", "/api/my/hosts/api.example.com/check", &member, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h["dns_ok"], true);
    assert_eq!(h["state"], "live");
    // Info: (20261219 - Luphia) 指到別處的不算
    let (_, h) = env.call("POST", "/api/my/hosts/example.com/check", &member, None).await;
    assert_eq!(h["dns_ok"], false);
    // Info: (20261219 - Luphia) 根網域用 A 記錄，值為環境平臺子網域目前的位址
    assert_eq!(
        h["dns_records"],
        json!([{ "type": "A", "name": "example.com", "value": "203.0.113.9" }])
    );
    env.call("POST", "/api/my/hosts/tls.example.com/check", &member, None).await;
    let names = wanted().await;
    assert!(names.contains(&"api.example.com".to_string()), "{names:?}");
    assert!(!names.contains(&"example.com".to_string()) && !names.contains(&"tls.example.com".to_string()));

    // Info: (20261219 - Luphia) 列表：托管網域本身排第一，其餘依名稱
    let (_, l) = env.call("GET", "/api/my/domains", &member, None).await;
    assert_eq!(l["limits"], json!({ "max_domains": 5, "max_hosts": 20 }));
    let list: Vec<&str> = l["domains"][0]["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["hostname"].as_str().unwrap())
        .collect();
    assert_eq!(list, ["example.com", "api.example.com", "tls.example.com"]);
    let (_, l) = env.call("GET", "/api/my/domains?all=true", &admin, None).await;
    assert_eq!(l["domains"].as_array().unwrap().len(), 2);
    assert_eq!(l["limits"], Value::Null);
    // Info: (20261219 - Luphia) 專案頁列出指向它的主機名稱
    let (_, p) = env.call("GET", "/api/projects/p-mine", &member, None).await;
    assert_eq!(p["hosts"].as_array().unwrap().len(), 3);

    // Info: (20261219 - Luphia) 改指不需要重新驗證；解除指向即停止轉發
    let (st, h) = env
        .call(
            "PUT",
            "/api/my/hosts/api.example.com",
            &member,
            Some(json!({ "project_id": "p-mine", "service": "web" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h["service"], Value::Null);
    assert_eq!(h["dns_ok"], true, "同一個環境不必重新等 DNS");
    assert_eq!(env.routes.lookup("api.example.com").as_deref(), Some("http://10.240.1.10:3000"));
    let (_, h) = env
        .call("PUT", "/api/my/hosts/api.example.com", &member, Some(json!({ "project_id": null })))
        .await;
    assert_eq!(h["state"], "unbound");
    assert!(env.routes.lookup("api.example.com").is_none());
    env.call(
        "PUT",
        "/api/my/hosts/api.example.com",
        &member,
        Some(json!({ "project_id": "p-mine" })),
    )
    .await;

    // Info: (20261219 - Luphia) 封鎖清單擋路由；解除後恢復
    env.call(
        "POST",
        "/api/admin/blocked-hosts",
        &admin,
        Some(json!({ "hostname": "api.example.com", "reason": "釣魚" })),
    )
    .await;
    assert!(env.routes.lookup("api.example.com").is_none() && env.routes.lookup("example.com").is_some());
    env.call("DELETE", "/api/admin/blocked-hosts/api.example.com", &admin, None).await;
    assert!(env.routes.lookup("api.example.com").is_some());
    // Info: (20261219 - Luphia) 用戶停用即停止路由
    let m_path = format!("/api/users/{owner}");
    env.call("PUT", &m_path, &admin, Some(json!({ "role": "disabled" }))).await;
    assert!(env.routes.lookup("api.example.com").is_none() && env.routes.lookup("example.com").is_none());
    env.call("PUT", &m_path, &admin, Some(json!({ "role": "member" }))).await;
    assert!(env.routes.lookup("example.com").is_some());
    let (member, _) = env.login(acct(0xb2)).await;

    // Info: (20261219 - Luphia) 環境刪除 → 主機名稱改為未指向，但保留
    sqlx::query("DELETE FROM environments WHERE subdomain = 'zb0s9r4b'")
        .execute(&env.db)
        .await
        .unwrap();
    env.routes.reload(&env.db).await.unwrap();
    assert!(env.routes.lookup("example.com").is_none());
    let (_, l) = env.call("GET", "/api/my/domains", &member, None).await;
    assert!(l["domains"][0]["hosts"].as_array().unwrap().iter().all(|h| h["state"] == "unbound"));

    // Info: (20261219 - Luphia) 刪除：托管網域本身不能用主機名稱端點刪；刪除托管網域連同主機名稱
    assert_eq!(
        env.call("DELETE", "/api/my/hosts/example.com", &member, None).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        env.call("DELETE", "/api/my/hosts/tls.example.com", &member, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        env.call("DELETE", "/api/my/domains/example.com", &member, None).await.0,
        StatusCode::NO_CONTENT
    );
    let (_, l) = env.call("GET", "/api/my/domains", &member, None).await;
    assert_eq!(l["domains"], json!([]));
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM domains WHERE hostname LIKE '%example.com'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(left, 0);

    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT action FROM audit_log WHERE action LIKE 'domain_%' AND action != 'domain_pool_create' ORDER BY action",
    )
    .fetch_all(&env.db)
    .await
    .unwrap();
    assert_eq!(
        actions,
        ["domain_bind", "domain_host", "domain_release", "domain_unbind", "domain_verify"]
    );
}

// Info: (20261219 - Luphia) FR-DOM-13：數量上限、每日重驗、失效 7 天停止路由、再 30 天釋出、未驗證 7 天釋出
#[tokio::test]
async fn user_domain_limits_reverify_and_release() {
    use caloud_api::service::user_domains::{sweep, RELEASE_AFTER, SUSPEND_AFTER};
    const DAY: i64 = 86_400;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let owner = format!("{:#x}", acct(0xb2));
    let host = |h: &str| json!({ "hostname": h });

    // Info: (20261219 - Luphia) 後台設定上限；Member 不能看
    assert_eq!(
        env.call("GET", "/api/admin/domain-settings", &member, None).await.0,
        StatusCode::FORBIDDEN
    );
    let (st, _) = env
        .call(
            "PUT",
            "/api/admin/domain-settings",
            &admin,
            Some(json!({ "max_domains": 0, "max_hosts": 1 })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, set) = env
        .call(
            "PUT",
            "/api/admin/domain-settings",
            &admin,
            Some(json!({ "max_domains": 1, "max_hosts": 1 })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(set["max_domains"], 1);
    assert_eq!(
        env.call("POST", "/api/my/domains", &member, Some(host("one.com"))).await.0,
        StatusCode::CREATED
    );
    assert_eq!(
        env.call("POST", "/api/my/domains", &member, Some(host("two.com"))).await.0,
        StatusCode::CONFLICT
    );
    // Info: (20261219 - Luphia) 個別用戶的上限覆蓋全站預設
    let (st, set) = env
        .call(
            "PUT",
            &format!("/api/admin/domain-settings/users/{owner}"),
            &admin,
            Some(json!({ "max_domains": 3 })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(set["users"], json!([{ "account": owner, "max_domains": 3 }]));
    assert_eq!(
        env.call("POST", "/api/my/domains", &member, Some(host("two.com"))).await.0,
        StatusCode::CREATED
    );
    // Info: (20261219 - Luphia) 每個托管網域的主機名稱數
    let hosts = "/api/my/domains/one.com/hosts";
    assert_eq!(
        env.call("POST", hosts, &member, Some(host("a.one.com"))).await.0,
        StatusCode::CREATED
    );
    assert_eq!(
        env.call("POST", hosts, &member, Some(host("b.one.com"))).await.0,
        StatusCode::CONFLICT
    );
    // Info: (20261219 - Luphia) Admin 不受限
    for h in ["adm1.net", "adm2.net"] {
        assert_eq!(
            env.call("POST", "/api/my/domains", &admin, Some(host(h))).await.0,
            StatusCode::CREATED
        );
    }

    // Info: (20261219 - Luphia) 驗證 one.com 並指到環境
    let token: String = sqlx::query_scalar("SELECT verify_token FROM domains WHERE hostname = 'one.com'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    env.mock
        .txt
        .lock()
        .unwrap()
        .insert("_caloud-challenge.one.com".into(), token.clone());
    env.call("POST", "/api/my/domains/one.com/verify", &member, None).await;
    seed_project_env(&env, &owner, "p-one", "kq3mz8xa", "n-rv", 3).await;
    env.call("PUT", "/api/my/hosts/one.com", &member, Some(json!({ "project_id": "p-one" })))
        .await;
    assert!(env.routes.lookup("one.com").is_some());
    let state = || async {
        let (_, l) = env.call("GET", "/api/my/domains", &member, None).await;
        l["domains"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["hostname"] == "one.com")
            .map(|d| d["state"].as_str().unwrap().to_string())
    };
    let t0 = caloud_core::now();

    // Info: (20261219 - Luphia) 24 小時內不重複檢查；TXT 還在 → 維持
    env.mock.txt.lock().unwrap().remove("_caloud-challenge.one.com");
    sweep(&env.state, t0 + 3600).await.unwrap();
    assert_eq!(state().await.as_deref(), Some("verified"));
    // Info: (20261219 - Luphia) TXT 失效：先標記，仍在轉發
    let t1 = t0 + DAY + 60;
    sweep(&env.state, t1).await.unwrap();
    assert_eq!(state().await.as_deref(), Some("failing"));
    assert!(env.routes.lookup("one.com").is_some());
    // Info: (20261219 - Luphia) 期間恢復 → 清除
    env.mock
        .txt
        .lock()
        .unwrap()
        .insert("_caloud-challenge.one.com".into(), token.clone());
    sweep(&env.state, t1 + DAY).await.unwrap();
    assert_eq!(state().await.as_deref(), Some("verified"));
    // Info: (20261219 - Luphia) 再次失效，連續 7 天 → 停止路由
    env.mock.txt.lock().unwrap().remove("_caloud-challenge.one.com");
    let t2 = t1 + 2 * DAY;
    sweep(&env.state, t2).await.unwrap();
    sweep(&env.state, t2 + SUSPEND_AFTER - DAY).await.unwrap();
    assert_eq!(state().await.as_deref(), Some("failing"));
    sweep(&env.state, t2 + SUSPEND_AFTER).await.unwrap();
    assert_eq!(state().await.as_deref(), Some("suspended"));
    assert!(env.routes.lookup("one.com").is_none());
    // Info: (20261219 - Luphia) 停止後 TXT 恢復 → 自動恢復路由
    env.mock.txt.lock().unwrap().insert("_caloud-challenge.one.com".into(), token);
    sweep(&env.state, t2 + SUSPEND_AFTER + DAY).await.unwrap();
    assert_eq!(state().await.as_deref(), Some("verified"));
    assert!(env.routes.lookup("one.com").is_some());
    // Info: (20261219 - Luphia) 失效後再 30 天 → 釋出，其他人可以托管
    env.mock.txt.lock().unwrap().remove("_caloud-challenge.one.com");
    let t3 = t2 + SUSPEND_AFTER + 2 * DAY;
    sweep(&env.state, t3).await.unwrap();
    sweep(&env.state, t3 + SUSPEND_AFTER).await.unwrap();
    sweep(&env.state, t3 + SUSPEND_AFTER + RELEASE_AFTER - DAY).await.unwrap();
    assert_eq!(state().await.as_deref(), Some("suspended"));
    sweep(&env.state, t3 + SUSPEND_AFTER + RELEASE_AFTER).await.unwrap();
    assert_eq!(state().await, None);
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM domains WHERE hostname LIKE '%one.com'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(left, 0, "主機名稱一併釋出");

    // Info: (20261219 - Luphia) 一直沒有驗證的托管網域 7 天後釋出（上面的 sweep 已超過 7 天）
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM domains WHERE hostname IN ('two.com', 'adm1.net')")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(pending, 0);
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT action FROM audit_log WHERE action IN ('domain_suspend', 'domain_release', 'domain_settings') ORDER BY action",
    )
    .fetch_all(&env.db)
    .await
    .unwrap();
    assert_eq!(actions, ["domain_release", "domain_settings", "domain_suspend"]);
}

// Info: (20261219 - Luphia) FR-DOM-14：指到 staging 的主機名稱也能喚醒休眠中的環境、計入閒置時間；背景任務重新檢查尚未指向的 DNS
#[tokio::test]
async fn user_host_wakes_staging_and_dns_is_rechecked() {
    use caloud_api::service::{staging, user_domains};
    let env = Env::new().await;
    let (_admin, member) = admin_and_member(&env).await;
    let owner = format!("{:#x}", acct(0xb2));
    env.call("POST", "/api/my/domains", &member, Some(json!({ "hostname": "wake.dev" })))
        .await;
    sqlx::query("UPDATE domains SET verified = 1, verify_checked_at = ? WHERE hostname = 'wake.dev'")
        .bind(caloud_core::now())
        .execute(&env.db)
        .await
        .unwrap();
    seed_project_env(&env, &owner, "p-wake", "stg4wake8abc", "n-wake", 4).await;
    sqlx::query("UPDATE environments SET kind = 'staging', status = 'sleeping' WHERE subdomain = 'stg4wake8abc'")
        .execute(&env.db)
        .await
        .unwrap();
    let (st, h) = env
        .call(
            "POST",
            "/api/my/domains/wake.dev/hosts",
            &member,
            Some(json!({ "hostname": "beta.wake.dev", "project_id": "p-wake", "env": "staging" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{h}");
    assert_eq!(h["env"], "staging");
    assert!(env.routes.lookup_route("beta.wake.dev").unwrap().sleeping);

    // Info: (20261219 - Luphia) 請求時間記在環境上
    env.routes.touch("beta.wake.dev");
    staging::sweep(&env.state, 7200, false).await.unwrap();
    let last: Option<i64> = sqlx::query_scalar("SELECT last_request_at FROM environments WHERE subdomain = 'stg4wake8abc'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert!(last.is_some_and(|t| t > 0));
    // Info: (20261219 - Luphia) 節點沒有連線時不喚醒（與平臺子網域相同的規則），但找得到環境
    assert!(!staging::wake(&env.state, "beta.wake.dev").await.unwrap());
    assert!(!staging::wake(&env.state, "nope.wake.dev").await.unwrap());

    // Info: (20261219 - Luphia) DNS 之後才指向：背景任務 5 分鐘後重新檢查
    assert_eq!(h["dns_ok"], false);
    {
        let mut a = env.mock.a.lock().unwrap();
        a.insert("stg4wake8abc.caloud.tw".into(), "203.0.113.9\n203.0.113.10".into());
        a.insert("beta.wake.dev".into(), "203.0.113.10".into());
    }
    let t = caloud_core::now();
    user_domains::sweep(&env.state, t + 60).await.unwrap();
    let ok = || async {
        sqlx::query_scalar::<_, bool>("SELECT dns_ok FROM domains WHERE hostname = 'beta.wake.dev'")
            .fetch_one(&env.db)
            .await
            .unwrap()
    };
    assert!(!ok().await, "5 分鐘內不重查");
    user_domains::sweep(&env.state, t + 400).await.unwrap();
    assert!(ok().await);
}

// Info: (20261219 - Luphia) FR-DOM-15：Member 的 MCP 網域工具
#[tokio::test]
async fn mcp_tools_manage_user_domains() {
    let env = Env::new().await;
    let (_admin, member) = admin_and_member(&env).await;
    let owner = format!("{:#x}", acct(0xb2));
    let token = env.create_token(&member, "Claude Code").await;
    let tools: Vec<String> = env.rpc(&token, "tools/list", json!({})).await["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    for t in [
        "list_my_domains",
        "host_domain",
        "verify_my_domain",
        "set_domain_host",
        "remove_domain_host",
        "release_domain",
        "claim_domain",
    ] {
        assert!(tools.contains(&t.to_string()), "{t}");
    }
    let init = env.rpc(&token, "initialize", json!({ "protocolVersion": "2025-06-18" })).await;
    assert!(init["result"]["instructions"].as_str().unwrap().contains("host_domain"));

    let r = env.tool(&token, "host_domain", json!({ "domain": "Shop.Example.org" })).await;
    let d = &r["structuredContent"];
    assert_eq!(d["hostname"], "shop.example.org");
    let txt = d["dns_records"][0].clone();
    // Info: (20261219 - Luphia) 尚未驗證：錯誤以 isError 回報
    let r = env.tool(&token, "verify_my_domain", json!({ "domain": "shop.example.org" })).await;
    assert_eq!(r["isError"], true);
    env.mock.txt.lock().unwrap().insert(
        txt["name"].as_str().unwrap().to_string(),
        txt["value"].as_str().unwrap().to_string(),
    );
    let r = env.tool(&token, "verify_my_domain", json!({ "domain": "shop.example.org" })).await;
    assert_eq!(r["structuredContent"]["state"], "verified");

    seed_project_env(&env, &owner, "p-mcp", "mc7pq2rs", "n-mcp", 5).await;
    let r = env.tool(&token, "list_my_domains", json!({})).await;
    assert_eq!(r["structuredContent"]["domains"][0]["hostname"], "shop.example.org");
    assert_eq!(r["structuredContent"]["targets"][0]["id"], "p-mcp");

    // Info: (20261219 - Luphia) 主機名稱不存在時自動建立在所屬的托管網域下
    let r = env
        .tool(
            &token,
            "set_domain_host",
            json!({ "hostname": "api.shop.example.org", "project_id": "p-mcp", "service": "api", "port": 8080 }),
        )
        .await;
    assert_eq!(r["structuredContent"]["parent"], "shop.example.org", "{r}");
    assert_eq!(r["structuredContent"]["dns_records"][0]["type"], "CNAME");
    assert_eq!(
        env.routes.lookup("api.shop.example.org").as_deref(),
        Some("http://10.240.5.11:8080")
    );
    // Info: (20261219 - Luphia) 已存在時改指；直通
    let r = env
        .tool(
            &token,
            "set_domain_host",
            json!({ "hostname": "api.shop.example.org", "project_id": "p-mcp", "tls_passthrough_port": 8443 }),
        )
        .await;
    assert_eq!(r["structuredContent"]["tls_mode"], "passthrough");
    let r = env
        .tool(
            &token,
            "set_domain_host",
            json!({ "hostname": "x.unknown.org", "project_id": "p-mcp" }),
        )
        .await;
    assert_eq!(r["isError"], true);
    let r = env
        .tool(
            &token,
            "set_domain_host",
            json!({ "hostname": "api.shop.example.org", "project_id": null }),
        )
        .await;
    assert_eq!(r["structuredContent"]["state"], "unbound");

    // Info: (20261219 - Luphia) 刪除類需要 confirm
    let r = env
        .tool(
            &token,
            "remove_domain_host",
            json!({ "hostname": "api.shop.example.org", "confirm": false }),
        )
        .await;
    assert!(r["isError"] == true || r == Value::Null, "{r}");
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM domains WHERE hostname = 'api.shop.example.org'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(exists, 1);
    let r = env
        .tool(
            &token,
            "remove_domain_host",
            json!({ "hostname": "api.shop.example.org", "confirm": true }),
        )
        .await;
    assert_eq!(r["structuredContent"]["deleted"], "api.shop.example.org");
    let r = env
        .tool(&token, "release_domain", json!({ "domain": "shop.example.org", "confirm": true }))
        .await;
    assert_eq!(r["structuredContent"]["deleted"], "shop.example.org");
    let via: Vec<String> = sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'domain_host'")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert!(via[0].contains("via=mcp:Claude Code"), "{via:?}");
}

// Info: (20261219 - Luphia) FR-DOM-16：系統服務網域開放申請子網域（ADR 0043 補充）
#[tokio::test]
async fn system_domain_can_open_subdomain_claims() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production"] })),
    )
    .await;
    env.mock.a.lock().unwrap().insert("*.caloud.tw".into(), "203.0.113.10".into());
    let (st, d) = env
        .call("POST", "/api/domains", &admin, Some(json!({ "hostname": "cafeca.io" })))
        .await;
    assert_eq!(st, StatusCode::CREATED, "{d}");
    assert_eq!(d["claimable"], false);
    let url = "/api/domains/cafeca.io/claimable";
    let on = json!({ "claimable": true });
    // Info: (20261219 - Luphia) 只有主網域可以開放：子網域、與平臺網域池重疊的網域 → 409 並說明原因
    for (host, why) in [("relay.cafeca.io", "子網域"), ("www.caloud.tw", "caloud.tw")] {
        let (st, _) = env.call("POST", "/api/domains", &admin, Some(json!({ "hostname": host }))).await;
        assert_eq!(st, StatusCode::CREATED);
        let (st, e) = env
            .call("PUT", &format!("/api/domains/{host}/claimable"), &admin, Some(on.clone()))
            .await;
        assert_eq!(st, StatusCode::CONFLICT, "{e}");
        assert!(e["error"].as_str().unwrap().contains(why), "{e}");
    }
    let (st, _) = env.call("GET", "/api/admin/claimable-domains", &member, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, l) = env.call("GET", "/api/admin/claimable-domains", &admin, None).await;
    assert_eq!(st, StatusCode::OK, "{l}");
    let row = |l: &serde_json::Value, h: &str| {
        l["domains"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["hostname"] == h)
            .cloned()
            .unwrap()
    };
    // Info: (20261219 - Luphia) 網域池也在清單上（萬用字元 DNS 由 Cloudflare 管理）
    assert_eq!(
        (row(&l, "caloud.tw")["source"].as_str(), row(&l, "caloud.tw")["claimable"].as_bool()),
        (Some("pool"), Some(false))
    );
    assert_eq!(row(&l, "cafeca.io")["source"], "system");
    assert!(row(&l, "cafeca.io")["blocked"].is_null(), "{l}");
    // Info: (20261219 - Luphia) 清單不查 DNS
    assert!(row(&l, "cafeca.io")["dns_ok"].is_null(), "{l}");
    assert!(row(&l, "relay.cafeca.io")["blocked"].as_str().unwrap().contains("子網域"));
    assert!(row(&l, "www.caloud.tw")["blocked"].as_str().unwrap().contains("caloud.tw"));
    // Info: (20261219 - Luphia) 未驗證 → 409
    let (st, e) = env.call("PUT", url, &admin, Some(on.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    env.mock
        .txt
        .lock()
        .unwrap()
        .insert("_caloud-challenge.cafeca.io".into(), d["verify_token"].as_str().unwrap().into());
    let (st, _) = env.call("POST", "/api/domains/cafeca.io/verify", &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    // Info: (20261219 - Luphia) 萬用字元 DNS 沒有設定，或沒有指到 Edge → 409 並說明要設定的紀錄
    let (st, e) = env.call("PUT", url, &admin, Some(on.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("*.cafeca.io"), "{e}");
    env.mock.a.lock().unwrap().insert("*.cafeca.io".into(), "198.51.100.1".into());
    let (st, e) = env.call("PUT", url, &admin, Some(on.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("203.0.113.10"), "{e}");
    // Info: (20261219 - Luphia) 開著 Cloudflare 代理：查到 Cloudflare 位址 → 提示改成 DNS only
    env.mock.a.lock().unwrap().insert("*.cafeca.io".into(), "104.21.84.142".into());
    let (st, e) = env.call("PUT", url, &admin, Some(on.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("DNS only"), "{e}");
    let (st, r) = env.call("GET", "/api/admin/claimable-domains/cafeca.io", &admin, None).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    let (st, _) = env.call("GET", "/api/admin/claimable-domains/nope.example", &admin, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(
        (r["dns_ok"].as_bool(), r["dns_proxied"].as_bool()),
        (Some(false), Some(true)),
        "{r}"
    );
    // Info: (20261219 - Luphia) Member 不能設定
    let (st, _) = env.call("PUT", url, &member, Some(on.clone())).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    env.mock.a.lock().unwrap().insert("*.cafeca.io".into(), "203.0.113.10".into());
    let (st, d) = env.call("PUT", url, &admin, Some(on.clone())).await;
    assert_eq!(st, StatusCode::OK, "{d}");
    assert_eq!(d["claimable"], true);

    // Info: (20261219 - Luphia) Member 可以申請；名稱本身不由網域池憑證涵蓋（HTTP-01 個別申請）
    let (_, list) = env.call("GET", "/api/my/domains", &member, None).await;
    assert_eq!(list["claim"]["pools"], json!(["cafeca.io"]));
    let (st, c) = env
        .call(
            "POST",
            "/api/my/claims",
            &member,
            Some(json!({ "name": "aquamind", "pool": "cafeca.io" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{c}");
    assert_eq!(
        (c["hostname"].as_str(), c["pool"].as_str(), c["platform_cert"].as_bool()),
        (Some("aquamind.cafeca.io"), Some("cafeca.io"), Some(false)),
        "{c}"
    );
    // Info: (20261219 - Luphia) 管理清單：DNS 就緒、已申請 1 個
    let (_, l) = env.call("GET", "/api/admin/claimable-domains", &admin, None).await;
    assert_eq!((l["claimed"].as_i64(), l["users"].as_i64()), (Some(1), Some(1)), "{l}");
    let (_, r) = env.call("GET", "/api/admin/claimable-domains/cafeca.io", &admin, None).await;
    assert_eq!(
        (r["claimable"].as_bool(), r["dns_ok"].as_bool(), r["claims"].as_i64()),
        (Some(true), Some(true), Some(1)),
        "{r}"
    );
    // Info: (20261219 - Luphia) 底下的名稱只能申請，不能另外托管
    let (st, e) = env
        .call("POST", "/api/my/domains", &member, Some(json!({ "hostname": "shop.cafeca.io" })))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    // Info: (20261219 - Luphia) 還有申請的名稱：不能刪除網域
    let (st, e) = env.call("DELETE", "/api/domains/cafeca.io", &admin, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    // Info: (20261219 - Luphia) 關閉：停止新的申請，已申請的名稱照常
    let (st, d) = env.call("PUT", url, &admin, Some(json!({ "claimable": false }))).await;
    assert_eq!((st, d["claimable"].as_bool()), (StatusCode::OK, Some(false)));
    let (_, list) = env.call("GET", "/api/my/domains", &member, None).await;
    assert_eq!(list["claim"]["pools"], json!([]));
    assert!(list["domains"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["hostname"] == "aquamind.cafeca.io"));
    let audits: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'domain_claimable'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(audits, 2);
}

// Info: (20261219 - Luphia) FR-DOM-16、FR-DOM-17：依字數等級申請平臺子網域（ADR 0043）
#[tokio::test]
async fn user_claims_platform_subdomain_by_tier() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let owner = format!("{:#x}", acct(0xb2));

    // Info: (20261219 - Luphia) 沒有開放申請的網域池
    let (st, b) = env
        .call("POST", "/api/my/claims", &member, Some(json!({ "name": "aquamind" })))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{b}");
    let (st, _) = env
        .call(
            "POST",
            "/api/admin/domain-pools",
            &admin,
            Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify", "claim"] })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);

    // Info: (20261219 - Luphia) 預設等級：只有一般（5 字以上）1 個
    let (_, list) = env.call("GET", "/api/my/domains", &member, None).await;
    assert_eq!(list["claim"]["pools"], json!(["caloud.tw"]));
    let tiers = list["claim"]["tiers"].as_array().unwrap();
    assert_eq!(tiers.len(), 4);
    assert_eq!(tiers[3]["name"], "一般");
    assert_eq!(tiers[3]["quota"], 1);
    assert_eq!(tiers[0]["quota"], 0);

    // Info: (20261219 - Luphia) 檢查：可申請、等級、不可申請的原因
    let check = |name: &str| format!("/api/my/claims/check?name={name}");
    let (st, c) = env.call("GET", &check("AquaMind"), &member, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(c["available"], true, "{c}");
    assert_eq!(c["hostname"], "aquamind.caloud.tw");
    assert_eq!(c["tier"]["name"], "一般");
    for (name, why) in [
        ("ab", "頂級預設不開放"),
        ("my-app", "保留字分段"),
        ("mycaloud", "包含長保留字"),
        ("a.b", "只能一層"),
        ("-bad", "格式"),
    ] {
        let (st, c) = env.call("GET", &check(name), &member, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(c["available"], false, "{why}: {c}");
        assert!(c["reason"].as_str().is_some(), "{why}");
    }
    let (_, c) = env.call("GET", &check("happy"), &member, None).await;
    assert_eq!(c["available"], true, "app 只擋分段，不擋包含：{c}");

    // Info: (20261219 - Luphia) 環境正在使用的子網域不能申請
    seed_project_env(&env, &owner, "p-claim", "zb0s9r4b", "n-cl", 1).await;
    let (st, _) = env
        .call("POST", "/api/my/claims", &member, Some(json!({ "name": "zb0s9r4b" })))
        .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Info: (20261219 - Luphia) 申請：免驗證、免 DNS，計入一般等級
    let (st, d) = env
        .call("POST", "/api/my/claims", &member, Some(json!({ "name": "aquamind.caloud.tw" })))
        .await;
    assert_eq!(st, StatusCode::CREATED, "{d}");
    assert_eq!(d["hostname"], "aquamind.caloud.tw");
    assert_eq!(d["pool"], "caloud.tw");
    assert_eq!(d["tier"]["name"], "一般");
    assert_eq!(d["state"], "verified");
    assert_eq!(d["dns_records"], json!([]));
    let (st, _) = env
        .call("POST", "/api/my/claims", &member, Some(json!({ "name": "aquamind" })))
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "已被使用");
    let (st, b) = env
        .call("POST", "/api/my/claims", &member, Some(json!({ "name": "secondname" })))
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "一般配額已滿：{b}");
    // Info: (20261219 - Luphia) 不計入托管網域數，也不參與 TXT 重驗
    let (_, list) = env.call("GET", "/api/my/domains", &member, None).await;
    assert_eq!(list["claim"]["tiers"][3]["used"], 1);

    // Info: (20261219 - Luphia) 指向：DNS 由平臺設定，立即「已指向」，不需要用戶設定記錄
    let (st, h) = env
        .call(
            "PUT",
            "/api/my/hosts/aquamind.caloud.tw",
            &member,
            Some(json!({ "project_id": "p-claim" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{h}");
    assert_eq!(h["dns_ok"], true);
    assert_eq!(h["state"], "live");
    assert_eq!(h["dns_records"], json!([]));
    assert!(env.routes.lookup_route("aquamind.caloud.tw").is_some());
    // Info: (20261219 - Luphia) 底下可以建立主機名稱（不受「平臺網域」限制）
    let (st, h) = env
        .call(
            "POST",
            "/api/my/domains/aquamind.caloud.tw/hosts",
            &member,
            Some(json!({ "hostname": "beta.aquamind.caloud.tw", "project_id": "p-claim" })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{h}");
    assert_eq!(h["dns_records"], json!([]));
    // Info: (20261219 - Luphia) 驗證端點對申請的名稱是空操作
    let (st, d) = env.call("POST", "/api/my/domains/aquamind.caloud.tw/verify", &member, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(d["state"], "verified");
    // Info: (20261219 - Luphia) 每日重驗不會停用申請的名稱
    caloud_api::service::user_domains::sweep(&env.state, caloud_core::now() + 40 * 86_400)
        .await
        .unwrap();
    let (_, list) = env.call("GET", "/api/my/domains", &member, None).await;
    assert_eq!(list["domains"][0]["state"], "verified");

    // Info: (20261219 - Luphia) 後台：等級重疊被拒、整份取代；個別用戶配額
    let (st, set) = env.call("GET", "/api/admin/domain-settings", &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    let ids: Vec<i64> = set["tiers"].as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect();
    let (st, _) = env
        .call(
            "PUT",
            "/api/admin/domain-settings/tiers",
            &admin,
            Some(json!({ "tiers": [
                { "id": ids[0], "name": "頂級", "min_len": 1, "max_len": 3, "quota": 0 },
                { "id": ids[1], "name": "稀有", "min_len": 3, "max_len": 4, "quota": 0 },
            ] })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "重疊");
    let (st, _) = env
        .call("PUT", "/api/admin/domain-settings/tiers", &member, Some(json!({ "tiers": [] })))
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, set) = env
        .call(
            "PUT",
            "/api/admin/domain-settings/tiers",
            &admin,
            Some(json!({ "tiers": [
                { "id": ids[0], "name": "頂級", "min_len": 1, "max_len": 3, "quota": 0 },
                { "id": ids[3], "name": "一般", "min_len": 4, "max_len": 63, "quota": 2 },
            ] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{set}");
    assert_eq!(set["tiers"].as_array().unwrap().len(), 2);
    let (st, _) = env.call("POST", "/api/my/claims", &member, Some(json!({ "name": "aqua" }))).await;
    assert_eq!(st, StatusCode::CREATED, "4 字改屬一般，配額 2");
    let (st, _) = env.call("POST", "/api/my/claims", &member, Some(json!({ "name": "zz" }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "頂級配額 0");
    let (st, set) = env
        .call(
            "PUT",
            &format!("/api/admin/domain-settings/users/{owner}/claims"),
            &admin,
            Some(json!({ "quotas": { (ids[0].to_string()): 1 } })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{set}");
    assert_eq!(set["claim_users"][0]["quotas"][ids[0].to_string()], 1);
    let (st, d) = env.call("POST", "/api/my/claims", &member, Some(json!({ "name": "zz" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{d}");
    assert_eq!(d["tier"]["name"], "頂級");
    let (st, _) = env
        .call(
            "PUT",
            &format!("/api/admin/domain-settings/users/{owner}/claims"),
            &admin,
            Some(json!({ "quotas": { "9999": 1 } })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "不存在的等級");

    // Info: (20261219 - Luphia) Admin 不受保留字與配額限制
    let (st, d) = env.call("POST", "/api/my/claims", &admin, Some(json!({ "name": "www" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{d}");

    // Info: (20261219 - Luphia) 釋放後可被他人申請；環境 ID 產生器不會用到已申請的名稱（domains 已登記）
    let (st, _) = env.call("DELETE", "/api/my/domains/aqua.caloud.tw", &member, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, c) = env.call("GET", &check("aqua"), &admin, None).await;
    assert_eq!(c["available"], true);

    // Info: (20261219 - Luphia) 稽核
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT action FROM audit_log WHERE action IN ('domain_claim', 'claim_tiers', 'claim_limits') ORDER BY action",
    )
    .fetch_all(&env.state.db)
    .await
    .unwrap();
    assert_eq!(actions, vec!["claim_limits", "claim_tiers", "domain_claim"]);
}

// Info: (20261219 - Luphia) FR-DOM-18（ADR 0045）：可用的自訂網域成為主要網址，並改寫用戶變數中的舊網址
#[tokio::test]
async fn custom_domain_becomes_primary_and_rewrites_origin_vars() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let owner = format!("{:#x}", acct(0xb2));
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify", "claim"] })),
    )
    .await;
    let (_, set) = env.call("GET", "/api/admin/domain-settings", &admin, None).await;
    let general = set["tiers"].as_array().unwrap().iter().find(|t| t["name"] == "一般").unwrap()["id"]
        .as_i64()
        .unwrap();
    env.call(
        "PUT",
        &format!("/api/admin/domain-settings/users/{owner}/claims"),
        &admin,
        Some(json!({ "quotas": { (general.to_string()): 3 } })),
    )
    .await;
    seed_project_env(&env, &owner, "p-prim", "pm1x2y3z", "n-prim", 3).await;
    let sys = "pm1x2y3z.caloud.tw";
    let vars = "/api/projects/p-prim/vars";
    let (st, b) = env
        .call(
            "PUT",
            vars,
            &member,
            Some(json!({ "set": { "SITE_URL": format!("https://{sys}/app"), "CALLBACK": format!("http://{sys}/cb"), "PLAIN": "hello-world-value" } })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let value = |name: &'static str| {
        let db = env.db.clone();
        let key = env.state.master_key.clone().unwrap();
        async move {
            let enc: String =
                sqlx::query_scalar("SELECT value_enc FROM project_vars WHERE project = 'p-prim' AND env = 'production' AND name = ?")
                    .bind(name)
                    .fetch_one(&db)
                    .await
                    .unwrap();
            String::from_utf8(key.open("project_var", &format!("p-prim:production:{name}"), &enc).unwrap()).unwrap()
        }
    };
    let rev = |env: &Env| {
        let db = env.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT vars_rev FROM projects WHERE id = 'p-prim'")
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    let host_of = |p: &Value, h: &str| p["hosts"].as_array().unwrap().iter().find(|x| x["hostname"] == h).cloned().unwrap();

    // Info: (20261219 - Luphia) 指向後（平臺子網域，DNS 立即可用）成為主要網址；變數改寫
    for name in ["aquamind", "shopfront"] {
        let (st, b) = env.call("POST", "/api/my/claims", &member, Some(json!({ "name": name }))).await;
        assert_eq!(st, StatusCode::CREATED, "{b}");
    }
    let r0 = rev(&env).await;
    let (st, h) = env
        .call(
            "PUT",
            "/api/my/hosts/aquamind.caloud.tw",
            &member,
            Some(json!({ "project_id": "p-prim" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{h}");
    assert_eq!(value("SITE_URL").await, "https://aquamind.caloud.tw/app");
    assert_eq!(value("CALLBACK").await, "https://aquamind.caloud.tw/cb", "http 一併改為 https");
    assert_eq!(value("PLAIN").await, "hello-world-value");
    assert_eq!(rev(&env).await, r0 + 1, "提示重新部署");
    let (_, p) = env.call("GET", "/api/projects/p-prim", &member, None).await;
    let a = host_of(&p, "aquamind.caloud.tw");
    assert_eq!(
        (a["primary"].as_bool(), a["eligible"].as_bool(), a["preferred"].as_bool()),
        (Some(true), Some(true), Some(false))
    );
    if p["deployment"].is_object() {
        assert_eq!(p["deployment"]["url"], "https://aquamind.caloud.tw");
        assert_eq!(p["deployment"]["system_url"], format!("https://{sys}"));
    }

    // Info: (20261219 - Luphia) 第二個指向的不會取代最早的；設為主要後改寫；指定沒有指到這個環境的主機名稱 → 400
    env.call(
        "PUT",
        "/api/my/hosts/shopfront.caloud.tw",
        &member,
        Some(json!({ "project_id": "p-prim" })),
    )
    .await;
    assert_eq!(value("SITE_URL").await, "https://aquamind.caloud.tw/app");
    let primary = "/api/projects/p-prim/primary-host";
    let (st, r) = env
        .call("PUT", primary, &member, Some(json!({ "hostname": "shopfront.caloud.tw" })))
        .await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert_eq!(r["url"], "https://shopfront.caloud.tw");
    assert_eq!(r["rewritten"], json!(["CALLBACK", "SITE_URL"]));
    assert_eq!(value("SITE_URL").await, "https://shopfront.caloud.tw/app");
    let (st, _) = env
        .call("PUT", primary, &member, Some(json!({ "hostname": "nope.example.com" })))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = env.call("PUT", primary, &admin, Some(json!({ "env": "staging" }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "沒有 staging 環境");

    // Info: (20261219 - Luphia) 解除指定的主機名稱：退回最早指向的
    env.call(
        "PUT",
        "/api/my/hosts/shopfront.caloud.tw",
        &member,
        Some(json!({ "project_id": null })),
    )
    .await;
    assert_eq!(value("SITE_URL").await, "https://aquamind.caloud.tw/app");

    // Info: (20261219 - Luphia) DNS 不再指向（背景任務）：退回平臺子網域
    sqlx::query("UPDATE domains SET dns_ok = 0, dns_checked_at = ? WHERE hostname = 'aquamind.caloud.tw'")
        .bind(caloud_core::now())
        .execute(&env.db)
        .await
        .unwrap();
    caloud_api::service::user_domains::sweep(&env.state, caloud_core::now())
        .await
        .unwrap();
    assert_eq!(value("SITE_URL").await, format!("https://{sys}/app"));
    let (_, p) = env.call("GET", "/api/projects/p-prim", &member, None).await;
    assert_eq!(host_of(&p, "aquamind.caloud.tw")["primary"], false);

    // Info: (20261219 - Luphia) 稽核：系統改寫只記名稱與主機名稱；設定主要網址
    let details: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'project_vars' AND detail LIKE '%rewrite%' ORDER BY id")
            .fetch_all(&env.db)
            .await
            .unwrap();
    assert_eq!(details.len(), 4, "{details:?}");
    assert!(details
        .iter()
        .all(|d| d.starts_with("via=system; production: rewrite") && !d.contains("/app")));
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'project_primary_host'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

// Info: (20261219 - Luphia) ───────────────────────── MCP OAuth（FR-MCP-14、FR-MCP-09、FR-MCP-15，ADR 0046） ─────────────────────────

/// Info: (20261219 - Luphia) 以 Client ID Metadata Document 識別的替身用戶端（開發模式允許 http 與本機位址）
async fn spawn_cimd(name: &str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client_id = format!("http://{}/client.json", listener.local_addr().unwrap());
    let doc = json!({ "client_id": client_id, "client_name": name,
        "redirect_uris": ["http://localhost/callback", "https://claude.ai/api/mcp/auth_callback"],
        "token_endpoint_auth_method": "none" });
    let app = Router::new().route("/client.json", get(move || async move { Json(doc) }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    client_id
}

fn pkce() -> (String, String) {
    use base64::Engine;
    let verifier = format!("v{}", uuid::Uuid::new_v4().simple()).repeat(2);
    let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
    (verifier, base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest.as_ref()))
}

fn hidden(html: &str, name: &str) -> String {
    let key = format!("name=\"{name}\" value=\"");
    let start = html.find(&key).unwrap_or_else(|| panic!("找不到 {name}")) + key.len();
    html[start..].split('"').next().unwrap().replace("&amp;", "&")
}

fn query_param(location: &str, key: &str) -> Option<String> {
    reqwest::Url::parse(location)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

impl Env {
    fn no_redirect(&self) -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    /// Info: (20261219 - Luphia) 走完授權頁：回傳授權碼與 PKCE verifier；`keep` 為送出時勾選的範圍（caloud:read 一律送出）
    async fn oauth_code(&self, cookie: &str, client_id: &str, scope: &str, keep: &[&str]) -> (String, String) {
        self.oauth_code_with(cookie, client_id, scope, keep, None).await
    }

    /// Info: (20261219 - Luphia) `origin_header`：表單送出時的 `Origin`（None＝本站）；瀏覽器在某些情況送 `null`，此時以 `Sec-Fetch-Site` 判斷
    async fn oauth_code_with(
        &self,
        cookie: &str,
        client_id: &str,
        scope: &str,
        keep: &[&str],
        origin_header: Option<&str>,
    ) -> (String, String) {
        let (verifier, challenge) = pkce();
        let http = self.no_redirect();
        let q = [
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", "http://localhost:4567/callback"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", "st-1"),
            ("scope", scope),
            ("resource", &format!("{}/mcp", self.origin)),
        ];
        let res = http
            .get(self.url("/oauth/authorize"))
            .query(&q)
            .header("cookie", cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let html = res.text().await.unwrap();
        let mut form: Vec<(String, String)> = [
            "client_id",
            "redirect_uri",
            "response_type",
            "code_challenge",
            "code_challenge_method",
            "state",
            "resource",
            "requested_scope",
            "csrf",
        ]
        .iter()
        .map(|k| (k.to_string(), hidden(&html, k)))
        .collect();
        form.push(("scope".into(), "caloud:read".into()));
        for k in keep {
            form.push(("scope".into(), k.to_string()));
        }
        form.push(("decision".into(), "allow".into()));
        let res = http
            .post(self.url("/oauth/authorize"))
            .header("cookie", cookie)
            .header("origin", origin_header.unwrap_or(&self.origin))
            .header("sec-fetch-site", "same-origin")
            .form(&form)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FOUND);
        let loc = res.headers()["location"].to_str().unwrap().to_string();
        assert!(loc.starts_with("http://localhost:4567/callback?"), "{loc}");
        assert_eq!(query_param(&loc, "state").as_deref(), Some("st-1"));
        assert_eq!(query_param(&loc, "iss").as_deref(), Some(self.origin.as_str()));
        (query_param(&loc, "code").unwrap(), verifier)
    }

    async fn oauth_token(&self, form: &[(&str, &str)]) -> (StatusCode, Value) {
        let res = self.http.post(self.url("/oauth/token")).form(form).send().await.unwrap();
        let st = res.status();
        (st, res.json().await.unwrap())
    }
}

#[tokio::test]
async fn mcp_oauth_authorization_flow() {
    let env = Env::new().await;
    let client_id = spawn_cimd("Test Client").await;
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;

    // Info: (20261219 - Luphia) 探索：401 指向受保護資源中繼資料
    let (st, h, _) = env.mcp_raw(None, ping, &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let wa = h["www-authenticate"].to_str().unwrap();
    assert!(
        wa.contains(&format!(
            "resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
            env.origin
        )),
        "{wa}"
    );
    let pr: Value = env
        .http
        .get(env.url("/.well-known/oauth-protected-resource/mcp"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pr["resource"], format!("{}/mcp", env.origin));
    assert_eq!(pr["authorization_servers"], json!([env.origin]));
    let asm: Value = env
        .http
        .get(env.url("/.well-known/oauth-authorization-server"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(asm["client_id_metadata_document_supported"], true);
    assert_eq!(asm["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(asm["token_endpoint_auth_methods_supported"], json!(["none"]));
    assert!(asm.get("registration_endpoint").is_none(), "不開放動態註冊");

    let (admin, _) = env.login(acct(0xa1)).await;
    let http = env.no_redirect();
    let (_, challenge) = pkce();
    let base_q = |redirect: &str| {
        vec![
            ("response_type".to_string(), "code".to_string()),
            ("client_id".to_string(), client_id.clone()),
            ("redirect_uri".to_string(), redirect.to_string()),
            ("code_challenge".to_string(), challenge.clone()),
            ("code_challenge_method".to_string(), "S256".to_string()),
            ("state".to_string(), "s".to_string()),
        ]
    };

    // Info: (20261219 - Luphia) 未登入（SameSite=Strict 的 cookie 不會跨站帶上）：導回管理介面確認登入
    let res = http
        .get(env.url("/oauth/authorize"))
        .query(&base_q("http://localhost:1/callback"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FOUND);
    let loc = res.headers()["location"].to_str().unwrap().to_string();
    assert!(query_param(&loc, "next").unwrap().starts_with("/oauth/authorize?"), "{loc}");

    // Info: (20261219 - Luphia) 回呼網址不在 CIMD 清單：顯示錯誤，不轉址
    let res = http
        .get(env.url("/oauth/authorize"))
        .query(&base_q("https://evil.example/cb"))
        .header("cookie", &admin)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(res.headers().get("location").is_none());
    // Info: (20261219 - Luphia) 不是 CIMD 網址的 client_id（動態註冊的用戶端）
    let mut q = base_q("http://localhost:1/callback");
    q[1].1 = "abc123".into();
    let res = http
        .get(env.url("/oauth/authorize"))
        .query(&q)
        .header("cookie", &admin)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    // Info: (20261219 - Luphia) 沒有 PKCE：轉址回用戶端帶錯誤
    let mut q = base_q("http://localhost:1/callback");
    q.retain(|(k, _)| k != "code_challenge_method");
    let res = http
        .get(env.url("/oauth/authorize"))
        .query(&q)
        .header("cookie", &admin)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FOUND);
    assert_eq!(
        query_param(res.headers()["location"].to_str().unwrap(), "error").as_deref(),
        Some("invalid_request")
    );

    // Info: (20261219 - Luphia) 授權頁：用戶端名稱、範圍、CSP、不含 JavaScript
    let res = http
        .get(env.url("/oauth/authorize"))
        .query(&base_q("http://localhost:1/callback"))
        .header("cookie", &admin)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let csp = res.headers()["content-security-policy"].to_str().unwrap().to_string();
    assert!(
        csp.contains("frame-ancestors 'none'") && csp.contains("form-action 'self' http://localhost:*"),
        "{csp}"
    );
    assert!(!csp.contains("unsafe-inline"), "{csp}");
    assert_eq!(res.headers()["cache-control"], "no-store");
    // Info: (20261219 - Luphia) no-referrer 會讓瀏覽器把表單的 Origin 送成 null（實機發現）
    assert_eq!(res.headers()["referrer-policy"], "same-origin");
    let html = res.text().await.unwrap();
    assert!(html.contains("Test Client") && html.contains("caloud:admin") && !html.contains("<script"));
    // Info: (20261219 - Luphia) 跨站送出（沒有本站 Origin）被拒
    let res = http
        .post(env.url("/oauth/authorize"))
        .header("cookie", &admin)
        .form(&[("client_id", client_id.as_str()), ("decision", "allow")])
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    for (origin, site) in [
        ("null", None),
        ("https://evil.example", Some("same-origin")),
        ("null", Some("cross-site")),
    ] {
        let mut req = http
            .post(env.url("/oauth/authorize"))
            .header("cookie", &admin)
            .header("origin", origin)
            .form(&[("client_id", client_id.as_str()), ("decision", "allow")]);
        if let Some(site) = site {
            req = req.header("sec-fetch-site", site);
        }
        assert_eq!(req.send().await.unwrap().status(), StatusCode::FORBIDDEN, "{origin} {site:?}");
    }

    // Info: (20261219 - Luphia) ── 只授權 caloud:read（取消 caloud:deploy）
    let (code, verifier) = env.oauth_code(&admin, &client_id, "caloud:read caloud:deploy", &[]).await;
    let redirect = "http://localhost:4567/callback";
    let (st, v) = env
        .oauth_token(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect),
            ("client_id", &client_id),
            ("code_verifier", "x".repeat(50).as_str()),
        ])
        .await;
    assert_eq!(
        (st, v["error"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_grant")),
        "PKCE 不符"
    );
    let (st, t1) = env
        .oauth_token(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
        ])
        .await;
    assert_eq!(st, StatusCode::OK, "{t1}");
    assert_eq!(t1["scope"], "caloud:read");
    assert_eq!(t1["expires_in"], 3600);
    let at1 = t1["access_token"].as_str().unwrap().to_string();
    assert!(at1.starts_with("cld_at_"));

    // Info: (20261219 - Luphia) 範圍篩選：只有讀取工具；範圍外的工具說明缺少的範圍
    let list = env.rpc(&at1, "tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"list_apps") && names.contains(&"get_issues"));
    assert!(!names.contains(&"create_app") && !names.contains(&"delete_app") && !names.contains(&"set_user_role"));
    let out = env
        .rpc(&at1, "tools/call", json!({ "name": "deploy_app", "arguments": { "app_id": "x" } }))
        .await;
    assert_eq!(out["result"]["isError"], true);
    assert!(out["result"]["content"][0]["text"].as_str().unwrap().contains("caloud:deploy"));
    let who = env.tool(&at1, "whoami", json!({})).await;
    assert_eq!(who["structuredContent"]["account"], format!("{:#x}", acct(0xa1)).to_lowercase());

    // Info: (20261219 - Luphia) refresh 輪替；舊的 refresh token 重放 → 撤銷整個授權
    let rt1 = t1["refresh_token"].as_str().unwrap().to_string();
    let (st, t2) = env
        .oauth_token(&[("grant_type", "refresh_token"), ("refresh_token", &rt1), ("client_id", &client_id)])
        .await;
    assert_eq!(st, StatusCode::OK, "{t2}");
    let at2 = t2["access_token"].as_str().unwrap().to_string();
    let (st, _, _) = env.mcp_raw(Some(&at2), ping, &[]).await;
    assert_eq!(st, StatusCode::OK);
    let (st, v) = env
        .oauth_token(&[("grant_type", "refresh_token"), ("refresh_token", &rt1), ("client_id", &client_id)])
        .await;
    assert_eq!((st, v["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_grant")));
    let (st, _, _) = env.mcp_raw(Some(&at2), ping, &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "重放後整個授權失效");
    // Info: (20261219 - Luphia) 授權碼重放
    let (st, _) = env
        .oauth_token(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
        ])
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Info: (20261219 - Luphia) ── 授權 caloud:read＋caloud:deploy
    let (code, verifier) = env
        .oauth_code(&admin, &client_id, "caloud:read caloud:deploy", &["caloud:deploy"])
        .await;
    let (st, t3) = env
        .oauth_token(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
        ])
        .await;
    assert_eq!(st, StatusCode::OK, "{t3}");
    assert_eq!(t3["scope"], "caloud:read caloud:deploy");
    let at3 = t3["access_token"].as_str().unwrap().to_string();
    let list = env.rpc(&at3, "tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"create_app") && !names.contains(&"delete_app"),
        "沒有要求 caloud:delete"
    );

    // Info: (20261219 - Luphia) 我授權的應用程式
    let (st, grants) = env.call("GET", "/api/oauth/grants", &admin, None).await;
    assert_eq!(st, StatusCode::OK);
    let grants = grants.as_array().unwrap();
    assert_eq!(grants.len(), 1, "{grants:?}");
    assert_eq!(grants[0]["client_name"], "Test Client");
    assert_eq!(grants[0]["client_host"], "127.0.0.1");
    assert_eq!(grants[0]["scopes"], json!(["caloud:read", "caloud:deploy"]));

    // Info: (20261219 - Luphia) 30 天未使用 → 失效
    sqlx::query("UPDATE oauth_grants SET last_used_at = 1")
        .execute(&env.db)
        .await
        .unwrap();
    let (st, _, _) = env.mcp_raw(Some(&at3), ping, &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let rt3 = t3["refresh_token"].as_str().unwrap().to_string();
    let (st, _) = env
        .oauth_token(&[("grant_type", "refresh_token"), ("refresh_token", &rt3), ("client_id", &client_id)])
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Info: (20261219 - Luphia) 用戶端撤銷與使用者撤銷；這次以瀏覽器送 Origin: null 的情況授權（Sec-Fetch-Site: same-origin）
    let (code, verifier) = env.oauth_code_with(&admin, &client_id, "caloud:read", &[], Some("null")).await;
    let (_, t4) = env
        .oauth_token(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
        ])
        .await;
    let at4 = t4["access_token"].as_str().unwrap().to_string();
    let res = env
        .http
        .post(env.url("/oauth/revoke"))
        .form(&[("token", t4["refresh_token"].as_str().unwrap())])
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let (st, _, _) = env.mcp_raw(Some(&at4), ping, &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (code, verifier) = env.oauth_code(&admin, &client_id, "caloud:read", &[]).await;
    let (_, t5) = env
        .oauth_token(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
        ])
        .await;
    let (_, grants) = env.call("GET", "/api/oauth/grants", &admin, None).await;
    let gid = grants[0]["id"].as_str().unwrap().to_string();
    let (st, _) = env.call("DELETE", &format!("/api/oauth/grants/{gid}"), &admin, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _, _) = env.mcp_raw(Some(t5["access_token"].as_str().unwrap()), ping, &[]).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let audits: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log WHERE action LIKE 'oauth_%'")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert!(
        audits.contains(&"oauth_grant".to_string()) && audits.contains(&"oauth_revoke".to_string()),
        "{audits:?}"
    );
}

// Info: (20261219 - Luphia) FR-MCP-14：Member 看不到 caloud:admin；pending 不能授權；停用後 token 立即失效
#[tokio::test]
async fn mcp_oauth_follows_role() {
    let env = Env::new().await;
    let client_id = spawn_cimd("Role Client").await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (member, _) = env.login(acct(0xb2)).await;
    let (_, challenge) = pkce();
    let q = [
        ("response_type", "code"),
        ("client_id", client_id.as_str()),
        ("redirect_uri", "http://localhost:9/callback"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
    ];
    let page = |cookie: String| {
        let http = env.no_redirect();
        let url = env.url("/oauth/authorize");
        async move { http.get(url).query(&q).header("cookie", cookie).send().await.unwrap() }
    };
    let res = page(member.clone()).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "pending 不能授權");
    let member_acct = format!("{:#x}", acct(0xb2)).to_lowercase();
    let (st, _) = env
        .call(
            "PUT",
            &format!("/api/users/{member_acct}"),
            &admin,
            Some(json!({ "role": "member" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let html = page(member.clone()).await.text().await.unwrap();
    assert!(
        html.contains("caloud:deploy") && !html.contains("caloud:admin"),
        "Member 沒有 caloud:admin"
    );

    let redirect = "http://localhost:4567/callback";
    let (code, verifier) = env
        .oauth_code(&member, &client_id, "caloud:read caloud:admin", &["caloud:admin"])
        .await;
    let (st, t) = env
        .oauth_token(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", redirect),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
        ])
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(t["scope"], "caloud:read", "表單多送的範圍不會被接受");
    let at = t["access_token"].as_str().unwrap().to_string();
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    assert_eq!(env.mcp_raw(Some(&at), ping, &[]).await.0, StatusCode::OK);
    let (st, _) = env
        .call(
            "PUT",
            &format!("/api/users/{member_acct}"),
            &admin,
            Some(json!({ "role": "disabled" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        env.mcp_raw(Some(&at), ping, &[]).await.0,
        StatusCode::UNAUTHORIZED,
        "停用後立即失效"
    );
}

// Info: (20261219 - Luphia) FR-MCP-09：個人權杖的範圍；舊權杖擁有全部範圍；可用範圍與工具清單（ADR 0046 §8）
#[tokio::test]
async fn api_token_scopes() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (member, _) = env.login(acct(0xb2)).await;
    let member_acct = format!("{:#x}", acct(0xb2)).to_lowercase();
    env.call(
        "PUT",
        &format!("/api/users/{member_acct}"),
        &admin,
        Some(json!({ "role": "member" })),
    )
    .await;

    // Info: (20261219 - Luphia) 省略範圍＝只有 caloud:read
    let (st, v) = env.call("POST", "/api/tokens", &admin, Some(json!({ "name": "ci" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    assert_eq!(v["api_token"]["scopes"], json!(["caloud:read"]));
    assert_eq!(v["api_token"]["legacy"], false);
    let read_only = v["token"].as_str().unwrap().to_string();
    let list = env.rpc(&read_only, "tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"list_apps") && !names.contains(&"create_app") && !names.contains(&"set_user_role"));
    let out = env
        .rpc(
            &read_only,
            "tools/call",
            json!({ "name": "delete_app", "arguments": { "app_id": "x", "confirm": true } }),
        )
        .await;
    assert_eq!(out["result"]["isError"], true);
    assert!(out["result"]["content"][0]["text"].as_str().unwrap().contains("caloud:delete"));

    // Info: (20261219 - Luphia) 不合法的範圍
    for (cookie, scopes) in [
        (&member, json!(["caloud:read", "caloud:admin"])),
        (&admin, json!(["caloud:deploy"])),
        (&admin, json!(["caloud:read", "everything"])),
    ] {
        let (st, v) = env
            .call("POST", "/api/tokens", cookie, Some(json!({ "name": "x", "scopes": scopes })))
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    }

    // Info: (20261219 - Luphia) 範圍功能之前建立的權杖：全部範圍
    sqlx::query("UPDATE api_tokens SET scopes = NULL").execute(&env.db).await.unwrap();
    let (_, list) = env.call("GET", "/api/tokens", &admin, None).await;
    assert_eq!(list[0]["legacy"], true);
    assert_eq!(list[0]["scopes"].as_array().unwrap().len(), 4);
    let tools = env.rpc(&read_only, "tools/list", json!({})).await;
    assert!(tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "set_user_role"));

    // Info: (20261219 - Luphia) 可用範圍與工具：Member 沒有 caloud:admin
    let (st, v) = env.call("GET", "/api/oauth/scopes", &member, None).await;
    assert_eq!(st, StatusCode::OK);
    let scopes: Vec<&str> = v["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["scope"].as_str().unwrap())
        .collect();
    assert_eq!(scopes, ["caloud:read", "caloud:deploy", "caloud:delete"]);
    assert_eq!(v["scopes"][0]["required"], true);
    assert!(v["scopes"][1]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "deploy_staging"));
    let (_, v) = env.call("GET", "/api/oauth/scopes", &admin, None).await;
    assert!(v["scopes"][3]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "set_user_role"));
}

// Info: (20261219 - Luphia) ───────────────────────── Runner 遠端更新（ADR 0051） ─────────────────────────

type AgentWs = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Info: (20261219 - Luphia) 假 agent：送出 register，回傳連線與 ack
async fn fake_agent(env: &Env, register: Value) -> (AgentWs, Value) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let url = format!("{}/agent/v1/connect", env.base.replacen("http://", "ws://", 1));
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws.send(Message::Text(register.to_string().into())).await.unwrap();
    loop {
        if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
            return (ws, serde_json::from_str(&t).unwrap());
        }
    }
}

/// Info: (20261219 - Luphia) 等到某種訊息（略過其他）
async fn next_of(ws: &mut AgentWs, kind: &str) -> Value {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["type"] == kind {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("沒有收到 {kind}"))
}

fn agent_specs(commit: &str, capable: bool) -> Value {
    let mut s = test_specs();
    s["agent_commit"] = json!(commit);
    s["isolation"] = json!(true);
    if capable {
        s["capabilities"] = json!(["upgrade"]);
    }
    s
}

async fn join_fake(env: &Env, admin: &str, name: &str, commit: &str, capable: bool) -> (AgentWs, String, String) {
    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", admin, Some(json!({}))).await;
    let (ws, ack) = fake_agent(
        env,
        json!({ "type": "register", "join_token": jt["token"], "name": name, "specs": agent_specs(commit, capable) }),
    )
    .await;
    assert_eq!(ack["type"], "ack", "{ack}");
    (
        ws,
        ack["node_id"].as_str().unwrap().into(),
        ack["node_token"].as_str().unwrap().into(),
    )
}

async fn upgrade_row(env: &Env, id: &str) -> Value {
    let row: (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT status, waiting_reason, error FROM node_upgrades WHERE id = ?")
            .bind(id)
            .fetch_one(&env.db)
            .await
            .unwrap();
    json!({ "status": row.0, "waiting_reason": row.1, "error": row.2 })
}

// Info: (20261219 - Luphia) FR-OPS-28、FR-OPS-29（ADR 0051）：前置檢查、等待進行中的工作、送出更新、新版連上完成、換回舊版停止批次、自動更新
#[tokio::test]
async fn runner_upgrade_from_console() {
    use caloud_api::service::upgrade;
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    let agent_bin = b"\x7fELF fake agent".to_vec();
    std::fs::write(env.dir.join("caloud-agent"), &agent_bin).unwrap();
    let target = caloud_core::build::COMMIT;

    let (mut a, a_id, a_token) = join_fake(&env, &admin, "up-a", "old0001", true).await;
    let (st, _) = env.call("GET", &format!("/api/admin/nodes/{a_id}/upgrade"), &member, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, p) = env.call("GET", &format!("/api/admin/nodes/{a_id}/upgrade"), &admin, None).await;
    assert_eq!(st, StatusCode::OK, "{p}");
    assert_eq!(p["blockers"], json!([]));
    assert_eq!(p["current"], "old0001");
    assert_eq!(p["target"], target);

    // Info: (20261219 - Luphia) 節點上有進行中的遷移：等它完成才更新
    sqlx::query("INSERT INTO env_migrations (id, env, from_node, to_node, phase, status, started_at) VALUES ('m1', 'abcdefgh', ?, 'other', 'sync', 'running', 1)")
        .bind(&a_id)
        .execute(&env.db)
        .await
        .unwrap();
    let (st, u) = env.call("POST", &format!("/api/admin/nodes/{a_id}/upgrade"), &admin, None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{u}");
    let uid = u["id"].as_str().unwrap().to_string();
    let (st, _) = env.call("POST", &format!("/api/admin/nodes/{a_id}/upgrade"), &admin, None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    upgrade::advance(&env.state, caloud_core::now()).await.unwrap();
    let row = upgrade_row(&env, &uid).await;
    assert_eq!(row["status"], "waiting");
    assert!(row["waiting_reason"].as_str().unwrap().contains("遷移 abcdefgh"), "{row}");
    sqlx::query("UPDATE env_migrations SET status = 'done'")
        .execute(&env.db)
        .await
        .unwrap();
    upgrade::advance(&env.state, caloud_core::now()).await.unwrap();
    assert_eq!(upgrade_row(&env, &uid).await["status"], "running");

    // Info: (20261219 - Luphia) agent 收到更新：版本與兩個雜湊
    let msg = next_of(&mut a, "upgrade").await;
    assert_eq!(msg["id"], uid.as_str());
    assert_eq!(msg["commit"], target);
    let sha = |b: &[u8]| hex::encode(ring::digest::digest(&ring::digest::SHA256, b));
    assert_eq!(msg["agent_sha256"], sha(&agent_bin));
    let script = env
        .http
        .get(env.url("/runner-setup.sh"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(msg["script_sha256"], sha(&script));
    a.send(Message::Text(
        json!({ "type": "upgrade_status", "id": uid, "status": "started" })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    // Info: (20261219 - Luphia) 更新中的節點列出更新狀態
    let (_, nodes) = env.call("GET", "/api/admin/nodes", &admin, None).await;
    let n = nodes.as_array().unwrap().iter().find(|n| n["id"] == a_id.as_str()).unwrap().clone();
    assert_eq!(n["upgrade"]["status"], "running");

    // Info: (20261219 - Luphia) 新版 agent 重新連線、自我檢查通過 → 完成
    drop(a);
    let (_a2, ack) = fake_agent(
        &env,
        json!({ "type": "register", "node_token": a_token, "name": "up-a", "specs": agent_specs(target, true) }),
    )
    .await;
    assert_eq!(ack["type"], "ack");
    for _ in 0..50 {
        if upgrade_row(&env, &uid).await["status"] == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(upgrade_row(&env, &uid).await["status"], "done");
    let (_, p) = env.call("GET", &format!("/api/admin/nodes/{a_id}/upgrade"), &admin, None).await;
    assert_eq!(p["blockers"][0]["code"], "up_to_date");

    // Info: (20261219 - Luphia) 舊版 agent 不支援：顯示手動指令
    let (_old, old_id, _) = join_fake(&env, &admin, "up-old", "old0002", false).await;
    let (_, p) = env.call("GET", &format!("/api/admin/nodes/{old_id}/upgrade"), &admin, None).await;
    assert_eq!(p["blockers"][0]["code"], "unsupported");
    assert!(p["manual_command"].as_str().unwrap().contains("runner-setup.sh install --server"));
    let (st, _) = env.call("POST", &format!("/api/admin/nodes/{old_id}/upgrade"), &admin, None).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Info: (20261219 - Luphia) 批次：B、C 依序；B 換回舊版 → C 取消
    let (mut b, b_id, b_token) = join_fake(&env, &admin, "up-b", "old0003", true).await;
    let (_c, c_id, _) = join_fake(&env, &admin, "up-c", "old0004", true).await;
    let (st, list) = env.call("POST", "/api/admin/nodes/upgrade", &admin, None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{list}");
    let ids: Vec<String> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["node"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids, vec![b_id.clone(), c_id.clone()]);
    // Info: (20261219 - Luphia) 背景掃描、kick 與這裡可能同時推進：同時呼叫也只能送出一台（曾因競態讓 B、C 同時 running）
    let t = caloud_core::now();
    let (r1, r2, r3) = tokio::join!(
        upgrade::advance(&env.state, t),
        upgrade::advance(&env.state, t),
        upgrade::advance(&env.state, t)
    );
    r1.unwrap();
    r2.unwrap();
    r3.unwrap();
    let running: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM node_upgrades WHERE status = 'running'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(running, 1, "一次只能有一台在更新");
    let msg = next_of(&mut b, "upgrade").await;
    let bid = msg["id"].as_str().unwrap().to_string();
    // Info: (20261219 - Luphia) 一次一台：C 還在排隊
    let c_row = upgrade_row(&env, list[1]["id"].as_str().unwrap()).await;
    assert_eq!(c_row["status"], "queued");
    drop(b);
    let mut specs = agent_specs("old0003", true);
    specs["upgrade"] = json!({ "id": bid, "status": "rolled_back", "error": "新 agent 在 180 秒內沒有連上", "at": 1 });
    let (_b2, _) = fake_agent(
        &env,
        json!({ "type": "register", "node_token": b_token, "name": "up-b", "specs": specs }),
    )
    .await;
    for _ in 0..50 {
        if upgrade_row(&env, &bid).await["status"] == "rolled_back" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let row = upgrade_row(&env, &bid).await;
    assert_eq!(row["status"], "rolled_back");
    assert!(row["error"].as_str().unwrap().contains("180 秒"));
    let c_row = upgrade_row(&env, list[1]["id"].as_str().unwrap()).await;
    assert_eq!(c_row["status"], "canceled");

    // Info: (20261219 - Luphia) 逾時：送出後 10 分鐘沒有完成
    let (_, u) = env.call("POST", &format!("/api/admin/nodes/{c_id}/upgrade"), &admin, None).await;
    let cid = u["id"].as_str().unwrap().to_string();
    let t = caloud_core::now();
    upgrade::advance(&env.state, t).await.unwrap();
    assert_eq!(upgrade_row(&env, &cid).await["status"], "running");
    upgrade::advance(&env.state, t + upgrade::RUNNING_TIMEOUT_SECS + 1).await.unwrap();
    let row = upgrade_row(&env, &cid).await;
    assert_eq!(row["status"], "failed");
    assert!(row["error"].as_str().unwrap().contains("逾時"));

    // Info: (20261219 - Luphia) 自動更新：預設每天台北 03:00；同一天只做一次
    let (_, st) = env.call("GET", "/api/admin/upgrade-settings", &admin, None).await;
    assert_eq!(st["auto_enabled"], true);
    assert_eq!(st["auto_time"], "03:00");
    assert_eq!(st["utc_offset_minutes"], 480);
    let (code, _) = env
        .call(
            "PUT",
            "/api/admin/upgrade-settings",
            &admin,
            Some(json!({ "auto_enabled": true, "auto_time": "3:00" })),
        )
        .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    // Info: (20261219 - Luphia) 2026-12-14 02:59 台北：還沒到
    let before = 1_797_188_400 - 60;
    assert_eq!(upgrade::auto(&env.state, before).await.unwrap(), None);
    let n = upgrade::auto(&env.state, before + 120).await.unwrap();
    assert_eq!(n, Some(2), "B、C 仍是舊版"); // Info: (20261219 - Luphia) old 節點不支援，不列入
    assert_eq!(upgrade::auto(&env.state, before + 600).await.unwrap(), None);
    let auto_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM node_upgrades WHERE trigger = 'auto' AND status = 'queued'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(auto_rows, 2);
    // Info: (20261219 - Luphia) 排隊中的可以取消
    let (_, list) = env.call("GET", "/api/admin/node-upgrades", &admin, None).await;
    let q = list.as_array().unwrap().iter().find(|u| u["status"] == "queued").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, u) = env
        .call("POST", &format!("/api/admin/node-upgrades/{q}/cancel"), &admin, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(u["status"], "canceled");
    // Info: (20261219 - Luphia) 關閉自動更新
    let (code, st) = env
        .call(
            "PUT",
            "/api/admin/upgrade-settings",
            &admin,
            Some(json!({ "auto_enabled": false, "auto_time": "04:30" })),
        )
        .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(st["auto_time"], "04:30");
    let audits: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action LIKE 'node_upgrade%' OR action = 'upgrade_settings'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert!(audits >= 6, "{audits}");
}

// Info: (20261219 - Luphia) FR-ENV-24 的測試共用：每台 Runner 自己的替身 docker（volume 與映像存成檔案；有 fakesize 檔時以它當 volume 大小）
fn runner_fake_docker(env: &Env, name: &str) -> (String, std::path::PathBuf) {
    let d = env.dir.join(format!("{name}-docker"));
    std::fs::create_dir_all(d.join("vols")).unwrap();
    std::fs::create_dir_all(d.join("images")).unwrap();
    let p = d.join("docker.sh");
    std::fs::write(
        &p,
        format!(
            "#!/bin/sh\nD='{d}'\necho \"$*\" >> \"$D/docker.log\"\nvol=''; prev=''\nfor a in \"$@\"; do [ \"$prev\" = '-v' ] && [ -z \"$vol\" ] && vol=\"${{a%%:*}}\"; prev=\"$a\"; done\nlast=$(eval echo \\${{$#}})\n\
             case \"$*\" in\n\
             'volume ls'*) ls \"$D/vols\";;\n\
             'volume inspect'*) [ -f \"$D/vols/$last\" ] || exit 1; echo \"${{last%%_*}}\";;\n\
             'volume create'*) touch \"$D/vols/$last\";;\n\
             *'du -sb'*) for f in \"$D\"/vols/*; do [ -f \"$f\" ] || continue; if [ -f \"$D/fakesize\" ]; then n=$(cat \"$D/fakesize\"); else n=$(wc -c < \"$f\"); fi; echo \"$n /v/$(basename \"$f\")\"; done;;\n\
             *'tar --create'*) cat \"$D/vols/$vol\";;\n\
             *'tar --extract'*) [ -f \"$D/extract.fail\" ] && {{ cat > /dev/null; echo 'no space left on device' >&2; exit 1; }}; cat > \"$D/vols/$vol\";;\n\
             *'cd /data'*) [ -s \"$D/vols/$vol\" ] && echo \"f 644 0:0 $(($(wc -c < \"$D/vols/$vol\"))) 0 ./data\"; sha256sum < \"$D/vols/$vol\";;\n\
             'image ls --format {{{{.Repository}}}}:{{{{.Tag}}}} --filter'*) ls \"$D/images\" | sed 's#__#/#g';;\n\
             'image inspect --format {{{{.Size}}}}'*) echo 1234;;\n\
             'save '*) cat \"$D/images/$(echo \"$2\" | sed 's#/#__#g')\";;\n\
             'load') cat > \"$D/img.tmp\"; n=$(head -1 \"$D/img.tmp\"); mv \"$D/img.tmp\" \"$D/images/$(echo \"$n\" | sed 's#/#__#g')\"; echo \"Loaded image: $n\";;\n\
             *' ps '*) echo '{{\"Service\":\"web\",\"Name\":\"caloud-x-web-1\",\"Image\":\"img\",\"State\":\"running\",\"Health\":\"\"}}';;\n\
             esac\nexit 0\n",
            d = d.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    (p.display().to_string(), d)
}

/// Info: (20261219 - Luphia) 啟動一台用 [`runner_fake_docker`] 的 Runner，回傳節點 ID 與替身 docker 的目錄；agent 執行到測試結束
async fn start_fake_runner(env: &Env, admin: &str, smoke: String, name: &'static str, gpu_ready: bool) -> (String, std::path::PathBuf) {
    use caloud_runner::client::{run_once, Options};
    use caloud_runner::envs::EnvRunner;
    use caloud_runner::selfcheck::SelfCheck;
    let (docker, d) = runner_fake_docker(env, name);
    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", admin, Some(json!({}))).await;
    let mut runner = EnvRunner::new(docker, env.dir.join(name), vec!["1.1.1.1".into()]);
    runner.git_bin = env.dir.join("fake-git.sh").display().to_string();
    runner.smoke_target = Some(smoke);
    runner.switch_grace = Duration::ZERO;
    let opts = Options {
        server: env.base.clone(),
        join_token: Some(jt["token"].as_str().unwrap().to_string()),
        name: name.into(),
        state_dir: env.dir.join(name),
        envs: runner,
        check: SelfCheck {
            gvisor: true,
            isolation: true,
            buildkit: true,
            reason: None,
            gpu_ready,
            gpu_check: None,
        },
        ips: Default::default(),
        upgrader: Default::default(),
    };
    tokio::spawn(async move { run_once(&opts).await });
    let node = wait_node(env, admin, name, "active").await;
    (node["id"].as_str().unwrap().to_string(), d)
}

/// Info: (20261219 - Luphia) 等這個環境以 `forced` 觸發、成功的部署達到 `want` 筆（不含遷移自己的那一次）
async fn forced_deploys(env: &Env, sub: &str, want: i64) {
    for _ in 0..600 {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM deployments WHERE env = ? AND trigger = 'forced' AND status = 'success' AND NOT EXISTS (SELECT 1 FROM environments WHERE subdomain=deployments.env AND slot_cleanup IS NOT NULL)")
            .bind(sub)
            .fetch_one(&env.db)
            .await
            .unwrap();
        if n == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("deployment {want} never finished");
}

/// Info: (20261219 - Luphia) 環境所在節點的名稱
async fn env_node_name(env: &Env, sub: &str) -> String {
    sqlx::query_scalar("SELECT n.name FROM environments e JOIN nodes n ON n.id = e.node WHERE e.subdomain = ?")
        .bind(sub)
        .fetch_one(&env.db)
        .await
        .unwrap()
}

// Info: (20261219 - Luphia) FR-ENV-24（ADR 0053）：部署時原節點放不下新的需求、其他節點放得下 → 先帶資料遷移再部署新的設定；
// Info: (20261219 - Luphia) 沒有任何節點放得下才回 409；volume 合計 1 GB 以上須確認（`needs_migration` → `confirm_migration`）
#[tokio::test]
async fn deploy_migrates_when_node_cannot_fit() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[(
            "Dockerfile",
            "FROM nvidia/cuda:12.4.1-runtime-ubuntu22.04\nEXPOSE 8000\nCMD [\"python3\", \"-m\", \"http.server\"]\n",
        )],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/infer" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    let a = &v["analysis"]["result"];
    let lows: Vec<usize> = a["findings"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, f)| f["confidence"] == "low")
        .map(|(i, _)| i)
        .collect();
    let public = a["services"][0]["name"].as_str().unwrap().to_string();
    let (st, e) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &member,
            Some(json!({ "public_service": public, "acknowledged": lows })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{e}");

    let smoke = smoke_server().await;
    // Info: (20261219 - Luphia) 節點帶一張指定大小的 GPU（測試主機沒有 nvidia-smi，直接寫進節點規格）
    let start = |name: &'static str, card_mb: u64| {
        let (env, admin, smoke) = (&env, admin.clone(), smoke.clone());
        async move {
            let (node, d) = start_fake_runner(env, &admin, smoke, name, true).await;
            sqlx::query("UPDATE nodes SET specs = json_set(specs, '$.gpus', json(?)) WHERE name = ?")
                .bind(json!([{ "name": "GPU", "memory_mb": card_mb }]).to_string())
                .bind(name)
                .execute(&env.db)
                .await
                .unwrap();
            (node, d)
        }
    };
    let deploy = format!("/api/projects/{id}/deploy");
    let gpu_url = format!("/api/projects/{id}/gpu");
    let set_gpu = |mb: u64| {
        let env = &env;
        let (member, gpu_url, public) = (member.clone(), gpu_url.clone(), public.clone());
        async move {
            let (st, g) = env
                .call(
                    "PUT",
                    &gpu_url,
                    &member,
                    Some(json!({ "services": [{ "service": public, "memory_mb": mb }] })),
                )
                .await;
            assert_eq!(st, StatusCode::OK, "{g}");
        }
    };
    // Info: (20261219 - Luphia) 節點 A（16 GB 的卡）：第一次部署，獨占整張卡
    let (node_a, dir_a) = start("runner-a", 16384).await;
    let (st, d) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let d = wait_deploy(&env, &member, &id, |d| d["status"] == "running" && d["stage"] == "done").await;
    let sub = d["subdomain"].as_str().unwrap().to_string();
    assert_eq!(d["node"], node_a.as_str());
    forced_deploys(&env, &sub, 1).await;
    let tag = format!("caloud-env/{sub}/{public}:98b705d01234");
    std::fs::write(dir_a.join("images").join(tag.replace('/', "__")), format!("{tag}\nlayers")).unwrap();

    // Info: (20261219 - Luphia) 需求提高到 20 GB：A 放不下，平臺上也沒有其他節點 → 409，服務不受影響
    set_gpu(20480).await;
    let (st, e) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    let msg = e["error"].as_str().unwrap();
    assert!(msg.contains("GPU 顯示記憶體") && msg.contains("也沒有其他放得下"), "{e}");
    assert!(e.get("needs_migration").is_none(), "{e}");
    assert_eq!(env_node_name(&env, &sub).await, "runner-a");

    // Info: (20261219 - Luphia) 節點 B（24 GB 的卡）加入：沒有 volume → 直接遷移到 B，再部署新的設定
    let (_node_b, dir_b) = start("runner-b", 24576).await;
    let (st, d) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    forced_deploys(&env, &sub, 2).await;
    assert_eq!(env_node_name(&env, &sub).await, "runner-b");
    let gpus: String = sqlx::query_scalar("SELECT gpus FROM environments WHERE subdomain = ?")
        .bind(&sub)
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert!(gpus.contains("20480"), "新節點依新的需求分卡：{gpus}");
    let o = std::fs::read_to_string(env.dir.join(format!("runner-b/envs/{sub}/caloud.override.yml"))).unwrap();
    assert!(o.contains("caloud.dev/gpu=0") && o.contains("CALOUD_GPU_MEMORY_MB=20480"), "{o}");
    assert!(dir_b.join("images").join(tag.replace('/', "__")).exists(), "建置映像搬過去");
    let (_, v) = env.call("GET", &format!("/api/projects/{id}"), &member, None).await;
    let logs = v["deployment"]["logs"].to_string();
    assert!(logs.contains("放不下新的需求") && logs.contains("runner-b"), "{logs}");
    let details: Vec<String> = sqlx::query_scalar("SELECT detail FROM audit_log WHERE action = 'env_migrate' ORDER BY rowid")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert_eq!(details.len(), 1, "{details:?}");
    assert!(
        details[0].contains("runner-a → runner-b") && details[0].contains("auto=resources(gpu)"),
        "{details:?}"
    );

    // Info: (20261219 - Luphia) 節點 C（48 GB 的卡）加入；B 上有 1.5 GB 的 volume：需求提高到 40 GB → 需要確認
    let (_node_c, dir_c) = start("runner-c", 49152).await;
    let vol = format!("caloud-env-{sub}_models");
    std::fs::write(dir_b.join("vols").join(&vol), "model weights").unwrap();
    std::fs::write(dir_b.join("fakesize"), "1610612736").unwrap();
    set_gpu(40960).await;
    let (st, e) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    let plan = &e["needs_migration"];
    assert_eq!(plan["to"], "runner-c", "{e}");
    assert_eq!(plan["reasons"], json!(["gpu"]), "{e}");
    assert_eq!(plan["volume_bytes"], 1610612736u64, "{e}");
    assert!(plan["downtime_secs"].as_u64().unwrap() >= 90, "{e}");
    assert!(e["error"].as_str().unwrap().contains("確認"), "{e}");
    assert_eq!(env_node_name(&env, &sub).await, "runner-b", "沒有確認前不遷移");

    // Info: (20261219 - Luphia) 確認後：帶資料遷移到 C，再部署新的設定
    let (st, d) = env
        .call("POST", &deploy, &admin, Some(json!({ "force": true, "confirm_migration": true })))
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    forced_deploys(&env, &sub, 3).await;
    assert_eq!(env_node_name(&env, &sub).await, "runner-c");
    assert_eq!(std::fs::read_to_string(dir_c.join("vols").join(&vol)).unwrap(), "model weights");
    let o = std::fs::read_to_string(env.dir.join(format!("runner-c/envs/{sub}/caloud.override.yml"))).unwrap();
    assert!(o.contains("CALOUD_GPU_MEMORY_MB=40960"), "{o}");
    let (_, l) = env
        .call("GET", &format!("/api/admin/environments/{sub}/migrations"), &admin, None)
        .await;
    assert_eq!(l[0]["status"], "done", "{l}");
    assert_eq!(l[0]["presync"], true, "1 GB 以上先預同步：{l}");
    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log WHERE action LIKE 'env_migrate%' ORDER BY rowid")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert_eq!(actions, ["env_migrate", "env_migrate_done", "env_migrate", "env_migrate_done"]);
}

// Info: (20261219 - Luphia) FR-ENV-24（ADR 0053）：記憶體需求增加、原節點扣掉自己之後放不下 → 遷移到放得下的節點；
// Info: (20261219 - Luphia) 需求沒有增加時不檢查，節點事後變成超額配置也照舊可以重新部署
#[tokio::test]
async fn deploy_migrates_when_memory_grows() {
    migration_on_growth(false).await;
}

// Info: (20270102 - Luphia) FR-ENV-24、FR-OPS-51 原機的名目餘額足夠，但須保留同機 TPM 驗證所需的 1 GiB。
#[tokio::test]
async fn growing_neighbor_migrates_instead_of_consuming_verifier_reserve() {
    migration_on_growth(true).await;
}

async fn migration_on_growth(reserved: bool) {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;
    set_repo(
        &env,
        &[(
            "package.json",
            "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n",
        )],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/SwarmStorage" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    let confirm = format!("/api/projects/{id}/analysis");
    let (st, e) = env.call("PUT", &confirm, &member, Some(json!({ "public_service": "web" }))).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let smoke = smoke_server().await;
    let gib = 1u64 << 30;
    // Info: (20261219 - Luphia) 節點的可配置量（控制面在註冊時由規格算出，保留 10% 給主機）
    let set_specs = |name: &'static str, cores: u32, mem: u64| {
        let env = &env;
        async move {
            sqlx::query("UPDATE nodes SET alloc_cpu = ?, alloc_mem = ? WHERE name = ?")
                .bind(i64::from(cores) * 900)
                .bind((mem / 10 * 9) as i64)
                .bind(name)
                .execute(&env.db)
                .await
                .unwrap();
        }
    };
    let migrations = || {
        let env = &env;
        async move {
            sqlx::query_scalar::<_, String>("SELECT detail FROM audit_log WHERE action = 'env_migrate' ORDER BY rowid")
                .fetch_all(&env.db)
                .await
                .unwrap()
        }
    };

    // Info: (20261219 - Luphia) 節點 A：4 核 4 GB（可配置 3.6 GB）；第一次部署用預設的 1 GB
    let (node_a, dir_a) = start_fake_runner(&env, &admin, smoke.clone(), "runner-a", false).await;
    set_specs("runner-a", 4, if reserved { 8 * gib } else { 4 * gib }).await;
    let deploy = format!("/api/projects/{id}/deploy");
    let (st, d) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let d = wait_deploy(&env, &member, &id, |d| d["status"] == "running" && d["stage"] == "done").await;
    let sub = d["subdomain"].as_str().unwrap().to_string();
    assert_eq!(d["node"], node_a.as_str());
    forced_deploys(&env, &sub, 1).await;
    let tag = format!("caloud-env/{sub}/web:98b705d01234");
    std::fs::write(dir_a.join("images").join(tag.replace('/', "__")), format!("{tag}\nlayers")).unwrap();

    if reserved {
        sqlx::query(
            "INSERT INTO environments(subdomain,hostname,kind,node,subnet_index,compose,public_service,public_port,
            cpu_millis,memory_bytes,status,created_by,created_at,updated_at,pinned_tpm)
            VALUES('tpmhold1','tpmhold1.caloud.tw','production',?,123,'{}','app',8080,750,1073741824,'running','admin',1,1,1)",
        )
        .bind(&node_a)
        .execute(&env.db)
        .await
        .unwrap();
        sqlx::query("UPDATE nodes SET assigned_cpu=assigned_cpu+750,assigned_mem=assigned_mem+1073741824 WHERE id=?")
            .bind(&node_a)
            .execute(&env.db)
            .await
            .unwrap();
    }
    // Info: (20261219 - Luphia) 節點 B：16 核 64 GB。Admin 放寬專案上限，服務宣告 6 GB：A 放不下 → 遷移到 B 再部署
    start_fake_runner(&env, &admin, smoke, "runner-b", false).await;
    set_specs("runner-b", 16, 64 * gib).await;
    let (st, l) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/limits"),
            &admin,
            Some(json!({ "memory_mb": 8192 })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{l}");
    let mut doc: serde_yaml::Value = serde_yaml::from_str(v["analysis"]["result"]["compose"].as_str().unwrap()).unwrap();
    doc["services"]["web"]["mem_limit"] = "6g".into();
    let body = json!({ "public_service": "web", "compose": serde_yaml::to_string(&doc).unwrap() });
    let (st, e) = env.call("PUT", &confirm, &member, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (st, d) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    forced_deploys(&env, &sub, 2).await;
    assert_eq!(env_node_name(&env, &sub).await, "runner-b");
    let o = std::fs::read_to_string(env.dir.join(format!("runner-b/envs/{sub}/caloud.override.yml"))).unwrap();
    let ov: serde_yaml::Value = serde_yaml::from_str(&o).unwrap();
    assert_eq!(ov["services"]["web"]["mem_limit"], "6144m", "{o}");
    if reserved {
        assert_eq!(env_node_name(&env, "tpmhold1").await, "runner-a");
    }
    let details = migrations().await;
    assert_eq!(details.len(), 1, "{details:?}");
    assert!(
        details[0].contains("runner-a → runner-b") && details[0].contains("auto=resources(memory)"),
        "{details:?}"
    );

    // Info: (20261219 - Luphia) B 縮成 2 GB（已經超額配置）：需求沒有增加，重新部署留在原節點、不遷移
    set_specs("runner-b", 16, 2 * gib).await;
    let (st, d) = env.call("POST", &deploy, &admin, Some(json!({ "force": true }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    forced_deploys(&env, &sub, 3).await;
    assert_eq!(env_node_name(&env, &sub).await, "runner-b");
    assert_eq!(migrations().await.len(), 1);
}

// Info: (20261219 - Luphia) FR-OPS-30（ADR 0054）：把系統服務的 volume 交給專案——預檢的阻擋、控制面送出與 agent 接收、
// Info: (20261219 - Luphia) 兩端比對、失敗後清空目標、目標已有資料時不覆寫
#[tokio::test]
async fn app_volumes_are_handed_over_to_project() {
    let env = Env::new().await;
    let (admin, member) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({ "root": "caloud.tw", "purposes": ["production", "staging", "verify"] })),
    )
    .await;

    // Info: (20261219 - Luphia) 系統服務：兩個具名 volume，建立後不部署（已停止）
    let compose = "services:\n  node:\n    image: ghcr.io/cafeca-io/borg-node:c054\n    volumes:\n      - chain3:/data\n      - logs:/logs\nvolumes:\n  chain3:\n  logs:\n";
    let (st, app) = env
        .call(
            "POST",
            "/api/apps",
            &admin,
            Some(json!({ "name": "borg-testnet", "compose_yaml": compose, "deploy": false })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{app}");
    let app_id = app["id"].as_str().unwrap().to_string();
    let host_vol = |name: &str| {
        env.dir
            .join("hostvols")
            .join(format!("caloud-{}_{name}", &app_id.replace('-', "")[..12]))
    };
    std::fs::create_dir_all(env.dir.join("hostvols")).unwrap();
    std::fs::write(host_vol("chain3"), "blocks and validator keys").unwrap();

    // Info: (20261219 - Luphia) 專案：compose 宣告具名 volume `chain`
    set_repo(
        &env,
        &[(
            "package.json",
            "{\n  \"scripts\": { \"build\": \"next build\", \"start\": \"next start\" },\n  \"dependencies\": { \"next\": \"15\" }\n}\n",
        )],
    );
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &member,
            Some(json!({ "repo_url": "https://github.com/CAFECA-IO/Borg" })),
        )
        .await;
    let id = p["id"].as_str().unwrap().to_string();
    let v = wait_project(&env, &member, &id).await;
    let mut doc: serde_yaml::Value = serde_yaml::from_str(v["analysis"]["result"]["compose"].as_str().unwrap()).unwrap();
    doc["services"]["web"]["volumes"] = serde_yaml::from_str("[\"chain:/data\"]").unwrap();
    doc["volumes"] = serde_yaml::from_str("{chain: {}}").unwrap();
    let body = json!({ "public_service": "web", "compose": serde_yaml::to_string(&doc).unwrap() });
    let (st, e) = env.call("PUT", &format!("/api/projects/{id}/analysis"), &member, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{e}");

    let check = format!("/api/admin/apps/{app_id}/handover/check");
    let start = format!("/api/admin/apps/{app_id}/handover");
    let list = format!("/api/admin/apps/{app_id}/handovers");
    let pair = json!({ "project_id": id, "volumes": [{ "from": "chain3", "to": "chain" }] });
    let codes = |c: &Value| -> Vec<String> {
        c["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["code"].as_str().unwrap().to_string())
            .collect()
    };

    // Info: (20261219 - Luphia) 只有 Admin 以上能用
    let (st, _) = env.call("POST", &check, &member, Some(pair.clone())).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Info: (20261219 - Luphia) 專案還沒部署：擋下，但列得出系統服務的 volume
    let (st, c) = env.call("POST", &check, &admin, Some(pair.clone())).await;
    assert_eq!(st, StatusCode::OK, "{c}");
    assert_eq!(c["app_volumes"], json!(["chain3", "logs"]), "{c}");
    assert!(codes(&c).contains(&"no_env".to_string()), "{c}");

    // Info: (20261219 - Luphia) 部署一次（volume 從空的開始）；運作中仍然擋下
    let smoke = smoke_server().await;
    let (_node, dir_a) = start_fake_runner(&env, &admin, smoke, "runner-a", false).await;
    let (st, d) = env
        .call(
            "POST",
            &format!("/api/projects/{id}/deploy"),
            &admin,
            Some(json!({ "force": true })),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let d = wait_deploy(&env, &member, &id, |d| d["status"] == "running" && d["stage"] == "done").await;
    let sub = d["subdomain"].as_str().unwrap().to_string();
    let (_, c) = env.call("POST", &check, &admin, Some(pair.clone())).await;
    assert_eq!(c["project_volumes"], json!(["chain"]), "{c}");
    assert_eq!(codes(&c), ["not_paused"], "{c}");
    let (st, e) = env.call("POST", &start, &admin, Some(pair.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("暫停"), "{e}");

    // Info: (20261219 - Luphia) 暫停專案後：預檢通過，列出大小與節點
    let (st, e) = env.call("POST", &format!("/api/projects/{id}/pause"), &member, None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{e}");
    let (_, c) = env.call("POST", &check, &admin, Some(pair.clone())).await;
    assert_eq!(codes(&c), Vec::<String>::new(), "{c}");
    assert_eq!(
        (c["env"].as_str(), c["node"].as_str()),
        (Some(sub.as_str()), Some("runner-a")),
        "{c}"
    );
    assert_eq!(
        c["volumes"],
        json!([{ "from": "chain3", "to": "chain", "bytes": 25, "files": 1 }]),
        "{c}"
    );
    assert_eq!(c["total_bytes"], 25, "{c}");

    // Info: (20261219 - Luphia) 對應錯誤：來源沒有資料（主機上沒有這個 volume）、目標不在專案的 compose、名稱不合法、系統服務運作中
    let bad = json!({ "project_id": id, "volumes": [{ "from": "logs", "to": "chain" }] });
    let (_, c) = env.call("POST", &check, &admin, Some(bad)).await;
    assert_eq!(codes(&c), ["source"], "{c}");
    let bad = json!({ "project_id": id, "volumes": [{ "from": "chain3", "to": "nope" }] });
    let (_, c) = env.call("POST", &check, &admin, Some(bad)).await;
    assert_eq!(codes(&c), ["target"], "{c}");
    let bad = json!({ "project_id": id, "volumes": [{ "from": "../etc", "to": "chain" }] });
    let (_, c) = env.call("POST", &check, &admin, Some(bad)).await;
    assert_eq!(codes(&c), ["volumes"], "{c}");
    sqlx::query("UPDATE apps SET status = 'running' WHERE id = ?")
        .bind(&app_id)
        .execute(&env.db)
        .await
        .unwrap();
    let (_, c) = env.call("POST", &check, &admin, Some(pair.clone())).await;
    assert_eq!(codes(&c), ["app_running"], "{c}");
    sqlx::query("UPDATE apps SET status = 'stopped' WHERE id = ?")
        .bind(&app_id)
        .execute(&env.db)
        .await
        .unwrap();

    let wait = |want: &'static str| {
        let (env, admin, list) = (&env, admin.clone(), list.clone());
        async move {
            for _ in 0..400 {
                let (_, l) = env.call("GET", &list, &admin, None).await;
                if l[0]["status"] == want {
                    return l[0].clone();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let (_, l) = env.call("GET", &list, &admin, None).await;
            panic!("handover never became {want}: {l}");
        }
    };
    let target = dir_a.join("vols").join(format!("caloud-env-{sub}_chain"));

    // Info: (20261219 - Luphia) 接收端寫入失敗：搬遷失敗，目標清不掉時留下紀錄；排除後由 Admin 清空
    std::fs::write(dir_a.join("extract.fail"), "").unwrap();
    let (st, h) = env.call("POST", &start, &admin, Some(pair.clone())).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{h}");
    assert_eq!(
        (h["status"].as_str(), h["env"].as_str()),
        (Some("running"), Some(sub.as_str())),
        "{h}"
    );
    let h = wait("failed").await;
    let hid = h["id"].as_str().unwrap().to_string();
    assert!(h["error"].as_str().unwrap().contains("no space left"), "{h}");
    assert!(h["error"].as_str().unwrap().contains("沒有清空"), "{h}");
    assert_eq!(h["written"], json!(["chain"]), "{h}");
    assert_eq!(
        std::fs::read_to_string(host_vol("chain3")).unwrap(),
        "blocks and validator keys",
        "來源不動"
    );
    std::fs::remove_file(dir_a.join("extract.fail")).unwrap();
    let (st, h) = env.call("POST", &format!("/api/admin/handovers/{hid}/clear"), &admin, None).await;
    assert_eq!(st, StatusCode::OK, "{h}");
    assert_eq!(h["written"], json!([]), "{h}");
    let (st, _) = env.call("POST", &format!("/api/admin/handovers/{hid}/cancel"), &admin, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "已結束的搬遷不能取消");

    // Info: (20261219 - Luphia) 成功：資料到了專案的 volume，兩端比對一致；來源保留；專案仍然暫停
    let (st, h) = env.call("POST", &start, &admin, Some(pair.clone())).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{h}");
    let h = wait("done").await;
    assert_eq!((h["phase"].as_str(), h["bytes_done"].as_i64()), (Some("done"), Some(25)), "{h}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "blocks and validator keys");
    assert_eq!(std::fs::read_to_string(host_vol("chain3")).unwrap(), "blocks and validator keys");
    let status: String = sqlx::query_scalar("SELECT status FROM environments WHERE subdomain = ?")
        .bind(&sub)
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(status, "paused", "成功後不自動恢復專案");
    let log = std::fs::read_to_string(dir_a.join("docker.log")).unwrap();
    assert!(
        log.contains(&format!("--label com.docker.compose.project=caloud-env-{sub}")),
        "目標 volume 以 compose 的標籤建立：{log}"
    );
    let host_log = env.docker_log();
    assert!(
        host_log.contains("--network none --log-driver none -v") && host_log.contains("_chain3:/data:ro helper@sha256:test"),
        "主機端的輔助容器沒有網路、來源唯讀：{host_log}"
    );

    // Info: (20261219 - Luphia) 目標已經有資料：不覆寫
    let (st, e) = env.call("POST", &start, &admin, Some(pair.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("已經有資料"), "{e}");

    // Info: (20261219 - Luphia) 明確清空目標（需要 confirm、只接受專案 compose 裡的 volume）之後可以再搬
    let clear = format!("/api/admin/apps/{app_id}/handover/clear-target");
    let (st, e) = env
        .call("POST", &clear, &admin, Some(json!({ "project_id": id, "volume": "chain" })))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    let body = |volume: &str| json!({ "project_id": id, "volume": volume, "confirm": true });
    let (st, e) = env.call("POST", &clear, &admin, Some(body("other"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{e}");
    let (st, _) = env.call("POST", &clear, &member, Some(body("chain"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, e) = env.call("POST", &clear, &admin, Some(body("chain"))).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "");
    let (_, c) = env.call("POST", &check, &admin, Some(pair.clone())).await;
    assert_eq!(codes(&c), Vec::<String>::new(), "{c}");

    let actions: Vec<String> = sqlx::query_scalar("SELECT action FROM audit_log WHERE action LIKE 'app_handover%' ORDER BY rowid")
        .fetch_all(&env.db)
        .await
        .unwrap();
    assert_eq!(
        actions,
        [
            "app_handover",
            "app_handover_failed",
            "app_handover_clear",
            "app_handover",
            "app_handover_done",
            "app_handover_clear_target"
        ]
    );
}

// Info: (20261219 - Luphia) FR-OPS-11：以實際 WebSocket 回報重現 Docker 占用資料庫空位，釋放後可再配置
#[tokio::test]
async fn verification_uses_live_runner_subnet_inventory() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let env = Env::new().await;
    let (admin, _) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({"root":"caloud.tw","purposes":["verify"]})),
    )
    .await;
    let (mut ws, node, _) = join_fake(&env, &admin, "network-runner", "test001", false).await;
    let body = json!({"kind":"verify","compose_yaml":"services:\n  web:\n    image: nginx\n","public_service":"web","public_port":80});
    for (occupied, expected) in [(json!([1, 0]), 2), (json!([]), 0)] {
        let usage = json!({"type":"network_usage","occupied":occupied});
        ws.send(Message::Text(usage.to_string().into())).await.unwrap();
        ws.send(Message::Ping(b"inventory".to_vec().into())).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Message::Pong(_) = ws.next().await.unwrap().unwrap() {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let (status, created) = env.call("POST", "/api/admin/environments", &admin, Some(body.clone())).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["node"], node);
        assert_eq!(created["subnet_index"], expected);
    }
}

// Info: (20261229 - Luphia) FR-OPS-47 Verify an approved private image on the pinned node only.
#[tokio::test]
async fn verification_respects_private_image_placement() {
    let env = Env::new().await;
    let (admin, _) = admin_and_member(&env).await;
    env.call(
        "POST",
        "/api/admin/domain-pools",
        &admin,
        Some(json!({"root":"caloud.tw","purposes":["verify"]})),
    )
    .await;
    let (_other, _, _) = join_fake(&env, &admin, "unrelated", "test001", false).await;
    let (_, jt) = env.call("POST", "/api/admin/nodes/join-tokens", &admin, Some(json!({}))).await;
    let mut specs = agent_specs("test001", false);
    specs["capabilities"] = json!([caloud_core::agent::CAP_TPM]);
    let (mut ws, ack) = fake_agent(
        &env,
        json!({"type":"register","join_token":jt["token"],"name":"pinned","specs":specs}),
    )
    .await;
    let node = ack["node_id"].as_str().unwrap();
    let compose=format!("x-caloud-runner: {node}\nx-caloud-tpm: required\nx-caloud-http: private\nservices:\n  node:\n    image: ghcr.io/example/private@sha256:{}\n    mem_limit: 1g\n    cpus: 0.75\n    expose: ['8080']\n    volumes: ['chain:/data']\nvolumes:\n  chain: {{}}\n","a".repeat(64));
    set_repo(&env, &[(".caloud/compose.yml", &compose)]);
    let (_, p) = env
        .call(
            "POST",
            "/api/projects",
            &admin,
            Some(json!({"repo_url":"https://github.com/CAFECA-IO/SwarmStorage"})),
        )
        .await;
    let id = p["id"].as_str().unwrap();
    let v = wait_project(&env, &admin, id).await;
    let lows: Vec<usize> = v["analysis"]["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, f)| f["confidence"] == "low")
        .map(|(i, _)| i)
        .collect();
    let (status, body) = env
        .call(
            "PUT",
            &format!("/api/projects/{id}/analysis"),
            &admin,
            Some(json!({"public_service":"node","acknowledged":lows})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    sqlx::query("UPDATE nodes SET status='offline' WHERE id=?")
        .bind(node)
        .execute(&env.db)
        .await
        .unwrap();
    let (status, body) = env.call("POST", &format!("/api/projects/{id}/verify"), &admin, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    sqlx::query("UPDATE nodes SET status='active' WHERE id=?")
        .bind(node)
        .execute(&env.db)
        .await
        .unwrap();
    let (status, body) = env.call("POST", &format!("/api/projects/{id}/verify"), &admin, None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let run = next_of(&mut ws, "verify").await;
    assert_eq!(run["run"]["env"]["kind"], "verify", "{run}");
}

// Info: (20261231 - Luphia) FR-ENV-25 Exercise HTTP over a keep-alive connection across multiple replacements.
#[tokio::test]
async fn edge_serves_every_request_across_route_replacements() {
    let routes = RouteTable::default();
    async fn version(name: &'static str) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let app = Router::new().route("/", get(move || async move { name }));
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        addr
    }
    let a = version("blue").await;
    let b = version("green").await;
    let route = |target: &str| caloud_core::model::Route {
        hostname: "roll.test".into(),
        upstream: format!("http://{target}"),
        passthrough: None,
        node: None,
        commit: None,
        paused: false,
        sleeping: false,
        moving: false,
        moving_progress: None,
    };
    routes.replace(vec![route(&a)]);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let edge = l.local_addr().unwrap();
    let task = tokio::spawn(caloud_proxy::serve_listener(
        l,
        routes.clone(),
        Default::default(),
        Default::default(),
    ));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let visitor = async {
        let mut seen = std::collections::HashSet::new();
        for i in 0..100 {
            if i == 50 {
                routes.replace(vec![route(&b)]);
            }
            let response = client
                .get(format!("http://{edge}/"))
                .header("host", "roll.test")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = response.text().await.unwrap();
            assert!(matches!(body.as_str(), "blue" | "green"));
            seen.insert(body);
        }
        assert_eq!(seen.len(), 2);
    };
    let switch = async {
        tokio::time::sleep(Duration::from_millis(3)).await;
        for i in 0..100 {
            routes.replace(vec![route(if i % 2 == 0 { &b } else { &a })]);
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::join!(visitor, switch);
    task.abort();
}

// Info: (20261231 - Luphia) FR-ENV-06 網站備份的管理員、專案擁有者、跨租戶、近期重新驗證及未設定儲存行為。
#[tokio::test]
async fn fr_env_06_backup_permissions() {
    let env = Env::new().await;
    let (admin, _) = env.login(acct(0xa1)).await;
    let (owner, u) = env.login(acct(0xb2)).await;
    let (foreign, v) = env.login(acct(0xc3)).await;
    approve(&env, &admin, &u).await;
    approve(&env, &admin, &v).await;
    let account = u["account"].as_str().unwrap();
    seed_project_env(&env, account, "p1", "backup01", "node1", 2).await;
    seed_project_env(&env, v["account"].as_str().unwrap(), "p2", "backup02", "node2", 3).await;
    let path = "/api/projects/p1/backups";
    let storage = "/api/admin/backups";
    let check = "/api/projects/p1/backups/checks";
    let enable = json!({"enabled":true,"interval_hours":1});
    let request = json!({"request_id":uuid::Uuid::new_v4().to_string(),"revision":"abc"});
    assert_eq!(env.call("GET", storage, "", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(env.call("GET", storage, &owner, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(env.call("GET", storage, &admin, None).await.1["issue"], "STORE_UNSET");
    let creds = |id| json!({"access":format!("lab{id}"),"secret":format!("lab-secret-{id}")});
    let config = json!({"endpoint":"http://127.0.0.1","bucket":"test","region":"lab","read":creds(1),"write":creds(2),"retire":creds(3),"offsite":true});
    assert_eq!(
        env.call("PUT", storage, &owner, Some(config.clone())).await.0,
        StatusCode::FORBIDDEN
    );
    let mut bad = config.clone();
    bad["offsite"] = json!("lab-secret-never-echo");
    let (code, message) = env.call("PUT", storage, &admin, Some(bad)).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert!(!message.to_string().contains("lab-secret"));
    let (code, message) = env.call("PUT", storage, &admin, Some(config)).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(!message.to_string().contains("lab-secret"));
    for (verb, url, body) in [
        ("GET", path, None),
        ("PUT", path, Some(enable.clone())),
        ("POST", check, Some(request.clone())),
        ("POST", "/api/projects/p1/backups/preflight", Some(request.clone())),
        ("GET", "/api/projects/p1/backups/checks/test", None),
        (
            "POST",
            "/api/projects/p1/backups/checks/test/verify",
            Some(json!({"request_id":uuid::Uuid::new_v4().to_string()})),
        ),
    ] {
        assert_eq!(env.call(verb, url, &foreign, body).await.0, StatusCode::FORBIDDEN);
    }
    let (code, data) = env.call("GET", path, &owner, None).await;
    assert_eq!(code, StatusCode::OK, "{data}");
    assert_eq!(data["enabled"], false);
    assert_eq!(data["keep"], 7);
    assert_eq!(data["interval_hours"], 24);
    assert_eq!(data["issue"], "STORE_UNSET");
    for hours in [0, 25] {
        assert_eq!(
            env.call("PUT", path, &owner, Some(json!({"enabled":true,"interval_hours":hours})))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(env.call("PUT", path, &owner, Some(enable)).await.0, StatusCode::CONFLICT);
    assert_eq!(env.call("POST", check, &owner, Some(request.clone())).await.0, StatusCode::CONFLICT);
    let injection = json!({"request_id":uuid::Uuid::new_v4().to_string(),"revision":"abc","volumes":["other"],"destination":"foreign"});
    assert_eq!(
        env.call("POST", check, &owner, Some(injection)).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        env.call("GET", "/api/projects/p2/backups/checks/test", &foreign, None).await.0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE sessions SET created_at=created_at-1000 WHERE account=?")
        .bind(account)
        .execute(&env.db)
        .await
        .unwrap();
    assert_eq!(env.call("POST", check, &owner, Some(request)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(env.call("GET", path, &owner, None).await.0, StatusCode::OK);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backup_jobs")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let leaked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE detail LIKE '%lab-secret%'")
        .fetch_one(&env.db)
        .await
        .unwrap();
    assert_eq!(leaked, 0);
    assert_eq!(env.call("GET", "/assets/ds/backups.js", "", None).await.0, StatusCode::OK);
}

// Info: (20270102 - Luphia) FR-OPS-51 成功切換原槽仍在收尾，失敗回復則保留舊規格。
async fn wait_slot(env: &Env, sub: &str, published: bool) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let (id,decision,overlap): (Option<String>,Option<bool>,bool) = sqlx::query_as(
                "SELECT slot_cleanup,slot_published,json_extract(slot_budget,'$.parallelCpu') IS NOT NULL FROM environments WHERE subdomain=?")
                .bind(sub).fetch_one(&env.db).await.unwrap();
            if published && decision == Some(true) {
                assert!(id.is_some() && overlap);
                return;
            }
            if !published && id.is_none() {
                assert!(!overlap && decision.is_none());
                return;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }).await.expect("slot handoff");
}
