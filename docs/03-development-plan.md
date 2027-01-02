# 03 開發計劃

> 版本 0.1 · 狀態：Accepted · 相關：[01 需求](01-requirements.md)、[08 開發規範](08-coding-standards.md)

## 1. 里程碑

| 里程碑 | 目標 | 出場條件 |
| --- | --- | --- |
| **M1 骨架** | 端到端走通：登入 → 上傳 compose → 綁定網域 → HTTP 轉發 | M1 的 P0 需求全部完成並通過驗收；可在測試主機以 HTTP 示範 |
| **M2 可上線** | HTTPS、穩定性、安全強化 | M2 的 P0 完成；在正式網域以 HTTPS 運行 7 天無重大事件 |
| **M3 營運** | 日常營運所需功能 | M3 的 P0／P1 完成 |
| **M4 平臺基礎** | 控制面＋Runner 節點、`*.caloud.tw` 子網域與 wildcard 憑證、後台網域資源（[ADR 0010](adr/0010-platform.md)） | 維運者可經 API 在 Runner 開出 8／12／16 字元環境，環境之間網路不通 |
| **M5 GitHub 與解析** | GitHub App、服務自動解析、匯入流程 | 用 10 個真實儲存庫匯入，8 個以上不需修改就能啟動 |
| **M6 驗證與報告** | 自動驗證、分級報告、GitHub Checks | 連續 100 次驗證無殘留資源；故意放入的錯誤都被正確分級 |
| **M7 環境、網域、遷移與 MCP** | staging／production、回滾、秘密、發布前任務、worker 與排程、自訂網域、自有設備、既有服務遷移、範圍化 MCP | Claude Code 只用 MCP 把一個壞掉的專案修到驗證通過並部署 staging；iSunFA 由舊主機遷入，帳號與資料比對全數通過 |
| **M8 訂閱與上線** | 方案、計量、配額、後台畫面、備份 | 第一批外部用戶可自助訂閱並上線 |
| **M9 集中管理與安全強化** | 控制層 crate、儲存層、容器執行模組、背景工作表、對帳、資料庫備份（[ADR 0052](adr/0052-centralize-and-harden.md)） | `caloud-api` 不含 SQL 與 docker 指令；CI 的儲存層與執行模組檢查白名單為空；權限矩陣測試與每日真實環境測試通過 |

## 2. 工作項目

狀態：✅ 完成 · 🚧 進行中 · ⬜ 未開始。每個項目引用 [01 需求](01-requirements.md) 編號；新增項目前需先有需求編號。

### M1 骨架

| # | 工作項目 | 需求 | 狀態 |
| --- | --- | --- | --- |
| M1-01 | Workspace、設定載入、SQLite 與 migration | NFR-OPS-01 | ✅ |
| M1-02 | CAFECA 驗證器（EIP-712 雜湊、ERC-1271 eth_call、代稱查詢） | FR-AUTH-01、FR-AUTH-07 | ✅ |
| M1-03 | nonce 發放與一次性作廢 | FR-AUTH-02 | ✅ |
| M1-04 | 第一位 super admin、預設角色 | FR-AUTH-03、FR-AUTH-04 | ✅ |
| M1-05 | session、登出、`CurrentUser` 擷取器 | FR-AUTH-05、FR-AUTH-06 | ✅ |
| M1-06 | 使用者列表與角色變更 | FR-USER-01～04 | ✅ |
| M1-07 | compose 安全政策 | FR-APP-02 | ✅ |
| M1-08 | override 產生、部署／停止／刪除／狀態／log | FR-APP-01、FR-APP-03～07 | ✅ |
| M1-09 | 網域 CRUD、DNS TXT 驗證、綁定 | FR-DOM-01～03 | ✅ |
| M1-10 | HTTP 反向代理與熱更新路由表、404/502 | FR-DOM-04、FR-DOM-07 | ✅ |
| M1-11 | 稽核紀錄寫入 | FR-AUD-01 | ✅ |
| M1-12 | Web UI 依設計語言與元件規格實作 | FR-UI-01～04 | ✅ |
| M1-16 | Design System：三層 Token、元件 CSS、共用函式與圖示 | FR-UI-04、FR-UI-05 | ✅ |
| M1-17 | 三個風格提案（企業儀表板／開發者終端／CAFECA 品牌）與對比驗證 | FR-UI-04、NFR-A11Y-01 | ✅ |
| M1-18 | 管理介面改版：AppShell、總覽、搜尋篩選、App Drawer | FR-UI-01、FR-UI-08～11 | ✅ |
| M1-19 | 網域設定 Stepper 與一鍵複製 | FR-UI-06、FR-UI-07 | ✅ |
| M1-20 | `/styleguide` 元件總覽 | FR-UI-12 | ✅ |
| M1-21 | 採用企業儀表板為正式風格，移除其他提案與預覽機制 | FR-UI-13 | ✅ |
| M1-22 | 業務邏輯抽出為服務層，REST 與 MCP 共用 | FR-MCP-04、NFR-SEC-02 | ✅ |
| M1-23 | API 權杖：資料表、建立／列表／撤銷 API、Bearer 驗證 | FR-MCP-02、FR-MCP-03 | ✅ |
| M1-24 | MCP 伺服器：`POST /mcp`、工具定義與呼叫、錯誤對應、稽核 | FR-MCP-01、FR-MCP-04～07 | ✅ |
| M1-25 | 「API 權杖」頁與 MCP 用戶端設定範例 | FR-MCP-08 | ✅ |
| M1-13 | 文件體系、`check-docs.sh`、CI | NFR-QA-01 | ✅ |
| M1-14 | API 整合測試（模擬 RPC、模擬 docker） | NFR-QA-01 | ✅ |
| M1-15 | 測試主機端到端驗收（真實 CAFECA 錢包 + Docker）：2026-11-09 於 57.182.212.18 完成 Docker 部署、MCP 部署／轉發流程與真實 CAFECA 登入（第一位成為 Super Admin）；待以真實網域完成 DNS 驗證 | M1 出場條件 | 🚧 |

### M2 可上線

| # | 工作項目 | 需求 | 狀態 |
| --- | --- | --- | --- |
| M2-01 | rustls SNI 憑證選擇、`:443` 監聽 | FR-DOM-05 | → M4-08 |
| M2-02 | instant-acme 申請／續簽、HTTP-01、`:80` 轉 HTTPS | FR-DOM-05 | → M4-08 |
| M2-03 | 管理介面改經 `:443` 的 `PUBLIC_ORIGIN` 提供（[ADR 0017](adr/0017-github-app-public-console.md)） | FR-DOM-05、NFR-SEC-01 | ✅ |
| M2-04 | WebSocket／Upgrade 轉發 | FR-DOM-06 | → M4-07 |
| M2-05 | 每 App 部署互斥鎖（由 M7-42 完成） | FR-APP-08 | ✅ |
| M2-06 | 啟動對帳與定期對帳（中斷的部署改為 `failed` 已由 M7-41 完成；剩下與 Docker 實際狀態比對、定期執行） | FR-APP-09 | ⬜ |
| M2-07 | 寫入 API 檢查 `Origin` header、速率限制、安全標頭 | NFR-SEC-01 | ✅ |
| M2-08 | 代理效能基準測試 | NFR-PERF-01 | ⬜ |
| M2-09 | Git 來源 App、環境變數、指定 service | FR-APP-13、FR-APP-14、FR-APP-15 | ✅ |
| M2-10 | 特權 App 政策與保留連接埠移除（`!override`） | FR-APP-16 | ✅ |
| M2-11 | 443 SNI 路由與 TLS 直通；host 網路 service 轉發 | FR-DOM-09、FR-DOM-10 | ✅ |
| M2-12 | 網頁與 MCP 支援上述設定 | FR-APP-13～16、FR-DOM-09 | ✅ |
| M2-13 | 以 Caloud 部署 LiveKit（livekit.cafeca.io、turn.cafeca.io）與 iroh-relay（relay.cafeca.io） | FR-APP-13、FR-DOM-09 | 🚧 |

### M3 營運

| # | 工作項目 | 需求 | 狀態 |
| --- | --- | --- | --- |
| M3-01 | `CALOUD_BOOTSTRAP_ACCOUNT` | FR-AUTH-08 | ⬜ |
| M3-02 | log 即時串流（SSE） | FR-APP-10 | ⬜ |
| M3-03 | 環境變數與 secrets（加密） | FR-APP-11 | → M7-03 |
| M3-04 | 使用者配額 | FR-APP-12 | ⬜ |
| M3-05 | 稽核紀錄查詢介面 | FR-AUD-02 | ⬜ |
| M3-06 | 多網域（→ M4-08）、自訂萬用字元網域（→ M7-04） | FR-DOM-08 | → M4-08 |

