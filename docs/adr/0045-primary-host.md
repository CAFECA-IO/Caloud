# ADR 0045：自訂網域成為環境的主要網址

- 狀態：Accepted
- 日期：2026-12-11
- 相關需求：FR-DOM-18、FR-ENV-05
- 相關：[ADR 0038](0038-user-domains.md)（用戶托管網域）、[ADR 0043](0043-platform-subdomain-claims.md)、[ADR 0019](0019-project-vars.md)、[ADR 0023](0023-versions.md)

## 背景

環境部署後有平臺分配的子網域（例：`jhp72w0x.caloud.tw`）。用戶把自己的網域指到環境之後，專案頁、MCP 與 GitHub Deployments 仍然顯示平臺子網域；應用程式的 origin 類變數（`NEXT_PUBLIC_SITE_URL`、`APP_ORIGIN`…）也還是平臺子網域，用戶要自己逐一修改並重新部署。

另外，解析器把 `PUBLIC_URL` 標為「平臺自動填入」，但平臺實際沒有提供任何網址類變數。

## 決策

### 1. 主要網址

每個環境（production、各 staging）有一個**主要主機名稱**：

1. 用戶指定的主機名稱（`environments.primary_host`），且目前**可用**；
2. 否則，指到這個環境、可用的主機名稱中**最早指向**的一個（`domains.bound_at`，同時間依名稱）；
3. 都沒有時，為平臺子網域。

**可用**：指到這個環境、托管網域已驗證、DNS 已指到 Edge（`dns_ok`）、擁有者未停用、不在封鎖清單。還沒生效的網域不會成為主要網址，避免把 origin 改成連不到的網址。網域失效、被解除或刪除時，自動退回下一個可用的主機名稱或平臺子網域。

用戶可在專案頁把任一指到環境的主機名稱「設為主要」，或恢復自動（`PUT /api/projects/{id}/primary-host`）。

### 2. 介面

- 專案頁、staging 卡片、MCP `get_project_status`、GitHub Deployments 的網址改用主要網址；回應另附 `system_url`。
- 有自訂網域時，介面不顯示平臺子網域，但它**照常可以連線**：自訂網域的 CNAME 指向它，Caloud 檢查 DNS 也用它。

### 3. origin 變數

- **平臺變數**：部署時注入 `CALOUD_HOST`（主要主機名稱）與 `CALOUD_ORIGIN`（`https://<主要主機名稱>`），與 ADR 0023 的平臺變數相同：建置的服務同時作為執行期環境變數與 build arg。驗證環境為它自己的子網域。
- **改寫用戶變數**：主要網址改變時，這個環境的用戶秘密變數中，值含有舊主機名稱的，改為新主機名稱（`http://<舊>` 一併改為 `https://<新>`）。平臺產生的變數不改。`environments.origin_host` 記錄上次改寫所用的主機名稱（NULL＝平臺子網域）。
- 改寫後 `vars_rev` 加 1，專案頁照常提示「重新部署後生效」；不自動重新部署（建置時變數要重新建置）。稽核 `project_vars`，操作者為系統，細節只記名稱與新舊主機名稱。
- staging 沿用 production 的變數時不改寫沿用來的值；staging 自己的覆寫照常改寫。
- 檢查時機：指向、解除、刪除主機名稱，DNS 檢查結果改變，托管網域驗證或移除，設定主要網址，每次部署前，以及背景任務每 5 分鐘（涵蓋失效、停用、封鎖）。

## 考慮過的方案

| 方案 | 優點 | 缺點 |
| --- | --- | --- |
| **可用的主機名稱才成為主要，並改寫變數（採用）** | 用戶不用自己改；不會切到連不到的網址 | 要在多處觸發檢查 |
| 主機名稱一指向就成為主要 | 簡單 | DNS 未生效時，應用程式的 origin 指向連不到的網址 |
| 平臺子網域 308 轉到自訂網域 | 搜尋引擎只看到自訂網域 | CNAME 與內部檢查仍需要平臺子網域；用戶沒有選擇 |
| 只提供 `CALOUD_ORIGIN`，不改寫 | 不動用戶的值 | 既有專案要改程式或 compose 才受惠 |
| 主要網址改變時自動重新部署 | 立即生效 | 用戶無法控制時機；可能在不適當的時間重建 |

## 影響

- docs/01：新增 FR-DOM-18。docs/02：資料模型（`environments.primary_host`、`origin_host`，`domains.bound_at`）。docs/03：M7-55。docs/06：部署與 staging 的 `url`、`system_url`、`public_host`，`hosts` 的 `primary`，新端點，平臺變數。
- 解析器：`CALOUD_HOST`、`CALOUD_ORIGIN` 列為平臺提供。`PUBLIC_URL` 仍標為平臺提供但沒有注入，另行處理。
