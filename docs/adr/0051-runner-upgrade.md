# ADR 0051：從管理介面更新 Runner

- 狀態：Proposed
- 日期：2026-12-14
- 相關需求：FR-OPS-28、FR-OPS-29
- 相關：[ADR 0018](0018-minimal-deploy.md)（runner-setup.sh 與 2026-12-13「從控制面遠端安裝」補充）、[ADR 0012](0012-runner-crate.md)（agent）、[ADR 0011](0011-runner-websocket.md)（Runner 主動連入）、[ADR 0039](0039-auto-failover.md)（重新連線後的隔離）、[ADR 0049](0049-stateful-migration.md)（遷移）、[ADR 0022](0022-gpu.md)（GPU）

## 背景

控制面每次部署後，Runner 的 agent 都要由管理者 SSH 到每台主機更新：

- 目前做法：從映像取出執行檔、逐台安裝、重新啟動 agent，部署前還要人工比對每台的 `envs/` 與資料庫（ADR 0039 的隔離）。三台節點時已經耗時，節點數量增加後不可行。
- 只更新執行檔不夠：主機層的設定也會隨版本改變（gVisor 版本、防火牆規則、輔助映像 `CALOUD_HELPER_IMAGE`、GPU 的 drop-in）。2026-12-13 起 `runner-setup.sh install --server <控制面>` 已能從控制面下載同版本的腳本與 agent，但仍要人登入主機執行。
- 「Runner 節點」頁已能判斷「agent 需要更新」（agent commit 與控制面不同），但沒有動作可以按。

限制：

- agent 重新啟動不會停止環境（容器由 Docker 管理），但進行中的部署、建置、驗證、遷移傳輸會中斷。
- agent 以 root 執行，可以執行 `runner-setup.sh`；但 `install` 會重新啟動 agent 自己，所以更新程序必須在 agent 的行程與 cgroup 之外執行。
- 舊版 agent 不認得新的訊息，第一次只能手動更新。
- 套件升級（Docker、NVIDIA 驅動）會重啟主機上的容器或需要重開機，不能在更新時順便做。

## 決策（草案，待確認）

### 1. 更新的範圍

「更新 Runner」＝執行控制面目前版本的 `runner-setup.sh upgrade`：

1. 從控制面下載腳本與 agent（核對 `X-Caloud-Agent-Sha256`），舊的執行檔保留為 `caloud-agent.prev`、舊腳本為 `runner-setup.sh.prev`；
2. 套用主機層設定（等同 `install` 的冪等步驟：gVisor、daemon.json、GPU 設定、防火牆、建置網路與映像、輔助映像 digest），**不安裝、不升級套件**，沿用 `agent.env` 既有的所有設定；
3. 重新啟動 agent，等它重新連上並通過自我檢查。

套件層（Docker、NVIDIA 驅動、核心）不在範圍內：節點頁只顯示版本與「有新版」提示，由管理者排定維護時間手動處理。

### 2. 觸發與執行

- 控制面送 `ServerMsg::Upgrade { id, script_sha256, agent_sha256, commit }`。
- agent 下載腳本、核對 SHA-256，以 `systemd-run --unit caloud-upgrade-<id> --collect` 執行 `runner-setup.sh upgrade --server <控制面> --expect <commit>`。這是獨立的 transient unit，agent 重新啟動時不會被一起停掉。
- 進度寫進 journal 與 `<state-dir>/upgrade.json`；agent 重新連線時在 `hello` 帶上結果（`upgrade: { id, status, error }`）。
- **自動回復**：upgrade 在重啟 agent 後等 3 分鐘。agent 沒有重新連上、或自我檢查（隔離）沒通過時，換回 `.prev` 並重新啟動，回報 `rolled_back`。GPU 自我檢查失敗不回復（GPU 環境本來就不會被排到這台），只顯示警示。

### 3. 前置檢查（控制面）

| 檢查 | 結果 |
| --- | --- |
| 節點離線 | 阻擋 |
| 節點上有進行中的部署、建置、驗證，或遷移傳輸 | 阻擋，列出項目；可勾選「排空後更新」：先停止派新工作，等進行中的完成（最多 30 分鐘）再更新 |
| agent 不支援 `Upgrade`（舊版） | 阻擋，顯示手動指令 `sudo /usr/local/lib/caloud/runner-setup.sh install --server <控制面>` |
| 已是目前版本 | 按鈕停用 |
| 控制面沒有附帶 agent 執行檔 | 阻擋 |

