# 02 系統架構

> 版本 0.1 · 狀態：Accepted · 相關：[01 需求](01-requirements.md)、[06 API](06-api-spec.md)、[07 安全](07-security.md)、[ADR](adr/)

## 1. 需求對應

| 需求 | 對應設計 |
| --- | --- |
| NFR-OPS-01 單一執行檔 | Cargo workspace，6 個 crate，單一執行檔 |
| FR-AUTH-01 CAFECA 登入 | `caloud-auth`：Sign in with CAFECA 伺服器端驗證（EIP-712 + ERC-1271） |
| FR-AUTH-03 第一位登入者即 super admin | `db::upsert_login` 單一 `INSERT … CASE WHEN COUNT(*)=0` 陳述式 |
| FR-DOM-01～03 托管網域 | 網域 CRUD、DNS TXT 擁有權驗證、綁定 App service:port |
| FR-APP-01～07 上傳 compose 即時啟動 | `caloud-orchestrator`：policy 檢查 → override → `docker compose up -d --wait` |
| FR-DOM-04 網域轉向容器 | `caloud-proxy`：Host → upstream 路由表，ArcSwap 熱更新 |

## 2. 系統架構

```
                     ┌──────────────────────── Caloud（單一 binary）───────────────────────┐
  管理者瀏覽器 ──────►│ caloud-api (axum :8080)                                             │
   │ CafecaConnect    │   /api/auth/*  ── caloud-auth ── 公開 RPC eth_call isValidSignature │
   ▼                  │   /api/apps/*  ── caloud-orchestrator ── docker compose CLI ──┐    │
  CAFECA 錢包         │   /api/domains/* ─┐                                           │    │
  (Passkey 簽署)      │                   ▼                                           │    │
                      │   SQLite (users/sessions/apps/domains/audit_log)              │    │
                      │                   │ reload                                    │    │
  網站訪客 ──────────►│ caloud-proxy (hyper :80 / :443) ── RouteTable(ArcSwap)        │    │
                      └──────────────────────────┬────────────────────────────────────┼────┘
                                                 │ caloud-edge docker network         │ docker.sock
                                                 ▼                                    ▼
                                  caloud-<app>-<service>:<port>  ◄──────  Docker Engine
```

### Crate 職責

| Crate | 職責 | 主要依賴 |
| --- | --- | --- |
| `caloud` | 進入點，組裝 state，同時跑 API 與 proxy | tokio |
| `caloud-core` | Config、DB 連線與 migration、模型、`project_name` 命名規則、祕密加密（`secret`，ChaCha20-Poly1305，FR-OPS-14） | sqlx (sqlite), ring |
| `caloud-auth` | `CafecaVerifier`、nonce/token 產生 | alloy-sol-types, reqwest |
| `caloud-orchestrator` | compose 安全政策、override 產生、compose 生命週期；volume 傳輸的共用部分（清單腳本與摘要）與控制面主機上系統服務 volume 的匯出（`transfer`，ADR 0054） | serde_yaml, tokio::process |
| `caloud-proxy` | 反向代理、路由表、ACME HTTP-01 回應、`:443` SNI 分流（直通或以 `CertStore` 終結 TLS）、`:80` 轉 HTTPS、WebSocket／Upgrade 轉接、Runner 通道（`TunnelRegistry`，FR-OPS-09） | hyper 1, arc-swap, rustls, tokio-rustls, tokio-yamux, tokio-util |
| `caloud-api` | 服務層（權限、驗證、稽核）、REST API、MCP 端點、session 與 API 權杖、Admin API、Agent WebSocket 端點、憑證管理（`certs`、Cloudflare client）、內嵌 Web UI 與 Design System 靜態檔 | axum 0.8（ws）, tokio-yamux, instant-acme, rcgen |
| `caloud-analyzer` | 服務自動解析：讀儲存庫產生平臺 compose 與解析報告（信心度與依據），不執行任何程式（[ADR 0014](adr/0014-analyzer-crate.md)） | toml, serde_yaml |
| `caloud-runner` | `caloud-agent` 執行檔：規格偵測、連線控制面、心跳、通道、自我檢查、環境部署（[ADR 0012](adr/0012-runner-crate.md)、[ADR 0015](adr/0015-runner-sandbox.md)） | sysinfo, tokio-tungstenite, tokio-yamux |

### 相依規則（不可違反）

```
caloud ──► caloud-api ──► caloud-auth
                     ├──► caloud-orchestrator ──► caloud-core
                     ├──► caloud-proxy ─────────► caloud-core
                     └──► caloud-core
caloud-runner（caloud-agent）──► caloud-orchestrator ──► caloud-core
caloud-analyzer ──► caloud-orchestrator ──► caloud-core
```

- `caloud-core` 不依賴任何其他 Caloud crate，也不依賴 web 框架
- `caloud-auth`、`caloud-orchestrator`、`caloud-proxy` 彼此不互相依賴
- 只有 `caloud-api` 處理 HTTP 請求／權限；只有 `caloud` 組裝與啟動
- `caloud-analyzer` 只依賴 `caloud-orchestrator`（重用平臺 compose 政策）與 `caloud-core`；由 `caloud-api` 呼叫（M5-05）
- `caloud-runner` 只依賴 `caloud-core` 與 `caloud-orchestrator`（平臺 compose 政策與環境沙箱 override，ADR 0015）；與控制面共用的協定型別（`caloud_core::agent`）與調度函式（`caloud_core::placement`）放在 core
- 新增 crate 或改變相依方向須寫 ADR

## 3. 登入流程（Sign in with CAFECA）

