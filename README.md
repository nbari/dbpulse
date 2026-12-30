[![Build Status](https://github.com/nbari/dbpulse/actions/workflows/build.yml/badge.svg)](https://github.com/nbari/dbpulse/actions/workflows/build.yml)
[![Coverage](https://codecov.io/gh/nbari/dbpulse/graph/badge.svg?token=I7X5VOMML6)](https://codecov.io/gh/nbari/dbpulse)
[![Crates.io](https://img.shields.io/crates/v/dbpulse.svg)](https://crates.io/crates/dbpulse)
[![License](https://img.shields.io/crates/l/dbpulse.svg)](https://github.com/nbari/dbpulse/blob/main/LICENSE)
[![GHCR](https://ghcr-badge.egpl.dev/nbari/dbpulse/latest_tag?trim=major&label=latest)](https://github.com/nbari/dbpulse/pkgs/container/dbpulse)

# dbpulse

**Can a new client connect, write a row and read it back right now?** dbpulse
checks PostgreSQL, MySQL, MariaDB and Valkey every 30 seconds by default. Every
check opens a fresh connection and verifies a write. SQL checks also test
transaction rollback.

A server can answer queries while rejecting writes. A driver upgrade can also
make connections slower while the database looks healthy. dbpulse measures
each step from the client and exports [Prometheus metrics](#metrics) and
[JSON logs](#json-logs).

[Quick start](#quick-start) · [How it works](#how-it-works) · [Query sequence](#query-sequence) · [Investigate latency](#investigate-latency) · [Grafana](grafana/README.md) · [Deployment](#deployment)

## Quick start

Download a [release binary](https://github.com/nbari/dbpulse/releases/latest)
for Linux (x86-64 or ARM64) or macOS (Apple Silicon). To build from source,
run `cargo install dbpulse --locked`. For SQL engines, use a dedicated monitoring
database and a user with [permission to manage the probe table](#database-permissions).
dbpulse writes to `dbpulse_rw` and periodically drops and recreates it.
For Valkey, see the [endpoint and ACL setup](#valkey).

Choose one endpoint and replace the example credentials.

```sh
# PostgreSQL
dbpulse --dsn "postgres://user:password@tcp(localhost:5432)/dbpulse"

# MySQL or MariaDB
dbpulse --dsn "mysql://user:password@tcp(localhost:3306)/dbpulse"
```

In a second terminal, check the latest result.

```sh
curl -fsS http://localhost:9300/metrics | grep '^dbpulse_pulse '
```

| Result | Meaning |
|---|---|
| `dbpulse_pulse 1` | The last read/write check passed. |
| `dbpulse_pulse 0` | The check failed, the backend is read-only, or the first check is still pending. |
| Scrape fails | Check the monitor process, listen address and network path. |

## How it works

![Each check opens a new connection, runs SELECT 1 and checks writability. A verified read-back and rollback produce pulse 1. A failed check or read-only server produces pulse 0.](.github/diagrams/pulse.svg)

1. **Connect.** Start a new session, including authentication and any configured
   TLS negotiation. The full connection path runs on every pulse.
2. **Measure a round trip.** Run `SELECT 1` on that session, configure session
   timeouts and read the server version, host, uptime and replication state.
   A read-only backend returns a failed write check without attempting a write.
3. **Verify writes.** Upsert a timestamp and UUID, then read them back. In a
   separate transaction, update a row, roll back and verify the change is gone.
   [Concurrent writers](#running-multiple-instances) can share the table.
4. **Report.** Collect optional metadata, close the session and emit the result.
   Prometheus scrapes read the recorded metrics without triggering a database check.

One deadline covers the check, including setup. It is the larger of five
seconds and `--interval`. The session requests a five-second statement timeout
and a two-second lock timeout. Each check uses the remaining interval for
sleep. An overrun gets a one-second pause before the next attempt.

The CLI samples table and database sizes every five minutes by default and
after recovery or a backend change. Failed size queries retire the affected
series until the next sample. The library keeps sampling on every writable
check. Row estimates refresh on writable checks.
PostgreSQL creates the cleanup index only when it is missing. See
the [query sequence](#query-sequence) for the SQL behind each timing and
[table cleanup](#table-cleanup) for the hourly DDL check.

### Valkey

Give dbpulse one TCP endpoint, such as a service address or an HAProxy VIP.
The operator routes that endpoint to the writable server. Use the DNS name
on the certificate for `sslmode=verify-full`.

```sh
export DBPULSE_DSN='valkey://monitor:password@tcp(cache.example.com:6379)/0?sslmode=verify-full'
dbpulse --detailed
```

Every pulse opens a fresh connection, authenticates if configured and times
`PING`. It creates a unique `dbpulse:*` key with `SET NX EX 60`, checks the
exact value with `GET`, then attempts `DEL`. A failed cleanup is timed and
recorded separately. Keys left behind expire within 60 seconds.

Omit the credentials for an anonymous fixture, such as
`valkey://tcp(127.0.0.1:6379)/0`. Grant the monitor
`+ping +set +get +del ~dbpulse:*` after clearing its other
commands and key patterns. For a database index other than 0, also allow
`SELECT`. Use a dedicated ACL user. Valkey probes skip SQL tables, transactions
and size metrics. For TLS, dbpulse reads certificate metadata from the
connection used for the check.

## Investigate latency

Compare `connect`, the time to establish a new session, with `ping`, the time
to run `SELECT 1` or Valkey `PING` on that same session. A change in one timing helps narrow
the investigation. Confirm the cause with a controlled comparison.

![If only connect rises, inspect client versions, DNS, TLS and authentication. If ping rises too, compare network and backend load. For slow writes, inspect locks, replication and storage.](.github/diagrams/latency.svg)

A [SQLx connection regression](https://github.com/transact-rs/sqlx/pull/4336#issuecomment-5503876280)
illustrates why fresh connections matter. In a separate local MariaDB 12
test, changing only Rustls from 0.23.46 to 0.23.49 moved the median TLS
connection time from **1.75 ms to 3.57 ms** across 18 samples per build.
These numbers describe one fixture. Compare your deployment with its own baseline.

- Import [dashboard.json](grafana/dashboard.json) and select a job and instance.
  Compare the client build and server address around the time of the change.
- Check failed attempts and sample counts alongside successful latency.
  An operation that times out drops out of the success histogram.
- Use `--detailed` to inspect an individual pulse. The [Grafana guide](grafana/README.md)
  explains the optional [regression alert](grafana/alerts.yml) and how to
  [compare releases](grafana/README.md#compare-releases) on test fixtures.

### TLS and certificate timing

The SQLx session reports the negotiated TLS version and cipher. A separate
short-lived connection inspects the certificate because SQLx does not expose
the peer certificate. This probe measures TCP setup and Rustls negotiation
separately and runs no SQL.

Only certificate metadata is cached, keyed by host and port. The default
TTL is one hour. Set `DBPULSE_TLS_CERT_CACHE_TTL=0` to probe on every TLS
check. Cache hits add no handshake samples. The probe has a three-second
budget and skips work with less than 250 ms left in the check.

The probe follows the DSN verification mode. `verify-ca` checks the certificate
chain, `verify-full` also checks the hostname, and `require` encrypts without
verifying the certificate. Probe failures increment
`dbpulse_tls_cert_probe_errors_total`. MySQL and MariaDB can also report
expiry through `Ssl_server_not_after`.

### JSON logs

Each completed check writes one JSON record to stdout. A writable check and
a read-only check might produce these lines.

```jsonl
{"runtime_ms":42,"time":"2026-12-30T09:08:52+00:00","version":"18.4","uptime_seconds":3600}
{"runtime_ms":8,"time":"2026-12-30T09:09:22+00:00","version":"18.4","read_only":true,"read_only_reason":"Transaction read-only mode enabled"}
```

With `--detailed`, the record includes an `operations` array. Each entry looks
like `{"operation":"connect","status":"success","duration_ms":5.42}`.
Retries produce separate entries. The transaction test includes begin and
rollback, so adding the durations can exceed the overall runtime. A timeout
during rollback can count against both operations. Use
`dbpulse_iterations_total` to count whole checks.

## Usage

```
dbpulse [OPTIONS] --dsn <DSN>
```

### Required option

| Option | Environment Variable | Description |
|--------|---------------------|-------------|
| `-d, --dsn <DSN>` | `DBPULSE_DSN` | Database connection string (see DSN Format below) |

### Optional settings

| Option | Environment Variable | Default | Description |
|--------|---------------------|---------|-------------|
| `-i, --interval <SECONDS>` | `DBPULSE_INTERVAL` | `30` | Seconds between health checks (minimum `1`) |
| `-p, --port <PORT>` | `DBPULSE_PORT` | `9300` | HTTP port for `/metrics` endpoint |
| `-l, --listen <IP>` | `DBPULSE_LISTEN` | `[::]` | IP address to bind to (supports IPv4 and IPv6) |
| `-r, --range <RANGE>` | `DBPULSE_RANGE` | `100` | Upper limit for random ID generation, minimum `1` |
| `--detailed` | `DBPULSE_DETAILED` | `false` | Include per-operation outcomes and elapsed milliseconds in JSON |
| `--jitter <SECONDS>` | `DBPULSE_JITTER` | `0` | Random delay before the first check, capped at one interval |
| `--size-interval <SECONDS>` | `DBPULSE_SIZE_INTERVAL` | `300` | Minimum time between table and database size queries, `0` for every check |
| N/A | `DBPULSE_TLS_CERT_CACHE_TTL` | `3600` | TLS certificate cache TTL in seconds (0 to disable caching) |

### DSN format

Use a connection string in the following form.

```
<driver>://<user>:<password>@tcp(<host>:<port>)/<database>[?param1=value1&param2=value2]
```

Use `postgres` or `postgresql` for PostgreSQL and `mysql` for MySQL or MariaDB.

PostgreSQL 14 or newer is supported. Automated
integration tests run against PostgreSQL 18.

#### Examples

```sh
# PostgreSQL
postgres://dbuser:secret@tcp(localhost:5432)/dbpulse

# MySQL/MariaDB
mysql://root:password@tcp(db.example.com:3306)/dbpulse

# With custom port
postgres://admin:pass@tcp(10.0.1.50:5433)/dbpulse

# Unix socket (PostgreSQL)
postgres://user:pass@unix(/var/run/postgresql)/dbpulse
```

#### TLS parameters

Set TLS options in the DSN query string.

| Parameter | Values | Description |
|-----------|--------|-------------|
| `sslmode` or `ssl-mode` | `disable`, `require`, `verify-ca`, `verify-full` | TLS mode (default: `disable`) |
| `sslrootcert`, `sslca` or `ssl-ca` | `/path/to/ca.crt` | CA certificate for server verification |
| `sslcert` or `ssl-cert` | `/path/to/client.crt` | Client certificate (mutual TLS) |
| `sslkey` or `ssl-key` | `/path/to/client.key` | Client private key (mutual TLS) |

- `disable` - No encryption (plaintext)
- `require` - Encrypted connection, no certificate verification
- `verify-ca` - Verify server certificate against CA
- `verify-full` - Verify certificate and hostname match

#### TLS examples

```sh
# PostgreSQL with TLS required
dbpulse --dsn "postgres://user:pass@tcp(db.example.com:5432)/dbpulse?sslmode=require"

# PostgreSQL with full certificate verification
dbpulse --dsn "postgres://user:pass@tcp(db.example.com:5432)/dbpulse?sslmode=verify-full&sslrootcert=/etc/ssl/certs/ca.crt"

# MySQL with CA verification
dbpulse --dsn "mysql://user:pass@tcp(db.example.com:3306)/dbpulse?sslmode=verify-ca&sslca=/etc/ssl/ca.crt"

# Mutual TLS (client certificates)
dbpulse --dsn "postgres://user:pass@tcp(db.example.com:5432)/dbpulse?sslmode=verify-full&sslrootcert=/etc/ssl/ca.crt&sslcert=/etc/ssl/client.crt&sslkey=/etc/ssl/client.key"
```

### Environment variables

All options also accept environment variables. For example, to spread
monitor starts over ten seconds and log operation timings, run

```sh
export DBPULSE_DSN="postgres://monitor:secret@tcp(db.example.com:5432)/dbpulse?sslmode=verify-full"
export DBPULSE_JITTER=10
export DBPULSE_DETAILED=true
dbpulse
```

The metrics listener starts immediately, even when the first check is delayed.

## Metrics

dbpulse exposes comprehensive Prometheus-compatible metrics on the `/metrics` endpoint.

### Core Health Metrics

| Metric | Type | Description |
|--------|------|-------------|
| `dbpulse_build_info` | Gauge | Client version, SQLx, redis-rs, Rustls, aws-lc-rs, Tokio and build target from the locked build |
| `dbpulse_pulse` | Gauge | Binary health status (1=healthy, 0=unhealthy) |
| `dbpulse_runtime` | Histogram | Total health check duration (seconds) |
| `dbpulse_runtime_last_milliseconds` | Gauge | Duration of the most recent check, in milliseconds |
| `dbpulse_iterations_total` | Counter | Total checks by status (success/error) |
| `dbpulse_last_success_timestamp_seconds` | Gauge | Unix timestamp of last successful check |
| `dbpulse_database_readonly` | Gauge | Read-only mode indicator (1=read-only, 0=read-write) |
| `dbpulse_database_host_info` | Gauge | Server address or hostname (labels: `database`, `host`). PostgreSQL reports the local address that accepted the connection, or `local` for Unix sockets. A floating IP can stay the same through a failover. |
| `dbpulse_database_version_info` | Gauge | Server version as a label (labels: `database`, `version`) |
| `dbpulse_database_uptime_seconds` | Gauge | Server uptime in seconds |

### Performance Metrics

| Metric | Type | Description |
|--------|------|-------------|
| `dbpulse_operation_duration_seconds` | Histogram | Successful attempts by database and operation |
| `dbpulse_operation_attempts_total` | Counter | Attempts by database, operation and status (`success`, `error`, `timeout`) |
| `dbpulse_operation_failure_duration_seconds` | Histogram | Elapsed time until error or timeout, including cancellation at the check deadline |
| `dbpulse_connection_duration_seconds` | Histogram | Time between successful connection and close |

### Database Operations

| Metric | Type | Description |
|--------|------|-------------|
| `dbpulse_rows_affected_total` | Counter | Total rows affected by operation type (insert, delete) |
| `dbpulse_table_size_bytes` | Gauge | Monitoring table size in bytes |
| `dbpulse_table_rows` | Gauge | Approximate row count in monitoring table |
| `dbpulse_database_size_bytes` | Gauge | Total database size in bytes |

### Replication & Blocking

| Metric | Type | Description |
|--------|------|-------------|
| `dbpulse_replication_lag_seconds` | Gauge | Replication lag in seconds for replica databases |
| `dbpulse_blocked_sessions` | Gauge | Number of sessions currently waiting on a lock |

### Error Tracking

| Metric | Type | Description |
|--------|------|-------------|
| `dbpulse_errors_total` | Counter | Total errors by type (authentication, timeout, connection, transaction, query) |
| `dbpulse_table_recreated_total` | Counter | Times the monitoring table vanished mid-check and was recreated |
| `dbpulse_table_maintenance_errors_total` | Counter | Failed cleanup, index creation, hourly count or drop by database and operation |
| `dbpulse_rw_row_contention_total` | Counter | Times the read/write row was overwritten by another writer |
| `dbpulse_panics_recovered_total` | Counter | Total panics recovered from |

### TLS/SSL Metrics

| Metric | Type | Description |
|--------|------|-------------|
| `dbpulse_tls_probe_tcp_connect_duration_seconds` | Histogram | Certificate probe TCP connect time including address resolution |
| `dbpulse_tls_handshake_duration_seconds` | Histogram | Rustls handshake on a certificate cache miss |
| `dbpulse_tls_connection_errors_total` | Counter | TLS-specific connection errors |
| `dbpulse_tls_info` | Gauge | TLS version and cipher suite (labels: `database`, `version`, `cipher`) |
| `dbpulse_tls_cert_expiry_days` | Gauge | Days until TLS certificate expiration (negative if expired) |
| `dbpulse_tls_cert_probe_errors_total` | Counter | Failed certificate probes by stage (labels: `database`, `error_type`) |

The pulse and alert counters exist from the first scrape. Most series carry
`database="postgres"` or `database="mysql"`. The pulse, total runtime,
connection hold time and panic count are process-wide. Current server gauges
disappear when the backend becomes unreachable. A missing replication lag
can mean a primary server or unavailable replication data.

### PromQL examples

```promql
# Database health
dbpulse_pulse

# Success rate
rate(dbpulse_iterations_total{status="success"}[5m]) /
  ignoring(status) sum without(status) (rate(dbpulse_iterations_total[5m])) * 100

# P99 latency
histogram_quantile(0.99, rate(dbpulse_runtime_bucket[1h]))

# Error rate by type
rate(dbpulse_errors_total[5m])

# Connection time
rate(dbpulse_operation_duration_seconds_sum{operation="connect"}[5m]) /
  rate(dbpulse_operation_duration_seconds_count{operation="connect"}[5m])

# TLS certificate expiry (days remaining)
dbpulse_tls_cert_expiry_days

# Server address or hostname (use in table/stat panel)
dbpulse_database_host_info

# Certificates expiring within 30 days
dbpulse_tls_cert_expiry_days < 30 and dbpulse_tls_cert_expiry_days >= 0
```

### Example alerts

```yaml
- alert: DatabaseDown
  expr: dbpulse_pulse == 0
  for: 2m
  labels:
    severity: critical

- alert: HighErrorRate
  expr: rate(dbpulse_errors_total[5m]) > 0.1
  for: 5m
  labels:
    severity: warning

- alert: NoRecentSuccess
  expr: time() - dbpulse_last_success_timestamp_seconds > 300
  for: 1m
  labels:
    severity: critical

- alert: TLSCertificateExpiringSoon
  expr: dbpulse_tls_cert_expiry_days < 30 and dbpulse_tls_cert_expiry_days >= 0
  for: 1h
  labels:
    severity: warning
  annotations:
    summary: "TLS certificate expires in {{ $value }} days"
    description: "Database {{ $labels.database }} TLS certificate will expire soon"

- alert: TLSCertificateExpired
  expr: dbpulse_tls_cert_expiry_days < 0
  for: 5m
  labels:
    severity: critical
  annotations:
    summary: "TLS certificate has expired"
    description: "Database {{ $labels.database }} TLS certificate expired {{ $value | abs }} days ago"
```

## Query sequence

Run with `--detailed` to match each operation to its duration and outcome.
Start with `connect` and `ping`. If only `connect` slows down, the extra time
was spent establishing the session, before dbpulse sent `SELECT 1`.

![dbpulse opens a fresh connection and runs SELECT 1, sets timeouts and checks server mode. Read-only servers skip writes. Writable servers run an upsert, read-back, rollback test and cleanup. Both paths finish with TLS checks and reporting.](.github/diagrams/queries.svg)

### What changes by engine

The diagram abbreviates the SQL for the default table, `dbpulse_rw`. Each
operation can cover several statements. The column headings link to the
complete queries.

| Operation | [PostgreSQL](src/queries/postgres.rs) | [MariaDB and MySQL](src/queries/mysql.rs) |
|---|---|---|
| `session_setup` | Set `statement_timeout` and `lock_timeout` | Try `max_execution_time`, then `max_statement_time` if needed. Set `innodb_lock_wait_timeout` |
| `server_info` | Read `current_setting('transaction_read_only')` and check for the cleanup index with `to_regclass` | Read `VERSION()` and `CAST(@@read_only AS CHAR)` |
| `replication` | Check `pg_is_in_recovery()`, WAL receive and replay positions, and replay time | Run `SHOW REPLICA STATUS`, falling back to `SHOW SLAVE STATUS` on a syntax error |
| `blocked_sessions` | Count active lock waits in `pg_stat_activity` | Count lock waits in `information_schema.processlist` |
| `insert` | `INSERT … ON CONFLICT (id) DO UPDATE` | `INSERT … ON DUPLICATE KEY UPDATE` |
| `table_rows` | Read `pg_class.reltuples` | Read `information_schema.TABLES.table_rows` with a `COUNT(*)` fallback |
| `table_size`, `database_size` | Call `pg_total_relation_size` and `pg_database_size` | Sum data and index lengths in `information_schema.TABLES` |
| `tls_info` | Read this session from `pg_stat_ssl` | Run `SHOW STATUS LIKE 'Ssl%'` |

If the database is missing, dbpulse attempts `CREATE DATABASE` and reconnects.
If another monitor drops the table mid-check, dbpulse retries the write and
rollback sequence once. The separate [certificate probe](#tls-and-certificate-timing)
runs no SQL.

## Database permissions

Set up a dedicated database and user. Replace the example password and restrict the MySQL account host to your monitor where possible.

### PostgreSQL

```sql
-- Create monitoring database
CREATE DATABASE dbpulse;

-- Create monitoring user
CREATE USER dbpulse WITH PASSWORD 'secret';

-- Grant database access
GRANT CONNECT ON DATABASE dbpulse TO dbpulse;

-- Grant schema access
\c dbpulse
GRANT USAGE ON SCHEMA public TO dbpulse;
GRANT CREATE ON SCHEMA public TO dbpulse;
```

### MySQL and MariaDB

```sql
-- Create monitoring database
CREATE DATABASE dbpulse;

-- Create monitoring user
CREATE USER 'dbpulse'@'%' IDENTIFIED BY 'secret';

-- Grant specific permissions (recommended)
GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, DROP ON dbpulse.* TO 'dbpulse'@'%';

-- Optional metadata permissions depend on the server and version.
-- GRANT REPLICATION CLIENT ON *.* TO 'dbpulse'@'%';  -- MySQL replication status
-- GRANT REPLICA MONITOR ON *.* TO 'dbpulse'@'%';    -- MariaDB 12 replication status
-- GRANT PROCESS ON *.* TO 'dbpulse'@'%';            -- Other sessions
```

The monitor always issues `CREATE TABLE IF NOT EXISTS`. Allow it to manage
its own table even if you pre-create it. On PostgreSQL, the role that owns the
table can create its index and perform periodic drops. Replication and blocked
session queries can require additional privileges. See the [MariaDB replication status reference](https://mariadb.com/docs/server/reference/sql-statements/administrative-sql-statements/show/show-replica-status) for version-specific grants.

## Monitoring table

dbpulse creates and manages a table named `dbpulse_rw` with this schema:

### PostgreSQL schema

```sql
CREATE TABLE IF NOT EXISTS dbpulse_rw (
    id INT NOT NULL PRIMARY KEY,
    t1 BIGINT NOT NULL,
    t2 TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    uuid UUID NOT NULL,
    CONSTRAINT dbpulse_rw_uuid_unique UNIQUE (uuid)
);
CREATE INDEX IF NOT EXISTS idx_dbpulse_rw_t2 ON dbpulse_rw(t2);
```

### MySQL and MariaDB schema

```sql
CREATE TABLE IF NOT EXISTS dbpulse_rw (
    id INT NOT NULL,
    t1 BIGINT NOT NULL,
    t2 TIMESTAMP(6) NOT NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
    uuid CHAR(36) CHARACTER SET ascii,
    PRIMARY KEY(id),
    UNIQUE KEY(uuid),
    INDEX idx_t2 (t2)
) ENGINE=InnoDB;
```

### Table cleanup

Every writable check removes up to 10,000 rows older than an hour. The upsert
refreshes `t2` so active rows remain eligible for read-back.

During minute zero of each hour, a random ID below five triggers an exact
count. If the table contains fewer than 100,000 rows, dbpulse drops it and
recreates it on the next writable check. This exercises DDL and can reveal
lock waits or Galera stalls. At the defaults, two checks per hour each have
a 5% chance of triggering the count. An interval that always misses minute
zero skips the drop entirely.

Failed index creation, cleanup, count and drop operations increment
`dbpulse_table_maintenance_errors_total`. These steps are best effort.
Exhausting the overall deadline still fails the pulse.

### Running multiple instances

All monitors on the same database share `dbpulse_rw`. Each chooses a random
row ID from zero up to, but excluding, `--range`. A larger range reduces
collisions. The ranges always overlap.

- If a different writer replaces the row before read-back, dbpulse counts
  `dbpulse_rw_row_contention_total`. Reading an older timestamp still fails
  the check.
- If another monitor drops the table during the read/write cycle, dbpulse
  recreates it and retries once. Watch `dbpulse_table_recreated_total` for
  these recoveries.

## Deployment

### Container image

Container images are automatically published to [GitHub Container Registry](https://github.com/nbari/dbpulse/pkgs/container/dbpulse) on each release.

Pull the image with Podman.
```sh
podman pull ghcr.io/nbari/dbpulse:latest
```

Use one of these examples with your database endpoint.
```sh
# PostgreSQL
podman run -d \
  --name dbpulse \
  -p 9300:9300 \
  -e DBPULSE_DSN="postgres://user:password@tcp(host.containers.internal:5432)/dbpulse" \
  ghcr.io/nbari/dbpulse:latest

# MySQL/MariaDB with TLS
docker run -d \
  --name dbpulse \
  -p 9300:9300 \
  -v /etc/ssl/certs:/etc/ssl/certs:ro \
  -e DBPULSE_DSN="mysql://user:pass@tcp(db.example.com:3306)/dbpulse?sslmode=verify-ca&sslca=/etc/ssl/certs/ca.crt" \
  -e DBPULSE_INTERVAL=60 \
  ghcr.io/nbari/dbpulse:latest
```

The image supports both Linux architectures.
- `linux/amd64` - x86_64 architecture
- `linux/arm64` - ARM64 architecture (AWS Graviton, Apple Silicon, Raspberry Pi)

### Systemd service

```ini
[Unit]
Description=Database Pulse Monitor
After=network.target

[Service]
Type=simple
User=dbpulse
Group=dbpulse
Environment="DBPULSE_DSN=postgres://monitor:secret@tcp(localhost:5432)/dbpulse?sslmode=verify-full&sslrootcert=/etc/ssl/certs/ca.crt"
Environment="DBPULSE_INTERVAL=30"
Environment="DBPULSE_PORT=9300"
ExecStart=/usr/local/bin/dbpulse
Restart=always
RestartSec=10

[Install]
WantedBy=multi-user.target
```

Save to `/etc/systemd/system/dbpulse.service`, then:
```sh
sudo systemctl daemon-reload
sudo systemctl enable dbpulse
sudo systemctl start dbpulse
sudo systemctl status dbpulse
```

## Development

### Testing

Run the full suite with Podman installed.
```bash
just test
```

Run individual suites with these commands.
```bash
just unit-test         # Unit tests only
just test-integration  # Integration tests (non-TLS)
just test-tls          # TLS integration tests
just test-valkey       # Valkey integration tests
just test-failover     # PostgreSQL and MariaDB stop/start tests
```

See the testing guides for more detail.
- [TLS_TESTING.md](TLS_TESTING.md) - TLS testing guide
- [scripts/README.md](scripts/README.md) - Script documentation

### Test Valkey

Run `just test-valkey` with Podman and OpenSSL installed. The recipe uses an
existing Podman socket or starts a temporary one. Set `DOCKER_HOST` to use
another local Docker-compatible socket. Testcontainers starts each Valkey
fixture on its own port and removes the container after the test. The recipe
generates its TLS files in a temporary directory.

### Edit the diagrams

Edit the [pulse](.github/diagrams/pulse.d2), [query sequence](.github/diagrams/queries.d2)
or [latency](.github/diagrams/latency.d2)
source and regenerate the SVGs with [D2](https://d2lang.com/).

```sh
d2 --layout elk --pad 22 .github/diagrams/pulse.d2 .github/diagrams/pulse.svg
d2 --pad 22 .github/diagrams/queries.d2 .github/diagrams/queries.svg
d2 --pad 22 .github/diagrams/latency.d2 .github/diagrams/latency.svg
```
