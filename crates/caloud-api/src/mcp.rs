//! Info: (20261219 - Luphia) MCP 伺服器（FR-MCP-01～07，ADR 0008，規格見 docs/06-api-spec.md §5）。
//!
//! Info: (20261219 - Luphia) 只處理協定：JSON-RPC 解析、工具清單、參數檢查、結果與錯誤格式。
//! Info: (20261219 - Luphia) 所有資源操作都經由 `service`，權限與稽核和 REST 完全相同。
use crate::error::ApiError;
use crate::service::{AppInput, BindInput};
use crate::{oauth, service, tokens, AppState, CurrentUser};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use caloud_core::model::{Role, Scope};
use serde_json::{json, Map, Value};

/// Info: (20261219 - Luphia) 支援的協定版本，第一個為最新
pub const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];

/// Info: (20261219 - Luphia) Member 的個人權杖（ADR 0033）：以專案流程為主
const MEMBER_INSTRUCTIONS: &str =
    "這是 Caloud MCP。Caloud 從 GitHub 儲存庫解析、驗證並部署你的專案；所有專案工具都需帶 project_id（專案 ID 見 Caloud 專案頁網址）。\n\
建議流程：\n\
1. get_project_status：看線上版本、分支最新 commit 與它的驗證摘要、驗證計畫，以及 staging 狀態。\n\
2. get_verification → get_issues：每個問題有位置、程式碼片段與修正方向；需要時用 get_logs、get_report。\n\
3. 修正後 commit、push 到專案追蹤的分支；wait_for_verification 帶新的 commit 等待結果。\n\
4. 通過驗證後可用 deploy_staging 部署到 staging 測試；production 由專案設定自動或在網頁部署。\n\
自己的網域：host_domain 托管 → 請使用者設定回傳的 TXT → verify_my_domain → set_domain_host 把網域或子網域指到專案的環境（list_my_domains 的 targets 列出可指向的專案、環境與服務），再請使用者設定回傳的 CNAME 或 A 記錄。\n\
沒有自己的網域：claim_domain 申請平臺子網域（例如 aquamind.caloud.tw，免驗證、免設定 DNS）→ set_domain_host 指到專案。";

/// Info: (20261219 - Luphia) Admin 以上的個人權杖：系統服務（App）、網域與專案
const INSTRUCTIONS: &str = "這是 Caloud MCP。Caloud 是自架容器托管平台：上傳 docker compose 檔建立 App 並立即部署，再把網域轉發到 App 的 service:port。\n\
常見流程：\n\
1. 部署：create_app（compose 不可使用 ports、privileged、主機路徑掛載、build）→ list_apps／get_app 查看狀態（deploying → running／failed）→ get_app_logs 排查（部署失敗或卡住時帶 source: \"deploy\" 看部署輸出）；部署中的 App 不能再部署或更新，先 stop_app 會中止部署。\n\
2. 網域：create_domain → 請使用者依回傳的 dns_records 設定 DNS → verify_domain → bind_domain 指定 app_id、service、port。\n\
刪除類工具需要 confirm: true，執行前請先向使用者確認。\n\
用戶托管網域（指到專案環境）：host_domain → verify_my_domain → set_domain_host，或 claim_domain 申請平臺子網域後直接 set_domain_host；list_my_domains 查看狀態與可指向的目標。\n\
專案驗證工具（get_project_status 等）需帶 project_id，用法見下方唯讀金鑰的流程。";

/// Info: (20261219 - Luphia) `initialize` 的 serverInfo：顯示名稱「Caloud MCP」與 Caloud 標誌
fn server_info(origin: &str) -> Value {
    let origin = origin.trim_end_matches('/');
    json!({
        "name": "caloud",
        "title": "Caloud MCP",
        "version": format!("{}+{}", caloud_core::build::VERSION, caloud_core::build::COMMIT),
        "websiteUrl": origin,
        "icons": [
            { "src": format!("{origin}/assets/ds/logo.svg"), "mimeType": "image/svg+xml", "sizes": ["any"] },
            { "src": format!("{origin}/assets/ds/logo-512.png"), "mimeType": "image/png", "sizes": ["512x512"] },
        ],
    })
}

/// Info: (20261219 - Luphia) 以專案唯讀金鑰連線時的說明（FR-MCP-13，ADR 0028）
const AGENT_INSTRUCTIONS: &str = "Caloud MCP（專案唯讀金鑰）：這個連線只能讀取一個 Caloud 專案的驗證結果；Caloud 不會修改程式碼、不會部署，也無法由這裡觸發任何動作。\n\
建議流程：\n\
1. get_project_status：看線上版本、分支最新 commit 與它的驗證摘要、驗證計畫（測試與 lint 指令）。\n\
2. get_verification → get_issues：每個問題有位置、前後程式碼片段（snippet）與修正方向（hint）；需要時用 get_logs 看該階段輸出，get_report 取完整報告。\n\
3. 在你的工作目錄修正程式碼並 commit、push 到專案追蹤的分支（或 PR）；Caloud 會自動重新驗證。\n\
4. wait_for_verification 帶新的 commit 等待結果（done: false 就再呼叫），再用 get_issues 確認 fixed 與 change 欄位。\n\
秘密外洩的問題不附程式碼片段：請撤銷並更換該秘密。";

// Info: (20261219 - Luphia) ───────────────────────── HTTP 進入點 ─────────────────────────

