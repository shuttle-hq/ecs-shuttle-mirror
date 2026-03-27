//! certbot creates accounts with a different private key format (JWK with RSA),
//! which is cumbersome to convert into something `instant_acme` likes.
//! Therefore this utility for creating ACME accounts for the proxy custom domain functionality was made.

use instant_acme::{Account, LetsEncrypt, NewAccount};

#[tokio::main]
async fn main() {
    let email = "engineering@shuttle.rs";
    let acme_server = LetsEncrypt::Production.url().to_string();

    let account: NewAccount = NewAccount {
        contact: &[&format!("mailto:{email}")],
        terms_of_service_agreed: true,
        only_return_existing: false,
    };

    let creds = Account::create(&account, &acme_server, None)
        .await
        .unwrap()
        .1;

    let json = serde_json::to_value(creds).unwrap();

    println!("{json}");
}
