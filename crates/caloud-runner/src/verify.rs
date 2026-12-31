//! Info: (20261219 - Luphia) 驗證（M6，[ADR 0020](../../../docs/adr/0020-verification.md)）：agent 負責的八個階段，逐步回報。
//!
//! Info: (20261219 - Luphia) `fetch` → `build` → `static`（秘密外洩、漏洞、lint）→ `start` → `test` → `smoke` → `logs` → `destroy`；
//! Info: (20261219 - Luphia) `analyze` 與 `report` 由控制面處理。前面的階段失敗時，需要執行環境的階段標為 skipped；
//! Info: (20261219 - Luphia) `destroy` 一定執行（失敗且要求保留時除外）。取消時終止子程序、清除建置與測試容器並銷毀環境。
use crate::build::{self, mask, Log};
use crate::envs::{short, EnvRunner};
use caloud_core::agent::{valid_env_id, AgentMsg, EnvService, Issue, VerifyCmd, VerifySpec};
use caloud_orchestrator::sandbox;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;

/// Info: (20261219 - Luphia) osv-scanner v2.3.0（以 digest 固定）
pub const OSV_IMAGE: &str = "ghcr.io/google/osv-scanner@sha256:6421cdd773a54fad5fd991895b4f3840beba55a2f30a8182185919e13979a2c8";
// Info: (20261227 - Luphia) FR-CI-12 相容已確認的舊版預設；不改寫其他自訂命令。
fn test_command(cmd: &VerifyCmd, locked: bool) -> &str {
    if cmd.image.starts_with("rust:") && cmd.command.trim() == "cargo test --locked || cargo test" {
        if locked {
            "cargo test --locked"
        } else {
            "cargo test"
        }
    } else {
        &cmd.command
    }
}

async fn size_kib(path: &Path) -> Option<u64> {
    let mut du = Command::new("du");
    du.arg("-sk").arg(path).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(15), du.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).split_whitespace().next()?.parse().ok()
}

// Info: (20261227 - Luphia) FR-CI-12 整組回收舊產物，保留套件索引到最後，不遞迴進入指向快取外的連結。
async fn trim_packages(path: &Path, limit: u64) -> Option<(u64, u64)> {
    let before = size_kib(path).await?;
    if before <= limit {
        return Some((before, before));
    }
    let mut items = Vec::new();
    let mut roots = vec![path.to_owned()];
    while let Some(root) = roots.pop() {
        let mut dirs = tokio::fs::read_dir(&root).await.ok()?;
        while let Some(item) = dirs.next_entry().await.ok()? {
            let meta = tokio::fs::symlink_metadata(item.path()).await.ok()?;
            if root == path && item.file_name() == "target" && meta.is_dir() {
                roots.push(item.path());
                continue;
            }
            let downloads = matches!(item.file_name().to_str(), Some("cargo" | "npm" | "pnpm"));
            items.push((downloads, meta.modified().ok(), item.path(), meta.is_dir()));
        }
    }
    items.sort_unstable();
    let mut remaining = before;
    for (_, _, entry, dir) in items {
        if remaining <= limit {
            break;
        }
        let removed = if dir {
            tokio::fs::remove_dir_all(&entry).await
        } else {
            tokio::fs::remove_file(&entry).await
        };
        if removed.is_ok() {
            remaining = size_kib(path).await?;
        }
    }
    Some((before, remaining))
}

/// Info: (20261219 - Luphia) 測試、lint 的逾時
pub const TEST_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Info: (20261219 - Luphia) 漏洞掃描的逾時
const SCAN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Info: (20261219 - Luphia) log 關鍵字（區分大小寫的子字串）
const LOG_PATTERNS: &[&str] = &[
    "panic",
    "FATAL",
    "Unhandled",
    "UnhandledPromiseRejection",
    "Traceback (most recent call last)",
    "ECONNREFUSED",
    "Segmentation fault",
    "OutOfMemory",
    "out of memory",
];
const MAX_LOG_ISSUES: usize = 20;

/// Info: (20261229 - Luphia) 容器狀態（M9-40）
#[derive(Debug, Clone, PartialEq, Eq)]
struct ContainerState {
    name: String,
    restarts: u32,
    code: String,
    status: String,
}

impl ContainerState {
    /// Info: (20261229 - Luphia) `docker inspect -f '{{.Name}} {{.RestartCount}} {{.State.ExitCode}} {{.State.Status}}'` 的一行
    fn parse(line: &str) -> Option<Self> {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [name, restarts, code, status] = parts[..] else { return None };
        Some(Self {
            name: name.trim_start_matches('/').to_string(),
            restarts: restarts.parse().unwrap_or(0),
            code: code.to_string(),
            status: status.to_string(),
        })
    }

    fn exited(&self) -> bool {
        self.status == "exited" && self.code != "0"
    }

    fn troubled(&self) -> bool {
        self.restarts > 0 || self.exited()
    }

    /// Info: (20261229 - Luphia) 「重啟 9 次、結束碼 1」
    fn summary(&self) -> String {
        let mut parts = vec![];
        if self.restarts > 0 {
            parts.push(format!("重啟 {} 次", self.restarts));
        }
        if self.code != "0" {
            parts.push(format!("結束碼 {}", self.code));
        }
        parts.push(format!("狀態 {}", self.status));
        parts.join("、")
    }
}

/// Info: (20261229 - Luphia) 容器輸出附在問題說明的行數與字數（說明上限 1000 字）
const CONTAINER_LOG_LINES: usize = 50;
const CONTAINER_DETAIL_LINES: usize = 20;
const CONTAINER_DETAIL_CHARS: usize = 900;

/// Info: (20261229 - Luphia) `docker compose logs` 中屬於這個容器的行（去掉「web-1 | 」前綴）；
/// 前綴是服務與序號，容器名稱為 `<project>-<服務>-<序號>`。多個前綴都吻合時（`web-1` 與 `b-web-1`）取最長的
fn container_lines<'t>(logs: &'t str, container: &str) -> Vec<&'t str> {
    let split = |l: &'t str| l.split_once(" | ").map(|(p, m)| (p.trim(), m));
    let matches = |p: &str| !p.is_empty() && (container == p || container.ends_with(&format!("-{p}")));
    let Some(best) = logs
        .lines()
        .filter_map(split)
        .map(|(p, _)| p)
        .filter(|p| matches(p))
        .max_by_key(|p| p.len())
    else {
        return vec![];
    };
    logs.lines().filter_map(split).filter(|(p, _)| *p == best).map(|(_, m)| m).collect()
}

/// Info: (20261229 - Luphia) 最後幾行，總長不超過 `max_chars`（從最舊的行開始捨去）
fn tail_detail(lines: &[&str], max_lines: usize, max_chars: usize) -> String {
    let mut tail: Vec<&str> = lines[lines.len().saturating_sub(max_lines)..].to_vec();
    while tail.len() > 1 && tail.iter().map(|l| l.chars().count() + 1).sum::<usize>() > max_chars {
        tail.remove(0);
    }
    let text = tail.join("\n");
    if text.chars().count() > max_chars {
        text.chars().skip(text.chars().count() - max_chars).collect()
    } else {
        text
    }
}

/// Info: (20261229 - Luphia) 重啟或異常結束的容器在問題說明附上的輸出
fn container_detail(state: &ContainerState, logs: &str) -> String {
    let lines = container_lines(logs, &state.name);
    if lines.is_empty() {
        format!("{}；容器沒有任何輸出，請確認啟動指令（CMD／entrypoint）。", state.summary())
    } else {
        format!(
            "{}；最後的輸出：\n{}",
            state.summary(),
            tail_detail(&lines, CONTAINER_DETAIL_LINES, CONTAINER_DETAIL_CHARS)
        )
    }
}

/// Info: (20261219 - Luphia) 回報工具
struct Report<'a> {
    tx: &'a UnboundedSender<AgentMsg>,
    id: &'a str,
    secrets: Vec<String>,
    /// Info: (20261219 - Luphia) 目前為止是否有 Blocker／High
    bad: bool,
    /// Info: (20261219 - Luphia) 有 Blocker／High 的階段
    bad_stages: std::collections::HashSet<String>,
    /// Info: (20261219 - Luphia) 這次的 checkout：問題附上程式碼片段（ADR 0028）
    repo: Option<std::path::PathBuf>,
}

