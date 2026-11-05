//! Builds the eBPF program that reads TLS plaintext, when there is a compiler for it.
//!
//! It needs clang with the BPF target and only matters on Linux. Without clang the agent still
//! builds and runs; it just reports that TLS decryption isn't in this build.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=bpf/tls.bpf.c");
    println!("cargo:rerun-if-env-changed=KALEIDO_CLANG");
    println!("cargo:rustc-check-cfg=cfg(has_bpf)");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "ARCH_X86_64",
        Ok("aarch64") => "ARCH_ARM64",
        _ => return,
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("tls.bpf.o");
    let candidates = std::env::var("KALEIDO_CLANG").map(|c| vec![c]).unwrap_or_else(|_| {
        [
            "clang", "clang-21", "clang-20", "clang-19", "clang-18", "clang-17", "clang-16", "clang-15",
        ]
        .map(String::from)
        .to_vec()
    });
    for clang in candidates {
        let status = Command::new(&clang)
            .args([
                "-O2",
                "-g",
                "-target",
                "bpf",
                &format!("-D{arch}"),
                "-c",
                "bpf/tls.bpf.c",
                "-o",
            ])
            .arg(&out)
            .status();
        if matches!(status, Ok(s) if s.success()) {
            println!("cargo:rustc-cfg=has_bpf");
            return;
        }
    }
    println!("cargo:warning=no clang with a BPF target found: this agent will not decrypt TLS");
}
