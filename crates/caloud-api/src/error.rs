use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("請先登入")]
    Unauthorized,
    #[error("權限不足")]
    Forbidden,
    /// Info: (20261219 - Luphia) 403，附說明
    #[error("{0}")]
    ForbiddenMsg(String),
    #[error("找不到資源")]
    NotFound,
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Conflict(String),
    /// Info: (20261219 - Luphia) 409，另帶遷移計畫（FR-ENV-24，ADR 0053）：原節點放不下，需要擁有者確認後遷移
    #[error("{message}")]
    NeedsMigration { message: String, plan: serde_json::Value },
    /// Info: (20261219 - Luphia) 503：外部服務暫時無法使用（M7-36）
    #[error("{0}")]
    Unavailable(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        // Info: (20270101 - Luphia) FR-OPS-51 交易內額度檢查失敗時保留原服務。
        match e.as_database_error().map(|db| db.message()) {
            Some("SLOT_CLEANUP") => Self::Conflict("平行換版正在等待 Runner 確認另一槽已清除。".into()),
            Some("PINNED_BUSY") => Self::Conflict("指定節點已有驗證環境，請等清理完成後再試。".into()),
            Some("PINNED_IDENTITY") => Self::Conflict("固定 TPM 環境不得改派或取消綁定。".into()),
            Some("PINNED_CAPACITY") => Self::Conflict("指定節點不可用，或常駐服務、備份與一份驗證副本合計超額。請增加可用容量。".into()),
            Some("UNIQUE constraint failed: environments.node, environments.subnet_index") => {
                Self::Conflict("節點網段剛被配置，請重試。".into())
            }
            _ => ApiError::Internal(e.into()),
        }
    }
}

impl ApiError {
    /// Info: (20261219 - Luphia) 給使用者看的訊息；500 固定為「伺服器錯誤」並把細節寫入 log（NFR-SEC-03）
    pub fn public_message(&self) -> String {
        match self {
            ApiError::Internal(e) => {
                tracing::error!(error = ?e, "internal error");
                "伺服器錯誤，請稍後再試。".to_string()
            }
            other => other.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self {
            ApiError::Unauthorized => StatusCode::UNAUTHORIZED,
            ApiError::Forbidden | ApiError::ForbiddenMsg(_) => StatusCode::FORBIDDEN,
            ApiError::NotFound => StatusCode::NOT_FOUND,
            ApiError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ApiError::Conflict(_) | ApiError::NeedsMigration { .. } => StatusCode::CONFLICT,
            ApiError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            ApiError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let plan = match &self {
            ApiError::NeedsMigration { plan, .. } => Some(plan.clone()),
            _ => None,
        };
        let msg = self.public_message();
        let mut body = serde_json::json!({ "error": msg });
        if let Some(p) = plan {
            body["needs_migration"] = p;
        }
        (status, Json(body)).into_response()
    }
}

pub type ApiResult<T> = Result<T, ApiError>;
