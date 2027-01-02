# 01 需求規格

> 版本 0.1 · 狀態：Accepted · 相關：[02 架構](02-architecture.md)、[06 API](06-api-spec.md)、[07 安全](07-security.md)

## 1. 產品概述

Caloud 是自架的容器托管平台。管理者以 CAFECA 身分登入 Web 介面，上傳 docker compose 檔即時啟動容器，並把自己托管的網域轉向這些容器。

自 M4 起 Caloud 演進為多租戶平臺（[ADR 0010](adr/0010-platform.md)）：用戶以 CAFECA 登入並訂閱後，提供 GitHub 儲存庫即自動解析服務、產生專屬 compose，每次 commit 或新 branch 自動驗證，並可隨選啟動 staging 與 production。用戶環境在 `*.caloud.tw`（production 8 字元、staging 12 字元、驗證 16 字元子網域），`cafeca.io` 只供系統管理者（主控台 `caloud.cafeca.io` 與系統服務）。

### 1.1 使用者角色

| 角色 | 說明 |
| --- | --- |
| Super Admin | 部署後第一位登入者，全站唯一，擁有所有權限 |
| Admin | 由 Super Admin 授予，可管理所有資源與一般使用者 |
| Member | 可建立與管理自己的 App 和網域 |
| Pending | 已登入但尚未核准，無法操作任何資源 |
| Disabled | 已停用，無法登入 |
| 訪客 | 透過已綁定網域存取容器服務的一般網路使用者（不登入 Caloud） |

### 1.2 範圍

- **範圍內**：單機 Docker 主機、HTTP/HTTPS 轉發、CAFECA 登入、Web 管理介面；M4 起：控制面＋多台 Runner 節點（含用戶自有設備）、GitHub 整合、自動驗證、映像建置、訂閱與配額；GPU 服務（平臺 GPU 節點以 gVisor nvproxy 執行，[ADR 0022](adr/0022-gpu.md)）
- **範圍外（目前）**：Kubernetes、非 GitHub 的 Git 服務、跨區域高可用、TCP/UDP 非 HTTP 轉發（TLS 直通、App 自行對外的 UDP、專屬 IP 的 port 轉發 FR-OPS-18／FR-OPS-19 除外）；需要 `docker.sock` 的服務只考慮未來在「信任的用戶自有設備」上執行

## 2. 功能需求（FR）

優先級：**P0** 必要（該里程碑不可缺）、**P1** 重要、**P2** 加分。里程碑定義見 [03 開發計劃](03-development-plan.md)。

### 2.1 身分驗證 AUTH

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-AUTH-01 | 使用者可在登入頁以「Sign in with CAFECA」（popup 模式）登入；後端依 CAFECA 規格驗證：網域、nonce、chainId、有效期，EIP-712 `SignIn` 雜湊，經公開 RPC 呼叫 `isValidSignature` 須回傳 `0x1626ba7e`；RPC 依序嘗試錢包公布的（或 `CALOUD_CAFECA_RPC` 指定的）端點與 `CALOUD_CAFECA_RPC_FALLBACKS`，都無法使用時回 `503`「CAFECA 驗證服務暫時無法使用」 | P0 | M1 |
| FR-AUTH-02 | 登入 nonce 由後端產生（≥128 bit），有效 5 分鐘，**只能使用一次**，不論驗證成功與否皆作廢 | P0 | M1 |
| FR-AUTH-03 | 系統中**沒有任何使用者時**，第一位成功登入者自動成為 Super Admin；並發登入時保證只有一人取得 | P0 | M1 |
| FR-AUTH-04 | 第一位以外的新使用者以設定值 `CALOUD_DEFAULT_ROLE` 為角色（預設 `pending`） | P0 | M1 |
| FR-AUTH-05 | 登入成功後建立 session：有效 7 天；cookie 為 `HttpOnly`、`SameSite=Strict`，HTTPS 時加 `Secure`；資料庫只存 token 雜湊 | P0 | M1 |
| FR-AUTH-06 | 使用者可登出，該 session 立即失效 | P0 | M1 |
| FR-AUTH-07 | 使用者同意提供代稱時，由錢包 API 查詢確認後顯示；不可信任回應中自稱的代稱 | P1 | M1 |
| FR-AUTH-08 | 可用 `CALOUD_BOOTSTRAP_ACCOUNT` 預先指定 Super Admin 帳戶，設定後 FR-AUTH-03 不生效 | P1 | M3 |
| FR-AUTH-09 | 使用者可切換登入帳號：側欄「切換帳號」登出後說明如何換成其他 CAFECA 身分；登入頁提供「用其他裝置登入」，以 QR code 用另一台裝置上的 CAFECA 身分登入（跨裝置，relay 綁定發起的瀏覽器、10 分鐘、一次性；[ADR 0030](adr/0030-switch-account-qr-login.md)） | P1 | M7 |
| FR-AUTH-10 | 定期清除過期的 session、登入 nonce、OAuth 授權碼與權杖（[ADR 0052](adr/0052-centralize-and-harden.md)） | P2 | M9 |

**驗收條件（FR-AUTH-03）**

- Given 空資料庫，When A 登入，Then A 的角色為 `super_admin`
- Given A 已是 super_admin，When B 登入，Then B 的角色為 `CALOUD_DEFAULT_ROLE`
- Given A 再次登入，Then A 仍為 `super_admin`，代稱更新

### 2.2 使用者管理 USER

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-USER-01 | Admin 以上可檢視所有使用者（帳戶、代稱、角色、最後登入） | P0 | M1 |
| FR-USER-02 | Admin 以上可變更使用者角色，規則：Super Admin 不可被變更也不可被授予；只有 Super Admin 能授予或撤銷 Admin；不可變更自己 | P0 | M1 |
| FR-USER-03 | 使用者被設為 `disabled` 時，其所有 session 立即失效 | P0 | M1 |
| FR-USER-04 | Pending 使用者登入後只看到「等待核准」畫面 | P0 | M1 |

