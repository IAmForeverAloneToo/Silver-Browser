//! The shell's main thread runs the engine in the one-process build and
//! for `--print-to-pdf`, its scripts and its recursion over a page nested
//! as deep as the parser lets needing `engine::STACK_SIZE`, 40 MiB
//! (G253); a renderer process runs its engine on a thread of that size.
//! Windows gives a main thread 1 MiB unless the program says otherwise,
//! which a page of 160 nested elements overflowed; the linker reserves
//! more, as macOS's does. Linux gives a main thread what its limits say,
//! 8 MiB by default, too little for a realm, which is then not made.

/// `engine::STACK_SIZE`, in bytes.
const STACK_SIZE: usize = 40 << 20;

/// Windows' DLLs that need its graphics calls (win32k), or bring one
/// that does: each loaded when it is first called, so that a decoder
/// process, to which those calls are closed, starts without them. The
/// hook `platform::late` has them from System32 alone.
const LATE: [&str; 13] = [
    "crypt32", "dbghelp", "dwmapi", "dxgi", "gdi32", "imm32", "ole32", "oleaut32", "setupapi",
    "shell32", "user32", "userenv", "uxtheme",
];

fn main() {
    commit();
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    // engine::STACK_SIZE, which a build script cannot read (a test of
    // the shell's holds them equal).
    if windows && msvc {
        println!("cargo:rustc-link-arg-bins=/STACK:{STACK_SIZE}");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        for dll in LATE {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}.dll");
        }
        // Not every build calls all of them.
        println!("cargo:rustc-link-arg-bins=/IGNORE:4199");
        // What is loaded as a process starts comes from System32 alone.
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        // Without a manifest of its own a program heeds a file beside it that
        // sends every DLL's name to its folder (`<its name>.local`), and
        // takes one beside it for its own.
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        // Visual C++'s own runtime, which Windows does not have, is linked
        // in; the C library (`ucrt`) stays Windows' own, which its updates
        // mend.
        for library in ["msvcrt", "vcruntime", "libucrt"] {
            println!("cargo:rustc-link-arg-bins=/NODEFAULTLIB:{library}.lib");
        }
        for library in ["libcmt", "libvcruntime", "ucrt"] {
            println!("cargo:rustc-link-arg-bins=/DEFAULTLIB:{library}.lib");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg-bins=-Wl,-stack_size,{STACK_SIZE:#x}");
    }
}

/// The commit built and the target built for, for `about:version`
/// (M37): `git`'s word for the checkout's head, or "unknown" with no
/// `git` or no checkout.
fn commit() {
    let commit = std::process::Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=SILVER_COMMIT={commit}");
    let target = std::env::var("TARGET").unwrap_or_default();
    println!("cargo:rustc-env=SILVER_TARGET={target}");
    println!("cargo:rerun-if-changed=build.rs");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.git");
    for kept in ["HEAD", "refs/heads", "packed-refs"] {
        if root.join(kept).exists() {
            println!("cargo:rerun-if-changed={}", root.join(kept).display());
        }
    }
}