/// Info: (20261219 - Luphia) 片段前後行數與上限
const SNIPPET_CONTEXT: u32 = 5;
const SNIPPET_MAX: usize = 2048;

/// Info: (20261219 - Luphia) 問題所在行前後的程式碼（附行號、遮蔽秘密）；路徑超出儲存庫、符號連結或超過 1 MB 時為 None
pub(crate) fn snippet(repo: &Path, file: &str, line: u32, secrets: &[String]) -> Option<String> {
    let rel = Path::new(file);
    if file.is_empty() || line == 0 || rel.is_absolute() || rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    let path = repo.join(rel);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return None;
    }
    let root = std::fs::canonicalize(repo).ok()?;
    if !std::fs::canonicalize(&path).ok()?.starts_with(&root) {
        return None;
    }
    let text = String::from_utf8_lossy(&std::fs::read(&path).ok()?).into_owned();
    let from = line.saturating_sub(SNIPPET_CONTEXT).max(1);
    let mut out = String::new();
    for (i, l) in text.lines().enumerate() {
        let n = i as u32 + 1;
        if n < from {
            continue;
        }
        if n > line + SNIPPET_CONTEXT {
            break;
        }
        let l: String = l.chars().take(200).collect();
        let l = mask(&crate::secrets::mask_line(&l), secrets);
        let row = format!("{}{n:>5} | {l}\n", if n == line { ">" } else { " " });
        if out.len() + row.len() > SNIPPET_MAX {
            break;
        }
        out.push_str(&row);
    }
    (!out.is_empty()).then_some(out)
}

impl Report<'_> {
    fn stage(&self, stage: &str, status: &str) {
        let _ = self.tx.send(AgentMsg::VerifyStage {
            id: self.id.into(),
            stage: stage.into(),
            status: status.into(),
        });
    }

    fn issue(&mut self, mut i: Issue) {
        if matches!(i.severity.as_str(), "blocker" | "high") {
            self.bad = true;
            self.bad_stages.insert(i.stage.clone());
        }
        // Info: (20261219 - Luphia) 秘密外洩的問題不附片段（ADR 0028）
        i.snippet = match (&self.repo, &i.file, i.line) {
            (Some(repo), Some(f), Some(l)) if !i.rule.starts_with("secret/") => snippet(repo, f, l, &self.secrets),
            _ => None,
        };
        i.title = mask(&i.title, &self.secrets).chars().take(200).collect();
        i.detail = mask(&i.detail, &self.secrets).chars().take(1000).collect();
        let _ = self.tx.send(AgentMsg::VerifyIssue {
            id: self.id.into(),
            issue: i,
        });
    }

    /// Info: (20261219 - Luphia) 依這個階段是否有 Blocker／High 回報結果
    fn finish(&self, stage: &str) {
        self.stage(stage, if self.bad_stages.contains(stage) { "failed" } else { "passed" });
    }

    fn simple(&mut self, severity: &str, stage: &str, rule: &str, title: impl Into<String>, detail: impl Into<String>) {
        self.issue(Issue {
            severity: severity.into(),
            stage: stage.into(),
            rule: rule.into(),
            title: title.into(),
            detail: detail.into(),
            file: None,
            line: None,
            snippet: None,
        });
    }
}

/// Info: (20261219 - Luphia) CVSS 分數 → 等級（ADR 0020）
pub fn cvss_severity(score: &str) -> &'static str {
    match score.trim().parse::<f32>() {
        Ok(s) if s >= 9.0 => "high",
        Ok(s) if s >= 7.0 => "medium",
        _ => "low",
    }
}

/// Info: (20261219 - Luphia) osv-scanner `--format json` → 問題
pub fn parse_osv(json: &str) -> Vec<Issue> {
    osv_issues(json, &Default::default())
}

type PackageSet = std::collections::BTreeSet<(String, String)>;

// Info: (20261227 - Luphia) FR-CI-12 本機套件不屬於 crates.io，同名同版若也有外部來源仍保留告警。
fn local_packages(lock: &str) -> PackageSet {
    #[derive(serde::Deserialize)]
    struct Lock {
        package: Vec<Package>,
    }
    #[derive(serde::Deserialize)]
    struct Package {
        name: String,
        version: String,
        source: Option<String>,
        checksum: Option<String>,
    }
    let Ok(lock) = toml::from_str::<Lock>(lock) else {
        return PackageSet::new();
    };
    let mut local = PackageSet::new();
    let mut external = PackageSet::new();
    for p in lock.package {
        let dest = if p.source.is_some() || p.checksum.is_some() {
            &mut external
        } else {
            &mut local
        };
        dest.insert((p.name, p.version));
    }
    local.retain(|k| !external.contains(k));
    local
}

