#[cfg(all(
    feature = "requires-docker",
    feature = "integration-tests",
    feature = "local"
))]
mod requires_localstack {
    use std::{ops::Deref, time::Duration};

    use anyhow::Context;
    use aws_config::SdkConfig;
    use aws_sdk_elasticloadbalancingv2::types::{
        ActionTypeEnum, FixedResponseActionConfig, LoadBalancerTypeEnum, ProtocolEnum,
        RedirectActionConfig, Tag,
    };
    use rstest::{fixture, rstest};
    use shuttle_backends_internal::models::certs::ChainAndPrivateKey;
    use shuttle_common::models::{project::ComputeTier, user::AccountTier};
    use shuttle_control::{
        constants::tags,
        orchestrator::{BackgroundHandler, Orchestrator},
        state::{
            models::{BuildArchitecture, ProjectConfig},
            types::CertId,
            Database,
        },
    };
    use testcontainers::{localstack::LocalStackPro, testcontainers::ContainerAsync};

    use crate::util::{
        generate_test_cert_and_pk, DbInstance, LocalStackProContainer,
        OrchestratorConfigLocalStackBuilder,
    };

    const CLUSTER_NAME: &str = "local-user-cluster-fargate-1";

    #[fixture]
    async fn database() -> DbInstance {
        DbInstance::builder()
            .user_name("test-admin")
            .user_tier(AccountTier::Growth)
            .build()
            .await
            .unwrap()
    }

    async fn bootstrap_orchestrator(
        db: &DbInstance,
    ) -> anyhow::Result<(ContainerAsync<LocalStackPro>, Orchestrator, SdkConfig)> {
        // Instantiate a LocalstackPro container, and return an SdkConfig instance
        // that is configured to work with Localstack
        let LocalStackProContainer {
            localstack,
            aws_config,
        } = LocalStackProContainer::new().await?;

        // Create an ECS cluster to create ECS tasks - in docker-compose this is
        // created by a terraform HCL job.
        let ecs_client = aws_sdk_ecs::Client::new(&aws_config);
        ecs_client
            .create_cluster()
            .cluster_name(CLUSTER_NAME)
            .tags(
                aws_sdk_ecs::types::Tag::builder()
                    .key("Env")
                    .value("Local")
                    .build(),
            )
            .tags(
                aws_sdk_ecs::types::Tag::builder()
                    .key("UserSharedResource")
                    .value("True")
                    .build(),
            )
            .send()
            .await?;

        // Create an orchestrator, using defaults provided in the docker-compose file
        let orchestrator_config = OrchestratorConfigLocalStackBuilder::default().build();

        let orchestrator = Orchestrator::new(
            orchestrator_config,
            Database::clone(&db.db),
            BackgroundHandler::new(),
            Some(&aws_config),
        )
        .await?;

        // We need to pre-create some infra to test the customer ALB feature, which is done with
        // terraform in production:
        // https://github.com/shuttle-hq/shuttle-infra/blob/main/terraform/layers/workloads/user-services/modules/customer-alb/main.tf
        let elb = aws_sdk_elasticloadbalancingv2::Client::new(&aws_config);

        let alb_name = "alb-c-123asd";
        let alb = elb
            .create_load_balancer()
            .set_subnets(Some(
                orchestrator
                    .get_orchestrator_config()
                    .user_projects_subnets
                    .deref()
                    .clone(),
            ))
            .r#type(LoadBalancerTypeEnum::Application)
            .name(alb_name)
            .set_tags(Some(
                [
                    (tags::OWNER, db.user.id.as_ref()),
                    (tags::SUBDOMAIN, "pepino"),
                ]
                .into_iter()
                .map(|(k, v)| Tag::builder().key(k).value(v).build())
                .collect::<Vec<_>>(),
            ))
            .send()
            .await
            .context("failed to create load balancer")?;

        elb
            .create_listener()
            .load_balancer_arn(
                alb.load_balancers()
                    .first()
                    .unwrap()
                    .load_balancer_arn()
                    .unwrap(),
            )
            .port(80)
            .protocol(ProtocolEnum::Http)
            .default_actions(
                aws_sdk_elasticloadbalancingv2::types::Action::builder()
                    .redirect_config(
                        RedirectActionConfig::builder()
                            .port("443")
                            .protocol("HTTPS")
                            .status_code(aws_sdk_elasticloadbalancingv2::types::RedirectActionStatusCodeEnum::Http301)
                            .build(),
                    )
                    .r#type(ActionTypeEnum::Redirect)
                    .build(),
            )
            .tags(
                aws_sdk_elasticloadbalancingv2::types::Tag::builder()
                    .key(tags::OWNER)
                    .value(db.user.id.as_ref())
                    .build(),
            ).send()
            .await
            .context("failed to create http listener")?;

        elb.create_listener()
            .load_balancer_arn(
                alb.load_balancers()
                    .first()
                    .unwrap()
                    .load_balancer_arn()
                    .unwrap(),
            )
            .port(443)
            .protocol(ProtocolEnum::Https)
            // TODO: create acm cert, add cert arn here?
            .ssl_policy("ELBSecurityPolicy-TLS13-1-2-2021-06")
            .default_actions(
                aws_sdk_elasticloadbalancingv2::types::Action::builder()
                    .fixed_response_config(
                        FixedResponseActionConfig::builder()
                            .status_code("503")
                            .content_type("text/plain")
                            .message_body("Service unavailable")
                            .build(),
                    )
                    .r#type(ActionTypeEnum::FixedResponse)
                    .build(),
            )
            .tags(
                aws_sdk_elasticloadbalancingv2::types::Tag::builder()
                    .key(tags::OWNER)
                    .value(db.user.id.as_ref())
                    .build(),
            )
            .send()
            .await
            .context("failed to create https listener")?;

        Ok((localstack, orchestrator, aws_config))
    }

