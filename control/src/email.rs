use std::collections::HashMap;

use chrono::{DateTime, Utc};
use email_address::EmailAddress;
use sendgrid::{
    v3::{Email, Message, Personalization, Sender, ASM},
    SendgridError,
};
use serde::{Deserialize, Serialize};
use strum::{AsRefStr, Display as EnumDisplay, EnumString, IntoStaticStr};
use tracing::Instrument;

use crate::{config::ShuttleEnv, state::types::ProjectId};

// Sendgrid Email template IDs
pub const MAILER_TEMPLATE_ID_SPOT_INTERRUPTION: &str = "d-f9db4c99890748d19f98e4466896fa3e";
pub const MAILER_TEMPLATE_ID_INACTIVE_PROJECT_STOPPED: &str = "d-fc0ef9d97b464acbb3bd148dfe0ef2b8";
pub const MAILER_TEMPLATE_ID_TEAM_INVITE: &str = "d-d94285732e9a4347961d7f95db928410";
pub const MAILER_TEMPLATE_ID_WELCOME: &str = "d-0bcee41a03bf4cf488be690cf0ec30a8";

// Unsubscribe group IDs
pub const MAILER_UNSUBSCRIBE_GROUP_SERVICE_NOTIFICATIONS: u32 = 30398;
pub const MAILER_UNSUBSCRIBE_GROUP_TEAM_INVITES: u32 = 30646;
pub const MAILER_UNSUBSCRIBE_GROUP_EMAIL_MARKETING: u32 = 30959;

/// The parameters passed to the external SaaS mail platform to populate the template with fields.
/// There should be a unique struct variant per template.
#[derive(
    Eq,
    Clone,
    Debug,
    PartialEq,
    AsRefStr,
    EnumString,
    EnumDisplay,
    Serialize,
    Deserialize,
    IntoStaticStr,
)]
#[serde(tag = "type")]
pub enum ShuttleEmailData {
    SpotInterruption {
        project_name: String,
        project_id: ProjectId,
        stop_time: DateTime<Utc>,
    },
    InactiveProjectCleanup {
        project_name: String,
        project_id: ProjectId,
        stop_time: DateTime<Utc>,
    },
    TeamInvite {
        /// Display name for the user that sent the invite
        user_sender: String,
        /// Display name for the team the invite is for
        team_name: String,
        /// The link to Console to accept the invite
        accept_link: String,
    },
    Welcome,
}

impl ShuttleEmailData {
    /// Emit the 'from' email field for emails
    pub fn from_email(&self, env: ShuttleEnv) -> String {
        env.to_email_sender().1
    }

    /// Emit the 'from' name field for emails
    pub fn from_name(&self, env: ShuttleEnv) -> String {
        env.to_email_sender().0
    }

    /// Emit the 'template_id' to resolve in the SendGrid dynamic template backend
    pub fn template_id(&self) -> &str {
        match self {
            Self::SpotInterruption { .. } => MAILER_TEMPLATE_ID_SPOT_INTERRUPTION,
            Self::InactiveProjectCleanup { .. } => MAILER_TEMPLATE_ID_INACTIVE_PROJECT_STOPPED,
            Self::TeamInvite { .. } => MAILER_TEMPLATE_ID_TEAM_INVITE,
            Self::Welcome => MAILER_TEMPLATE_ID_WELCOME,
        }
    }

    /// Emit the associated unsubscribe group in SendGrid to populate the unsubscribe workflow.
    pub fn unsubscribe_group(&self) -> u32 {
        match self {
            Self::SpotInterruption { .. } | Self::InactiveProjectCleanup { .. } => {
                MAILER_UNSUBSCRIBE_GROUP_SERVICE_NOTIFICATIONS
            }
            Self::TeamInvite { .. } => MAILER_UNSUBSCRIBE_GROUP_TEAM_INVITES,
            Self::Welcome => MAILER_UNSUBSCRIBE_GROUP_EMAIL_MARKETING,
        }
    }

    /// Emit dynamic template data to parameterise the SendGrid template
    pub fn template_data(&self) -> HashMap<String, String> {
        match self {
            Self::SpotInterruption {
                project_name,
                project_id,
                stop_time,
            }
            | Self::InactiveProjectCleanup {
                project_name,
                project_id,
                stop_time,
            } => HashMap::from([
                ("project_name".to_owned(), project_name.clone()),
                ("project_id".to_owned(), project_id.to_string()),
                ("stop_time".to_owned(), stop_time.to_rfc2822()),
            ]),
            Self::TeamInvite {
                user_sender,
                team_name,
                accept_link,
            } => HashMap::from([
                ("user_sender".to_owned(), user_sender.clone()),
                ("team_name".to_owned(), team_name.clone()),
                ("accept_link".to_owned(), accept_link.clone()),
            ]),
            Self::Welcome => HashMap::new(),
        }
    }
}

#[tracing::instrument(skip_all, fields(
    shuttle.email.r#type = %email_data,
    sendgrid.template.id = email_data.template_id(),
))]
pub async fn send_email(
    client: &Sender,
    email: &str,
    email_data: &ShuttleEmailData,
    extra_template_data: Option<HashMap<String, String>>,
    env: ShuttleEnv,
) -> Result<(), SendgridError> {
    let template_id = email_data.template_id();
    let mut template_data = email_data.template_data();
    if let Some(extra_template_data) = extra_template_data {
        template_data.extend(extra_template_data.into_iter());
    }

    tracing::debug!(
        "Sending email to SendGrid with template id '{}' and template data: {:?}",
        &template_id,
        &template_data,
    );

    let message =
        Message::new(Email::new(email_data.from_email(env)).set_name(email_data.from_name(env)))
            .set_template_id(template_id)
            .add_personalization(
                Personalization::new(Email::new(email)).add_dynamic_template_data(template_data),
            )
            .set_asm(ASM::new().set_group_id(email_data.unsubscribe_group()));

    let span = tracing::info_span!("mail.sendgrid_send");
    span.record("type", email_data.as_ref());
    client.send(&message).instrument(span).await?;

    Ok(())
}

pub fn anonymize_email(email: &EmailAddress) -> String {
    let local = email.local_part();
    let user_part = if local.len() > 1 {
        let user_part_first_char = local
            .chars()
            .next()
            .expect("user part to have at least one char");
        format!("{}{}", user_part_first_char, "*".repeat(local.len() - 1))
    } else {
        "*".to_owned()
    };
    let (lower_domain, tld) = email.domain().rsplit_once('.').expect("domain to have tld");
    let domain_part = if lower_domain.len() > 1 {
        let lower_domain_first_char = lower_domain
            .chars()
            .next()
            .expect("domain to have at least one char");
        format!(
            "{}{}.{}",
            lower_domain_first_char,
            "*".repeat(lower_domain.len() - 1),
            tld
        )
    } else {
        format!("*.{tld}")
    };
    let anon_email = format!("{user_part}@{domain_part}");

    anon_email
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use std::str::FromStr;

    use super::*;

    #[rstest]
    #[case("grug@shuttle.dev", "g***@s******.dev")]
    #[case("p@twitter.com", "*@t******.com")]
    #[case("grug@t.co", "g***@*.co")]
    #[case("p@t.co", "*@*.co")]
    #[case(
        "minion@staging.testing.dev.shuttle.dev",
        "m*****@s**************************.dev"
    )]
    fn anon_email(#[case] input: &str, #[case] expected: &str) {
        assert_eq!(
            anonymize_email(&EmailAddress::from_str(input).unwrap()),
            expected
        );
    }
}
