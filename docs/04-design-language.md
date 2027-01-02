# 04 設計語言（Design System）

> 版本 0.3 · 狀態：Accepted（正式風格：企業儀表板，見 [ADR 0007](adr/0007-ui-style-proposals.md)） · 相關：[05 通用元件](05-components.md)、[01 需求 FR-UI / NFR-A11Y](01-requirements.md)

Caloud 是給維運者用的工具。設計目標是**專業、清楚、好上手**：狀態一眼可辨，下一步永遠明確，危險操作明顯但不嚇人。

實作位置：`web/ds/`（[ADR 0006](adr/0006-design-system-files.md)）。元件總覽頁：`/styleguide`。

## 1. 設計原則

| 原則 | 說明 | 實務 |
| --- | --- | --- |
| 摘要先於細節 | 使用者最在意「有沒有正常運作、有什麼要處理」 | 首頁為總覽：Stat 卡＋「需要處理」清單；列表頁上方為篩選，細節放 Drawer |
| 狀態雙重編碼 | 顏色之外一定有文字與形狀 | 狀態一律用 Badge（色點＋文字），不只靠顏色 |
| 告訴下一步 | 每個錯誤、空畫面、未完成狀態都說明怎麼做 | 錯誤訊息＝發生什麼＋如何處理；EmptyState 附主要操作；多步驟流程用 Stepper |
| 不離開脈絡 | 檢視與編輯單一資源時保留列表 | 詳細與編輯使用 Drawer；破壞性確認用 ConfirmDialog |
| 即時回饋 | 每個操作都有可見結果 | 按鈕載入狀態（`busy`）、成功 Toast、失敗就地顯示 |
| 專案管理（FR-UI-17） | 首屏優先顯示正式環境、發布與異常。發布頁以單一階段時間軸搭配即時 log，概況保留摘要。預估附樣本或未知原因，過期保留最後資料並撤除健康判定。 | 原型採既有 Token，示意資料與正式環境分離。 |
| 建置進度（FR-CI-09） | 發布頁保留紀錄與閱讀位置，另列本次服務與最新建置事件。 | 重用既有語意色與字級。 |
| 服務健康（FR-UI-18） | 共用時間軸、文字與符號區隔正常、降級、中斷及資料缺口。正式健康與發布結果分開，示意資料常駐標示。健康方格懸停或聚焦時標示服務列、時段欄及時區，點選保留明細。功能列固定於頂端，分開標示待辦數、調整建議與最新發布狀態，窄版縮短名稱。階段選取以側標、底色與圖示表示，執行結果獨立顯示。 | 審核稿沿用 Caloud 語意色、字型、間距及焦點。 |
| 專案維運（FR-UI-19） | 方格提示箭頭的局部位置為 `--arrow`。延續審核稿的五項導覽、資料角標、選取側標與方格互動，使用圖案區分缺樣和中斷。即時資料更新保留閱讀位置及表單。 | 從屬功能保留既有路徑。 |
| Log Viewer（FR-UI-20） | 展開為原生對話框，Esc 收合。以既有字級 Token 支援 12、13、14、16、20、24 px。手機工具列可換行。 | 同一行為閱讀基準，跟隨最新時維持置底。 |
| 參數工作台（FR-UI-21） | 分開呈現配置和使用率，記憶體以 GiB 或精確 MiB 表示。優先列出異常及容量壓力，進階設定收合。 | 切換服務保留草稿。輪詢不打斷鍵盤輸入。 |
| 專案管理（ADR 0056） | 桌面並排、窄螢幕堆疊，健康和發布獨立呈現。 | 危險操作置於設定並沿用二次確認，保留舊路徑。 |
| 一致 | 同樣的事長得一樣 | 只用本文件的 Token 與 [05](05-components.md) 的元件 |
| 可及 | 每個人都能操作 | 對比 ≥ AA、鍵盤可達、焦點可見、尊重減少動態偏好 |

## 2. Token 架構

三層，元件只能引用 Token，不可寫死色碼或尺寸。`scripts/check-docs.sh` 會檢查 `web/` 用到的每個 `--token` 都列在本文件。

```
基礎 Token（tokens.css）                  間距、字級、動態、圖層、版面寬度
        │
語意 Token（theme.css）                  色彩、字體、圓角、控制項高度、陰影
        │  依淺／深色切換（跟隨系統，或 data-theme 強制）
元件（components.css）                   只引用上面兩層
```

