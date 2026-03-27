use std::{borrow::Cow, sync::Arc, time::Duration};

use instant_acme::{
    Account, AccountCredentials, Authorization, AuthorizationStatus, Challenge, ChallengeType,
    Identifier, NewOrder, Order, OrderStatus,
};
use rcgen::{CertificateParams, DistinguishedName, KeyPair};
use shuttle_backends_internal::models::certs::ChainAndPrivateKey;
use tokio::time::sleep;
use tracing::{error, trace, warn};

use crate::{
    orchestrator::Orchestrator,
    state::{
        types::{ProjectId, UserId},
        Database,
    },
};

const MAX_RETRIES: usize = 15;
const MAX_RETRIES_CERTIFICATE_FETCHING: usize = 5;

pub type Result<T> = std::result::Result<T, AcmeClientError>;

#[derive(Debug, thiserror::Error)]
pub enum AcmeClientError {
    // these map to 400
    #[error("Invalid subject: {0}")]
    InvalidSubject(String),
    #[error("failed to order certificate: {0}")]
    OrderCreation(instant_acme::Error),
    #[error("Challenge invalid. Are the DNS records correctly configured?")]
    ChallengeInvalid,

    // the rest map to 500
    #[error("no acme credentials provided")]
    MissingCredentials,
    #[error("failed to construct `instant_acme::Account`: {0}")]
    AcmeAccountDeserialization(instant_acme::Error),
    #[error("failed to serialize credentials: {0}")]
    CredentialSerialization(serde_json::error::Error),
    #[error("failed to deserialize credentials: {0}")]
    CredentialDeserialization(serde_json::error::Error),
    #[error("failed to get authorizations information: {0}")]
    AuthorizationCreation(instant_acme::Error),
    #[error("failed to create certificate: {0}")]
    CertificateCreation(instant_acme::Error),
    #[error("failed to create certificate signing request: {0}")]
    CertificateSigning(rcgen::Error),
    #[error("timed out waiting for order to complete")]
    ChallengeTimeout,
    #[error("failed getting/setting challenge in store: {0}")]
    Storage(crate::state::error::Error),
    #[error("got error while fetching state: {0}")]
    FetchingState(instant_acme::Error),
    #[error("failed to finalize certificate request: {0}")]
    OrderFinalizing(instant_acme::Error),
    #[error("challenge of desired type not found")]
    MissingChallenge,
    #[error("challenge type not supported")]
    ChallengeNotSupported,
    #[error("failed to mark challenge as ready: {0}")]
    SetReadyFailed(instant_acme::Error),
    #[error("max number of retries reached")]
    MaxRetries,

    #[cfg(feature = "local")]
    #[error("failed to create ACME account: {0}")]
    AcmeAccountCreation(instant_acme::Error),

    // TODO: refactor
    #[error(transparent)]
    Orchestrator(#[from] Box<crate::orchestrator::error::Error>),
}

impl AcmeClientError {
    pub fn is_internal(&self) -> bool {
        use AcmeClientError::*;
        !matches!(
            self,
            InvalidSubject(_) | OrderCreation(_) | ChallengeInvalid
        )
    }
}

/// An ACME client implementation that completes Http01 challenges
/// It is safe to clone this type as it functions as a singleton
#[derive(Clone)]
pub struct AcmeClient {
    db: Database,
    creds: Cow<'static, str>,
    // TODO: rather than passing a full orchestrator to the ACME client, break out the ALB/ACM parts
    // into a separate module that both the orchestrator and acme client can use.
    orchestrator: Arc<Orchestrator>,
}

impl AcmeClient {
    pub async fn new(
        db: Database,
        acme_creds_json: Option<String>,
        #[cfg(feature = "local")] acme_server_url: &str,
        orchestrator: Arc<Orchestrator>,
    ) -> Self {
        let acme_credentials = match acme_creds_json
            .ok_or_else(|| AcmeClientError::MissingCredentials)
            .and_then(|json| {
                serde_json::from_str::<AccountCredentials>(&json)
                    .map_err(AcmeClientError::CredentialDeserialization)
            }) {
            #[cfg(not(feature = "local"))]
            error @ Err(_) => error,
            credentials @ Ok(_) => credentials,
            #[cfg(feature = "local")]
            Err(error) => {
                if !matches!(&error, AcmeClientError::MissingCredentials) {
                    Err(error)
                } else {
                    Self::create_account("local@shuttle.dev", acme_server_url)
                        .await
                        .map(|(_, credentials)| credentials)
                }
            }
        }
        .expect("error validating acme credentials");

        let json_credentials = serde_json::to_string(&acme_credentials)
            .map_err(AcmeClientError::CredentialSerialization)
            .map(Cow::from)
            .expect("could not json-serialize acme credentials");

        Self {
            db,
            creds: json_credentials,
            orchestrator,
        }
    }

