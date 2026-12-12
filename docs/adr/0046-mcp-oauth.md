# ADR 0046：MCP 改以 OAuth 2.1 授權，個人權杖保留給自動化

- 狀態：Accepted
- 日期：2026-12-12
- 相關需求：FR-MCP-03、FR-MCP-08、FR-MCP-09、FR-MCP-11、FR-MCP-12、FR-MCP-14、FR-MCP-15
- 取代：[ADR 0008](0008-mcp-interface.md) 決策第 3 點「身分」（第 1、2、4、5 點不變）

## 背景

[ADR 0008](0008-mcp-interface.md) 讓 MCP 用戶端以個人 API 權杖（`cld_…`）帶 `Authorization: Bearer` 連線。當時把 OAuth 2.1 列為「留待日後」，理由是要自建授權伺服器、動態註冊與 PKCE，且 CAFECA 登入整合複雜。這套做法現在遇到三個問題：

1. **claude.ai 無法以個人身分連線**。Claude 的自訂連接器以 OAuth 為標準做法；以請求標頭帶固定權杖（`static_headers`）仍是 beta，只開放給部分組織，而且由組織 Owner 輸入一次、組織內所有人共用。Caloud 的權杖代表「建立者本人」，放進 claude.ai 會讓整個組織以同一人的身分與角色操作，稽核也全部記在那個人身上。Claude 的文件也明說固定權杖應視為組織的憑證，要以個人身分操作就該用 OAuth。
2. **權杖要人工複製**。使用者得建立權杖、複製、貼到用戶端設定；權杖會經過剪貼簿與設定檔，增加外洩機會。
3. **權杖沒有範圍**。權杖等於本人目前角色的全部權限，Admin 的權杖可以刪 App、改使用者角色。FR-MCP-09（範圍權杖）因 ADR 0028 延後，至今未實作。

ADR 0008 擔心的「CAFECA 登入整合複雜」在 OAuth 流程中其實不成立：OAuth 的授權步驟本來就在使用者的瀏覽器進行，Caloud 現有的 CAFECA Passkey 登入可以直接當授權頁的登入步驟。

同類產品的參考：Unimatrix 的「連接 AI 助理」頁只要求使用者在 Claude 貼上 MCP 網址，Claude 開啟授權頁，使用者確認範圍（`kb:read`、`kb:write`）後按「允許」即完成；頁面另列「我授權的應用程式」供撤銷。

限制：

- 控制面仍是單一執行檔（ADR 0008 第 5 點、docs/02），不新增部署單元。
- 個人權杖與專案唯讀金鑰（ADR 0028）已有使用者與 Agent 在用，不能拿掉。
- 必須符合 MCP 授權規格（2025-11-25 版）與 Claude 連接器文件對授權伺服器的要求：401 起始流程、受保護資源中繼資料（RFC 9728）、授權伺服器中繼資料（RFC 8414）、PKCE S256、Client ID Metadata Document（CIMD）、回呼網址、token 更新與回應時限。

## 決策

### 1. Caloud 自己擔任授權伺服器

授權伺服器與 MCP 端點在同一個服務、同一個 origin：issuer 為 `CALOUD_PUBLIC_ORIGIN`，受保護資源為 `<CALOUD_PUBLIC_ORIGIN>/mcp`。不引入外部 IdP。

三種身分並存，`/mcp` 依 Bearer 值的開頭判斷：

| 前綴 | 身分 | 用途 | 權限 |
| --- | --- | --- | --- |
| `cld_at_` | OAuth access token，代表授權的使用者 | Claude、Claude Code 等支援 OAuth 與 CIMD 的用戶端（新的預設） | 授權時同意的範圍 ∩ 使用者目前角色 |
| `cld_` | 個人 API 權杖（ADR 0008） | CI、腳本、不支援 OAuth 或 CIMD 的用戶端 | 建立時勾選的範圍 ∩ 使用者目前角色（§8） |
| `cld_ro_` | 專案唯讀金鑰（ADR 0028） | 修正程式的 AI Agent；「限定單一專案」的需求一律由它承接 | 單一專案的驗證工具 |

### 2. 探索（discovery）

