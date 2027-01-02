//! Info: (20261231 - Luphia) FR-ENV-06 專案備份 REST 介面。
use crate::{auth::RecentUser, error::ApiResult, service::backup as ops, AppState, CurrentUser};
use axum::{
    extract::{rejection::JsonRejection, Path, State},
    Json,
};
use serde_json::Value;

// Info: (20270102 - Luphia) FR-ENV-06 比對原始路徑，拒絕查詢參數與編碼別名。沒有依請求開檔或向外連線。
pub(crate) async fn identity(State(s): State<AppState>, uri: axum::http::Uri) -> ApiResult<Json<Value>> {
    let doc = s
        .backup_identity
        .as_ref()
        .and_then(|key| key.document(uri.path_and_query()?.as_str()));
    doc.cloned().map(Json).ok_or(crate::ApiError::NotFound)
}

pub(crate) async fn destination(State(s): State<AppState>, me: CurrentUser) -> ApiResult<Json<Value>> {
    ops::admin_status(&s, &me).await.map(Json)
}

pub(crate) async fn configure(
    State(s): State<AppState>,
    RecentUser(me): RecentUser,
    input: Result<Json<ops::Destination>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    // Info: (20261231 - Luphia) FR-ENV-06 JSON 解碼失敗也不可在回應或日誌中重現憑證欄位。
    let Json(input) = input.map_err(|_| crate::error::ApiError::BadRequest("儲存設定格式無效。".into()))?;
    ops::configure(&s, &me, input).await.map(Json)
}

pub(crate) async fn status(State(s): State<AppState>, me: CurrentUser, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    ops::status(&s, &me, &id).await.map(Json)
}

pub(crate) async fn schedule(
    State(s): State<AppState>,
    RecentUser(me): RecentUser,
    Path(id): Path<String>,
    Json(input): Json<ops::Schedule>,
) -> ApiResult<Json<Value>> {
    ops::schedule(&s, &me, &id, input).await.map(Json)
}

// Info: (20270101 - Luphia) FR-ENV-06 平台單次預檢僅接受近期網站登入及原部署範圍。
pub(crate) async fn admin_preflight(
    State(s): State<AppState>,
    RecentUser(me): RecentUser,
    Path(id): Path<String>,
    input: Result<Json<ops::AdminPreflight>, JsonRejection>,
) -> ApiResult<Json<Value>> {
    me.require_admin()?;
    let Json(input) = input.map_err(|_| crate::error::ApiError::BadRequest("請重新整理後核對部署範圍。".into()))?;
    ops::admin_preflight(&s, &me, &id, input).await.map(Json)
}

pub(crate) async fn preflight(
    State(s): State<AppState>,
    RecentUser(me): RecentUser,
    Path(id): Path<String>,
    Json(input): Json<ops::Request>,
) -> ApiResult<Json<Value>> {
    ops::preflight(&s, &me, &id, input).await.map(Json)
}

pub(crate) async fn create(
    State(s): State<AppState>,
    RecentUser(me): RecentUser,
    Path(id): Path<String>,
    Json(input): Json<ops::Request>,
) -> ApiResult<Json<Value>> {
    ops::start(&s, &me, &id, None, input).await.map(Json)
}

pub(crate) async fn details(State(s): State<AppState>, me: CurrentUser, Path((id, job)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    ops::details(&s, &me, &id, &job).await.map(Json)
}

pub(crate) async fn verify(
    State(s): State<AppState>,
    RecentUser(me): RecentUser,
    Path((id, job)): Path<(String, String)>,
    Json(input): Json<ops::Request>,
) -> ApiResult<Json<Value>> {
    ops::start(&s, &me, &id, Some(&job), input).await.map(Json)
}
