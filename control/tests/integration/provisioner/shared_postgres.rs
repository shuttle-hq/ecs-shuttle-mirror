#[cfg(all(feature = "requires-docker", feature = "integration-tests"))]
mod requires_docker {
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};
    use shuttle_control::{config::SharedPgConfig, provisioner::SharedPostgresService};

    use crate::util::DbInstance;

    #[fixture]
    async fn database() -> DbInstance {
        DbInstance::builder()
            .db_name("postgres")
            .db_username("postgres")
            .build()
            .await
            .unwrap()
    }

    #[fixture]
    async fn db_and_shared_pg(
        #[future] database: DbInstance,
    ) -> (DbInstance, SharedPostgresService) {
        let database: DbInstance = database.await;

        let db_config = SharedPgConfig {
            // For the shared pg tests we want to connect to the root postgres, as it's what we connect
            // to to create roles and databases for our users.
            name: String::from("postgres"),
            host: database.config.host.clone(),
            port: database.config.port,
            user: database.config.user.clone(),
            password: database.config.password.clone(),
        };

        (
            database,
            SharedPostgresService::new(db_config).await.unwrap(),
        )
    }

    #[rstest]
    #[tokio::test]
    async fn shared_db_role_does_not_exist(
        #[future] db_and_shared_pg: (DbInstance, SharedPostgresService),
    ) {
        let (db, shared_pg) = db_and_shared_pg.await;

        let (role_name, db_name) = ("new_role".to_string(), "new_role".to_string());

        let (db_role,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT rolname FROM pg_roles WHERE rolname = $1",
        )
        .bind(&role_name)
        .fetch_one(db.pool())
        .await
        .unwrap_or_default();

        assert_eq!(db_role, None);

        shared_pg
            .request_db(db_name, role_name.clone())
            .await
            .unwrap();

        let (db_role,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT rolname FROM pg_roles WHERE rolname = $1",
        )
        .bind(&role_name)
        .fetch_one(db.pool())
        .await
        .unwrap();

        assert_eq!(db_role, Some(role_name));
    }

    #[rstest]
    #[tokio::test]
    async fn shared_db_role_does_exist(
        #[future] db_and_shared_pg: (DbInstance, SharedPostgresService),
    ) {
        let (db, shared_pg) = db_and_shared_pg.await;

        let (role_name, db_name) = ("role_exists".to_string(), "role_exists".to_string());

        sqlx::raw_sql(&format!(
            "CREATE ROLE \"{role_name}\" WITH LOGIN PASSWORD 'temp'"
        ))
        .execute(db.pool())
        .await
        .unwrap();

        let response = shared_pg
            .request_db(db_name, role_name.clone())
            .await
            .unwrap_err()
            .to_string();

        assert!(
            response.contains("role already exists"),
            r#"expected response to contain sub-string "role already exists", but got: {response:?}"#
        );
    }

    #[rstest]
    #[tokio::test]
    async fn injection_safe(#[future] db_and_shared_pg: (DbInstance, SharedPostgresService)) {
        let (_, shared_pg) = db_and_shared_pg.await;

        let response = shared_pg
            .request_db(
                "new\"; CREATE ROLE \"injected".to_string(),
                "new\"; CREATE ROLE \"injected".to_string(),
            )
            .await
            .unwrap_err()
            .to_string();

        assert!(
            response.contains("identifier contains invalid characters"),
            r#"expected response to contain sub-string \
            "identifier contains invalid characters", but got: {response:?}"#
        );
    }

    #[rstest]
    #[tokio::test]
    async fn shared_db_missing(#[future] db_and_shared_pg: (DbInstance, SharedPostgresService)) {
        let (db, shared_pg) = db_and_shared_pg.await;

        let (role_name, db_name) = ("db_missing".to_string(), "db_missing".to_string());

        let (dat_name,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT datname FROM pg_database WHERE datname = $1",
        )
        .bind(&db_name)
        .fetch_one(db.pool())
        .await
        .unwrap_or_default();

        assert_eq!(dat_name, None);

        shared_pg
            .request_db(db_name.clone(), role_name)
            .await
            .unwrap();

        let (dat_name,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT datname FROM pg_database WHERE datname = $1",
        )
        .bind(&db_name)
        .fetch_one(db.pool())
        .await
        .unwrap();

        assert_eq!(dat_name, Some(db_name));
    }

    #[rstest]
    #[tokio::test]
    async fn shared_db_already_exists(
        #[future] db_and_shared_pg: (DbInstance, SharedPostgresService),
    ) {
        let (db, shared_pg) = db_and_shared_pg.await;

        let (role_name, db_name) = ("db_exiSts".to_string(), "db_exiSts".to_string());

        sqlx::raw_sql(&format!("CREATE DATABASE \"{db_name}\""))
            .execute(db.pool())
            .await
            .unwrap();

        let (dat_name,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT datname FROM pg_database WHERE datname = $1",
        )
        .bind(&db_name)
        .fetch_one(db.pool())
        .await
        .unwrap();

        assert_eq!(dat_name, Some(db_name.clone()));

        let response = shared_pg
            .request_db(db_name.clone(), role_name)
            .await
            .unwrap_err()
            .to_string();

        assert!(
            response.contains("database already exists"),
            r#"expected response to contain sub-string "database already exists", but got: {response:?}"#
        );
    }

    #[rstest]
    #[tokio::test]
    async fn delete_db_as_non_owner(
        #[future] db_and_shared_pg: (DbInstance, SharedPostgresService),
    ) {
        let (db, shared_pg) = db_and_shared_pg.await;

        let (role_name, db_name) = (
            "delete_not_owner".to_string(),
            "delete_not_owner".to_string(),
        );

        shared_pg
            .request_db(db_name.clone(), role_name.clone())
            .await
            .unwrap();

        let (dat_name,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT datname FROM pg_database WHERE datname = $1",
        )
        .bind(&db_name)
        .fetch_one(db.pool())
        .await
        .unwrap();

        assert_eq!(dat_name.as_ref(), Some(&db_name));

        let (db_role,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT rolname FROM pg_roles WHERE rolname = $1",
        )
        .bind(&role_name)
        .fetch_one(db.pool())
        .await
        .unwrap();

        assert_eq!(db_role.as_ref(), Some(&role_name));

        let (db_reg_role,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT datdba::regrole::text FROM pg_database where datname = $1",
        )
        .bind(&db_name)
        .fetch_one(db.pool())
        .await
        .unwrap();

        // Verify the owner is the role_name.
        assert_eq!(db_reg_role.as_ref(), Some(&role_name));

        // Create a new role and assign it as the owner of the database.
        sqlx::raw_sql("CREATE ROLE \"different-user\" WITH LOGIN PASSWORD 'temp'")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::raw_sql(&format!(
            "ALTER DATABASE {db_name} OWNER TO \"different-user\""
        ))
        .execute(db.pool())
        .await
        .unwrap();

        // Call delete_db with the original role_name, which is no longer the owner.
        let response = shared_pg
            .delete_db(db_name, role_name)
            .await
            .unwrap_err()
            .to_string();

        assert!(
            response.contains("role is not the database owner"),
            r#"expected response to contain sub-string "role is not the database owner", but got: {response:?}"#
        );
    }

    #[rstest]
    #[tokio::test]
    async fn create_and_delete_shared_db(
        #[future] db_and_shared_pg: (DbInstance, SharedPostgresService),
    ) {
        let (db, shared_pg) = db_and_shared_pg.await;

        let (role_name, db_name) = (
            "user_FsBkwotz6r25".to_string(),
            "db_FsBkwotz6r25".to_string(),
        );

        let (db_role,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT rolname FROM pg_roles WHERE rolname = $1",
        )
        .bind(&role_name)
        .fetch_one(db.pool())
        .await
        .unwrap_or_default();

        assert_eq!(db_role, None);

        shared_pg
            .request_db(db_name.clone(), role_name.clone())
            .await
            .unwrap();

        let (dat_name,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT datname FROM pg_database WHERE datname = $1",
        )
        .bind(&db_name)
        .fetch_one(db.pool())
        .await
        .unwrap();

        assert_eq!(dat_name.as_ref(), Some(&db_name));

        let (db_role,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT rolname FROM pg_roles WHERE rolname = $1",
        )
        .bind(&role_name)
        .fetch_one(db.pool())
        .await
        .unwrap();

        assert_eq!(db_role.as_ref(), Some(&role_name));

        shared_pg
            .delete_db(db_name.clone(), role_name.clone())
            .await
            .unwrap();

        let (dat_name,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT datname FROM pg_database WHERE datname = $1",
        )
        .bind(&db_name)
        .fetch_one(db.pool())
        .await
        .unwrap_or_default();

        assert_eq!(dat_name, None);

        let (db_role,) = sqlx::query_as::<_, (Option<String>,)>(
            "SELECT rolname FROM pg_roles WHERE rolname = $1",
        )
        .bind(&role_name)
        .fetch_one(db.pool())
        .await
        .unwrap_or_default();

        assert_eq!(db_role, None);
    }
}
