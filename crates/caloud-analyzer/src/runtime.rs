//! Info: (20261219 - Luphia) 執行環境需求（M5-08，[ADR 0014](../../docs/adr/0014-analyzer-crate.md) 增補）：
//!
//! Info: (20261219 - Luphia) - FR-AN-07 持久化目錄：程式碼寫入工作目錄下的路徑、`*_DIR`／`*_PATH` 變數預設值、SQLite、保留的空目錄
//! Info: (20261219 - Luphia) - FR-AN-08 系統套件與原生模組：依依賴決定範本要加裝的 apt 套件、編譯工具或框架指令
//! Info: (20261219 - Luphia) - FR-AN-09 建置時變數：`NEXT_PUBLIC_*`、`VITE_*` 等，以及值是否隨環境不同
//!
//! Info: (20261219 - Luphia) 程式碼只掃一次（[`CodeScan`]），環境變數與持久化共用，避免重複消耗讀檔額度。
use crate::fs::{line_of, RepoFs};
use crate::{Confidence, Ctx, Evidence, Finding};
use std::collections::BTreeMap;

// Info: (20261219 - Luphia) ───────────────────────── 程式碼掃描 ─────────────────────────

/// Info: (20261219 - Luphia) 一次掃描的結果
#[derive(Default)]
pub(crate) struct CodeScan {
    /// Info: (20261219 - Luphia) 環境變數名稱 → 依據（最多 3 筆）
    pub env: BTreeMap<String, Vec<Evidence>>,
    /// Info: (20261219 - Luphia) 程式中至少有一處沒有預設值的變數（其餘出現在程式中的為選填，FR-AN-12）
    pub required: std::collections::BTreeSet<String>,
    /// Info: (20261219 - Luphia) 程式中有讀取的變數（只出現在 `.env` 範例檔的不算）
    pub in_code: std::collections::BTreeSet<String>,
    /// Info: (20261219 - Luphia) 寫入工作目錄下路徑的訊號
    pub writes: Vec<Signal>,
    /// Info: (20261219 - Luphia) 程式中以 localhost／127.0.0.1 連線的位址（FR-AN-11）
    pub loopback: Vec<Loopback>,
}

/// Info: (20261219 - Luphia) `http://127.0.0.1:5001` 這類連到自己主機的位址
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Loopback {
    /// Info: (20261219 - Luphia) 原始字面量
    pub url: String,
    pub port: u16,
    pub evidence: Evidence,
    /// Info: (20261219 - Luphia) 位址是這個環境變數的預設值（可由變數設定）；None 表示寫死
    pub var: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Signal {
    /// Info: (20261219 - Luphia) 程式中的路徑字面量（未正規化）
    pub path: String,
    pub evidence: Evidence,
    pub confidence: Confidence,
    /// Info: (20261219 - Luphia) 例：`寫入`、`SQLite`、`UPLOAD_DIR 預設值`
    pub why: String,
    /// Info: (20261219 - Luphia) 只知道是工作目錄下的路徑、不確定會寫入：目錄已有內容時略過，且允許 `.` 開頭的目錄（FR-AN-07 補強）
    pub weak: bool,
}

/// Info: (20261219 - Luphia) 連到本機的主機名稱
const LOOPBACK_HOSTS: &[&str] = &["localhost", "127.0.0.1", "0.0.0.0"];

/// Info: (20261219 - Luphia) 解析 `scheme://localhost:5001/path` 或 `localhost:5001`；回傳 port
pub(crate) fn loopback_port(lit: &str) -> Option<u16> {
    let rest = match lit.split_once("://") {
        Some((scheme, r)) if !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || c == '+') => r,
        Some(_) => return None,
        None => lit,
    };
    // Info: (20261219 - Luphia) 帳密（`postgres://u:p@localhost:5432`）
    let rest = rest.rsplit_once('@').map(|(_, h)| h).unwrap_or(rest);
    let hostport = rest.split(['/', '?', '#']).next()?;
    let (host, port) = hostport.rsplit_once(':')?;
    if !LOOPBACK_HOSTS.contains(&host) {
        return None;
    }
    port.parse().ok().filter(|p| *p > 0)
}

/// Info: (20261219 - Luphia) 一行中 `path.join(process.cwd(), 'x')` 這類工作目錄下的路徑
fn cwd_paths(l: &str) -> Vec<String> {
    const JOINS: &[&str] = &["path.join(", "path.resolve(", "os.path.join(", "filepath.Join("];
    let mut out = Vec::new();
    for j in JOINS {
        let mut rest = l;
        while let Some(i) = rest.find(j) {
            let call = &rest[i..];
            rest = &rest[i + j.len()..];
            let args = &call[j.len()..];
            // Info: (20261219 - Luphia) 找到這個呼叫的結尾
            let mut depth = 1i32;
            let mut end = None;
            let mut quote: Option<char> = None;
            for (k, c) in args.char_indices() {
                match (quote, c) {
                    (Some(q), c) if c == q => quote = None,
                    (Some(_), _) => {}
                    (None, '\'' | '"' | '`') => quote = Some(c),
                    (None, '(') => depth += 1,
                    (None, ')') => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(k);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(end) = end else { continue };
            let full = format!("{}{})", &call[..j.len()], &args[..end]);
            let full = full.strip_prefix("os.").unwrap_or(&full);
            let full = full.replace("filepath.Join(", "path.join(").replace("os.Getwd()", "os.getcwd()");
            if let Some(p) = arg_path(&full).filter(|p| full.contains("cwd()") && !out.contains(p)) {
                out.push(p);
            }
        }
    }
    out
}

const ENV_PATTERNS: &[&str] = &[
    "process.env.",
    "process.env[",
    "import.meta.env.",
    "env::var(",
    "env::var_os(",
    "os.environ[",
    "os.environ.get(",
    "os.getenv(",
    "os.Getenv(",
    "os.LookupEnv(",
];

/// Info: (20261219 - Luphia) 寫入檔案或建立目錄的呼叫（第一個字串字面量為路徑）
const WRITE_CALLS: &[&str] = &[
    "writeFile",
    "appendFile",
    "createWriteStream",
    "mkdir",
    "ensureDir",
    "outputFile",
    "dest:",
    "destination:",
    "uploadDir",
    "makedirs(",
    "MEDIA_ROOT",
    "UPLOAD_FOLDER",
    "os.WriteFile(",
    "os.Create(",
    "os.MkdirAll(",
    "fs::write(",
    "File::create(",
    "create_dir_all(",
];

/// Info: (20261219 - Luphia) 開啟 SQLite 檔案的呼叫
const SQLITE_CALLS: &[&str] = &["new Database(", "sqlite3.Database(", "sqlite3.connect(", "sql.Open(\"sqlite3\","];

const CODE_EXTS: &[&str] = &[".js", ".mjs", ".cjs", ".ts", ".tsx", ".jsx", ".rs", ".py", ".go"];
const ENV_EXAMPLES: &[&str] = &[".env.example", ".env.sample", ".env.template", "env.example"];

pub(crate) fn is_name(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// Info: (20261219 - Luphia) 從一行取出 `prefix` 之後的變數名稱（可能被引號包住）
fn names_after<'a>(line: &'a str, prefix: &str) -> Vec<&'a str> {
    env_refs(line, prefix).into_iter().map(|(n, _)| n).collect()
}

/// Info: (20261219 - Luphia) 一行中 `prefix` 之後讀取的環境變數名稱，與這一處是否有預設值（FR-AN-12，ADR 0024）。
/// Info: (20261219 - Luphia) 呼叫與索引形式（`os.getenv(`、`process.env[`…）只接受字串字面量，`os.environ.get(name)` 這類參數不算。
pub(crate) fn env_refs<'a>(line: &'a str, prefix: &str) -> Vec<(&'a str, bool)> {
    env_refs_with(line, prefix, "")
}