允許寫死的值：`0`、`1px`／`2px` 線寬、圖示與頭像等固定元件尺寸（16／24／28／48px）、百分比、`fr`、`ch`。

### 2.1 基礎 Token（tokens.css）

| Token | 值 | 用途 |
| --- | --- | --- |
| `--space-0` … `--space-16` | `0`、`4px`、`8px`、`12px`、`16px`、`20px`、`24px`、`32px`、`40px`、`48px`、`64px` | 間距（4px 基準）：`--space-1` `--space-2` `--space-3` `--space-4` `--space-5` `--space-6` `--space-8` `--space-10` `--space-12` |
| `--text-xs` / `--text-sm` / `--text-md` / `--text-lg` / `--text-xl` / `--text-2xl` / `--text-3xl` | 12 / 13 / 14 / 16 / 20 / 24 / 30 px | 標籤／說明／內文／區塊標題／Drawer 標題／頁面標題／Stat 數字 |
| `--leading` / `--leading-tight` | `1.5` / `1.25` | 內文／標題行高 |
| `--weight-regular` / `--weight-medium` / `--weight-semibold` | 400 / 500 / 600 | 只用這三種字重 |
| `--duration-fast` / `--duration` / `--duration-slow` | 100 / 160 / 240 ms | 動態；減少動態偏好時為 0 |
| `--ease` | `cubic-bezier(0.2, 0, 0, 1)` | 所有轉場 |
| `--z-sticky` / `--z-overlay` / `--z-drawer` / `--z-toast` | 10 / 40 / 50 / 60 | 圖層 |
| `--sidebar-width` / `--content-width` / `--drawer-width` | 232 / 1200 / 560 px | 版面 |
| `--breakpoint-md` | `768px` | 唯一斷點（僅供參照） |
| `--border` / `--border-strong` | `1px solid` 一般／強調邊框色 | 組合 Token |
| `--focus-ring` | `2px solid var(--color-focus)` | `:focus-visible` |

### 2.2 語意 Token：色彩

定義於 `web/ds/theme.css`，淺色、深色兩組都必須定義下列全部 Token（`check-docs.sh` 檢查）。

| Token | 淺色 | 深色 |
| --- | --- | --- |
| `--color-bg` | `#f6f7f9` | `#0b0f17` |
| `--color-surface` | `#ffffff` | `#111722` |
| `--color-surface-raised` | `#ffffff` | `#18202d` |
| `--color-surface-sunken` | `#f1f3f6` | `#0d121b` |
| `--color-surface-hover` | `#f1f3f6` | `#18202d` |
| `--color-text` | `#111827` | `#e6e9ef` |
| `--color-text-muted` | `#4b5563` | `#a3acb9` |
| `--color-text-subtle` | `#5f6774` | `#8c95a3` |
| `--color-border` | `#e4e7ec` | `#222b38` |
| `--color-border-strong` | `#cfd4dc` | `#334052` |
| `--color-accent` | `#1d4ed8` | `#6ea2ff` |
| `--color-accent-hover` | `#1e40af` | `#93bbff` |
| `--color-accent-subtle` | `#eef3ff` | `#14223d` |
| `--color-on-accent` | `#ffffff` | `#08101f` |
| `--color-success` | `#15803d` | `#4ade80` |
| `--color-success-subtle` | `#ecfdf3` | `#0f2a1b` |
| `--color-warning` | `#a15c07` | `#fbbf24` |
| `--color-warning-subtle` | `#fef6e7` | `#2b2210` |
| `--color-danger` | `#b42318` | `#f87171` |
| `--color-danger-subtle` | `#fef3f2` | `#2d1515` |
| `--color-focus` | `#2563eb` | `#6ea2ff` |
| `--color-sidebar-bg` | `#0f172a` | `#070b12` |
| `--color-sidebar-text` | `#a8b3c4` | `#9aa4b2` |
| `--color-sidebar-text-active` | `#ffffff` | `#f8fafc` |
| `--color-sidebar-active-bg` | `#1e293b` | `#162030` |
| `--color-sidebar-border` | `#1e293b` | `#161d29` |
| `--color-overlay` | `rgb(15 23 42 / 0.45)` | `rgb(0 0 0 / 0.6)` |
| `--color-admin` | `#6d28d9` | `#c4b5fd` |
| `--color-admin-subtle` | `#f6f2ff` | `#1a1530` |
| `--color-admin-border` | `#ddd1fb` | `#3a2e63` |
| `--color-sidebar-admin-bg` | `rgb(139 92 246 / 0.16)` | `rgb(139 92 246 / 0.14)` |
| `--color-sidebar-admin-text` | `#c4b5fd` | `#c4b5fd` |
| `--color-term-bg` | `#0d121b` | `#0d121b` |
| `--color-term-text` | `#e6e9ef` | `#e6e9ef` |
| `--color-term-muted` | `#8c95a3` | `#8c95a3` |
| `--color-term-accent` | `#93bbff` | `#93bbff` |
| `--color-term-error` | `#f87171` | `#f87171` |
| `--color-term-error-bg` | `rgb(248 113 113 / 0.09)` | `rgb(248 113 113 / 0.09)` |
| `--color-term-warning` | `#fbbf24` | `#fbbf24` |
| `--color-term-restart` | `#fdba74` | `#fdba74` |
| `--color-term-svc-1` | `#6ea2ff` | `#6ea2ff` |
| `--color-term-svc-2` | `#c4a5ff` | `#c4a5ff` |
| `--color-term-svc-3` | `#fdba74` | `#fdba74` |
| `--color-term-svc-4` | `#4ade80` | `#4ade80` |
| `--color-term-svc-5` | `#f9a8d4` | `#f9a8d4` |
| `--color-term-svc-6` | `#67e8f9` | `#67e8f9` |

