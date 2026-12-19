//! Info: (20261219 - Luphia) 後台 Admin API（docs/06 §3.6）：只做請求解析，業務邏輯在 `service::admin`。
use crate::error::ApiResult;
use crate::service::admin::{self as svc, BlockedHost, DomainPool, Node, PoolInput, ReservedName};
use crate::service::environments as envs;
use crate::{AppState, CurrentUser};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use caloud_core::placement::NodeStatus;
use serde::Deserialize;
use serde_json::{json, Value};

pub async fn list_pools(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<DomainPool>>> {
    Ok(Json(svc::list_pools(&s, &me).await?))
}

pub async fn create_pool(
    State(s): State<AppState>,
    me: CurrentUser,
    Json(b): Json<PoolInput>,
) -> ApiResult<(StatusCode, Json<DomainPool>)> {
    Ok((StatusCode::CREATED, Json(svc::create_pool(&s, &me, b).await?)))
}

pub async fn update_pool(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(root): Path<String>,
    Json(b): Json<PoolInput>,
) -> ApiResult<Json<DomainPool>> {
    Ok(Json(svc::update_pool(&s, &me, &root, b).await?))
}

pub async fn delete_pool(State(s): State<AppState>, me: CurrentUser, Path(root): Path<String>) -> ApiResult<StatusCode> {
    svc::delete_pool(&s, &me, &root).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct NameBody {
    name: String,
}

pub async fn list_reserved(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<ReservedName>>> {
    Ok(Json(svc::list_reserved(&s, &me).await?))
}

pub async fn add_reserved(
    State(s): State<AppState>,
    me: CurrentUser,
    Json(b): Json<NameBody>,
) -> ApiResult<(StatusCode, Json<ReservedName>)> {
    Ok((StatusCode::CREATED, Json(svc::add_reserved(&s, &me, &b.name).await?)))
}

pub async fn remove_reserved(State(s): State<AppState>, me: CurrentUser, Path(name): Path<String>) -> ApiResult<StatusCode> {
    svc::remove_reserved(&s, &me, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct BlockBody {
    hostname: String,
    reason: String,
}

pub async fn list_blocked(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<BlockedHost>>> {
    Ok(Json(svc::list_blocked(&s, &me).await?))
}

pub async fn block_host(
    State(s): State<AppState>,
    me: CurrentUser,
    Json(b): Json<BlockBody>,
) -> ApiResult<(StatusCode, Json<BlockedHost>)> {
    Ok((StatusCode::CREATED, Json(svc::block_host(&s, &me, &b.hostname, &b.reason).await?)))
}

pub async fn unblock_host(State(s): State<AppState>, me: CurrentUser, Path(hostname): Path<String>) -> ApiResult<StatusCode> {
    svc::unblock_host(&s, &me, &hostname).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct KindBody {
    kind: String,
}

pub async fn subdomain_id(State(s): State<AppState>, me: CurrentUser, Json(b): Json<KindBody>) -> ApiResult<Json<Value>> {
    let (id, hostname) = svc::preview_env_id(&s, &me, &b.kind).await?;
    Ok(Json(json!({ "id": id, "hostname": hostname })))
}

pub async fn list_nodes(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<Node>>> {
    Ok(Json(svc::list_nodes(&s, &me).await?))
}

#[derive(Deserialize, Default)]
pub struct JoinBody {
    expires_in_minutes: Option<i64>,
}

pub async fn join_token(State(s): State<AppState>, me: CurrentUser, body: Option<Json<JoinBody>>) -> ApiResult<(StatusCode, Json<Value>)> {
    let b = body.map(|Json(b)| b).unwrap_or_default();
    let (token, expires_at) = svc::create_join_token(&s, &me, b.expires_in_minutes).await?;
    Ok((StatusCode::CREATED, Json(json!({ "token": token, "expires_at": expires_at }))))
}

pub async fn drain_node(State(s): State<AppState>, me: CurrentUser, Path(id): Path<String>) -> ApiResult<Json<Node>> {
    Ok(Json(svc::set_node_status(&s, &me, &id, NodeStatus::Draining).await?))
}

pub async fn activate_node(State(s): State<AppState>, me: CurrentUser, Path(id): Path<String>) -> ApiResult<Json<Node>> {
    Ok(Json(svc::set_node_status(&s, &me, &id, NodeStatus::Active).await?))
}

pub async fn delete_node(State(s): State<AppState>, me: CurrentUser, Path(id): Path<String>) -> ApiResult<StatusCode> {
    svc::delete_node(&s, &me, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// Info: (20261219 - Luphia) ───────────────────────── Runner 更新（ADR 0051） ─────────────────────────

pub async fn upgrade_preflight(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<Json<crate::service::upgrade::Preflight>> {
    Ok(Json(crate::service::upgrade::preflight(&s, &me, &id).await?))
}

pub async fn upgrade_node(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<crate::service::upgrade::NodeUpgrade>)> {
    Ok((StatusCode::ACCEPTED, Json(crate::service::upgrade::request(&s, &me, &id).await?)))
}

pub async fn upgrade_all(
    State(s): State<AppState>,
    me: CurrentUser,
) -> ApiResult<(StatusCode, Json<Vec<crate::service::upgrade::NodeUpgrade>>)> {
    Ok((StatusCode::ACCEPTED, Json(crate::service::upgrade::request_all(&s, &me).await?)))
}

pub async fn list_upgrades(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<crate::service::upgrade::NodeUpgrade>>> {
    Ok(Json(crate::service::upgrade::list(&s, &me).await?))
}

pub async fn cancel_upgrade(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<Json<crate::service::upgrade::NodeUpgrade>> {
    Ok(Json(crate::service::upgrade::cancel(&s, &me, &id).await?))
}

pub async fn get_upgrade_settings(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<crate::service::upgrade::Settings>> {
    Ok(Json(crate::service::upgrade::get_settings(&s, &me).await?))
}

pub async fn set_upgrade_settings(
    State(s): State<AppState>,
    me: CurrentUser,
    Json(b): Json<crate::service::upgrade::SettingsBody>,
) -> ApiResult<Json<crate::service::upgrade::Settings>> {
    Ok(Json(crate::service::upgrade::set_settings(&s, &me, b).await?))
}

/// Info: (20261219 - Luphia) FR-OPS-10、FR-DOM-05
pub async fn list_certs(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<crate::certs::Certificate>>> {
    Ok(Json(svc::list_certs(&s, &me).await?))
}

// Info: (20261219 - Luphia) ───────────────────────── 平臺環境（FR-OPS-13） ─────────────────────────

pub async fn list_envs(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<envs::Environment>>> {
    Ok(Json(envs::list(&s, &me).await?))
}

pub async fn create_env(
    State(s): State<AppState>,
    me: CurrentUser,
    Json(b): Json<envs::EnvInput>,
) -> ApiResult<(StatusCode, Json<envs::Environment>)> {
    Ok((StatusCode::CREATED, Json(envs::create(&s, &me, b).await?)))
}

pub async fn delete_env(State(s): State<AppState>, me: CurrentUser, Path(sub): Path<String>) -> ApiResult<StatusCode> {
    envs::delete(&s, &me, &sub).await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Debug, Deserialize)]
pub struct MigrateQuery {
    pub node: String,
}

/// Info: (20261219 - Luphia) FR-OPS-22（ADR 0048）：遷移預檢
pub async fn migrate_check(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(sub): Path<String>,
    axum::extract::Query(q): axum::extract::Query<MigrateQuery>,
) -> ApiResult<Json<crate::service::migrate::Check>> {
    Ok(Json(crate::service::migrate::check(&s, &me, &sub, &q.node).await?))
}

/// Info: (20261219 - Luphia) FR-OPS-22（ADR 0048）：遷移環境到指定節點
pub async fn migrate_env(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(sub): Path<String>,
    Json(b): Json<crate::service::migrate::MigrateInput>,
) -> ApiResult<(StatusCode, Json<crate::service::migrate::Migration>)> {
    Ok((
        StatusCode::ACCEPTED,
        Json(crate::service::migrate::migrate(&s, &me, &sub, b).await?),
    ))
}

/// Info: (20261219 - Luphia) FR-OPS-23（ADR 0049）：環境的遷移紀錄
pub async fn migrations(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(sub): Path<String>,
) -> ApiResult<Json<Vec<crate::service::migrate::Migration>>> {
    Ok(Json(crate::service::migrate::list(&s, &me, &sub).await?))
}

/// Info: (20261219 - Luphia) FR-OPS-23（ADR 0049）：在停止原節點前取消遷移
pub async fn cancel_migration(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<Json<crate::service::migrate::Migration>> {
    Ok(Json(crate::service::migrate::cancel(&s, &me, &id).await?))
}

/// Info: (20261219 - Luphia) FR-OPS-30（ADR 0054）：把系統服務的 volume 交給專案——預檢
pub async fn handover_check(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
    Json(input): Json<crate::service::handover::Input>,
) -> ApiResult<Json<crate::service::handover::Check>> {
    Ok(Json(crate::service::handover::check(&s, &me, &id, input).await?))
}

/// Info: (20261219 - Luphia) FR-OPS-30（ADR 0054）：清空專案的一個 volume（搬遷前；需要 confirm）
pub async fn handover_clear_target(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
    Json(input): Json<crate::service::handover::ClearInput>,
) -> ApiResult<Json<serde_json::Value>> {
    Ok(Json(crate::service::handover::clear_volume(&s, &me, &id, input).await?))
}

/// Info: (20261219 - Luphia) FR-OPS-30（ADR 0054）：開始搬遷（背景執行）
pub async fn handover_start(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
    Json(input): Json<crate::service::handover::Input>,
) -> ApiResult<(axum::http::StatusCode, Json<crate::service::handover::Handover>)> {
    let h = crate::service::handover::start(&s, &me, &id, input).await?;
    Ok((axum::http::StatusCode::ACCEPTED, Json(h)))
}

/// Info: (20261219 - Luphia) FR-OPS-30（ADR 0054）：最近的搬遷與進度
pub async fn handovers(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<crate::service::handover::Handover>>> {
    Ok(Json(crate::service::handover::list(&s, &me, &id).await?))
}

/// Info: (20261219 - Luphia) FR-OPS-30（ADR 0054）：取消進行中的搬遷
pub async fn handover_cancel(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<Json<crate::service::handover::Handover>> {
    Ok(Json(crate::service::handover::cancel(&s, &me, &id).await?))
}

/// Info: (20261219 - Luphia) FR-OPS-30（ADR 0054）：清空失敗後留下的目標 volume
pub async fn handover_clear(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<Json<crate::service::handover::Handover>> {
    Ok(Json(crate::service::handover::clear(&s, &me, &id).await?))
}

/// Info: (20261219 - Luphia) FR-CI-06（ADR 0021）：建置資源與每月建置分鐘
pub async fn build_settings(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<serde_json::Value>> {
    Ok(Json(crate::service::build::get(&s, &me).await?))
}

pub async fn set_build_settings(
    State(s): State<AppState>,
    me: CurrentUser,
    Json(b): Json<crate::service::build::Settings>,
) -> ApiResult<Json<serde_json::Value>> {
    Ok(Json(crate::service::build::set(&s, &me, b).await?))
}

// Info: (20261219 - Luphia) ───────────────────────── 自動搬移（ADR 0039） ─────────────────────────

pub async fn failover(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Value>> {
    Ok(Json(crate::service::failover::view(&s, &me).await?))
}

#[derive(Deserialize)]
pub struct FailoverSettings {
    enabled: bool,
    threshold_minutes: i64,
}

pub async fn set_failover(State(s): State<AppState>, me: CurrentUser, Json(b): Json<FailoverSettings>) -> ApiResult<Json<Value>> {
    Ok(Json(crate::service::failover::set(&s, &me, b.enabled, b.threshold_minutes).await?))
}

#[derive(Deserialize)]
pub struct NodeFailover {
    enabled: bool,
}

pub async fn set_node_failover(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
    Json(b): Json<NodeFailover>,
) -> ApiResult<Json<Value>> {
    Ok(Json(crate::service::failover::set_node(&s, &me, &id, b.enabled).await?))
}

pub async fn delete_orphan(State(s): State<AppState>, me: CurrentUser, Path((id, env)): Path<(String, String)>) -> ApiResult<StatusCode> {
    crate::service::failover::delete_orphan(&s, &me, &id, &env).await?;
    Ok(StatusCode::NO_CONTENT)
}

// Info: (20261219 - Luphia) ───────────────────────── 固定 IP 池（ADR 0037、ADR 0040） ─────────────────────────

use crate::service::ips::{self, AssignInput, ForwardInput, IpAddress, IpInput};

pub async fn list_ips(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<IpAddress>>> {
    Ok(Json(ips::list(&s, &me).await?))
}

pub async fn create_ip(State(s): State<AppState>, me: CurrentUser, Json(b): Json<IpInput>) -> ApiResult<(StatusCode, Json<IpAddress>)> {
    Ok((StatusCode::CREATED, Json(ips::create(&s, &me, b).await?)))
}

pub async fn update_ip(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(address): Path<String>,
    Json(b): Json<IpInput>,
) -> ApiResult<Json<IpAddress>> {
    Ok(Json(ips::update(&s, &me, &address, b).await?))
}

pub async fn delete_ip(State(s): State<AppState>, me: CurrentUser, Path(address): Path<String>) -> ApiResult<StatusCode> {
    ips::delete(&s, &me, &address).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Info: (20261219 - Luphia) body 為 `{ kind, target }`，或 `null` 收回
pub async fn assign_ip(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(address): Path<String>,
    Json(b): Json<Option<AssignInput>>,
) -> ApiResult<Json<IpAddress>> {
    Ok(Json(ips::assign(&s, &me, &address, b).await?))
}

pub async fn release_ip(State(s): State<AppState>, me: CurrentUser, Path(address): Path<String>) -> ApiResult<Json<IpAddress>> {
    Ok(Json(ips::assign(&s, &me, &address, None).await?))
}

pub async fn check_ip(State(s): State<AppState>, me: CurrentUser, Path(address): Path<String>) -> ApiResult<Json<IpAddress>> {
    Ok(Json(ips::check(&s, &me, &address).await?))
}

// Info: (20261219 - Luphia) TCP port 轉發（FR-OPS-18，ADR 0041）
pub async fn list_ip_forwards(State(s): State<AppState>, me: CurrentUser, Path(address): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(ips::forwards(&s, &me, &address).await?))
}

pub async fn set_ip_forward(
    State(s): State<AppState>,
    me: CurrentUser,
    Path((address, port)): Path<(String, u32)>,
    Json(b): Json<ForwardInput>,
) -> ApiResult<Json<Value>> {
    Ok(Json(ips::set_forward(&s, &me, &address, port, b).await?))
}

#[derive(Deserialize)]
pub struct ForwardQuery {
    protocol: Option<String>,
}

pub async fn delete_ip_forward(
    State(s): State<AppState>,
    me: CurrentUser,
    Path((address, port)): Path<(String, u32)>,
    axum::extract::Query(q): axum::extract::Query<ForwardQuery>,
) -> ApiResult<Json<Value>> {
    Ok(Json(ips::delete_forward(&s, &me, &address, port, q.protocol.as_deref()).await?))
}

#[derive(Deserialize)]
pub struct SegmentInput {
    segment: Option<String>,
}

/// Info: (20261219 - Luphia) FR-OPS-19：節點的網段群組（ADR 0042）
pub async fn set_node_segment(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
    Json(b): Json<SegmentInput>,
) -> ApiResult<Json<Node>> {
    ips::set_node_segment(&s, &me, &id, b.segment).await?;
    Ok(Json(svc::get_node(&s, &id).await?))
}
