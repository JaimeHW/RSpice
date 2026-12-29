use std::env;

/// The runtime cloud endpoints of a local stack are an explicit build-profile
/// capability, not a side effect of `debug_assertions` (which can be enabled
/// for a release profile): only the standard debug profile reads them. The
/// profile the decision was made from is passed on too, so a test pins the
/// rule.
fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(rspice_development_build)");
    let profile = env::var("PROFILE").expect("Cargo must provide PROFILE");
    if profile == "debug" {
        println!("cargo::rustc-cfg=rspice_development_build");
    }
    println!("cargo::rustc-env=RSPICE_BUILD_PROFILE={profile}");
}