狀態「→ M4-08」等表示併入平臺里程碑的該項目一起完成。

### M4 平臺基礎

設計依據：Caloud Platform 系統設計 §5、§9、§13；決策見 [ADR 0010](adr/0010-platform.md)、[ADR 0011](adr/0011-runner-websocket.md)、[ADR 0012](adr/0012-runner-crate.md)。

| # | 工作項目 | 需求 | 狀態 |
| --- | --- | --- | --- |
| M4-01 | 平臺需求、計劃、架構、API、安全文件與 ADR 0010～0012 | NFR-QA-01 | ✅ |
| M4-02 | 子網域 ID 產生與檢查（長度、字元、保留字、封鎖、未使用） | FR-ENV-07 | ✅ |
| M4-03 | 後台網域資源：資料表、服務層、Admin API | FR-OPS-03 | ✅ |
| M4-04 | `caloud-agent`：規格偵測與可配置量 | FR-OPS-04 | ✅ |
| M4-05 | 節點加入權杖、WebSocket 註冊與心跳、離線判定、排空 | FR-OPS-04、FR-OPS-06 | ✅ |
| M4-06 | 依容量選擇節點 | FR-OPS-08 | ✅ |
| M4-07 | Edge 經 Runner 通道（yamux）轉發；WebSocket／Upgrade 轉發 | FR-OPS-09、FR-DOM-06 | ✅ |
| M4-08 | Edge TLS 終結（rustls SNI，與直通共用 `:443`）；網域池 wildcard 憑證（Cloudflare DNS-01）、已驗證網域 HTTP-01；`:80` 轉 HTTPS；主金鑰加密 Cloudflare 權杖；後台「HTTPS 憑證」頁（[ADR 0016](adr/0016-edge-tls.md)） | FR-OPS-03、FR-OPS-10、FR-OPS-14、FR-DOM-05、FR-DOM-08 | ✅ |
| M4-09 | 用戶容器以 gVisor 執行、環境網路隔離、封鎖 metadata；Runner 主機設定腳本與自我檢查 | FR-OPS-11、FR-OPS-12 | ✅ |
| M4-10 | Admin API 開出環境：environments 資料表、agent 部署與回報、路由經通道 | FR-OPS-13 | ✅ |
| M4-11 | 後台「Runner 節點」頁：節點列表、加入權杖、排空與啟用；`caloud-agent` systemd 服務（原 M8-03 的節點部分提前） | FR-OPS-04、FR-OPS-06 | ✅ |

### M5 GitHub 與解析

| # | 工作項目 | 需求 | 狀態 |
| --- | --- | --- | --- |
| M5-01 | GitHub App 安裝（確認安裝者）、installation token、webhook 驗簽；後台 App 設定；從已安裝的私有儲存庫匯入 | FR-GH-01、FR-GH-02、FR-GH-05 | ✅ |
| M5-02 | 公開儲存庫網址匯入 | FR-GH-04 | ✅ |
| M5-03 | 解析器：compose、Dockerfile、Node、Rust、Go、Python 範本、附加資料庫、環境變數 | FR-AN-01、FR-AN-02 | ✅ |
| M5-04 | 信心度與依據；`.caloud/compose.yml` 覆寫；編輯產生結果 | FR-AN-03、FR-AN-04 | ✅ |
| M5-05 | 匯入與解析確認畫面；解析紀錄與確認 | FR-AN-04、FR-AN-10 | ✅ |
| M5-06 | 平臺 App compose 政策（repo 內 build、`env_file` 轉換） | FR-AN-05 | ✅ |
| M5-07 | 子目錄（monorepo）根目錄 | FR-AN-06 | ✅ |
| M5-08 | 偵測持久化目錄、系統套件與原生模組、建置時變數（[ADR 0014](adr/0014-analyzer-crate.md) 增補） | FR-AN-07、FR-AN-08、FR-AN-09 | ✅ |
| M5-09 | 服務間位址自動填入（`localhost:port` → 服務名稱）；持久化偵測補強（`process.cwd()` 組合路徑、`*_DATA_DIR` 自動掛 volume 並填入變數）。SwarmStorage 部署回饋 | FR-AN-11、FR-AN-07 | ✅ |

### M6 驗證與報告

| # | 工作項目 | 需求 | 狀態 |
| --- | --- | --- | --- |
| M6-01 | 驗證狀態機與 10 個階段、逾時、取消舊執行及 GPU 驗證交接 | FR-CI-01、FR-CI-02、FR-CI-04、FR-ENV-21 | ✅ |
| M6-02 | 銷毀與資源回收、失敗保留 30 分鐘 | FR-CI-03、FR-CI-05 | ✅ |
| M6-03 | 問題分級、指紋去重、與前次比較 | FR-RPT-01、FR-RPT-02 | ✅ |
| M6-04 | 報告儲存、匯出、通知、驗證執行與報告畫面 | FR-RPT-03、FR-RPT-04 | ✅ |
| M6-05 | GitHub Checks 與 PR 留言，處理建立回應晚於驗證終態的情形 | FR-GH-03 | ✅ |
| M6-06 | 稽核來源標示 | FR-OPS-01 | ✅ |
| M6-07 | 建置資源與執行配額分開 | FR-CI-06 | ✅ |
| M6-08 | 驗證環境執行發布前任務 | FR-CI-07 | ✅ |

### M7 環境、網域與 MCP

