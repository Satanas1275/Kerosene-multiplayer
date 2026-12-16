use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=native/metaped.cpp");
    println!("cargo:rerun-if-env-changed=KM_MSVC_SYSROOT");
    if env::var("TARGET").unwrap() != "x86_64-pc-windows-msvc" {
        return;
    }
    let obj = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("metaped.obj");
    let mut cc = Command::new("clang-cl");
    cc.args([
        "--target=x86_64-pc-windows-msvc",
        "/std:c++17",
        "/O2",
        "/MD",
        "/c",
        "/nologo",
    ]);
    let sdk = env::var_os("KM_MSVC_SYSROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("../../deps/msvc"));
    if sdk.is_dir() {
        cc.arg("-winsysroot").arg(sdk.canonicalize().unwrap());
    }
    let status = cc
        .arg("native/metaped.cpp")
        .arg(format!("/Fo{}", obj.display()))
        .status()
        .expect("clang-cl is required for the Windows wardrobe adapter");
    assert!(status.success(), "MetaPed adapter compilation failed");
    println!("cargo:rustc-link-arg={}", obj.display());
}
