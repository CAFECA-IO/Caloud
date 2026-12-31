//! Info: (20261228 - Luphia) FR-OPS-41. Only a reviewed production manifest gets the broker.
use crate::envs::EnvRunner;
use anyhow::{ensure, Context};
use caloud_core::agent::{valid_env_id, EnvSpec, STRATEGY_RECREATE};
use ring::digest::{digest, SHA256};
use serde_yaml::Value;
use std::time::Duration;

pub async fn ready(env: &EnvRunner) -> bool {
    if !std::path::Path::new("/dev/tpmrm0").exists() {
        return false;
    }
    let Ok(rt) = env
        .docker(&["info", "--format", "{{json .Runtimes}}"], Duration::from_secs(5))
        .await
    else {
        return false;
    };
    if !rt.contains("\"runsc-tpm\"") {
        return false;
    }
    let mut cmd = tokio::process::Command::new("/usr/local/lib/caloud/tpm-broker.py");
    matches!(tokio::time::timeout(Duration::from_secs(15),cmd.arg("--check").kill_on_drop(true).output()).await,Ok(Ok(out)) if out.status.success())
}

fn sha(b: &[u8]) -> String {
    hex::encode(digest(&SHA256, b))
}
pub async fn overlay(env: &EnvSpec, compose: &caloud_orchestrator::ValidatedCompose, overlay: String) -> anyhow::Result<String> {
    if compose.doc.get("x-caloud-tpm").is_none() || env.kind == "verify" {
        return Ok(overlay);
    }
    ensure!(
        valid_env_id(&env.id)
            && env.kind == "production"
            && env.release.is_empty()
            && env.strategy == STRATEGY_RECREATE
            && env.prebuilt.is_empty()
            && env.gpus.is_empty(),
        "TPM requires exclusive production"
    );
    let commit = &env.source.as_ref().context("TPM requires a source revision")?.commit;
    ensure!(
        commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid revision"
    );
    let name = &compose.services[0];
    let image = compose.doc["services"][name]["image"].as_str().context("missing image")?;
    ensure!(
        !image.contains('$')
            && image
                .rsplit_once("@sha256:")
                .is_some_and(|(_, v)| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())),
        "TPM requires a pinned image"
    );
    let grant = format!("{} {}\n", commit, sha(env.compose.as_bytes()));
    let path = format!("/etc/caloud/tpm/{}.grant", env.id);
    ensure!(
        tokio::fs::read_to_string(path).await.context("missing TPM grant")? == grant,
        "TPM grant mismatch"
    );
    let dir = format!("/run/caloud-tpm/{}/{}", env.id, &sha(grant.as_bytes())[..32]);
    let socket = format!("{dir}/broker.sock");
    let _probe = tokio::net::UnixStream::connect(socket).await.context("TPM broker unavailable")?;
    let mut doc: Value = serde_yaml::from_str(&overlay)?;
    let svc = &mut doc["services"][name];
    svc["runtime"] = "runsc-tpm".into();
    svc["user"] = "65532:65532".into();
    svc["volumes"]
        .as_sequence_mut()
        .context("missing sandbox volumes")?
        .push(format!("{dir}:/run/caloud-tpm:ro").into());
    Ok(serde_yaml::to_string(&doc)?)
}

#[tokio::test]
async fn refuses_unapproved_or_nonproduction_mounts() {
    // Info: (20261228 - Luphia) FR-OPS-41
    let yaml = format!(
        "x-caloud-tpm: required\nservices:\n  node:\n    image: borg@sha256:{}\n",
        "1".repeat(64)
    );
    let compose = caloud_orchestrator::validate_with(&yaml, caloud_orchestrator::Policy::platform(0)).unwrap();
    for kind in ["production", "verify", "staging"] {
        let env:EnvSpec=serde_json::from_value(serde_json::json!({"kind":kind,"compose":yaml,"public_service":"node","id":"testonly","subnet_index":1,"strategy":STRATEGY_RECREATE,"source":{"commit":"a".repeat(40),"repo_url":"https://example.org/","compose_dir":""}})).unwrap();
        if kind == "verify" {
            assert_eq!(overlay(&env, &compose, "isolated".into()).await.unwrap(), "isolated");
            continue;
        }
        let err = overlay(&env, &compose, String::new()).await.unwrap_err();
        assert!(err.to_string().contains(if kind == "production" {
            "missing TPM grant"
        } else {
            "exclusive production"
        }));
    }
}

// Info: (20261231 - Luphia) FR-OPS-48 The workload cannot choose the Docker config directory.
fn pull_id(repo: &str, commit: &str, yaml: &str, image: &str) -> Option<String> {
    let (path, hash) = image.split_once("@sha256:")?;
    let package = path.strip_prefix("ghcr.io/")?;
    if !package.contains('/')
        || package.split('/').any(|part| {
            matches!(part, "" | "." | "..")
                || !part
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
        })
        || hash.len() != 64
        || commit.len() != 40
        || !hash.bytes().chain(commit.bytes()).all(|c| c.is_ascii_hexdigit())
        || repo.is_empty()
        || repo.contains('\0')
        || yaml.contains('\0')
    {
        return None;
    }
    Some(sha([repo, commit, yaml, image].join("\0").as_bytes()))
}

