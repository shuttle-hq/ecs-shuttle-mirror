use std::str::FromStr;

use auth0_client::users::OperateUsers;
use chrono::{DateTime, Utc};
use shuttle_backends_internal::key::ApiKey;
use shuttle_common::{
    models::{
        self,
        project::ComputeTier,
        user::{AccountTier, SubscriptionType, UserResponse},
    },
    secrets::Secret,
};
use sqlx::{postgres::PgRow, FromRow, Row};
use stripe::{StripeError, SubscriptionId, SubscriptionStatus};
use tracing::{debug, error, instrument, Instrument, Span};

use super::{models::BuildArchitecture, Database};
use crate::{
    api::error::Internal,
    config::aws_config_defaults,
    constants::{
        flags::{
            FF_EXTRA_PROJECTS_1, FF_EXTRA_PROJECTS_10, FF_EXTRA_PROJECTS_5, FF_FULL_OTEL_EXPORT,
        },
        EMPLOYEE_TIER_BUILD_MINUTES_LIMIT, EMPLOYEE_TIER_PROJECT_SLOTS, FREE_TIER_ACTIVE_PROJECTS,
        FREE_TIER_BUILD_MINUTES_LIMIT, FREE_TIER_DOMAINS_LIMIT, FREE_TIER_DOMAINS_LIMIT_PER_PROJ,
        FREE_TIER_PROJECT_SLOTS, GROWTH_TIER_BUILD_MINUTES_LIMIT, GROWTH_TIER_DEFAULT_TEAM_SEATS,
        GROWTH_TIER_PROJECT_SLOTS, PRO_TIER_DOMAINS_LIMIT, PRO_TIER_DOMAINS_LIMIT_PER_PROJ,
        PRO_TIER_PROJECT_SLOTS, PRO_TRIAL_TIER_DOMAINS_LIMIT,
        PRO_TRIAL_TIER_DOMAINS_LIMIT_PER_PROJ, PRO_TRIAL_TIER_PROJECT_SLOTS,
    },
    email::ShuttleEmailData,
    orchestrator::workers::mailer::MailerSqsEvent,
    state::types::UserId,
};

