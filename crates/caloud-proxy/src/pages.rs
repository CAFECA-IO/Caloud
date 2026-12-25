//! Info: (20261219 - Luphia) Edge 給訪客看的狀態頁：服務暫停（503，ADR 0026）、服務異常（502）、找不到服務（404，FR-DOM-07）與服務遷移中（503，FR-OPS-24）。
//!
//! Info: (20261219 - Luphia) 整頁自含（內嵌 CSS 與 SVG、系統字體），不載入任何外部資源；深淺色跟隨 `prefers-color-scheme`。
//! Info: (20261219 - Luphia) 不含專案或擁有者的資訊，只顯示訪客自己帶來的 Host（經 HTML 跳脫）與伺服器時間。
//! Info: (20261219 - Luphia) 設計稿：Caloud 服務暫停畫面（Design 畫布，2026-12-11；遷移中 2026-12-13）。
use caloud_core::model::MoveProgress;
use std::time::{SystemTime, UNIX_EPOCH};

/// Info: (20261219 - Luphia) 頁面種類
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// Info: (20261219 - Luphia) 專案暫停中（503）
    Paused,
    /// Info: (20261219 - Luphia) Edge 連不到 App（502）
    BadGateway,
    /// Info: (20261219 - Luphia) 網域沒有綁定運作中的服務，或專屬 IP 不服務此網域（404）
    NotFound,
    /// Info: (20261219 - Luphia) 遷移或自動搬移中（503）；有進度時顯示進度條與剩餘時間（FR-OPS-24）
    Migrating(Option<MoveProgress>),
}

/// Info: (20261219 - Luphia) 訪客是瀏覽器（Accept 含 text/html）才回 HTML；API 與 curl 維持純文字
pub fn wants_html(accept: Option<&str>) -> bool {
    accept.is_some_and(|a| a.split(',').any(|t| t.trim().starts_with("text/html")))
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().take(253) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Info: (20261219 - Luphia) `YYYY-MM-DD HH:MM UTC`（Howard Hinnant 的 civil_from_days）
fn utc_now() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    fmt_utc(secs)
}

fn fmt_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", rem / 3600, rem % 3600 / 60)
}