| # | 工作項目 | 需求 | 狀態 |
| --- | --- | --- | --- |
| M7-01 | 發布、production 藍綠切換、回滾、發布關卡（藍綠：[ADR 0031](adr/0031-blue-green.md)；回滾與關卡已於 M7-20、M6 完成） | FR-ENV-01、FR-ENV-03、FR-ENV-04、FR-ENV-10 | ✅ |
| M7-02 | Staging 隨選部署、休眠與喚醒、變數沿用 production、MCP `deploy_staging`（[ADR 0032](adr/0032-staging.md)） | FR-ENV-02 | ✅ |
| M7-03 | 秘密變數（加密、依環境、遮蔽）；專案頁依「環境變數」表填值，部署時注入（[ADR 0019](adr/0019-project-vars.md)）。提前於 M7 其他項目 | FR-ENV-05、FR-APP-11 | ✅ |
| M7-04 | 用戶托管網域：托管與驗證（子網域免驗證）、主機名稱指到專案環境的服務、等待 DNS 後申請憑證、直通、上限、每日重驗與釋出、網域頁與 MCP 工具（[ADR 0038](adr/0038-user-domains.md)）。2026-12-08 於正式環境以 `unimatrix.tidebit-defi.com` 實測：TXT 驗證、指向、DNS 檢查、Let's Encrypt 簽發、HTTP 308 轉 HTTPS 皆通過。萬用字元主機名稱與通知移到 M7-50 | FR-DOM-11～15 | ✅ |
| M7-05 | 用戶自有設備：加入、執行位置、通道 | FR-DEV-01～03 | ⬜ |
| M7-06 | 容量告警與備援容量告警（N+1）；離線節點的自動重建見 M7-46 | FR-OPS-07 | ⬜ |
| M7-07 | patch 驗證、部署工具（範圍見 M7-59，設定頁見 M7-60） | FR-MCP-10～11 | ⬜ |
| M7-08 | 發布前任務（migration、seed）於切換前執行 | FR-ENV-08 | ✅ |
| M7-09 | 常駐 worker 與排程任務 | FR-ENV-09 | ⬜ |
| M7-97 | 正式環境逐卡比對顯存預留與使用量、舊 Runner 降級、單例獨占回歸 | FR-ENV-21、FR-OPS-39 | ✅ |
| M7-96 | 獨立 GPU 節點驗證隔離與入口交接 | FR-ENV-10、FR-ENV-21、FR-CI-04 | ✅ |
| M7-10 | 部署策略（藍綠／先停後啟）與依環境建置 | FR-ENV-10、FR-ENV-11 | ⬜ |
| M7-11 | 遷移：建立遷移、綁定網域、DNS-01 委派預發憑證 | FR-MIG-01、FR-MIG-02 | ⬜ |
| M7-12 | `caloud-agent --migrate`：資料庫與檔案快照、來源端雜湊 | FR-MIG-03 | ⬜ |
| M7-13 | 盤點、演練環境、資料比對 | FR-MIG-04～06 | ⬜ |
| M7-14 | 帳號驗收：逐筆比對、hosts 預覽、驗收清單 | FR-MIG-07 | ⬜ |
| M7-15 | 寫入凍結、最後同步、切換、監控、回退、遷移報告與畫面 | FR-MIG-08～10 | ⬜ |
| M7-16 | 最小部署流程：確認後建置（gVisor BuildKit）、啟動、健康檢查、開出 production 網址；push 自動重新部署（[ADR 0018](adr/0018-minimal-deploy.md)） | FR-ENV-12 | ✅ |
| M7-18 | 建置識別與版本可見性：控制面與 agent 版本、主控台快取與更新提示、專案執行中版本、平臺變數、`X-Caloud-Commit`、部署紀錄（[ADR 0023](adr/0023-versions.md)） | FR-OPS-15、FR-ENV-14 | ✅ |
| M7-19 | GitHub Deployments（ADR 0023） | FR-GH-06 | ✅ |
| M7-17 | GPU 執行環境：`runsc-gpu`（nvproxy）、GPU 偵測與自我檢查、調度、解析器偵測（[ADR 0022](adr/0022-gpu.md)） | FR-ENV-13 | ✅ |
| M7-20 | 專案頁改版：分頁（概況／設定／環境變數／紀錄）、設定沿用與自動部署修正、部署指定版本與回滾、環境變數分類、加上 volume、驗證預估時間（[ADR 0024](adr/0024-project-page.md)）；提前 M7-01 的回滾 | FR-UI-14、FR-AN-12、FR-ENV-15 | ✅ |
| M7-21 | 專案資源上限：Admin 設定合計上限、compose 宣告服務用量、依宣告排程與套用（[ADR 0025](adr/0025-project-limits.md)） | FR-ENV-16 | ✅ |
| M7-22 | 專案暫停與恢復（[ADR 0026](adr/0026-project-pause.md)） | FR-ENV-17 | ✅ |
| M7-23 | 多位成員共用 GitHub 安裝：OAuth 連結已安裝的組織、依成員權限篩選儲存庫、移除連結、私有儲存庫錯誤提示（[ADR 0027](adr/0027-shared-installations.md)） | FR-GH-01 | ✅ |
| M7-24 | AI Agent 讀取驗證結果：專案唯讀金鑰、MCP 驗證工具、問題的程式碼片段（[ADR 0028](adr/0028-agent-read-keys.md)） | FR-MCP-13 | ✅ |
| M7-25 | 專案概況改版：頁首圖示工具列、高風險操作確認、版本卡片合併、需要處理收合、最近版本以 commit 合併、輪詢時重畫頁首（[ADR 0029](adr/0029-project-overview-toolbar.md)） | FR-UI-15 | ✅ |
| M7-26 | 切換登入帳號與跨裝置 QR 登入（[ADR 0030](adr/0030-switch-account-qr-login.md)） | FR-AUTH-09 | ✅ |
| M7-27 | 設定分頁儲存動作分範圍（底部操作列、按鈕寫明範圍、沒有修改時停用）；驅動更新後自動重新產生 GPU CDI 規格與自我檢查提示（ADR 0029 §4、ADR 0022） | FR-UI-15、FR-ENV-13 | ✅ |
| M7-28 | 建置快取上限（每個環境 10 GB）、建置前磁碟檢查（15 GB）、agent 啟動時清除中斷的驗證與孤兒快取、建置工作目錄（`--work-dir`，cafeca-dev-004 用 /workspace/caloud）（ADR 0018 補充） | FR-CI-06、FR-OPS-04 | ✅ |
| M7-29 | 標籤一律為圖示、滑過顯示文字（浮動 Tooltip）；開啟網站使用地球圖示（ADR 0029 §5） | FR-UI-04、FR-UI-15 | ✅ |
| M7-30 | MCP 顯示名稱「Caloud MCP」與 Caloud 標誌（serverInfo.title、icons、favicon） | FR-MCP-01 | ✅ |
| M7-31 | App 收斂為系統服務：App 與網域只給 Admin 以上、側欄「系統管理」群組與「系統服務」、Admin 區域淡紫底樣式、MCP 工具依角色列出、既有 Member App 唯讀（[ADR 0033](adr/0033-system-services.md) §1～4） | FR-APP-01、FR-DOM-01、FR-DOM-03、FR-MCP-04、FR-UI-16 | ✅ |
| M7-32 | 評估非特權 App 搬成專案（第一個：`caloud-tw-site`）；排在 M7-04 自訂網域之後（ADR 0033 §5） | FR-DOM-11 | ⬜ |
| M7-33 | caloud.tw 送審 Public Suffix List：`_psl.caloud.tw` TXT、publicsuffix/list PR、記錄瀏覽器生效時間（[ADR 0034](adr/0034-console-domain.md)） | FR-OPS-03 | ⬜ |
| M7-34 | Session 與 QR 登入 cookie 加 `__Host-` 前綴（HTTPS 時）、登出清除舊名稱（ADR 0034） | FR-AUTH-05 | ⬜ |
| M7-35 | 環境變數判斷修正：跨行方法鏈、Rust 明確必填才必填、包裝函式與 clap、Dockerfile `ENV` 提供（`source: image`）、只掃描建置的 Rust crate（ADR 0024 補充） | FR-AN-12 | ✅ |
| M7-36 | CAFECA RPC 錯誤處理：檢查 HTTP 狀態、明確的 503 訊息、`CALOUD_CAFECA_RPC_FALLBACKS` 備用端點（2026-12-06 cafeca.io/api/rpc 回 500 導致無法登入） | FR-AUTH-01 | ✅ |
| M7-37 | gVisor 升級為 release-20261130.0（nvproxy 支援驅動 620.70.06），Runner cafeca-dev-003 加入、cafeca-dev-004 重灌後重新設定（ADR 0022 補充） | FR-ENV-13 | ✅ |
| M7-38 | 部署時把離線節點上的環境改在其他節點重建（子網域不變、volume 不搬移）、節點還有環境時不能移除（[ADR 0035](adr/0035-relocate-offline-envs.md)） | FR-OPS-06、FR-OPS-07 | ✅ |
| M7-39 | 建置容器加 `seccomp=unconfined`，修正 Docker 29.10 下 rootless BuildKit 無法建立 user namespace（ADR 0018 補充） | FR-ENV-12 | ✅ |
| M7-40 | staging 部署完成時重設最後一次請求的時間，修正重新部署後立刻休眠（ADR 0032 補充） | FR-ENV-02 | ✅ |
| M7-41 | 啟動時把留在 `deploying` 的 App 改為 `failed` 並寫入「部署因 Caloud 重新啟動而中斷」（2026-12-07 boltchain-mainnet 建置中更新 Caloud 本體，狀態停在部署中超過一小時） | FR-APP-09 | ✅ |
| M7-42 | 系統服務部署互斥（409）、停止與刪除中止部署、部署總時限與部署輸出（`source=deploy`）；agent 回報跨重新連線保留、控制面啟動時接續健康檢查（[ADR 0036](adr/0036-deploy-lifecycle.md)，2026-12-07 boltchain-mainnet 兩個建置同時執行、卡住超過 20 分鐘） | FR-APP-05、FR-APP-08、FR-APP-17、FR-ENV-12 | ✅ |
| M7-43 | 固定 IP 池與分配（Edge）：`ip_addresses`／`ip_assignments`、後台「固定 IP」頁、轉接容器 `caloud relay` 與 PROXY protocol v2（本體不改 host 網路，[ADR 0040](adr/0040-edge-ip-relay.md)）、專屬 IP 的 `:80`／`:443` 只服務分配對象、系統服務 port 綁定專屬 IP、Cloudflare A／AAAA 記錄（[ADR 0037](adr/0037-ip-pool.md)）。已完成：轉接模式與 PROXY protocol、IP 池與分配的資料表／API／後台頁、專屬 IP 只服務分配對象、用戶網域改以 IP 池判斷指向、系統服務 port 在部署時綁定專屬 IP、Cloudflare A／AAAA 自動建立與刪除、沒有 SNI 的 TLS 交給主要網域、整合測試；未完成：正式環境啟用轉接容器（並存驗證後把 `:80`／`:443` 交給轉接容器） | FR-OPS-16、FR-OPS-17 | 🚧 |
| M7-44 | 專屬 IP 的 TCP port 轉發表、PROXY protocol v2、不可轉發的 port（ADR 0037、[ADR 0041](adr/0041-ip-port-forwards.md)）：`ip_forwards`、本體的內部 TCP port、轉接容器動態監聽與回報、後台轉發表。已完成：後端、轉接容器、後台、整合測試；未完成：正式環境啟用（要先完成 M7-43 的轉接容器啟用，並在正式機的 compose 補上內部 port） | FR-OPS-18 | 🚧 |
| M7-45 | 失聯移除失敗保留紀錄並重試。Runner 直連的專屬 IP：忽略收回後延遲回報、網段群組、agent 綁定與 DNAT、出站 SNAT、失聯自我釋放、同群組調度限制（ADR 0037、[ADR 0042](adr/0042-runner-direct-ip.md)）。已完成：控制面（群組、登記、分配、轉發表的 UDP、宣告式清單、狀態回報、調度限制）、agent（位址、`CALOUD-IP-*` 規則、自我釋放）、後台、以替身指令的測試；未完成：**在真實節點上實測**（入站 TCP／UDP、出站 IP、移除後復原、失聯釋放），實測前不要用在正式服務 | FR-OPS-19 | 🚧 |
| M7-46 | 自動搬移（第一級，沒有 volume 的 production）：搬移門檻與開關、大量離線暫停、次數上限、容量不足等待、原節點重新連線時停止已搬走的環境、503「服務搬移中」、通知與紀錄、專案的搬移方式設定（[ADR 0039](adr/0039-auto-failover.md)）；以 M7-38 的重建流程為基礎。已完成：後端、agent、後台設定、專案設定與提示、整合測試；未完成：正式環境實測、搬移結果主動通知（沒有通知管道，目前顯示在專案頁） | FR-OPS-20、FR-OPS-21、FR-ENV-18 | 🚧 |
| M7-47 | 還原式搬移（第二級）：以最近一次異地備份還原 volume 後啟動、標示資料時間點；前置為 M8-04（ADR 0039） | FR-ENV-18、FR-ENV-06 | ⬜ |
| M7-48 | 備援副本（第三級）：兩個節點各一份、Edge 健康檢查與分送、失敗重試、依序藍綠發布（ADR 0039） | FR-ENV-19 | ⬜ |
| M7-49 | 手機版專案頁被撐寬：工具列按鈕內的 Tooltip 在 ≤ 640px 時超出畫面右緣，iOS Safari 因此把整頁縮小、頂部列沒有滿版；改為以工具列為定位基準並可換行（2026-12-08 實機回報） | FR-UI-15、NFR-COMPAT-01 | ✅ |
| M7-50 | 用戶托管網域的後續：萬用字元主機名稱（DNS-01 委派）、停止轉發時主動通知擁有者（目前只顯示在總覽與網域頁）、主機名稱經第三方代理（例如 Cloudflare 橘色雲）時的「已指向」判斷（ADR 0038） | FR-DOM-08、FR-DOM-13 | ⬜ |
| M7-51 | 申請平臺子網域：網域池用途 `claim`、名稱規則與保留字、申請即成為免驗證的托管網域（萬用字元 DNS 與憑證）、依字數的等級與配額、個別用戶配額、我的網域的申請介面、後台等級表、MCP `claim_domain`（[ADR 0043](adr/0043-platform-subdomain-claims.md)）。已完成：後端、介面、MCP、整合測試、本機介面檢查（桌面與 390px）；未完成：正式環境部署後在網域池 caloud.tw 勾選「開放申請子網域」並實測 | FR-DOM-16、FR-DOM-17 | 🚧 |
| M7-52 | Edge 給訪客的狀態頁：服務暫停（503）、服務異常（Edge 連不到 App 的 502，App 自己回的 502 原樣轉發）、找不到服務（404）。整頁自含（內嵌 SVG、系統字體、深淺色），只對 `Accept: text/html` 的請求回 HTML，其他維持純文字；不含專案與擁有者資訊，Host 經跳脫。設計稿：Design 畫布「Caloud 服務暫停畫面」（2026-12-11） | FR-ENV-17、FR-DOM-07 | 🚧 |
| M7-53 | 自動產生秘密變數：`${CALOUD_GEN_<名稱>}` 第一次部署時產生、可重新產生；專案頁與 API 的「產生隨機值」；解析器標示平臺產生；README 與 caloud.tw 使用手冊（[ADR 0044](adr/0044-generated-secrets.md)） | FR-ENV-20 | 🚧 |
| M7-54 | 品牌標誌改為「節點雲」：由點陣標誌描圖向量化（圖形、橫式標誌淺／深色）；重繪 favicon（16px 專用版與 32 格線簡化版）；`logo-small.svg` 用於側欄；Edge 狀態頁、caloud.tw 形象頁與手冊改用新標誌；`docs/images/brand/build.sh`（docs/04 §4.1） | FR-UI-04 | 🚧 |
| M7-55 | 自訂網域成為主要網址：主要主機名稱（自動與指定）、介面與 MCP 改用主要網址、`CALOUD_HOST`／`CALOUD_ORIGIN`、主要網址改變時改寫用戶變數（[ADR 0045](adr/0045-primary-host.md)） | FR-DOM-18 | 🚧 |
| M7-56 | 品牌標誌改為「鯨尾雲」：重繪圖形、橫式標誌淺／深色、favicon 小尺寸版與 16px 專用版，間隙改用遮罩挖空；`build.sh` 一併產生 `logo-small.svg`；Edge 狀態頁、caloud.tw 形象頁與手冊改用新標誌（docs/04 §4.1） | FR-UI-04 | 🚧 |
| M7-57 | 專案「設定」分頁手機排版：新增 `c-table--stack`（≤ 640px 逐列堆疊），套用在服務、判斷與依據、AI Agent 唯讀金鑰表格；`c-code` 改為放不下才斷字（docs/04 §3、docs/05 Table） | FR-UI-11 | 🚧 |
| M7-58 | MCP OAuth 2.1 授權伺服器：中繼資料、CIMD 抓取（防 SSRF）、伺服器輸出的授權頁（CSP、CSRF）、授權碼與 PKCE、token 發放與輪替、撤銷、閒置失效、稽核；`/mcp` 接受 `cld_at_`；claude.ai／Claude Desktop／Claude Code 實機測試（[ADR 0046](adr/0046-mcp-oauth.md)）；伺服器端已完成並有整合測試，待實機測試 | FR-MCP-03、FR-MCP-14 | 🚧 |
| M7-59 | MCP 範圍：工具歸屬範圍、`tools/list` 篩選、範圍外錯誤訊息；個人權杖加 `scopes`（既有權杖設為全部範圍）；`check-docs.sh` 檢查 §5.3 每個工具都有範圍（[ADR 0046](adr/0046-mcp-oauth.md)）；`GET /api/oauth/scopes` 提供範圍與工具清單 | FR-MCP-09 | ✅ |
| M7-60 | 「連接 AI 助理」頁：用戶端分頁、可用工具、我授權的應用程式、自動化用的權杖（含範圍）（[ADR 0046](adr/0046-mcp-oauth.md)） | FR-MCP-08、FR-MCP-12、FR-MCP-15 | ✅ |
| M7-61 | GPU 顯示記憶體需求與依卡排程：`x-caloud.gpu_memory` 解析與解析器提示、`environments.gpus`、依卡 best-fit 排程（部署、驗證、搬移、系統服務）、`EnvSpec.gpus` 與 Runner 掛單卡 CDI、`CALOUD_GPU_MEMORY_MB`、專案設定頁「GPU 顯示記憶體」卡片、後台節點頁每張卡的配置量（[ADR 0047](adr/0047-gpu-memory.md)）；已有整合測試，卡以標稱容量計（`nvidia-smi` 少回報的驅動保留量補回整數 GiB，宣告量等於卡的容量時放得下）、放不下的錯誤附上宣告方式（2026-12-13）；待在 GPU 節點實測 `caloud.dev/gpu=<index>` 掛載 | FR-ENV-21、FR-ENV-13 | 🚧 |
| M7-62 | Admin 遷移環境：預檢（阻擋／警示）、確認後執行、原節點 `stop`＋`release`（標為殘留環境）、部署 log 與稽核；後台節點頁「環境」抽屜與遷移抽屜、警示確認對話框（[ADR 0048](adr/0048-admin-migrate.md)） | FR-OPS-22 | ✅ |
| M7-63 | Runner 節點頁改為主從版面（設計稿方案 C2）：摘要數字、需要處理的節點排前並說明原因、篩選、三欄等寬量表；詳情含提示、已配置／實際用量雙層量表、每張 GPU、環境表（遷移）、自我檢查、可收合的主機資訊；`Environment.project_name`；新元件 MasterDetail、NodeList、Meter、Resource、Tile（docs/04 §3、docs/05） | FR-OPS-04、FR-ENV-21、FR-OPS-22 | ✅ |
| M7-64 | 帶資料遷移的 agent 端：`specs.lan_addr`；`transfer`／`cancel_transfer`／`inspect`／`manifest` 訊息與 `XFER <id>` stream；輔助容器（`--network none`、`runner-setup.sh` 以 digest 固定）以 GNU tar `--listed-incremental` 匯出／匯入（level 0 先清空、level 1 套用刪除）；映像 `docker save`／`load`（只接受預期標籤）；同網段直傳（暫時接收埠、只收指定來源一次、TLS 1.3 自簽憑證指紋核對、暫時防火牆規則）；兩端資料流 SHA-256 與檔案清單摘要（[ADR 0049](adr/0049-stateful-migration.md)） | FR-OPS-23 | ✅ |
| M7-65 | 帶資料遷移的控制面：取代 ADR 0048 的重建式遷移（`source_offline` 改為阻擋、1 GB 門檻、200 GB 上限 `too_large`）、`env_migrations` 與階段狀態機、目標節點「準備不啟動」（載入映像、建立 volume，`prepare`）（預檢、準備、預同步、凍結、最後同步、啟動、切換）、stream 轉送與進度、比對、失敗回退、取消、7 天內回到原節點、控制面重啟後標為失敗並把已凍結的環境回到原節點（暫停）、稽核；整合測試以兩台 fake Runner 驗證資料一致與回退（[ADR 0049](adr/0049-stateful-migration.md)） | FR-OPS-23、FR-OPS-22 | ✅ |
| M7-66 | Edge「服務遷移中」頁：設計稿、`Page::Migrating`、路由帶遷移中旗標與估計時間、自動重新整理（每 15 秒）；`environments.moving_progress`；ADR 0039 自動搬移改用此頁（[ADR 0049](adr/0049-stateful-migration.md)） | FR-OPS-24 | ✅ |
| M7-67 | 遷移介面：遷移抽屜列出要搬的 volume 與映像、大小、傳輸路徑、估計停機與未保留狀態，可選預同步；送出後在抽屜顯示階段與進度、凍結前可取消；節點頁環境表顯示遷移中狀態、「查看進度」與 7 天內「回到原節點」；專案概況顯示遷移中／已完成（停機時間）／未完成已回原節點；部署紀錄觸發者「遷移」（[ADR 0049](adr/0049-stateful-migration.md)） | FR-OPS-23、FR-OPS-24 | ✅ |
| M7-68 | 主控節點接手的協定與預檢：`caloud takeover` 子命令、一次性接手權杖、主金鑰相互驗證與版本檢查、`/takeover/v1/connect`、`takeovers` 資料表、盤點（資料庫、`/data`、系統服務的映像與 volume、對外位址與 DNS 記錄）、阻擋與警示、API（[ADR 0050](adr/0050-control-node-takeover.md)） | FR-OPS-25 | ⬜ |
| M7-69 | 主控節點的資料同步與演練：資料庫快照（`VACUUM INTO`）與最終複製、`/data` 清單比對、volume／映像傳輸共用模組由 `caloud-runner::transfer` 移到 `caloud-orchestrator`、系統服務三種搬法、新主機以快照演練開機（[ADR 0050](adr/0050-control-node-takeover.md)） | FR-OPS-25 | ⬜ |
| M7-70 | 主控節點的凍結與切換：維護模式、等待進行中工作（10 分鐘、強制中止）、最後同步、新主機待命與外部檢查、`ip`／`dns` 兩種切換（轉接容器代搬位址：`NET_ADMIN`、宣告式位址清單、gratuitous ARP；Cloudflare 記錄批次修改、Edge IP 對應）、切換前自動回退、節點尚未連上時回「服務遷移中」頁、接手後的自動搬移寬限（[ADR 0050](adr/0050-control-node-takeover.md)） | FR-OPS-26、FR-OPS-27 | ⬜ |
| M7-71 | 主控世代與舊主機轉送：`control_state` 與啟動檢查、agent `ack` 的 `epoch` 與本機記錄；舊主機轉送模式（`/takeover/v1/forward`、PROXY protocol v2、專屬 IP 轉發 port）、7 天觀察、反向接手回退、完成與 `caloud takeover purge`（[ADR 0050](adr/0050-control-node-takeover.md)） | FR-OPS-26、FR-OPS-27 | ⬜ |
| M7-72 | 主控節點遷移介面：設計稿；後台「主控節點」頁與接手精靈（連線、預檢與選擇、預同步與演練、凍結並切換、觀察）、主控台維護中橫幅、「我的網域」的 DNS 變更提示、稽核（[ADR 0050](adr/0050-control-node-takeover.md)） | FR-OPS-25、FR-OPS-26 | ⬜ |
| M7-73 | 主控節點遷移實測：兩台主機以 ACME staging 完整演練 `ip` 與 `dns` 兩種切換、回退與誤啟動舊主機；README 遷移手冊（[ADR 0050](adr/0050-control-node-takeover.md)） | FR-OPS-25、FR-OPS-26、FR-OPS-27 | ⬜ |
| M7-74 | Runner 的 containerd 資料目錄搬到大磁碟：`runner-setup.sh containerd-dir --dir <目錄>`（停止 docker／containerd、複製、bind mount、比對容器清單）、`status` 顯示 containerd 位置；兩台 Runner 改用 `/workspace/containerd`（ADR 0018 補充，2026-12-13 cafeca-dev-004 根分割區用滿） | FR-CI-06、FR-OPS-04 | ✅ |
| M7-75 | Runner 從控制面遠端安裝：`GET /runner-setup.sh`、`GET /runner/caloud-agent`（SHA-256 標頭）；「加入節點」指令改為下載腳本；`install` 缺少時安裝基本套件、Docker 官方套件庫的 Docker Engine、gVisor 支援的最新 NVIDIA server-open 驅動（剛裝時開機後由 `gpu-refresh` 完成 GPU 設定），agent 從控制面下載並沿用既有建置目錄（ADR 0018 補充，2026-12-13 加入 cafeca-aihub-001） | FR-OPS-04、FR-OPS-11 | ✅ |
| M7-76 | Runner 遠端更新與通道交接：`runner-setup.sh upgrade`（不裝套件、保留 agent.env、`.prev` 與 3 分鐘回復）、`ServerMsg::Upgrade` 與 transient unit、`hello.upgrade`／`capabilities`、前置檢查與等待（進行中的部署、驗證、遷移）、`node_upgrades`、單台與依序全部更新的 API、稽核（[ADR 0051](adr/0051-runner-upgrade.md)）；有進行中工作時等完成後更新 | FR-OPS-28 | ✅ |
| M7-77 | Runner 更新介面與自動更新：節點頁「更新 agent」與「全部更新（N）」、確認對話框（進行中的工作）、更新中／等待中／換回舊版的提示與取消、舊版 agent 的手動指令；「Runner 更新」卡（每天自動更新，預設 03:00 UTC+8、更新紀錄）（[ADR 0051](adr/0051-runner-upgrade.md)） | FR-OPS-28、FR-OPS-29 | ✅ |
| M7-78 | 系統服務的 volume 交給專案：預檢、控制面主機到 Runner 的傳輸與比對（沿用帶資料遷移的傳輸模組）、後台操作與稽核；先寫 ADR；第一個對象為 `borg-testnet` 的 `chain3`，與 M7-32 一併評估（Borg 需求 R9，2026-12-15；[ADR 0054](adr/0054-app-volume-handover.md)）。已完成：`caloud-orchestrator::transfer`（清單腳本與摘要由 runner 移入、主機端 volume 的查詢與匯出）、預檢、控制面送出與 agent 接收、兩端比對、失敗清空、取消、清空專案的 volume、`app_handovers`、API、系統服務抽屜的「交給專案」分頁、整合測試；未完成：正式環境設定 `CALOUD_HELPER_IMAGE` 並以 `borg-testnet` 的 `chain3` 實測 | FR-OPS-30 | 🚧 |
| M7-79 | 對外位址的環境變數：`CALOUD_PUBLIC_IP`、`CALOUD_PUBLIC_PORT_*`、「重新部署後生效」標示、專案頁唯讀顯示專屬 IP 與轉發表；README 與 caloud.tw 使用手冊補上專屬 IP 與 port 轉發的用法；前置為在正式環境啟用 M7-43～45（Borg 需求 R3） | FR-OPS-31 | ⬜ |
| M7-80 | 一般參數：專案變數區分秘密與一般、API 與專案頁顯示值、compose `${…}` 取值、解析器盤點；先寫 ADR（補充 ADR 0019）（Borg 需求 R5） | FR-ENV-22 | ⬜ |
| M7-81 | 用戶可見的平臺 GPU 清單：API、主控台頁面、使用手冊（Borg 需求 R10） | FR-OPS-32 | ⬜ |
| M7-82 | 專案數上限可調：全站預設與個別用戶上限、後台設定、錯誤訊息（Borg 需求 R13） | FR-AN-13 | ⬜ |
| M7-83 | 專案的 MCP 工具：匯入、確認解析、變數與參數、暫停與恢復、服務狀態與 log；docs/06 §5.3 的工具與範圍；與 M7-07 一起進行（Borg 需求 R11） | FR-MCP-16 | ⬜ |
| M7-84 | 專案的放置：分散群組、Admin 指定節點、排程與自動搬移的節點選擇、專案頁與 API 顯示所在節點；先寫 ADR（Borg 需求 R1） | FR-OPS-33 | ⬜ |
| M7-85 | 逐一重啟：`x-caloud.rollout` 的解析與政策（docs/07）、agent 逐一重建與健康檢查、部署紀錄；先寫 ADR（補充 ADR 0031）（Borg 需求 R8） | FR-ENV-23 | ⬜ |
| M7-86 | Runner 節點列表改為精簡清單（設計稿方案 B，跟著淺／深主題）：篩選膠囊、欄名列、等寬節點名稱、大字百分比＋10 格量表、需要處理與選取的左側色條、圖例；窄螢幕名稱獨占一行（docs/04 §3，docs/05 NodeList） | FR-OPS-04 | ✅ |
| M7-87 | 匯入專案的儲存庫選擇器（設計稿「Caloud 匯入專案：儲存庫選擇」）：下拉選單改為可搜尋清單（RepoPicker），所有已連結帳號一起搜尋、帳號標籤附數量；名稱或說明比對並標示、私有／公開篩選、隱藏已匯入、依最近更新或名稱排序；每列顯示說明、預設分支、最近更新與「已匯入」；選定後才展開分支、根目錄、名稱（預填儲存庫名），重複匯入時提醒並連到既有專案；權限按鈕移到清單底部與找不到時的提示；`repositories` 回應加 `description`、`pushed_at` | FR-GH-01 | ✅ |
| M7-88 | 容器 log 檢視器（設計稿「Caloud 容器 log 檢視器」方案 A）：通道 `LOGS` 請求與 agent 讀取（`docker ps`／`inspect`／`logs --timestamps`，藍綠時讀目前的 slot）、`GET /api/projects/{id}/logs`、系統服務 `GET /api/apps/{id}/container-logs`；專案頁「Logs」分頁（容器清單＋深色檢視器、production／staging、最近一次部署輸出）、系統服務抽屜的容器分頁；概況連到 Logs；每 3 秒輪詢（SSE 仍為 M3-02） | FR-APP-19 | ✅ |
| M7-89 | 「我的網域」排版（設計稿「Caloud 我的網域：排版優化」方案 B）：四格摘要（網域、主機名稱、轉發中、需要處理）、搜尋與篩選（需要處理、平臺子網域、自有網域）、網域卡片兩欄排列（DomainCard）；狀態與 HTTPS 改為文字、需要處理時寫出下一步（設定 DNS 紀錄、恢復專案、驗證網域）、根網域標示；移除與新增主機名稱收進「⋯」選單 | FR-DOM-14 | ✅ |
| M7-90 | 系統服務網域開放申請子網域（ADR 0043 補充）：`domains.claimable`、`PUT /api/domains/{hostname}/claimable`（只限主網域、驗證、與網域池不重疊、萬用字元 DNS 指到 Edge）、`GET /api/admin/claimable-domains`、`claim.pools` 合併、底下名稱不能另外托管、仍有申請名稱時不能刪除網域；`HostedDomain.platform_cert`；後台「開放申請子網域」改為設計稿方案 B（摘要、只列開放中的網域並背景每 30 秒檢查 DNS、關閉前確認影響、「開放新網域」三步抽屜：選網域 → 設定 DNS → 確認開放；`GET /api/admin/claimable-domains` 不查 DNS，`GET /api/admin/claimable-domains/{hostname}` 單一網域檢查）、網域列表標示 | FR-DOM-16 | ✅ |
| M7-91 | 部署時原節點資源不足自動遷移：部署前的 GPU／CPU／記憶體檢查、目標節點選擇、volume 大小門檻與確認（`needs_migration`、`confirm_migration`）、先遷移再部署、push 觸發時的「需要確認遷移」、專案頁確認對話框與紀錄、MCP 的回應、稽核；docs/06、docs/07、README 與使用手冊；上線前盤點各節點的配置量（[ADR 0053](adr/0053-migrate-on-insufficient-node.md)）。已完成：後端、專案頁確認對話框、文件與使用手冊、整合測試（GPU 不足：沒有節點放得下、沒有 volume 直接遷移、1 GB 以上確認後遷移）、記憶體不足的整合測試（需求增加才遷移、需求不變時超額配置的節點照舊可部署）與單元測試；push 觸發且需要確認時，原因顯示在專案頁「需要處理」的「未部署」項目，按「部署」即進入確認；未完成：正式環境實測、Admin 指定節點與分散群組的排程規則（FR-OPS-33 尚未實作） | FR-ENV-24 | 🚧 |
| M7-93 | 純靜態網站：約定的網站資料夾（根目錄、`public/`、`site/`、`www/`、`dist/`、`build/`、`docs/`）、只發布網站資料夾並排除 `.` 開頭的檔案、nginx 設定（相對網址轉址、`404.html`、單頁應用 `200.html`、gzip）、找不到時建議含 `index.html` 的子目錄；README 與 caloud.tw 使用手冊說明檔案規範 | FR-AN-01、FR-AN-06、FR-AN-14 | ✅ |
| M7-94 | Runner 更新 gVisor 至 `release-20261231.0`，固定 amd64 套件 SHA-256。離線驗證 nvproxy 支援 NVIDIA 620.70.10，並比對舊版已支援的驅動清單（[ADR 0022](adr/0022-gpu.md)） | FR-ENV-13 | ✅ |