    #[rstest]
    #[timeout(Duration::from_secs(180))]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn create_or_find_and_delete_target_group_and_listener() -> anyhow::Result<()> {
        let app: DbInstance = database().await;

        let (_container, orchestrator, aws_config) = bootstrap_orchestrator(&app).await?;

        let project = app.create_project("create-tg").await;

        let tg_arn = orchestrator
            .find_or_create_target_group_and_listener_rule(
                &project.id,
                &project.user_id,
                &project.name,
            )
            .await?;

        orchestrator
            .delete_target_group_and_rules_if_exists(&project.id, &project.user_id)
            .await?;

        let elb = aws_sdk_elasticloadbalancingv2::Client::new(&aws_config);

        // Verify that the target group was deleted. The listener rule has to be deleted before the
        // target group can be deleted, so we don't need to check that.
        let tg_err = elb
            .describe_target_groups()
            .names(tg_arn)
            .send()
            .await
            .err()
            .unwrap()
            .into_service_error();

        assert!(tg_err.is_target_group_not_found_exception());

        Ok(())
    }

    #[rstest]
    #[timeout(Duration::from_secs(180))]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn create_acme_http_challenge_listener_rule() -> anyhow::Result<()> {
        let app: DbInstance = database().await;

        let (_container, orchestrator, _) = bootstrap_orchestrator(&app).await?;

        let project = app.create_project("create-tg").await;

        // Simulate two rules being created concurrently, which would happen if two users tried to
        // create a cert for custom domains simultaneously, or during custom domain renewals. Each
        // rule needs to have a unique priority, so if two are created at the same time, we risk a
        // race condition.
        let (a, b) = tokio::join!(
            orchestrator.create_acme_listener_rule(
                &project.id,
                &project.user_id,
                "token",
                "token.signed"
            ),
            orchestrator.create_acme_listener_rule(
                &project.id,
                &project.user_id,
                "token2",
                "token2.signed"
            )
        );

        // None of the calls should error.
        a?;
        b?;

        Ok(())
    }

    #[rstest]
    #[timeout(Duration::from_secs(180))]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn upsert_and_delete_cert_into_acm_and_register_listener() -> anyhow::Result<()> {
        let app: DbInstance = database().await;

        let (_container, orchestrator, aws_config) = bootstrap_orchestrator(&app).await?;

        let project = app.create_project("create-tg").await;

        // We have to create a target group first, since the custom domain listener will be set up
        // to forward to it.
        orchestrator
            .find_or_create_target_group_and_listener_rule(
                &project.id,
                &project.user_id,
                &project.name,
            )
            .await?;

        // We need a non-expired certificate for each test, so we create one here.
        let (cert, key_pair) = generate_test_cert_and_pk("chewsday.co.uk".to_string())?;

        let cpk = ChainAndPrivateKey::new(cert.pem(), key_pair.serialize_pem());
        // Importing a cert for the first time should work.
        let imported_cert_arn = orchestrator
            .upsert_cert_and_register_listener(&project.id, &project.user_id, &cpk, None)
            .await?;

        // Insert the cert in the db after exporting it to ACM so we can track its existence, and
        // so we know which ACM certs to delete for a project.
        let cert_id = CertId::new();

        app.create_or_update_acm_cert(
            &cert_id,
            &cpk.subject(),
            &cpk.not_after(),
            &imported_cert_arn,
        )
        .await?;

        app.create_domain(&cpk.subject(), &project.id, Some(&cert_id), true)
            .await?;

        // Generate a new cert and private key to test importing a new cert to an existing ACM
        // resource (cert renewal).
        let (cert, key_pair) = generate_test_cert_and_pk("chewsday.co.uk".to_string())?;
        // Re-importing a cert should work.
        let re_imported_cert_arn = orchestrator
            .upsert_cert_and_register_listener(
                &project.id,
                &project.user_id,
                &ChainAndPrivateKey::new(cert.pem(), key_pair.serialize_pem()),
                Some(imported_cert_arn.clone()),
            )
            .await?;

        assert_eq!(imported_cert_arn, re_imported_cert_arn);

        // Finally, test deletion and dissociation of the acm cert.
        orchestrator
            .delete_project_acm_certificates_if_exists(&project.id, &project.user_id)
            .await?;

        let acm = aws_sdk_acm::Client::new(&aws_config);

        // Verify the cert was removed from ACM.
        let acm_cert = acm
            .describe_certificate()
            .certificate_arn(re_imported_cert_arn)
            .send()
            .await
            .err()
            .unwrap()
            .into_service_error();

        assert!(acm_cert.is_resource_not_found_exception());

        Ok(())
    }

    #[rstest]
    #[timeout(Duration::from_secs(180))]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn multiple_replicas_test() -> anyhow::Result<()> {
        let app: DbInstance = database().await;

        let project_name = "multiple_replicas_test";

        let mut project = app.create_project(project_name).await;
        project.config = ProjectConfig::ALB {
            compute_tier: ComputeTier::M,
            cluster_arn: format!("arn:aws:ecs:eu-west-2:000000000000:cluster/{CLUSTER_NAME}"),
            replicas: 2,
            architecture: Some(BuildArchitecture::host_arch()),
        };

        let (_container, orchestrator, _aws_config) = bootstrap_orchestrator(&app).await?;

        let service = orchestrator
            .start_or_update_service(
                &project,
                &app.user,
                "alpine",
                "secret",
                "deployment_id",
                BuildArchitecture::host_arch(),
            )
            .await?;

        assert!(service.is_some());
        assert_eq!(
            Some(project.id.as_ref()),
            service.unwrap().service_name.as_deref()
        );

        let services = orchestrator
            .describe_services(&[&project.id], project.config.cluster_arn())
            .await?;

        assert_eq!(1, services.len());

        let desired_count = services.into_iter().next().unwrap().desired_count;

        assert_eq!(2, desired_count);

        Ok(())
    }
}