#[derive(Debug, thiserror::Error)]
pub enum UserMgrError {
    #[error("User not found.")]
    UserNotFound,
    #[error("Unauthorized. User not found.")]
    UnauthorizedUserNotFound,
    #[error("Encountered Auth0 user without an email address.")]
    MissingEmailAddress,
    #[error("State error: {0}")]
    State(#[from] crate::state::Error),
    #[error("Stripe error: {0}")]
    Stripe(#[from] StripeError),
    #[error("Auth0 error: {0}")]
    Auth0(#[from] auth0_client::error::Error),
    #[error("Sendgrid error: {0}")]
    Sendgrid(#[from] sendgrid::SendgridError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("SQS error: {0}")]
    Sqs(#[from] Box<aws_sdk_sqs::Error>),
    #[error("Internal: {0}")]
    Internal(#[from] crate::api::error::Internal<'static>),
}

impl UserMgrError {
    pub fn from_sqs(err: impl Into<aws_sdk_sqs::Error>) -> Self {
        Self::Sqs(Box::new(err.into()))
    }
}

/// Wrapper around Database that syncs User state against Stripe
pub struct UserManager {
    pub db: Database,
    pub stripe_client: stripe::Client,
    pub auth0_client: auth0_client::Auth0Client,
    sqs_mailer_client: SqsMailerClient,
}

impl UserManager {
    pub fn new(
        db: Database,
        stripe_client: stripe::Client,
        auth0_client: auth0_client::Auth0Client,
        sqs_mailer_client: SqsMailerClient,
    ) -> Self {
        Self {
            db,
            stripe_client,
            auth0_client,
            sqs_mailer_client,
        }
    }
}

impl UserManager {
    // Update tier leaving the subscription_id untouched.
    #[instrument(skip_all, fields(
        shuttle.user.tier = %tier,
        shuttle.user.id = user_id.as_ref(),
    ))]
    pub async fn update_tier(
        &self,
        user_id: &UserId,
        tier: &AccountTier,
    ) -> Result<(), UserMgrError> {
        self.db.set_user_tier(user_id, tier).await?;

        Ok(())
    }

    /// Suspend the given user, preventing them from making further requests to the API.
    #[instrument(skip_all, fields(
        shuttle.user.id = user_id.as_ref(),
    ))]
    pub async fn suspend_user(&self, user_id: &UserId) -> Result<(), UserMgrError> {
        self.db.set_user_suspended_at(user_id, true).await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = user_id.as_ref(),
    ))]
    pub async fn unsuspend_user(&self, user_id: &UserId) -> Result<(), UserMgrError> {
        self.db.set_user_suspended_at(user_id, false).await?;

        Ok(())
    }

    /// Synchronize the tiers with the subscription validity.
    /// Returns true if the user tier was changed.
    #[instrument(skip_all, fields(
        shuttle.user.auth0_id = user.auth0_id.as_deref(),
        shuttle.user.tier = %user.account_tier,
        shuttle.user.id = user.id.as_ref(),
    ))]
    async fn sync_tier(&self, user: &mut User) -> Result<bool, UserMgrError> {
        let should_sync_pro_sub = user.account_tier == AccountTier::Pro
            || user.account_tier == AccountTier::CancelledPro
            || user.account_tier == AccountTier::PendingPaymentPro;

        if !should_sync_pro_sub {
            return Ok(false);
        }

        let subscription_is_valid = self.subscription_is_valid(user).await?;

        if user.account_tier == AccountTier::CancelledPro && !subscription_is_valid {
            user.account_tier = AccountTier::Basic;
            self.update_tier(&user.id, &user.account_tier).await?;
            return Ok(true);
        }

        if user.account_tier == AccountTier::Pro && !subscription_is_valid {
            user.account_tier = AccountTier::PendingPaymentPro;
            self.update_tier(&user.id, &user.account_tier).await?;
            return Ok(true);
        }

        if user.account_tier == AccountTier::PendingPaymentPro && subscription_is_valid {
            user.account_tier = AccountTier::Pro;
            self.update_tier(&user.id, &user.account_tier).await?;
            return Ok(true);
        }

        Ok(false)
    }

    /// In case of an existing subscription, check if valid.
    #[instrument(skip_all)]
    async fn subscription_is_valid(&self, user: &User) -> Result<bool, UserMgrError> {
        if let Some(subscription_id) = user.pro_subscription_id()? {
            let subscription =
                stripe::Subscription::retrieve(&self.stripe_client, subscription_id, &[]).await?;
            debug!("subscription: {:?}", subscription);
            return Ok(subscription.status == SubscriptionStatus::Active
                || subscription.status == SubscriptionStatus::Trialing);
        }

        Ok(false)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = user.id.as_ref(),
        shuttle.user.auth0_id = user.auth0_id.as_deref(),
    ))]
    async fn populate_and_sync_user_subs(&self, user: &mut User) -> Result<(), UserMgrError> {
        user.subscriptions = Some(self.db.get_user_subscriptions(&user.id).await?);

        // Sync the user tier based on the subscription validity, if any.
        // TODO: Don't sync on every API call, make a cooldown with a synced_at column on subs
        self.sync_tier(user).await.inspect_err(|err| {
            error!(
                error = err as &dyn std::error::Error,
                "failed syncing account"
            );
        })?;
        debug!("synced account");

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = user.id.as_ref(),
        shuttle.user.auth0_id = user.auth0_id.as_deref(),
    ))]
    async fn populate_user_flags(&self, user: &mut User) -> Result<(), UserMgrError> {
        user.flags = Some(self.db.feature_flags(user.id.as_ref()).await?);

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = user_id.as_ref(),
        shuttle.user.auth0_id,
    ))]
    pub async fn get_user_by_id(&self, user_id: &UserId) -> Result<User, UserMgrError> {
        let mut user = self
            .db
            .get_bare_user_by_id(user_id)
            .await?
            .ok_or_else(|| UserMgrError::UserNotFound)?;

        Span::current().record("shuttle.user.auth0_id", user.auth0_id.as_deref());

        self.populate_and_sync_user_subs(&mut user).await?;
        self.populate_user_flags(&mut user).await?;

        Ok(user)
    }

    #[instrument(skip_all, fields(
        shuttle.user.auth0_id = auth0_id,
        shuttle.user.id,
    ))]
    pub async fn get_user_by_auth0_id(&self, auth0_id: &str) -> Result<User, UserMgrError> {
        let mut user = self
            .db
            .get_bare_user_by_auth0_id(auth0_id)
            .await?
            .ok_or_else(|| UserMgrError::UserNotFound)?;

        Span::current().record("shuttle.user.id", user.id.as_ref());

        self.populate_and_sync_user_subs(&mut user).await?;
        self.populate_user_flags(&mut user).await?;

        Ok(user)
    }

    #[instrument(skip_all, fields(
        shuttle.user.auth0_id,
        shuttle.user.id,
    ))]
    pub async fn get_user_by_key(&self, key: ApiKey) -> Result<User, UserMgrError> {
        let mut user = self
            .db
            .get_bare_user_by_key(key)
            .await?
            .ok_or_else(|| UserMgrError::UnauthorizedUserNotFound)?;

        let span = Span::current();
        span.record("shuttle.user.auth0_id", user.auth0_id.as_deref());
        span.record("shuttle.user.id", user.id.as_ref());

        self.populate_and_sync_user_subs(&mut user).await?;
        self.populate_user_flags(&mut user).await?;

        Ok(user)
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = user_id.as_ref(),
    ))]
    pub async fn reset_key(&self, user_id: &UserId) -> Result<(), UserMgrError> {
        let key = ApiKey::generate();

        self.db.update_user_key(user_id, key).await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = user_id.as_ref(),
        shuttle.user.subscription.id = subscription_id,
        shuttle.user.subscription.r#type = %subscription_type,
        shuttle.user.subscription.quantity = %subscription_quantity,
    ))]
    pub async fn insert_subscription(
        &self,
        user_id: &UserId,
        subscription_id: &str,
        subscription_type: &SubscriptionType,
        subscription_quantity: i32,
    ) -> Result<(), UserMgrError> {
        self.db
            .insert_subscription(
                user_id,
                subscription_id,
                subscription_type,
                subscription_quantity,
            )
            .await?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = user_id.as_ref(),
        shuttle.user.subscription.id = subscription_id,
        shuttle.user.subscription.r#type,
    ))]
    pub async fn delete_subscription(
        &self,
        user_id: &UserId,
        subscription_id: &str,
    ) -> Result<(), UserMgrError> {
        let subscription: Subscription = self
            .db
            .get_subscription(subscription_id)
            .await?
            .ok_or(Internal("subscription not found"))?;
        if &subscription.user_id != user_id {
            return Err(Internal("User id mismatched the user id on the subscription").into());
        }

        Span::current().record(
            "shuttle.user.subscription.r#type",
            subscription.r#type.to_string(),
        );

        if subscription.r#type == SubscriptionType::Pro {
            self.update_tier(user_id, &AccountTier::CancelledPro)
                .await?;
        } else {
            self.db.delete_subscription(subscription_id).await?;
        }

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = user.id.as_ref(),
        shuttle.user.auth0_id = user.auth0_id.as_deref(),
    ))]
    pub async fn get_auth0_user(
        &self,
        user: &User,
    ) -> Result<Option<auth0_client::users::UserResponse>, UserMgrError> {
        if let Some(auth0_id) = user.auth0_id.as_ref() {
            Ok(Some(self.auth0_client.get_user(auth0_id).await?))
        } else {
            Ok(None)
        }
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = user.id.as_ref(),
        shuttle.user.auth0_id = user.auth0_id.as_deref(),
    ))]
    async fn delete_auth0_user(&self, user: &User) -> Result<(), UserMgrError> {
        if let Some(auth0_id) = user.auth0_id.as_ref() {
            Ok(self.auth0_client.delete_user(auth0_id).await?)
        } else {
            Ok(())
        }
    }

    #[instrument(skip_all, fields(
        shuttle.user.id = user.id.as_ref(),
        shuttle.user.auth0_id = user.auth0_id.as_deref(),
    ))]
    pub async fn delete_user(&self, user: User) -> Result<(), UserMgrError> {
        self.delete_auth0_user(&user).await?;
        self.db.unset_feature_flags(user.id.as_ref()).await?;
        self.db.delete_all_team_memberships(&user.id).await?;
        self.db.mark_user_deleted(&user.id).await?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn get_auth0_users_by_email(&self, email: &str) -> Result<Vec<String>, UserMgrError> {
        Ok(self
            .auth0_client
            .get_users_by_email(email)
            .await?
            .into_iter()
            .map(|u| u.user_id)
            .collect())
    }

    #[instrument(skip_all)]
    pub async fn get_bare_users_by_email(&self, email: &str) -> Result<Vec<User>, UserMgrError> {
        let mut v = Vec::new();
        for auth0_id in self.get_auth0_users_by_email(email).await? {
            if let Some(u) = self.db.get_bare_user_by_auth0_id(&auth0_id).await? {
                v.push(u);
            } else {
                tracing::error!(
                    shuttle.user.auth0_id = auth0_id,
                    "Auth0 user not found in Shuttle DB"
                );
            }
        }
        Ok(v)
    }

    /// Return whether an email was sent (user has a linked auth0 account). Errors if no address is found.
    #[instrument(skip_all, fields(
        shuttle.user.id = user.id.as_ref(),
        shuttle.user.auth0_id = user.auth0_id.as_deref(),
    ))]
    pub async fn send_email(
        &self,
        user: &User,
        email_data: ShuttleEmailData,
    ) -> Result<bool, UserMgrError> {
        if let Some(auth0_user) = self.get_auth0_user(user).await? {
            if let Some(_email) = auth0_user.email {
                let mailer_payload = MailerSqsEvent {
                    auth0_id: auth0_user.user_id,
                    parameters: email_data,
                };
                let span = tracing::info_span!("users.send_email.sqs_send");
                self.sqs_mailer_client
                    .sqs
                    .send_message()
                    .queue_url(&self.sqs_mailer_client.internal_service_mailer_queue_name)
                    .message_group_id(user.id.as_ref())
                    .message_body(serde_json::to_string(&mailer_payload)?)
                    .send()
                    .instrument(span)
                    .await
                    .map_err(UserMgrError::from_sqs)?;
                return Ok(true);
            } else {
                return Err(UserMgrError::MissingEmailAddress);
            }
        }
        Ok(false)
    }
}

