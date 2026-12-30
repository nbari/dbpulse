# DBPulse Grafana Dashboard

This directory contains the Grafana dashboard for monitoring DBPulse metrics.

## Installation

1. Open Grafana
2. Navigate to Dashboards > Import
3. Upload `dashboard.json` or paste its contents
4. Select your Prometheus datasource
5. Click Import

## Quick Start

The dashboard provides comprehensive monitoring of database health, performance, and operational metrics:

- **Health Status** - Real-time database availability
- **Performance Metrics** - Latency breakdown by operation
- **Error Tracking** - Detailed error classification
- **Connection Monitoring** - Active connections and lifecycle
- **Resource Usage** - Table size and row count tracking
- **TLS Security** - Handshake performance and error tracking

---

The **SQL Details** row contains server metadata, replication lag and table
metrics. For Valkey, use the main health and latency panels and look for
`connect`, `ping`, `set`, `get` and `cleanup` in the operation panels.

## Investigate a latency change

1. Compare **Fresh Connection vs Ping**. Every pulse opens a new
   connection and times `SELECT 1` on SQL or `PING` on Valkey. If only `connect` increases,
   check authentication, DNS, TLS and driver changes. If both rise, also
   check network latency, database load and blocked sessions.
2. Check **Client Build**. For SQL endpoints, expand **SQL Details** and check
   **Server Address**. The orange annotation marks
   a build series absent one minute earlier. It can also appear after a scrape
   gap. `dbpulse_build_info` includes `version`, `sqlx_version`, `tokio_version`,
   `redis_version`, `rustls_version`, `aws_lc_rs_version` and `target`. An unavailable or ambiguous dependency
   version appears as `unknown`. PostgreSQL sets the `host` label to the local
   address that accepted the connection, or `local` for Unix sockets. A floating
   IP can follow a new server while this label stays the same. MySQL and MariaDB
   report the hostname from `@@hostname`.
3. Compare **Latency Ratio** and **Added Latency**. Both compare a 15-minute
   mean to the preceding 24 hours, excluding the recent 15 minutes. A new
   deployment needs historical scrapes before a comparison appears.
4. Read P99 with **Successful Samples**. A 30-second interval yields roughly
   120 samples per hour. Rare maintenance operations and certificate probes
   have fewer observations. Use `--detailed` to trace a single check.
5. Inspect **Failed Attempts** even with a green pulse. A retry or an optional
   metadata query can fail while the write succeeds. For example, MariaDB
   may deny replication status to a user with table-only permissions.

### Optional Prometheus alert

Copy [alerts.yml](alerts.yml) beside your Prometheus configuration and add it
to the top-level `rule_files` list. Reload Prometheus after validating the rules.
The dashboard works independently of these rules.

```yaml
rule_files:
  - alerts.yml
```

`DBPulseConnectionLatencyRegression` fires after ten minutes above **both**
twice the historical mean and 10 ms of additional latency. It requires at
least 10 recent and 120 historical successful observations per series.
Adjust the minimum counts for slower schedules. On a low-latency network,
consider a 1 ms absolute threshold (`0.001` seconds) and a 1.5× ratio after
checking normal variation. For example, the 0.11.0 local comparison on
MariaDB 12 measured 1.75 ms and 3.57 ms median TLS connect times when changing
only Rustls from 0.23.46 to 0.23.49 (18 samples per build, same SQLx 0.9.1
and AWS-LC provider). This shift is visible in the benchmark but falls below
the default alert's absolute threshold. The alert uses means, while the
benchmark reports medians.

Run
`promtool test rules alerts.test.yml` from this directory to verify the examples.

### Compare releases

The **Connection latency report** workflow runs on lockfile pushes to sandbox,
develop or main and supports manual dispatch. It builds the latest reachable
stable tag and the candidate in release mode with the same compiler. With
the local TLS fixtures running on the standard ports, use
`python3 scripts/compare-latency.py path/to/previous target/release/dbpulse`.
It writes to the fixture databases, discards two warm-ups per run, alternates
the order across rounds and reports median fresh connection times with TLS
disabled and required. A timing change is informational.

For Valkey, use two binaries that both support the Valkey probe. Set
`DBPULSE_VALKEY_BENCH_DSN` for plaintext and/or `DBPULSE_VALKEY_BENCH_TLS_DSN`
for `sslmode=verify-full`, then run
`python3 scripts/compare-latency.py BASELINE CANDIDATE --valkey`. Both builds
use the same endpoint and settings. Use a dedicated test endpoint and ACL.

