mod ecs_events;
mod schema;

#[cfg(all(feature = "requires-docker", feature = "integration-tests"))]
mod requires_docker {
    use std::str::FromStr;

    use chrono::{TimeDelta, Utc};
    use email_address::EmailAddress;
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};
    use shuttle_backends_internal::{
        models::{
            certs::ChainAndPrivateKey,
            state::{CustomCertificate, DomainRoute},
        },
        query::{PROXY_GET_DOMAIN_CERT_SQL, PROXY_GET_DOMAIN_ROUTE_SQL},
    };
    use shuttle_common::models::{
        deployment::{BuildMeta, DeploymentState},
        project::ComputeTier,
        resource::{ResourceState, ResourceType},
        user::AccountTier,
    };
    use shuttle_control::{
        orchestrator::events::ecs::EcsEvent,
        state::{
            error::Error as StateError,
            models::{BuildArchitecture, BuildStatus, ProjectConfig, ProjectNonce, RecordRequest},
            types::{CertId, ProjectId, ResourceId, UserId},
        },
    };
    use sqlx::query_as;

    use crate::util::DbInstance;

    #[fixture]
    async fn database() -> DbInstance {
        DbInstance::builder()
            .user_name("test-admin")
            .user_tier(AccountTier::Admin)
            .build()
            .await
            .unwrap()
    }

    #[rstest]
    #[tokio::test]
    async fn count_user_rds_records(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let project_one = app.create_project("count-user-rds-1").await;

        let record_request = |r#type: ResourceType| RecordRequest {
            id: ResourceId::new(),
            r#type,
            state: ResourceState::Ready,
            data: Default::default(),
            config: Default::default(),
        };

        app.db
            .create_or_update_resource(
                &project_one.id,
                record_request(ResourceType::DatabaseAwsRdsPostgres),
            )
            .await
            .unwrap();

        let rds_count = app.db.count_user_rds_records(&app.user.id).await.unwrap();

        assert_eq!(rds_count, 1);

        // Create another project and insert an RDS mysql record.
        let project_two = app.create_project("count-user-rds-2").await;

        app.db
            .create_or_update_resource(
                &project_two.id,
                record_request(ResourceType::DatabaseAwsRdsMySql),
            )
            .await
            .unwrap();

        let rds_count = app.db.count_user_rds_records(&app.user.id).await.unwrap();

        assert_eq!(rds_count, 2);

        // Delete the first record to verify that the count decrements.
        app.db
            .delete_project_resource(&project_one.id, ResourceType::DatabaseAwsRdsPostgres)
            .await
            .unwrap();

        let rds_count = app.db.count_user_rds_records(&app.user.id).await.unwrap();

        assert_eq!(rds_count, 1);
    }

    #[rstest]
    #[tokio::test]
    async fn count_project_in_progress_builds(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let project_one = app.create_project("count-user-builds").await;

        // Insert a build
        let deployment = app
            .db
            .create_deployment_with_build(
                &project_one.id,
                "cluster",
                "repo_uri",
                &BuildMeta::default(),
                None,
            )
            .await
            .unwrap();

        let in_progress_count = app
            .db
            .project_in_progress_build_count(&project_one.id)
            .await
            .unwrap();

        assert_eq!(in_progress_count, 0);

        // Set the status to in_progress, now we should see a count of 1 for the project.
        app.db
            .update_build_status(
                &deployment.build.clone().unwrap().id,
                BuildStatus::InProgress,
            )
            .await
            .unwrap();

        let in_progress_count = app
            .db
            .project_in_progress_build_count(&project_one.id)
            .await
            .unwrap();

        assert_eq!(in_progress_count, 1);

        // Complete the build, which should return the count to 0.
        app.db
            .update_build_status(&deployment.build.unwrap().id, BuildStatus::Succeeded)
            .await
            .unwrap();

        let in_progress_count = app
            .db
            .project_in_progress_build_count(&project_one.id)
            .await
            .unwrap();

        assert_eq!(in_progress_count, 0);
    }

    /// Tests all queries that use `Deployment::SELECT_DEPL_AND_BUILD_SQL`
    #[rstest]
    #[tokio::test]
    async fn deployment_with_build(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let p1 = app.create_project("deployments-with-builds").await;

        // create_deployment_with_build calls deployment_with_optional_build to get depl+build back
        let d1 = app
            .db
            .create_deployment_with_build(
                &p1.id,
                "cluster",
                "repo_uri",
                &BuildMeta::default(),
                None,
            )
            .await
            .unwrap();

        assert_eq!(d1.build.unwrap().project_id.unwrap(), p1.id);

        let p2 = app.create_project("p2").await;
        let _d2 = app
            .db
            .create_deployment_with_build(
                &p2.id,
                "cluster",
                "repo_uri",
                &BuildMeta::default(),
                None,
            )
            .await
            .unwrap();

        let ds = app
            .db
            .deployments_with_optional_builds(&p1.id, 0, 10)
            .await
            .unwrap();

        assert_eq!(ds.len(), 1);
        assert_eq!(ds.first().unwrap().id, d1.id);
        assert_eq!(
            ds.first()
                .unwrap()
                .build
                .as_ref()
                .unwrap()
                .project_id
                .as_ref()
                .unwrap(),
            &p1.id
        );

        let d3 = app
            .db
            .create_deployment_with_build(
                &p1.id,
                "cluster",
                "repo_uri",
                &BuildMeta::default(),
                None,
            )
            .await
            .unwrap();

        let d_recent = app
            .db
            .most_recent_deployment_with_optional_build(&p1.id)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(d_recent.id, d3.id);

        app.db
            .set_deployment_state_internal(&d1.id, &DeploymentState::Running)
            .await
            .unwrap();

        let ds = app
            .db
            .running_deployments_with_optional_builds(&p1.id)
            .await
            .unwrap();

        assert_eq!(ds.len(), 1);
        assert_eq!(ds.first().unwrap().id, d1.id);
        assert_eq!(
            ds.first()
                .unwrap()
                .build
                .as_ref()
                .unwrap()
                .project_id
                .as_ref()
                .unwrap(),
            &p1.id
        );
    }

    #[rstest]
    #[tokio::test]
    async fn count_active_projects(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let count = app.db.count_projects_user_owns(&app.user.id).await.unwrap();
        assert_eq!(count, 0);

        let p1 = app.create_project("count-user-builds").await;

        let count = app.db.count_projects_user_owns(&app.user.id).await.unwrap();
        assert_eq!(count, 1);

        app.mark_project_and_related_resources_deleted(&p1.id)
            .await
            .unwrap();

        let count = app.db.count_projects_user_owns(&app.user.id).await.unwrap();
        assert_eq!(count, 0);
    }

    #[rstest]
    #[tokio::test]
    async fn get_user_projects(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let projects = app
            .db
            .get_projects_user_can_access(&app.user.id)
            .await
            .unwrap();

        assert_eq!(projects.len(), 0);

        // Create a couple of test projects.
        app.create_project("list-projects-1").await;
        app.create_project("list-projects-2").await;

        let projects = app
            .db
            .get_projects_user_can_access(&app.user.id)
            .await
            .unwrap();

        assert_eq!(projects.len(), 2);
    }

    #[rstest]
    #[tokio::test]
    async fn check_project_name_exists_for_account(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        app.create_project("foo").await;

        assert!(app
            .check_project_name_exists(&app.user.id, "foo")
            .await
            .unwrap());

        assert!(!app
            .check_project_name_exists(&app.user.id, "bar")
            .await
            .unwrap());
    }

    #[rstest]
    #[tokio::test]
    async fn get_projects_user_owns(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let projects = app.db.get_projects_user_owns(&app.user.id).await.unwrap();

        assert_eq!(projects.len(), 0);

        // Create a couple of test projects.
        app.create_project("list-projects-1").await;
        app.create_project("list-projects-2").await;

        let projects = app.db.get_projects_user_owns(&app.user.id).await.unwrap();

        assert_eq!(projects.len(), 2);
    }

    #[rstest]
    #[tokio::test]
    async fn create_or_update_or_retrieve_acm_cert(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let project = app.create_project("insert-acm-cert").await;

        let cert_id = CertId::new();
        let fqdn = "test-cert-insert";
        let acm_cert_arn =
            "arn:aws:acm:eu-west-2:111122223333:certificate/134e87c4-688e-4d26-aeb6-55a37e12fda6";

        let insert_time = chrono::Utc::now();
        app.create_or_update_acm_cert(&cert_id, fqdn, &insert_time, acm_cert_arn)
            .await
            .unwrap();

        app.create_domain(fqdn, &project.id, Some(&cert_id), true)
            .await
            .unwrap();

        let domains = app.get_project_domains(&project.id, true).await.unwrap();

        // At this point there should be one domain in the table for this project where has_alb is \
        // true.
        assert_eq!(domains.len(), 1);

        // Verify there is a custom ACM cert in the db.
        let certs = app
            .get_project_certs(&project.id)
            .await
            .unwrap()
            .into_iter()
            .filter(|cert| cert.acm_cert_arn.is_some())
            .collect::<Vec<_>>();

        assert_eq!(certs.len(), 1);

        assert_eq!(certs[0].acm_cert_arn, Some(acm_cert_arn.to_string()));
        assert_eq!(certs[0].full_chain, "");
        assert_eq!(certs[0].private_key, "");
        assert!(certs[0].chain_private_key().is_none());
        assert_eq!(certs[0].not_after.timestamp(), insert_time.timestamp());

        let update_time = insert_time.checked_add_days(chrono::Days::new(30)).unwrap();
        // Upsert with the same cert_id, and assert that there is still only one cert in the db.
        app.create_or_update_acm_cert(&cert_id, fqdn, &update_time, acm_cert_arn)
            .await
            .unwrap();

        let certs = app
            .get_project_certs(&project.id)
            .await
            .unwrap()
            .into_iter()
            .filter(|cert| cert.acm_cert_arn.is_some())
            .collect::<Vec<_>>();

        assert_eq!(certs.len(), 1);
        assert_eq!(certs[0].not_after.timestamp(), update_time.timestamp());
        assert_eq!(certs[0].acm_cert_arn, Some(acm_cert_arn.to_string()));
    }

    #[rstest]
    #[tokio::test]
    async fn team_project_access(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        // app.user is the team owner
        app.create_project("team-project-1").await;

        let projects = app
            .db
            .get_projects_user_can_access(&app.user.id)
            .await
            .unwrap();
        assert_eq!(projects.len(), 1);

        let user2 = app
            .db
            .create_user("user-2", AccountTier::Basic)
            .await
            .unwrap();

        let projects = app
            .db
            .get_projects_user_can_access(&user2.id)
            .await
            .unwrap();
        assert_eq!(projects.len(), 0);

        app.db
            .create_project(
                &ProjectId::default(),
                &user2.id,
                "user2-proj",
                &ProjectNonce::default(),
                &ProjectConfig::default_pingora("arn"),
            )
            .await
            .unwrap();

        let projects = app
            .db
            .get_projects_user_can_access(&user2.id)
            .await
            .unwrap();
        assert_eq!(projects.len(), 1);

        app.db
            .add_team_member(&app.user.id, &user2.id)
            .await
            .unwrap();

        // now user2 can see the team owner's project
        let projects = app
            .db
            .get_projects_user_can_access(&user2.id)
            .await
            .unwrap();
        assert_eq!(projects.len(), 2);
        // user2-proj was created later but should show up before team projects in list
        assert_eq!(
            projects.into_iter().map(|p| p.name).collect::<Vec<_>>(),
            vec!["user2-proj", "team-project-1"]
        );

        app.db
            .remove_team_member(&app.user.id, &user2.id)
            .await
            .unwrap();

        // now user2 can't see the team owner's project
        let projects = app
            .db
            .get_projects_user_can_access(&user2.id)
            .await
            .unwrap();
        assert_eq!(projects.len(), 1);
    }

    #[rstest]
    #[tokio::test]
    async fn team_members(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let user1 = app
            .db
            .create_user("user-1", AccountTier::Basic)
            .await
            .unwrap();
        let user2 = app
            .db
            .create_user("user-2", AccountTier::Basic)
            .await
            .unwrap();

        // users are members of their own team
        assert!(app.db.is_team_member(&user1.id, &user1.id).await.unwrap());
        assert!(app.db.is_team_member(&user2.id, &user2.id).await.unwrap());

        // these don't count the owner
        let members = app.db.list_team_members(&user1.id).await.unwrap();
        assert_eq!(members.len(), 0);
        let count = app.db.team_member_count(&user1.id).await.unwrap();
        assert_eq!(count, 0);

        assert!(!app.db.is_team_member(&user1.id, &user2.id).await.unwrap());

        // adding oneself fails
        app.db
            .add_team_member(&user1.id, &user1.id)
            .await
            .unwrap_err();

        // add user2 to user1's team
        app.db.add_team_member(&user1.id, &user2.id).await.unwrap();

        // these don't count the owner
        let members = app.db.list_team_members(&user1.id).await.unwrap();
        assert_eq!(members.len(), 1);
        let count = app.db.team_member_count(&user1.id).await.unwrap();
        assert_eq!(count, 1);

        assert!(app.db.is_team_member(&user1.id, &user2.id).await.unwrap());

        // listing teams user is member of
        let u1_teams = app.db.list_team_memberships(&user1.id).await.unwrap();
        assert_eq!(u1_teams.len(), 0);
        let u2_teams = app.db.list_team_memberships(&user2.id).await.unwrap();
        assert_eq!(u2_teams.len(), 1);

        // adding existing member fails
        app.db
            .add_team_member(&user1.id, &user2.id)
            .await
            .unwrap_err();

        app.db
            .remove_team_member(&user1.id, &user2.id)
            .await
            .unwrap();

        // these don't count the owner
        let members = app.db.list_team_members(&user1.id).await.unwrap();
        assert_eq!(members.len(), 0);
        let count = app.db.team_member_count(&user1.id).await.unwrap();
        assert_eq!(count, 0);

        assert!(!app.db.is_team_member(&user1.id, &user2.id).await.unwrap());

        // listing teams user is member of
        let u1_teams = app.db.list_team_memberships(&user1.id).await.unwrap();
        assert_eq!(u1_teams.len(), 0);
        let u2_teams = app.db.list_team_memberships(&user2.id).await.unwrap();
        assert_eq!(u2_teams.len(), 0);

        // removing non existing member fails
        app.db
            .remove_team_member(&user1.id, &user2.id)
            .await
            .unwrap_err();
    }

    #[rstest]
    #[tokio::test]
    async fn active_project_name_and_nonce_combination_must_be_unique(
        #[future] database: DbInstance,
    ) {
        let app: DbInstance = database.await;
        let basic_user = app.create_user(AccountTier::Basic).await.unwrap();

        let nonce = ProjectNonce::default();

        app.db
            .create_project(
                &ProjectId::new(),
                &app.user.id,
                "test-project",
                &nonce,
                &ProjectConfig::default_pingora("arn"),
            )
            .await
            .unwrap();

        // Try to create another project of the same project name
        // and nonce, with a different user, to avoid failing on
        // the (project_name, user_id) constraint. We want to test
        // that (project_name, nonce) is unique across users.
        let project = app
            .db
            .create_project(
                &ProjectId::new(),
                &basic_user.id,
                "test-project",
                &nonce,
                &ProjectConfig::default_pingora("arn"),
            )
            .await;

        // Check that the error is a unique constraint violation as expected.
        match project.err().unwrap() {
            StateError::Db(error) => {
                assert!(error.as_database_error().unwrap().is_unique_violation());
            }
            _ => panic!("expected database error"),
        }

        let (nonce, project_id) = (ProjectNonce::default(), ProjectId::new());

        // Try to create another project of the same project name,
        // but with a different nonce.
        app.db
            .create_project(
                &project_id,
                &basic_user.id,
                "test-project",
                &nonce,
                &ProjectConfig::default_pingora("arn"),
            )
            .await
            .unwrap();

        // Try to re-use the project name and nonce combination after deleting the existing project,
        // deleted projects should not have the unique constraint.
        app.db
            .mark_project_and_related_resources_deleted(&project_id)
            .await
            .unwrap();
        app.db
            .create_project(
                &ProjectId::new(),
                &basic_user.id,
                "test-project",
                &nonce,
                &ProjectConfig::default_pingora("arn"),
            )
            .await
            .unwrap();
    }

    #[rstest]
    #[tokio::test]
    async fn update_project_config_compute_tier_and_replicas(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        // Create a test project, verify that it has the default tier.
        let mut project = app.create_project("compute-tier-test").await;

        let original_config = project.config.clone();
        assert_eq!(*project.config.compute_tier(), ComputeTier::default());

        project.config.set_compute_tier(ComputeTier::M);

        app.db
            .set_project_config(&project.id, &project.config)
            .await
            .unwrap();

        // Verify the persisted compute tier is what we set it to.
        let project = app.db.project_by_id(&project.id).await.unwrap().unwrap();

        assert_eq!(*project.config.compute_tier(), ComputeTier::M);

        // Verify that the other config fields are unchanged after changing compute tier.
        assert_eq!(original_config.cluster_arn(), project.config.cluster_arn());

        // Switch the project to an ALB project so we can update the replicas.
        // Use the fields from the previous version of the config.
        let alb_config = ProjectConfig::ALB {
            cluster_arn: project.config.cluster_arn().to_string(),
            compute_tier: project.config.compute_tier().clone(),
            replicas: 1,
            architecture: Some(BuildArchitecture::host_arch()),
        };

        app.set_project_config(&project.id, &alb_config)
            .await
            .unwrap();

        // Retrieve the full project after the update to confirm the new config to the caller.
        let mut project = app.project_by_id(&project.id).await.unwrap().unwrap();

        // Check that compute tier is the same after changing config to ALB.
        assert_eq!(*project.config.compute_tier(), ComputeTier::M);
        assert_eq!(project.config.replicas(), 1);

        project.config.set_replicas(2).unwrap();

        app.db
            .set_project_config(&project.id, &project.config)
            .await
            .unwrap();

        // Retrieve the full project after the update to confirm the new config to the caller.
        let project = app.project_by_id(&project.id).await.unwrap().unwrap();

        assert_eq!(project.config.replicas(), 2);

        // Verify that the other config fields are unchanged after changing replicas.
        assert_eq!(original_config.cluster_arn(), project.config.cluster_arn());
        assert_eq!(*project.config.compute_tier(), ComputeTier::M);
    }

    #[rstest]
    #[tokio::test]
    async fn project_config_roundtrip(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let project = app.create_project("project-config-test").await;

        let pingora_project_config = ProjectConfig::default_pingora("arn");

        assert_eq!(&project.config, &pingora_project_config);

        // Update the project config to use ALB.
        let alb_project_config = ProjectConfig::ALB {
            cluster_arn: String::from("arn"),
            compute_tier: shuttle_common::models::project::ComputeTier::XS,
            replicas: 12,
            architecture: Some(BuildArchitecture::host_arch()),
        };
        app.db
            .set_project_config(&project.id, &alb_project_config)
            .await
            .unwrap();

        let project = app.db.project_by_id(&project.id).await.unwrap().unwrap();

        assert_eq!(&project.config, &alb_project_config);

        // Update the project config to use Pingora.
        app.db
            .set_project_config(&project.id, &pingora_project_config)
            .await
            .unwrap();

        let project = app.db.project_by_id(&project.id).await.unwrap().unwrap();

        assert_eq!(&project.config, &pingora_project_config);
    }

    #[rstest]
    #[tokio::test]
    async fn rename_project(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let p1 = app.create_project("project-1").await;
        let _p2 = app.create_project("project-2").await;

        // rename to occupied name fails
        assert!(app.db.set_project_name(&p1.id, "project-2").await.is_err());

        // new name, same nonce
        app.db
            .set_project_name(&p1.id, "something-else")
            .await
            .unwrap();
        let new_p1 = app.db.project_by_id(&p1.id).await.unwrap().unwrap();
        assert_eq!(new_p1.name, "something-else");
        assert_eq!(new_p1.nonce, p1.nonce);

        // check that swapping domain works
        app.db
            .create_domain(
                &format!("{}.local.shuttle.app", new_p1.subdomain_name()),
                &p1.id,
                None,
                false,
            )
            .await
            .unwrap();
        app.db
            .delete_domain_and_related_cert(&format!("{}.local.shuttle.app", p1.subdomain_name()))
            .await
            .unwrap();
    }

    #[rstest]
    #[tokio::test]
    async fn project_change_owner(#[future] database: DbInstance) {
        let app: DbInstance = database.await;
        let u2 = app.create_user(AccountTier::Basic).await.unwrap();

        let p1 = app.create_project("project-1").await;
        let p2 = app.create_project("project-2").await;

        app.db.set_project_owner(&p1.id, &u2.id).await.unwrap();
        let p1 = app.db.project_by_id(&p1.id).await.unwrap().unwrap();
        assert_eq!(p1.user_id, u2.id);

        // non existing user
        app.db
            .set_project_owner(&p2.id, &UserId::new())
            .await
            .unwrap_err();
    }

    #[rstest]
    #[tokio::test]
    async fn project_by_user_and_name(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        app.create_project("project-1").await;

        let res = app
            .db
            .project_by_user_and_name(&app.user.id, "project-1")
            .await
            .unwrap();

        assert!(res.is_some());

        if let Some(shuttle_control::state::models::Project { user_id, name, .. }) = res {
            assert_eq!(app.user.id, user_id);
            assert_eq!("project-1", name);
        }
    }

    #[rstest]
    #[tokio::test]
    async fn project_by_secret(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        app.create_project("project-1").await;

        let res = app.db.project_by_secret("nope").await.unwrap();

        assert!(res.is_none());
    }

    #[rstest]
    #[tokio::test]
    async fn set_and_get_domains(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let p1 = app.create_project("project-1").await;

        // Get standard non-alb domain.
        let domains = app.get_project_domains(&p1.id, false).await.unwrap();

        assert_eq!(
            domains[0].0,
            format!("{}.local.shuttle.app", p1.subdomain_name())
        );

        // Get ALB domain
        let domains = app.get_project_domains(&p1.id, true).await.unwrap();

        assert!(domains.is_empty());

        // Insert ALB domain
        app.create_domain(
            &format!("{}.local.shuttle.app", p1.name),
            &p1.id,
            None,
            true,
        )
        .await
        .unwrap();

        // Get ALB domains
        let domains = app.get_project_domains(&p1.id, true).await.unwrap();

        let p1_domain = format!("{}.local.shuttle.app", p1.name);
        assert_eq!(domains[0].0, p1_domain);

        // Get all domains
        let domains = app.get_all_project_domains(&p1.id).await.unwrap();
        assert_eq!(domains.len(), 2);

        // Get domain by fqdn
        let domain = app.get_domain_by_fqdn(&p1_domain).await.unwrap();
        assert_eq!(domain.unwrap().0, p1_domain);
    }

    #[rstest]
    #[tokio::test]
    async fn proxy_domain_routes_updates(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let p1 = app.create_project("project-1").await;
        let p1_fqdn = format!("{}.local.shuttle.app", p1.subdomain_name());

        // update on domains table (in create_project) should trigger a refresh on domain_routes
        let route: Option<DomainRoute> = query_as(PROXY_GET_DOMAIN_ROUTE_SQL)
            .bind(&p1_fqdn)
            .fetch_optional(&app.db.db)
            .await
            .unwrap();
        let route = route.unwrap();
        assert_eq!(route.project_id, p1.id.to_string());

        // update on project.cloudmap_namespace_name should trigger a refresh on domain_routes
        app.db
            .set_project_cloudmap_ids(&p1.id, "nope", "nope", "namespace-0001")
            .await
            .unwrap();
        let route: Option<DomainRoute> = query_as(PROXY_GET_DOMAIN_ROUTE_SQL)
            .bind(&p1_fqdn)
            .fetch_optional(&app.db.db)
            .await
            .unwrap();
        let route = route.unwrap();
        assert_eq!(route.cloudmap_namespace_name.unwrap(), "namespace-0001");

        // update on domains table should trigger a refresh on domain_routes
        app.db
            .delete_domain_and_related_cert(&p1_fqdn)
            .await
            .unwrap();
        let route: Option<DomainRoute> = query_as(PROXY_GET_DOMAIN_ROUTE_SQL)
            .bind(&p1_fqdn)
            .fetch_optional(&app.db.db)
            .await
            .unwrap();
        assert!(route.is_none());
    }

    #[rstest]
    #[tokio::test]
    async fn cloudmap_service_id_roundtrip(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let project = app.create_project("project-1").await;
        let service_id = "test_service_id";
        let namespace_id = "test_namespace_id";
        let namespace_name = "test_namespace_name";
        app.db
            .set_project_cloudmap_ids(&project.id, service_id, namespace_id, namespace_name)
            .await
            .unwrap();

        let details = app
            .db
            .get_project_cloudmap_details(&project.id)
            .await
            .unwrap();

        assert_eq!(service_id, details.0);
        assert_eq!(namespace_id, details.1);
        assert_eq!(namespace_name, details.2);
    }

    #[rstest]
    #[tokio::test]
    async fn cloudmap_filled_namespaces(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let project1 = app.create_project("project-1").await;
        let project2 = app.create_project("project-2").await;
        let project3 = app.create_project("project-3").await;

        app.db
            .set_project_cloudmap_ids(
                &project1.id,
                "test_service_id1",
                "test_namespace_id1",
                "test_namespace_name1",
            )
            .await
            .unwrap();
        app.db
            .set_project_cloudmap_ids(
                &project2.id,
                "test_service_id2",
                "test_namespace_id2",
                "test_namespace_name2",
            )
            .await
            .unwrap();
        app.db
            .set_project_cloudmap_ids(
                &project3.id,
                "test_service_id3",
                "test_namespace_id1",
                "test_namespace_name1",
            )
            .await
            .unwrap();

        let namespace_ids = app.db.get_filled_cloudmap_namespaces(51).await.unwrap();

        assert_eq!(
            vec!["test_namespace_id1", "test_namespace_id2"],
            namespace_ids
        );

        let namespace_ids = app.db.get_filled_cloudmap_namespaces(52).await.unwrap();

        assert_eq!(vec!["test_namespace_id1"], namespace_ids);
    }

    const TEST_CERT: &str = "\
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
    ";

    #[rstest]
    #[tokio::test]
    async fn proxy_cert_query(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let p1 = app.create_project("project-1").await;
        let cert_fqdn = "*.dev.shuttle.app";
        let cert_id = CertId::new();

        let cert: Option<CustomCertificate> = query_as(PROXY_GET_DOMAIN_CERT_SQL)
            .bind(cert_fqdn)
            .fetch_optional(&app.db.db)
            .await
            .unwrap();
        assert!(cert.is_none());

        app.db
            .create_or_update_cert(
                &cert_id,
                &ChainAndPrivateKey::new(TEST_CERT.to_owned(), "private_key".to_owned()),
            )
            .await
            .unwrap();
        app.db
            .create_domain(cert_fqdn, &p1.id, Some(&cert_id), false)
            .await
            .unwrap();

        let cert: Option<CustomCertificate> = query_as(PROXY_GET_DOMAIN_CERT_SQL)
            .bind(cert_fqdn)
            .fetch_optional(&app.db.db)
            .await
            .unwrap();
        assert_eq!(cert.unwrap().subject, cert_fqdn);
    }

    #[rstest]
    #[tokio::test]
    async fn active_projects_count(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        // 2 running deployments
        let p1 = app.create_project("project-1").await;
        // 1 running deployment
        let p2 = app.create_project("project-2").await;
        // no running deployments
        let _p3 = app.create_project("project-3").await;

        let d1 = app
            .db
            .create_deployment_with_image(
                &p1.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        let d2 = app
            .db
            .create_deployment_with_image(
                &p1.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        let _d3 = app
            .db
            .create_deployment_with_image(
                &p2.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        let d4 = app
            .db
            .create_deployment_with_image(
                &p2.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();

        app.db
            .set_deployment_state_internal(&d1.id, &DeploymentState::Running)
            .await
            .unwrap();
        app.db
            .set_deployment_state_internal(&d2.id, &DeploymentState::Running)
            .await
            .unwrap();
        app.db
            .set_deployment_state_internal(&d4.id, &DeploymentState::Running)
            .await
            .unwrap();

        let c = app
            .db
            .active_projects_user_owns(&app.user.id)
            .await
            .unwrap();
        assert_eq!(c.len(), 2);

        // 1 in progress deployment
        let p4 = app.create_project("project-4").await;
        // 1 pending deployment
        let p5 = app.create_project("project-5").await;
        // 1 building deployment
        let p6 = app.create_project("project-6").await;

        let d4 = app
            .db
            .create_deployment_with_image(
                &p4.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        let d5 = app
            .db
            .create_deployment_with_image(
                &p5.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        let d6 = app
            .db
            .create_deployment_with_image(
                &p6.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        app.db
            .set_deployment_state_internal(&d4.id, &DeploymentState::InProgress)
            .await
            .unwrap();
        app.db
            .set_deployment_state_internal(&d5.id, &DeploymentState::Pending)
            .await
            .unwrap();
        app.db
            .set_deployment_state_internal(&d6.id, &DeploymentState::Building)
            .await
            .unwrap();

        // In progress, pending and building should also count towards active projects.
        let c = app
            .db
            .active_projects_user_owns(&app.user.id)
            .await
            .unwrap();
        assert_eq!(c.len(), 5);

        // Don't count deleted projects.
        app.db
            .mark_project_and_related_resources_deleted(&p4.id)
            .await
            .unwrap();

        let c = app
            .db
            .active_projects_user_owns(&app.user.id)
            .await
            .unwrap();
        assert_eq!(c.len(), 4);
    }

    #[rstest]
    #[tokio::test]
    async fn custom_domain_count(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let p1 = app.create_project("project-1").await;
        let p2 = app.create_project("project-2").await;

        let cert_id = CertId::new();
        app.db
            .create_or_update_cert(
                &cert_id,
                &ChainAndPrivateKey::new(TEST_CERT.to_owned(), "private_key".to_owned()),
            )
            .await
            .unwrap();
        app.db
            .create_domain("asdf.com", &p1.id, Some(&cert_id), false)
            .await
            .unwrap();
        app.db
            .create_domain("asdf2.com", &p2.id, Some(&cert_id), false)
            .await
            .unwrap();
        app.db
            .create_domain("asdf.shuttle.app", &p1.id, None, false)
            .await
            .unwrap();

        assert_eq!(
            app.db
                .count_project_domains_with_custom_cert(&p1.id)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            app.db
                .count_user_domains_with_custom_cert(&app.user.id)
                .await
                .unwrap(),
            2
        );

        app.db
            .delete_domain_and_related_cert("asdf.com")
            .await
            .unwrap();
        app.db
            .delete_domain_and_related_cert("asdf2.com")
            .await
            .unwrap();

        assert_eq!(
            app.db
                .count_project_domains_with_custom_cert(&p1.id)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            app.db
                .count_user_domains_with_custom_cert(&app.user.id)
                .await
                .unwrap(),
            0
        );
    }

    #[rstest]
    #[tokio::test]
    async fn shuttlings_running_projects_count(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let p1 = app.create_project("shuttlings-1").await;

        let d1 = app
            .db
            .create_deployment_with_image(
                &p1.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        let d2 = app
            .db
            .create_deployment_with_image(
                &p1.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();

        // TODO: we can't use this to override the deploymentstate for tests if we base
        // deployment state on task states, we'd have to insert the task records that would land it
        // in this state. It's a bit tedious, but we could create utility functions for tests to
        // insert the correct set of events for the state we want to arrive at.
        app.db
            .set_deployment_state_internal(&d1.id, &DeploymentState::Running)
            .await
            .unwrap();
        app.db
            .set_deployment_state_internal(&d2.id, &DeploymentState::Running)
            .await
            .unwrap();

        // 2 running deployments in 1 project should show as 1 running shuttlings project
        let c = app
            .db
            .total_running_shuttlings_projects_count()
            .await
            .unwrap();
        assert_eq!(c, 1);
    }

    #[rstest]
    #[tokio::test]
    async fn shuttlings_gc(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        // gc-able deployment
        let p1 = app.create_project("shuttlings-1").await;
        // non gc-able deployment (recent)
        let p2 = app.create_project("shuttlings-2").await;
        // no deployment
        let p3 = app.create_project("shuttlings-3").await;
        // non gc-able deployment (not running)
        let p4 = app.create_project("shuttlings-4").await;
        // non gc-able deployment (not shuttlings)
        let p5 = app.create_project("other").await;

        let d1 = app
            .db
            .create_deployment_with_image(
                &p1.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        app.db
            .set_deployment_state_internal(&d1.id, &DeploymentState::Running)
            .await
            .unwrap();
        // manually set this deployment to be 1h old
        sqlx::query("UPDATE deployments SET created_at = $1 WHERE id = $2")
            .bind(Utc::now() - TimeDelta::hours(1))
            .bind(d1.id.as_ref())
            .execute(&app.db.db)
            .await
            .unwrap();

        let d2 = app
            .db
            .create_deployment_with_image(
                &p2.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        app.db
            .set_deployment_state_internal(&d2.id, &DeploymentState::Running)
            .await
            .unwrap();
        // manually set this deployment to be 10min old
        sqlx::query("UPDATE deployments SET created_at = $1 WHERE id = $2")
            .bind(Utc::now() - TimeDelta::minutes(10))
            .bind(d2.id.as_ref())
            .execute(&app.db.db)
            .await
            .unwrap();

        let _d3 = app
            .db
            .create_deployment_with_image(
                &p3.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();

        let d4 = app
            .db
            .create_deployment_with_image(
                &p4.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        app.db
            .set_deployment_state_internal(&d4.id, &DeploymentState::InProgress)
            .await
            .unwrap();
        // manually set this deployment to be 1h old
        sqlx::query("UPDATE deployments SET created_at = $1 WHERE id = $2")
            .bind(Utc::now() - TimeDelta::hours(1))
            .bind(d4.id.as_ref())
            .execute(&app.db.db)
            .await
            .unwrap();

        let d5 = app
            .db
            .create_deployment_with_image(
                &p5.id,
                "cluster_arn",
                Some("image_tag".to_string()),
                None,
            )
            .await
            .unwrap();
        app.db
            .set_deployment_state_internal(&d5.id, &DeploymentState::Running)
            .await
            .unwrap();
        // manually set this deployment to be 1h old
        sqlx::query("UPDATE deployments SET created_at = $1 WHERE id = $2")
            .bind(Utc::now() - TimeDelta::hours(1))
            .bind(d5.id.as_ref())
            .execute(&app.db.db)
            .await
            .unwrap();

        let v = app.db.get_shuttlings_projects_for_gc(30).await.unwrap();

        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, p1.id);
    }

    #[rstest]
    #[case::deployment_state_change(
        r#"{
           "version": "0",
           "id": "eee06029-d41f-40d3-a19c-c6dcd19c22b5",
           "detail-type": "ECS Deployment State Change",
           "source": "aws.ecs",
           "account": "111122223333",
           "time": "2020-05-23T12:31:14Z",
           "region": "us-west-2",
           "resources": [
                "arn:aws:ecs:us-west-2:111122223333:service/default/servicetest"
           ],
           "detail": {
                "eventType": "INFO",
                "eventName": "SERVICE_DEPLOYMENT_IN_PROGRESS",
                "deploymentId": "ecs-svc/123",
                "updatedAt": "2020-05-23T11:11:11Z",
                "reason": "ECS deployment circuit breaker: rolling back to deploymentId deploymentID."
           }
        }"#, "ECS Deployment State Change")]
    #[case::task_state_change(
            // Note: this is *not* the "complete" message as it comes
            // from EventBridge. Several currently unused fields have
            // been omitted for brevity. The fields `group`, `startedBy`,
            // and `taskDefinitionArn` have been explicitly altered to
            // match the current shuttle-specific pattern of project-based
            // service and deployment naming
            r#"{
              "version": "0",
              "id": "3317b2af-7005-947d-b652-f55e762e571a",
              "detail-type": "ECS Task State Change",
              "source": "aws.ecs",
              "account": "111122223333",
              "time": "2020-01-23T17:57:58Z",
              "region": "us-west-2",
              "resources": [
                  "arn:aws:ecs:us-west-2:111122223333:task/FargateCluster/c13b4cb40f1f4fe4a2971f76ae5a47ad"
              ],
              "detail": {
                  "clusterArn": "arn:aws:ecs:us-west-2:111122223333:cluster/FargateCluster",
                  "createdAt": "2020-01-23T17:57:34.402Z",
                  "desiredStatus": "RUNNING",
                  "group": "service:proj_01J5AYYKX1WZX51F8GBTH269XB",
                  "lastStatus": "PENDING",
                  "startedBy": "ecs-svc/9380988897570404456",
                  "taskArn": "arn:aws:ecs:us-west-2:111122223333:task/FargateCluster/c13b4cb40f1f4fe4a2971f76ae5a47ad",
                  "taskDefinitionArn": "arn:aws:ecs:eu-west-2:111122223333:task-definition/proj_01J5AYYKX1WZX51F8GBTH269XB:3",
                  "version": 4,
                  "containers": [
                    {
                      "name": "runtime",
                      "image": "111122223333.dkr.ecr.eu-west-2.amazonaws.com/proj_01J5AYYKX1WZX51F8GBTH269XB:bld_latest"
                    }
                  ]
              }
            }"#, "ECS Task State Change")]
    // TODO: handle deserialization of this event, so it's not deserialized as the Unknown type.
    // #[case::service_action(
    //     r#"{
    //               "version": "0",
    //               "id": "af3c496d-f4a8-65d1-70f4-a69d52e9b584",
    //               "detail-type": "ECS Service Action",
    //               "source": "aws.ecs",
    //               "account": "111122223333",
    //               "time": "2019-11-19T19:27:22Z",
    //               "region": "us-west-2",
    //               "resources": [
    //                   "arn:aws:ecs:us-west-2:111122223333:service/default/servicetest"
    //               ],
    //               "detail": {
    //                   "eventType": "INFO",
    //                   "eventName": "SERVICE_STEADY_STATE",
    //                   "clusterArn": "arn:aws:ecs:us-west-2:111122223333:cluster/default",
    //                   "createdAt": "2019-11-19T19:27:22.695Z"
    //               }
    //             }"#,
    //     "ECS Service Action"
    // )]
    #[tokio::test]
    async fn set_and_get_ecs_event_records(
        #[future] database: DbInstance,
        #[case] event: &'static str,
        #[case] event_type: &'static str,
    ) {
        let app: DbInstance = database.await;

        let raw_event: serde_json::Value = serde_json::from_str(event).unwrap();

        app.persist_ecs_event(&raw_event).await.unwrap();

        let records = app.get_events().await.unwrap();

        assert_eq!(records.len(), 1);

        assert_eq!(records[0].event_type.as_ref().unwrap(), event_type);

        // We should be able to deserialize the event as an EcsEvent.
        let ecs_event: EcsEvent = serde_json::from_value(records[0].raw_event.0.clone()).unwrap();

        assert_eq!(ecs_event.detail_type(), *event_type);
    }

    #[rstest]
    #[tokio::test]
    async fn team_invites(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        let other_user = app.create_user(AccountTier::Basic).await.unwrap();

        let team_id = &app.user.id;
        let email = EmailAddress::from_str("hisshiss@snake.co.uk").unwrap();
        let inv_id = app.db.create_team_invite(team_id, &email).await.unwrap();
        app.db
            .create_team_invite(team_id, &email)
            .await
            .unwrap_err();

        assert_eq!(app.db.get_team_invites(team_id).await.unwrap().len(), 1);
        assert_eq!(app.db.team_invite_count(team_id).await.unwrap(), 1);

        let inv = app.db.get_team_invite(&inv_id).await.unwrap().unwrap();
        // assert_eq!(inv.email_anon, "h*******@s*******.uk");
        assert_eq!(inv.email_anon, "hisshiss@snake.co.uk");
        assert_eq!(
            inv.email_hash,
            [
                243, 247, 109, 72, 1, 123, 139, 96, 208, 93, 128, 141, 92, 28, 23, 210, 49, 46, 78,
                206, 177, 4, 205, 60, 22, 65, 233, 211, 80, 112, 114, 52,
            ]
        );

        assert_eq!(app.db.list_team_members(team_id).await.unwrap().len(), 0);
        app.db
            .resolve_team_invite(&inv_id, team_id, &other_user.id)
            .await
            .unwrap();
        assert!(app.db.get_team_invite(&inv_id).await.unwrap().is_none());
        assert_eq!(app.db.get_team_invites(team_id).await.unwrap().len(), 0);
        assert_eq!(app.db.team_invite_count(team_id).await.unwrap(), 0);
        assert_eq!(app.db.list_team_members(team_id).await.unwrap().len(), 1);

        let inv_id = app.db.create_team_invite(team_id, &email).await.unwrap();
        app.db.delete_team_invite(&inv_id, team_id).await.unwrap();
        app.db
            .delete_team_invite(&inv_id, team_id)
            .await
            .unwrap_err();
    }
}