#[derive(Clone, Debug)]
pub struct User {
    pub id: UserId,
    /// Example: "github|1234".
    /// Optional since some users are not linked to an auth0 user
    pub auth0_id: Option<String>,
    pub account_tier: AccountTier,
    pub created_at: DateTime<Utc>,
    pub key: Secret<ApiKey>,
    // None means the field has not been populated by separate query
    pub subscriptions: Option<Vec<Subscription>>,
    // None means the field has not been populated by separate query
    pub flags: Option<Vec<String>>,
    /// Whether the user has been suspended, and if so when.
    pub suspended_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug)]
pub struct Subscription {
    pub id: stripe::SubscriptionId,
    pub r#type: SubscriptionType,
    pub quantity: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub user_id: UserId,
}

impl User {
    /// Is the user admin OR HIGHER
    pub fn is_admin(&self) -> bool {
        self.account_tier == AccountTier::Admin
    }
    /// Is the user employee OR HIGHER
    pub fn is_employee(&self) -> bool {
        matches!(
            self.account_tier,
            AccountTier::Admin | AccountTier::Employee
        )
    }
    /// Is the user growth OR HIGHER
    pub fn is_growth(&self) -> bool {
        matches!(
            self.account_tier,
            AccountTier::Admin | AccountTier::Employee | AccountTier::Growth
        )
    }
    /// Is the user pro OR HIGHER
    pub fn is_pro(&self) -> bool {
        matches!(
            self.account_tier,
            AccountTier::Admin
                | AccountTier::Employee
                | AccountTier::Growth
                | AccountTier::Pro
                | AccountTier::CancelledPro
        )
    }
    /// Is the user pro_trial OR HIGHER
    pub fn is_pro_trial(&self) -> bool {
        matches!(
            self.account_tier,
            AccountTier::Admin
                | AccountTier::Employee
                | AccountTier::Growth
                | AccountTier::Pro
                | AccountTier::CancelledPro
                | AccountTier::ProTrial
        )
    }

