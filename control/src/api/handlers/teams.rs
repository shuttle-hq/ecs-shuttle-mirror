use std::str::FromStr;

use axum::{
    extract::{Path, State},
    Json,
};
use chrono::Utc;
use email_address::EmailAddress;
use sha2::{Digest, Sha256};
use shuttle_common::models::{
    error::ApiError,
    team::{
        AddTeamMemberRequest, TeamListResponse, TeamMembersResponse, TeamMembership, TeamResponse,
        TeamRole,
    },
};
use tracing::instrument;

use crate::{
    api::{
        error::{Expired, Invalid, MissingField, NotFound, PermissionError},
        extractors::user_is_growth,
        ApiState,
    },
    constants::{flags::FF_TEAMS, GROWTH_TIER_DEFAULT_TEAM_SEATS},
    email::{send_email, ShuttleEmailData},
    state::{
        types::{InviteId, UserId},
        users::{User, UserManager},
        Database,
    },
};

/// Turn a user id + role into a populated TeamMembership with Auth0 fields
async fn into_membership(
    db: Database,
    users: std::sync::Arc<UserManager>,
    user_id: &UserId,
    role: TeamRole,
) -> Result<TeamMembership, ApiError> {
    let (nickname, picture, email) = users
        .get_auth0_user(&db.get_bare_user_by_id(user_id).await?.ok_or_else(|| {
            // if looking up the owner (team) we should '404 team not found' instead of '500 team member has gone missing!!!'
            if role == TeamRole::Owner {
                NotFound("team").into()
            } else {
                ApiError::internal("could not find team member")
            }
        })?)
        .await
        // ignore error when trying to populate auth0 fields since they are non-crucial
        .inspect_err(|e| {
            tracing::error!(
                error = e as &dyn std::error::Error,
                "Failed fetching auth0 details for user"
            );
        })
        .ok()
        .flatten()
        .map(|u| (Some(u.nickname), Some(u.picture), u.email))
        .unwrap_or_default();

    Ok(TeamMembership {
        user_id: user_id.to_string(),
        role,
        nickname,
        picture,
        email,
    })
}

#[utoipa::path(
    get,
    path = "/teams",
    responses(
        (status = OK, body = TeamListResponse),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.user.id = %user.id,
))]
pub async fn get_teams(
    user: User,
    State(ApiState { db, users, .. }): State<ApiState>,
) -> Result<Json<TeamListResponse>, ApiError> {
    let team_ids = db.list_team_memberships(&user.id).await?;

    let mut teams = Vec::new();
    for team_id in team_ids {
        teams.push(TeamResponse {
            id: team_id.to_string(),
            name: team_id.to_string(),
            membership: into_membership(db.clone(), users.clone(), &user.id, TeamRole::Admin)
                .await?,
        });
    }

    Ok(Json(TeamListResponse { teams }))
}

#[utoipa::path(
    get,
    path = "/teams/{team_id}/members",
    params(("team_id" = UserId, Path)),
    responses(
        (status = OK, body = TeamMembersResponse),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.team.id = %team_user_id,
    shuttle.user.id = %user.id,
))]
pub async fn get_team_members(
    user: User,
    // team ids are user ids for the time being
    Path(team_user_id): Path<UserId>,
    State(ApiState { db, users, .. }): State<ApiState>,
) -> Result<Json<TeamMembersResponse>, ApiError> {
    if !user.is_admin() && !db.is_team_member(&team_user_id, &user.id).await? {
        return Err(PermissionError(String::from("You are not a member of this team")).into());
    }

    let mut members = Vec::new();
    // add the owner
    members.push(into_membership(db.clone(), users.clone(), &team_user_id, TeamRole::Owner).await?);
    // add all non-owner members of the team
    for user_id in db.list_team_members(&team_user_id).await? {
        // all members are admins until changing it is added
        members.push(into_membership(db.clone(), users.clone(), &user_id, TeamRole::Admin).await?);
    }

    let invites = db
        .get_team_invites(&team_user_id)
        .await?
        .into_iter()
        .map(|inv| inv.into_response())
        .collect();

    Ok(Json(TeamMembersResponse { members, invites }))
}

