//! Info: (20261219 - Luphia) 用戶托管網域 REST handler：只做 HTTP 轉換，邏輯在 `service::user_domains`（FR-DOM-11～15，ADR 0038）
//! Info: (20261219 - Luphia) 與 `service::claims`（FR-DOM-16、FR-DOM-17，ADR 0043）。
use crate::error::ApiResult;
use crate::service::claims;
use crate::service::user_domains::{self as ud, Host, HostTarget, HostedDomain};
use crate::{AppState, CurrentUser};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    all: bool,
}

pub async fn list(State(s): State<AppState>, me: CurrentUser, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    Ok(Json(ud::list(&s, &me, q.all).await?))
}

#[derive(Deserialize)]
pub struct HostDomain {
    hostname: String,
}

pub async fn create(State(s): State<AppState>, me: CurrentUser, Json(b): Json<HostDomain>) -> ApiResult<(StatusCode, Json<HostedDomain>)> {
    Ok((StatusCode::CREATED, Json(ud::host_domain(&s, &me, &b.hostname).await?)))
}

pub async fn verify(State(s): State<AppState>, me: CurrentUser, Path(domain): Path<String>) -> ApiResult<Json<HostedDomain>> {
    Ok(Json(ud::verify(&s, &me, &domain).await?))
}

pub async fn remove(State(s): State<AppState>, me: CurrentUser, Path(domain): Path<String>) -> ApiResult<StatusCode> {
    ud::release(&s, &me, &domain).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct CreateHost {
    hostname: String,
    #[serde(flatten)]
    target: HostTarget,
}

pub async fn create_host(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(domain): Path<String>,
    Json(b): Json<CreateHost>,
) -> ApiResult<(StatusCode, Json<Host>)> {
    Ok((
        StatusCode::CREATED,
        Json(ud::create_host(&s, &me, &domain, &b.hostname, b.target).await?),
    ))
}

pub async fn targets(State(s): State<AppState>, me: CurrentUser, Path(hostname): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(ud::targets(&s, &me, &hostname).await?))
}

pub async fn set_host(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(hostname): Path<String>,
    Json(b): Json<HostTarget>,
) -> ApiResult<Json<Host>> {
    Ok(Json(ud::set_host(&s, &me, &hostname, b).await?))
}

pub async fn check_host(State(s): State<AppState>, me: CurrentUser, Path(hostname): Path<String>) -> ApiResult<Json<Host>> {
    Ok(Json(ud::check_host(&s, &me, &hostname).await?))
}

pub async fn remove_host(State(s): State<AppState>, me: CurrentUser, Path(hostname): Path<String>) -> ApiResult<StatusCode> {
    ud::delete_host(&s, &me, &hostname).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn settings(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Value>> {
    Ok(Json(ud::settings(&s, &me).await?))
}

#[derive(Deserialize)]
pub struct Settings {
    max_domains: i64,
    max_hosts: i64,
}

pub async fn set_settings(State(s): State<AppState>, me: CurrentUser, Json(b): Json<Settings>) -> ApiResult<Json<Value>> {
    Ok(Json(ud::set_settings(&s, &me, b.max_domains, b.max_hosts).await?))
}

#[derive(Deserialize)]
pub struct UserLimit {
    max_domains: Option<i64>,
}

pub async fn set_user_limit(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(account): Path<String>,
    Json(b): Json<UserLimit>,
) -> ApiResult<Json<Value>> {
    Ok(Json(ud::set_user_limit(&s, &me, &account, b.max_domains).await?))
}

// Info: (20261219 - Luphia) ───────────────────────── 申請平臺子網域（FR-DOM-16、FR-DOM-17，ADR 0043） ─────────────────────────

#[derive(Deserialize)]
pub struct ClaimQuery {
    #[serde(default)]
    name: String,
    #[serde(default)]
    pool: Option<String>,
}

pub async fn check_claim(State(s): State<AppState>, me: CurrentUser, Query(q): Query<ClaimQuery>) -> ApiResult<Json<Value>> {
    Ok(Json(claims::check(&s, &me, &q.name, q.pool.as_deref()).await?))
}

#[derive(Deserialize)]
pub struct ClaimBody {
    name: String,
    #[serde(default)]
    pool: Option<String>,
}

pub async fn claim(State(s): State<AppState>, me: CurrentUser, Json(b): Json<ClaimBody>) -> ApiResult<(StatusCode, Json<HostedDomain>)> {
    Ok((StatusCode::CREATED, Json(claims::claim(&s, &me, &b.name, b.pool.as_deref()).await?)))
}

#[derive(Deserialize)]
pub struct TiersBody {
    tiers: Vec<claims::Tier>,
}

pub async fn set_tiers(State(s): State<AppState>, me: CurrentUser, Json(b): Json<TiersBody>) -> ApiResult<Json<Value>> {
    Ok(Json(claims::set_tiers(&s, &me, b.tiers).await?))
}

#[derive(Deserialize)]
pub struct QuotasBody {
    quotas: BTreeMap<String, Option<i64>>,
}

pub async fn set_user_claims(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(account): Path<String>,
    Json(b): Json<QuotasBody>,
) -> ApiResult<Json<Value>> {
    Ok(Json(claims::set_user_quotas(&s, &me, &account, b.quotas).await?))
}
