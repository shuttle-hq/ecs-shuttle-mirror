#[cfg(all(feature = "requires-docker", feature = "integration-tests"))]
mod requires_docker {
    use crate::util::DbInstance;
    use itertools::Itertools;
    use rstest::{fixture, rstest};
    use testcontainers::testcontainers::core::ExecCommand;

    #[fixture]
    async fn database() -> DbInstance {
        DbInstance::new().await.unwrap()
    }

    #[rstest]
    #[tokio::test]
    async fn dump_db_schema(#[future] database: DbInstance) {
        let app: DbInstance = database.await;

        async fn psql(app: &DbInstance, q: &str) -> String {
            let b = app
                .container
                .exec(ExecCommand::new(["psql", "-U", "shuttle", "-c", q]))
                .await
                .unwrap()
                .stdout_to_vec()
                .await
                .unwrap();
            String::from_utf8(b).unwrap()
        }

        let tables = psql(
            &app,
            "select table_name from information_schema.tables where table_schema = 'public' order by table_name;",
        )
        .await;

        let tables = tables
            .lines()
            .map(|s| s.to_owned())
            .collect::<Vec<_>>()
            .into_iter()
            .skip(2)
            .rev()
            .skip(1)
            .rev()
            .collect::<Vec<_>>();

        let mut schema = String::new();
        for table in tables {
            let t_schema = format!("{}\n\n", psql(&app, &format!("\\d {table}")).await)
                .lines()
                .map(|l| l.trim_end_matches(" "))
                .join("\n");
            schema.push_str(&t_schema);
        }

        std::fs::write("../db-schema.txt", schema).unwrap();
    }
}
