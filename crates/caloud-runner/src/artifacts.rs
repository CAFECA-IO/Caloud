//! Info: (20261220 - Luphia) FR-CI-09 只有 Runner 可寫入的驗證索引。Docker 映像以內容 ID 重新標記。
use crate::{
    build::{BuildJob, Log},
    envs::EnvRunner,
};
use caloud_core::agent::{BuildCache, EnvSource};
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const IO: Duration = Duration::from_secs(30);
const DAY: u64 = 86400;

fn valid_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("sha256:").is_some_and(valid_hash)
}

fn valid_run(s: &str) -> bool {
    s.len() == 36 && s.bytes().all(|x| x == b'-' || x.is_ascii_hexdigit())
}

pub(crate) fn permission(src: &EnvSource) -> Option<&BuildCache> {
    src.cache.as_ref().filter(|c| valid_hash(&c.scope))
}

fn field(h: &mut Context, v: &[u8]) {
    h.update(&(v.len() as u64).to_be_bytes());
    h.update(v);
}

// Info: (20261220 - Luphia) FR-CI-09 根目錄以完整 Git commit 表示，獨立子目錄按排序後的路徑、權限及內容比對。
fn tree(h: &mut Context, base: &Path, depth: usize, buf: &mut [u8]) -> anyhow::Result<()> {
    use std::io::Read;
    anyhow::ensure!(depth < 128, "context nesting");
    let mut entries = fs::read_dir(base)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let meta = fs::symlink_metadata(&p)?;
        field(h, e.file_name().as_encoded_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            field(h, &meta.permissions().mode().to_be_bytes());
        }
        if meta.is_dir() {
            h.update(b"d");
            tree(h, &p, depth + 1, buf)?;
        } else {
            anyhow::ensure!(meta.is_file(), "unsupported context entry");
            h.update(b"f");
            h.update(&meta.len().to_be_bytes());
            let mut f = fs::File::open(p)?;
            loop {
                let n = f.read(buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
        }
    }
    h.update(b"end");
    Ok(())
}

pub(crate) fn fingerprint(repo: &Path, commit: &str, job: &BuildJob, explicit: usize, kit: &str) -> anyhow::Result<String> {
    let mut h = Context::new(&SHA256);
    let repo = repo.canonicalize()?;
    field(&mut h, kit.as_bytes());
    field(&mut h, std::env::consts::ARCH.as_bytes());
    field(&mut h, job.context.strip_prefix(&repo)?.as_os_str().as_encoded_bytes());
    if job.context == repo {
        anyhow::ensure!(commit.len() == 40 && commit.bytes().all(|x| x.is_ascii_hexdigit()));
        field(&mut h, commit.as_bytes());
    } else {
        tree(&mut h, &job.context, 0, &mut vec![0; 65536])?;
    }
    let text = if let Some((dir, file)) = &job.dockerfile {
        let path = dir.join(file);
        field(&mut h, path.strip_prefix(&repo)?.as_os_str().as_encoded_bytes());
        let ignore = dir.join(format!("{file}.dockerignore"));
        if ignore.try_exists()? {
            anyhow::ensure!(fs::symlink_metadata(&ignore)?.is_file());
            field(&mut h, b"ignore");
            field(&mut h, &fs::read(ignore)?);
        }
        fs::read_to_string(path)?
    } else {
        field(&mut h, b"inline");
        job.inline.clone().unwrap_or_default()
    };
    field(&mut h, text.as_bytes());
    field(&mut h, &serde_json::to_vec(&job.target)?);
    // Info: (20261220 - Luphia) FR-CI-09 明列的參數一律計入。自訂前端與續行採保守比對。
    let opaque = text.lines().any(|line| {
        let line = line.trim();
        if let Some(comment) = line.strip_prefix('#') {
            if let Some((name, value)) = comment.split_once('=') {
                if name.trim().eq_ignore_ascii_case("syntax") {
                    return !value.trim().starts_with("docker/dockerfile:");
                }
                if name.trim().eq_ignore_ascii_case("escape") {
                    return true;
                }
            }
        }
        line.ends_with('\\') && line.to_ascii_lowercase().starts_with("arg")
    });
    for (i, (k, v)) in job.args.iter().enumerate() {
        if i < explicit || opaque || text.contains(k) {
            field(&mut h, k.as_bytes());
            field(&mut h, v.as_bytes());
        }
    }
    Ok(hex::encode(h.finish()))
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub commit: String,
    pub images: BTreeMap<String, String>,
}

fn tag(scope: &str, run: &str, key: &str) -> String {
    format!("caloud-env/cache-{scope}/{run}:{key}")
}

// Info: (20261227 - Luphia) FR-CI-12 僅接受 Runner 產生的完整驗證標籤。
fn managed_tag(name: &str) -> Option<(&str, &str)> {
    let (scope, tail) = name.strip_prefix("caloud-env/cache-")?.split_once('/')?;
    let (run, key) = tail.split_once(':')?;
    (valid_hash(scope) && valid_run(run) && valid_hash(key)).then_some((scope, run))
}

impl EnvRunner {
    pub(crate) fn cache_home(&self, scope: &str) -> PathBuf {
        self.builds_dir("").parent().expect("build directory").join("verified").join(scope)
    }

    pub(crate) async fn image_id(&self, name: &str) -> Option<String> {
        let id = self.docker(&["image", "inspect", "--format", "{{.Id}}", name], IO).await.ok()?;
        valid_id(id.trim()).then(|| id.trim().to_string())
    }

    pub(crate) async fn retag(&self, id: &str, dest: &str) -> bool {
        valid_id(id) && self.docker(&["tag", id, dest], IO).await.is_ok() && self.image_id(dest).await.as_deref() == Some(id)
    }

    pub(crate) async fn approved(&self, src: &EnvSource) -> Manifest {
        let Some(c) = permission(src) else { return Manifest::default() };
        let Some(run) = c.run.as_deref().filter(|r| valid_run(r)) else {
            return Manifest::default();
        };
        let path = self.cache_home(&c.scope).join(run);
        let age = tokio::fs::metadata(&path)
            .await
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok());
        if age.is_none_or(|a| a.as_secs() >= 7 * DAY) {
            return Manifest::default();
        }
        tokio::fs::read(path)
            .await
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub(crate) async fn save_verified(&self, src: &EnvSource, run: &str, env: &str, log: &mut Log<'_>) -> anyhow::Result<()> {
        let Some(c) = permission(src).filter(|_| valid_run(run)) else {
            return Ok(());
        };
        let bytes = tokio::fs::read(self.builds_dir(env).join("candidate.json")).await?;
        let mut manifest: Manifest = serde_json::from_slice(&bytes)?;
        let root = self.cache_home(&c.scope);
        tokio::fs::create_dir_all(&root).await?;
        let mut saved = BTreeMap::new();
        for (key, id) in manifest.images {
            if valid_hash(&key) && self.retag(&id, &tag(&c.scope, run, &key)).await {
                saved.insert(key, id);
            }
        }
        if saved.is_empty() {
            return Ok(());
        }
        let count = saved.len();
        manifest.images = saved;
        let tmp = root.join("new.tmp");
        tokio::fs::write(&tmp, serde_json::to_vec(&manifest)?).await?;
        tokio::fs::rename(tmp, root.join(run)).await?;
        log.line(&format!("▶ 已保存 {count} 個通過驗證的映像，供同節點部署"));
        self.trim_runs(&c.scope, Some(run)).await;
        Ok(())
    }

    async fn trim_runs(&self, scope: &str, current: Option<&str>) {
        let root = self.cache_home(scope);
        let Ok(mut entries) = tokio::fs::read_dir(&root).await else {
            return;
        };
        let mut runs = vec![];
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !valid_run(&name) {
                continue;
            }
            if let Ok(t) = entry.metadata().await.and_then(|m| m.modified()) {
                runs.push((Some(name.as_str()) == current, t, name));
            }
        }
        runs.sort_unstable_by(|a, b| b.cmp(a));
        for (i, (_, time, run)) in runs.into_iter().enumerate() {
            if i < 2 && time.elapsed().unwrap_or_default().as_secs() < 7 * DAY {
                continue;
            }
            let path = root.join(&run);
            if let Some(m) = tokio::fs::read(&path)
                .await
                .ok()
                .and_then(|b| serde_json::from_slice::<Manifest>(&b).ok())
            {
                for key in m.images.keys().filter(|k| valid_hash(k)) {
                    let _ = self.docker(&["rmi", &tag(scope, &run, key)], IO).await;
                }
            }
            let _ = tokio::fs::remove_file(path).await;
        }
    }

    // Info: (20261227 - Luphia) FR-CI-12 回收中斷保存或移除失敗留下的標籤，絕不依映像 ID 刪除。
    async fn reap_tags(&self) {
        let Ok(list) = self
            .docker(
                &[
                    "image",
                    "ls",
                    "--filter",
                    "reference=caloud-env/cache-*/*",
                    "--format",
                    "{{.Repository}}:{{.Tag}}",
                ],
                IO,
            )
            .await
        else {
            return;
        };
        for name in list.lines() {
            let Some((scope, run)) = managed_tag(name) else { continue };
            let lock = self.lock(scope);
            let Ok(_guard) = lock.try_lock() else { continue };
            if matches!(tokio::fs::try_exists(self.cache_home(scope).join(run)).await, Ok(false)) {
                let _ = self.docker(&["rmi", name], IO).await;
            }
        }
    }

    // Info: (20261220 - Luphia) FR-CI-09 快取目錄與不可信的建置、測試掛載分離。回收時不碰執行中專案。
    pub(crate) async fn reap_caches(&self) {
        self.reap_tags().await;
        let Ok(mut list) = tokio::fs::read_dir(self.cache_home("")).await else {
            return;
        };
        while let Ok(Some(dir)) = list.next_entry().await {
            let key = dir.file_name().to_string_lossy().into_owned();
            if !valid_hash(&key) {
                continue;
            }
            let lock = self.lock(&key);
            let Ok(_guard) = lock.try_lock() else { continue };
            let stamp = dir.path().join("used");
            let age = tokio::fs::metadata(&stamp)
                .await
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .unwrap_or_default();
            self.trim_runs(&key, None).await;
            if age.as_secs() >= 7 * DAY {
                self.remove_cache(&format!("trusted-{key}")).await;
                self.remove_cache(&format!("trusted-{key}-sub")).await;
                let _ = tokio::fs::remove_dir_all(dir.path()).await;
            }
        }
    }
}