- `/mcp` 收到沒有或無效的 Bearer 時回 `401`，標頭為：
  `WWW-Authenticate: Bearer resource_metadata="<origin>/.well-known/oauth-protected-resource/mcp", scope="caloud:read"`
  一律用 `401`（Claude 不理會 `200` 回應上的 `WWW-Authenticate`）。
- `GET /.well-known/oauth-protected-resource/mcp`（同時提供不帶 `/mcp` 的路徑作為備援）→

  ```json
  {
    "resource": "<origin>/mcp",
    "authorization_servers": ["<origin>"],
    "scopes_supported": ["caloud:read", "caloud:deploy", "caloud:delete", "caloud:admin"],
    "bearer_methods_supported": ["header"],
    "resource_name": "Caloud MCP"
  }
  ```

  `resource` 必須與使用者在用戶端輸入的網址完全相同，`authorization_servers` 只列一個（Claude 只用第一個）。
- `GET /.well-known/oauth-authorization-server`（RFC 8414）→ `issuer`、`authorization_endpoint`（`/oauth/authorize`）、`token_endpoint`（`/oauth/token`）、`revocation_endpoint`（`/oauth/revoke`）、`response_types_supported: ["code"]`、`grant_types_supported: ["authorization_code", "refresh_token"]`、`code_challenge_methods_supported: ["S256"]`、`token_endpoint_auth_methods_supported: ["none"]`、`client_id_metadata_document_supported: true`、`scopes_supported`（同上）。**不提供** `registration_endpoint`（§3）。
- 這些中繼資料端點公開、可快取，回應允許跨來源讀取（`Access-Control-Allow-Origin: *`）。

### 3. 用戶端識別：只用 CIMD，不開放 DCR

- `client_id` 是 HTTPS 網址，指向用戶端自己的 Client ID Metadata Document。Caloud 在授權時抓取該文件，取得 `client_name`、`redirect_uris` 等。授權伺服器中繼資料同時宣告 `client_id_metadata_document_supported: true` 與 `token_endpoint_auth_methods_supported` 含 `none`，Claude（claude.ai、Desktop、手機版、Cowork 用 Anthropic 提供的文件；Claude Code 用自己的文件）就會以 CIMD 連線，不必註冊。
- 抓取限制：只接受 `https`；解析後拒絕私有、迴路、鏈路本機位址（防 SSRF）；逾時 3 秒；文件上限 16 KB；不跟隨轉址；文件中的 `client_id` 必須等於請求的 `client_id`；結果快取 24 小時。
- **不開放動態用戶端註冊（DCR）**：沒有註冊端點，就沒有被大量註冊或冒用名稱註冊的攻擊面。只支援 DCR 的用戶端改用個人權杖（§8）。
- 不提供預先註冊的機密用戶端，也不需要在 Claude 開發者入口登錄用戶端（日後若送審 Claude 目錄再議）。

### 4. 回呼網址

- 除 loopback 外，`redirect_uri` 必須與 CIMD 文件中的值**完全相同**，且只接受 `https`。claude.ai、Claude Desktop、手機版與 Cowork 共用 `https://claude.ai/api/mcp/auth_callback`。
- loopback（原生用戶端，例如 Claude Code）：`http://localhost` 與 `http://127.0.0.1` 比對時忽略埠號（RFC 8252 §7.3；Claude Code 兩種都會用）。
- 授權頁清楚顯示回呼網址的主機名稱；只有 loopback 回呼的用戶端，額外提示「這個應用程式在你的電腦上執行，請確認是你剛剛啟動的」。

### 5. 授權頁與授權碼

