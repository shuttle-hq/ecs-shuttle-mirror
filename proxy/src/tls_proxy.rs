use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use fqdn::FQDN;
use moka::future::Cache;
use pingora::{
    listeners::TlsAccept,
    tls::{
        self,
        ssl::{self, SslRef},
    },
};
use shuttle_backends_internal::models::certs::ChainAndPrivateKey;

use crate::resolver::CertificateResolver;

#[derive(Clone)]
pub struct TlsResolver<CertStore> {
    cert_store: CertStore,
    wildcard_domain: FQDN,
    wildcard_cert: Arc<ChainAndPrivateKey>,
    custom_cert_cache: Cache<String, Option<Arc<ChainAndPrivateKey>>>,
}

impl<CertStore: CertificateResolver> TlsResolver<CertStore> {
    pub fn new(
        cert_store: CertStore,
        wildcard_domain: FQDN,
        wildcard_cert: Arc<ChainAndPrivateKey>,
        ttl: Duration,
    ) -> Self {
        Self {
            cert_store,
            wildcard_domain,
            wildcard_cert,
            custom_cert_cache: Cache::builder()
                .time_to_live(ttl)
                .max_capacity(10_000)
                .build(),
        }
    }
}

#[async_trait]
impl<CertStore: CertificateResolver> TlsAccept for TlsResolver<CertStore> {
    async fn certificate_callback(&self, ssl: &mut SslRef) {
        let Some(sni) = ssl.servername(ssl::NameType::HOST_NAME) else {
            return;
        };

        tracing::debug!("SNI: {sni}");

        let fqdn = match sni.parse::<FQDN>() {
            Ok(fqdn) => fqdn,
            Err(error) => {
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    sni,
                    "couldn't parse ssl HostName into an FQDN"
                );
                return;
            }
        };

        let cpk = if fqdn.parent() == Some(&self.wildcard_domain) {
            self.wildcard_cert.clone()
        } else {
            match self.custom_cert_cache.get(&sni.to_owned()).await {
                Some(Some(cpk)) => {
                    tracing::trace!(sni, "certificate found in cache");
                    cpk
                }
                Some(None) => {
                    tracing::trace!(sni, "certificate cached negative lookup");
                    return;
                }
                None => match self.cert_store.get_domain_cert(sni).await {
                    Ok(Some(cert)) => {
                        tracing::trace!(sni, "certificate found");

                        // ACM certificates will not have a chain and pk in the db. The proxy should
                        // not fetch these certs, but we check and emit an error here for
                        // visibility.
                        let Some(cpk) = cert.chain_private_key() else {
                            tracing::error!(sni, "retrieved cert without chain and pk");
                            return;
                        };
                        let cpk = Arc::new(cpk);
                        self.custom_cert_cache
                            .insert(sni.to_owned(), Some(cpk.clone()))
                            .await;
                        cpk
                    }
                    Ok(None) => {
                        tracing::trace!(sni, "certificate not found");
                        self.custom_cert_cache.insert(sni.to_owned(), None).await;
                        return;
                    }
                    Err(error) => {
                        tracing::error!(
                            error = &error as &dyn std::error::Error,
                            sni,
                            "couldn't get certificate"
                        );
                        return;
                    }
                },
            }
        };

        // We need to obtain three things:
        // 1. The private key. This is already stored as its separate value.
        // 2. The public certificate. This is what we're going to return to the client.
        // 3. The chain of certificates. There is a chain of trust when using SSL going from
        //    the main CA (Certification Authority) certificate (Let's Encrypt is one for
        //    instance), to possibly another sub authority, until leaf certificate (i.e. the
        //    public certificate).
        // To get 2 & 3, we actually store the full chain, and then split it into a leaf
        // certificate and a chain of certificates.
        let (main, chain) = cpk.pop_left_from_chain();

        let pkey = tls::pkey::PKey::private_key_from_pem(cpk.private_key.as_bytes())
            .expect("to be able to parse the private key");
        tls::ext::ssl_use_certificate(ssl, &main).unwrap();
        tls::ext::ssl_use_private_key(ssl, &pkey).unwrap();

        for c in chain {
            tls::ext::ssl_add_chain_cert(ssl, &c).unwrap();
        }
    }
}