/// Info: (20261219 - Luphia) `POST /mcp`
pub async fn post(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    // Info: (20261219 - Luphia) FR-MCP-03：防 DNS rebinding／跨站呼叫
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if origin != s.cfg.public_origin {
            return (StatusCode::FORBIDDEN, Json(json!({ "error": "不允許的 Origin。" }))).into_response();
        }
    }
    let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    // Info: (20261219 - Luphia) ADR 0046：401 指向受保護資源中繼資料，支援 OAuth 的用戶端據此開始授權
    let unauthorized = || {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, oauth::www_authenticate(&s))],
            Json(json!({ "error": "需要授權：支援 OAuth 的用戶端（例如 Claude）會自動開啟 Caloud 授權頁；其他用戶端請在 Authorization 標頭帶入個人權杖（Bearer cld_…）或專案唯讀金鑰（Bearer cld_ro_…）。" })),
        )
            .into_response()
    };
    let bearer = auth.and_then(|a| a.strip_prefix("Bearer ")).map(str::trim);
    // Info: (20261219 - Luphia) 專案唯讀金鑰與 OAuth token 也以 cld_ 開頭，必須先判斷（ADR 0028、ADR 0046）
    let me = if let Some(tok) = bearer.filter(|k| k.starts_with(oauth::ACCESS_PREFIX)) {
        match oauth::authenticate(&s, tok).await {
            Ok((me, scopes)) => Caller::User(me, Some(scopes)),
            Err(ApiError::Unauthorized) => return unauthorized(),
            Err(e) => return e.into_response(),
        }
    } else if let Some(key) = bearer.filter(|k| k.starts_with(service::keys::KEY_PREFIX)) {
        match service::keys::authenticate(&s, key).await {
            Ok((project, _)) => Caller::Project(project),
            Err(ApiError::Unauthorized) => return unauthorized(),
            Err(e) => return e.into_response(),
        }
    } else {
        match tokens::authenticate(&s, auth).await {
            Ok((me, scopes)) => Caller::User(me, Some(scopes)),
            Err(ApiError::Unauthorized) => return unauthorized(),
            Err(e) => return e.into_response(),
        }
    };

    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return (StatusCode::BAD_REQUEST, Json(rpc_error(Value::Null, -32700, "JSON 解析失敗"))).into_response(),
    };
    let Some(obj) = msg.as_object().filter(|o| o.get("jsonrpc") == Some(&json!("2.0"))) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(rpc_error(Value::Null, -32600, "不是合法的 JSON-RPC 2.0 請求（不支援批次）")),
        )
            .into_response();
    };
    let method = obj.get("method").and_then(Value::as_str).unwrap_or_default();
    // Info: (20261219 - Luphia) notification 或 response：沒有 id，接受後不回應本文
    let Some(id) = obj.get("id").cloned().filter(|_| !method.is_empty()) else {
        return StatusCode::ACCEPTED.into_response();
    };
    let params = obj.get("params").cloned().unwrap_or(json!({}));
    let out = match dispatch(&s, &me, method, &params).await {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(RpcError(code, message)) => rpc_error(id, code, &message),
    };
    Json(out).into_response()
}

/// Info: (20261219 - Luphia) `GET`／`DELETE /mcp`：不提供 SSE 串流與 session（ADR 0008）
pub async fn method_not_allowed() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response()
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Info: (20261219 - Luphia) JSON-RPC 協定錯誤
struct RpcError(i64, String);

fn invalid_params(msg: impl Into<String>) -> RpcError {
    RpcError(-32602, msg.into())
}

/// Info: (20261219 - Luphia) 呼叫者：使用者（OAuth token 與個人權杖都帶範圍，None＝不限），或專案唯讀金鑰（只能讀這個專案的驗證）
enum Caller {
    User(CurrentUser, Option<Vec<Scope>>),
    Project(String),
}

impl Caller {
    /// Info: (20261219 - Luphia) 角色允許的工具（不看範圍）
    fn role_tools(&self) -> Vec<Tool> {
        match self {
            Caller::User(me, _) => tools()
                .into_iter()
                .filter(|t| me.role().is_admin() || !is_admin_tool(t))
                .chain(agent_tools(true))
                .collect(),
            Caller::Project(_) => agent_tools(false),
        }
    }
    /// Info: (20261219 - Luphia) 範圍是否涵蓋工具（FR-MCP-09）
    fn in_scope(&self, t: &Tool) -> bool {
        match self {
            Caller::User(_, Some(scopes)) => {
                let name = t.def["name"].as_str().unwrap_or_default();
                scopes.iter().any(|sc| sc.allows(name))
            }
            _ => true,
        }
    }
    /// Info: (20261219 - Luphia) 這個呼叫者可用的工具：角色 ∩ 範圍
    fn tools(&self) -> Vec<Tool> {
        self.role_tools().into_iter().filter(|t| self.in_scope(t)).collect()
    }
}

