use super::HealthCheckResult;
use crate::{
    metrics::CONNECTION_DURATION,
    timing::measure,
    tls::{
        TlsConfig, TlsMetadata,
        probe::{
            CHECK_DEADLINE, build_tls_connector, extract_expiry_from_tls_stream,
            server_name_from_host,
        },
    },
};
use anyhow::{Context, Result, ensure};
use dsn::DSN;
use redis::{
    ErrorKind, ProtocolVersion, RedisConnectionInfo, RedisError, aio::MultiplexedConnection,
};
use std::{fmt, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::{Instant, timeout},
};
use uuid::Uuid;

const DATABASE: &str = "valkey";
const DEFAULT_PORT: u16 = 6379;
const PROBE_TTL_SECONDS: u8 = 60;
const CLEANUP_BUDGET: Duration = Duration::from_millis(250);

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

fn database_index(dsn: &DSN) -> Result<i64> {
    let index = dsn
        .database
        .as_deref()
        .unwrap_or("0")
        .parse::<i64>()
        .map_err(|_| anyhow::anyhow!("Valkey database index must be a nonnegative integer"))?;
    ensure!(
        index >= 0,
        "Valkey database index must be a nonnegative integer"
    );
    Ok(index)
}

pub(crate) fn validate(dsn: &DSN, tls: &TlsConfig) -> Result<()> {
    ensure!(
        dsn.protocol == "tcp" && dsn.host.as_deref().is_some_and(|host| !host.is_empty()),
        "Valkey requires one TCP endpoint"
    );
    ensure!(dsn.port != Some(0), "Valkey port must be nonzero");
    ensure!(
        dsn.username.is_none() || dsn.password.is_some(),
        "Valkey authentication requires a password when a username is supplied"
    );
    ensure!(
        tls.cert.is_some() == tls.key.is_some(),
        "Valkey TLS needs both a client certificate and key when using either"
    );
    database_index(dsn)?;
    Ok(())
}

/// Keep arbitrary server replies out of logs, including errors that echo keys.
#[derive(Debug)]
pub(crate) struct CommandError {
    operation: &'static str,
    pub(crate) kind: &'static str,
    read_only: bool,
}

impl CommandError {
    fn new(operation: &'static str, error: &RedisError) -> Self {
        let kind = if error.is_timeout() {
            "timeout"
        } else if error.kind() == ErrorKind::AuthenticationFailed
            || matches!(error.code(), Some("NOAUTH" | "WRONGPASS"))
        {
            "authentication"
        } else if error.is_io_error() {
            "connection"
        } else {
            "query"
        };
        Self {
            operation,
            kind,
            read_only: error.code() == Some("READONLY"),
        }
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Valkey {} failed ({})", self.operation, self.kind)
    }
}

impl std::error::Error for CommandError {}

async fn open_stream(dsn: &DSN, tls: &TlsConfig) -> Result<(Box<dyn Stream>, Option<TlsMetadata>)> {
    let host = dsn.host.as_deref().context("Valkey requires a TCP host")?;
    let stream = TcpStream::connect((host, dsn.port.unwrap_or(DEFAULT_PORT)))
        .await
        .context("Valkey TCP connection failed")?;
    stream
        .set_nodelay(true)
        .context("could not configure the Valkey TCP connection")?;
    if !tls.mode.is_enabled() {
        return Ok((Box::new(stream), None));
    }

    let connector = build_tls_connector(tls)
        .await
        .context("Valkey TLS configuration failed")?;
    let name = server_name_from_host(host).context("invalid Valkey TLS hostname")?;
    let stream = connector
        .connect(name, stream)
        .await
        .context("Valkey TLS connection failed")?;
    let mut metadata = extract_expiry_from_tls_stream(&stream)
        .ok()
        .flatten()
        .unwrap_or_default();
    let (_, session) = stream.get_ref();
    metadata.version = session.protocol_version().map(|version| match version {
        rustls::ProtocolVersion::TLSv1_2 => "TLSv1.2".into(),
        rustls::ProtocolVersion::TLSv1_3 => "TLSv1.3".into(),
        version => format!("{version:?}"),
    });
    metadata.cipher = session
        .negotiated_cipher_suite()
        .map(|suite| format!("{:?}", suite.suite()));
    Ok((Box::new(stream), Some(metadata)))
}

