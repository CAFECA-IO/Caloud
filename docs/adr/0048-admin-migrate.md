# ADR 0048：Admin 把環境遷移到指定的 Runner 節點

- 狀態：Accepted；遷移方式由 [ADR 0049](0049-stateful-migration.md) 取代（預檢、權限、介面沿用）
- 日期：2026-12-12
- 相關需求：FR-OPS-22、FR-OPS-20、FR-OPS-21
- 相關：[ADR 0035](0035-relocate-offline-envs.md)（原節點離線時改在其他節點重建）、[ADR 0039](0039-auto-failover.md)（自動搬移與隔離）、[ADR 0042](0042-runner-direct-ip.md)（直連的專屬 IP）、[ADR 0047](0047-gpu-memory.md)（GPU 顯示記憶體）

## 背景

環境只有在原節點離線時才會換節點（ADR 0035、0039）。Admin 想要的情境沒有工具可用：

- 節點要維修或汰換，先把上面的服務搬走；
- 某個專案改宣告了 GPU 顯示記憶體，原節點放不下（ADR 0047）；
- 把負載重的服務搬到比較空的節點。

「排空」只讓節點不接新環境，既有環境不動。

## 決策

### 1. 範圍

Admin 以上可以把**專案的 production 或 staging 環境**遷移到指定的平臺節點。子網域、用戶網域、主要網址與專屬 IP 不變；以環境目前上線的版本（沒有時用目前的目標版本）、該版本通過驗證時的設定在新節點重建。

驗證環境、系統服務環境（沒有所屬專案）、用戶自有設備上的環境不支援。

### 2. 預檢

`GET /api/admin/environments/{subdomain}/migrate?node=<id>` 回傳 `{ blockers, warnings, gpus }`，不做任何變更。

**阻擋**（不能遷移）：

| 代碼 | 情況 |
|------|------|
| `same_node` | 目標就是目前的節點 |
| `kind` | 不是專案的 production／staging |
| `target_owner` | 目標不是平臺節點 |
| `target_offline` | 目標不在線或不是 `active` |
| `target_check` | 目標沒有通過自我檢查或沒有建置環境 |
| `target_gpu` | 環境有 GPU 服務，目標的 GPU 沒有就緒 |
| `busy` | 部署進行中、暫停中、休眠中或刪除中 |
| `segment` | 環境有直連的專屬 IP，目標不在同一個網段群組 |
| `subnet` | 目標的環境網段已用完 |
| `config` | 找不到可用的設定（例如確認的 compose 已不合規） |

**警示**（Admin 確認後仍可執行）：

| 代碼 | 情況 |
|------|------|
| `volume_data` | compose 有 volume：**資料不會搬移**，新節點以空的 volume 啟動；舊節點的 volume 保留 7 天（ADR 0039 的殘留環境） |
| `capacity` | 目標的 CPU 或記憶體可配置量不足，遷移後超額配置 |
| `gpu_memory` | 目標沒有一張卡放得下某個 GPU 服務的顯示記憶體需求，遷移後與其他服務共用超額的卡 |
| `source_offline` | 原節點離線，無法通知它停止；它重新連線時依 ADR 0039 停止並保留 volume |
| `downtime` | 一律提示：舊節點先停止，新節點建置並啟動期間服務回「服務搬移中」（503） |

### 3. 執行

`POST /api/admin/environments/{subdomain}/migrate`，`{ "node": "<id>", "confirm": true }`：

1. 重新預檢。有阻擋 → `409`；有 `downtime` 以外的警示而 `confirm` 不是 `true` → `409`，訊息列出警示；
2. 在目標節點配置網段索引與 GPU（ADR 0047；`gpu_memory` 警示時選剩餘最多的卡，允許超額）；
3. 更新環境：節點、網段、`gpus`、`moving = 1`（Edge 回「服務搬移中」）、清掉服務 IP 與上線版本；
4. 原節點在線時送 `Stop`（停止容器、保留 volume）與 `Release`（標為殘留環境，7 天後刪除，回報殘留清單）；舊版 agent 不認得 `Release`，只停止，下次重新連線時才標為殘留；
5. 以觸發者 `migrate` 走一般部署流程（先停後啟），部署 log 開頭寫「Admin 遷移：A → B；volume 資料不會搬移」；
6. 重新推送兩個節點的直連 IP、重新載入路由；稽核 `env_migrate`（環境、來源、目標、確認過的警示代碼）。

部署失敗時環境停在新節點的 `failed`，Admin 可以再遷移回去或修正後重新部署；原節點的 volume 在保留期內可以手動取回。

### 4. 介面

後台「Runner 節點」每列有「環境」按鈕，打開抽屜列出這個節點上的環境；每個可遷移的環境有「遷移」。遷移抽屜：

1. 選目標節點（只列平臺節點，附可配置量）；
2. 自動預檢，列出阻擋（紅）與警示（黃）；
3. 沒有阻擋時才能按「遷移」；有警示時另跳確認對話框，逐條列出警示，按「仍要遷移」才送出 `confirm: true`。

## 影響

- 遷移一定有停機（先停舊、再建新）。不做雙節點同時執行：volume 不共用、GPU 與直連 IP 也不能兩邊同時佔用；
- 有 volume 的環境遷移等於「在新節點以空資料重建」，介面以警示與確認對話框明確告知；保留資料的遷移見 [ADR 0049](0049-stateful-migration.md)：實作後 Admin 遷移一律帶資料，本 ADR 的重建式遷移由其取代（`volume_data` 警示移除、`source_offline` 改為阻擋）。
