//! Randomized closed bytecode interpreters.
//!
//! Real Lua obfuscators ship a register machine: a byte string of instructions,
//! a constant pool, a register file and a dispatch loop. The engine cannot know
//! the instruction set in advance, so recovery must come from executing the
//! closed program in the sandbox and checking the result differentially.
//!
//! This suite generates programs for an arbitrary tiny ISA, encodes them with
//! several opcode maps and a byte key, embeds them in several interpreter
//! shapes, and requires the engine to fold the whole chunk to the literal the
//! interpreter computes. The expected value is computed in Rust, independently
//! of the Lua source, so the test cannot agree with a wrong fold by accident.
//!
//! A second half runs the same generated programs with whole-program and
//! closed-region evaluation disabled, so the closed fold cannot hide the
//! dispatch loop. Every liftable shape must then be specialised by
//! `vm_lift` alone: the printed output reparses, it contains no loop, the
//! instruction count the pass reports equals the program's length, and running
//! the lifted source returns the value the generator computed in Rust. The
//! shapes include a condition-first loop, a table-cell counter, a repeat loop
//! whose exit test follows the body, a reverse slot stream and a nested range
//! tree with one shared advance.

use baka_core::{deobfuscate, EngineOptions, Status};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(
            seed.wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407)
                | 1,
        )
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    LoadK,
    Add,
    Sub,
}

#[derive(Clone, Copy, Debug)]
struct Instruction {
    op: Op,
    dest: usize,
    a: usize,
    b: usize,
}

struct Program {
    consts: Vec<i64>,
    instructions: Vec<Instruction>,
    expected: i64,
    /// Opcode id for LoadK, Add and Sub in this program.
    opcodes: [u8; 3],
    /// Every byte of the instruction stream is xor-encoded with this key.
    key: u8,
}

fn program(rng: &mut Rng) -> Program {
    let mut opcodes = [0u8; 3];
    let mut used: Vec<u8> = Vec::new();
    for slot in opcodes.iter_mut() {
        loop {
            let candidate = 1 + rng.below(12) as u8;
            if !used.contains(&candidate) {
                used.push(candidate);
                *slot = candidate;
                break;
            }
        }
    }

    let const_count = 3 + rng.below(3) as usize;
    let consts: Vec<i64> = (0..const_count).map(|_| 1 + rng.below(9) as i64).collect();

    let mut regs: Vec<Option<i64>> = vec![None; 7];
    let mut instructions = Vec::new();
    let k = 1 + rng.below(const_count as u64) as usize;
    regs[1] = Some(consts[k - 1]);
    instructions.push(Instruction { op: Op::LoadK, dest: 1, a: 0, b: k });

    let extra = 4 + rng.below(5) as usize;
    for _ in 0..extra {
        let defined: Vec<usize> = (1..regs.len()).filter(|r| regs[*r].is_some()).collect();
        let dest = 1 + rng.below(6) as usize;
        if rng.below(2) == 0 {
            let k = 1 + rng.below(const_count as u64) as usize;
            regs[dest] = Some(consts[k - 1]);
            instructions.push(Instruction { op: Op::LoadK, dest, a: 0, b: k });
        } else {
            let a = defined[rng.below(defined.len() as u64) as usize];
            let b = defined[rng.below(defined.len() as u64) as usize];
            let add = rng.below(2) == 0;
            let value = if add {
                regs[a].unwrap() + regs[b].unwrap()
            } else {
                regs[a].unwrap() - regs[b].unwrap()
            };
            regs[dest] = Some(value);
            instructions.push(Instruction {
                op: if add { Op::Add } else { Op::Sub },
                dest,
                a,
                b,
            });
        }
    }

    // The shared-tail shape selects an executor with a nested range test, so
    // the three ids are sorted. The mapping from id to operation is arbitrary,
    // and every shape reads the same array.
    opcodes.sort_unstable();

    Program {
        expected: regs[1].unwrap(),
        opcodes,
        key: rng.below(256) as u8,
        consts,
        instructions,
    }
}

impl Program {
    fn code_literal(&self) -> String {
        let mut bytes = Vec::new();
        for instruction in &self.instructions {
            let opcode = match instruction.op {
                Op::LoadK => self.opcodes[0],
                Op::Add => self.opcodes[1],
                Op::Sub => self.opcodes[2],
            };
            bytes.push(opcode);
            bytes.push(instruction.dest as u8);
            match instruction.op {
                Op::LoadK => bytes.push(instruction.b as u8),
                Op::Add | Op::Sub => {
                    bytes.push(instruction.a as u8);
                    bytes.push(instruction.b as u8);
                }
            }
        }
        let mut out = String::from("\"");
        for byte in bytes {
            out.push_str(&format!("\\{:03}", byte ^ self.key));
        }
        out.push('"');
        out
    }