pub(crate) async fn test_rw(dsn: &DSN, tls: &TlsConfig) -> Result<HealthCheckResult> {
    let mut settings = RedisConnectionInfo::default()
        .set_protocol(ProtocolVersion::RESP2)
        .set_db(database_index(dsn)?)
        .set_skip_set_lib_name();
    if let Some(username) = &dsn.username {
        settings = settings.set_username(username);
    }
    if let Some(password) = &dsn.password {
        settings = settings.set_password(password);
    }
    let (mut connection, driver, tls_metadata) = measure(DATABASE, "connect", async {
        let (stream, metadata) = open_stream(dsn, tls).await?;
        let (connection, driver) = MultiplexedConnection::new(&settings, stream)
            .await
            .map_err(|error| CommandError::new("connection setup", &error))?;
        Ok::<_, anyhow::Error>((connection, driver, metadata))
    })
    .await?;

    let hold = CONNECTION_DURATION.start_timer();
    // Drive exactly one connection inside the check. Dropping the check also
    // drops the driver and socket, including when the outer deadline expires.
    let outcome = tokio::select! {
        biased;
        result = probe(&mut connection) => result,
        () = driver => Err(anyhow::anyhow!("Valkey connection closed during probe")),
    };
    hold.observe_duration();

    let read_only = match outcome {
        Ok(()) => false,
        Err(error)
            if error
                .downcast_ref::<CommandError>()
                .is_some_and(|err| err.read_only) =>
        {
            true
        }
        Err(error) => return Err(error),
    };
    Ok(HealthCheckResult {
        version: String::new(),
        db_host: None,
        uptime_seconds: None,
        tls_metadata,
        read_only,
        read_only_reason: read_only.then(|| "Valkey endpoint rejected writes as read-only".into()),
    })
}

async fn probe(connection: &mut MultiplexedConnection) -> Result<()> {
    measure(DATABASE, "ping", async {
        let reply: String = redis::cmd("PING")
            .query_async(connection)
            .await
            .map_err(|error| CommandError::new("PING", &error))?;
        ensure!(reply == "PONG", "unexpected Valkey PING response");
        Ok(())
    })
    .await?;

    let key = format!("dbpulse:{}", Uuid::new_v4());
    let value = Uuid::new_v4().to_string();
    measure(DATABASE, "set", async {
        let reply: Option<String> = redis::cmd("SET")
            .arg(&key)
            .arg(&value)
            .arg("NX")
            .arg("EX")
            .arg(PROBE_TTL_SECONDS)
            .query_async(connection)
            .await
            .map_err(|error| CommandError::new("SET", &error))?;
        ensure!(
            reply.as_deref() == Some("OK"),
            "Valkey probe key was not created"
        );
        Ok(())
    })
    .await?;

    let read = measure(DATABASE, "get", async {
        let reply: Option<Vec<u8>> = redis::cmd("GET")
            .arg(&key)
            .query_async(connection)
            .await
            .map_err(|error| CommandError::new("GET", &error))?;
        ensure!(
            reply.as_deref() == Some(value.as_bytes()),
            "Valkey probe value missing or mismatched"
        );
        Ok(())
    })
    .await;

    // An interrupted cleanup leaves only this pulse's short-lived key.
    let budget = CHECK_DEADLINE
        .try_with(|deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .saturating_sub(Duration::from_millis(25))
        })
        .unwrap_or(CLEANUP_BUDGET)
        .min(CLEANUP_BUDGET);
    let _ = measure(DATABASE, "cleanup", async {
        timeout(
            budget,
            redis::cmd("DEL").arg(&key).query_async::<u64>(connection),
        )
        .await?
        .map_err(|error| CommandError::new("DEL", &error))?;
        Ok::<_, anyhow::Error>(())
    })
    .await;
    read
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use testcontainers::{
        GenericImage, ImageExt,
        core::{IntoContainerPort, WaitFor},
        runners::AsyncRunner,
    };

    /// Exercise the production driver in a test process that exits normally
    /// so LLVM records coverage. The CLI tests kill their long-running child.
    #[tokio::test]
    #[ignore = "requires a Docker-compatible Testcontainers socket"]
    async fn valkey_driver_fixture() {
        let config = "/tmp/dbpulse-valkey.conf";
        let fixture = GenericImage::new("docker.io/valkey/valkey", "9.2.2")
            .with_exposed_port(6379.tcp())
            .with_wait_for(WaitFor::message_on_stdout("Ready to accept connections"))
            .with_copy_to(
                config,
                include_bytes!("../../tests/fixtures/valkey.conf").to_vec(),
            )
            .with_cmd(["valkey-server", config])
            .start()
            .await
            .expect("start coverage fixture");
        let port = fixture.get_host_port_ipv4(6379.tcp()).await.unwrap();
        let tls = TlsConfig::default();
        for (credentials, expected_error) in [
            ("probe:fixture-secret", None),
            ("probe:wrong-password", Some("authentication")),
            ("no-write:fixture-secret", Some("query")),
            ("no-cleanup:fixture-secret", None),
        ] {
            let dsn =
                dsn::parse(&format!("valkey://{credentials}@tcp(127.0.0.1:{port})/0")).unwrap();
            validate(&dsn, &tls).unwrap();
            let result = timeout(Duration::from_secs(5), test_rw(&dsn, &tls))
                .await
                .expect("bounded driver probe");
            if let Some(kind) = expected_error {
                let error = result.expect_err("probe should fail");
                assert_eq!(crate::timing::driver_error_type(&error), Some(kind));
            } else {
                let health = result.expect("probe should succeed");
                assert!(!health.read_only);
            }
        }
    }
}
