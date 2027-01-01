//! Info: (20261219 - Luphia) 從原始碼部署（FR-ENV-12，ADR 0018）：取得原始碼、在 gVisor 臨時容器中以 BuildKit 建置、改寫 compose。
//!
//! Info: (20261219 - Luphia) - 每次建置一個 `buildctl-daemonless.sh` 容器（runsc、`caloud-build` 網路），之間不共用 daemon 或 socket；
//! Info: (20261219 - Luphia) - 快取只在同一個環境的 volume 內共用；
//! Info: (20261219 - Luphia) - 產出 `docker load` 為 `caloud-env/<env>/<service>:<commit 前 12 碼>`，compose 改為 image 後交給既有流程。
use caloud_core::agent::{AgentMsg, EnvSource};
use caloud_orchestrator::{validate_with, Policy};
use serde_yaml::{Mapping, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;

/// Info: (20261219 - Luphia) 整個建置階段的逾時
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// Info: (20261219 - Luphia) 建置用的 docker 網路（bridge 名稱 `cldbuild`，沿用 `cld+` 防火牆）
pub const BUILD_NETWORK: &str = "caloud-build";
/// Info: (20261219 - Luphia) 以 digest 固定的 rootless BuildKit 映像（v0.35.0-rootless）
pub const BUILDKIT_IMAGE: &str = "moby/buildkit@sha256:5987568f92dafbfb679879de59c1cd8d26597f5f6635c314e166164e2615870c";
/// Info: (20261219 - Luphia) 平臺產生的映像前綴；compose 不可自行引用
pub const IMAGE_PREFIX: &str = "caloud-env/";
/// Info: (20261219 - Luphia) 每行 log 上限（字元）
pub const MAX_LINE: usize = 500;
/// Info: (20261220 - Luphia) FR-CI-09 大量輸出開始分批節流的行數。
pub const MAX_LINES: usize = 2000;
/// Info: (20261219 - Luphia) 每個環境保留的映像數
pub const KEEP_IMAGES: usize = 2;
/// Info: (20261219 - Luphia) 每個環境的建置快取上限（MB，ADR 0018 補充）
pub const CACHE_KEEP_MB: u64 = 10 * 1024;
/// Info: (20261219 - Luphia) 建置前至少要有的可用磁碟（MB）
pub const MIN_FREE_MB: u64 = 15 * 1024;

/// Info: (20261219 - Luphia) 建置快取 volume 名稱
pub fn cache_volume(env_id: &str) -> String {
    format!("caloud-bkcache-{env_id}")
}

/// Info: (20261219 - Luphia) 把環境的建置快取整理到 `keep_mb` 以下：同一個 BuildKit 映像，在 gVisor 中執行 `buildctl prune`；
/// Info: (20261219 - Luphia) `cache` 為 volume 名稱或主機目錄（`EnvRunner::cache_source`）
pub fn prune_command(cache: &str, image: &str, keep_mb: u64) -> Vec<String> {
    [
        "run",
        "--rm",
        "--runtime",
        "runsc",
        // Info: (20261219 - Luphia) ADR 0018 補充：Docker 29.10 的預設 seccomp 不允許 rootlesskit 建立 user namespace；隔離邊界是 gVisor
        "--security-opt",
        "seccomp=unconfined",
        "--network",
        "none",
        "--label",
        "caloud.build=1",
        "-v",
        &format!("{cache}:/home/user/.local/share/buildkit"),
        "-e",
        "BUILDKITD_FLAGS=--oci-worker-no-process-sandbox",
        "--entrypoint",
        "buildctl-daemonless.sh",
        image,
        "prune",
        "--keep-storage",
        &keep_mb.to_string(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Info: (20261219 - Luphia) `df -Pm` 的可用 MB；讀不到時為 None
pub async fn free_mb(path: &Path) -> Option<u64> {
    let out = tokio::process::Command::new("df").arg("-Pm").arg(path).output().await.ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().nth(1)?.split_whitespace().nth(3)?.parse().ok()
}

/// Info: (20261219 - Luphia) 逐行回報 log（ADR 0018 §3）
pub struct Log<'a> {
    pub(crate) tx: Option<&'a UnboundedSender<AgentMsg>>,
    env_id: &'a str,
    stage: &'static str,
    count: usize,
    /// Info: (20261219 - Luphia) 要遮蔽的秘密變數值（ADR 0019）
    secrets: Vec<String>,
    /// Info: (20261219 - Luphia) 驗證的 log（ADR 0020）：送 `VerifyLog`，`env_id` 為驗證 ID
    verify: bool,
    /// Info: (20261219 - Luphia) 最後幾行，失敗時當作錯誤訊息
    pub tail: Vec<String>,
    browser_error: Option<String>,
}

impl<'a> Log<'a> {
    pub fn new(tx: Option<&'a UnboundedSender<AgentMsg>>, env_id: &'a str, stage: &'static str) -> Self {
        Self {
            tx,
            env_id,
            stage,
            count: 0,
            secrets: Vec::new(),
            verify: false,
            tail: Vec::new(),
            browser_error: None,
        }
    }

    /// Info: (20261219 - Luphia) 改送 `VerifyLog { id }`
    pub fn for_verify(mut self, id: Option<&'a str>) -> Self {
        if let Some(id) = id {
            self.env_id = id;
            self.verify = true;
        }
        self
    }

    /// Info: (20261219 - Luphia) 送出前遮蔽這些值
    pub fn masking(mut self, secrets: &[String]) -> Self {
        self.secrets = secrets.to_vec();
        self
    }

    pub fn line(&mut self, raw: &str) {
        let line: String = mask(raw.trim_end(), &self.secrets).chars().take(MAX_LINE).collect();
        if line.is_empty() {
            return;
        }
        // Info: (20261226 - Luphia) FR-CI-11 測試摘要可能把瀏覽器啟動錯誤擠出最後八行。
        if self.stage == "test"
            && (line.contains("error while loading shared libraries")
                || (self.browser_error.is_none() && line.contains("Failed to launch the browser process")))
        {
            self.browser_error = Some(line.clone());
        }
        self.tail.push(line.clone());
        if self.tail.len() > 8 {
            self.tail.remove(0);
        }
        self.count += 1;
        if let Some(tx) = self.tx {
            let msg = if self.verify {
                AgentMsg::VerifyLog {
                    id: self.env_id.to_string(),
                    stage: self.stage.to_string(),
                    line,
                }
            } else {
                AgentMsg::EnvLog {
                    env_id: self.env_id.to_string(),
                    stage: self.stage.to_string(),
                    line,
                }
            };
            let _ = tx.send(msg);
        }
    }
}

/// Info: (20261219 - Luphia) 執行指令並把 stdout／stderr 逐行送進 log；回傳是否成功
pub async fn run_logged(cmd: Command, log: &mut Log<'_>) -> anyhow::Result<()> {
    run_progress(cmd, log, None).await
}

// Info: (20261220 - Luphia) FR-CI-09 階段無新行時仍回報 Runner 負載，避免解壓縮時看似停止。
pub(crate) async fn run_progress(mut cmd: Command, log: &mut Log<'_>, progress: Option<(&str, &Path)>) -> anyhow::Result<()> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(256);
    let pipe = |r: Box<dyn tokio::io::AsyncRead + Unpin + Send>, tx: tokio::sync::mpsc::Sender<String>| {
        tokio::spawn(async move {
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                if tx.send(l).await.is_err() {
                    break;
                }
            }
        })
    };
    if let Some(o) = child.stdout.take() {
        pipe(Box::new(o), tx.clone());
    }
    if let Some(e) = child.stderr.take() {
        pipe(Box::new(e), tx.clone());
    }
    drop(tx);
    let mut usage = progress.map(|_| crate::specs::Usage::new());
    let start = std::time::Instant::now();
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
    tick.tick().await;
    let (mut hits, mut completed) = (0usize, 0usize);
    loop {
        let l = tokio::select! {
            line=rx.recv()=>match line{Some(l)=>l,None=>break},
            _=tick.tick(),if progress.is_some()=>{
                if let (Some((service,work)),Some(usage))=(progress,usage.as_mut()){
                    let used=usage.sample();
                    let free=free_mb(work).await.map_or_else(||"未知".to_string(),|n|format!("{} MiB",n));
                    log.line(&format!("▶ {service} · {}s · Runner CPU {:.1} 核 · RAM {} MiB · 磁碟可用 {free}",start.elapsed().as_secs(),used.cpu_millis as f64/1000.,used.memory_bytes/1048576));
                }
                continue;
            }
        };
        if progress.is_some() && l.starts_with('#') {
            match l.split_whitespace().nth(1) {
                Some("CACHED") => hits += 1,
                Some("DONE") => completed += 1,
                _ => {}
            }
        }
        log.line(&l);
        // Info: (20261219 - Luphia) FR-RPT-05：大量輸出分批讓出時間給控制通道，限制管線累積。
        if !l.trim_end().is_empty() && log.count >= MAX_LINES && log.count.is_multiple_of(100) {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    let st = child.wait().await?;
    if !st.success() {
        if let Some(reason) = &log.browser_error {
            anyhow::bail!("{reason}\n{}", log.tail.join("\n"));
        }
        anyhow::bail!("{}", log.tail.join("\n"));
    }
    if let Some((service, _)) = progress.filter(|_| hits + completed > 0) {
        log.line(&format!(
            "▶ {service} · BuildKit 步驟快取命中 {hits}/{} · {}s",
            hits + completed,
            start.elapsed().as_secs()
        ));
    }
    Ok(())
}

/// Info: (20261219 - Luphia) 把每個長度 ≥ 4 的秘密值換成 `***`（ADR 0019）
pub fn mask(s: &str, secrets: &[String]) -> String {
    let mut out = s.to_string();
    let mut sorted: Vec<&String> = secrets.iter().filter(|v| v.chars().count() >= 4).collect();
    // Info: (20261219 - Luphia) 長的先換，避免短值是長值的一部分
    sorted.sort_by_key(|v| std::cmp::Reverse(v.len()));
    for v in sorted {
        if out.contains(v.as_str()) {
            out = out.replace(v.as_str(), "***");
        }
    }
    out
}

/// Info: (20261219 - Luphia) build args 的 `${NAME}`、`${NAME:-預設}`、`$NAME` 以變數值內插；回傳結果與未設定的名稱
pub fn interpolate(s: &str, vars: &std::collections::HashMap<String, String>) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut missing = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'$' {
            let ch = s[i..].chars().next().unwrap_or_default();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b.get(i + 1) == Some(&b'$') {
            out.push('$');
            i += 2;
            continue;
        }
        let (expr, next) = if b.get(i + 1) == Some(&b'{') {
            match s[i + 2..].find('}') {
                Some(j) => (&s[i + 2..i + 2 + j], i + 3 + j),
                None => {
                    out.push_str(&s[i..]);
                    break;
                }
            }
        } else {
            let end = s[i + 1..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .map(|j| i + 1 + j)
                .unwrap_or(s.len());
            (&s[i + 1..end], end)
        };
        if expr.is_empty() {
            out.push('$');
            i += 1;
            continue;
        }
        let (name, default) = match expr.split_once(":-").or_else(|| expr.split_once('-')) {
            Some((n, d)) => (n, Some(d)),
            None => (expr, None),
        };
        match (vars.get(name), default) {
            (Some(v), _) if !v.is_empty() || default.is_none() => out.push_str(v),
            (_, Some(d)) => out.push_str(d),
            (None, None) => missing.push(name.to_string()),
            (Some(_), None) => {}
        }
        i = next;
    }
    (out, missing)
}

/// Info: (20261219 - Luphia) 映像名稱只能用小寫英數與 `-`
fn image_part(s: &str) -> String {
    let p: String = s
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let p = p.trim_matches('-').to_string();
    if p.is_empty() {
        "svc".into()
    } else {
        p
    }
}

pub fn image_tag(env_id: &str, service: &str, commit: &str) -> String {
    // Info: (20261219 - Luphia) ADR 0049：與控制面共用同一個規則
    caloud_core::agent::built_image_tag(env_id, service, commit)
}

/// Info: (20261219 - Luphia) 一個要建置的服務
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildJob {
    pub service: String,
    /// Info: (20261219 - Luphia) 儲存庫內的 context 目錄
    pub context: PathBuf,
    /// Info: (20261219 - Luphia) Dockerfile 所在目錄與檔名（`dockerfile_inline` 時為 None，由呼叫端寫入暫存檔）
    pub dockerfile: Option<(PathBuf, String)>,
    pub inline: Option<String>,
    pub target: Option<String>,
    pub args: Vec<(String, String)>,
    pub tag: String,
}

/// Info: (20261219 - Luphia) 路徑必須留在儲存庫內（含 symlink 解析後）
fn inside(repo: &Path, p: &Path) -> anyhow::Result<PathBuf> {
    let root = std::fs::canonicalize(repo)?;
    let real = std::fs::canonicalize(p).map_err(|_| anyhow::anyhow!("找不到 `{}`", rel(repo, p)))?;
    if !real.starts_with(&root) {
        anyhow::bail!("`{}` 不在儲存庫內", rel(repo, p));
    }
    Ok(real)
}

fn rel(repo: &Path, p: &Path) -> String {
    p.strip_prefix(repo).unwrap_or(p).display().to_string()
}

fn build_args(v: Option<&Value>) -> Vec<(String, String)> {
    let scalar = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    };
    match v {
        Some(Value::Mapping(m)) => m.iter().filter_map(|(k, v)| Some((k.as_str()?.to_string(), scalar(v)?))).collect(),
        Some(Value::Sequence(l)) => l
            .iter()
            .filter_map(|x| x.as_str()?.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
            .collect(),
        _ => vec![],
    }
}

/// Info: (20261219 - Luphia) 檢查 compose、列出要建置的服務，並回傳改寫成 image 的 compose。
///
/// Info: (20261219 - Luphia) - 以平臺政策（含 compose 目錄深度）檢查；
/// Info: (20261219 - Luphia) - 不可自行引用平臺產生的映像（`caloud-env/…`）；
/// Info: (20261219 - Luphia) - 有 `profiles` 的服務（工具類）不會被 `up` 啟動，直接移除。
pub fn plan(compose: &str, repo: &Path, src: &EnvSource, env_id: &str, keep: &[String]) -> anyhow::Result<(Vec<BuildJob>, String)> {
    let depth = src.compose_dir.split('/').filter(|c| !c.is_empty()).count();
    let validated = validate_with(compose, Policy::platform(depth)).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut doc = validated.doc;
    let base = repo.join(&src.compose_dir);
    let mut jobs = Vec::new();
    let services = doc
        .get_mut("services")
        .and_then(Value::as_mapping_mut)
        .ok_or_else(|| anyhow::anyhow!("compose 沒有 services"))?;
    // Info: (20261219 - Luphia) 發布前任務的服務（ADR 0021）保留並建置；其他帶 profiles 的服務不會被 `up` 啟動，直接移除
    services.retain(|name, svc| svc.get("profiles").is_none() || name.as_str().is_some_and(|n| keep.iter().any(|k| k == n)));
    for (name, svc) in services.iter_mut() {
        let name = name.as_str().unwrap_or_default().to_string();
        let Some(svc) = svc.as_mapping_mut() else { continue };
        if let Some(img) = svc.get("image").and_then(Value::as_str) {
            if img.to_ascii_lowercase().starts_with(IMAGE_PREFIX) {
                anyhow::bail!("service `{name}`：不可使用平臺保留的映像名稱 `{img}`");
            }
        }
        let Some(build) = svc.remove("build") else { continue };
        let empty = Mapping::new();
        let m = match &build {
            Value::Mapping(m) => m,
            _ => &empty,
        };
        let context = match &build {
            Value::String(c) => c.clone(),
            _ => m.get("context").and_then(Value::as_str).unwrap_or(".").to_string(),
        };
        let ctx = inside(repo, &base.join(&context))?;
        if !ctx.is_dir() {
            anyhow::bail!("service `{name}`：build context `{context}` 不是目錄");
        }
        let inline = m.get("dockerfile_inline").and_then(Value::as_str).map(str::to_string);
        let dockerfile = match &inline {
            Some(_) => None,
            None => {
                let f = m.get("dockerfile").and_then(Value::as_str).unwrap_or("Dockerfile");
                let path = inside(repo, &ctx.join(f)).map_err(|e| anyhow::anyhow!("service `{name}`：{e}"))?;
                let dir = path.parent().unwrap_or(&ctx).to_path_buf();
                let file = path.file_name().and_then(|f| f.to_str()).unwrap_or("Dockerfile").to_string();
                Some((dir, file))
            }
        };
        let tag = image_tag(env_id, &name, &src.commit);
        svc.insert("image".into(), tag.clone().into());
        // Info: (20261220 - Luphia) FR-CI-09 不允許 Compose 用遠端同名映像替換本機建置結果。
        svc.insert("pull_policy".into(), "never".into());
        jobs.push(BuildJob {
            service: name,
            context: ctx,
            dockerfile,
            inline,
            target: m.get("target").and_then(Value::as_str).map(str::to_string),
            args: build_args(m.get("args")),
            tag,
        });
    }
    Ok((jobs, serde_yaml::to_string(&doc)?))
}

/// Info: (20261219 - Luphia) 建置容器名稱（逾時時以此強制移除）
pub fn container_name(env_id: &str, service: &str) -> String {
    format!("caloud-build-{env_id}-{}", image_part(service))
}

/// Info: (20261219 - Luphia) `docker run … buildctl-daemonless.sh build …` 的參數（ADR 0018 §2）
/// Info: (20261229 - Luphia) 節點可用的 CPU 數；建置與測試容器的 `--cpus` 不超過它（M9-38）
pub fn host_cpus() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX))
}

#[allow(clippy::too_many_arguments)]
pub fn build_command(
    limits: caloud_core::agent::BuildLimits,
    job: &BuildJob,
    env_id: &str,
    cache: &str,
    image: &str,
    resolv: &Path,
    df_dir: &Path,
    df_name: &str,
    out: &Path,
) -> Vec<String> {
    let (cpus, mem) = (limits.cpus.to_string(), format!("{}m", limits.memory_mb));
    let mut a: Vec<String> = [
        "run",
        "--rm",
        "--name",
        &container_name(env_id, &job.service),
        "--runtime",
        "runsc",
        "--security-opt",
        "seccomp=unconfined",
        "--network",
        BUILD_NETWORK,
        "--cpus",
        &cpus,
        "--memory",
        &mem,
        "--pids-limit",
        "4096",
        "--label",
        "caloud.build=1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for (src, dst, mode) in [
        (resolv.display().to_string(), "/etc/resolv.conf", ":ro"),
        (job.context.display().to_string(), "/ctx", ":ro"),
        (df_dir.display().to_string(), "/df", ":ro"),
        (out.display().to_string(), "/out", ""),
        (cache.to_string(), "/home/user/.local/share/buildkit", ""),
    ] {
        a.push("-v".into());
        a.push(format!("{src}:{dst}{mode}"));
    }
    a.extend(
        [
            "-e",
            "BUILDKITD_FLAGS=--oci-worker-no-process-sandbox",
            "--entrypoint",
            "buildctl-daemonless.sh",
            image,
            "build",
            "--frontend",
            "dockerfile.v0",
            "--local",
            "context=/ctx",
            "--local",
            "dockerfile=/df",
            "--opt",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    a.push(format!("filename={df_name}"));
    if let Some(t) = &job.target {
        a.push("--opt".into());
        a.push(format!("target={t}"));
    }
    for (k, v) in &job.args {
        a.push("--opt".into());
        a.push(format!("build-arg:{k}={v}"));
    }
    a.push("--progress".into());
    a.push("plain".into());
    a.push("--output".into());
    a.push(format!("type=docker,name={},dest=/out/image.tar", job.tag));
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(dir: &str) -> EnvSource {
        EnvSource {
            cache: None,
            repo_url: "https://github.com/a/b".into(),
            commit: "98b705d0123456789abcdef0123456789abcdef0".into(),
            git_ref: None,
            compose_dir: dir.into(),
            auth_header: None,
        }
    }

    // Info: (20261219 - Luphia) FR-ENV-12：compose 改寫為 image、建置參數
    #[test]
    fn plans_builds_and_rewrites_compose() {
        let repo = std::env::temp_dir().join(format!("caloud-build-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(repo.join("deploy")).unwrap();
        std::fs::create_dir_all(repo.join("app/docker")).unwrap();
        std::fs::write(repo.join("app/docker/Dockerfile.web"), "FROM scratch\n").unwrap();
        let compose = "services:\n  Web_1:\n    build: {context: ../app, dockerfile: docker/Dockerfile.web, target: prod, args: {A: 1, B: x}}\n    pull_policy: build\n  api:\n    build: {context: ../app, dockerfile_inline: \"FROM alpine\\n\"}\n  migrate:\n    build: ../app\n    profiles: [tools]\n  db:\n    image: postgres:16\n";
        let (jobs, out) = plan(compose, &repo, &src("deploy"), "k2m9xq7a", &[]).unwrap();
        assert_eq!(jobs.len(), 2);
        let web = &jobs[0];
        assert_eq!(web.tag, "caloud-env/k2m9xq7a/web-1:98b705d01234");
        assert_eq!(web.target.as_deref(), Some("prod"));
        assert_eq!(
            web.args,
            vec![("A".to_string(), "1".to_string()), ("B".to_string(), "x".to_string())]
        );
        let (dfdir, dfname) = web.dockerfile.clone().unwrap();
        assert!(dfdir.ends_with("app/docker") && dfname == "Dockerfile.web");
        assert_eq!(jobs[1].inline.as_deref(), Some("FROM alpine\n"));
        let doc: Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(doc["services"]["Web_1"]["image"], "caloud-env/k2m9xq7a/web-1:98b705d01234");
        assert!(doc["services"]["Web_1"].get("build").is_none() && doc["services"]["Web_1"]["pull_policy"] == "never");
        assert!(doc["services"].get("migrate").is_none(), "profiles 服務移除");
        assert_eq!(doc["services"]["db"]["image"], "postgres:16");

        let args = build_command(
            Default::default(),
            web,
            "k2m9xq7a",
            &cache_volume("k2m9xq7a"),
            BUILDKIT_IMAGE,
            Path::new("/r"),
            &dfdir,
            &dfname,
            Path::new("/o"),
        )
        .join(" ");
        for want in [
            "--runtime runsc --security-opt seccomp=unconfined --network caloud-build --cpus 4 --memory 8192m",
            "-v /r:/etc/resolv.conf:ro",
            ":/ctx:ro",
            "caloud-bkcache-k2m9xq7a:/home/user/.local/share/buildkit",
            "--entrypoint buildctl-daemonless.sh moby/buildkit@sha256:",
            "--opt filename=Dockerfile.web --opt target=prod --opt build-arg:A=1",
            "type=docker,name=caloud-env/k2m9xq7a/web-1:98b705d01234,dest=/out/image.tar",
        ] {
            assert!(args.contains(want), "{want}\n{args}");
        }

        let prune = prune_command(&cache_volume("k2m9xq7a"), BUILDKIT_IMAGE, CACHE_KEEP_MB).join(" ");
        assert!(
            prune.contains("--runtime runsc --security-opt seccomp=unconfined --network none")
                && prune.contains("caloud-bkcache-k2m9xq7a:/home/user/.local/share/buildkit")
                && prune.ends_with("prune --keep-storage 10240"),
            "{prune}"
        );

        // Info: (20261219 - Luphia) 拒絕：平臺保留映像、跳出儲存庫、主機路徑、缺少的 Dockerfile
        for bad in [
            "services:\n  a:\n    image: caloud-env/other/web:abc\n",
            "services:\n  a:\n    build: ../..\n",
            "services:\n  a:\n    image: x\n    volumes: ['/etc:/x']\n",
            "services:\n  a:\n    build: {context: ../app, dockerfile: nope}\n",
        ] {
            assert!(plan(bad, &repo, &src("deploy"), "k2m9xq7a", &[]).is_err(), "{bad}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", repo.join("app/escape")).unwrap();
            assert!(plan(
                "services:\n  a:\n    build: ../app/escape\n",
                &repo,
                &src("deploy"),
                "k2m9xq7a",
                &[]
            )
            .is_err());
        }
        let _ = std::fs::remove_dir_all(&repo);
    }

    // Info: (20261219 - Luphia) ADR 0018 §3：每行長度上限
    #[test]
    fn log_truncates_lines_but_streams_late_output() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut log = Log::new(Some(&tx), "e1", "build");
        log.line(&"x".repeat(900));
        for i in 0..MAX_LINES + 50 {
            log.line(&format!("l{i}"));
        }
        let mut n = 0;
        let mut first = None;
        let mut last = None;
        while let Ok(AgentMsg::EnvLog { line, stage, .. }) = rx.try_recv() {
            assert_eq!(stage, "build");
            first.get_or_insert(line.clone());
            last = Some(line);
            n += 1;
        }
        assert_eq!(n, MAX_LINES + 51);
        assert_eq!(first.unwrap().chars().count(), MAX_LINE);
        assert_eq!(last.unwrap(), format!("l{}", MAX_LINES + 49));
        assert_eq!(log.tail.len(), 8);

        // Info: (20261219 - Luphia) FR-RPT-05：驗證的末行即使超過舊上限也要送出並遮蔽。
        let mut verify = Log::new(Some(&tx), "e1", "build")
            .for_verify(Some("v"))
            .masking(&["private".into()]);
        verify.count = MAX_LINES;
        verify.line("last error private");
        assert!(matches!(rx.try_recv(), Ok(AgentMsg::VerifyLog {line,..}) if line.contains("last error") && !line.contains("private")));
    }

    // Info: (20261219 - Luphia) ADR 0019
    #[test]
    fn interpolates_and_masks() {
        let vars: std::collections::HashMap<String, String> = [("A".to_string(), "1".to_string()), ("E".to_string(), String::new())].into();
        assert_eq!(
            interpolate("${A}-$A-${B:-x}-${E:-d}-$$-${C}", &vars),
            ("1-1-x-d-$-".to_string(), vec!["C".to_string()])
        );
        assert_eq!(interpolate("plain", &vars).0, "plain");
        assert_eq!(
            mask(
                "key=abcd1234 short=ab both=abcd1234xyz",
                &["abcd1234".into(), "ab".into(), "abcd1234xyz".into()]
            ),
            "key=*** short=ab both=***"
        );
    }

    #[test]
    fn tags_are_valid_image_names() {
        assert_eq!(image_tag("ab12cd34", "My.Svc", "XYZ"), "caloud-env/ab12cd34/my-svc:latest");
        assert_eq!(container_name("ab12cd34", "__"), "caloud-build-ab12cd34-svc");
    }
}
