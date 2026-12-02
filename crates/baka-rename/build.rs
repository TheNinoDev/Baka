//! Assemble the embedded naming model for the `embedded-model` feature.
//!
//! The GGUF is tracked as six parts because GitHub rejects files over 100 MiB.
//! This script concatenates them in `parts.txt` order into `OUT_DIR`, where
//! `slm.rs` embeds the result with `include_bytes!`. Builds without the feature
//! return immediately and never touch the model directory.

use std::env;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

const MODEL: &str = "smollm2-360m-instruct-q4_k_m";
const EXPECTED_BYTES: u64 = 270_590_880;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var_os("CARGO_FEATURE_EMBEDDED_MODEL").is_none() {
        return;
    }

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let directory = manifest.join("../../models").join(MODEL);
    let parts_file = directory.join("parts.txt");
    println!("cargo:rerun-if-changed={}", directory.display());
    println!("cargo:rerun-if-changed={}", parts_file.display());

    let list = fs::read_to_string(&parts_file).unwrap_or_else(|error| {
        panic!(
            "embedded model parts missing: {} ({error}); run scripts/join-model.ps1 or restore models/{MODEL}",
            parts_file.display()
        )
    });

    let output = PathBuf::from(env::var("OUT_DIR").expect("out dir")).join(format!("{MODEL}.gguf"));
    let mut writer = BufWriter::new(File::create(&output).expect("create assembled model"));
    let mut total = 0u64;
    for name in list
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let path = safe_part(&directory, name);
        println!("cargo:rerun-if-changed={}", path.display());
        let mut part = File::open(&path)
            .unwrap_or_else(|error| panic!("open model part {}: {error}", path.display()));
        total += io::copy(&mut part, &mut writer)
            .unwrap_or_else(|error| panic!("read model part {}: {error}", path.display()));
    }
    writer.flush().expect("flush assembled model");
    if total != EXPECTED_BYTES {
        panic!(
            "assembled model is {total} bytes, expected {EXPECTED_BYTES}; models/{MODEL} is incomplete"
        );
    }
}

/// Reject a manifest entry that could escape the model directory.
fn safe_part(directory: &Path, name: &str) -> PathBuf {
    if name.contains(['/', '\\']) || name == "." || name == ".." {
        panic!("invalid model part name '{name}'");
    }
    directory.join(name)
}
