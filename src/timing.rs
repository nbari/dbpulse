//! Timings are scoped to one check, including the drop of a timed-out future.
use crate::metrics::{OPERATION_ATTEMPTS, OPERATION_DURATION, OPERATION_FAILURE_DURATION};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    time::Instant,
};

pub(crate) fn operations(database: &str) -> impl Iterator<Item = &'static str> {
    const SQL: &[&str] = &[
        "connect",
        "create_database",
        "ping",
        "session_setup",
        "server_info",
        "replication",
        "blocked_sessions",
        "create_table",
        "insert",
        "select",
        "transaction_test",
        "begin",
        "rollback",
        "cleanup",
        "table_rows",
        "count",
        "drop",
        "table_size",
        "database_size",
        "tls_info",
        "tls_probe",
        "close",
    ];
    const VALKEY: &[&str] = &["connect", "ping", "set", "get", "cleanup"];
    let operations = if database == "valkey" { VALKEY } else { SQL };
    operations
        .iter()
        .copied()
        .chain((database == "postgres").then_some("create_index"))
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Sample {
    operation: String,
    status: String,
    duration_ms: f64,
}

pub(crate) struct Check {
    pub samples: Option<RefCell<Vec<Sample>>>,
    pub previous_host: Option<String>,
    pub refresh_sizes: bool,
    pub sizes_invalidated: Cell<bool>,
}

tokio::task_local! {
    pub(crate) static CHECK: Check;
}

// Direct library calls collect all metrics. A running monitor may reuse recent
// size readings only while it continues to talk to the same backend.
pub(crate) fn sizes_due(host: Option<&str>) -> bool {
    CHECK
        .try_with(|check| check.refresh_sizes || check.previous_host.as_deref() != host)
        .unwrap_or(true)
}

pub(crate) fn invalidate_sizes() {
    let _ = CHECK.try_with(|check| check.sizes_invalidated.set(true));
}

pub(crate) fn sql_error_type(error: &anyhow::Error) -> Option<&'static str> {
    match error.downcast_ref::<sqlx::Error>()? {
        sqlx::Error::Database(db) => {
            if let Some(mysql) = db.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>() {
                match mysql.number() {
                    1044 | 1045 | 1698 => return Some("authentication"),
                    1205 | 1969 | 3024 => return Some("timeout"),
                    1213 => return Some("transaction"),
                    _ => {}
                }
            }
            match db.code().as_deref()? {
                "55P03" => Some("timeout"),
                "57014" if db.message().contains("timeout") => Some("timeout"),
                code if code.starts_with("28") => Some("authentication"),
                code if code.starts_with("08") => Some("connection"),
                code if code.starts_with("40") => Some("transaction"),
                _ => None,
            }
        }
        sqlx::Error::Io(err) if err.kind() == std::io::ErrorKind::TimedOut => Some("timeout"),
        sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_) => Some("connection"),
        sqlx::Error::PoolTimedOut => Some("timeout"),
        _ => None,
    }
}

pub(crate) fn driver_error_type(error: &anyhow::Error) -> Option<&'static str> {
    error
        .downcast_ref::<crate::queries::valkey::CommandError>()
        .map(|error| error.kind)
        .or_else(|| sql_error_type(error))
}

struct Attempt {
    database: &'static str,
    operation: &'static str,
    start: Instant,
    status: Option<&'static str>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let elapsed = self.start.elapsed().as_secs_f64();
        // Tokio cancels an unfinished operation by dropping its future. Only
        // classify that as a timeout inside the monitor's expired deadline.
        let status = match self.status {
            Some(status) => status,
            None if crate::tls::probe::CHECK_DEADLINE
                .try_with(|deadline| tokio::time::Instant::now() >= *deadline)
                .unwrap_or(false) =>
            {
                "timeout"
            }
            None => return,
        };
        let labels = [self.database, self.operation, status];
        if status == "success" {
            OPERATION_DURATION
                .with_label_values(&[self.database, self.operation])
                .observe(elapsed);
        } else {
            OPERATION_FAILURE_DURATION
                .with_label_values(&labels)
                .observe(elapsed);
        }
        OPERATION_ATTEMPTS.with_label_values(&labels).inc();
        let _ = CHECK.try_with(|check| {
            if let Some(samples) = &check.samples {
                samples.borrow_mut().push(Sample {
                    operation: self.operation.to_owned(),
                    status: status.to_owned(),
                    duration_ms: elapsed * 1000.0,
                });
            }
        });
    }
}

pub(crate) async fn measure<T, E: Into<anyhow::Error>>(
    database: &'static str,
    operation: &'static str,
    work: impl Future<Output = Result<T, E>>,
) -> anyhow::Result<T> {
    let mut attempt = Attempt {
        database,
        operation,
        start: Instant::now(),
        status: None,
    };
    let result = work.await.map_err(Into::into);
    attempt.status = Some(match &result {
        Ok(_) => "success",
        Err(error)
            if driver_error_type(error) == Some("timeout")
                || error.is::<tokio::time::error::Elapsed>() =>
        {
            "timeout"
        }
        Err(_) => "error",
    });
    result
}