/// Info: (20261219 - Luphia) 遷移中的進度卡片，或沒有估計時間時的一行說明
fn progress_html(p: Option<MoveProgress>, now: i64) -> String {
    let refresh = r##"<span class="retry"><svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><path d="M13.5 8A5.5 5.5 0 1 1 11.9 4.1M12 1.5v3h-3" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>每 15 秒自動檢查一次</span>"##;
    let Some(p) = p else {
        return format!(r##"<span class="retry"><i aria-hidden="true"></i>通常在幾分鐘內完成</span>{refresh}"##);
    };
    let percent = p.percent.min(100);
    let left = (p.eta_at - now).max(0);
    let eta = if left < 60 {
        "即將完成".to_string()
    } else {
        format!("預計約 {} 分鐘", (left + 59) / 60)
    };
    const STEPS: [&str; 3] = ["停止舊主機", "同步資料", "在新主機啟動"];
    let stage = usize::from(p.stage.min(2));
    let steps: String = STEPS
        .iter()
        .enumerate()
        .map(|(i, s)| match i.cmp(&stage) {
            std::cmp::Ordering::Less => format!(r##"<li class="done">✓ {s}</li>"##),
            std::cmp::Ordering::Equal => format!(r##"<li class="now" aria-current="step">● {s}</li>"##),
            std::cmp::Ordering::Greater => format!("<li>○ {s}</li>"),
        })
        .collect();
    format!(
        r##"<div class="prog"><div class="prog-head"><strong>{}</strong><span>{eta}</span></div><div class="bar" role="progressbar" aria-label="遷移進度" aria-valuemin="0" aria-valuemax="100" aria-valuenow="{percent}"><i style="width:{percent}%"></i></div><ol class="steps">{steps}</ol></div>{refresh}"##,
        ["正在停止舊主機", "正在同步資料", "正在新主機啟動"][stage]
    )
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

const REFRESH_BUTTON: &str = r##"<a class="btn" href=""><svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path d="M13.5 8A5.5 5.5 0 1 1 11.9 4.1M12 1.5v3h-3" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>%BUTTON%</a>"##;

/// Info: (20261219 - Luphia) 組出整頁 HTML
pub fn render(page: Page, host: &str) -> String {
    if let Page::Migrating(p) = page {
        return TEMPLATE
            .replace("%HEAD%", r##"<meta http-equiv="refresh" content="15">"##)
            .replace("%TITLE%", "服務正在搬到新的主機")
            .replace("%TONE%", "move")
            .replace("%BADGE_ICON%", ICON_MOVE)
            .replace("%BADGE%", "服務遷移中 · 503")
            .replace("%LEDE%", "資料會完整保留。搬完後服務會自動恢復，這個頁面也會自己重新整理。")
            .replace(
                "%EN%",
                "This site is moving to a new server. Your data is safe, and the site will be back automatically.",
            )
            .replace("%ACTIONS%", &progress_html(p, now_secs()))
            .replace("%META%", &format!("503 Service Unavailable · {} · {}", escape(host), utc_now()))
            .replace("%OWNER%", "網站擁有者：遷移由平臺管理員進行，進度可在 Caloud 主控台的專案頁查看。")
            .replace("%ART%", ART_MIGRATING);
    }
    let (title, tone, badge, badge_icon, lede, en, button, extra, meta, owner, art, head) = match page {
        Page::Paused => (
            "這個服務暫停中",
            "warn",
            "暫停中 · 503",
            ICON_PAUSE,
            "網站擁有者暫時停用了這個服務。恢復之後就能照常使用，請稍後再回來看看。",
            "This service has been paused by its owner. Please check back later.",
            "重新整理",
            "",
            format!("{} · {}", escape(host), utc_now()),
            "網站擁有者：到 Caloud 主控台的專案頁按「恢復」，服務會在數秒內重新上線。",
            ART_PAUSED,
            "",
        ),
        Page::BadGateway => (
            "服務暫時無法回應",
            "danger",
            "服務異常 · 502",
            ICON_ALERT,
            "這個網站的應用程式沒有回應，可能正在重新啟動或發生錯誤。通常幾分鐘內就會恢復。",
            "The application behind this site isn’t responding. It usually recovers within a few minutes.",
            "立即重試",
            r##"<span class="retry"><i aria-hidden="true"></i>30 秒後自動重試</span>"##,
            format!("502 Bad Gateway · {} · {}", escape(host), utc_now()),
            "網站擁有者：到 Caloud 主控台查看服務狀態與記錄。",
            ART_ERROR,
            r##"<meta http-equiv="refresh" content="30">"##,
        ),
        Page::Migrating(_) => unreachable!("handled above"),
        Page::NotFound => (
            "找不到這個服務",
            "info",
            "找不到服務 · 404",
            ICON_SEARCH,
            "這個網址目前沒有對應的服務。可能是網址打錯了，或服務已經移除。",
            "There’s no service at this address. Check the URL — the service may have been removed.",
            "重新整理",
            r##"<a class="more" href="https://caloud.tw">認識 Caloud</a>"##,
            format!("404 Not Found · {} · {}", escape(host), utc_now()),
            "網站擁有者：確認網域已在 Caloud 指到運作中的服務；剛設定的網域可能要幾分鐘才生效。",
            ART_NOT_FOUND,
            "",
        ),
    };
    TEMPLATE
        .replace("%HEAD%", head)
        .replace("%TITLE%", title)
        .replace("%TONE%", tone)
        .replace("%BADGE_ICON%", badge_icon)
        .replace("%BADGE%", badge)
        .replace("%LEDE%", lede)
        .replace("%EN%", en)
        .replace("%ACTIONS%", &format!("{}{extra}", REFRESH_BUTTON.replace("%BUTTON%", button)))
        .replace("%META%", &meta)
        .replace("%OWNER%", owner)
        .replace("%ART%", art)
}

const ICON_PAUSE: &str = r##"<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><rect x="3" y="2" width="3.5" height="12" rx="1.5" fill="currentColor"/><rect x="9.5" y="2" width="3.5" height="12" rx="1.5" fill="currentColor"/></svg>"##;
const ICON_SEARCH: &str = r##"<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><circle cx="7" cy="7" r="4.5" fill="none" stroke="currentColor" stroke-width="1.8"/><path d="M10.5 10.5l3.5 3.5" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/></svg>"##;
const ICON_MOVE: &str = r##"<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><path d="M2 6h10l-3-3M14 10H4l3 3" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##;
const ICON_ALERT: &str = r##"<svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true"><path d="M8 1.5 15 14H1z" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"/><path d="M8 6v3.5" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/><circle cx="8" cy="11.8" r="1" fill="currentColor"/></svg>"##;

const ART_PAUSED: &str = concat!(
    r##"<svg class="art" viewBox="0 0 400 300" role="img" aria-label="雲端服務暫停的插圖：雲朵中間是暫停符號，下方伺服器的指示燈轉為琥珀色"><defs><linearGradient id="cloud" gradientUnits="userSpaceOnUse" x1="136" y1="48" x2="282" y2="150"><stop offset="0" stop-color="#3b82f6"/><stop offset="1" stop-color="#1e40af"/></linearGradient><radialGradient id="glow"><stop offset="0" class="g0"/><stop offset="1" class="g1"/></radialGradient></defs>"##,
    r##"<circle cx="200" cy="140" r="140" fill="url(#glow)"/><ellipse class="orbit" cx="200" cy="146" rx="172" ry="106"/><ellipse class="shadow" cx="200" cy="270" rx="118" ry="9"/><path class="ln" d="M176 150v18M224 150v18"/><rect class="slab" x="118" y="168" width="164" height="42" rx="10"/><rect class="slab" x="118" y="216" width="164" height="42" rx="10"/><path class="ln" d="M136 183h40M136 195h26M136 231h40M136 243h26"/><circle class="led" cx="248" cy="189" r="5"/><circle class="off" cx="264" cy="189" r="5"/><circle class="led" cx="248" cy="237" r="5"/><circle class="off" cx="264" cy="237" r="5"/>"##,
    r##"<g fill="url(#cloud)"><circle cx="166" cy="116" r="30"/><circle cx="208" cy="92" r="44"/><circle cx="252" cy="116" r="30"/><rect x="136" y="110" width="146" height="40" rx="20"/></g><rect x="193" y="88" width="11" height="38" rx="5.5" fill="#fff"/><rect x="214" y="88" width="11" height="38" rx="5.5" fill="#fff"/>"##,
    r##"<circle class="badge" cx="304" cy="66" r="22"/><circle class="mark" cx="304" cy="66" r="10"/><path class="mark" d="M304 60v6l4 3"/><path class="spark" d="M84 96h14M91 89v14M318 196h12M324 190v12"/><circle class="dot" cx="102" cy="206" r="3.5"/><circle class="dot" cx="96" cy="150" r="2.5"/></svg>"##
);

const ART_ERROR: &str = concat!(
    r##"<svg class="art" viewBox="0 0 400 300" role="img" aria-label="服務異常的插圖：灰色雲朵出現裂痕，伺服器指示燈轉紅，電源線脫落並冒出火花"><defs><linearGradient id="cloud" gradientUnits="userSpaceOnUse" x1="136" y1="48" x2="282" y2="150"><stop offset="0" class="c0"/><stop offset="1" class="c1"/></linearGradient><radialGradient id="glow"><stop offset="0" class="g0"/><stop offset="1" class="g1"/></radialGradient></defs>"##,
    r##"<circle cx="200" cy="140" r="140" fill="url(#glow)"/><ellipse class="orbit" cx="200" cy="146" rx="172" ry="106"/><ellipse class="shadow" cx="200" cy="270" rx="118" ry="9"/><path class="ln" d="M176 150v18M224 150v18"/><rect class="slab" x="118" y="168" width="164" height="42" rx="10"/><rect class="slab" x="118" y="216" width="164" height="42" rx="10"/><path class="ln" d="M136 183h40M136 195h26M136 231h40M136 243h26"/><circle class="led" cx="248" cy="189" r="5"/><circle class="off" cx="264" cy="189" r="5"/><circle class="led" cx="248" cy="237" r="5"/><circle class="off" cx="264" cy="237" r="5"/>"##,
    r##"<path class="ln" d="M282 237c22 0 18 26 42 26" fill="none"/><rect class="plug" x="322" y="255" width="16" height="16" rx="3"/><path class="ln3" d="M338 259h6M338 267h6"/><rect class="slab" x="364" y="252" width="10" height="22" rx="3"/><path class="zap" d="M352 248l-3-7M355 263h6M352 278l-3 7"/>"##,
    r##"<g fill="url(#cloud)"><circle cx="166" cy="116" r="30"/><circle cx="208" cy="92" r="44"/><circle cx="252" cy="116" r="30"/><rect x="136" y="110" width="146" height="40" rx="20"/></g><path class="crack" d="M216 54l-14 36h18l-16 40"/>"##,
    r##"<circle class="badge" cx="304" cy="66" r="22"/><path class="mark" d="M304 56v13"/><circle class="markf" cx="304" cy="76" r="2"/><path class="spark" d="M84 96h14M91 89v14"/><circle class="dot" cx="102" cy="206" r="3.5"/><circle class="dot" cx="96" cy="150" r="2.5"/></svg>"##
);

const ART_MIGRATING: &str = concat!(
    r##"<svg class="art" viewBox="0 0 400 300" role="img" aria-label="服務遷移中的插圖：雲朵帶著資料包裹，沿著虛線從左邊的伺服器移到右邊的新伺服器"><defs><linearGradient id="cloud" gradientUnits="userSpaceOnUse" x1="150" y1="40" x2="250" y2="130"><stop offset="0" stop-color="#3b82f6"/><stop offset="1" stop-color="#1e40af"/></linearGradient><radialGradient id="glow"><stop offset="0" class="g0"/><stop offset="1" class="g1"/></radialGradient></defs>"##,
    r##"<circle cx="200" cy="140" r="140" fill="url(#glow)"/><ellipse class="orbit" cx="200" cy="146" rx="172" ry="106"/><ellipse class="shadow" cx="96" cy="270" rx="66" ry="7"/><ellipse class="shadow" cx="304" cy="270" rx="66" ry="7"/>"##,
    r##"<rect class="slab" x="44" y="176" width="104" height="38" rx="9"/><rect class="slab" x="44" y="220" width="104" height="38" rx="9"/><path class="ln" d="M58 190h30M58 201h18M58 234h30M58 245h18"/><circle class="off" cx="132" cy="195" r="4.5"/><circle class="off" cx="132" cy="239" r="4.5"/>"##,
    r##"<rect class="slab-new" x="252" y="176" width="104" height="38" rx="9"/><rect class="slab-new" x="252" y="220" width="104" height="38" rx="9"/><path class="ln" d="M266 190h30M266 201h18M266 234h30M266 245h18"/><circle class="led" cx="340" cy="195" r="4.5"/><circle class="led" cx="340" cy="239" r="4.5"/>"##,
    r##"<path class="arc" d="M96 168C110 70 290 70 304 168"/><path class="arrow" d="M294 156l10 13 7-15"/><rect class="parcel" x="118" y="112" width="18" height="18" rx="4" transform="rotate(-18 127 121)"/><rect class="parcel" x="258" y="98" width="14" height="14" rx="3.5" opacity=".7" transform="rotate(14 265 105)"/>"##,
    r##"<g fill="url(#cloud)"><circle cx="176" cy="88" r="22"/><circle cx="206" cy="70" r="32"/><circle cx="236" cy="88" r="22"/><rect x="154" y="84" width="104" height="30" rx="15"/></g><rect class="parcel" x="190" y="100" width="32" height="26" rx="5" stroke-width="2.5"/><path class="parcel-l" d="M190 109h32M206 100v9" stroke-width="2.5"/>"##,
    r##"<path class="spark" d="M84 104h12M90 98v12"/><circle class="dot" cx="330" cy="70" r="3"/><circle class="dot" cx="352" cy="120" r="2.5"/></svg>"##
);

const ART_NOT_FOUND: &str = concat!(
    r##"<svg class="art" viewBox="0 0 400 300" role="img" aria-label="找不到服務的插圖：雲朵中間是問號，下方伺服器只剩虛線輪廓，旁邊有放大鏡"><defs><linearGradient id="cloud" gradientUnits="userSpaceOnUse" x1="136" y1="48" x2="282" y2="150"><stop offset="0" stop-color="#3b82f6"/><stop offset="1" stop-color="#1e40af"/></linearGradient><radialGradient id="glow"><stop offset="0" class="g0"/><stop offset="1" class="g1"/></radialGradient></defs>"##,
    r##"<circle cx="200" cy="140" r="140" fill="url(#glow)"/><ellipse class="orbit" cx="200" cy="146" rx="172" ry="106"/><ellipse class="shadow" cx="200" cy="270" rx="118" ry="9"/><path class="ln dash2" d="M176 150v18M224 150v18"/><rect class="ghost" x="118" y="168" width="164" height="42" rx="10"/><rect class="ghost" x="118" y="216" width="164" height="42" rx="10"/>"##,
    r##"<g fill="url(#cloud)"><circle cx="166" cy="116" r="30"/><circle cx="208" cy="92" r="44"/><circle cx="252" cy="116" r="30"/><rect x="136" y="110" width="146" height="40" rx="20"/></g><path d="M198 88a12 12 0 1 1 18 10c-5 3-7 5-7 11" fill="none" stroke="#fff" stroke-width="7" stroke-linecap="round" stroke-linejoin="round"/><circle cx="209" cy="125" r="4.5" fill="#fff"/>"##,
    r##"<circle class="badge" cx="300" cy="200" r="22"/><path class="handle" d="M316 216l18 18"/><path class="spark" d="M84 96h14M91 89v14M318 70h12M324 64v12"/><circle class="dot" cx="102" cy="206" r="3.5"/><circle class="dot" cx="96" cy="150" r="2.5"/></svg>"##
);

const TEMPLATE: &str = r##"<!doctype html>
<html lang="zh-Hant"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex">%HEAD%<title>%TITLE%</title><link rel="icon" type="image/svg+xml" sizes="any" href="data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxNiAxNiIgd2lkdGg9IjE2IiBoZWlnaHQ9IjE2IiByb2xlPSJpbWciIGFyaWEtbGFiZWw9IkNhbG91ZCI+CiAgPHN0eWxlPkBtZWRpYSAocHJlZmVycy1jb2xvci1zY2hlbWU6bGlnaHQpe3BhdGh7ZmlsbDojMTQ1NGQ5fX1AbWVkaWEgKHByZWZlcnMtY29sb3Itc2NoZW1lOmRhcmspe3BhdGh7ZmlsbDojODBhZmZmfX08L3N0eWxlPgogIDxwYXRoIGZpbGw9IiMzNzc2ZTgiIGQ9Ik0zIDE0SDIuN0MwIDE0IC0xIDEwLjUgMSA5Qy41IDcgMS45IDUgNCA1QzUuMSAxIDEwLjkgMSAxMiA1QzE0LjEgNSAxNS41IDcgMTUgOUMxNyAxMC41IDE2IDE0IDEzLjMgMTRIOEM5LjEgMTEuNCA4LjYgMTEuMyAxMC4yIDEwLjZDMTIuMSA5LjggMTMuMyA4LjkgMTMgNkMxMS41IDcuNyA5LjYgNiA4IDguNkM2LjQgNiA0LjUgNy43IDMgNkMyLjcgOC43IDQgOS45IDYgMTAuNkM3LjkgMTEuMyA0LjQgMTIuNyAzIDE0WiIvPgo8L3N2Zz4K">
<style>
:root{--bg:#f6f7f9;--text:#111827;--muted:#4b5563;--subtle:#5f6774;--border:#d9dee6;--surface:#fff;--accent:#1d4ed8;--on-accent:#fff;--line:#b8c4da;--shadow:rgba(16,24,40,.08);
--warn:#a15c07;--warn-bg:#fef6e7;--warn-led:#f59e0b;--warn-glow:#e6edff;--danger:#b42318;--danger-bg:#fef3f2;--danger-led:#ef4444;--danger-glow:#fdecea;--spark:#f59e0b;--cloud0:#94a3b8;--cloud1:#64748b;--line-err:#c3cad6;--info-bg:#eef3ff;--ghost:#c9d0db;--ok-led:#16a34a;--track:#e4e7ec;color-scheme:light dark}
@media (prefers-color-scheme:dark){:root{--bg:#0b0f17;--text:#e8ecf2;--muted:#a3adbd;--subtle:#8a95a7;--border:#2a3443;--surface:#18202d;--accent:#7aa2ff;--on-accent:#0b0f17;--line:#2c3a55;--shadow:rgba(0,0,0,.45);
--warn:#f5b04a;--warn-bg:#2a2112;--warn-led:#f5a524;--warn-glow:#14203a;--danger:#ff8a80;--danger-bg:#2c1517;--danger-led:#f05252;--danger-glow:#2a1518;--spark:#f5a524;--cloud0:#64748b;--cloud1:#334155;--line-err:#2c3a55;--info-bg:#16213a;--ghost:#36425a;--ok-led:#4ade80;--track:#2a3443}}
.warn{--tone:var(--warn);--tone-bg:var(--warn-bg);--tone-led:var(--warn-led);--glow:var(--warn-glow);--deco:var(--accent)}
.info{--tone:var(--accent);--tone-bg:var(--info-bg);--tone-led:var(--accent);--glow:var(--warn-glow);--deco:var(--accent)}
.move{--tone:var(--accent);--tone-bg:var(--info-bg);--tone-led:var(--ok-led);--glow:var(--warn-glow);--deco:var(--accent)}
.danger{--tone:var(--danger);--tone-bg:var(--danger-bg);--tone-led:var(--danger-led);--glow:var(--danger-glow);--deco:var(--line-err)}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--text);font-family:system-ui,-apple-system,"Segoe UI","Noto Sans TC","PingFang TC",sans-serif}
.page{min-height:100vh;display:flex;flex-direction:column;align-items:center;padding:clamp(24px,5vw,48px) clamp(20px,5vw,48px) 24px}
main{flex:1;width:100%;max-width:560px;display:flex;flex-direction:column;align-items:center;justify-content:center;text-align:center;gap:24px}
.art{width:min(320px,86%);height:auto;display:block}
.g0{stop-color:var(--glow)}.g1{stop-color:var(--glow);stop-opacity:0}.c0{stop-color:var(--cloud0)}.c1{stop-color:var(--cloud1)}
.orbit{fill:none;stroke:var(--line);stroke-width:1.5;stroke-dasharray:1 9;stroke-linecap:round}.shadow{fill:var(--shadow)}
.ln{stroke:var(--border);stroke-width:4;stroke-linecap:round}.ln3{stroke:var(--border);stroke-width:3;stroke-linecap:round}.plug{fill:var(--border)}
.slab{fill:var(--surface);stroke:var(--border);stroke-width:2}.led{fill:var(--tone-led)}.off{fill:var(--border)}
.badge{fill:var(--tone-bg);stroke:var(--tone-led);stroke-width:2}.mark{fill:none;stroke:var(--tone);stroke-width:2.5;stroke-linecap:round;stroke-linejoin:round}.markf{fill:var(--tone)}
.crack{fill:none;stroke:var(--bg);stroke-width:6;stroke-linecap:round;stroke-linejoin:round}.ghost{fill:none;stroke:var(--ghost);stroke-width:2.5;stroke-dasharray:8 7}.dash2{stroke-dasharray:2 6;stroke:var(--ghost)}.info .badge{stroke-width:2.5;stroke:var(--tone)}.handle{stroke:var(--tone);stroke-width:6;stroke-linecap:round}
.zap{stroke:var(--spark);stroke-width:2.5;stroke-linecap:round}
.spark{stroke:var(--deco);stroke-width:2.5;stroke-linecap:round;opacity:.55}.dot{fill:var(--deco);opacity:.4}
.copy{display:flex;flex-direction:column;align-items:center;gap:12px}
.pill{display:inline-flex;align-items:center;gap:8px;padding:4px 12px;border-radius:999px;background:var(--tone-bg);color:var(--tone);font-size:13px;font-weight:600;letter-spacing:.02em}
h1{margin:0;font-size:clamp(26px,4vw,34px);line-height:1.25;font-weight:600;letter-spacing:-.01em}
.lede{margin:0;font-size:16px;line-height:1.6;color:var(--muted);max-width:440px}.en{margin:0;font-size:14px;line-height:1.5;color:var(--subtle)}
.actions{display:flex;flex-direction:column;align-items:center;gap:10px}
.btn{display:inline-flex;align-items:center;justify-content:center;gap:8px;min-height:44px;padding:0 22px;border-radius:8px;background:var(--accent);color:var(--on-accent);font-size:15px;font-weight:600;text-decoration:none}
.btn:focus-visible,.foot a:focus-visible{outline:2px solid var(--accent);outline-offset:3px}
.retry{display:inline-flex;align-items:center;gap:8px;font-size:13px;color:var(--subtle)}.retry i{width:6px;height:6px;border-radius:50%;background:var(--accent)}
.more{display:inline-flex;align-items:center;min-height:44px;font-size:14px;color:var(--accent);text-decoration:none}.more:focus-visible{outline:2px solid var(--accent);outline-offset:3px}
.info-row{display:flex;flex-direction:column;align-items:center;gap:8px;padding-top:20px;border-top:1px solid var(--border);width:100%}
.meta{margin:0;font-family:ui-monospace,"SF Mono",Menlo,Consolas,monospace;font-size:12px;color:var(--subtle);overflow-wrap:anywhere}.owner{margin:0;font-size:13px;line-height:1.5;color:var(--subtle)}
.slab-new{fill:var(--surface);stroke:var(--accent);stroke-width:2}.arc{fill:none;stroke:var(--accent);stroke-width:2.5;stroke-dasharray:2 8;stroke-linecap:round}.arrow{fill:none;stroke:var(--accent);stroke-width:2.5;stroke-linecap:round;stroke-linejoin:round}.parcel{fill:var(--surface);stroke:var(--accent);stroke-width:2}.parcel-l{stroke:var(--accent);stroke-width:2}
.prog{width:100%;max-width:420px;padding:16px 18px;border-radius:12px;background:var(--surface);border:1px solid var(--border);display:flex;flex-direction:column;gap:10px;text-align:left}
.prog-head{display:flex;justify-content:space-between;align-items:baseline;gap:12px;font-size:14px}.prog-head span{color:var(--muted);font-variant-numeric:tabular-nums}
.bar{height:8px;border-radius:4px;background:var(--track);overflow:hidden}.bar i{display:block;height:8px;border-radius:4px;background:var(--accent)}
.steps{margin:0;padding:0;list-style:none;display:flex;justify-content:space-between;gap:8px;font-size:13px;color:var(--subtle)}.steps .done{color:var(--text)}.steps .now{color:var(--accent);font-weight:600}
.foot{padding-top:24px}.foot a{display:inline-flex;align-items:center;gap:8px;color:var(--subtle);font-size:12px;text-decoration:none}
</style></head>
<body><div class="page %TONE%"><main>
%ART%
<div class="copy"><span class="pill">%BADGE_ICON%%BADGE%</span><h1>%TITLE%</h1><p class="lede">%LEDE%</p><p class="en" lang="en">%EN%</p></div>
<div class="actions">%ACTIONS%</div>
<div class="info-row"><p class="meta">%META%</p><p class="owner">%OWNER%</p></div>
</main>
<footer class="foot"><a href="https://caloud.tw"><svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path fill="var(--accent)" d="M3 14H2.7C0 14 -1 10.5 1 9C.5 7 1.9 5 4 5C5.1 1 10.9 1 12 5C14.1 5 15.5 7 15 9C17 10.5 16 14 13.3 14H8C9.1 11.4 8.6 11.3 10.2 10.6C12.1 9.8 13.3 8.9 13 6C11.5 7.7 9.6 6 8 8.6C6.4 6 4.5 7.7 3 6C2.7 8.7 4 9.9 6 10.6C7.9 11.3 4.4 12.7 3 14Z"/></svg>由 Caloud 托管</a></footer>
</div></body></html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    // Info: (20261219 - Luphia) FR-ENV-17、FR-DOM-07：只有瀏覽器拿到 HTML
    #[test]
    fn html_only_for_browsers() {
        assert!(wants_html(Some("text/html,application/xhtml+xml,*/*;q=0.8")));
        assert!(!wants_html(Some("*/*")));
        assert!(!wants_html(Some("application/json")));
        assert!(!wants_html(None));
    }

    // Info: (20261219 - Luphia) FR-ENV-17、FR-DOM-07：Host 來自訪客，必須跳脫；不留未替換的欄位
    #[test]
    fn escapes_host_and_fills_every_slot() {
        let prog = Some(MoveProgress {
            stage: 1,
            percent: 62,
            eta_at: now_secs() + 230,
        });
        for page in [
            Page::Paused,
            Page::BadGateway,
            Page::NotFound,
            Page::Migrating(None),
            Page::Migrating(prog),
        ] {
            let html = render(page, "<script>x</script>.caloud.tw");
            assert!(!html.contains("<script>x"), "{page:?}");
            assert!(html.contains("&lt;script&gt;x&lt;/script&gt;.caloud.tw"));
            for slot in [
                "%HEAD%",
                "%TITLE%",
                "%TONE%",
                "%BADGE",
                "%LEDE%",
                "%EN%",
                "%BUTTON%",
                "%ACTIONS%",
                "%META%",
                "%OWNER%",
                "%ART%",
            ] {
                assert!(!html.contains(slot), "{page:?} 沒有替換 {slot}");
            }
            assert!(!html.contains("http://") && !html.contains("src="), "不得載入外部資源");
        }
        assert!(render(Page::NotFound, "a.tw").contains("找不到這個服務"));
        assert!(!render(Page::NotFound, "a.tw").contains("refresh"), "404 不自動重新整理");
        assert!(render(Page::Paused, "a.tw").contains("這個服務暫停中"));
        let err = render(Page::BadGateway, "a.tw");
        assert!(err.contains("服務暫時無法回應") && err.contains("http-equiv=\"refresh\" content=\"30\""));
    }

    // Info: (20261219 - Luphia) FR-OPS-24：遷移中頁——有進度時顯示步驟、進度與剩餘分鐘；沒有估計時間時只有一行說明；15 秒自動重新整理
    #[test]
    fn migrating_page_shows_progress_when_known() {
        let p = MoveProgress {
            stage: 1,
            percent: 62,
            eta_at: 1_000 + 230,
        };
        let card = progress_html(Some(p), 1_000);
        assert!(
            card.contains("正在同步資料") && card.contains("預計約 4 分鐘") && card.contains("width:62%"),
            "{card}"
        );
        assert!(card.contains(r#"<li class="done">✓ 停止舊主機</li>"#) && card.contains("<li>○ 在新主機啟動</li>"));
        assert!(progress_html(Some(MoveProgress { eta_at: 1_010, ..p }), 1_000).contains("即將完成"));
        assert!(progress_html(
            Some(MoveProgress {
                percent: 250,
                stage: 9,
                ..p
            }),
            1_000
        )
        .contains("width:100%"));
        let none = progress_html(None, 1_000);
        assert!(none.contains("通常在幾分鐘內完成") && !none.contains("progressbar"));
        let html = render(Page::Migrating(None), "a.tw");
        assert!(html.contains("服務正在搬到新的主機") && html.contains("content=\"15\"") && !html.contains("class=\"btn\""));
    }

    #[test]
    fn formats_utc() {
        assert_eq!(fmt_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(fmt_utc(1_796_978_000), "2026-12-11 08:33 UTC");
    }
}
