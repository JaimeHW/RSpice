fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // The ivtest worker runs the HDL compiler on its main thread. Match
    // the rspice CLI on MSVC, where the default 1 MiB stack overflows
    // on comp1000 and comp1001 in debug builds. Pages commit on demand.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=rspice-ivtest=/STACK:8388608");
    }
}
