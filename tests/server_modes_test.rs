#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;

// The failover recipe changes the server settings between invocations.
fn expected_read_only() -> bool {
    match std::env::var("DBPULSE_FIXTURE_MODE").as_deref() {
        Ok("readonly") => true,
        Ok("writable") => false,
        _ => panic!("run through just test-failover"),
    }
}

#[tokio::test]
#[ignore = "requires disposable MariaDB failover fixture"]
async fn mariadb_server_mode() {
    let expected = expected_read_only();
    let table = test_table_name("server_mode");
    let health = test_mariadb_connection_with_table(MARIADB_DSN, &table)
        .await
        .unwrap();
    assert_eq!(health.read_only, expected);
    assert_eq!(health.read_only_reason.is_some(), expected);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL failover fixture"]
async fn postgres_server_mode_without_uptime_permission() {
    let expected = expected_read_only();
    let table = test_table_name("server_mode");
    let health = test_postgres_connection_with_table(
        "postgres://probe:secret@tcp(127.0.0.1:5432)/testdb",
        &table,
    )
    .await
    .unwrap();
    assert_eq!(health.read_only, expected);
    assert_eq!(health.read_only_reason.is_some(), expected);
    assert!(health.uptime_seconds.is_none());
    assert!(health.db_host.is_some());
}