| Token | 用途 |
| --- | --- |
| `--color-bg` | 頁面背景 |
| `--color-surface` | 卡片、表格、輸入框 |
| `--color-surface-raised` | Drawer、Dialog、Toast |
| `--color-surface-sunken` | 表頭、程式碼、log、Segmented 底 |
| `--color-surface-hover` | 列 hover、次要按鈕 hover |
| `--color-text` / `--color-text-muted` / `--color-text-subtle` | 主要／次要／提示文字（皆 ≥ 4.5:1） |
| `--color-border` / `--color-border-strong` | 分隔線／輸入框與按鈕邊框 |
| `--color-accent` / `--color-accent-hover` / `--color-accent-subtle` | 連結、選取、主要按鈕；淡底用於資訊 Banner、選取 Badge |
| `--color-on-accent` | 主要按鈕上的文字 |
| `--color-success` / `--color-warning` / `--color-danger`（含 `-subtle`） | 狀態色與其淡底；只用於狀態與破壞性操作 |
| `--color-focus` | 焦點環 |
| `--color-sidebar-bg` / `--color-sidebar-text` / `--color-sidebar-text-active` / `--color-sidebar-active-bg` / `--color-sidebar-border` | 深色側欄 |
| `--color-overlay` | Drawer／Dialog 背後遮罩 |
| `--color-admin` / `--color-admin-subtle` / `--color-admin-border` | Admin 區域（§3.1）：圖示與文字、淡紫底、邊線；只用於 Admin 專屬功能 |
| `--color-sidebar-admin-bg` / `--color-sidebar-admin-text` | 側欄「系統管理」群組的底色與標題文字（側欄兩種主題都是深色） |
| `--color-term-bg` / `--color-term-text` / `--color-term-muted` / `--color-term-accent` | 容器 log 檢視器（LogView）的深色內容區：底色、內容、時間與欄位名稱、連結與欄位值（兩種主題都是深色，對比與終端機一致） |
| `--color-term-error` / `--color-term-error-bg` / `--color-term-warning` / `--color-term-restart` | log 的 ERROR 文字與整行淡紅底、WARN 與搜尋標示、容器重啟分隔線 |
| `--color-term-svc-1`～`--color-term-svc-6` | 合併檢視時各容器的名稱顏色（依容器順序輪用；明度不同，不只靠色相區分） |

### 2.3 語意 Token：字體、形狀、陰影

