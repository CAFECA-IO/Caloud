// Info: (20261219 - Luphia) Caloud Design System — 前端共用函式與圖示
// Info: (20261219 - Luphia) 規格：docs/05-components.md §A.4。功能相同的邏輯不得在頁面中重寫。
"use strict";

const UI = (() => {
  const $ = (s, root = document) => root.querySelector(s);
  const $$ = (s, root = document) => Array.from(root.querySelectorAll(s));

  /** Info: (20261219 - Luphia) HTML 轉義：所有插入 innerHTML 的動態值都必須經過 */
  const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));

  /** Info: (20261219 - Luphia) 呼叫後端；非 2xx 時 throw Error(伺服器訊息) */
  async function api(path, opts = {}) {
    let r;
    try {
      r = await fetch(path, { credentials: "same-origin", headers: { "content-type": "application/json" }, ...opts, body: opts.body && JSON.stringify(opts.body) });
    } catch {
      throw new Error("無法連線到伺服器，請檢查網路後再試。");
    }
    // Info: (20261219 - Luphia) ADR 0023：伺服器已換版（回應的 X-Caloud-Build 與載入時不同）
    const build = r.headers.get("x-caloud-build");
    const mine = document.querySelector('meta[name="caloud-build"]')?.content;
    if (build && mine && build !== mine) window.dispatchEvent(new CustomEvent("caloud:stale", { detail: build }));
    if (r.status === 204) return null;
    const ct = r.headers.get("content-type") || "";
    // Info: (20261219 - Luphia) 202 可能沒有本體（例如 App 部署），也可能帶回資源（例如匯入專案、部署專案）
    if (r.status === 202 && !ct.includes("json")) return null;
    const data = ct.includes("json") ? await r.json() : await r.text();
    if (!r.ok) {
      const e = new Error((data && data.error) || (typeof data === "string" && data) || "伺服器錯誤，請稍後再試。");
      e.status = r.status;
      // Info: (20261219 - Luphia) 錯誤回應的其他欄位（例如 FR-ENV-24 的 needs_migration）
      e.data = data && typeof data === "object" ? data : null;
      throw e;
    }
    return data;
  }

  /** Info: (20261219 - Luphia) Unix 秒 → 完整本地時間 */
  const ts = (t) => new Date(t * 1000).toLocaleString("zh-TW", { hour12: false });

  /** Info: (20261219 - Luphia) Unix 秒 → 相對時間（「3 分鐘前」）；完整時間放在 title */
  function relTime(t) {
    const diff = Math.round(Date.now() / 1000 - t);
    const rtf = new Intl.RelativeTimeFormat("zh-TW", { numeric: "auto" });
    const units = [["year", 31536000], ["month", 2592000], ["day", 86400], ["hour", 3600], ["minute", 60]];
    for (const [u, s] of units) if (Math.abs(diff) >= s) return `<time datetime="${new Date(t * 1000).toISOString()}" title="${esc(ts(t))}">${rtf.format(-Math.round(diff / s), u)}</time>`;
    return `<time title="${esc(ts(t))}">剛剛</time>`;
  }

  // Info: (20261219 - Luphia) 狀態文字與色調：docs/04-design-language.md §6.3
  const STATUS = {
    app: { running: ["運作中", "success"], deploying: ["部署中", "warning", true], failed: ["失敗", "danger"], stopped: ["已停止", ""] },
    domain: { true: ["已驗證", "success"], false: ["待驗證", "warning"] },
    route: { live: ["轉發中", "success"], idle: ["App 未運作", "warning"], none: ["未綁定", ""] },
    hosted: { pending: ["待驗證", "warning"], verified: ["已驗證", "success"], failing: ["驗證失效", "warning"], suspended: ["已停止轉發", "danger"], claimed: ["平臺子網域", "accent"] },
    host: { unverified: ["網域未驗證", "warning"], unbound: ["未指向", ""], waiting_dns: ["等待 DNS", "warning"], idle: ["環境未運作", "warning"], live: ["轉發中", "success"] },
    tls: { issued: ["已簽發", "success"], pending: ["申請中", "warning"], failed: ["失敗", "danger"], none: ["未啟用", ""], passthrough: ["TLS 直通", "accent"], platform: ["平臺憑證", "success"] },
    role: { super_admin: ["Super Admin", "accent"], admin: ["Admin", "accent"], member: ["Member", ""], pending: ["待核准", "warning"], disabled: ["已停用", "danger"] },
    project: { analyzing: ["解析中", "warning", true], needs_review: ["待確認", "warning"], confirmed: ["已確認", "success"], error: ["失敗", "danger"] },
    confidence: { high: ["高", "success"], medium: ["中", "warning"], low: ["低", "danger"] },
    deploy: { none: ["尚未部署", ""], deploying: ["部署中", "accent", true], running: ["運作中", "success"], failed: ["失敗", "danger"], paused: ["已暫停", "warning"], resuming: ["恢復中", "accent", true], sleeping: ["休眠中", ""], waking: ["喚醒中", "accent", true] },
    verify: { queued: ["排隊中", ""], running: ["驗證中", "accent", true], passed: ["通過", "success"], failed: ["未通過", "danger"], canceled: ["已取消", ""], error: ["錯誤", "danger"] },
    severity: { blocker: ["Blocker", "danger"], high: ["High", "danger"], medium: ["Medium", "warning"], low: ["Low", ""] },
    node: { active: ["運作中", "success"], draining: ["排空中", "warning"], offline: ["離線", "danger"] },
    ip: { pending: ["尚未檢查", "warning"], ready: ["可用", "success"], unreachable: ["連不到", "danger"] },
    forward: { true: ["監聽中", "success"], false: ["監聽失敗", "danger"], null: ["未知", ""] },
  };
  // Info: (20261219 - Luphia) 狀態圖示的例外（ADR 0029 §5）；其餘依色調
  const STATUS_ICON = {
    app: { stopped: "stop" },
    domain: { false: "clock" },
    route: { idle: "pause" },
    hosted: { pending: "clock", claimed: "globe" },
    host: { unverified: "clock", waiting_dns: "clock", idle: "pause" },
    tls: { issued: "shield", pending: "clock", passthrough: "link", platform: "shield" },
    role: { super_admin: "shield", admin: "shield", member: "user", pending: "clock" },
    deploy: { paused: "pause", sleeping: "moon" },
    verify: { queued: "clock" },
    severity: { low: "info" },
    node: { draining: "pause" },
    ip: { pending: "clock" },
    forward: { null: "clock" },
  };
  const TONE_ICON = { success: "check", danger: "x", warning: "alert", accent: "info", "": "circle" };

  /** Info: (20261219 - Luphia) 只有圖示的標籤：文字在 aria-label 與滑過／聚焦時的浮動 Tooltip（ADR 0029 §5） */
  function tag(iconName, tone, label, { pulse = false } = {}) {
    const cls = ["c-badge", "c-badge--icon", tone && `c-badge--${tone}`, pulse && "c-badge--pulse"].filter(Boolean).join(" ");
    return `<span class="${cls}" role="img" tabindex="0" aria-label="${esc(label)}" data-tip="${esc(label)}">${icon(iconName)}</span>`;
  }

  /** Info: (20261219 - Luphia) 產生 Badge（StatusPill）HTML；kind 為 app／domain／route／hosted／host／tls／role／project／confidence／deploy／node／ip／verify／severity */
  function statusPill(kind, value) {
    const [label, tone = "", pulse] = STATUS[kind][String(value)] || [String(value), ""];
    const name = STATUS_ICON[kind]?.[String(value)] || (pulse ? "loader" : TONE_ICON[tone] || "circle");
    return tag(name, tone, label, { pulse: !!pulse });
  }

  /** Info: (20261219 - Luphia) 頁面層級的浮動 Tooltip：顯示任何帶 data-tip 元素的文字，不會被捲動區域裁掉 */
  function initTips() {
    const tip = document.createElement("div");
    tip.className = "c-tooltip c-tooltip--float";
    tip.setAttribute("role", "tooltip");
    document.body.append(tip);
    const show = (el) => {
      tip.textContent = el.dataset.tip;
      tip.classList.add("is-visible");
      const r = el.getBoundingClientRect(), w = tip.offsetWidth, h = tip.offsetHeight;
      const left = Math.min(Math.max(8, r.left + r.width / 2 - w / 2), window.innerWidth - w - 8);
      const top = r.bottom + 8 + h > window.innerHeight ? r.top - h - 8 : r.bottom + 8;
      tip.style.left = `${left}px`;
      tip.style.top = `${top}px`;
    };
    const hide = () => tip.classList.remove("is-visible");
    for (const [on, off] of [["mouseover", "mouseout"], ["focusin", "focusout"]]) {
      document.addEventListener(on, (e) => { const el = e.target.closest?.("[data-tip]"); if (el) show(el); });
      document.addEventListener(off, (e) => { if (e.target.closest?.("[data-tip]")) hide(); });
    }
    window.addEventListener("scroll", hide, true);
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", initTips); else initTips();

  /** Info: (20261219 - Luphia) 在 InlineMessage 顯示錯誤；err 為 null 時清除 */
  function showMsg(el, err) {
    el.textContent = err ? err.code || err.message || String(err) : "";
  }

  /** Info: (20261219 - Luphia) Toast：成功或失敗的短暫回饋（4 秒） */
  function toast(message, tone = "success") {
    let region = $(".c-toast-region");
    if (!region) {
      region = document.createElement("div");
      region.className = "c-toast-region";
      region.setAttribute("role", "status");
      region.setAttribute("aria-live", "polite");
      document.body.append(region);
    }
    const el = document.createElement("div");
    el.className = `c-toast c-toast--${tone}`;
    el.innerHTML = `${icon(tone === "danger" ? "alert" : "check")}<span>${esc(message)}</span>`;
    region.append(el);
    setTimeout(() => el.remove(), 4000);
  }

  /**
   * Info: (20261219 - Luphia)
   * ConfirmDialog：回傳 Promise<boolean>。不得使用 window.confirm。
   *  html：已轉義的內容（取代 body）；setup(dialog)：綁定事件；wide：較寬的對話框 */
  function confirmDialog({ title, body = "", html, confirmText, tone = "danger", wide = false, setup, typeToConfirm }) {
    const d = document.createElement("dialog");
    d.className = `c-dialog${wide ? " c-dialog--wide" : ""}`;
    const typed = typeToConfirm ? `<label class="c-field"><span class="c-field__label">輸入 <code class="c-code">${esc(typeToConfirm)}</code> 以確認</span><input class="c-input" data-type-confirm autocomplete="off" spellcheck="false"></label>` : "";
    d.innerHTML = `<div class="c-dialog__body"><h2 class="c-dialog__title">${esc(title)}</h2>${html ?? `<p class="u-muted">${esc(body)}</p>`}${typed}</div>
      <div class="c-dialog__actions"><button class="c-btn" data-v="0">取消</button><button class="c-btn c-btn--primary ${tone === "danger" ? "c-btn--danger" : ""}" data-v="1" ${typeToConfirm ? "disabled" : ""}>${esc(confirmText)}</button></div>`;
    document.body.append(d);
    if (typeToConfirm) $("[data-type-confirm]", d).addEventListener("input", (e) => { $("[data-v='1']", d).disabled = e.currentTarget.value.trim() !== typeToConfirm; });
    if (setup) setup(d);
    return new Promise((resolve) => {
      const done = (v) => { d.close(); d.remove(); resolve(v); };
      d.addEventListener("click", (e) => { const v = e.target.closest("[data-v]"); if (v && !v.disabled) done(v.dataset.v === "1"); });
      d.addEventListener("cancel", (e) => { e.preventDefault(); done(false); });
      d.showModal();
      ($("[data-type-confirm]", d) || $("[data-v='0']", d)).focus();
    });
  }

  /** Info: (20261219 - Luphia) Switch：開關型設定（ADR 0024） */
  const switchHtml = ({ id, label, hint = "", checked = false }) =>
    `<label class="c-switch"><span class="c-switch__text"><span>${esc(label)}</span>${hint ? `<span class="u-small u-muted">${esc(hint)}</span>` : ""}</span>` +
    `<input type="checkbox" role="switch" id="${esc(id)}" ${checked ? "checked" : ""}><span class="c-switch__track" aria-hidden="true"></span></label>`;

  /** Info: (20261219 - Luphia) 逐行差異（LCS）的 c-diff HTML；相同的行只保留變動附近 3 行 */
  function diffLines(before, after) {
    const a = String(before ?? "").replace(/\n$/, "").split("\n"), b = String(after ?? "").replace(/\n$/, "").split("\n");
    const n = a.length, m = b.length;
    const L = Array.from({ length: n + 1 }, () => new Int32Array(m + 1));
    for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) L[i][j] = a[i] === b[j] ? L[i + 1][j + 1] + 1 : Math.max(L[i + 1][j], L[i][j + 1]);
    const ops = [];
    let i = 0, j = 0;
    while (i < n || j < m) {
      if (i < n && j < m && a[i] === b[j]) { ops.push([" ", a[i]]); i++; j++; }
      else if (j < m && (i >= n || L[i][j + 1] >= L[i + 1][j])) { ops.push(["+", b[j]]); j++; }
      else { ops.push(["-", a[i]]); i++; }
    }
    const near = ops.map((_, k) => ops.slice(Math.max(0, k - 3), k + 4).some((o) => o[0] !== " "));
    let out = "", gap = false;
    ops.forEach(([op, line], k) => {
      if (op === " " && !near[k]) { if (!gap) out += `<span class="c-diff__line u-muted">…</span>`; gap = true; return; }
      gap = false;
      const cls = op === "+" ? " c-diff__line--add" : op === "-" ? " c-diff__line--del" : "";
      out += `<span class="c-diff__line${cls}">${op === " " ? "  " : op + " "}${esc(line)}</span>`;
    });
    return `<pre class="c-diff" aria-label="修改內容">${out}</pre>`;
  }

  /** Info: (20261219 - Luphia) Drawer：從右側滑出的面板。回傳 { el, body, footer, close } */
  function drawer({ title, subtitle = "", onClose }) {
    const d = document.createElement("dialog");
    d.className = "c-drawer";
    d.setAttribute("aria-label", title);
    d.innerHTML = `<header class="c-drawer__header"><div class="c-drawer__heading">
        <h2 class="c-drawer__title u-truncate">${esc(title)}</h2>${subtitle ? `<div class="u-muted u-small">${subtitle}</div>` : ""}</div>
        <button class="c-btn c-btn--ghost c-btn--icon" data-close aria-label="關閉">${icon("x")}</button></header>
      <div class="c-drawer__body"></div><footer class="c-drawer__footer u-hidden"></footer>`;
    document.body.append(d);
    const close = () => { if (d.open) d.close(); };
    d.addEventListener("close", () => { d.remove(); onClose && onClose(); });
    d.addEventListener("click", (e) => { if (e.target === d || e.target.closest("[data-close]")) close(); });
    d.showModal();
    return { el: d, body: $(".c-drawer__body", d), footer: $(".c-drawer__footer", d), close };
  }

  /** Info: (20261219 - Luphia) 執行期間停用按鈕並顯示「處理中…」 */
  async function busy(button, promise) {
    if (!button) return promise;
    const html = button.innerHTML;
    button.disabled = true;
    button.classList.add("is-loading");
    button.innerHTML = `${icon("loader")}<span>處理中…</span>`;
    try { return await promise; } finally { button.disabled = false; button.classList.remove("is-loading"); button.innerHTML = html; }
  }

  /** Info: (20261219 - Luphia) 複製文字到剪貼簿並以 Toast 回饋 */
  async function copy(text, label = "內容") {
    try { await navigator.clipboard.writeText(text); toast(`已複製${label}`); }
    catch { toast("瀏覽器不允許自動複製，請手動選取。", "danger"); }
  }

  /** Info: (20261219 - Luphia) CopyField HTML */
  const copyField = (value, label) =>
    `<div class="c-copy"><span class="c-copy__value">${esc(value)}</span><button class="c-btn c-btn--ghost c-btn--icon c-btn--sm" data-copy="${esc(value)}" data-copy-label="${esc(label || "")}" aria-label="複製${esc(label || "")}">${icon("copy")}</button></div>`;
  document.addEventListener("click", (e) => { const b = e.target.closest("[data-copy]"); if (b) copy(b.dataset.copy, b.dataset.copyLabel); });

  /** Info: (20261219 - Luphia) EmptyState HTML */
  const empty = ({ iconName = "inbox", title, body = "", action = "" }) =>
    `<div class="c-empty">${icon(iconName)}<div class="c-empty__title">${esc(title)}</div>${body ? `<p>${esc(body)}</p>` : ""}${action}</div>`;

  /** Info: (20261219 - Luphia) 表格載入中的 Skeleton 列 */
  const skeletonRows = (cols, rows = 3) =>
    Array.from({ length: rows }, () => `<tr>${Array.from({ length: cols }, () => `<td><span class="c-skeleton"></span></td>`).join("")}</tr>`).join("");

  // Info: (20261219 - Luphia) 圖示：24×24 線條圖示，stroke 跟隨文字色。新增圖示需同步更新 docs/05 §A.5
  const ICONS = {
    home: '<path d="M3 11l9-7 9 7"/><path d="M5 10v10h14V10"/>',
    branch: '<circle cx="6" cy="5" r="2"/><circle cx="6" cy="19" r="2"/><circle cx="18" cy="7" r="2"/><path d="M6 7v10"/><path d="M18 9c0 4-6 4-12 8"/>',
    box: '<path d="M21 8l-9-5-9 5 9 5 9-5z"/><path d="M3 8v8l9 5 9-5V8"/><path d="M12 13v8"/>',
    lock: '<rect x="5" y="10.5" width="14" height="10" rx="2"/><path d="M8 10.5V7.5a4 4 0 018 0v3"/>',
    globe: '<circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3c3 3.5 3 14.5 0 18M12 3c-3 3.5-3 14.5 0 18"/>',
    users: '<circle cx="9" cy="8" r="3.5"/><path d="M2.5 20c.8-3.5 3.4-5.5 6.5-5.5s5.7 2 6.5 5.5"/><path d="M16 4.5a3.5 3.5 0 010 7M18 14.8c1.8.7 3 2.5 3.5 5.2"/>',
    plus: '<path d="M12 5v14M5 12h14"/>',
    search: '<circle cx="11" cy="11" r="7"/><path d="M20 20l-4-4"/>',
    download: '<path d="M12 4v11"/><path d="M7 10.5l5 5 5-5"/><path d="M5 20h14"/>',
    copy: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V5a1 1 0 00-1-1H5a1 1 0 00-1 1v10a1 1 0 001 1h3"/>',
    check: '<path d="M5 12.5l4.5 4.5L19 7.5"/>',
    x: '<path d="M6 6l12 12M18 6L6 18"/>',
    play: '<path d="M7 5l12 7-12 7V5z"/>',
    stop: '<rect x="6" y="6" width="12" height="12" rx="1.5"/>',
    refresh: '<path d="M20 11a8 8 0 10-2.3 5.7"/><path d="M20 4v7h-7"/>',
    trash: '<path d="M4 7h16M10 11v6M14 11v6"/><path d="M6 7l1 13h10l1-13M9 7V4h6v3"/>',
    logout: '<path d="M15 4h4v16h-4"/><path d="M10 8l-4 4 4 4M6 12h10"/>',
    alert: '<path d="M12 3l9.5 17h-19L12 3z"/><path d="M12 10v4M12 17.5v.5"/>',
    info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 7.5v.5"/>',
    inbox: '<path d="M3 13l3-8h12l3 8v6H3v-6z"/><path d="M3 13h5l1 2h6l1-2h5"/>',
    link: '<path d="M10 14a4 4 0 005.7 0l3-3a4 4 0 00-5.7-5.7l-1 1"/><path d="M14 10a4 4 0 00-5.7 0l-3 3a4 4 0 005.7 5.7l1-1"/>',
    upload: '<path d="M12 16V4M7 9l5-5 5 5"/><path d="M4 16v4h16v-4"/>',
    loader: '<path d="M12 3a9 9 0 109 9"/>',
    sun: '<circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M2 12h2M20 12h2M5 5l1.5 1.5M17.5 17.5L19 19M5 19l1.5-1.5M17.5 6.5L19 5"/>',
    moon: '<path d="M20 14.5A8 8 0 019.5 4a8 8 0 1010.5 10.5z"/>',
    key: '<circle cx="8" cy="15" r="4"/><path d="M11 12l9-9M17 6l3 3M15 8l2 2"/>',
    shield: '<path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6l8-3z"/>',
    verify: '<path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6l8-3z"/><path d="M8.5 12l2.5 2.5 4.5-5"/>',
    clock: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
    circle: '<circle cx="12" cy="12" r="7"/>',
    user: '<circle cx="12" cy="8" r="3.5"/><path d="M5 20c.9-3.6 3.7-5.5 7-5.5s6.1 1.9 7 5.5"/>',
    cpu: '<rect x="6" y="6" width="12" height="12" rx="1.5"/><rect x="9.5" y="9.5" width="5" height="5"/><path d="M9 3v3M15 3v3M9 18v3M15 18v3M3 9h3M3 15h3M18 9h3M18 15h3"/>',
    tag: '<path d="M3 12V4h8l10 10-8 8L3 12z"/><circle cx="7.5" cy="7.5" r="1.25"/>',
    pause: '<rect x="7" y="5" width="3.5" height="14" rx="1"/><rect x="13.5" y="5" width="3.5" height="14" rx="1"/>',
    bolt: '<path d="M13 3L5 14h6l-1 7 8-11h-6l1-7z"/>',
  };
  /** Info: (20261219 - Luphia) 圖示 SVG 字串；裝飾用時 aria-hidden */
  const icon = (name) => `<svg class="c-icon" viewBox="0 0 24 24" aria-hidden="true">${ICONS[name] || ""}</svg>`;

  /** Info: (20261219 - Luphia) 主題（淺色／深色／跟隨系統），記在本機 */
  function initTheme() {
    let t = null;
    try { t = localStorage.getItem("caloud.theme"); } catch {}
    if (t === "light" || t === "dark") document.documentElement.dataset.theme = t;
  }
  function toggleTheme() {
    const root = document.documentElement;
    const isDark = root.dataset.theme ? root.dataset.theme === "dark" : matchMedia("(prefers-color-scheme: dark)").matches;
    root.dataset.theme = isDark ? "light" : "dark";
    try { localStorage.setItem("caloud.theme", root.dataset.theme); } catch {}
  }


  return { $, $$, esc, api, ts, relTime, statusPill, tag, showMsg, toast, confirmDialog, switchHtml, diffLines, drawer, busy, copy, copyField, empty, skeletonRows, icon, initTheme, toggleTheme };
})();