async fn dispatch(s: &AppState, me: &Caller, method: &str, params: &Value) -> Result<Value, RpcError> {
    match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
            let version = PROTOCOL_VERSIONS.iter().find(|v| **v == requested).unwrap_or(&PROTOCOL_VERSIONS[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": server_info(&s.cfg.public_origin),
                "instructions": match me {
                    Caller::User(u, _) if u.role().is_admin() => INSTRUCTIONS,
                    Caller::User(..) => MEMBER_INSTRUCTIONS,
                    Caller::Project(_) => AGENT_INSTRUCTIONS,
                },
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => {
            let list: Vec<Value> = me.tools().into_iter().map(|t| t.def).collect();
            Ok(json!({ "tools": list }))
        }
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid_params("缺少工具名稱 name"))?;
            let tool = me
                .role_tools()
                .into_iter()
                .find(|t| t.def["name"] == name)
                .ok_or_else(|| invalid_params(format!("未知的工具：{name}")))?;
            // Info: (20261219 - Luphia) FR-MCP-09：角色允許但範圍不含的工具，說明缺少哪個範圍
            if !me.in_scope(&tool) {
                let need = Scope::for_tool(name).map(|x| x.as_str()).unwrap_or("caloud:read");
                let msg = format!(
                    "這個連線沒有 `{need}` 範圍，無法使用 {name}。請在 Caloud 的「連接 AI 助理」頁撤銷這個應用程式後重新連線，並在授權頁勾選需要的範圍。"
                );
                return Ok(json!({ "content": [{ "type": "text", "text": msg }], "isError": true }));
            }
            let empty = Map::new();
            let args = match params.get("arguments") {
                None | Some(Value::Null) => &empty,
                Some(Value::Object(m)) => m,
                Some(_) => return Err(invalid_params("arguments 必須是物件")),
            };
            check_arguments(&tool.def, args)?;
            let out = if is_agent_tool(name) {
                let pid = match me {
                    Caller::Project(p) => Ok(p.clone()),
                    Caller::User(u, _) => {
                        let id = args.get("project_id").and_then(Value::as_str).unwrap_or_default();
                        service::projects::owned(s, u, id).await.map(|p| p.id)
                    }
                };
                match pid {
                    Ok(pid) => agent_call(s, &pid, name, Args(args)).await?,
                    Err(e) => Err(e.public_message()),
                }
            } else {
                match me {
                    Caller::User(u, _) => call(s, u, name, Args(args)).await?,
                    Caller::Project(_) => return Err(invalid_params(format!("未知的工具：{name}"))),
                }
            };
            Ok(match out {
                Ok(v) => json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default() }],
                    "structuredContent": v,
                    "isError": false,
                }),
                // Info: (20261219 - Luphia) FR-MCP-06：業務錯誤以 isError 回傳，訊息同 REST
                Err(msg) => json!({ "content": [{ "type": "text", "text": msg }], "isError": true }),
            })
        }
        _ => Err(RpcError(-32601, format!("不支援的方法：{method}"))),
    }
}

/// Info: (20261219 - Luphia) `GET /api/oauth/scopes`：這個使用者可用的範圍與各範圍的工具（「連接 AI 助理」頁、FR-MCP-15）
pub async fn scopes(me: CurrentUser) -> Json<Value> {
    let caller = Caller::User(me, None);
    let tools = caller.role_tools();
    let role = match &caller {
        Caller::User(u, _) => u.role(),
        Caller::Project(_) => Role::Disabled,
    };
    let list: Vec<Value> = Scope::available(role)
        .into_iter()
        .map(|sc| {
            let items: Vec<Value> = tools
                .iter()
                .filter(|t| sc.allows(t.def["name"].as_str().unwrap_or_default()))
                .map(|t| json!({ "name": t.def["name"], "title": t.def["title"] }))
                .collect();
            json!({ "scope": sc.as_str(), "label": sc.label(), "required": sc == Scope::Read, "tools": items })
        })
        .collect();
    Json(json!({ "scopes": list }))
}

// Info: (20261219 - Luphia) ───────────────────────── 工具定義 ─────────────────────────

struct Tool {
    def: Value,
}

fn is_admin_tool(t: &Tool) -> bool {
    // Info: (20261219 - Luphia) ADR 0033：App 與網域工具只給 Admin 以上
    matches!(
        t.def["name"].as_str(),
        Some(
            "list_users"
                | "set_user_role"
                | "list_apps"
                | "get_app"
                | "create_app"
                | "create_git_app"
                | "update_app"
                | "deploy_app"
                | "stop_app"
                | "delete_app"
                | "get_app_logs"
                | "list_domains"
                | "create_domain"
                | "verify_domain"
                | "bind_domain"
                | "delete_domain"
        )
    )
}

#[derive(Clone, Copy, Default)]
struct Hints {
    read_only: bool,
    destructive: bool,
    idempotent: bool,
}
const R: Hints = Hints {
    read_only: true,
    destructive: false,
    idempotent: true,
};
const W: Hints = Hints {
    read_only: false,
    destructive: false,
    idempotent: false,
};
const I: Hints = Hints {
    read_only: false,
    destructive: false,
    idempotent: true,
};
const D: Hints = Hints {
    read_only: false,
    destructive: true,
    idempotent: true,
};

/// Info: (20261219 - Luphia) 定義一個工具；`props` 為 JSON Schema properties，`required` 為必填欄位
fn tool(name: &str, title: &str, description: &str, props: Value, required: &[&str], h: Hints) -> Tool {
    Tool {
        def: json!({
            "name": name,
            "title": title,
            "description": description,
            "inputSchema": { "type": "object", "properties": props, "required": required, "additionalProperties": false },
            "annotations": {
                "title": title,
                "readOnlyHint": h.read_only,
                "destructiveHint": h.destructive,
                "idempotentHint": h.idempotent,
                "openWorldHint": false,
            },
        }),
    }
}