- `GET /oauth/authorize`：參數 `response_type=code`、`client_id`、`redirect_uri`、`code_challenge`、`code_challenge_method=S256`、`state`、`scope`（選填）、`resource`（選填，若有必須等於 `<origin>/mcp`）。參數錯誤且 `redirect_uri` 不可信時，直接在頁面顯示錯誤，**不轉址**。
- **授權頁由伺服器輸出一頁精簡 HTML**，不載入管理介面：只引用 `web/ds` 的 `tokens.css`、`theme.css`、`components.css` 與標誌，不執行 JavaScript。
  1. 沒有登入時，轉址到管理介面登入（`/?next=<授權頁網址>`），沿用現有的 CAFECA 登入與 QR 登入（FR-AUTH-09）；登入後只接受站內 `/oauth/authorize?…` 作為 `next`，回到授權頁；
  2. 角色為 pending 或 disabled 時顯示原因，不提供「允許」；
  3. 顯示用戶端名稱（標示「名稱由應用程式自己提供，Caloud 未驗證」）、回呼主機名稱、要求的範圍與每個範圍可用的工具（以平實中文說明）；
  4. 範圍以核取方塊呈現：`caloud:read` 必選，其他可取消；只顯示使用者角色用得到的範圍（例如 Member 不會看到 `caloud:admin`）；
  5. 「允許」與「拒絕」是同一個表單的兩個送出按鈕。
- 表單 `POST /oauth/authorize`：需 session cookie、表單內綁定 session 的一次性 CSRF 值，且 `Origin` 等於 `CALOUD_PUBLIC_ORIGIN`。允許時以 `302` 轉址到 `redirect_uri`，帶 `code` 與原 `state`；拒絕時帶 `error=access_denied`。
- 授權頁回應標頭：`Content-Security-Policy: default-src 'none'; style-src 'self'; img-src 'self'; frame-ancestors 'none'; form-action 'self' <回呼網址的 origin>`（瀏覽器會把送出後的轉址也算進 `form-action`，所以要加上回呼網址；loopback 為 `http://localhost:* http://127.0.0.1:*`）、`Cache-Control: no-store`、`Referrer-Policy: no-referrer`。
- 授權碼：256 bit 隨機值，只存雜湊；10 分鐘內有效、只能用一次；綁定 `client_id`、`redirect_uri`、`code_challenge`、使用者、同意的範圍與 `resource`。授權碼被重複使用時，撤銷由它發出的整個授權。

### 6. Token

- `POST /oauth/token` 只接受 `application/x-www-form-urlencoded`，支援 `authorization_code`（驗證 PKCE 與上述綁定）與 `refresh_token`。錯誤一律用 RFC 6749 的錯誤碼；refresh token 無效時回 `invalid_grant`。所有 OAuth 端點的目標是 1 秒內回應（Claude 對探索與 token 端點只等 10 秒，對 refresh 等 30 秒）。
- **Access token**：`cld_at_` 加 256 bit 隨機值，不透明（不用 JWT），資料庫只存 keccak256 雜湊；有效 1 小時；只在 `/mcp` 有效（REST API 仍只認 session）。
- **Refresh token**：`cld_rt_` 加 256 bit 隨機值，只存雜湊；**每次使用都輪替**，新 token 與作廢舊 token 在同一個回應完成（公開用戶端的 OAuth 2.1 要求）。已作廢的 refresh token 再被使用，視為外洩，撤銷整個授權。
- **授權（grant）**：使用者 × 用戶端一筆，記錄範圍、建立時間、最後使用時間。**30 天沒有使用自動失效**（access 或 refresh 任一次使用都算），之後要重新授權；可隨時撤銷。同一使用者對同一用戶端再次授權時，取代舊授權並作廢它的 token。
- 每次呼叫 `/mcp` 都重新檢查使用者目前角色：pending 或 disabled 時立即拒絕（與 FR-MCP-03 相同）；角色降級時，權限自然隨之縮小。
- `POST /oauth/revoke`（RFC 7009）讓用戶端主動撤銷。

### 7. 範圍

範圍以使用者為單位、依工具類型切分，取代 FR-MCP-09 原本規劃的 `read`／`verify`／`staging`／`production`／`config`。OAuth 授權與個人權杖用同一組範圍；「限定單一專案」交給專案唯讀金鑰（ADR 0028）。