### M8 訂閱與上線

| # | 工作項目 | 需求 | 狀態 |
| --- | --- | --- | --- |
| M8-01 | 方案、訂閱、到期處理 | FR-ACC-01 | ⬜ |
| M8-02 | 計量與用量頁 | FR-ACC-02 | ⬜ |
| M8-03 | 後台：方案與價格、網域資源、Runner 節點、用戶管理畫面 | FR-OPS-02、FR-OPS-03、FR-OPS-05 | ⬜ |
| M8-04 | Production volume [異地備份與隔離還原驗證](adr/0067-volume-recovery.md)（S3 相容儲存、頻率與保留份數）；為 M7-47 的前置，提前於 M8 其他項目（ADR 0039）；`borg-testnet` 的驗證者金鑰只存在 volume，排在 M7-78 之後進行（Borg 需求 R9） | FR-ENV-06 | ✅ |
| M8-04a | 控制面三組 STS 角色、依用途自動續期與一次性標記測試 | FR-ENV-06 | ✅ |
| M8-04b | 活躍 Borg 跨卷檢查點與隔離重驗 | FR-ENV-06 | ✅ |
| M8-04c | [平台管理員逐次確認單一正式部署的容量預檢](adr/0072-admin-preflight.md)，不修改控制面部署設定 | FR-ENV-06 | 🚧 本機已驗證，待合併 |
| M8-04d | [活躍鏈大容量備份與隔離還原](adr/0074-borg-backup-capacity.md)，量測、資源預約及完整跨卷重驗 | FR-ENV-06 | 🚧 本機已驗證，待確認 |
| M8-04e | [備份身分公開驗章資料](adr/0075-backup-identity.md)、控制面本機驗章與 STS 提供者比對 | FR-ENV-06 | 🚧 本機已驗證，待審查及實站驗收 |

