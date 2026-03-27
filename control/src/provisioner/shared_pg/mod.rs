use std::{ops::Deref, time::Duration};

use shuttle_common::DatabaseInfo;
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    ConnectOptions, Executor, PgPool,
};

use crate::{config::SharedPgConfig, provisioner::util::generate_random_string};

mod error;
mod util;

pub use self::{error::Error, util::PgIdentifier};

/// A service used to provision and manage users databases in a multi-tenant AWS RDS instance.
#[derive(Clone)]
pub struct SharedPostgresService {
    /// Connection pool used to connect to a shared postgres instance.
    pool: PgPool,
    /// The shared RDS DNS address.
    rds_host: String,
    /// The shared RDS port.
    rds_port: u16,
    /// The admin user we connect to the shared DB with.
    postgres_user: String,
    /// The admin user password.
    postgres_password: String,
    /// The connection string without a database suffix and password.
    conn_str_root: String,
}

// TODO: how can we support multiple instances?
impl SharedPostgresService {
    pub async fn new(db_config: SharedPgConfig) -> Result<Self, Error> {
        let conn_opts = PgConnectOptions::new()
            .host(&db_config.host)
            .port(db_config.port)
            .username(&db_config.user)
            .password(&db_config.password)
            .database(&db_config.name);

        let pool = PgPoolOptions::new()
            .min_connections(4)
            .max_connections(12)
            .acquire_timeout(Duration::from_secs(60))
            .connect_lazy_with(conn_opts);

        let conn_str_root = format!(
            "postgres://{}@{}:{}",
            db_config.user, db_config.host, db_config.port,
        );

        Ok(Self {
            rds_host: db_config.host,
            rds_port: db_config.port,
            pool,
            postgres_user: db_config.user,
            conn_str_root,
            postgres_password: db_config.password,
        })
    }

    pub async fn request_db(
        &self,
        db_name: String,
        role_name: String,
    ) -> Result<DatabaseInfo, Error> {
        let db_name = PgIdentifier::parse(db_name)?;
        let role_name = PgIdentifier::parse(role_name)?;

        let password = self.create_role(role_name.as_ref()).await?;
        self.create_db(db_name.as_ref(), role_name.as_ref()).await?;

        Ok(DatabaseInfo::new(
            "postgres".to_string(),
            role_name.as_ref().to_string(),
            password,
            db_name.as_ref().to_string(),
            self.rds_port.to_string(),
            self.rds_host.clone(),
            None,
        ))
    }

    /// Create a new postgres role and password, which will be needed for the caller to connect
    /// to the shared DB. This will error if the role already exists.
    async fn create_role(&self, role_name: &str) -> Result<String, Error> {
        let password = generate_random_string(32);

        // First, verify that the role doesn't already exist.
        if self.role_exists(role_name).await? {
            return Err(Error::CreateRole("role already exists".to_string()));
        }

        tracing::info!(
            shuttle.resource.role_name = role_name,
            "creating new postgres role"
        );

        // Binding does not work for identifiers
        // https://stackoverflow.com/questions/63723236/sql-statement-to-create-role-fails-on-postgres-12-using-dapper
        let create_role_query =
            format!("CREATE ROLE \"{role_name}\" WITH LOGIN PASSWORD '{password}'");

        sqlx::query(&create_role_query)
            .execute(&self.pool)
            .await
            .map_err(|e| Error::CreateRole(e.to_string()))?;

        Ok(password)
    }

    /// Create a new shared postgres database, with some restrictions on access to the public
    /// schema, if the database does not already exist.
    async fn create_db(&self, db_name: &str, role_name: &str) -> Result<(), Error> {
        // First verify that the DB doesn't already exist.
        if self.db_exists(db_name).await? {
            return Err(Error::CreateDb("database already exists".to_string()));
        };

        tracing::info!(
            shuttle.resource.db_name = db_name,
            shuttle.resource.role_name = role_name,
            "creating database"
        );
        // Binding does not work for identifiers
        // https://stackoverflow.com/questions/63723236/sql-statement-to-create-role-fails-on-postgres-12-using-dapper
        let create_db_query = format!("CREATE DATABASE \"{db_name}\"");
        sqlx::query(&create_db_query)
            .execute(&self.pool)
            .await
            .map_err(|e| Error::CreateDb(e.to_string()))?;

        // TODO: we should clean up the database if any of the following queries fails. The
        // function will error so nobody will get the connection info for this database, but
        // we could end up with a dangling database in rare cases.

        // Or if any of the following queries fails? We can add a test for it as well.
        let set_owner_query = format!("ALTER DATABASE \"{db_name}\" OWNER TO \"{role_name}\"");
        sqlx::query(&set_owner_query)
            .execute(&self.pool)
            .await
            .map_err(|e| Error::CreateDb(e.to_string()))?;

        // Make sure database can't see other databases or other users
        // For #557
        let options = self
            .pool
            .connect_options()
            .deref()
            .clone()
            .database(db_name);

        let mut conn = options.connect().await?;

        let stmts = vec![
            "REVOKE ALL ON pg_user FROM public;",
            "REVOKE ALL ON pg_roles FROM public;",
            "REVOKE ALL ON pg_database FROM public;",
        ];

        for stmt in stmts {
            conn.execute(stmt)
                .await
                .map_err(|e| Error::CreateDb(e.to_string()))?;
        }

        Ok(())
    }