fn osv_issues(json: &str, local: &PackageSet) -> Vec<Issue> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return vec![];
    };
    let mut out = Vec::new();
    for r in v["results"].as_array().into_iter().flatten() {
        let path = r["source"]["path"].as_str().unwrap_or_default();
        let file = path.strip_prefix("/src/").unwrap_or(path).to_string();
        for p in r["packages"].as_array().into_iter().flatten() {
            let name = p["package"]["name"].as_str().unwrap_or("?");
            let version = p["package"]["version"].as_str().unwrap_or("?");
            if file == "Cargo.lock" && p["package"]["ecosystem"] == "crates.io" && local.contains(&(name.to_owned(), version.to_owned())) {
                continue;
            }
            for g in p["groups"].as_array().into_iter().flatten() {
                let ids: Vec<&str> = g["ids"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
                let Some(id) = ids.first() else { continue };
                let summary = p["vulnerabilities"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|x| x["id"].as_str() == Some(id))
                    .and_then(|x| x["summary"].as_str())
                    .unwrap_or_default();
                let aliases: Vec<&str> = g["aliases"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
                let score = g["max_severity"].as_str().unwrap_or_default();
                out.push(Issue {
                    severity: cvss_severity(score).into(),
                    stage: "static".into(),
                    rule: format!("vuln/{id}"),
                    title: format!("{name}@{version} 有已知漏洞 {id}"),
                    detail: format!(
                        "{summary}{}{}",
                        if score.is_empty() {
                            String::new()
                        } else {
                            format!("（CVSS {score}）")
                        },
                        if aliases.is_empty() {
                            String::new()
                        } else {
                            format!(" 別名：{}", aliases.join("、"))
                        }
                    ),
                    file: (!file.is_empty()).then_some(file.clone()),
                    line: None,
                    snippet: None,
                });
            }
        }
    }
    out
}

/// Info: (20261219 - Luphia) 把 log 行正規化（去掉時間、數字），相同的行只算一次
fn normalize(line: &str) -> String {
    line.chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Info: (20261219 - Luphia) `compose logs` 的輸出 → 問題（ADR 0020 `logs` 階段）
pub fn scan_logs(text: &str) -> Vec<Issue> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for l in text.lines() {
        let Some(p) = LOG_PATTERNS.iter().find(|p| l.contains(*p)) else {
            continue;
        };
        let (svc, msg) = match l.split_once(" | ") {
            Some((s, m)) => (s.trim().rsplit_once('-').map(|(a, _)| a).unwrap_or(s.trim()).to_string(), m.trim()),
            None => (String::new(), l.trim()),
        };
        if !seen.insert(normalize(msg)) {
            continue;
        }
        out.push(Issue {
            severity: "medium".into(),
            stage: "logs".into(),
            rule: format!("logs/{}", p.to_ascii_lowercase().replace(' ', "-")),
            title: if svc.is_empty() {
                format!("log 出現 `{p}`")
            } else {
                format!("`{svc}` 的 log 出現 `{p}`")
            },
            detail: msg.chars().take(300).collect(),
            file: None,
            line: None,
            snippet: None,
        });
        if out.len() >= MAX_LOG_ISSUES {
            break;
        }
    }
    out
}

/// Info: (20261219 - Luphia) HTTP/1.1 GET，回傳狀態碼
async fn http_status(target: &str, path: &str) -> Option<u16> {
    http_status_at(target, path, "localhost").await
}

// Info: (20261231 - Luphia) FR-ENV-25 Probe the candidate directly without following redirects.
pub(crate) async fn http_status_at(target: &str, path: &str, host: &str) -> Option<u16> {
    if !path.starts_with('/')
        || path.starts_with("//")
        || host.is_empty()
        || path.bytes().chain(host.bytes()).any(|b| b.is_ascii_control() || b == b' ')
    {
        return None;
    }
    let job = async {
        let mut c = tokio::net::TcpStream::connect(target).await.ok()?;
        c.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Caloud-Verify\r\nConnection: close\r\n\r\n").as_bytes())
            .await
            .ok()?;
        let mut buf = [0u8; 13];
        let mut n = 0;
        while n < buf.len() {
            let k = c.read(&mut buf[n..]).await.ok()?;
            if k == 0 {
                break;
            }
            n += k;
        }
        let head = std::str::from_utf8(&buf[..n]).ok()?;
        if !matches!(head.get(..9)?, "HTTP/1.1 " | "HTTP/1.0 ") || !matches!(buf.get(12)?, b' ' | b'\r') {
            return None;
        }
        head.get(9..12)?.parse().ok()
    };
    tokio::time::timeout(Duration::from_secs(10), job).await.ok().flatten()
}

impl EnvRunner {
    /// Info: (20261219 - Luphia) 取消進行中的驗證
    pub fn cancel_verify(&self, id: &str) {
        if let Some(tx) = self.runs.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
            let _ = tx.send(true);
        }
    }

    /// Info: (20261219 - Luphia) 執行驗證並逐步回報；一定以 `VerifyDone` 結束
    pub async fn verify(&self, spec: &VerifySpec, tx: &UnboundedSender<AgentMsg>) {
        let env_id = spec.env.id.clone();
        let marker = self.verify_marker(&env_id);
        let done = |error: Option<String>, kept: bool| {
            if !kept {
                let _ = std::fs::remove_file(&marker);
            }
            // Info: (20261219 - Luphia) ADR 0021：建置與沙箱的用量在結束前回報
            self.send_usage(Some(tx), "verify", &env_id, &spec.id);
            let _ = tx.send(AgentMsg::VerifyDone {
                id: spec.id.clone(),
                error,
                kept,
            });
        };
        if !valid_env_id(&env_id) || spec.env.subnet_index > sandbox::MAX_ALLOC_INDEX || spec.env.source.is_none() {
            return done(Some("驗證規格錯誤。".into()), false);
        }
        // Info: (20261219 - Luphia) ADR 0018 補充：agent 中途重新啟動時，啟動後據此清除這個驗證環境
        if let Some(d) = marker.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(&marker, &spec.id);
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        self.runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(spec.id.clone(), cancel_tx);
        let mut rep = Report {
            tx,
            id: &spec.id,
            secrets: spec.env.vars.iter().map(|v| v.value.clone()).collect(),
            bad: false,
            bad_stages: Default::default(),
            repo: None,
        };
        // Info: (20261220 - Luphia) FR-CI-09 同專案驗證序列使用 BuildKit 與套件快取，取消後等舊容器清除才交棒。
        let trusted = spec.env.source.as_ref().and_then(crate::artifacts::permission);
        let mut lease = None;
        let result = tokio::select! {
            r = async {
                if let Some(c)=trusted{
                    lease=Some(self.lock(&c.scope).lock_owned().await);
                    let root=self.cache_home(&c.scope);
                    let _=tokio::fs::create_dir_all(&root).await;
                    let _=tokio::fs::write(root.join("used"),[]).await;
                }
                self.pipeline(spec, &mut rep).await
            } => Some(r),
            _ = cancel_rx.wait_for(|c| *c) => None,
        };
        self.runs.lock().unwrap_or_else(|e| e.into_inner()).remove(&spec.id);
        // Info: (20261219 - Luphia) FR-CI-08：取消與正常結束共用清理，確認網路消失前保留環境供重試。
        let err = match result {
            None => Some("已取消".into()),
            Some(err) if (rep.bad || err.is_some()) && spec.keep_on_failure => {
                rep.stage("destroy", "skipped");
                let _ = tokio::fs::remove_dir_all(self.builds_dir(&env_id)).await;
                return done(err, true);
            }
            Some(err) => err,
        };
        if !rep.bad && err.is_none() && trusted.is_some() {
            if let Some(src) = &spec.env.source {
                let mut log = Log::new(Some(tx), &spec.id, "report")
                    .for_verify(Some(&spec.id))
                    .masking(&rep.secrets);
                if self.save_verified(src, &spec.id, &env_id, &mut log).await.is_err() {
                    log.line("▶ 本次沒有可保存的驗證映像，部署時將重建");
                }
            }
        }
        rep.stage("destroy", "running");
        self.remove_named(&env_id).await;
        if let AgentMsg::EnvStatus { status, error, .. } = self.destroy(&env_id).await {
            if status == "destroyed" {
                rep.stage("destroy", "passed");
                return done(err, false);
            }
            rep.stage("destroy", "failed");
            rep.simple(
                "blocker",
                "destroy",
                "destroy/failed",
                "驗證環境銷毀失敗",
                error.unwrap_or_default(),
            );
        }
        done(err.or_else(|| Some("驗證環境銷毀失敗".into())), true);
    }

    /// Info: (20261219 - Luphia) 建置與測試容器（逾時或取消時 CLI 已終止，容器要另外移除）
    async fn remove_named(&self, env_id: &str) {
        for prefix in [
            format!("caloud-build-{env_id}-"),
            format!("caloud-test-{env_id}-"),
            format!("caloud-osv-{env_id}"),
        ] {
            if let Ok(ids) = self
                .docker(&["ps", "-aq", "--filter", &format!("name={prefix}")], Duration::from_secs(30))
                .await
            {
                let mut args = vec!["rm", "-f"];
                args.extend(ids.split_whitespace());
                if args.len() > 2 {
                    let _ = self.docker(&args, Duration::from_secs(60)).await;
                }
            }
        }
    }

    /// Info: (20261219 - Luphia) 回傳 Err 表示流程本身出錯（不是問題）
    async fn pipeline(&self, spec: &VerifySpec, rep: &mut Report<'_>) -> Option<String> {
        let env = &spec.env;
        let src = env.source.as_ref()?;
        let tx = rep.tx;
        let id = spec.id.as_str();
        let send_stage = |s: &str| {
            let (stage, status) = match s {
                "fetch" => ("fetch", "running"),
                "build" => {
                    let _ = tx.send(AgentMsg::VerifyStage {
                        id: id.into(),
                        stage: "fetch".into(),
                        status: "passed".into(),
                    });
                    ("build", "running")
                }
                _ => return,
            };
            let _ = tx.send(AgentMsg::VerifyStage {
                id: id.into(),
                stage: stage.into(),
                status: status.into(),
            });
        };
        let work = self.builds_dir(&env.id);
        let repo = work.join("src");
        let built = {
            let _guard_lock = self.lock(&env.id);
            let guard = _guard_lock.lock().await;
            let r = self.build_source_with(env, src, Some(tx), &send_stage, Some(id)).await;
            drop(guard);
            r
        };
        let have_src = tokio::fs::try_exists(&repo).await.unwrap_or(false);
        if have_src {
            rep.repo = Some(repo.clone());
        }
        let compose = match built {
            Ok((compose, services)) => {
                rep.stage("build", "passed");
                Some((compose, services))
            }
            Err((st, e)) => {
                rep.stage(st, "failed");
                let title = if st == "fetch" { "無法取得原始碼" } else { "建置失敗" };
                rep.simple("blocker", st, &format!("{st}/failed"), title, short(&e.to_string()));
                if st == "fetch" {
                    for s in ["build", "static", "start", "test", "smoke", "logs"] {
                        rep.stage(s, "skipped");
                    }
                    return None;
                }
                None
            }
        };

        // Info: (20261219 - Luphia) static：秘密外洩、漏洞、lint（只需要原始碼）
        if have_src {
            rep.stage("static", "running");
            let r = repo.clone();
            let mut log = Log::new(Some(tx), id, "static").for_verify(Some(id));
            // Info: (20261220 - Luphia) FR-CI-09 唯讀掃描同步啟動，兩者均完成後才進下一階段。
            let (found, ()) = tokio::join!(
                tokio::task::spawn_blocking(move || crate::secrets::scan(&r)),
                self.osv(spec, &repo, rep, &mut log)
            );
            let found = match found {
                Ok(issues) => issues,
                Err(_) => {
                    rep.simple("blocker", "static", "scan/failed", "秘密掃描無法完成", String::new());
                    vec![]
                }
            };
            log.line(&format!("秘密外洩掃描：{} 項", found.len()));
            for i in found {
                rep.issue(i);
            }
            if let Some(lint) = &spec.lint {
                match self.sandbox(spec, "lint", lint, &repo, "static", tx).await {
                    Ok(()) => log.line("lint 通過"),
                    Err(e) => rep.simple("high", "static", "lint/failed", "lint 未通過", e),
                }
            }
            rep.finish("static");
        } else {
            rep.stage("static", "skipped");
        }

        // Info: (20261219 - Luphia) start
        let mut services: Vec<EnvService> = vec![];
        let started = match &compose {
            Some((yaml, built)) => {
                rep.stage("start", "running");
                let names = crate::envs::inject_names(env);
                let inject: Vec<(String, Vec<String>)> = built.iter().map(|s| (s.clone(), names.clone())).collect();
                // Info: (20261226 - Luphia) FR-CI-11 發布前任務成功才啟動常駐服務。保留 compose 供失敗時清理。
                let mut log = Log::new(Some(tx), id, "start").for_verify(Some(id)).masking(&rep.secrets);
                let mut releasing = !env.release.is_empty();
                let result = async {
                    if releasing {
                        self.prepare(env, yaml, &inject, false).await?;
                        self.run_release(env, false, &mut log).await?;
                        releasing = false;
                    }
                    self.deploy_with_subnet(env, yaml, &inject, Some(tx)).await
                }
                .await;
                match result {
                    Ok(s) => {
                        services = s;
                        rep.stage("start", "passed");
                        true
                    }
                    Err(e) => {
                        rep.stage("start", "failed");
                        let detail = short(&e.to_string());
                        let (rule, title) = if detail.contains("infra/network_pool_overlap") {
                            ("infra/network_pool_overlap", "平台網段衝突，無法建立驗證環境")
                        } else if releasing {
                            ("release/failed", "發布前任務失敗")
                        } else {
                            ("start/failed", "服務無法啟動")
                        };
                        for line in detail.lines() {
                            log.line(line);
                        }
                        rep.simple("blocker", "start", rule, title, detail);
                        false
                    }
                }
            }
            None => {
                rep.stage("start", "skipped");
                false
            }
        };

        // Info: (20261219 - Luphia) test（只需要原始碼；測試失敗不略過 smoke 與 logs）
        match (&spec.test, have_src) {
            (Some(t), true) => {
                rep.stage("test", "running");
                match self.sandbox(spec, "test", t, &repo, "test", tx).await {
                    Ok(()) => rep.stage("test", "passed"),
                    Err(e) => {
                        rep.stage("test", "failed");
                        if e.contains("error while loading shared libraries") || e.contains("Failed to launch the browser process") {
                            rep.simple("high", "test", "test/browser", "測試瀏覽器無法啟動", e);
                        } else {
                            rep.simple("high", "test", "test/failed", format!("專案測試未通過（{}）", t.command), e);
                        }
                    }
                }
            }
            (None, true) => {
                rep.stage("test", "skipped");
                rep.simple(
                    "low",
                    "test",
                    "test/none",
                    "沒有偵測到專案測試",
                    "可在 package.json 加上 test 指令，或以 .caloud/verify.yml 指定。",
                );
            }
            _ => rep.stage("test", "skipped"),
        }

        if !started {
            rep.stage("smoke", "skipped");
            rep.stage("logs", "skipped");
            return None;
        }

        // Info: (20261219 - Luphia) smoke
        rep.stage("smoke", "running");
        let ip = services.iter().find(|s| s.name == env.public_service).map(|s| s.ip.clone());
        let target = self
            .smoke_target
            .clone()
            .or_else(|| ip.map(|ip| format!("{ip}:{}", spec.public_port)));
        let mut log = Log::new(Some(tx), id, "smoke").for_verify(Some(id));
        match target {
            None => rep.simple("blocker", "smoke", "smoke/no-service", "找不到對外服務", env.public_service.clone()),
            Some(target) => {
                let paths = if spec.smoke.is_empty() {
                    vec!["/".to_string()]
                } else {
                    spec.smoke.clone()
                };
                for (i, p) in paths.iter().enumerate() {
                    // Info: (20261219 - Luphia) 第一個路徑最多等 30 秒（服務可能仍在初始化）
                    let mut code = http_status(&target, p).await;
                    if i == 0 {
                        for _ in 0..5 {
                            if code.is_some() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_secs(5)).await;
                            code = http_status(&target, p).await;
                        }
                    }
                    match code {
                        None => {
                            // Info: (20261229 - Luphia) 說明對外服務是否在重啟（M9-40）
                            let mut detail = format!("服務 `{}` 沒有回應 HTTP", env.public_service);
                            let prefix = format!("-{}-", env.public_service);
                            if let Some(c) = self
                                .container_states(env)
                                .await
                                .into_iter()
                                .find(|c| c.name.contains(&prefix) && c.troubled())
                            {
                                detail.push_str(&format!("；容器 `{}` {}，輸出見 logs 階段", c.name, c.summary()));
                            }
                            rep.simple("blocker", "smoke", "smoke/no-response", format!("`{p}` 沒有回應"), detail)
                        }
                        Some(c) if c >= 500 => rep.simple("high", "smoke", "smoke/5xx", format!("`{p}` 回應 {c}"), String::new()),
                        Some(c @ 300..=399) => {
                            log.line(&format!("GET {p} → {c}"));
                            rep.simple(
                                "low",
                                "smoke",
                                "smoke/redirect",
                                format!("入口 {p} 回應 {c}"),
                                "僅驗證入口回應，未檢查轉址後的功能。",
                            );
                        }
                        Some(c) => log.line(&format!("GET {p} → {c}")),
                    }
                }
            }
        }
        rep.finish("smoke");

        // Info: (20261219 - Luphia) logs
        rep.stage("logs", "running");
        let out = self
            .compose(&env.id, &["logs", "--no-color", "--tail", "2000"], Duration::from_secs(60))
            .await
            .unwrap_or_default();
        self.check_containers(env, rep, &out, tx, id).await;
        for i in scan_logs(&out) {
            rep.issue(i);
        }
        rep.finish("logs");
        None
    }

    /// Info: (20261219 - Luphia) 環境內各容器的重啟次數與結束狀態
    async fn container_states(&self, env: &caloud_core::agent::EnvSpec) -> Vec<ContainerState> {
        let Ok(ids) = self.compose(&env.id, &["ps", "-aq"], Duration::from_secs(30)).await else {
            return vec![];
        };
        let mut out = vec![];
        for cid in ids.split_whitespace() {
            let fmt = "{{.Name}} {{.RestartCount}} {{.State.ExitCode}} {{.State.Status}}";
            if let Some(c) = self
                .docker(&["inspect", "-f", fmt, cid], Duration::from_secs(30))
                .await
                .ok()
                .and_then(|o| ContainerState::parse(&o))
            {
                out.push(c);
            }
        }
        out
    }

    /// Info: (20261219 - Luphia) 容器重啟或以非 0 結束；M9-40 起問題說明附上該容器最後的輸出，
    /// logs 階段紀錄寫入最後 50 行，不必另外重現就能看到原因
    async fn check_containers(
        &self,
        env: &caloud_core::agent::EnvSpec,
        rep: &mut Report<'_>,
        logs: &str,
        tx: &UnboundedSender<AgentMsg>,
        id: &str,
    ) {
        let mut log = Log::new(Some(tx), id, "logs").for_verify(Some(id)).masking(&rep.secrets);
        for c in self.container_states(env).await.into_iter().filter(ContainerState::troubled) {
            let detail = container_detail(&c, logs);
            if c.restarts > 0 {
                rep.simple(
                    "high",
                    "logs",
                    "logs/restart",
                    format!("`{}` 重啟了 {} 次", c.name, c.restarts),
                    detail.clone(),
                );
            }
            if c.exited() {
                rep.simple("high", "logs", "logs/exit", format!("`{}` 以 {} 結束", c.name, c.code), detail);
            }
            let lines = container_lines(logs, &c.name);
            log.line(&format!(
                "▶ {}：{}；最後 {} 行輸出",
                c.name,
                c.summary(),
                lines.len().min(CONTAINER_LOG_LINES)
            ));
            if lines.is_empty() {
                log.line("（容器沒有任何輸出）");
            }
            for l in &lines[lines.len().saturating_sub(CONTAINER_LOG_LINES)..] {
                log.line(l);
            }
        }
    }

    /// Info: (20261219 - Luphia) 漏洞掃描（osv-scanner，gVisor）
    async fn osv(&self, spec: &VerifySpec, repo: &Path, rep: &mut Report<'_>, log: &mut Log<'_>) {
        let work = self.builds_dir(&spec.env.id);
        let resolv = work.join("resolv.conf");
        let _ = tokio::fs::write(&resolv, sandbox::resolv_conf(&self.dns)).await;
        let name = format!("caloud-osv-{}", spec.env.id);
        let limits = spec.env.build.unwrap_or_default().fit(build::host_cpus());
        let started = std::time::Instant::now();
        let args = [
            "run".to_string(),
            "--rm".into(),
            "--name".into(),
            name.clone(),
            "--runtime".into(),
            "runsc".into(),
            "--network".into(),
            build::BUILD_NETWORK.into(),
            "--cpus".into(),
            limits.cpus.min(2).to_string(),
            "--memory".into(),
            format!("{}m", limits.memory_mb.min(4096)),
            "-v".into(),
            format!("{}:/etc/resolv.conf:ro", resolv.display()),
            "-v".into(),
            format!("{}:/src:ro", repo.display()),
            self.osv_image.clone(),
            "scan".into(),
            "source".into(),
            "-r".into(),
            "/src".into(),
            "--format".into(),
            "json".into(),
        ];
        let mut c = Command::new(&self.docker_bin);
        c.args(&args).stdin(Stdio::null()).kill_on_drop(true);
        let out = tokio::time::timeout(SCAN_TIMEOUT, c.output()).await;
        self.add_usage(&spec.env.id, started.elapsed());
        match out {
            Ok(Ok(out)) => {
                // Info: (20261219 - Luphia) 0：沒有漏洞；1：有漏洞；128：沒有可掃描的套件
                let code = out.status.code().unwrap_or(-1);
                // Info: (20261227 - Luphia) FR-CI-12 只讀取有界、非符號連結的根鎖檔。
                let lock = repo.join("Cargo.lock");
                let local = if tokio::fs::symlink_metadata(&lock)
                    .await
                    .is_ok_and(|m| m.is_file() && m.len() <= 4 * 1024 * 1024)
                {
                    local_packages(&tokio::fs::read_to_string(lock).await.unwrap_or_default())
                } else {
                    PackageSet::new()
                };
                let found = osv_issues(&String::from_utf8_lossy(&out.stdout), &local);
                if code == 0 || code == 1 || code == 128 {
                    log.line(&format!("相依套件漏洞掃描：{} 項", found.len()));
                } else {
                    log.line(&format!("漏洞掃描失敗（{code}）：{}", short(&String::from_utf8_lossy(&out.stderr))));
                    rep.simple(
                        "low",
                        "static",
                        "vuln/scan-failed",
                        "相依套件漏洞掃描失敗",
                        short(&String::from_utf8_lossy(&out.stderr)),
                    );
                }
                for i in found {
                    rep.issue(i);
                }
            }
            _ => {
                let _ = self.docker(&["rm", "-f", &name], Duration::from_secs(30)).await;
                rep.simple("low", "static", "vuln/scan-failed", "相依套件漏洞掃描逾時", String::new());
            }
        }
    }

    /// Info: (20261219 - Luphia) 在 gVisor 測試沙箱中執行指令；失敗時回傳最後幾行輸出
    async fn sandbox(
        &self,
        spec: &VerifySpec,
        kind: &str,
        cmd: &VerifyCmd,
        repo: &Path,
        stage: &'static str,
        tx: &UnboundedSender<AgentMsg>,
    ) -> Result<(), String> {
        let env_id = &spec.env.id;
        let work = self.builds_dir(env_id);
        // Info: (20261219 - Luphia) 可寫的原始碼副本，避免影響下一個沙箱
        let copy = work.join(format!("{kind}-src"));
        let _ = tokio::fs::remove_dir_all(&copy).await;
        let cp = Command::new("cp")
            .arg("-a")
            .arg(repo)
            .arg(&copy)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|e| e.to_string())?;
        if !cp.status.success() {
            return Err("無法準備原始碼副本".into());
        }
        let resolv = work.join("resolv.conf");
        let _ = tokio::fs::write(&resolv, sandbox::resolv_conf(&self.dns)).await;
        let name = format!("caloud-test-{env_id}-{kind}");
        let limits = spec.env.build.unwrap_or_default().fit(build::host_cpus());
        let (cpus, mem) = (limits.cpus.to_string(), format!("{}m", limits.memory_mb));
        let command = test_command(cmd, copy.join("Cargo.lock").is_file());
        let script = if cmd.setup.trim().is_empty() {
            command.to_owned()
        } else {
            format!("{} && {}", cmd.setup, command)
        };
        // Info: (20261219 - Luphia) ADR 0022：專案有 GPU 服務時，測試與 lint 沙箱也可用 GPU
        let gpu = sandbox::declares_gpu(&spec.env.compose);
        let runtime = if gpu { sandbox::RUNTIME_GPU } else { sandbox::RUNTIME };
        let mut c = Command::new(&self.docker_bin);
        c.args(["run", "--rm", "--name", &name, "--runtime", runtime]);
        if gpu {
            c.args(["--device", sandbox::GPU_DEVICE]);
        }
        // Info: (20261220 - Luphia) FR-CI-09 測試快取只掛在同專案受信任的測試沙箱，PR 保持一次性。
        let rust = cmd.image.starts_with("rust:");
        let cache = spec
            .env
            .source
            .as_ref()
            .and_then(crate::artifacts::permission)
            .filter(|_| matches!(kind, "test" | "lint"))
            .map(|scope| self.cache_home(&scope.scope).join(if rust { "packages-rust" } else { "packages" }));
        if let Some(path) = &cache {
            if tokio::fs::create_dir_all(path).await.is_ok() {
                c.args(["-v", &format!("{}:/caloud-cache", path.display())]);
                if cmd.image.starts_with("rust:") {
                    c.args([
                        "-e",
                        "CARGO_HOME=/caloud-cache/cargo",
                        "-e",
                        "CARGO_TARGET_DIR=/caloud-cache/target",
                    ]);
                } else if cmd.image.starts_with("node:") {
                    c.args([
                        "-e",
                        "npm_config_cache=/caloud-cache/npm",
                        "-e",
                        "npm_config_store_dir=/caloud-cache/pnpm",
                    ]);
                }
            }
        }
        c.args([
            "--network",
            build::BUILD_NETWORK,
            "--cpus",
            &cpus,
            "--memory",
            &mem,
            "--pids-limit",
            "4096",
            "-e",
            "CI=true",
            "-v",
            &format!("{}:/etc/resolv.conf:ro", resolv.display()),
            "-v",
            &format!("{}:/src", copy.display()),
            "-w",
            "/src",
            &cmd.image,
            "sh",
            "-c",
            &script,
        ]);
        let secrets: Vec<String> = spec.env.vars.iter().map(|v| v.value.clone()).collect();
        let mut log = Log::new(Some(tx), &spec.id, stage).for_verify(Some(&spec.id)).masking(&secrets);
        log.line(&format!("$ {script}"));
        let started = std::time::Instant::now();
        let res = tokio::time::timeout(TEST_TIMEOUT, build::run_logged(c, &mut log)).await;
        self.add_usage(env_id, started.elapsed());
        let _ = tokio::fs::remove_dir_all(&copy).await;
        if let Some(path) = cache.filter(|_| res.is_ok()) {
            let gib = if rust { 12 } else { 4 };
            match tokio::time::timeout(Duration::from_secs(40), trim_packages(&path, gib * 1024 * 1024)).await {
                Ok(Some((before, after))) => log.line(&format!("▶ 測試快取 {} → {} MiB，上限 {gib} GiB", before / 1024, after / 1024)),
                _ => log.line("⚠ 測試快取無法計量或回收"),
            }
        }
        match res {
            Err(_) => {
                let _ = self.docker(&["rm", "-f", &name], Duration::from_secs(30)).await;
                Err(format!("超過 {} 分鐘，已中止。", TEST_TIMEOUT.as_secs() / 60))
            }
            Ok(Err(e)) => Err(e.to_string()),
            Ok(Ok(())) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_state_parse_and_summary() {
        let c = ContainerState::parse("/caloud-env-gln49v6b183l9wc8-web-1 9 1 restarting").unwrap();
        assert_eq!(c.name, "caloud-env-gln49v6b183l9wc8-web-1");
        assert!(c.troubled() && !c.exited());
        assert_eq!(c.summary(), "重啟 9 次、結束碼 1、狀態 restarting");
        let ok = ContainerState::parse("/x-db-1 0 0 running").unwrap();
        assert!(!ok.troubled());
        assert!(ContainerState::parse("/x-job-1 0 2 exited").unwrap().exited());
        assert!(ContainerState::parse("bad").is_none());
    }

    #[test]
    fn container_lines_match_service_prefix() {
        let logs = "web-1  | Error: Cannot find module '/app/server.js'\nb-web-1  | other\ndb-1  | ready\nweb-1  |     at Module._resolveFilename\nno prefix line";
        assert_eq!(
            container_lines(logs, "caloud-env-x-web-1"),
            vec!["Error: Cannot find module '/app/server.js'", "    at Module._resolveFilename"]
        );
        assert_eq!(container_lines(logs, "caloud-env-x-b-web-1"), vec!["other"]);
        assert!(container_lines(logs, "caloud-env-x-api-1").is_empty());
    }

    #[test]
    fn tail_detail_keeps_latest_within_limit() {
        let lines: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let d = tail_detail(&refs, 20, 900);
        assert!(d.starts_with("line 11\n") && d.ends_with("line 30"), "{d}");
        let d = tail_detail(&refs, 20, 30);
        assert!(d.ends_with("line 30") && d.chars().count() <= 30, "{d}");
        let long = "x".repeat(2000);
        assert_eq!(tail_detail(&[long.as_str()], 20, 900).chars().count(), 900);
    }

    #[test]
    fn container_detail_includes_output_or_hint() {
        let c = ContainerState::parse("/p-web-1 3 1 restarting").unwrap();
        let d = container_detail(&c, "web-1  | listen EADDRINUSE\n");
        assert!(d.contains("重啟 3 次") && d.contains("listen EADDRINUSE"), "{d}");
        assert!(container_detail(&c, "").contains("沒有任何輸出"));
    }

    // Info: (20261227 - Luphia) FR-CI-12 先回收建置產物，保留下載快取及連結外資料。
    #[cfg(unix)]
    #[tokio::test]
    async fn package_budget_keeps_registry_and_never_follows_links() {
        let base = std::env::temp_dir().join(format!("caloud-trim-{}", std::process::id()));
        let cache = base.join("cache");
        std::fs::create_dir_all(cache.join("cargo")).unwrap();
        std::fs::create_dir_all(cache.join("target")).unwrap();
        std::fs::write(base.join("keep"), "ok").unwrap();
        std::os::unix::fs::symlink(&base, cache.join("target/link")).unwrap();
        std::fs::write(cache.join("target/bin"), vec![7; 512 * 1024]).unwrap();
        let (before, after) = trim_packages(&cache, 128).await.unwrap();
        assert!(before > 128 && after <= 128 && cache.join("cargo").exists() && base.join("keep").exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    // Info: (20261227 - Luphia) FR-CI-12 舊版設定只執行一次測試。
    #[test]
    fn old_plan_never_retries_unlocked() {
        let cmd = VerifyCmd {
            image: "rust:1-bookworm".into(),
            setup: String::new(),
            command: "cargo test --locked || cargo test".into(),
        };
        assert_eq!(test_command(&cmd, true), "cargo test --locked");
        assert_eq!(test_command(&cmd, false), "cargo test");
    }
    use caloud_core::agent::{EnvSource, EnvSpec, EnvValue};

    // Info: (20261227 - Luphia) FR-CI-12 檢查鎖檔、來源及生態，不以名稱忽略告警。
    #[test]
    fn osv_requires_unambiguous_local_source() {
        let report = r#"{"results":[{"source":{"path":"/src/Cargo.lock"},"packages":[{"package":{"name":"clock","version":"1","ecosystem":"crates.io"},"groups":[{"ids":["example"]}]}]}]}"#;
        let lock = "[[package]]\nname='clock'\nversion='1'\n";
        let local = local_packages(lock);
        assert!(osv_issues(report, &local).is_empty());
        assert_eq!(osv_issues(&report.replace("crates.io", "PyPI"), &local).len(), 1);
        assert_eq!(osv_issues(&report.replace("/src/", "/src/nested/"), &local).len(), 1);
        for other in [
            format!("{lock}{lock}source='registry+x'"),
            format!("{lock}checksum='abc'"),
            "invalid".into(),
        ] {
            assert_eq!(osv_issues(report, &local_packages(&other)).len(), 1);
        }
    }

    const OSV_JSON: &str = r#"{"results":[{"source":{"path":"/src/package-lock.json","type":"lockfile"},"packages":[{"package":{"name":"lodash","version":"4.17.20","ecosystem":"npm"},"vulnerabilities":[{"id":"GHSA-35jh-r3h4-6jhm","summary":"Command Injection in lodash"}],"groups":[{"ids":["GHSA-35jh-r3h4-6jhm"],"aliases":["CVE-2021-23337"],"max_severity":"7.2"}]},{"package":{"name":"x","version":"1"},"vulnerabilities":[],"groups":[{"ids":["GHSA-crit"],"aliases":[],"max_severity":"9.8"},{"ids":["GHSA-low"],"aliases":[],"max_severity":""}]}]}]}"#;

    // Info: (20261219 - Luphia) ADR 0028：片段範圍、行號標記、長行截斷、遮蔽、路徑跳脫與符號連結
    #[test]
    fn snippet_extracts_context_safely() {
        let dir = std::env::temp_dir().join(format!("caloud-snip-{}", std::process::id()));
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let body: String = (1..=20)
            .map(|n| match n {
                10 => format!("let token = \"s3cr3t-value\"; {}\n", "x".repeat(300)),
                _ => format!("line {n}\n"),
            })
            .collect();
        std::fs::write(repo.join("src/a.rs"), &body).unwrap();
        std::fs::write(dir.join("outside.txt"), "nope\n").unwrap();
        let s = snippet(&repo, "src/a.rs", 10, &["s3cr3t-value".into()]).unwrap();
        let rows: Vec<&str> = s.lines().collect();
        assert_eq!(rows.len(), 11, "{s}");
        assert!(rows[0].starts_with("     5 | line 5") && rows[5].starts_with(">   10 | "), "{s}");
        assert!(!s.contains("s3cr3t-value") && rows[5].chars().count() < 230, "{s}");
        let s = snippet(&repo, "src/a.rs", 2, &[]).unwrap();
        assert!(s.starts_with("     1 | line 1") && s.lines().count() == 7, "{s}");
        assert!(snippet(&repo, "../outside.txt", 1, &[]).is_none());
        assert!(snippet(&repo, "/etc/passwd", 1, &[]).is_none());
        assert!(snippet(&repo, "src/a.rs", 0, &[]).is_none());
        assert!(snippet(&repo, "missing.rs", 1, &[]).is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("outside.txt"), repo.join("link.txt")).unwrap();
            assert!(snippet(&repo, "link.txt", 1, &[]).is_none());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_osv_and_logs() {
        let v = parse_osv(OSV_JSON);
        let s: Vec<(&str, &str)> = v.iter().map(|i| (i.rule.as_str(), i.severity.as_str())).collect();
        assert_eq!(
            s,
            [
                ("vuln/GHSA-35jh-r3h4-6jhm", "medium"),
                ("vuln/GHSA-crit", "high"),
                ("vuln/GHSA-low", "low")
            ]
        );
        assert_eq!(v[0].file.as_deref(), Some("package-lock.json"));
        assert!(v[0].detail.contains("CVE-2021-23337") && v[0].detail.contains("CVSS 7.2"));
        assert!(parse_osv("not json").is_empty());

        let logs = "web-1  | ready\nweb-1  | Error: connect ECONNREFUSED 10.0.0.1:5432\nweb-1  | Error: connect ECONNREFUSED 10.0.0.2:5432\napi-2  | thread 'main' panicked at x\n";
        let i = scan_logs(logs);
        assert_eq!(i.len(), 2, "數字不同的相同訊息只算一次：{i:?}");
        assert_eq!(i[0].title, "`web` 的 log 出現 `ECONNREFUSED`");
        assert_eq!(i[1].rule, "logs/panic");
    }

    /// Info: (20261219 - Luphia) 替身 docker：依參數決定行為；`TEST_FAIL` 檔存在時測試失敗，`BUILD_FAIL` 時建置失敗
    #[cfg(unix)]
    fn fake(base: &Path) -> (EnvRunner, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("app")).unwrap();
        std::fs::write(repo.join("app/Dockerfile"), "FROM alpine\n").unwrap();
        std::fs::write(repo.join("app/config.js"), format!("const k = 'AKIA{}';\n", "ABCDEFGHIJKLMNOP")).unwrap();
        let log = base.join("docker.log");
        let docker = base.join("docker.sh");
        std::fs::write(
            &docker,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{log}'\n\
                 case \"$*\" in\n\
                 *'down -v'*) if [ -f '{b}/DOWN_FAIL' ]; then exit 1; fi;;\n\
                 *buildctl-daemonless*) [ -f '{b}/BUILD_FAIL' ] && {{ echo 'error: failed to solve' >&2; exit 1; }}; echo '#1 done';;\n\
                 *osv-scanner*) printf '%s' '{osv}'; exit 1;;\n\
                 *caloud-test-*-test*) [ -f '{b}/SLOW' ] && sleep 30; [ -f '{b}/TEST_FAIL' ] && {{ echo '1 failing'; exit 1; }}; echo 'ok 3 tests';;\n\
                 *caloud-test-*-lint*) echo 'lint ok';;\n\
                 *' ps -aq'*) echo c1;;\n\
                 'inspect '*) echo '/web-1 2 0 running';;\n\
                 *' logs '*) echo 'web-1  | FATAL boom';;\n\
                 esac\nexit 0\n",
                log = log.display(),
                b = base.display(),
                osv = OSV_JSON
            ),
        )
        .unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        let git = base.join("git.sh");
        std::fs::write(
            &git,
            format!(
                "#!/bin/sh\ncase \"$*\" in *' checkout '*) cp -R '{repo}/.' \"$2\";; *' rev-parse '*) echo 98b705d0123456789abcdef0123456789abcdef0;; esac\nexit 0\n",
                repo = repo.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut r = EnvRunner::new(docker.display().to_string(), base.join("state"), vec!["1.1.1.1".into()]);
        r.git_bin = git.display().to_string();
        (r, log)
    }

    fn spec(id: &str) -> VerifySpec {
        VerifySpec {
            id: id.into(),
            env: EnvSpec {
                switch_id: String::new(),
                switch_path: String::new(),
                published_ip: String::new(),
                id: "v1v2v3v4v5v6v7v8".into(),
                kind: "verify".into(),
                compose: "services:\n  web:\n    build: ./app\n".into(),
                subnet_index: 7,
                public_service: "web".into(),
                source: Some(EnvSource {
                    cache: None,
                    repo_url: "https://github.com/a/b".into(),
                    commit: "98b705d0123456789abcdef0123456789abcdef0".into(),
                    git_ref: None,
                    compose_dir: String::new(),
                    auth_header: None,
                }),
                build: None,
                release: vec![],
                platform_vars: vec![],
                limits: vec![],
                vars: vec![EnvValue {
                    name: "S".into(),
                    value: "FATAL boom".into(),
                    user: true,
                }],
                strategy: String::new(),
                public_port: 0,
                gpus: vec![],
                prebuilt: vec![],
            },
            public_port: 80,
            test: Some(VerifyCmd {
                image: "node:22-bookworm".into(),
                setup: "npm ci".into(),
                command: "npm test".into(),
            }),
            lint: Some(VerifyCmd {
                image: "node:22-bookworm".into(),
                setup: String::new(),
                command: "npm run lint".into(),
            }),
            smoke: vec!["/".into(), "/boom".into()],
            keep_on_failure: false,
        }
    }

    async fn http_server() -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = l.accept().await {
                let mut buf = [0u8; 256];
                let n = c.read(&mut buf).await.unwrap_or(0);
                let code = if String::from_utf8_lossy(&buf[..n]).contains("/boom") {
                    502
                } else {
                    200
                };
                let _ = c.write_all(format!("HTTP/1.1 {code} X\r\n\r\n").as_bytes()).await;
            }
        });
        addr
    }

    type Collected = (Vec<(String, String)>, Vec<Issue>, Vec<String>, Option<(Option<String>, bool)>);

    fn collect(rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentMsg>) -> Collected {
        let (mut stages, mut issues, mut logs, mut done) = (vec![], vec![], vec![], None);
        while let Ok(m) = rx.try_recv() {
            match m {
                AgentMsg::VerifyStage { stage, status, .. } => stages.push((stage, status)),
                AgentMsg::VerifyIssue { issue, .. } => issues.push(issue),
                AgentMsg::VerifyLog { line, .. } => logs.push(line),
                AgentMsg::VerifyDone { error, kept, .. } => done = Some((error, kept)),
                AgentMsg::BuildUsage { kind, secs, .. } => assert!(kind == "verify" && secs >= 1),
                m => panic!("{m:?}"),
            }
        }
        (stages, issues, logs, done)
    }

    fn final_status(stages: &[(String, String)], s: &str) -> String {
        stages
            .iter()
            .rev()
            .find(|(x, _)| x == s)
            .map(|(_, st)| st.clone())
            .unwrap_or_default()
    }

    // Info: (20261219 - Luphia) FR-CI-08：連續重疊只改配兩次，殘留網路不誤報銷毀成功。
    #[cfg(unix)]
    #[tokio::test]
    async fn overlap_is_bounded_and_cleanup_is_checked() {
        let base = std::env::temp_dir().join(format!("caloud-overlap-{}", std::process::id()));
        let (runner, log) = fake(&base);
        let docker = base.join("docker.sh");
        let script = std::fs::read_to_string(&docker).unwrap();
        std::fs::write(
            &docker,
            script.replacen(
                "case \"$*\" in",
                r#"case "$*" in
            *' up -d --wait '*) echo 'invalid pool request: Pool overlaps with other one on this address space' >&2; exit 1;;
            'network ls --format'*) echo 'caloud-env-v1v2v3v4v5v6v7v8';;"#,
                1,
            ),
        )
        .unwrap();
        let v = spec("overlap");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let observe = async {
            let mut retries = 0;
            let mut blocker = false;
            while let Some(m) = rx.recv().await {
                match m {
                    AgentMsg::SubnetConflict { env_id, attempted, .. } => {
                        retries += 1;
                        assert_eq!(attempted.len(), retries);
                        assert!(retries <= 2);
                        let previous = *attempted.last().unwrap();
                        runner.subnets.resolve(env_id, previous, Some(previous + 1));
                    }
                    AgentMsg::VerifyIssue { issue, .. } if issue.rule == "infra/network_pool_overlap" => {
                        assert_eq!(issue.severity, "blocker");
                        blocker = true;
                    }
                    AgentMsg::VerifyDone { kept, .. } => {
                        assert!(kept && blocker);
                        assert_eq!(retries, 2);
                        return;
                    }
                    _ => {}
                }
            }
            panic!("missing verification result");
        };
        tokio::join!(runner.verify(&v, &tx), observe);
        assert!(runner.verify_marker(&v.env.id).exists());
        let calls = std::fs::read_to_string(log).unwrap();
        assert_eq!(calls.matches(" up -d --wait ").count(), 3);
        assert_eq!(calls.matches("buildctl-daemonless").count(), 1);
        assert!(!calls.contains("prune"));
        assert_eq!(short("Volume Creating\nNetwork failed\nfailed"), "Volume Creating\nNetwork failed");
        let _ = std::fs::remove_dir_all(base);
    }

    // Info: (20261220 - Luphia) FR-CI-09 同工作去重、同節點晉升與跨節點重建。
    #[cfg(unix)]
    #[tokio::test]
    async fn reuse_is_local_and_scoped() {
        let base = std::env::temp_dir().join(format!("caloud-reuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (r, log) = fake(&base);
        let docker = base.join("docker.sh");
        let script = std::fs::read_to_string(&docker).unwrap().replace(
            "case \"$*\" in",
            &format!("case \"$*\" in\n'image inspect --format'*) echo sha256:{};;", "a".repeat(64)),
        );
        std::fs::write(&docker, &script).unwrap();
        let mut v = spec("12345678-1234-1234-1234-123456789abc");
        v.env.compose.push_str("  worker:\n    build: ./app\n");
        v.env.source.as_mut().unwrap().cache = Some(caloud_core::agent::BuildCache {
            scope: "b".repeat(64),
            run: None,
        });
        let src = v.env.source.as_ref().unwrap();
        r.build_source_with(&v.env, src, None, &|_| {}, Some(&v.id)).await.unwrap();
        let exports = || {
            std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .filter(|l| l.contains("type=docker,name="))
                .count()
        };
        assert_eq!(exports(), 1);
        assert!(std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .any(|l| l.starts_with("tag sha256:") && l.contains("worker")));
        r.save_verified(src, &v.id, &v.env.id, &mut Log::new(None, &v.id, "report"))
            .await
            .unwrap();
        let mut src = src.clone();
        src.cache.as_mut().unwrap().run = Some(v.id.clone());
        assert_eq!(r.approved(&src).await.images.len(), 1);
        let mut other = src.clone();
        other.cache.as_mut().unwrap().scope = "c".repeat(64);
        assert!(r.approved(&other).await.images.is_empty());
        v.env.kind = "production".into();
        v.env.id = "abcdefgh12345678".into();
        r.build_source_with(&v.env, &src, None, &|_| {}, None).await.unwrap();
        assert_eq!(exports(), 1);
        let mut remote = EnvRunner::new(r.docker_bin.clone(), base.join("remote"), vec![]);
        remote.git_bin = r.git_bin.clone();
        remote.build_source_with(&v.env, &src, None, &|_| {}, None).await.unwrap();
        assert_eq!(exports(), 2);
        let history = std::fs::read_to_string(&log).unwrap();
        assert!(history.contains(&format!("trusted-{}-sub", "b".repeat(64))));
        assert!(history.contains("17180"));
        let missing = script.replace(
            "case \"$*\" in",
            "case \"$*\" in\n'image inspect --format {{.Id}} sha256:'*) exit 1;;",
        );
        std::fs::write(&docker, missing).unwrap();
        v.env.kind = "verification".into();
        r.build_source_with(&v.env, &src, None, &|_| {}, Some(&v.id)).await.unwrap();
        assert_eq!(exports(), 3);
        assert!(!std::fs::read_to_string(&log).unwrap()[history.len()..].contains("type=image,store=false"));
        std::fs::remove_dir_all(base).unwrap();
    }

    // Info: (20261219 - Luphia) ADR 0020：完整流程；測試失敗仍跑 smoke、logs、destroy；建置失敗略過需要環境的階段；保留環境
    #[cfg(unix)]
    #[tokio::test]
    async fn runs_all_stages_and_reports() {
        let base = std::env::temp_dir().join(format!("caloud-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let (mut r, log) = fake(&base);
        r.smoke_target = Some(http_server().await);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        // Info: (20261226 - Luphia) FR-CI-11 驗證也必須在常駐服務啟動前完成發布任務。
        let mut first = spec("run1");
        first.env.release.push(caloud_core::agent::ReleaseTask {
            service: "web".into(),
            command: Some("migrate".into()),
        });
        r.verify(&first, &tx).await;
        let (stages, issues, logs, done) = collect(&mut rx);
        assert_eq!(done, Some((None, false)));
        for (s, want) in [
            ("fetch", "passed"),
            ("build", "passed"),
            ("static", "failed"),
            ("start", "passed"),
            ("test", "passed"),
            ("smoke", "failed"),
            ("logs", "failed"),
            ("destroy", "passed"),
        ] {
            assert_eq!(final_status(&stages, s), want, "{s}: {stages:?}");
        }
        let rules: Vec<&str> = issues.iter().map(|i| i.rule.as_str()).collect();
        for want in ["secret/aws-access-key", "vuln/GHSA-crit", "smoke/5xx", "logs/restart", "logs/fatal"] {
            assert!(rules.contains(&want), "{want}: {rules:?}");
        }
        // Info: (20261219 - Luphia) 秘密變數的值在 log 與問題中遮蔽
        assert!(issues.iter().all(|i| !i.detail.contains("FATAL boom")), "{issues:?}");
        assert!(logs.iter().any(|l| l.contains("ok 3 tests")), "{logs:?}");
        let d = std::fs::read_to_string(&log).unwrap();
        assert!(
            d.contains("--runtime runsc --network caloud-build") && d.contains("node:22-bookworm sh -c npm ci && npm test"),
            "{d}"
        );
        assert!(d.find("run --rm -T web").unwrap() < d.find(" up -d --wait").unwrap());
        assert_eq!(d.matches("run --rm -T web").count(), 1);
        assert!(d.contains("down -v"), "銷毀環境");

        // Info: (20261219 - Luphia) 測試失敗：High，但 smoke 與 logs 仍執行
        std::fs::write(base.join("TEST_FAIL"), "").unwrap();
        r.verify(&spec("run2"), &tx).await;
        let (stages, issues, _, _) = collect(&mut rx);
        assert_eq!(final_status(&stages, "test"), "failed");
        assert_eq!(final_status(&stages, "smoke"), "failed");
        assert!(issues
            .iter()
            .any(|i| i.rule == "test/failed" && i.severity == "high" && i.detail.contains("1 failing")));
        std::fs::remove_file(base.join("TEST_FAIL")).unwrap();

        // Info: (20261219 - Luphia) 建置失敗：Blocker；static 與 test 仍執行；start、smoke、logs 略過；保留環境
        std::fs::write(base.join("BUILD_FAIL"), "").unwrap();
        let mut keep = spec("run3");
        keep.keep_on_failure = true;
        std::fs::write(&log, "").unwrap();
        r.verify(&keep, &tx).await;
        let (stages, issues, _, done) = collect(&mut rx);
        assert_eq!(done, Some((None, true)));
        assert!(issues.iter().any(|i| i.rule == "build/failed" && i.severity == "blocker"));
        for (s, want) in [
            ("build", "failed"),
            ("static", "failed"),
            ("start", "skipped"),
            ("test", "passed"),
            ("smoke", "skipped"),
            ("destroy", "skipped"),
        ] {
            assert_eq!(final_status(&stages, s), want, "{s}: {stages:?}");
        }
        assert!(!std::fs::read_to_string(&log).unwrap().contains("down -v"), "保留時不銷毀");
        std::fs::remove_file(base.join("BUILD_FAIL")).unwrap();

        // Info: (20261219 - Luphia) ADR 0022：GPU 服務 → 環境用 runsc-gpu，測試沙箱掛入 CDI 裝置
        let mut g = spec("run4");
        g.env.compose =
            "services:\n  web:\n    build: ./app\n    deploy: {resources: {reservations: {devices: [{capabilities: [gpu]}]}}}\n".into();
        std::fs::write(&log, "").unwrap();
        r.verify(&g, &tx).await;
        let _ = collect(&mut rx);
        let d = std::fs::read_to_string(&log).unwrap();
        assert!(
            d.contains("--runtime runsc-gpu --device caloud.dev/gpu=all --network caloud-build"),
            "{d}"
        );
        let o = std::fs::read_to_string(base.join("state/envs/v1v2v3v4v5v6v7v8/caloud.override.yml")).unwrap_or_default();
        assert!(o.is_empty() || o.contains("runtime: runsc-gpu"), "{o}");
        // Info: (20261228 - Luphia) FR-OPS-42
        std::fs::write(base.join("DOWN_FAIL"), "").unwrap();
        r.verify(&spec("run5"), &tx).await;
        let (stages, issues, _, done) = collect(&mut rx);
        assert_eq!(final_status(&stages, "destroy"), "failed");
        assert!(issues.iter().any(|i| i.rule == "destroy/failed" && i.severity == "blocker"));
        assert!(matches!(done, Some((Some(_), true))));
        let _ = std::fs::remove_dir_all(&base);
    }

    // Info: (20261219 - Luphia) FR-CI-04：取消時終止並銷毀
    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_destroys() {
        let base = std::env::temp_dir().join(format!("caloud-verify-c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let (r, log) = fake(&base);
        std::fs::write(base.join("SLOW"), "").unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let r2 = r.clone();
        let h = tokio::spawn(async move { r2.verify(&spec("runc"), &tx).await });
        for _ in 0..200 {
            if std::fs::read_to_string(&log).unwrap_or_default().contains("caloud-test-") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        r.cancel_verify("runc");
        tokio::time::timeout(Duration::from_secs(10), h).await.unwrap().unwrap();
        let (_, _, _, done) = collect(&mut rx);
        assert_eq!(done, Some((Some("已取消".into()), false)));
        assert!(std::fs::read_to_string(&log).unwrap().contains("down -v"));
        let _ = std::fs::remove_dir_all(&base);
    }
}