### M9 集中管理與安全強化

依 [ADR 0052](adr/0052-centralize-and-harden.md)（Accepted，2026-12-16）。階段 0 的項目（M9-01～05）不依賴重構，可先進行。

| # | 工作項目 | 需求 | 狀態 |
| --- | --- | --- | --- |
| M9-01 | 控制面資料庫的保護：檔案與目錄權限、`VACUUM INTO` 定時備份與加密上傳、完整性檢查（階段 0） | FR-OPS-34 | ⬜ |
| M9-02 | 稽核不可改（觸發器）、過期 session／nonce／OAuth 紀錄的定期清除（階段 0） | FR-AUD-03、FR-AUTH-10 | ⬜ |
| M9-03 | 系統服務的 `.env` 加密儲存（`apps.env`，以主金鑰加密、既有資料轉換）（階段 0） | FR-APP-11 | ⬜ |
| M9-04 | 系統服務容器加固、agent 的 systemd 降權；以現有的系統服務實測（階段 0） | FR-APP-18、FR-OPS-38 | ⬜ |
| M9-05 | `tests/api.rs` 依領域拆檔，假的 Runner 與 Docker 放進共用模組（階段 0） | NFR-QA-01 | ⬜ |
| M9-06 | 拆出 `caloud-control`：服務層與 `AppState` 搬移、錯誤型別分層、docs/02 相依規則；HTTP 層的 SQL 移入服務層（階段 1） | NFR-SEC-04 | ⬜ |
| M9-07 | 儲存層：骨架、`check-docs.sh` 的 SQL 檢查與白名單、帶操作者的讀取介面；依序搬移機密、登入與權杖、專案與環境；權限矩陣測試（階段 1～2） | NFR-SEC-04、NFR-SEC-05、NFR-QA-02 | ⬜ |
| M9-08 | 交易與稽核同筆、機密型別、資料列與對外回應分開（階段 3） | NFR-REL-02、NFR-SEC-05、FR-AUD-03 | ⬜ |
| M9-09 | 容器執行模組：型別化的操作、臨時容器安全範本、標籤核對、`check-docs.sh` 的 `Command::new` 檢查；先搬 `transfer.rs` 與 `verify.rs`（階段 2） | NFR-SEC-06 | ⬜ |
| M9-10 | `ComposeRunner` 與 `EnvRunner` 合併到執行模組（階段 3） | NFR-SEC-06 | ⬜ |
| M9-11 | 背景工作表 `jobs`：先登記、再逐一搬移流程（部署優先），併入 `node_upgrades`；與 M7-68 一起設計（階段 3） | NFR-REL-03 | ⬜ |
| M9-12 | 容器對帳與操作紀錄：控制面與 agent 兩端、後台顯示；併同完成 M2-06（階段 4） | FR-OPS-35、FR-OPS-36、FR-APP-09 | ⬜ |
| M9-13 | 每日真實環境測試：有 Docker 與 gVisor 的機器、政策逃逸案例與自我檢查（階段 4） | NFR-QA-02 | ⬜ |
| M9-14 | 控制面主機改用 agent 執行系統服務，控制面容器移除 docker.sock；先寫 ADR（階段 5） | FR-OPS-37、NFR-SEC-07 | ⬜ |
| M9-15 | 依 iSunFA 規範統一註解與 PR 範本，保留文件遵循與驗證清單，修正 macOS 文件檢查相容性與 Clippy 警告 | NFR-QA-01、NFR-QA-03 | ✅ |
| M9-16 | 修正 macOS relay 測試依賴額外回環位址的問題，驗證專屬 IP 網域隔離與未分配狀態 | FR-OPS-18、NFR-QA-01 | ✅ |
| M9-17 | Logs 增量更新、穩定閱讀位置與搜尋焦點、調整容器清單及窄螢幕排版 | FR-APP-19、NFR-A11Y-01、NFR-COMPAT-01 | ✅ |
| M9-18 | Runner 網段占用回報、改配與銷毀對帳，驗證與概況更新、錯誤分類及 log 滾動保存（[ADR 0055](adr/0055-runner-subnets.md)） | FR-CI-08、FR-RPT-05 | ✅ |
| M9-19 | [專案管理互動設計稿](design/project-review.html) 與[驗收情境](design/project-review.md)，限設計審核，不接正式監控 | FR-UI-17 | ✅ 已核定 |
| M9-20 | 專案監控、發布時間軸與即時紀錄、列表及通知（[ADR 0056](adr/0056-project-operations.md)） | FR-UI-17、FR-OPS-39 | ✅ |
| M9-21 | [驗證產物晉升、隔離快取與發布進度](adr/0057-verified-images.md) | FR-CI-09 | ✅ |
| M9-22 | [維運互動稿](design/service-health.html) 與[分期計畫](design/service-health.md)，限設計審核 | FR-UI-18 | ✅ 已核定 |
| M9-23 | [服務維運與發布](adr/0058-service-health.md) | FR-UI-19、FR-OPS-40 | ✅ |
| M9-24 | 統一 Log Viewer 與放大閱讀位置 | FR-UI-20、FR-APP-19 | ✅ |
| M9-25 | 閱讀定位與參數工作台 | FR-UI-20、FR-UI-21、FR-OPS-40、FR-ENV-02、FR-ENV-12 | ✅ |
| M9-26 | B 方案雲中之鯨、深淺色標誌與分頁圖示 | FR-UI-04 | ✅ |
| M9-27 | [大型專案驗證與首次部署](adr/0059-first-release.md) | FR-CI-10 | ✅ |
| M9-28 | [首次部署與驗證環境一致性](adr/0060-release-jobs.md) | FR-CI-11 | ✅ |
| M9-29 | [環境標籤清理與驗證映像留存](adr/0057-verified-images.md) | FR-CI-09 | ✅ |
| M9-30 | [建置與測試快取、映像核對、發布估時](adr/0061-cache-lifecycle.md) | FR-CI-12、FR-CI-09、FR-OPS-39 | ✅ |
| M9-31 | [TPM 受控封存與排程](adr/0062-tpm.md) | FR-OPS-41 | ✅ |
| M9-32 | TPM 發布預檢與隔離環境清理 | FR-OPS-42 | ✅ |
| M9-33 | Runner 註冊連線就緒與回滾批次一致性 | FR-OPS-06、FR-OPS-28 | ✅ |
| M9-34 | TPM 代理就緒通知與孤立驗證環境回收 | FR-OPS-43 | ✅ |
| M9-35 | TPM 路由隔離與部署探測 | FR-OPS-44 | ✅ |
| M9-36 | TPM 指定節點與拒絕改派 | FR-OPS-45 | ✅ |
| M9-37 | AWS EIP 私址轉送、跨區 QUIC 與雙閘道隔離驗證（[ADR 0063](adr/0063-aws-eip.md)，正式控制面發布後另驗 Borg） | FR-OPS-46 | ✅ |
| M9-38 | 建置與測試容器的 CPU 不超過節點 CPU 數：後台建置 CPU 為上限，Runner 以 `BuildLimits::fit` 取與節點 CPU 數的較小者（修正 2 核節點上 `--cpus 4` 被 Docker 拒絕、建置與測試直接失敗） | FR-CI-06 | ✅ |
| M9-39 | 指定節點驗證與閘道故障恢復 | FR-OPS-47 | ✅ |
| M9-40 | 驗證看得到容器當掉的原因：`logs` 階段對重啟或以非 0 結束的容器，在問題說明附上最後 20 行輸出、階段紀錄寫入最後 50 行（沒有輸出時提示檢查啟動指令）；smoke 無回應時註明對外服務容器的重啟次數與結束碼（[ADR 0020](adr/0020-verification.md)） | FR-CI-03 | ✅ |
| M9-41 | 純靜態網站判斷容許只用於測試或工具的 `package.json`：沒有 start／build／serve／dev 指令、沒有伺服器或建置套件、`main`（預設 index.js）與 server.js 不存在且找得到 index.html 時改用 nginx（修正純前端專案被當成 Node、以 `node index.js` 啟動而不斷重啟） | FR-AN-14 | ✅ |
| M9-42 | 解析階段攔下 Node 範本找不到進入點：沒有 start／build 指令且 `main`（預設 index.js）不存在時列為阻擋項；有阻擋項時不能直接確認產生的 compose（需修正儲存庫重新解析，或編輯 compose），前端「確認」按鈕同步停用 | FR-AN-01 | ✅ |
| M9-43 | 解析規則更新後既有專案自動套用：分析器修訂（`build.rs` 由原始碼算出指紋，記在 `result.revision`）；部署或驗證前，確認的解析是舊版分析器產生時自動重新解析（結果相同沿用確認，不同回 409 要求確認）；專案 `analyzer.stale`，總覽、發布、解析結果與失敗的驗證報告提示並提供重新解析 | FR-AN-10 | ✅ |
| M9-46 | [獨立見證](adr/0066-signing-witness.md)阻止主機與卷同時回滾。四區隔離鏈已驗證跨主機換席、舊機回線拒簽、三席共識及失聯停簽。未啟動主網 | FR-OPS-49 | ✅ |
| M9-47 | 藍綠部署背景服務相依、固定 IP 與單例交接，見 [ADR 0067](adr/0067-volume-recovery.md) | FR-ENV-10、FR-ENV-25、FR-ENV-26 | ✅ |
| M9-47a | 共用可寫卷的入口排空、單一寫入者交接及回復 | FR-ENV-26、FR-DOM-04 | ✅ |
| M9-48 | [見證跨站接管](adr/0073-witness-ha.md)、服務端身分切換、回滾及故障驗證 | FR-OPS-50 | ✅ |
| M9-49 | 固定 TPM 主機預留驗證尖峰，含並行換版、備份排程與原子准入 | FR-OPS-51 | ✅ |
| M9-50 | 藍綠回收回執、固定節點額度保留及同機租戶擴容與遷移預檢 | FR-OPS-51、FR-ENV-24、FR-ENV-25 | ✅ |
| M9-45 | 自動部署保留路由與確認切換。模擬 push、候選失敗、重啟與 Edge 連續請求通過。正式環境須同步升級控制面和 Runner | FR-ENV-25 | ✅ |
| M9-44 | 四區演練後的主機互斥、私有拉取、排程與閘道切換。四區 runsc-tpm 互斥與撤銷、本機私有拉取及回環 HTTPS 通過，待正式控制面四區私有冷拉取、雙閘道及永久遺失驗收 | FR-OPS-48 | 🚧 |