    pub async fn dump_db(&self, db_name: String) -> Result<Vec<u8>, Error> {
        let db_name = PgIdentifier::parse(db_name)?;

        let size: i64 = sqlx::query_scalar("SELECT pg_database_size($1)")
            .bind(db_name.as_ref())
            .fetch_one(&self.pool)
            .await?;

        // 150 MiB = 150 * 1024 * 1024 bytes
        if size > 150 * 1024 * 1024 {
            return Err(Error::DbTooLarge(
                "Your database is too large to dump automatically. \
                Please contact Shuttle support for assistance."
                    .to_string(),
            ));
        }

        let output = tokio::process::Command::new("pg_dump")
            .env("PGPASSWORD", &self.postgres_password)
            .arg(format!("{}/{}", self.conn_str_root, db_name.as_ref()))
            .arg("--no-owner")
            .arg("--no-privileges")
            .output()
            .await
            .map_err(|e| Error::DumpDb(format!("failed to run pg_dump: {e}")))?;

        if output.status.success() {
            Ok(output.stdout)
        } else {
            tracing::error!(
                stderr = String::from_utf8_lossy(&output.stderr).to_string(),
                "pg_dump errored"
            );
            Err(Error::DumpDb("pg_dump errored".into()))
        }
    }

    /// Delete a shared Postgres database and role, if they exist and if the given role is the
    /// owner of the db, error if not.
    pub async fn delete_db(&self, db_name: String, role_name: String) -> Result<(), Error> {
        let db_name = PgIdentifier::parse(db_name)?;
        let role_name = PgIdentifier::parse(role_name)?;

        // TODO: update tests to cover these new potential errors.
        // First, verify that the role and database exists.
        if !self.role_exists(role_name.as_ref()).await? {
            return Err(Error::DeleteRole("role does not exist".to_string()));
        };

        if !self.db_exists(db_name.as_ref()).await? {
            return Err(Error::DeleteDb("database does not exist".to_string()));
        };

        sqlx::query(
            r#"
            SELECT pg_catalog.pg_get_userbyid(datdba) as database_owner
            FROM pg_catalog.pg_database
            WHERE datname = $1
            AND pg_catalog.pg_get_userbyid(datdba) = $2;
            "#,
        )
        .bind(db_name.as_ref())
        .bind(role_name.as_ref())
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| Error::DeleteDb(e.to_string()))?
        .ok_or_else(|| Error::DeleteDb("role is not the database owner".to_string()))?;

        // Identifiers cannot be used as query parameters.
        let change_owner_query = format!(
            "ALTER DATABASE \"{}\" OWNER TO \"{}\"",
            db_name.as_ref(),
            &self.postgres_user
        );

        // We first have to change the owner to the postgres admin, since it doesn't have
        // permission to delete databases it doesn't own.
        sqlx::query(&change_owner_query)
            .execute(&self.pool)
            .await
            .map_err(|e| Error::DeleteDb(e.to_string()))?;

        let drop_db_query = format!("DROP DATABASE \"{}\" WITH (FORCE)", db_name.as_ref());

        // Drop the database with force, which will try to terminate existing connections to the
        // database. This can fail if prepared transactions, active logical replication slots or
        // subscriptions are present in the database.
        sqlx::query(&drop_db_query)
            .execute(&self.pool)
            .await
            .map_err(|e| Error::DeleteDb(e.to_string()))?;

        tracing::info!(
            shuttle.resource.db_name = db_name.as_ref(),
            "dropped shared postgres database"
        );

        // Drop the role.
        let drop_role_query = format!("DROP ROLE \"{}\"", role_name.as_ref());
        sqlx::query(&drop_role_query)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| Error::DeleteRole(e.to_string()))?;

        tracing::info!(
            shuttle.resource.role_name = role_name.as_ref(),
            "dropped shared postgres role"
        );

        Ok(())
    }

    /// A utility for checking if the given role exists.
    async fn role_exists(&self, role_name: &str) -> Result<bool, sqlx::Error> {
        let role_exists = sqlx::query("SELECT 1 FROM pg_roles WHERE rolname = $1")
            .bind(role_name)
            .fetch_optional(&self.pool)
            .await?
            .is_some();

        Ok(role_exists)
    }

    /// A utility for checking if the given database exists.
    async fn db_exists(&self, db_name: &str) -> Result<bool, sqlx::Error> {
        let db_exists = sqlx::query("SELECT 1 FROM pg_database WHERE datname = $1")
            .bind(db_name)
            .fetch_optional(&self.pool)
            .await?
            .is_some();

        Ok(db_exists)
    }
}