fn tools() -> Vec<Tool> {
    let app_id = json!({ "type": "string", "description": "App ID（UUID），可由 list_apps 取得" });
    let hostname = json!({ "type": "string", "description": "網域主機名稱，例如 blog.example.com" });
    let confirm = json!({ "type": "boolean", "const": true, "description": "必須為 true，表示已向使用者確認要刪除" });
    let env = json!({ "type": "string", "description": ".env 內容，每行 KEY=value；之後查詢只回傳變數名稱" });
    let services = json!({ "type": "array", "items": { "type": "string" }, "description": "只啟動這些 service；省略為全部" });
    vec![
        tool("whoami", "目前身分", "回傳此 API 權杖所屬的 Caloud 使用者與角色。", json!({}), &[], R),
        tool(
            "list_apps",
            "列出 App",
            "列出你可管理的 App 與狀態（running／deploying／failed／stopped）。Admin 會看到所有人的 App。",
            json!({ "status": { "type": "string", "enum": ["running", "deploying", "failed", "stopped"], "description": "只列出此狀態" } }),
            &[],
            R,
        ),
        tool(
            "get_app",
            "App 詳細",
            "取得 App 的 compose 原文、service 清單與每個容器的狀態。",
            json!({ "app_id": app_id }),
            &["app_id"],
            R,
        ),
        tool(
            "create_app",
            "建立 App",
            "上傳 docker compose YAML 建立 App，預設立即在背景部署。compose 只能使用 image 與具名 volume；不可使用 ports、privileged、cap_add、主機路徑掛載、build、env_file、container_name。對外流量請用 bind_domain。",
            json!({
                "compose_yaml": { "type": "string", "description": "docker compose YAML 全文" },
                "name": { "type": "string", "description": "App 名稱；省略時以第一個 service 命名" },
                "env": env,
                "services": services,
                "deploy": { "type": "boolean", "description": "建立後立即部署，預設 true" },
            }),
            &["compose_yaml"],
            W,
        ),
        tool(
            "create_git_app",
            "從 Git 建立 App",
            "（Admin）從公開 Git 儲存庫建立 App：取得指定 ref，以 git_path 目錄中的 compose 檔部署（可使用 build）。privileged 為 true 時允許 network_mode: host、主機連接埠（含 UDP）、env_file、tmpfs；Caloud 保留的 80、443、API 埠會自動移除並改由網域轉發。",
            json!({
                "git_url": { "type": "string", "description": "https:// 公開儲存庫，例如 https://github.com/CAFECA-IO/SwarmStorage" },
                "git_ref": { "type": "string", "description": "分支、標籤或 commit，預設 main" },
                "git_path": { "type": "string", "description": "compose 所在目錄，例如 deploy/livekit；省略為根目錄" },
                "compose_file": { "type": "string", "description": "compose 檔名，預設 docker-compose.yml" },
                "name": { "type": "string", "description": "App 名稱" },
                "env": env,
                "services": services,
                "privileged": { "type": "boolean", "description": "特權 App，預設 false" },
                "deploy": { "type": "boolean", "description": "建立後立即部署（含建置），預設 true" },
            }),
            &["git_url"],
            W,
        ),
        tool(
            "update_app",
            "更新 App",
            "更新 App 設定，省略的欄位維持原值，預設立即重新部署。上傳的 App 可換 compose_yaml；Git 來源 App（Admin）可換 git_ref 並會重新取得。",
            json!({
                "app_id": app_id,
                "compose_yaml": { "type": "string", "description": "新的 docker compose YAML 全文（上傳的 App）" },
                "git_ref": { "type": "string", "description": "新的分支、標籤或 commit（Git 來源 App）" },
                "name": { "type": "string", "description": "新的 App 名稱" },
                "env": { "type": "string", "description": "新的 .env 內容（整份取代；空字串表示清除）" },
                "services": services,
                "deploy": { "type": "boolean", "description": "更新後立即重新部署，預設 true" },
            }),
            &["app_id"],
            W,
        ),
        tool(
            "deploy_app",
            "部署 App",
            "在背景重新部署 App（docker compose up）。之後用 get_app 或 list_apps 查看狀態。",
            json!({ "app_id": app_id }),
            &["app_id"],
            I,
        ),
        tool("stop_app", "停止 App", "停止 App 的所有容器，綁定的網域會停止轉發。", json!({ "app_id": app_id }), &["app_id"], I),
        tool(
            "delete_app",
            "刪除 App",
            "移除 App 與其容器，綁定的網域會停止轉發。預設保留資料 volume；purge_volumes 為 true 時一併刪除資料且無法復原。執行前務必向使用者確認。",
            json!({
                "app_id": app_id,
                "confirm": confirm,
                "purge_volumes": { "type": "boolean", "description": "同時刪除資料 volume（無法復原），預設 false" },
            }),
            &["app_id", "confirm"],
            D,
        ),
        tool(
            "get_app_logs",
            "App log",
            "取得 App 容器最近的 log（含時間戳）；source 為 deploy 時改為最近一次部署的輸出（拉取映像、建置、啟動），部署失敗或卡住時用來排查。",
            json!({
                "app_id": app_id,
                "service": { "type": "string", "description": "只看此 service；省略時為全部（source 為 deploy 時忽略）" },
                "tail": { "type": "integer", "minimum": 1, "maximum": 5000, "description": "行數，預設 200，上限 5000" },
                "source": { "type": "string", "enum": ["containers", "deploy"], "description": "containers（預設）為容器 log；deploy 為最近一次部署的輸出" },
            }),
            &["app_id"],
            R,
        ),
        tool("list_domains", "列出網域", "列出托管的網域、驗證狀態、轉發目標與 TLS 狀態。", json!({}), &[], R),
        tool(
            "create_domain",
            "新增網域",
            "新增托管網域，回傳使用者需要到 DNS 服務商設定的紀錄（A 指向 Caloud 主機、TXT 驗證值）。設定完成後呼叫 verify_domain。",
            json!({ "hostname": hostname }),
            &["hostname"],
            W,
        ),
        tool(
            "verify_domain",
            "驗證網域",
            "查詢 TXT 紀錄 _caloud-challenge.<hostname> 驗證擁有權。DNS 生效可能需要數分鐘。",
            json!({ "hostname": hostname }),
            &["hostname"],
            I,
        ),
        tool(
            "bind_domain",
            "綁定網域",
            "把已驗證的網域轉發到 App 的 service 與容器內 port；app_id 為 null 時解除綁定。App 運作中且網域已驗證時立即生效。",
            json!({
                "hostname": hostname,
                "app_id": { "type": ["string", "null"], "description": "目標 App ID；null 表示解除綁定" },
                "service": { "type": "string", "description": "compose 中的 service 名稱" },
                "port": { "type": "integer", "minimum": 1, "maximum": 65535, "description": "HTTP 轉發的容器內 port（TLS 直通時供 App 的 ACME HTTP-01 使用）" },
                "tls_passthrough_port": { "type": ["integer", "null"], "minimum": 1, "maximum": 65535, "description": "設定時啟用 TLS 直通：443 的連線依 SNI 原封不動轉到此 port，由 App 自己處理 TLS 與憑證" },
            }),
            &["hostname"],
            I,
        ),
        tool(
            "delete_domain",
            "刪除網域",
            "刪除托管網域，該網域會立即停止轉發。執行前務必向使用者確認。",
            json!({ "hostname": hostname, "confirm": confirm }),
            &["hostname", "confirm"],
            D,
        ),
        tool(
            "deploy_staging",
            "部署到 staging",
            "把通過驗證的 commit 部署到專案的 staging 環境（第一次部署時建立，12 字元子網域）。只能部署已通過驗證的版本；之後用 get_project_status 的 staging 欄位查看狀態與網址。",
            json!({
                "project_id": { "type": "string", "description": "專案 ID（UUID）" },
                "commit": { "type": "string", "description": "40 碼 commit sha（需已通過驗證，可用 list_verifications 查詢）" },
            }),
            &["project_id", "commit"],
            W,
        ),
        tool(
            "list_my_domains",
            "列出我的網域",
            "列出自己托管的網域、驗證狀態、其下每個主機名稱指到哪個專案環境、DNS 是否已指向與憑證狀態；targets 為可以指向的專案、環境與服務。",
            json!({}),
            &[],
            R,
        ),
        tool(
            "host_domain",
            "托管網域",
            "托管自己的網域（例如 example.com）。回傳要到 DNS 服務商設定的 TXT 紀錄；設定後呼叫 verify_my_domain。驗證一次即涵蓋所有子網域。",
            json!({ "domain": { "type": "string", "description": "要托管的網域，例如 example.com" } }),
            &["domain"],
            W,
        ),
        tool(
            "claim_domain",
            "申請平臺子網域",
            "申請平臺網域下的一層子網域（例如 aquamind.caloud.tw）。申請到的名稱不需要驗證、也不需要設定 DNS，可直接用 set_domain_host 指到專案，或在底下建立主機名稱。名稱依字數分等級，各等級可申請的數量見 list_my_domains 的 claim。",
            json!({
                "name": { "type": "string", "description": "名稱（例如 aquamind）或完整主機名稱（aquamind.caloud.tw）" },
                "pool": { "type": "string", "description": "平臺網域；省略時用 list_my_domains 的 claim.pools 第一個" },
            }),
            &["name"],
            W,
        ),
        tool(
            "verify_my_domain",
            "驗證我的網域",
            "查詢 TXT 紀錄 _caloud-challenge.<domain> 驗證擁有權。DNS 生效可能需要數分鐘。",
            json!({ "domain": { "type": "string", "description": "托管網域" } }),
            &["domain"],
            I,
        ),
        tool(
            "set_domain_host",
            "設定主機名稱指向",
            "把托管網域本身或其下的子網域指到自己專案的環境；主機名稱不存在時自動建立。回傳要設定的 DNS 記錄（子網域用 CNAME，根網域用 A）；DNS 指到 Caloud 後才會申請 HTTPS 憑證。project_id 為 null 時解除指向。",
            json!({
                "hostname": { "type": "string", "description": "主機名稱，例如 api.example.com；必須在已托管的網域之下" },
                "project_id": { "type": ["string", "null"], "description": "目標專案 ID；null 表示解除指向" },
                "env": { "type": "string", "enum": ["production", "staging"], "description": "目標環境，預設 production" },
                "service": { "type": "string", "description": "環境中的 service 名稱；省略時為對外服務" },
                "port": { "type": "integer", "minimum": 1, "maximum": 65535, "description": "service 監聽的 port；指到對外服務以外的 service 時必填" },
                "tls_passthrough_port": { "type": ["integer", "null"], "minimum": 1, "maximum": 65535, "description": "設定時啟用 TLS 直通：443 的連線依 SNI 原封轉到此 port，由服務自己處理憑證" },
            }),
            &["hostname"],
            I,
        ),
        tool(
            "remove_domain_host",
            "刪除主機名稱",
            "刪除托管網域下的一個主機名稱，立即停止轉發。托管網域本身請用 set_domain_host 解除指向。執行前務必向使用者確認。",
            json!({ "hostname": { "type": "string", "description": "要刪除的主機名稱" }, "confirm": confirm }),
            &["hostname", "confirm"],
            D,
        ),
        tool(
            "release_domain",
            "移除托管網域",
            "移除托管網域與其下所有主機名稱，全部立即停止轉發。執行前務必向使用者確認。",
            json!({ "domain": { "type": "string", "description": "托管網域" }, "confirm": confirm }),
            &["domain", "confirm"],
            D,
        ),
        tool("list_users", "列出使用者", "（Admin）列出所有使用者與角色。", json!({}), &[], R),
        tool(
            "set_user_role",
            "變更角色",
            "（Admin）變更使用者角色。member 可部署；pending 為待核准；disabled 會立即登出並使其 API 權杖失效。只有 Super Admin 能授予或撤銷 admin。",
            json!({
                "account": { "type": "string", "description": "使用者的 CAFECA 帳戶地址（0x…）" },
                "role": { "type": "string", "enum": ["admin", "member", "pending", "disabled"] },
            }),
            &["account", "role"],
            I,
        ),
    ]
}

