#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{fetch_metrics, pick_free_port, wait_for_pulse_value};
use std::{process::Stdio, time::Duration};
use testcontainers::{
    GenericImage, ImageExt,
    core::{ExecCommand, IntoContainerPort, WaitFor},
    runners::AsyncRunner,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

const CONFIG: &str = "save \"\"\n
appendonly no\n
user default off\n
user probe on >fixture-secret ~dbpulse:* -@all +ping +set +get +del\n
user no-write on >fixture-secret ~dbpulse:* -@all +ping +get\n
user no-cleanup on >fixture-secret ~dbpulse:* -@all +ping +set +get\n
user inspect on >fixture-secret ~dbpulse:* -@all +keys +ttl\n";

fn monitor(dsn: &str, metrics_port: u16) -> Child {
    Command::new(env!("CARGO_BIN_EXE_dbpulse"))
        .args([
            "--listen",
            "127.0.0.1",
            "--port",
            &metrics_port.to_string(),
            "--interval",
            "1",
            "--detailed",
        ])
        .env("DBPULSE_DSN", dsn)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("start dbpulse")
}

async fn read_pulse(child: &mut Child) -> serde_json::Value {
    let mut output = BufReader::new(child.stdout.as_mut().expect("stdout")).lines();
    let line = timeout(Duration::from_secs(10), async {
        loop {
            let line = output.next_line().await.unwrap().expect("JSON pulse");
            if line.starts_with('{') {
                break line;
            }
        }
    })
    .await
    .expect("timely JSON pulse");

    assert!(!line.contains("fixture-secret"));
    assert!(!line.contains("dbpulse:"));
    serde_json::from_str(&line).expect("valid pulse JSON")
}

fn assert_operation(pulse: &serde_json::Value, operation: &str, status: &str) {
    assert!(
        pulse
            .get("operations")
            .and_then(serde_json::Value::as_array)
            .unwrap()
            .iter()
            .any(
                |sample| sample.get("operation").and_then(serde_json::Value::as_str)
                    == Some(operation)
                    && sample.get("status").and_then(serde_json::Value::as_str) == Some(status)
            ),
        "expected {operation}={status}, got {pulse}"
    );
}

#[tokio::test]
#[ignore = "requires a Docker-compatible Testcontainers socket"]
async fn valkey_authenticated_health_and_failures() {
    let config = "/tmp/dbpulse-valkey.conf";
    let container = GenericImage::new("docker.io/valkey/valkey", "9.2.2")
        .with_exposed_port(6379.tcp())
        .with_wait_for(WaitFor::message_on_stdout("Ready to accept connections"))
        .with_copy_to(config, CONFIG.as_bytes().to_vec())
        .with_cmd(["valkey-server", config])
        .start()
        .await
        .expect("start Valkey fixture");
    let port = container.get_host_port_ipv4(6379.tcp()).await.unwrap();
    let metrics_port = pick_free_port();
    let dsn = format!("valkey://probe:fixture-secret@tcp(127.0.0.1:{port})/0");
    let mut child = monitor(&dsn, metrics_port);
    let mut peer = monitor(&dsn, pick_free_port());
    let (started, concurrent) = tokio::join!(read_pulse(&mut child), read_pulse(&mut peer));
    for record in [started, concurrent] {
        for operation in ["connect", "ping", "set", "get", "cleanup"] {
            assert_operation(&record, operation, "success");
        }
    }
    peer.kill().await.unwrap();
    assert!(wait_for_pulse_value(metrics_port, 1, Duration::from_secs(5)).await);
    container.stop().await.unwrap();
    assert!(wait_for_pulse_value(metrics_port, 0, Duration::from_secs(12)).await);
    container.start().await.unwrap();
    assert!(wait_for_pulse_value(metrics_port, 1, Duration::from_secs(12)).await);
    child.kill().await.unwrap();

    for (credentials, operation, status, pulse, error_type) in [
        (
            "probe:wrong-password",
            "connect",
            "error",
            0,
            Some("authentication"),
        ),
        ("no-write:fixture-secret", "set", "error", 0, Some("query")),
        ("no-cleanup:fixture-secret", "cleanup", "error", 1, None),
    ] {
        let metrics_port = pick_free_port();
        let dsn = format!("valkey://{credentials}@tcp(127.0.0.1:{port})/0");
        let mut child = monitor(&dsn, metrics_port);
        let record = read_pulse(&mut child).await;
        assert_operation(&record, operation, status);
        assert!(wait_for_pulse_value(metrics_port, pulse, Duration::from_secs(5)).await);
        if let Some(error_type) = error_type {
            let metrics = fetch_metrics(metrics_port).await.unwrap();
            let series =
                format!("dbpulse_errors_total{{database=\"valkey\",error_type=\"{error_type}\"}} ");
            assert!(metrics.lines().any(|line| {
                line.strip_prefix(&series)
                    .and_then(|value| value.parse::<u64>().ok())
                    .is_some_and(|value| value > 0)
            }));
        }
        child.kill().await.unwrap();
    }
    let command = |operation: &str, arg: &str| {
        ExecCommand::new([
            "valkey-cli",
            "--raw",
            "--user",
            "inspect",
            "-a",
            "fixture-secret",
            operation,
            arg,
        ])
    };
    let mut keys = container.exec(command("KEYS", "dbpulse:*")).await.unwrap();
    let keys = String::from_utf8(keys.stdout_to_vec().await.unwrap()).unwrap();
    let keys = keys.lines().collect::<Vec<_>>();
    assert!(
        !keys.is_empty(),
        "cleanup rejection should leave a probe key"
    );
    for key in keys {
        let mut ttl = container.exec(command("TTL", key)).await.unwrap();
        let ttl = String::from_utf8(ttl.stdout_to_vec().await.unwrap()).unwrap();
        assert!((1..=60).contains(&ttl.trim().parse::<u8>().unwrap()));
    }
}

#[tokio::test]
#[ignore = "requires Testcontainers and scripts/gen-certs.sh"]
async fn valkey_verified_tls() {
    let cert_dir = std::env::var_os("DBPULSE_TEST_CERTS_DIR")
        .map_or_else(
            || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".certs"),
            std::path::PathBuf::from,
        )
        .join("postgres");
    let ca = cert_dir.join("ca.crt");
    let config = "/tmp/dbpulse-valkey-tls.conf";
    let container = GenericImage::new("docker.io/valkey/valkey", "9.2.2")
        .with_exposed_port(6379.tcp())
        .with_wait_for(WaitFor::message_on_stdout("Ready to accept connections"))
        .with_copy_to(config, format!(
            "{CONFIG}\nport 0\ntls-port 6379\ntls-auth-clients no\ntls-cert-file /tmp/valkey.crt\ntls-key-file /tmp/valkey.key\ntls-ca-cert-file /tmp/valkey-ca.crt\n"
        ).into_bytes())
        .with_copy_to("/tmp/valkey.crt", std::fs::read(cert_dir.join("server.crt")).unwrap())
        .with_copy_to("/tmp/valkey.key", std::fs::read(cert_dir.join("server.key")).unwrap())
        .with_copy_to("/tmp/valkey-ca.crt", std::fs::read(&ca).unwrap())
        .with_cmd(["valkey-server", config])
        .start().await.expect("start TLS Valkey fixture");
    let port = container.get_host_port_ipv4(6379.tcp()).await.unwrap();
    let metrics_port = pick_free_port();
    let prefix =
        format!("valkey://probe:fixture-secret@tcp(127.0.0.1:{port})/0?sslmode=verify-full");
    let mut child = monitor(
        &format!("{prefix}&sslrootcert={}", ca.display()),
        metrics_port,
    );
    let pulse = read_pulse(&mut child).await;
    assert_operation(&pulse, "connect", "success");
    assert_operation(&pulse, "get", "success");
    assert!(
        pulse
            .get("tls_version")
            .and_then(serde_json::Value::as_str)
            .is_some()
    );
    assert!(wait_for_pulse_value(metrics_port, 1, Duration::from_secs(5)).await);
    let metrics = fetch_metrics(metrics_port).await.unwrap();
    assert!(metrics.contains("dbpulse_tls_cert_expiry_days{database=\"valkey\"}"));
    child.kill().await.unwrap();

    let metrics_port = pick_free_port();
    let other_ca = cert_dir.join("../mariadb/ca.crt");
    let mut child = monitor(
        &format!("{prefix}&sslrootcert={}", other_ca.display()),
        metrics_port,
    );
    assert_operation(&read_pulse(&mut child).await, "connect", "error");
    let metrics = fetch_metrics(metrics_port).await.unwrap();
    assert!(metrics.contains(
        "dbpulse_tls_connection_errors_total{database=\"valkey\",error_type=\"handshake\"} 1"
    ));
}