/// Info: (20261219 - Luphia) 同 [`env_refs`]；`cont` 為接在這一行後面的續行（方法鏈、`||` 等，ADR 0024 補充）
fn env_refs_with<'a>(line: &'a str, prefix: &str, cont: &str) -> Vec<(&'a str, bool)> {
    let call = prefix.ends_with('(') || prefix.ends_with('[');
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(i) = rest.find(prefix) {
        rest = &rest[i + prefix.len()..];
        let r = if call {
            let r = rest.trim_start();
            if !r.starts_with(['"', '\'', '`']) {
                continue;
            }
            &r[1..]
        } else {
            rest
        };
        let end = r.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(r.len());
        let name = &r[..end];
        if call && !r[end..].starts_with(['"', '\'', '`']) {
            continue;
        }
        if is_name(name) {
            out.push((name, has_default(prefix, &format!("{}{cont}", &r[end..]))));
        }
    }
    out
}

/// Info: (20261219 - Luphia) Rust：`env::var` 回傳 `Result`，方法鏈中先出現必填的處理（`?`、`.unwrap()`、`.expect(`、`.context(`）才是必填（ADR 0024 補充）
fn rust_required(after: &str) -> bool {
    const REQ: &[&str] = &["?", ".unwrap()", ".expect(", ".context(", ".with_context(", ".ok_or"];
    const DEF: &[&str] = &[
        ".unwrap_or",
        ".transpose()",
        ".ok()",
        ".map_or",
        ".is_ok()",
        ".is_err()",
        ".is_some()",
        ".is_none()",
        "Ok(",
        "Err(",
        "Some(",
        "None",
    ];
    let chain = after.split(';').next().unwrap_or(after);
    let first = |set: &[&str]| set.iter().filter_map(|t| chain.find(t)).min();
    match (first(REQ), first(DEF)) {
        (Some(r), Some(d)) => r < d,
        (Some(_), None) => true,
        _ => false,
    }
}

/// Info: (20261219 - Luphia) 接在第 `i` 行後面的續行（以 `.`、`?`、`||`、`??`、`or ` 開頭，最多 6 行）
fn continuation(lines: &[&str], i: usize) -> String {
    let mut out = String::new();
    for l in lines.iter().skip(i + 1).take(6) {
        let t = l.trim_start();
        if !(t.starts_with('.') || t.starts_with('?') || t.starts_with("||") || t.starts_with("??") || t.starts_with("or ")) {
            break;
        }
        out.push(' ');
        out.push_str(t);
    }
    out
}

/// Info: (20261219 - Luphia) Rust 包裝函式：`fn var(name: &str) …` 且函式內以 `env::var` 讀取（ADR 0024 補充）
fn rust_env_wrappers(lines: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let Some(rest) = l.split("fn ").nth(1) else { continue };
        let Some((name, args)) = rest.split_once('(') else { continue };
        let args = args.split(')').next().unwrap_or_default();
        let single_str = args.split(',').count() == 1 && args.replace(' ', "").ends_with(":&str");
        if !is_ident(name) || !single_str {
            continue;
        }
        if lines
            .iter()
            .skip(i)
            .take(8)
            .any(|x| x.contains("env::var(") || x.contains("env::var_os("))
        {
            out.push(name.to_string());
        }
    }
    out
}

fn is_ident(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !s.starts_with(|c: char| c.is_ascii_digit())
}

/// Info: (20261219 - Luphia) Rust：讀取位於 `match` 分支、`if`／`else` 區塊或另一個變數的 `.or_else(||` 備援中，只在某些條件下需要，視為選填（ADR 0024 補充）
fn rust_conditional(lines: &[&str], i: usize, before: &str) -> bool {
    let b = before.trim_end();
    if (b.ends_with("||") && b.contains(".or_else(")) || b.ends_with(".or(") {
        return true;
    }
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut ind = indent(lines[i]);
    for j in (i.saturating_sub(20)..i).rev() {
        let l = lines[j];
        if l.trim().is_empty() || indent(l) >= ind {
            continue;
        }
        let t = l.trim_start();
        if t.starts_with("fn ")
            || t.starts_with("pub fn ")
            || t.starts_with("pub(crate) fn ")
            || t.starts_with("async fn ")
            || t.starts_with("pub async fn ")
        {
            return false;
        }
        if t.contains("=>") || t.starts_with("if ") || t.starts_with("} else") || t.starts_with("else") {
            return true;
        }
        ind = indent(l);
    }
    false
}

/// Info: (20261219 - Luphia) 包裝函式的呼叫 `var("X")`（前面不是識別字、`.` 或 `:`）
fn wrapper_calls<'a>(line: &'a str, func: &str) -> Vec<(&'a str, &'a str, &'a str)> {
    let pat = format!("{func}(\"");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(j) = line[from..].find(&pat) {
        let at = from + j;
        from = at + pat.len();
        let prev = line[..at].chars().next_back();
        if prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == ':') {
            continue;
        }
        let r = &line[from..];
        let end = r.find('"').unwrap_or(r.len());
        if is_name(&r[..end]) {
            out.push((&line[..at], &r[..end], &r[(end + 1).min(r.len())..]));
        }
    }
    out
}

/// Info: (20261219 - Luphia) clap 參數 `#[arg(long, env = "X")]`：欄位為 `Option`、`bool`、`Vec` 或有預設值時為選填
fn clap_env<'a>(lines: &[&'a str], i: usize) -> Option<(&'a str, bool)> {
    let l = lines[i];
    if !["#[arg(", "#[clap(", "#[structopt("].iter().any(|a| l.contains(a)) {
        return None;
    }
    let r = l.split("env = \"").nth(1)?;
    let name = &r[..r.find('"')?];
    if !is_name(name) {
        return None;
    }
    let field = lines
        .iter()
        .skip(i + 1)
        .take(6)
        .map(|x| x.trim())
        .find(|x| !x.starts_with("#[") && !x.starts_with("///"))?;
    let optional = l.contains("default_value") || [": Option<", ": bool", ": Vec<"].iter().any(|t| field.contains(t));
    Some((name, optional))
}