更新期間節點標為「更新中」，排程不派新工作；重新連線後恢復。隔離（ADR 0039）照常在重新連線時進行；更新前控制面會先檢查節點回報的環境清單與資料庫一致，不一致則阻擋並列出差異（避免更新順便停掉環境）。

### 4. 批次更新

- 「全部更新」：一次一台，依「沒有環境 → 環境少 → 有 GPU」的順序；每台成功（重新連線、自我檢查通過、版本正確）才換下一台；任何一台失敗或回復就停止，其餘維持原版本。
- 平臺節點至少保留一半在線（同 ADR 0039 的半數規則），所以不會同時更新多台。

### 5. 自動更新（第二階段）

- 設定「控制面部署後自動更新 Runner」（預設關閉），可設定允許的時段（例如 02:00–05:00）。
- 控制面啟動時若有節點的 agent commit 與自己不同，在允許時段內依批次規則逐台更新；遇到前置檢查阻擋的節點跳過並在節點頁提示。

### 6. 介面

- 「Runner 節點」頁：
  - 頁首摘要「需要處理」計入需要更新的節點；頁首按鈕「全部更新（N）」；
  - 詳情面板的 Banner「agent 需要更新：目前 `<commit>`，控制面 `<commit>`」加「更新」按鈕；
  - 確認對話框列出：目前與目標版本、節點上的環境數（不會停止）、進行中的工作（會阻擋或排空），以及「更新期間約 30 秒不接新工作」；
  - 更新中：狀態徽章「更新中」與步驟（下載 → 套用設定 → 重新啟動 → 自我檢查）；完成、失敗（原因）或已回復（原因）；
  - 舊版 agent：Banner 顯示手動指令與複製按鈕。
- 稽核：`node_upgrade`（節點、版本、結果）。

### 7. 安全

- 只有 Admin（Super Admin 與 Admin）能更新；控制面只送自己映像內的腳本與 agent，雜湊由同一個 WebSocket 連線送出、下載走 HTTPS，兩者都核對。
- agent 只接受與控制面版本相同的 `commit`，不接受任意 URL。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| agent 自我替換執行檔後結束，由 systemd 重啟 | 最簡單 | 只換執行檔，主機層設定（gVisor、防火牆、輔助映像）不會一起更新；沒有回復 |
| **agent 以 transient unit 執行 `runner-setup.sh upgrade`（採用）** | 主機層與 agent 一起更新；在 agent 之外執行，可等待並回復 | 要新增 `upgrade` 子指令與回報欄位；第一次仍需手動 |
| 控制面以 SSH 到 Runner 執行 | 不改 agent | 控制面要持有每台主機的 SSH 金鑰，違反「Runner 主動連入」（ADR 0011） |
| 以套件庫（apt）發布 agent | 標準升級流程 | 要維護套件庫與簽章；版本無法保證與控制面一致 |

## 影響

- 協定：`ServerMsg::Upgrade`、`hello.upgrade`、`hello.capabilities`（`upgrade`）；皆為選用欄位，舊 agent 忽略。
- `runner-setup.sh`：新增 `upgrade` 子指令（不安裝套件、保留 `agent.env`、`.prev` 與回復）。
- 資料表：`node_upgrades`（id、node、from、to、status、error、時間）；`nodes.upgrading`。
- API：`GET /api/admin/nodes/{id}/upgrade`（預檢）、`POST /api/admin/nodes/{id}/upgrade`、`POST /api/admin/nodes/upgrade`（全部）、`GET /api/admin/node-upgrades`；第二階段 `GET/PUT /api/admin/upgrade-settings`。
- 每次控制面部署的手冊改為：部署控制面 → 節點頁「全部更新」。
- 待確認：
  1. 批次更新遇到進行中的工作時，預設「阻擋」還是「排空後更新」？
  2. 第二階段的自動更新是否需要？預設時段？
  3. 是否在節點頁顯示套件層版本（Docker、驅動、gVisor）與「有新版」提示？