// Info: (20261231 - Luphia) FR-OPS-48 No auth material enters compose, the log or the guest.
pub async fn pull_approved(runner: &EnvRunner, env: &EnvSpec, compose: &caloud_orchestrator::ValidatedCompose) -> anyhow::Result<()> {
    if !matches!(env.kind.as_str(), "verify" | "production") || compose.doc.get("x-caloud-tpm").is_none() || compose.services.len() != 1 {
        return Ok(());
    }
    let source = env.source.as_ref().context("missing TPM source")?;
    let image = compose.doc["services"][&compose.services[0]]["image"]
        .as_str()
        .context("missing image")?;
    let Some(id) = pull_id(&source.repo_url, &source.commit, &env.compose, image) else {
        return Ok(());
    };
    let dir = format!("/run/caloud-pull/{id}");
    let file = format!("{dir}/config.json");
    if !tokio::fs::try_exists(&dir).await? {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        for path in ["/run/caloud-pull", &dir, &file] {
            let m = tokio::fs::symlink_metadata(path).await?;
            let valid = if path == file {
                m.is_file() && m.mode() & 0o077 == 0
            } else {
                m.is_dir() && m.mode() & 0o022 == 0
            };
            ensure!(valid && m.uid() == 0, "unsafe image authorization");
        }
    }
    let config = tokio::fs::read(&file).await?;
    let age = tokio::fs::metadata(&file).await?.modified()?.elapsed()?;
    ensure!(valid_pull_config(&config, age), "私有映像授權已過期或無效，請更新主機拉取設定。");
    pull_digest(runner, &dir, image).await
}

pub(crate) async fn pull_digest(runner: &EnvRunner, dir: &str, image: &str) -> anyhow::Result<()> {
    runner
        .docker(&["--config", dir, "pull", "--quiet", image], Duration::from_secs(300))
        .await
        .map_err(|_| anyhow::anyhow!("私有映像拉取失敗，請核對核准摘要、讀取權限與有效期限。"))?;
    let digests = runner
        .docker(
            &["image", "inspect", "--format", "{{json .RepoDigests}}", image],
            Duration::from_secs(10),
        )
        .await?;
    ensure!(
        serde_json::from_str::<Vec<String>>(&digests)?.iter().any(|d| d == image),
        "private image digest mismatch"
    );
    Ok(())
}

#[test]
fn private_pull_scope() {
    // Info: (20261231 - Luphia) FR-OPS-48
    let commit = "a".repeat(40);
    let image = format!("ghcr.io/org/pkg@sha256:{}", "b".repeat(64));
    let id = pull_id("repo", &commit, "yaml", &image).unwrap();
    assert_eq!(id, "60e356108a14cdf1b977530391bb7a3e5f060c2295b3100d12bc0dfac4084692");
    for (repo, rev, yaml, tag) in [
        ("other", commit.clone(), "yaml", image.clone()),
        ("repo", "c".repeat(40), "yaml", image.clone()),
        ("repo", commit.clone(), "other", image.clone()),
        ("repo", commit.clone(), "yaml", image.replace("pkg", "other")),
    ] {
        assert_ne!(pull_id(repo, &rev, yaml, &tag).unwrap(), id);
    }
    for tag in [
        "ghcr.io/org/pkg:latest",
        &image.replace("org", ".."),
        &image.replace("ghcr.io", "other"),
    ] {
        assert!(pull_id("repo", &commit, "yaml", tag).is_none());
    }
}

// Info: (20261231 - Luphia) FR-OPS-48 A helper refreshes credentials, a static token must expire.
fn valid_pull_config(bytes: &[u8], age: Duration) -> bool {
    use serde_json::Value as ValueConfig;
    let Ok(ValueConfig::Object(c)) = serde_json::from_slice::<ValueConfig>(bytes) else {
        return false;
    };
    if c.len() != 1 {
        return false;
    }
    if let Some(reg) = c.get("credHelpers").and_then(ValueConfig::as_object) {
        return reg.len() == 1
            && reg
                .get("ghcr.io")
                .and_then(ValueConfig::as_str)
                .is_some_and(|h| (1..=64).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    }
    let Some(reg) = c.get("auths").and_then(ValueConfig::as_object) else {
        return false;
    };
    let Some(auth) = reg.get("ghcr.io").and_then(ValueConfig::as_object) else {
        return false;
    };
    age < Duration::from_secs(300)
        && reg.len() == 1
        && auth.len() == 1
        && auth
            .get("registrytoken")
            .and_then(ValueConfig::as_str)
            .is_some_and(|s| (16..=8194).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()))
}
#[test]
fn private_config_expiry() {
    let token = br#"{"auths":{"ghcr.io":{"registrytoken":"0123456789abcdef"}}}"#;
    assert!(valid_pull_config(token, Duration::from_secs(299)));
    assert!(!valid_pull_config(token, Duration::from_secs(300)));
    assert!(!valid_pull_config(br#"{"auths":{"ghcr.io":{"auth":"bad"}}}"#, Duration::ZERO));
    assert!(valid_pull_config(
        br#"{"credHelpers":{"ghcr.io":"scoped"}}"#,
        Duration::from_secs(301)
    ));
}
