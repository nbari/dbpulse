#!/usr/bin/env bash
# Run last against the disposable, named failover fixtures only.
set -euo pipefail
engine=${1:?Expected podman or docker}
pg() {
    "$engine" exec dbpulse-postgres psql -U postgres -d testdb -v ON_ERROR_STOP=1 -c "$1"
}
maria() {
    "$engine" exec dbpulse-mariadb mariadb -u root -psecret -D testdb -e "$1"
}

pg "CREATE ROLE probe LOGIN PASSWORD 'secret';
    GRANT CREATE, USAGE ON SCHEMA public TO probe;
    REVOKE EXECUTE ON FUNCTION pg_catalog.pg_postmaster_start_time() FROM PUBLIC;
    ALTER ROLE probe SET default_transaction_read_only = on;"
maria "SET GLOBAL read_only = ON"
DBPULSE_FIXTURE_MODE="readonly" cargo test --locked --test server_modes_test -- --ignored

pg "ALTER ROLE probe SET default_transaction_read_only = off"
maria "SET GLOBAL read_only = OFF"
DBPULSE_FIXTURE_MODE="writable" cargo test --locked --test server_modes_test -- --ignored