/// Info: (20261219 - Luphia) Dockerfile 以 `cargo build --bin X`／`-p X` 建置時，只掃描這些 crate 與其路徑依賴的目錄（ADR 0024 補充）。
/// Info: (20261219 - Luphia) 回傳（所有 crate 目錄、要掃描的 crate 目錄）；找不到建置目標時 None
fn rust_scope(fs: &RepoFs) -> Option<(Vec<String>, Vec<String>)> {
    let mut targets: Vec<String> = Vec::new();
    for d in fs.walk("", 3, &["Dockerfile"]) {
        let Some(t) = fs.read(&d) else { continue };
        let joined = t.replace("\\\n", " ");
        for l in joined.lines().filter(|l| l.contains("cargo build") || l.contains("cargo install")) {
            let w: Vec<&str> = l.split_whitespace().collect();
            for (k, x) in w.iter().enumerate() {
                if let Some(v) = x.strip_prefix("--bin=").or_else(|| x.strip_prefix("--package=")) {
                    targets.push(v.to_string());
                } else if matches!(*x, "--bin" | "-p" | "--package") {
                    if let Some(v) = w.get(k + 1) {
                        targets.push(v.trim_end_matches(['&', ';']).to_string());
                    }
                }
            }
        }
    }
    if targets.is_empty() {
        return None;
    }
    // Info: (20261219 - Luphia) crate：目錄、名稱（package 與 [[bin]]）、路徑依賴
    struct Krate {
        dir: String,
        names: Vec<String>,
        deps: Vec<String>,
    }
    let tomls: Vec<String> = fs
        .walk("", 4, &["Cargo.toml"])
        .into_iter()
        .filter(|f| f == "Cargo.toml" || f.ends_with("/Cargo.toml"))
        .collect();
    let mut ws_paths: BTreeMap<String, String> = BTreeMap::new();
    let mut parsed: Vec<(String, toml::Value)> = Vec::new();
    for f in &tomls {
        let Some(v) = fs.read(f).and_then(|t| t.parse::<toml::Value>().ok()) else {
            continue;
        };
        let dir = f.strip_suffix("Cargo.toml").unwrap_or_default().trim_end_matches('/').to_string();
        if let Some(t) = v.get("workspace").and_then(|w| w.get("dependencies")).and_then(|d| d.as_table()) {
            for (k, d) in t {
                if let Some(p) = d.get("path").and_then(|p| p.as_str()) {
                    if let Some(j) = crate::normalize_join(&[&dir, p]) {
                        ws_paths.insert(k.clone(), j);
                    }
                }
            }
        }
        parsed.push((dir, v));
    }
    let krates: Vec<Krate> = parsed
        .iter()
        .filter_map(|(dir, v)| {
            let pkg = v.get("package")?.get("name")?.as_str()?.to_string();
            let mut names = vec![pkg];
            for b in v.get("bin").and_then(|b| b.as_array()).into_iter().flatten() {
                if let Some(n) = b.get("name").and_then(|n| n.as_str()) {
                    names.push(n.to_string());
                }
            }
            let mut deps = Vec::new();
            if let Some(t) = v.get("dependencies").and_then(|d| d.as_table()) {
                for (k, d) in t {
                    if let Some(p) = d.get("path").and_then(|p| p.as_str()) {
                        deps.extend(crate::normalize_join(&[dir, p]));
                    } else if d.get("workspace").and_then(|w| w.as_bool()) == Some(true) {
                        let key = d.get("package").and_then(|p| p.as_str()).unwrap_or(k);
                        deps.extend(ws_paths.get(key).cloned());
                    }
                }
            }
            Some(Krate {
                dir: dir.clone(),
                names,
                deps,
            })
        })
        .collect();
    let mut keep: Vec<String> = krates
        .iter()
        .filter(|k| k.names.iter().any(|n| targets.contains(n)))
        .map(|k| k.dir.clone())
        .collect();
    if keep.is_empty() {
        return None;
    }
    let mut i = 0;
    while i < keep.len() {
        if let Some(k) = krates.iter().find(|k| k.dir == keep[i]) {
            for d in &k.deps {
                if !keep.contains(d) {
                    keep.push(d.clone());
                }
            }
        }
        i += 1;
    }
    Some((krates.into_iter().map(|k| k.dir).collect(), keep))
}

/// Info: (20261219 - Luphia) 檔案所屬的 crate（最長的目錄前綴）是否在掃描範圍內
fn in_rust_scope(f: &str, scope: &Option<(Vec<String>, Vec<String>)>) -> bool {
    let Some((all, keep)) = scope else { return true };
    let under = |d: &str| d.is_empty() || f.starts_with(&format!("{d}/"));
    match all.iter().filter(|d| under(d)).max_by_key(|d| d.len()) {
        Some(owner) => keep.contains(owner),
        None => true,
    }
}

/// Info: (20261219 - Luphia) 變數名稱之後的內容是否給了預設值
fn has_default(prefix: &str, after: &str) -> bool {
    if prefix == "os.LookupEnv(" {
        return true;
    }
    if prefix.starts_with("env::var") {
        let a = after.trim_start_matches(['"', '\'', '`']).trim_start();
        return !rust_required(a.strip_prefix(')').unwrap_or(a));
    }
    let a = after.trim_start_matches(['"', '\'', '`', ']']).trim_start();
    if a.starts_with("||") || a.starts_with("??") {
        return true;
    }
    if matches!(prefix, "os.environ.get(" | "os.getenv(") && a.starts_with(',') {
        return true;
    }
    if let Some(x) = a.strip_prefix(')') {
        let x = x.trim_start();
        return x.starts_with(".unwrap_or") || x.starts_with(".ok()") || x.starts_with("or ") || x.starts_with("||") || x.starts_with("??");
    }
    false
}

/// Info: (20261219 - Luphia) 一行中的字串字面量（依出現順序）；含 `${` 的樣板字串以 None 佔位
fn literals(s: &str) -> Vec<Option<String>> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if !matches!(c, '\'' | '"' | '`') {
            continue;
        }
        let mut lit = String::new();
        let mut closed = false;
        while let Some(d) = chars.next() {
            if d == '\\' {
                if let Some(e) = chars.next() {
                    lit.push(e);
                }
                continue;
            }
            if d == c {
                closed = true;
                break;
            }
            lit.push(d);
        }
        if !closed {
            break;
        }
        out.push((!lit.contains("${") && !lit.contains('{')).then_some(lit));
    }
    out
}

/// Info: (20261219 - Luphia) 呼叫的第一個參數若是路徑字面量（或 `path.join(process.cwd(), 'x')` 這類以工作目錄為基準的組合）則回傳
fn first_arg_path(after_call: &str) -> Option<String> {
    let open = after_call.find('(')?;
    // Info: (20261219 - Luphia) 呼叫名稱與 `(` 之間只能是 Sync／Promise 之類的字尾
    if !after_call[..open].chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    arg_path(top_arg(&after_call[open + 1..])?)
}

/// Info: (20261219 - Luphia) 第一個頂層參數（到 `,` 或 `)` 為止）
fn top_arg(s: &str) -> Option<&str> {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') if depth == 0 => return Some(s[..i].trim()),
            (None, ')' | ']' | '}') => depth -= 1,
            (None, ',') if depth == 0 => return Some(s[..i].trim()),
            _ => {}
        }
    }
    None
}

/// Info: (20261219 - Luphia) 參數是字面量，或以工作目錄為基準組合的路徑
fn arg_path(arg: &str) -> Option<String> {
    let lits = literals(arg);
    if arg.starts_with(['\'', '"', '`']) {
        return lits.into_iter().next().flatten();
    }
    const CWD: &[&str] = &["process.cwd()", "os.getcwd()", "BASE_DIR", "Path.cwd()"];
    let joined = ["path.join(", "path.resolve(", "os.path.join(", "join(", "resolve("]
        .iter()
        .find_map(|j| arg.strip_prefix(j))?;
    let parts: Vec<&str> = joined.trim_end_matches(')').split(',').map(str::trim).collect();
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if p.starts_with(['\'', '"']) {
            out.push(literals(p).into_iter().next().flatten()?);
        } else if !(i == 0 && CWD.contains(p)) {
            return None;
        }
    }
    (!out.is_empty()).then(|| out.join("/"))
}

