import '.justfiles/release.just'

export RELEASE_BUMP_FILES := "CHANGELOG.md"

default: test
  @just --list

# Run all tests (unit, integration, TLS)
test: clippy fmt-check
  @cargo test --locked
  @bash scripts/test-release-develop.sh
  @echo "🧪 Running integration tests..."
  @just test-integration
  @echo "🧪 Running TLS tests..."
  @just test-tls
  @just test-valkey
  @echo "✅ All tests passed!"

# Run only unit tests
unit-test:
  @cargo test --lib --bins

# Run tests with coverage
coverage:
  @echo "📊 Running tests with coverage..."
  cargo llvm-cov --all-features --workspace

# Linting
clippy:
  @echo "🔍 Running clippy..."
  cargo clippy --locked --all-targets --all-features

# Formatting
fmt:
  @echo "🎨 Formatting code..."
  cargo fmt --all

# Check formatting without modifying files
fmt-check:
  cargo fmt --all -- --check

# Run benchmarks
bench:
  @echo "⚡ Running benchmarks..."
  cargo bench

# Build release version
build:
  @echo "🔨 Building release..."
  cargo build --release --locked

# Build with musl for static linking
build-musl:
  @echo "🔨 Building with musl..."
  cargo build --release --locked --target x86_64-unknown-linux-musl

# Update dependencies
update:
  @echo "⬆️  Updating dependencies..."
  cargo update

# Clean build artifacts
clean:
  @echo "🧹 Cleaning build artifacts..."
  cargo clean

# Get current version
version:
    @cargo metadata --no-deps --format-version 1 | jq -r '.packages[0].version'

# Release the tested develop commit and fast-forward main
release:
    @bash .github/scripts/release-develop.sh

_release-bump-metadata version:
    @bash .github/scripts/changelog.sh release {{quote(version)}}

# Full local check
ci: test
  @echo "✅ All CI checks passed!"

# Run Valkey integration tests in disposable containers
test-valkey:
  #!/usr/bin/env bash
  set -euo pipefail
  scratch=$(mktemp -d)
  podman_service_pid=
  cleanup() {
    if [[ -n "$podman_service_pid" ]]; then
      kill "$podman_service_pid" 2>/dev/null || true
      wait "$podman_service_pid" 2>/dev/null || true
    fi
    rm -rf -- "$scratch"
  }
  trap cleanup EXIT
  if [[ -z "${DOCKER_HOST:-}" ]]; then
    socket="${XDG_RUNTIME_DIR:-/run}/podman/podman.sock"
    if [[ ! -S "$socket" ]]; then
      socket="$scratch/podman.sock"
      podman system service --time 0 "unix://$socket" > "$scratch/podman.log" 2>&1 &
      podman_service_pid=$!
      for _ in {1..50}; do
        [[ -S "$socket" ]] && break
        kill -0 "$podman_service_pid" 2>/dev/null || break
        sleep 0.1
      done
      if [[ ! -S "$socket" ]]; then
        cat "$scratch/podman.log" >&2
        exit 1
      fi
    fi
    export DOCKER_HOST="unix://$socket"
  fi
  export DBPULSE_TEST_CERTS_DIR="$scratch/certs"
  bash scripts/gen-certs.sh > "$scratch/certs.log" 2>&1 || { cat "$scratch/certs.log" >&2; exit 1; }
  cargo test --locked --test valkey_test -- --ignored
  cargo test --locked --lib valkey_driver_fixture -- --ignored

# Run integration tests (non-TLS)
test-integration:
  #!/usr/bin/env bash
  set -e
  echo "🧪 Running integration tests..."

  # Clean up any existing containers first
  podman rm -f dbpulse-postgres dbpulse-mariadb dbpulse-postgres-tls dbpulse-mariadb-tls 2>/dev/null || true

  # Start databases
  podman run -d --name dbpulse-postgres \
    -e POSTGRES_USER=postgres -e POSTGRES_PASSWORD=secret -e POSTGRES_DB=testdb \
    -p 5432:5432 docker.io/library/postgres:18

  podman run -d --name dbpulse-mariadb \
    -e MARIADB_USER=dbpulse -e MARIADB_PASSWORD=secret \
    -e MARIADB_ROOT_PASSWORD=secret -e MARIADB_DATABASE=testdb \
    -p 3306:3306 docker.io/library/mariadb:12

  echo "⏳ Waiting for databases to be ready..."

  # Wait for PostgreSQL
  for i in {1..30}; do
    if podman exec dbpulse-postgres pg_isready -U postgres > /dev/null 2>&1; then
      echo "✓ PostgreSQL ready"
      break
    fi
    sleep 1
  done

  # Wait for MariaDB
  for i in {1..30}; do
    if podman exec dbpulse-mariadb mariadb -u dbpulse -psecret -D testdb -e "SELECT 1" > /dev/null 2>&1; then
      echo "✓ MariaDB ready"
      break
    fi
    sleep 1
  done

  # Run tests
  if ! cargo test --locked --test postgres_test -- --ignored --nocapture; then
    echo "❌ PostgreSQL integration tests failed"
    podman rm -f dbpulse-postgres dbpulse-mariadb > /dev/null 2>&1
    exit 1
  fi

  if ! cargo test --locked --test mariadb_test -- --ignored --nocapture; then
    echo "❌ MariaDB integration tests failed"
    podman rm -f dbpulse-postgres dbpulse-mariadb > /dev/null 2>&1
    exit 1
  fi

  if ! cargo test --locked --test metrics_validation_test -- --ignored; then
    podman rm -f dbpulse-postgres dbpulse-mariadb > /dev/null 2>&1
    exit 1
  fi

  # Cleanup
  podman rm -f dbpulse-postgres dbpulse-mariadb > /dev/null 2>&1
  echo "✅ Integration tests complete!"

