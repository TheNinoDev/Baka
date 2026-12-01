//! Built-in benchmark suite.
//!
//! Workloads are generated in code so the numbers are reproducible from a
//! single binary with no fixture files. Each workload is a complete script that
//! exercises one part of the pipeline; the reported duration is a full
//! deobfuscation including sandboxed verification.

use baka_core::{DeobfuscateReport, EngineOptions, Status};
use clap::Args;
use std::io::Write;
use std::time::Instant;

#[derive(Args, Debug, Clone)]
pub struct BenchArgs {
    /// Repetitions per workload.
    #[arg(long, default_value_t = 3)]
    pub runs: u32,
    /// Print machine-readable results.
    #[arg(long)]
    pub json: bool,
    /// Skip verification while timing.
    #[arg(long)]
    pub no_verify: bool,
}

pub fn run(args: BenchArgs) -> u8 {
    let runs = args.runs.clamp(1, 50);
    let workloads = workloads();

    let mut options = EngineOptions::default();
    options.verify = !args.no_verify;
    options.differential = !args.no_verify;

    let mut results = Vec::new();
    for workload in &workloads {
        // Warm up caches and the allocator on the same input.
        let warm = baka_core::deobfuscate(&workload.source, &options);
        if warm.status == Status::Error {
            eprintln!(
                "error: benchmark workload '{}' failed: {}",
                workload.name,
                warm.diagnostics.summary()
            );
            return 1;
        }

        let mut samples = Vec::new();
        let mut last: Option<DeobfuscateReport> = None;
        for _ in 0..runs {
            let started = Instant::now();
            let report = baka_core::deobfuscate(&workload.source, &options);
            samples.push(started.elapsed().as_secs_f64() * 1000.0);
            last = Some(report);
        }
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let median = samples[samples.len() / 2];
        let min = samples[0];
        let report = last.expect("at least one run");
        results.push(WorkloadResult {
            name: workload.name.to_string(),
            bytes: workload.source.len() as u64,
            runs,
            median_ms: median,
            min_ms: min,
            max_ms: samples[samples.len() - 1],
            changes: report.transform.total_changes,
            status: format!("{:?}", report.status).to_lowercase(),
            timings: report.timings.clone(),
        });
    }

    if args.json {
        let payload = serde_json::json!({
            "runs": runs,
            "verify": !args.no_verify,
            "workloads": results.iter().map(|r| serde_json::json!({
                "name": r.name,
                "bytes": r.bytes,
                "runs": r.runs,
                "median_ms": r.median_ms,
                "min_ms": r.min_ms,
                "max_ms": r.max_ms,
                "changes": r.changes,
                "status": r.status,
                "timings": {
                    "parse_ms": r.timings.parse_ms,
                    "analyze_ms": r.timings.analyze_ms,
                    "transform_ms": r.timings.transform_ms,
                    "codegen_ms": r.timings.codegen_ms,
                    "verify_ms": r.timings.verify_ms,
                    "total_ms": r.timings.total_ms,
                },
            })).collect::<Vec<_>>(),
        });
        match serde_json::to_string_pretty(&payload) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        }
        return 0;
    }

    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "{:<16} {:>6} {:>10} {:>10} {:>9} {:>8} {:>10}  {}",
        "workload", "bytes", "median", "min", "max", "changes", "throughput", "status"
    );
    let mut total_bytes = 0u64;
    let mut total_ms = 0.0f64;
    for r in &results {
        total_bytes += r.bytes;
        total_ms += r.median_ms;
        let mb_s = if r.median_ms > 0.0 {
            (r.bytes as f64 / (1024.0 * 1024.0)) / (r.median_ms / 1000.0)
        } else {
            0.0
        };
        let _ = writeln!(
            out,
            "{:<16} {:>6} {:>9.2}ms {:>9.2}ms {:>8.2}ms {:>8} {:>8.1} MB/s  {}",
            r.name, r.bytes, r.median_ms, r.min_ms, r.max_ms, r.changes, mb_s, r.status
        );
    }
    let aggregate = if total_ms > 0.0 {
        (total_bytes as f64 / (1024.0 * 1024.0)) / (total_ms / 1000.0)
    } else {
        0.0
    };
    let _ = writeln!(
        out,
        "\naggregate: {} bytes in {:.2} ms ({:.1} MB/s per pipeline pass)",
        total_bytes, total_ms, aggregate
    );
    let _ = writeln!(
        out,
        "verification: {}",
        if args.no_verify { "disabled" } else { "sandboxed differential" }
    );
    0
}