| 範圍 | 可用的工具 | 備註 |
| --- | --- | --- |
| `caloud:read` | `whoami`、`list_apps`、`get_app`、`get_app_logs`、`list_domains`、`list_my_domains`、`get_project_status`、`list_verifications`、`get_verification`、`get_issues`、`get_logs`、`wait_for_verification`、`get_report` | 必選；也是 `401` 預設要求的範圍 |
| `caloud:deploy` | `create_app`、`create_git_app`、`update_app`、`deploy_app`、`stop_app`、`create_domain`、`verify_domain`、`bind_domain`、`host_domain`、`verify_my_domain`、`set_domain_host`、`claim_domain`、`deploy_staging` | 會改變線上狀態，但可復原 |
| `caloud:delete` | `delete_app`、`delete_domain`、`remove_domain_host`、`release_domain` | 仍須 `confirm: true`（FR-MCP-05） |
| `caloud:admin` | `list_users`、`set_user_role` | 只對 Admin 以上顯示 |

- 實際權限 = 範圍 ∩ 使用者目前角色；工具本身的權限檢查不變（服務層，ADR 0008 第 5 點）。
- `tools/list` 只列出範圍允許的工具（與唯讀金鑰只列驗證工具的做法一致）。呼叫範圍外的工具回 `isError: true`，訊息說明缺少哪個範圍、到「連接 AI 助理」頁重新授權或改用有該範圍的權杖。
- 新增工具時必須在 docs/06 §5.3 的「範圍」欄標明所屬範圍，`check-docs.sh` 檢查每個工具都有範圍。

### 8. 個人權杖也有範圍

- 建立個人權杖時以核取方塊選擇範圍：`caloud:read` 必選並預設勾選，其他預設不勾；只顯示使用者角色用得到的範圍。
- `POST /api/tokens` 新增 `scopes`（字串陣列）；省略時為 `["caloud:read"]`。權杖列表顯示每把權杖的範圍。
- 既有權杖在 migration 時設為全部四個範圍，行為不變；介面提示「建立於範圍功能之前，擁有全部範圍」，建議重新建立。

### 9. 介面：「連接 AI 助理」

把「API 權杖」頁改為「連接 AI 助理」（側欄入口同名），內容：

- **分頁**：「Claude」（在 Claude 新增自訂連接器、貼上 MCP 網址 → 授權頁 → 允許）、「Claude Code」（`claude mcp add --transport http caloud <網址>`，不帶權杖，首次使用時在瀏覽器授權）、「其他 MCP 用戶端」（不支援 OAuth 或 CIMD 的用戶端，例如只支援 DCR 的 Cursor：網址＋個人權杖與 `.mcp.json` 範例）。每個分頁附 MCP 端點與複製按鈕。
- **助理能做什麼**：依範圍列出工具與一句話說明（取自 docs/06 §5.3）。
- **我授權的應用程式**：用戶端名稱、`client_id` 的主機名稱、範圍、授權時間、最後使用時間，可撤銷。
- **自動化用的權杖**：現有的個人權杖列表與建立流程（加上範圍），說明改為「給 CI、腳本或不支援 OAuth 的用戶端」。

### 10. 稽核

- 新增事件：`oauth_grant`（同意，含用戶端與範圍）、`oauth_revoke`（使用者撤銷、用戶端撤銷、重放偵測撤銷、閒置失效，標示原因）。
- 經 OAuth 的 MCP 操作，稽核細節為 `via=mcp`、`client=<用戶端名稱>`、`grant=<id>`（FR-MCP-07 延伸）。權杖建立的稽核加上範圍。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| **Caloud 自建授權伺服器、只用 CIMD、不透明 token**（採用） | 單一執行檔、與 CAFECA 登入共用 session；claude.ai 以個人身分連線；token 可立即撤銷；沒有註冊端點可濫用；不必向任何平台登錄用戶端 | 要自己實作與維護 OAuth 端點；CIMD 抓取需防 SSRF；只支援 DCR 的用戶端要改用權杖 |
| 只用 `static_headers` 請求標頭（維持 ADR 0008） | 不用改伺服器 | beta 且只開放部分組織；由 Owner 輸入、全組織共用一把權杖，個人身分與稽核失真 |
| 外部 IdP（Keycloak、Auth0、Ory 等）當授權伺服器 | 成熟、功能完整 | 多一個部署單元與帳號系統；仍要把 CAFECA Passkey 接進去；違反單一執行檔 |
| CIMD＋DCR | 只支援 DCR 的用戶端也能用 OAuth | 註冊端點要限流與清理，會累積大量用戶端紀錄，名稱可被冒用 |
| 授權頁放在管理介面（`web/index.html`） | 沿用現有元件與登入程式 | 要載入整個管理介面與 JavaScript，CSP 難以收緊；授權頁的攻擊面跟著管理介面變大 |
| JWT access token | 驗證不必查資料庫 | 撤銷要另做黑名單；角色變更無法立即生效；控制面本來就要查資料庫 |
| 長效 access token、不發 refresh token | 簡單 | 外洩影響大；OAuth 2.1 與 Claude 都預期有 refresh 流程 |
| 沿用 FR-MCP-09 的專案範圍權杖 | 可把權杖限在單一專案 | 與唯讀金鑰重疊；OAuth 範圍以使用者為單位，兩套範圍並存難以說明 |