const AGENT_TOOLS: [&str; 7] = [
    "get_project_status",
    "list_verifications",
    "get_verification",
    "get_issues",
    "get_logs",
    "wait_for_verification",
    "get_report",
];

fn is_agent_tool(name: &str) -> bool {
    AGENT_TOOLS.contains(&name)
}

/// Info: (20261219 - Luphia) 專案驗證工具（FR-MCP-13）；`with_project` 時加上必填的 `project_id`（使用者權杖）
fn agent_tools(with_project: bool) -> Vec<Tool> {
    let vid = json!({ "type": "string", "description": "驗證 ID，可由 list_verifications 或 get_verification 取得" });
    let commit = json!({ "type": "string", "description": "commit sha，可只給前綴（至少 7 碼）" });
    let stage = json!({ "type": "string", "enum": caloud_core::agent::VERIFY_STAGES, "description": "驗證階段" });
    let list = vec![
        tool(
            "get_project_status",
            "專案狀態",
            "專案的儲存庫與分支、線上版本、分支最新 commit 與它最近一次驗證的摘要，以及驗證計畫（測試、lint 等指令）。開始修正前先呼叫。",
            json!({}),
            &[],
            R,
        ),
        tool(
            "list_verifications",
            "列出驗證",
            "最近的驗證（新到舊），可依 commit 前綴或分支篩選；PR 驗證的 branch 為 pr/<編號>。",
            json!({
                "commit": commit,
                "branch": { "type": "string", "description": "分支名稱，或 pr/<編號>" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 50, "description": "筆數，預設 10" },
            }),
            &[],
            R,
        ),
        tool(
            "get_verification",
            "驗證摘要",
            "一次驗證的狀態、各階段結果與耗時、失敗的階段，以及與前一次比較的新增／仍存在／已修正問題數。不給參數時為最新一次。",
            json!({ "verification_id": vid, "commit": commit }),
            &[],
            R,
        ),
        tool(
            "get_issues",
            "驗證問題",
            "一次驗證的問題列表：嚴重度、階段、規則、位置、前後程式碼片段（snippet，秘密外洩類不附）與修正方向（hint）；另附這次已修正的問題（fixed）。",
            json!({
                "verification_id": vid,
                "min_severity": { "type": "string", "enum": ["low", "medium", "high", "blocker"], "description": "最低嚴重度" },
                "stage": stage,
                "change": { "type": "string", "enum": ["new", "existing"], "description": "只看新增或仍存在的問題" },
            }),
            &["verification_id"],
            R,
        ),
        tool(
            "get_logs",
            "驗證 log",
            "一次驗證各階段的輸出（舊到新的最後幾行），可依階段與關鍵字篩選。",
            json!({
                "verification_id": vid,
                "stage": stage,
                "contains": { "type": "string", "description": "只回傳包含這段文字的行" },
                "tail": { "type": "integer", "minimum": 1, "maximum": 2000, "description": "行數，預設 200" },
            }),
            &["verification_id"],
            R,
        ),
        tool(
            "wait_for_verification",
            "等待驗證",
            "push 修正後，等這個 commit 的驗證結束（每秒檢查）。結束回傳 done: true 與摘要；逾時回傳 done: false，請再呼叫一次。",
            json!({
                "commit": commit,
                "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 55, "description": "最多等待秒數，預設 30" },
            }),
            &["commit"],
            R,
        ),
        tool(
            "get_report",
            "驗證報告",
            "一次驗證的完整 Markdown 報告（與網頁「匯出 Markdown」相同）。",
            json!({ "verification_id": vid }),
            &["verification_id"],
            R,
        ),
    ];
    if !with_project {
        return list;
    }
    list.into_iter()
        .map(|mut t| {
            let schema = &mut t.def["inputSchema"];
            schema["properties"]["project_id"] = json!({ "type": "string", "description": "專案 ID（UUID）" });
            if let Some(r) = schema["required"].as_array_mut() {
                r.insert(0, json!("project_id"));
            }
            t
        })
        .collect()
}

