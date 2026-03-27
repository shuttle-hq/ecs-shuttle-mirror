use std::collections::HashMap;

use axum::{
    extract::{Path, State},
    Json,
};
use shuttle_common::models::{
    error::ApiError,
    user::{UserResponse, UserUsageResponse},
};
use tracing::instrument;

use crate::{
    api::ApiState,
    orchestrator::analytics::{
        build_user_usage_response, AnalyticsError, UserOverview, UserProjectCombined,
    },
    state::{
        types::{ProjectId, UserId},
        users::User,
    },
};

#[utoipa::path(
    get,
    path = "/users/me",
    responses(
        (status = OK, body = UserResponse),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.user.id = %user.id.as_ref(),
))]
pub async fn get_self(user: User) -> Result<Json<UserResponse>, ApiError> {
    Ok(Json(user.into_response()))
}

// #[utoipa::path(
//     put,
//     path = "/users/reset-api-key",
//     responses(
//         (status = OK),
//         (status = UNAUTHORIZED),
//     ),
// )]
#[instrument(skip_all, fields(
    shuttle.user.id,
))]
pub async fn put_user_reset_key(
    State(ApiState { users, .. }): State<ApiState>,
    user: User,
) -> Result<(), ApiError> {
    Ok(users.reset_key(&user.id).await?)
}

#[utoipa::path(
    get,
    path = "/users/{user_id}/usage",
    tags = ["skip-contract-tests"],
    responses(
        (status = OK, body = UserUsageResponse, content_type = "application/json", example = json!({
            "billing_cycle": {
                "start": "2025-06-01",
                "end": "2025-06-30",
            },
            "user": {
                "custom_domains": {
                    "used": 1,
                    "limit": 3
                },
                "projects": {
                    "used": 2,
                    "limit": 10
                },
                "team_members": {
                    "used": 1,
                    "limit": 10
                }
            },
            "projects": {
                "proj_01J9YD2VFRK1Z13DNX6FZH2GP3": {
                    "build_minutes": {
                        "used": 0,
                        "limit": 100,
                    },
                    "vcpu": {
                        "reserved_hours": 0.25,
                        "billable_hours": 2.1,
                    },
                    "daily": [
                        {
                            "isodate": "2025-06-01",
                            "build_minutes": 0,
                            "reserved_vcpu_hours": 6.0,
                            "billable_vcpu_hours": 0.0,
                            "avg_cpu_utilised": 6.93,
                            "avg_mem_utilised": 1.0,
                            "max_cpu_reserved": 256.0,
                            "max_mem_reserved": 512.0,
                            "min_cpu_reserved": 256.0,
                            "min_mem_reserved": 512.0,
                            "runtime_minutes": 1440
                        }
                    ]
                },
                "proj_01JH2R9ZPBENVN5HDJK111MY4H": {
                    "build_minutes": {
                        "used": 2630,
                        "limit": 2000,
                    },
                    "vcpu": {
                        "reserved": 0.25,
                        "billable_hours": 2.1,
                    },
                    "daily": []
                }
            }
        })),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.user.id = %authenticated_user.id.as_ref(),
))]
pub async fn user_usage(
    State(ApiState {
        orchestrator,
        users,
        ..
    }): State<ApiState>,
    authenticated_user: User,
    Path(requested_user_id): Path<UserId>,
) -> Result<Json<UserUsageResponse>, ApiError> {
    let user = if authenticated_user.id == requested_user_id {
        authenticated_user
    } else if authenticated_user.is_admin() {
        users.get_user_by_id(&requested_user_id).await?
    } else {
        return Err(ApiError::forbidden(
            "The authenticated user does not match the user ID specified in the request.",
        ));
    };

    let metrics = match orchestrator
        .fetch_s3_json::<HashMap<ProjectId, UserProjectCombined>>("user_project_combined", &user.id)
        .await
    {
        Ok(metrics) => metrics,
        Err(AnalyticsError::NotFound(_)) => {
            // No data found for project metrics, return empty map.
            Default::default()
        }
        Err(err) => return Err(err.into()),
    };

    let user_overview = match orchestrator
        .fetch_s3_json::<UserOverview>("user_overview", &user.id)
        .await
    {
        Ok(metrics) => Some(metrics),
        Err(AnalyticsError::NotFound(_)) => {
            // No user data found.
            None
        }
        Err(err) => return Err(err.into()),
    };

    let usage_response = build_user_usage_response(&metrics, user_overview, &user)?;

    Ok(Json(usage_response))
}
