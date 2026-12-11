# ADR 0044：自動產生秘密變數的值

- 狀態：Accepted
- 日期：2026-12-11
- 相關需求：FR-ENV-20、FR-ENV-05
- 相關：[ADR 0019](0019-project-vars.md)（秘密變數）、[ADR 0024](0024-project-page.md)、[ADR 0032](0032-staging.md)

## 背景

ADR 0019 只為 `CALOUD_DB_PASSWORD` 自動產生值：解析器為附加資料庫寫入 `${CALOUD_DB_PASSWORD}`，第一次部署時以 CSPRNG 產生。其他「隨機就好」的秘密，例如 `JWT_SECRET`、`SESSION_SECRET`、`ENCRYPTION_KEY`，用戶要自己在別處產生後貼上，容易用弱值或在不同環境重複使用同一個值。

## 決策

### 1. 命名慣例：`${CALOUD_GEN_<名稱>}`

- compose（`.caloud/compose.yml`、儲存庫的 compose，或確認頁編輯的 compose）中以 `${CALOUD_GEN_<名稱>}` 或 `$CALOUD_GEN_<名稱>` 引用的變數，第一次部署時自動產生。`<名稱>` 為 `[A-Z0-9_]+`，至少 1 字元。
- 值：32 字元 `A-Za-z0-9`（約 190 bits），以 CSPRNG 產生，主金鑰加密保存，`generated = 1`。
- 與 `CALOUD_DB_PASSWORD` 相同的處理：
  - production 與 staging 各自產生，staging 不沿用 production 的值；
  - 只經 compose 內插取得（例如 `JWT_SECRET: ${CALOUD_GEN_JWT_SECRET}`），不另外注入建置的服務；
  - 驗證環境每次產生新值，不寫入資料庫；
  - 確認的解析列為「平臺產生」，部署前顯示「首次部署時產生」。
- 用戶不能以一般的設定或清除修改（`CALOUD_` 前綴保留給平臺），但可以明確要求**重新產生**（§2）。`CALOUD_DB_PASSWORD` 不能重新產生：資料庫 volume 以它初始化，改了會無法登入。

### 2. 「產生隨機值」

- `POST /api/projects/{id}/vars/generate { env, name, length? }`：以 CSPRNG 產生 `length` 字元（16～128，預設 32）的 `A-Za-z0-9` 值並保存。
- 一般名稱：存為**用戶變數**（`generated = 0`），之後可以照常更新或清除；production 的值照常由 staging 沿用（ADR 0032）。
- `CALOUD_GEN_*` 名稱：重新產生平臺值（`generated = 1`）。
- 值和其他秘密變數一樣只寫不讀，回應、稽核與 log 都不含值。外部系統需要同一個值時，用戶應自行產生後以一般方式設定。
- 每次產生 `vars_rev` 加 1，重新部署後生效；稽核 `project_vars`，細節為 `generate <名稱>`。

### 3. 不依名稱猜測

不依名稱（`*_SECRET`、`*_KEY`）自動產生：像 `STRIPE_SECRET_KEY` 是第三方給的金鑰，隨機值會讓服務無聲地失敗。由用戶以 §1 或 §2 明確選擇。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| **命名慣例＋產生按鈕（採用）** | 寫在 compose 就自動處理；沒有改 compose 的專案也能一鍵產生 | 兩條路徑 |
| 只有產生按鈕 | 最簡單 | 每個環境、每個新專案都要手動按 |
| 依名稱自動產生 | 不必操作 | 會替第三方金鑰填入錯的值 |
| 產生後顯示一次值 | 可以複製到外部系統 | 違反只寫不讀；需要外部同值時用戶自行設定即可 |

## 影響

- docs/01：新增 FR-ENV-20。docs/03：M7-53。docs/06：新端點與 `source: generated` 未設定的項目。
- 解析器：`Provider::Generated` 涵蓋 `CALOUD_DB_PASSWORD` 與所有 `CALOUD_GEN_*`。
- README 與 caloud.tw 使用手冊說明兩種用法。
