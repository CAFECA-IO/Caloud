# 05 通用元件

> 版本 0.2 · 狀態：Accepted · 相關：[04 設計語言](04-design-language.md)、[08 開發規範](08-coding-standards.md)、[ADR 0006](adr/0006-design-system-files.md)

本文件定義**前端 UI 元件**與**後端共用模組**。新功能必須優先組合既有元件；需要新元件時，先在本文件新增規格，再到 `web/ds/components.css` 實作，並加入 `/styleguide`。

---

## A. 前端 UI 元件

### A.1 檔案與命名

| 檔案 | 內容 |
| --- | --- |
| `web/ds/tokens.css` | 基礎 Token（[04 §2.1](04-design-language.md#21-基礎-tokentokenscss)） |
| `web/ds/theme.css` | 語意 Token（[04 §2.2–2.3](04-design-language.md#22-語意-token色彩)） |
| `web/ds/components.css` | 本節所有元件 |
| `web/ds/ui.js` | 共用函式與圖示（§A.4、§A.5） |
| `web/ds/logo-512.png`、`web/ds/favicon.ico` | 以 `docs/images/brand/build.sh` 產生：PNG（512，完整標誌）給 MCP 用戶端；ICO 的 16px 用 16px 專用版、32／48px 用簡化版，給瀏覽器分頁圖示（docs/04 §4.1） |
| `web/ds/logo.svg`、`web/ds/favicon.svg` | FR-UI-04 自適應標誌與 16px 分頁圖示，保留 ICO 後備。 |
| `web/ds/logo-small.svg` | 小尺寸簡化標誌（24～32px，側欄），同 `docs/images/brand/caloud-favicon-32.svg` |
| `web/ds/qrcode.js` | 第三方 QR 產生器 qrcode-generator 1.4.4（MIT，保留授權標頭）；只在登入頁使用（ADR 0030） |
| `web/index.html` | 管理介面：只組合元件，不另寫樣式 |
| `web/styleguide.html` | 元件總覽與風格比較（§A.6） |

| 前綴 | 意義 | 例 |
| --- | --- | --- |
| `c-` | 元件 | `c-btn`、`c-card` |
| `c-x__y` | 子元素 | `c-card__title` |
| `c-x--y` | 變體 | `c-btn--primary` |
| `l-` | 版面 | `l-stack` |
| `u-` | 工具，單一用途 | `u-muted` |
| `is-` | 狀態，由 JS 切換 | `is-active` |
| `sg-` | 僅限 styleguide 頁面 | `sg-swatch` |

- `web/` 的 HTML／CSS／JS 只能出現本文件列出的 class（`scripts/check-docs.sh` 檢查）。
- `index.html` 不得有 `<style>` 或樣式屬性；需要新樣式時新增元件、變體或工具 class。
- id 只給 JS 取元素；JS 用的資料放在 `data-*` 屬性。

### A.2 元件目錄

| 元件 | class | 用途 | 需求 |
| --- | --- | --- | --- |
| Icon | `c-icon` | 24×24 線條圖示（§A.5） | — |
| AppShell | `c-shell`、`c-shell__main` | 側欄＋內容的頁面骨架 | FR-UI-11 |
| Sidebar | `c-sidebar`、`c-sidebar__brand`、`c-sidebar__mark`、`c-sidebar__nav`、`c-sidebar__item`、`c-sidebar__count`、`c-sidebar__footer`、`c-sidebar__group`、`c-sidebar__group--admin`、`c-sidebar__group-title` | 主導覽；`__count` 顯示待處理數；`__mark` 為品牌標誌圖（04 §4.1）；`__group--admin` 為「系統管理」群組（04 §3.1） | FR-UI-11、FR-UI-16 |
| Account | `c-account`、`c-account__avatar`、`c-account__text`、`c-account__name`、`c-account__role` | 側欄中的登入者 | — |
| Page | `c-page`、`c-page--admin` | 內容容器；`--admin` 為系統管理頁的整頁淡紫底（04 §3.1） | FR-UI-16 |
| AdminZone | `c-admin-zone`、`c-admin-zone__title` | 共用頁面中只有 Admin 看得到的區塊：淡紫底、紫色邊線，標題為盾牌圖示＋說明（04 §3.1） | FR-UI-16 |
| PageHeader | `c-page-header`、`c-page-header__text`、`c-page-header__title`、`c-page-header__desc`、`c-page-header__actions` | 頁面標題、說明、主要操作 | FR-UI-01 |
| SectionTitle / Label | `c-section-title`、`c-label` | 區塊標題／小標籤 | — |
| Button | `c-btn`、`c-btn--primary`、`c-btn--ghost`、`c-btn--danger`、`c-btn--sm`、`c-btn--icon` | 操作 | — |
| Field | `c-field`、`c-field__label`、`c-field__hint`、`c-field__error` | 標籤＋輸入＋說明＋錯誤 | — |
| Input / Select / Textarea | `c-input`、`c-select`、`c-textarea`、`c-textarea--sm` | 表單輸入；錯誤時設 `aria-invalid="true"`；`--sm` 為較矮的多行輸入（環境變數） | — |
| Checkbox | `c-check` | 勾選項目（`<label class="c-check"><input type="checkbox">說明</label>`） | FR-APP-16、FR-DOM-09 |
| Search | `c-search` | 帶圖示的搜尋框 | FR-UI-08 |
| Segmented | `c-segmented`、`c-segmented__item` | 篩選切換（`aria-pressed`） | FR-UI-08 |
| DomainCard | `c-domainstats`、`c-domaincard`、`c-domaincard__head`、`c-domaincard__icon`、`c-domaincard__icon--success`、`c-domaincard__icon--warning`、`c-domaincard__meta`、`c-domaincard__name`、`c-domaincard__title`、`c-domaincard__verify`、`c-domaingrid`、`c-hostlist`、`c-hostlist__add`、`c-hostlist__dot`、`c-hostlist__dot--success`、`c-hostlist__dot--warning`、`c-hostlist__item`、`c-hostlist__main`、`c-hostlist__name`、`c-hostlist__next`、`c-hostlist__side`、`c-hostlist__state`、`c-hostlist__state--danger`、`c-hostlist__state--success`、`c-hostlist__state--warning`、`c-hostlist__sub`、`c-hostlist__tls`、`c-hostlist__tls--danger`、`c-hostlist__tls--success` | 「我的網域」的摘要與網域卡片（設計稿方案 B）：`c-domainstats` 四格摘要（≤ 960px 兩格）；`c-domaingrid` 兩欄排列（≤ 960px 一欄）；卡片標頭為圖示（平臺子網域藍、已驗證自有網域綠、待驗證黃）＋網域名稱＋類型說明＋「⋯」選單；待驗證時顯示 TXT 紀錄；每個主機名稱一列（`c-hostlist__item`，按下開啟主機名稱抽屜）：狀態點、名稱（根網域加 Badge）、指到的專案／環境／服務、需要處理時的下一步（`c-hostlist__next`），右側為狀態與 HTTPS 文字；最後一列「新增主機名稱」 | FR-DOM-14 |
| ClaimList | `c-claimlist`、`c-claimlist__item`、`c-claimlist__pick`、`c-claimlist__main`、`c-claimlist__head`、`c-claimlist__name`、`c-claimlist__checks`、`c-claimlist__warn`、`c-claimlist__claims`、`c-claimlist__summary`、`c-claimlist__stat`、`c-claimlist__value`、`c-claimlist__auto`、`c-claimlist__status`、`c-claimlist__status--success`、`c-claimlist__status--danger`、`c-claimlist__skipped` | 後台「開放申請子網域」（設計稿方案 B）：`c-claimlist__summary` 三格摘要（開放中、已申請的名稱、可再開放；≤ 640px 一欄）；只列開放中的網域，每列為名稱＋來源 Badge（平臺網域池／系統服務網域）、憑證方式、開放條件 Badge（已驗證、萬用字元 DNS、Cloudflare 代理）、DNS 異常時的 `c-claimlist__warn`、已申請數與關閉開關（已有申請時先確認）；萬用字元 DNS 在背景每 30 秒檢查（`c-claimlist__auto` 顯示上次時間）；不能開放的網域收合在 `c-claimlist__skipped`。「開放新網域」抽屜以 Stepper 分三步：選網域（`c-claimlist__pick` 單選列，未驗證的停用）→ 設定 DNS（KeyValue＋CopyField 列出紀錄，`c-claimlist__status` 顯示檢查結果，自動重查）→ 確認開放（範例名稱、等級、憑證方式與 Let's Encrypt 數量上限） | FR-DOM-16 |
| 驗證報告 | `c-log`、`c-log--report`、`c-log--detail`、`c-card`、`c-btn`、`c-segmented` | 驗證與部署紀錄使用穩定捲動區，驗證可暫停、提示新行與回到最新。錯誤細節保留換行並折行。 | FR-RPT-05 |
| 專案管理審核稿 | `c-review`、`c-icon` | 僅限 docs/design 離線審核。以區域、表格、對話框及原生按鈕呈現雙狀態摘要、趨勢、階段、事件、情境選擇與紀錄。發布頁以階段按鈕篩選同頁終端，支援暫停、搜尋與回到最新。核定後另行拆分正式共用元件。 | FR-UI-17 |
| 專案監控與發布 | `c-ops`、`c-ops-grid`、`c-ops-metrics`、`c-ops-rail`、`c-ops-stream`、`c-ops-spark` | 趨勢使用 SVG，單一階段列表控制即時 log，暫停與閱讀保留位置。 | FR-UI-17、FR-OPS-39 |
| 建置摘要 | `c-ops-stream` | 以相同輸出中的 Runner 事件呈現進度及資源用量，暫停時固定。 | FR-CI-09 |
| 維運審核稿 | `c-review` | FR-UI-18。限離線審核，以原生控制項、data 屬性和區域樣式呈現服務方格、議題、變更預覽、歷史與發布工具。階段整列按鈕搭配 aria-pressed 及輸出標題。進階參數與判定說明分別收合，由方格直接預覽、選取與開啟時段紀錄，無額外查詢選單。功能列採 aria-current，版本、議題及發布工具以 aria-pressed 呈現選取，瀏覽歷史保留檢視範圍。 | FR-UI-18 |
| 維運工作台 | `c-service-map`、`c-project-menu`、`c-release-tools`、`c-period-log`、`c-mini-history` | 方格支援方向鍵與點選，時段固定。選單顯示議題數、容量建議與發布狀態。版本工具與階段採整列按鈕。 | FR-UI-19 |
| 共用日誌 | `c-logview`、`c-logview__zoom` | mountLogView 以容器增量或外部快照更新，搜尋可定位或選擇只看符合的行，支援等級與階段或來源篩選。系統事件依服務或操作分類。複製、下載取畫面已載入的篩選結果，保留原文。時段固定上限，暫停時凍結畫面。 | FR-UI-20 |
| 資源與參數 | `c-tuning`、`c-tuning__grid`、`c-ops-metrics`、`c-segmented` | 按服務選擇，顯示配額餘量、1/24/168 小時趨勢。P95 超過 5 秒提示診斷。缺樣、額度不足及建議分開。草稿限本專案本次工作階段。正式變更沿用設定確認。 | FR-UI-21 |
| LogView | `c-logview`、`c-logview--drawer`、`c-logview__list`、`c-logview__list-head`、`c-logview__items`、`c-logview__item`、`c-logview__dot`、`c-logview__dot--warning`、`c-logview__dot--danger`、`c-logview__dot--muted`、`c-logview__text`、`c-logview__name`、`c-logview__sub`、`c-logview__sub--warning`、`c-logview__count`、`c-logview__tabs`、`c-logview__tab`、`c-logview__main`、`c-logview__head`、`c-logview__row`、`c-logview__title`、`c-logview__meta`、`c-logview__select`、`c-logview__search`、`c-logview__hits`、`c-logview__toggle`、`c-logview__live`、`c-logview__alert`、`c-logview__body`、`c-logview__scroll`、`c-logview__more`、`c-logview__line`、`c-logview__line--error`、`c-logview__time`、`c-logview__svc`、`c-logview__svc--1`、`c-logview__svc--2`、`c-logview__svc--3`、`c-logview__svc--4`、`c-logview__svc--5`、`c-logview__svc--6`、`c-logview__level`、`c-logview__level--error`、`c-logview__level--warn`、`c-logview__msg`、`c-logview__key`、`c-logview__val`、`c-logview__stack-toggle`、`c-logview__stack`、`c-logview__restart`、`c-logview__empty`、`c-logview__new`、`c-logview__foot`；狀態 `is-nowrap`、`is-notime`、`is-active`、`is-current` | 容器 log 檢視器：左側容器清單（狀態點、錯誤數）＋右側標題列（狀態、即時、複製、下載）、工具列（搜尋與上下一筆、等級 Segmented、時間範圍、換行、時間）、深色內容區（`--color-term-*`）、底部狀態列。每行為時間／（合併時）容器／等級／內容；ERROR 整行淡紅底；JSON 欄位以 `key=value` 顯示；堆疊追蹤收合；容器重啟插入分隔線；每 3 秒輪詢，資料不變時只更新同步時間，新增行接在末尾。閱讀舊行、搜尋或選取文字時停止跟隨，保留畫面，在底部狀態列顯示「回到最新」及符合篩選的新行數，最多保留最近 5,000 行待更新紀錄。手動暫停則停止輪詢。同步失敗保留原文並提示重試。部署輸出固定在清單底部。`--drawer` 用於系統服務抽屜：容器改為 `c-logview__tab` 分頁。檢視器可用寬度 ≤ 720px 時隱藏清單，專案頁改用 `c-logview__select`、抽屜保留容器分頁，每行時間、容器與等級並列在內容上方 | FR-APP-19 |
| RepoPicker | `c-repopicker`、`c-repopicker__accounts`、`c-repopicker__account`、`c-repopicker__account-count`、`c-repopicker__search`、`c-repopicker__count`、`c-repopicker__toolbar`、`c-repopicker__sort`、`c-repopicker__box`、`c-repopicker__list`、`c-repopicker__item`、`c-repopicker__icon`、`c-repopicker__icon--private`、`c-repopicker__main`、`c-repopicker__name`、`c-repopicker__owner`、`c-repopicker__desc`、`c-repopicker__meta`、`c-repopicker__radio`、`c-repopicker__foot`、`c-repopicker__link`、`c-repopicker__empty` | 匯入專案的儲存庫選擇器：帳號標籤（`is-active`，附數量）→ 搜尋框（右側顯示「符合 / 全部」）→ 篩選（Segmented）、隱藏已匯入、排序 → 可捲動清單。每列是 `role="option"` 的按鈕：私有／公開圖示、`owner/`＋名稱（搜尋字以 `<mark>` 標示）、「已匯入」Badge、說明、預設分支與最近更新；選定的列加 `is-active`，清單同時加 `is-compact` 縮短以露出下方的匯入設定。清單底部是「找不到儲存庫？」的權限連結；沒有結果時顯示 `c-repopicker__empty`，引導調整 GitHub App 授權或改貼網址 | FR-GH-01 |
| Tabs | `c-tabs`、`c-tabs__item`、`c-tabs__count` | Drawer 內分頁（`role="tab"`）；頁面分頁以連結（`aria-current="page"`），`__count` 標示待處理數 | FR-UI-10、FR-UI-14 |
| Switch | `c-switch`、`c-switch__track`、`c-switch__text` | 開關設定（`<input type="checkbox" role="switch">`）；取代開關用途的 Checkbox。立即生效或代表「啟用／停用」的設定一律用 Switch，不用 Checkbox；Checkbox 只用於多選與勾選確認 | FR-UI-14 |
| Diff | `c-diff`、`c-diff__line`、`c-diff__line--add`、`c-diff__line--del` | compose 等文字的逐行差異 | FR-UI-14、FR-ENV-15 |
| Flow | `c-flow`、`c-flow__step`、`c-flow__label`、`c-flow__meta` | 驗證、部署的階段流程條；步驟加 `is-done`／`is-current`／`is-failed` | FR-UI-14 |
| Toolbar | `c-toolbar`、`c-toolbar__actions`、`c-toolbar__btn`、`c-toolbar__btn--primary`、`c-toolbar__btn--risk`、`c-toolbar__btn--admin`、`c-toolbar__divider`、`c-toolbar__risk`、`c-toolbar__admin`、`c-toolbar__reason` | 頁首 44×44 圖示操作列（`role="toolbar"`）；`__risk` 為紅底的高風險群組（`role="group"`），`__admin` 為紫底的 Admin 專用群組（04 §3.1），`__reason` 說明停用原因 | FR-UI-15 |
| ActionBar | `c-actionbar`、`c-actionbar__text` | 頁面底部固定的操作列：有待確認或未儲存的修改時，說明範圍並提供唯一的主要按鈕 | FR-UI-15 |
| Tooltip | `c-tooltip`、`c-tooltip--float`、`is-visible` | 圖示按鈕內的文字說明（`role="tooltip"`），滑過或聚焦時顯示；`--float` 為頁面層級的浮動 Tooltip，顯示任何帶 `data-tip` 元素的文字；寬度 ≤ 640px 時，Toolbar 內的 Tooltip 以整個工具列為定位基準並可換行，不可超出畫面（隱藏中的 Tooltip 也會撐寬頁面） | FR-UI-15 |
| Breadcrumb | `c-breadcrumb` | 頁面標題上方的上層連結 | FR-UI-15 |
| VersionCard | `c-version`、`c-version--next`、`c-version__main`、`c-version__head`、`c-version__commit`、`c-version__meta`、`c-version__note`、`c-version__note--ok` | 專案的線上版本／下一個版本 | FR-UI-15 |
| TodoList | `c-todo`、`c-todo__item`、`c-todo__body`、`c-todo__title` | 需要處理的事項，一項一列 | FR-UI-15 |
| CommitList | `c-commits`、`c-commits__item`、`c-commits__sha`、`c-commits__status`、`c-commits__time` | 以 commit 為單位的最近版本 | FR-UI-15 |
| Menu | `c-menu`、`c-menu__list`、`c-menu__item`、`c-menu__item--danger` | 「更多」選單（`<details>`） | FR-UI-14 |
| Card | `c-card`、`c-card__header`、`c-card__title`、`c-card__body`、`c-card__body--flush` | 內容分區；`--flush` 給表格 | — |
| Stat | `c-stat`、`c-stat__label`、`c-stat__value`、`c-stat__meta`、`c-stat--danger` | 總覽數字卡，可為連結；`--danger` 為需要處理的數量 | FR-UI-09 |
| MasterDetail | `c-master`、`c-master__list`、`c-master__detail` | 左側列表、右側詳情（04 §3）；寬度不足時上下排列 | FR-OPS-04 |
| NodeList | `c-nodelist`、`c-nodelist__toolbar`、`c-nodelist__filter`、`c-nodelist__filter--warning`、`c-nodelist__head`、`c-nodelist__item`、`c-nodelist__item--warning`、`c-nodelist__item--danger`、`c-nodelist__name`、`c-nodelist__title`、`c-nodelist__note`、`c-nodelist__note--warning`、`c-nodelist__note--danger`、`c-nodelist__res`、`c-nodelist__res--warning`、`c-nodelist__res--none`、`c-nodelist__value`、`c-nodelist__unit`、`c-nodelist__cells`、`c-nodelist__cell`、`c-nodelist__legend`、`c-nodelist__key`、`c-nodelist__key--warning`、`c-nodelist__key--free`、`c-nodelist__empty` | Runner 節點摘要列表（精簡清單，跟著主題，04 §3）：`__toolbar` 內為篩選膠囊 `__filter`（`is-active`、`aria-pressed`；需要處理用 `--warning`）；`__head` 為欄名（節點、CPU、記憶體、GPU，只出現一次）；每列為 `<button>`（選取中加 `is-active`、`aria-pressed`），`--warning`／`--danger` 顯示左側色條；`__name` 內為 `__title`（節點名稱，等寬字、過長截斷）與 `__note`（「狀態 · 正常」或需要處理的原因）；`__res` 為一欄資源：`__value`＋`__unit`（%）與 10 格 `__cells`（亮起的格加 `is-on`；`--warning` 為 ≥ 90%；`--none` 為不適用，顯示「—」）；`__legend` 為格子顏色圖例；`__empty` 為沒有節點或沒有符合篩選時的說明；寬度 ≤ 640px 時節點名稱獨占一行，三欄資源在下方平分整列 | FR-OPS-04 |
| Meter | `c-meter`、`c-meter__bar`、`c-meter__fill`、`c-meter__used`、`c-meter__value`、`c-meter--warning`、`c-meter--none`、`c-meter--stacked` | 用量條＋靠右的數值；長度由 `--meter`（`--stacked` 另有實際用量 `--meter-used`）以 JS 設定；`--none` 為不適用（顯示「—」） | FR-OPS-04、FR-ENV-21 |
| Resource | `c-resource`、`c-resource__label`、`c-resource__value` | 詳情中的資源列：名稱、`c-meter--stacked`、已配置與實際用量文字 | FR-OPS-04 |
| Tile | `c-tile`、`c-tile__head`、`c-tile--warning`、`c-tile--success`、`c-tile--danger` | 詳情中的小區塊（每張 GPU、每項自我檢查） | FR-OPS-04、FR-ENV-21 |
| Table | `c-table-wrap`、`c-table`、`c-table--stack`、`c-table__primary`、`c-table__secondary`、`c-table__actions` | 資料列表；可點擊列加 `is-clickable`。`--stack`：寬度 ≤ 640px 時表頭隱藏、每列堆疊成一張卡片，欄名取自 `td` 的 `data-label` 顯示在值的左側；沒有 `data-label` 的格佔滿整列（列標題、長文字、操作），空的格隱藏；在 `c-card__body--flush` 內時列自帶左右內距 | FR-UI-11 |
| Badge | `c-badge`、`c-badge__dot`、`c-badge--success`、`c-badge--warning`、`c-badge--danger`、`c-badge--accent`、`c-badge--admin`、`c-badge--pulse`、`c-badge--icon` | 狀態（StatusPill）與分類標籤（`UI.tag`）；`--icon` 只顯示圖示，文字在 `aria-label` 與浮動 Tooltip（ADR 0029 §5）；數字類維持文字 | FR-UI-04、FR-UI-15 |
| Banner | `c-banner`、`c-banner__body`、`c-banner--success`、`c-banner--warning`、`c-banner--danger` | 頁面層級提示、待處理事項；`--success` 為「沒有需要處理的事項」 | FR-UI-09 |
| InlineMessage | `c-msg`、`c-msg--danger` | 頁面載入錯誤 | — |
| EmptyState | `c-empty`、`c-empty__title` | 空列表＋下一步 | — |
| Skeleton | `c-skeleton` | 載入中佔位 | FR-UI-05 |
| Code / Log | `c-code`、`c-log` | 行內程式碼／多行 log；`c-code` 只在放不下時才斷字（先在 `-`、`/` 等處換行），不會把短名稱拆開 | FR-APP-06 |
| CopyField | `c-copy`、`c-copy__value` | 可一鍵複製的值 | FR-UI-06 |
| KeyValue | `c-kv`、`c-kv__key`、`c-kv__value` | 詳細資料的欄位列表 | FR-UI-10 |
| Stepper | `c-stepper`、`c-stepper__step`、`c-stepper__index`、`c-stepper__content`、`c-stepper__label` | 多步驟流程；步驟加 `is-done`／`is-current` | FR-UI-07 |
| Drawer | `c-drawer`、`c-drawer__header`、`c-drawer__heading`、`c-drawer__title`、`c-drawer__body`、`c-drawer__footer` | 右側面板，檢視／編輯單一資源 | FR-UI-10 |
| ConfirmDialog | `c-dialog`、`c-dialog--wide`、`c-dialog__body`、`c-dialog__title`、`c-dialog__actions` | 破壞性操作確認；`--wide`（640px）放差異等較寬內容 | FR-UI-03 |
| Toast | `c-toast-region`、`c-toast`、`c-toast--success`、`c-toast--danger` | 操作結果短暫回饋 | FR-UI-05 |
| Login | `c-login`、`c-login__panel`、`c-login__mark`、`c-login__title`、`c-login__desc`、`c-login__alt`、`c-login__form` | 登入與等待核准畫面，也用於伺服器輸出的 MCP 授權頁（ADR 0046）；`__mark` 為品牌標誌圖（04 §4.1）；`__alt` 為次要登入方式、切換帳號說明與授權範圍清單；`__form` 為授權頁的表單（整列寬） | FR-AUTH-01、FR-USER-04、FR-AUTH-09、FR-MCP-14 |
| QRCode | `c-qr` | 跨裝置登入的 QR code（SVG，白底留白） | FR-AUTH-09 |
| Layout | `l-stack`、`l-row`、`l-grid`、`l-spacer` | 垂直堆疊／水平排列／自動欄格／撐開空間 | — |
| Utilities | `u-muted`、`u-small`、`u-mono`、`u-nowrap`、`u-truncate`、`u-hidden`、`u-sr-only` | 次要色／小字／等寬／不換行／截斷／隱藏／僅報讀器 | — |
| States | `is-active`、`is-current`、`is-done`、`is-failed`、`is-clickable`、`is-loading` | 由 JS 切換 | — |

### A.3 元件規格

#### Button

```html
<button class="c-btn c-btn--primary"><svg class="c-icon">…</svg><span>新增 App</span></button>
<button class="c-btn">停止</button>
<button class="c-btn c-btn--ghost c-btn--icon c-btn--sm" aria-label="重新整理" title="重新整理">…</button>
<button class="c-btn c-btn--danger">刪除</button>
```

| 項目 | 規格 |
| --- | --- |
| 尺寸 | 高 `--control-height`（`--sm` 為 28px），水平內距 `--space-3`，字重 500，圓角 `--radius-control` |
| 變體 | 次要（預設）：surface 底＋強邊框；`--primary`：`--color-accent` 底；`--ghost`：透明；`--danger`：危險色字，與 `--primary` 併用為實心危險 |
| 狀態 | hover、`:disabled`（0.55 透明）、`is-loading`（由 `busy()` 設定，圖示旋轉）、`:focus-visible` |
| 規則 | 每個畫面最多一個 `--primary`；`--danger` 必搭配 ConfirmDialog；只有圖示時必有 `aria-label`＋`title` |

#### Field

```html
<label class="c-field">
  <span class="c-field__label">名稱</span>
  <input class="c-input" placeholder="例如 blog">
  <span class="c-field__hint">留空時以第一個 service 命名。</span>
  <span class="c-field__error" role="alert"></span>
</label>
```

錯誤：輸入元件設 `aria-invalid="true"`，訊息寫入 `c-field__error`（空字串時隱藏）。

#### Table

```html
<section class="c-card"><div class="c-card__body c-card__body--flush"><div class="c-table-wrap"><table class="c-table">
  <thead><tr><th>名稱</th><th>狀態</th><th><span class="u-sr-only">操作</span></th></tr></thead>
  <tbody><tr class="is-clickable" tabindex="0" data-id="…">
    <td><div class="c-table__primary">blog</div><div class="c-table__secondary u-mono">3f9a1c2e</div></td>
    <td>…Badge…</td>
    <td><div class="c-table__actions">…ghost icon buttons…</div></td>
  </tr></tbody>
</table></div></div></section>
```

- 表頭在 `--color-surface-sunken` 上，`--text-xs`／500／muted。
- 第一欄為主要文字＋次要資訊（ID、網域）。最後一欄為操作，使用 ghost icon button。
- 整列可點擊時開啟 Drawer；列內按鈕不觸發開啟。
- 載入中以 `UI.skeletonRows(cols)` 填入。

#### Badge

`UI.statusPill(kind, value)` 產生，不可手寫對照（[04 §6.3](04-design-language.md#63-狀態文字)）。部署中使用 `--pulse`。

#### Drawer

由 `UI.drawer({ title, subtitle, onClose })` 建立，回傳 `{ el, body, footer, close }`。Footer 預設隱藏，需要時移除 `u-hidden`。Footer 排列：破壞性操作在左、`l-spacer`、次要、主要在右。

#### Switch

```html
<label class="c-switch">
  <span class="c-switch__text">確認後立即重新部署<span class="u-small u-muted">關閉時，下次部署才生效</span></span>
  <input type="checkbox" role="switch"><span class="c-switch__track" aria-hidden="true"></span>
</label>
```

- 開關型設定（立即生效或對話框內的選項）一律使用 Switch；Checkbox 只用於「我已確認」這類勾選與多選（ADR 0024）。
- 軌道 44×24，開啟時 `--color-accent`；`:focus-visible` 顯示在軌道上；`:disabled` 0.55 透明。
- 立即生效的開關：變更失敗時還原並以 Toast 顯示錯誤。

#### Diff

```html
<pre class="c-diff" aria-label="compose 修改內容"><span class="c-diff__line">services:</span><span class="c-diff__line c-diff__line--add">+   - web-data:/app/.data</span></pre>
```

- 每行一個 `__line`；`--add` 為成功色淺底、`--del` 為危險色淺底，行首保留 `+`／`-`，不只靠顏色區分。
- 等寬字、可水平捲動；由 `UI.diffLines(before, after)` 產生。

#### Flow

```html
<ol class="c-flow" aria-label="驗證階段">
  <li class="c-flow__step is-done"><span class="c-flow__label">取得</span><span class="c-flow__meta">0:12</span></li>
  <li class="c-flow__step is-current" aria-current="step"><span class="c-flow__label">建置</span><span class="c-flow__meta">6:40</span></li>
  <li class="c-flow__step"><span class="c-flow__label">測試</span></li>
</ol>
```

- 水平排列、可換行；完成為成功色、進行中為強調色（`--pulse` 動畫遵守 reduced motion）、`is-failed` 為危險色。

#### Menu

```html
<details class="c-menu"><summary class="c-btn">更多</summary>
  <div class="c-menu__list" role="menu"><button class="c-menu__item" role="menuitem">重新解析</button><button class="c-menu__item c-menu__item--danger" role="menuitem">刪除專案</button></div>
</details>
```

- 次要或危險的操作收在「更多」；點選項目後關閉選單。危險項目仍須 ConfirmDialog。

#### Stepper（網域設定）

```html
<ol class="c-stepper">
  <li class="c-stepper__step is-done"><span class="c-stepper__index">✓</span><div class="c-stepper__content"><span class="c-stepper__label">輸入網域</span>…</div></li>
  <li class="c-stepper__step is-current">…</li>
  <li class="c-stepper__step">…</li>
</ol>
```

只有目前步驟顯示輸入元件；完成的步驟顯示結果摘要。

#### CopyField

`UI.copyField(value, label)` 產生；點擊後複製並以 Toast 回饋「已複製<label>」。用於 DNS 紀錄、驗證值、ID。

#### Stat

```html
<a class="c-stat" href="#apps"><span class="c-stat__label">運作中的 App</span><span class="c-stat__value">12<span class="u-muted u-small"> / 14</span></span><span class="c-stat__meta">…</span></a>
```

可點擊時使用 `<a>` 指向對應頁面。

### A.4 前端共用函式（`web/ds/ui.js`，全域 `UI`）

| 函式 | 說明 |
| --- | --- |
| `$(sel, root)`、`$$(sel, root)` | 查詢元素 |
| `esc(s)` | HTML 轉義；**所有插入 innerHTML 的動態值都必須經過** |
| `api(path, opts)` | 呼叫後端；非 2xx 時 throw `Error(伺服器訊息)`，含 `status` |
| `ts(unix)`、`relTime(unix)` | 完整時間／相對時間（`<time>`，title 為完整時間） |
| `statusPill(kind, value)` | Badge HTML |
| `showMsg(el, err)` | 顯示或清除 InlineMessage／欄位錯誤 |
| `toast(message, tone)` | Toast；`tone` 為 `success`（預設）或 `danger` |
| `confirmDialog({ title, body, html, confirmText, tone, wide, setup })` | 回傳 `Promise<boolean>`；不得使用 `window.confirm`。`html` 為已轉義的內容（取代 `body`），`setup(dialog)` 可綁定事件（例：Switch 改按鈕文字），`wide` 使用 `c-dialog--wide` |
| `switchHtml({ id, label, hint, checked })` | Switch HTML |
| `diffLines(before, after)` | 逐行差異的 `c-diff` HTML（ADR 0024） |
| `drawer({ title, subtitle, onClose })` | 開啟 Drawer |
| `busy(button, promise)` | 處理中狀態 |
| `copy(text, label)`、`copyField(value, label)` | 複製／CopyField HTML |
| `empty({ iconName, title, body, action })` | EmptyState HTML |
| `skeletonRows(cols, rows)` | 表格 Skeleton 列 |
| `tag(icon, tone, label, { pulse })` | 只有圖示的分類標籤（ADR 0029 §5）；`statusPill` 也以此產生 |
| `confirmDialog({ …, typeToConfirm })` | 需輸入指定文字（例如專案名稱）才能確認（ADR 0029） |
| `icon(name)` | 圖示 SVG |
| `initTheme()`、`toggleTheme()` | 淺色／深色（記在本機） |

### A.5 圖示

`UI.icon(name)`；24×24、線寬 1.75、`currentColor`，裝飾用時 `aria-hidden`。

| 名稱 | 用途 |
| --- | --- |
| `home` `branch` `box` `globe` `users` | 導覽：總覽、專案、Apps、網域、使用者 |
| `lock` | 私有儲存庫（`globe` 為公開） |
| `download` | 下載（log 等） |
| `plus` `upload` `play` `stop` `refresh` `trash` `link` `check` `x` `copy` `search` | 操作 |
| `verify` `pause` `bolt` | 專案工具列：立即驗證、暫停、強制部署（ADR 0029）；開啟網站用 `globe` |
| `clock` `circle` `user` `cpu` `tag` | 標籤：等待、未設定、成員、GPU、分類（ADR 0029 §5） |
| `alert` `info` `shield` `inbox` `loader` | 狀態與提示 |
| `logout` `sun` `moon` `key` | 帳戶與設定、API 權杖 |

新增圖示：在 `ui.js` 的 `ICONS` 加入路徑並更新本表；只使用簡單幾何線條，不引用外部圖示庫。

### A.6 Styleguide 頁面

`/styleguide`（`web/styleguide.html`）列出所有元件與色彩 Token 的實際值（可切換淺色／深色）。新增或修改元件時同步更新。

專用 class（不得用於 `index.html`）：`sg-bar`、`sg-section`、`sg-swatches`、`sg-swatch`、`sg-swatch__chip`、`sg-demo`。

---

## B. 後端共用模組

FR-OPS-44 的路由與部署探測共用 caloud_core::db::HttpMode 解讀 Compose。

FR-OPS-49 的主機端共用 `scripts/witness_protocol.py` 處理訊框、身分摘要與雙向 TLS。沿用 `scripts/tpm-broker.py` 的程序互斥與主機同步寫入。獨立見證的註冊、退役與線上核對共用 `scripts/signing_witness.py`，不得由工作容器管理。

新程式碼必須使用以下模組，不得重複實作同樣功能。

| 模組 | 位置 | 用途 | 使用規則 |
| --- | --- | --- | --- |
| `Config` | `caloud-core::config` | 環境變數設定 | 新設定一律加在這裡並更新 README 設定表 |
| `now()` | `caloud-core` | 目前 Unix 秒 | 不直接呼叫 `SystemTime` |
| `project_name(app_id)`、`model_upstream_host(app_id, service)` | `caloud-core` | compose project 名稱與 Edge alias | 命名規則只能定義在此 |
| `db::connect`、`db::upsert_login`、`db::load_routes` | `caloud-core::db` | 資料庫連線、登入、路由查詢 | 跨模組重複使用的查詢放這裡 |
| `db::audit(db, actor, action, target, detail)` | `caloud-core::db` | 稽核紀錄 | FR-AUD-01 列出的動作都必須呼叫；`action` 用 snake_case `<資源>_<動詞>` |
| `Role` | `caloud-core::model` | 角色與權限判斷 | 權限判斷只用 `can_deploy()`／`is_admin()`，不比對字串 |
| `CafecaVerifier` | `caloud-auth` | 登入驗證 | 唯一驗證入口 |
| `new_nonce()`、`new_token()`、`new_subdomain_id(len)` | `caloud-auth` | 安全隨機值、子網域 ID | 不自行用 `rand` 產生秘密值或 ID；OAuth 授權碼與 token 也用 `new_token()` |
| `Scope`、`Scope::allows(tool)` | `caloud-core::model` | MCP 範圍與工具歸屬（FR-MCP-09，ADR 0046） | 範圍判斷只經此；工具的範圍只定義一次，`tools/list` 篩選與呼叫檢查共用 |
| `oauth::{metadata, authorize, token, revoke, fetch_client}` | `caloud-api::oauth` | OAuth 授權伺服器（FR-MCP-14） | CIMD 抓取只經 `fetch_client`（含 SSRF 限制）；token 驗證與授權狀態檢查只在此 |
| `subdomain::validate_id`、`subdomain::IdRules`、`EnvKind` | `caloud-core::subdomain` | 子網域 ID 規則（FR-ENV-07） | 產生或接受 ID 前一律檢查；可用性（未使用、未封鎖）由 `service::admin::new_env_id` 查詢 |
| `placement::choose_node` | `caloud-core::placement` | 依容量選節點（FR-OPS-08） | 所有派工都經此函式 |
| `agent::{AgentMsg, ServerMsg, NodeSpecs}` | `caloud-core::agent` | Agent 協定型別（[06 §6](06-api-spec.md#6-agent-協定)） | 控制面與 `caloud-agent` 共用，不另定義 |
| `tunnel::{ws_io, request_connect, parse_connect, forbidden_ip}` | `caloud-core::tunnel` | Runner 通道協定（[06 §6.1](06-api-spec.md#61-通道m4-07)） | 控制面與 `caloud-agent` 共用，不另寫 `CONNECT` 解析 |
| `TunnelRegistry::dial(node, target)` | `caloud-proxy` | 連到上游：有節點走通道、否則 TCP | Edge（HTTP、TLS 直通）連上游一律經此；節點移除時呼叫 `remove` |
| `policy::validate(yaml)` | `caloud-orchestrator` | compose 檢查 | 任何使用 compose 內容前都要先呼叫 |
| `analyze(repo, &Options)` | `caloud-analyzer` | 平臺專案的服務自動解析（FR-AN-01～06） | 解析儲存庫的唯一入口；不自行讀儲存庫檔案判斷服務；結果的 compose 已經過 `prepare_platform` |
| `sandbox::{EnvNet, env_override, service_ips, check_image_only}` | `caloud-orchestrator` | 平臺環境的 gVisor、網段、固定 IP、名稱解析 override（[ADR 0015](adr/0015-runner-sandbox.md)） | 控制面與 agent 共用；環境網段與 IP 只在此計算 |
| `envs::EnvRunner`、`selfcheck::check` | `caloud-runner` | agent 端環境部署／刪除、Docker 網段盤點與改配（network 模組，ADR 0055）及自我檢查（FR-OPS-12、FR-OPS-13） | agent 執行 docker 只經 `EnvRunner`；自我檢查未通過不接平臺環境 |
| `service::environments::*` | `caloud-api::service` | 平臺環境的開出、刪除與 agent 回報（FR-OPS-13） | 只經 AgentHub 送出 `deploy`／`destroy`，路由由 `load_routes` 產生 |
| `policy::prepare_platform(yaml, depth)` | `caloud-orchestrator` | 平臺 App 的 compose 轉換與檢查（[07 §3.6](07-security.md#36-平臺-app-政策)） | 平臺專案的 compose 一律經此，不直接用 `validate_with` |
| `ComposeRunner` | `caloud-orchestrator` | 部署／停止／刪除／狀態／log | 唯一可執行 `docker` 指令的地方；執行檔由 `Config.docker_bin` 指定 |
| `RouteTable::reload(db)` | `caloud-proxy` | 重新載入路由 | 網域或 App 狀態改變後必呼叫（FR-DOM-04） |
| `service::monitor`、`RouteTable::take_traffic`、`EnvRunner::stats` | API、Edge、Runner | 定期採樣、每個上游回應時間與錯誤數彙總、限定環境的資源快照。 |
| `AppInput`、`BindInput` | `caloud-api::service` | App 建立／更新、網域綁定的輸入（REST 與 MCP 共用） | 新欄位只加在這裡，兩個入口同時生效 |
| `GitSource`、`DeploySpec` | `caloud-orchestrator::compose` | Git 來源與一次部署的設定 | 部署前先 `fetch_git` 並依政策檢查 |
| `git::fetch_repo(git_bin, dir, url, ref)` | `caloud-orchestrator` | 淺層取得公開儲存庫並回傳 commit 與分支；套用 [07 §1](07-security.md#1-威脅模型) 的 git 安全設定與大小上限 | 取得任何儲存庫都經此（Git 來源 App、平臺專案），不另組 git 指令 |
| `service::user_domains::*` | `caloud-api::service` | 用戶托管網域：托管、驗證、主機名稱指向、DNS 檢查、上限、每日重驗與釋出（FR-DOM-11～15，[ADR 0038](adr/0038-user-domains.md)） | 用戶網域（`domains.scope = 'user'`）只經此模組讀寫；系統服務網域仍用 `service::*_domain`；路由由 `load_routes` 產生 |
| `service::ips::*` | `caloud-api::service` | 固定 IP 池與分配（FR-OPS-16、FR-OPS-17，[ADR 0037](adr/0037-ip-pool.md)） | 專屬 IP 的網域規則只由 `db::load_ip_rules` 產生；要知道某個環境該指向哪些位址一律用 `ips::addresses_for_env` |
| `relay::{encode, decode, trusted_sources}`、`serve_relay` | `caloud-proxy` | PROXY protocol v2 與轉接模式（[ADR 0040](adr/0040-edge-ip-relay.md)） | 只有內部 port 解析 PROXY 標頭；對外的 `:80`／`:443` 不解析 |
| `forward::{serve_tcp_relay_listener, serve_forwards, ForwardListeners}` | `caloud-proxy` | 專屬 IP 的 TCP port 轉發：本體的內部 TCP port 與轉接容器的動態監聽（FR-OPS-18，[ADR 0041](adr/0041-ip-port-forwards.md)） | 轉發目標只由 `db::load_ip_forwards` 產生；轉接容器不讀資料庫，要監聽哪些位址一律向本體查詢 |
| `ips::{IpManager, rules}` | `caloud-runner` | Runner 直連的專屬 IP：對外介面的位址、`CALOUD-IP-*` 規則、失聯自我釋放（FR-OPS-19，[ADR 0042](adr/0042-runner-direct-ip.md)） | 節點上只有這裡可以改網卡位址與 `CALOUD-IP-*` chain；規則一律由 `rules()` 產生；清單由控制面的 `service::ips::push_nodes` 送出 |
| AWS EIP（FR-OPS-46） | 固定 IP 抽屜、IpManager | 選 Runner 時可填既有 ENI 私址，轉發鎖定 UDP 4720，顯示公私址對應 | 沿用 Field 與 Select |
| `service::failover::*` | `caloud-api::service` | Runner 離線自動搬移：設定、`sweep`、專案的搬移方式、殘留環境（FR-OPS-20、FR-OPS-21、FR-ENV-18，[ADR 0039](adr/0039-auto-failover.md)） | 搬移一律經 `deploy::start_target`（觸發 `failover`），不另寫重建流程；agent 端只經 `EnvRunner::fence`／`purge_orphans` 處理殘留環境 |
| `service::projects::*` | `caloud-api::service` | 平臺專案的匯入、解析、確認（FR-GH-04、FR-AN-10） | 解析在背景任務以 `spawn_blocking` 呼叫 `caloud_analyzer::analyze` |
| `service::*` | `caloud-api::service` | App、網域、使用者的業務操作（權限、驗證、稽核） | REST handler 與 MCP 工具**只能**經由服務層操作資源，不得直接寫 SQL 或呼叫 `ComposeRunner` |
| `tokens::authenticate(state, bearer)` | `caloud-api::tokens` | API 權杖驗證，回傳 `CurrentUser` | `/mcp` 唯一的身分來源 |
| `ApiError`、`ApiResult<T>` | `caloud-api::error` | 錯誤型別與 HTTP 對應 | handler 一律回傳 `ApiResult`；訊息依 [04 §5.5](04-design-language.md#55-錯誤訊息) |
| `CurrentUser` | `caloud-api::auth` | 取得登入者與來源（`via`） | 需要登入的 handler 以參數取得；`require_deploy()`／`require_admin()`／`can_manage(owner)` 做權限檢查；稽核使用 `audit_detail()` 附上來源 |
| `spawn_deploy(state, app, compose)` | `caloud-api::apps` | 背景部署並更新狀態與路由 | 觸發部署的唯一方式 |
| `service::fail_interrupted_deploys(db)` | `caloud-api::service` | 把留在 `deploying` 的 App 改為 `failed`（FR-APP-09） | 只在啟動時、載入路由之前呼叫一次；執行中呼叫會誤判進行中的部署 |

### FR-CI-10 首次部署與驗證

專案概況、分頁計數及待處理共用 ServiceOps.findings，復用既有卡片與操作按鈕。

### FR-CI-11 首次發布

待處理與工具列呼叫相同操作，待處理按失敗執行彙總並列出各原因。

### FR-CI-12 快取與估時

發布估時沿用既有元件、按鈕及文字，顯示同類樣本數與秒級剩餘時間。 見 [ADR 0061](adr/0061-cache-lifecycle.md)。

### 獨立 GPU 節點交接

FR-ENV-21：共用 sandbox 解析單例服務，驗證排程與 Runner 以同一規則處理。配置量只含實際排程的服務，不代表即時用量。FR-OPS-39 正式監控沿用 Tile，逐卡顯示專案預留、全卡用量與實體容量（MiB）、剩餘量、當次忙碌率及共享提示。數值未知用「—」，全卡用量超過預留時以警告色和文字同時說明。

## TPM 封存（FR-OPS-41）

沿用 NodeSpecs.capabilities、policy::validate_with 與 sandbox 覆寫機制，不新增前端元件。

## 異地備份（FR-ENV-06、FR-ENV-26）

專案設定沿用卡片、表單、狀態、按鈕及既有 API 與跳脫函式。後端共用 service::backup（排程、權限、狀態、異地物件）、caloud_core::secret::MasterKey（分用途加密）、Agent 訊息與 XFER、Runner Transfers 的受限 Docker 呼叫、orchestrator 的 sandbox 與服務相依分析。禁止使用搬移接收端還原至原卷。

### FR-ENV-06 備份授權

平台管理員在「正式環境備份」的 `c-admin-zone` 透過 `confirmDialog` 確認一筆預檢，搭配既有 `busy`、作業紀錄及 `role="alert"`。後端沿用 `RecentUser`、`require_admin()`、`projects::owned`、`service::backup` 與量測稽核。

專案備份沿用 `web/ds/backups.js` 的按鈕、告示、核對視窗與紀錄列。容量資料不進最近還原成功卡。控制面 `service::backup` 統一管理來源及目的地授權、訂閱、資源與冪等。檔案讀取由 `caloud_core::secret` 負責，Agent 僅使用既有受限工作容器。

目的地已設定且 `can_rotate` 為 false 時顯示現況及限制，收起並移除儲存憑證表單。

### FR-ENV-06 工作階段

`caloud_core::secret` 負責安全讀檔。控制面 `backup::store::sts` 負責三角色來源、範圍、工作階段和續期，`backup::store` 統一處理版本與簽署。沿用 `VolumeBackups.admin` 的表單、核對框、摘要與 alert。


### 活躍鏈跨卷檢查點

FR-ENV-06 使用既有備份歷史及摘要元件呈現檢查點。Runner transfer::backup 負責固定讀取器與沙箱，service::backup::archive 核對串流與回執。

### FR-ENV-26 共用卷交接

共用服務拓撲和卷判斷集中於 `caloud_orchestrator::handoff`，入口排空集中於 `caloud_proxy::RouteTable`。交接使用既有 Agent 通道、環境鎖、Compose 和 HTTP 探測。

### FR-OPS-50 跨站簽署見證

高可用見證沿用 signing_witness.Registry 與 witness_protocol，透過 scripts/witness_ha.py 處理投影、事件與接管，scripts/witness_store.py 只封裝外部儲存。不得在 Runner 引入儲存端權限。

### FR-OPS-51 固定節點驗證

固定 TPM 的驗證與部署沿用 service::deploy::required_runner、service::environments::place_near 及 placement，資料庫的 `pinned_capacity` 統計換版及驗證預留，`placement_capacity` 供排程及備份預檢共用。資料庫統一作最後的峰值檢查。

FR-OPS-51 由 `service::deploy`、`service::environments` 與 `service::slot` 共用放置額度與回執條件。通訊沿用 AgentHub、Agent 與 EnvRunner 的環境鎖、受限 Docker 呼叫及現有盤點週期。

### FR-ENV-06 公開驗章資料

`service::backup::identity` 使用 `caloud_core::secret::read_private_file` 讀取由控制面單獨掛載的公開 JWK，負責建立公開文件與驗證本機簽章。`backups` 僅傳回已建立的資料。`backup::store::sts` 繼續管理角色、工作範圍及換發。無新增管理表單。

### FR-ENV-06 容量提示

沿用專案正式備份卡與 confirmDialog，使用既有跳脫和大小格式。service::backup 根據正式服務掛載辨識容量，caloud_core::agent 共用作業規格和能力字串。