#[utoipa::path(
    post,
    path = "/teams/{team_id}/members",
    params(("team_id" = UserId, Path)),
    request_body(content = AddTeamMemberRequest),
    responses(
        (status = OK, body = String, content_type = "application/json"),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNPROCESSABLE_ENTITY),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.team.id = %team_user_id,
    shuttle.user.id = %user.id,
))]
pub async fn post_team_member(
    user: User,
    // team ids are user ids for the time being
    Path(team_user_id): Path<UserId>,
    State(ApiState {
        db,
        shuttle_env,
        email_client,
        users,
        ..
    }): State<ApiState>,
    Json(req): Json<AddTeamMemberRequest>,
) -> Result<Json<String>, ApiError> {
    // TODO: add check that calling user is team admin when that exists
    let is_member = db.is_team_member(&team_user_id, &user.id).await?;
    let is_team_owner = user.id == team_user_id;
    if !user.is_admin() && !is_member {
        return Err(PermissionError(String::from("Only team admins can add members")).into());
    }
    // Non-owner members (admins) have access to this (regardless of flag and tier)
    // even when they don't have the flag or tier themselves,
    // thus skipping this check. They inherit the feature so to say.
    if is_team_owner && !user.has_flag(FF_TEAMS)? {
        user_is_growth(&user)?;
    }

    // admins can always add/invite beyond the limit
    if !user.is_admin() {
        let owner = 1;
        let added_members = db.team_member_count(&team_user_id).await?;
        let invited_members = db.team_invite_count(&team_user_id).await?;

        let member_count = owner + added_members + invited_members;

        if member_count >= GROWTH_TIER_DEFAULT_TEAM_SEATS as i64 {
            return Err(PermissionError(String::from("Max number of team seats reached")).into());
        }
    }

    // TODO: use req.role

    let res = if let Some(user_id) = req.user_id {
        let user_id = UserId::from_str(&user_id)?;
        db.add_team_member(&team_user_id, &user_id).await?;

        format!("Added {} to team {}", user_id.as_ref(), team_user_id)
    } else if let Some(email) = req.email {
        let email = EmailAddress::parse_with_options(
            &email,
            email_address::Options::default()
                .with_required_tld()
                .without_domain_literal()
                .without_display_text(),
        )
        .map_err(|_| Invalid("email address".to_owned()))?;
        let id = db.create_team_invite(&team_user_id, &email).await?;
        let invite_redeem_url = format!(
            "{}/team-invite?invite_id={}",
            shuttle_env.console_base_url(),
            id
        );
        let inviter_string = users
            .get_auth0_user(&user)
            .await?
            .map(|u| format!("{} ({})", u.nickname, u.email.unwrap_or_default()))
            .unwrap_or_else(|| user.id.to_string());
        let email_data = ShuttleEmailData::TeamInvite {
            user_sender: inviter_string,
            // TODO: use team name when it exists
            team_name: team_user_id.to_string(),
            accept_link: invite_redeem_url,
        };
        send_email(
            &email_client,
            &email.email(),
            &email_data,
            None,
            shuttle_env,
        )
        .await
        .map_err(|err| ApiError::internal_safe("Email system error", err))?;

        format!("Invite sent for team {team_user_id}")
    } else {
        return Err(MissingField.into());
    };

    Ok(Json(res))
}

#[utoipa::path(
    delete,
    path = "/teams/{team_id}/members/{user_id}",
    params(("team_id" = UserId, Path), ("user_id" = UserId, Path)),
    responses(
        (status = OK, body = String, content_type = "application/json"),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.team.id = %team_user_id,
    shuttle.user.id = %user.id,
))]
pub async fn delete_team_member(
    user: User,
    // team ids are user ids for the time being
    Path((team_user_id, member_user_id)): Path<(UserId, UserId)>,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<String>, ApiError> {
    // TODO: add check that calling user is team admin when that exists
    if !user.is_admin() && !db.is_team_member(&team_user_id, &user.id).await? {
        return Err(PermissionError(String::from("Only team admins can remove members")).into());
    }
    if team_user_id == member_user_id {
        return Err(PermissionError(String::from("Team owner can't be removed")).into());
    }

    db.remove_team_member(&team_user_id, &member_user_id)
        .await?;

    Ok(Json(format!(
        "Removed {} from team {}",
        member_user_id.as_ref(),
        team_user_id
    )))
}

#[utoipa::path(
    get,
    path = "/team-invites/{invite_id}/claim",
    params(("invite_id" = InviteId, Path)),
    responses(
        (status = OK, body = String, content_type = "application/json"),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.team_invite.id = invite_id.as_ref(),
))]
pub async fn get_claim_team_invite(
    user: User,
    Path(invite_id): Path<InviteId>,
    State(ApiState { db, users, .. }): State<ApiState>,
) -> Result<Json<String>, ApiError> {
    let invite = db
        .get_team_invite(&invite_id)
        .await?
        .ok_or(NotFound("invite"))?;

    if invite.expires_at <= Utc::now() {
        return Err(Expired("Team invite expired. Ask for a new one.").into());
    }
    let Some(auth0_user) = users.get_auth0_user(&user).await? else {
        return Err(ApiError::internal(
            "User is not linked to an Auth0 user. Use a different account or invite by User ID.",
        ));
    };
    let Some(email) = auth0_user.email else {
        return Err(ApiError::internal(
            "User does not have an email address. Use a different account or invite by User ID.",
        ));
    };
    if Sha256::digest(email.as_bytes()).as_slice() != invite.email_hash {
        return Err(PermissionError(
            String::from("Email address mismatch. Use a different account with an email that matches the invited one.")
        ).into());
    }

    db.resolve_team_invite(&invite_id, &invite.team_id, &user.id)
        .await?;

    Ok(Json(format!("Accepted invite to team {}", invite.team_id)))
}

#[utoipa::path(
    delete,
    path = "/teams/{team_id}/invites/{invite_id}",
    params(("team_id" = UserId, Path), ("invite_id" = InviteId, Path)),
    responses(
        (status = OK, body = String, content_type = "application/json"),
        (status = NOT_FOUND),
        (status = BAD_REQUEST),
        (status = UNAUTHORIZED),
    ),
)]
#[instrument(skip_all, fields(
    shuttle.team.id = %team_user_id,
    shuttle.user.id = %user.id,
))]
pub async fn delete_team_invite(
    user: User,
    // team ids are user ids for the time being
    Path((team_user_id, invite_id)): Path<(UserId, InviteId)>,
    State(ApiState { db, .. }): State<ApiState>,
) -> Result<Json<String>, ApiError> {
    // TODO: add check that calling user is team admin when that exists
    if !user.is_admin() && !db.is_team_member(&team_user_id, &user.id).await? {
        return Err(PermissionError(String::from("Only team admins can remove invites")).into());
    }

    db.delete_team_invite(&invite_id, &team_user_id).await?;

    Ok(Json(format!("Removed invite {}", invite_id.as_ref())))
}
