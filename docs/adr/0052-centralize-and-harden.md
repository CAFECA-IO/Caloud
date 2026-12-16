# ADR 0052：集中管理與安全強化（控制層、儲存層、容器執行模組）

- 狀態：Accepted（2026-12-16 確認：crate 名稱 `caloud-control`、里程碑 M9、備份沿用主金鑰、capabilities 依實測決定、對帳只告警）
- 日期：2026-12-16
- 相關需求：NFR-SEC-04～07、NFR-REL-02、NFR-REL-03、NFR-QA-02、FR-OPS-34～38、FR-AUD-03、FR-AUTH-10、FR-APP-11、FR-APP-18
- 相關：[ADR 0008](0008-mcp-interface.md)（共用服務層）、[ADR 0012](0012-runner-crate.md)（agent）、[ADR 0015](0015-runner-sandbox.md)（環境沙箱）、[ADR 0033](0033-system-services.md)（系統服務）、[ADR 0036](0036-deploy-lifecycle.md)（部署任務）、[ADR 0050](0050-control-node-takeover.md)（主控節點接手）

## 背景

2026-12-16 盤點（commit `ed64bfd`）的結果：

- **`caloud-api` 佔全部程式的一半**（約 1.9 萬行）。服務層（`service.rs` 與 `service/`，約 1.35 萬行）除了權限與驗證，還裝著部署、遷移、搬移、IP、升級的流程。服務層沒有引用 axum，但和 HTTP、MCP、OAuth 在同一個 crate，邊界只靠慣例。
- **資料庫存取分散**：472 處 `sqlx::query`，461 處在 `caloud-api`，其中 `oauth.rs`、`auth.rs`、`certs.rs`、`tokens.rs` 這四個 HTTP 檔案直接寫 SQL。全部是執行時才檢查的字串。全專案只有 5 處交易。`FROM projects WHERE id = ?` 出現在 9 個檔案，擁有者檢查由各處自行處理。稽核（108 處呼叫）與動作不在同一筆寫入，寫入失敗只記 log。系統服務的 `.env`（`apps.env`）沒有加密（FR-APP-11 未完成）。
- **容器操作分散**：系統服務（`ComposeRunner`）與專案環境（`EnvRunner`）各有一套 compose 流程；docker 指令以字串陣列出現在約 70 處，另有 4 個各自的 `run` 輔助函式。臨時容器（建置、驗證、傳輸、自我檢查）各自決定旗標。
- **權限過大**：控制面容器掛著主機的 docker.sock，同一個行程同時是 Edge、API、MCP 與 OAuth。系統服務以 runc 執行，override 沒有收掉 capabilities，也沒有 `no-new-privileges`。agent 以 root 執行，systemd 單元沒有限制。
- **長流程以行程內的背景任務執行**（21 處 `tokio::spawn`），控制面重啟時各流程各自處理，做法不一。
- **沒有對帳**：沒有機制檢查實際的容器是否仍符合政策（FR-APP-09 的對帳未完成，Runner 端沒有對應的需求）。
- 已經做對、要保留的：值一律以參數綁定，沒有發現 SQL injection；權杖只存雜湊；GitHub、Cloudflare 與專案變數以主金鑰加密；機密以行程環境變數交給 compose，不落地；agent 收到 compose 會再驗一次政策；BuildKit 與輔助映像以 digest 固定；傳輸只接受標籤相符的 volume。

限制：維持單一執行檔（NFR-OPS-01）；不引入新的資料庫或外部服務；每一步都要能單獨上線、單獨回退。

## 決策

### 1. 控制層 crate

新增 `caloud-control`：服務層與 `AppState` 搬到這裡。`caloud-api` 只留 HTTP、MCP、OAuth、GitHub webhook 與靜態檔。

```
caloud ──► caloud-api ──► caloud-control ──► caloud-auth
                                        ├──► caloud-orchestrator ──► caloud-core
                                        ├──► caloud-proxy ─────────► caloud-core
                                        ├──► caloud-analyzer
                                        └──► caloud-core
```