### M8-04 與 M9-47 本機驗證

[操作與重現步驟](volume-backups.md)涵蓋合成資料的具名卷擷取、加密上傳、按儲存版本隔離還原、重驗與到期清理。以五服務 Compose 演練藍綠切換、相依背景單例交接與發布拒絕後回復。上表的完成標記涵蓋程式、文件、本機合成演練與 CI。正式環境的驗收項目另列於下方。

正式使用前須配置獨立復原鑰、版本化異地儲存，確認控制面及 Runner 已更新至同一版本，並從管理介面核對節點能力。檔案還原與下述跨卷核對均不授予 M7-47 接管權。

### M8-04 首次備份與 M9-47 入口檢查

依 [ADR 0068](adr/0068-backup-admission.md) 補上控制面機密檔與建置排除、限定專案首次備份、獨立容量預檢、控制面重啟時的入口測試與跨卷反例。涉及 FR-ENV-06、FR-ENV-26、FR-DOM-04、FR-DOM-07。已完成本機合成驗證。五服務、16 卷只允許一次擷取，控制面資料庫從一致副本重開後可重驗同一物件版本，持續改寫的資料被拒絕。另用合成應用冷副本核對網站、名冊、兩份鏈歷史、24 份合約和 30 筆部署收據。HTTP 測試涵蓋初次重連、交接、路由撤銷、逾時及保留上游 502。正式資料傳出及切換另行核准。

