//! Embed the Windows application manifest into `BAKA.exe`.
//!
//! Rune's native message dialogs load `TaskDialogIndirect` from `comctl32.dll`
//! and fall back to `MessageBoxW` when version 6 is unavailable. The dependency
//! below lets the loader resolve version 6 from the side-by-side store, so the
//! window gets the native task dialog; the manifest also declares per-monitor
//! DPI awareness and Windows 10/11 support.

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