async fn agent_call(s: &AppState, pid: &str, name: &str, a: Args<'_>) -> CallResult {
    use service::agent;
    let int = |k: &str, max: u64| a.opt_u64(k, max).map(|v| v.map(|n| n as i64));
    Ok(match name {
        "get_project_status" => biz(agent::status(s, pid).await),
        "list_verifications" => {
            let limit = int("limit", 50)?;
            biz(agent::list(s, pid, a.opt_str("commit")?, a.opt_str("branch")?, limit).await)
        }
        "get_verification" => biz(agent::get(s, pid, a.opt_str("verification_id")?, a.opt_str("commit")?).await),
        "get_issues" => biz(agent::issues(
            s,
            pid,
            a.str("verification_id")?,
            a.opt_str("min_severity")?,
            a.opt_str("stage")?,
            a.opt_str("change")?,
        )
        .await),
        "get_logs" => {
            let tail = int("tail", 2000)?;
            biz(agent::logs(s, pid, a.str("verification_id")?, a.opt_str("stage")?, a.opt_str("contains")?, tail).await)
        }
        "wait_for_verification" => {
            let timeout = int("timeout_secs", 55)?;
            biz(agent::wait(s, pid, a.str("commit")?, timeout).await)
        }
        "get_report" => biz(agent::report(s, pid, a.str("verification_id")?).await),
        _ => return Err(invalid_params(format!("未知的工具：{name}"))),
    })
}

