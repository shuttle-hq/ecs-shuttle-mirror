use shuttle_common::models::certificate::CertificateResponse;
use sqlx::{
    types::chrono::{DateTime, Utc},
    FromRow,
};

use super::certs::ChainAndPrivateKey;

#[derive(Debug, FromRow)]
pub struct AcmeChallenge {
    pub well_known_value: String,
    pub key_auth: String,
}

#[derive(FromRow)]
pub struct CustomCertificate {
    pub id: String,
    pub subject: String,
    pub full_chain: String,
    pub private_key: String,
    pub not_after: DateTime<Utc>,
    pub acm_cert_arn: Option<String>,
}

impl CustomCertificate {
    pub fn chain_private_key(&self) -> Option<ChainAndPrivateKey> {
        // ACM certs won't have a chain or pk.
        if self.full_chain.is_empty() || self.private_key.is_empty() {
            None
        } else {
            Some(ChainAndPrivateKey::new(
                self.full_chain.clone(),
                self.private_key.clone(),
            ))
        }
    }

    pub fn into_response(self) -> CertificateResponse {
        // ACM certs won't have a chain or pk and can't generate a serial hex.
        let serial_hex = self
            .chain_private_key()
            .and_then(|cpk| cpk.serial_hex())
            .unwrap_or_default();

        CertificateResponse {
            id: self.id,
            subject: self.subject,
            serial_hex,
            not_after: self.not_after.to_rfc3339(),
        }
    }
}

#[derive(Debug, FromRow)]
pub struct DomainRoute {
    pub fqdn: String,
    pub project_id: String,
    pub cloudmap_namespace_name: Option<String>,
}
