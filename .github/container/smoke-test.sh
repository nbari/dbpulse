#!/usr/bin/env bash
set -euo pipefail

image=${1:?Expected an image reference}
version=${2:?Expected the dbpulse version}
engine=${CONTAINER_ENGINE:-docker}
options=(--rm --read-only --network=none --cap-drop=ALL --security-opt=no-new-privileges)

user="$("$engine" image inspect --format '{{.Config.User}}' "$image")"
[[ "$user" == 65534:65534 ]] || { echo "Expected dbpulse to run as 65534:65534, got '$user'." >&2; exit 1; }
actual="$("$engine" run "${options[@]}" "$image" --version)"
[[ "$actual" == "dbpulse $version" ]] || { echo "Unexpected image version: $actual" >&2; exit 1; }
help="$("$engine" run "${options[@]}" "$image")"
grep -Fq 'Usage: dbpulse' <<<"$help"
echo "$actual runs as $user and displays help by default."