### M8-04a、M8-04b 與 M9-47a 本機聯測

- FR-ENV-06 依 [ADR 0069](adr/0069-backup-sts.md) 分離台北區的寫入、讀回與指定版本清理，依 OIDC 來源及期限自動續期，並核對動作、端點、身分與首次標記額度。
- FR-ENV-06 依 [ADR 0070](adr/0070-live-borg-cut.md) 在兩個合成 Borg 節點持續出塊時，取得五服務的 16 卷共同檢查點。核對 24 份合約、30 筆部署收據、領獎與網站稽核，隔離重驗以原封存設定為準。
- FR-ENV-26、FR-DOM-04 依 [ADR 0071](adr/0071-single-writer.md) 實作排空、寫入權交接、健康核對、待命請求及失敗回復。本機聯測涵蓋舊寫入者、502、啟動失敗、退出異常與同一請求只派送一次。
- 本機測試與操作方式見 [具名卷備份及交接](volume-backups.md)。

**尚待授權的環境驗收**

- 核對正式身分提供者、AWS IAM 三組角色及版本化儲存。
- 在平台隔離環境重驗實際站台備份及應用資料，另行驗證切換期間的可用性。
- 核對紀錄時區分 CI、合成演練與正式作業回執。

### M8-04c 管理員單次預檢本機驗證

