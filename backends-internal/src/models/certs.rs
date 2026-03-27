use openssl::x509::X509;
use sqlx::types::chrono::{DateTime, NaiveDateTime, Utc};

#[derive(Clone)]
pub struct ChainAndPrivateKey {
    pub full_chain: String,
    pub private_key: String,
}

impl ChainAndPrivateKey {
    pub fn new(full_chain: String, private_key: String) -> Self {
        Self {
            full_chain,
            private_key,
        }
    }

    /// Split the first cert from the rest of the chain
    ///
    /// # Panics
    /// if the cert stack is invalid
    pub fn pop_left_from_chain(&self) -> (X509, Vec<X509>) {
        let certs = X509::stack_from_pem(self.full_chain.as_bytes())
            .expect("expected a PEM-formatted certificate chain");

        let mut chain_iter = certs.into_iter();

        let first = chain_iter
            .next()
            .expect("expected at least one certificate");

        let chain = chain_iter.collect::<Vec<_>>();

        (first, chain)
    }

    /// Returns none if the serial hex can't be parsed from the cert.
    pub fn serial_hex(&self) -> Option<String> {
        let (certificate, _) = self.pop_left_from_chain();

        certificate
            .serial_number()
            .to_bn()
            .and_then(|bn| bn.to_hex_str().map(|hex_str| hex_str.to_string()))
            .ok()
    }

    /// # Panics
    /// if not parsable
    pub fn not_after(&self) -> DateTime<Utc> {
        let (certificate, _) = self.pop_left_from_chain();

        NaiveDateTime::parse_from_str(&certificate.not_after().to_string(), "%b %d %H:%M:%S %Y %Z")
            .unwrap()
            .and_utc()
    }

