# ADR 0054：系統服務的 volume 交給專案

- 狀態：Accepted（2026-12-19 確認：目標必須是已部署過、暫停中的 production；目標不是空的一律擋下、不提供覆寫；成功後不自動恢復專案也不刪除來源；介面在系統服務的抽屜、不提供 MCP 工具）
- 日期：2026-12-19
- 相關需求：FR-OPS-30
- 相關：[ADR 0049](0049-stateful-migration.md)（帶資料遷移的傳輸與比對）、[ADR 0033](0033-system-services.md)（系統服務；§5 非特權 App 是否搬成專案）、[ADR 0026](0026-project-pause.md)（專案暫停）、[ADR 0050](0050-control-node-takeover.md)（傳輸共用模組移到 `caloud-orchestrator`）、[ADR 0052](0052-centralize-and-harden.md)（容器操作集中）

## 背景

系統服務（App）在控制面主機上執行，資料在主機 Docker 的具名 volume（`caloud-<id 前 12 碼>_<名稱>`）。專案在 Runner 上執行，資料在 `caloud-env-<環境>_<名稱>`。兩邊沒有任何搬資料的路：

- 把系統服務改成專案時，volume 只能從空的開始，或由人到主機上手動複製。
- 第一個案例是 `borg-testnet`：鏈的資料與驗證者金鑰都在 volume `chain3`，遺失就只能換創世。Borg 明確表示要等這條路做好才把測試網移到專案（需求 R9，2026-12-15）。
- 帶資料遷移（ADR 0049）已經有完整的做法：輔助容器以 tar 串流、經控制面的通道轉送、兩端以資料流 SHA-256 與檔案清單比對。但它只處理「Runner 到 Runner、同一個環境」，送出端一定是 agent。

限制：控制面不能依賴 `caloud-runner`；agent 的協定不想為了一次性的搬遷而改。

## 決策

### 1. 範圍

Admin 把一個系統服務的一個或多個具名 volume，一次性**複製**到指定專案 production 環境的具名 volume。只複製資料：不搬映像、不改 compose、不動網域。來源不刪除。

### 2. 前提（預檢的阻擋）

| 條件 | 原因 |
| --- | --- |
| 系統服務已停止 | 資料不再變動，複製出來的是一致的狀態 |
| 專案已有 production 環境，而且是暫停中 | 環境要先部署過一次才有節點與子網域；暫停時容器停止、volume 保留（ADR 0026） |
| 環境所在的節點在線 | 接收端是那台節點的 agent |
| 來源 volume 存在，而且屬於這個系統服務的 compose 專案 | 只搬這個系統服務自己的資料 |
| 目標名稱是專案已確認的 compose 裡宣告的具名 volume | 之後部署才用得到 |
| 目標 volume 不存在，或沒有任何檔案 | 不覆寫已有的資料；要搬請先明確清空（見 §5） |
| 合計不超過 200 GB；目標節點磁碟剩餘至少 1.2 倍 | 同 ADR 0049 |
| 沒有其他搬遷或遷移進行中 | 同時只進行一筆 |

來源與目標的名稱可以不同，由 Admin 逐一對應（例如 `chain3` → `chain`）。

預檢另外列出每個 volume 的大小、檔案數與預估時間（經控制面轉送，以 ADR 0049 的估計速度計）。

### 3. 傳輸

送出端是**控制面自己**，接收端沿用 agent 既有的接收流程，agent 的協定不變：

1. 控制面對目標節點登記一筆 `transfer`（角色 `receive`、項目為目標 volume、`level` 0）。agent 既有的檢查照樣生效：只接受 `caloud-env-<環境>_*`，沒有就以 compose 的標籤建立，接收前清空。
2. 控制面在節點通道開 `XFER <id>` stream。
3. 控制面在主機上啟動輔助容器（`--network none`、來源 volume 唯讀掛載、不記 log），把 `tar --create --numeric-owner --sparse` 的輸出寫進 stream，同時計算位元組數與 SHA-256。
4. agent 回報 `transfer_done`；兩端的位元組數與 SHA-256 必須一致。

輔助映像與 agent 相同（`debian`，以 digest 指定），控制面以 `CALOUD_HELPER_IMAGE` 設定，未設定時不提供這個功能。

### 4. 驗證

每個 volume 傳完後，兩端各算檔案清單摘要（ADR 0049 §4 的清單：類型、權限、擁有者、大小、修改時間、內容 SHA-256）：來源由控制面在主機上以輔助容器計算，目標以 agent 既有的 `manifest` 計算。摘要一致才算這個 volume 完成；全部完成才算成功。

擁有者與權限以數字原樣保留。專案的容器以 gVisor 執行，容器內的使用者編號和系統服務相同時，讀寫不受影響。

### 5. 失敗與結束

