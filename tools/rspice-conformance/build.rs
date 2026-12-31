fn git(arguments: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(arguments)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn producer_revision() -> String {
    println!("cargo:rerun-if-env-changed=RSPICE_GIT_REV");
    if let Ok(revision) = std::env::var("RSPICE_GIT_REV") {
        assert!(
            revision.len() == 40 && revision.bytes().all(|c| c.is_ascii_hexdigit()),
            "RSPICE_GIT_REV must be a full Git commit hash"
        );
        return revision.to_ascii_lowercase();
    }
    // The branch is shared across linked worktrees, but HEAD is private.
    // The producer must retain its build revision if the checkout later moves.
    for name in [
        Some("HEAD".to_owned()),
        git(&["symbolic-ref", "-q", "HEAD"]),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(path) = git(&["rev-parse", "--git-path", &name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    git(&["rev-parse", "--verify", "HEAD"]).unwrap_or_else(|| "unknown".to_owned())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=RSPICE_GIT_REV={}", producer_revision());
    // Both case workers run the HDL compiler on their main thread. Match
    // the rspice CLI on MSVC, where the default 1 MiB stack overflows
    // on comp1000 and comp1001 in debug builds. Pages commit on demand.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=rspice-ivtest=/STACK:8388608");
        println!("cargo:rustc-link-arg-bin=rspice-mixed-corpus=/STACK:8388608");
    }
}
