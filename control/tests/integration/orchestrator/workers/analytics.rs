#[cfg(all(
    feature = "requires-docker",
    feature = "integration-tests",
    feature = "local"
))]
mod requires_localstack {
    use std::{collections::HashMap, str::FromStr, time::Duration};

    use aws_sdk_ecs::types::Tag;
    use aws_sdk_s3::types::{builders::CreateBucketConfigurationBuilder, BucketLocationConstraint};
    use chrono::NaiveDate;
    use rstest::{fixture, rstest};
    use shuttle_common::models::user::AccountTier;
    use shuttle_control::{
        orchestrator::{
            analytics::{
                AnalyticsError, UserOverview, UserOverviewData, UserProjectCombined,
                UserProjectCombinedAggregate, UserProjectCombinedDaily,
            },
            BackgroundHandler, Orchestrator,
        },
        state::{types::ProjectId, Database},
    };
    use testcontainers::{localstack::LocalStackPro, testcontainers::ContainerAsync};

    use crate::util::{DbInstance, LocalStackProContainer, OrchestratorConfigLocalStackBuilder};

    #[fixture]
    async fn database() -> DbInstance {
        DbInstance::builder()
            .user_name("test-admin")
            .user_tier(AccountTier::Admin)
            .build()
            .await
            .unwrap()
    }

    async fn bootstrap_orchestrator(
        db: &DbInstance,
        cluster_name: &str,
    ) -> anyhow::Result<(
        ContainerAsync<LocalStackPro>,
        Orchestrator,
        aws_sdk_s3::Client,
    )> {
        // Instantiate a LocalstackPro container, and return an SdkConfig instance
        // that is configured to work with Localstack
        let LocalStackProContainer {
            localstack,
            aws_config,
        } = LocalStackProContainer::new().await?;
        let ecs_client = aws_sdk_ecs::Client::new(&aws_config);

        // Create an ECS cluster to create ECS tasks - in docker-compose this is
        // created by a terraform HCL job.
        ecs_client
            .create_cluster()
            .cluster_name(cluster_name)
            .tags(Tag::builder().key("Env").value("Local").build())
            .tags(
                Tag::builder()
                    .key("UserSharedResource")
                    .value("True")
                    .build(),
            )
            .send()
            .await?;

        let s3_config_builder = aws_sdk_s3::config::Builder::from(&aws_config);
        let s3_config = s3_config_builder.force_path_style(true).build();
        let s3_client = aws_sdk_s3::Client::from_conf(s3_config);

        // Create an orchestrator, using defaults provided in the docker-compose file
        let orchestrator_config = OrchestratorConfigLocalStackBuilder::default()
            .with_cluster_name(cluster_name)
            .build();

        let orchestrator = Orchestrator::new(
            orchestrator_config,
            Database::clone(&db.db),
            BackgroundHandler::new(),
            Some(&aws_config),
        )
        .await?;

        Ok((localstack, orchestrator, s3_client))
    }