- FR-ENV-06 依 [ADR 0072](adr/0072-admin-preflight.md) 讓最近登入的平台管理員逐次核對一筆成功部署。驗證非專案擁有者的管理員可以量測，未取得儲存設定、備份、重驗或排程權限。
- 測試明確關閉、重複送出、同秒重發相同版本及量測期間撤銷權限。檢查淺色、深色、360px 和鍵盤操作。
- 五服務、16 卷演練先在未載入復原鑰的狀態下預檢，再使用獨立的合成授權測試還原。實站容量與可還原性尚待驗證。重現步驟見 [具名卷備份及交接](volume-backups.md#本機重現)。

### M8-04d 活躍鏈容量本機驗證

- FR-ENV-06 保留預設 2 GiB，新增雙節點 6 與 8 GiB，測試超出一位元組、能力不足、記憶體不足、舊工作程序、逾時歸還及換版互斥。
- 以 16 卷、5,819,931,302 位元組合成資料驗證稀疏與完整串流，兩次還原。另用實際出塊的拋棄式雙節點，在 6 GiB 規格下讀取 6,356,802,214 位元組，驗證同一檢查點、24 個合約、30 筆收據及領獎。1,266 個物件版本分別指定讀回兩次，來源容器重啟 0 次。
- 測試用伺服器與短期角色皆為本機替身。8 GiB 已驗證上限與資源規則，未在該規格跑滿載。實際上線前須重新量測目前部署、核對平台配置與預算，另驗正式儲存。詳見[操作與回歸](volume-backups.md#從預檢選擇容量)。

## 3. 完成定義（Definition of Done）

一個工作項目只有在以下全部成立時才能標記 ✅：

- [ ] 對應的需求編號已存在於 [01](01-requirements.md)，驗收條件已滿足
- [ ] 架構、API、元件、安全文件已同步更新（若有影響）
- [ ] 實作符合 [08 開發規範](08-coding-standards.md)
- [ ] 有測試覆蓋，測試名稱或註解引用需求編號
- [ ] `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`、`scripts/check-docs.sh` 全部通過
- [ ] UI 變更：淺色／深色、寬度 360px、鍵盤操作皆已檢查
- [ ] 本文件的狀態欄已更新

## 4. 開發流程

1. **挑選工作項目**：從本文件取一個 ⬜ 項目，改為 🚧。
2. **閱讀規格**：讀對應需求、架構章節、API／元件規格。規格不清楚時先修文件，不憑猜測實作。
3. **開分支**：`feat/<工作項目編號>-<簡述>`，例：`feat/M2-01-tls-sni`。
4. **實作與測試**：依 [08 開發規範](08-coding-standards.md)。
5. **自我檢查**：執行 DoD 中的所有指令。
6. **PR**：使用 PR 範本，列出工作項目與需求編號，勾選文件遵循檢查表。
7. **審查**：審查者以文件為準檢查實作；與文件不符者退回。
8. **合併後**：更新本文件狀態為 ✅。

## 5. 風險追蹤

| 風險 | 影響 | 對策 | 負責里程碑 |
| --- | --- | --- | --- |
| 部署後被他人搶先登入成為 super admin | 高 | 部署後立即登入；M3 提供 `CALOUD_BOOTSTRAP_ACCOUNT` | M3 |
| docker.sock 等同 root | 高 | compose 政策、rootless Docker 建議、僅核准受信任 member | M1／持續 |
| CAFECA 簽章格式改變（ERC-7739） | 中 | 一律經 `isValidSignature` 驗證，不自行解析簽章 | M1 |
| 公開 RPC 不穩定（2026-12-06 曾回 500） | 中 | `CALOUD_CAFECA_RPC` 可指定自架節點；`CALOUD_CAFECA_RPC_FALLBACKS` 備用端點（M7-36） | M1 |
| ACME 速率限制 | 中 | 開發用 staging；網域須先驗證才申請；平臺子網域只用一張 wildcard 憑證 | M2／M4 |
| 執行任意用戶程式碼 | 高 | 控制面與 Runner 分機、gVisor、環境網路隔離（FR-OPS-11） | M4 |
| caloud.tw 未進 Public Suffix List 前用戶可互設 cookie（2026-12-06 確認尚未送審） | 中 | M7-33 送審；主控台維持在 cafeca.io，不受影響（ADR 0034） | M7 |
| 遷移後資料不一致或遺失 | 高 | 寫入凍結後最後同步；逐表雜湊與檔案清單比對全數通過才可切換；舊站保留 7 天可回退（FR-MIG-06～09） | M7 |
| 遷移過程傳輸個資 | 高 | 只連出的 agent、TLS 傳輸、平臺端加密保存、完成後依保留期刪除快照 | M7 |