// Info: (20261220 - Luphia) FR-CI-09 只有簡單且全部固定 digest 的基底可跨提交直接使用。其餘交給 BuildKit 重新求解。
pub(crate) fn pinned(job: &BuildJob) -> bool {
    let text = match &job.dockerfile {
        Some((dir, file)) => fs::read_to_string(dir.join(file)).unwrap_or_default(),
        None => job.inline.clone().unwrap_or_default(),
    };
    let mut found = false;
    let mut stages = std::collections::BTreeSet::new();
    let mut current = None;
    for line in text.lines().map(str::trim) {
        let l = line.to_ascii_lowercase();
        if l.starts_with('#') && l.contains("syntax")
            || l.contains("--from") && !l.starts_with("copy --from=")
            || l.contains("--mount")
            || l.starts_with("add")
            || l.ends_with(['\\', '\x60'])
        {
            return false;
        }
        // Info: (20261227 - Luphia) FR-CI-12 只接受固定基底的先前階段，禁止外部來源與多重旗標。
        if let Some(copy) = l.strip_prefix("copy --from=") {
            let Some(stage) = copy.split_whitespace().next() else {
                return false;
            };
            if !stages.contains(stage) || copy.contains("--from") {
                return false;
            }
        }
        if l.starts_with("from") {
            if let Some(name) = current.take() {
                stages.insert(name);
            }
            let fields: Vec<_> = l.split_whitespace().collect();
            match fields.as_slice() {
                ["from", _] => (),
                ["from", _, "as", name]
                    if name.starts_with(|c: char| c.is_ascii_alphabetic())
                        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                        && !stages.contains(*name) =>
                {
                    current = Some(name.to_string())
                }
                _ => return false,
            }
            let base = l.split_whitespace().nth(1).unwrap_or_default();
            if base != "scratch" && !base.rsplit_once("@sha256:").is_some_and(|(_, h)| valid_hash(h)) {
                return false;
            }
            found = true;
        }
    }
    found
}

