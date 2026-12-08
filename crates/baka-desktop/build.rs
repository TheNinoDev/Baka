fn main() {
    // Only the Android package needs Tauri's generated context. The Windows
    // desktop window is a native Rune application, so tauri-build is skipped
    // there and no Tauri code is compiled for it.
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("android") {
        tauri_build::build();
    }
}
