# 06 API 規格

> 版本 0.1 · 狀態：Accepted · 相關：[01 需求](01-requirements.md)、[02 架構](02-architecture.md)、[07 安全](07-security.md)

## 1. 通則

| 項目 | 規格 |
| --- | --- |
| Base | `CALOUD_PUBLIC_ORIGIN`，路徑前綴 `/api` |
| 格式 | 請求與回應皆為 `application/json`（UTF-8）；例外：log 端點回 `text/plain` |
| 驗證 | session cookie `caloud_session`（見 FR-AUTH-05） |
| 時間 | Unix 秒（整數） |
| 帳戶 | 小寫 `0x` 開頭 40 位十六進位 |
| 命名 | JSON 欄位 snake_case；例外：CAFECA 錢包回應依其原格式（camelCase） |
| 新增端點 | 必須先列入本文件 §3，`scripts/check-docs.sh` 會比對 `caloud-api` 的路由 |

### 1.1 錯誤格式

```json
{ "error": "人看得懂的訊息" }
```

| HTTP | 意義 | 何時使用 |
| --- | --- | --- |
| 400 | Bad Request | 驗證失敗、格式錯誤、compose 不合規、登入驗證失敗 |
| 401 | Unauthorized | 未登入或 session 過期 |
| 403 | Forbidden | 角色不足、非資源擁有者、帳戶停用 |
| 404 | Not Found | 資源不存在 |
| 409 | Conflict | 重複建立（網域已存在）、部署進行中（M2） |
| 500 | Internal | 非預期錯誤，訊息固定為「伺服器錯誤」（NFR-SEC-03） |

### 1.2 權限標記

| 標記 | 條件 |
| --- | --- |
| 公開 | 不需登入 |
| 登入 | 任一有效 session（含 pending） |
| member+ | `Role::can_deploy()`：super_admin／admin／member |
| admin+ | `Role::is_admin()`：super_admin／admin |
| 擁有者 | 資源 `owner` 為自己，或為 admin+ |

## 2. 資料型別

### User

```json
{ "account": "0xabc…", "handle": "alice", "role": "super_admin", "created_at": 1762650000, "last_login": 1762650000 }
```

`role`：`super_admin` | `admin` | `member` | `pending` | `disabled`

### App

```json
{ "id": "uuid", "name": "blog", "owner": "0x…", "status": "running", "last_error": null, "created_at": 0, "updated_at": 0,
  "source": "git", "git_url": "https://github.com/CAFECA-IO/SwarmStorage", "git_ref": "main", "git_path": "deploy/livekit",
  "compose_file": "docker-compose.yml", "services": ["caddy", "livekit"], "privileged": true, "env_keys": ["LIVEKIT_DOMAIN", "TURN_DOMAIN"] }
```

`status`：`stopped` | `deploying` | `running` | `failed`。`failed` 時 `last_error` 是錯誤訊息；部署中 Caloud 重新啟動時為「部署因 Caloud 重新啟動而中斷，請重新部署。」（FR-APP-09）。`source`：`compose`（上傳）| `git`（FR-APP-13）。`services` 為 null 時啟動全部（FR-APP-15）。`env_keys` 只列變數名稱，**不回傳值**（FR-APP-14）。`compose_yaml` 不在列表回應中出現，只在單筆查詢回傳；Git 來源 App 為最近一次取得的內容。

### Domain

```json
{ "hostname": "blog.example.com", "owner": "0x…", "verify_token": "caloud-…", "verified": true,
  "app_id": "uuid", "service": "web", "port": 80, "tls_status": "none", "tls_mode": "none", "tls_port": null, "created_at": 0 }
```

`tls_status`：`none` | `pending` | `issued` | `failed`，由憑證管理實際更新（FR-DOM-05：已驗證、非直通、綁定運作中 App 的網域才會申請）。`tls_mode`：`none`（HTTP 轉發）| `passthrough`（443 TLS 直通到 `tls_port`，FR-DOM-09）。

### ContainerStatus

```json
{ "Service": "web", "Name": "caloud-…-web-1", "State": "running", "Health": "healthy" }
```

（沿用 `docker compose ps --format json` 欄位名稱。）

## 3. 端點

### 3.0 版本（FR-OPS-15，ADR 0023）

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/api/version` | 公開 | FR-OPS-15 |
| GET | `/runner-setup.sh` | 公開 | FR-OPS-04 |
| GET | `/runner/caloud-agent` | 公開 | FR-OPS-04 |

**GET /api/version**（不需登入）→ `200 { "version": "0.1.0", "commit": "4b8aadd", "built_at": "2026-11-25T08:00:00Z" }`。未以 build arg 建置時 `commit` 與 `built_at` 為 `"dev"`。每個回應都帶 `X-Caloud-Build: <commit>`。

**GET /runner-setup.sh**（不需登入，ADR 0018 補充）→ `200 text/x-shellscript`：與控制面同一版本的 Runner 安裝腳本。

**GET /runner/caloud-agent**（不需登入，ADR 0018 補充）→ `200 application/octet-stream`：與控制面同一版本的 agent 執行檔，標頭 `X-Caloud-Agent-Sha256: <hex>`。控制面沒有附帶 agent 時 `404`。

### 3.1 身分驗證

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/api/auth/config` | 公開 | FR-AUTH-01 |
| POST | `/api/auth/nonce` | 公開 | FR-AUTH-02 |
| POST | `/api/auth/login` | 公開 | FR-AUTH-01～05 |
| POST | `/api/auth/logout` | 公開 | FR-AUTH-06 |
| POST | `/api/auth/relay` | 公開 | FR-AUTH-09 |
| PUT | `/api/auth/relay/{id}/link` | 發起的瀏覽器 | FR-AUTH-09 |
| GET | `/api/auth/relay/{id}/go` | 公開 | FR-AUTH-09 |
| POST | `/api/auth/relay/callback` | 公開（錢包） | FR-AUTH-09 |
| POST | `/api/auth/relay/{id}/poll` | 發起的瀏覽器 | FR-AUTH-09 |
| GET | `/api/me` | 登入 | — |

**GET /api/auth/config** → `200 { "wallet": "https://cafeca.io", "domain": "<PUBLIC_ORIGIN>", "first_user": false }`；`first_user`：系統還沒有任何使用者（下一位登入者成為 Super Admin，ADR 0024）。

**POST /api/auth/nonce** → `200 { "nonce": "22 字元 base64url" }`

**POST /api/auth/login**
- 請求：CAFECA 錢包 `signIn()` 回傳的物件，原封不動
- 回應：`200 User`，並 `Set-Cookie: caloud_session=…; HttpOnly; SameSite=Strict; Path=/; Max-Age=604800[; Secure]`
- 錯誤：`400`（nonce 無效／過期、網域不符、chainId 不符、過期、簽章無效、使用者拒絕）；`403`（帳戶停用）；`503`（CAFECA 設定或鏈 RPC 都無法使用：HTTP 錯誤、逾時、回應不是 JSON 或節點錯誤，訊息「CAFECA 驗證服務暫時無法使用（<原因>），請稍後再試。」；簽章 revert 仍為 `400` 簽章無效）

**POST /api/auth/logout** → `200`，清除 cookie 並刪除 session

**跨裝置 QR 登入**（FR-AUTH-09，[ADR 0030](adr/0030-switch-account-qr-login.md)）：relay 有效 10 分鐘，以 cookie `caloud_relay`（HttpOnly、SameSite=Strict、Path=/api/auth/relay）綁定發起的瀏覽器。
- **POST /api/auth/relay** → `200 { "id", "nonce", "response_uri": "<PUBLIC_ORIGIN>/api/auth/relay/callback", "short_url": "<PUBLIC_ORIGIN>/api/auth/relay/{id}/go", "expires_at" }`，並設定 cookie。
- **PUT /api/auth/relay/{id}/link** `{ "link" }` → `204`；`link` 必須是錢包網域的 `/dl/auth?…`（`400`）；沒有 cookie 或不符 `403`；不存在或過期 `404`。
- **GET /api/auth/relay/{id}/go** → `302` 到錢包連結；不存在、過期或尚未設定連結回 `404` 說明頁。
- **POST /api/auth/relay/callback**（錢包以 `text/plain` 送出）：本文為 `signIn()` 回傳的物件（含 `state` = relay id），上限 16 KB → 一律 `204`；只存入未過期、尚未收到結果的 relay。Origin 可為錢包網域。
- **POST /api/auth/relay/{id}/poll** → `200 { "status": "waiting" }`；收到結果後依 `/api/auth/login` 驗證，成功 `200 { "status": "done", "user": User }` 並設定 session cookie；錢包拒絕或驗證失敗 `400`；沒有 cookie 或不符 `403`；不存在或過期 `404`。

**GET /api/me** → `200 User`；未登入 `401`

### 3.2 使用者

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/api/users` | admin+ | FR-USER-01 |
| PUT | `/api/users/{account}` | admin+ | FR-USER-02、FR-USER-03 |

**PUT /api/users/{account}** 請求 `{ "role": "member" }` → `200 User`。
`403`：目標為 super_admin、要授予 super_admin、非 super_admin 授予／撤銷 admin、修改自己。設為 `disabled` 時刪除其所有 session。

### 3.3 網域

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/api/domains` | member+ | FR-DOM-01（admin+ 看全部，其餘看自己的） |
| POST | `/api/domains` | admin+ | FR-DOM-01（ADR 0033） |
| DELETE | `/api/domains/{hostname}` | 擁有者 | FR-DOM-01 |
| POST | `/api/domains/{hostname}/verify` | admin+ | FR-DOM-02 |
| PUT | `/api/domains/{hostname}/bind` | admin+ | FR-DOM-03 |
| PUT | `/api/domains/{hostname}/claimable` | admin+ | FR-DOM-16 |
| GET | `/api/admin/claimable-domains` | admin+ | FR-DOM-16 |
| GET | `/api/admin/claimable-domains/{hostname}` | admin+ | FR-DOM-16 |

**POST /api/domains** `{ "hostname": "Blog.Example.com." }` → `201 Domain`（hostname 已正規化）；`400` 格式錯誤；`409` 已存在

**POST /api/domains/{hostname}/verify** → `200 Domain`；`400`「找不到 TXT 紀錄 _caloud-challenge.<host> = <token>」

**PUT /api/domains/{hostname}/bind** `{ "app_id": "uuid" | null, "service": "web", "port": 80, "tls_mode": "none" | "passthrough", "tls_port": 443 }` → `200 Domain`。`tls_mode: passthrough` 時 `tls_port` 必填（FR-DOM-09）。`app_id: null` 表示解除綁定。`400`：缺 service／port、service 不在 compose 中。

**PUT /api/domains/{hostname}/claimable** `{ "claimable": true }` → `200 Domain`（FR-DOM-16，ADR 0043 補充）：系統服務網域開放用戶申請一層子網域（`foo.<網域>`）。開放時網域必須是主網域（可註冊網域本身，依公共後綴清單判斷：`example.com`、`example.com.tw` 可以，`relay.example.com` 不行）、已驗證、不得與網域池或主控台網域重疊，且萬用字元 DNS 已指到 Edge（平臺查一個隨機名稱 `caloud-check-…<網域>`，位址須落在 IP 池的共用 IP 之內；沒有登記共用 IP 時與網域池萬用字元解析到的位址比對），否則 `409` 並說明要設定的 `*.<網域>` 紀錄；查到的是 Cloudflare 代理位址時，改為提示把紀錄改成 DNS only。關閉只停止新的申請，已申請的名稱照常運作。開放後出現在 `GET /api/my/domains` 的 `claim.pools`；申請流程、等級與配額與網域池相同。網域下還有用戶申請的名稱時，`DELETE /api/domains/{hostname}` 回 `409`。稽核 `domain_claimable`。`Domain` 回應增加 `claimable`。

**GET /api/admin/claimable-domains** → `200 { domains: [ClaimableDomain], claimed, users }`（FR-DOM-16）：可開放申請子網域的網域，平臺網域池與系統服務網域各一列 `{ hostname, source, verified, claimable, blocked, dns_ok, dns_want, dns_proxied, claims }`。`source` 為 `pool`（萬用字元 DNS 與憑證由 Cloudflare 管理；`claimable` 即用途含 `claim`，開關仍用 `PUT /api/admin/domain-pools/{root}`）或 `system`；`blocked` 為不能開放的原因（子網域、與網域池或主控台網域重疊），`null` 表示可開放；`claims` 為該網域已申請的名稱數；`claimed`、`users` 為全部已申請的名稱數與申請過的用戶數。清單**不查 DNS**（`dns_ok` 為 `null`），頁面不必等。

**GET /api/admin/claimable-domains/{hostname}** → `200 ClaimableDomain`（FR-DOM-16）：單一網域；已驗證、可開放或已開放的系統服務網域會檢查萬用字元 DNS：`dns_ok`、`dns_want`（`*.<網域>` 應指向的位址）、`dns_proxied`（查到的全是 Cloudflare 代理網段，應改成 DNS only）。後台每 30 秒對開放中的系統服務網域呼叫一次，「開放新網域」的設定 DNS 步驟也用它自動重查。找不到 → `404`。

#### 用戶托管網域（FR-DOM-11～15，[ADR 0038](adr/0038-user-domains.md)）

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/api/my/domains` | member+ | FR-DOM-11（自己的；admin+ 加 `?all=true` 看全部） |
| POST | `/api/my/domains` | member+ | FR-DOM-11、FR-DOM-13 |
| POST | `/api/my/domains/{domain}/verify` | 擁有者 | FR-DOM-11 |
| DELETE | `/api/my/domains/{domain}` | 擁有者 | FR-DOM-11 |
| POST | `/api/my/domains/{domain}/hosts` | 擁有者 | FR-DOM-14、FR-DOM-13 |
| GET | `/api/my/hosts/{hostname}/targets` | 擁有者 | FR-DOM-14 |
| PUT | `/api/my/hosts/{hostname}` | 擁有者 | FR-DOM-14、FR-DOM-12 |
| POST | `/api/my/hosts/{hostname}/check` | 擁有者 | FR-DOM-14 |
| DELETE | `/api/my/hosts/{hostname}` | 擁有者 | FR-DOM-14 |
| GET | `/api/admin/domain-settings` | admin+ | FR-DOM-13 |
| PUT | `/api/admin/domain-settings` | admin+ | FR-DOM-13 |
| GET | `/api/my/claims/check` | member+ | FR-DOM-16、FR-DOM-17 |
| POST | `/api/my/claims` | member+ | FR-DOM-16、FR-DOM-17 |
| PUT | `/api/admin/domain-settings/users/{account}` | admin+ | FR-DOM-13 |
| PUT | `/api/admin/domain-settings/tiers` | admin+ | FR-DOM-17 |
| PUT | `/api/admin/domain-settings/users/{account}/claims` | admin+ | FR-DOM-17 |

「擁有者」含 admin+。`{domain}` 是托管網域；`{hostname}` 是托管網域本身或其下的主機名稱。

**HostedDomain**

```json
{ "hostname": "example.com", "owner": "0x…", "verified": true, "state": "verified",
  "verify_failed_since": null, "created_at": 0,
  "dns_records": [ { "type": "TXT", "name": "_caloud-challenge.example.com", "value": "caloud-…" } ],
  "hosts": [ Host ] }
```

- `state`：`pending`（尚未驗證）｜`verified`｜`failing`（TXT 失效未滿 7 天，仍在轉發）｜`suspended`（失效滿 7 天，停止轉發）。
- `hosts` 的第一筆固定是托管網域本身（可以指向，也可以不指向），其餘依主機名稱排序。
- `pool`：申請的平臺子網域（ADR 0043）為來源網域池（例：`"caloud.tw"`），`tier` 為依目前定義的等級 `{ "id": 4, "name": "一般" }`（不屬於任何等級時為 null）；自己的網域兩者皆為 null。申請的名稱 `state` 恆為 `verified`、`dns_records` 為空。

**Host**

```json
{ "hostname": "api.example.com", "parent": "example.com", "apex": false,
  "project": "uuid", "project_name": "AquaMind", "env": "production", "env_hostname": "zb0s9r4b.caloud.tw", "env_status": "running",
  "service": "api", "port": 8080, "tls_mode": "none", "tls_port": null, "tls_status": "issued",
  "dns_ok": true, "dns_checked_at": 0, "state": "live",
  "dns_records": [ { "type": "CNAME", "name": "api.example.com", "value": "zb0s9r4b.caloud.tw" } ] }
```

- `state`：`unverified`（托管網域未驗證或已停止，一律不轉發）｜`unbound`（未指向）｜`waiting_dns`（DNS 尚未指到 Caloud；HTTP 仍會轉發，但不申請憑證）｜`idle`（環境不在運作）｜`live`（轉發中）。
- `GET /api/projects/{id}` 的回應另有 `hosts`：指向該專案的主機名稱 `[{ hostname, env, service, port, tls_mode, tls_status, state, primary, eligible, preferred }]`（FR-DOM-15）。`primary`：目前是該環境的主要網址；`eligible`：可以成為主要網址（已驗證、DNS 已指向）；`preferred`：用戶指定的主要主機名稱（ADR 0045）。
- `service`、`port` 為 null 表示用環境的對外服務與 port。
- `dns_records`：已指向環境時才有。`apex: true`（可註冊網域本身）用 `A`／`AAAA`，值為環境平臺子網域目前解析到的位址；其餘用 `CNAME` 指向環境的平臺子網域。

**GET /api/my/domains** → `200 { "limits": { "max_domains": 5, "max_hosts": 20 }, "claim": Claim, "domains": [ HostedDomain ] }`。admin+ 的 `limits` 為 null（不受限）。申請的名稱（`pool` 不為空）另有 `platform_cert`：名稱本身由網域池以 DNS-01 簽發的萬用字元憑證涵蓋時為 true；在系統服務網域底下申請的名稱為 false，以 HTTP-01 個別申請憑證。

**Claim**（FR-DOM-16、FR-DOM-17）

```json
{ "pools": ["caloud.tw"],
  "tiers": [ { "id": 1, "name": "頂級", "min_len": 1, "max_len": 2, "quota": 0, "used": 0 } ] }
```

- `pools`：開放申請的網域池；空陣列表示目前不開放。`quota` 為這位用戶在該等級的配額（個別設定優先），admin+ 為 null（不受限）。`used` 依目前的字數範圍計算。

**GET /api/my/claims/check?name=foo&pool=caloud.tw** → `200 { "hostname": "foo.caloud.tw", "available": true, "tier": { "id": 4, "name": "一般" } | null, "reason": null | "說明" }`：`pool` 省略時用第一個開放申請的網域池。不可申請（格式、已被使用、保留字、封鎖、沒有對應等級、配額已滿）時 `available: false` 並附 `reason`；格式錯誤也回 200。

**POST /api/my/claims** `{ "name": "foo", "pool": "caloud.tw" }` → `201 HostedDomain`（`pool` 可省略，同上）；`400` 格式錯誤、保留字、封鎖、沒有對應等級、網域池不開放申請；`409` 已被使用或配額已滿。名稱也可以帶完整主機名稱（`foo.caloud.tw`）。釋放用 `DELETE /api/my/domains/{domain}`。

**POST /api/my/domains** `{ "hostname": "Example.com." }` → `201 HostedDomain`；`400` 格式錯誤、公共後綴、平臺網域或封鎖清單；`409` 已被托管（含上層、下層網域）或超過上限。

**POST /api/my/domains/{domain}/verify** → `200 HostedDomain`；`400`「找不到 TXT 紀錄 …」。

**DELETE /api/my/domains/{domain}** → `204`；其下主機名稱一併刪除並立即停止轉發。

**POST /api/my/domains/{domain}/hosts** `{ "hostname": "api.example.com", …HostTarget }` → `201 Host`；主機名稱必須是托管網域本身或它的子網域；可同時帶指向。托管網域本身（根網域）一直在 `hosts` 列表中，對它「新增」等同設定指向（必須帶 `project_id`，否則 `400`；已指向時 `409`，改指用 `PUT /api/my/hosts/{hostname}`），不計入主機名稱上限。`409` 已存在或超過上限。

**PUT /api/my/hosts/{hostname}** `HostTarget` → `200 Host`

```json
{ "project_id": "uuid" | null, "env": "production" | "staging", "service": "api" | null, "port": 8080 | null,
  "tls_mode": "none" | "passthrough", "tls_port": 443 | null }
