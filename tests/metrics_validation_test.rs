#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::*;
use dbpulse::queries::{mysql, postgres};
use dbpulse::tls::TlsConfig;
use dbpulse::tls::cache::CertCache;
use time::OffsetDateTime;

// Filter by database even in a single-engine test. The global registry can
// contain samples from a concurrent test against the other engine.
fn check_samples(database: &str, table: &str) {
    let body = String::from_utf8(dbpulse::metrics::encode_metrics().unwrap()).unwrap();
    let sample = |name: &str, labels: &[&str]| {
        let prefix = format!("{name}{{");
        let db = format!(r#"database="{database}""#);
        body.lines()
            .find(|line| {
                line.starts_with(&prefix)
                    && line.contains(&db)
                    && labels.iter().all(|label| line.contains(label))
            })
            .unwrap_or_else(|| panic!("missing {name} for {database} {labels:?}"))
            .split_whitespace()
            .last()
            .unwrap()
            .parse::<f64>()
            .unwrap()
    };
    let table = format!(r#"table="{table}""#);
    assert!(sample("dbpulse_table_size_bytes", &[&table]) > 0.0);
    // PostgreSQL reltuples can be -1 before ANALYZE. MariaDB can estimate zero.
    assert!(sample("dbpulse_table_rows", &[&table]) >= -1.0);
    assert!(sample("dbpulse_database_size_bytes", &[]) > 0.0);
    assert!(sample("dbpulse_rows_affected_total", &[r#"operation="insert""#]) > 0.0);
    assert!(body.lines().any(
        |line| line.starts_with("dbpulse_connection_duration_seconds_count ")
            && !line.ends_with(" 0")
    ));

    for operation in [
        "connect",
        "ping",
        "session_setup",
        "server_info",
        "create_table",
        "insert",
        "select",
        "transaction_test",
        "begin",
        "rollback",
        "cleanup",
        "table_rows",
        "table_size",
        "database_size",
        "close",
    ] {
        let op = format!(r#"operation="{operation}""#);
        let successes = sample(
            "dbpulse_operation_attempts_total",
            &[&op, r#"status="success""#],
        );
        assert!(successes > 0.0, "{database} {operation}");
        assert!(sample("dbpulse_operation_duration_seconds_sum", &[&op]) > 0.0);
        assert!(
            (successes - sample("dbpulse_operation_duration_seconds_count", &[&op])).abs()
                < f64::EPSILON
        );
    }
}

#[tokio::test]
#[ignore = "requires running PostgreSQL and MariaDB containers"]
async fn test_postgres_and_mariadb_metric_parity() {
    let now = OffsetDateTime::now_utc().replace_minute(15).unwrap();
    let tls = TlsConfig::default();
    let cache = CertCache::new(std::time::Duration::from_mins(5));
    if !skip_if_no_postgres() {
        let table = test_table_name("metrics_postgres");
        postgres::test_rw_with_table(&parse_dsn(POSTGRES_DSN), now, 100, &tls, &cache, &table)
            .await
            .unwrap();
        check_samples("postgres", &table);
    }
    if !skip_if_no_mariadb() {
        let table = test_table_name("metrics_mariadb");
        mysql::test_rw_with_table(&parse_dsn(MARIADB_DSN), now, 100, &tls, &cache, &table)
            .await
            .unwrap();
        check_samples("mysql", &table);
    }
}