    /// ### Errors
    /// if the flags field has not been populated
    pub fn has_flag(&self, flag: &str) -> Result<bool, UserMgrError> {
        Ok(self
            .flags
            .as_ref()
            .ok_or(Internal(
                "User feature flag check failed: missing flags field",
            ))?
            .iter()
            .any(|f| f == flag))
    }

    pub fn project_slots_limit(&self) -> Result<u32, UserMgrError> {
        let mut slots = if self.is_employee() {
            EMPLOYEE_TIER_PROJECT_SLOTS
        } else if self.is_growth() {
            GROWTH_TIER_PROJECT_SLOTS
        } else if self.is_pro() {
            PRO_TIER_PROJECT_SLOTS
        } else if self.is_pro_trial() {
            PRO_TRIAL_TIER_PROJECT_SLOTS
        } else {
            FREE_TIER_PROJECT_SLOTS
        };

        // Modify based on feature flags
        if self.has_flag(FF_EXTRA_PROJECTS_1)? {
            slots += 1;
        }
        if self.has_flag(FF_EXTRA_PROJECTS_5)? {
            slots += 5;
        }
        if self.has_flag(FF_EXTRA_PROJECTS_10)? {
            slots += 10;
        }

        Ok(slots)
    }

    pub fn build_minutes_limit(&self) -> u32 {
        if self.is_employee() {
            EMPLOYEE_TIER_BUILD_MINUTES_LIMIT
        } else if self.is_growth() {
            GROWTH_TIER_BUILD_MINUTES_LIMIT
        } else {
            // Pro and Pro Trial both have the same build limit (included build minutes).
            FREE_TIER_BUILD_MINUTES_LIMIT
        }
    }