| Token | 值 | 用途 |
| --- | --- | --- |
| `--font-ui` | `system-ui, -apple-system, "Segoe UI", "Noto Sans TC", "PingFang TC", sans-serif` | 介面文字 |
| `--font-display` | `var(--font-ui)` | 標題與數字 |
| `--font-mono` | `ui-monospace, "SF Mono", Menlo, Consolas, monospace` | 程式碼、ID、log |
| `--radius-control` | `6px` | 按鈕、輸入框 |
| `--radius-card` | `8px` | 卡片、表格、Banner |
| `--radius-overlay` | `10px` | Drawer、Dialog |
| `--control-height` | `32px` | 按鈕、輸入框、側欄項目高度 |
| `--brand-mark` | `linear-gradient(135deg, #2563eb, #1d4ed8)` | 品牌標誌與頭像底色 |
| `--shadow-card` | 淺 `0 1px 2px rgb(16 24 40 / 0.06)`；深 `none` | 卡片 |
| `--shadow-overlay` | 淺 `0 16px 40px rgb(16 24 40 / 0.18)`；深 `0 16px 40px rgb(0 0 0 / 0.5)` | 浮層 |
| `--meter` / `--meter-used` | 0%–100%（由 JS 依資料設定，不寫在 HTML） | Meter 的已配置量與實際用量長度（[05](05-components.md) Meter）；已配置量為強調色的淡色層、實際用量為實色，≥ 90% 改用 warning 色 |

### 2.4 對比驗證

所有文字色（text、muted、subtle、accent、success、warning、danger、admin）對 `bg`、`surface`、`surface-raised`、`surface-hover` 的對比皆 ≥ 4.5:1；狀態色與 admin 對自己的 `-subtle` 底、`on-accent` 對 `accent` 與 `accent-hover`、側欄文字（含 `sidebar-admin-text`）對側欄底亦同（NFR-A11Y-01）。調整色值後須重新驗證。

## 3. 版面

- **AppShell**：左側深色側欄（品牌、導覽、帳戶、主題、登出）＋右側內容。寬度 < 768px 時側欄改為頂部列，導覽可水平捲動。
- **Page**：最大寬 `--content-width`、置中；結構為 PageHeader（標題＋說明＋主要操作）→ 摘要 → 列表。
- **Drawer**：右側滑出，寬 `--drawer-width`，手機為全寬；Header（標題＋狀態）／Body（可捲動）／Footer（操作，破壞性在左、主要在右）。
- 頁面不得橫向捲動；表格在 `c-table-wrap` 內捲動。寬度 ≤ 640px 時，欄位多或含長文字的表格加 `c-table--stack`，每列改為一張卡片、欄名放在值的左側（[05](05-components.md) Table）。
- 間距用 `gap`，不靠元素外距。
- **主從版面**（MasterDetail）：資源多、每筆細節也多的管理頁（Runner 節點）左側為摘要列表、右側為選取項目的詳情；需要處理的項目排在最前並以一行文字說明原因；寬度不足時詳情移到列表下方。
- **節點精簡清單**（Runner 節點，2026-12-16 採用設計稿方案 B）：跟著淺／深主題（深色主題即設計稿的樣子）；每列一行節點名稱（等寬字）與一行狀態，右側 CPU／記憶體／GPU 三欄為大字百分比＋10 格量表，≥ 90% 以 `--color-warning` 顯示；左側 4px 色條標示需要處理（警告／危險）或選取中（強調色）；底部圖例說明格子顏色。

### 3.1 Admin 區域

Admin 專屬功能以「整區換底色」與一般功能區隔（FR-UI-16，[ADR 0033](adr/0033-system-services.md) §2）。紫色只用於 Admin 區域，不表示狀態。

| 位置 | 樣式 |
| --- | --- |
| 側欄 | 一般項目在上；Admin 以上看到 `c-sidebar__group--admin`：淡紫底區塊，標題 `c-sidebar__group-title` 為盾牌圖示＋「系統管理」，內含系統服務、網域、使用者、Runner 節點、HTTPS 憑證、GitHub App |
| 系統管理頁 | `#page` 加 `c-page--admin`：整頁淡紫底；頁首標題旁 `UI.tag("shield", "admin", "Admin 專用")` |
| 共用頁面的 Admin 控制項 | 放在 `c-admin-zone`（淡紫底、紫色邊線），標題 `c-admin-zone__title` 為盾牌圖示＋說明；工具列按鈕用 `c-toolbar__btn--admin` |
| Admin 檢視他人的專案 | 頁首下方 `c-admin-zone` 提示「你以 Admin 身分檢視 <擁有者> 的專案」；專案列表中他人的專案加 Admin 色調的擁有者標籤 |

Member 看不到任何 Admin 區域。Admin 區域內的卡片、表格維持一般樣式，只有外層換底色。

## 4. 正式風格：企業儀表板

依 [ADR 0007](adr/0007-ui-style-proposals.md) 採用「企業儀表板」：

