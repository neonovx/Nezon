//! Makes sure the BCPack format tables (`src/bcpack-tables.bin`, read by `include_bytes!` in
//! bcpack.rs) are there before the crate compiles. The file is not tracked in git: when it is
//! missing, this runs the workspace's `Initialize-FormatTables.ps1`, which fetches it from
//! upstream VIctory at a pinned commit and checks its SHA-256. A clean clone then builds with a
//! plain `cargo build` (network needed once). Without PowerShell, run that script by hand.

use std::path::Path;
use std::process::Command;

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let manifest = Path::new(&manifest);
    let tables = manifest.join("src").join("bcpack-tables.bin");
    println!("cargo:rerun-if-changed={}", tables.display());
    println!("cargo:rerun-if-changed=build.rs");
    if tables.is_file() {
        return;
    }

    let script = manifest.join("..").join("..").join("Initialize-FormatTables.ps1");
    let args = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"];
    let ran = ["powershell.exe", "pwsh"].iter().find_map(|shell| {
        Command::new(shell).args(args).arg(&script).status().ok()
    });
    match ran {
        Some(status) if status.success() && tables.is_file() => {}
        Some(status) => panic!(
            "{} could not fetch the BCPack format tables (exit {status}). Run it by hand, or copy \
             bcpack-tables.bin from a VIctory checkout with -FromCheckout <path>.",
            script.display()
        ),
        None => panic!(
            "crates/victory-formats/src/bcpack-tables.bin is missing and PowerShell was not found \
             to run {}. Fetch the file as that script does (upstream VIctory, SHA-256 checked).",
            script.display()
        ),
    }
}