## Complete Metrics Reference

### Core Health Metrics

#### `dbpulse_pulse` (Gauge)
**Description:** Binary health indicator
- `1` = Database is healthy (read/write operations successful)
- `0` = Database is unhealthy (errors detected)

**Use Case:** Primary health signal for alerts

**Query Examples:**
```promql
# Current health status
dbpulse_pulse

# Uptime percentage over last 24h
avg_over_time(dbpulse_pulse[24h]) * 100
```

#### `dbpulse_runtime` (Histogram)
**Description:** Total duration of complete health check cycle (in seconds)

**Buckets:** Latency buckets from 100 µs to 30 s plus +Inf

**Query Examples:**
```promql
# Average latency
rate(dbpulse_runtime_sum[5m]) / rate(dbpulse_runtime_count[5m])

# P99 latency
histogram_quantile(0.99, rate(dbpulse_runtime_bucket[1h]))

# P95 latency
histogram_quantile(0.95, rate(dbpulse_runtime_bucket[1h]))

# P50 latency (median)
histogram_quantile(0.50, rate(dbpulse_runtime_bucket[1h]))
```

#### `dbpulse_database_version_info` (Gauge)
**Description:** Exposes the reported database version as a label (`version`) with a constant value of `1`.

**Use Case:** Surface the current DB engine version in Stat panels or annotations.

**Query Examples:**
```promql
# Show the latest version string (Grafana Stat panel title can use {{version}})
dbpulse_database_version_info{database="postgres"}
```

#### `dbpulse_database_uptime_seconds` (Gauge)
**Description:** How long (in seconds) the database has been up (`pg_postmaster_start_time` or `SHOW GLOBAL STATUS LIKE 'Uptime'`).

**Query Examples:**
```promql
# Current uptime in hours
dbpulse_database_uptime_seconds{database="mysql"} / 3600

# Alert if DB restarted in last 10 minutes
dbpulse_database_uptime_seconds < 600
```

---

### Error Classification Metrics

#### `dbpulse_errors_total` (Counter)
**Labels:** `database` (postgres/mysql), `error_type`

**Error Types:**
- `authentication` - Invalid credentials or authentication failures
- `timeout` - Query timeouts
- `connection` - Connection establishment failures
- `transaction` - Transaction rollback or consistency errors
- `query` - SQL execution errors

**Query Examples:**
```promql
# Total error rate by type
rate(dbpulse_errors_total[5m])

# Authentication errors for PostgreSQL
rate(dbpulse_errors_total{database="postgres",error_type="authentication"}[5m])

# Error breakdown by type
sum by (error_type) (rate(dbpulse_errors_total[5m]))

# Connection error percentage
rate(dbpulse_errors_total{error_type="connection"}[5m]) /
  ignoring(status) sum without(status) (rate(dbpulse_iterations_total[5m])) * 100
```

---

### Operation Performance Metrics

#### `dbpulse_operation_duration_seconds` (Histogram)
**Labels:** `database` (postgres/mysql), `operation`

Successful operations include `connect`, `create_database`, `ping`,
`session_setup`, `server_info`, `replication`, `blocked_sessions`, `create_table`,
`create_index` (PostgreSQL), `insert`, `select`, `transaction_test`, `begin`,
`rollback`, `cleanup`, `table_rows`, `count`, `drop`, `table_size`, `database_size`,
`tls_info`, `tls_probe` and `close`. The transaction test includes begin and
rollback. Retries count separately.

`dbpulse_operation_attempts_total` adds a `status` label with `success`, `error`
or `timeout`. The histogram `dbpulse_operation_failure_duration_seconds` records
only errors and timeouts, including the active operation at deadline expiry.
Current database gauges disappear on failure. Read-only checks retain backend
metadata and retire write-side gauges.

