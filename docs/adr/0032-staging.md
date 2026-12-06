# ADR 0032：Staging 環境、休眠與喚醒

- 狀態：Accepted
- 日期：2026-12-06
- 需求：FR-ENV-02、FR-ENV-05、FR-MCP-12
- 相關：[ADR 0024](0024-project-page.md)、[ADR 0026](0026-project-pause.md)、[ADR 0031](0031-blue-green.md)

## 背景

FR-ENV-02 要求 staging：12 字元子網域，可隨選部署任一已驗證的版本，閒置 2 小時休眠，下次請求喚醒。M7 的出場條件也要求 Claude Code 只用 MCP 就能把修好的版本部署到 staging。

## 決策

### 1. 環境

- 每個專案最多一個 staging 環境，種類 `staging`、12 字元子網域、使用 staging 網域池，第一次部署時建立。
- **能部署的版本**：只能部署通過驗證的 commit，使用那次驗證時的設定（與「部署指定版本」相同，ADR 0024）；曾成功上線 production 的版本也可以。admin 可帶 `force` 部署未通過驗證的 commit，使用目前確認的設定，寫稽核。
- **部署方式**：一律先停後啟（staging 不保證零停機，也不佔兩倍資源）；不更新 GitHub Deployments。
- **暫停專案**（ADR 0026）只影響 production；staging 可另外刪除。
- **資料**：volume 與 production 分開；刪除 staging 時一併刪除。

### 2. 變數

- staging 先使用 production 的用戶變數，再以 staging 的同名變數覆寫。
- 平臺產生的資料庫密碼依環境各自產生。
- 環境變數 API 的 `env=staging` 列出時，每個變數另標示 `inherited`：值來自 production、staging 沒有覆寫。

### 3. 休眠與喚醒

- **記錄請求**：Edge 記錄每個主機名稱最近一次收到請求的時間，只存在記憶體。控制面每分鐘把 staging 環境的時間寫入 `environments.last_request_at`。
- **休眠**：每 5 分鐘找出符合以下條件的 staging，改為 `sleeping` 並送出 `Stop`（同暫停，保留容器、volume 與節點預留量）：
  - 狀態為 running；
  - 沒有進行中的部署；
  - 最後一次請求早於 `CALOUD_STAGING_IDLE_SECS`（預設 7200 秒；沒有紀錄時以上線時間計）。部署完成時把最後一次請求的時間重設為上線時間，避免舊的紀錄讓剛部署的 staging 立刻休眠（2026-12-07 修正）。
- **喚醒**：
  - 路由保留並帶 `sleeping` 旗標。Edge 收到請求時通知控制面（每個主機名稱 30 秒內只通知一次）；控制面把環境改為 `waking` 並送出 `Start`，agent 回報後改回 running。
  - Edge 最多等 25 秒：醒了、而且 App 已經可以連線（容器啟動後 App 可能還沒開始監聽）就照常轉發；還沒醒就回 `503`，附 `Retry-After: 5`，以及會自動重新整理的「正在喚醒測試環境」頁面，頁面不含環境的任何資訊。

### 4. API、介面與 MCP

- **API**：
  - `POST /api/projects/{id}/staging` `{ commit, force? }` → `202 Staging`；
  - `DELETE /api/projects/{id}/staging` → `204`；
  - `GET /api/projects/{id}` 多 `staging` 區塊（未建立為 null）；
  - 部署紀錄的 `env` 可分辨環境，另加 `kind`（production／staging）。
- **介面**：
  - 概況新增 Staging 卡：版本、狀態（運作中／休眠中／喚醒中／部署中／失敗）、網址、上次請求時間，以及「部署到 staging」（選擇通過驗證的版本）與「刪除 staging」（需確認）；
  - 紀錄分頁的每個通過驗證的版本可以「部署到 staging」；
  - 環境變數分頁可切換 production／staging。
- **MCP**：
  - 個人 API 權杖新增 `deploy_staging`（`project_id`、`commit`；只能部署通過驗證的版本，稽核 `via=mcp`）；
  - 專案唯讀金鑰維持只讀；
  - `get_project_status` 多 `staging` 欄位。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| staging 變數完全分開 | 不會誤用 production 的金鑰 | 每個專案都要重填一次 |
| **沿用 production、可覆寫（採用）** | 立即可用；需要不同值時再覆寫 | staging 會用到 production 的第三方金鑰，需在介面說明 |
| 休眠時刪除容器 | 釋放磁碟 | 喚醒要重新建立，時間長 |