```

- `project_id: null` 解除指向。專案必須屬於網域的擁有者；該專案要已有對應的環境，否則 `400`。
- `service` 省略時為環境的對外服務；指定其他服務時必須存在於環境的 compose，且 `port` 必填。
- `tls_mode: passthrough` 時 `tls_port` 必填：`:443` 依 SNI 原封轉到該服務的 `tls_port`，不申請憑證（FR-DOM-12）。
- 儲存後立即檢查一次 DNS。

**GET /api/my/hosts/{hostname}/targets** → `200 { "projects": [ { "id", "name", "envs": [ { "env": "production", "hostname", "status", "public_service", "public_port", "services": [ { "name": "api", "ports": [8080] } ] } ] } ] }`：網域擁有者可以指向的專案、環境與服務；`ports` 取自 compose 的 `expose` 與 `ports`。

**POST /api/my/hosts/{hostname}/check** → `200 Host`：立即重新檢查 DNS；每個主機名稱 10 秒內只查一次。

**DELETE /api/my/hosts/{hostname}** → `204`；托管網域本身不能用這個端點刪除（`400`），要解除指向請用 PUT。

**GET /api/admin/domain-settings** → `200 { "max_domains": 5, "max_hosts": 20, "users": [ { "account": "0x…", "max_domains": 10 } ] }`

**PUT /api/admin/domain-settings** `{ "max_domains": 5, "max_hosts": 20 }` → `200`（同 GET）；範圍 1～1000。

**PUT /api/admin/domain-settings/users/{account}** `{ "max_domains": 10 | null }` → `200`（同 GET）；null 表示回到全站預設。

GET 的回應另有 `tiers: [ { "id", "name", "min_len", "max_len", "quota" } ]`（依 `min_len` 排序）與 `claim_users: [ { "account", "quotas": { "<tier id>": 2 } } ]`（ADR 0043）。

**PUT /api/admin/domain-settings/tiers** `{ "tiers": [ { "id": 1 | null, "name": "頂級", "min_len": 1, "max_len": 2, "quota": 0 } ] }` → `200`（同 GET）：整份取代；`id` 為 null 表示新增，清單中沒有的等級會刪除（連同個別用戶的配額）。名稱 1–20 字、字數 1–63 且 `min_len ≤ max_len`、範圍不可重疊、配額 0～1000、最多 10 個。

**PUT /api/admin/domain-settings/users/{account}/claims** `{ "quotas": { "<tier id>": 3 | null } }` → `200`（同 GET）：只改列出的等級；null 表示回到該等級的預設配額。

稽核動作：`domain_host`（托管）、`domain_verify`、`domain_bind`（主機名稱建立或改指）、`domain_unbind`（解除指向或刪除主機名稱）、`domain_release`（刪除托管網域，含自動釋出）、`domain_suspend`（TXT 失效滿 7 天）、`domain_settings`。

### 3.4 App

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/api/apps` | member+ | FR-APP-01（admin+ 看全部，其餘只看自己既有的） |
| POST | `/api/apps` | admin+ | FR-APP-01～03（ADR 0033） |
| GET | `/api/apps/{id}` | 擁有者 | FR-APP-06 |
| PUT | `/api/apps/{id}` | admin+ | FR-APP-04 |
| DELETE | `/api/apps/{id}` | 擁有者 | FR-APP-05 |
| POST | `/api/apps/{id}/deploy` | admin+ | FR-APP-03 |
| POST | `/api/apps/{id}/stop` | 擁有者 | FR-APP-05 |
| GET | `/api/apps/{id}/logs` | 擁有者 | FR-APP-06 |
| GET | `/api/apps/{id}/container-logs` | 擁有者 | FR-APP-19 |

**POST /api/apps** → `201 App`（`deploy` 預設 true，背景執行）；`400` compose 不合規（訊息指出 service 與欄位）、Git 取得失敗；`403` 非 Admin（訊息「App 與網域只開放 Admin 管理，請改用專案部署。」，ADR 0033）。

| 欄位 | 型別 | 說明 |
| --- | --- | --- |
| `name` | string? | 省略時以第一個 service 命名 |
| `source` | `"compose"` \| `"git"` | 預設 `compose` |
| `compose_yaml` | string | `source: compose` 時必填 |
| `git_url` | string | `source: git` 時必填；`https://` 公開儲存庫（admin+） |
| `git_ref` | string? | 分支、標籤或 commit，預設 `main` |
| `git_path` | string? | compose 所在目錄（相對儲存庫根目錄），預設根目錄 |
| `compose_file` | string? | 預設 `docker-compose.yml` |
| `services` | string[]? | 只啟動這些 service（FR-APP-15） |
| `env` | string? | `.env` 內容（`KEY=value` 每行一個，FR-APP-14） |
| `privileged` | bool? | 特權 App（admin+，FR-APP-16），預設 false |
| `deploy` | bool? | 預設 true |

**GET /api/apps/{id}** → `200 { "app": App, "compose_yaml": "…", "services": ["web","db"], "containers": [ContainerStatus] }`

**PUT /api/apps/{id}** 欄位同 POST，省略的欄位維持原值（`env` 省略表示不變）；Git 來源 App 會重新取得指定 ref → `200 App`；App 部署中回 `409`「App 正在部署，請等目前的部署完成，或先停止 App。」（FR-APP-08，[ADR 0036](adr/0036-deploy-lifecycle.md)）

**DELETE /api/apps/{id}?purge_volumes=false** → `204`；部署中時先中止部署（FR-APP-08）

**POST /api/apps/{id}/deploy** → `202`；部署中回 `409`（FR-APP-08）。整個部署超過 `CALOUD_APP_DEPLOY_TIMEOUT_SECS`（預設 1800 秒）時中止並改為 `failed`（FR-APP-17）。**POST /api/apps/{id}/stop** → `204`；部署中時先中止部署

**GET /api/apps/{id}/logs?service=web&tail=200** → `200 text/plain`；`tail` 上限 5000。`source=deploy` 時回傳最近一次部署的輸出（`docker compose pull`／`up` 的 stdout 與 stderr，FR-APP-17），忽略 `service`；預設 `source=containers`

**GET /api/apps/{id}/container-logs?service=&tail=500&since=** → `200 ContainerLogs`（FR-APP-19，格式見 §3 專案的 `GET /api/projects/{id}/logs`）：系統服務 compose 專案的容器與結構化 log，log 檢視器使用；`service` 不合法回 `400`。

### 3.5 API 權杖

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/api/tokens` | member+ | FR-MCP-02（只列自己的） |
| POST | `/api/tokens` | member+ | FR-MCP-02 |
| DELETE | `/api/tokens/{id}` | 擁有者 | FR-MCP-02 |
| GET | `/api/oauth/scopes` | member+ | FR-MCP-15（依自己的角色） |
| GET | `/api/oauth/grants` | member+ | FR-MCP-15（只列自己的） |
| DELETE | `/api/oauth/grants/{id}` | 擁有者 | FR-MCP-15 |

**ApiToken**

```json
{ "id": "uuid", "name": "Claude Desktop", "prefix": "cld_AbCd", "scopes": ["caloud:read"], "legacy": false, "created_at": 0, "expires_at": 0, "last_used_at": null }
```

**POST /api/tokens** `{ "name": "Claude Desktop", "expires_in_days": 90, "scopes": ["caloud:read", "caloud:deploy"] }` → `201 { "token": "cld_…", "api_token": ApiToken }`。`token` 只在此回應出現一次。`name` 1–60 字；`expires_in_days` 1–365，預設 90；`scopes` 省略時為 `["caloud:read"]`，必須含 `caloud:read`，不可含角色用不到的範圍（Member 不可選 `caloud:admin`）→ 否則 `400`。範圍功能之前建立的權杖為全部四個範圍，`legacy: true`（ADR 0046）。稽核 `token_create` 的細節附上範圍。`403`：pending。

**DELETE /api/tokens/{id}** → `204`；非自己的權杖回 `404`。

**OAuthGrant**

```json
{ "id": "uuid", "client_id": "https://claude.ai/oauth/mcp-oauth-client-metadata", "client_name": "Claude", "client_host": "claude.ai", "scopes": ["caloud:read"], "created_at": 0, "last_used_at": 0 }
```

**GET /api/oauth/scopes** → `200 { "scopes": [{ "scope": "caloud:read", "label": "讀取：…", "required": true, "tools": [{ "name": "whoami", "title": "目前身分" }] }] }`：自己的角色用得到的範圍（Member 沒有 `caloud:admin`），每個範圍附上角色允許的工具；工具歸屬與 §5.3「範圍」欄相同。「連接 AI 助理」頁與建立權杖時使用。

**GET /api/oauth/grants** → `200 [OAuthGrant]`：自己仍有效的授權。**DELETE /api/oauth/grants/{id}** → `204`，作廢該授權的所有 token 並寫入稽核 `oauth_revoke`；非自己的授權回 `404`。

### 3.9 OAuth（[ADR 0046](adr/0046-mcp-oauth.md)）

Caloud 是 `/mcp` 的 OAuth 2.1 授權伺服器（FR-MCP-14）。`<origin>` 為 `CALOUD_PUBLIC_ORIGIN`。

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/.well-known/oauth-protected-resource/mcp` | 公開 | FR-MCP-14 |
| GET | `/.well-known/oauth-protected-resource` | 公開 | FR-MCP-14（備援，內容同上） |
| GET | `/.well-known/oauth-authorization-server` | 公開 | FR-MCP-14 |
| GET | `/oauth/authorize` | 公開（未登入轉往登入） | FR-MCP-14 |
| POST | `/oauth/authorize` | session＋CSRF | FR-MCP-14 |
| POST | `/oauth/token` | 公開（PKCE） | FR-MCP-14 |
| POST | `/oauth/revoke` | 公開 | FR-MCP-14 |

**受保護資源中繼資料** → `200 { "resource": "<origin>/mcp", "authorization_servers": ["<origin>"], "scopes_supported": ["caloud:read", "caloud:deploy", "caloud:delete", "caloud:admin"], "bearer_methods_supported": ["header"], "resource_name": "Caloud MCP" }`；回應帶 `Access-Control-Allow-Origin: *`。

**授權伺服器中繼資料** → `200 { "issuer": "<origin>", "authorization_endpoint": "<origin>/oauth/authorize", "token_endpoint": "<origin>/oauth/token", "revocation_endpoint": "<origin>/oauth/revoke", "response_types_supported": ["code"], "grant_types_supported": ["authorization_code", "refresh_token"], "code_challenge_methods_supported": ["S256"], "token_endpoint_auth_methods_supported": ["none"], "client_id_metadata_document_supported": true, "scopes_supported": [同上] }`。沒有 `registration_endpoint`：不開放動態註冊。

**GET /oauth/authorize** `?response_type=code&client_id=<CIMD 網址>&redirect_uri=…&code_challenge=…&code_challenge_method=S256&state=…[&scope=…][&resource=<origin>/mcp]` → 伺服器輸出的授權頁（`text/html`，不含 JavaScript）。

- 抓取 `client_id` 的 CIMD：只接受 `https`、拒絕私有／迴路／鏈路本機位址（先解析再固定連到檢查過的位址）、逾時 3 秒、上限 16 KB、不跟隨轉址、文件的 `client_id` 必須相同、`token_endpoint_auth_method` 若有必須為 `none`、必須有 `redirect_uris`；`client_name` 缺少時以主機名稱顯示；快取 24 小時。開發模式（`CALOUD_PUBLIC_ORIGIN` 不是 `https://`）另接受 `http` 與本機位址，方便本機測試。
- `redirect_uri` 必須完全符合 CIMD 的 `redirect_uris`；loopback（`http://localhost`、`http://127.0.0.1`）比對時忽略埠號；其他只接受 `https`。
- `client_id`、`redirect_uri` 無效時頁面顯示錯誤，不轉址；其他參數錯誤轉址回 `redirect_uri` 帶 `error=invalid_request`。
- 未登入 → `302 /?next=<本頁網址>`：session cookie 為 `SameSite=Strict`，從其他網站跳轉過來時不會帶上，由管理介面確認登入後以同站導覽回到授權頁（只接受 `/oauth/authorize?` 開頭的 `next`）；pending／disabled → `403` 頁面說明原因，沒有「允許」。
- 頁面顯示用戶端名稱（標示未經 Caloud 驗證）、回呼主機名稱、範圍核取方塊與各範圍的工具；`caloud:read` 必選；只列角色用得到的範圍。
- 回應標頭：`Content-Security-Policy: default-src 'none'; style-src 'self'; img-src 'self'; frame-ancestors 'none'; form-action 'self' <回呼 origin>`、`Cache-Control: no-store`、`Referrer-Policy: same-origin`（不可用 `no-referrer`：瀏覽器會因此把表單送出的 `Origin` 設為 `null`；`same-origin` 一樣不會把網址帶給回呼網站）。

**POST /oauth/authorize**（`application/x-www-form-urlencoded`）：原授權參數、`requested_scope`（用戶端原本要求的 `scope`）、`csrf`、`scope`（勾選的範圍，可多值）、`decision`（`allow`｜`deny`）。需 session、來源為本站（`Origin` 等於 `<origin>`；`Origin` 為 `null` 或缺少時，以瀏覽器設定的 `Sec-Fetch-Site: same-origin` 判斷）、`csrf` 符合（由 session 雜湊與 `client_id`、`redirect_uri`、`code_challenge`、`state`、要求的範圍算出）且同一份表單只能送出一次，否則 `403` 頁面。只接受授權頁列出的範圍，`caloud:read` 一律包含。`allow` → `302 <redirect_uri>?code=…&iss=<origin>&state=…`，寫入稽核 `oauth_grant`；`deny` → `302 <redirect_uri>?error=access_denied&iss=<origin>&state=…`。授權碼 10 分鐘內有效、只能用一次。

**POST /oauth/token**（只接受 `application/x-www-form-urlencoded`）

- `grant_type=authorization_code`、`code`、`redirect_uri`、`client_id`、`code_verifier`[、`resource`] → `200 { "access_token": "cld_at_…", "token_type": "Bearer", "expires_in": 3600, "refresh_token": "cld_rt_…", "scope": "caloud:read caloud:deploy" }`。PKCE 或綁定不符 → `400 { "error": "invalid_grant" }`；授權碼重複使用 → `invalid_grant` 並撤銷由它發出的授權。
- `grant_type=refresh_token`、`refresh_token`、`client_id` → 同上格式，並發新的 refresh token、作廢舊的。已作廢的 refresh token 再被使用 → `invalid_grant` 並撤銷整個授權（稽核原因 `replay`）；授權 30 天未使用或已撤銷 → `invalid_grant`。
- 錯誤一律為 RFC 6749 格式 `{ "error": "…", "error_description": "…" }`；`Cache-Control: no-store`。

**POST /oauth/revoke**（RFC 7009）`token`[、`token_type_hint`] → `200`（token 不存在也回 `200`），作廢該 token 所屬的整個授權。

`/oauth/*` 依來源 IP 限速，與 `/api/**` 寫入同一類（每分鐘 120 次）。經 OAuth 的 MCP 操作，稽核來源為 `via=mcp:oauth:<用戶端名稱>:<授權 ID 前 8 碼>`。

### 3.6 後台（Admin API）

平臺後台（[ADR 0010](adr/0010-platform.md)）。全部需要 admin+，寫入動作皆寫稽核。

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/api/admin/domain-pools` | admin+ | FR-OPS-03 |
| POST | `/api/admin/domain-pools` | admin+ | FR-OPS-03 |
| PUT | `/api/admin/domain-pools/{root}` | admin+ | FR-OPS-03 |
| DELETE | `/api/admin/domain-pools/{root}` | admin+ | FR-OPS-03 |
| GET | `/api/admin/reserved-names` | admin+ | FR-OPS-03 |
| POST | `/api/admin/reserved-names` | admin+ | FR-OPS-03 |
| DELETE | `/api/admin/reserved-names/{name}` | admin+ | FR-OPS-03 |
| GET | `/api/admin/blocked-hosts` | admin+ | FR-OPS-03 |
| POST | `/api/admin/blocked-hosts` | admin+ | FR-OPS-03 |
| DELETE | `/api/admin/blocked-hosts/{hostname}` | admin+ | FR-OPS-03 |
| POST | `/api/admin/subdomain-ids` | admin+ | FR-ENV-07 |
| GET | `/api/admin/build-settings` | admin+ | FR-CI-06 |
| PUT | `/api/admin/build-settings` | admin+ | FR-CI-06 |
| GET | `/api/admin/nodes` | admin+ | FR-OPS-04 |
| POST | `/api/admin/nodes/join-tokens` | admin+ | FR-OPS-04 |
| POST | `/api/admin/nodes/{id}/drain` | admin+ | FR-OPS-06 |
| POST | `/api/admin/nodes/{id}/activate` | admin+ | FR-OPS-06 |
| DELETE | `/api/admin/nodes/{id}` | admin+ | FR-OPS-06 |
| GET | `/api/admin/failover` | admin+ | FR-OPS-20、FR-OPS-21 |
| PUT | `/api/admin/failover` | admin+ | FR-OPS-20 |
| PUT | `/api/admin/nodes/{id}/failover` | admin+ | FR-OPS-20 |
| PUT | `/api/admin/nodes/{id}/segment` | admin+ | FR-OPS-19 |
| DELETE | `/api/admin/nodes/{id}/orphans/{env}` | admin+ | FR-OPS-21 |
| GET | `/api/admin/nodes/{id}/upgrade` | admin+ | FR-OPS-28 |
| POST | `/api/admin/nodes/{id}/upgrade` | admin+ | FR-OPS-28 |
| POST | `/api/admin/nodes/upgrade` | admin+ | FR-OPS-28 |
| GET | `/api/admin/node-upgrades` | admin+ | FR-OPS-28 |
| POST | `/api/admin/node-upgrades/{id}/cancel` | admin+ | FR-OPS-28 |
| GET | `/api/admin/upgrade-settings` | admin+ | FR-OPS-29 |
| PUT | `/api/admin/upgrade-settings` | admin+ | FR-OPS-29 |
| GET | `/api/admin/ips` | admin+ | FR-OPS-16 |
| POST | `/api/admin/ips` | admin+ | FR-OPS-16 |
| PUT | `/api/admin/ips/{address}` | admin+ | FR-OPS-16 |
| DELETE | `/api/admin/ips/{address}` | admin+ | FR-OPS-16 |
| PUT | `/api/admin/ips/{address}/assignment` | admin+ | FR-OPS-17 |
| DELETE | `/api/admin/ips/{address}/assignment` | admin+ | FR-OPS-17（收回） |
| POST | `/api/admin/ips/{address}/check` | admin+ | FR-OPS-16 |
| GET | `/api/admin/ips/{address}/forwards` | admin+ | FR-OPS-18 |
| PUT | `/api/admin/ips/{address}/forwards/{port}` | admin+ | FR-OPS-18 |
| DELETE | `/api/admin/ips/{address}/forwards/{port}` | admin+ | FR-OPS-18 |
| GET | `/api/admin/environments` | admin+ | FR-OPS-13 |
| POST | `/api/admin/environments` | admin+ | FR-OPS-13 |
| DELETE | `/api/admin/environments/{subdomain}` | admin+ | FR-OPS-13 |
| GET | `/api/admin/environments/{subdomain}/migrate` | admin+ | FR-OPS-22 |
| POST | `/api/admin/environments/{subdomain}/migrate` | admin+ | FR-OPS-22、FR-OPS-23 |
| GET | `/api/admin/environments/{subdomain}/migrations` | admin+ | FR-OPS-23 |
| POST | `/api/admin/migrations/{id}/cancel` | admin+ | FR-OPS-23 |
| POST | `/api/admin/apps/{id}/handover/check` | admin+ | FR-OPS-30 |
| POST | `/api/admin/apps/{id}/handover` | admin+ | FR-OPS-30 |
| POST | `/api/admin/apps/{id}/handover/clear-target` | admin+ | FR-OPS-30 |
| GET | `/api/admin/apps/{id}/handovers` | admin+ | FR-OPS-30 |
| POST | `/api/admin/handovers/{id}/cancel` | admin+ | FR-OPS-30 |
| POST | `/api/admin/handovers/{id}/clear` | admin+ | FR-OPS-30 |
| GET | `/api/admin/certificates` | admin+ | FR-OPS-10、FR-DOM-05 |
| GET | `/api/admin/github-app` | admin+ | FR-GH-05 |
| PUT | `/api/admin/github-app` | admin+ | FR-GH-05 |

**遷移環境**（FR-OPS-22，[ADR 0048](adr/0048-admin-migrate.md)）

**GET /api/admin/environments/{subdomain}/migrate?node=<id>** → `200`：預檢，不做變更；原節點在線時會向它查詢 volume 與建置映像大小（ADR 0049）。

```json
{ "env": "k2m9xq7a", "from": "node-a", "to": "node-b",
  "blockers": [{ "code": "target_gpu", "text": "目標節點的 GPU 沒有就緒。" }],
  "warnings": [{ "code": "unpreserved", "text": "…" }, { "code": "downtime", "text": "停機約 3 分鐘：…" }],
  "gpus": [{ "service": "llm", "index": 0, "memory_mb": 12288 }],
  "volumes": [{ "name": "caloud-env-k2m9xq7a_db-data", "bytes": 734003200 }],
  "images": [{ "name": "caloud-env/k2m9xq7a/web:98b705d01234", "bytes": 412000000 }],
  "total_bytes": 1146003200, "presync": false, "direct": true, "downtime_secs": 160 }