| 面向 | 規格 |
| --- | --- |
| 色彩 | 藍灰中性色＋藍色強調（`#1d4ed8`）；深藍側欄區隔導覽與內容；狀態色只用於狀態 |
| 字體 | 系統無襯線字；程式碼、ID、log 用等寬字 |
| 形狀 | 6px 控制項、8px 卡片、10px 浮層圓角；細陰影，深色模式不用陰影 |
| 密度 | 高：控制項 32px、表格儲存格 12／16px 內距 |
| 理由 | Caloud 的主要工作是在表格中掃讀狀態並處理例外，中性配色讓狀態色最突出，也最不易過時 |

另外兩個提案（開發者終端、CAFECA 品牌）已移除；其規格保留在 ADR 0007 供日後參考。風格調整一律修改 `theme.css` 的語意 Token 並更新本文件，不在元件中寫死值。

### 4.1 品牌標誌

2026-12-25 採用 B 方案「雲中之鯨」（FR-UI-04）。雲形外輪廓內以負空間呈現大翅鯨的兩片尾鰭，彎曲尾柄向左下開口，露出背景。圖形為單一閉合路徑，保留原有 Caloud 字標外框。

| 原始檔（docs/images/brand） | 使用方式 |
| --- | --- |
| `caloud-mark.svg` | 100 單位方形畫布。登入、OAuth、MCP 及 48px 以上圖示。 |
| `caloud-stacked-light.svg`、`caloud-stacked-dark.svg` | B 方案上下排列版，沿用同一組字標外框。 |
| `caloud-logo-light.svg`、`caloud-logo-dark.svg` | 固定淺底、深底橫式標誌。字樣分別用 #141C2F、#FFFFFF，不依賴外部字型。 |
| `caloud-favicon-32.svg`、`caloud-favicon-16.svg` | 24–48px 版與 16px 光學調整版。小尺寸加寬尾柄、加深尾鰭缺口並放大雲朵。 |
| `build.sh` | 同步橫式圖形、獨立網站、手冊、Edge 和設計稿，產出主控台與 MCP 資產。 |

- 透明背景，淺底使用鈷藍 `#1454D9`、深底使用亮藍 `#80AFFF`。向量檔依所在背景的色彩模式切換。點陣圖與不支援媒體查詢的環境使用雙背景可見的 `#3776E8`。固定深色側欄使用深底版本，分頁圖示配合瀏覽器色彩模式。官網以內嵌 SVG 為主，部署時同步提供根目錄 favicon.ico。
- 內嵌圖形可用各頁主題的藍色強調色。橫式標誌高度至少 24px，周圍留白至少為圖形高度的 1/4。不可拉伸、旋轉、加陰影或填滿尾鰭留白。

## 5. 狀態與回饋

| 情境 | 呈現 |
| --- | --- |
| 首次載入 | 表格顯示 Skeleton 列；Stat 卡顯示 Skeleton |
| 按鈕處理中 | `busy()`：停用、旋轉圖示、「處理中…」 |
| 成功 | Toast（4 秒，右下）；列表同步更新（FR-UI-05） |
| 可預期錯誤（4xx） | 表單內：欄位下方 `c-field__error`＋`aria-invalid`；列表操作：錯誤 Toast |
| 非預期錯誤（5xx／網路） | 「伺服器錯誤，請稍後再試。」／「無法連線到伺服器，請檢查網路後再試。」 |
| 驗證報告 | 僅初次載入顯示 Skeleton，輪詢期間保留可讀內容。平台問題和應用程式問題以文字區分，錯誤保留分行。 |
| 即時紀錄 | LogView 保留閱讀位置與鍵盤焦點。以文字區別跟隨最新、閱讀中、已暫停與同步失敗，不用閃爍或動畫提示新行。 |
| 背景作業 | Badge「部署中」帶脈動色點；每 3 秒輪詢（FR-UI-02） |
| 破壞性操作 | ConfirmDialog，說明後果，確認鈕為 danger（FR-UI-03） |
| 空列表 | EmptyState：圖示＋標題＋說明＋主要操作；篩選無結果時提示調整條件 |
| 需處理事項 | 總覽「需要處理」Banner 清單，每項附前往按鈕（FR-UI-09） |

## 6. 文案

### 6.1 語氣