**Query Examples:**
```promql
# Average duration by operation
rate(dbpulse_operation_duration_seconds_sum[5m]) /
  rate(dbpulse_operation_duration_seconds_count[5m])

# Slow INSERT operations (P99)
histogram_quantile(0.99,
  rate(dbpulse_operation_duration_seconds_bucket{operation="insert"}[1h]))

# Connection establishment time
rate(dbpulse_operation_duration_seconds_sum{operation="connect"}[5m]) /
  rate(dbpulse_operation_duration_seconds_count{operation="connect"}[5m])

# Cleanup operation duration (to detect slow DELETEs)
histogram_quantile(0.95,
  rate(dbpulse_operation_duration_seconds_bucket{operation="cleanup"}[1h]))
```

---

### Connection Lifecycle Metrics

#### `dbpulse_connection_duration_seconds` (Histogram)
**Description:** Total time connection is held open

**Query Examples:**
```promql
# Average connection hold time
rate(dbpulse_connection_duration_seconds_sum[5m]) /
  rate(dbpulse_connection_duration_seconds_count[5m])

# P99 connection duration
histogram_quantile(0.99, rate(dbpulse_connection_duration_seconds_bucket[1h]))
```

---

### Data Modification Tracking

#### `dbpulse_rows_affected_total` (Counter)
**Labels:** `database` (postgres/mysql), `operation` (insert/delete)

**Description:** Total rows affected by write operations

**Query Examples:**
```promql
# Insert rate
rate(dbpulse_rows_affected_total{operation="insert"}[5m])

# Delete rate (cleanup)
rate(dbpulse_rows_affected_total{operation="delete"}[5m])

# Rows deleted per cleanup cycle
increase(dbpulse_rows_affected_total{operation="delete"}[1h])
```

---

### Iteration and Success Tracking

#### `dbpulse_iterations_total` (Counter)
**Labels:** `database` (postgres/mysql), `status` (success/error)

**Description:** Total monitoring iterations

**Query Examples:**
```promql
# Success rate
rate(dbpulse_iterations_total{status="success"}[5m]) /
  ignoring(status) sum without(status) (rate(dbpulse_iterations_total[5m])) * 100

# Error rate
rate(dbpulse_iterations_total{status="error"}[5m])

# Total iterations
sum(rate(dbpulse_iterations_total[5m]))
```

#### `dbpulse_last_success_timestamp_seconds` (Gauge)
**Labels:** `database` (postgres/mysql)

**Description:** Unix timestamp of last successful health check

**Query Examples:**
```promql
# Time since last success (in minutes)
(time() - dbpulse_last_success_timestamp_seconds) / 60

# Alert if no success in 5 minutes
time() - dbpulse_last_success_timestamp_seconds > 300
```

---

### Table Size Monitoring

#### `dbpulse_table_size_bytes` (Gauge)
**Labels:** `database` (postgres/mysql), `table`

**Description:** Approximate table size in bytes

**Query Examples:**
```promql
# Current table size in MB
dbpulse_table_size_bytes / 1024 / 1024

# Table growth rate (bytes per second)
rate(dbpulse_table_size_bytes[1h])

# Alert if table growing too fast
rate(dbpulse_table_size_bytes[1h]) > 1000000  # 1MB/s
```

#### `dbpulse_table_rows` (Gauge)
**Labels:** `database` (postgres/mysql), `table`

**Description:** Approximate row count

**Query Examples:**
```promql
# Current row count
dbpulse_table_rows

# Row growth rate
rate(dbpulse_table_rows[1h])

# Alert if cleanup not working (unbounded growth)
rate(dbpulse_table_rows[1h]) > 1000
```

---

### Reliability Metrics

#### `dbpulse_panics_recovered_total` (Counter)
**Description:** Total panics recovered from in monitoring loop

**Query Examples:**
```promql
# Panic rate
rate(dbpulse_panics_recovered_total[5m])

# Total panics in last 24h
increase(dbpulse_panics_recovered_total[24h])
```

#### `dbpulse_database_readonly` (Gauge)
**Labels:** `database` (postgres/mysql)

**Description:** Database read-only status
- `1` = Database in read-only mode (recovery/replica)
- `0` = Database in read-write mode

**Query Examples:**
```promql
# Current read-only status
dbpulse_database_readonly

# Alert on failover/replica promotion
changes(dbpulse_database_readonly[5m]) > 0
```

---

### TLS/SSL Metrics

#### `dbpulse_tls_handshake_duration_seconds` (Histogram)
**Labels:** `database` (postgres/mysql)

