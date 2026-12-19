//! Info: (20261219 - Luphia) App REST handler：只做 HTTP 轉換，邏輯在 `service`（FR-APP-*）。
use crate::error::ApiResult;
use crate::service::AppInput;
use crate::{service, AppState, CurrentUser};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use caloud_core::model::App;
use serde::Deserialize;
use serde_json::Value;

pub async fn list(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Vec<App>>> {
    Ok(Json(service::list_apps(&s, &me).await?))
}

pub async fn create(State(s): State<AppState>, me: CurrentUser, Json(b): Json<AppInput>) -> ApiResult<(StatusCode, Json<App>)> {
    let app = service::create_app(&s, &me, b).await?;
    Ok((StatusCode::CREATED, Json(app)))
}

pub async fn get(State(s): State<AppState>, me: CurrentUser, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(service::get_app(&s, &me, &id).await?))
}

pub async fn update(State(s): State<AppState>, me: CurrentUser, Path(id): Path<String>, Json(b): Json<AppInput>) -> ApiResult<Json<App>> {
    Ok(Json(service::update_app(&s, &me, &id, b).await?))
}

pub async fn deploy(State(s): State<AppState>, me: CurrentUser, Path(id): Path<String>) -> ApiResult<StatusCode> {
    service::deploy_app(&s, &me, &id).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn stop(State(s): State<AppState>, me: CurrentUser, Path(id): Path<String>) -> ApiResult<StatusCode> {
    service::stop_app(&s, &me, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct RemoveQuery {
    #[serde(default)]
    purge_volumes: bool,
}

pub async fn remove(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
    Query(q): Query<RemoveQuery>,
) -> ApiResult<StatusCode> {
    service::delete_app(&s, &me, &id, q.purge_volumes).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct LogsQuery {
    service: Option<String>,
    tail: Option<u32>,
    /// Info: (20261219 - Luphia) `containers`（預設）或 `deploy`（FR-APP-17）
    source: Option<String>,
}

pub async fn logs(State(s): State<AppState>, me: CurrentUser, Path(id): Path<String>, Query(q): Query<LogsQuery>) -> ApiResult<String> {
    service::app_logs(&s, &me, &id, q.service.as_deref(), q.tail, q.source.as_deref()).await
}

/// Info: (20261219 - Luphia) FR-APP-19：容器清單與結構化 log（log 檢視器）
pub async fn container_logs(
    State(s): State<AppState>,
    me: CurrentUser,
    Path(id): Path<String>,
    Query(q): Query<crate::service::container_logs::LogsQuery>,
) -> ApiResult<Json<caloud_core::agent::ContainerLogs>> {
    Ok(Json(service::app_container_logs(&s, &me, &id, q).await?))
}