# Run failover transition tests locally (podman-only)
test-failover:
  #!/usr/bin/env bash
  set -e
  echo "🧪 Running failover transition tests (podman)..."

  podman rm -f dbpulse-postgres dbpulse-mariadb 2>/dev/null || true

  podman run -d --name dbpulse-postgres \
    -e POSTGRES_USER=postgres \
    -e POSTGRES_PASSWORD=secret \
    -e POSTGRES_DB=testdb \
    -p 5432:5432 docker.io/library/postgres:18

  podman run -d --name dbpulse-mariadb \
    -e MARIADB_USER=dbpulse \
    -e MARIADB_PASSWORD=secret \
    -e MARIADB_ROOT_PASSWORD=secret \
    -e MARIADB_DATABASE=testdb \
    -p 3306:3306 docker.io/library/mariadb:12

  echo "⏳ Waiting for databases..."
  for i in {1..30}; do
    if podman exec dbpulse-postgres pg_isready -U postgres > /dev/null 2>&1; then
      echo "✓ PostgreSQL ready"
      break
    fi
    if [ "$i" -eq 30 ]; then
      echo "❌ PostgreSQL did not become ready"
      podman logs dbpulse-postgres
      podman rm -f dbpulse-postgres dbpulse-mariadb > /dev/null 2>&1
      exit 1
    fi
    sleep 1
  done

  for i in {1..30}; do
    if podman exec dbpulse-mariadb mariadb -u dbpulse -psecret -D testdb -e "SELECT 1" > /dev/null 2>&1; then
      echo "✓ MariaDB ready"
      break
    fi
    if [ "$i" -eq 30 ]; then
      echo "❌ MariaDB did not become ready"
      podman logs dbpulse-mariadb
      podman rm -f dbpulse-postgres dbpulse-mariadb > /dev/null 2>&1
      exit 1
    fi
    sleep 1
  done

  RUN_FAILOVER_TRANSITION_TESTS=1 cargo test --locked --test postgres_test test_postgres_pulse_transition_stop_start -- --ignored --nocapture --test-threads=1
  RUN_FAILOVER_TRANSITION_TESTS=1 cargo test --locked --test mariadb_test test_mariadb_pulse_transition_stop_start -- --ignored --nocapture --test-threads=1

  bash scripts/test-server-modes.sh podman
  podman rm -f dbpulse-postgres dbpulse-mariadb > /dev/null 2>&1
  echo "✅ Failover transition tests complete!"

# ===== TLS Testing =====

