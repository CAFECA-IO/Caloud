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