- 錯誤型別分兩層：`caloud-control` 的錯誤不含 HTTP 概念，由 `caloud-api` 對應成狀態碼與 MCP 的 `isError`。
- `caloud-api` 不得直接使用 `sqlx`、`ComposeRunner` 或 agent 連線，只能呼叫 `caloud-control`。

### 2. 儲存層

`caloud-control::store`，依資料分模組：使用者與登入、系統服務、網域、專案、環境、節點、IP、驗證、OAuth、稽核。

- **只有儲存層可以呼叫 `sqlx`**（NFR-SEC-04）。`scripts/check-docs.sh` 加一條檢查；過渡期以白名單列出尚未搬完的檔案，只准減少。
- **權限做進介面**：讀取租戶資料的函式必須帶操作者，例如 `projects.get_for(actor, id)`；不是擁有者也不是 Admin 時回「找不到」。背景任務明確傳入系統身分。
- **交易**（NFR-REL-02）：跨資料表的寫入經 `store.tx(...)`。角色變更、機密變更、IP 分配與刪除的稽核寫在同一筆交易，稽核寫入失敗時整筆失敗；其他動作的稽核維持現行做法。
- **機密型別**（NFR-SEC-05）：加密值與權杖雜湊各用專屬型別，加解密與雜湊只在儲存層；型別不實作 `Serialize` 與 `Debug`。雜湊函式統一。`apps.env` 改為加密儲存（FR-APP-11）。
- **資料列與對外回應分開**：儲存層使用明確的欄位清單；對外的結構另外定義。
- **資料庫檔案**（FR-OPS-34）：檔案 0600、目錄 0700；以 `VACUUM INTO` 定時線上備份，以主金鑰加密後送到後台設定的 S3 相容儲存；啟動時與每日執行完整性檢查。
- **稽核不可改**（FR-AUD-03）：`audit_log` 以觸發器禁止 `UPDATE` 與 `DELETE`。
- **過期資料**（FR-AUTH-10）：定期清除過期的 session、nonce、OAuth 授權碼與權杖。

### 3. 容器執行模組

`caloud-orchestrator::docker`，控制面與 agent 共用。

- **操作以型別定義**：啟動與停止 compose 專案、執行臨時容器、檢視 volume、載入映像等；不再由呼叫端組字串陣列。逾時、中止、輸出上限、錯誤訊息清理與紀錄只實作一次。
- **只有執行模組與主機操作模組可以使用 `Command::new`**（NFR-SEC-06），同樣以 `check-docs.sh` 檢查。
- **臨時容器的安全範本**：預設 `--network none`、唯讀根檔案系統、`--cap-drop ALL`、`no-new-privileges`、資源上限、映像必須以 digest 指定；要放寬的呼叫端須明示並註明理由。
- **操作對象帶身分**：只接受驗證過的專案或環境識別；執行前核對資源的 `io.caloud.*` 標籤，不符即拒絕。
- **兩套 compose 流程合併**：`ComposeRunner` 與 `EnvRunner` 改為同一個執行模組的兩種設定。
- **系統服務加固**（FR-APP-18）：override 加上 `no-new-privileges`，並收掉用不到的 capabilities（清單以現有系統服務的實測結果決定）；特權 App 除外。
- **操作紀錄**（FR-OPS-36）：會改變狀態的操作記下觸發者、對象、結果與耗時。

### 4. 背景工作表

新增 `jobs` 資料表（種類、對象、目前步驟、參數、心跳、結果）（NFR-REL-03）。

- 長流程（部署、遷移、驗證、升級、搬移、staging）經同一個入口啟動。
- 同一個對象同時只有一個進行中的工作，以唯一索引保證，取代各流程自己的互斥檢查。
- 控制面啟動時，依工作種類決定接續或回復。
- 分兩步：先只登記、不改行為；再逐一搬移流程，從部署開始。`node_upgrades` 已是同樣的做法，最後併入。
- ADR 0050 的維護模式以這張表判斷「還有哪些工作在進行」，與 M7-68 一起設計。

### 5. 對帳與降權