Since 0.11.0 this measures the Rustls negotiation in the independent
certificate probe. `dbpulse_tls_probe_tcp_connect_duration_seconds` measures
its TCP setup including DNS. Cache hits contribute no samples. Allow more
than the certificate cache TTL (default 1h) for rate queries. Use the
`connect` operation for the complete SQLx connection on every check.
Avoid comparing handshake samples across the 0.11.0 upgrade.

**Query Examples:**
```promql
# Average TLS handshake time
rate(dbpulse_tls_handshake_duration_seconds_sum[6h]) /
  rate(dbpulse_tls_handshake_duration_seconds_count[6h])

# P99 TLS handshake
histogram_quantile(0.99,
  rate(dbpulse_tls_handshake_duration_seconds_bucket[24h]))
```

#### `dbpulse_tls_connection_errors_total` (Counter)
**Labels:** `database` (postgres/mysql), `error_type` (handshake)

**Description:** TLS-specific connection errors

**Query Examples:**
```promql
# TLS error rate
rate(dbpulse_tls_connection_errors_total[5m])

# TLS errors by database
sum by (database) (rate(dbpulse_tls_connection_errors_total[5m]))
```

#### `dbpulse_tls_info` (Gauge)
**Labels:** `database` (postgres/mysql), `version` (TLSv1.2/TLSv1.3), `cipher`

**Description:** TLS connection information (value always `1`)

**Query Examples:**
```promql
# Current TLS version
dbpulse_tls_info

# TLS version breakdown
sum by (version) (dbpulse_tls_info)
```

#### `dbpulse_tls_cert_expiry_days` (Gauge)
**Labels:** `database` (postgres/mysql)

**Description:** Days until TLS certificate expiration (negative if expired). Available with TLS on PostgreSQL and MySQL/MariaDB.

**Use Case:** Proactive certificate lifecycle management and expiration alerting

**Query Examples:**
```promql
# Current certificate expiry status
dbpulse_tls_cert_expiry_days

# Certificates expiring within 30 days
dbpulse_tls_cert_expiry_days < 30

# Certificates already expired
dbpulse_tls_cert_expiry_days < 0

# Days until next certificate renewal needed
min(dbpulse_tls_cert_expiry_days)
```

**Alert Thresholds:**
- **Critical (<7 days):** Renew immediately to prevent outage
- **Warning (<30 days):** Plan certificate renewal
- **Expired (<0 days):** Certificate has expired, connections may fail

**Note:** PostgreSQL's `pg_stat_ssl` doesn't expose certificate metadata. For PostgreSQL, monitor certificate files externally.

---

## Alert Rules

### Critical Alerts

#### Database Down
```yaml
- alert: DatabaseDown
  expr: dbpulse_pulse == 0
  for: 2m
  labels:
    severity: critical
  annotations:
    summary: "Database is down"
    description: "DBPulse reports database unhealthy for 2 minutes"
```

#### Database Check Stale
```yaml
- alert: DatabaseCheckStale
  expr: time() - dbpulse_last_success_timestamp_seconds > 300
  for: 1m
  labels:
    severity: critical
  annotations:
    summary: "No successful database check in 5 minutes"
    description: "Last success: {{ $value | humanizeDuration }}"
```

#### Connection Held Too Long
```yaml
- alert: ConnectionHeldTooLong
  expr: |
    histogram_quantile(0.95,
      rate(dbpulse_connection_duration_seconds_bucket[1h])) > 5
  for: 5m
  labels:
    severity: warning
  annotations:
    summary: "Database connections are being held for >5s"
    description: "Checks are taking far longer than usual to complete"
```

#### Monitoring Table Dropped Unexpectedly
```yaml
# dbpulse drops its own table hourly to exercise DDL, and recovers from a
# concurrent instance doing so. On a single-instance deployment a sustained
# rate here means something else is dropping the table.
- alert: MonitoringTableDroppedUnexpectedly
  expr: rate(dbpulse_table_recreated_total[1h]) > 0
  for: 2h
  labels:
    severity: warning
  annotations:
    summary: "dbpulse keeps having to recreate {{ $labels.database }}'s table"
    description: "Another process may be dropping dbpulse_rw"
```

### Warning Alerts

#### High Error Rate
```yaml
- alert: DatabaseErrorRateHigh
  expr: rate(dbpulse_errors_total[5m]) > 0.1
  for: 5m
  labels:
    severity: warning
  annotations:
    summary: "High database error rate"
    description: "Error rate: {{ $value | humanize }}/s"
```

