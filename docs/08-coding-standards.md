# 08 開發規範

> 版本 0.1 · 狀態：Accepted · 相關：[03 開發計劃](03-development-plan.md)、[05 通用元件](05-components.md)

## 1. Rust

### 1.1 工具與版本

- Rust stable，MSRV 見 `Cargo.toml` 的 `rust-version`
- 依賴版本統一在 workspace `[workspace.dependencies]` 宣告，crate 內只寫 `xxx.workspace = true`
- 新增依賴需在 PR 說明理由；優先選擇維護活躍、無 `unsafe` 疑慮的 crate；只開需要的 feature

### 1.2 風格

| 規則 | 說明 |
| --- | --- |
| 格式 | `cargo fmt`（`rustfmt.toml`：`max_width = 140`） |
| Lint | `cargo clippy --all-targets -- -D warnings` 零警告 |
| 模組 | 一個檔案一個主題；crate 相依方向依 [02 §2](02-architecture.md#相依規則不可違反) |
| 命名 | 型別 `PascalCase`、函式 `snake_case`、常數 `SCREAMING_SNAKE_CASE`；稽核 action 為 `<資源>_<動詞>` |
| 註解 | 公開項目寫 `///` 文件註解（繁體中文）；實作需求時註明編號，例：`// Info: (20261219 - Luphia) FR-AUTH-02：不論成功與否都作廢` |
| `unsafe` | 禁止（`#![forbid(unsafe_code)]`） |
| `unwrap` / `expect` | 僅限測試與「程式啟動時、失敗即應中止」的情況，並附理由 |

#### 註解格式（NFR-QA-03）

- 依 iSunFA Annotation，使用「類型: (YYYYMMDD - 作者) 訊息」。日期與作者記錄本次撰寫或整理註解的人員與時間，保留原有需求編號。
- 只用 `Info:` 說明設計或修改原因、`ToDo:` 標記待辦、`Deprecated:` 標記待移除程式。發布前完成待辦並移除棄用內容。多行棄用區段以具日期作者的 `Deprecated:` 加 `[start]` 開始，以 `Deprecated: [end]` 結束。
- 保留各語言的註解符號。Rust 使用 `//`、`///`、`//!`，腳本與設定使用 `#`。空白分隔行不需標籤。JS／CSS 多行區塊只在首個內容行標示一次，例如

```js
/**
 * Info: (20261219 - Luphia)
 * FR-UI-02 停止輪詢，避免離開頁面後持續發送請求。
 */
```

- 保留工具指令（如 shebang、ShellCheck）、可直接取消註解的設定、產生檔、第三方原始碼與既有 SQL migration（§1.4）。字串資料與測試樣本維持原文。

### 1.3 錯誤處理

- 函式庫 crate（core／auth／orchestrator／proxy）：可預期錯誤用 `thiserror` 定義列舉；其他用 `anyhow::Result`
- `caloud-api` handler 一律回傳 `ApiResult<T>`，錯誤轉為 `ApiError`（[05 §B](05-components.md#b-後端共用模組)）
- 給使用者看的訊息依 [04 §5.5](04-design-language.md#55-錯誤訊息)，繁體中文
- 不吞錯誤：忽略錯誤時（`let _ =`、`.ok()`）必須有註解說明為何安全

### 1.4 資料庫

- 一律使用參數綁定（`.bind()`），**禁止**字串拼接 SQL
- 使用 runtime 查詢（`sqlx::query`／`query_as`），不依賴編譯期連線資料庫
- Schema 變更：新增 `migrations/NNNN_描述.sql`，已發布的 migration 不得修改
- 需要原子性的操作優先用單一陳述式（`INSERT … ON CONFLICT … RETURNING`），其次用 transaction

### 1.5 非同步與外部指令

- 只用 tokio；不在 async 中做阻塞 I/O
- 執行外部指令只能透過 `ComposeRunner`；參數以 `.arg()` 傳遞，不經 shell
- 背景作業用 `tokio::spawn`，作業內的錯誤必須寫入狀態或 log，不可遺失

### 1.6 Log

- 使用 `tracing`；欄位用結構化形式：`tracing::info!(app = %id, "deployed")`
- 層級：`error` 需人處理、`warn` 異常但可自癒、`info` 狀態變化、`debug` 除錯
- 不記錄機密（[07 §4](07-security.md#4-機密處理)）

## 2. 測試

| 層級 | 位置 | 要求 |
| --- | --- | --- |
| 單元 | 各 crate `#[cfg(test)] mod tests` | 每個 FR 至少一個測試；純函式（policy、hash、路由正規化）必須有 |
| 整合 | `crates/caloud-api/tests/` | 啟動真實 router，外部依賴以替身取代：模擬 CAFECA 錢包（設定、RPC、代稱）與 DoH 伺服器、`CALOUD_DOCKER_BIN` 指向替身腳本（M1-14） |
| 端到端 | 手動驗收清單 | 里程碑出場前於測試主機執行 |

- 測試名稱描述行為：`first_login_becomes_super_admin`
- 測試註解引用需求：`// Info: (20261219 - Luphia) FR-AUTH-03`
- 密碼學相關需有外部參考實作的測試向量（例：EIP-712 與 viem 交叉比對）
- 測試不可依賴網路或真實 Docker（整合測試以介面替身）
- FR-OPS-18 的 relay 整合測試使用真實回環連線，驗證目的 IP、共用、專屬與未分配狀態。macOS 使用內建的 `127.0.0.1` 和 `::1`，不需設定額外 IP。Linux 保留同一萬用監聽位址接收不同 IPv4 目的 IP 的驗證。

### 驗證報告與概況回歸驗收（FR-RPT-05、FR-CI-08）

1. 在進行中的驗證選擇「新增」、展開程式碼、上捲並選取 log 文字。跨過至少兩次輪詢及一次斷線重試，確認頁面未重新顯示骨架，篩選、選取、展開與閱讀位置保留。
2. 使用鍵盤暫停、繼續與回到最新，確認累積新行提示與最近 500 行一致，驗證完成停止輪詢。以深淺主題和 360px 寬度檢查水平溢出。
3. 在概況展開部署 log 並上捲，同時更新驗證計時，確認焦點與閱讀位置不變。舊版網段錯誤須顯示平台處理方式，重複行僅顯示一次。
4. 模擬 Docker 占用 /23、重試成功、連續衝突及銷毀後殘留網路，檢查改配上限、阻擋發布與保留索引。

### LogView 回歸驗收（FR-APP-19）

在專案 Logs 分頁和系統服務抽屜使用模擬資料，不需連線到 Runner。驗收時保持專案驗證進行中，讓頁首與 Logs 同時輪詢。

1. 載入 1,000 行，依序回傳相同資料與新行。確認沒有重建捲動區、搜尋欄與未過期的行，跟隨時只在末尾增加新行。重疊資料中的堆疊追蹤不應重複出現。
2. 往上捲、反白文字、搜尋並用鍵盤切換符合項目。跨兩輪更新後，焦點、反白、搜尋游標及捲動位置仍在原處。「回到最新」應顯示符合篩選的新行數，按下後才跟隨新行。重複測試達 5,000 行上限時的行為。
3. 請求途中暫停更新，再讓回應抵達。確認畫面不變，繼續更新後能補上新行。快速切換時間範圍時，較舊的回應不得覆蓋新的結果。暫時中斷後保留舊資料並自動重試。
4. 檢查淺色、深色與 360px 寬度，確認無頁面橫向溢出，容器選擇、複製、下載、暫停及回到最新均可用鍵盤操作。

## 3. 前端

| 規則 | 說明 |
| --- | --- |
| 架構 | 原生 HTML／CSS／JS，無建置步驟、無框架；Design System 在 `web/ds/`，頁面只組合元件（[ADR 0006](adr/0006-design-system-files.md)） |
| 樣式 | 只用 [04](04-design-language.md) 的 Token 與 [05](05-components.md) 的 class；`index.html` 不得有 `<style>` 或 `style` 屬性 |
| 外部資源 | 只允許載入 CAFECA 錢包的 `cafeca-connect.js`；不使用其他 CDN |
| 安全 | 動態內容一律 `esc()`；不使用 inline 事件屬性（`onclick="…"`）、`eval`、`alert`／`confirm` |
| 共用函式 | 使用 [05 §A.4](05-components.md#a4-前端共用函式web-dsuijs全域-ui)，不重複實作 |
| 新元件 | 先寫入 05，再實作於 `components.css`，並加入 `/styleguide` |
| 調色 | 修改語意色後重新驗證對比（[04 §2.4](04-design-language.md#24-對比驗證)） |
| 文案 | 依 [04 §5](04-design-language.md#5-文案) |

## 4. Git 與 PR

### 4.1 分支

- `main`：可部署狀態，受保護，只能經 PR 合併
- 功能：`feat/<工作項目>-<簡述>`；修正：`fix/<簡述>`；文件：`docs/<簡述>`

### 4.2 Commit

[Conventional Commits](https://www.conventionalcommits.org/)，描述用繁體中文或英文皆可：

```
feat(proxy): 支援 WebSocket 轉發 (FR-DOM-06)
fix(auth): nonce 過期判斷差一秒
docs: 新增 ADR 0006
```

類型：`feat`、`fix`、`docs`、`refactor`、`test`、`chore`、`ci`。scope 為 crate 名稱去掉 `caloud-` 前綴，或 `web`、`deploy`。

### 4.3 PR

- 使用 `.github/pull_request_template.md`（NFR-QA-03），依序填寫 DEVELOP、Related Issues、Checklist、UML Diagrams、Additional Notes。列出工作與需求編號、新增項目數量、高風險變更與驗證結果，逐項確認文件遵循檢查表
- 一個 PR 一個工作項目；文件變更與程式碼變更同一個 PR
- CI 全綠才能合併；安全相關變更依 [07 §5](07-security.md#5-安全相關變更的審查要求) 需兩位審查

## 5. 本機檢查指令

```bash
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
scripts/check-docs.sh
```

### 共用 Log Viewer 驗收（FR-UI-20）

以 `node scripts/test-log-viewer.mjs` 在本機 Chrome 執行離線回歸。可用 `CHROME_BIN` 指定執行檔。

1. 在容器、最新部署、驗證報告、發布、歷史部署抽屜、系統服務和健康時段逐一檢查。以多行長文上捲，展開、調整字級再按 Esc，確認仍在原行，捲到最新時維持跟隨。
2. 暫停後送入新行，檢查既有文字、搜尋與篩選不變，複製與下載僅包含當前篩選的已顯示資料。繼續後確認沒有重複行。切換來源及時段時不得混用其他執行資料。
3. 在 360px、桌面、深淺色與鍵盤模式確認控制列可用，收合後焦點回到展開按鈕，抽屜保持開啟。

### 閱讀與參數回歸（FR-UI-20、FR-UI-21）

- 離底 40px 展開時若可捲動範圍不足，保留原行和行內偏移，直到使用者捲動或切換資料。收合及縮放往返後誤差不超過 1px。
- 使用與正式版本一致的 15 分鐘樣本，遵循 ADR 0058。超額時顯示缺口且不自動填值。切換服務、輪詢、取消預覽保留草稿，版本或原值改變時阻擋舊草稿。試驗沿用單服務 staging API。比較時使用兩環境的容器狀態、重啟與 OOM，還原需明確確認重部署相同版本。
- FR-ENV-02、FR-ENV-12 整合測試須等候路由生效與部署成功紀錄可見，分別驗證對外路由及預備部署資格。

## 復原演練測試（FR-ENV-06、FR-ENV-26）

用合成卷、臨時隔離儲存和測試工作階段，覆蓋版本、權限、竄改、過期與清理。測試中不得使用 production 資料和金鑰。相依交接測試要同時檢查兩個槽位的 IP、就緒前後順序、失敗回復和固定服務不變。

### FR-ENV-06、FR-DOM-04 首次啟用驗證

以合成資料覆蓋檔案權限、建置排除、授權縮限、跨專案與排程、預檢與擷取隔離、重複請求和額度。以本機代理區分尚未註冊、路由變更、持續離線與上游 502。跨卷測試須包含逐檔正確但站台檢查點不同的反例，禁止接觸實站資料。

### FR-ENV-06 短期角色回歸

本機回環 STS 和版本化 S3 替身檢查簽署欄位、條件政策、角色混用、過期、並行換發、撤銷、禁止重送與額度。測試專用 HTTP 通道以 `cfg(test)` 隔離，不讀本機 AWS 設定或建立外部資源。


### 活躍鏈跨卷檢查點

FR-ENV-06 變更線上快照、MDBX 格式或 CAFECA 站台資料結構時，須測試活躍寫入、不同世代、錯誤歷史、缺件及冷副本重驗，並保留舊格式的測試。

FR-ENV-06 的代理與控制面分別核對區塊標頭。控制面直接使用工作區既有 Alloy 系列的 `alloy-rlp`，限制長度與欄位數，核對高度及取樣時間。


FR-ENV-26 單一寫入者的失敗測試應包括派工中斷、尚在健康檢查時的過早回復、部署識別錯誤、與其他維護衝突，以及確認回復後的原版設定與狀態。

## FR-OPS-50 跨站見證驗收

測試須覆蓋回覆遺失、站點競爭、錯誤末端、遺漏紀錄、憑證輪替、回滾、舊站回線與拒絕降級。隔離鏈只用拋棄式資料。

## FR-OPS-51 固定節點驗收

排程要覆蓋同時驗證、清理未完成、峰值超額、備份占用、備份候選遭阻擋、並行換版、失敗保留舊槽及原機保留。

FR-OPS-51 另驗健康檢查至實際回收間的並行准入、拒絕與回復、未發布、移除失敗、過期及重複回執、重連後補報，並驗一般租戶擴容時的 CPU 及記憶體預留與遷移路徑。

FR-OPS-51 跨版檢查包括缺回執重查、錯誤的發布位址、錯誤的切換編號、已停止或未標示的容器、尚未確認發布及併發重送。核對舊版升級例外不適用於新工作。

### FR-ENV-06 大容量回歸

驗證舊格式相容性、超額一位元組、低餘裕、原子預約與釋放、活躍與非活躍卷變動、跨 32 位元的完整擷取及還原。大型演練只用隔離合成資料。