- **容器對帳**（FR-OPS-35）：控制面（系統服務）與 agent（環境）定期比對實際容器與應有狀態：runtime、主機 port、標籤、資源上限、映像 digest。不符時只告警並顯示在後台，不自動停止容器。併同完成 FR-APP-09。
- **agent 降權**（FR-OPS-38）：systemd 單元加上 `ProtectSystem`、`ProtectHome`、`PrivateTmp` 與 capabilities 範圍。agent 仍能操作 docker，這一項只縮小破壞面。
- **對外行程不持有 docker.sock**（FR-OPS-37、NFR-SEC-07）：控制面主機另跑一個 agent，以現有的 agent 協定執行系統服務；控制面容器不再掛 docker.sock。這一項改變系統服務的執行方式，實作前另寫 ADR。

### 6. 測試

- `crates/caloud-api/tests/api.rs`（9,323 行）依領域拆成多個檔案，假的 Runner 與 Docker 放進共用模組。
- 權限矩陣測試：每種資源 × 每種角色（NFR-QA-02）。
- 每日在有 Docker 與 gVisor 的機器上執行政策逃逸案例與自我檢查（NFR-QA-02）。

### 7. 階段

| 階段 | 內容 | 依賴 |
| --- | --- | --- |
| 0 | 資料庫檔案權限與備份、稽核不可改、過期資料清除、`apps.env` 加密、系統服務加固、agent 降權、拆測試檔 | 無，可立即進行 |
| 1 | `caloud-control` 拆出；HTTP 層的 SQL 移入；儲存層骨架與 CI 檢查 | 階段 0 的拆測試檔 |
| 2 | 儲存層逐一搬移（先機密、登入與權杖、專案與環境的擁有權）；執行模組與臨時容器範本 | 階段 1 |
| 3 | 交易與稽核同筆、資料列與回應分開；兩套 compose 流程合併；工作表 | 階段 2；工作表與 M7-68 一起 |
| 4 | 容器對帳、操作紀錄、每日真實環境測試 | 階段 3 |
| 5 | 控制面主機改用 agent，移除 docker.sock | 另寫 ADR |

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| **在行程內劃清邊界：控制層 crate、儲存層、執行模組（採用）** | 維持單一執行檔；邊界由編譯器與 CI 強制；可分階段上線 | 搬移期間動到大量檔案；要挑沒有其他功能進行時做 |
| 維持現狀，只補個別漏洞 | 不動結構 | 權限、交易、旗標仍靠每個呼叫端記得；程式越多越難補 |
| 拆成多個行程或服務 | 行程層級的隔離 | 違反 NFR-OPS-01；多出部署與行程間通訊；目前的問題是行程內邊界，不是行程數 |
| 換成 PostgreSQL | 並行寫入、列層級權限 | 多一個要維運與備份的服務；現有問題與資料庫種類無關 |
| 以 Docker API（HTTP）取代 CLI | 型別較完整 | compose 的行為要自行重做（ADR 0001 已決定用 CLI）；不解決旗標分散的問題 |
| 以 socket proxy 限制 docker.sock | 改動小 | compose 需要的 API 範圍仍足以取得主機權限，只是多一層 |

## 影響

- **文件**：接受後更新 docs/02（crate 職責與相依規則、資料模型 `jobs`）、docs/05 §B（儲存層與執行模組是唯一入口）、docs/07（機密處理、臨時容器範本、系統服務 override）、docs/08（測試結構）。
- **程式**：`caloud-control` 的拆出與儲存層的搬移會動到大部分服務層檔案，期間其他功能的分支容易衝突；每個階段以獨立的 PR 進行。
- **行為改變**：敏感動作在稽核寫入失敗時會失敗；系統服務收掉 capabilities 後，部分現成映像可能無法啟動，上線前要以現有的系統服務實測。
- **已確認**（2026-12-16）：
  1. crate 名稱為 `caloud-control`。
  2. 工作項目放在新的里程碑 M9。
  3. 資料庫備份沿用主金鑰加密，不另設備份金鑰；還原備份需要同一把主金鑰，主金鑰的離線備份因此更重要。
  4. 系統服務要收掉哪些 capabilities，以現有系統服務的實測結果決定（M9-04），結果寫進 docs/07。
  5. 對帳發現不符時只告警，不自動停止容器。
