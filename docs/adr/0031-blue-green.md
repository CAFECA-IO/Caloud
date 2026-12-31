# ADR 0031：Production 藍綠發布

- 狀態：Accepted
- 日期：2026-12-06
- 需求：FR-ENV-01、FR-ENV-10
- 相關：[ADR 0018](0018-minimal-deploy.md)、[ADR 0021](0021-checks-quota-release.md)、[ADR 0024](0024-project-page.md)

## 背景

新版的取得、建置與發布前任務都在背景進行，舊版持續服務。但最後切換用 `docker compose up -d --wait`：Compose 先停舊容器再啟新容器，新版啟動期間網站中斷，大型服務（例如 Unimatrix inference）要數分鐘。

## 決策

### 1. 兩個 slot

- 「建置的服務」（compose 中有 `build`，由 Caloud 從儲存庫建置）有 A、B 兩個 slot；非建置的服務（資料庫、快取等映像）只有一份，切換時不動。
- **slot A**：主 compose 專案 `caloud-env-<環境>`，IP 為 `FIRST_HOST + n`（與現在相同）。
- **slot B**：另一個 compose 專案 `caloud-env-<環境>-b`，只含建置的服務，IP 為 `FIRST_HOST + 122 + n`。因此每個環境的服務上限由 244 改為 122。
  - 接上同一個環境網路（`external`）；
  - 具名 volume 指向主專案的 volume（`external`，名稱 `caloud-env-<環境>_<volume>`），兩個 slot 用同一份資料；
  - `depends_on` 只保留同為建置服務的項目。
- **名稱解析**：
  - 新 slot 的 `extra_hosts`：建置的服務指向新 slot 的 IP，非建置的服務指向原 IP。
  - 非建置服務的 `extra_hosts` 不會更新，所以它們不能依賴建置的服務（見 §3）。
- agent 在環境目錄的 `slot` 檔記錄目前的 slot（沒有這個檔＝A）。

### 2. 藍綠步驟（agent）

1. 取得、建置、發布前任務：與現在相同。
2. 啟動新 slot：
   - 新 slot 為 B：寫出 `compose.b.yml`、`caloud.override.b.yml`，執行 `docker compose -p <專案>-b … up -d --wait --remove-orphans`。
   - 新 slot 為 A：寫出主專案的檔案，執行 `docker compose … up -d --wait --no-deps <建置的服務>`，不碰非建置的服務。
3. agent 對新 slot 的對外服務 `IP:port` 探測 TCP 連線，最多 5 分鐘。
4. 回報 `EnvStatus running`，附上新的服務 IP。控制面更新 `public_ip` 並重載路由，流量立即切到新版，之後照常做 HTTP 健康檢查。
5. 寬限 20 秒讓舊連線結束，再移除舊 slot：
   - 舊 slot 為 B：`-b` 專案 `down`（不加 `-v`）；
   - 舊 slot 為 A：主專案 `rm -sf <建置的服務>`。
6. 第 2、3 步失敗時移除新 slot（舊 slot 為 A 時，也還原主專案的檔案），舊版不受影響，回報 `start` 階段失敗。控制面記為「舊版仍在執行」。

### 3. 改用先停後啟

控制面在部署前判斷策略，以 `EnvSpec.strategy`（`blue_green`｜`recreate`）與原因傳給 agent，並寫入部署紀錄。符合以下任一條件時改用先停後啟（現行的 `up -d --wait`）：

- 專案設定選了「一律先停後啟」（`projects.deploy_strategy = recreate`）；
- 這是環境的第一次部署，或環境目前不是運作中；
- 有建置的服務宣告 GPU：兩份同時執行會搶顯示記憶體；
- 解析時發現建置的服務把資料寫在本機檔案（`volume` finding，例如 SQLite 或 `.data/`）：兩版同時寫入會衝突；
- 有非建置的服務依賴建置的服務（`depends_on`、`links`，或環境變數值含 `<服務>:`、`//<服務>`、`@<服務>`）；
- 節點剩餘的可配置資源不足以再執行一份建置的服務（依宣告的資源用量計算）。

先停後啟時：如果目前在 slot B，先把 `-b` 專案 `down`（不加 `-v`），再以主專案 `up -d --wait --remove-orphans` 回到 slot A。

### 4. 其他操作

- **暫停、恢復**（ADR 0026）、**刪除**：同時處理 `-b` 專案；刪除時 `-b` 專案 `down`，不刪除 external volume，主專案 `down -v` 時一併刪除資料。
- **容器版本**（ADR 0023）：合併兩個專案的 `ps`。
- **驗證環境與 staging**：一律先停後啟。

### 5. 介面

- 設定分頁新增「部署策略」卡片，可選「自動（預設藍綠）」或「一律先停後啟」，並列出目前會改用先停後啟的原因。
- 紀錄分頁、部署流程卡與部署 API 顯示每次部署的策略與原因。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| 整個環境複製一份 | 最簡單 | 資料庫也要複製，資料不一致 |
| 同一個專案內以 `web__b` 等名稱並存 | 只有一個專案 | 要改寫 depends_on、volumes 等所有引用，容易出錯 |
| 在環境內加反向代理，以服務名稱轉發 | 非建置的服務也能跟著切換 | 多一層元件與延遲；之後再考慮 |
| **建置服務另用 `-b` 專案（採用）** | 不改用戶的服務名稱；資料共用；失敗時舊版完全不受影響 | 非建置服務依賴建置服務時改用先停後啟 |

## FR-ENV-25 自動換版修訂

藍綠第 3 步改為連續兩次 HTTP GET 就緒後才能交接。接受 2xx、3xx 及需驗證的 401、403，404、5xx、無回應及無效回應要重試，逾時清除候選。根路徑固定回 404 的 API 應設定可用的首個 smoke 路徑。Runner 缺少原槽設定時禁止擅自改成先停後啟。既有 production 專案在預設 auto 策略收到 push 時，若只能先停後啟、需遷移或入口異動，保留原服務並回報原因。明示 recreate、手動部署與首次啟動沿用既有策略。升級 Runner 後才具備 HTTP 切換檢查。

新版 Runner 已回報候選就緒後仍保留舊槽。控制面健康檢查及路由發布皆成功才開始寬限期。信號中斷或逾時保留舊槽。連續部署須檢查部署 ID，防止過期的清理任務移除重用中的槽位。預設自動換版遇舊 Runner 則保留舊版，待升級 Runner 後再部署。

支援確認的部署在 environments 暫存候選 IP、服務清單與部署 ID。控制面重啟仍探測候選，通過後以一次更新發布 IP、服務清單與版本。探測失敗清空候選、保留舊路由，通知 Runner 回復原槽。失敗與延遲的結果不得覆寫別次部署。
