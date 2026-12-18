use std::{env, future::Future};

use sqlx::PgPool;
use uuid::Uuid;

pub async fn with_database<Test, Run>(test: Test)
where
    Test: FnOnce(String, String) -> Run + Send + 'static,
    Run: Future<Output = ()> + Send + 'static,
{
    let url = env::var("TEST_DATABASE_URL").expect("set TEST_DATABASE_URL to a dedicated database");
    let admin = PgPool::connect(&url)
        .await
        .unwrap_or_else(|_| panic!("failed to connect to TEST_DATABASE_URL"));
    let schema = format!("test_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .expect("create unique test schema");
    let result = tokio::spawn(test(url, schema.clone())).await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .expect("drop test schema");
    admin.close().await;
    if let Err(error) = result {
        if error.is_panic() {
            std::panic::resume_unwind(error.into_panic());
        }
        panic!("test task canceled");
    }
}
