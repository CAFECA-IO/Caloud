# ADR 0034：主控台網域維持分開，caloud.tw 送審 Public Suffix List

- 狀態：Accepted
- 日期：2026-12-06
- 相關需求：FR-AUTH-05、FR-OPS-03
- 相關：[ADR 0010](0010-platform.md)、[ADR 0017](0017-github-app-public-console.md)、[ADR 0030](0030-switch-account-qr-login.md)

## 背景

評估把主控台 `caloud.cafeca.io` 併入產品網域 `caloud.tw`，讓品牌只剩一個網域。

**現況**：三者都由同一台 Edge 服務，`*.caloud.tw` 已有 wildcard 憑證。

| 網域 | 用途 |
| --- | --- |
| `caloud.tw`、`www.caloud.tw` | 介紹頁（系統服務 `caloud-tw-site`） |
| `*.caloud.tw` | 用戶環境（production、staging、驗證） |
| `caloud.cafeca.io` | 主控台、REST API、MCP、GitHub webhook、Runner 連線 |

**Public Suffix List（PSL）**：瀏覽器用 PSL 判斷「同一個網站」的範圍。2026-12-06 檢查的結果：

- PSL（2026-12-05 版）的 `.tw` 區段沒有 `caloud.tw`；
- PSL repo 沒有相關 PR；
- `_psl.caloud.tw` 沒有 TXT 紀錄（送審的必要條件）。

ADR 0010 計畫的送審還沒做。所以目前瀏覽器把所有 `*.caloud.tw` 視為**同一個網站**：用戶 App 之間可以互設 `Domain=.caloud.tw` 的 cookie。

**主控台的 session cookie**：`caloud_session`，HttpOnly、Secure、SameSite=Strict、只限目前主機（沒有 Domain）。寫入 API 另外檢查 `Origin` 必須等於 `CALOUD_PUBLIC_ORIGIN`（guard.rs）。

## 評估

### 主控台搬到 `*.caloud.tw` 的風險（PSL 生效前）

| 風險 | 主控台在 cafeca.io（現況） | 主控台在 console.caloud.tw |
| --- | --- | --- |
| CSRF | 跨站，SameSite=Strict 擋住；Origin 檢查是第二道 | 同站，SameSite 不擋，只剩 Origin 檢查 |
| Cookie 注入 | 用戶 App 碰不到 | 用戶 App 設 `Domain=.caloud.tw; caloud_session=<攻擊者的 session>`，瀏覽器會帶給主控台，受害者以攻擊者的身分操作，例如把私有儲存庫匯入攻擊者的帳號 |
| 釣魚 | 主控台與用戶內容在不同網域 | 同一個網域，用戶 App 更容易偽裝成主控台 |

### 搬家的其他成本

| 項目 | 影響 |
| --- | --- |
| 登入 | CAFECA 簽章綁定 origin，所有人要重新登入 |
| GitHub App | callback、setup、webhook 網址都要在 GitHub 後台更改 |
| MCP | 用戶的 Claude 設定與專案唯讀金鑰的範例寫死 `caloud.cafeca.io/mcp`；MCP 用戶端不一定跟隨 POST 的轉址，舊網址要並行服務 |
| Runner | `agent.env` 的 server URL 要改 |
| 程式 | 控制面目前只認一個 `public_origin`，過渡期要同時接受兩個 |

### 方案

| 方案 | 改動 | 安全性 |
| --- | --- | --- |
| A. 維持分開 | 無 | 最好 |
| B. caloud.tw 只當入口：介紹頁放「登入主控台」，`caloud.tw/console` 轉址到主控台 | 很小 | 不變 |
| C. 主控台改到 `console.caloud.tw`，用戶環境不動 | 中 | PSL 生效前不安全；生效後可接受 |
| D. 主控台與介紹頁在 caloud.tw，用戶環境移到另一個網域（如 github.com 與 github.io） | 大：新網域、現有環境網址改變 | 最乾淨 |

## 決策

1. **主控台維持在 `caloud.cafeca.io`**（ADR 0010 不變）。
2. **送審 PSL（M7-33）**：把 `caloud.tw` 加入 PSL 的私人網域區段，讓每個 `*.caloud.tw` 成為獨立的網站。這是用戶之間 cookie 隔離本來就需要的，與是否合併無關。
   - 設定 `_psl.caloud.tw` TXT，值為 PR 網址；在 publicsuffix/list 開 PR。依 PSL 規範說明用途：多租戶平臺，用戶內容在子網域。
   - 確認網域註冊有效期符合 PSL 要求（剩餘至少 2 年）。
   - 合併後，各瀏覽器要數週到數月才會更新；在 docs/07 記錄生效時間。
   - caloud.tw 根網域與 `www` 仍是介紹頁；生效後，它們與用戶環境互為不同的網站。
3. **Session cookie 加 `__Host-` 前綴（M7-34）**：
   - HTTPS 時改名為 `__Host-caloud_session`，瀏覽器保證它只能由同一個主機、以 Secure、`Path=/`、不帶 Domain 設定，其他子網域無法覆寫；
   - QR 登入的 `caloud_relay` 同樣改為 `__Host-caloud_relay`；
   - 本機 HTTP 開發（`public_origin` 不是 https）維持原名稱，因為 `__Host-` 必須 Secure；
   - 部署時舊 cookie 失效，所有人要重新登入一次；登出時一併清除舊名稱的 cookie。
4. **之後再評估**：
   - PSL 生效後，如果仍想統一品牌，再評估方案 C 或 D，另開 ADR；
   - 方案 B 的入口屬於介紹頁內容，可以隨時做，不列入本 ADR 的工作項目。

## 影響

- **文件**：
  - docs/03：新增 M7-33、M7-34，風險表的 PSL 一列指向 M7-33；
  - docs/07：session 一列加上 `__Host-` 前綴，平臺網域一列記錄 PSL 狀態。
- **程式（M7-34）**：
  - `auth.rs`：cookie 名稱依 `public_origin` 決定，登入、登出、讀取都用同一個函式；
  - QR 登入的 relay cookie 同上；
  - 整合測試涵蓋 https 設定時的名稱與屬性，以及登出時清除舊 cookie。
- **維運（M7-33）**：DNS TXT 與 PSL PR 由維運者（網域擁有者）送出；Caloud 程式不變。