- 繁體中文、平實、簡短；稱使用者為「你」。
- 不用驚嘆號、不用表情符號、不用「親愛的」「抱歉」等客套。
- 中文與英文、數字之間加半形空格：「上傳 docker compose 檔」「最近 500 行」。
- 中文語境用全形標點（，。：；「」），程式碼、指令、欄位名稱用 `等寬字`。
- 頁面說明一句話講清楚「這頁做什麼、下一步是什麼」。

### 6.2 標準用語

| 使用 | 不使用 |
| --- | --- |
| 登入／登出 | 登錄、簽入 |
| 網域 | 域名、網址（指主機名稱時） |
| 部署、重新部署 | 發佈、上線 |
| 容器 | 貨櫃 |
| 停止 | 暫停、關閉 |
| 刪除 | 移除（指資料時） |
| 綁定、轉發 | 連結、對應 |
| 驗證 | 認證、校驗 |
| 帳戶 | 帳號（指 CAFECA 身分時） |
| 核准 | 審批、通過 |

### 6.3 狀態文字

由 `UI.statusPill(kind, value)` 產生，不可手寫；其他分類標籤用 `UI.tag(icon, tone, label)`。標籤只顯示圖示（[ADR 0029](adr/0029-project-overview-toolbar.md) §5），下表文字為 `aria-label` 與滑過時的 Tooltip。圖示依色調：success → `check`、danger → `x`、warning → `alert`、accent（脈動）→ `loader`（旋轉）、accent → `info`、neutral → `circle`。以下例外：

- 等待類（verify queued、domain false、tls pending、role pending、hosted pending、host unverified／waiting_dns、ip pending）→ `clock`；
- 暫停類（deploy paused、route idle、host idle、node draining）→ `pause`；deploy sleeping → `moon`；app stopped → `stop`；
- role super_admin／admin → `shield`、member → `user`；tls issued／platform → `shield`、passthrough → `link`；hosted claimed → `globe`；
- severity low → `info`。

| kind | 值 → 顯示（色調） |
| --- | --- |
| `app` | running → 運作中（success）· deploying → 部署中（warning，脈動）· failed → 失敗（danger）· stopped → 已停止（neutral） |
| `domain` | true → 已驗證（success）· false → 待驗證（warning） |
| `route` | live → 轉發中（success）· idle → App 未運作（warning）· none → 未綁定（neutral） |
| `hosted` | 托管網域（ADR 0038）：pending → 待驗證（warning）· verified → 已驗證（success）· failing → 驗證失效（warning）· suspended → 已停止轉發（danger）· claimed → 平臺子網域（accent，申請的平臺子網域，ADR 0043） |
| `host` | 用戶主機名稱：unverified → 網域未驗證（warning）· unbound → 未指向（neutral）· waiting_dns → 等待 DNS（warning）· idle → 環境未運作（warning）· live → 轉發中（success） |
| `tls` | issued → 已簽發 · pending → 申請中 · failed → 失敗 · none → 未啟用 · passthrough → TLS 直通（accent）· platform → 平臺憑證（success，由網域池的萬用字元憑證涵蓋，ADR 0043） |
| `role` | super_admin → Super Admin · admin → Admin（accent）· member → Member · pending → 待核准（warning）· disabled → 已停用（danger） |
| `project` | analyzing → 解析中（warning，脈動）· needs_review → 待確認（warning）· confirmed → 已確認（success）· error → 失敗（danger） |
| `confidence` | high → 高（success）· medium → 中（warning）· low → 低（danger） |
| `deploy` | none → 尚未部署（neutral）· deploying → 部署中（accent，脈動）· running → 運作中（success）· failed → 失敗（danger）· paused → 已暫停（warning）· resuming → 恢復中（accent，脈動）· sleeping → 休眠中（neutral，staging 閒置，ADR 0032）· waking → 喚醒中（accent，脈動） |
| `verify` | queued → 排隊中（neutral）· running → 驗證中（accent，脈動）· passed → 通過（success）· failed → 未通過（danger）· canceled → 已取消（neutral）· error → 錯誤（danger） |
| `severity` | blocker → Blocker（danger）· high → High（danger）· medium → Medium（warning）· low → Low（neutral） |
| `node` | active → 運作中（success）· draining → 排空中（warning）· offline → 離線（danger） |
| `ip` | 固定 IP（ADR 0037）：pending → 尚未檢查（warning）· ready → 可用（success）· unreachable → 連不到（danger） |
| `forward` | 專屬 IP 的 TCP port 轉發（ADR 0041）：true → 監聽中（success）· false → 監聽失敗（danger）· null → 未知，轉接容器沒有回報（neutral） |