    pub fn project_active_limit(&self) -> Result<u32, UserMgrError> {
        // anything above Community has the same running project limit as the slots limit
        if self.is_pro_trial() {
            self.project_slots_limit()
        } else {
            Ok(FREE_TIER_ACTIVE_PROJECTS)
        }
    }

    pub fn is_full_otel_export_eligible(&self) -> Result<bool, UserMgrError> {
        Ok(self.is_pro_trial() || self.has_flag(FF_FULL_OTEL_EXPORT)?)
    }

    /// (account limit, per project limit)
    pub fn custom_domain_limit(&self) -> (u32, u32) {
        if self.is_employee() {
            (100, 10)
        } else if self.is_pro() {
            (PRO_TIER_DOMAINS_LIMIT, PRO_TIER_DOMAINS_LIMIT_PER_PROJ)
        } else if self.is_pro_trial() {
            (
                PRO_TRIAL_TIER_DOMAINS_LIMIT,
                PRO_TRIAL_TIER_DOMAINS_LIMIT_PER_PROJ,
            )
        } else {
            (FREE_TIER_DOMAINS_LIMIT, FREE_TIER_DOMAINS_LIMIT_PER_PROJ)
        }
    }

    pub fn team_members_limit(&self) -> u32 {
        // If the user is growth or higher
        if self.is_growth() {
            GROWTH_TIER_DEFAULT_TEAM_SEATS
        } else {
            // Pro, ProTrial, and Basic tiers have no team member limit
            0
        }
    }

