"""Compare two dbpulse binaries on the local TLS test fixtures."""
import argparse
import os
import re
import select
import socket
import statistics
import subprocess
import urllib.request

FIXTURES = {
    "PostgreSQL": "postgres://postgres:secret@tcp(127.0.0.1:5432)/testdb",
    "MariaDB": "mysql://dbpulse:secret@tcp(127.0.0.1:3306)/testdb",
}


def trial(binary, dsn, mode, samples):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {k: v for k, v in os.environ.items() if not k.startswith("DBPULSE_")}
    env["DBPULSE_DSN"] = f"{dsn}?sslmode={mode}"
    cmd = [binary, "-i", "1", "-l", "127.0.0.1", "-p", str(port)]
    timings = []
    with subprocess.Popen(cmd, stdout=subprocess.PIPE, env=env, bufsize=0) as proc:
        try:
            # A pulse is printed after metrics are committed. Discard two
            # warm-ups, then recover individual timings from cumulative sums.
            for expected in range(1, samples + 3):
                while select.select([proc.stdout], [], [], 15)[0]:
                    line = proc.stdout.readline()
                    if not line:
                        raise RuntimeError("dbpulse exited before producing a pulse")
                    if line.startswith(b"{"):
                        break
                else:
                    raise RuntimeError("Missing pulse")
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/metrics", timeout=3) as res:
                    body = res.read().decode()
                if not re.search(r"^dbpulse_pulse 1$", body, re.M):
                    raise RuntimeError("Fixture health check failed")
                if ("dbpulse_tls_info{" in body) != (mode == "require"):
                    raise RuntimeError("Unexpected TLS state")
                totals = {}
                for key in ("count", "sum"):
                    pattern = rf'^dbpulse_operation_duration_seconds_{key}{{[^}}]*operation="connect"[^}}]*}} (\S+)$'
                    totals[key] = float(re.search(pattern, body, re.M)[1])
                if totals["count"] != expected:
                    raise RuntimeError("Missed or retried connection")
                if expected > 2:
                    timings.append((totals["sum"] - previous) * 1000)
                previous = totals["sum"]
        finally:
            proc.kill()
    return timings


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline")
    parser.add_argument("candidate")
    parser.add_argument("--samples", type=int, default=8)
    parser.add_argument("--rounds", type=int, default=2)
    args = parser.parse_args()
    if args.samples < 1 or args.rounds < 1:
        parser.error("samples and rounds must be positive")
    binaries = [args.baseline, args.candidate]
    versions = [subprocess.check_output([b, "--version"], text=True).strip() for b in binaries]
    print(f"### Fresh connection medians · {args.rounds} rounds × {args.samples} samples per binary\n")
    print(f"| Engine | TLS | {versions[0]} (ms) | {versions[1]} (ms) | Change |")
    print("| --- | --- | ---: | ---: | ---: |")
    for engine, dsn in FIXTURES.items():
        for mode in ("disable", "require"):
            values = [[], []]
            for number in range(args.rounds):
                for i in ([0, 1] if number % 2 == 0 else [1, 0]):
                    values[i].extend(trial(binaries[i], dsn, mode, args.samples))
            old, new = map(statistics.median, values)
            print(f"| {engine} | {mode} | {old:.3f} | {new:.3f} | {new / old - 1:+.1%} |", flush=True)


if __name__ == "__main__":
    main()