    fn constants(&self) -> String {
        format!(
            "{{ {} }}",
            self.consts
                .iter()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }

    /// One instruction in a fixed four-byte slot, so a dispatch loop can
    /// advance the counter by a constant instead of a per-opcode width.
    fn fixed_slots(&self) -> Vec<[u8; 4]> {
        let mut slots: Vec<[u8; 4]> = Vec::with_capacity(self.instructions.len());
        for instruction in &self.instructions {
            let opcode = match instruction.op {
                Op::LoadK => self.opcodes[0],
                Op::Add => self.opcodes[1],
                Op::Sub => self.opcodes[2],
            };
            let mut slot = [opcode, 0, 0, 0];
            match instruction.op {
                Op::LoadK => {
                    slot[1] = instruction.dest as u8;
                    slot[2] = instruction.b as u8;
                }
                Op::Add | Op::Sub => {
                    slot[1] = instruction.dest as u8;
                    slot[2] = instruction.a as u8;
                    slot[3] = instruction.b as u8;
                }
            }
            slots.push(slot);
        }
        slots
    }

    fn slot_literal(&self, slots: &[[u8; 4]]) -> String {
        let mut out = String::from("\"");
        for slot in slots {
            for byte in slot {
                out.push_str(&format!("\\{:03}", byte ^ self.key));
            }
        }
        out.push('"');
        out
    }

    /// Every instruction in a fixed slot, in program order, so a loop that
    /// steps the counter forward by four runs the program.
    fn forward_code_literal(&self) -> String {
        self.slot_literal(&self.fixed_slots())
    }

    /// The same slots in reverse order, so a loop that starts at the last slot
    /// and steps back by four runs the program forwards.
    fn reverse_code_literal(&self) -> String {
        let mut slots = self.fixed_slots();
        slots.reverse();
        self.slot_literal(&slots)
    }

    /// Decode one byte expression with this program's key.
    fn decode(&self, expr: &str) -> String {
        if self.key == 0 {
            expr.to_string()
        } else {
            format!("bit32.bxor({expr}, {})", self.key)
        }
    }

    /// The same work as `body`, but selected by a nested range test and
    /// followed by one shared advance, the shape a hand-optimised interpreter
    /// uses to pay for the counter update once instead of in every arm.
    fn tail_body(&self) -> String {
        let read = |offset: usize| self.decode(&format!("string.byte(code, pc + {offset})"));
        let work = |operator: Option<&str>| match operator {
            None => format!(
                "local r = {}\nlocal k = {}\nregs[r] = consts[k]",
                read(1),
                read(2)
            ),
            Some(operator) => format!(
                "local r = {}\nlocal a = {}\nlocal b = {}\nregs[r] = regs[a] {operator} regs[b]",
                read(1),
                read(2),
                read(3)
            ),
        };
        format!(
            "  local op = {op}\n  \
             if op >= {add_op} then\n    \
               if op >= {sub_op} then\n{sub_body}\n    \
               else\n{add_body}\n    \
               end\n  \
             else\n{load_body}\n  \
             end",
            op = self.decode("string.byte(code, pc)"),
            add_op = self.opcodes[1],
            sub_op = self.opcodes[2],
            sub_body = work(Some("-")),
            add_body = work(Some("+")),
            load_body = work(None),
        )
    }

    fn body(&self, advance: &dyn Fn(usize) -> String) -> String {
        let read = |offset: usize| {
            self.decode(&format!("string.byte(code, pc + {offset})"))
        };
        format!(
            "  local op = {op}\n  \
             if op == {load} then\n    \
               local r = {r}\n    \
               local k = {k}\n    \
               regs[r] = consts[k]\n    \
               {advance_load}\n  \
             elseif op == {add} then\n    \
               local r = {r}\n    \
               local a = {a}\n    \
               local b = {b}\n    \
               regs[r] = regs[a] + regs[b]\n    \
               {advance_arith}\n  \
             elseif op == {sub} then\n    \
               local r = {r}\n    \
               local a = {a}\n    \
               local b = {b}\n    \
               regs[r] = regs[a] - regs[b]\n    \
               {advance_arith}\n  \
             else\n    \
               error(\"bad opcode\")\n  \
             end",
            op = self.decode("string.byte(code, pc)"),
            load = self.opcodes[0],
            r = read(1),
            k = read(2),
            add = self.opcodes[1],
            sub = self.opcodes[2],
            a = read(2),
            b = read(3),
            advance_load = advance(3),
            advance_arith = advance(4),
        )
    }
}

#[derive(Clone, Copy, Debug)]
enum Shape {
    /// pc in a local, while loop.
    WhileLocal,
    /// pc in a table cell, while loop.
    WhileCell,
    /// pc in a local, repeat/until.
    RepeatLocal,
    /// one closure per opcode in a handler table.
    Handlers,
    /// the interpreter is a named function called with literal arguments.
    Nested,
    /// pc starts at the last fixed four-byte slot and steps back to the first.
    Reverse,
    /// fixed four-byte slots walked forward, one range tree per iteration and
    /// one shared advance after it.
    Tail,
}

fn chunk(program: &Program, shape: Shape) -> String {
    let header = format!(
        "local code = {}\nlocal consts = {}\n",
        program.code_literal(),
        program.constants()
    );
    match shape {
        Shape::WhileLocal => {
            let advance = |n: usize| format!("pc = pc + {n}");
            format!(
                "{header}local regs = {{}}\nlocal pc = 1\nwhile pc <= #code do\n{}\nend\nreturn regs[1]\n",
                program.body(&advance)
            )
        }
        Shape::WhileCell => {
            let advance = |n: usize| format!("st[1] = pc + {n}");
            format!(
                "{header}local regs = {{}}\nlocal st = {{ 1 }}\nwhile st[1] <= #code do\n  local pc = st[1]\n{}\nend\nreturn regs[1]\n",
                program.body(&advance)
            )
        }
        Shape::RepeatLocal => {
            let advance = |n: usize| format!("pc = pc + {n}");
            format!(
                "{header}local regs = {{}}\nlocal pc = 1\nrepeat\n{}\nuntil pc > #code\nreturn regs[1]\n",
                program.body(&advance)
            )
        }
        Shape::Handlers => {
            let load = program.decode("string.byte(code, pc + 1)");
            let k = program.decode("string.byte(code, pc + 2)");
            let add_r = program.decode("string.byte(code, pc + 1)");
            let add_a = program.decode("string.byte(code, pc + 2)");
            let add_b = program.decode("string.byte(code, pc + 3)");
            let op = program.decode("string.byte(code, pc)");
            format!(
                "{header}local regs = {{}}\n\
                 local ops = {{}}\n\
                 ops[{}] = function(pc)\n  local r = {load}\n  local k = {k}\n  regs[r] = consts[k]\n  return pc + 3\nend\n\
                 ops[{}] = function(pc)\n  local r = {add_r}\n  local a = {add_a}\n  local b = {add_b}\n  regs[r] = regs[a] + regs[b]\n  return pc + 4\nend\n\
                 ops[{}] = function(pc)\n  local r = {add_r}\n  local a = {add_a}\n  local b = {add_b}\n  regs[r] = regs[a] - regs[b]\n  return pc + 4\nend\n\
                 local pc = 1\nwhile pc <= #code do\n  local handler = ops[{op}]\n  if not handler then error(\"bad opcode\") end\n  pc = handler(pc)\nend\nreturn regs[1]\n",
                program.opcodes[0],
                program.opcodes[1],
                program.opcodes[2],
            )
        }
        Shape::Reverse => {
            // Every instruction occupies the same four bytes, written in
            // reverse order, so a single decreasing counter walks the program
            // from its first instruction to its last.
            let advance = |_: usize| "pc = pc - 4".to_string();
            format!(
                "local code = {}\nlocal consts = {}\nlocal regs = {{}}\nlocal pc = {}\nwhile pc >= 1 do\n{}\nend\nreturn regs[1]\n",
                program.reverse_code_literal(),
                program.constants(),
                program.instructions.len() * 4 - 3,
                program.body(&advance)
            )
        }
        Shape::Tail => {
            // The dispatch is a binary range tree over the sorted opcodes and
            // the counter advance is paid once after it, so every leaf falls
            // through to the same tail. The stream uses the fixed four-byte
            // slots the shared advance assumes.
            format!(
                "local code = {}\nlocal consts = {}\nlocal regs = {{}}\nlocal pc = 1\nwhile pc <= #code do\n{}\n  pc = pc + 4\nend\nreturn regs[1]\n",
                program.forward_code_literal(),
                program.constants(),
                program.tail_body()
            )
        }
        Shape::Nested => {
            let advance = |n: usize| format!("pc = pc + {n}");
            format!(
                "local function exec(code, consts)\n  local regs = {{}}\n  local pc = 1\n  while pc <= #code do\n{}\n  end\n  return regs[1]\nend\nreturn exec({}, {})\n",
                program.body(&advance),
                program.code_literal(),
                program.constants()
            )
        }
    }
}

fn check(seed: u64) {
    let mut rng = Rng::new(seed);
    let program = program(&mut rng);
    let shapes = [
        ("while", Shape::WhileLocal),
        ("cell", Shape::WhileCell),
        ("repeat", Shape::RepeatLocal),
        ("handlers", Shape::Handlers),
        ("nested", Shape::Nested),
        ("reverse", Shape::Reverse),
        ("tail", Shape::Tail),
    ];
    for (name, shape) in shapes {
        let source = chunk(&program, shape);
        let report = deobfuscate(&source, &EngineOptions::default());
        assert_eq!(
            report.status,
            Status::Verified,
            "{name} seed {seed} was not verified: {:#?}\nsource:\n{source}\noutput:\n{}",
            report.diagnostics,
            report.code
        );
        assert_eq!(
            report.code.trim(),
            format!("return {}", program.expected),
            "{name} seed {seed} was not folded to the interpreter result\nsource:\n{source}\noutput:\n{}",
            report.code
        );
    }
}

#[test]
fn generated_closed_vms_fold_to_their_result() {
    for seed in 1..=16 {
        check(seed);
    }
}

/// Run the pipeline with the whole-chunk folds and the loop unroller disabled,
/// so `vm_lift` alone has to turn the dispatch loop into straight-line code.
/// The unroller is off because it would expand the shared-tail shape first:
/// its bound is `#code`, which constant propagation turns into an integer
/// literal, and the unroller accepts any counter whose value and step are
/// literal. The other conditions stay enabled, so the lift still has to work
/// beside them.
fn check_lift(seed: u64) {
    let mut rng = Rng::new(seed);
    let program = program(&mut rng);
    // A handler table is expanded by a different pass and the nested shape
    // needs a helper that inlining refuses (its body is not a single return),
    // so those two stay in the closed-fold matrix above.
    let shapes = [
        ("while", Shape::WhileLocal),
        ("cell", Shape::WhileCell),
        ("repeat", Shape::RepeatLocal),
        ("reverse", Shape::Reverse),
        ("tail", Shape::Tail),
    ];
    for (name, shape) in shapes {
        let source = chunk(&program, shape);
        let mut options = EngineOptions::default();
        options.transform.whole_program = false;
        options.transform.closed_region = false;
        options.transform.unroll = false;
        let report = deobfuscate(&source, &options);
        assert_eq!(
            report.status,
            Status::Verified,
            "{name} seed {seed} was not verified: {:#?}\nsource:\n{source}\noutput:\n{}",
            report.diagnostics,
            report.code
        );
        assert_eq!(
            report.transform.lifted_vms, 1,
            "{name} seed {seed} did not lift its dispatch loop\nsource:\n{source}\noutput:\n{}",
            report.code
        );
        assert_eq!(
            report.transform.lifted_instructions,
            program.instructions.len() as u64,
            "{name} seed {seed} lifted a different instruction count\nsource:\n{source}\noutput:\n{}",
            report.code
        );
        assert!(
            !report.code.contains("while") && !report.code.contains("repeat"),
            "{name} seed {seed} kept a loop in the lifted output\noutput:\n{}",
            report.code
        );
        let run = baka_runtime::execute(&report.code, &baka_runtime::RuntimeConfig::default())
            .expect("the lifted output parses");
        assert_eq!(
            run.status,
            baka_runtime::RunStatus::Completed,
            "{name} seed {seed} did not finish: {:?}\noutput:\n{}",
            run.error,
            report.code
        );
        match run.returns.as_slice() {
            [baka_runtime::Value::Int(value)] => assert_eq!(
                *value, program.expected,
                "{name} seed {seed} returned {value}, expected {}\noutput:\n{}",
                program.expected,
                report.code
            ),
            other => panic!(
                "{name} seed {seed} returned {other:?}, expected {}\noutput:\n{}",
                program.expected,
                report.code
            ),
        }
    }
}

#[test]
fn generated_closed_vms_lift_without_whole_program_folding() {
    for seed in 1..=16 {
        check_lift(seed);
    }
}
