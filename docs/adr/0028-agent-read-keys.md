# ADR 0028：AI Agent 讀取驗證結果

- 狀態：Accepted
- 日期：2026-12-05
- 相關需求：FR-MCP-13

## 背景

用戶希望 AI Agent（Claude Code、Cursor 等）能讀取 Caloud 的驗證結果，再到自己的工作目錄修正程式碼。

目前的限制：

- `/mcp` 只接受使用者 API 權杖，權杖等同使用者本人的全部權限。
- MCP 工具只涵蓋 App 與網域，沒有專案驗證相關的工具。

用戶的決定：

- Caloud 只提供資訊。它不替 Agent 改程式，也不讓 Agent 部署或觸發任何動作。
- Agent 修正後自行 push，由現有的 GitHub 流程自動重新驗證。
- 讀取資格用專案唯讀金鑰：不代表任何使用者，可撤銷，有有效期。
- 每個問題附上問題位置前後幾行程式碼，但秘密外洩的問題不附。

原本規劃的 FR-MCP-09（範圍權杖）與 FR-MCP-10（送 patch 驗證）延後。

## 決策

### 1. 專案唯讀金鑰

- **格式**：`cld_ro_` 加 256 bit 亂數。資料庫的 `project_keys` 只存 keccak256 雜湊與前 12 字元，金鑰只在建立時顯示一次。
- **期限與數量**：有效期預設 30 天，可設 1 到 365 天；每個專案最多 10 把。
- **誰能管理**：專案擁有者或 admin+。
  - 列出：`GET /api/projects/{id}/keys`
  - 建立：`POST /api/projects/{id}/keys`
  - 撤銷：`DELETE /api/projects/{id}/keys/{kid}`
- **稽核**：`project_key_create`、`project_key_revoke`。
- **刪除專案**：金鑰一併刪除。

### 2. MCP 身分

`/mcp` 依 Bearer 值的開頭判斷身分：

- **`cld_ro_` 開頭（專案讀者）**：只看得到、也只能呼叫驗證工具，範圍限於這把金鑰的專案。
  - 工具不接受 `project_id`；
  - 每次使用時更新 `last_used_at`；
  - 工具都是唯讀，因此不寫稽核。
- **使用者 API 權杖**：也能用這些工具，但要帶 `project_id`，並沿用專案的權限檢查。

`initialize` 的說明文字描述建議流程：

1. 讀狀態；
2. 讀問題、片段與 log；
3. 在本機修正後 push；
4. 等待新的驗證；
5. 確認哪些問題已修正。

### 3. 工具（全部唯讀）

| 工具 | 用途 |
| --- | --- |
| `get_project_status` | 專案、分支、線上版本、最新解析的 commit 與它最近一次驗證、驗證計畫 |
| `list_verifications` | 依 commit 或分支列出驗證 |
| `get_verification` | 一次驗證的摘要、各階段狀態與耗時、失敗的階段、與前一次比較 |
| `get_issues` | 問題列表，附程式碼片段（`snippet`）與修正方向（`hint`），以及已修正的問題 |
| `get_logs` | 依階段、關鍵字取得 log |
| `wait_for_verification` | 等待某個 commit 的驗證結束，最多 55 秒；逾時就回傳目前的狀態 |
| `get_report` | 完整的 Markdown 報告 |

`hint` 依規則前綴對照，只是修正方向，不是自動修正：

| 前綴 | 修正方向 |
| --- | --- |
| `secret/` | 撤銷並更換、從程式與歷史移除 |
| `vuln/` | 升級到修正版本 |
| `test/`、`lint/` | 看 log |
| `logs/` | 看啟動 log |
| `smoke/` | 確認對外服務 |
| `release/` | 發布前任務 |

### 4. 程式碼片段

- **在哪裡擷取**：在 Runner 端，送出問題前從這次驗證的 checkout 擷取，不另外向 GitHub 取原始碼。
- **擷取範圍**：問題所在行前後各 5 行，附行號；每行最多 200 字，總長最多 2 KB。
- **不擷取的情況**：
  - `secret/*` 規則的問題；
  - 路徑超出儲存庫；
  - 檔案是符號連結；
  - 檔案超過 1 MB。
- **遮蔽**：其餘片段都先用秘密掃描的遮蔽規則處理。
- **儲存**：存在 `verification_issues.snippet`；`Issue.snippet` 是選填欄位，舊版 agent 不送也沒關係。

## 後果

- Agent 只需要一把專案唯讀金鑰，就能讀驗證結果；金鑰外洩時，最多洩漏這個專案的驗證結果與程式片段，不能操作任何東西。
- 驗證要等 push 觸發；Caloud 不接受 Agent 直接送程式碼。
- 片段來自驗證當時的 commit；Agent 修改時要以自己工作目錄裡的實際檔案為準。
