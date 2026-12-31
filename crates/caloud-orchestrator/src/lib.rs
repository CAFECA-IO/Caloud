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