#### Connection Errors
```yaml
- alert: DatabaseConnectionErrors
  expr: rate(dbpulse_errors_total{error_type="connection"}[5m]) > 0.05
  for: 5m
  labels:
    severity: critical
  annotations:
    summary: "Database connection errors detected"
    description: "{{ $labels.database }} connection error rate: {{ $value | humanize }}/s"
```

#### Slow Database Operations
```yaml
- alert: SlowDatabaseInserts
  expr: |
    histogram_quantile(0.95,
      rate(dbpulse_operation_duration_seconds_bucket{operation="insert"}[1h])
    ) > 1
  for: 10m
  labels:
    severity: warning
  annotations:
    summary: "Database inserts are slow"
    description: "P95 insert latency: {{ $value | humanizeDuration }}"
```

#### High Overall Latency
```yaml
- alert: DatabaseHighLatency
  expr: histogram_quantile(0.99, rate(dbpulse_runtime_bucket[1h])) > 1
  for: 5m
  labels:
    severity: warning
  annotations:
    summary: "Database health check latency is high"
    description: "P99 latency: {{ $value | humanizeDuration }}"
```

#### Table Growth Unbounded
```yaml
- alert: TableGrowthUnbounded
  expr: rate(dbpulse_table_rows[1h]) > 1000
  for: 30m
  labels:
    severity: warning
  annotations:
    summary: "dbpulse table growing rapidly"
    description: "Cleanup may be failing. Growth rate: {{ $value | humanize }} rows/s"
```

#### TLS Errors
```yaml
- alert: DBPulseTLSErrors
  expr: rate(dbpulse_tls_connection_errors_total[5m]) > 0
  for: 5m
  labels:
    severity: warning
  annotations:
    summary: "TLS connection errors detected"
    description: "{{ $labels.database }} TLS errors: {{ $value | humanize }}/s"
```

#### TLS Certificate Expiring Soon (Critical)
```yaml
- alert: TLSCertificateExpiringSoon
  expr: dbpulse_tls_cert_expiry_days < 7
  for: 1h
  labels:
    severity: critical
  annotations:
    summary: "TLS certificate expires in less than 7 days"
    description: "{{ $labels.database }} certificate expires in {{ $value }} days - RENEW IMMEDIATELY"
```

#### TLS Certificate Expiring (Warning)
```yaml
- alert: TLSCertificateExpiringWarning
  expr: dbpulse_tls_cert_expiry_days < 30
  for: 1h
  labels:
    severity: warning
  annotations:
    summary: "TLS certificate expires in less than 30 days"
    description: "{{ $labels.database }} certificate expires in {{ $value }} days - plan renewal"
```

#### TLS Certificate Expired
```yaml
- alert: TLSCertificateExpired
  expr: dbpulse_tls_cert_expiry_days < 0
  for: 5m
  labels:
    severity: critical
  annotations:
    summary: "TLS certificate has EXPIRED"
    description: "{{ $labels.database }} certificate expired {{ $value | humanize }} days ago"
```

#### Monitoring Loop Panics
```yaml
- alert: MonitoringLoopPanics
  expr: rate(dbpulse_panics_recovered_total[5m]) > 0
  for: 5m
  labels:
    severity: warning
  annotations:
    summary: "Monitoring loop experiencing panics"
    description: "Panic rate: {{ $value | humanize }}/s"
```

---

## Dashboard Customization

### Adding New Panels

1. Enter dashboard edit mode
2. Click "Add" > "Visualization"
3. Select metric from the list above
4. Choose visualization type:
   - **Gauge** - Single value (health status, current connections)
   - **Time Series** - Values over time (latency, error rates)
   - **Bar Chart** - Comparisons (error types, operations)
   - **Stat** - Single number with trends
   - **Table** - Multiple metrics together

### Useful Panel Combinations

#### Database Health Overview
```promql
# Create a stat panel with multiple queries
1. dbpulse_pulse (current health)
2. rate(dbpulse_iterations_total{status="success"}[5m]) / ignoring(status) sum without(status) (rate(dbpulse_iterations_total[5m])) * 100 (success rate)
3. histogram_quantile(0.99, rate(dbpulse_runtime_bucket[1h])) (P99 latency)
```