依 [CAFECA README 第 4 節](https://github.com/CAFECA-IO/CAFECA) 實作，不需要向 CAFECA 註冊 client ID。

1. 前端 `GET /api/auth/config` 取得錢包網址，載入 `<wallet>/sdk/cafeca-connect.js`。
2. 點擊登入 → `POST /api/auth/nonce`：產生 128-bit nonce，存入 `login_nonces`（5 分鐘）。
3. 錢包顯示 Caloud 網域，使用者以 Passkey 簽署 EIP-712 `SignIn`。
4. `POST /api/auth/login`（原封不動送出錢包回應）：
   1. `DELETE … RETURNING` 取出並作廢 nonce（一次性）
   2. 檢查 `message.domain == CALOUD_PUBLIC_ORIGIN`、nonce、`chainId`、`expiresAt`
   3. 計算 `hashTypedData({name:"CAFECA Sign-In",version:"1",chainId,verifyingContract:account}, SignIn, message)`
   4. `eth_call account.isValidSignature(hash, signature)` 必須回傳 `0x1626ba7e`
   5. 若同意 `handle`，向 `<wallet>/api/profile?q=` 查詢代稱（回應中的自稱不可信）
5. `upsert_login`：使用者主鍵 = 身分合約地址（換裝置、恢復後不變）。
6. 簽發 256-bit session token，DB 只存雜湊；cookie `HttpOnly; SameSite=Strict; Secure`（https 時）。

> 已有測試向量與 viem `hashTypedData` 交叉比對，確保 Rust 端雜湊與官方 SDK 一致。

### 第一位登入者 = super admin

```sql
INSERT INTO users (account, handle, role, created_at, last_login)
VALUES (?1, ?2, CASE WHEN (SELECT COUNT(*) FROM users) = 0 THEN 'super_admin' ELSE ?3 END, ?4, ?4)
ON CONFLICT(account) DO UPDATE SET last_login = excluded.last_login, … RETURNING *
```

SQLite 單一寫入者 + 單一陳述式 → 不會出現兩位 super admin。部署後應**立即**登入以取得管理權。
（FR-AUTH-08，M3：`CALOUD_BOOTSTRAP_ACCOUNT` 預先指定 super admin 地址，避免搶先登入的風險。）

### 角色與權限

權限矩陣的正式定義見 [07 安全規範](07-security.md#2-權限矩陣)，以下為摘要。

| 角色 | 部署 App / 托管網域 | 管理他人資源 | 管理使用者 |
| --- | --- | --- | --- |
| super_admin（唯一，不可變更） | ✓ | ✓ | ✓（含授予 admin） |
| admin | ✓ | ✓ | ✓（member / pending / disabled） |
| member | ✓（只限自己的） | | |
| pending | 只能看到「等待核准」 | | |
| disabled | 無法登入，session 立即失效 | | |

## 4. MCP 介面

```
MCP 用戶端 ──POST /mcp (Bearer cld_…)──► mcp.rs ──► service.rs ◄── REST handlers（apps/domains/users.rs）
 (Claude Desktop / Code)                    │            │ 權限、驗證、稽核
                                            ▼            ▼
                                     api_tokens 表   ComposeRunner / RouteTable / SQLite
```

- `mcp.rs` 只做協定：解析 JSON-RPC、列出工具、把參數轉給服務層、把 `ApiError` 轉成 `isError` 結果。
- 服務層函式接收 `(&AppState, &CurrentUser, 參數)`，REST 與 MCP 共用，權限邏輯只有一份。
- `CurrentUser` 由 session cookie（REST）或 API 權杖（MCP）取得，並帶有來源 `via`（`web`／`mcp:<權杖名稱>`）寫入稽核。

## 5. App（docker compose）生命週期

```
上傳 YAML ─► policy::validate ─► apps 表 (stopped) ─► spawn_deploy
                 │ 拒絕                                    │
                 ▼                                         ▼
              400 錯誤訊息                 status=deploying
                                           寫入 data/apps/<id>/compose.yml
                                           產生 caloud.override.yml
                                           docker compose -p caloud-<id12> pull / up -d --wait
                                                   │
                                     成功 running ─┴─ 失敗 failed + last_error
                                                   │
                                           RouteTable.reload()
```

- **部署只存在於執行中的程序**：`spawn_deploy` 是背景任務，`docker compose` 是它的子程序，Caloud 重新啟動（例如更新 Caloud 本體）時兩者一起結束、沒有人寫回結果。因此啟動時、載入路由之前，`service::fail_interrupted_deploys` 把留在 `deploying` 的 App 改為 `failed`，`last_error` 為「部署因 Caloud 重新啟動而中斷，請重新部署。」（FR-APP-09）。
- **部署互斥與中止**（[ADR 0036](adr/0036-deploy-lifecycle.md)）：開始部署時以條件更新取得部署權（已在 `deploying` 回 409，FR-APP-08）；執行中的部署任務登錄在控制面，停止或刪除 App 時先中止任務，`docker compose` 子程序以 `kill_on_drop` 一起結束。
- **部署總時限與輸出**（FR-APP-17）：整個部署（pull、建置、up、等待）超過 `CALOUD_APP_DEPLOY_TIMEOUT_SECS` 中止並改為 `failed`；`pull`／`up` 的 stdout 與 stderr 寫入 `data/apps/<id>/deploy.log`（每次部署覆寫），`last_error` 只取最後 20 行。
- **專案環境在控制面重新啟動後接續**（ADR 0036）：agent 的回報通道跨重新連線保留，斷線期間的部署結果在重新連線後送出；控制面啟動時對 stage 為 `health` 的環境重新開始健康檢查。
- **一個 App = 一個 compose project**，名稱 `caloud-<uuid 前 12 碼>`，彼此網路隔離（各自 default network）。
- **override** 對每個 service：
  - 加入 `caloud-edge` 網路，alias 為 `caloud-<id12>-<service>` → 代理以 `http://<alias>:<port>` 連線，**不需對主機開 port**
  - label `io.caloud.app`、`restart: unless-stopped`、預設 `mem_limit: 1g`、`pids_limit: 512`
- **安全政策**（`policy.rs`，規則以 [07 安全規範](07-security.md#3-compose-政策) 為準）拒絕：`ports`、`privileged`、`cap_add`、`devices`、`security_opt`、host namespace、bind mount、`build`、`env_file`、`container_name`、`extends`、`include`、external volume/network、`secrets/configs.file`、`volumes.driver_opts`。
- 更新 compose（`PUT /api/apps/{id}`）即重新 `up -d`，compose 自行做差異更新。
- 刪除預設保留 volume，`?purge_volumes=true` 才一併刪除資料。

## 6. 網域與路由

1. `POST /api/domains {hostname}` → 產生 `verify_token`。
2. 使用者設定 DNS：`A/AAAA` 指向主機、`TXT _caloud-challenge.<hostname> = <token>`。
3. `POST /api/domains/{hostname}/verify` → 以 DNS-over-HTTPS 查 TXT，成功則 `verified=1`。
4. `PUT /api/domains/{hostname}/bind {app_id, service, port}` → 檢查 service 存在於 compose。
5. 路由表 = `verified=1 AND app.status='running'` 的網域；任何變動後 `RouteTable::reload()`，以 `ArcSwap` 原子替換，進行中的請求不受影響。
6. 代理加上 `X-Forwarded-For/Host/Proto`；找不到路由回 404，upstream 無回應回 502（`Retry-After: 30`）。瀏覽器（`Accept` 含 `text/html`）收到 `caloud-proxy::pages` 的狀態頁（404 找不到服務、502 服務異常、503 服務暫停、503 服務遷移中），其他用戶端維持純文字；App 自己回的 502 不替換（M7-52、M7-66）。

### TLS（M4-08，[ADR 0016](adr/0016-edge-tls.md)）

- `:443`：讀 ClientHello 的 SNI → 直通網域原封轉送；`CertStore` 有憑證（完全相符或上一層 wildcard）→ rustls 終結後交給同一套 HTTP 代理（`X-Forwarded-Proto: https`）；其他關閉。
- `:80`：Caloud 的 ACME token 優先 → 有憑證的 host 回 308 轉 HTTPS → 其他照舊轉發。
- `caloud-api::certs` 背景任務：網域池（有 Cloudflare 權杖）以 DNS-01 申請 `root`＋`*.root`；已驗證、非直通、綁定運作中 App 的網域以 HTTP-01 申請。到期前 30 天續簽，失敗退避重試，結果寫入 `certificates` 與 `domains.tls_status`。
- Cloudflare 權杖以 `caloud_core::secret`（主金鑰 `CALOUD_MASTER_KEY`）加密保存，只在簽發時解開。

### 用戶托管網域（M7-04，[ADR 0038](adr/0038-user-domains.md)）

`domains` 是全站唯一的主機名稱登記處，以 `scope` 分開兩種用途：`system`（Admin 的系統服務網域，綁 App，上面 1～6）與 `user`（用戶托管網域，綁專案環境）。

```
托管網域（parent 為空，TXT 驗證） 1 ──< 主機名稱（parent = 托管網域）
主機名稱或托管網域本身 ──► 環境（env_subdomain）／服務／port
```

1. **托管**：`POST /api/my/domains` 建立托管網域並產生 `verify_token`。拒絕：公共後綴、平臺網域池與主控台網域（及其上下層）、封鎖清單、已存在的主機名稱、別人托管網域的上層或下層。
2. **驗證**：TXT `_caloud-challenge.<網域>`，機制同 FR-DOM-02；通過後其下所有主機名稱視為已驗證（路由與憑證都以托管網域的 `verified` 為準）。
3. **指向**：主機名稱指到「自己的專案 → production 或 staging 環境 → 服務 → port」。路由目標是該服務在環境網段的固定 IP（`environments.services`），經環境所在節點的通道轉發；沒有指定服務時用環境的對外服務與 port。環境搬到其他節點、藍綠切換後服務 IP 改變，都在路由重新載入時跟著更新。
4. **路由條件**：托管網域已驗證、擁有者未停用、不在封鎖清單、環境為 running／paused／sleeping（含 resuming、waking）且服務有 IP。休眠中的 staging 由自訂主機名稱的請求喚醒，閒置時間也計入。
5. **DNS 檢查**：以 DoH 查主機名稱的 A／AAAA，全部落在該環境平臺子網域解析到的位址之內才算「已指向」（`dns_ok`）。指向時、用戶按「檢查 DNS」時，以及背景任務每 5 分鐘（只查尚未指向的）各檢查一次。M7-43 的 IP 池完成後改以 IP 池的位址比對。
6. **憑證**：已指向、非直通的主機名稱以 HTTP-01 申請（FR-DOM-12），沿用 `caloud-api::certs`；未指向的不申請。
7. **每日重驗與釋出**（`service::user_domains::sweep`，每小時執行一次，每個托管網域每 24 小時查一次）：
   - TXT 失效：記下 `verify_failed_since`；連續 7 天 → `verified = 0`、停止路由、稽核 `domain_suspend`；再 30 天 → 刪除托管網域與其主機名稱、稽核 `domain_release`。期間 TXT 恢復即清除紀錄並恢復路由。
   - DoH 查詢本身失敗（網路錯誤）不算失效。
   - 新增後 7 天都沒有通過驗證的托管網域自動釋出，避免占住名稱。
8. **上限**：`domain_settings`（全站預設：每位用戶的托管網域數、每個托管網域的主機名稱數）與 `domain_limits`（個別用戶的托管網域數）；Admin 以上不受限。
9. **申請平臺子網域**（M7-51，[ADR 0043](adr/0043-platform-subdomain-claims.md)）：`POST /api/my/claims` 在用途含 `claim` 的網域池下建立一層名稱（`foo.caloud.tw`），寫成 `verified = 1`、`pool = <網域池>` 的托管網域。
   - 檢查：名稱格式、已登記的主機名稱（`domains`、`environments.hostname`）、封鎖清單、保留字（相等、`-` 分段相等，或包含 6 字元以上的保留字；Admin 以上略過）、等級配額（Admin 以上略過）。
   - 等級：`claim_tiers` 依字數範圍決定；已用數量以目前的定義重新計算，跨網域池合計。配額＝`claim_limits` 的個別設定，否則為等級的預設配額。
   - DNS 與憑證：萬用字元 DNS 已指到 Edge，名稱本身 `dns_ok` 恆為 1、`dns_records` 為空，憑證由網域池的 `*.<網域池>` 涵蓋；底下的主機名稱照常檢查 DNS（也接受名稱本身解析到的位址）並以 HTTP-01 申請。
   - 不參與 `sweep` 的 TXT 重驗與未驗證釋出；不計入 `domain_settings.max_domains`。
10. **主要網址**（M7-55，[ADR 0045](adr/0045-primary-host.md)）：`service::primary` 決定環境的主要主機名稱（指定且可用 → 最早指向且可用 → 平臺子網域；可用＝托管網域已驗證、`dns_ok`、擁有者未停用、未封鎖）。主要網址改變時（`sync`），把這個環境用戶變數值中的舊主機名稱改為新的、`vars_rev` 加 1，並記在 `environments.origin_host`；部署時注入 `CALOUD_HOST`、`CALOUD_ORIGIN`。指向、解除、刪除、DNS 結果改變、驗證、設定主要網址、部署前與背景任務都會呼叫 `sync`。

### 固定 IP 池與轉接容器（M7-43，[ADR 0037](adr/0037-ip-pool.md)、[ADR 0040](adr/0040-edge-ip-relay.md)）

```
訪客 ──► 主機任一 IP 的 :80／:443 ──► caloud-relay（host 網路）
                                         │ PROXY protocol v2：來源＝訪客，目的＝訪客連到的 IP
                                         ▼
                              caloud 本體的內部 port（只對本機發布）──► 與 :80／:443 相同的處理
```

- `caloud relay`（同一個執行檔）不讀資料庫，只做「加標頭、原封轉送」。本體只接受來自本機與容器預設閘道的標頭（`relay::trusted_sources`），同一個 Docker 網路上的其他容器不能偽造。
- `RouteTable` 多一張表：專屬 IP → 允許的主機名稱（`db::load_ip_rules`，隨 `reload` 更新）。連線的目的 IP 在表中時，Host／SNI 不在清單內就回 404（TLS 直接關閉）；不在表中的 IP 視為共用，不限制。沒有經轉接容器進來的連線沒有目的 IP，一律視為共用。
- 分配對象決定清單：系統服務 → 綁到該 App 的已驗證網域；環境 → 平臺子網域與指到它的用戶主機名稱；單一網域 → 該主機名稱。還沒分配或對象已不存在的專屬 IP 不服務任何網域。
- 增減 IP 不需要重啟：轉接容器監聽萬用位址，IP 掛上主機網卡後就收得到。
- **TCP port 轉發**（M7-44，[ADR 0041](adr/0041-ip-port-forwards.md)）：`ip_forwards` 記錄「專屬 IP 的 port → 分配對象的 service:port」。本體多一個內部 port（`CALOUD_RELAY_TCP_ADDR`）：轉接容器每 3 秒來取要監聽的位址清單（PROXY 標頭的目的位址為 `127.0.0.1:0` 表示查詢），只在 `<專屬 IP>:<port>` 上監聽並回報綁不上的位址；訪客連線進來後，本體以目的 IP 與 port 查表（`RouteTable::lookup_forward`，`db::load_ip_forwards` 隨 `reload` 更新），經節點通道（環境）或 Docker 網路別名（系統服務）原封轉送，可選擇先對服務送出 PROXY protocol v2。收回或改派時轉發表一併清除。
- **Runner 直連**（M7-45，[ADR 0042](adr/0042-runner-direct-ip.md)）：IP 的 `location` 是節點的網段群組（`nodes.segment`）時，IP 掛在環境所在的節點上。控制面送宣告式清單 `ips` 給節點（`service::ips::push_nodes`，在 agent 連線後、分配或轉發表變更後、路由重新載入時送出）；agent（`caloud-runner::ips`）在對外介面加位址，以 `CALOUD-IP-DNAT`／`CALOUD-IP-FWD` 把轉發表的 TCP／UDP port 轉進環境、`CALOUD-IP-IN` 丟棄其餘 port、`CALOUD-IP-SNAT` 處理出站，並回報 `ip_status`。與控制面失聯超過自動搬移門檻時 agent 自行移除位址與規則。有直連 IP 的環境搬移時只選同群組的節點。
- **指定節點驗證**（FR-OPS-47）與發布共用管理者及節點限制。閘道監看只輸出通過身分、就緒與共同區塊檢查的 HTTPS 來源，撤回時輸出空值，不重播請求。
- FR-OPS-48 路由重載須序列化讀取及更新，避免較舊的部署結果蓋掉新路由，請求端仍無鎖讀取。主機代理持有環境獨占權，Runner 使用主機限定的 Docker 憑證設定。見 [ADR 0064](adr/0064-signer.md)。
- **AWS EIP**（FR-OPS-46，[ADR 0063](adr/0063-aws-eip.md)）以分區獨立群組和指定節點部署。EIP 對應 ENI 私址，由 AWS 雙向轉換。兩個獨立閘道各自透過 Edge 檢查 /ready，驗證席僅私有 HTTP。
- 每個專屬 IP 另記一個**主要網域**（清單的第一個：環境的平臺子網域、單一網域本身、系統服務最早綁定的網域）。連到專屬 IP 的 TLS 連線沒有 SNI 時當作連到主要網域：直通就整條轉發，否則以主要網域的憑證終結 TLS。共用 IP 上沒有 SNI 的連線維持關閉。
- 系統服務取得專屬 IP 後，下一次部署的 override 把沒有指定位址的主機 port 改綁到該 IP（每個 IP 各一筆），並注入 `CALOUD_BIND_IP`／`CALOUD_BIND_IPS` 給 host 網路的服務。部署成功後把套用的位址寫入 `apps.bind_ips`；與目前的分配不同時，後台標示「重新部署後生效」。分配與收回不會自動重新部署。
- 環境取得專屬 IP、IP 檢查通過、而且平臺子網域所屬的網域池有 Cloudflare 權杖時，`service::ips` 建立 `<子網域>.<池>` 的 A／AAAA 記錄（不經代理），收回或改派時先刪除記錄再變更分配。狀態在 `ip_assignments.dns_status`。

### Runner 離線自動搬移（M7-46，[ADR 0039](adr/0039-auto-failover.md)）

`service::failover::sweep`（每 30 秒）：

1. 讀 `failover_settings`；關閉時不做事。
2. **大量離線保護**：離線的平臺節點超過平臺節點總數的一半 → 寫入 `paused_reason`、稽核 `failover_pause`，本輪不搬移；恢復後清除。
3. 取「離線、開關為開、距最後心跳 ≥ 60 秒＋搬移門檻」的平臺節點（`owner` 為空）上，`running` 的專案 production 環境。
4. 同一環境 30 分鐘內處理過（`failover_at`）就跳過。
5. 依專案的搬移方式（`projects.failover`；NULL 時沒有 volume 為 `auto`、有 volume 為 `restore`）：
   - `auto`：以執行中的 commit 與當時的設定呼叫 `deploy::start_target`（觸發為 `failover`）。原節點離線，所以走 ADR 0035 的重建：子網域不變、改排到其他節點、先停後啟。成功後標記 `moving = 1`，寫入 `failover_at`、`failover_from`、`failover_note`。
   - `manual`，以及 `restore`（還原式搬移是 M7-47）：不搬移，只寫 `failover_note` 與稽核 `env_failover_skip`。
   - 排不進去或其他錯誤：寫 `failover_note`、稽核 `env_failover_wait`，5 分鐘後重試。
6. **搬移中的路由**：`moving = 1` 且 `deploying` 的環境保留路由並標示 `moving`，Edge 回 503 與 `Retry-After: 15`：瀏覽器看到「服務遷移中」狀態頁（每 15 秒自動重新整理），其他用戶端為純文字「服務搬移中」（平臺子網域與用戶主機名稱都一樣）。`environments.moving_progress`（JSON：`stage` 0 停止舊主機／1 同步資料／2 在新主機啟動、`percent`、預計完成時間 `eta_at`）有值時狀態頁顯示進度條、三個步驟與剩餘分鐘數，由帶資料遷移（ADR 0049）寫入；自動搬移沒有估計時間，只顯示「通常在幾分鐘內完成」（FR-OPS-24，M7-66）。部署結束（成功或失敗）時清除 `moving` 與 `moving_progress`。
7. **隔離原節點**：agent 註冊時，`ack` 帶這個節點在 `environments` 表中的全部環境 ID。agent 停止清單以外的環境（有驗證標記的除外），在環境目錄留下 `fenced` 標記（內容為時間），並以 `orphans` 回報；控制面存入 `node_orphans`。之後同一個環境再被派到這個節點時，部署會移除標記。超過 7 天的殘留由 agent 每小時清除。

## 7. 資料模型

定義於 `crates/caloud-core/migrations/`，migration 只能新增、不可修改已發布的檔案。

| 資料表 | 主鍵 | 說明 | 需求 |
| --- | --- | --- | --- |
| `users` | `account`（小寫 0x 地址） | 角色、代稱、登入時間 | FR-AUTH-03/04、FR-USER-* |
| `sessions` | `token_hash` | session token 雜湊、到期時間 | FR-AUTH-05/06 |
| `login_nonces` | `nonce` | 一次性登入 nonce | FR-AUTH-02 |
| `login_relays` | `id`、`nonce`、`secret_hash`、`link`、`response`、`expires_at` | 跨裝置 QR 登入：綁定發起的瀏覽器，暫存錢包回傳的結果（10 分鐘，ADR 0030） | FR-AUTH-09 |
| `apps` | `id`（UUID） | compose 原文、狀態、最後錯誤；來源（上傳／Git：網址、ref、目錄、檔名）、環境變數、指定 service、特權；`bind_ips`：最近一次成功部署套用的專屬 IP（ADR 0037 §5） | FR-APP-*、FR-OPS-17 |
| `domains` | `hostname` | 驗證 token、是否已驗證、綁定的 app/service/port、轉發目標主機、TLS 模式（一般／直通）與直通 port、TLS 狀態；用途 `scope`（system／user）；用戶網域另有所屬托管網域 `parent`、指向的專案與環境（`project`、`env_subdomain`，刪除時設為 NULL）、TXT 失效起始時間與上次檢查時間、DNS 是否已指向與檢查時間（ADR 0038）；指到目前環境的時間 `bound_at`（ADR 0045）；申請的平臺子網域另記來源網域池 `pool`（ADR 0043） | FR-DOM-* |
| `ip_addresses` | `address` | 固定 IP：所在位置（`edge` 或網段群組）、實際綁定位址（一對一 NAT 時）、用途（shared／dedicated）、狀態（pending／ready／unreachable）、直連 IP 由節點回報的錯誤 `error`、備註、檢查時間（ADR 0037、ADR 0042） | FR-OPS-16 |
| `ip_assignments` | `address` | 專屬 IP 的分配：對象種類（app／environment／domain）與對象、分配者與時間；一個 IP 一個對象；`egress`：直連 IP 是否也作為環境的出站 IP（ADR 0042）；Cloudflare 記錄的狀態 `dns_status`（none／pending／ok／error）與 `dns_error` | FR-OPS-17 |
| `ip_forwards` | `address`＋`port` | 專屬 IP 的 port 轉發：協定（tcp／udp，udp 只限直連 IP）、對象的 service 與 port、是否對服務送出 PROXY protocol；每個 IP 最多 32 筆；隨 IP 刪除、收回或改派而清除（ADR 0041） | FR-OPS-18 |
| `failover_settings` | `id`（固定 1） | 自動搬移：是否啟用、門檻秒數（預設 300）、暫停原因（ADR 0039） | FR-OPS-20、FR-OPS-21 |
| `node_orphans` | `(node, env)` | 節點重新連線時被停下的殘留環境與停止時間；節點刪除時一併刪除 | FR-OPS-21 |
| `domain_settings` | `id`（固定 1） | 用戶托管網域的全站上限：每位用戶的托管網域數（預設 5）、每個托管網域的主機名稱數（預設 20） | FR-DOM-13 |
| `domain_limits` | `account` | 個別用戶的托管網域數上限（覆蓋全站預設） | FR-DOM-13 |
| `claim_tiers` | 自增 `id` | 平臺子網域的等級：名稱、最少與最多字數（1–63，不可重疊）、預設配額（ADR 0043） | FR-DOM-17 |
| `claim_limits` | `(account, tier)` | 個別用戶在某等級的配額（覆蓋預設）；等級或用戶刪除時一併刪除 | FR-DOM-17 |
| `audit_log` | 自增 `id` | 操作者、動作、對象、細節、時間 | FR-AUD-01 |
| `api_tokens` | `id`（UUID） | 擁有者、名稱、token 雜湊、前綴、範圍（`scopes`，以空白分隔；NULL＝範圍功能之前建立，視為全部範圍）、建立／到期／最後使用時間 | FR-MCP-02、FR-MCP-03、FR-MCP-09 |
| `oauth_clients` | `client_id`（CIMD 網址） | OAuth 用戶端快取（[ADR 0046](adr/0046-mcp-oauth.md)）：名稱、`redirect_uris`、文件抓取時間、最後使用時間 | FR-MCP-14 |
| `oauth_codes` | 授權碼雜湊 | 用戶端、使用者、`redirect_uri`、`code_challenge`、範圍、`resource`、表單 CSRF 雜湊（唯一，同一份表單只能送出一次）、到期（10 分鐘）、已使用、換發出的授權 | FR-MCP-14 |
| `oauth_grants` | `id`（UUID） | 使用者 × 用戶端的授權：範圍、建立／最後使用／撤銷時間、撤銷原因 | FR-MCP-14、FR-MCP-15 |
| `oauth_tokens` | token 雜湊 | 授權、類型（`access`／`refresh`）、到期、作廢時間（refresh 輪替與重放偵測） | FR-MCP-14 |
| `domain_pools` | `root` | 根網域、用途（production／staging／verify／system／claim，claim＝開放用戶申請子網域，ADR 0043）、Cloudflare zone 與 zone id、權杖密文與提示、ID 長度 | FR-OPS-03、FR-OPS-14 |
| `certificates` | `name` | 憑證：類型（dns01／http01）、名稱清單、狀態（pending／issued／failed）、到期、錯誤、下次重試 | FR-OPS-10、FR-DOM-05 |
| `reserved_names` | `name` | 子網域保留字 | FR-OPS-03、FR-ENV-07 |
| `blocked_hosts` | `hostname` | 封鎖的主機名稱、理由、操作者 | FR-OPS-03 |
| `nodes` | `id`（UUID） | 名稱、擁有者（空值＝平臺節點）、偵測規格、可配置量、已配置量、狀態（active／draining／offline）、節點權杖雜湊、最後心跳；自動搬移開關 `failover`（ADR 0039）；網段群組 `segment`（ADR 0042） | FR-OPS-04、FR-OPS-06、FR-OPS-19 |
| `node_join_tokens` | `token_hash` | 一次性加入權杖、擁有者、到期、使用時間 | FR-OPS-04 |
| `projects` | `id`（UUID） | 平臺專案：擁有者、名稱、儲存庫網址、ref、預設分支、根目錄、狀態（analyzing／needs_review／confirmed／error）、錯誤、已確認的解析、GitHub 安裝與儲存庫全名（私有儲存庫）、記憶體與 CPU 合計上限（NULL＝每個服務 1 GB、1 核，ADR 0025）、部署策略（auto／recreate，ADR 0031）；節點離線時的搬移方式 `failover`（auto／restore／manual，NULL＝依有無 volume，ADR 0039） | FR-GH-01、FR-GH-04、FR-AN-06、FR-AN-10 |
| `github_app` | `id`（固定 1） | GitHub App：App ID、slug、Client ID；client secret、私鑰、webhook secret 的密文與提示 | FR-GH-05 |
| `github_installations` | `id`（GitHub installation id） | 擁有者（Caloud 帳號）、GitHub 帳號名稱與類型、是否暫停 | FR-GH-01 |
| `github_installation_members` | `(installation, account)` | 安裝的成員：GitHub 帳號、可匯入的儲存庫（JSON；NULL＝安裝內全部）、連結時間（ADR 0027） | FR-GH-01 |
| `github_deliveries` | `delivery_id` | webhook 去重：事件類型、收到時間（保留 7 天） | FR-GH-02 |
| `analyses` | `id`（UUID） | 專案、ref、commit、解析結果（`caloud_analyzer::Analysis` JSON）、用戶編輯的 compose、對外服務、已確認的低信心項目、確認者與時間、確認方式（user／auto，ADR 0024） | FR-AN-03、FR-AN-04、FR-AN-10 |
| `environments` | `subdomain` | 環境：所屬專案、本次部署的目標 commit 與階段（fetch／build／release／start／health／done）、執行中的 commit 與上線時間（健康檢查通過才更新，ADR 0023）、主機名稱、用途（production／staging／verify）、所在節點、節點內網段索引、compose、對外服務與 port、狀態（deploying／running／failed／destroying；專案環境另有 paused／resuming，ADR 0026；staging 另有 sleeping／waking 與最後請求時間 `last_request_at`，ADR 0032）、錯誤、服務 IP、建立者；自動搬移紀錄 `failover_at`、`failover_from`、`failover_note` 與搬移中標記 `moving`（ADR 0039）及遷移進度 `moving_progress`（ADR 0049）；用戶指定的主要主機名稱 `primary_host` 與上次改寫變數所用的 `origin_host`（ADR 0045）；GPU 服務分到的卡 `gpus`（JSON `[{service, index, memory_mb}]`，ADR 0047） | FR-OPS-13 |
| `env_migrations` | `id` | 帶資料遷移（[ADR 0049](adr/0049-stateful-migration.md)）：環境、專案、來源與目標節點、階段（prepare／presync／freeze／sync／verify／start／done）、狀態（running／done／failed／canceled）、是否直傳與預同步、volume 與映像清單（JSON）、位元組數與進度、凍結前的環境欄位 `snapshot`（回退用）、說明、錯誤、建立者與時間 | FR-OPS-23 |
| `app_handovers` | `id` | 系統服務的 volume 交給專案（[ADR 0054](adr/0054-app-volume-handover.md)）：系統服務、專案、環境、接收的節點、volume 對應與大小（JSON）、階段（prepare／transfer／verify／clear／done）、狀態、進度、失敗後尚未清空的目標 volume（JSON）、錯誤、操作者、時間 |
| `deployments` | `id`（UUID） | 部署紀錄：專案、環境、commit、使用的解析（回滾依據，ADR 0024）、觸發（manual／forced／push）、狀態（in_progress／success／failure）、失敗階段、錯誤、GitHub deployment ID、建立者、開始與結束時間（ADR 0023）、策略（blue_green／recreate）與改用先停後啟的原因（ADR 0031） | FR-ENV-14、FR-ENV-15、FR-GH-06 |
| `deploy_logs` | 自增 `id` | 部署 log：環境、階段、內容、時間；每個環境保留最近 2000 行（ADR 0018） | FR-ENV-12 |
| `project_vars` | `(project, env, name)` | 秘密變數：值以主金鑰加密、提示（末 4 碼）、是否平臺產生（`CALOUD_DB_PASSWORD` 與 compose 引用的 `CALOUD_GEN_*`，ADR 0044）、更新者與時間；`projects.vars_rev` 每次變更加 1，`environments.vars_rev` 記錄部署時的版本（ADR 0019） | FR-ENV-05、FR-APP-11 |
| `project_var_ignores` | `(project, name)` | 用戶標為「不需要」的變數、標記者與時間（ADR 0024） | FR-AN-12 |
| `verifications` | `id`（UUID） | 驗證執行（另含 GitHub check run ID、PR 編號、建置秒數，ADR 0021）：專案、commit、分支、觸發（push／manual／deploy）、狀態（queued／running／passed／failed／canceled／error）、目前階段、各階段狀態、驗證環境與節點、驗證後部署、設定指紋、未自動部署的原因、各階段起訖時間（ADR 0024）、保留到期、問題計數、時間（ADR 0020） | FR-CI-01～05、FR-RPT-01 |
| `verification_issues` | 自增 `id` | 問題：驗證、指紋、等級、階段、規則、標題、說明、檔案與行號、程式碼片段（ADR 0028）；同一執行內指紋唯一 | FR-RPT-01、FR-RPT-02 |
| `project_keys` | `id`（UUID） | 專案唯讀金鑰（ADR 0028）：專案、名稱、keccak256 雜湊、前 12 字元、建立者、建立／到期／最後使用時間 | FR-MCP-13 |
| `verification_logs` | 自增 `id` | 驗證 log：驗證、階段、內容、時間；每次執行保留最新 2000 行，依自增 id 讀取 | FR-CI-02 |
| `project_samples`、`release_output` | 專案與時間、部署與行號 | Edge 收集 HTTP 直方圖，控制面循既有通道取得 Docker 快照並定期探測。SQLite 保存趨勢、事件及已遮蔽部署輸出（ADR 0056） | FR-OPS-39 |
| `project_recovery` | 逐正式服務 | 授權、最近處置與復檢狀態，依 [ADR 0058](adr/0058-service-health.md) 由監控程序判斷及 Runner 再驗。 | FR-OPS-40 |
| `build_settings` | `id`（固定 1） | 建置資源：CPU、記憶體（MB）、每位用戶每月建置分鐘（0＝不限）（ADR 0021） | FR-CI-06 |
| `build_usage` | 自增 `id` | 建置用量：帳號（專案擁有者）、專案、類型（verify／deploy）、來源 ID、秒數、時間 | FR-CI-06 |
| `github_pr_comments` | `(project, pr)` | PR 留言 ID（每個 PR 一則，之後更新） | FR-GH-03 |
| `migrations`（M7） | `id`（UUID） | 專案、自訂網域、狀態（盤點／演練／凍結／已切換／已回退）、遷移權杖雜湊、快照位置、時間線 | FR-MIG-01～10 |
| `migration_checks`（M7） | 自增 `id` | 遷移、類型（資料表／檔案／帳號／驗收清單）、對象、來源值、目標值、結果、簽核者 | FR-MIG-06、FR-MIG-07 |

```
users 1 ──< sessions
users 1 ──< api_tokens
users 1 ──< oauth_grants 1 ──< oauth_tokens（ON DELETE CASCADE）
oauth_clients 1 ──< oauth_grants
users 1 ──< apps 1 ──< domains (app_id, ON DELETE SET NULL)
users 1 ──< domains
domains（托管網域）1 ──< domains（主機名稱，parent，ON DELETE CASCADE）
projects／environments 1 ──< domains（project、env_subdomain，ON DELETE SET NULL）
users 1 ──< nodes（owner，自有設備）
users 1 ──< projects 1 ──< analyses（ON DELETE CASCADE）
nodes 1 ──< environments（node, subnet_index 唯一，另排除 AgentHub 中該節點的 Docker 占用快照，ADR 0055）
```

### 狀態機：App.status

```
          create(deploy=false)
  (new) ───────────────────────► stopped ◄──────── stop
    │                               │ deploy           ▲
    │ create(deploy=true)           ▼                  │
    └──────────────────────────► deploying ──成功──► running
                                    │                  │ deploy / update
                                    └──失敗──► failed ──┘ (可再 deploy)
```

`deploying` 期間 Caloud 重新啟動視為失敗：啟動時改為 `failed`（FR-APP-09）；超過部署總時限也改為 `failed`（FR-APP-17）；`deploying` 時再部署或更新回 409，停止會中止部署（FR-APP-08）。

### 狀態機：Domain

```
created(verified=0) ──verify 成功──► verified(verified=1) ──bind──► bound（進入路由表，若 App running）
                                                       ◄─unbind──
```

用戶托管網域（`scope = user`，ADR 0038）：

```
托管網域：pending ──verify──► verified ──TXT 失效 7 天──► suspended ──再 30 天──► 釋出（刪除）
              │ 7 天未驗證                    ◄──TXT 恢復或重新驗證──┘
              └──► 釋出
主機名稱：未指向 ──指到環境──► 等待 DNS ──DNS 已指向──► 轉發中（憑證申請中 → 已簽發）
              ◄──解除指向、環境或專案刪除──
```

## 8. API

完整規格見 [06 API 規格](06-api-spec.md)（MCP 見 §5）。所有端點掛在 `caloud-api::router`，回應皆為 JSON（log 端點為 text/plain）。

## 9. 部署拓樸

```
Internet ──:80/:443──► [caloud 容器] ──docker.sock──► Docker Engine（主機）
                          │  data volume: /data (caloud.db, apps/, certs/)
                          └── caloud-edge 網路 ──► caloud-<id>-<svc> 容器們
管理者 ──► https://<CALOUD_PUBLIC_ORIGIN>（M1 為 :8080；M2-03 起經 Edge 的 :443，ADR 0017）
```

- Caloud 本體以 `deploy/docker-compose.yml` 部署；它是唯一允許使用 `ports` 與 docker.sock 的 compose 專案（不經 Caloud 管理）。
- 資料目錄：`/data/caloud.db`、`/data/apps/<app_id>/{compose.yml,caloud.override.yml}`、`/data/certs/<staging|production>/<名稱>/{cert.pem,key.pem}`、`/data/acme/<staging|production>/account.json`（M4-08）。
- `.env`（不進版控）：M4-08 起需要 `CALOUD_MASTER_KEY`（`openssl rand -base64 32`）、`CALOUD_ACME_EMAIL`，可選 `CALOUD_ACME_STAGING=true`。

### 平臺拓樸（M4 起，[ADR 0010](adr/0010-platform.md)）

```
用戶／AI／GitHub ──► Edge（*.caloud.tw、自訂網域、caloud.cafeca.io）
                       ├──► 控制面（API、MCP、調度、解析、SQLite、物件儲存）
                       └──► Runner 節點 × N（平臺主機＋用戶自有設備）
Runner 的 caloud-agent ──WebSocket（主動連出）──► 控制面 /agent/v1/connect
舊主機的 caloud-agent --migrate ──（主動連出，一次性）──► 控制面（快照、雜湊、最後同步，ADR 0013）
```

Runner 主機以 `scripts/runner-setup.sh install` 準備：安裝 gVisor、在 daemon.json 註冊 `runsc`、建立 `CALOUD-ENV-*` 防火牆 chain 與開機還原服務、建立 `caloud-build` 建置網路並拉取 BuildKit 與 osv-scanner 映像（ADR 0020）、安裝 `caloud-agent.service`（ADR 0018；`install --agent <執行檔> --server <控制面網址> --join <加入權杖>`，agent 執行檔可由 Caloud 映像的 `/usr/local/bin/caloud-agent` 取出）；`uninstall` 完整移除（[ADR 0015](adr/0015-runner-sandbox.md)）。環境容器以 gVisor 執行，每個環境一個 `cld<索引>` bridge 與固定網段，Edge 經通道連到對外服務的固定 IP。

| 網域 | 用途 |
| --- | --- |
| `*.caloud.tw` | 用戶環境（8／12／16 字元子網域） |
| `caloud.cafeca.io` | 主控台、API、MCP、webhook、Agent 連線 |
| 其他 `*.cafeca.io` | 系統服務，只供系統管理者 |

## 10. 架構決策

重大決策記錄於 [adr/](adr/)：

| ADR | 決策 |
| --- | --- |
| [0001](adr/0001-compose-cli.md) | 以 `docker compose` CLI 執行部署，而非直接呼叫 Docker API |
| [0002](adr/0002-builtin-proxy.md) | 內建 Rust 反向代理，不使用 Caddy／Traefik |
| [0003](adr/0003-sqlite.md) | 使用 SQLite 作為唯一資料庫 |
| [0004](adr/0004-first-login-super-admin.md) | 以單一 SQL 陳述式決定第一位 super admin |
| [0005](adr/0005-no-build-frontend.md) | 前端無建置步驟、編譯時內嵌（單一 HTML 部分已由 0006 取代） |
| [0006](adr/0006-design-system-files.md) | Design System 拆為 `web/ds/` 多檔，經 `/assets/` 提供 |
| [0007](adr/0007-ui-style-proposals.md) | 介面風格採用「企業儀表板」 |
| [0008](adr/0008-mcp-interface.md) | MCP 介面採 Streamable HTTP 與個人 API 權杖 |
| [0009](adr/0009-system-apps.md) | Git 來源的特權 App 與 443 TLS 直通 |
| [0010](adr/0010-platform.md) | 平臺化、網域分工（caloud.tw／cafeca.io）、SQLite 暫留 |
| [0011](adr/0011-runner-websocket.md) | Runner 以 WebSocket 主動連入，之後以 yamux 多工反向通道 |
| [0012](adr/0012-runner-crate.md) | 新增 `caloud-runner` crate 與 `caloud-agent` 執行檔 |
| [0013](adr/0013-service-migration.md) | 既有服務遷移：寫入凍結、agent 遷移模式、DNS-01 委派、hosts 預覽驗收 |
| [0014](adr/0014-analyzer-crate.md) | 新增 `caloud-analyzer` crate；範本以 `dockerfile_inline` 帶入；附加服務 compose 與範本合併 |
| [0015](adr/0015-runner-sandbox.md) | Runner 環境沙箱：gVisor、固定網段＋extra_hosts 名稱解析、`cld+` 防火牆、自我檢查 |
| [0016](adr/0016-edge-tls.md) | Edge TLS 終結：`:443` SNI 分流、wildcard（DNS-01）與已驗證網域（HTTP-01）憑證、主金鑰加密 Cloudflare 權杖 |
| [0017](adr/0017-github-app-public-console.md) | GitHub App：安裝時確認安裝者、installation token 只在記憶體、webhook 驗簽；主控台經 Edge 對外與基本防護 |
| [0018](adr/0018-minimal-deploy.md) | 最小部署流程：確認後建置（每次建置一個 gVisor BuildKit 臨時容器）、啟動、健康檢查、production 網址 |
| [0057](adr/0057-verified-images.md) | 控制面授權與 Runner 本地驗證映像快取，跨節點缺件重建。 |
| [0020](adr/0020-verification.md) | 驗證流程：agent 執行十個階段並逐步回報、gVisor 測試與掃描沙箱、問題分級與指紋、與前次比較、驗證通過才部署 |
| [0021](adr/0021-checks-quota-release.md) | GitHub Checks 與 PR 留言、建置資源與建置分鐘、發布前任務（驗證與部署） |
| [0019](adr/0019-project-vars.md) | 秘密變數：依環境加密保存、只寫不讀；部署時以行程環境變數注入建置的服務；平臺產生資料庫密碼 |

### FR-CI-10 首次部署與驗證

沿用 Analysis JSON。新增 verify_revision，舊資料預設為 0，重新解析升至 1。驗證指紋納入版本及完整 VerifyPlan。

### FR-CI-11 首次發布

驗證與正式發布均使用 ADR 0060 的一次性任務，沿用既有隔離和快取權限。

### GPU 監控（FR-OPS-39、FR-ENV-21）

沿用 STATS 通道與 project_samples 的 JSON 欄位。Runner 單次取得分配卡的忙碌率、整卡顯存用量及實體容量。控制面依環境的 GPU 分配清單重新過濾並逐卡加總專案預留。監控讀取沿用現有快照與有效期限，觀測值不修改排程或觸發重啟。

### GPU 驗證交接（FR-CI-04、FR-ENV-21）

每個專案依序處理 GPU 驗證的啟動。相同分支、提交、解析、設定與失敗保留選項的進行中工作可合併，要求部署時只沿用已設定通過後部署的工作。取消後以 Runner 清理完成移除驗證環境為釋放依據。等待期間不占用資料庫交易，最長 20 秒，逾時回 409 並保留原配置以免超配。不同專案仍受既有調度限制。

### 驗證映像留存（FR-CI-09，2026-12-26）

Runner 銷毀、回收及版本整理只解除符合環境命名規則的完整 repository:tag，禁止用映像 ID 強制刪除。驗證索引的標籤由既有期限機制管理。部署未命中時區分授權、索引、輸入與本機映像問題，回退建置。獨立子目錄採固定摘要基底時可沿用同專案已核准的相同輸入，仍須驗證標記後的 ID。

### FR-CI-12 快取與估時

Runner 分離根與子目錄 BuildKit 快取。驗證與正式部署沿用授權及內容 ID，命中與失效分流。 見 [ADR 0061](adr/0061-cache-lifecycle.md)。

FR-CI-12：0039 在 deployments.image_route 持久化建置路徑（0 未知、1 晉升、2 含重建），由 release_output 新增時更新，避免 500 行輪替遺失訊號。既有資料從保留輸出回填。僅供估時。

### 獨立 GPU 節點交接

FR-ENV-10：Runner 宣告 gpu_singleton 能力。只在已存在相同單例且入口為建置服務時使用雙槽，先啟動與探測新入口，再停止舊節點、啟動新節點。失敗清除候選再重啟舊節點。舊 Runner 維持原策略。

## TPM 封存（FR-OPS-41）

控制面使用節點能力篩選。Runner 重查正式環境授權，以獨立 runsc-tpm 執行單一服務。主機透過 systemd-creds TPM2 後端處理秘密。

FR-OPS-49 簽署席使用獨立主機的單一見證資料庫。容器只連原 Unix 通訊端。TPM 代理以每個環境專屬的雙向 TLS 身分連線，簽署意圖與檢查點均須先由見證機同步提交。控制面、Runner 與卷均不能初始化或重設見證。見 [ADR 0066](adr/0066-signing-witness.md)。

見證的 SQLite 資料庫獨立於控制面。三張表在同一交易中核對與更新。

| 資料表 | 唯一性與保留原則 |
|---|---|
| `seats` | 環境、用戶端憑證指紋、公鑰、身分摘要各自唯一。鏈號、席號、世代組合唯一。永久保留退役證據及最後確認的序號與摘要。 |
| `intents` | 每個環境、期別、輪次或高度、訊息類別只保留一種簽署內容的摘要。 |
| `approvals` | 每個存活環境只能核准一個換席提案，綁定舊期、退役證據及新公鑰。新席首次簽署的期別須晚於三席核准的舊期。 |

FR-OPS-42 由共用 Compose 政策檢查 TPM 發布輸入。Runner 銷毀舊草稿時從單一服務和靜態卷宣告建立僅供 down 的設定，套用平台網路覆寫。確認專案卷與網路移除後才清理工作目錄。主機授權檔仍由管理員獨立撤銷及管理。

FR-OPS-06、FR-OPS-28 節點狀態 active 與控制面通道就緒均成立時才可派工。更新結果與同一批次尚未派送工作的取消在同一筆交易完成。

FR-OPS-28　更新單元在 Runner 主程序重啟前建立限時轉送程序，Edge 透過同一 TunnelRegistry 依世代交接 CONNECT，管理操作只走主通道。見 [ADR 0065](adr/0065-upgrade-bridge.md)。

## 異地備份與相依交接（FR-ENV-06、FR-ENV-26）

[ADR 0067](adr/0067-volume-recovery.md) 由 caloud-api 的 service 層持有作業、加密索引與 S3 存取權。caloud 主程序驅動排程與逾時清理。caloud-core 共用訊息，caloud-runner 經既有傳輸通道呼叫受限的檔案工作容器，後者無法取得儲存憑證或 Docker socket。caloud-orchestrator 共用 Compose 相依分析與槽位規則。

FR-ENV-06　平台已知的服務清單和部署指紋與復原點分開保存。復原點重驗只讀取遠端物件，不要求現行服務繼續提供相同的卷。階段轉換、Agent 更新、同節點作業和部署使用 SQLite 條件更新互斥。等待傳輸和已接通的驗證都可由控制面取消。

### 首次備份與入口重連（FR-ENV-06、FR-DOM-04）

[ADR 0068](adr/0068-backup-admission.md) 描述控制面啟動時讀取的授權。容量預檢重用既有作業排他條件與單次通道，只傳回容量總計。備份資料平面維持 ADR 0067 的分塊加密與隔離還原。代理只在啟動期間、尚未送出任何請求時等待通道註冊。

[ADR 0072](adr/0072-admin-preflight.md) 增加平台管理員確認單次量測的途徑。只在未配置外部政策時受理，將本次成功部署識別、來源指紋與管理員寫入原量測工作，不修改全域設定。工作者於量測前後重新核對管理權、擁有者、正式環境、部署來源與政策，沿用資源互斥、逾時和狀態查詢。

### FR-ENV-06 控制面工作負載

依 [ADR 0069](adr/0069-backup-sts.md)，控制面以唯讀檔取得身分設定。每份儲存連線獨立管理三個限時工作階段，簽署端位於 `caloud-api`。代理與工作容器不接收任何 STS 資料。資料面沿用 ADR 0067。


### 活躍鏈跨卷檢查點

FR-ENV-06 的 CAFECA 來源需在只讀視窗內同時完成站台與鏈的檢查。見 [ADR 0070](adr/0070-live-borg-cut.md)。操作全由既有工作與 Agent 完成。

### FR-ENV-26 入口與卷交接

[ADR 0071](adr/0071-single-writer.md) 讓代理以入口實體計算在途請求。控制面授予單一部署排空確認，Runner 排他交接具名卷並確認回復。原路由保留至新槽通過檢查，代理只等待尚未轉送的請求。

## 跨站簽署見證（FR-OPS-50）

[ADR 0073](adr/0073-witness-ha.md) 的服務端由兩個站點共用三區強一致事件日誌及一個條件更新的末端。控制面、簽署主機與工作容器都無權直接存取。見證重啟只從外部權威重建一次性投影。單機模式與高可用模式禁止混用。

## 固定 TPM 驗證額度（FR-OPS-51）

排程沿用 `placement` 和 `service::environments`。environments 加入固定 TPM 配置標記。以 SQLite 在異動的同一交易重新計算常駐、驗證、備份與回收中資源，並對 CPU 與記憶體分別保留最大的單一固定驗證副本。已配置的固定驗證可占用該預留，閒置餘裕不可被其他工作吃掉。節點現有 assigned 統計仍只計實際配置。

同機換版暫存舊槽的 CPU 與記憶體額度。比對新版總量與「舊槽加上同時啟動的建置服務」取較大值。先停後啟和單一寫入者只取新舊較大值。先停後啟及單一寫入者由健康交接或核實回復結束保留。平行藍綠以 `environments.slot_cleanup` 記錄清理中的部署 ID，與路由確認的 `switch_id` 分開。啟動成功後仍須計入舊槽及平行配置，失敗也必須等候原節點確認沒有候選容器。成功清理才釋出舊額度，失敗回復後只去除平行部分。未確認時不允許再部署覆蓋、同一環境搬移或備份。固定席的驗證預留不得拿來換版。備份、一般部署和放置查詢共用 SQLite 可用量，備份應先排除容量不足的節點再限制候選筆數。

一般租戶原機擴容須與選點共用 `placement_capacity`，扣足同機的驗證預留與即時占用。本次部署只扣回自身既有配置，合格的一般環境仍可走既有帶資料搬移。指定 TPM 及連續發布的既有限制不變。

FR-OPS-51 升級相容。0048 遷移只將已有平行配置且切換未結束的舊工作標示為 `slot_legacy`，新工作不設此標記。舊工作只有確定在取得原始碼、建置或發布前步驟失敗才可略過候選回收，進入啟動或階段不明就繼續保留。單一寫入者不得覆蓋任何未結的切換。新工作等待回收時禁止升級。舊工作成功發布滿一分鐘且沒有進行中的部署，才允許升級沒有回執功能的 Runner 以查核實況，直到核對成功仍保留額度。正式升級前應先排空換版工作。查核無法確認時維持容量佔用，逐項核對入口、兩槽、原機狀態及卷，不得藉清除欄位或重新排程規避保護。

### FR-ENV-06 備份工作負載公開資料

依 [ADR 0075](adr/0075-backup-identity.md)，部署主機管理身分私鑰，將公開 JWK 與短期權杖分開提供給控制面。控制面只在啟動時讀取公開 JWK，在記憶體建立兩份固定 JSON。只有換發 STS 工作階段時才需再讀取權杖。AWS 從原控制面的 HTTPS 入口取得驗章資料。專案、Runner、登入與 MCP OAuth 不參與簽發。

### FR-ENV-06 大容量擷取

[ADR 0074](adr/0074-borg-backup-capacity.md) 以 caloud-core 的容量定義連接控制面政策、佇列資源與 Agent 限制。量測只列舉，沒有建立封存的權限。SQLite 遷移 0049 保留既有預約，新增工作容量、記憶體預算及大容量工作者檢查。