```

- `blockers` 代碼：`same_node`、`kind`、`target_owner`、`target_offline`、`target_check`、`target_gpu`、`busy`（部署中、暫停、休眠，或已有其他遷移進行中）、`segment`、`subnet`、`source_offline`（原節點離線，讀不到資料）、`config`（設定找不到、使用 `env_file`、原節點找不到上線版本的映像、查詢失敗）、`too_large`（合計超過 200 GB）、`disk`（目標磁碟不到資料的 1.2 倍）；有任何一項不能遷移。
- `warnings` 代碼：`capacity`、`gpu_memory`、`unpreserved`（解析器提示過、沒有掛 volume 的目錄不會搬過去）、`downtime`（一律出現，含估計停機時間與傳輸路徑）。
- `gpus`：在目標節點預計分到的卡（ADR 0047）；沒有 GPU 服務時為空。`presync`：volume 合計 1 GB 以上時在服務運作中先預同步；`direct`：兩台節點在同一個網段群組且都有網段位址時直接傳輸。
- 環境或節點不存在 → `404`。

**POST /api/admin/environments/{subdomain}/migrate** `{ "node": "<id>", "confirm": true, "presync"?: true }` → `202 Migration`：重新預檢；有阻擋 → `409`（訊息為第一項阻擋）；有 `downtime` 以外的警示而 `confirm` 不是 `true` → `409`（訊息列出警示）。通過後在背景依序進行：傳送建置映像 → 預同步（`presync`，預設依大小）→ 凍結（環境 `moving = 1`、`deploying`，Edge 顯示遷移中頁；原節點 `stop`）→ 最後同步 → 兩端清單比對 → 在目標節點以搬過來的映像部署（觸發者 `migrate`，不取得原始碼、不建置、不跑發布前任務）→ 原節點 `release`。切換前任何失敗：還原環境、原節點 `start`、已部署時清除目標節點上的環境。稽核 `env_migrate`（`環境 來源 → 目標; warnings=代碼…`）、`env_migrate_done`／`env_migrate_failed`／`env_migrate_canceled`。

**Migration**

```json
{ "id": "…", "env": "k2m9xq7a", "project": "uuid", "from_node": "node-a", "to_node": "node-b",
  "phase": "sync", "status": "running", "direct": true, "presync": false,
  "bytes_total": 1146003200, "bytes_done": 524288000, "note": null, "error": null,
  "created_by": "0x…", "started_at": 0, "frozen_at": 0, "finished_at": null }
```

- `phase`：`prepare` → `presync` → `freeze` → `sync` → `verify` → `start` → `done`；`status`：`running` | `done` | `failed` | `canceled`。同時只能有一筆 `running`。
- 控制面重啟時，`running` 的遷移標為 `failed`；已凍結的環境回到原節點並標為 `paused`（容器已停止，按「恢復」即可啟動）。

**GET /api/admin/environments/{subdomain}/migrations** → `200 Migration[]`：最近 20 筆，新的在前。

**POST /api/admin/migrations/{id}/cancel** → `200 Migration`：只能在凍結前取消（之後 `409`）；遷移在目前這一項傳輸結束後停止，原節點的服務不受影響。稽核 `env_migrate_cancel`。

系統服務的 volume 交給專案（FR-OPS-30，[ADR 0054](adr/0054-app-volume-handover.md)）：控制面在主機上把系統服務的具名 volume 以 tar 串流經節點通道送給專案 production 環境所在的節點，兩端以資料流的 SHA-256 與檔案清單摘要比對。只複製資料；來源不動，成功後不自動恢復專案。控制面未設定 `CALOUD_HELPER_IMAGE` 時不提供。

**POST /api/admin/apps/{id}/handover/check** `{ "project_id", "volumes": [{ "from", "to" }] }` → `200`：

```json
{ "app_volumes": ["chain3"], "project_volumes": ["chain"], "env": "k2m9xq7a", "node": "runner-a",
  "volumes": [{ "from": "chain3", "to": "chain", "bytes": 1234567, "files": 42 }],
  "total_bytes": 1234567, "eta_secs": 30, "blockers": [{ "code": "not_paused", "text": "…" }] }
```

- `from` 是系統服務 compose 頂層宣告的 volume 名稱，`to` 是專案 production 環境的 compose 頂層宣告的 volume 名稱，兩者可以不同；一次最多 16 個，名稱只接受英數與 `_`、`-`、`.`。`volumes` 傳空陣列時仍回 `app_volumes` 與 `project_volumes`，供介面列出可選的對應。
- `blockers` 的 `code`：`config`（未設定輔助映像）、`app_running`（系統服務沒有停止）、`no_env`（專案還沒有 production 環境）、`not_paused`（專案不是暫停中）、`node_offline`、`volumes`（沒有選、重複或名稱不合法）、`source`（系統服務沒有這個 volume，或主機上找不到）、`target`（專案的 compose 沒有宣告，或查詢失敗）、`target_not_empty`（目標已有資料，不覆寫）、`too_large`（合計超過 200 GB）、`disk`（目標節點磁碟剩餘不到 1.2 倍）、`busy`（已有搬遷或環境遷移進行中）。

**POST /api/admin/apps/{id}/handover**（內容同上）→ `202 Handover`：有阻擋時回 `409`（第一個阻擋的說明）。在背景逐一傳輸與比對，稽核 `app_handover`、`app_handover_done`／`app_handover_failed`／`app_handover_canceled`。

```json
{ "id": "…", "app": "uuid", "project": "uuid", "env": "k2m9xq7a", "node": "uuid",
  "volumes": [{ "from": "chain3", "to": "chain", "bytes": 1234567, "files": 42 }],
  "phase": "transfer", "status": "running", "bytes_total": 1234567, "bytes_done": 0, "written": [],
  "error": null, "created_by": "0x…", "started_at": 1797600000, "finished_at": null }
```

- `phase`：`prepare`、`transfer`、`verify`、`clear`（失敗後清空目標）、`done`；`status`：`running`、`done`、`failed`、`canceled`。
- 失敗或取消時，這次寫入過的目標 volume 會被清空（送一份空的封存）；清不掉的留在 `written`，`error` 會說明。控制面在搬遷中重啟時，紀錄標為 `failed`。

**GET /api/admin/apps/{id}/handovers** → `200 [Handover]`（新到舊，最多 20 筆）。

**POST /api/admin/handovers/{id}/cancel** → `200 Handover`：取消進行中的搬遷（已結束回 `409`）；傳輸中止後視為取消並清空目標。

**POST /api/admin/handovers/{id}/clear** → `200 Handover`：清空失敗或取消後留在 `written` 的目標 volume；專案必須是暫停中、節點在線（否則 `409`）。稽核 `app_handover_clear`。

**POST /api/admin/apps/{id}/handover/clear-target** `{ "project_id", "volume", "confirm": true }` → `200 { "cleared": "名稱" }`：清空專案 production 環境的一個 volume（刪除裡面全部的資料）。專案第一次部署時，服務通常已經在 volume 寫入初始資料，搬遷前要先明確清空。沒有 `confirm: true` 或 volume 不在專案的 compose 裡回 `400`；專案不是暫停中、節點離線或有搬遷進行中回 `409`。稽核 `app_handover_clear_target`。


**DomainPool**

```json
{ "root": "caloud.tw", "purposes": ["production", "staging", "verify"], "cloudflare_zone": "caloud.tw",
  "cloudflare_token_hint": "…a1b2",
  "id_lengths": { "production": 8, "staging": 12, "verify": 16 }, "created_at": 0, "updated_at": 0 }
```

- `root`：主機名稱格式，正規化為小寫。`purposes` 為 `production`、`staging`、`verify`、`system`、`claim`（開放用戶申請子網域，ADR 0043）的子集，至少一個；`production`、`staging`、`verify` 各自只能屬於一個網域池（重複回 `409`）。
- `id_lengths` 每項 6–32，省略時為 8／12／16。`cloudflare_zone` 可為 null。
- `cloudflare_token`（只寫，FR-OPS-03、FR-OPS-14）：POST／PUT 可帶。省略表示不變；空字串表示清除。
  - 有值時必須同時有 `cloudflare_zone`。Caloud 會以該權杖呼叫 Cloudflare `GET /zones?name=<zone>`，查無 zone 或權杖無效回 `400`。
  - 驗證通過後以主金鑰加密保存；未設定 `CALOUD_MASTER_KEY` 回 `400`。
  - 回應只會出現 `cloudflare_token_hint`（末 4 碼，未設定時為 null）。
  - 設定權杖後，Caloud 會為 `root` 與 `*.root` 申請 wildcard 憑證（FR-OPS-10），進度見 `GET /api/admin/certificates`。
- **PUT** 本體同 POST 但不含 `root`；**DELETE** → `204`。

**Certificate**（`GET /api/admin/certificates` 回傳陣列，依 `name` 排序，ADR 0016）

```json
{ "name": "caloud.tw", "kind": "dns01", "names": ["caloud.tw", "*.caloud.tw"], "status": "issued",
  "not_after": 1800000000, "error": null, "next_attempt": null, "staging": false, "updated_at": 0 }
```

- `kind`：`dns01`（網域池）| `http01`（已驗證網域）。`status`：`pending` | `issued` | `failed`。
- `failed` 時 `error` 是最後一次的錯誤訊息，`next_attempt` 是下次重試時間（退避：1 小時起、最多 24 小時）。
- `staging` 表示目前使用 Let's Encrypt staging（`CALOUD_ACME_STAGING=true`），瀏覽器不信任這類憑證。

**ReservedName** `{ "name": "www", "created_at": 0 }`。**POST** `{ "name": "support" }`：1–32 字元，`a-z`、`0-9`、`-`，轉為小寫；重複回 `409`。3 字元以上的保留字連「包含」它的 ID 也排除，較短的只排除完全相同者。預設保留：`www`、`app`、`api`、`mcp`、`docs`、`status`、`admin`、`login`、`cafeca`、`caloud`。

**BlockedHost** `{ "hostname": "q7v2m4kx.caloud.tw", "reason": "檢舉：仿冒登入頁", "created_by": "0x…", "created_at": 0 }`。**POST** `{ "hostname", "reason" }`：`reason` 1–200 字。

**POST /api/admin/subdomain-ids** `{ "kind": "production" }` → `200 { "id": "jo4f8rk4", "hostname": "jo4f8rk4.caloud.tw" }`：依該用途的網域池產生一個目前可用的 ID（FR-ENV-07），**不保留**；沒有對應網域池回 `400`。

**Node**

```json
{ "id": "uuid", "name": "runner-tky-01", "owner": null, "status": "active",
  "specs": { "cpu_cores": 16, "arch": "x86_64", "memory_bytes": 68719476736, "disk_free_bytes": 1932735283200,
             "os": "Ubuntu 24.04", "gvisor": true, "buildkit": true, "isolation": true, "self_check": null, "agent_version": "0.1.0", "agent_commit": "4b8aadd",
             "gpus": [ { "name": "NVIDIA GeForce RTX 4060 Ti", "memory_mb": 16380 } ], "gpu_driver": "580.178.04", "gpu_ready": true, "gpu_check": null, "lan_addr": "192.168.1.21" },
  "allocatable": { "cpu_millis": 14400, "memory_bytes": 61847529062 },
  "allocated": { "cpu_millis": 0, "memory_bytes": 0 },
  "used": { "cpu_millis": 820, "memory_bytes": 2147483648 },
  "gpu_usage": [ { "index": 0, "name": "NVIDIA GeForce RTX 4060 Ti", "memory_mb": 16384, "allocated_mb": 12288,
                   "envs": [ { "env": "k2m9xq7a", "hostname": "k2m9xq7a.caloud.tw", "service": "llm", "memory_mb": 12288 } ] } ],
  "env_count": 3, "last_seen": 0, "created_at": 0 }
```

- `status`：`active` | `draining` | `offline`。`owner` 為 null 表示平臺節點（自有設備見 M7）。
- `allocatable` 為偵測規格保留 10% 給主機後的可配置量，由控制面計算（FR-OPS-08）；`allocated` 為調度已配置量；`used` 為最近一次心跳回報的主機用量。
- `gpu_usage`（ADR 0047）：每張卡的顯示記憶體總量（標稱容量，`nvidia-smi` 回報值扣掉驅動保留的部分補回整數 GiB，ADR 0047 §2）、已配置量與分到這張卡的環境服務；`env_count`：節點上的環境數。

**POST /api/admin/nodes/join-tokens** `{ "expires_in_minutes": 60 }` → `201 { "token": "caloud_join_…", "expires_at": 0 }`：一次性加入權杖，只在此回應出現；`expires_in_minutes` 1–60，預設 60。

**POST /api/admin/nodes/{id}/drain** → `200 Node`（`draining`，不再接新工作，FR-OPS-06）；**/activate** → `200 Node`（`active`，節點須在線，離線回 `409`）。

**DELETE /api/admin/nodes/{id}** → `204`；只有 `draining` 或 `offline` 的節點可移除，否則 `409`；節點上還有環境時也回 `409`（「節點上還有 N 個環境，請先重新部署到其他節點」，ADR 0035）。移除後該節點權杖失效。

**自動搬移**（FR-OPS-20、FR-OPS-21，[ADR 0039](adr/0039-auto-failover.md)）

**PUT /api/admin/nodes/{id}/segment** `{ "segment": "office-hinet" | null }` → `200 Node`（`Node` 另有 `segment`）。設定節點的網段群組（1–32 字元的小寫英數與 `-`；`null` 清除）。同一群組的節點必須在同一個 L2 網段，群組內的直連 IP 才能掛在任一台上（[ADR 0042](adr/0042-runner-direct-ip.md)）。節點上的環境正在使用這個群組的 IP 時回 `409`。

**GET /api/admin/failover** → `200 { "enabled": true, "threshold_minutes": 5, "paused_reason": null, "nodes": [ { "id", "name", "status", "failover": true, "offline_secs": 0 } ], "orphans": [ { "node", "node_name", "env", "stopped_at" } ] }`

- `paused_reason`：同時離線的平臺節點超過半數時，自動搬移暫停並在此說明；節點恢復後自動清除。
- `nodes`：平臺節點與各自的開關；`offline_secs` 為離線節點距離最後一次心跳的秒數。
- `orphans`：節點重新連線時被停下的環境（已搬到其他節點，或控制面已沒有紀錄）；容器已停止，volume 保留 7 天後由 agent 清除。

**PUT /api/admin/failover** `{ "enabled": true, "threshold_minutes": 5 }` → `200`（同 GET）；`threshold_minutes` 範圍 1～60。

**PUT /api/admin/nodes/{id}/failover** `{ "enabled": false }` → `200`（同 GET）；關閉後這個節點離線時不自動搬移（例如預定維護）。只適用平臺節點。

**DELETE /api/admin/nodes/{id}/orphans/{env}** → `204`；要求 agent 立即刪除這個殘留環境與其 volume（節點需在線，否則 `409`）。

**Runner 更新**（FR-OPS-28、FR-OPS-29，[ADR 0051](adr/0051-runner-upgrade.md)）

`NodeUpgrade`：`{ "id", "node", "from_commit", "to_commit", "status", "trigger", "batch", "seq", "waiting_reason", "error", "created_by", "created_at", "started_at", "finished_at" }`。`status`：`queued`（批次排隊）→ `waiting`（等節點上的工作完成）→ `running`（已送出 `upgrade`）→ `done`｜`failed`｜`rolled_back`｜`canceled`；`trigger`：`manual`｜`batch`｜`auto`。一次只有一台 `running`，更新中的節點不接新工作。`GET /api/admin/nodes` 的 `Node` 另有 `upgrade`（進行中或 24 小時內最近一筆，沒有時省略）；`specs` 另有 `capabilities`（`["upgrade"]`）與 `upgrade`（agent 回報的上次結果）。

**GET /api/admin/nodes/{id}/upgrade** → `200 { "node", "name", "current", "target", "blockers": [ { "code", "message" } ], "busy": [ "部署 abcd1234（production）", … ], "manual_command"? }`。阻擋代碼：`up_to_date`、`unsupported`（舊版 agent，附 `manual_command`）、`offline`、`no_agent`（控制面沒有附帶 agent）、`active`（已在更新）。`busy` 是節點上進行中的部署、驗證、遷移：不阻擋，更新會等它們完成。

**POST /api/admin/nodes/{id}/upgrade** → `202 NodeUpgrade`（`waiting`）；有阻擋 → `409`（訊息為第一項）。

**POST /api/admin/nodes/upgrade** → `202 [NodeUpgrade]`：所有可以更新的平臺節點依序排隊（沒有環境 → 環境少 → 有 GPU）；沒有 → `409`。任一台 `failed`／`rolled_back` 時同批次其餘的改為 `canceled`。

**GET /api/admin/node-upgrades** → `200 [NodeUpgrade]`：進行中的在前，最多 50 筆。**POST /api/admin/node-upgrades/{id}/cancel** → `200 NodeUpgrade`；只有 `queued`、`waiting` 可取消，否則 `409`。

**GET /api/admin/upgrade-settings** → `200 { "auto_enabled": true, "auto_time": "03:00", "utc_offset_minutes": 480, "last_auto_date": "2026-12-14" | null }`。**PUT** `{ "auto_enabled", "auto_time", "utc_offset_minutes"? }` → `200`（同 GET）；`auto_time` 為 `HH:MM`，位移 −720～840。自動更新每天在當地時間 `auto_time` 之後 3 小時內建立一個批次（`trigger: auto`），同一天只做一次。

稽核動作：`node_upgrade`、`node_upgrade_all`、`node_upgrade_cancel`、`node_upgrade_result`（`done`／`failed: …`／`rolled_back: …`）、`node_upgrade_auto`、`upgrade_settings`。

稽核動作：`failover_settings`、`env_failover`（已搬移）、`env_failover_skip`（依專案設定不搬移）、`env_failover_wait`（搬移失敗，例如容量不足，稍後重試）、`failover_pause`、`failover_resume`、`node_orphan_delete`。

**固定 IP 池**（FR-OPS-16、FR-OPS-17，[ADR 0037](adr/0037-ip-pool.md)、[ADR 0040](adr/0040-edge-ip-relay.md)）

**IpAddress**

```json
{ "address": "203.0.113.9", "location": "edge", "bind_address": null, "usage": "dedicated", "status": "ready", "note": "", "checked_at": 0, "created_at": 0,
  "target_kind": "environment", "target": "jhp72w0x", "target_label": "Unimatrix（jhp72w0x.caloud.tw）", "assigned_at": 0,
  "dns_status": "ok", "dns_error": null, "redeploy_needed": false, "forwards": 0 }
