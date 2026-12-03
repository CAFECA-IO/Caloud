# ADR 0027：多位成員共用 GitHub 安裝

- 狀態：Accepted
- 日期：2026-12-03
- 相關需求：FR-GH-01

## 背景

ADR 0017 規定一個 GitHub 安裝只綁定一個 Caloud 帳號。CAFECA-IO 的安裝目前綁在第一位安裝者身上，造成兩個問題：

- 其他 member 連結時回 `409`「已連結到其他帳號」，只能改用網址匯入。私有儲存庫的網址匯入不帶授權，解析時出現 `could not read Username`。
- 組織已經安裝 App 時，一般成員進不了 GitHub 的安裝設定頁，現有的連結流程走不下去。

用戶決定：

- 一個安裝可以由多位成員共用；
- 每位成員只能匯入自己在 GitHub 有權限的儲存庫；
- 每位成員管理自己的連結，Admin 可以管理全部。

## 決策

### 1. 成員表

新增 `github_installation_members`，主鍵為 `(installation, account)`：

| 欄位 | 說明 |
| --- | --- |
| `github_login` | 成員的 GitHub 帳號 |
| `repos` | 可匯入的儲存庫，JSON 陣列；NULL 表示安裝內全部 |
| `linked_at` | 連結時間 |

- migration 把既有的擁有者轉成成員，`repos` 設為 NULL，維持他原本的權限。
- `github_installations.owner` 保留，只記錄第一位連結者，不再用來判斷權限。

### 2. 連結方式

兩種方式完成後都導回既有的 `/api/github/callback`，所以 GitHub App 的設定不用改。

- **安裝到新的帳號或組織**：`GET /api/github/install`，流程不變。
- **連結已安裝的組織**：`GET /api/github/authorize`，回傳 GitHub OAuth 授權網址（`/login/oauth/authorize?client_id&state`）。state 的規則與安裝流程相同。

### 3. 完成連結

`POST /api/github/complete` 的 `installation_id` 改為選填，處理步驟：

1. 用 code 換一次性的 user token，用完即丟，不保存。
2. 用 `GET /user/installations` 列出這位 GitHub 使用者可以存取的本 App 安裝。
   - 有帶 `installation_id`：只處理這個安裝，清單裡沒有它就回 `403`。
   - 沒帶：處理清單裡全部的安裝。
3. 每個安裝：
   - 資料庫還沒有這個安裝就新增；
   - 用 `GET /user/installations/{id}/repositories` 取得他可存取的儲存庫，最多 500 個；
   - 寫入成員表。
4. 回傳 `[Installation]`，並寫入稽核 `github_link`。

### 4. 權限

- **能用哪些安裝**：成員表中有自己這一列，或身分是 admin+。
- **儲存庫清單**：依成員的 `repos` 篩選安裝內的儲存庫；admin+ 不篩選。
- **匯入**：`repo_full_name` 不在 `repos` 中時回 `409`，請成員在 GitHub 取得權限後重新連結。
- **GitHub 權限改了**：Caloud 不會自動同步。成員重新連結後，`repos` 才會更新。

### 5. 移除連結

- `DELETE /api/github/installations/{id}/link` 移除自己的連結；Admin 可帶 `?account=` 移除其他人的。
- 已匯入的專案不受影響，仍以 installation token 取得原始碼。
- 稽核：`github_unlink`。
- 安裝在 GitHub 上被刪除時，webhook 一併刪除這個安裝的成員資料。

### 6. 錯誤訊息

用網址匯入時，git 回傳 `could not read Username` 或 `Authentication failed`，改為提示：

> 儲存庫不存在或是私有儲存庫。私有儲存庫請先連結 GitHub，再從「GitHub」匯入。

## 後果

- 同一組織的成員各自連結，看不到自己在 GitHub 沒有權限的儲存庫。
- 每次連結都需要 OAuth 授權，App 的設定不必變更。
- 匯入專案後，成員在 GitHub 失去權限，Caloud 不會自動撤銷這個專案。