- 任一步失敗：對這次已經寫入的目標 volume 再送一次空的 `level` 0 封存，把它清空；來源完全不動；紀錄標為失敗並寫明原因。
- 控制面在搬遷中重啟：進行中的紀錄標為失敗。目標 volume 可能留有不完整的資料；重新執行時預檢會因為「目標不是空的」擋下，後台提供「清空目標 volume」讓 Admin 明確處理。
- **清空專案的 volume**：專案要先部署一次才有環境，而服務第一次啟動時通常已經在 volume 裡寫了初始資料（例如節點自己產生的金鑰與創世檔），預檢會因為「目標不是空的」擋下。後台提供「清空專案的 volume」：Admin 輸入 volume 名稱確認後，對目標送一份空的 `level` 0 封存。這是獨立的操作（API 需要 `confirm: true`、專案必須暫停、寫稽核），不是搬遷的覆寫選項。
- 成功後不做任何自動的後續動作：系統服務維持停止、專案維持暫停、來源 volume 保留。由 Admin 檢查後恢復專案，再自行刪除系統服務。

### 6. 程式的位置

- 清單腳本、摘要計算、輔助映像的預設值由 `caloud-runner::transfer` 移到 `caloud-orchestrator::transfer`，`caloud-runner` 改為引用。這是 ADR 0050（M7-69）本來就要做的搬移的第一步。
- 主機端的匯出、清單與大小查詢放在 `caloud-orchestrator`，只接受標籤屬於該系統服務 compose 專案的 volume。
- 流程在 `caloud-api` 的服務層（`service/handover.rs`），之後隨 ADR 0052 搬到 `caloud-control`。

### 7. 資料、API 與介面

- 資料表 `app_handovers`：系統服務、專案、環境、節點、volume 對應與各自的大小、階段、進度、狀態、錯誤、操作者、時間。
- API（Admin 以上）：
  - `POST /api/admin/apps/{id}/handover/check`：`{ project_id, volumes: [{ from, to }] }` → 預檢結果。
  - `POST /api/admin/apps/{id}/handover`：同上 → `202`，在背景執行。
  - `GET /api/admin/apps/{id}/handovers`：最近的紀錄與進度。
  - `POST /api/admin/handovers/{id}/cancel`：取消進行中的搬遷（視為失敗，清空目標）。
  - `POST /api/admin/handovers/{id}/clear`：清空失敗後留下的目標 volume。
  - `POST /api/admin/apps/{id}/handover/clear-target`：`{ project_id, volume, confirm: true }`，清空專案的一個 volume（搬遷前）。
- 介面：系統服務抽屜新增「把 volume 交給專案」：選專案、對應 volume、看預檢、確認後執行並顯示進度。
- 稽核：`app_handover`、`app_handover_done`、`app_handover_failed`、`app_handover_canceled`、`app_handover_clear`、`app_handover_clear_target`。
- 不提供 MCP 工具：這是一次性的維運操作。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| **控制面當送出端，agent 沿用既有的接收（採用）** | agent 協定不變、不用更新 Runner；重用已驗證的接收、清空與比對 | 控制面多一段主機端的匯出程式 |
| 在控制面主機另跑一個 agent 當送出端 | 兩端都是 agent | 等於先做 ADR 0052 的「控制面主機改用 agent」，範圍大得多 |
| 人工在主機上 `docker run … tar \| ssh` | 不用開發 | 沒有比對與紀錄；控制面與 Runner 之間不一定有 SSH；每次都要人到主機 |
| 先備份到 S3 再由專案還原（等 M8-04） | 順便有備份 | 要等備份功能；多一次上傳與下載 |
| 把系統服務整個轉成專案（compose、網域、資料一次搬） | 一步到位 | compose 政策不同、要建置與驗證，無法自動轉換；資料只是其中一部分 |

## 影響

- docs/02：資料模型 `app_handovers`；系統服務一節補上這條路。docs/06：上列 API。docs/07：權限矩陣（Admin 以上）、主機端輔助容器的限制。README：系統服務改成專案的步驟。
- 設定：控制面新增 `CALOUD_HELPER_IMAGE`（寫在 `deploy/.env`），部署時要先在控制面主機拉好映像。
- 傳輸經控制面的通道，速度受控制面與 Runner 之間的頻寬限制；大的 volume 會花較久，期間系統服務與專案都是停止的。
- **已確認**（2026-12-19）：
  1. 目標環境必須是「已部署過、暫停中」的 production；不支援還沒部署過的專案。
  2. 目標 volume 不是空的時一律擋下，不提供覆寫的選項；清空是另一個需要確認的操作。
  3. 成功後不自動恢復專案，也不自動刪除來源。
  4. 介面放在系統服務的抽屜；不提供 MCP 工具。