// Info: (20261220 - Luphia) FR-CI-09 先比對 BuildKit 產生的 config digest，命中時省去大型 tar 的匯出和匯入。
pub(crate) async fn resolved(docker: &str, args: &[String], out: &Path, id: &str, log: &mut Log<'_>) -> bool {
    let Some((_, head)) = args.split_last() else { return false };
    let mut cmd = tokio::process::Command::new(docker);
    cmd.args(head).args([
        "type=image,store=false,oci-mediatypes=false",
        "--metadata-file",
        "/out/result.json",
        "--opt",
        "image-resolve-mode=pull",
    ]);
    if crate::build::run_progress(cmd, log, Some(("核對基底", out))).await.is_err() {
        return false;
    }
    let path = out.join("result.json");
    if !tokio::fs::symlink_metadata(&path)
        .await
        .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
    {
        return false;
    }
    tokio::fs::read(path)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .is_some_and(|v| v["containerimage.config.digest"] == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    // Info: (20261227 - Luphia) FR-CI-12 排除正式、空標籤與其他儲存庫。
    #[test]
    fn managed_references_only() {
        let scope = "b".repeat(64);
        let run = "12345678-1234-1234-1234-123456789abc";
        let name = tag(&scope, run, &"a".repeat(64));
        assert_eq!(managed_tag(&name), Some((scope.as_str(), run)));
        for other in [
            name.replace("cache-", ""),
            name.replace(run, "../outside"),
            tag(&scope, run, "<none>"),
            format!("other/{name}"),
        ] {
            assert!(managed_tag(&other).is_none());
        }
    }

    // Info: (20261220 - Luphia) FR-CI-09 可變基底必須由 BuildKit 核對，缺少或不同的 digest 不得命中。
    #[cfg(unix)]
    #[tokio::test]
    async fn verifies_config_digest() {
        let out = std::env::temp_dir().join(format!("caloud-resolution-{}", std::process::id()));
        fs::create_dir_all(&out).unwrap();
        let mut log = Log::new(None, "test", "build");
        let id = format!("sha256:{}", "a".repeat(64));
        let args = vec!["--output".to_string(), "type=docker".to_string()];
        assert!(!resolved("true", &args, &out, &id, &mut log).await);
        fs::write(
            out.join("result.json"),
            serde_json::json!({"containerimage.config.digest":id}).to_string(),
        )
        .unwrap();
        assert!(resolved("true", &args, &out, &id, &mut log).await);
        assert!(!resolved("true", &args, &out, "other", &mut log).await);
        fs::remove_dir_all(out).unwrap();
    }

    // Info: (20261220 - Luphia) FR-CI-09 舊協定與非法路徑不能授權。
    #[test]
    fn requires_explicit_scope() {
        let mut src: EnvSource = serde_json::from_str(r#"{"repo_url":"repo","commit":"rev"}"#).unwrap();
        assert!(permission(&src).is_none());
        src.cache = Some(BuildCache {
            scope: "../etc".into(),
            run: None,
        });
        assert!(permission(&src).is_none());
        assert!(!valid_run("../../other"));
        assert!(!valid_id("alpine:latest"));
    }

    // Info: (20261220 - Luphia) FR-CI-09 不同服務可共用相同輸入，任何會改變輸出的參數都必須失效。
    #[test]
    fn compares_build_inputs() {
        let base = std::env::temp_dir().join(format!("caloud-context-{}", std::process::id()));
        fs::create_dir_all(base.join("app")).unwrap();
        let root = base.canonicalize().unwrap();
        let mut job = BuildJob {
            service: "web".into(),
            context: root.join("app"),
            dockerfile: None,
            inline: Some("FROM scratch\nARG REGION".into()),
            target: None,
            args: vec![("REGION".into(), "a".into()), ("CALOUD_ENV".into(), "verify".into())],
            tag: "web".into(),
        };
        let key = |j: &BuildJob, rev: &str| fingerprint(&root, &rev.repeat(40), j, 1, "kit").unwrap();
        let original = key(&job, "a");
        assert!(pinned(&job));
        job.service = "worker".into();
        job.tag = "worker".into();
        job.args[1].1 = "prod".into();
        assert_eq!(original, key(&job, "b"));
        fs::write(job.context.join("input"), "changed").unwrap();
        let changed = key(&job, "b");
        assert_ne!(original, changed);
        job.args[0].1 = "b".into();
        assert_ne!(changed, key(&job, "b"));
        job.inline = Some("FROM alpine\nARG CALOUD_ENV".into());
        assert!(!pinned(&job));
        let env = key(&job, "a");
        job.args[1].1 = "verify".into();
        assert_ne!(env, key(&job, "a"));
        job.inline = Some("# syntax=docker/dockerfile:1.7\nFROM rust:1".into());
        let standard = key(&job, "a");
        job.args[1].1 = "prod".into();
        assert_eq!(standard, key(&job, "a"));
        job.inline = Some("# syntax=example/frontend:1\nFROM rust:1".into());
        let custom = key(&job, "a");
        job.args[1].1 = "verify".into();
        assert_ne!(custom, key(&job, "a"));
        // Info: (20261227 - Luphia) FR-CI-12 內部階段可重用，外部映像仍需解析。
        job.inline = Some(format!(
            "FROM python@sha256:{} AS codecs\nFROM scratch\nCOPY --from=codecs /w /w",
            "a".repeat(64)
        ));
        assert!(pinned(&job));
        job.inline = Some("FROM scratch\nCOPY --from=other /w /w".into());
        assert!(!pinned(&job));
        job.inline = Some("FROM scratch\nCOPY --from=0 /w /w".into());
        assert!(!pinned(&job));
        job.context = root.clone();
        assert_ne!(key(&job, "b"), key(&job, "a"));
        fs::remove_dir_all(base).unwrap();
    }
}
