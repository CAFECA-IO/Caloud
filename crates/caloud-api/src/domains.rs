//! Info: (20261219 - Luphia) 網域 REST handler：只做 HTTP 轉換，邏輯在 `service`（FR-DOM-*）。
use crate::error::ApiResult;
use crate::{service, AppState, CurrentUser};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use caloud_core::model::Domain;
use serde::Deserialize;

pub async fn list(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<Domain>>> {
    Ok(Json(service::list_domains(&s, &me).await?))
}

#[derive(Deserialize)]
pub struct CreateDomain {
    hostname: String,
}

pub async fn create(State(s): State<AppState>, me: CurrentUser, Json(b): Json<CreateDomain>) -> ApiResult<(StatusCode, Json<Domain>)> {
    Ok((StatusCode::CREATED, Json(service::create_domain(&s, &me, &b.hostname).await?)))
}

pub async fn verify(State(s): State<AppState>, me: CurrentUser, Path(hostname): Path<String>) -> ApiResult<Json<Domain>> {
    Ok(Json(service::verify_domain(&s, &me, &hostname).await?))
}

pub async fn bind(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(hostname): Path<String>,
    Json(b): Json<service::BindInput>,
) -> ApiResult<Json<Domain>> {
    let d = service::bind_domain(&s, &me, &hostname, b).await?;
    Ok(Json(d))
}

#[derive(Deserialize)]
pub struct Claimable {
    claimable: bool,
}

/// Info: (20261219 - Luphia) FR-DOM-16：系統服務網域開放用戶申請子網域
pub async fn set_claimable(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(hostname): Path<String>,
    Json(b): Json<Claimable>,
) -> ApiResult<Json<Domain>> {
    Ok(Json(service::set_domain_claimable(&s, &me, &hostname, b.claimable).await?))
}

/// Info: (20261219 - Luphia) FR-DOM-16：系統服務網域能否開放申請子網域
pub async fn claimable_list(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<service::ClaimableOverview>> {
    Ok(Json(service::claimable_domains(&s, &me).await?))
}

/// Info: (20261219 - Luphia) FR-DOM-16：單一網域並檢查萬用字元 DNS
pub async fn claimable_get(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(hostname): Path<String>,
) -> ApiResult<Json<service::ClaimableDomain>> {
    Ok(Json(service::claimable_domain(&s, &me, &hostname).await?))
}

pub async fn remove(State(s): State<AppState>, me: CurrentUser, Path(hostname): Path<String>) -> ApiResult<StatusCode> {
    service::delete_domain(&s, &me, &hostname).await?;
    Ok(StatusCode::NO_CONTENT)
}
