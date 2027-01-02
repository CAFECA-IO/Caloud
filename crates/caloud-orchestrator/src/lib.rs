//! Info: (20261219 - Luphia) 把使用者上傳的 docker compose 檔安全地跑起來。
//!
//! Info: (20261219 - Luphia) - [`policy`]：檢查 compose 檔，拒絕可逃逸到主機的設定
//! Info: (20261219 - Luphia) - [`git`]：安全地淺層取得公開儲存庫
//! Info: (20261219 - Luphia) - [`compose`]：產生 override（接上 edge 網路、加 label）並呼叫 `docker compose`
#![forbid(unsafe_code)]
pub mod compose;
pub mod git;
pub mod handoff;
pub mod logs;
pub mod policy;
pub mod sandbox;
pub mod transfer;

pub use compose::{ComposeFailed, ComposeRunner, DeploySpec, GitSource, ServiceStatus};
pub use policy::{prepare_platform, validate, validate_with, PlatformCompose, Policy, PolicyError, ValidatedCompose};

// Info: (20270101 - Luphia) FR-ENV-06 平台金鑰、檔案位置和授權不交給 Git、Docker 或 Compose 子程序。
fn child(binary: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(binary);
    for name in [
        "CALOUD_MASTER_KEY",
        "CALOUD_BACKUP_KEY",
        "CALOUD_BACKUP_KEY_FILE",
        "CALOUD_BACKUP_ACCESS",
        "CALOUD_BACKUP_STS_FILE",
        "CALOUD_BACKUP_TOKEN_FILE",
        "CALOUD_BACKUP_PUBLIC_JWK_FILE",
        "CALOUD_BACKUP_BORG_FILE",
    ] {
        cmd.env_remove(name);
    }
    cmd
}

#[cfg(test)]
#[test]
fn children_do_not_inherit_backup_settings() {
    let command = child("docker");
    for name in [
        "CALOUD_MASTER_KEY",
        "CALOUD_BACKUP_KEY",
        "CALOUD_BACKUP_KEY_FILE",
        "CALOUD_BACKUP_ACCESS",
        "CALOUD_BACKUP_STS_FILE",
        "CALOUD_BACKUP_TOKEN_FILE",
        "CALOUD_BACKUP_PUBLIC_JWK_FILE",
        "CALOUD_BACKUP_BORG_FILE",
    ] {
        assert!(command.as_std().get_envs().any(|(key, value)| key == name && value.is_none()));
    }
}