/// Info: (20261219 - Luphia) 依 inputSchema 檢查必填與未知欄位（FR-MCP-06：參數錯誤為協定錯誤 -32602）
fn check_arguments(def: &Value, args: &Map<String, Value>) -> Result<(), RpcError> {
    let schema = &def["inputSchema"];
    let props = schema["properties"].as_object().cloned().unwrap_or_default();
    if let Some(k) = args.keys().find(|k| !props.contains_key(*k)) {
        return Err(invalid_params(format!("未知的參數：{k}")));
    }
    for r in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if args.get(r).is_none_or(Value::is_null) {
            return Err(invalid_params(format!("缺少必填參數：{r}")));
        }
    }
    Ok(())
}

struct Args<'a>(&'a Map<String, Value>);

impl Args<'_> {
    fn str(&self, k: &str) -> Result<&str, RpcError> {
        self.opt_str(k)?.ok_or_else(|| invalid_params(format!("缺少必填參數：{k}")))
    }
    fn opt_str(&self, k: &str) -> Result<Option<&str>, RpcError> {
        match self.0.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(invalid_params(format!("{k} 必須是字串"))),
        }
    }
    fn opt_list(&self, k: &str) -> Result<Option<Vec<String>>, RpcError> {
        match self.0.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Array(v)) => v
                .iter()
                .map(|x| {
                    x.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| invalid_params(format!("{k} 必須是字串陣列")))
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
            Some(_) => Err(invalid_params(format!("{k} 必須是字串陣列"))),
        }
    }
    fn opt_bool(&self, k: &str) -> Result<Option<bool>, RpcError> {
        match self.0.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(invalid_params(format!("{k} 必須是布林值"))),
        }
    }
    fn opt_u64(&self, k: &str, max: u64) -> Result<Option<u64>, RpcError> {
        match self.0.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .filter(|n| (1..=max).contains(n))
                .map(Some)
                .ok_or_else(|| invalid_params(format!("{k} 必須是 1 到 {max} 的整數"))),
        }
    }
}

/// Info: (20261219 - Luphia) 外層 Err：協定錯誤；內層 Err：工具執行失敗（isError）
type CallResult = Result<Result<Value, String>, RpcError>;

fn biz<T: serde::Serialize>(r: Result<T, ApiError>) -> Result<Value, String> {
    r.map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
        .map_err(|e| e.public_message())
}