/// Info: (20261219 - Luphia) 匯入語句（`import … from 'fs/promises'`）不是寫入
fn is_import(l: &str) -> bool {
    let t = l.trim_start();
    t.starts_with("import ") || t.starts_with("from ") || t.starts_with("export ") && t.contains(" from ") || t.contains("require(")
}

/// Info: (20261219 - Luphia) 目錄變數的預設值是否像路徑：`*_PATH` 的裸名稱多半是執行檔（例：`ffmpeg`）
fn dir_default(name: &str, v: &str) -> bool {
    !v.is_empty() && !v.starts_with('/') && (v.starts_with("./") || v.contains('/') || !name.ends_with("_PATH"))
}

/// Info: (20261219 - Luphia) 去掉 `/* … */` 註解
fn strip_block_comments(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        match rest[i..].find("*/") {
            Some(j) => rest = &rest[i + j + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Info: (20261219 - Luphia) 變數名稱看起來是目錄或路徑設定
fn dirish(name: &str) -> bool {
    ["_DIR", "_PATH", "_FOLDER", "_ROOT"].iter().any(|s| name.ends_with(s)) || name.starts_with("UPLOAD") || name.starts_with("STORAGE")
}

fn is_test(f: &str) -> bool {
    f.split('/')
        .any(|c| ["test", "tests", "__tests__", "e2e", "spec", "fixtures"].contains(&c))
        || [".test.", ".spec.", "_test."].iter().any(|t| f.contains(t))
}

/// Info: (20261219 - Luphia) 部署、維運腳本不在執行環境中執行（只用於持久化判斷）
fn is_script(f: &str) -> bool {
    f.split('/').any(|c| ["scripts", "script", "tools", "seed", "seeds"].contains(&c))
}

fn is_comment(l: &str) -> bool {
    let t = l.trim_start();
    t.starts_with("//") || t.starts_with('#') || t.starts_with('*') || t.starts_with("/*")
}

/// Info: (20261219 - Luphia) 掃描 `.env` 範例檔與程式碼一次
pub(crate) fn scan_code(fs: &RepoFs) -> CodeScan {
    let mut scan = CodeScan::default();
    let ev = |f: &str, i: usize| Evidence {
        file: fs.display(f),
        line: Some(i as u32 + 1),
    };
    fn add(scan: &mut CodeScan, name: &str, e: Evidence) {
        let v = scan.env.entry(name.to_string()).or_default();
        if v.len() < 3 {
            v.push(e);
        }
    }
    for f in ENV_EXAMPLES {
        let Some(t) = fs.read(f) else { continue };
        for (i, l) in t.lines().enumerate() {
            let l = l.trim().trim_start_matches("export ").trim();
            if l.starts_with('#') {
                continue;
            }
            let Some((k, v)) = l.split_once('=') else { continue };
            let k = k.trim();
            if !is_name(k) {
                continue;
            }
            add(&mut scan, k, ev(f, i));
            let v = v.trim().trim_matches(['"', '\'']);
            if let Some(port) = loopback_port(v) {
                scan.loopback.push(Loopback {
                    url: v.to_string(),
                    port,
                    evidence: ev(f, i),
                    var: Some(k.to_string()),
                });
            }
            if dirish(k) && dir_default(k, v) {
                scan.writes.push(Signal {
                    path: v.to_string(),
                    evidence: ev(f, i),
                    confidence: Confidence::Medium,
                    why: format!("`{k}` 預設值"),
                    weak: true,
                });
            }
        }
    }
    let files = fs.walk("", 6, CODE_EXTS);
    let scope = rust_scope(fs);
    for f in files
        .iter()
        .filter(|f| !is_test(f))
        .filter(|f| !f.ends_with(".rs") || in_rust_scope(f, &scope))
        .take(2000)
    {
        let Some(t) = fs.read(f) else { continue };
        let lines: Vec<&str> = t.lines().collect();
        let wrappers = if f.ends_with(".rs") { rust_env_wrappers(&lines) } else { vec![] };
        for (i, l) in t.lines().enumerate() {
            if is_comment(l) && !l.trim_start().starts_with("#[") {
                continue;
            }
            // Info: (20261219 - Luphia) Rust 包裝函式與 clap 參數（ADR 0024 補充）
            if f.ends_with(".rs") {
                let mut extra: Vec<(&str, bool)> = Vec::new();
                for w in &wrappers {
                    for (before, n, after) in wrapper_calls(l, w) {
                        let optional =
                            !rust_required(&format!("{after}{}", continuation(&lines, i))) || rust_conditional(&lines, i, before);
                        extra.push((n, optional));
                    }
                }
                extra.extend(clap_env(&lines, i));
                for (n, defaulted) in extra {
                    add(&mut scan, n, ev(f, i));
                    scan.in_code.insert(n.to_string());
                    if !defaulted {
                        scan.required.insert(n.to_string());
                    }
                }
            }
            if is_comment(l) {
                continue;
            }
            // Info: (20261219 - Luphia) 環境變數
            if ENV_PATTERNS.iter().any(|p| l.contains(p)) {
                let cont = continuation(&lines, i);
                for p in ENV_PATTERNS {
                    for (n, defaulted) in env_refs_with(l, p, &cont) {
                        let defaulted = defaulted
                            || (f.ends_with(".rs")
                                && rust_conditional(&lines, i, l.split(n).next().unwrap_or_default().trim_end_matches(['"', '('])));
                        add(&mut scan, n, ev(f, i));
                        scan.in_code.insert(n.to_string());
                        if !defaulted {
                            scan.required.insert(n.to_string());
                        }
                        // Info: (20261219 - Luphia) `process.env.UPLOAD_DIR || './uploads'`、`os.getenv("DATA_DIR", "./data")`
                        if dirish(n) {
                            let fallback = ["||", "??", ","].iter().find_map(|op| {
                                let after = l.rsplit(n).next()?;
                                let expr = strip_block_comments(after.split_once(op)?.1);
                                let expr = expr.trim();
                                let end = top_arg(&format!("{expr})")).map(str::len).unwrap_or(expr.len());
                                arg_path(expr[..end.min(expr.len())].trim_end_matches(';').trim())
                            });
                            if let Some(path) = fallback.filter(|p| dir_default(n, p)) {
                                scan.writes.push(Signal {
                                    path,
                                    evidence: ev(f, i),
                                    confidence: Confidence::Medium,
                                    why: format!("`{n}` 預設值"),
                                    weak: true,
                                });
                            }
                        }
                    }
                }
            }
            if is_script(f) || is_import(l) {
                continue;
            }
            // Info: (20261219 - Luphia) FR-AN-11：連到本機的位址；同一行有環境變數時視為該變數的預設值
            for lit in literals(l).into_iter().flatten() {
                let Some(port) = loopback_port(&lit) else { continue };
                let var = ENV_PATTERNS
                    .iter()
                    .flat_map(|p| names_after(l, p))
                    .find(|n| l.find(*n).zip(l.find(lit.as_str())).is_some_and(|(a, b)| a < b))
                    .map(str::to_string);
                scan.loopback.push(Loopback {
                    url: lit,
                    port,
                    evidence: ev(f, i),
                    var,
                });
            }
            // Info: (20261219 - Luphia) FR-AN-07 補強：`path.join(process.cwd(), 'room')` 這類工作目錄下的路徑
            if !WRITE_CALLS.iter().any(|c| l.contains(c)) {
                for path in cwd_paths(l) {
                    scan.writes.push(Signal {
                        path,
                        evidence: ev(f, i),
                        confidence: Confidence::Medium,
                        why: "工作目錄下的路徑".into(),
                        weak: true,
                    });
                }
            }
            let push = |scan: &mut CodeScan, path: String, conf: Confidence, why: &str| {
                scan.writes.push(Signal {
                    path,
                    evidence: ev(f, i),
                    confidence: conf,
                    why: why.into(),
                    weak: false,
                })
            };
            // Info: (20261219 - Luphia) SQLite
            if let Some(call) = SQLITE_CALLS.iter().find(|c| l.contains(*c)) {
                let after = l.split(call).nth(1).unwrap_or_default();
                if let Some(p) = top_arg(after).and_then(arg_path) {
                    push(&mut scan, p, Confidence::High, "SQLite 資料檔");
                }
                continue;
            }
            // Info: (20261219 - Luphia) Python open()：只算寫入模式
            if f.ends_with(".py") && l.contains("open(") {
                let after = l.split("open(").nth(1).unwrap_or_default();
                let lits = literals(after);
                let mode_w = lits
                    .get(1)
                    .and_then(|m| m.as_deref())
                    .is_some_and(|m| m.starts_with(['w', 'a', 'x']));
                if let Some(p) = top_arg(after).and_then(arg_path).filter(|_| mode_w) {
                    push(&mut scan, p, Confidence::High, "寫入檔案");
                }
                continue;
            }
            for call in WRITE_CALLS {
                let Some(after) = l.split(call).nth(1) else { continue };
                // Info: (20261219 - Luphia) `dest: 'uploads/'`、`MEDIA_ROOT = BASE_DIR / 'media'` 這類設定：字面量緊接在後
                let p = if call.ends_with(':') || call.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
                    let rest = after.trim_start().trim_start_matches(['=', ' ']);
                    let rest = rest
                        .strip_prefix("BASE_DIR")
                        .map(|r| r.trim_start().trim_start_matches(['/', ' ']))
                        .unwrap_or(rest);
                    rest.starts_with(['\'', '"'])
                        .then(|| literals(rest).into_iter().next().flatten())
                        .flatten()
                } else if call.ends_with('(') {
                    top_arg(after).and_then(arg_path)
                } else {
                    first_arg_path(after)
                };
                if let Some(p) = p {
                    push(&mut scan, p, Confidence::High, "寫入檔案");
                    break;
                }
            }
        }
    }
    scan
}

// Info: (20261219 - Luphia) ───────────────────────── FR-AN-07 持久化目錄 ─────────────────────────

/// Info: (20261219 - Luphia) 建置產物、暫存與相依套件目錄：不掛 volume
const NOT_DATA: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    ".next",
    ".nuxt",
    "out",
    "target",
    "tmp",
    "temp",
    ".cache",
    "coverage",
    "logs",
    "log",
    "__pycache__",
    ".git",
];

/// Info: (20261219 - Luphia) 儲存庫保留的空目錄（含 `.gitkeep`）視為資料目錄
const DATA_DIR_NAMES: &[&str] = &["uploads", "storage", "media", "data", "var"];

/// Info: (20261219 - Luphia) 路徑字面量對應到的位置
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// Info: (20261219 - Luphia) 工作目錄下的子目錄（儲存庫相對）
    Dir(String),
    /// Info: (20261219 - Luphia) 直接寫在工作目錄的檔案
    CwdFile(String),
}

