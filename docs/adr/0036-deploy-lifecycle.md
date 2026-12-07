# ADR 0036：系統服務部署互斥、逾時與部署輸出；控制面重新啟動後接續環境部署

- 狀態：Accepted
- 日期：2026-12-08
- 相關需求：FR-APP-05、FR-APP-08、FR-APP-09、FR-APP-17、FR-ENV-12
- 相關：[ADR 0011](0011-runner-websocket.md)、[ADR 0018](0018-minimal-deploy.md)、[ADR 0033](0033-system-services.md)

## 背景

2026-12-07 boltchain-mainnet（Git 來源、特權、從原始碼建置的系統服務）卡在 `deploying` 超過 20 分鐘：

- 主機上同時有兩個 `docker compose up --build` 在執行（兩次部署請求各自啟動一個背景任務）；
- 兩個都已超過 `--wait-timeout 300`：這個參數只管容器啟動後的等待，不包含建置，整個部署沒有總時限；
- 失敗時 `last_error` 是 `docker compose` 的整段 stderr，成功或卡住時看不到任何建置輸出；
- App 被刪除時，執行中的 `docker compose` 不會停止，仍可能把容器建立回來。

M7-41 已讓控制面重新啟動時把留在 `deploying` 的 App 改為 `failed`，但專案環境（`environments`）沒有對應處理：

- agent 回報部署結果的通道在每次重新連線時重建，控制面重新啟動期間送出的 `env_status` 會遺失，環境停在 fetch／build／start 階段，直到 40 分鐘後才視為中斷；
- 健康檢查（stage `health`）由控制面的背景任務執行，控制面重新啟動後沒有人接手，環境停在 `deploying`，部署紀錄停在 `in_progress`。

## 決策

### 系統服務（App）

1. **部署互斥（FR-APP-08）**：開始部署時以一個條件更新把狀態改為 `deploying`（`WHERE status != 'deploying'`），沒有更新到就回 `409`「App 正在部署，請等目前的部署完成，或先停止 App。」。部署中的 App 也不能更新設定（`PUT` 回 `409`），避免 Git 來源在建置中被重新取得。
2. **停止與刪除會中止部署（FR-APP-05）**：控制面記錄每個 App 執行中的部署任務；停止或刪除時先中止該任務，`docker compose` 子程序隨之結束（`kill_on_drop`），再執行 `stop`／`down`。
3. **部署總時限（FR-APP-17）**：拉取映像、建置、啟動與等待合計超過 `CALOUD_APP_DEPLOY_TIMEOUT_SECS`（預設 1800 秒）時中止，狀態改為 `failed`，`last_error` 為「部署超過 N 分鐘沒有完成，已中止。」。已經啟動的容器不另外處理，由重新部署或停止收拾。
4. **部署輸出（FR-APP-17）**：每次部署的 `docker compose pull`／`up` 輸出（stdout 與 stderr）寫入 `data/apps/<id>/deploy.log`，每次部署覆寫：
   - `GET /api/apps/{id}/logs?source=deploy`、MCP `get_app_logs` 的 `source: "deploy"` 讀取最後 N 行；
   - 失敗時 `last_error` 只保留輸出的最後 20 行（最多 2000 字），不再存整段 stderr；
   - 介面的 Logs 分頁可切換「容器 log／部署輸出」，App 為部署中或失敗時預設顯示部署輸出。

### 專案環境

5. **agent 回報不因重新連線遺失**：agent 回報的通道（部署階段、結果、log、驗證）改為整個 agent 程序共用一個，斷線期間的回報暫存，重新連線並註冊後依序送出；送出失敗的那一則保留到下次連線再送。agent 本身重新啟動時仍會遺失，維持 40 分鐘後視為中斷的既有行為。
6. **啟動時接續健康檢查**：控制面啟動時，對 stage 為 `health`、沒有錯誤、狀態為 `deploying` 或 `running` 且已有服務 IP 的環境重新開始健康檢查（等待時間重新計算）。agent 的通道還沒連上時，探測會持續重試到時限為止。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| **條件更新取得部署權（採用）** | 不需要額外的鎖表；重新啟動時由 FR-APP-09 釋放 | 檢查與更新之間的設定更新仍有極短的競爭窗口 |
| 後到的部署排隊 | 不用使用者重試 | 排隊狀態要另外保存與顯示；系統服務很少需要連續部署 |
| 只用 `--wait-timeout` | 不用改程式 | 不包含建置時間，這次事件就是建置卡住 |
| 部署輸出存資料庫 | 查詢方便 | 建置輸出可達數 MB，SQLite 不適合；檔案已在 App 目錄 |
| 控制面重新啟動時把進行中的環境部署一律判為失敗 | 簡單 | agent 仍在建置，結果會被丟掉，等於白做；健康檢查可以直接接續 |

## 影響

- docs/01：FR-APP-08 改寫；新增 FR-APP-17。
- docs/02：§5 部署流程補充互斥、總時限、部署輸出；Runner 回報通道與啟動時接續健康檢查。
- docs/03：M2-05 ✅（由 M7-42 完成）；新增 M7-42。
- docs/06：App 的 `PUT`、`deploy` 回 `409`；`stop`、`DELETE` 會中止部署；`logs` 新增 `source`；MCP `get_app_logs` 新增 `source`。
- README：新增 `APP_DEPLOY_TIMEOUT_SECS`。
- 程式：
  - `caloud-orchestrator`：`deploy` 輸出寫入 `deploy.log`、子程序 `kill_on_drop`、`deploy_log` 讀取；
  - `caloud-api`：`claim_deploy`、部署任務登錄與中止、總時限、`app_logs` 的 `source`、啟動時 `resume_health_checks`；
  - `caloud-runner`：回報通道移到 `run()`，跨重新連線保留；
  - 整合測試：部署中再部署與更新回 `409`；`source=deploy` 讀取部署輸出；啟動時接續健康檢查。