async fn call(s: &AppState, me: &CurrentUser, name: &str, a: Args<'_>) -> CallResult {
    Ok(match name {
        "whoami" => biz(me.require_deploy().map(|_| me.0.clone())),
        "list_apps" => {
            let status = a.opt_str("status")?;
            biz(service::list_apps(s, me).await.map(|apps| {
                let apps: Vec<_> = apps.into_iter().filter(|x| status.is_none_or(|st| x.status == st)).collect();
                json!({ "apps": apps })
            }))
        }
        "get_app" => biz(service::get_app(s, me, a.str("app_id")?).await),
        "create_app" => biz(service::create_app(
            s,
            me,
            AppInput {
                name: a.opt_str("name")?.map(str::to_string),
                source: Some("compose".into()),
                compose_yaml: Some(a.str("compose_yaml")?.to_string()),
                env: a.opt_str("env")?.map(str::to_string),
                services: a.opt_list("services")?,
                deploy: a.opt_bool("deploy")?.unwrap_or(true),
                ..Default::default()
            },
        )
        .await),
        "create_git_app" => biz(service::create_app(
            s,
            me,
            AppInput {
                name: a.opt_str("name")?.map(str::to_string),
                source: Some("git".into()),
                git_url: Some(a.str("git_url")?.to_string()),
                git_ref: a.opt_str("git_ref")?.map(str::to_string),
                git_path: a.opt_str("git_path")?.map(str::to_string),
                compose_file: a.opt_str("compose_file")?.map(str::to_string),
                env: a.opt_str("env")?.map(str::to_string),
                services: a.opt_list("services")?,
                privileged: a.opt_bool("privileged")?,
                deploy: a.opt_bool("deploy")?.unwrap_or(true),
                ..Default::default()
            },
        )
        .await),
        "update_app" => {
            let input = AppInput {
                name: a.opt_str("name")?.map(str::to_string),
                compose_yaml: a.opt_str("compose_yaml")?.map(str::to_string),
                git_ref: a.opt_str("git_ref")?.map(str::to_string),
                env: a.opt_str("env")?.map(str::to_string),
                services: a.opt_list("services")?,
                deploy: a.opt_bool("deploy")?.unwrap_or(true),
                ..Default::default()
            };
            biz(service::update_app(s, me, a.str("app_id")?, input).await)
        }
        "deploy_app" => {
            let id = a.str("app_id")?;
            biz(service::deploy_app(s, me, id)
                .await
                .map(|_| json!({ "app_id": id, "status": "deploying" })))
        }
        "stop_app" => {
            let id = a.str("app_id")?;
            biz(service::stop_app(s, me, id)
                .await
                .map(|_| json!({ "app_id": id, "status": "stopped" })))
        }
        "delete_app" => {
            let id = a.str("app_id")?;
            if a.opt_bool("confirm")? != Some(true) {
                return Ok(Err(format!("刪除 App {id} 需要確認：請向使用者確認後，以 confirm: true 再呼叫。")));
            }
            let purge = a.opt_bool("purge_volumes")?.unwrap_or(false);
            biz(service::delete_app(s, me, id, purge).await.map(|_| json!({ "deleted": id })))
        }
        "get_app_logs" => {
            let tail = a.opt_u64("tail", 5000)?.map(|n| n as u32);
            biz(
                service::app_logs(s, me, a.str("app_id")?, a.opt_str("service")?, tail, a.opt_str("source")?)
                    .await
                    .map(|logs| json!({ "logs": logs })),
            )
        }
        "deploy_staging" => {
            let input = service::staging::StagingInput {
                trial: None,
                commit: a.str("commit")?.to_string(),
                force: false,
                confirm_migration: false,
            };
            biz(service::staging::deploy(s, me, a.str("project_id")?, input).await)
        }
        "list_domains" => biz(service::list_domains(s, me).await.map(|d| json!({ "domains": d }))),
        "create_domain" => biz(service::create_domain(s, me, a.str("hostname")?).await.map(|d| {
            let records = service::dns_records(&d);
            let mut v = serde_json::to_value(&d).unwrap_or(Value::Null);
            v["dns_records"] = records;
            v
        })),
        "verify_domain" => biz(service::verify_domain(s, me, a.str("hostname")?).await),
        "bind_domain" => {
            let tls_port = a.opt_u64("tls_passthrough_port", 65535)?.map(|n| n as u16);
            let input = BindInput {
                app_id: a.opt_str("app_id")?.map(str::to_string),
                service: a.opt_str("service")?.map(str::to_string),
                port: a.opt_u64("port", 65535)?.map(|n| n as u16),
                tls_mode: Some(if tls_port.is_some() { "passthrough" } else { "none" }.into()),
                tls_port,
            };
            biz(service::bind_domain(s, me, a.str("hostname")?, input).await)
        }
        "delete_domain" => {
            let host = a.str("hostname")?;
            if a.opt_bool("confirm")? != Some(true) {
                return Ok(Err(format!(
                    "刪除網域 {host} 需要確認：請向使用者確認後，以 confirm: true 再呼叫。"
                )));
            }
            biz(service::delete_domain(s, me, host).await.map(|_| json!({ "deleted": host })))
        }
        "list_my_domains" => {
            let list = service::user_domains::list(s, me, false).await;
            let targets = service::user_domains::targets_for(s, &me.0.account).await;
            biz(list.and_then(|mut v| {
                v["targets"] = targets?["projects"].take();
                Ok(v)
            }))
        }
        "host_domain" => biz(service::user_domains::host_domain(s, me, a.str("domain")?).await),
        "claim_domain" => biz(service::claims::claim(s, me, a.str("name")?, a.opt_str("pool")?).await),
        "verify_my_domain" => biz(service::user_domains::verify(s, me, a.str("domain")?).await),
        "set_domain_host" => {
            let tls_port = a.opt_u64("tls_passthrough_port", 65535)?.map(|n| n as u16);
            let target = service::user_domains::HostTarget {
                project_id: a.opt_str("project_id")?.map(str::to_string),
                env: a.opt_str("env")?.map(str::to_string),
                service: a.opt_str("service")?.map(str::to_string),
                port: a.opt_u64("port", 65535)?.map(|n| n as u16),
                tls_mode: Some(if tls_port.is_some() { "passthrough" } else { "none" }.into()),
                tls_port,
            };
            biz(service::user_domains::upsert_host(s, me, a.str("hostname")?, target).await)
        }
        "remove_domain_host" => {
            let host = a.str("hostname")?;
            if a.opt_bool("confirm")? != Some(true) {
                return Ok(Err(format!(
                    "刪除主機名稱 {host} 需要確認：請向使用者確認後，以 confirm: true 再呼叫。"
                )));
            }
            biz(service::user_domains::delete_host(s, me, host)
                .await
                .map(|_| json!({ "deleted": host })))
        }
        "release_domain" => {
            let domain = a.str("domain")?;
            if a.opt_bool("confirm")? != Some(true) {
                return Ok(Err(format!(
                    "移除托管網域 {domain} 與其下所有主機名稱需要確認：請向使用者確認後，以 confirm: true 再呼叫。"
                )));
            }
            biz(service::user_domains::release(s, me, domain)
                .await
                .map(|_| json!({ "deleted": domain })))
        }
        "list_users" => biz(service::list_users(s, me).await.map(|u| json!({ "users": u }))),
        "set_user_role" => {
            let role = Role::parse(a.str("role")?)
                .filter(|r| *r != Role::SuperAdmin)
                .ok_or_else(|| invalid_params("role 必須是 admin、member、pending 或 disabled"))?;
            biz(service::set_user_role(s, me, a.str("account")?, role).await)
        }
        _ => return Err(invalid_params(format!("未知的工具：{name}"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-MCP-04、FR-MCP-05：每個工具都有完整中繼資料，刪除類工具標示 destructive 且要求 confirm
    #[test]
    fn tool_definitions_are_complete() {
        let list: Vec<Tool> = tools().into_iter().chain(agent_tools(true)).collect();
        let mut names: Vec<&str> = list.iter().map(|t| t.def["name"].as_str().unwrap()).collect();
        let n = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), n, "工具名稱不可重複");
        for t in &list {
            let d = &t.def;
            assert!(!d["description"].as_str().unwrap().is_empty());
            assert_eq!(d["inputSchema"]["additionalProperties"], false);
            let destructive = d["annotations"]["destructiveHint"].as_bool().unwrap();
            let needs_confirm = d["inputSchema"]["required"].as_array().unwrap().contains(&json!("confirm"));
            assert_eq!(destructive, needs_confirm, "{}", d["name"]);
            // Info: (20261219 - Luphia) FR-MCP-09：每個工具都屬於一個範圍；刪除類工具一律是 caloud:delete，唯讀工具是 caloud:read（使用者管理為 caloud:admin）
            let name = d["name"].as_str().unwrap();
            let scope = Scope::for_tool(name).unwrap_or_else(|| panic!("{name} 沒有範圍"));
            if destructive {
                assert_eq!(scope, Scope::Delete, "{name}");
            }
            if d["annotations"]["readOnlyHint"].as_bool().unwrap() {
                assert!(matches!(scope, Scope::Read | Scope::Admin), "{name}");
            }
        }
    }
}