fn valid_segment(s: &str) -> bool {
    !s.is_empty() && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn looks_like_file(seg: &str) -> bool {
    seg.rsplit_once('.')
        .is_some_and(|(a, ext)| !a.is_empty() && (1..=8).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// Info: (20261219 - Luphia) 相對路徑字面量 → 目錄；絕對路徑、`..`、URL、樣板一律不算
#[cfg(test)]
fn target(lit: &str) -> Option<Target> {
    target_with(lit, false)
}

/// Info: (20261219 - Luphia) 不掛 volume 的隱藏目錄（設定、工具快取）
const HIDDEN_NOT_DATA: &[&str] = &[
    ".env",
    ".git",
    ".github",
    ".vscode",
    ".idea",
    ".husky",
    ".config",
    ".npm",
    ".yarn",
    ".pnpm-store",
];

/// Info: (20261219 - Luphia) `hidden`：允許 `.` 開頭的目錄（例：`.drophere`）
fn target_with(lit: &str, hidden: bool) -> Option<Target> {
    let p = lit.trim().strip_prefix("file:").unwrap_or(lit.trim());
    if p.is_empty() || p.starts_with(['/', '~', '$']) || p.contains("://") || p.contains('\\') || p.contains(':') {
        return None;
    }
    let segs: Vec<&str> = p.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    if segs.is_empty() || !segs.iter().all(|s| valid_segment(s)) {
        return None;
    }
    let dirs: Vec<&str> = match segs.last() {
        Some(last) if looks_like_file(last) => segs[..segs.len() - 1].to_vec(),
        _ => segs.clone(),
    };
    let Some(first) = dirs.first() else {
        return Some(Target::CwdFile(segs[0].to_string()));
    };
    if NOT_DATA.contains(first)
        || first.starts_with('.') && (!hidden || first.len() < 2 || HIDDEN_NOT_DATA.iter().any(|h| first.starts_with(h)))
    {
        return None;
    }
    // Info: (20261219 - Luphia) public/uploads 這類放在靜態目錄下的資料，掛第二層
    if matches!(*first, "public" | "static") {
        return dirs.get(1).map(|s| Target::Dir(format!("{first}/{s}")));
    }
    Some(Target::Dir(first.to_string()))
}

/// Info: (20261219 - Luphia) 目錄可以整個掛 volume：儲存庫中不存在，或只有佔位檔
fn mountable(fs: &RepoFs, dir: &str) -> bool {
    if !fs.is_dir(dir) {
        return true;
    }
    fs.list(dir)
        .iter()
        .all(|(n, d)| !d && [".gitkeep", ".keep", ".gitignore", "README.md"].contains(&n.as_str()))
}

/// Info: (20261219 - Luphia) 需要持久化的目錄
#[derive(Debug, Clone)]
pub(crate) struct Persist {
    pub dir: String,
    pub confidence: Confidence,
    pub evidence: Vec<Evidence>,
    pub why: Vec<String>,
    /// Info: (20261219 - Luphia) 只有弱訊號（見 [`Signal::weak`]）
    pub weak: bool,
}

/// Info: (20261219 - Luphia) FR-AN-07：彙整成目錄。無法整個掛載（目錄內有原始碼，或檔案直接寫在工作目錄）者回傳在 `blocked`
pub(crate) fn persistent(cx: &Ctx) -> (Vec<Persist>, Vec<Finding>) {
    let mut dirs: BTreeMap<String, Persist> = BTreeMap::new();
    let mut blocked = Vec::new();
    let mut merge = |dir: String, conf: Confidence, ev: Evidence, why: &str, weak: bool| {
        let p = dirs.entry(dir.clone()).or_insert_with(|| Persist {
            dir,
            confidence: conf,
            evidence: vec![],
            why: vec![],
            weak: true,
        });
        p.weak &= weak;
        if conf == Confidence::High {
            p.confidence = Confidence::High;
        }
        if p.evidence.len() < 3 && !p.evidence.contains(&ev) {
            p.evidence.push(ev);
        }
        if !p.why.iter().any(|w| w == why) {
            p.why.push(why.to_string());
        }
    };
    for s in &cx.code().writes {
        match target_with(&s.path, s.weak) {
            Some(Target::Dir(d)) => merge(d, s.confidence, s.evidence.clone(), &s.why, s.weak),
            Some(Target::CwdFile(_)) if s.weak => {}
            Some(Target::CwdFile(f)) if !blocked.iter().any(|b: &Finding| b.message.contains(&format!("`{f}`"))) => blocked.push(Finding {
                volume: None,
                key: "persistent_dir".into(),
                message: format!(
                    "{}寫在工作目錄的 `{f}`，無法單獨掛 volume，重建後會遺失；建議改放到子目錄（例如 `data/{f}`）。",
                    s.why
                ),
                confidence: Confidence::Medium,
                evidence: vec![s.evidence.clone()],
            }),
            _ => {}
        }
    }
    for name in DATA_DIR_NAMES {
        if cx.fs.is_dir(name) && (cx.fs.is_file(&format!("{name}/.gitkeep")) || cx.fs.is_file(&format!("{name}/.keep"))) {
            let ev = cx.ev(&format!("{name}/.gitkeep"), None);
            merge(name.to_string(), Confidence::Medium, ev, "儲存庫保留的空目錄", false);
        }
    }
    let mut ok = Vec::new();
    for (_, p) in dirs {
        if mountable(cx.fs, &p.dir) {
            ok.push(p);
        } else if p.weak {
            // Info: (20261219 - Luphia) 只知道是工作目錄下的路徑：已有內容的目錄多半是讀取（例：content/、templates/）
        } else {
            blocked.push(Finding {
                volume: None,
                key: "persistent_dir".into(),
                message: format!(
                    "寫入 `{}/`（{}），但此目錄含原始碼，無法整個掛 volume；資料請改放到獨立目錄。",
                    p.dir,
                    p.why.join("、")
                ),
                confidence: Confidence::Medium,
                evidence: p.evidence,
            });
        }
    }
    (ok, blocked)
}

/// Info: (20261219 - Luphia) 具名 volume 名稱：`<服務>-<目錄>`（`/` 改為 `-`）
pub(crate) fn volume_name(service: &str, dir: &str) -> String {
    let slug: String = dir
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!("{service}-{}", slug.trim_matches('-'))
}

// Info: (20261219 - Luphia) ───────────────────────── FR-AN-08 系統套件與原生模組 ─────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lang {
    Node,
    Python,
    Go,
    Rust,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fix {
    /// Info: (20261219 - Luphia) apt 套件
    Apt(Vec<String>),
    /// Info: (20261219 - Luphia) 原生模組需要編譯工具
    BuildTools,
    /// Info: (20261219 - Luphia) 框架提供的安裝指令（Playwright 瀏覽器）
    Playwright,
    /// Info: (20261219 - Luphia) Go cgo（go-sqlite3）：CGO_ENABLED=1、debian runtime
    Cgo,
    /// Info: (20261219 - Luphia) 有 glibc 預編譯檔，不需處理
    Prebuilt,
    /// Info: (20261219 - Luphia) 範本無法處理，建議自備 Dockerfile
    Manual,
}

#[derive(Debug, Clone)]
pub(crate) struct SysNeed {
    pub dep: String,
    pub what: String,
    pub evidence: Evidence,
    pub fix: Fix,
}

const PUPPETEER_LIBS: &[&str] = &[
    "libnss3",
    "libatk1.0-0",
    "libatk-bridge2.0-0",
    "libcups2",
    "libdrm2",
    "libxkbcommon0",
    "libxcomposite1",
    "libxdamage1",
    "libxfixes3",
    "libxrandr2",
    "libgbm1",
    "libasound2",
    "libpango-1.0-0",
    "libcairo2",
    "fonts-liberation",
];

fn apt(p: &[&str]) -> Fix {
    Fix::Apt(p.iter().map(|s| s.to_string()).collect())
}

/// Info: (20261219 - Luphia) Debian 套件名稱（寫進 Dockerfile 前檢查，避免 Aptfile 夾帶指令）
fn valid_apt(name: &str) -> bool {
    let mut c = name.chars();
    c.next().is_some_and(|f| f.is_ascii_lowercase() || f.is_ascii_digit())
        && name.len() <= 64
        && c.all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || matches!(x, '.' | '+' | '-'))
}

/// Info: (20261219 - Luphia) 依語言的依賴清單判斷需要的系統套件（`deps`：名稱與依據）
pub(crate) fn system_needs(cx: &Ctx, lang: Lang, deps: &[(String, Evidence)]) -> Vec<SysNeed> {
    let has = |d: &str| deps.iter().any(|(n, _)| n == d);
    let mut out = Vec::new();
    let mut need = |dep: &str, what: &str, fix: Fix| {
        if let Some((_, ev)) = deps.iter().find(|(n, _)| n == dep) {
            out.push(SysNeed {
                dep: dep.into(),
                what: what.into(),
                evidence: ev.clone(),
                fix,
            });
        }
    };
    match lang {
        Lang::Node => {
            need("playwright", "Chromium", Fix::Playwright);
            if !has("playwright") {
                need("@playwright/test", "Chromium", Fix::Playwright);
            }
            need("puppeteer", "Chromium 相依函式庫", apt(PUPPETEER_LIBS));
            if !has("ffmpeg-static") && !has("@ffmpeg-installer/ffmpeg") {
                need("fluent-ffmpeg", "ffmpeg", apt(&["ffmpeg"]));
            }
            need(
                "canvas",
                "cairo、pango 等函式庫",
                apt(&[
                    "build-essential",
                    "libcairo2-dev",
                    "libpango1.0-dev",
                    "libjpeg-dev",
                    "libgif-dev",
                    "librsvg2-dev",
                ]),
            );
            for d in ["bcrypt", "argon2", "sqlite3", "better-sqlite3", "node-gyp", "node-pty", "re2"] {
                need(d, "編譯工具", Fix::BuildTools);
            }
            need("sharp", "libvips", Fix::Prebuilt);
            need("onnxruntime-node", "onnxruntime", Fix::Prebuilt);
            need("onnxruntime-node-gpu", "CUDA", Fix::Manual);
            need("@tensorflow/tfjs-node-gpu", "CUDA", Fix::Manual);
        }
        Lang::Python => {
            need("opencv-python", "OpenGL 函式庫", apt(&["libgl1", "libglib2.0-0"]));
            need("opencv-contrib-python", "OpenGL 函式庫", apt(&["libgl1", "libglib2.0-0"]));
            need("psycopg2", "libpq", apt(&["libpq-dev", "gcc"]));
            need(
                "mysqlclient",
                "MySQL client 函式庫",
                apt(&["default-libmysqlclient-dev", "pkg-config", "gcc"]),
            );
            need("playwright", "Chromium", Fix::Playwright);
            for d in ["ffmpeg-python", "moviepy", "pydub"] {
                need(d, "ffmpeg", apt(&["ffmpeg"]));
            }
            need("pdf2image", "poppler", apt(&["poppler-utils"]));
            need("pytesseract", "tesseract", apt(&["tesseract-ocr"]));
            need("weasyprint", "pango", apt(&["libpango-1.0-0", "libpangoft2-1.0-0"]));
            need("onnxruntime-gpu", "CUDA", Fix::Manual);
        }
        Lang::Go => need("github.com/mattn/go-sqlite3", "cgo 與 SQLite", Fix::Cgo),
        Lang::Rust => need("openssl-sys", "libssl", apt(&["libssl3"])),
    }
    // Info: (20261219 - Luphia) Heroku 慣例的 Aptfile
    if let Some(t) = cx.fs.read("Aptfile") {
        let pkgs: Vec<String> = t
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter(|l| valid_apt(l))
            .map(str::to_string)
            .collect();
        let skipped = t
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#') && !valid_apt(l))
            .count();
        if !pkgs.is_empty() {
            out.push(SysNeed {
                dep: "Aptfile".into(),
                what: pkgs.join("、"),
                evidence: cx.ev("Aptfile", None),
                fix: Fix::Apt(pkgs),
            });
        }
        if skipped > 0 {
            out.push(SysNeed {
                dep: "Aptfile".into(),
                what: format!("{skipped} 行不是套件名稱（例如 .deb 網址）"),
                evidence: cx.ev("Aptfile", None),
                fix: Fix::Manual,
            });
        }
    }
    out
}

/// Info: (20261219 - Luphia) 範本加裝的結果
#[derive(Debug, Default)]
pub(crate) struct Install {
    pub apt: Vec<String>,
    pub build_tools: bool,
    pub playwright: bool,
    pub cgo: bool,
}

/// Info: (20261219 - Luphia) 把需求套用到範本：回傳要加裝的內容，並記錄判斷
pub(crate) fn plan_install(needs: &[SysNeed], findings: &mut Vec<Finding>) -> Install {
    let mut inst = Install::default();
    for n in needs {
        let (key, conf, msg) = match &n.fix {
            Fix::Apt(p) => {
                for x in p {
                    if !inst.apt.contains(x) {
                        inst.apt.push(x.clone());
                    }
                }
                (
                    "system_package",
                    if n.dep == "Aptfile" { Confidence::Medium } else { Confidence::High },
                    if n.dep == "Aptfile" {
                        format!("依 Aptfile 加裝 {}。", n.what)
                    } else {
                        format!("依賴 `{}` 需要 {}：範本已加裝 {}。", n.dep, n.what, p.join(" "))
                    },
                )
            }
            Fix::BuildTools => {
                inst.build_tools = true;
                (
                    "native_module",
                    Confidence::High,
                    format!("`{}` 是原生模組：範本加裝編譯工具（python3、make、g++）。", n.dep),
                )
            }
            Fix::Playwright => {
                inst.playwright = true;
                (
                    "system_package",
                    Confidence::High,
                    format!("依賴 `{}`：範本以 `playwright install --with-deps chromium` 安裝 Chromium。", n.dep),
                )
            }
            Fix::Cgo => {
                inst.cgo = true;
                (
                    "native_module",
                    Confidence::High,
                    format!("`{}` 需要 cgo：範本以 CGO_ENABLED=1 建置並改用 debian runtime。", n.dep),
                )
            }
            Fix::Prebuilt => (
                "native_module",
                Confidence::High,
                format!("`{}` 使用 linux glibc 預編譯檔，不需額外套件。", n.dep),
            ),
            Fix::Manual => (
                "system_package",
                Confidence::Medium,
                format!("`{}` 需要 {}，範本無法自動安裝；請改用自備 Dockerfile。", n.dep, n.what),
            ),
        };
        findings.push(Finding {
            volume: None,
            key: key.into(),
            message: msg,
            confidence: conf,
            evidence: vec![n.evidence.clone()],
        });
    }
    inst
}

/// Info: (20261219 - Luphia) `RUN apt-get …` 一行（沒有套件時為空字串）
pub(crate) fn apt_run(pkgs: &[String]) -> String {
    if pkgs.is_empty() {
        return String::new();
    }
    format!(
        "RUN apt-get update && apt-get install -y --no-install-recommends {} && rm -rf /var/lib/apt/lists/*\n",
        pkgs.join(" ")
    )
}

/// Info: (20261219 - Luphia) 用戶 Dockerfile 是否已處理此需求（只看原文）
fn satisfied(dockerfile: &str, need: &SysNeed) -> bool {
    let lower = dockerfile.to_ascii_lowercase();
    match &need.fix {
        Fix::Apt(p) => p.iter().all(|x| lower.contains(x.as_str())),
        Fix::BuildTools => ["build-essential", "g++", "build-base", "gcc"].iter().any(|x| lower.contains(x)),
        Fix::Playwright => lower.contains("playwright install") || lower.contains("playwright:") || lower.contains("chromium"),
        Fix::Cgo => lower.contains("cgo_enabled=1"),
        Fix::Prebuilt | Fix::Manual => true,
    }
}

/// Info: (20261219 - Luphia) compose／Dockerfile 來源：用戶 Dockerfile 沒有處理的需求列為中信心（不修改用戶檔案）
pub(crate) fn check_dockerfile(findings: &mut Vec<Finding>, service: &str, file: &str, text: &str, needs: &[SysNeed]) {
    for n in needs.iter().filter(|n| !satisfied(text, n)) {
        let what = match &n.fix {
            Fix::Apt(p) => p.join(" "),
            Fix::BuildTools => "編譯工具（build-essential 或 python3、make、g++）".into(),
            Fix::Playwright => "Chromium（playwright install --with-deps chromium）".into(),
            Fix::Cgo => "CGO_ENABLED=1 與 glibc runtime".into(),
            _ => continue,
        };
        findings.push(Finding {
            volume: None,
            key: if matches!(n.fix, Fix::BuildTools | Fix::Cgo) {
                "native_module"
            } else {
                "system_package"
            }
            .into(),
            message: format!(
                "依賴 `{}` 需要 {}，但 `{service}` 的 `{file}` 看不到安裝 {what}；請確認建置不會失敗。",
                n.dep, n.what
            ),
            confidence: Confidence::Medium,
            evidence: vec![n.evidence.clone()],
        });
    }
}

/// Info: (20261219 - Luphia) 儲存庫的語言與依賴清單（名稱、依據），供 compose／Dockerfile 來源檢查
pub(crate) fn repo_deps(cx: &Ctx) -> Option<(Lang, Vec<(String, Evidence)>)> {
    let fs = cx.fs;
    if let Some(t) = fs.read("package.json") {
        let pkg: serde_json::Value = serde_json::from_str(&t).ok()?;
        return Some((Lang::Node, node_deps(cx, &pkg, &t)));
    }
    if let Some(t) = fs.read("Cargo.toml") {
        return Some((Lang::Rust, rust_deps(cx, &t)));
    }
    if let Some(t) = fs.read("go.mod") {
        return Some((Lang::Go, go_deps(cx, &t)));
    }
    if fs.is_file("pyproject.toml") || fs.is_file("requirements.txt") {
        return Some((Lang::Python, python_dep_evidence(cx)));
    }
    None
}

pub(crate) fn node_deps(cx: &Ctx, pkg: &serde_json::Value, text: &str) -> Vec<(String, Evidence)> {
    let mut out: Vec<(String, Evidence)> = ["dependencies", "devDependencies", "optionalDependencies"]
        .iter()
        .filter_map(|k| pkg.get(k).and_then(|d| d.as_object()))
        .flat_map(|m| m.keys().cloned())
        .map(|d| {
            let ev = cx.ev("package.json", line_of(text, &format!("\"{d}\"")));
            (d, ev)
        })
        .collect();
    if pkg.get("gypfile").and_then(|v| v.as_bool()) == Some(true) || cx.fs.is_file("binding.gyp") {
        out.push(("node-gyp".into(), cx.ev("package.json", line_of(text, "gypfile"))));
    }
    out
}

pub(crate) fn go_deps(cx: &Ctx, gomod: &str) -> Vec<(String, Evidence)> {
    ["github.com/mattn/go-sqlite3"]
        .iter()
        .filter(|m| gomod.contains(*m))
        .map(|m| (m.to_string(), cx.ev("go.mod", line_of(gomod, m))))
        .collect()
}

/// Info: (20261219 - Luphia) Rust：Cargo.lock 中的 `openssl-sys`（直接或間接依賴）
pub(crate) fn rust_deps(cx: &Ctx, cargo_toml: &str) -> Vec<(String, Evidence)> {
    if let Some(lock) = cx.fs.read("Cargo.lock") {
        if let Some(l) = line_of(&lock, "name = \"openssl-sys\"") {
            return vec![("openssl-sys".into(), cx.ev("Cargo.lock", Some(l)))];
        }
        return vec![];
    }
    ["openssl", "native-tls", "openssl-sys"]
        .iter()
        .find_map(|c| line_of(cargo_toml, &format!("{c} ")).or_else(|| line_of(cargo_toml, &format!("{c}="))))
        .map(|l| vec![("openssl-sys".into(), cx.ev("Cargo.toml", Some(l)))])
        .unwrap_or_default()
}

pub(crate) fn python_dep_evidence(cx: &Ctx) -> Vec<(String, Evidence)> {
    crate::templates::python_deps(cx.fs)
        .into_iter()
        .map(|(n, f)| {
            let t = cx.fs.read(&f).unwrap_or_default();
            let ev = cx.ev(&f, line_of(&t.to_ascii_lowercase(), &n));
            (n, ev)
        })
        .collect()
}

// Info: (20261219 - Luphia) ───────────────────────── FR-AN-09 建置時變數 ─────────────────────────

const BUILD_PREFIXES: &[&str] = &["NEXT_PUBLIC_", "VITE_", "REACT_APP_", "NUXT_PUBLIC_", "EXPO_PUBLIC_", "GATSBY_"];

/// Info: (20261219 - Luphia) 建置時寫入前端的變數；`PUBLIC_` 只在 SvelteKit／Astro 專案才算
pub(crate) fn is_build_time(name: &str, public_prefix: bool) -> bool {
    BUILD_PREFIXES.iter().any(|p| name.starts_with(p) && name.len() > p.len())
        || (public_prefix && name.starts_with("PUBLIC_") && name.len() > 7)
}

/// Info: (20261219 - Luphia) 值是否隨環境不同（網址、origin 類）
pub(crate) fn varies_by_env(name: &str) -> bool {
    let tokens: Vec<&str> = name.split('_').filter(|t| !t.is_empty()).collect();
    const URLISH: &[&str] = &[
        "URL", "URI", "ORIGIN", "HOST", "HOSTNAME", "DOMAIN", "ENDPOINT", "BASE", "WS", "WSS",
    ];
    tokens.iter().any(|t| URLISH.contains(t)) || tokens.last() == Some(&"API")
}

/// Info: (20261219 - Luphia) 專案是否為 SvelteKit／Astro（`PUBLIC_` 前綴為建置時變數）
pub(crate) fn uses_public_prefix(fs: &RepoFs) -> bool {
    fs.read("package.json")
        .is_some_and(|t| t.contains("\"@sveltejs/kit\"") || t.contains("\"astro\""))
}

/// Info: (20261219 - Luphia) 程式碼中出現的建置時變數名稱（排序）
pub(crate) fn build_env_names(cx: &Ctx) -> Vec<String> {
    let public = uses_public_prefix(cx.fs);
    cx.code().env.keys().filter(|n| is_build_time(n, public)).cloned().collect()
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn literal_and_target_rules() {
        assert_eq!(
            literals(r#"fs.writeFile('./uploads/a.png', "x", `t-${id}`)"#),
            vec![Some("./uploads/a.png".into()), Some("x".into()), None]
        );
        assert_eq!(target("./uploads/a.png"), Some(Target::Dir("uploads".into())));
        assert_eq!(target("data/"), Some(Target::Dir("data".into())));
        assert_eq!(target("public/uploads/x.jpg"), Some(Target::Dir("public/uploads".into())));
        assert_eq!(target("file:./dev.db"), Some(Target::CwdFile("dev.db".into())));
        assert_eq!(target("/tmp/x"), None);
        assert_eq!(target("tmp/x.txt"), None);
        assert_eq!(target("../x"), None);
        assert_eq!(target("https://a.b/c"), None);
        assert_eq!(target("node_modules/.cache"), None);
        assert_eq!(volume_name("web", "public/uploads"), "web-public-uploads");
        assert_eq!(target(".drophere"), None);
        assert_eq!(target_with(".drophere", true), Some(Target::Dir(".drophere".into())));
        assert_eq!(target_with(".env", true), None);
        assert_eq!(target_with(".git/x", true), None);
    }

    // Info: (20261219 - Luphia) FR-AN-11、FR-AN-07
    #[test]
    fn loopback_and_cwd_paths() {
        assert_eq!(loopback_port("http://127.0.0.1:5001"), Some(5001));
        assert_eq!(loopback_port("http://localhost:5001/api/v0"), Some(5001));
        assert_eq!(loopback_port("postgres://u:p@localhost:5432/app"), Some(5432));
        assert_eq!(loopback_port("redis://0.0.0.0:6379"), Some(6379));
        assert_eq!(loopback_port("localhost:8080"), Some(8080));
        assert_eq!(loopback_port("http://localhost"), None);
        assert_eq!(loopback_port("http://example.com:5001"), None);
        assert_eq!(loopback_port("a:b://localhost:1"), None);
        assert_eq!(
            cwd_paths("const ROOM = path.join(process.cwd(), 'room');"),
            vec!["room".to_string()]
        );
        assert_eq!(
            cwd_paths("x(process.env.D, path.join(process.cwd(), '.drophere'), path.join(a, 'b'))"),
            vec![".drophere".to_string()]
        );
        assert_eq!(
            cwd_paths("p = os.path.join(os.getcwd(), 'media', 'x')"),
            vec!["media/x".to_string()]
        );
        assert!(cwd_paths("path.join(__dirname, 'x')").is_empty());
    }

    // Info: (20261219 - Luphia) FR-AN-09
    #[test]
    fn build_time_and_varies() {
        assert!(is_build_time("NEXT_PUBLIC_API_URL", false));
        assert!(!is_build_time("NEXT_PUBLIC_", false));
        assert!(!is_build_time("PUBLIC_KEY_PATH", false));
        assert!(is_build_time("PUBLIC_SITE_URL", true));
        assert!(varies_by_env("NEXT_PUBLIC_API_URL"));
        assert!(varies_by_env("VITE_API"));
        assert!(varies_by_env("NEXT_PUBLIC_SITE_ORIGIN"));
        assert!(!varies_by_env("NEXT_PUBLIC_API_KEY"));
        assert!(!varies_by_env("NEXT_PUBLIC_GA_ID"));
    }

    #[test]
    fn apt_names_are_validated() {
        assert!(valid_apt("libgl1"));
        assert!(valid_apt("libatk-bridge2.0-0"));
        assert!(valid_apt("g++"));
        assert!(!valid_apt("ffmpeg && curl evil"));
        assert!(!valid_apt("https://x/y.deb"));
        assert!(!valid_apt("Foo"));
    }
}