    #[rstest]
    #[case::user_project_combined_multiple_projects(
        r#"
        {
            "proj_01JV9MTDXFBQ1QWXMYH4JP0QWF": {
                "aggregate": {
                    "billing_cycle_end_date": "2025-06-08",
                    "billing_cycle_start_date": "2025-05-09",
                    "total_build_minutes": "6",
                    "total_reserved_vcpu_hours": "1.15",
                    "total_billable_vcpu_hours": "0.0"
                },
                "daily": [
                    {
                        "avg_cpu_utilised": "6.93",
                        "avg_mem_utilised": "1.0",
                        "billable_vcpu_hours": "0.0",
                        "billing_cycle_end_date": "2025-06-08",
                        "billing_cycle_start_date": "2025-05-09",
                        "build_minutes": "0",
                        "isodate": "2025-05-09",
                        "max_cpu_reserved": "256.0",
                        "max_mem_reserved": "512.0",
                        "min_cpu_reserved": "256.0",
                        "min_mem_reserved": "512.0",
                        "network_egress_bytes": "0.0",
                        "network_ingress_bytes": "0.0",
                        "reserved_vcpu_hours": "1.15",
                        "runtime_minutes": "0"
                    }
                ]
            },
            "proj_01JPMV50CQXBK8F6XBQCPPDF78": {
                "aggregate": {
                    "billing_cycle_end_date": "2025-06-08",
                    "billing_cycle_start_date": "2025-05-09",
                    "total_build_minutes": "0",
                    "total_reserved_vcpu_hours": "78.01",
                    "total_billable_vcpu_hours": "17.3"
                },
                "daily": []
            }
        }
        "#,
        HashMap::from([
            (
                ProjectId::from_str("proj_01JV9MTDXFBQ1QWXMYH4JP0QWF")?,
                UserProjectCombined {
                    aggregate: UserProjectCombinedAggregate {
                        billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 8).unwrap(),
                        billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 9).unwrap(),
                        total_build_minutes: 6,
                        total_reserved_vcpu_hours: 1.15,
                        total_billable_vcpu_hours: 0.0,
                    },
                    daily: vec![
                        UserProjectCombinedDaily {
                            avg_cpu_utilised: 6.93,
                            avg_mem_utilised: 1.0,
                            billable_vcpu_hours: 0.0,
                            billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 8).unwrap(),
                            billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 9).unwrap(),
                            build_minutes: 0,
                            isodate: NaiveDate::from_ymd_opt(2025, 5, 9).unwrap(),
                            max_cpu_reserved: 256.0,
                            max_mem_reserved: 512.0,
                            min_cpu_reserved: 256.0,
                            min_mem_reserved: 512.0,
                            network_egress_bytes: 0.0,
                            network_ingress_bytes: 0.0,
                            reserved_vcpu_hours: 1.15,
                            runtime_minutes: 0,
                        }
                    ]
                }
            ),
            (
                ProjectId::from_str("proj_01JPMV50CQXBK8F6XBQCPPDF78")?,
                UserProjectCombined {
                    aggregate: UserProjectCombinedAggregate {
                        billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 8).unwrap(),
                        billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 9).unwrap(),
                        total_build_minutes: 0,
                        total_reserved_vcpu_hours: 78.01,
                        total_billable_vcpu_hours: 17.3,
                    },
                    daily: vec![]
                }
            ),
        ])
    )]
    #[timeout(Duration::from_secs(180))]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn fetch_s3_json(
        #[case] input: &str,
        #[case] expected: HashMap<ProjectId, UserProjectCombined>,
    ) -> anyhow::Result<()> {
        let app: DbInstance = database().await;

        let cluster_name = "local-user-cluster-fargate-1";

        let (_localstack, orchestrator, s3_client) =
            bootstrap_orchestrator(&app, cluster_name).await?;

        let bucket = "shuttle-materialized-analytics";

        let s3_key = format!(
            "usage_save_json/{}/user_project_combined/{}/output.json",
            orchestrator.get_orchestrator_config().shuttle_env,
            &app.user.id
        );

        s3_client
            .create_bucket()
            .bucket(bucket)
            .create_bucket_configuration(
                CreateBucketConfigurationBuilder::default()
                    .location_constraint(BucketLocationConstraint::from("eu-west-2"))
                    .build(),
            )
            .send()
            .await?;

        s3_client
            .put_object()
            .bucket(bucket)
            .key(&s3_key)
            .body(input.as_bytes().to_vec().into())
            .send()
            .await?;

        let result = orchestrator
            .fetch_s3_json::<HashMap<ProjectId, UserProjectCombined>>(
                "user_project_combined",
                &app.user.id,
            )
            .await?;

        assert_eq!(
            result.get(&ProjectId::from_str("proj_01JV9MTDXFBQ1QWXMYH4JP0QWF").unwrap()),
            expected.get(&ProjectId::from_str("proj_01JV9MTDXFBQ1QWXMYH4JP0QWF").unwrap()),
        );

        assert_eq!(
            result.get(&ProjectId::from_str("proj_01JPMV50CQXBK8F6XBQCPPDF78").unwrap()),
            expected.get(&ProjectId::from_str("proj_01JPMV50CQXBK8F6XBQCPPDF78").unwrap()),
        );

        assert_eq!(
            result.len(),
            expected.len(),
            "Maps should have the same number of elements"
        );

        Ok(())
    }

    #[rstest]
    #[timeout(Duration::from_secs(180))]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn fetch_s3_json_non_existent_object_key() -> anyhow::Result<()> {
        let app: DbInstance = database().await;

        let cluster_name = "local-user-cluster-fargate-1";

        let (_localstack, orchestrator, s3_client) =
            bootstrap_orchestrator(&app, cluster_name).await?;

        let bucket = "shuttle-materialized-analytics";

        s3_client
            .create_bucket()
            .bucket(bucket)
            .create_bucket_configuration(
                CreateBucketConfigurationBuilder::default()
                    .location_constraint(BucketLocationConstraint::from("eu-west-2"))
                    .build(),
            )
            .send()
            .await?;

        let result = orchestrator
            .fetch_s3_json::<HashMap<ProjectId, UserProjectCombined>>(
                "user_project_combined",
                &app.user.id,
            )
            .await;

        assert!(result
            .err()
            .is_some_and(|err| matches!(err, AnalyticsError::NotFound(_))));

        Ok(())
    }

    #[rstest]
    #[case::user_overview_with_team_members(
        r#"
        {
            "proj_overview": {
                "billing_cycle_end_date": "2025-06-08",
                "billing_cycle_start_date": "2025-05-09",
                "custom_domain_count": "3",
                "project_count": "5",
                "team_memberships": "2"
            }
        }
        "#,
        UserOverview {
            proj_overview: UserOverviewData {
                billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 8).unwrap(),
                billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 9).unwrap(),
                custom_domain_count: 3,
                project_count: 5,
                team_memberships: 2,
            }
        }
    )]
    #[case::user_overview_no_team_members(
        r#"
        {
            "proj_overview": {
                "billing_cycle_end_date": "2025-06-08",
                "billing_cycle_start_date": "2025-05-09",
                "custom_domain_count": "1",
                "project_count": "2",
                "team_memberships": "0"
            }
        }
        "#,
        UserOverview {
            proj_overview: UserOverviewData {
                billing_cycle_end_date: NaiveDate::from_ymd_opt(2025, 6, 8).unwrap(),
                billing_cycle_start_date: NaiveDate::from_ymd_opt(2025, 5, 9).unwrap(),
                custom_domain_count: 1,
                project_count: 2,
                team_memberships: 0,
            }
        }
    )]
    #[timeout(Duration::from_secs(180))]
    #[cfg_attr(not(feature = "logging-in-tests"), tokio::test)]
    #[cfg_attr(feature = "logging-in-tests", test_log::test(tokio::test))]
    async fn fetch_user_overview_s3_json(
        #[case] input: &str,
        #[case] expected: UserOverview,
    ) -> anyhow::Result<()> {
        let app: DbInstance = database().await;

        let cluster_name = "local-user-cluster-fargate-1";

        let (_localstack, orchestrator, s3_client) =
            bootstrap_orchestrator(&app, cluster_name).await?;

        let bucket = "shuttle-materialized-analytics";

        let s3_key = format!(
            "usage_save_json/{}/user_overview/{}/output.json",
            orchestrator.get_orchestrator_config().shuttle_env,
            &app.user.id
        );

        s3_client
            .create_bucket()
            .bucket(bucket)
            .create_bucket_configuration(
                CreateBucketConfigurationBuilder::default()
                    .location_constraint(BucketLocationConstraint::from("eu-west-2"))
                    .build(),
            )
            .send()
            .await?;

        s3_client
            .put_object()
            .bucket(bucket)
            .key(&s3_key)
            .body(input.as_bytes().to_vec().into())
            .send()
            .await?;

        let result = orchestrator
            .fetch_s3_json::<UserOverview>("user_overview", &app.user.id)
            .await?;

        assert_eq!(result, expected);

        Ok(())
    }
}