```

- `usage`：`shared`（共用，給所有網域）｜`dedicated`（專屬，分配給一個對象）。`status`：`pending`（尚未檢查）｜`ready`｜`unreachable`。
- `target_kind`：`app`（系統服務，`target` 為 App ID）｜`environment`（production 環境，`target` 為子網域 ID）｜`domain`（單一主機名稱）。未分配時三個 `target*` 欄位為 null；對象已不存在時 `target_label` 為 null，這個 IP 不服務任何網域。
- `dns_status`（只有分配給環境時有意義）：`none`（不需要：平臺子網域所屬的網域池沒有 Cloudflare 權杖）｜`pending`（IP 還沒檢查通過，通過後自動建立）｜`ok`（A／AAAA 記錄已建立）｜`error`（建立失敗，原因在 `dns_error`，再按一次檢查會重試）。未分配時為 null。
- `redeploy_needed`：分配給特權系統服務，而最近一次成功部署還沒有把主機 port 綁到這個 IP 時為 true（ADR 0037 §5）。

**POST /api/admin/ips** `{ "address": "203.0.113.9", "usage": "shared" | "dedicated", "note"?, "bind_address"? }` → `201 IpAddress`；位址會正規化；`400` 格式錯誤或不能對外使用的位址；`409` 已登記。

**PUT /api/admin/ips/{address}** `{ "usage"?, "note"? }` → `200 IpAddress`；分配中的 IP 不能改為共用、最後一個共用 IP 不能改為專屬（`409`）。

**DELETE /api/admin/ips/{address}** → `204`；分配中或最後一個共用 IP（還有其他 IP 時）回 `409`。

**PUT /api/admin/ips/{address}/assignment** `{ "kind": "app" | "environment" | "domain", "target": "…" }` → `200 IpAddress`；**DELETE** 同一路徑為收回（`200 IpAddress`；PUT 傳 `null` 也可以）；只有專屬 IP 可以分配；已分配時直接改派。變更後路由規則立即重新載入。原本分配給環境並建有 Cloudflare 記錄時，收回或改派會先刪除記錄；刪除失敗回 `503`，分配不變。分配給系統服務時，主機 port 在下一次部署才改綁或解除（不自動重新部署）。

**POST /api/admin/ips/{address}/check** → `200 IpAddress`：平臺連到該位址的 `:80` 讀取 `/.well-known/caloud-ip`，回應等於登記的位址才是 `ready`，否則 `unreachable`。結果為 `ready` 且分配給環境時，一併建立（或重試）Cloudflare A／AAAA 記錄。

**Runner 直連的 IP**（FR-OPS-19，[ADR 0042](adr/0042-runner-direct-ip.md)）

- **POST /api/admin/ips** 可帶 `"location"`：`"edge"`（預設）或一個已有節點的網段群組名稱。直連 IP 只支援 IPv4。FR-OPS-46 選填 `bind_address` 為 Runner 既有 RFC1918 私址，此時 address 為外部 EIP，群組內私址不可重複，禁止 egress，僅接受 UDP 4720 → 4720，由 AWS 安全群組限制來源；沒有節點屬於這個群組回 `400`。
- **PUT …/assignment** 對直連 IP 只接受 `kind: "environment"`，可帶 `"egress": true`（環境的出站流量也用這個 IP）。環境目前所在的節點不在這個群組回 `409`。直連 IP 不會改變任何 DNS 記錄，HTTP／HTTPS 仍經 Edge。
- `IpAddress` 另有 `egress`、`error`（節點回報的錯誤，例如「這個位址是主機自己的位址」）、`node_name`（IP 目前掛在哪個節點；Edge 的 IP 為 null）。直連 IP 的 `status` 由節點回報：分配後節點綁定成功為 `ready`，失敗為 `unreachable`，未分配為 `pending`。
- **POST …/check** 對直連 IP 不做連線檢查，只把清單重新送給節點並回傳目前狀態。
- 轉發表（見下）對直連 IP 可用 `protocol: "udp"`；一般直連禁止 25，AWS EIP 僅允許 UDP 4720 → 4720；不接受 `proxy_protocol`；`listening` 一律為 null（以 IP 的 `status` 為準）。

**port 轉發**（FR-OPS-18、FR-OPS-19，[ADR 0041](adr/0041-ip-port-forwards.md)）

**GET /api/admin/ips/{address}/forwards** → `200`：

```json
{ "forwards": [ { "protocol": "tcp", "port": 5432, "service": "db", "target_port": 5432, "proxy_protocol": false, "listening": true } ],
  "services": ["web", "api", "db"] }
```

- `listening`：轉接容器最近一次回報的結果。`true` 監聽中｜`false` 綁不上（IP 沒有掛在主機網卡上，或 port 被主機上其他程式占用）｜`null` 轉接容器 15 秒內沒有回報（沒有啟動，或變更後還沒輪到下一次同步）。
- `services`：分配對象的 service 名稱，供介面選擇；沒有分配或分配給單一網域時為空陣列。

**PUT /api/admin/ips/{address}/forwards/{port}** `{ "service": "db", "target_port": 5432, "protocol"?: "tcp", "proxy_protocol"?: false }` → `200`（同 GET 的回應）。新增或更新這個 port 的轉發。`400`：IP 不是專屬、還沒分配或分配給單一網域；`service` 不是對象的 service；port 不在 1–65535，或是不可轉發的 port（25、80、443、Caloud 本體使用的 port）。`409`：這個 IP 已有 32 筆轉發。變更後路由立即重新載入，轉接容器最慢 3 秒後開始監聽。

**DELETE /api/admin/ips/{address}/forwards/{port}**（`?protocol=udp`，預設 tcp）→ `200`（同 GET 的回應）；不存在回 `404`。

`IpAddress` 另有 `forwards`：這個 IP 的轉發筆數。收回或改派到另一個對象時，轉發表一併清除。

`GET /api/projects/{id}` 另回 `ips`：這個專案 production 環境的專屬 IP（字串陣列，FR-OPS-17）。用戶主機名稱的 `dns_records`（根網域的 A／AAAA）與「已指向」判斷：IP 池有檢查通過（`ready`）的位址時，以環境的專屬 IP（沒有則共用 IP）為準；沒有可用的位址時維持以環境平臺子網域解析到的位址為準。還沒檢查或連不到的 IP 不會拿來請用戶設定 DNS。

稽核動作：`ip_create`、`ip_update`、`ip_delete`、`ip_assign`、`ip_release`。



- `specs.isolation`：agent 自我檢查通過（FR-OPS-12，[ADR 0015](adr/0015-runner-sandbox.md)）；`specs.self_check` 為未通過的原因（通過時為 null）。平臺環境只調度到 `isolation: true` 的平臺節點。`specs.buildkit`：建置網路 `caloud-build` 與 BuildKit 映像就緒（ADR 0018），從原始碼部署只調度到這類節點。`specs.gpus`、`specs.gpu_driver`：偵測到的 NVIDIA GPU；`specs.gpu_ready`：GPU 自我檢查通過（驅動在 gVisor 支援清單、`runsc-gpu` 已註冊、探測容器看得到 GPU），`specs.gpu_check` 為未通過的原因；宣告 GPU 的環境只調度到 `gpu_ready: true` 的節點（FR-ENV-13，[ADR 0022](adr/0022-gpu.md)）。沒有舊欄位的 agent 視為沒有 GPU。

**Environment**（FR-OPS-13）

```json
{ "subdomain": "k2m9xq7a4tz1ab3c", "hostname": "k2m9xq7a4tz1ab3c.caloud.tw", "kind": "verify",
  "node": "uuid", "subnet_index": 0, "status": "running", "error": null,
  "public_service": "web", "public_port": 80, "services": [ { "name": "web", "ip": "10.240.0.10" } ],
  "project": "uuid", "project_name": "LLM Studio", "gpus": [ { "service": "llm", "index": 0, "memory_mb": 12288 } ],
  "created_by": "0x…", "created_at": 0, "updated_at": 0 }
```

- `project`、`project_name`：所屬專案與名稱（M7-63，後台節點頁顯示用）；維運者開的環境為 null。`gpus`：GPU 服務分到的卡（ADR 0047）。

- `status`：`deploying` → `running` | `failed`；刪除時 `destroying`，agent 回報後紀錄移除。
- **POST** `{ "kind", "compose_yaml", "public_service", "public_port", "node_id"? }` → `201 Environment`（`deploying`）：
  - `kind`：`production` | `staging` | `verify`；子網域 ID 依該用途的網域池產生（FR-ENV-07）。
  - `compose_yaml` 以平臺政策（[07 §3.6](07-security.md#36-平臺-app-政策)）檢查；M4 只接受 image，含 `build` 回 `400`。
  - `public_service` 必須在 compose 中；`public_port` 1–65535。
  - 依可配置量選擇 `isolation: true` 的平臺節點（可指定 `node_id`）；沒有可用節點回 `409`；沒有對應網域池回 `400`。
  - 調度時每個服務保留 250 millicores、512 MiB，執行上限為 1 核、1 GB、512 個 process（ADR 0015）。
- **DELETE** → `202`；節點在線時送出 `destroy`，否則直接刪除紀錄。
- 環境為 `running` 時，Edge 將 `hostname` 經該節點的通道轉發到對外服務的固定 IP 與 port（M4-07）。

### 3.7 專案（平臺）

FR-OPS-39 · ADR 0056。下列唯讀操作沿用 projects::owned。專案列表與專案詳情增加 operations（正式狀態、最近探測與可用率、發布階段及估算）。
- `GET /api/projects/{id}/monitor?hours=24`，hours 限 1、24、168，回傳 health、at、containers（各容器含 48 格 CPU 與記憶體 points）、events、points、summary 與樣本覆蓋。無資料為 null。部署紀錄增加階段時間，deployment.logs 增加行號。
- FR-OPS-39、FR-ENV-21 監控根層新增 `gpu_memory`。最新有效樣本逐卡回傳 `index`、`reserved_mib`（本環境同卡合計，按標稱容量排程）、`used_mib`、`total_mib`（整張卡實測）及 `utilization_pct`（當次整卡忙碌率）。無有效樣本或無卡為空陣列，舊 Runner 或無讀值的欄位為 null。`summary.gpu` 仍為選定時段的平均忙碌率。
- FR-OPS-40 專案摘要增加 `history`（過去 24 小時每小時最差狀態）與 `last_incident`（最後異常樣本秒數）。監控補充 `window_start`、`window_end`、`matrix`（入口 service 為 null，及各服務的 current、24 個 cells、近期記憶體、異常時間、每個服務最近 100 次狀態轉換 transitions）、`actions`（僅動作、時間）、`recovery`。`PUT /api/projects/{id}/recovery` 接受 service、enabled、revision，設定正式對外服務授權，回傳 enabled。Runner 內部 `RECOVER <env> <service> <容器 ID>` 僅按 ADR 0058 啟動已退出容器，舊 Runner 回錯不變更。
- POST staging 支援選填 trial（service、from_mb、memory_mb），僅限正式線上版本，重新檢查原值與額度。只修改本次 Staging 服務記憶體和調度預留，重新部署原版本可還原。
- `GET /api/projects/{id}/deployments/{run}/logs`，回傳該專案該次部署的 id、stage、line、at 陣列，最多 500 行。

平臺專案（[ADR 0010](adr/0010-platform.md)）：以公開儲存庫網址建立，背景取得並解析（[ADR 0014](adr/0014-analyzer-crate.md)），用戶在確認頁確認後才進入驗證（M6）。member+ 可建立，擁有者或 admin+ 可管理；寫入動作皆寫稽核。

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/api/projects` | member+ | FR-GH-04（admin+ 看全部） |
| POST | `/api/projects` | member+ | FR-GH-04、FR-AN-06 |
| GET | `/api/projects/{id}` | 擁有者 | FR-AN-04 |
| PATCH | `/api/projects/{id}` | 擁有者 | FR-AN-06 |
| DELETE | `/api/projects/{id}` | 擁有者 | FR-AN-10 |
| POST | `/api/projects/{id}/analysis` | 擁有者 | FR-AN-10 |
| POST | `/api/projects/{id}/deploy` | 擁有者 | FR-ENV-12 |
| POST | `/api/projects/{id}/verify` | 擁有者 | FR-CI-01 |
| GET | `/api/projects/{id}/verifications` | 擁有者 | FR-RPT-02 |
| GET | `/api/projects/{id}/monitor` | 擁有者 | FR-OPS-39 |
| PUT | `/api/projects/{id}/recovery` | admin+ | FR-OPS-40 |
| GET | `/api/projects/{id}/deployments/{run}/logs` | 擁有者 | FR-OPS-39 |
| GET | `/api/projects/{id}/deployments` | 擁有者 | FR-ENV-14 |
| GET | `/api/projects/{id}/logs` | 擁有者 | FR-APP-19 |
| GET | `/api/verifications/{id}` | 專案擁有者 | FR-RPT-01 |
| POST | `/api/verifications/{id}/cancel` | 專案擁有者 | FR-CI-04 |
| GET | `/api/verifications/{id}/report` | 專案擁有者 | FR-RPT-03 |
| GET | `/api/projects/{id}/vars` | 擁有者 | FR-ENV-05 |
| PUT | `/api/projects/{id}/vars` | 擁有者 | FR-ENV-05 |
| PUT | `/api/projects/{id}/primary-host` | 擁有者 | FR-DOM-18 |
| POST | `/api/projects/{id}/vars/generate` | 擁有者 | FR-ENV-20 |
| PUT | `/api/projects/{id}/analysis` | 擁有者 | FR-AN-03、FR-AN-04 |
| GET | `/api/projects/{id}/volume-fix` | 擁有者 | FR-ENV-15 |
| PUT | `/api/projects/{id}/limits` | admin+ | FR-ENV-16 |
| PUT | `/api/projects/{id}/gpu` | 擁有者 | FR-ENV-21 |
| POST | `/api/projects/{id}/pause` | 擁有者 | FR-ENV-17 |
| POST | `/api/projects/{id}/resume` | 擁有者 | FR-ENV-17 |
| POST | `/api/projects/{id}/staging` | 擁有者 | FR-ENV-02 |
| DELETE | `/api/projects/{id}/staging` | 擁有者 | FR-ENV-02 |
| GET | `/api/projects/{id}/keys` | 擁有者 | FR-MCP-13 |
| POST | `/api/projects/{id}/keys` | 擁有者 | FR-MCP-13 |
| DELETE | `/api/projects/{id}/keys/{kid}` | 擁有者 | FR-MCP-13 |
| POST | `/api/projects/{id}/volume-fix` | 擁有者 | FR-ENV-15 |

**Project**

```json
{ "id": "uuid", "owner": "0x…", "name": "SwarmStorage", "repo_url": "https://github.com/CAFECA-IO/SwarmStorage",
  "git_ref": null, "branch": "main", "root": "", "status": "needs_review", "error": null,
  "confirmed_analysis": null, "created_at": 0, "updated_at": 0 }
```

- `status`：`analyzing` → `needs_review` | `error`；確認後 `confirmed`。重新解析時回到 `analyzing`，完成後若最新解析已確認則回 `confirmed`，否則 `needs_review`。
- `git_ref` 為 null 表示儲存庫的預設分支，`branch` 為解析時取得的分支名稱。

列表（`GET /api/projects`）的每個專案另含 `verify_status`：最近一次驗證的狀態（沒有時為 null；ADR 0020）。

**POST /api/projects** `{ "repo_url", "git_ref"?, "root"?, "name"? }` → `202 Project`（背景解析）。`repo_url` 須為 `https://` 且不含帳密；`git_ref`、`root` 規則同 §3.4 的 `git_ref`、`git_path`；`name` 省略時取儲存庫名稱（1–64 字）。超過 20 個專案回 `409`。

**GET /api/projects/{id}** → `200 { "project": Project, "analysis": Analysis | null, "confirmed": Analysis | null }`，`analysis` 為最新一筆：

```json
{ "id": "uuid", "git_ref": "HEAD", "commit": "98b705d…", "created_at": 0,
  "result": { "source": { "kind": "template", "template": "node/next" }, "root": "", "compose_dir": "",
              "compose": "services: …", "services": [ { "name": "web", "role": "app", "port": 3000, "public": true, "gpu": false } ],
              "env": [ { "name": "PORT", "provider": "platform", "evidence": [], "build_time": false, "varies_by_env": false, "optional": false } ],
              "findings": [ { "key": "port", "message": "…", "confidence": "high", "evidence": [ { "file": "package.json", "line": 23 } ] },
                            { "key": "persistent_dir", "message": "…", "confidence": "medium", "evidence": [], "volume": { "service": "web", "target": "/app/.data" } } ],
              "errors": [], "needs_confirmation": false },
  "compose": null, "public_service": null, "acknowledged": [], "confirmed_by": null, "confirmed_at": null, "confirmed_via": null }
```

- `result` 為 `caloud_analyzer::Analysis`；`compose` 為用戶編輯版（null 表示使用 `result.compose`）。
- `env[].build_time`：建置時寫入前端的變數（FR-AN-09）；`env[].varies_by_env`：值隨環境不同（網址、origin 類），staging 與 production 需各自建置。舊紀錄缺少時視為 false。
- M5-08 新增的 finding `key`：`persistent_dir`（FR-AN-07）、`system_package`、`native_module`（FR-AN-08）、`build_env`（FR-AN-09）。
- ADR 0024：`env[].optional` 為程式中有預設值的變數（FR-AN-12）；`env[].image_value` 為 Dockerfile 最終階段 `ENV` 提供的值（沒有時省略）；`persistent_dir` 能確定容器內路徑時附 `volume: { service, target }`，可用 `volume-fix` 加上 volume。舊紀錄缺少時視為 false／無。
- `confirmed_via`：`user`（用戶確認）或 `auto`（設定相同，沿用上一份確認，ADR 0024）。
- 回應另有 `confirmed_diff`：最新解析未自動沿用確認時（設定有變動），最新與確認版本有效 compose 的差異 `{ "before", "after" }`；相同或沒有確認時為 null。
- 回應另有 `analyzer: { "revision", "stale" }`（FR-AN-10，M9-43）：`revision` 是目前分析器的修訂（由分析器原始碼算出的指紋，也記在每筆解析的 `result.revision`）；`stale` 表示確認的解析（沒有確認時為最新一筆）是舊版分析器產生的，或沒有修訂（舊資料）。

