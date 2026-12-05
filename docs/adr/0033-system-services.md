# ADR 0033：App 收斂為系統服務

- 狀態：Accepted
- 日期：2026-12-06
- 相關需求：FR-APP-01、FR-APP-13、FR-APP-16、FR-DOM-01、FR-DOM-03、FR-DOM-11～13、FR-MCP-04
- 相關：[ADR 0009](0009-system-apps.md)、[ADR 0010](0010-platform.md)、[ADR 0018](0018-minimal-deploy.md)

## 背景

Caloud 有兩套部署方式：

| | App（M1～M3） | 專案（M4 起） |
| --- | --- | --- |
| 來源 | 上傳 compose，或 Git 儲存庫（特權，ADR 0009） | 匯入 GitHub 儲存庫 |
| 流程 | 直接 `docker compose up` | 解析、驗證、部署；藍綠發布、staging、回滾 |
| 執行位置 | 控制面主機（Edge） | Runner 節點，以 gVisor 隔離 |
| 網址 | 綁定自訂網域 | `*.caloud.tw` 子網域；自訂網域在 M7-04 |
| 可用能力 | 特權 App 可用 host 網路、UDP 與主機 port、TLS 直通 | 刻意不提供這些能力 |

ADR 0010 平臺化時決定「既有單機功能保留給維運者使用」，但沒有落實：

- **概念重疊**：Member 仍可以建立 App 與網域（FR-APP-01、FR-DOM-01），側欄同時有「Apps」與「專案」，用戶不知道該用哪個。
- **隔離較弱**：Member 的 App 跑在控制面主機上，與平臺共用資源，也沒有 gVisor 隔離。
- **MCP 工具混雜**：個人權杖同時列出 App、網域與專案工具，AI Agent 也容易選錯。

正式環境目前有 3 個 App，都屬於 Super Admin：

- `livekit`、`hills-relay`：特權、Git 來源；
- `caloud-tw-site`：非特權，是平臺介紹頁。

沒有 Member 擁有的 App。

## 決策

### 1. App 與網域只給 Admin 以上

- 建立、編輯、部署、停止 App，以及新增、驗證、綁定網域（`/api/apps*`、`/api/domains*`），改為 Admin 以上；檢視也只限 Admin 以上。
- Member 部署服務一律使用專案；自訂網域改由專案提供（FR-DOM-11～13，M7-04）。
- **既有的 Member App 與網域**：
  - 照常執行、照常轉發；
  - 擁有者可以檢視、停止、刪除，不能建立、編輯或重新部署；
  - 頁面提示改用專案；
  - Admin 仍可完整管理。

  正式環境目前沒有這類資料，這條規則是為了自架部署的既有資料。

### 2. 介面改名「系統服務」

- 側欄把「Apps」「網域」「使用者」「Runner 節點」「HTTPS 憑證」「GitHub App」等維運頁面收進「系統管理」群組，只有 Admin 以上看得到；「Apps」改名「系統服務」。
- Member 的側欄只有「總覽」「專案」「API 權杖」。
- 總覽頁對 Member 只顯示專案相關的摘要。
- **視覺區隔：整區換底色**（用戶選定）。Admin 專屬功能使用專屬的紫色語意色（`--color-admin*`），與成功、警告、危險色不衝突：
  - 側欄「系統管理」群組是淡紫底的區塊，標題為盾牌圖示加「系統管理」；
  - 系統管理頁整頁淡紫底，頁首標題旁加「Admin 專用」盾牌標籤；
  - 共用頁面中只有 Admin 看得到的控制項（例如放寬專案資源上限、Admin 檢視他人專案的提示）放在淡紫底的 Admin 區塊；工具列的強制部署按鈕改為紫色；
  - 專案列表中他人的專案標示擁有者。

### 3. MCP 工具依角色列出

- App 與網域工具（`list_apps`、`get_app`、`create_app`、`create_git_app`、`update_app`、`deploy_app`、`stop_app`、`delete_app`、`get_app_logs`，以及 `list_domains`、`create_domain`、`verify_domain`、`bind_domain`、`delete_domain`）改為只列給 Admin 以上的權杖，與現有的 `list_users`、`set_user_role` 相同。
- Member 的權杖只看到 `whoami`、專案工具與 `deploy_staging`。
- 伺服器說明（`instructions`）依角色調整：Member 版本以專案流程為主。

### 4. 系統服務仍用 App 部署

需要以下任一能力的服務，維持用 App 部署：

- host 網路、UDP 或主機 port；
- TLS 直通；
- 必須跑在 Edge 主機上；
- 不應依賴驗證管線（平臺自己的基礎服務）。

例如 LiveKit、iroh-relay。這些不搬到專案。

### 5. 非特權 App 是否搬成專案：M7-04 之後評估

專案支援自訂網域（M7-04）後，逐一評估非特權 App。同時符合以下條件才搬：

- 來源可以是 GitHub 儲存庫；
- 不需要第 4 點的能力；
- 搬過去後能得到驗證、藍綠發布等好處。

`caloud-tw-site` 是第一個評估對象。評估結果記在本 ADR 的補充，不另開 ADR。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| **App 只給 Admin，改名系統服務（採用）** | 用戶只看到一套部署方式；系統服務保有需要的能力；改動集中在權限與介面 | 兩套程式仍並存，需各自維護 |
| 維持現狀 | 不用改 | 概念重疊；Member 的服務跑在控制面主機，隔離弱 |
| 全部改用專案，移除 App | 只剩一套 | 專案要支援 host 網路、TLS 直通並在 Edge 執行，等於把特權開給沙箱外，違反專案的隔離設計 |
| 專案加「系統專案」類型 | 介面統一 | 驗證、建置、藍綠等流程都要為特權情況分支，複雜度高，好處有限 |

## 影響

- **文件**（實作時的 docs commit）：
  - docs/01：FR-APP-01、FR-DOM-01、FR-DOM-03 改為 Admin 以上；
  - docs/04、05：側欄分組；
  - docs/06：§3 權限欄、§5.3 MCP 工具的角色；
  - docs/07：控制面主機只執行 Admin 建立的服務。
- **程式**：
  - App 與網域 service 層的權限檢查；
  - MCP `is_admin_tool` 擴充為 App 與網域工具，並依角色調整 `instructions`；
  - 側欄與總覽頁；
  - 既有 Member App 的唯讀處理；
  - 整合測試涵蓋 Member 被拒、既有資料可停止與刪除、MCP 工具清單。
- **工作項目**：M7-31（本 ADR §1～4）；M7-32（§5，排在 M7-04 之後）。
