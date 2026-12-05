# ADR 0030：切換登入帳號與跨裝置 QR 登入

- 狀態：Accepted
- 日期：2026-12-05
- 需求：FR-AUTH-09
- 相關：[ADR 0004](0004-first-login-super-admin.md)

## 背景

使用者要能切換 Caloud 的登入帳號。調查 CAFECA 錢包後確認：

- 每個瀏覽器只保存一個 CAFECA 身分。已登入時，登入視窗（`/dl/auth`）一律使用這個身分，沒有切換選項。
- 唯一的切換方式是錢包首頁鎖定畫面的「不是你？登出並切換身分」（登出此裝置）。
- SDK（`cafeca-connect.js`）沒有選擇帳號的參數。不過它支援回傳模式 `post`：
  - 錢包可以在另一台裝置上開啟登入連結，並把結果以 `text/plain` POST 到網站的 `responseUri`（必須與網站同源）；
  - 錢包會對這種請求顯示「這是跨裝置登入」的警告。

因此，Caloud 無法讓同一個瀏覽器的錢包換身分；只能說明怎麼在錢包登出，並提供用另一台裝置的身分登入。

## 決策

### 1. 切換帳號

側欄帳戶區與待核准頁加「切換帳號」：先登出 Caloud，再回到登入頁並顯示說明：

- 方法一：用其他裝置登入（QR code，見下）；
- 方法二：到 CAFECA 錢包按「登出此裝置」，再回來按「以 CAFECA 登入」，選擇或建立其他身分。

### 2. 跨裝置 QR 登入

新增資料表 `login_relays`（`id`、`nonce`、`secret_hash`、`link`、`response`、`created_at`、`expires_at`），有效 10 分鐘。流程如下：

1. **發起**：`POST /api/auth/relay`。
   - 產生 nonce（寫入 `login_nonces`，同樣 10 分鐘）與 relay id；
   - 設定 cookie `caloud_relay`（HttpOnly、SameSite=Strict、Path=`/api/auth/relay`），把發起的瀏覽器綁定到這次登入。
2. **建立連結**：前端以 `authLink({ nonce, mode: "post", responseUri, state: id })` 產生錢包連結，再以 `PUT /api/auth/relay/{id}/link` 存入。只接受錢包網域的 `/dl/auth` 連結。
3. **顯示 QR**：QR 內容為短網址 `<origin>/api/auth/relay/{id}/go`，開啟後 302 到錢包連結。內容短，QR 較疏，螢幕上也容易掃。
4. **錢包回傳**：錢包 POST 到 `/api/auth/relay/callback`。
   - 錢包送出時為 no-cors、不帶 cookie，Origin 是錢包網域；
   - guard 對這個路徑接受錢包網域的 Origin；
   - 本文上限 16 KB。以本文中的 `state` 找到未過期、尚未收到結果的 relay 後存入；不論結果一律回 204。
5. **輪詢**：發起的瀏覽器每 2 秒呼叫 `POST /api/auth/relay/{id}/poll`，必須帶 cookie。
   - 收到結果後，用與 `/api/auth/login` 相同的程式驗證：nonce 只能用一次、驗簽、網域、第一位使用者成為 Super Admin，再建立 session；
   - 稽核紀錄 `user_login` 註記 `via=qr`。完成或失敗後刪除 relay。

### 3. QR 產生器

內建 qrcode-generator 1.4.4（MIT，Kazuhiko Arase）為 `web/ds/qrcode.js`，保留授權標頭，只在登入頁使用，以 SVG 繪製。不引用外部 CDN，CSP 不變。

## 安全

- **他人提供的 QR**（QR phishing）：攻擊者可能把自己發起的 QR 給受害者掃。錢包對跨裝置登入會顯示網站網域，並警告「如果是別人傳給你的 QR code，請按拒絕」。Caloud 在 QR 旁也提示「只掃描你自己剛剛在這台電腦打開的 QR code」。
- **其他人搶先輪詢**：poll 需要發起時設定的 cookie。只知道 relay id 的人無法取得 session。
- **偽造回傳**：callback 只存入原始回應，簽章在 poll 時才驗證；nonce 一次性、10 分鐘過期。
- **濫用**：
  - 發起與 callback 計入登入的速率限制（每 IP 每分鐘 20 次）；
  - poll 計入一般寫入（120 次）；
  - 過期的 relay 在下次發起時清除。

## 影響

- 新 API：`POST /api/auth/relay`、`PUT /api/auth/relay/{id}/link`、`GET /api/auth/relay/{id}/go`、`POST /api/auth/relay/callback`、`POST /api/auth/relay/{id}/poll`。
- 新元件：`c-qr`、`c-login__alt`。