# Run all TLS integration tests (setup, test, cleanup)
test-tls:
  #!/usr/bin/env bash
  set -e

  echo "🔐 Setting up TLS testing environment..."

  # Every container this recipe can leave behind, matching-SAN and
  # mismatched-SAN alike, so each failure path cleans up all of them.
  TLS_CONTAINERS="dbpulse-postgres-tls dbpulse-mariadb-tls dbpulse-postgres-tls-mismatch dbpulse-mariadb-tls-mismatch"

  # Clean up any existing containers first
  podman rm -f dbpulse-postgres dbpulse-mariadb $TLS_CONTAINERS 2>/dev/null || true

  ./scripts/gen-certs.sh > /dev/null 2>&1
  chmod 644 .certs/mariadb/server.key .certs/mariadb/server-othername.key

  # Build PostgreSQL image with proper key permissions
  cat > Dockerfile.postgres-tls <<'EOF'
  FROM docker.io/library/postgres:18-alpine
  COPY .certs/postgres/server.crt /var/lib/postgresql/server.crt
  COPY .certs/postgres/server.key /var/lib/postgresql/server.key
  COPY .certs/postgres/server-othername.crt /var/lib/postgresql/server-othername.crt
  COPY .certs/postgres/server-othername.key /var/lib/postgresql/server-othername.key
  COPY .certs/postgres/ca.crt /var/lib/postgresql/ca.crt
  RUN chown postgres:postgres /var/lib/postgresql/server.* /var/lib/postgresql/server-othername.* /var/lib/postgresql/ca.crt && \
      chmod 600 /var/lib/postgresql/server.key /var/lib/postgresql/server-othername.key && \
      chmod 644 /var/lib/postgresql/server.crt /var/lib/postgresql/server-othername.crt /var/lib/postgresql/ca.crt
  EOF

  echo "🚀 Starting TLS-enabled databases..."
  podman build -t postgres-tls:test -f Dockerfile.postgres-tls . > /dev/null 2>&1

  podman run -d --name dbpulse-postgres-tls \
    -e POSTGRES_USER=postgres \
    -e POSTGRES_PASSWORD=secret \
    -e POSTGRES_DB=testdb \
    -p 5432:5432 \
    postgres-tls:test \
    -c ssl=on \
    -c ssl_cert_file=/var/lib/postgresql/server.crt \
    -c ssl_key_file=/var/lib/postgresql/server.key \
    -c ssl_ca_file=/var/lib/postgresql/ca.crt \
    -c ssl_min_protocol_version=TLSv1.2

  podman run -d --name dbpulse-mariadb-tls \
    -e MARIADB_USER=dbpulse \
    -e MARIADB_PASSWORD=secret \
    -e MARIADB_ROOT_PASSWORD=secret \
    -e MARIADB_DATABASE=testdb \
    -p 3306:3306 \
    -v $(pwd)/.certs/mariadb/server.crt:/etc/mysql/ssl/server.crt:ro,z \
    -v $(pwd)/.certs/mariadb/server.key:/etc/mysql/ssl/server.key:ro,z \
    -v $(pwd)/.certs/mariadb/ca.crt:/etc/mysql/ssl/ca.crt:ro,z \
    docker.io/library/mariadb:12 \
    --ssl-cert=/etc/mysql/ssl/server.crt \
    --ssl-key=/etc/mysql/ssl/server.key \
    --ssl-ca=/etc/mysql/ssl/ca.crt \
    --require-secure-transport=OFF \
    --tls-version=TLSv1.2,TLSv1.3

  # Same servers, but presenting a CA-signed certificate whose SAN does not
  # cover "localhost". Only the hostname check fails, which is the single
  # difference between verify-ca and verify-full.
  podman run -d --name dbpulse-postgres-tls-mismatch \
    -e POSTGRES_USER=postgres \
    -e POSTGRES_PASSWORD=secret \
    -e POSTGRES_DB=testdb \
    -p 5433:5432 \
    postgres-tls:test \
    -c ssl=on \
    -c ssl_cert_file=/var/lib/postgresql/server-othername.crt \
    -c ssl_key_file=/var/lib/postgresql/server-othername.key \
    -c ssl_ca_file=/var/lib/postgresql/ca.crt \
    -c ssl_min_protocol_version=TLSv1.2

  podman run -d --name dbpulse-mariadb-tls-mismatch \
    -e MARIADB_USER=dbpulse \
    -e MARIADB_PASSWORD=secret \
    -e MARIADB_ROOT_PASSWORD=secret \
    -e MARIADB_DATABASE=testdb \
    -p 3307:3306 \
    -v $(pwd)/.certs/mariadb/server-othername.crt:/etc/mysql/ssl/server.crt:ro,z \
    -v $(pwd)/.certs/mariadb/server-othername.key:/etc/mysql/ssl/server.key:ro,z \
    -v $(pwd)/.certs/mariadb/ca.crt:/etc/mysql/ssl/ca.crt:ro,z \
    docker.io/library/mariadb:12 \
    --ssl-cert=/etc/mysql/ssl/server.crt \
    --ssl-key=/etc/mysql/ssl/server.key \
    --ssl-ca=/etc/mysql/ssl/ca.crt \
    --require-secure-transport=OFF \
    --tls-version=TLSv1.2,TLSv1.3

  echo "⏳ Waiting for databases to be ready..."

  tls_teardown() {
    podman rm -f $TLS_CONTAINERS > /dev/null 2>&1
    rm -f Dockerfile.postgres-tls
  }

  wait_for_postgres() {
    for i in {1..30}; do
      if podman exec "$1" pg_isready -U postgres > /dev/null 2>&1; then
        echo "✓ PostgreSQL ready ($1)"
        return 0
      fi
      sleep 1
    done
    echo "❌ PostgreSQL failed to start ($1)"
    podman logs "$1"
    tls_teardown
    exit 1
  }

  wait_for_mariadb() {
    for i in {1..30}; do
      if podman exec "$1" mariadb -u dbpulse -psecret -D testdb -e "SELECT 1" > /dev/null 2>&1; then
        echo "✓ MariaDB ready ($1)"
        return 0
      fi
      sleep 1
    done
    echo "❌ MariaDB failed to start ($1)"
    podman logs "$1"
    tls_teardown
    exit 1
  }

  wait_for_postgres dbpulse-postgres-tls
  wait_for_postgres dbpulse-postgres-tls-mismatch
  wait_for_mariadb dbpulse-mariadb-tls
  wait_for_mariadb dbpulse-mariadb-tls-mismatch

  echo "🧪 Running TLS integration tests..."
  if ! cargo test --locked --test postgres_tls_test -- --ignored --nocapture; then
    echo "❌ PostgreSQL TLS tests failed"
    tls_teardown
    exit 1
  fi

  if ! cargo test --locked --test mariadb_tls_test -- --ignored --nocapture; then
    echo "❌ MariaDB TLS tests failed"
    tls_teardown
    exit 1
  fi

  echo "🧹 Cleaning up..."
  tls_teardown
  echo "✅ All TLS tests passed!"