**PATCH /api/projects/{id}** `{ "name"?, "git_ref"?, "root"?, "commit_header"?, "deploy_strategy"?, "failover"? }` → `200 Project`；`failover`（FR-ENV-18）：`auto`｜`restore`｜`manual`，或 null 回到預設（沒有 volume 為 `auto`，有 volume 為 `restore`；還原式搬移完成前 `restore` 的行為等同 `manual`）。`GET /api/projects/{id}` 另回 `failover: { "mode": "auto" | "restore" | "manual" | null, "effective": "auto", "has_volumes": false }`；`deployment` 另有 `failover_at`、`failover_from`、`failover_note`（最近一次自動搬移或未搬移的說明）與 `moving`；`migration`（ADR 0049）為進行中或最近 7 天的 Admin 遷移 `{ status, phase, started_at, frozen_at, finished_at }`，沒有時為 null（不含節點資訊）。`deploy_strategy`：`auto`（預設藍綠，必要時改先停後啟）或 `recreate`（一律先停後啟，ADR 0031）；`commit_header`（布林，預設 true）控制專案環境的回應是否帶 `X-Caloud-Commit`（ADR 0023）；`git_ref` 或 `root` 改變時重新解析（`git_ref` 給空字串表示預設分支）。

**DELETE /api/projects/{id}** → `204`；同時刪除解析紀錄與取得的原始碼。

**POST /api/projects/{id}/analysis** → `202 Project`：以目前設定重新取得並解析；解析中回 `409`。新結果另存一筆，已確認的版本不變（FR-AN-10）；設定相同時自動沿用確認（ADR 0024）。

**PUT /api/projects/{id}/analysis** `{ "compose"?, "public_service", "acknowledged": [0, 3] }` → `200 Project`（`confirmed`），確認最新一筆解析：