#[tokio::test]
#[ignore = "requires a Docker-compatible Testcontainers socket"]
async fn valkey_read_only_replica() {
    let config = "/tmp/dbpulse-valkey.conf";
    let container = GenericImage::new("docker.io/valkey/valkey", "9.2.2")
        .with_exposed_port(6379.tcp())
        .with_wait_for(WaitFor::message_on_stdout("Ready to accept connections"))
        .with_copy_to(config, CONFIG.as_bytes().to_vec())
        .with_cmd(["valkey-server", config, "--replicaof", "127.0.0.1", "1"])
        .start()
        .await
        .expect("start a read-only Valkey replica");
    let port = container.get_host_port_ipv4(6379.tcp()).await.unwrap();
    let metrics_port = pick_free_port();
    let mut child = monitor(
        &format!("valkey://probe:fixture-secret@tcp(127.0.0.1:{port})/0"),
        metrics_port,
    );
    let pulse = read_pulse(&mut child).await;
    assert_operation(&pulse, "ping", "success");
    assert_operation(&pulse, "set", "error");
    assert_eq!(pulse.get("read_only"), Some(&serde_json::Value::Bool(true)));
    let metrics = fetch_metrics(metrics_port).await.unwrap();
    assert!(metrics.contains("dbpulse_database_readonly{database=\"valkey\"} 1"));
    assert_eq!(common::extract_pulse(&metrics), Some(0));
}
