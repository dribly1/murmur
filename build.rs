use std::{env, process::Command};
fn main() {
    println!("cargo:rerun-if-changed=res");
    let out = format!("{}/app.res.o", env::var("OUT_DIR").unwrap());
    let windres = env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
    let ok = Command::new(windres).args(["-I", "res", "res/app.rc", "-O", "coff", "-o", &out]).status();
    assert!(ok.map(|s| s.success()).unwrap_or(false), "windres failed");
    println!("cargo:rustc-link-arg-bins={out}");
}
