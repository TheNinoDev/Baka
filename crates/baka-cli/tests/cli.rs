//! Behavioural tests for the user-facing command line.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The binary cargo built for this test, in whatever profile the test runs.
fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_BAKA")
}

/// A scratch directory that is removed when the test ends.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "baka-cli-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("scratch directory");
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).expect("write test input");
}

#[test]
fn a_file_input_writes_a_sibling_reconstruction() {
    let scratch = Scratch::new("write");
    let input = scratch.path("demo.lua");
    write(&input, "print(1 + 1)\n");

    let status = Command::new(binary())
        .arg(&input)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run BAKA");

    assert!(status.success(), "unexpected exit status: {status:?}");
    let output = scratch.path("demo.deobf.lua");
    let text = std::fs::read_to_string(&output).expect("sibling output");
    assert!(text.contains('2'), "constants were not folded: {text}");
}

#[test]
fn an_engine_error_does_not_touch_a_previous_output() {
    let scratch = Scratch::new("error");
    let input = scratch.path("demo.lua");
    let output = scratch.path("demo.deobf.lua");

    write(&input, "print(1 + 1)\n");
    let status = Command::new(binary())
        .arg(&input)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run BAKA");
    assert!(status.success(), "unexpected exit status: {status:?}");
    let good = std::fs::read_to_string(&output).expect("sibling output");

    // An empty input is rejected before a reconstruction exists. It must not
    // replace the previous result with an empty file.
    write(&input, "");
    let status = Command::new(binary())
        .arg(&input)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run BAKA");
    assert_eq!(status.code(), Some(1), "an input error must exit 1");
    assert_eq!(
        std::fs::read_to_string(&output).expect("sibling output"),
        good,
        "the error path overwrote an earlier reconstruction"
    );
}

#[test]
fn an_engine_error_does_not_print_a_reconstruction() {
    let scratch = Scratch::new("stdout");
    let input = scratch.path("bad.lua");
    write(&input, "local x = = 1\n");

    let output = Command::new(binary())
        .arg(&input)
        .arg("--stdout")
        .output()
        .expect("run BAKA");

    assert_eq!(output.status.code(), Some(1), "a parse error must exit 1");
    assert!(
        output.stdout.is_empty(),
        "an error printed a reconstruction: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !scratch.path("bad.deobf.lua").exists(),
        "an error created a sibling output file"
    );
}