#### Error Breakdown
```promql
# Create a pie chart or bar gauge
sum by (error_type) (rate(dbpulse_errors_total[5m]))
```

#### Operation Performance Comparison
```promql
# Create a time series with multiple queries
rate(dbpulse_operation_duration_seconds_sum{operation="connect"}[5m]) /
  rate(dbpulse_operation_duration_seconds_count{operation="connect"}[5m])

rate(dbpulse_operation_duration_seconds_sum{operation="insert"}[5m]) /
  rate(dbpulse_operation_duration_seconds_count{operation="insert"}[5m])

rate(dbpulse_operation_duration_seconds_sum{operation="select"}[5m]) /
  rate(dbpulse_operation_duration_seconds_count{operation="select"}[5m])
```

---

## Troubleshooting

### No Data Showing
1. Verify DBPulse is running: `curl http://localhost:9300/metrics`
2. Check Prometheus is scraping: Check Prometheus targets page
3. Verify datasource in Grafana: Configuration > Data Sources
4. Check time range includes when DBPulse was running

### Missing Metrics
- **TLS Metrics:** Only available when DSN includes `sslmode` parameter (e.g., `?sslmode=require`)
- **Table Size Metrics:** Only recorded during periodic checks (minute 0 of each hour)
- **Panic Metrics:** Only incremented when panics actually occur

### Incorrect Values
- Verify Prometheus scrape interval matches expectations
- Check DBPulse `--interval` configuration (default 30s)
- Ensure rate() intervals are at least 2x scrape interval
- Check data retention in Prometheus

### High Memory Usage in Grafana
- Reduce dashboard refresh rate (default: 10s)
- Limit time range (default: 1h)
- Use recording rules in Prometheus for complex queries

---

## Best Practices

### Query Performance
- Use `rate()` for counters, not `increase()`
- Keep rate intervals at least 2x scrape interval
- Use recording rules for frequently used complex queries
- Limit cardinality by avoiding high-cardinality label combinations

### Dashboard Organization
- Group related panels together
- Use consistent time ranges across panels
- Add descriptions to complex panels
- Use panel links to related dashboards

### Alerting
- Set appropriate `for` durations to avoid flapping
- Use multiple severity levels (critical/warning)
- Include runbook links in annotations
- Test alerts in non-production first

---

## Recording Rules

For better performance, pre-calculate frequently used queries:

```yaml
groups:
  - name: dbpulse_rules
    interval: 30s
    rules:
      # Success rate
      - record: dbpulse:success_rate
        expr: |
          rate(dbpulse_iterations_total{status="success"}[5m]) /
          ignoring(status) sum without(status) (rate(dbpulse_iterations_total[5m])) * 100

      # Average latency
      - record: dbpulse:latency:avg
        expr: |
          rate(dbpulse_runtime_sum[5m]) /
          rate(dbpulse_runtime_count[5m])

      # P99 latency
      - record: dbpulse:latency:p99
        expr: histogram_quantile(0.99, rate(dbpulse_runtime_bucket[1h]))

      # Error rate by type
      - record: dbpulse:errors:rate
        expr: rate(dbpulse_errors_total[5m])
```

---

## Configuration

### Templating Variables
The dashboard supports the following variables:
- `datasource` - Prometheus datasource selection
- `database` - Filter by database type (postgres/mysql)
- `interval` - Query interval (auto, 1m, 5m, 10m, 30m, 1h)

### Default Settings
- **Time Range:** Last 1 hour
- **Refresh:** 10 seconds
- **Timezone:** Browser local time

### Recommended Settings
- **Production:** 30s refresh, 6h time range
- **Development:** 5s refresh, 1h time range
- **Troubleshooting:** 5s refresh, 15m time range

---

## Integration

### With Alertmanager
```yaml
# prometheus.yml
alerting:
  alertmanagers:
    - static_configs:
        - targets:
            - alertmanager:9093

rule_files:
  - /etc/prometheus/dbpulse_alerts.yml
```

### With Other Dashboards
Create dashboard links to:
- Application performance monitoring (APM)
- Infrastructure monitoring
- Log aggregation (Loki/ELK)
- Distributed tracing (Jaeger/Tempo)

---

## Support

For issues or questions:
- GitHub Issues: https://github.com/nbari/dbpulse/issues
- Documentation: https://github.com/nbari/dbpulse/blob/master/README.md