    /// User's available compute tier in ascending order
    pub fn allowed_compute_tiers(&self) -> &[ComputeTier] {
        if self.is_growth() {
            &[
                ComputeTier::XS,
                ComputeTier::S,
                ComputeTier::M,
                ComputeTier::L,
                ComputeTier::XL,
                ComputeTier::XXL,
            ]
        } else if self.is_pro() {
            &[
                ComputeTier::XS,
                ComputeTier::S,
                ComputeTier::M,
                ComputeTier::L,
                ComputeTier::XL,
            ]
        } else {
            &[ComputeTier::XS]
        }
    }

    /// Default arch to use for new builds in CodeBuild. Can be overridden by project config.
    pub fn default_build_arch(&self) -> BuildArchitecture {
        BuildArchitecture::arm64
    }

    /// List of user's allowed deployment archs, returned in the order of preference (in case an image was built for multiple archs).
    /// Can not (yet) be overridden
    pub fn default_allowed_deployment_archs(&self) -> &[BuildArchitecture] {
        if self.is_pro_trial() {
            &[BuildArchitecture::arm64, BuildArchitecture::x86_64]
        } else {
            &[BuildArchitecture::arm64]
        }
    }

    fn pro_subscription_id(&self) -> Result<Option<&stripe::SubscriptionId>, UserMgrError> {
        Ok(self
            .subscriptions
            .as_ref()
            .ok_or(Internal("no subscriptions array"))?
            .iter()
            .find(|sub| matches!(sub.r#type, SubscriptionType::Pro))
            .map(|sub| &sub.id))
    }

    pub fn into_response(&self) -> UserResponse {
        UserResponse {
            id: self.id.to_string(),
            auth0_id: self.auth0_id.clone(),
            created_at: self.created_at,
            key: Some(self.key.expose().as_ref().to_owned()),
            account_tier: self.account_tier.clone(),
            // Must be Some until CLI v0.54.0 is no longer supported
            subscriptions: self
                .subscriptions
                .clone()
                .map(|v| v.into_iter().map(Into::into).collect()),
            flags: self.flags.clone(),
            suspended_at: self.suspended_at,
        }
    }
}

impl FromRow<'_, PgRow> for User {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(User {
            // TODO?: rename col to 'id' after headroom is done?
            id: UserId::from_str(row.try_get("user_id")?)?,
            auth0_id: row.try_get("auth0_id")?,
            created_at: row.try_get("created_at")?,
            account_tier: AccountTier::from_str(row.try_get("account_tier")?)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            key: Secret::new(
                ApiKey::parse(row.try_get::<&str, _>("key")?).map_err(|err| {
                    sqlx::Error::ColumnDecode {
                        index: "key".to_string(),
                        source: Box::new(std::io::Error::other(err)),
                    }
                })?,
            ),
            // gets populated by other query
            subscriptions: None,
            // gets populated by other query
            flags: None,
            suspended_at: row.try_get("suspended_at")?,
        })
    }
}

impl FromRow<'_, PgRow> for Subscription {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Subscription {
            id: SubscriptionId::from_str(row.try_get("subscription_id")?)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            r#type: SubscriptionType::from_str(row.try_get("type")?)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
            quantity: row.try_get("quantity")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            user_id: UserId::from_str(row.try_get("user_id")?)?,
        })
    }
}

impl From<Subscription> for models::user::Subscription {
    fn from(subscription: Subscription) -> Self {
        Self {
            id: subscription.id.to_string(),
            r#type: subscription.r#type,
            quantity: subscription.quantity,
            created_at: subscription.created_at,
            updated_at: subscription.updated_at,
        }
    }
}

#[derive(Clone)]
pub struct SqsMailerClient {
    pub internal_service_mailer_queue_name: String,
    pub sqs: aws_sdk_sqs::Client,
}

impl SqsMailerClient {
    pub async fn new(internal_service_mailer_queue_name: String) -> Self {
        Self {
            internal_service_mailer_queue_name,
            sqs: aws_sdk_sqs::Client::new(&aws_config_defaults().await),
        }
    }
}
