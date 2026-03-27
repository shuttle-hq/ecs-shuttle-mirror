//! ## Integration Tests For `control`'s Mail Events handler

#[cfg(all(feature = "requires-docker", feature = "integration-tests"))]
mod requires_docker {
    use auth0_client::Auth0Client;
    use rstest::rstest;
    use sendgrid::v3::Sender;
    use serde_json::json;
    use shuttle_control::orchestrator::workers::mailer::{
        process_mail_event, MailWorkerCtx, MailerSqsEvent,
    };
    use wiremock::{
        matchers::{method, path, BodyPartialJsonMatcher},
        Mock, MockServer, ResponseTemplate,
    };

    fn mailer_event() -> MailerSqsEvent {
        serde_json::from_str::<MailerSqsEvent>(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests",
            "/stubs",
            "/mailer-events",
            "/stopped-fargate-fixture.json"
        )))
        .expect("Couldn't find first event")
    }

    #[rstest]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn handles_mailer_events() -> anyhow::Result<()> {
        let event = mailer_event();
        let MailerSqsEvent { auth0_id, .. } = &event;

        let auth_mock_server = MockServer::start().await;
        let sendgrid_mock_server = MockServer::start().await;

        // Mock the Auth0 authentication request
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token": "access_token", "token_type": "Bearer"})),
            )
            .mount(&auth_mock_server)
            .await;

        // Mock the retrieval of user data from Auth0
        let auth0_get_user_mock_payload = json!({
            "created_at": "2025-02-17T14:46:31.426Z",
            "email": "farrage@gov.uk",
            "email_verified": true,
            "name": "Farrage",
            "nickname": "Nigel",
            "picture": "",
            "identities": [],
            "updated_at": "2025-02-17T14:46:31.426Z",
            "user_id": "github|111111"
        });
        Mock::given(method("GET"))
            .and(path(format!("/api/v2/users/{auth0_id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(auth0_get_user_mock_payload))
            .mount(&auth_mock_server)
            .await;

        // Mock the SendGrid mail response
        //
        // Note: this is only a partial match, as the payload receives more
        // detailed personalisation, but we leave those out for flexibility
        let expected_sendgrid_payload = json!({
          "from": {
            "email": "no-reply+testing@shuttle.dev",
            "name": "Shuttle (testing)"
          },
          "subject": "",
          "personalizations": [
            {
              "to": [
                {
                  "email": "farrage@gov.uk"
                }
              ]
            }
          ],
          "template_id": "d-f9db4c99890748d19f98e4466896fa3e"
        });
        Mock::given(method("POST"))
            .and(path("/v3/mail/send"))
            .and(BodyPartialJsonMatcher::json(expected_sendgrid_payload))
            .respond_with(ResponseTemplate::new(202))
            .mount(&sendgrid_mock_server)
            .await;

        let mut sendgrid_client = Sender::new(String::from("sendgrid_token"), None);
        sendgrid_client.set_host(format!("{}/v3/mail/send", &sendgrid_mock_server.uri()));

        let ctx = MailWorkerCtx {
            auth0: Auth0Client::new(
                "client_id",
                "client_secret",
                &auth_mock_server.uri(),
                &format!("{}/api/v2", auth_mock_server.uri()),
            ),
            sendgrid: sendgrid_client,
            env: shuttle_control::config::ShuttleEnv::Testing,
        };

        let response = process_mail_event(&event, &ctx).await;

        // Available for debugging purposes
        //
        // let requests = sendgrid_mock_server.received_requests().await.unwrap();
        // let json: serde_json::Value = requests.into_iter().next().unwrap().body_json().unwrap();
        // let str = serde_json::to_string_pretty(&json)?;
        assert_eq!(
            1,
            sendgrid_mock_server
                .received_requests()
                .await
                .expect("Couldn't find any requests to the sendgrid mock server")
                .len()
        );

        assert!(response.is_ok());

        Ok(())
    }
}