### 6.4 按鈕文字

動詞開頭、2–6 字：「新增 App」「建立並部署」「重新部署」「停止」「刪除 App」「驗證」「套用」「儲存並重新部署」「以 CAFECA 登入」。確認對話框的確認鈕重述動作與對象（「刪除 App」而非「確定」）。

### 6.5 錯誤訊息

格式：**發生了什麼＋怎麼處理**。

- ✅「service `web`：不允許使用 `ports`，請移除此設定。」
- ❌「錯誤：policy violation」

## 7. 無障礙檢查表

- [ ] 所有輸入元件有 `<label>`、`c-field__label` 或 `aria-label`
- [ ] 可互動元素是 `<button>`／`<a>`／表單元件；可點擊的表格列有 `tabindex="0"` 並支援 Enter
- [ ] 只有圖示的按鈕有 `aria-label` 與 `title`
- [ ] `:focus-visible` 顯示 `--focus-ring`
- [ ] 狀態不只靠顏色：Badge 以圖示形狀＋色調區分，並有 `aria-label` 與滑過、聚焦時的文字
- [ ] 錯誤訊息 `role="alert"`；Toast 區域 `aria-live="polite"`
- [ ] 目前頁面的導覽項目有 `aria-current="page"`；篩選按鈕有 `aria-pressed`；分頁有 `role="tab"` 與 `aria-selected`
- [ ] Drawer 與 Dialog 使用原生 `<dialog>`，Esc 可關閉，開啟時焦點移入

發布時間軸的區域色彩變數 `--step` 依階段使用文字次色、成功、強調、危險或警告語意色。

### FR-CI-10 首次部署與驗證

首次部署按鈕明示是否先驗證。略過專案測試時標明範圍。

### FR-CI-11 首次發布

略過與部分通過明確標出，失敗後提供僅驗證，首次部署前明示持久性。

## 備份及還原驗證（FR-ENV-06）

專案設定以「建立備份並驗證還原」為主操作。顯示備份擷取時間、最近還原結果及未涵蓋項目。上傳完成仍顯示驗證進行中。失敗保留上次通過的時間，給出可行的下一步。具權限的管理員另可設定目的地。密鑰欄用密碼輸入，不自動回填。

FR-ENV-06　最近檔案備份與現行部署的版本及配置無法核對時，明示「歷史復原點」。分開呈現最近資料時間、重驗時間與未受驗證的後續寫入。以最近副本的邏輯大小作為用量參考，不承諾價格或費率。節點詳情並列 Agent 版本、卷還原能力與背景交接能力。

### 備份預檢（FR-ENV-06）

平台管理員的單次預檢在專案備份區顯示一個主要動作。核對視窗先列專案、環境、部署編號及版本，說明只統計容量、不會使用異地儲存。完整指紋可斷行，取消時回到原按鈕。

預檢與傳出資料分開操作，在結果旁顯示檢查範圍及容量單位。物件數、封存與讀回量明示為估計上限，不能標成實際帳單或正式核准。窄螢幕指紋可換行，狀態以文字區分，按鈕維持鍵盤焦點與可見的停用原因。

### FR-ENV-06 短期身分

使用短期角色時列出已鎖定的端點、區域、桶與角色設定摘要，不提供輸入長期憑證的欄位。首次設定視窗明示會消耗一次測試額度。失敗時說明下一步，不揭露權杖或服務商錯誤原文。


### 活躍鏈跨卷檢查點

FR-ENV-06 只在隔離還原成功時顯示「雙節點一致」與高度。共同區塊和正式復原驗收分列，長雜湊可換行。


FR-ENV-06、FR-ENV-26 節點詳情沿用定義清單，分別列出「活躍鏈共同檢查點」與「單一寫入者交接」的支援情形。最近一筆通過的復原點若含檢查點，在說明中列明核對的鏈資料及未涵蓋的應用啟動、外部金鑰與正式接管。一般封存仍須註明未核對鏈上狀態。

### 大容量預檢（FR-ENV-06）

在每筆量測旁保留原計量與傳輸預估。以文字說明所需容量、目前政策、節點資源與仍需的準備，不靠顏色傳達限制。歷史數字不代表當前部署。確認傳出資料前列出實際上限。