    /// # Panics
    /// if field is invalid
    pub fn subject(&self) -> String {
        let (certificate, _) = self.pop_left_from_chain();

        certificate
            .subject_name()
            .entries()
            .next()
            .unwrap()
            .data()
            .as_utf8()
            .unwrap()
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use super::*;

    #[derive(Debug)]
    struct ExpectedSummary {
        subject: &'static str,
        not_after: &'static str,
        serial_hex: &'static str,
    }

    #[rstest]
    #[case::shuttle_dev(
    "\
    -----BEGIN CERTIFICATE-----\n\
    MIIDlTCCAxqgAwIBAgISA1d5oqo1WFlLh/frkqQJOWeuMAoGCCqGSM49BAMDMDIx\n\
    CzAJBgNVBAYTAlVTMRYwFAYDVQQKEw1MZXQncyBFbmNyeXB0MQswCQYDVQQDEwJF\n\
    NjAeFw0yNDA4MTQxMDMwMDVaFw0yNDExMTIxMDMwMDRaMBwxGjAYBgNVBAMMESou\n\
    ZGV2LnNodXR0bGUuYXBwMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEaI5UTr5/\n\
    yqBoQNOLfAQ/WkNFdFSWYua0pQvwRmf0d7H4cjDDSun2/w4edL/zcAgIb99Wjh2k\n\
    zTWnlsCKlBrbhaOCAiQwggIgMA4GA1UdDwEB/wQEAwIHgDAdBgNVHSUEFjAUBggr\n\
    BgEFBQcDAQYIKwYBBQUHAwIwDAYDVR0TAQH/BAIwADAdBgNVHQ4EFgQUCHqO3wAZ\n\
    OTKst+UUvQZIRPvm3hEwHwYDVR0jBBgwFoAUkydGmAOpUWiOmNbEQkjbI79YlNIw\n\
    VQYIKwYBBQUHAQEESTBHMCEGCCsGAQUFBzABhhVodHRwOi8vZTYuby5sZW5jci5v\n\
    cmcwIgYIKwYBBQUHMAKGFmh0dHA6Ly9lNi5pLmxlbmNyLm9yZy8wLQYDVR0RBCYw\n\
    JIIRKi5kZXYuc2h1dHRsZS5hcHCCD2Rldi5zaHV0dGxlLmFwcDATBgNVHSAEDDAK\n\
    MAgGBmeBDAECATCCAQQGCisGAQQB1nkCBAIEgfUEgfIA8AB2AD8XS0/XIkdYlB1l\n\
    HIS+DRLtkDd/H4Vq68G/KIXs+GRuAAABkVClmGEAAAQDAEcwRQIgdPlBbm/NOP9j\n\
    YzWVvdh37HOOfuUQQdob/H2dMqirlqMCIQD1tqOo9j0yRtVNterp5OA/ApHtcAhx\n\
    M9VeKv7r5ZOmCQB2ABmYEHEJ8NZSLjCA0p4/ZLuDbijM+Q9Sju7fzko/FrTKAAAB\n\
    kVClmJcAAAQDAEcwRQIgWzA5o/gUAppo42djZK4TtRocK1dH3oaiy+RdykG/7RkC\n\
    IQCEH0lgyhzCTP3AcL+FBQfyLzVoLduXovTqVPHQg490AjAKBggqhkjOPQQDAwNp\n\
    ADBmAjEAs1MElkxcmvOkx9FY5wmxvBSHENInFpG8SBZL8b9mKzP2rloc0lIlTlVM\n\
    ZCovN+7jAjEA8K3e1oOIqjccveoAss1sA6ZGDckkOsn1xiKCfyWmAvJJiHdmtUyG\n\
    C2FempcqCS3E\n\
    -----END CERTIFICATE-----\n\
    -----BEGIN CERTIFICATE-----\n\
    MIIEVzCCAj+gAwIBAgIRALBXPpFzlydw27SHyzpFKzgwDQYJKoZIhvcNAQELBQAw\n\
    TzELMAkGA1UEBhMCVVMxKTAnBgNVBAoTIEludGVybmV0IFNlY3VyaXR5IFJlc2Vh\n\
    cmNoIEdyb3VwMRUwEwYDVQQDEwxJU1JHIFJvb3QgWDEwHhcNMjQwMzEzMDAwMDAw\n\
    WhcNMjcwMzEyMjM1OTU5WjAyMQswCQYDVQQGEwJVUzEWMBQGA1UEChMNTGV0J3Mg\n\
    RW5jcnlwdDELMAkGA1UEAxMCRTYwdjAQBgcqhkjOPQIBBgUrgQQAIgNiAATZ8Z5G\n\
    h/ghcWCoJuuj+rnq2h25EqfUJtlRFLFhfHWWvyILOR/VvtEKRqotPEoJhC6+QJVV\n\
    6RlAN2Z17TJOdwRJ+HB7wxjnzvdxEP6sdNgA1O1tHHMWMxCcOrLqbGL0vbijgfgw\n\
    gfUwDgYDVR0PAQH/BAQDAgGGMB0GA1UdJQQWMBQGCCsGAQUFBwMCBggrBgEFBQcD\n\
    ATASBgNVHRMBAf8ECDAGAQH/AgEAMB0GA1UdDgQWBBSTJ0aYA6lRaI6Y1sRCSNsj\n\
    v1iU0jAfBgNVHSMEGDAWgBR5tFnme7bl5AFzgAiIyBpY9umbbjAyBggrBgEFBQcB\n\
    AQQmMCQwIgYIKwYBBQUHMAKGFmh0dHA6Ly94MS5pLmxlbmNyLm9yZy8wEwYDVR0g\n\
    BAwwCjAIBgZngQwBAgEwJwYDVR0fBCAwHjAcoBqgGIYWaHR0cDovL3gxLmMubGVu\n\
    Y3Iub3JnLzANBgkqhkiG9w0BAQsFAAOCAgEAfYt7SiA1sgWGCIpunk46r4AExIRc\n\
    MxkKgUhNlrrv1B21hOaXN/5miE+LOTbrcmU/M9yvC6MVY730GNFoL8IhJ8j8vrOL\n\
    pMY22OP6baS1k9YMrtDTlwJHoGby04ThTUeBDksS9RiuHvicZqBedQdIF65pZuhp\n\
    eDcGBcLiYasQr/EO5gxxtLyTmgsHSOVSBcFOn9lgv7LECPq9i7mfH3mpxgrRKSxH\n\
    pOoZ0KXMcB+hHuvlklHntvcI0mMMQ0mhYj6qtMFStkF1RpCG3IPdIwpVCQqu8GV7\n\
    s8ubknRzs+3C/Bm19RFOoiPpDkwvyNfvmQ14XkyqqKK5oZ8zhD32kFRQkxa8uZSu\n\
    h4aTImFxknu39waBxIRXE4jKxlAmQc4QjFZoq1KmQqQg0J/1JF8RlFvJas1VcjLv\n\
    YlvUB2t6npO6oQjB3l+PNf0DpQH7iUx3Wz5AjQCi6L25FjyE06q6BZ/QlmtYdl/8\n\
    ZYao4SRqPEs/6cAiF+Qf5zg2UkaWtDphl1LKMuTNLotvsX99HP69V2faNyegodQ0\n\
    LyTApr/vT01YPE46vNsDLgK+4cL6TrzC/a4WcmF5SRJ938zrv/duJHLXQIku5v0+\n\
    EwOy59Hdm0PT/Er/84dDV0CSjdR/2XuZM3kpysSKLgD1cKiDA+IRguODCxfO9cyY\n\
    Ig46v9mFmBvyH04=\n\
    -----END CERTIFICATE-----\
    ",
    ExpectedSummary {
        subject: "*.dev.shuttle.app",
        not_after: "2024-11-12T10:30:04+00:00",
        serial_hex: "035779A2AA3558594B87F7EB92A4093967AE",
    })]
    #[should_panic(expected = "called `Option::unwrap()` on a `None` value")]
    #[case::local_pebble_cert(
    "\
    -----BEGIN CERTIFICATE-----\n\
    MIICfzCCAWegAwIBAgIIXCdgixgKblYwDQYJKoZIhvcNAQELBQAwKDEmMCQGA1UE\n\
    AxMdUGViYmxlIEludGVybWVkaWF0ZSBDQSAwOTRiMDIwHhcNMjQwODMwMjIxMjI5\n\
    WhcNMjkwODMwMjIxMjI4WjAAMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEJNws\n\
    QOFdSEv8lMPgLUzy/AzDb0bRWEztmG1r4SJI5eUFthav+y4AYdosYyPBF8ksIkEh\n\
    hIXVZflH2qgzm9sX/6OBnzCBnDAOBgNVHQ8BAf8EBAMCBaAwHQYDVR0lBBYwFAYI\n\
    KwYBBQUHAwEGCCsGAQUFBwMCMAwGA1UdEwEB/wQCMAAwHQYDVR0OBBYEFItIeSf/\n\
    9xwbzP4o1g3RT2nL7H1FMB8GA1UdIwQYMBaAFPNrhY20wXuhZtRs64RxT69uNB75\n\
    MB0GA1UdEQEB/wQTMBGCD2Jhci5leGFtcGxlLmNvbTANBgkqhkiG9w0BAQsFAAOC\n\
    AQEAlVrE6Is9cA2kNu9vDuS2wKhoM9fqRUu6I8ON/ZeRIX6W4XmNvnmmMM6CuUAd\n\
    kyHgsCK0alzXGZ1zJzfv7G96w60jPrfKhGT0c0B4qJQzYqwVCgI84F93W8BWO1Xg\n\
    vwxRRh9s+yLRxQRfEh2+Wp9Am5wztElNTy4Ic8YRapqDBYOiRApBETUSZzY5XJdF\n\
    erFdOmkIYMIpBSh8SaolUrXPp5FjFHtZWORY0pJRu0OcFg2MLf8yK2xSYIuvR997\n\
    XN4mu/BsAkVZq7pebQF643ceoGkXQmR0dqhVUTknz5zKeshZYyg/xJhu+Yn6uGJR\n\
    vnKHYZEc0yPsTdijkNwoWOOElw==\n\
    -----END CERTIFICATE-----\n\
    -----BEGIN CERTIFICATE-----\n\
    MIIDUDCCAjigAwIBAgIIVdYKO6sg/WswDQYJKoZIhvcNAQELBQAwIDEeMBwGA1UE\n\
    AxMVUGViYmxlIFJvb3QgQ0EgMDY0MzBmMCAXDTI0MDgzMDIyMTE1M1oYDzIwNTQw\n\
    ODMwMjIxMTUzWjAoMSYwJAYDVQQDEx1QZWJibGUgSW50ZXJtZWRpYXRlIENBIDA5\n\
    NGIwMjCCASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBALkRIWjZ+4gsWjFp\n\
    lcSNeI3p5HVGzkfj6FuH8as0LaNhb81qUe7pvZJqwAnOAiQ2/vVFUDAioAjV+nXh\n\
    Tm4eHaUCi3atvscLbvK3tHnK09D72CzBc0mJ0YABa+3oG9go1jolmHdLTcFbmRHR\n\
    zo3TdYs3n4SLNmepAiKqjB3l7iedbzwVqWCHon/uB9Elw5eVoTrUPd/ZfCcHe4T7\n\
    AvDkxwAJf4ytXaDIMV0aQMf0wlR2vf04NEQTHEZP2cgW8qzoauG9k7aq7e20CBbt\n\
    O4nhH98DC1WsPFemqJwAdszr/WEbcTGCiKyyFm22auhHpQIbGxV25oAtZAtYJgqs\n\
    uriKSwUCAwEAAaOBgzCBgDAOBgNVHQ8BAf8EBAMCAoQwHQYDVR0lBBYwFAYIKwYB\n\
    BQUHAwEGCCsGAQUFBwMCMA8GA1UdEwEB/wQFMAMBAf8wHQYDVR0OBBYEFPNrhY20\n\
    wXuhZtRs64RxT69uNB75MB8GA1UdIwQYMBaAFI+0g8wOpZIqFQkG1DJAkk5fwLus\n\
    MA0GCSqGSIb3DQEBCwUAA4IBAQCX2gdDX25YoB/8M0iD4yCOPeZKIaMXBAUhrvjZ\n\
    8Hv8bAoBjN8r+YlcTIHaJhPihGdIs79eluEjViW4gUDC0ej4hNp829FQPQKCro59\n\
    hQ3SW2aVS2YKTj8OEfYFFzvao542bKRcXkiVkdGroXPyLWmq5ha0tsgRnDDjsU0w\n\
    Wn5ZGbNMkX7IiM1T2Bce0WkktCDCR3xvjzTeIZNOtMQdUF68RsRfwCFwMehFWCua\n\
    XWam8KphQ0slddRbpRfk/DBCKe/m6+AE+fRsSvRYYBb/yCzeal1UbCrGlMGysBH4\n\
    7ilsNR+Jq8Ked93iVCXXh+CN5u00jmDHWL2xI/yIM5dm2c0C\n\
    -----END CERTIFICATE-----\
    ",
    ExpectedSummary {
        subject: "*.local.shuttle.app",
        not_after: "Aug 30 22:12:28 2029 GMT",
        serial_hex: "5C27608B180A6E56",
    })]
    fn certificate_summary(
        #[case] certificate: String,
        #[case] ExpectedSummary {
            subject,
            not_after,
            serial_hex,
        }: ExpectedSummary,
    ) {
        let cpk = ChainAndPrivateKey::new(certificate, "testing".to_string());

        assert_eq!(cpk.subject(), subject);
        assert_eq!(cpk.not_after().to_rfc3339(), not_after);
        assert_eq!(cpk.serial_hex().unwrap(), serial_hex);
    }
}