struct Workload {
    name: &'static str,
    source: String,
}

struct WorkloadResult {
    name: String,
    bytes: u64,
    runs: u32,
    median_ms: f64,
    min_ms: f64,
    max_ms: f64,
    changes: u64,
    status: String,
    timings: baka_core::Timings,
}

fn workloads() -> Vec<Workload> {
    vec![
        Workload {
            name: "arith",
            source: arith(),
        },
        Workload {
            name: "functions",
            source: functions(),
        },
        Workload {
            name: "decoder",
            source: decoder(),
        },
        Workload {
            name: "dispatcher",
            source: dispatcher(),
        },
        Workload {
            name: "mixed",
            source: mixed(),
        },
        Workload {
            name: "closed",
            source: closed(),
        },
        Workload {
            name: "prefix",
            source: prefix(),
        },
    ]
}

/// A deterministic table-building loop followed by a host dependency: the
/// whole chunk cannot be folded, so the closed prefix is executed on its own
/// and serialised back into literals.
fn prefix() -> String {
    let mut src = String::from("local acc = {}\nfor i = 1, 200 do\n");
    src.push_str("  acc[i] = (i * 37) % 101\n");
    src.push_str("end\nif game then\n  return acc[7]\nend\nreturn 0\n");
    src
}

/// A fully closed chunk that structural passes cannot unroll: the sandbox must
/// execute the loop once to collapse the program to its returned literal.
fn closed() -> String {
    let mut src = String::from("local v = 3\nfor i = 1, 400 do\n");
    src.push_str("  v = (v * 7 + i * 13) % 1000003\n");
    src.push_str("end\nreturn v\n");
    src
}

fn arith() -> String {
    let mut src = String::from("local v = 3\n");
    for i in 0..400 {
        src.push_str(&format!("v = (v * {} + {}) % 1000003\n", 3 + i % 7, i * 13));
    }
    src.push_str("return v\n");
    src
}

fn functions() -> String {
    let mut src = String::new();
    for i in 0..120 {
        src.push_str(&format!(
            "local function f{i}(x, y)\n  local a = x * {}\n  local b = y + {}\n  return a + b\nend\n",
            i + 2,
            i * 3
        ));
    }
    src.push_str("local total = 0\n");
    for i in 0..120 {
        src.push_str(&format!("total = total + f{i}({}, {})\n", i % 9, i % 5));
    }
    src.push_str("return total\n");
    src
}

fn decoder() -> String {
    let mut src = String::from(
        "local function d(s)\n  local out = {}\n  for i = 1, #s do\n    out[i] = string.char(string.byte(s, i) - 1)\n  end\n  return table.concat(out)\nend\n",
    );
    for i in 0..60 {
        let plain: String = format!("payload-{}-{}", i, i * 7)
            .chars()
            .map(|c| char::from_u32(c as u32 + 1).unwrap_or(c))
            .collect();
        src.push_str(&format!("local p{i} = d(\"{plain}\")\n"));
    }
    src.push_str("return p0 .. p59\n");
    src
}

fn dispatcher() -> String {
    let mut src = String::from("local state = 1\nlocal acc = 0\nwhile true do\n");
    let states = 48;
    for i in 0..states {
        let branch = if i == 0 { "if" } else { "elseif" };
        src.push_str(&format!("  {branch} state == {} then\n", i + 1));
        src.push_str(&format!("    acc = acc + {}\n", (i * 17) % 101));
        if i + 1 < states {
            src.push_str(&format!("    state = {}\n", i + 2));
        } else {
            src.push_str("    state = 0\n");
        }
    }
    src.push_str("  else\n    break\n  end\nend\nreturn acc\n");
    src
}

fn mixed() -> String {
    let mut src = String::new();
    for i in 0..40 {
        src.push_str(&format!(
            "local a{i} = {}\nlocal b{i} = \"value-{i}\"\nif a{i} > {v} then\n  a{i} = a{i} - {v}\nelse\n  a{i} = a{i} + 1\nend\nfor k{i} = 1, 4 do\n  a{i} = a{i} + k{i}\nend\n",
            (i * 37) % 211,
            v = i * 3 + 1,
        ));
    }
    src.push_str("local sum = 0\n");
    for i in 0..40 {
        src.push_str(&format!("sum = sum + a{i}\n"));
    }
    src.push_str("return sum\n");
    src
}