    /// Create a new account with the local ACME server
    #[cfg(feature = "local")]
    async fn create_account(
        email: &str,
        acme_server: &str,
    ) -> Result<(Account, AccountCredentials)> {
        let account = instant_acme::NewAccount {
            contact: &[&format!("mailto:{email}")],
            terms_of_service_agreed: true,
            only_return_existing: false,
        };

        Account::create(&account, acme_server, None)
            .await
            .map_err(AcmeClientError::AcmeAccountCreation)
            .inspect(
                |_| tracing::debug!(%email, server= %acme_server, "created local ACME account"),
            )
    }

    fn validate_domain(domain: &str) -> Result<()> {
        if domain.is_empty() {
            return Err(AcmeClientError::InvalidSubject(
                "No domain provided".to_owned(),
            ));
        }
        if domain.starts_with('*') {
            return Err(AcmeClientError::InvalidSubject(
                "Wildcard certificates not supported".to_owned(),
            ));
        }
        // TODO?: More validation
        // TODO?: Validate with fqdn library

        Ok(())
    }

    /// Request a new certificate using an HTTP01 challenge.
    #[tracing::instrument(skip(self))]
    pub async fn request_new_cert(
        &self,
        domain: &str,
        project_id: &ProjectId,
        user_id: &UserId,
        has_alb: bool,
    ) -> Result<ChainAndPrivateKey> {
        Self::validate_domain(domain)?;

        // AccountCredentials is not Clone, so we need to deser the string every time :/
        let creds = serde_json::from_str(&self.creds)
            .map_err(AcmeClientError::CredentialDeserialization)?;
        let (chain, key_pair) = self
            .create_certificate(
                domain,
                ChallengeType::Http01,
                creds,
                project_id,
                user_id,
                has_alb,
            )
            .await
            .inspect_err(|err| {
                if err.is_internal() {
                    error!(error = err as &dyn std::error::Error, "acme client error");
                } else {
                    warn!("acme client error: {err}");
                }
            })?;
        let cpk = ChainAndPrivateKey::new(chain, key_pair.serialize_pem());

        Ok(cpk)
    }

    /// Create an ACME-signed certificate and return it and its
    /// associated PEM-encoded private key
    #[tracing::instrument(skip(self, credentials), fields(%identifier, ?challenge_type))]
    async fn create_certificate(
        &self,
        identifier: &str,
        challenge_type: ChallengeType,
        credentials: AccountCredentials,
        project_id: &ProjectId,
        user_id: &UserId,
        has_alb: bool,
    ) -> Result<(String, KeyPair)> {
        trace!(identifier, "requesting acme certificate");

        let account = Account::from_credentials(credentials)
            .await
            .map_err(AcmeClientError::AcmeAccountDeserialization)?;

        let mut order = account
            .new_order(&NewOrder {
                identifiers: &[Identifier::Dns(identifier.to_string())],
            })
            .await
            .map_err(AcmeClientError::OrderCreation)?;

        let authorizations = order
            .authorizations()
            .await
            .map_err(AcmeClientError::AuthorizationCreation)?;

        // There should only ever be 1 authorization as we only provide 1 domain at a time
        debug_assert!(authorizations.len() == 1);
        let authorization = &authorizations[0];
        trace!(?authorization, "got authorization");

        self.complete_challenge(
            challenge_type,
            authorization,
            &mut order,
            project_id,
            user_id,
            has_alb,
        )
        .await?;

        // Create a key pair and CSR
        let mut params = CertificateParams::new(vec![identifier.to_owned()])
            .map_err(AcmeClientError::CertificateSigning)?;
        params.distinguished_name = DistinguishedName::new();
        let key_pair = KeyPair::generate().map_err(AcmeClientError::CertificateSigning)?;
        let signing_request = params
            .serialize_request(&key_pair)
            .map_err(AcmeClientError::CertificateSigning)?;
        // DER encode the CSR and use it to request the certificate.
        order
            .finalize(signing_request.der())
            .await
            .map_err(AcmeClientError::OrderFinalizing)?;

        // Poll for certificate, do this for few rounds.
        let mut chain: Option<String> = None;
        let mut retries = MAX_RETRIES_CERTIFICATE_FETCHING;
        while chain.is_none() && retries > 0 {
            chain = order
                .certificate()
                .await
                .map_err(AcmeClientError::CertificateCreation)?;
            retries -= 1;
            sleep(Duration::from_secs(1)).await;
        }
        let Some(chain) = chain else {
            return Err(AcmeClientError::MaxRetries);
        };

        Ok((chain, key_pair))
    }