- `acknowledged`：`result.findings` 中 `confidence: "low"` 的索引必須全部列出，否則 `400` 並列出缺少的項目（FR-AN-04）。
- `compose`：用戶編輯版，以平臺政策（[07 §3.6](07-security.md#36-平臺-app-政策)）檢查，`ports`、`env_file` 也不接受；不送時使用 `result.compose`，若為 null（解析有阻擋項）則必須送。
- `public_service`：必須是 compose 中的服務。
- 解析中或沒有解析結果回 `409`。

**POST /api/projects/{id}/deploy** → `202 Deployment`（FR-ENV-12，ADR 0018）：專案必須已確認（否則 `409`）；第一次部署時配置 production 環境（8 字元子網域，之後固定）；部署中再呼叫回 `409`；沒有可用節點回 `409`。環境所在的節點已離線（`offline`）或已移除時，改在其他可用節點重建，子網域不變，volume 資料不搬移（ADR 0035，staging 同理）；節點仍為 active 但暫時斷線時回 `409`。請求內容 `{ "force"?: false, "commit"?: "40 碼 sha", "confirm_migration"?: false }`。

**解析規則更新後自動重新解析**（FR-AN-10，M9-43）：`POST /api/projects/{id}/deploy`（未帶 `commit`）與 `POST /api/projects/{id}/verify` 開始前，若確認的解析 `stale` 且最新一筆也是舊版分析器產生的，先同步重新取得儲存庫並解析（稽核 `project_analyze`，`via=auto`）。結果與確認的設定相同時依 ADR 0024 沿用確認並繼續；不同時回 `409`「解析規則已更新，已自動重新解析，結果與先前確認的設定不同…」，專案變為 `needs_review`，確認後再試；重新解析失敗回 `409` 並附原因。帶 `commit` 部署指定版本、PR 驗證不重跑。

原節點放不下新的需求時（FR-ENV-24，[ADR 0053](adr/0053-migrate-on-insufficient-node.md)，staging 同理）：既有環境部署前檢查原節點的 GPU 分卡，以及需求比目前配置多時的 CPU 與記憶體；放不下而其他節點放得下時，系統先以帶資料遷移（FR-OPS-23）把上線中的版本搬到放得下的節點，再部署新的設定，照常回 `202`。

- 具名 volume 合計 1 GB 以上且沒有帶 `confirm_migration: true` 時回 `409`，本體除了 `error` 另帶 `needs_migration`：`{ "reasons": ["gpu" | "cpu" | "memory"], "to": "目標節點名稱", "volume_bytes", "downtime_secs", "presync" }`；用戶端顯示計畫，確認後以同一個請求加上 `confirm_migration: true` 重送。計畫以重送當時重新計算的為準。
- 沒有任何節點放得下、遷移的預檢有阻擋（使用 `env_file`、合計超過 200 GB、目標磁碟不足、已有其他遷移進行中）或服務不是運作中時回 `409` 並說明原因。
- 遷移失敗時環境回到原節點、維持原版本；遷移成功但新的設定沒有開始部署時，環境留在新節點、維持原版本，原因寫在遷移紀錄的 `note` 與部署輸出。
- 驗證通過後的自動部署（含 push）遇到需要確認時不遷移，原因寫入該次驗證的 `deploy_note`。

`GET /api/projects/{id}` 另回 `deployment`（未部署為 null）：

```json
{ "subdomain": "q7v2m4kx", "hostname": "q7v2m4kx.caloud.tw", "url": "https://shop.example.com",
  "public_host": "shop.example.com", "primary_host": "shop.example.com", "system_url": "https://q7v2m4kx.caloud.tw",
  "status": "deploying", "stage": "build", "in_progress": true, "pending_changes": false,
  "commit": "98b705d…", "target_commit": "98b705d…", "running_commit": "4c1e2f0…", "deployed_at": 0,
  "services": [ { "name": "web", "image": "caloud-env/q7v2m4kx/web:98b705d01234", "commit": "98b705d01234" } ],
  "branch_commit": "98b705d…", "branch_verify": "passed",
  "error": null, "node": "uuid", "updated_at": 0,
  "vars_pending": false, "missing_vars": [ "SESSION_SECRET" ],
  "strategy": { "mode": "blue_green", "reasons": [] },
  "logs": [ { "stage": "build", "line": "#5 [2/4] RUN npm ci", "at": 0 } ] }
```

- `status`：`deploying` → `running` | `failed`；`stage`：`fetch`、`build`、`release`、`start`、`health`，成功後為 `done`。暫停時為 `paused`、恢復中為 `resuming`（ADR 0026）。

**POST /api/projects/{id}/pause** → `202 Deployment`（FR-ENV-17，[ADR 0026](adr/0026-project-pause.md)）：環境須為 `running`、沒有部署進行中、節點在線（否則 `409`）；停止容器，保留 volume、子網域與節點預留量；Edge 對該網址回 `503`。暫停期間 `deploy`（含指定 commit）與 `volume-fix` 的 `deploy: true` 回 `409`，push 只驗證不部署，通過後的自動部署改記 `deploy_note`。**POST /api/projects/{id}/resume** → `202 Deployment`：環境須為 `paused`；以原容器啟動（不重新建置），完成後回到 `running`。稽核 `project_pause`、`project_resume`。
- 版本（ADR 0023）：`target_commit`（同 `commit`）是本次部署的目標；`running_commit` 與 `deployed_at` 只在健康檢查通過時更新，部署失敗時仍是上一個成功的版本（從未成功為 null）；`services[].image` 是容器實際的映像，`commit` 由平臺映像標籤取得（現成映像為 null）；`branch_commit` 為最新解析的 commit，`branch_verify` 為它最近一次驗證的狀態（沒有時為 null）。`logs` 為最近 300 行。
- 重新部署時，`fetch`、`build` 階段舊版仍在執行（`status` 維持 `running`）；這兩個階段失敗時 `status` 仍為 `running`，`error` 與 `stage` 指出失敗的階段。
- 先停後啟：進入 `start` 後舊版停止，路由暫時移除，健康檢查通過後恢復。
- 藍綠（ADR 0031）：`start` 與 `health` 階段 `status` 維持 `running`，舊版持續服務；新 slot 探測成功後路由立即切換；`start` 失敗時舊版仍在執行。
- `strategy`：`{ "mode": "blue_green" | "recreate", "reasons": ["…"] }`，下次部署會採用的策略與改用先停後啟的原因（ADR 0031）。
- `pending_changes`：最新解析的設定與確認版本不同（未自動沿用確認，ADR 0024）；確認前部署仍使用確認時的 commit。設定相同時部署最新解析的 commit。
- 需要有通過自我檢查且具備建置環境（`specs.buildkit`）的平臺節點；compose 宣告 GPU 時另需 `specs.gpu_ready`，沒有時回 `409`「沒有可用 GPU 的 Runner 節點」（ADR 0022）。
- 主要網址（FR-DOM-18，ADR 0045）：`url` 為主要網址；`public_host` 為主要主機名稱；`primary_host` 為生效中的自訂主要主機名稱（沒有時為 null，`url` 即平臺子網域）；`hostname`、`system_url` 為平臺子網域（有自訂網域時介面不顯示，但仍可連線）。staging 同理。
- `vars_pending`：秘密變數在上次部署後有變更，重新部署後生效；`missing_vars`：必填（provider `user`、非 `optional`）、未設定、不是 compose 或映像提供、沒有標為「不需要」的變數名稱，不阻擋部署（ADR 0024）。

**部署關卡**（ADR 0020）：`POST /api/projects/{id}/deploy` 可帶 `{ "force": true }`（admin+，略過驗證，稽核記錄 `forced`；member 帶 `force` 回 `403`）。目標 commit 尚未在相同設定（設定指紋，ADR 0024）下通過驗證時不部署，改為啟動驗證並在通過後部署，回 `202 { "verification": Verification }`；已通過時回 `202 Deployment`。`deployment` 另有 `verified`（目標 commit 是否已通過驗證）。

**部署指定版本**（FR-ENV-15，ADR 0024）：`POST /api/projects/{id}/deploy` 帶 `{ "commit": "<40 碼 sha>" }`。這個 commit 有非 PR 的通過驗證時，以那次驗證的設定部署；否則若曾成功部署，以那次部署的設定部署（回到這個版本）；都沒有回 `409`。不再經過部署關卡；不可與 `force` 併用（`400`）。回滾不還原 volume 資料與秘密變數。

**Staging**（FR-ENV-02，[ADR 0032](adr/0032-staging.md)）

- **POST /api/projects/{id}/staging** `{ "commit": "40 碼 sha", "force"?: false, "confirm_migration"?: false }` → `202 Staging`。
  - 原節點放不下新的需求時的遷移與 `needs_migration`，同 `POST /api/projects/{id}/deploy`（FR-ENV-24）。
  - 第一次部署時建立 staging 環境（12 字元子網域）。
  - commit 須曾通過驗證或曾成功上線 production（`409`），使用當時的設定；`force`（admin+）略過驗證、使用目前確認的設定。
  - 一律先停後啟；部署進行中、節點離線回 `409`。
  - 稽核 `project_staging_deploy`。
- **DELETE /api/projects/{id}/staging** → `204`：刪除 staging 環境與資料；沒有 staging 回 `404`。稽核 `project_staging_delete`。
- `GET /api/projects/{id}` 的 `staging`（未建立為 null）：

```json
{ "subdomain": "k2m9xq7a4tz1", "hostname": "k2m9xq7a4tz1.caloud.tw", "url": "https://k2m9xq7a4tz1.caloud.tw",
  "public_host": "k2m9xq7a4tz1.caloud.tw", "primary_host": null, "system_url": "https://k2m9xq7a4tz1.caloud.tw",
  "status": "running", "stage": "done", "in_progress": false, "error": null,
  "commit": "98b705d…", "running_commit": "98b705d…", "deployed_at": 0, "last_request_at": 0,
  "logs": [ { "stage": "build", "line": "…", "at": 0 } ] }
```

  `status`：`deploying`、`running`、`failed`、`sleeping`（閒置休眠，下一個請求喚醒）、`waking`。
- 休眠中的網址：Edge 通知控制面喚醒，最多等 25 秒；仍未醒時回 `503`，附 `Retry-After: 5` 與自動重新整理的說明頁。
- 環境變數 `env=staging`：沒有覆寫的變數沿用 production（項目帶 `"inherited": true`）；`PUT` 帶 `"env": "staging"` 設定覆寫值，`unset` 移除覆寫後恢復沿用。

**驗證**（FR-CI-01～05、FR-RPT-01～04，[ADR 0020](adr/0020-verification.md)）

**POST /api/projects/{id}/verify** `{ "keep_on_failure"?: false }` → `202 Verification`。專案須已確認（`409`）；同分支進行中的執行會被取消；沒有具備建置環境的節點回 `409`。

**Verification**

```json
{ "id": "uuid", "project": "uuid", "commit": "98b705d…", "branch": "main", "trigger": "manual", "status": "running",
  "stage": "test", "stages": { "fetch": "passed", "analyze": "passed", "build": "passed", "static": "passed", "start": "passed",
  "test": "running", "smoke": "pending", "logs": "pending", "report": "pending", "destroy": "pending" },
  "counts": { "blocker": 0, "high": 1, "medium": 2, "low": 0 }, "deploy_after": false, "deploy_note": null, "keep_until": null,
  "stage_times": { "fetch": [0, 0], "build": [0, null] },
  "created_by": "0x…", "created_at": 0, "started_at": 0, "finished_at": null, "error": null }
```

- `status`：`queued` → `running` → `passed` | `failed` | `canceled` | `error`；有 Blocker 或 High 即 `failed`。
- 階段狀態：`pending`、`running`、`passed`、`failed`、`skipped`。
- `deploy_note`：`deploy_after` 為 true 但通過後沒有部署時的原因（例：「驗證期間設定有變動」，ADR 0024）；`stage_times`：各階段的開始與結束時間（Unix 秒，未結束為 null）。
- `GET /api/projects/{id}` 的 `verification` 為 `{ "latest": Verification | null, "verified": bool, "avg_secs": 1120 | null }`；`avg_secs` 為最近 3 次已結束（passed／failed）、非 PR 驗證的平均耗時。

**GET /api/projects/{id}/verifications** → `200 [Verification]`（新到舊，最多 50 筆）。

**GET /api/projects/{id}/logs?env=production&service=web&tail=500&since=1797573000** → `200`（FR-APP-19）：
```json
{ "containers": [ { "service": "worker", "name": "caloud-env-k2m9xq7a-worker-1", "state": "restarting", "restarts": 3, "exit_code": 137, "oom_killed": true, "started_at": 1797573726500 } ],
  "lines": [ { "service": "web", "at": 1797573721004, "stderr": false, "line": "GET / 200" } ],
  "truncated": false }
```
- `env`：`production`（預設）或 `staging`；其他值 `400`。`service` 省略為全部容器；`tail` 預設 500、上限 5000（合併後的總行數）；`since` 為 Unix 秒，只取之後的 log（檢視器以最後一行的時間輪詢）。
- `containers` 依服務名稱排序，不含發布前任務的一次性容器；`started_at`、`at` 為 Unix 毫秒（docker 記錄的時間）。`lines` 依時間排序；單行超過 8 KB 截斷，總量超過 4 MB 或 `tail` 時捨棄較早的部分並回 `truncated: true`。
- 經環境所在節點的通道讀取（§6.1 `LOGS`），控制面不留存。環境不存在、節點離線、agent 版本不支援時回 `409` 並說明。只有擁有者與 Admin 以上可讀取。

**GET /api/projects/{id}/deployments** → `200 [{ "id", "env", "commit", "trigger", "status", "stage", "error", "created_by", "created_at", "finished_at", "rollback", "strategy", "strategy_reason", "kind" }]`（新到舊，最多 20 筆，ADR 0023）；`strategy`：`blue_green` 或 `recreate`，`strategy_reason` 為改用先停後啟的原因（ADR 0031）；`kind`：`production` 或 `staging`（ADR 0032）；`rollback`：可「回到這個版本」（成功、有記錄設定、不是目前執行中的版本，ADR 0024）。`trigger`：`manual`、`forced`、`push`；`status`：`in_progress`、`success`、`failure`；失敗時 `stage` 為失敗的階段。

**GET /api/verifications/{id}** → `200 { "verification": Verification, "issues": [Issue], "fixed": [Issue], "previous": "uuid" | null, "logs": [ { "id", "stage", "line", "at" } ] }`；依遞增 id 回傳最多 2,000 行，優先保留各階段末尾 30 行（FR-RPT-05）。網段衝突的規則為 `infra/network_pool_overlap`，屬平台 Blocker。`Issue`：

```json
{ "fingerprint": "3fa9c0d1e2b4a5f6", "severity": "high", "stage": "static", "rule": "secret/aws-access-key",
  "title": "疑似 AWS Access Key", "detail": "AKIA…WXYZ", "file": "src/config.ts", "line": 12, "change": "new" }
```

- `change`：`new`（前次沒有）、`existing`（前次也有）；`fixed` 列出前次有、這次沒有的問題。

**POST /api/verifications/{id}/cancel** → `204`（已結束回 `409`）。

- PR 驗證（ADR 0021）：`trigger` 為 `pr`、`pr_number` 為 PR 編號、`branch` 為 `pr/<n>`；不注入秘密變數、不部署、不算進部署關卡。以 GitHub 安裝匯入的專案會建立並更新 GitHub check run（`Caloud 驗證`），PR 另有一則更新式留言。

**建置資源**（FR-CI-06，ADR 0021）：`GET /api/admin/build-settings` → `200 { "cpus": 4, "memory_mb": 8192, "minutes_monthly": 0, "usage": [ { "account": "0x…", "handle": "…", "minutes": 12 } ] }`；`PUT` `{ "cpus", "memory_mb", "minutes_monthly" }` → `200`（範圍：cpus 1–16、memory_mb 1024–32768、minutes_monthly ≥ 0，0 表示不限）。`cpus` 是上限，Runner 在 CPU 較少的節點改用該節點的 CPU 數。`GET /api/projects/{id}` 另回 `build_usage: { "minutes": 12, "limit": 0 }`（專案擁有者本月用量）。本月用量達上限時 `verify`、`deploy` 回 `409`。

**GET /api/verifications/{id}/report?format=json|md** → 報告檔（`content-disposition: attachment`）。

**秘密變數**（FR-ENV-05，[ADR 0019](adr/0019-project-vars.md)）：依環境分開（`env`：本輪只有 `production`），只寫不讀。

**GET /api/projects/{id}/vars?env=production** → `200`：

```json
{ "env": "production", "rev": 3, "items": [
  { "name": "SESSION_SECRET", "set": true, "hint": "…k3Zq", "source": "user", "needed": true, "build_time": false, "evidence": [ { "file": "src/lib/auth_session.ts", "line": 29 } ], "updated_at": 0 },
  { "name": "LOG_LEVEL", "set": false, "hint": null, "source": "user", "needed": true, "optional": true, "ignored": false, "build_time": false, "evidence": [], "updated_at": null },
  { "name": "DATA_DIR", "set": false, "hint": null, "source": "compose", "value": "/app/.data", "needed": true, "optional": false, "ignored": false, "build_time": false, "evidence": [], "updated_at": null },
  { "name": "CALOUD_DB_PASSWORD", "set": true, "hint": null, "source": "generated", "needed": false, "build_time": false, "evidence": [], "updated_at": 0 } ] }
```

- 列出確認的解析中需要用戶提供的變數（未設定時 `set: false`）、已設定的變數與平臺產生的變數；`hint` 只在值長度 ≥ 12 時為末 4 碼。
- 平臺產生的變數（`CALOUD_DB_PASSWORD`、compose 引用的 `CALOUD_GEN_*`，ADR 0044）在第一次部署前也會列出，`source: generated`、`set: false`。
- ADR 0024（FR-AN-12）：`optional` 為程式中有預設值（選填）；確認的 compose 任一服務 `environment` 已提供值（不是 `${NAME}` 引用）且未設定秘密值時，`source` 為 `compose` 並附 `value`；compose 沒有提供、但 build 服務的 Dockerfile 最終階段 `ENV` 已設定時，`source` 為 `image` 並附 `value`；`ignored` 為用戶標為「不需要」。

**PUT /api/projects/{id}/vars** `{ "env": "production", "set": { "NAME": "value" }, "unset": ["NAME"] }` → `200`（同 GET）。名稱須為 `[A-Za-z_][A-Za-z0-9_]*`，`CALOUD_` 開頭保留給平臺（`400`）；值最長 32 KB、每個環境最多 200 個（`400`）；未設定主金鑰回 `409`。值不出現在回應、稽核與 log。另可帶 `"ignore": ["NAME"]`、`"unignore": ["NAME"]` 標記或取消「不需要」（不影響 `rev` 與部署注入）。

**PUT /api/projects/{id}/primary-host** `{ "env": "production", "hostname": "shop.example.com" | null }` → `200 { "env", "primary_host", "url", "rewritten": ["NEXT_PUBLIC_SITE_URL"] }`（FR-DOM-18，ADR 0045）：指定環境的主要主機名稱，null 恢復自動（最早指向的可用主機名稱）。主機名稱必須指到這個環境（`400`）；還不能用時先記下，可用後才生效。主要網址改變時，把這個環境用戶變數值中的舊主機名稱改為新的，`rewritten` 列出改寫的變數名稱（值不回傳），重新部署後生效。稽核 `project_primary_host`。

**POST /api/projects/{id}/vars/generate** `{ "env": "production", "name": "JWT_SECRET", "length": 32 }` → `200`（同 GET）（FR-ENV-20，ADR 0044）：以 CSPRNG 產生 `length`（16～128，預設 32）字元的 `A-Za-z0-9` 值並保存，值不出現在回應。一般名稱存為用戶變數（之後可更新、清除）；`CALOUD_GEN_*` 重新產生平臺值；其他 `CALOUD_` 名稱（含 `CALOUD_DB_PASSWORD`）回 `400`。名稱規則、數量上限與主金鑰同 PUT。

**專案唯讀金鑰**（FR-MCP-13，[ADR 0028](adr/0028-agent-read-keys.md)）：給 AI Agent 經 MCP 讀取驗證結果。

- **GET /api/projects/{id}/keys** → `200 [ { "id", "name", "prefix": "cld_ro_AbCd", "created_by", "created_at", "expires_at", "last_used_at" } ]`。
- **POST /api/projects/{id}/keys** `{ "name", "days"?: 30 }` → `201 { "key": "cld_ro_…", "id", "name", "prefix", "expires_at", "mcp": { "url": "<PUBLIC_ORIGIN>/mcp", "claude_code": "claude mcp add …" } }`：金鑰只在此時回傳；名稱 1–64 字；`days` 1–365（`400`）；每個專案最多 10 把（`409`）。稽核 `project_key_create`。
- **DELETE /api/projects/{id}/keys/{kid}** → `204`；稽核 `project_key_revoke`。

**資源上限**（FR-ENV-16，[ADR 0025](adr/0025-project-limits.md)）：`GET /api/projects/{id}` 另回 `limits`：

```json
{ "memory_mb": 16384, "cpus": null,
  "services": [ { "service": "inference", "memory_mb": 15360, "cpus": 1.0, "declared": true },
                { "service": "web", "memory_mb": 1024, "cpus": 1.0, "declared": false } ],
  "total_memory_mb": 16384, "total_cpus": 2.0, "error": null }
```

- `memory_mb`、`cpus` 為專案合計上限（null＝每個服務最多 1 GB、1 核）；`services` 依確認的有效 compose 計算（沒有確認時為空）；`declared` 表示由 compose 宣告；`error` 為超過上限的說明。
- **PUT /api/projects/{id}/limits** `{ "memory_mb": 16384 | null, "cpus": 8 | null }` → `200`（同 `limits`）：admin+（member `403`）；範圍：記憶體 1024–131072、CPU 1–64（`400`）；稽核 `project_limits`。
- 確認設定、加上 volume 時宣告超過上限回 `400`；部署、驗證時回 `409`。部署給 agent 的 `EnvSpec` 帶 `limits: [ { "service", "memory_mb", "cpu_millis" } ]`。

**GPU 顯示記憶體**（FR-ENV-21，[ADR 0047](adr/0047-gpu-memory.md)）：`GET /api/projects/{id}` 另回 `gpu`：

```json
{ "services": [ { "service": "llm", "memory_mb": 12288, "error": null } ],
  "assigned": [ { "env": "production", "node": "gpu-1", "service": "llm", "index": 0, "card": "NVIDIA L4", "memory_mb": 12288 } ],
  "largest_card_mb": 24576 }
```

- `services` 依確認的有效 compose 的 GPU 服務列出；`memory_mb` 為 `x-caloud.gpu_memory`（null＝獨占一張卡）；`error` 為格式錯誤的說明。沒有 GPU 服務時為空陣列。
- `assigned`：production／staging 目前分到的卡；`largest_card_mb`：平臺 GPU 節點上最大一張卡的標稱容量（沒有時 null；宣告量等於它時放得下）。
- **PUT /api/projects/{id}/gpu** `{ "services": [ { "service": "llm", "memory_mb": 12288 | null } ] }` → `200`（同 `gpu`）：寫進確認的 compose（`x-caloud.gpu_memory: <MB>m`；null 移除），下次部署生效；服務不存在或不是 GPU 服務、`memory_mb` 不在 256–262144 → `400`；未確認 → `409`。稽核 `project_gpu`（`服務=需求…`）。
- 部署、驗證時沒有節點放得下 → `409`（「沒有足夠 GPU 顯示記憶體的 Runner 節點」或「超過平臺上最大的一張 GPU」）；既有環境的節點放不下 → `409`，請 Admin 遷移（FR-OPS-22）。

**GET /api/projects/{id}/volume-fix?service=web&target=/app/.data** → `200 { "volume": "web-data", "before": "services: …", "after": "services: …" }`（FR-ENV-15，ADR 0024）：以確認的有效 compose 產生加上具名 volume 的修改；服務不存在、目標不是絕對路徑或已有掛載回 `400`；未確認回 `409`。

**POST /api/projects/{id}/volume-fix** `{ "service": "web", "target": "/app/.data", "deploy": false }` → `200 { "volume": "web-data", "deployment": Deployment | null, "verification": Verification | null }`：以平臺政策檢查後寫入確認的解析（成為編輯過的 compose），稽核 `project_volume_fix`；`deploy: true` 時接著部署（與 `POST deploy` 相同，未驗證時先驗證）。不搬移現有資料。

### 3.8 GitHub（ADR 0017）

| Method | Path | 權限 | 需求 |
| --- | --- | --- | --- |
| GET | `/api/github/install` | member+ | FR-GH-01 |
| GET | `/api/github/authorize` | member+ | FR-GH-01 |
| GET | `/api/github/callback` | 任何人（只轉址） | FR-GH-01 |
| POST | `/api/github/complete` | member+ | FR-GH-01 |
| GET | `/api/github/installations` | member+ | FR-GH-01 |
| GET | `/api/github/installations/{id}/repositories` | 安裝成員 | FR-GH-01 |
| DELETE | `/api/github/installations/{id}/link` | 安裝成員 | FR-GH-01 |
| POST | `/api/github/webhook` | GitHub（HMAC） | FR-GH-02 |

**GitHubApp**（`GET／PUT /api/admin/github-app`；未設定時 GET 回 `{ "configured": false }`）

```json
{ "configured": true, "app_id": 5826601, "slug": "caloud", "client_id": "Iv23li…",
  "client_secret_hint": "…a1b2", "private_key_hint": "…MII=", "webhook_secret_hint": "…00ca", "updated_at": 0 }
```

- **PUT** `{ "app_id", "client_id", "client_secret"?, "private_key"?, "webhook_secret"? }`：省略的機密維持原值；首次設定三者都必須提供。以私鑰簽 JWT 呼叫 GitHub `GET /app` 確認 App ID 相符並取得 slug，失敗回 `400`；未設定 `CALOUD_MASTER_KEY` 回 `400`。
- **GET /api/github/install** → `200 { "url": "https://github.com/apps/<slug>/installations/new?state=…" }`；state 一次性、綁定 session、10 分鐘有效。App 未設定回 `409`。
- **GET /api/github/callback** `?code&installation_id&state&setup_action`：GitHub 安裝後導回這裡。session cookie（`SameSite=Strict`）在跨站導回時不會帶上，因此這裡不做綁定，只以 `303` 轉到 `/#github-complete/<同樣的參數>`（只保留英數、`-`、`_` 的值）。
- **GET /api/github/authorize** → `200 { "url": "https://github.com/login/oauth/authorize?client_id=…&state=…" }`：連結已安裝的組織（ADR 0027）；state 規則同上，授權後同樣導回 `/api/github/callback`（沒有 `installation_id`）。
- **POST /api/github/complete** `{ "code", "installation_id"?, "state" }` → `200 [Installation]`：主控台頁面呼叫。state 必須是同一個帳號發起且未過期（否則 `400`；他人的 state `403`）；以 code 交換一次性 user token，以 `GET /user/installations` 取得這位 GitHub 使用者可存取的本 App 安裝（帶 `installation_id` 時只處理它，清單中沒有回 `403`；沒有任何安裝回 `409`），每個安裝以 `GET /user/installations/{id}/repositories` 記錄他可匯入的儲存庫（最多 500 個），加入成員（ADR 0027）。稽核 `github_link`。
- **Installation** `{ "id": 1234, "account_login": "CAFECA-IO", "account_type": "Organization", "suspended": false, "created_at": 0 }`；`GET /api/github/installations` 列出自己連結的（admin+ 看全部）。
- **GET /api/github/installations/{id}/repositories** → `200 [ { "full_name": "CAFECA-IO/iSunFA", "private": true, "default_branch": "main", "description": "會計與稅務 SaaS" | null, "pushed_at": 1796112000 | null } ]`：只列出這位成員可匯入的（admin+ 全部）。`description` 為 GitHub 的儲存庫說明（去掉前後空白，空的為 null）；`pushed_at` 為最近一次 push 的 Unix 秒，匯入畫面依此排序。匯入畫面並行讀取每個已連結（未暫停）安裝的清單，合併後一起搜尋；「已匯入」由前端以 `repo_full_name`／`repo_url` 對照 `GET /api/projects`。
- **DELETE /api/github/installations/{id}/link** `?account=`（admin+ 才能指定他人）→ `204`：移除連結；已匯入的專案不受影響。稽核 `github_unlink`。
- **POST /api/github/webhook**：`X-Hub-Signature-256` 錯誤或缺少回 `401`；本體超過 5 MB 回 `413`；同一 `X-GitHub-Delivery` 重送回 `200` 但不重複處理。push、create（branch）、pull_request（opened／synchronize／reopened）使相符專案重新解析；installation deleted 刪除安裝、suspend／unsuspend 更新狀態。
- **POST /api/projects** 另可帶 `{ "installation_id", "repo_full_name" }` 以安裝匯入私有儲存庫（取代 `repo_url`；必須是這個安裝的成員，且儲存庫在自己可匯入的清單中，否則 `409` 並說明，ADR 0027）。Project 回應增加 `installation_id`、`repo_full_name`。

**對外防護（M2-07）**：`/api/**` 寫入請求的 `Origin` 不等於 public origin 時回 `403`（webhook 例外；`/api/auth/relay/callback` 另接受錢包網域）；超過速率限制回 `429`（附 `Retry-After`）：`/api/auth/nonce`、`/api/auth/login`、`/api/auth/relay`、`/api/auth/relay/callback` 每 IP 每分鐘 20 次、webhook 300 次、其他寫入 120 次。

## 4. 非 API 路徑

| Path | 說明 |
| --- | --- |
| `GET /` | 管理介面（內嵌 `web/index.html`） |
| `GET /styleguide` | Design System 元件總覽（內嵌 `web/styleguide.html`，FR-UI-12） |
| `POST /mcp` | MCP 端點（§5） |
| `GET /agent/v1/connect` | Runner agent 的 WebSocket 連線（§6，[ADR 0011](adr/0011-runner-websocket.md)） |
| `GET /agent/v1/tunnel` | Runner 通道：Edge 經此轉發到節點上的環境（§6.1） |
| `GET /assets/{*path}` | Design System 靜態檔，只提供 `caloud-api::assets::FILES` 白名單：`ds/tokens.css`、`ds/components.css`、`ds/theme.css`、`ds/ui.js`、`ds/operations.js`、`ds/backups.js`（FR-ENV-06）、`ds/qrcode.js`（QR 登入，ADR 0030）、`ds/logo.svg`（品牌標誌，04 §4.1）、`ds/logo-small.svg`（小尺寸簡化標誌）、`ds/logo-512.png`（PNG 標誌，給 MCP 用戶端）、`ds/favicon.svg`（自適應分頁圖示）、`ds/favicon.ico`；其餘回 404 |
| `GET /favicon.ico` | 同 `ds/favicon.ico`（瀏覽器與 MCP 用戶端以網域圖示顯示 Caloud 標誌） |
| 代理 `:80` `/.well-known/acme-challenge/{token}` | ACME HTTP-01 回應（M2） |
| 代理 `:80` `/.well-known/caloud-ip` | 回應訪客連到的 IP（經轉接容器進來時；否則 `unknown`），供後台檢查固定 IP（FR-OPS-16，ADR 0040） |
| 內部 port（`CALOUD_RELAY_HTTP_ADDR`、`CALOUD_RELAY_TLS_ADDR`） | 轉接容器連進來的 HTTP／TLS：每條連線以 PROXY protocol v2 標頭開頭，只接受本機與容器預設閘道的來源；之後的處理同 `:80`／`:443`，另依專屬 IP 篩選網域（FR-OPS-18） |
| 內部 port（`CALOUD_RELAY_TCP_ADDR`） | 轉接容器連進來的 TCP 轉發：同樣以 PROXY protocol v2 標頭開頭、只接受可信來源。目的位址為 `127.0.0.1:0` 時是轉接容器的查詢：轉接容器送一行 `failed <位址> …`（綁不上的位址，可為空），本體回應要監聽的位址（每行一個 `IP:port`）後關閉；其他目的位址依轉發表原封轉送，查不到即關閉（FR-OPS-18，ADR 0041） |
| 代理 `:80` 其他路徑 | 依 Host 轉發至容器（FR-DOM-04、FR-DOM-07）；路由帶節點時經該節點通道（FR-OPS-09）；WebSocket／Upgrade 雙向轉接（FR-DOM-06） |
| 代理 `:443` | 依 TLS SNI：直通網域轉發整條 TCP 連線到 `tls_port`（FR-DOM-09）；有 Edge 憑證的網域終結 TLS 後依 Host 轉發（ADR 0016）；`CALOUD_PUBLIC_ORIGIN` 的 host 轉到管理介面本身（ADR 0017）；其他關閉 |

## 5. MCP 介面

依 [ADR 0008](adr/0008-mcp-interface.md)。

### 5.1 傳輸與驗證

| 項目 | 規格 |
| --- | --- |
| 端點 | `POST /mcp`，`Content-Type: application/json`，本文為單一 JSON-RPC 2.0 訊息（不支援批次） |
| 回應 | request → `200 application/json`；notification → `202` 無本文；`GET`／`DELETE /mcp` → `405` |
| 協定版本 | `2025-11-25`、`2025-06-18`、`2025-03-26`；`initialize` 時回應用戶端要求的版本（若支援），否則 `2025-11-25` |
| 驗證 | `Authorization: Bearer`，三種：OAuth access token `cld_at_…`（§3.9，[ADR 0046](adr/0046-mcp-oauth.md)）、個人權杖 `cld_…`（§3.5）、專案唯讀金鑰 `cld_ro_…`（§3.7，ADR 0028）；缺少、無效、撤銷或過期 → `401` 並帶 `WWW-Authenticate: Bearer resource_metadata="<origin>/.well-known/oauth-protected-resource/mcp", scope="caloud:read"`；不接受 cookie。OAuth token 與個人權杖依範圍篩選工具（§5.3「範圍」欄）；唯讀金鑰只看得到「專案驗證」工具，且只限所屬專案 |
| Origin | 帶有 `Origin` 且不等於 `CALOUD_PUBLIC_ORIGIN` → `403` |
| 能力 | `initialize` 回傳 `capabilities: { tools: { listChanged: false } }`、`serverInfo: { name: "caloud", title: "Caloud MCP", version, websiteUrl, icons }` 與使用說明 `instructions`。`icons` 為 Caloud 標誌：`<PUBLIC_ORIGIN>/assets/ds/logo.svg`（`image/svg+xml`，sizes `any`）與 `<PUBLIC_ORIGIN>/assets/ds/logo-512.png`（`image/png`，`512x512`）。用戶端設定範例的伺服器名稱為 `caloud`；在 claude.ai 新增自訂連接器時，顯示名稱填「Caloud MCP」 |
| 方法 | `initialize`、`notifications/initialized`、`ping`、`tools/list`、`tools/call`；其他 → `-32601` |

### 5.2 錯誤

| 情況 | 回應 |
| --- | --- |
| JSON 無法解析 | JSON-RPC `-32700` |
| 不是合法的 JSON-RPC 請求 | `-32600` |
| 未知方法 | `-32601` |
| 未知工具、參數缺漏或型別錯誤 | `-32602` |
| 工具執行失敗（權限不足、驗證失敗、找不到資源…） | 正常結果，`isError: true`，`content[0].text` 為與 REST 相同的錯誤訊息 |

### 5.3 工具

成功時回傳 `content: [{ type: "text", text: <JSON 字串> }]` 與相同內容的 `structuredContent`。標記：R = `readOnlyHint`、D = `destructiveHint`、I = `idempotentHint`。

| 工具 | 參數 | 回傳 | 標記 | 對應 REST | 權限 | 範圍 |
| --- | --- | --- | --- | --- | --- | --- |
| `whoami` | — | User | R | `GET /api/me` | member+ | `caloud:read` |
| `list_apps` | `status?` | `{ apps: [App] }` | R | `GET /api/apps` | admin+ | `caloud:read` |
| `get_app` | `app_id` | 同 `GET /api/apps/{id}` | R | `GET /api/apps/{id}` | admin+ | `caloud:read` |
| `create_app` | `compose_yaml`、`name?`、`env?`、`services?`、`deploy?`（預設 true） | App | — | `POST /api/apps` | admin+ | `caloud:deploy` |
| `create_git_app` | `git_url`、`git_ref?`、`git_path?`、`compose_file?`、`name?`、`env?`、`services?`、`privileged?`、`deploy?` | App | — | `POST /api/apps`（`source: git`） | admin+ | `caloud:deploy` |
| `update_app` | `app_id`、`compose_yaml?`、`git_ref?`、`name?`、`env?`、`services?`、`deploy?` | App | — | `PUT /api/apps/{id}` | admin+ | `caloud:deploy` |
| `deploy_app` | `app_id` | `{ app_id, status: "deploying" }` | I | `POST /api/apps/{id}/deploy` | admin+ | `caloud:deploy` |
| `stop_app` | `app_id` | `{ app_id, status: "stopped" }` | I | `POST /api/apps/{id}/stop` | admin+ | `caloud:deploy` |
| `delete_app` | `app_id`、`confirm: true`、`purge_volumes?` | `{ deleted: app_id }` | D | `DELETE /api/apps/{id}` | admin+ | `caloud:delete` |
| `get_app_logs` | `app_id`、`service?`、`tail?`（預設 200，上限 5000）、`source?`（`containers`｜`deploy`，預設 `containers`） | `{ logs }` | R | `GET /api/apps/{id}/logs` | admin+ | `caloud:read` |
| `list_domains` | — | `{ domains: [Domain] }` | R | `GET /api/domains` | admin+ | `caloud:read` |
| `create_domain` | `hostname` | Domain ＋ `dns_records`（需設定的 A 與 TXT） | — | `POST /api/domains` | admin+ | `caloud:deploy` |
| `verify_domain` | `hostname` | Domain | I | `POST /api/domains/{hostname}/verify` | admin+ | `caloud:deploy` |
| `bind_domain` | `hostname`、`app_id?`（null 解除）、`service?`、`port?`、`tls_passthrough_port?` | Domain | I | `PUT /api/domains/{hostname}/bind` | admin+ | `caloud:deploy` |
| `delete_domain` | `hostname`、`confirm: true` | `{ deleted: hostname }` | D | `DELETE /api/domains/{hostname}` | admin+ | `caloud:delete` |
| `list_my_domains` | — | `{ limits, claim, domains: [HostedDomain], targets }`（`targets` 同 `GET /api/my/hosts/{hostname}/targets` 的 `projects`） | R | `GET /api/my/domains` | member+ | `caloud:read` |
| `host_domain` | `domain` | HostedDomain（含要設定的 TXT） | — | `POST /api/my/domains` | member+ | `caloud:deploy` |
| `verify_my_domain` | `domain` | HostedDomain | I | `POST /api/my/domains/{domain}/verify` | 擁有者 | `caloud:deploy` |
| `set_domain_host` | `hostname`、`project_id?`（null 解除指向）、`env?`（`production`｜`staging`，預設 production）、`service?`、`port?`、`tls_passthrough_port?` | Host（含要設定的 DNS 記錄）；主機名稱不存在時在所屬托管網域下建立 | I | `POST /api/my/domains/{domain}/hosts`、`PUT /api/my/hosts/{hostname}` | 擁有者 | `caloud:deploy` |
| `remove_domain_host` | `hostname`、`confirm: true` | `{ deleted: hostname }` | D | `DELETE /api/my/hosts/{hostname}` | 擁有者 | `caloud:delete` |
| `release_domain` | `domain`、`confirm: true` | `{ deleted: domain }` | D | `DELETE /api/my/domains/{domain}` | 擁有者 | `caloud:delete` |
| `claim_domain` | `name`（名稱或完整主機名稱）、`pool?` | HostedDomain（已可指向，不需要驗證與 DNS） | — | `POST /api/my/claims` | member+ | `caloud:deploy` |
| `list_users` | — | `{ users: [User] }` | R | `GET /api/users` | admin+ | `caloud:admin` |
| `set_user_role` | `account`、`role` | User | I | `PUT /api/users/{account}` | admin+ | `caloud:admin` |

上表權限為 admin+ 的工具只列給 Admin 以上的個人權杖（ADR 0033）；`initialize` 的 `instructions` 依角色不同：Member 版以專案流程為主，Admin 版另含 App 與網域流程。
| `deploy_staging` | `project_id`、`commit`（40 碼） | `Staging` | — | `POST /api/projects/{id}/staging` | 擁有者（只有個人權杖；只能部署通過驗證的版本，ADR 0032；需要確認遷移時回說明，不代為確認，FR-ENV-24） | `caloud:deploy` |

**專案驗證工具**（FR-MCP-13，ADR 0028）：全部唯讀（R）。以使用者權杖呼叫時必須帶 `project_id`（專案擁有者或 admin+）；以專案唯讀金鑰呼叫時不接受 `project_id`，固定為金鑰所屬專案。

| 工具 | 參數 | 回傳 | 標記 | 對應 REST | 權限 | 範圍 |
| --- | --- | --- | --- | --- | --- | --- |
| `get_project_status` | `project_id`¹ | `{ project, url, branch, running_commit, deployed_at, branch_commit, latest_verification, verify_plan, staging }`（`url`、`staging.url` 為主要網址，ADR 0045；`staging`：`{ url, status, commit }` 或 null） | R | `GET /api/projects/{id}` | 擁有者／金鑰 | `caloud:read` |
| `list_verifications` | `project_id`¹、`commit?`（前綴）、`branch?`、`limit?`（預設 10，上限 50） | `{ verifications: [Verification] }` | R | `GET /api/projects/{id}/verifications` | 擁有者／金鑰 | `caloud:read` |
| `get_verification` | `project_id`¹、`verification_id?`、`commit?`（都沒有時為最新一次） | `{ verification, failed_stages, stage_times, compare: { new, existing, fixed } }` | R | `GET /api/verifications/{id}` | 擁有者／金鑰 | `caloud:read` |
| `get_issues` | `project_id`¹、`verification_id`、`min_severity?`、`stage?`、`change?`（`new`／`existing`） | `{ issues: [Issue＋snippet＋hint], fixed: [Issue] }` | R | `GET /api/verifications/{id}` | 擁有者／金鑰 | `caloud:read` |
| `get_logs` | `project_id`¹、`verification_id`、`stage?`、`contains?`、`tail?`（預設 200，上限 2000） | `{ logs: [ { stage, line, at } ] }` | R | `GET /api/verifications/{id}` | 擁有者／金鑰 | `caloud:read` |
| `wait_for_verification` | `project_id`¹、`commit`（前綴 ≥ 7 碼）、`timeout_secs?`（預設 30，上限 55） | `{ done, verification? , hint }` | R | — | 擁有者／金鑰 | `caloud:read` |
| `get_report` | `project_id`¹、`verification_id` | `{ markdown }` | R | `GET /api/verifications/{id}/report?format=md` | 擁有者／金鑰 | `caloud:read` |

¹ 只在以使用者權杖呼叫時需要。

- `snippet`：問題所在行前後 5 行（附行號，秘密已遮蔽）；`secret/*` 規則與沒有檔案位置的問題為 null。`hint`：依規則前綴的修正方向。
- `wait_for_verification`：這個 commit 還沒有驗證或仍在進行時等待（每秒檢查），結束即回傳 `done: true`；逾時回傳 `done: false` 與目前狀態，Agent 可再呼叫。

- 刪除類工具未傳 `confirm: true` → `isError: true`，訊息提示需確認（FR-MCP-05）。
- `tools/list` 對 member 不列出 admin 專用工具；OAuth token 與個人權杖只列出範圍允許的工具，呼叫範圍外的工具 → `isError: true`，訊息說明缺少的範圍與如何重新授權（FR-MCP-09，ADR 0046）。
- 每個工具都有 `title`、`description`（繁體中文，說明用途與注意事項）與 `inputSchema`（JSON Schema，`additionalProperties: false`）。

## 6. Agent 協定

`GET /agent/v1/connect` 升級為 WebSocket；訊息為 JSON 文字訊框，以 `type` 區分。連線不帶 cookie，身分只看第一則 `register`（FR-OPS-04）。

**Agent → 控制面**

| type | 欄位 | 說明 |
| --- | --- | --- |
| `register` | `join_token` 或 `node_token`（擇一）、`name`、`specs`（同 Node.specs） | 必須是第一則，10 秒內未收到即關閉。首次以加入權杖註冊；之後以節點權杖重連 |
| `network_usage` | `occupied`（環境網段索引陣列） | 連線後及每分鐘回報完整快照（FR-CI-08） |
| `subnet_conflict` | `env_id`、`attempted`（依序嘗試的索引，末項為目前值）、`occupied` | Docker 拒絕建立重疊網路時請求改配，最多兩次 |
| `heartbeat` | `used`（`cpu_millis`、`memory_bytes`，主機目前用量） | 每 `heartbeat_secs` 秒一次；第一則在 `ack` 後立即送出 |
| `env_status` | `env_id`、`status`（`deploying`／`running`／`failed`／`destroyed`／`paused`／`resumed`，後兩者回應 `stop`／`start`，ADR 0026）、`stage`?（`fetch`／`build`／`release`／`start`；`failed` 時為失敗的階段）、`error`?、`services`（`[{name, ip, image?}]`；`image` 為 `up` 之後容器實際的映像，ADR 0023） | 部署進度與結果；`deploying` 只用於回報目前階段（ADR 0018） |
| `env_log` | `env_id`、`stage`、`line` | 部署過程的輸出，逐行；每行最多 500 字、控制面滾動保留最新 2000 行 |
| `verify_stage` | `id`、`stage`、`status`（`running`／`passed`／`failed`／`skipped`） | 驗證階段（ADR 0020） |
| `verify_issue` | `id`、`issue`（`severity`、`stage`、`rule`、`title`、`detail`、`file`?、`line`?、`snippet`?） | 驗證發現的問題；值已遮蔽。`snippet`（ADR 0028）：前後 5 行程式碼（附行號、遮蔽秘密，最多 2 KB）；`secret/*` 不附 |
| `verify_log` | `id`、`stage`、`line` | 驗證過程的輸出，每行最多 500 字，控制面滾動保留最新 2,000 行 |
| `verify_done` | `id`、`error`?、`kept` | 驗證結束；`kept` 表示環境保留未銷毀 |
| `build_usage` | `kind`（`deploy`／`verify`）、`id`（環境或驗證 ID）、`secs` | 建置與沙箱累計秒數（ADR 0021）；在部署切換前與驗證結束時送出 |
| `ip_status` | `ips`：`[{ address, ok, error? }]` | 套用 `ips` 清單後每個位址的結果（FR-OPS-19，ADR 0042）；控制面據此更新 IP 的狀態 |
| `transfer_listening` | `id`、`addr`（`ip:port`）、`fingerprint`（自簽憑證 SHA-256 hex） | 同網段直傳的接收端已開始監聽（FR-OPS-23，ADR 0049）；控制面把 `addr` 與 `fingerprint` 交給送出端 |
| `transfer_progress` | `id`、`bytes` | 傳輸進度，約每 2 秒 |
| `transfer_done` | `id`、`bytes`、`sha256`、`error`? | 傳輸結束；兩端的 `bytes` 與 `sha256` 由控制面比對 |
| `inspected` | `req`、`env_id`、`volumes`、`images`（`[{ name, bytes }]`）、`error`? | `inspect` 的回應：環境的 volume（`caloud-env-<環境>_*`）與建置映像（`caloud-env/<環境>/*`）大小 |
| `manifest_done` | `req`、`volume`、`files`、`bytes`、`digest`、`error`? | `manifest` 的回應：檔案清單（類型、權限、擁有者；一般檔案另有大小、修改時間與 SHA-256；連結的目標）排序後的 SHA-256 |
| `upgrade_status` | `id`、`status`（`started`／`failed`）、`error`? | 回應 `upgrade`（ADR 0051）：腳本已下載並核對、以 `systemd-run` 啟動，或無法啟動的原因 |
| `orphans` | `envs`：`[{ env_id, stopped_at }]` | 節點上被停下的殘留環境清單（FR-OPS-21）；在處理 `ack` 的 `envs` 之後與每小時清理後送出。超過 7 天的由 agent 自行刪除（含 volume） |

**控制面 → Agent**

| type | 欄位 | 說明 |
| --- | --- | --- |
| `subnet_assigned` | `env_id`、`previous`、`index`（可為 null） | 原子改配成功才回新索引，拒絕或耗盡回 null（FR-CI-08） |
| `ack` | `node_id`、`node_token`（只在以加入權杖註冊時出現）、`status`、`heartbeat_secs`、`envs`?（這個節點應該有的環境 ID） | 註冊成功。帶 `envs` 時，agent 先停止清單以外的環境（進行中的驗證除外；保留 volume 並記下時間），再開始心跳與接收工作（FR-OPS-21） |
| `ips` | `release_after_secs`、`ips`：`[{ address, env_id, egress_subnet?, ports: [{ protocol, port, target_ip, target_port }] }]` | 這個節點應該有的直連 IP 完整清單（FR-OPS-19，ADR 0042）。agent 把對外介面的位址與 `CALOUD-IP-*` 規則調整成與清單一致並回報 `ip_status`；與控制面失聯超過 `release_after_secs` 時自行移除。在註冊後、分配或轉發表變更後、路由重新載入時送出；只送給有網段群組的節點 |
| `mapped_ips` | 同 ips，項目可帶 bind_address | FR-OPS-46 含 EIP 時整批使用此訊息，舊版無法誤加公網位址。回報仍用公網位址。 |
| `status` | `status` | 維運者排空或恢復節點時通知 |
| `deploy` | `env`（`id`、`kind`、`compose`、`subnet_index`、`public_service`、`source`?、`vars`?、`build`?、`release`?、`platform_vars`?） | 部署或重新部署環境（FR-OPS-13）；agent 以平臺政策再檢查 compose。`source`（ADR 0018）：`repo_url`、`commit`、`git_ref`?、`compose_dir`、`auth_header`?；有 source 時 compose 可含 `build`（只限儲存庫內路徑與 `dockerfile_inline`），agent 先取得原始碼、在 gVisor BuildKit 建置後改寫為 image。`vars`（ADR 0019）：`[{name, value, user}]`，`docker compose up` 時放進行程環境變數；`user: true` 的名稱列入建置服務的 `environment`；build args 的 `${NAME}` 以此內插；log 與錯誤中的值遮蔽為 `***`。`build`（ADR 0021）：`{cpus, memory_mb}` 建置與沙箱資源；`release`：`[{service, command?}]` 發布前任務，以新設定 `docker compose run` 成功後才 `up`，失敗時回報 `stage: release` 並保留舊版。`platform_vars`（ADR 0023）：`[{name, value}]` 平臺提供的非秘密變數（`CALOUD_COMMIT` 等；`CALOUD_HOST`、`CALOUD_ORIGIN` 為主要網址，ADR 0045），對建置的服務同時作為執行期環境變數與 build arg，不遮蔽。`gpus`（ADR 0047）：`[{service, index, memory_mb}]` GPU 服務分到的卡；agent 為該服務掛 CDI 裝置 `caloud.dev/gpu=<index>` 並注入 `CALOUD_GPU_MEMORY_MB`，沒有列出的 GPU 服務掛 `caloud.dev/gpu=all` |
| `source.cache`（deploy、verify 選填欄位） | `scope`、`run`? | FR-CI-09。專案範圍與允許使用的驗證 ID。PR 不傳，舊 Runner 略過，未知範圍使用一次性驗證。 |
| `destroy` | `env_id` | 停止並刪除環境與其 volume |
| `transfer` | `spec`：`{ id, env_id, item, role, expires_at }`；`item` 為 `{ kind: "volume", name, level }`（0 完整、1 變更含刪除）或 `{ kind: "image", image }`；`role` 為 `send`、`receive`（經控制面轉送）、`send_direct`（`addr`、`fingerprint`）、`receive_direct`（`allow_from`） | 登記一次傳輸（FR-OPS-23，ADR 0049）。`id` 為 32–64 位 hex，同時是一次性憑證；只接受 `caloud-env-<環境>_*` 的 volume 與 `caloud-env/<環境>/<服務>:<標籤>` 的映像；逾時或格式錯誤回 `transfer_done` 帶 `error` |
| `cancel_transfer` | `id` | 取消尚未完成的傳輸 |
| `inspect` | `req`、`env_id` | 查詢 volume 與建置映像大小，回 `inspected` |
| `manifest` | `req`、`env_id`、`volume` | 計算檔案清單摘要，回 `manifest_done` |
| `release` | `env_id` | 環境已遷移到其他節點（FR-OPS-22，ADR 0048）：停止並標為殘留環境（保留 volume，7 天後刪除，同 FR-OPS-21），接著回報 `orphans`；舊版 agent 忽略 |
| `stop` | `env_id` | 暫停：`docker compose stop`，保留容器與 volume；成功回報 `paused`，失敗回報 `failed`、`stage: pause`（ADR 0026） |
| `start` | `env_id` | 恢復：`docker compose start`（不重建容器）；成功回報 `resumed`（附 `services`），失敗回報 `failed`、`stage: resume` |
| `verify` | `run`（`id`、`env`（同 `deploy`，kind `verify`）、`public_port`、`test`?、`lint`?（`image`、`setup`、`command`）、`smoke`（路徑）、`keep_on_failure`） | 執行驗證的十個階段中由 agent 負責的部分並逐步回報（ADR 0020） |
| `cancel_verify` | `id` | 取消驗證；agent 終止子程序並銷毀環境 |
| `upgrade` | `id`、`commit`、`script_sha256`、`agent_sha256` | 遠端更新（FR-OPS-28，ADR 0051）：agent 下載 `<控制面>/runner-setup.sh` 並核對 `script_sha256`，以 `systemd-run` 執行 `runner-setup.sh upgrade --server … --id … --commit … --expect <agent_sha256>`（不安裝套件、套用主機設定、下載並核對 agent、重新啟動）。新 agent 註冊後在狀態目錄寫 `session.json`（`commit`、`isolation`、`at`）；腳本 3 分鐘內沒看到以 `commit` 連上且隔離自我檢查通過即換回 `.prev`。結果寫在 `upgrade.json`，agent 註冊時放在 `specs.upgrade`；`specs.capabilities` 含 `upgrade` 才會收到。舊版 agent 忽略 |
| `error` | `message` | 隨即關閉連線（權杖無效、已使用、已過期、格式錯誤、節點被移除）；agent 收到後不再重連 |

- 加入權杖 `caloud_join_…`：一次性、最長 1 小時、只存 keccak 雜湊；使用後立即作廢，不論成功與否。
- 節點權杖 `caloud_node_…`：只存雜湊；節點被移除即失效。agent 存於 `~/.caloud-agent/node.json`（權限 0600）。
- 以節點權杖重連時沿用原節點，更新規格；狀態若為 `offline` 改回 `active`（`draining` 維持）。
- 控制面每 15 秒把超過 60 秒沒有心跳的節點標為 `offline`。

### 6.1 通道（M4-07）

`GET /agent/v1/tunnel`，標頭 `Authorization: Bearer <節點權杖>`，升級為 WebSocket 後只用 binary frame，內容為 yamux（控制面為 client、agent 為 server）。權杖無效回 `401`，不升級。

| 步驟 | 方向 | 內容 |
| --- | --- | --- |
| 1 | 控制面 → agent | 開新 stream，送 `CONNECT <host>:<port>\n`（host 為環境的服務別名或 IP） |
| 2 | agent → 控制面 | `OK\n`，或 `ERR <原因>\n` 後關閉 stream |
| 3 | 雙向 | 原始位元組（HTTP、WebSocket、TLS 直通皆同） |

帶資料遷移（ADR 0049）的資料流也走通道：控制面開 stream 送 `XFER <id>\n`；agent 找到已登記、角色為 `send`／`receive` 的傳輸才回 `OK\n`（每個 `id` 只能用一次），否則 `ERR …`。之後送出端寫入資料、接收端讀到 EOF 為止，資料為 tar 串流（volume）或 `docker save` 輸出（映像）；結束後兩端各回報 `transfer_done`。

容器 log（FR-APP-19）也走通道：控制面開 stream 送 `LOGS <環境> <服務|*> <行數> <起始 Unix 秒|0>\n`。agent 只讀取這個節點上該環境的 compose 專案（藍綠時為目前的 slot）的容器：`docker ps -a -q --filter label=com.docker.compose.project=…`、`docker inspect`、每個容器 `docker logs --timestamps --tail <行數> [--since]`（stdout／stderr 分開讀），依時間合併後回 `OK\n` 接一份 JSON（`ContainerLogs`，見 `GET /api/projects/{id}/logs`）並關閉 stream；參數不合法或環境不在這個節點回 `ERR …`。舊版 agent 會把這行當成 `CONNECT` 而回 `ERR expected CONNECT`。

FR-OPS-39：`STATS <env> <GPU 索引逗號清單或 ->` 經既有控制通道，回 OK 及 JSON（containers、gpu）。保留 gpu 忙碌率陣列，新增 gpu_memory 陣列，每張指派卡只回報 index、used_mib、total_mib、utilization_pct。未知欄位用 null，不傳程序資訊。與 LOGS 共用作用中容器清單，藍綠 B 運行時保留 A 的共用服務並以 B 取代同名服務。未支援或逾時為未知。

- agent 拒絕：雲端 metadata（`169.254.0.0/16`）、迴圈位址以外的控制面主機、格式錯誤的目標。
- 同一節點重連時以新通道取代舊通道；節點被移除時通道立即中斷，Edge 對其路由回 `502`。

### 6.2 遷移模式（草案，M7-12 實作時定稿）

`caloud-agent --migrate --join <遷移權杖>` 在舊主機執行（[ADR 0013](adr/0013-service-migration.md)）。沿用同一端點與訊框格式，註冊後改用以下訊息：

| 方向 | type | 用途 |
| --- | --- | --- |
| agent → 控制面 | `migrate_hello` | 遷移權杖、可用工具（`pg_dump`、`mysqldump`、`tar`）與版本 |
| 控制面 → agent | `migrate_task` | 要執行的工作：`snapshot`（資料庫連線字串、目錄清單）、`manifest`（只算雜湊）、`freeze`（執行用戶設定的凍結指令） |
| agent → 控制面 | `dump_chunk` | 快照分塊（另開 yamux stream 傳輸二進位資料） |
| agent → 控制面 | `manifest` | 每張表的筆數、內容雜湊、序列值；檔案的路徑、大小、SHA-256 |
| agent → 控制面 | `task_done` | 工作結果與錯誤 |

REST 路徑（建立遷移、演練、比對、驗收清單、切換、回退）於 M7-11 實作時寫入 §3。

### FR-CI-10 首次部署與驗證

專案解析 result.verify_revision 為 1 時採用新版驗證關卡。verification.verified 僅承認目前設定與 commit 的最新非 PR 驗證。舊解析請重新解析，無效驗證設定或未確認的變更阻擋一般發布。
列表 verify_status 排除 PR，operations.release.test 揭露測試階段狀態。

### FR-CI-11 首次發布

驗證報告按階段保留尾端輸出。operations.release 包含失敗原因清單。正式環境尚不存在時 failover 依已確認的 compose 判斷資料卷。

### GPU 驗證重複觸發（FR-CI-04）

專案驗證及部署前驗證可回傳相同進行中驗證的 ID，沿用原有發布意圖。等待已取消的同分支 GPU 驗證清理逾時回 409，可稍後重試。

### FR-CI-12 快取與估時

operations.release.eta 沿用 samples、low、high、delayed。依同版重驗、節點與部署路徑篩選樣本，未滿五筆只回傳 samples。 見 [ADR 0061](adr/0061-cache-lifecycle.md)。

### 獨立 GPU 節點交接

FR-ENV-10：節點 specs.capabilities 的 gpu_singleton 表示支援單例交接。FR-CI-04 驗證排除明示的獨立 GPU 節點，正式部署仍檢查 GPU。

## TPM 封存（FR-OPS-41）

節點註冊 capabilities 新增 tpm-seal-v1，舊節點預設不支援。Compose 頂層 x-caloud-tpm: required 只對正式部署授權。

FR-OPS-42 沿用 Compose 政策錯誤與驗證報告格式。TPM 草稿或非固定映像於設定檢查退回。銷毀失敗回報 destroy/failed（blocker）、保留環境供重試，禁止自動部署。

FR-ENV-25　EnvSpec 新增選填 switch_path，取驗證計畫的第一個 smoke 路徑，省略時為 /。使用 CALOUD_HOST 送出 GET。僅限藍綠候選入口，不修改訪客請求或一般 HTTP 存活判斷。

FR-ENV-25　Runner 以 http-switch-v1 宣告支援路由確認。藍綠 Deploy 的 EnvSpec.switch_id 使用部署 ID。控制面健康檢查及路由重載後，確認目標節點、位址一致才送 route_published {switch_id}。Runner 只接受等待中的相同 ID。缺少確認時保留舊槽；舊版控制面省略 switch_id 時沿用原本計時。

FR-ENV-25　route_rejected {switch_id} 表示候選未通過控制面檢查，只可清除這次的候選並保留原槽。

FR-ENV-25　支援確認的藍綠部署附上 EnvSpec.published_ip，取現正發布的入口 IP。若與 Runner 記錄的執行槽位或網段不符，拒絕重用任一槽位，以免遺失切換結果後覆寫線上服務。

FR-OPS-28　GET /agent/v1/tunnel 可附 X-Caloud-Upgrade，值為本節點 running 的更新 ID。只允許同時一條更新通道，沿用 Bearer 與既有 CONNECT 限制。控制面先以 BRIDGE_PROBE 確認可往返，收到 OK 才登記並發出 BRIDGE_READY，臨時 agent 在本機記錄後回答 OK。不提供其他管理操作。臨時通道最長存活 300 秒。
新版主通道持續登記 20 秒排空後發出 BRIDGE_DRAIN，臨時程序記錄交接完成並回覆 OK。

## 簽署見證協定（FR-OPS-49）

見證只開獨立的 `POST /v1/witness`，使用 TLS 1.3 雙向驗證，不經控制面或公開代理。整數為大端序，長度皆為位元組。共用身分摘要為 SHA-256，輸入依序為 ASCII `caloud/signing/v1`、一個零位元組、鏈號 u64、創世雜湊 32、席號 u8（1 至 4）、世代 u8（原席 0，首次換席 1）、BLS 公鑰 48。通訊端沿用單行「操作 空格 小寫十六進位 換行」。以下列出解碼後的內容。

| 操作 | 請求 | 成功回覆 |
|---|---|---|
| W | 身分摘要 32、舊摘要 32、新摘要 32。相同則只核對。 | 新摘要 32 |
| J | 身分摘要 32、種類 1（V 投票、P 提案、T 逾時、B 隨機揭露）、期 u64、輪或高度 u64、簽署訊息摘要 32 | 訊息摘要 32 |
| R | 身分摘要 32、舊期 u64、退役席 u8、退役證據 32、新公鑰 48、換席提案摘要 32 | 提案摘要 32 |

Borg 對 W 採用共識檔原始內容的 Keccak-256，尚未初始化時使用 32 個零位元組。J 的摘要涵蓋實際送往簽署函式的訊息，R 的提案摘要涵蓋原委員會的換席挑戰，兩者皆採 Keccak-256。輪次與高度自 1 起算，期別自 0 起算。新席啟用後，見證拒絕它對核准的舊期及更早期別簽署。

見證代理先以 Q 核對 S、U、L。只有代理可發送 Q。HTTPS 本文為隨機挑戰 32、環境長度 u8、環境 ASCII、主機序號 u64、共識摘要 32、操作 ASCII 1 與上表的二進位請求（Q 無附加資料）。只接受單一 Content-Length，禁止分段或重新導向。成功回覆為 HTTP 200 與本文 SHA-256 32、提交後序號 u64、提交後摘要 32。序號從 0 開始，Q 與相同摘要 W 不遞增，其他成功操作各加 1。拒絕時回覆 403 或關閉連線，通訊端不回傳任何成功資料。逾時、回覆不符或提交結果不明不得自行重送或降級。

## 專案備份與還原驗證（FR-ENV-06，ADR 0067）

限網站工作階段，變更要求近期登入。管理員管理異地目的地。具部署權的專案擁有者與管理員可操作本專案，僅限 production。結果只回傳安全的狀態摘要，沒有還原到線上環境或下載明文的 API。

| 方法 | 路徑 | 內容 |
| --- | --- | --- |
| GET / PUT | `/api/admin/backups` | 目的地狀態或設定 HTTPS 端點、區域、版本化儲存桶與三組分權憑證。GET 永不回傳憑證 |
| GET / PUT | `/api/projects/{id}/backups` | 現行版本、排程、準備狀態與最近作業。PUT 指定 enabled、interval_hours（1 至 24） |
| POST | `/api/projects/{id}/backups/checks` | 提交 request_id 與完整 revision，建立備份並隔離還原。相同輸入重試回同一作業，不接受中斷服務選項 |
| GET | `/api/projects/{id}/backups/checks/{job}` | 取得這個專案的作業狀態、進度與檔案查核摘要 |
| POST | `/api/projects/{id}/backups/checks/{job}/verify` | 帶新 request_id，從同一份已封存物件再次還原，結果另建紀錄 |

Agent 透過 `volume-recovery-v1` 宣告能力。使用單次 XFER，擷取只能 Send，隔離還原只能 Receive。兩者皆禁止直傳與指定目的卷。缺少能力時不回退到舊版搬移協定。涉及背景服務交接的藍綠部署另需 `slot-follow-v1` 和 `http-switch-v1`（FR-ENV-26）。

FR-ENV-06　`GET /api/projects/{id}/backups` 中的 `ready` 表示有資格擷取新副本，`points[].can_verify` 另核對原節點是否可為同一環境重驗。`points[].same_deployment` 只有目前部署指紋相符時才為 true。完成預檢的 `checks[].same_deployment` 另比對量測前後確認的來源指紋。管理員單次預檢仍須比對原部署確認碼，無法核對時只供歷史參考。這些欄位不保證之後沒有新寫入。`logical_bytes` 為檔案邏輯長度，非計費流量。`receipt` 為 SHA-256 摘要，不傳回金鑰、來源路徑、原始物件或簽封資料。

### 首次備份預檢（FR-ENV-06，ADR 0068）

| 方法 | 路徑 | 內容 |
| --- | --- | --- |
| POST | `/api/projects/{id}/backups/preflight` | 與建立備份相同的近期登入、專案擁有者或管理員限制。只接受 request_id 與完整 revision，重複同一輸入回原作業。拒絕跨用途重用 |

`GET /api/projects/{id}/backups` 另回 `can_measure`、`measure_message`、`can_schedule`，只有平台管理員能查看 `source_pin`。作業的 `measurement` 為 true 時成功階段為 `measured`，回傳卷數、項目數、邏輯位元組與 `stream_upper` 上限，沒有回執或復原點。未超出容量時，`estimate` 包含 `objects`、`encrypted_bytes` 和 `read_twice_bytes`，是按這次目錄量測推算的上限，不含測試物件及重試。預檢和擷取的就緒條件分開。授權不符、使用次數已耗用或 Agent 版本不支援時拒絕新作業。

`GET /api/admin/backups` 在目的地可用時另回 `can_rotate`，只有平台模式可輪替已設定目的地的憑證。限定模式可初次設定指定的目的地，重複設定拒絕。

Agent 增加 `volume-measure-v1`。只有 Send 可使用 MeasureBackup，不允許直傳、接收或自訂路徑。以既有 XFER 回傳單一有界 JSON，控制面核對長度、摘要與計數。

### 管理員單次容量預檢（FR-ENV-06，ADR 0072）

| 方法 | 路徑 | 權限及內容 |
| --- | --- | --- |
| POST | `/api/admin/projects/{id}/backups/preflight` | 限最近 15 分鐘登入網站的管理員。只接受 `request_id`（UUID）、`deployment_id`（當前成功部署的 UUID）、`revision`（完整 40 碼）和 `source_pin`（64 碼小寫十六進位）。確認且建立一筆純量測工作，回傳既有作業摘要。相同發起人、部署與參數查回原作業。 |

`GET /api/projects/{id}/backups` 的 `admin_preflight` 只有在未設定外部政策且屬平台管理員時才有值，含 `project`、`hostname`、`node`、`deployment_id`、`deployed_at` 和 `ready`。配合既有 `source_pin`、`revision`、`volume_count`、`measure_message` 顯示範圍與準備狀態。`can_measure` 僅代表原專案預檢權限。管理員的 `GET /api/admin/backups` 另回 `recovery_loaded` 與 `admin_preflight` 兩個布林值，分別表示已載入復原鑰及可從專案頁逐次確認。載入不表示已驗證解密。

只有最近成功部署紀錄與正式環境的執行版本一致時才可確認。找不到相符紀錄時不建立作業。管理員量測紀錄的 `same_deployment` 只有在能重新核對同一部署與來源時才為真。

新端點不接受自訂來源、目標、路徑、節點、作業類別或 AWS 資料。沒有工作階段回 401，非管理員或登入已久回 403，格式錯誤回 400，政策、指紋、部署、請求用途或資源衝突回 409。排隊後撤銷權限或來源改變，原工作記為失敗。量測成功狀態為 `measured`，不產生回執或使用任何異地額度。

### FR-ENV-06 目的地的 STS 模式

`GET /api/admin/backups` 另回 `auth`（`static` 或 `sts`），STS 回傳控制面鎖定的 `endpoint`、`bucket`、`region` 和 `sts`（64 位小寫十六進位政策摘要）。`probe_spent` 代表限定模式已預扣測試額度。原有管理員和近期登入要求不變。`PUT /api/admin/backups` 在 STS 模式只接受上述四個欄位和 `offsite: true`。禁止混入固定憑證、角色、身分、端點覆寫或路徑。未指定 STS 設定時保留既有 S3 相容介面。


### 活躍鏈跨卷檢查點

FR-ENV-06 沿用備份、量測和重驗 API。已驗證回執可另附 checkpoint 物件，包含 height、hash 以及稽核筆數。Agent 能力 borg-checkpoint-v1 控制擷取與隔離驗證。工作規格只可由控制面指定。缺少政策或無法核對分別回報 BORG_POLICY 與 CHECKPOINT_MISMATCH。

### FR-ENV-26 單一寫入者協定

`x-caloud.single_writer: true` 由現有部署介面提交。新增 Agent 能力 `single_writer`。Runner 發 `WriterDrain {env_id,switch_id}`，控制面回 `WriterDrained {switch_id,ok}`。只有同一輪明確排空成功才開始停止原寫入者。沿用 `RoutePublished` 與 `RouteRejected`。Runner 恢復舊版且確認健康後發 `WriterRestored {env_id,switch_id}`。部署紀錄與錯誤走既有介面，舊 Agent 不允許接手。


FR-ENV-06 CAFECA 活躍節點缺少受信的共同檢查點設定或節點能力時，狀態的 `ready` 為 false，`issue` 為 `BORG_POLICY` 或 `UPGRADE_REQUIRED`，容量預檢獨立判定。原復原點需要讀取器時，節點不再具備該能力會停用 `can_verify`，且不預扣重新驗證額度。檢查點設定及工作計畫不經前端傳入。


FR-ENV-26 控制通道重連時，`RouteRejected` 可針對同一 Runner、已持有排空權且健康查核明確失敗的同一 `switch_id` 再通知。Runner 以一次性接收端消耗決議，過期或重複通知無效。待查核中的候選、未排空、已回復或已發布的部署不得以此途徑拒絕。

## FR-OPS-50 跨站簽署見證

HA 另提供同一 TLS 1.3 雙向驗證連線的 `HEAD /v1/witness`。僅當該站是權威寫入站、客戶端登記有效並能完成強一致核對時回應 204，其他情況回應 503 或中止，無本文、不得快取。只於建立連線、送出 POST 之前選擇已核准的站點。POST 沿用 FR-OPS-49，拒絕時不可降級或重播。管理與接管僅限本機命令，未新增控制面權限。

HA 見證新增僅供已停機席對帳的 `POST /v1/witness/receipt`。同一 TLS 通道、識別與限制，二進位本文為新挑戰 32、原請求識別 32（原本文 SHA-256），成功只回覆本文 SHA-256 32、舊 head 40、新 head 40。不得用此查詢產生簽署意圖或再次提交原請求。只提供仍為該憑證最新已提交且經另案核准的 W，拒絕退役、過期、其他憑證、J 與 R。請求識別、操作、資料摘要、前後版本與提交證明可由見證管理者以 `audit` 唯讀核對。查無提交不表示否定證明。

## FR-OPS-51 固定節點驗證

固定節點驗證已占用、原子額度重查失敗或無法保留驗證尖峰時，既有驗證與發布 API 回應 409，保留原環境。清除回執前額度不釋出。備份預檢扣除固定驗證與換版保留額度，放不下時沿用 `MEMORY_LIMIT`，未啟動的排程保留到期時間。

### FR-OPS-51 藍綠回收確認與擴容預檢

- Agent 以 `slot-cleanup-v1` 及 `http-switch-v1` 宣告支援。平行換版成功由原 Agent 送 `slot_cleaned { env_id, switch_id, published: true }`。只在該次路由發布、寬限結束、移除舊槽且核對容器已清除後傳送。候選遭拒則在確認未啟動或清除並回復後傳送 `published: false`。單一寫入者仍使用 FR-ENV-26 的排空和回復。
- 控制面在重連或週期盤點時可送 `slot_status { env_id, switch_id, audit? }`。優先回覆同一編號的最後一筆清理結果。成功切換至少一分鐘且再次確認路由後，可附 `audit { subnet_index, service, ip }`，供沒有本筆回執的 Runner 依原機狀態唯讀核實。回覆遺失可重取，查詢不會停止或刪除任何容器。路由尚未確認、清理未成功或無符合回執時保留兩槽額度，要求重複派工回 409。支援 TPM 或已有固定席的節點在更新 Agent 前不可平行換版。
- 一般租戶擴容時，計入驗證預留及未回收額度後才判斷原機是否足夠。符合遷移資格的部署沿用 FR-ENV-24 的預檢、授權及容量不足說明。

### FR-ENV-06 備份工作負載公開驗章（ADR 0075）

兩條唯讀路徑供 AWS 取得公開驗章資料，無需登入。只在指定公開 JWK 時回應。識別碼為 RFC 7638 SHA-256 指紋的無填充 Base64url 表示。只接受完整原始路徑，不接受查詢字串。未配置、識別不符或額外參數回應 404。GET 回傳 200 JSON，HEAD 無本文，寫入方法回應 405。

| 方法與路徑 | 回應欄位 |
| --- | --- |
| GET `/backup-identity/{kid}/.well-known/openid-configuration` | `issuer`、`jwks_uri`、`response_types_supported`、`subject_types_supported`、`id_token_signing_alg_values_supported` |
| GET `/backup-identity/{kid}/jwks.json` | `keys` 陣列僅含一把 RSA 驗章公鑰，只回傳 `kty`、`kid`、`alg`、`use`、`n`、`e` |

回應網址由啟動設定決定。沒有通用授權、權杖或簽名端點。控制面原有登入與 OAuth 探索文件不變。

### FR-ENV-06 活躍鏈容量（ADR 0074）

`GET /api/projects/{id}/backups` 增加 `capacity_gib` 和 `capacity_options`。前者為當前控制面政策與掛載相符的邏輯上限，後者列出各支援規格的 `gib`、`memory_bytes` 與當下排程資源及能力的 `issue`。量測紀錄的 `required_gib` 是依兩項上界所需的最小規格，無法容納時不提供估價。估價只代表當時大小。備份與重驗沿用原 API，不接受用戶傳入上限或資源參數。額度、來源及工作者能力在受理與執行階段另驗。
