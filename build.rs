use std::{env, fs};

fn main() {
    println!("cargo:rerun-if-changed=Cargo.lock");
    println!(
        "cargo:rustc-env=DBPULSE_TARGET={}",
        env::var("TARGET").unwrap_or_default()
    );
    // Cargo emits one name/version pair per package. Avoid claiming a version
    // when embedding as a library without the binary's lockfile.
    let lock = fs::read_to_string("Cargo.lock").unwrap_or_default();
    for name in ["sqlx", "redis", "rustls", "tokio", "aws-lc-rs"] {
        let key = format!("name = \"{name}\"");
        let mut versions = lock
            .lines()
            .zip(lock.lines().skip(1))
            .filter(|(line, _)| *line == key)
            .filter_map(|(_, value)| value.strip_prefix("version = \"")?.strip_suffix('"'));
        let version = match (versions.next(), versions.next()) {
            (Some(version), None) => version,
            _ => "unknown",
        };
        println!(
            "cargo:rustc-env=DBPULSE_{}_VERSION={version}",
            name.replace('-', "_").to_uppercase()
        );
    }
}