## 影響

正面：

- claude.ai、Claude Desktop、手機版以使用者本人的身分連線，稽核正確；連線不必複製權杖。
- OAuth 與權杖都能只交出需要的範圍，Admin 帳號外洩的影響降低。
- 既有權杖與唯讀金鑰行為不變，現有用戶端不受影響。

負面與風險：

- 新增 OAuth 端點、4 張資料表與一頁伺服器輸出的授權頁，維護面增加。
- 自建授權伺服器接 claude.ai，社群回報過 token 發出後未被使用、token 過期後連接器無法恢復等整合問題；上線前必須以 claude.ai、Claude Desktop、Claude Code 實際跑完授權、refresh、撤銷、重新授權的完整流程。
- 只支援 DCR 的用戶端（例如 Cursor）無法走 OAuth，要用個人權杖。
- `CALOUD_PUBLIC_ORIGIN` 變更後，`resource` 與 issuer 隨之改變，既有授權全部失效，使用者要重新連線（README 設定說明需註明）。

文件與工作：

- **docs/01**：新增 FR-MCP-14（OAuth 2.1 授權）、FR-MCP-15（「連接 AI 助理」頁與授權管理）；改寫 FR-MCP-03（接受 OAuth access token）、FR-MCP-08（頁面改名）、FR-MCP-09（改為本 ADR 的範圍）、FR-MCP-11（改用 `caloud:deploy`）、FR-MCP-12（併入新頁面）。
- **docs/02**：資料模型新增 `oauth_clients`、`oauth_codes`、`oauth_grants`、`oauth_tokens`，`api_tokens` 新增 `scopes`；migration `0029_oauth.sql`。
- **docs/03**：M7-07 拿掉 FR-MCP-09；新增 M7-58（OAuth 授權伺服器）、M7-59（範圍）、M7-60（「連接 AI 助理」頁）。
- **docs/05 §B**：新增 `Scope` 與 `oauth::*` 共用模組；OAuth 的 token 與授權碼一律用 `new_token()` 產生。
- **docs/06**：新增 §3.9 OAuth；§3.5 加入 `scopes` 與 `/api/oauth/grants`；§5.1「驗證」列加入 `cld_at_` 與 `401` 的 `resource_metadata`；§5.3 每個工具加「範圍」欄。
- **docs/07**：威脅表新增授權碼攔截、回呼網址竄改、CIMD SSRF、refresh token 外洩、授權頁點擊劫持與 CSRF、假冒用戶端名稱；API 權杖一列加入範圍。
- **測試**：整合測試以模擬 CIMD 用戶端跑完整流程、PKCE 錯誤、授權碼重放、refresh 輪替與重放偵測、閒置失效、角色降級與停用、範圍外工具、`tools/list` 篩選、權杖範圍；`check-docs.sh` 新增「§5.3 每個工具都有範圍」。

## 決議（2026-12-12，用戶確認）

1. 範圍採用本 ADR 的四個範圍，取代 FR-MCP-09 原本的設計；「限定專案」交給專案唯讀金鑰。
2. Access token 有效 1 小時；授權 30 天沒有使用即失效。
3. 不開放 DCR，只支援 CIMD。
4. 授權頁由伺服器另外輸出一頁精簡 HTML，不載入管理介面。
5. 個人權杖也能勾選範圍。
