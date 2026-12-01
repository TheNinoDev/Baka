//! Embed the Windows application manifest into `BAKA.exe`.
//!
//! Tauri's window code imports `TaskDialogIndirect` from `comctl32.dll`. That
//! export only exists in version 6 of the library, which the loader activates
//! from the side-by-side store when the executable declares the dependency
//! below. Without the manifest the import resolves against the version 5
//! `comctl32.dll` in `System32` and the process exits before `main` with
//! `STATUS_ENTRYPOINT_NOT_FOUND` (0xC0000139).

fn main() {
    #[cfg(windows)]
    {
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "\\baka.manifest");
        tauri_winres::WindowsResource::new()
            .set_manifest_file(manifest)
            .compile()
            .expect("could not embed the Windows application manifest");
    }
    println!("cargo:rerun-if-changed=baka.manifest");
}