### 2.3 App（docker compose）APP

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-APP-01 | Admin 以上可上傳 compose 檔（選檔或貼上 YAML）並命名，建立 App（系統服務）；Member 一律以專案部署，既有的 Member App 照常執行，擁有者只能檢視、停止、刪除（[ADR 0033](adr/0033-system-services.md)） | P0 | M1 |
| FR-APP-02 | 建立與更新前依 [07 安全規範](07-security.md#3-compose-政策) 檢查 compose 檔，不合規時回傳**指出 service 與欄位**的錯誤訊息 | P0 | M1 |
| FR-APP-03 | 建立後預設**立即在背景部署**；狀態依序為 `stopped → deploying → running / failed`，失敗時保存錯誤訊息 | P0 | M1 |
| FR-APP-04 | Admin 以上可編輯 compose 檔並重新部署 | P0 | M1 |
| FR-APP-05 | 可停止、刪除 App（擁有者或 Admin），重新部署限 Admin 以上；刪除預設保留資料 volume，需明確選擇才一併刪除 | P0 | M1 |
| FR-APP-06 | 可檢視每個容器的狀態與健康度，以及最近 N 行 log（預設 200，上限 5000） | P0 | M1 |
| FR-APP-07 | 每個 App 為獨立 compose project，彼此網路隔離；容器不對主機開 port，只經由 Edge 網路被代理 | P0 | M1 |
| FR-APP-08 | 同一 App 同時只能有一個部署作業：部署中再部署或更新設定回 409；停止或刪除會先中止執行中的部署（[ADR 0036](adr/0036-deploy-lifecycle.md)） | P0 | M2 |
| FR-APP-09 | Caloud 啟動時與 Docker 實際狀態對帳，修正 App 狀態與路由；部署在 Caloud 的背景任務執行、重新啟動後不會繼續，啟動時仍為 `deploying` 的 App 一律改為 `failed` 並保存錯誤訊息「部署因 Caloud 重新啟動而中斷，請重新部署。」 | P1 | M2 |
| FR-APP-10 | log 即時串流（SSE） | P1 | M3 |
| FR-APP-11 | App 環境變數與 secrets 管理，加密儲存 | P1 | M3 |
| FR-APP-12 | 每位使用者的 App 數量與資源配額 | P2 | M3 |
| FR-APP-13 | Admin 以上可從 **Git 儲存庫**建立 App：指定公開 HTTPS 儲存庫網址、分支或標籤、compose 所在目錄與檔名；部署時 Caloud 取得指定版本並以該目錄為專案目錄執行（可使用 `build`） | P0 | M2 |
| FR-APP-14 | App 可設定環境變數（`.env` 內容），部署時寫入專案目錄供 compose 變數替換與 `env_file` 使用；API 回應不回傳內容，只回傳變數名稱 | P0 | M2 |
| FR-APP-15 | App 可指定只啟動 compose 中的部分 service；未指定時啟動全部 | P0 | M2 |
| FR-APP-16 | Admin 以上可把 App 設為**特權 App**，套用[特權政策](07-security.md#35-特權-app-政策)：允許 `build`、`network_mode: host`、發布主機連接埠（含 UDP）、`env_file`、`tmpfs`；Caloud 保留的主機連接埠（80、443、`CALOUD_API_LISTEN` 的埠）會自動從 `ports` 移除並改由網域轉發 | P0 | M2 |
| FR-APP-17 | 部署（拉取映像、建置、啟動與等待）有總時限（`CALOUD_APP_DEPLOY_TIMEOUT_SECS`，預設 30 分鐘），逾時中止並改為 `failed`；每次部署的輸出保存下來，可從介面、API 與 MCP 檢視，失敗訊息只保留輸出的最後 20 行（[ADR 0036](adr/0036-deploy-lifecycle.md)） | P0 | M7 |
| FR-APP-18 | 系統服務容器加固：override 加上 `no-new-privileges` 並收掉用不到的 capabilities（清單依現有系統服務的實測結果決定，列於 07 安全規範）；特權 App 除外（[ADR 0052](adr/0052-centralize-and-harden.md)） | P1 | M9 |
| FR-APP-19 | 容器 log 檢視器：專案（production／staging）與系統服務可個別查看每個容器的 log——容器清單（狀態、重啟次數、最近結束碼）、依時間合併的全部容器、每行拆成時間／等級／內容、ERROR／WARN 篩選、搜尋標示與上下一筆、即時跟隨（輪詢不重建檢視器，保留焦點與文字選取；往上捲、搜尋或選取文字時固定閱讀位置並提示新行數，可一鍵回到最新）、換行／時間切換、複製與下載、JSON log 拆欄位、堆疊追蹤收合、容器重啟分隔線與原因說明；專案環境的 log 經 Runner 通道讀取，不留存 | P1 | M7 |

### 2.4 網域 DOM

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-DOM-01 | Admin 以上可新增網域（Member 的自訂網域由專案提供，FR-DOM-11）；既有的 Member 網域擁有者可檢視、刪除；主機名稱正規化（小寫、去結尾點）並驗證格式；全站唯一 | P0 | M1 |
| FR-DOM-02 | 新增後顯示需設定的 DNS 紀錄（A/AAAA 與 TXT `_caloud-challenge.<host>`）；使用者按「驗證」後系統查詢 TXT，相符才標記已驗證 | P0 | M1 |
| FR-DOM-03 | Admin 以上可把網域綁定到 App 的某個 service 與 port；service 必須存在於 compose 檔 | P0 | M1 |
| FR-DOM-04 | 網域驗證、綁定、App 狀態改變後，路由**不需重啟即時生效**（≤ 1 秒） | P0 | M1 |
| FR-DOM-05 | 已驗證、非直通且綁定運作中 App 的網域，自動申請並續簽 TLS 憑證（ACME HTTP-01，到期前 30 天）；有憑證的網域 HTTP 以 308 轉 HTTPS（[ADR 0016](adr/0016-edge-tls.md)） | P0 | M4 |
| FR-DOM-06 | 支援 WebSocket／HTTP Upgrade 轉發 | P0 | M2 |
| FR-DOM-07 | 未綁定或 App 未運作的網域回應 404 頁面；upstream 無回應回 502 | P0 | M1 |
| FR-DOM-08 | 同一 App 可綁多個網域（M4）；自訂萬用字元網域（DNS-01，需用戶的 DNS 委派）於 M7 | P2 | M4／M7 |
| FR-DOM-09 | 網域可設為 **TLS 直通**：Caloud 在 443 依 TLS ClientHello 的 SNI 判斷網域，把整條 TCP 連線原封不動轉給 App 的指定 port，由 App 自己處理 TLS 與憑證（含 TLS-ALPN-01）；同一網域的 HTTP（80）仍依綁定的 port 轉發，供 App 的 HTTP-01 驗證使用 | P0 | M2 |
| FR-DOM-10 | 綁定到 `network_mode: host` 的 service 時，Caloud 改以主機（`host.docker.internal`）的對應 port 轉發 | P0 | M2 |
| FR-DOM-11 | 平臺用戶（Member 以上）可托管自己的網域：以 TXT `_caloud-challenge.<網域>` 驗證擁有權，驗證一次即涵蓋該網域與所有子網域；全站唯一，已被托管的網域及其上層、下層網域不可重複托管；不接受公共後綴與平臺網域池的網域；封鎖清單同樣適用（[ADR 0038](adr/0038-user-domains.md)） | P1 | M7 |
| FR-DOM-12 | 用戶主機名稱的 DNS 已指到 Edge 後，才由 Edge 以 HTTP-01 自動申請與續簽憑證，未指向時顯示「等待 DNS」；可改設 TLS 直通，由用戶服務自己處理憑證 | P1 | M7 |
| FR-DOM-13 | 托管網域與主機名稱的數量上限由後台設定（預設每位用戶 5 個托管網域、每個 20 個主機名稱，方案上線後依方案）；每日重新檢查 TXT，連續 7 天失效即停止路由並通知，再 30 天後釋出；用戶停用時停止路由；專案或環境刪除時主機名稱改為未指向 | P1 | M7 |
| FR-DOM-14 | 用戶可在托管網域下建立主機名稱（網域本身或任一子網域），指到自己任一專案的 production 或 staging，並可指定環境中的服務與 port（預設為對外服務）；可隨時改指、解除，不需重新驗證或重新部署，1 秒內生效；介面顯示應設定的 DNS 記錄（子網域用 CNAME 指向環境的平臺子網域，根網域用 A／AAAA 指向共用或專屬 IP）並檢查是否已指向（ADR 0038） | P1 | M7 |
| FR-DOM-15 | 「網域」頁開放給 Member：托管網域、驗證步驟、主機名稱與指向；專案頁顯示指向該專案的主機名稱；MCP 提供 Member 的網域工具（列出、托管、驗證、建立與改指主機名稱、解除），刪除類需 `confirm: true`（ADR 0038） | P1 | M7 |
| FR-DOM-16 | 平臺用戶（Member 以上）可申請開放申請網域池（例：caloud.tw）的一層子網域（`foo.caloud.tw`）：名稱 1–63 字元的小寫英數與 `-`，不得與已登記的主機名稱、環境子網域、封鎖清單重複，不得等於保留字、含有等於保留字的 `-` 分段，或包含 6 字元以上的保留字；申請到的名稱成為免 TXT 驗證、免設定 DNS 的托管網域，可指向自己的專案並在底下建立主機名稱，不參與每日重驗；擁有者可隨時釋放（[ADR 0043](adr/0043-platform-subdomain-claims.md)）；Admin 也可讓已驗證的系統服務網域開放申請（只限主網域，例 `example.com`；先檢查萬用字元 DNS `*.<網域>` 已指到 Edge；名稱以 HTTP-01 個別申請憑證） | P1 | M7 |
| FR-DOM-17 | 平臺子網域依名稱字數分等級（預設：1–2 字頂級、3 字稀有、4 字進階、5 字以上一般），等級的名稱、字數範圍與預設配額由後台設定；Admin 可為個別用戶設定各等級的配額（預設只開放一般等級 1 個）；Admin 以上不受保留字與配額限制（ADR 0043） | P1 | M7 |
| FR-DOM-18 | 環境有可用的自訂網域（已驗證、DNS 已指向）時，以它為主要網址：專案頁、MCP、GitHub Deployments 顯示主要網址並隱藏平臺子網域（仍可連線）；多個時以最早指向者為主，用戶可指定；部署時注入 `CALOUD_HOST`、`CALOUD_ORIGIN`；主要網址改變時，把用戶變數值中的舊主機名稱改為新的，提示重新部署（[ADR 0045](adr/0045-primary-host.md)） | P1 | M7 |

### 2.5 MCP 與 API 權杖 MCP

讓 AI 助手（Claude Desktop、Claude Code 等 MCP 用戶端）以使用者的身分操作 Caloud（[ADR 0008](adr/0008-mcp-interface.md)）。

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-MCP-01 | 提供 MCP 伺服器，傳輸為 Streamable HTTP，端點 `POST /mcp`（JSON-RPC 2.0），支援 `initialize`、`ping`、`tools/list`、`tools/call` | P0 | M1 |
| FR-MCP-02 | Member 以上可在介面建立具名 API 權杖（可設有效天數），權杖**只在建立時顯示一次**；可檢視自己的權杖（名稱、建立、最後使用、到期）並撤銷 | P0 | M1 |
| FR-MCP-03 | `/mcp` 只接受 `Authorization: Bearer`（OAuth access token、個人權杖或專案唯讀金鑰），不接受 session cookie；OAuth token 與個人權杖代表使用者本人，權限為範圍與其目前角色的交集；角色變為 pending／disabled 後立即失效（[ADR 0046](adr/0046-mcp-oauth.md)） | P0 | M1 |
| FR-MCP-04 | 提供工具：查詢身分；Admin 以上另有 App 的列表、詳細、建立、更新、部署、停止、刪除、log，網域的列表、新增、驗證、綁定、刪除，以及使用者列表與角色變更（ADR 0033）。行為與權限和 REST API 相同；伺服器說明依角色調整 | P0 | M1 |
| FR-MCP-05 | 每個工具標示 `readOnlyHint`／`destructiveHint`／`idempotentHint`；刪除類工具需傳入 `confirm: true` 才執行 | P0 | M1 |
| FR-MCP-06 | 工具錯誤以 `isError: true` 與人看得懂的訊息回傳（同 REST 錯誤訊息），協定錯誤以 JSON-RPC error 回傳 | P0 | M1 |
| FR-MCP-07 | 經由 MCP 的操作寫入稽核紀錄，細節標示 `via=mcp` 與權杖名稱；權杖建立與撤銷亦寫入稽核 | P0 | M1 |
| FR-MCP-08 | 介面提供「連接 AI 助理」頁（原「API 權杖」頁），可建立個人權杖，建立後顯示權杖與 MCP 用戶端設定範例（可一鍵複製）；細節見 FR-MCP-15 | P0 | M1 |
| FR-MCP-09 | OAuth 授權與個人權杖使用同一組範圍：`caloud:read`（必選）、`caloud:deploy`、`caloud:delete`、`caloud:admin`（只對 Admin 以上）；每個 MCP 工具屬於一個範圍，`tools/list` 只列出範圍允許的工具；個人權杖建立時勾選範圍，預設只有 `caloud:read`；限定單一專案由專案唯讀金鑰（FR-MCP-13）承接（[ADR 0046](adr/0046-mcp-oauth.md)） | P0 | M7 |
| FR-MCP-10 | AI 可觸發驗證（指定 ref，或送出套用在某 commit 上的 patch，≤ 1 MB）、讀報告、問題與日誌；patch 驗證產生的發布只能部署到 staging | P0 | M7 |
| FR-MCP-11 | 含 `caloud:deploy` 範圍可部署與停止 staging、發布與回滾 production；發布與回滾仍須 `confirm: true`，且未通過驗證的發布一律拒絕 | P0 | M7 |
| FR-MCP-12 | 「連接 AI 助理」頁提供 Claude、Claude Code 與其他 MCP 用戶端可直接貼上的設定（分頁呈現） | P1 | M7 |
| FR-MCP-13 | AI Agent 以專案唯讀金鑰（`cld_ro_…`，專案擁有者產生、可撤銷、有效期）連上 MCP，讀取專案狀態、驗證結果、問題（附程式碼片段與修正方向，秘密外洩問題不附片段）、log 與報告，並可等待某個 commit 的驗證結束；不提供任何寫入或部署動作（[ADR 0028](adr/0028-agent-read-keys.md)；FR-MCP-09、10 延後） | P1 | M7 |
| FR-MCP-14 | Caloud 擔任 MCP 的 OAuth 2.1 授權伺服器：`/mcp` 未授權回 `401` 並指向受保護資源中繼資料；提供授權伺服器中繼資料；用戶端以 Client ID Metadata Document 識別，不開放動態註冊；一律 PKCE S256；授權頁由伺服器輸出、沿用 CAFECA 登入，使用者可取消部分範圍；access token 1 小時，refresh token 每次輪替並偵測重放；授權 30 天未使用即失效；用戶端可撤銷（[ADR 0046](adr/0046-mcp-oauth.md)） | P0 | M7 |
| FR-MCP-15 | 「連接 AI 助理」頁：Claude／Claude Code／其他 MCP 用戶端分頁、依範圍列出可用工具、「我授權的應用程式」（名稱、主機、範圍、授權與最後使用時間，可撤銷）、自動化用的個人權杖（含範圍）（[ADR 0046](adr/0046-mcp-oauth.md)） | P0 | M7 |
| FR-MCP-16 | 專案工具：含 `caloud:deploy` 範圍可匯入專案（儲存庫、分支、根目錄）、確認解析結果、設定秘密變數與一般參數（秘密只寫不讀）、暫停與恢復專案；含 `caloud:read` 可讀每個服務的狀態與 log（含所在節點）；行為與權限和 REST API 相同，寫入稽核；production 的發布與回滾見 FR-MCP-11 | P1 | M7 |

### 2.6 稽核 AUD

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-AUD-01 | 登入、角色變更、App 建立／更新／刪除、網域建立／綁定／刪除皆寫入稽核紀錄（操作者、動作、對象、時間） | P0 | M1 |
| FR-AUD-02 | Admin 可在介面查詢稽核紀錄 | P1 | M3 |
| FR-AUD-03 | 稽核紀錄不可修改或刪除（資料庫層禁止）；角色變更、機密變更、IP 分配與刪除的稽核與動作在同一筆交易，稽核寫入失敗時動作失敗（[ADR 0052](adr/0052-centralize-and-harden.md)） | P1 | M9 |

### 2.7 Web 介面 UI

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-UI-01 | 單頁介面包含：登入、總覽、Apps、網域、使用者（僅 Admin 以上可見），以網址 hash 切換頁面 | P0 | M1 |
| FR-UI-02 | 部署中的 App 自動輪詢狀態（3 秒）直到結束 | P0 | M1 |
| FR-UI-03 | 破壞性操作（刪除 App、刪除網域）需二次確認 | P0 | M1 |
| FR-UI-04 | 品牌採用 B 方案「雲中之鯨」，包含深淺色向量標誌及小尺寸分頁圖示。介面遵循 [04 設計語言](04-design-language.md) 與 [05 通用元件](05-components.md)，支援淺色／深色，使用者可手動切換並記在本機 | P0 | M1 |
| FR-UI-05 | 每個操作有即時回饋：按鈕處理中狀態、成功 Toast、失敗就地顯示；列表首次載入顯示 Skeleton | P0 | M1 |
| FR-UI-06 | DNS 紀錄、驗證值等需要貼到其他地方的值提供一鍵複製 | P0 | M1 |
| FR-UI-07 | 網域設定以步驟引導：輸入網域 → 設定 DNS → 驗證 → 綁定 App，只顯示目前步驟的輸入 | P0 | M1 |
| FR-UI-08 | App 與網域列表可依名稱搜尋；App 可依狀態篩選 | P1 | M1 |
| FR-UI-09 | 登入後首頁為總覽：運作中 App、轉發中網域、待處理數、使用者數，以及「需要處理」清單（部署失敗、待驗證、未綁定、待核准），每項可直接前往處理 | P0 | M1 |
| FR-UI-10 | App 詳細資料（容器、綁定網域、compose 編輯、log）在側邊 Drawer 中檢視，不離開列表 | P0 | M1 |
| FR-UI-11 | 版面為側欄導覽＋內容；寬度 < 768px 時側欄改為頂部列；寬度 ≤ 640px 時多欄表格逐列堆疊顯示，不可把欄位擠成一字一行；側欄顯示待核准人數 | P0 | M1 |
| FR-UI-12 | 提供 `/styleguide` 元件總覽頁，列出所有元件與 Token | P1 | M1 |
| FR-UI-13 | 採用單一正式介面風格「企業儀表板」，不保留其他風格與切換機制（[ADR 0007](adr/0007-ui-style-proposals.md)） | P0 | M1 |
| FR-UI-14 | 專案頁分為概況、監控、發布、Logs、設定，環境變數與紀錄保留子頁：概況顯示線上版本、下一個版本與會不會自動部署、進行中的流程（耗時與預估）、需要處理的事項；開關一律使用 toggle switch（[ADR 0024](adr/0024-project-page.md)） | P0 | M7 |
| FR-UI-15 | 專案頁首以 SVG 圖示工具列提供常用操作，高風險操作移至設定，滑過顯示文字說明，停用時說明原因；暫停、強制部署、刪除等高風險操作以紅底群組區隔並一律經確認視窗（刪除需輸入專案名稱）；輪詢時頁首隨狀態更新（[ADR 0029](adr/0029-project-overview-toolbar.md)） | P0 | M7 |
| FR-UI-16 | Admin 專屬功能以「Admin 區域」樣式區隔：側欄「系統管理」群組、系統管理頁整頁、共用頁面中的 Admin 控制項皆為淡紫底；Admin 檢視他人的專案時提示身分（ADR 0033 §2） | P0 | M7 |
| FR-UI-17 | 管理者可分辨線上健康、發布進度與事件，檢視階段耗時、預估區間、資料新鮮度、容器趨勢與對應紀錄。依 ADR 0056 更新 FR-UI-14、15 的分頁與工具列。 | P0 | M9 |
| FR-UI-18 | 專案維運設計審核。以離線情境檢視服務歷史、關注議題、參數差異、失敗紀錄、修復護欄與 CI/CD 工具，不連線或操作環境。 | P1 | M9 |
| FR-UI-19 | 實作維運五分頁、可選取的 24 格健康歷史、議題追蹤、事件與即時紀錄、預備環境參數試驗、歷次發布與工具，保留舊路徑。 | P0 | M9 |
| FR-UI-20 | 專案、系統服務、發布、驗證報告與時段查詢共用 Log Viewer。支援展開、字級、搜尋、等級與來源篩選、暫停、複製與下載。切換檢視模式保留閱讀行、水平位置與跟隨狀態。 | P0 | M9 |
| FR-UI-21 | 參數工作台整合資源額度、分服務現況與趨勢、延遲診斷及有證據的建議。保留分服務草稿、預覽全部差異，逐一確認預備試驗、比較容器與還原。 | P0 | M9 |
| FR-OPS-40 | 每個正式服務的採樣、時段證據、記憶體建議及受限的單次復原，缺樣不可顯示正常。 | P0 | M9 |
| FR-OPS-41 | 正式單服務可宣告 TPM 必要，僅排程至已通過硬體封存自檢的節點。限定核准環境、提交及映像，無授權拒絕啟動，禁止自動遷移。 | P0 | M9 |
| FR-OPS-42 | TPM 發布前拒絕未解析的必填參數與無效映像摘要。舊驗證環境可獨立清理，清理失敗阻擋發布。 | P0 | M9 |
| FR-OPS-43 | TPM 授權等待代理就緒。回收失去驗證關聯的環境時須等待原節點確認。 | P0 | M9 |
| FR-OPS-44 | TPM 專案可選擇私有 HTTP 或就緒後公開，驗證席不發布網站。 | P0 | M9 |
| FR-OPS-45 | 管理者專案可指定 TPM Runner，無法使用時拒絕替代節點。 | P0 | M9 |
| FR-OPS-47 | 指定 TPM Runner 的驗證須遵循同一節點限制且不授予 TPM。雙閘道應能持續選路，失去可靠來源時撤回選擇，禁止回退已確認高度。 | P0 | M9 |
| FR-OPS-48 | TPM 代理跨沙箱互斥，拒絕並行解封。指定節點須回報實際容量衝突。主機限核准來源與摘要拉取私有映像。閘道穩定切換並保留確定高度。 | P0 | M9 |
| FR-OPS-49 | 獨立見證簽署狀態。主機與卷一同回滾、紀錄缺失、同輪衝突或見證失聯時須拒簽。永久退役後舊機回線仍須拒絕，新席須在另一台 TPM 完成三席授權換席。 | P0 | M9 |
| FR-OPS-50 | 高可用見證。三區強一致日誌核對所有授權，單一任期寫入。異地接管前驗獨立最新狀態與原站隔離，兩站競爭、失去多數、回覆不明及舊憑證均不得導致衝突簽署。 | P0 | M9 |
| FR-OPS-51 | 指定 TPM 節點須在常駐額度之外保留一份最大驗證副本，按節點序列化固定驗證，將備份、其他租戶、換版時仍在執行的舊槽與尚待回收的配置併入原子檢查，超額拒絕且不改派。容量不足的排程備份不得阻擋其他節點。藍綠切換須等原節點確認不再占用另一槽才釋回額度。一般租戶擴容要扣除同機的驗證預留，放不下依 FR-ENV-24 處理。 | P0 | M9 |
| FR-OPS-46 | AWS EIP 可映射 Runner 既有私址的 UDP 4720 至指定環境。不得接管網卡、改寫主機其他流量或阻斷雙閘道 HTTP。唯讀閘道選擇須核對鏈別與共同確定區塊，分歧時拒絕選路。撤銷、失聯及重啟後應可清除轉送。 | P0 | M9 |
| FR-OPS-39 | 依 ADR 0056 持續監測正式服務、資源與 HTTP。逐卡區分專案顯存預留、全卡即時用量與實體總量，顯示全卡用量高於專案預留的提示，無資料時標為未知。整合發布進度、分階段 ETA、歷次輸出、異常與恢復提示。 | P0 | M9 |

### 2.8 平臺：帳號與訂閱 ACC

平臺維運者沿用 FR-AUTH-03（第一位登入者為 Super Admin）；其他登入者為訂閱用戶。

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-ACC-01 | 用戶可選方案並訂閱、續訂、取消；到期後停止新的驗證與部署，production 保留 7 天後休眠 | P0 | M8 |
| FR-ACC-02 | 用量頁顯示本期建置分鐘、執行中環境、儲存、專案數與 MCP 權杖數對照配額；達 80% 通知 | P1 | M8 |

### 2.9 平臺：GitHub GH

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-GH-01 | 透過 GitHub App 授權儲存庫，只申請 contents:read、metadata:read、checks:write、pull_requests:write、deployments:write；使用 1 小時 installation token，不存長期憑證；安裝時以一次性使用者授權確認安裝者，再綁定到 Caloud 帳號（[ADR 0017](adr/0017-github-app-public-console.md)）；同一安裝可由多位成員以各自的 GitHub 授權連結，每人只能匯入自己在 GitHub 有權限的儲存庫（[ADR 0027](adr/0027-shared-installations.md)） | P0 | M5 |
| FR-GH-02 | 接收 push、create（branch）、pull_request 事件（HMAC 驗簽、delivery 去重）並觸發驗證；驗證（M6）完成前先觸發重新解析 | P0 | M5 |
| FR-GH-03 | 驗證狀態與摘要回寫 GitHub Checks；PR 留言附報告連結：也驗證以專案分支為 base 的 PR（不注入秘密變數、不部署），每個 PR 一則留言並更新（[ADR 0021](adr/0021-checks-quota-release.md)） | P1 | M6 |
| FR-GH-06 | 部署狀態回寫 GitHub Deployments（environment `production`，進行中、成功、失敗與環境網址），只限以 GitHub App 匯入的專案（[ADR 0023](adr/0023-versions.md)） | P1 | M7 |
| FR-GH-04 | 公開儲存庫可直接以網址匯入（無事件，手動觸發） | P2 | M5 |
| FR-GH-05 | 維運者在後台設定 GitHub App 憑證（App ID、Client ID、client secret、私鑰、webhook secret），機密以主金鑰加密保存、只顯示末 4 碼；設定時以 GitHub API 確認私鑰與 App 相符 | P0 | M5 |

### 2.10 平臺：服務自動解析 AN

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-AN-01 | 依序以 `.caloud/compose.yml`、compose 檔、Dockerfile、語言標記檔（package.json、Cargo.toml、go.mod、pyproject.toml）、靜態網站解析服務、port、依賴的資料庫與環境變數；compose 只含附加服務（沒有任何 `build`）而根目錄有語言標記檔時，以範本產生 App 服務並與 compose 合併（[ADR 0014](adr/0014-analyzer-crate.md)）；範本確定無法啟動時列為阻擋項（例：Node 沒有 start、build 指令，`main`（預設 `index.js`）也不存在），不能直接確認產生的 compose，需修正儲存庫重新解析或編輯 compose（M9-42） | P0 | M5 |
| FR-AN-02 | 產生專屬 compose，並通過 [07 §3](07-security.md#3-compose-政策) 的 compose 政策；主機 ports 移除改由平臺路由 | P0 | M5 |
| FR-AN-03 | 用戶可編輯產生結果，或在儲存庫放 `.caloud/compose.yml` 覆寫 | P0 | M5 |
| FR-AN-04 | 每個判斷標示信心度（高、中、低）與依據的檔案及行號；低信心項目在第一次驗證前需用戶確認；之後的解析若設定（有效 compose、compose 目錄、對外服務）相同且沒有新的低信心項目，自動沿用確認（[ADR 0024](adr/0024-project-page.md)） | P1 | M5 |
| FR-AN-05 | 平臺 App 適用 [07 §3.6](07-security.md#36-平臺-app-政策)：允許儲存庫內的 `build`（context、dockerfile 不超出儲存庫）；仍禁止 host 網路、主機路徑、`docker.sock`、privileged、`ports`；儲存庫 compose 中的 `env_file` 轉為平臺注入的環境變數 | P0 | M5 |
| FR-AN-06 | 專案可指定儲存庫子目錄作為根目錄（monorepo，例：`app/`） | P1 | M5 |
| FR-AN-07 | 偵測持久化目錄（寫入工作目錄下的路徑，含 `path.join(process.cwd(), …)` 等組合寫法；`*_DIR`／`*_PATH` 變數，可設定時自動填入掛載路徑），建議具名 volume；寫入但未掛 volume 列為 Medium | P1 | M5 |
| FR-AN-08 | 偵測系統套件與原生模組（ffmpeg、Chromium／Playwright、sharp、onnxruntime、node-gyp 編譯）：範本能加裝者自動加裝，否則列為 Medium 並建議自備 Dockerfile | P1 | M5 |
| FR-AN-09 | 偵測建置時變數（`NEXT_PUBLIC_*`、`VITE_*` 等），標示其值是否隨環境不同（網址、origin 類） | P1 | M5 |
| FR-AN-10 | 解析在背景執行，每次解析保存為一筆紀錄（ref、commit、結果、時間）；用戶確認的版本（含編輯過的 compose、對外服務、已確認的低信心項目）保留，不被之後的重新解析覆蓋；每位用戶最多 20 個專案。每筆解析記錄產生它的分析器修訂；已確認的解析是舊版分析器產生時，部署或驗證前自動重新解析（結果相同沿用確認，不同則要求確認），專案頁、發布頁與失敗的驗證報告提示並提供重新解析（M9-43） | P0 | M5 |
| FR-AN-11 | 偵測服務之間的位址：程式或環境變數預設值以 `localhost`／`127.0.0.1` 連到同一份 compose 中其他服務的 port（例：`http://127.0.0.1:5001` 對應 `ipfs_bootstrap` 的 5001），可由環境變數設定時在產生的 compose 自動填入服務名稱位址（`http://ipfs_bootstrap:5001`），列為中信心需確認；寫死無法設定時列為 High 並附依據與修改建議 | P1 | M5 |
| FR-AN-12 | 環境變數分類：呼叫形式（`os.getenv(`、`env::var(` 等）只接受字串字面量參數；程式中有預設值者為選填；compose `environment` 或 Dockerfile 最終階段 `ENV` 已提供者不需填寫；只分析實際建置的 Rust crate；用戶可標為「不需要」；未設定提示只計算必填者（[ADR 0024](adr/0024-project-page.md)） | P1 | M7 |
| FR-AN-13 | 每位用戶的專案數上限可調：Admin 設定全站預設（預設 20）與個別用戶的上限；已超過上限時不影響既有專案，只擋新增 | P2 | M7 |
| FR-AN-14 | 純靜態網站：沒有 compose、Dockerfile 與語言標記檔時（`package.json` 只用於測試或工具也算：沒有 start／build／serve／dev 指令、沒有會啟動伺服器或需要建置的套件、`main`（預設 `index.js`）與 `server.js` 都不存在；測試照常執行），網站資料夾依序為專案根目錄的 `index.html`，或 `public/`、`site/`、`www/`、`dist/`、`build/`、`docs/` 中第一個有 `index.html` 的資料夾（有多個時採第一個並列出其他候選，需確認）；也可把專案根目錄設為網站資料夾（FR-AN-06）。只發布網站資料夾，以 `.` 開頭的檔案與資料夾不發布；`/路徑` 以相對網址轉到 `/路徑/`；頂層 `404.html` 作為找不到頁面時的內容（404），頂層 `200.html` 作為單頁應用找不到路徑時的內容（200，優先於 `404.html`）；不執行建置。規範寫在 README 與 caloud.tw 使用手冊 | P1 | M7 |

### 2.11 平臺：環境 ENV

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-ENV-01 | Production：8 字元子網域、永久不變；發布以藍綠方式零停機切換：建置的服務在另一個 slot 啟動並探測成功後才切換路由，舊版寬限 20 秒再移除（[ADR 0031](adr/0031-blue-green.md)） | P0 | M7 |
| FR-ENV-02 | Staging：12 字元子網域，可隨選部署任一已驗證的發布；閒置 2 小時休眠，下次請求喚醒；變數沿用 production、可覆寫；個人權杖可經 MCP `deploy_staging` 部署（[ADR 0032](adr/0032-staging.md)） | P0 | M7 |
| FR-ENV-03 | 一鍵回滾到前一個發布 | P0 | M7 |
| FR-ENV-04 | 只有沒有 Blocker、High 的發布可上 production；強制發布需二次確認並寫稽核 | P0 | M7 |
| FR-ENV-05 | 秘密變數依環境分開設定，只寫不讀；日誌與報告自動遮蔽。用戶變數只注入從儲存庫建置的服務；平臺產生的變數（資料庫密碼）第一次部署時自動產生、不可修改；變更後提示重新部署才生效（[ADR 0019](adr/0019-project-vars.md)） | P0 | M7 |
| FR-ENV-06 | Production 的具名 volume 定時備份到後台設定的 S3 相容儲存：預設每日、專案可調到最短每小時，保留最近 7 份驗證成功的復原點。支援管理頁立即備份、依遠端版本重驗、無網路空卷還原與結果稽核。不得覆寫線上資料或要求手動操作 Runner（[ADR 0067](adr/0067-volume-recovery.md)、[ADR 0039](adr/0039-auto-failover.md)） | P1 | M8 |
| FR-ENV-08 | 發布前任務（資料庫 migration、seed 等）：在切換流量前以一次性容器執行，失敗則中止發布並保留舊版；任務來自 `.caloud/verify.yml` 的 `release`、帶 profiles 的 migrate／seed 服務或 Prisma migrations，以新設定執行成功後才啟動新版（ADR 0021） | P0 | M7 |
| FR-ENV-09 | 常駐 worker（無對外 port 的長駐服務）與排程任務（cron 式，呼叫環境內的 HTTP 端點或執行指令）；排程結果與日誌可查 | P0 | M7 |
| FR-ENV-25 | 自動換版保留既有入口，候選版本 HTTP 連續兩次就緒才交接。無法安全並行則保留舊版並在驗證紀錄說明，尊重明示先停後啟。 | P1 | M9 |
| FR-ENV-26 | 無中斷部署可讓明確指定的背景服務隨入口交接。控制面與 Runner 必須核對服務相依、實際槽位與單例限制，失敗保留原路由，禁止自動改成停機部署 | P1 | M9 |
| FR-ENV-10 | 預設使用藍綠。檔案資料庫、共用寫入、無法交接的 GPU 或背景相依、資源不足時須說明阻擋原因，自動發布維持原服務。可明確選擇先停後啟（ADR 0031、0067、FR-ENV-25） | P1 | M7 |
| FR-ENV-11 | 建置時變數隨環境不同時，依環境分別建置；發布記錄每個環境的映像 digest，報告註明 | P1 | M7 |
| FR-ENV-12 | 專案確認後可一鍵部署到 production 環境（8 字元子網域）：在 Runner 以 gVisor 隔離的 BuildKit 建置、gVisor 執行、健康檢查通過後對外；顯示階段（取得原始碼、建置、啟動、健康檢查）與 log；以 GitHub 安裝匯入的專案 push 到該分支時自動重新部署。部署前須通過驗證（未驗證時先驗證再部署；admin 可強制並留稽核，ADR 0020）。M6／M7 完成前的簡化流程（[ADR 0018](adr/0018-minimal-deploy.md)） | P0 | M7 |
| FR-ENV-13 | GPU 服務：compose 以 `deploy.resources.reservations.devices`（`capabilities: [gpu]`）宣告，或由解析器依 CUDA 基底映像與 GPU 依賴產生（低信心、須確認）；在 `gpu_ready` 的平臺節點以 gVisor nvproxy（runtime `runsc-gpu`）執行，依顯示記憶體需求分卡（FR-ENV-21），不硬性隔離顯示記憶體；執行期與驗證（含測試沙箱）可用，建置不給（[ADR 0022](adr/0022-gpu.md)） | P1 | M7 |
| FR-ENV-14 | 專案的版本可見性：分開「執行中」與「目標」版本（只在健康檢查通過後更新執行中版本）、以容器實際映像核對、注入 `CALOUD_COMMIT` 等平臺變數、Edge 回應帶 `X-Caloud-Commit`（可依專案關閉）、部署紀錄（[ADR 0023](adr/0023-versions.md)） | P0 | M7 |
| FR-ENV-15 | 部署指定版本與回滾：已通過驗證的 commit 可直接部署，曾成功上線的 commit 可「回到這個版本」（以當時的設定，不還原資料與秘密變數）；持久化目錄未掛 volume 時，可預覽 compose 修改後一鍵加上具名 volume（[ADR 0024](adr/0024-project-page.md)） | P0 | M7 |
| FR-ENV-16 | 專案資源上限：Admin 為專案設定記憶體與 CPU 的合計上限；服務在 compose 以 `mem_limit`／`cpus`（或 `deploy.resources.limits`）宣告用量，合計不超過上限即採用；未設定上限時每個服務最多 1 GB、1 核（[ADR 0025](adr/0025-project-limits.md)） | P1 | M7 |
| FR-ENV-17 | 專案暫停與恢復：擁有者或 Admin 可暫停 production 環境（停止容器，保留 volume、子網域與節點預留量，網址回 503「暫停中」），暫停期間不部署；恢復時沿用原容器啟動（[ADR 0026](adr/0026-project-pause.md)） | P1 | M7 |
| FR-ENV-18 | 專案可設定節點離線時的搬移方式：`auto`（直接重建，沒有 volume 的專案預設）、`restore`（以最近一次備份還原後啟動，有 volume 的專案預設）、`manual`（只通知）；`restore` 沒有可用備份時視為 `manual`；有 volume 的專案改為 `auto` 須二次確認。搬移期間網址回 503「服務搬移中」與 `Retry-After`；結果通知擁有者，部署紀錄與稽核寫明原因、原節點、新節點與資料時間點（ADR 0039） | P1 | M7 |
| FR-ENV-19 | 備援副本：沒有 volume 的 production 可開啟第二份，排在不同節點；Edge 對兩份做健康檢查並分送，一份失敗時只送另一份；配置量以兩份計；發布時依序藍綠切換（ADR 0039） | P2 | M7 |
| FR-ENV-20 | 自動產生秘密變數的值：compose 以 `${CALOUD_GEN_<名稱>}` 引用的變數，第一次部署時依環境以 CSPRNG 產生（同資料庫密碼，可明確重新產生）；任一變數可在專案頁「產生隨機值」（16～128 字元英數），只寫不讀；不依名稱猜測（[ADR 0044](adr/0044-generated-secrets.md)） | P1 | M7 |
| FR-ENV-21 | GPU 顯示記憶體需求：GPU 服務以 compose 的 `x-caloud.gpu_memory` 或專案設定頁宣告需要的顯示記憶體（未宣告＝獨占一張卡）；排程只選每個 GPU 服務都放得進某一張卡的節點（卡以標稱容量計，宣告量等於卡的容量時放得下），每個服務只掛分到的那張卡並注入 `CALOUD_GPU_MEMORY_MB`；放不下時部署回「沒有足夠 GPU 顯示記憶體的 Runner 節點」並附上宣告方式；後台節點頁顯示每張卡的已配置量，監控頁另列專案預留與整卡實測，單例交接與獨占排程分開判斷（[ADR 0047](adr/0047-gpu-memory.md)） | P1 | M7 |
| FR-ENV-22 | 一般參數（非秘密的專案變數）：專案變數可設為「一般參數」，值可讀、依環境分開（staging 沿用 production、可覆寫），專案頁與 API 顯示目前的值；可用於 compose 的 `${…}`（含現成映像的服務），也注入從儲存庫建置的服務；變更後提示重新部署才生效；既有的秘密變數不能直接改成一般參數，須重新輸入值；日誌與報告不遮蔽一般參數 | P1 | M7 |
| FR-ENV-23 | 逐一重啟：服務以 compose 的 `x-caloud.rollout: one-by-one` 宣告後，部署改用先停後啟，有變動的宣告服務依 compose 的順序一次重建一個，前一個通過 `healthcheck`（沒有時以容器執行中為準）才換下一個；任一個失敗即停止、其餘維持原版本，並在部署紀錄寫明停在哪個服務；沒有變動的服務不重啟 | P2 | M7 |
| FR-ENV-24 | 部署時原節點資源不足則自動遷移：既有環境部署前檢查原節點是否放得下新的 GPU、CPU 與記憶體需求；放不下而其他節點放得下時，系統以帶資料遷移（FR-OPS-23）把環境搬到放得下的節點，再部署新的設定；具名 volume 合計不到 1 GB 時直接遷移，1 GB 以上須擁有者在專案頁看過目標節點、volume 大小與預估停機時間並確認，push 觸發的自動部署遇到需要確認時停在「需要確認遷移」；沒有節點放得下時才回錯誤；遷移失敗時退回原節點並維持原版本；被 Admin 指定節點的專案不自動遷移；部署紀錄與稽核寫明原因（[ADR 0053](adr/0053-migrate-on-insufficient-node.md)） | P1 | M7 |
| FR-ENV-07 | 子網域 ID 由 a-z、0-9 組成，以字母開頭且同時含字母與數字；長度即環境種類（預設 8／12／16，後台可調）；以 CSPRNG 產生，排除使用中、保留字（含包含保留字者）與封鎖清單 | P0 | M4 |

### 2.12 平臺：驗證與報告 CI、RPT

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-CI-01 | 每次 commit、新 branch 自動建立 16 字元驗證環境並測試 | P0 | M6 |
| FR-CI-02 | 驗證階段：取得原始碼、解析、建置、靜態檢查（秘密外洩、漏洞、lint）、啟動、專案測試、煙霧測試、日誌分析、彙整、銷毀（各階段與問題等級見 [ADR 0020](adr/0020-verification.md)；專案測試依語言偵測或 `.caloud/verify.yml`，在 gVisor 沙箱執行） | P0 | M6 |
| FR-CI-03 | 測試完成即銷毀容器、volume 與子網域，只保留報告；任何階段失敗仍執行彙整與銷毀 | P0 | M6 |
| FR-CI-04 | 同一 branch 有新 commit 時取消舊的執行。GPU 驗證遇到相同提交、解析、設定且既有工作涵蓋本次需求時沿用。替換時等候 Runner 釋放舊配置，逾時不得重複配置 | P1 | M6 |
| FR-CI-05 | 驗證失敗時可選擇保留環境 30 分鐘以便除錯 | P2 | M6 |
| FR-CI-06 | 建置資源與執行配額分開：建置可用較大的記憶體與 CPU，上限依方案，計入建置分鐘；方案上線前由後台設定建置 CPU、記憶體與每位用戶每月建置分鐘，超過時拒絕驗證與部署（ADR 0021） | P0 | M6 |
| FR-CI-07 | 驗證環境也執行發布前任務（FR-ENV-08），失敗列為 Blocker | P0 | M6 |
| FR-CI-08 | Runner 定期回報 Docker 占用的環境網段。配置排除資料庫及實際占用，首次建立網路遇重疊由控制面改配，最多重試兩次。銷毀後核對網路，未清除不得回報成功。網段衝突歸類為平台問題，阻擋發布。 | P0 | M9 |
| FR-CI-09 | 受信任驗證映像晉升、服務指紋與去重、隔離持久快取、相容檢查平行化、資源與進度回報、滾動部署紀錄。清理須保留共用映像的其他標籤，並說明未命中原因。 | P0 | M9 |
| FR-CI-10 | 先讀驗證設定，阻擋設定錯誤與階段遺漏，依驗證計畫隔離通過紀錄。首次部署需明確授權，概況和待處理使用同一清單。 | P0 | M9 |
| FR-CI-11 | 隔離一次性任務位址，先執行發布任務再啟動服務。驗證與部署同序，保留各階段輸出、完整失敗原因與首次部署資料卷提醒。 | P0 | M9 |
| FR-CI-12 | 分離受信任建置快取與按使用回收測試快取，鎖檔驗證不得降級，映像遺失直接建置，估時區分重驗、晉升及重建。 | P0 | M9 |
| FR-RPT-05 | 驗證保留最多 2,000 行，按階段保留各自末尾 30 行，畫面可閱覽全部保留行，可暫停、閱讀舊行、回到最新，輪詢保留問題篩選、展開狀態及文字選取。平台錯誤附處理方式，Docker 重複訊息去重並分行。 | P1 | M9 |
| FR-RPT-01 | 問題分 Blocker、High、Medium、Low 四級，有 Blocker 或 High 即驗證失敗；依指紋去重；標示來源階段與位置 | P0 | M6 |
| FR-RPT-02 | 報告列出相對同 branch 上次驗證的新增、仍存在、已修正 | P1 | M6 |
| FR-RPT-03 | 報告保留期依方案；可匯出 JSON 與 Markdown | P1 | M6 |
| FR-RPT-04 | Blocker、High 問題通知用戶 | P1 | M6 |

### 2.13 平臺：用戶自有設備 DEV

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-DEV-01 | 用戶可把自己的 Linux 主機登記為私有 Runner（安裝 agent＋一次性加入權杖），規格自動偵測 | P1 | M7 |
| FR-DEV-02 | 每個環境可指定跑在平臺節點或自己的設備；自有設備只執行擁有者的專案，不計運算與儲存配額 | P1 | M7 |
| FR-DEV-03 | 自有設備在 NAT 或防火牆後也能對外服務：agent 主動連出，Edge 經同一連線的通道轉發 | P1 | M7 |

### 2.14 平臺：後台與節點 OPS

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-OPS-01 | 部署、權杖、秘密變更寫入稽核並標示來源（web、api、mcp、github） | P0 | M6 |
| FR-OPS-02 | 維運者可看全部節點負載、暫停用戶、強制停止環境 | P1 | M8 |
| FR-OPS-03 | 維運者在後台管理網域資源：網域池（根網域、用途、Cloudflare zone 與權杖、ID 長度）、保留字、封鎖清單；權杖設定時先經 Cloudflare 驗證，加密保存，只回傳末 4 碼 | P0 | M4 |
| FR-OPS-04 | Runner agent 啟動時自動偵測 CPU 核心數與架構、記憶體、可用磁碟、gVisor、BuildKit 與 NVIDIA GPU（ADR 0022），以一次性加入權杖註冊（1 小時有效、只存雜湊）；之後每 15 秒心跳；60 秒無心跳標為離線 | P0 | M4 |
| FR-OPS-05 | 方案、價格與配額在後台設定，不需改程式 | P1 | M8 |
| FR-OPS-06 | 節點可設為排空：不再接新工作，待驗證結束、環境搬移後才可移除；服務在線時即可加入或排空 | P0 | M4 |
| FR-OPS-07 | 整體已配置量 > 80% 或驗證排隊 > 5 分鐘時告警；任一平臺節點離線後其餘節點容不下其 production 時告警（備援容量）；離線節點上的 production 於其他平臺節點重建（部署時：[ADR 0035](adr/0035-relocate-offline-envs.md)；自動：FR-OPS-20） | P1 | M7 |
| FR-OPS-08 | 調度依剩餘可配置量（偵測規格保留 10% 給主機）選擇節點；自有設備只接擁有者的工作 | P0 | M4 |
| FR-OPS-09 | Edge 依 Host 路由到環境所在節點；經 Runner 主動建立的通道轉發 | P0 | M4 |
| FR-OPS-10 | 網域池設有 Cloudflare 權杖時，`*.<根網域>` 與 `<根網域>`（如 `*.caloud.tw`、`caloud.tw`）以 ACME DNS-01 經 Cloudflare API 申請 wildcard 憑證；到期前 30 天自動續簽，失敗時退避重試（1 小時起、最多 24 小時）；`CALOUD_ACME_STAGING` 可改用 staging；後台可看各憑證狀態與錯誤（[ADR 0016](adr/0016-edge-tls.md)） | P0 | M4 |
| FR-OPS-11 | 用戶容器以 gVisor 執行；環境之間網路不通；封鎖雲端 metadata、平臺內網、Runner 主機本身與外連 25 port（[ADR 0015](adr/0015-runner-sandbox.md)） | P0 | M4 |
| FR-OPS-12 | Runner 啟動時自我檢查（gVisor runtime、防火牆、磁碟剩餘、以探測環境實際驗證隔離），結果顯示在節點規格；未通過的節點不接平臺環境 | P0 | M4 |
| FR-OPS-13 | 維運者可經 Admin API 在節點開出、列出、刪除環境（image 版 compose），以「子網域 ID＋網域池根網域」經 Runner 通道對外 | P0 | M4 |
| FR-OPS-15 | 控制面與 agent 以編譯時寫入的 commit 識別版本：`GET /api/version`、回應標頭 `X-Caloud-Build`、主控台顯示版本並在伺服器更新後提示重新整理；節點頁標示 agent 版本與控制面不同（[ADR 0023](adr/0023-versions.md)） | P0 | M7 |
| FR-OPS-14 | 祕密（Cloudflare 權杖，之後的祕密變數）以主金鑰 `CALOUD_MASTER_KEY` 加密保存（ChaCha20-Poly1305）；主金鑰只來自環境變數，不寫入資料庫、日誌或 API 回應；未設定時拒絕設定祕密 | P0 | M4 |
| FR-OPS-16 | 固定 IP 池：Admin 以上在後台登記固定 IP（IPv4／IPv6）：位址、所在位置（Edge 或 Runner 的網段群組）、主機上實際綁定的位址（一對一 NAT 時）、用途（共用／專屬）、備註；登記時實際檢查可綁定；分配中的 IP 不能移除；至少保留一個共用 IP，介面提示的 A／AAAA 記錄由此取得（[ADR 0037](adr/0037-ip-pool.md)） | P1 | M7 |
| FR-OPS-17 | 專屬 IP 分配：Admin 以上可把專屬 IP 分配給系統服務、專案的 production 環境或單一網域，可隨時改派、收回；一個 IP 同時只屬於一個對象；5 秒內生效、不重新啟動 Caloud、寫稽核；系統服務的主機 port 在下一次部署時改綁到專屬 IP，後台標示尚未生效；網域池有 Cloudflare 權杖時，IP 檢查通過後自動建立平臺子網域的 A／AAAA 記錄，收回時刪除（刪除失敗不收回）；用戶可看到自己專案的專屬 IP（ADR 0037） | P1 | M7 |
| FR-OPS-18 | Edge 上的專屬 IP：`:80`／`:443` 只服務分配對象的網域，其他 Host 回 404；沒有 SNI 的 TLS 連線交給分配對象的主要網域；可設定 TCP port 轉發表（對外 port → 服務:port），經 Runner 通道原封轉送，可選 PROXY protocol v2；不可轉發 25 與 Caloud 本體使用的 port；不轉發 UDP；後台顯示每筆轉發是否監聽中（ADR 0037、[ADR 0041](adr/0041-ip-port-forwards.md)） | P1 | M7 |
| FR-OPS-19 | Runner 直連的專屬 IP：位於 Runner 網段群組的 IP 由 agent 綁到環境所在節點，以 DNAT 把指定的 TCP／UDP port 轉給環境，出站可用該 IP；環境只能排在同群組的節點；agent 與控制面失聯超過搬移門檻時自行釋放該 IP；不接管主機原有的位址，沒有列在轉發表的 port 一律不通（ADR 0037、[ADR 0042](adr/0042-runner-direct-ip.md)） | P2 | M7 |
| FR-OPS-20 | 自動搬移：平臺節點持續離線超過搬移門檻（預設 5 分鐘，後台可調 1～60 分鐘，可整體或依節點關閉）時，其上的 production 依專案的搬移方式（FR-ENV-18）自動在其他平臺節點重建，子網域、用戶主機名稱與 Edge 上的專屬 IP 不變；容量不足時等待並告警；staging 於下次喚醒時重建，驗證重新排隊，用戶自有設備上的環境不自動搬移（ADR 0039） | P1 | M7 |
| FR-OPS-21 | 搬移的誤判防護與隔離：同時離線的平臺節點超過半數時暫停自動搬移並告警；同一環境 30 分鐘內最多自動搬移一次；原節點重新連線時 agent 依控制面的清單先停止已搬走的環境才接新工作，其 volume 保留 7 天並列在後台（ADR 0039） | P1 | M7 |
| FR-OPS-22 | Admin 遷移環境：Admin 可把專案的 production／staging 環境遷移到指定的平臺節點（子網域與網址不變，以上線版本重建）；先預檢，有阻擋（目標離線、GPU 未就緒、網段群組不符等）時不能執行，有資源問題（CPU／記憶體或顯示記憶體不足、volume 資料不搬移、原節點離線）時列出警示，Admin 確認後才執行；原節點的環境停止並保留 volume 7 天（[ADR 0048](adr/0048-admin-migrate.md)） | P1 | M7 |
| FR-OPS-23 | 帶資料遷移：Admin 遷移環境一律保留完整服務狀態——具名 volume 逐一複製（合計 1 GB 以上時服務運作中先預同步，停止容器後只傳變更；上限 200 GB；同網段群組的節點之間直接傳輸，其他經控制面轉送；原節點離線時不能遷移）、建置的映像原樣傳送、拉取的映像以 digest 固定；兩端以檔案清單與 SHA-256 比對，全部一致才切換；切換前任何失敗自動回到原節點；原節點保留 7 天可回退（[ADR 0049](adr/0049-stateful-migration.md)） | P1 | M7 |
| FR-OPS-24 | 「服務遷移中」頁：遷移或自動搬移的停機期間，Edge 對瀏覽器回 503 狀態頁（與暫停、異常頁同一套設計），有估計時間時顯示剩餘時間與進度、自動重新整理；不含專案或節點資訊，非瀏覽器回純文字 503（[ADR 0049](adr/0049-stateful-migration.md)） | P1 | M7 |
| FR-OPS-25 | 主控節點遷移（線上接手）：Super Admin 產生一次性接手權杖，新主機以 `caloud takeover` 主動連回舊主機，雙方以主金鑰相互驗證（主金鑰不經系統傳輸）、版本必須相同；預檢列出盤點、阻擋與警示；服務運作中預同步資料庫快照、憑證、系統服務目錄，新主機以快照演練開機；系統服務逐一選擇連資料搬（映像與 volume 依 FR-OPS-23 的方式傳輸與比對）、重新部署或不搬；資料庫與檔案兩端以 SHA-256 與清單比對，全部一致才切換（[ADR 0050](adr/0050-control-node-takeover.md)） | P1 | M7 |
| FR-OPS-26 | 主控節點的凍結與切換：Super Admin 確認後舊控制面進入維護模式（拒絕寫入、停止背景任務，Edge 照常轉發；等進行中的工作最多 10 分鐘，逾時取消接手，可強制中止），最後同步後新主機待命並由舊主機從外部檢查；切換支援「IP 跟著搬」（同網段時由轉接容器代為移除與加上位址並送出 gratuitous ARP，否則人工；外部檢查通過才繼續）與「換 IP、改 DNS」（Cloudflare 記錄自動修改、其餘列出、Edge 專屬 IP 依對應表沿用）；換 IP 時舊主機改為轉送模式，把 `:80`／`:443` 與專屬 IP 的轉發 port 經已驗證的通道轉給新主機 7 天；切換前任何失敗自動回到舊主機，切換後 7 天內可反向接手回退；完成後以 `caloud takeover purge` 清除舊主機上已交出的資料；不搬的系統服務不路由（[ADR 0050](adr/0050-control-node-takeover.md)） | P1 | M7 |
| FR-OPS-27 | 主控世代：切換時世代加 1、舊主機的資料庫標為已交出且不能以一般模式啟動；agent 記錄見過的最大世代，拒絕世代較小的控制面，不執行它的環境清單；新主機接手後在寬限期內不觸發自動搬移（[ADR 0050](adr/0050-control-node-takeover.md)） | P1 | M7 |
| FR-OPS-28 | 從管理介面更新 Runner：Admin 在「Runner 節點」頁更新單一節點或依序更新全部節點；更新 agent 與主機層設定（不升級套件），更新時以限時通道維持入口轉送，交接準備失敗不得重啟原服務，重新連線並通過自我檢查才算完成，失敗自動回復舊版；有進行中工作的節點等工作完成後才更新（[ADR 0051](adr/0051-runner-upgrade.md)） | P1 | M7 |
| FR-OPS-29 | Runner 自動更新：控制面部署後，每天在設定時間（預設 03:00 UTC+8，預設啟用）依序把 agent 版本不同的節點更新到控制面版本（[ADR 0051](adr/0051-runner-upgrade.md)） | P2 | M7 |
| FR-OPS-30 | 系統服務的 volume 交給專案：Admin 可把系統服務（App）的具名 volume 一次性搬到指定專案 production 環境的具名 volume；來源與目標的 volume 名稱可以不同；先預檢（App 已停止、專案已部署過且暫停中、目標 volume 不存在或為空、目標節點磁碟足夠、合計不超過 200 GB）；目標已有資料時不覆寫，Admin 可另外確認後清空專案的 volume，傳輸與比對沿用帶資料遷移（FR-OPS-23：兩端檔案清單與 SHA-256 一致才算完成）；失敗時清掉目標、來源不動；完成後來源 volume 保留，由 Admin 另行刪除；寫稽核（[ADR 0054](adr/0054-app-volume-handover.md)） | P1 | M7 |
| FR-OPS-31 | 環境得知自己的對外位址：專屬 IP 分配給專案的 production 環境後，下一次部署對所有服務注入 `CALOUD_PUBLIC_IP`；轉發表的每一筆另對目標服務注入 `CALOUD_PUBLIC_PORT_<服務 port>_<TCP｜UDP>`（值為對外 port）；分配或轉發表變更後，專案頁與後台標示「重新部署後生效」；專案頁對擁有者唯讀顯示專屬 IP 與轉發表 | P1 | M7 |
| FR-OPS-32 | 用戶可見的平臺 GPU 清單：Member 以上可在主控台與 API 看到平臺節點上的 GPU（型號、標稱顯示記憶體、驅動版本、張數、是否就緒），不含節點的位址與其他用戶的用量 | P2 | M7 |
| FR-OPS-33 | 專案的放置：擁有者可為專案設定分散群組（名稱），排程與自動搬移時，同一位擁有者、同群組的 production 環境優先排在沒有同群組環境的節點；節點不夠時允許同住並在專案頁提示；Admin 可為專案指定節點，指定後只排在該節點，節點不可用時部署回錯誤；專案頁與 API 顯示環境所在的節點名稱 | P1 | M7 |
| FR-OPS-34 | 控制面資料庫的保護：資料庫檔 0600、資料目錄 0700；定時線上備份（`VACUUM INTO`），以主金鑰加密後送到後台設定的 S3 相容儲存，保留份數可設定；啟動時與每日執行完整性檢查，失敗時告警（[ADR 0052](adr/0052-centralize-and-harden.md)） | P1 | M9 |
| FR-OPS-35 | 容器對帳：控制面（系統服務）與 agent（環境）定期比對實際容器與應有狀態（runtime、主機 port、標籤、資源上限、映像 digest），不符時只告警並顯示在後台，不自動停止容器（[ADR 0052](adr/0052-centralize-and-harden.md)） | P1 | M9 |
| FR-OPS-36 | 容器操作紀錄：會改變狀態的容器操作記下觸發者、對象、結果與耗時，Admin 可查（[ADR 0052](adr/0052-centralize-and-harden.md)） | P2 | M9 |
| FR-OPS-37 | 對外提供服務的控制面行程不持有 docker.sock：控制面主機的系統服務改由本機 agent 以 agent 協定執行；實作前另寫 ADR（[ADR 0052](adr/0052-centralize-and-harden.md)） | P2 | M9 |
| FR-OPS-38 | agent 降權：systemd 單元限制可寫路徑、家目錄、暫存目錄與 capabilities 範圍（[ADR 0052](adr/0052-centralize-and-harden.md)） | P2 | M9 |

### 2.15 平臺：既有服務遷移 MIG

把運作中的服務（含網域、資料庫、檔案、帳號）搬到 Caloud（[ADR 0013](adr/0013-service-migration.md)）。範例：iSunFA 由舊主機遷入，網域 `isunfa.com`。

| 編號 | 需求 | 優先 | 里程碑 |
| --- | --- | --- | --- |
| FR-MIG-01 | 專案可建立「遷移」並綁定已驗證的自訂網域；驗證只需 TXT，不改 A 記錄，舊站照常服務 | P0 | M7 |
| FR-MIG-02 | 切換前取得網域憑證：用戶新增 `_acme-challenge.<網域>` CNAME 委派到 Caloud，以 DNS-01 申請，切換當下 TLS 已就緒 | P0 | M7 |
| FR-MIG-03 | 舊主機以一次性權杖執行 `caloud-agent --migrate`（只連出）；支援 PostgreSQL（`pg_dump`）、MySQL（`mysqldump`）、檔案目錄（tar 串流）；資料庫只需唯讀帳號 | P0 | M7 |
| FR-MIG-04 | 盤點：比對舊環境的環境變數名稱、資料庫 schema、檔案目錄與解析結果並列出缺漏；貼上的 `.env` 轉為秘密變數 | P0 | M7 |
| FR-MIG-05 | 演練：把快照還原到專用遷移環境（12 字元子網域），執行驗證與資料比對；可重複多次 | P0 | M7 |
| FR-MIG-06 | 資料比對：每張表的筆數、依主鍵排序的內容雜湊、序列值；檔案清單（路徑、大小、SHA-256）。來源端由 agent 計算、目標端由平臺計算；遺失或不符列為 Blocker | P0 | M7 |
| FR-MIG-07 | 帳號驗收：帳號相關資料表（使用者、登入憑證如 WebAuthn credential）逐筆比對；hosts 預覽讓用戶以真網域與 Passkey 登入遷移環境，逐項勾選驗收清單；可另以測試帳號執行自動腳本 | P0 | M7 |
| FR-MIG-08 | 切換：提醒預先降低 TTL；寫入凍結（舊站唯讀或維護頁，可由 agent 執行用戶設定的指令）；最後同步並再次比對，全部通過才能切換；偵測 DNS 生效；切換後監控 30 分鐘（5xx 比例、登入成功數） | P0 | M7 |
| FR-MIG-09 | 回退：舊站至少保留 7 天；回退即 DNS 指回舊站；可匯出切換後新增的資料（資料庫差異、新檔案）供回寫 | P1 | M7 |
| FR-MIG-10 | 遷移報告：時間線、比對結果、驗收清單與簽核者；MCP 可讀進度與報告，執行切換需 `production` 範圍與 `confirm: true` | P1 | M7 |

## 3. 非功能需求（NFR）

| 編號 | 類別 | 需求 |
| --- | --- | --- |
| NFR-SEC-01 | 安全 | 遵循 [07 安全規範](07-security.md) 全部規則 |
| NFR-SEC-02 | 安全 | 所有寫入 API 需登入且通過角色檢查；資源類 API 需為擁有者或 Admin |
| NFR-SEC-03 | 安全 | 錯誤回應不洩漏內部細節（500 只回「伺服器錯誤」，細節寫 log） |
| NFR-SEC-04 | 安全 | 資料庫存取只經儲存層；讀取租戶資料必須帶操作者，由儲存層檢查擁有者或 Admin；CI 檢查儲存層以外不得出現 SQL（[ADR 0052](adr/0052-centralize-and-harden.md)） |
| NFR-SEC-05 | 安全 | 加密值與權杖雜湊以專屬型別處理，加解密與雜湊只在儲存層，型別不可序列化或輸出；對外回應的結構與資料列分開（[ADR 0052](adr/0052-centralize-and-harden.md)） |
| NFR-SEC-06 | 安全 | 容器與主機指令只經執行模組；臨時容器預設無網路、唯讀根檔案系統、不帶 capabilities、`no-new-privileges`、有資源上限、映像以 digest 指定，放寬須明示；操作前核對資源的 `io.caloud.*` 標籤（[ADR 0052](adr/0052-centralize-and-harden.md)） |
| NFR-SEC-07 | 安全 | 對外提供服務的行程不持有主機的 docker.sock（目標狀態，見 FR-OPS-37）（[ADR 0052](adr/0052-centralize-and-harden.md)） |
| NFR-PERF-01 | 效能 | 代理額外延遲 p99 < 5 ms（同主機 upstream、1 KB 回應） |
| NFR-PERF-02 | 效能 | 路由查詢無鎖（ArcSwap），重新載入不阻塞進行中的請求 |
| NFR-REL-01 | 可靠 | Caloud 重啟不影響已運行容器（容器 `restart: unless-stopped`） |
| NFR-REL-02 | 可靠 | 跨資料表的寫入在同一筆交易內完成（[ADR 0052](adr/0052-centralize-and-harden.md)） |
| NFR-REL-03 | 可靠 | 長時間的背景工作登記在資料庫；同一個對象同時只有一個進行中的工作；控制面重啟後依工作種類接續或回復（[ADR 0052](adr/0052-centralize-and-harden.md)） |
| NFR-OPS-01 | 維運 | 單一執行檔／單一容器部署；全部設定經環境變數（前綴 `CALOUD_`） |
| NFR-OPS-02 | 維運 | 結構化 log（tracing），層級可由 `RUST_LOG` 調整 |
| NFR-A11Y-01 | 無障礙 | 文字對比 ≥ WCAG AA（4.5:1）；所有操作可用鍵盤完成；表單欄位有標籤 |
| NFR-I18N-01 | 語系 | 介面文案為繁體中文（zh-TW），依 [04 設計語言](04-design-language.md#5-文案) 用語 |
| NFR-COMPAT-01 | 相容 | 支援最新兩版 Chrome、Safari、Firefox、Edge；寬度 ≥ 360px 可用 |
| NFR-COMPAT-02 | 相容 | Docker Engine ≥ 24、Compose plugin ≥ 2.20（需 `--wait`） |
| NFR-QA-01 | 品質 | `cargo fmt`、`cargo clippy -D warnings`、`cargo test`、`scripts/check-docs.sh` 於 CI 全數通過 |
| NFR-QA-02 | 品質 | 權限矩陣測試（每種資源 × 每種角色）；每日在真實 Docker 與 gVisor 上執行政策逃逸案例與自我檢查（[ADR 0052](adr/0052-centralize-and-harden.md)） |
| NFR-QA-03 | 可追溯性 | 自有程式、測試、腳本與設定的說明註解依 08 標示類型、日期及作者，保留需求編號。PR 依範本填寫關聯項目、變更統計及驗證結果。 |

### 獨立 GPU 節點交接

FR-ENV-10、FR-ENV-21、FR-CI-04：可選的獨立 GPU 節點不參與驗證，不重複扣顯存。正式環境保留入口至新版探測通過，節點單例交接，失敗復原。

### FR-ENV-06 首次異地備份的授權與容量預檢

- 未明確設定授權時關閉備份。未提供 `CALOUD_BACKUP_ACCESS` 時，近期在網站登入的平台管理員可以核對一個專案目前的正式部署，確認後直接啟動一筆容量預檢。此操作不授權其他人、後續作業或其他部署，不用重新啟動控制面。明確設定 `off` 或空值時連這項操作也關閉。
- 管理員單次預檢必須核對本次成功部署的識別、完整版本與部署來源指紋，作業前後重驗權限及來源。重送相同請求只查詢原作業。同一秒重新發布同一版本或變更服務、掛載或擁有者時都須拒絕舊確認。量測進入作業紀錄，不得成為復原點。
- 控制面可只授權一個 production 的特定擁有者、節點、版本與實際掛載。僅預檢不需要復原鑰或儲存目的地，不能讀取檔案內容、傳出檔名、啟用排程或觸及物件儲存。
- 首次備份另綁定唯一目的地，限一次擷取及該份封存的一次重驗。每次作業有獨立識別，失敗不自動重送，舊排程及跨專案工作不得耗用這份授權。使用者可在網站分辨預檢、檔案還原及仍待確認的應用狀態。符合容量限制的預檢另顯示一份密文、兩次完整讀回和物件數的保守上限，費率在站外試算。
- 獨立復原鑰可由控制面專屬檔案載入。不得放入建置內容、專案環境、代理或 Runner。不得將預檢成功解讀為已完成備份。

### FR-DOM-04、FR-DOM-07 控制面重啟的入口

新控制面剛接手時，既有路由可限時等待節點連線，送出前須重查路由及暫停狀態。不得重播請求。節點持續離線與應用自行回覆 502 必須能分辨。此要求不保證控制面程序完全離線期間仍有服務。

### FR-ENV-06 異地備份的短期角色與鏈一致性

- 平台得在控制面部署時指定台北 S3 與三個相異的 STS 角色。工作負載身分可輪替。自動依用途、作業和到期時間換發，失敗即停。網站、Runner、日誌與資料庫不得接收短期權杖。
- 首輪授權只容許一次標記測試、一份備份與同一份兩次讀回。不得以重啟、改角色或並行請求重置。容量預檢不連線至 AWS。
- 活躍的 Borg 來源須在持續出塊下擷取一組可重驗的共同檢查點。拒絕混用站台世代、創世、區塊或過期資料。從隔離副本重驗後再顯示證據，檔案驗證與應用驗收分列。

### FR-ENV-06 活躍鏈備份的容量與資源

- 平台管理員在沒有目的地與復原鑰時仍可量測整組卷。雙節點量測分開顯示所需容量、現有政策、節點資源和流量估計。量測不取得檔案備份權。
- 預設邏輯上限保持 2 GiB。只有指定專案的受信任 Borg 計畫可選 6 或 8 GiB。超額、能力不符、無法保留資源、備份或還原期間計畫不一致時停止。禁止拆分卷、停鏈或降級避開檢查。
- 重驗繼承原資料上限。預約、調度、重算與歸還使用同一份工作預算。每次完整還原只在隔離的記憶體暫存區進行，無須操作節點主機。

### FR-ENV-06 備份工作負載的公開驗章資料

- 沒有外部身分提供者的部署，可由主機管理員指定一把備份專用公開金鑰。控制面只在原 HTTPS 網址的專屬路徑提供 discovery 和 JWKS，預設關閉，不接受上傳或線上簽發。
- 私鑰和供應程式留在控制面程序之外。啟用此模式時，控制面在啟動與每次換發都驗證來源權杖的簽章、時效和用途，再由 AWS 驗證。保留原有外部 OIDC 與固定憑證部署的行為。
- 公開驗章資料本身不授予任何儲存權限。STS 回傳的提供者須精確符合發行者 URL 或同一角色帳戶內的對應 IAM OIDC 提供者 ARN。

### FR-ENV-26 單一寫入者

顯式選擇交接的入口可使用具名可寫卷。切換前隔離候選寫入、排空原請求。任何時間最多一個容器能寫入該組卷。失敗先核實候選已釋放，再恢復原服務。流量有界等候，不可重播。舊 Agent 或未知相依須停止發布並保留原版。