    fn find_challenge(ty: ChallengeType, authorization: &Authorization) -> Result<&Challenge> {
        authorization
            .challenges
            .iter()
            .find(|c| c.r#type == ty)
            .ok_or_else(|| AcmeClientError::MissingChallenge)
    }

    #[tracing::instrument(skip_all)]
    async fn wait_for_termination(&self, order: &mut Order) -> Result<()> {
        // Exponential backoff until order changes status
        let mut tries = 1;
        let mut delay = Duration::from_millis(250);
        let state = loop {
            sleep(delay).await;
            let state = order
                .refresh()
                .await
                .map_err(AcmeClientError::FetchingState)?;

            trace!(?state, "order state refreshed");
            match state.status {
                OrderStatus::Ready => break state,
                OrderStatus::Invalid => {
                    warn!(state = ?state, "order failed");
                    return Err(AcmeClientError::ChallengeInvalid);
                }
                OrderStatus::Pending => {
                    delay *= 2;
                    tries += 1;
                    if tries < MAX_RETRIES {
                        trace!(?state, tries, attempt_in = ?delay, "order not yet ready");
                    } else {
                        return Err(AcmeClientError::ChallengeTimeout);
                    }
                }
                _ => unreachable!(),
            }
        };

        trace!(?state, "challenge completed");

        Ok(())
    }

    #[tracing::instrument(
        skip(self, order),
        fields(challenge_type = ?r#type, authorization = ?authorization)
    )]
    async fn complete_challenge(
        &self,
        r#type: ChallengeType,
        authorization: &Authorization,
        order: &mut Order,
        project_id: &ProjectId,
        user_id: &UserId,
        has_alb: bool,
    ) -> Result<()> {
        // Don't complete challenge for orders that are already valid
        if let AuthorizationStatus::Valid = authorization.status {
            return Ok(());
        }
        let challenge = Self::find_challenge(r#type.clone(), authorization)?;
        match r#type {
            ChallengeType::Http01 => {
                self.complete_http01_challenge(challenge, order, project_id, user_id, has_alb)
                    .await
            }
            _ => Err(AcmeClientError::ChallengeNotSupported),
        }
    }

    #[tracing::instrument(skip(self, order), fields(challenge = ?challenge))]
    async fn complete_http01_challenge(
        &self,
        challenge: &Challenge,
        order: &mut Order,
        project_id: &ProjectId,
        user_id: &UserId,
        has_alb: bool,
    ) -> Result<()> {
        trace!(?challenge, "will complete challenge");

        let mut rule_arn = None;
        if has_alb {
            // Create listener rule with a default response of key auth.
            rule_arn = self
                .orchestrator
                .create_acme_listener_rule(
                    project_id,
                    user_id,
                    &challenge.token,
                    order.key_authorization(challenge).as_str(),
                )
                .await
                .map_err(Box::new)?;

            // Give the listener rule some time to register.
            tokio::time::sleep(Duration::from_secs(15)).await;
        } else {
            self.db
                .create_acme_challenge(
                    &challenge.token,
                    order.key_authorization(challenge).as_str(),
                )
                .await
                .map_err(AcmeClientError::Storage)?;
        }

        order
            .set_challenge_ready(&challenge.url)
            .await
            .map_err(AcmeClientError::SetReadyFailed)?;

        let res = self.wait_for_termination(order).await;

        if let Some(arn) = rule_arn {
            // Delete the listener rule we created above
            self.orchestrator
                .delete_listener_rule(&arn)
                .await
                .map_err(Box::new)?;
        } else {
            self.db
                .delete_acme_challenge(&challenge.token)
                .await
                .map_err(AcmeClientError::Storage)?;
        }
        res
    }
}
