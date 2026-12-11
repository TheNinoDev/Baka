//! Randomized obfuscation experiments.
//!
//! Every case is generated from a seed and is semantics-preserving by
//! construction, so the engine has to recover the same observable result. The
//! generator combines the transformations that matter in practice: constant
//! splitting, junk code, a string decoder closure and a literal dispatcher.
//!
//! The test fails loudly with the seed, the source and the diagnostics, which
//! makes every discovered weakness reproducible without storing fixtures.
//!
//! `BAKA_FUZZ_CASES=N` widens every family to N seeds. The committed defaults
//! keep CI quick; a local sweep trades time for a larger counterexample search.

use baka_core::{EngineOptions, Status};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }

    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.below((hi - lo + 1) as u64) as i64)
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.below((i + 1) as u64) as usize;
            items.swap(i, j);
        }
    }
}

fn word(rng: &mut Rng) -> String {
    let len = 3 + rng.below(6) as usize;
    (0..len)
        .map(|_| (b'a' + rng.below(26) as u8) as char)
        .collect()
}

fn encode(text: &str, shift: u8) -> String {
    text.chars()
        .map(|c| char::from_u32(c as u32 + shift as u32).expect("ascii"))
        .collect()
}

/// Rewrite an integer as a random equivalent arithmetic expression.
fn obf_int(rng: &mut Rng, value: i64) -> String {
    let a = rng.range(-40, 40);
    let b = rng.range(-40, 40);
    let c = a + b - value;
    match rng.below(3) {
        0 => format!("(({a} + {b}) - {c})"),
        1 => format!("(({a} - {c}) + {b})"),
        _ => format!("(({b} + {a}) - {c})"),
    }
}

struct Program {
    source: String,
    expected: String,
}

fn build(rng: &mut Rng, shape: usize) -> Program {
    let shift = 1 + rng.below(4) as u8;
    let mut states: Vec<usize> = (1..=3 + rng.below(4) as usize).collect();
    rng.shuffle(&mut states);
    // The dispatcher always starts at state 1.
    let entry = states.iter().position(|s| *s == 1).expect("state 1 exists");
    states.swap(0, entry);

    let mut source = String::new();
    source.push_str(&format!(
        "local function dec(s)\n  local out = {{}}\n  for i = 1, #s do\n    out[i] = string.char(string.byte(s, i) - {shift})\n  end\n  return table.concat(out)\nend\n\n"
    ));
    // Shapes 3 and 4 keep the dispatcher state in a fresh literal table; shape
    // 4 tests it directly in the conditions, shape 3 through a snapshot local.
    // Shape 5 reads the scalar state inside every handler.
    let table_state = shape == 3 || shape == 4;
    let direct_cell = shape == 4;
    if table_state {
        source.push_str("local state = { 1 }\n");
    } else {
        source.push_str("local state = 1\n");
    }
    source.push_str("local acc = 0\nlocal text = \"\"\n");
    source.push_str("if false then acc = acc + 999 end\nlocal unused = 321\n\n");
    if shape == 2 {
        source.push_str("do\n");
    }
    source.push_str("while true do\n");
    if table_state && !direct_cell {
        source.push_str("  local s = state[1]\n");
    }
    let state_read = if direct_cell {
        "state[1]"
    } else if table_state {
        "s"
    } else {
        "state"
    };
    let state_write = if table_state { "state[1]" } else { "state" };

    let mut expected_acc = 0i64;
    let mut expected_text = String::new();
    for (index, state) in states.iter().enumerate() {
        let keyword = if index == 0 { "if" } else { "elseif" };
        let add = rng.range(1, 50);
        expected_acc += add;
        source.push_str(&format!(
            "  {keyword} {state_read} == {state} then\n    acc = acc + {}\n",
            obf_int(rng, add)
        ));
        if shape == 5 {
            // The handler observes the dispatch state as a value.
            expected_acc += *state as i64;
            source.push_str("    acc = acc + state\n");
        }
        if rng.below(2) == 0 {
            let w = word(rng);
            source.push_str(&format!(
                "    text = text .. dec(\"{}\")\n",
                encode(&w, shift)
            ));
            expected_text.push_str(&w);
        }
        let last = index + 1 == states.len();
        if last && shape == 1 {
            // Termination through a break branch instead of the default.
            source.push_str("    break\n");
        } else {
            let next = states.get(index + 1).copied().unwrap_or(0);
            source.push_str(&format!("    {state_write} = {next}\n"));
        }
    }
    if shape == 2 {
        source.push_str("  else\n    break\n  end\nend\nend\n");
    } else {
        source.push_str("  else\n    break\n  end\nend\n");
    }
    source.push_str("return tostring(acc) .. \"|\" .. text\n");

    Program {
        source,
        expected: format!("{expected_acc}|{expected_text}"),
    }
}

/// A payload-shaped program: library aliases, a literal byte table, a decoder
/// with a constant key, and a load/loadstring wrapper around the result.
fn build_combined(rng: &mut Rng, variant: usize) -> Program {
    let text = word(rng);
    let key = 1 + rng.below(90) as i64;
    let suffix = ["!", "?", "#", "."][rng.below(4) as usize];
    let encoded: Vec<i64> = text.bytes().map(|b| (b as i64) ^ key).collect();

    let mut source = String::new();
    source.push_str("local S = string\nlocal T = table\nlocal chars = {\n");
    for (index, value) in encoded.iter().enumerate() {
        source.push_str(&format!("  [{}] = {},\n", index + 1, value));
    }
    source.push_str("}\n");
    if variant == 1 {
        let offset = rng.range(1, 40);
        source.push_str(&format!("local key = {} - {}\n", key + offset, offset));
    } else {
        source.push_str(&format!("local key = {key}\n"));
    }
    source.push_str(
        "local function dec()\n  local out = {}\n  for i = 1, #chars do\n    out[i] = S.char(bit32.bxor(chars[i], key))\n  end\n  return T.concat(out)\nend\n",
    );
    let loader = if variant == 2 { "loadstring" } else { "load" };
    source.push_str(&format!(
        "local f = {loader}(\"return ... .. '{suffix}'\")\nreturn f(dec())\n"
    ));

    Program {
        source,
        expected: format!("{text}{suffix}"),
    }
}

/// A buffer-backed payload: a captured Luau library alias decodes bytes that
/// live in a buffer created inside the decoder. The three variants exercise
/// `fromstring`, `create` + `writeu8`, and `readbits`.
fn build_buffer_payload(rng: &mut Rng, variant: usize) -> Program {
    let text = word(rng);
    let key = 1 + rng.below(90) as u8;
    let encoded: Vec<u8> = text.bytes().map(|b| b ^ key).collect();
    let escaped: String = encoded.iter().map(|b| format!("\\{:03}", b)).collect();

    let mut source = String::new();
    source.push_str("local B = buffer\nlocal S = string\nlocal T = table\n");
    source.push_str(&format!("local key = {key}\n"));
    source.push_str("local function dec()\n");
    match variant {
        0 | 2 => source.push_str(&format!("  local raw = B.fromstring(\"{escaped}\")\n")),
        _ => {
            source.push_str(&format!("  local raw = B.create({})\n", encoded.len()));
            for (index, byte) in encoded.iter().enumerate() {
                source.push_str(&format!("  B.writeu8(raw, {index}, {byte})\n"));
            }
        }
    }
    source.push_str("  local out = {}\n");
    source.push_str("  for i = 0, B.len(raw) - 1 do\n");
    let read = if variant == 2 {
        "B.readbits(raw, i * 8, 8)"
    } else {
        "B.readu8(raw, i)"
    };
    source.push_str(&format!(
        "    out[i + 1] = S.char(bit32.bxor({read}, key))\n"
    ));
    source.push_str("  end\n  return T.concat(out)\nend\nreturn dec()\n");

    Program {
        source,
        expected: text,
    }
}

/// A decoder that returns a fresh literal table. The call site reads one or
/// more entries, so rebuilding the table result is what exposes the payload.
/// The variants cover a flat array, a nested table, a table filled by a numeric
/// loop, string keys, a table returned beside a scalar and a table carrying a
/// literal `__index` metatable.
fn build_table_result_family(rng: &mut Rng, variant: usize) -> Program {
    let n = rng.range(1, 60);
    let add = rng.range(1, 40);
    let mut source = String::new();
    source.push_str("local function dec(n)\n");
    let expected = match variant {
        0 => {
            source.push_str(&format!("  return {{ n, n + {add} }}\nend\n"));
            source.push_str(&format!("local t = dec({n})\nreturn t[1] + t[2]\n"));
            n + n + add
        }
        1 => {
            source.push_str(&format!("  return {{ n, {{ n + {add} }} }}\nend\n"));
            source.push_str(&format!("local t = dec({n})\nreturn t[1] + t[2][1]\n"));
            n + n + add
        }
        2 => {
            source.push_str("  local out = {}\n");
            source.push_str(&format!(
                "  for i = 1, 3 do out[i] = n + i + {add} end\n"
            ));
            source.push_str("  return out\nend\n");
            source.push_str(&format!("local t = dec({n})\nreturn t[1] + t[3]\n"));
            n + 1 + add + n + 3 + add
        }
        3 => {
            let key = format!("k{}", word(rng));
            source.push_str(&format!(
                "  return {{ first = n, {key} = n + {add} }}\nend\n"
            ));
            source.push_str(&format!(
                "local t = dec({n})\nreturn t.first + t.{key}\n"
            ));
            n + n + add
        }
        5 => {
            source.push_str(&format!(
                "  return setmetatable({{ n }}, {{ __index = {{ extra = n + {add} }} }})\nend\n"
            ));
            source.push_str(&format!("local t = dec({n})\nreturn t[1] + t.extra\n"));
            n + n + add
        }
        _ => {
            source.push_str(&format!("  return {{ n }}, n + {add}\nend\n"));
            source.push_str(&format!(
                "local t, m = dec({n})\nreturn t[1] + m\n"
            ));
            n + n + add
        }
    };
    Program {
        source,
        expected: expected.to_string(),
    }
}

/// Dispatchers whose state is a string, a boolean, or a table cell tested by
/// the loop condition itself or through a snapshot local. These shapes appear
/// in real flattened scripts and exercise the generalized state machine
/// recovery, including a handler that reads the dispatch state.
fn build_state_family(rng: &mut Rng, variant: usize) -> Program {

    // Variants 7, 8 and 9 track their own accumulator parity, visit order or
    // an early return, so they are generated by separate functions.
    if variant == 7 {
        return build_state_conditional_family(rng);
    }
    if variant == 8 {
        return build_state_fork_family(rng);
    }
    if variant == 9 {
        return build_state_guarded_return_family(rng);
    }
    let shift = 1 + rng.below(4) as u8;
    let count = 2 + rng.below(4) as usize;
    let mut source = String::new();
    source.push_str(&format!(
        "local function dec(s)\n  local out = {{}}\n  for i = 1, #s do\n    out[i] = string.char(string.byte(s, i) - {shift})\n  end\n  return table.concat(out)\nend\n\n"
    ));
    let mut expected_acc = 0i64;
    let mut expected_text = String::new();

    let mut payload = |source: &mut String, rng: &mut Rng, indent: &str| {
        let add = rng.range(1, 50);
        expected_acc += add;
        source.push_str(&format!("{indent}acc = acc + {}\n", obf_int(rng, add)));
        if rng.below(2) == 0 {
            let w = word(rng);
            source.push_str(&format!(
                "{indent}text = text .. dec(\"{}\")\n",
                encode(&w, shift)
            ));
            expected_text.push_str(&w);
        }
    };

    match variant {
        0 => {
            // String states routed through a literal transition map with the
            // update kept after the branch chain.
            source.push_str("local next_state = {");
            for i in 0..count {
                let from = format!("s{}", i + 1);
                let to = if i + 1 == count {
                    "done".to_string()
                } else {
                    format!("s{}", i + 2)
                };
                source.push_str(&format!(" {from} = \"{to}\","));
            }
            source.push_str(" }\nlocal state = \"s1\"\nlocal acc = 0\nlocal text = \"\"\n");
            source.push_str("while state ~= \"done\" do\n");
            for i in 0..count {
                let keyword = if i == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} state == \"s{}\" then\n", i + 1));
                payload(&mut source, rng, "    ");
            }
            source.push_str("  end\n  state = next_state[state]\nend\n");
        }
        1 => {
            // A boolean state with a single dispatch branch and a default stop.
            source.push_str("local state = true\nlocal acc = 0\nlocal text = \"\"\n");
            source.push_str("while state ~= false do\n  if state == true then\n");
            payload(&mut source, rng, "    ");
            source.push_str("    state = false\n  else\n    break\n  end\nend\n");
        }
        5 => {
            // A binary-search jump table: the dispatch state is split into
            // ranges by `<=` tests and every leaf stores the next state. This
            // is how a compiled switch lowers when it is not an equality chain.
            let mut states: Vec<usize> = (1..=count).collect();
            rng.shuffle(&mut states);
            let entry = states.iter().position(|s| *s == 1).expect("state 1");
            states.swap(0, entry);
            let mut next_of = vec![0usize; count + 1];
            for (index, state) in states.iter().enumerate() {
                next_of[*state] = states.get(index + 1).copied().unwrap_or(0);
            }
            // Payloads are generated in visit order so the recorded text is
            // appended in the order the loop appends it.
            let mut payloads: Vec<String> = vec![String::new(); count + 1];
            for state in &states {
                let mut text = String::new();
                payload(&mut text, rng, "");
                payloads[*state] = text;
            }
            source.push_str(&format!(
                "local state = {{ {} }}\nlocal acc = 0\nlocal text = \"\"\n",
                states[0]
            ));
            source.push_str("while state[1] ~= 0 do\n  local s = state[1]\n");
            let keys: Vec<usize> = (1..=count).collect();
            emit_range_tree(&keys, 1, &mut source, "s", "state[1]", &payloads, &next_of);
            source.push_str("end\n");
        }
        6 => {
            // The same binary-search jump table over a scalar state that is
            // declared next to unrelated locals, so the reader has to take the
            // seed from its own position in the declaration. The state leaves
            // through an explicit zero arm instead of a loop condition.
            let mut states: Vec<usize> = (1..=count).collect();
            rng.shuffle(&mut states);
            let entry = states.iter().position(|s| *s == 1).expect("state 1");
            states.swap(0, entry);
            let mut next_of = vec![0usize; count + 1];
            for (index, state) in states.iter().enumerate() {
                next_of[*state] = states.get(index + 1).copied().unwrap_or(0);
            }
            let mut payloads: Vec<String> = vec![String::new(); count + 1];
            for state in &states {
                let mut text = String::new();
                payload(&mut text, rng, "");
                payloads[*state] = text;
            }
            source.push_str(&format!(
                "local marker, state, name = \"m\", {}, \"n\"\nlocal acc = 0\nlocal text = \"\"\n",
                states[0]
            ));
            source.push_str("while true do\n  if state <= 0 then\n    break\n  else\n");
            let keys: Vec<usize> = (1..=count).collect();
            emit_range_tree(&keys, 2, &mut source, "state", "state", &payloads, &next_of);
            source.push_str("  end\nend\n");
        }
        _ => {
            // Variants 2, 3 and 4 share this generator, and it is the fallback
            // for any other value: a fresh literal table holds the state, and
            // the loop condition reads the cell directly, its snapshot local,
            // or the repeat condition.
            let mut states: Vec<usize> = (1..=count).collect();
            rng.shuffle(&mut states);
            let entry = states.iter().position(|s| *s == 1).expect("state 1");
            states.swap(0, entry);
            let direct = variant == 2;
            // Variant 4 reads the state through a per-iteration snapshot
            // local, which the unflatten pass substitutes with the branch key.
            // The accumulated state stays separate because `payload` holds a
            // mutable borrow of `expected_acc` until the loop ends.
            let snapshot = variant == 4;
            let mut snapshot_acc = 0i64;
            source.push_str("local state = { 1 }\nlocal acc = 0\nlocal text = \"\"\n");
            if direct || snapshot {
                source.push_str("while state[1] ~= 0 do\n");
                if snapshot {
                    source.push_str("  local s = state[1]\n");
                }
            } else {
                source.push_str("repeat\n");
            }
            for (index, state) in states.iter().enumerate() {
                let keyword = if index == 0 { "if" } else { "elseif" };
                if snapshot {
                    source.push_str(&format!("  {keyword} s == {state} then\n"));
                } else {
                    source.push_str(&format!("  {keyword} state[1] == {state} then\n"));
                }
                payload(&mut source, rng, "    ");
                if snapshot {
                    // The handler observes the dispatch state as a value.
                    snapshot_acc += *state as i64;
                    source.push_str("    acc = acc + s\n");
                }
                let next = states.get(index + 1).copied().unwrap_or(0);
                source.push_str(&format!("    state[1] = {next}\n"));
            }
            if direct || snapshot {
                source.push_str("end\nend\n");
            } else {
                source.push_str("end\nuntil state[1] == 0\n");
            }
            expected_acc += snapshot_acc;
        }
    }

    source.push_str("return tostring(acc) .. \"|\" .. text\n");
    Program {
        source,
        expected: format!("{expected_acc}|{expected_text}"),
    }
}

/// A direct cell dispatcher whose arms end with a conditional update: every
/// path stores the same next state, while the accumulator changes only on the
/// path the condition selects.
///
/// The condition reads the accumulated value, so across a run both the `then`
/// and the `else` effect execute. Half of the arms do their work on the path
/// that is taken when the test holds, half on the other path, so the recovery
/// must keep a two-branch conditional and also negate a branch that held only
/// its store.
fn build_state_conditional_family(rng: &mut Rng) -> Program {
    let shift = 1 + rng.below(4) as u8;
    let count = 2 + rng.below(4) as usize;
    let mut states: Vec<usize> = (1..=count).collect();
    rng.shuffle(&mut states);
    let entry = states.iter().position(|s| *s == 1).expect("state 1");
    states.swap(0, entry);
    let mut source = String::new();
    source.push_str(&format!(
        "local function dec(s)\n  local out = {{}}\n  for i = 1, #s do\n    out[i] = string.char(string.byte(s, i) - {shift})\n  end\n  return table.concat(out)\nend\n\n"
    ));
    source.push_str("local state = { 1 }\nlocal acc = 0\nlocal text = \"\"\n");
    source.push_str("while state[1] ~= 0 do\n");
    let mut expected_acc = 0i64;
    let mut expected_text = String::new();
    for (index, state) in states.iter().enumerate() {
        let keyword = if index == 0 { "if" } else { "elseif" };
        source.push_str(&format!("  {keyword} state[1] == {state} then\n"));
        // The payload always changes the accumulator, so the parity test in
        // the conditional varies from arm to arm and across a run.
        let add = rng.range(1, 50);
        expected_acc += add;
        source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, add)));
        if rng.below(2) == 0 {
            let w = word(rng);
            source.push_str(&format!(
                "    text = text .. dec(\"{}\")\n",
                encode(&w, shift)
            ));
            expected_text.push_str(&w);
        }
        let next = states.get(index + 1).copied().unwrap_or(0);
        let effect = rng.range(1, 50);
        // Which path carries the effect alternates, and whether that path is
        // actually taken follows from the parity of the accumulator.
        let on_then = rng.below(2) == 0;
        let runs_on_then = expected_acc % 2 == 0;
        if on_then == runs_on_then {
            expected_acc += effect;
        }
        let effect_expr = obf_int(rng, effect);
        if on_then {
            source.push_str(&format!(
                "    if acc % 2 == 0 then\n      acc = acc + {effect_expr}\n      state[1] = {next}\n    else\n      state[1] = {next}\n    end\n"
            ));
        } else {
            source.push_str(&format!(
                "    if acc % 2 == 0 then\n      state[1] = {next}\n    else\n      acc = acc + {effect_expr}\n      state[1] = {next}\n    end\n"
            ));
        }
    }
    source.push_str("end\nend\n");
    source.push_str("return tostring(acc) .. \"|\" .. text\n");
    Program {
        source,
        expected: format!("{expected_acc}|{expected_text}"),
    }
}

/// A direct cell dispatcher whose entry arm forks. The two paths run one arm
/// each, rejoin at state 4 and continue through the shared tail. The condition
/// reads the accumulator parity, so it is a real runtime test before the trace
/// and a literal fact after the dispatcher has been reconstructed.
fn build_state_fork_family(rng: &mut Rng) -> Program {
    let shift = 1 + rng.below(4) as u8;
    // 1 (fork) -> 2 or 3 -> 4 ... -> 0
    let count = 4 + rng.below(3) as usize;
    let mut source = String::new();
    source.push_str(&format!(
        r#"local function dec(s)
  local out = {{}}
  for i = 1, #s do
    out[i] = string.char(string.byte(s, i) - {shift})
  end
  return table.concat(out)
end

"#
    ));
    source.push_str(
        r#"local state = { 1 }
local acc = 0
local text = ""
while state[1] ~= 0 do
  local s = state[1]
"#,
    );
    // Generate every arm's payload up front. Only the arms on the selected
    // path run, so the expected value is accumulated from the visit order, not
    // from the source order.
    let mut adds = Vec::new();
    let mut words: Vec<Option<String>> = Vec::new();
    let mut payloads: Vec<String> = Vec::new();
    for _ in 1..=count {
        let add = rng.range(1, 50);
        adds.push(add);
        let mut payload = format!(
            r#"    acc = acc + {}
"#,
            obf_int(rng, add)
        );
        let word = if rng.below(2) == 0 {
            let w = word(rng);
            payload.push_str(&format!(
                r#"    text = text .. dec("{}")
"#,
                encode(&w, shift)
            ));
            Some(w)
        } else {
            None
        };
        words.push(word);
        payloads.push(payload);
    }
    for state in 1..=count {
        let keyword = if state == 1 { "if" } else { "elseif" };
        source.push_str(&format!(
            r#"  {keyword} s == {state} then
"#
        ));
        source.push_str(&payloads[state - 1]);
        if state == 1 {
            source.push_str(
                r#"    if acc % 2 == 0 then
      state[1] = 2
    else
      state[1] = 3
    end
"#,
            );
        } else if state == 2 || state == 3 {
            // Both fork paths rejoin at the shared tail.
            source.push_str(
                r#"    state[1] = 4
"#,
            );
        } else {
            let next = if state == count { 0 } else { state + 1 };
            source.push_str(&format!(
                r#"    state[1] = {next}
"#
            ));
        }
    }
    source.push_str(
        r#"  end
end
"#,
    );
    source.push_str(
        r#"return tostring(acc) .. "|" .. text
"#,
    );
    let fork_to = if adds[0] % 2 == 0 { 2 } else { 3 };
    let mut visit = vec![1, fork_to];
    visit.extend(4..=count);
    let mut expected_acc = 0i64;
    let mut expected_text = String::new();
    for state in visit {
        expected_acc += adds[state - 1];
        if let Some(word) = &words[state - 1] {
            expected_text.push_str(word);
        }
    }
    Program {
        source,
        expected: format!("{expected_acc}|{expected_text}"),
    }
}
/// A dispatcher whose entry arm may leave the enclosing function before its
/// state store. The guarded `return` must be emitted at the same position: the
/// `true` call returns the early value, the `false` call runs the whole chain
/// and returns the accumulated text. A trace that dropped the guard or moved
/// it after the arm would change one of the two results.
fn build_state_guarded_return_family(rng: &mut Rng) -> Program {
    let shift = 1 + rng.below(4) as u8;
    let count = 2 + rng.below(4) as usize;
    let mut source = String::new();
    source.push_str(&format!(
        "local function dec(s)\n  local out = {{}}\n  for i = 1, #s do\n    out[i] = string.char(string.byte(s, i) - {shift})\n  end\n  return table.concat(out)\nend\n\n"
    ));
    source.push_str("local function go(flag)\n  local out = \"\"\n  local pc = 1\n  while pc ~= 0 do\n");
    source.push_str("    if pc == 1 then\n      if flag then return \"early:\" .. out end\n");
    let mut expected = String::new();
    let mut payload = |source: &mut String, expected: &mut String, indent: &str| {
        let w = word(rng);
        source.push_str(&format!(
            "{indent}out = out .. dec(\"{}\")\n",
            encode(&w, shift)
        ));
        expected.push_str(&w);
    };
    payload(&mut source, &mut expected, "      ");
    source.push_str("      pc = 2\n");
    for state in 2..=count + 1 {
        source.push_str(&format!("    elseif pc == {state} then\n"));
        payload(&mut source, &mut expected, "      ");
        let next = if state == count + 1 { 0 } else { state + 1 };
        source.push_str(&format!("      pc = {next}\n"));
    }
    source.push_str("    end\n  end\n  return out\nend\n");
    source.push_str("return go(true) .. \"|\" .. go(false)\n");
    Program {
        source,
        expected: format!("early:|{expected}"),
    }
}

/// A two-variable dispatcher: a control flag guards the loop while a separate
/// state local selects the arm. Every write of the flag is the trailing falsy
/// statement of its block, so the loop is plain control flow and both locals
/// disappear with the sequence they selected.
///
/// The flag starts at a random truthy literal and the exit stores `false` or
/// `nil`; the state order is shuffled so the arms are not in visit order. One
/// variant exits through the default arm, one through a `break` and leaves the
/// flag untouched.
fn build_flag_family(rng: &mut Rng) -> Program {
    let shift = 1 + rng.below(4) as u8;
    let count = 2 + rng.below(4) as usize;
    let variant = rng.below(3);
    let mut states: Vec<usize> = (1..=count).collect();
    rng.shuffle(&mut states);
    let entry = states.iter().position(|s| *s == 1).expect("state 1");
    states.swap(0, entry);
    // The arms are emitted in a third order, so their textual sequence is
    // independent of the states the dispatcher actually visits.
    let mut next_of = vec![0usize; count + 1];
    for (index, s) in states.iter().enumerate() {
        next_of[*s] = states.get(index + 1).copied().unwrap_or(0);
    }
    let mut arm_order = states.clone();
    rng.shuffle(&mut arm_order);
    let flag = if rng.below(2) == 0 { "alive" } else { "running" };
    let state = if rng.below(2) == 0 { "pc" } else { "step" };
    let start_flag = match rng.below(3) {
        0 => "true",
        1 => "1",
        _ => "\"yes\"",
    };
    let stop_flag = if rng.below(2) == 0 { "false" } else { "nil" };

    let mut source = String::new();
    source.push_str(&format!(
        "local function dec(s)\n  local out = {{}}\n  for i = 1, #s do\n    out[i] = string.char(string.byte(s, i) - {shift})\n  end\n  return table.concat(out)\nend\n\n"
    ));
    let mut expected_acc = 0i64;
    let mut expected_text = String::new();
    let mut payload = |source: &mut String, rng: &mut Rng, indent: &str| {
        let add = rng.range(1, 50);
        expected_acc += add;
        source.push_str(&format!("{indent}acc = acc + {}\n", obf_int(rng, add)));
        if rng.below(2) == 0 {
            let w = word(rng);
            source.push_str(&format!(
                "{indent}text = text .. dec(\"{}\")\n",
                encode(&w, shift)
            ));
            expected_text.push_str(&w);
        }
    };
    // The payloads are generated in visit order and stored per state, because
    // the emitted arms appear in a shuffled order while the expected text is
    // appended in the order the dispatcher actually visits.
    let arm_states: &[usize] = if variant == 1 {
        &states[..count - 1]
    } else {
        &states[..]
    };
    let mut payloads: Vec<String> = vec![String::new(); count + 1];
    for s in arm_states {
        let mut body = String::new();
        payload(&mut body, rng, "");
        payloads[*s] = body;
    }
    let mut default_payload = String::new();
    if variant == 1 {
        payload(&mut default_payload, rng, "");
    }
    let push_payload = |source: &mut String, body: &str, indent: &str| {
        for line in body.lines() {
            source.push_str(indent);
            source.push_str(line);
            source.push('\n');
        }
    };

    if rng.below(2) == 0 {
        source.push_str(&format!("local {flag}, {state} = {start_flag}, {}\n", states[0]));
    } else {
        source.push_str(&format!("local {flag} = {start_flag}\nlocal {state} = {}\n", states[0]));
    }
    source.push_str("local acc = 0\nlocal text = \"\"\n");
    source.push_str(&format!("while {flag} do\n"));

    match variant {
        0 => {
            // Every arm stores its successor and the arm of the final visit
            // state clears the flag.
            for (index, s) in arm_order.iter().enumerate() {
                let keyword = if index == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} {state} == {s} then\n"));
                push_payload(&mut source, &payloads[*s], "    ");
                if next_of[*s] == 0 {
                    source.push_str(&format!("    {flag} = {stop_flag}\n"));
                } else {
                    source.push_str(&format!("    {state} = {}\n", next_of[*s]));
                }
            }
            source.push_str("  end\n");
        }
        1 => {
            // The final visit state has no branch, so it reaches the default
            // arm, which clears the flag after its own work.
            let mut branch_order = states[..count - 1].to_vec();
            rng.shuffle(&mut branch_order);
            for (index, s) in branch_order.iter().enumerate() {
                let keyword = if index == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} {state} == {s} then\n"));
                push_payload(&mut source, &payloads[*s], "    ");
                source.push_str(&format!("    {state} = {}\n", next_of[*s]));
            }
            source.push_str("  else\n");
            push_payload(&mut source, &default_payload, "    ");
            source.push_str(&format!("    {flag} = {stop_flag}\n"));
            source.push_str("  end\n");
        }
        _ => {
            // The flag is never stored; a break after the final arm's work is
            // the only loop exit.
            for (index, s) in arm_order.iter().enumerate() {
                let keyword = if index == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} {state} == {s} then\n"));
                push_payload(&mut source, &payloads[*s], "    ");
                if next_of[*s] == 0 {
                    source.push_str("    break\n");
                } else {
                    source.push_str(&format!("    {state} = {}\n", next_of[*s]));
                }
            }
            source.push_str("  end\n");
        }
    }
    source.push_str("end\n");
    source.push_str("return tostring(acc) .. \"|\" .. text\n");
    Program {
        source,
        expected: format!("{expected_acc}|{expected_text}"),
    }
}

/// Emit a balanced binary-search dispatch over `keys`, the sorted state
/// values. `test` is the expression the comparisons read and `target` is the
/// place the successor is stored; they differ when the loop keeps the state in
/// a snapshot local but the table cell is the real cell.
fn emit_range_tree(
    keys: &[usize],
    depth: usize,
    out: &mut String,
    test: &str,
    target: &str,
    payloads: &[String],
    next_of: &[usize],
) {
    let indent = "  ".repeat(depth);
    if keys.len() == 1 {
        let state = keys[0];
        for line in payloads[state].lines() {
            out.push_str(&indent);
            out.push_str(line);
            out.push('\n');
        }
        out.push_str(&format!("{indent}{target} = {}\n", next_of[state]));
        return;
    }
    let mid = keys.len() / 2;
    out.push_str(&format!("{indent}if {test} <= {} then\n", keys[mid - 1]));
    emit_range_tree(&keys[..mid], depth + 1, out, test, target, payloads, next_of);
    out.push_str(&format!("{indent}else\n"));
    emit_range_tree(&keys[mid..], depth + 1, out, test, target, payloads, next_of);
    out.push_str(&format!("{indent}end\n"));
}

/// Structural obfuscation shapes: goto loops, guard dispatchers, nested
/// guards, handler tables, dead tables and library calls with literal tables.
/// These exercise the recovery passes directly, so whole-program evaluation is
/// disabled by the caller and the output has to be structurally folded.
fn build_structural_family(rng: &mut Rng, variant: usize) -> Program {
    let mut source = String::new();
    let expected;
    match variant {
        0 => {
            // A backward goto with a conditional edge at the end of the body.
            let limit = 2 + rng.below(4) as i64;
            let step = rng.range(1, 40);
            source.push_str("local x = 0\nlocal acc = 0\n::again::\nx = x + 1\n");
            source.push_str(&format!("acc = acc + {}\n", obf_int(rng, step)));
            source.push_str(&format!("if x < {limit} then goto again end\n"));
            source.push_str("return tostring(acc)\n");
            expected = (step * limit).to_string();
        }
        1 => {
            // A while-true dispatcher whose exit test trails the branch chain.
            let count = 2 + rng.below(4) as usize;
            let suffix = word(rng);
            source.push_str("local state = 1\nlocal out = \"\"\nwhile true do\n");
            for i in 0..count {
                let keyword = if i == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} state == {} then\n", i + 1));
                if i == 0 {
                    source.push_str(&format!("    out = out .. \"{suffix}\"\n"));
                } else {
                    source.push_str(&format!("    out = out .. \"{}\"\n", i));
                }
                let next = if i + 1 == count { 0 } else { i + 2 };
                source.push_str(&format!("    state = {next}\n"));
            }
            source.push_str("  end\n  if state == 0 then break end\nend\nreturn out\n");
            let mut text = String::from(&suffix);
            for i in 1..count {
                text.push_str(&i.to_string());
            }
            expected = text;
        }
        2 => {
            // Every branch is wrapped in a redundant state guard.
            let count = 2 + rng.below(3) as usize;
            let mut text = String::new();
            source.push_str("local state = 1\nlocal out = \"\"\nwhile state ~= 0 do\n");
            for i in 0..count {
                let keyword = if i == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} state == {} then\n", i + 1));
                source.push_str(&format!("    do\n      if state == {} then\n", i + 1));
                let piece = word(rng);
                text.push_str(&piece);
                source.push_str(&format!("        out = out .. \"{piece}\"\n"));
                let next = if i + 1 == count { 0 } else { i + 2 };
                source.push_str(&format!("        state = {next}\n      end\n    end\n"));
            }
            source.push_str("  end\nend\nreturn out\n");
            expected = text;
        }
        3 => {
            // A dispatch table of closures, each advancing the shared state.
            let count = 2 + rng.below(4) as usize;
            let mut acc = 0i64;
            source.push_str("local acc = 0\nlocal state = 1\nlocal handlers = {\n");
            for i in 0..count {
                let add = rng.range(1, 50);
                acc += add;
                let next = if i + 1 == count { 0 } else { i + 2 };
                source.push_str(&format!(
                    "  [{}] = function() acc = acc + {} state = {next} end,\n",
                    i + 1,
                    obf_int(rng, add)
                ));
            }
            source.push_str("}\nwhile state ~= 0 do handlers[state]() end\nreturn tostring(acc)\n");
            expected = acc.to_string();
        }
        21 => {
            // A dispatch table of closures installed into a field of a fresh
            // local table, the shape a VM environment object takes.
            let count = 2 + rng.below(4) as usize;
            let mut acc = 0i64;
            source.push_str("local acc = 0\nlocal state = 1\nlocal env = {}\nenv.handlers = {\n");
            for i in 0..count {
                let add = rng.range(1, 50);
                acc += add;
                let next = if i + 1 == count { 0 } else { i + 2 };
                source.push_str(&format!(
                    "  [{}] = function() acc = acc + {} state = {next} end,\n",
                    i + 1,
                    obf_int(rng, add)
                ));
            }
            source.push_str("}\nwhile state ~= 0 do env.handlers[state]() end\nreturn tostring(acc)\n");
            expected = acc.to_string();
        }
        4 => {
            // A literal table that is filled but never read must disappear.
            let value = rng.range(-90, 90);
            let acc = rng.range(1, 90);
            source.push_str("local junk = {}\n");
            source.push_str(&format!("junk[1] = {}\n", obf_int(rng, value)));
            source.push_str(&format!("junk.key = {value}\n"));
            source.push_str("local acc = 0\n");
            source.push_str(&format!("acc = acc + {}\n", obf_int(rng, acc)));
            source.push_str("return tostring(acc)\n");
            expected = acc.to_string();
        }
        5 => {
            // A gsub map is a pure read-only call. The map may be a
            // constructor or filled by literal-key stores, and a second name
            // may alias it.
            let alphabet = ['a', 'b', 'c', 'd'];
            let mut mappings: Vec<(char, char)> = Vec::new();
            for c in alphabet {
                if rng.below(2) == 0 {
                    continue;
                }
                mappings.push((c, (b'A' + rng.below(26) as u8) as char));
            }
            // Keep at least one mapping so the call is not a no-op.
            if mappings.is_empty() {
                mappings.push(('a', 'Z'));
            }
            let encoded: String = mappings.iter().map(|(c, _)| *c).collect();
            let text: String = mappings.iter().map(|(_, to)| *to).collect();
            if rng.below(2) == 0 {
                source.push_str("local map = {}\n");
                for (c, to) in &mappings {
                    source.push_str(&format!("map[\"{c}\"] = \"{to}\"\n"));
                }
            } else {
                let mut map = String::new();
                for (c, to) in &mappings {
                    map.push_str(&format!(" {c} = \"{to}\","));
                }
                source.push_str(&format!("local map = {{{map} }}\n"));
            }
            let table = if rng.below(2) == 0 {
                source.push_str("local alias = map\n");
                "alias"
            } else {
                "map"
            };
            source.push_str(&format!(
                "local out, count = (\"{encoded}\"):gsub(\".\", {table})\n"
            ));
            source.push_str("return out .. \"|\" .. count\n");
            expected = format!("{text}|{}", mappings.len());
        }
        6 => {
            // table.concat over a literal array is a pure read-only call.
            let parts = [word(rng), word(rng), word(rng)];
            source.push_str("local parts = {\n");
            for part in &parts {
                source.push_str(&format!("  \"{part}\",\n"));
            }
            source.push_str("}\nlocal out = table.concat(parts, \"-\")\nreturn out\n");
            expected = parts.join("-");
        }
        7 => {
            // A tiny literal bytecode interpreter: a while loop over an op
            // table with a literal counter. Bounded while unrolling exposes
            // each iteration, then the table and branch chain fold away.
            let count = 3 + rng.below(3) as usize;
            let mut ops: Vec<usize> = (1..=4).collect();
            rng.shuffle(&mut ops);
            ops.truncate(count);
            let add = rng.range(1, 30);
            let mul = rng.range(2, 4);
            let sub = rng.range(1, 10);
            let mut acc = 0i64;
            source.push_str("local ops = {");
            for op in &ops {
                source.push_str(&format!(" {op},"));
            }
            source.push_str(" }\nlocal pc = 1\nlocal acc = 0\n");
            source.push_str(&format!("while pc <= {count} do\n  local op = ops[pc]\n"));
            for op in 1..=4 {
                let keyword = if op == 1 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} op == {op} then\n"));
                let effect = match op {
                    1 => "acc = acc + ".to_string() + &add.to_string(),
                    2 => "acc = acc * ".to_string() + &mul.to_string(),
                    3 => "acc = acc - ".to_string() + &sub.to_string(),
                    _ => "acc = acc + 2".to_string(),
                };
                source.push_str(&format!("    {effect}\n"));
            }
            source.push_str("  end\n  pc = pc + 1\nend\nreturn tostring(acc)\n");
            for op in &ops {
                match op {
                    1 => acc += add,
                    2 => acc *= mul,
                    3 => acc -= sub,
                    _ => acc += 2,
                }
            }
            expected = acc.to_string();
        }
        8 => {
            // A pure function callback passed to string.gsub. The callback
            // closes over one literal shift and must be evaluated in the
            // sandbox by the library itself.
            let text = word(rng);
            let shift = 1 + rng.below(4) as u8;
            let encoded = encode(&text, shift);
            source.push_str(&format!("local shift = {shift}\n"));
            source.push_str(
                "local function dec(c)\n  return string.char(string.byte(c) - shift)\nend\n",
            );
            source.push_str(&format!(
                "local out, count = (\"{encoded}\"):gsub(\".\", dec)\n"
            ));
            source.push_str("return out .. \"|\" .. count\n");
            expected = format!("{}|{}", text, text.len());
        }
        10 => {
            // A repeat/until loop whose post-body condition tests a proven
            // literal counter. The body must run once even when the condition
            // would already be true before it.
            let count = 2 + rng.below(9) as usize;
            let step = rng.range(1, 5) as i64;
            let base = rng.range(0, 20) as i64;
            let bound = base + count as i64 * step;
            let mut acc = 0i64;
            for k in 0..count {
                acc += base + (k as i64 + 1) * step;
            }
            source.push_str(&format!("local i = {base}\nlocal acc = 0\nrepeat\n"));
            source.push_str(&format!("  i = i + {step}\n  acc = acc + i\n"));
            source.push_str(&format!("until i >= {bound}\nreturn tostring(acc)\n"));
            expected = acc.to_string();
        }
        12 => {
            // An ordered ipairs walk over a frozen literal array. The loop is
            // expanded and each element concatenated into one literal.
            let count = 3 + rng.below(6) as usize;
            let parts: Vec<String> = (0..count).map(|_| word(rng)).collect();
            let expected_text = parts.concat();
            source.push_str("local parts = {");
            for part in &parts {
                source.push_str(&format!(" \"{part}\","));
            }
            source.push_str(" }\nlocal out = \"\"\nfor _, part in ipairs(parts) do\n");
            source.push_str("  out = out .. part\nend\nreturn out\n");
            expected = expected_text;
        }
        11 => {
            // A payload builder longer than the plain 16-iteration budget.
            // Its only call is a pure library member, so the extended budget
            // applies and every byte folds into an index write.
            let count = 20 + rng.below(11) as usize;
            let bytes: Vec<u8> = (0..count).map(|_| rng.range(65, 90) as u8).collect();
            let expected_text: String = bytes.iter().map(|b| *b as char).collect();
            source.push_str("local data = {");
            for b in &bytes {
                source.push_str(&format!(" {b},"));
            }
            source.push_str(" }\nlocal out = {}\nfor i = 1, #data do\n");
            source.push_str("  out[i] = string.char(data[i])\nend\n");
            source.push_str("return table.concat(out)\n");
            expected = expected_text;
        }
        13 => {
            // A dispatcher whose state transition is routed through a pure
            // literal helper closure instead of a direct assignment.
            let count = 2 + rng.below(3) as usize;
            let mut adds = Vec::new();
            source.push_str("local function next_of(s)\n");
            for i in 0..count {
                let next = if i + 1 == count { 0 } else { i + 2 };
                source.push_str(&format!("  if s == {} then return {next} end\n", i + 1));
                adds.push(rng.range(1, 50));
            }
            source.push_str("  return 0\nend\nlocal state = 1\nlocal acc = 0\nwhile state ~= 0 do\n");
            for i in 0..count {
                let keyword = if i == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} state == {} then\n", i + 1));
                source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, adds[i])));
            }
            source.push_str("  end\n  state = next_of(state)\nend\nreturn tostring(acc)\n");
            expected = adds.iter().sum::<i64>().to_string();
        }
        14 => {
            // A transition helper that is itself a `while true` dispatcher
            // returning a literal state. Every outer state is visited in turn.
            let count = 2 + rng.below(3) as usize;
            let mut adds = Vec::new();
            source.push_str("local function advance(s)\n  while true do\n");
            for i in 0..count {
                let next = if i + 1 == count { 0 } else { i + 2 };
                source.push_str(&format!("    if s == {} then return {next} end\n", i + 1));
                adds.push(rng.range(1, 50));
            }
            source.push_str("  end\nend\nlocal state = 1\nlocal acc = 0\nwhile state ~= 0 do\n");
            for i in 0..count {
                let keyword = if i == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} state == {} then\n", i + 1));
                source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, adds[i])));
            }
            source.push_str("  end\n  state = advance(state)\nend\nreturn tostring(acc)\n");
            expected = adds.iter().sum::<i64>().to_string();
        }
        15 => {
            // A transition helper that runs its own literal state machine to an
            // exit state and returns the final state. The outer loop therefore
            // takes one step per helper call and only its entry branch runs.
            let count = 2 + rng.below(3) as usize;
            let add = rng.range(1, 50);
            source.push_str("local function advance(s)\n  while s ~= 0 do\n");
            for i in 0..count {
                let next = if i + 1 == count { 0 } else { i + 2 };
                let keyword = if i == 0 { "if" } else { "elseif" };
                source.push_str(&format!("    {keyword} s == {} then s = {next}\n", i + 1));
            }
            source.push_str("  end\n  end\n  return s\nend\nlocal state = 1\nlocal acc = 0\nwhile state ~= 0 do\n");
            for i in 0..count {
                let keyword = if i == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} state == {} then\n", i + 1));
                source.push_str(&format!("    acc = acc + {}\n", if i == 0 { add } else { rng.range(51, 90) }));
            }
            source.push_str("  end\n  state = advance(state)\nend\nreturn tostring(acc)\n");
            expected = add.to_string();
        }
        16 => {
            // A transition helper that runs a table-driven literal state
            // machine to the exit state.
            let count = 2 + rng.below(3) as usize;
            let add = rng.range(1, 50);
            source.push_str("local function advance(s)\n  local next_state = {");
            for i in 0..count {
                let next = if i + 1 == count { 0 } else { i + 2 };
                source.push_str(&format!(" [{}] = {},", i + 1, next));
            }
            source.push_str(" }\n  while s ~= 0 do\n    s = next_state[s]\n  end\n  return s\nend\n");
            source.push_str("local state = 1\nlocal acc = 0\nwhile state ~= 0 do\n");
            for i in 0..count {
                let keyword = if i == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} state == {} then\n", i + 1));
                source.push_str(&format!("    acc = acc + {}\n", if i == 0 { add } else { rng.range(51, 90) }));
            }
            source.push_str("  end\n  state = advance(state)\nend\nreturn tostring(acc)\n");
            expected = add.to_string();
        }
        17 => {
            // A helper that returns the value plus a discarded key. The single
            // assignment target truncates the call, so the helper inlines to
            // the computed value and the key disappears.
            let base = rng.range(1, 60) as i64;
            let add = rng.range(1, 40) as i64;
            source.push_str(&format!(
                "local function split(value, key)\n  return value + {add}, key\nend\nlocal result = split({base}, \"unused\")\nreturn tostring(result)\n"
            ));
            expected = (base + add).to_string();
        }
        18 => {
            // A helper whose two values both reach the assignment. The call is
            // not truncated, so the inliner has to splice both returns.
            let base = rng.range(1, 60) as i64;
            let add = rng.range(1, 40) as i64;
            let tag = format!("t{}", rng.range(1, 999));
            source.push_str(&format!(
                "local function pair(value, label)\n  return value + {add}, label\nend\nlocal first, second = pair({base}, \"{tag}\")\nreturn tostring(first) .. \":\" .. second\n"
            ));
            expected = format!("{}:{tag}", base + add);
        }
        19 => {
            // The outer helper receives the inner one as a parameter, so the
            // outer closure captures nothing and can be inlined. Its last
            // return expression is a call, which must keep expanding.
            let base = rng.range(1, 60) as i64;
            source.push_str(&format!(
                "local function inner()\n  return 7, 9\nend\nlocal function outer(f)\n  return {base}, f()\nend\nlocal a, b, c = outer(inner)\nreturn tostring(a) .. \":\" .. tostring(b) .. \":\" .. tostring(c)\n"
            ));
            expected = format!("{base}:7:9");
        }
        20 => {
            // A transition helper whose body does real work before returning
            // the literal next state. The loop is linearised, but the call has
            // to survive and run once per visited state so its effect stays
            // observable.
            let count = 2 + rng.below(3) as usize;
            let mut adds = Vec::new();
            let mut markers = String::new();
            source.push_str("local trace = \"\"\nlocal function step(s)\n");
            for i in 0..count {
                let next = if i + 1 == count { 0 } else { i + 2 };
                let marker = char::from(b'a' + i as u8);
                markers.push(marker);
                // Separate ifs, not an else-if chain: the dispatcher is still
                // flat because each arm returns and the state parameter is
                // never written.
                source.push_str(&format!(
                    "  if s == {} then trace = trace .. \"{marker}\" return {next} end\n",
                    i + 1
                ));
                adds.push(rng.range(1, 50));
            }
            source.push_str(
                "  return 0\nend\nlocal state = 1\nlocal acc = 0\nwhile state ~= 0 do\n",
            );
            for i in 0..count {
                let keyword = if i == 0 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} state == {} then\n", i + 1));
                source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, adds[i])));
            }
            source.push_str(
                "  end\n  state = step(state)\nend\nreturn tostring(acc) .. \":\" .. trace\n",
            );
            expected = format!("{}:{markers}", adds.iter().sum::<i64>());
        }
        22 => {
            // A guarded dispatcher whose entry arm forks on a runtime value.
            // The two sides rejoin at the shared tail and the trailing guard
            // ends the loop, so the guard has to be cut before the tree is
            // read and its exit test applied to the state a side stores.
            let add = rng.range(1, 50);
            let left = rng.range(1, 50);
            let right = rng.range(1, 50);
            let tail = rng.range(1, 50);
            // Every arm writes the accumulator, so its parity is not a literal
            // fact before the dispatcher has been reconstructed.
            source.push_str("local state = 1\nlocal acc = 0\nwhile true do\n");
            source.push_str("  if state == 1 then\n");
            source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, add)));
            source.push_str("    if acc % 2 == 0 then state = 2 else state = 3 end\n");
            source.push_str("  elseif state == 2 then\n");
            source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, left)));
            source.push_str("    state = 4\n");
            source.push_str("  elseif state == 3 then\n");
            source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, right)));
            source.push_str("    state = 4\n");
            source.push_str("  elseif state == 4 then\n");
            source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, tail)));
            source.push_str("    state = 0\n");
            source.push_str("  end\n  if state == 0 then break end\nend\n");
            source.push_str("return tostring(acc)\n");
            let side = if add % 2 == 0 { left } else { right };
            expected = (add + side + tail).to_string();
        }
        23 => {
            // The outer fork's false path reaches an arm whose trailing fork
            // stores that arm's own state. The arm and the test are the
            // dispatcher's own loop, so the recovered branch repeats the arm
            // instead of keeping the flattened chain.
            let entry = rng.range(1, 50);
            let branch = rng.range(1, 100);
            let left = rng.range(1, 50);
            let step = rng.range(1, 50);
            let cycle = rng.range(1, 200);
            source.push_str("local state = 1\nlocal acc = 0\nwhile state ~= 0 do\n");
            source.push_str("  if state == 1 then\n");
            source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, entry)));
            source.push_str(&format!(
                "    if acc > {branch} then state = 2 else state = 3 end\n"
            ));
            source.push_str("  elseif state == 2 then\n");
            source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, left)));
            source.push_str("    state = 0\n");
            source.push_str("  elseif state == 3 then\n");
            source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, step)));
            source.push_str(&format!(
                "    if acc > {cycle} then state = 0 else state = 3 end\n"
            ));
            source.push_str("  end\nend\nreturn tostring(acc)\n");
            let mut acc = entry;
            if acc > branch {
                acc += left;
            } else {
                loop {
                    acc += step;
                    if acc > cycle {
                        break;
                    }
                }
            }
            expected = acc.to_string();
        }
        24 => {
            // The same nested self-cycle with a declaration in the cycling
            // arm: the local is hoisted before the loop and assigned on every
            // lap, so the recovered branch still repeats the arm.
            let entry = rng.range(1, 50);
            let branch = rng.range(1, 100);
            let left = rng.range(1, 50);
            let step = rng.range(1, 50);
            let cycle = rng.range(1, 200);
            source.push_str("local state = 1\nlocal acc = 0\nwhile state ~= 0 do\n");
            source.push_str("  if state == 1 then\n");
            source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, entry)));
            source.push_str(&format!(
                "    if acc > {branch} then state = 2 else state = 3 end\n"
            ));
            source.push_str("  elseif state == 2 then\n");
            source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, left)));
            source.push_str("    state = 0\n");
            source.push_str("  elseif state == 3 then\n");
            source.push_str(&format!("    local step = {}\n", obf_int(rng, step)));
            source.push_str("    acc = acc + step\n");
            source.push_str(&format!(
                "    if acc > {cycle} then state = 0 else state = 3 end\n"
            ));
            source.push_str("  end\nend\nreturn tostring(acc)\n");
            let mut acc = entry;
            if acc > branch {
                acc += left;
            } else {
                loop {
                    acc += step;
                    if acc > cycle {
                        break;
                    }
                }
            }
            expected = acc.to_string();
        }
        25 => {
            // A two-state repeat dispatcher: the exit test runs after the lap,
            // so the reprinting cycle reader refuses it and the moved region
            // has to preserve that order.
            let step = rng.range(1, 50);
            let cycle = rng.range(1, 200);
            source.push_str("local state = 1\nlocal acc = 0\nrepeat\n");
            source.push_str("  if state == 1 then\n");
            source.push_str(&format!("    acc = acc + {}\n", obf_int(rng, step)));
            source.push_str("    state = 2\n");
            source.push_str("  elseif state == 2 then\n");
            source.push_str(&format!(
                "    if acc > {} then state = 0 else state = 1 end\n",
                obf_int(rng, cycle)
            ));
            source.push_str("  end\nuntil state == 0\nreturn tostring(acc)\n");
            let mut acc = 0;
            while acc <= cycle {
                acc += step;
            }
            expected = acc.to_string();
        }
        _ => {
            // A literal bytecode interpreter longer than the 16-iteration
            // budget: its body is pure local computation, so the extended
            // budget applies and every iteration folds.
            let count = 20 + rng.below(9) as usize;
            let mut ops: Vec<usize> = (0..count).map(|i| i % 4 + 1).collect();
            rng.shuffle(&mut ops);
            let add = rng.range(1, 30);
            let mul = rng.range(2, 4);
            let sub = rng.range(1, 10);
            let mut acc = 0i64;
            source.push_str("local ops = {");
            for op in &ops {
                source.push_str(&format!(" {op},"));
            }
            source.push_str(" }\nlocal pc = 1\nlocal acc = 0\n");
            source.push_str("while pc <= #ops do\n  local op = ops[pc]\n  pc = pc + 1\n");
            for op in 1..=4 {
                let keyword = if op == 1 { "if" } else { "elseif" };
                source.push_str(&format!("  {keyword} op == {op} then\n"));
                let effect = match op {
                    1 => "acc = acc + ".to_string() + &add.to_string(),
                    2 => "acc = acc * ".to_string() + &mul.to_string(),
                    3 => "acc = acc - ".to_string() + &sub.to_string(),
                    _ => "acc = acc + 2".to_string(),
                };
                source.push_str(&format!("    {effect}\n"));
            }
            source.push_str("  end\nend\nreturn tostring(acc)\n");
            for op in &ops {
                match op {
                    1 => acc += add,
                    2 => acc *= mul,
                    3 => acc -= sub,
                    _ => acc += 2,
                }
            }
            expected = acc.to_string();
        }
    }
    Program { source, expected }
}

/// A loop written as a label plus a trailing conditional back edge. Only the
/// unroll pass can turn it into straight-line code, so each shape pins the
/// goto-specific counter proof: a mid-body effect, a table-field cell, two
/// sequential loops, an inclusive bound, a body-declared local, a negative
/// step and a suffix after the back edge.
fn build_goto_family(rng: &mut Rng, variant: usize) -> Program {
    let start = rng.range(0, 3);
    let step = 1 + rng.below(3) as i64;
    let iterations = 2 + rng.below(4) as i64;
    let bound = start + step * iterations;
    let mut source = String::new();
    let expected;
    match variant {
        0 => {
            source.push_str(&format!(
                "local x = {start}\nlocal acc = 0\n::top::\nx = x + {step}\nacc = acc + x\nif x < {bound} then\n  goto top\nend\nreturn acc\n"
            ));
            let mut x = start;
            let mut acc = 0i64;
            loop {
                x += step;
                acc += x;
                if x < bound {
                    continue;
                }
                break;
            }
            expected = acc.to_string();
        }
        1 => {
            source.push_str(&format!(
                "local x = {start}\nlocal out = \"\"\n::top::\nx = x + {step}\nout = out .. x .. \",\"\nif x < {bound} then\n  goto top\nend\nreturn out\n"
            ));
            let mut x = start;
            let mut out = String::new();
            loop {
                x += step;
                out.push_str(&format!("{x},"));
                if x < bound {
                    continue;
                }
                break;
            }
            expected = out;
        }
        2 => {
            source.push_str(&format!(
                "local s = {{ i = {start}, total = 0 }}\n::top::\ns.i = s.i + {step}\ns.total = s.total + s.i\nif s.i < {bound} then\n  goto top\nend\nreturn s.total\n"
            ));
            let mut i = start;
            let mut total = 0i64;
            loop {
                i += step;
                total += i;
                if i < bound {
                    continue;
                }
                break;
            }
            expected = total.to_string();
        }
        3 => {
            let second = bound + step * iterations;
            source.push_str(&format!(
                "local x = {start}\nlocal total = 0\n::first::\nx = x + {step}\ntotal = total + x\nif x < {bound} then\n  goto first\nend\n::second::\nx = x + {step}\ntotal = total + x\nif x < {second} then\n  goto second\nend\nreturn total\n"
            ));
            let mut x = start;
            let mut total = 0i64;
            loop {
                x += step;
                total += x;
                if x < bound {
                    continue;
                }
                break;
            }
            loop {
                x += step;
                total += x;
                if x < second {
                    continue;
                }
                break;
            }
            expected = total.to_string();
        }
        4 => {
            source.push_str(&format!(
                "local x = {start}\nlocal acc = 0\n::top::\nx = x + {step}\nacc = acc + x\nif x <= {bound} then\n  goto top\nend\nreturn acc\n"
            ));
            let mut x = start;
            let mut acc = 0i64;
            loop {
                x += step;
                acc += x;
                if x <= bound {
                    continue;
                }
                break;
            }
            expected = acc.to_string();
        }
        5 => {
            source.push_str(&format!(
                "local x = {start}\nlocal out = \"\"\n::top::\nx = x + {step}\ndo\n  local y = x * 2\n  out = out .. y\nend\nif x < {bound} then\n  goto top\nend\nreturn out\n"
            ));
            let mut x = start;
            let mut out = String::new();
            loop {
                x += step;
                out.push_str(&(x * 2).to_string());
                if x < bound {
                    continue;
                }
                break;
            }
            expected = out;
        }
        6 => {
            source.push_str(&format!(
                "local x = {bound}\nlocal acc = 0\n::top::\nx = x - {step}\nacc = acc + x\nif x > {start} then\n  goto top\nend\nreturn acc\n"
            ));
            let mut x = bound;
            let mut acc = 0i64;
            loop {
                x -= step;
                acc += x;
                if x > start {
                    continue;
                }
                break;
            }
            expected = acc.to_string();
        }
        _ => {
            source.push_str(&format!(
                "local x = {start}\nlocal out = \"\"\n::top::\nx = x + {step}\nout = out .. x .. \";\"\nif x < {bound} then\n  goto top\nend\nout = out .. \"=\" .. x\nreturn out\n"
            ));
            let mut x = start;
            let mut out = String::new();
            loop {
                x += step;
                out.push_str(&format!("{x};"));
                if x < bound {
                    continue;
                }
                break;
            }
            out.push('=');
            out.push_str(&x.to_string());
            expected = out;
        }
    }
    Program { source, expected }
}

/// Direct-table (Luau generalized) iteration whose fold is certified by an
/// integer accumulator. The iteration order is still unspecified, so only an
/// operation that is order-independent may fold; `+=` and `|=` also mark the
/// dialect as Luau, where the loop iterates the table instead of calling it as
/// an iterator function.
fn build_iteration_family(rng: &mut Rng, variant: usize) -> Program {
    let count = 2 + rng.below(4) as usize;
    let values: Vec<i64> = (0..count).map(|_| rng.range(0, 15)).collect();
    let mut table = String::from("local t = {");
    for (i, value) in values.iter().enumerate() {
        table.push_str(&format!(" k{i} = {value},"));
    }
    table.push_str(" }\n");
    let sum: i64 = values.iter().sum();
    let mut source = String::new();
    let expected;
    match variant {
        0 => {
            source.push_str(&format!(
                "{table}local total = 0\nfor k, v in t do\n  total += v\nend\nreturn total\n"
            ));
            expected = sum.to_string();
        }
        1 => {
            let scale = rng.range(2, 5);
            source.push_str(&format!(
                "{table}local total = 0\nfor k, v in t do\n  total += v * {scale}\nend\nreturn total\n"
            ));
            expected = (sum * scale).to_string();
        }
        2 => {
            source.push_str(&format!(
                "{table}local n = 0\nfor k, v in t do\n  n += 1\nend\nreturn n\n"
            ));
            expected = count.to_string();
        }
        3 => {
            let bits = values.iter().fold(0i64, |acc, value| acc | value);
            source.push_str(&format!(
                "{table}local bits = 0\nfor k, v in t do\n  bits |= v\nend\nreturn bits\n"
            ));
            expected = bits.to_string();
        }
        4 => {
            // A certified helper called twice; the call evaluator passes a
            // private copy of each literal table and reads the Int result. The
            // constructors stay inline because a local table passed to a user
            // function is an escape and would not be a constant table.
            let more: Vec<i64> = (0..2 + rng.below(3) as usize)
                .map(|_| rng.range(0, 15))
                .collect();
            let mut first = String::from("{");
            for (i, value) in values.iter().enumerate() {
                first.push_str(&format!(" k{i} = {value},"));
            }
            first.push_str(" }");
            let mut second = String::from("{");
            for (i, value) in more.iter().enumerate() {
                second.push_str(&format!(" j{i} = {value},"));
            }
            second.push_str(" }");
            source.push_str(
                "local function total(t)\n  local s = 0\n  for k, v in t do\n    s += v\n  end\n  return s\nend\n",
            );
            source.push_str(&format!("return total({first}) + total({second})\n"));
            expected = (sum + more.iter().sum::<i64>()).to_string();
        }
        5 => {
            // The loop is a deterministic prefix followed by a host read.
            source.push_str(&format!(
                "{table}local total = 0\nfor k, v in t do\n  total += v\nend\nlocal z = game\nreturn total\n"
            ));
            expected = sum.to_string();
        }
        _ => {
            // The sanctioned loop is nested inside a do block.
            source.push_str(&format!(
                "{table}local total = 0\ndo\n  for k, v in t do\n    total += v\n  end\nend\nreturn total\n"
            ));
            expected = sum.to_string();
        }
    }
    Program { source, expected }
}

/// A decoder that fills a fresh table from a literal subject. Every variant is
/// order-independent: the filled key is the subject key (or a distinct literal
/// value in the inverse-map shape) and the stored value depends only on the
/// entry, so the construction proof may replace the loop with its table.
fn build_construction_family(rng: &mut Rng, variant: usize) -> Program {
    let count = 2 + rng.below(4) as usize;
    let mut pool: Vec<i64> = (0..40).collect();
    rng.shuffle(&mut pool);
    let values: Vec<i64> = pool.into_iter().take(count).collect();
    let mut table = String::from("local source = {");
    for (i, value) in values.iter().enumerate() {
        table.push_str(&format!(" k{i} = {value},"));
    }
    table.push_str(" }\n");
    let scale = rng.range(2, 5);
    let bias = rng.range(0, 9);
    let mut sum = String::new();
    for i in 0..count {
        if i > 0 {
            sum.push_str(" + ");
        }
        sum.push_str(&format!("out.k{i}"));
    }
    let mut source = String::new();
    let expected;
    match variant {
        0 => {
            source.push_str(&format!(
                "{table}local out = {{}}\nfor k, v in pairs(source) do\n  out[k] = v + 1\nend\nreturn {sum}\n"
            ));
            expected = values.iter().map(|v| v + 1).sum::<i64>().to_string();
        }
        1 => {
            let mut access = String::new();
            for (i, value) in values.iter().enumerate() {
                if i > 0 {
                    access.push_str(" .. ");
                }
                access.push_str(&format!("out[{value}]"));
            }
            source.push_str(&format!(
                "{table}local out = {{}}\nfor k, v in pairs(source) do\n  out[v] = k\nend\nreturn {access}\n"
            ));
            expected = (0..count).map(|i| format!("k{i}")).collect::<Vec<_>>().join("");
        }
        2 => {
            source.push_str(&format!(
                "{table}local out = {{}}\ndo\n  for k, v in pairs(source) do\n    out[k] = v * {scale}\n  end\nend\nreturn {sum}\n"
            ));
            expected = values.iter().map(|v| v * scale).sum::<i64>().to_string();
        }
        3 => {
            source.push_str(&format!(
                "{table}local out = {{}}\nfor k, v in pairs(source) do\n  out[k] = v * {scale} + {bias}\nend\nlocal z = game\nreturn {sum}\n"
            ));
            expected = values.iter().map(|v| v * scale + bias).sum::<i64>().to_string();
        }
        4 => {
            // The filled table is one direct value of the final return list,
            // while the first return still reads it by index.
            source.push_str(&format!(
                "{table}local out = {{}}\nfor k, v in pairs(source) do\n  out[k] = v + 1\nend\nreturn {sum}, out\n"
            ));
            expected = values.iter().map(|v| v + 1).sum::<i64>().to_string();
        }
        5 => {
            source.push_str(&format!(
                "{table}local out = {{}}\nfor k, v in pairs(source) do\n  out[k] = v * {scale} - {bias}\nend\nreturn {sum}\n"
            ));
            expected = values.iter().map(|v| v * scale - bias).sum::<i64>().to_string();
        }
        _ => {
            // Ordered ipairs over a literal array: whole-program evaluation may
            // execute the loop because the iteration order is defined.
            let array = values
                .iter()
                .map(|value| format!(" {value},"))
                .collect::<String>();
            source.push_str(&format!(
                "local source = {{{array} }}\nlocal out = {{}}\nfor i, v in ipairs(source) do\n  out[i] = v * 2\nend\nreturn out[1] + out[2]\n"
            ));
            expected = values
                .iter()
                .take(2)
                .map(|value| value * 2)
                .sum::<i64>()
                .to_string();
        }
    }
    Program { source, expected }
}

/// A numeric loop whose induction cell is a field of a confined literal table.
/// No other pass may unroll it, so the test proves the table-field counter
/// analysis itself rather than whole-program or prefix evaluation.
fn build_table_loop_family(rng: &mut Rng, variant: usize) -> Program {
    let n = 2 + rng.below(5) as i64;
    let step = 1 + rng.below(2) as i64;
    let scale = rng.range(1, 3);
    let mut source = String::new();
    let expected;
    match variant {
        0 => {
            source.push_str(&format!(
                "local s = {{ i = 0, total = 0 }}\nwhile s.i < {n} do\n  s.i = s.i + 1\n  s.total = s.total + s.i\nend\nreturn s.total\n"
            ));
            expected = (1..=n).sum::<i64>().to_string();
        }
        1 => {
            source.push_str(&format!(
                "local s = {{ i = 0, total = 0 }}\nwhile s.i < {n} do\n  s.i = s.i + {step}\n  s.total = s.total + s.i * {scale}\nend\nreturn s.total\n"
            ));
            let mut i = 0;
            let mut total = 0;
            while i < n {
                i += step;
                total += i * scale;
            }
            expected = total.to_string();
        }
        2 => {
            source.push_str(&format!(
                "local s = {{ i = {n}, total = 0 }}\nwhile s.i > 0 do\n  s.i = s.i - 1\n  s.total = s.total + s.i * {scale}\nend\nreturn s.total\n"
            ));
            let mut i = n;
            let mut total = 0;
            while i > 0 {
                i -= 1;
                total += i * scale;
            }
            expected = total.to_string();
        }
        3 => {
            let mut i = 0;
            while i < n {
                i += step;
            }
            source.push_str(&format!(
                "local s = {{ i = 0 }}\nrepeat\n  s.i = s.i + {step}\nuntil s.i >= {n}\nreturn s.i\n"
            ));
            expected = i.to_string();
        }
        4 => {
            source.push_str(&format!(
                "local s = {{ i = 0 }}\nlocal total = 0\nwhile s.i < {n} do\n  s.i = s.i + 1\n  total = total + s.i\nend\nreturn total\n"
            ));
            expected = (1..=n).sum::<i64>().to_string();
        }
        _ => {
            source.push_str(&format!(
                "local s = {{ i = 0, total = 0 }}\ndo\n  while s.i < {n} do\n    s.i = s.i + 1\n    s.total = s.total + s.i\n  end\nend\nreturn s.total\n"
            ));
            expected = (1..=n).sum::<i64>().to_string();
        }
    }
    Program { source, expected }
}

/// A payload builder that runs before the script touches a host dependency.
/// Only the closed-region pass can fold it when whole-program evaluation is
/// disabled, so every shape exercises prefix execution and serialisation.
fn build_prefix_family(rng: &mut Rng, variant: usize) -> Program {
    let mut source = String::new();
    let expected;
    match variant {
        0 => {
            // A gmatch decoder over a literal string, then a host read.
            let text = word(rng);
            let shift = 1 + rng.below(5) as u8;
            let encoded = encode(&text, shift);
            source.push_str(&format!("local encoded = \"{encoded}\"\n"));
            source.push_str("local out = {}\nfor c in encoded:gmatch(\".\") do\n");
            source.push_str(&format!(
                "  out[#out + 1] = string.char(string.byte(c) - {shift})\n"
            ));
            source.push_str("end\nlocal z = game\nreturn table.concat(out)\n");
            expected = text;
        }
        1 => {
            // table.insert into an accumulator declared as a fresh table.
            let count = 3 + rng.below(6) as usize;
            let bytes: Vec<u8> = (0..count).map(|_| rng.range(65, 90) as u8).collect();
            let bump = rng.range(0, 5) as u8;
            source.push_str("local data = {");
            for b in &bytes {
                source.push_str(&format!(" {b},"));
            }
            source.push_str(" }\nlocal out = {}\nfor _, b in ipairs(data) do\n");
            source.push_str(&format!("  table.insert(out, string.char(b + {bump}))\n"));
            source.push_str("end\nlocal z = game\nreturn table.concat(out)\n");
            expected = bytes.iter().map(|b| (*b + bump) as char).collect();
        }
        2 => {
            // A live-out literal table with string keys, a library alias and
            // a replayed print line.
            let first = word(rng);
            let second = word(rng);
            let label = word(rng);
            let upper = label.to_uppercase();
            source.push_str("local s = string\n");
            source.push_str(&format!(
                "local parts = {{ first = \"{first}\", second = \"{second}\" }}\n"
            ));
            source.push_str(&format!("local label = s.upper(\"{label}\")\n"));
            source.push_str("print(label .. \":\" .. parts.first)\n");
            source.push_str("local z = game\nreturn parts.second .. \"|\" .. label\n");
            expected = format!("{second}|{upper}");
        }
        3 => {
            // Sorting a table the prefix built itself.
            let count = 3 + rng.below(4) as usize;
            let mut words: Vec<String> = (0..count).map(|_| word(rng)).collect();
            source.push_str("local names = {");
            for w in &words {
                source.push_str(&format!(" \"{w}\","));
            }
            source.push_str(" }\ntable.sort(names)\n");
            source.push_str("local out = table.concat(names, \",\")\n");
            source.push_str("local z = game\nreturn out\n");
            words.sort();
            expected = words.join(",");
        }
        _ => {
            // table.remove drains a literal stack; the loop bound is data.
            let count = 3 + rng.below(4) as usize;
            let values: Vec<i64> = (0..count).map(|_| rng.range(1, 99)).collect();
            source.push_str("local stack = {");
            for v in &values {
                source.push_str(&format!(" {v},"));
            }
            source.push_str(" }\nlocal out = {}\nwhile #stack > 0 do\n");
            source.push_str("  out[#out + 1] = tostring(table.remove(stack))\n");
            source.push_str("end\nlocal z = game\nreturn table.concat(out, \",\")\n");
            expected = values
                .iter()
                .rev()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",");
        }
    }
    Program { source, expected }
}

fn build_table_state_family(rng: &mut Rng, variant: usize) -> Program {
    let a = rng.range(100, 900);
    let x = rng.range(1000, 1900);
    let w = rng.range(2000, 2900);
    let (source, value) = match variant {
        0 => (
            format!(
                "local t = setmetatable({{ a = {a} }}, {{ __index = {{ x = {x} }} }})\nreturn t.a + t.x"
            ),
            a + x,
        ),
        1 => (
            format!(
                "local proto = {{ x = 1 }}\nlocal t = setmetatable({{}}, {{ __index = proto }})\nproto.x = {x}\nreturn t.x"
            ),
            x,
        ),
        2 => (
            format!(
                "local proto = {{ x = {x} }}\nlocal t = setmetatable({{}}, {{ __index = proto }})\nt.x = {w}\nreturn t.x"
            ),
            w,
        ),
        3 => (
            format!(
                "local proto = {{ x = {x} }}\nlocal t = setmetatable({{ x = {w} }}, {{ __index = proto }})\nt.x = nil\nreturn t.x"
            ),
            x,
        ),
        4 => {
            let values: Vec<i64> = (0..4).map(|_| rng.range(100, 900)).collect();
            (
                format!(
                    "local t = {{ {}, {}, {}, {} }}\ntable.move(t, 1, 3, 2)\nreturn t[2] + t[3] + t[4]",
                    values[0], values[1], values[2], values[3]
                ),
                values[0] + values[1] + values[2],
            )
        }
        5 => (
            format!(
                "local t = {{ a = {a} }}\nsetmetatable(t, {{ __index = {{ x = {x} }} }})\nreturn t.a + t.x"
            ),
            a + x,
        ),
        6 => {
            let values: Vec<i64> = (0..5).map(|_| rng.range(100, 900)).collect();
            (
                format!(
                    "local t = {{ {}, {}, {}, {}, {} }}\ntable.move(t, 2, 4, 1)\nreturn t[1] + t[2] + t[3]",
                    values[0], values[1], values[2], values[3], values[4]
                ),
                values[1] + values[2] + values[3],
            )
        }
        7 => {
            let y = rng.range(300, 700);
            (
                format!(
                    "local p2 = {{ x = {x} }}\nlocal p1 = setmetatable({{ y = {y} }}, {{ __index = p2 }})\nlocal t = setmetatable({{}}, {{ __index = p1 }})\nreturn t.x + t.y"
                ),
                x + y,
            )
        }
        8 => {
            let values: Vec<i64> = (0..3).map(|_| rng.range(100, 900)).collect();
            (
                format!(
                    "local t = {{ {}, {}, {} }}\ntable.insert(t, 2, {w})\nreturn t[1] + t[2] + t[3] + t[4]",
                    values[0], values[1], values[2]
                ),
                values[0] + w + values[1] + values[2],
            )
        }
        _ => {
            let values: Vec<i64> = (0..4).map(|_| rng.range(100, 900)).collect();
            (
                format!(
                    "local t = {{ {}, {}, {}, {} }}\ntable.remove(t, 2)\nreturn t[1] + t[2] + t[3]",
                    values[0], values[1], values[2], values[3]
                ),
                values[0] + values[2] + values[3],
            )
        }
    };
    Program {
        source,
        expected: value.to_string(),
    }
}

/// True when the output still calls a dispatch handler. A handler definition
/// spells the same text (`function vm:step(n)`), so a line that opens a
/// function is not a call site.
fn dispatch_call_survives(code: &str) -> bool {
    let needles = [":step(", ".step(", ":finish(", ".finish("];
    code.lines().any(|line| {
        !line.trim_start().starts_with("function ")
            && needles.iter().any(|needle| line.contains(needle))
    })
}

/// A program that mixes Lua-only and Luau-only syntax in one chunk. The union
/// grammar accepts the combination, and whole-program evaluation must fold it
/// the same way it folds a single-dialect program. Variant 0 uses a type
/// annotation, a goto loop, compound assignment and an interpolated
/// if-expression; variant 1 uses continue; variant 2 folds an interpolated
/// expression through a second loop.
fn build_mixed_dialect_family(rng: &mut Rng, variant: usize) -> Program {
    let count = 3 + rng.below(4) as usize;
    let values: Vec<i64> = (0..count).map(|_| rng.range(0, 30)).collect();
    let mut table = String::from("{ ");
    for value in &values {
        table.push_str(&format!("{value}, "));
    }
    table.push('}');
    let even: i64 = values.iter().filter(|value| **value % 2 == 0).sum();
    let mixed: i64 = values
        .iter()
        .map(|value| if value % 2 == 0 { *value } else { -1 })
        .sum();
    let total: i64 = values.iter().sum();
    let bound = 2 + rng.below(2);

    let (source, expected) = match variant {
        0 => {
            let source = format!(
                "local values: {{number}} = {table}\n\
                 local total: number = 0\n\
                 for i = 1, #values do\n\
                 \x20 local v = values[i]\n\
                 \x20 if v % 2 == 0 then\n\
                 \x20   total += v\n\
                 \x20 else\n\
                 \x20   total -= 1\n\
                 \x20 end\n\
                 end\n\
                 local n = 0\n\
                 ::again::\n\
                 n += 1\n\
                 if n < {bound} then goto again end\n\
                 local label = if total > 0 then \x60pos:{{total}}\x60 elseif total < 0 then \x60neg:{{total}}\x60 else \x60zero\x60\n\
                 return total, n, label\n"
            );
            (source, mixed)
        }
        1 => {
            let source = format!(
                "local values: {{number}} = {table}\n\
                 local total: number = 0\n\
                 for i = 1, #values do\n\
                 \x20 local v = values[i]\n\
                 \x20 if v % 2 ~= 0 then continue end\n\
                 \x20 total += v\n\
                 end\n\
                 local label = if total > 0 then \x60pos:{{total}}\x60 else \x60nonpos\x60\n\
                 return total, label\n"
            );
            (source, even)
        }
        _ => {
            let n = 3;
            let source = format!(
                "local values: {{number}} = {table}\n\
                 local total = 0\n\
                 for i = 1, #values do\n\
                 \x20 total += values[i]\n\
                 end\n\
                 local n = 0\n\
                 while n < {n} do\n\
                 \x20 n += 1\n\
                 end\n\
                 return total, \x60sum:{{total + n}}\x60\n"
            );
            (source, total)
        }
    };
    Program { source, expected: expected.to_string() }
}

fn run(source: &str) -> String {
    let report = baka_core::run_sandboxed(source, &EngineOptions::default())
        .unwrap_or_else(|bag| panic!("sandbox rejected the program: {}\n{source}", bag.summary()));
    assert_eq!(
        report.status, "completed",
        "sandbox did not complete: {:?}\n{source}",
        report.error
    );
    report.returns.first().cloned().unwrap_or_default()
}

/// Print the case and seed before a generated program runs.
///
/// `BAKA_FUZZ_TRACE=1` records them on standard error together with the test
/// thread's name, so a run with `--nocapture` names both the family and the
/// case that caused a fatal abort. A stack overflow aborts the process without
/// a panic message, so the last traced line is the only way to name the input.
fn trace(case: u64, seed: u64) {
    if std::env::var_os("BAKA_FUZZ_TRACE").is_some() {
        let family = std::thread::current()
            .name()
            .unwrap_or("unknown")
            .to_string();
        eprintln!("{family} case {case} seed {seed}");
    }
}

/// A counted dispatcher cycle: the fork tests a counter, the lap increments it,
/// and the work arm reads it, so the cycle must be rebuilt as a loop instead of
/// being expanded with one literal counter value.
fn build_cycle_family(rng: &mut Rng) -> Program {
    let shift = 1 + rng.below(4) as u8;
    let laps = 1 + rng.below(5) as i64;
    let factor = rng.range(1, 9);
    let word = if rng.below(2) == 0 {
        Some(word(rng))
    } else {
        None
    };
    let mut source = String::new();
    source.push_str(&format!(
        "local function dec(s)\n  local out = {{}}\n  for i = 1, #s do\n    out[i] = string.char(string.byte(s, i) - {shift})\n  end\n  return table.concat(out)\nend\n\n"
    ));
    source.push_str(&format!(
        "local e, Q = 1, {laps}\nlocal acc = 0\nlocal text = \"\"\nlocal state = 1\nwhile state ~= -1 do\n"
    ));
    source.push_str(
        r#"  if state <= 2 then
    if state < 2 then
      e, Q = 1, LAPS
      state = 2
    else
      if e <= Q then
        state = 3
      else
        state = 5
      end
    end
  else
    if state <= 3 then
      acc = acc + e * FACTOR
"#,
    );
    if let Some(word) = &word {
        source.push_str(&format!(
            "      text = text .. dec(\"{}\")\n",
            encode(word, shift)
        ));
    }
    source.push_str(
        r#"      state = 4
    elseif state <= 4 then
      e = e + 1
      state = 2
    else
      return tostring(acc) .. "|" .. text .. "|" .. tostring(e)
    end
  end
end
"#,
    );
    // Fill the two placeholders with the generated values.
    source = source.replace("LAPS", &laps.to_string());
    source = source.replace("FACTOR", &factor.to_string());
    let expected_acc = factor * (laps * (laps + 1) / 2);
    let expected_text = word.map(|w| w.repeat(laps as usize)).unwrap_or_default();
    Program {
        source,
        expected: format!("{expected_acc}|{expected_text}|{}", laps + 1),
    }
}

fn build_arm_local_cycle_family(rng: &mut Rng) -> Program {
    // The repeated arm declares a local before the cycle test. The MIR
    // keeps one cell, while printed Lua binds a fresh one on every lap; the
    // hoist moves the declaration out of the repeated region and both copies
    // store into it. The loop stays at the module top level: a call would be
    // evaluated by the call pass before the structural boundary could be
    // observed.
    let limit = rng.range(2, 15);
    let source = format!(
        "local LIMIT = {limit}\n\
         local state = 1\n\
         local n = 1\n\
         local acc = 0\n\
         while state ~= -1 do\n\
         if state <= 2 then\n\
         local p = n + 1\n\
         n = p\n\
         if n <= LIMIT then\n\
         acc = acc + p\n\
         state = 1\n\
         else\n\
         state = -1\n\
         end\n\
         else\n\
         return acc\n\
         end\n\
         end\n\
         return tostring(acc)"
    );
    let expected = limit * (limit + 1) / 2 - 1;
    Program {
        source,
        expected: expected.to_string(),
    }
}

fn build_function_table_family(rng: &mut Rng) -> Program {
    // The transition map is a fresh literal table of pure helpers, one per
    // working state, and the state is both the index and the argument.
    let states = 2 + rng.below(3) as i64;
    let start = rng.range(1, 30);
    let adds: Vec<i64> = (0..states).map(|_| rng.range(1, 9)).collect();
    let mut table = String::new();
    for i in 1..=states {
        table.push_str(&format!("  [{i}] = function() return {} end,\n", i + 1));
    }
    let mut arms = String::new();
    for i in 1..=states {
        let keyword = if i == 1 { "if" } else { "elseif" };
        arms.push_str(&format!(
            "  {keyword} st == {i} then\n    r = r + {}\n",
            adds[(i - 1) as usize]
        ));
    }
    arms.push_str(&format!(
        "  elseif st == {} then\n    return tostring(r)\n  end\n",
        states + 1
    ));
    let source = format!(
        "local step = {{\n{table}}}\nlocal st = 1\nlocal r = {start}\nwhile true do\n{arms}  st = step[st](st)\nend\n"
    );
    Program {
        source,
        expected: (start + adds.iter().sum::<i64>()).to_string(),
    }
}

/// The result of one call through the nested choice: the outer test decides
/// between the fifth state and a nested elseif chain with three stores.
fn choice_outcome(a: i64, b: i64, t: i64, t2: i64) -> i64 {
    if a > b {
        if a > t {
            a * 2
        } else if a > t2 {
            a - 1
        } else {
            a + 3
        }
    } else {
        a + 7
    }
}

fn build_choice_tree_family(rng: &mut Rng) -> Program {
    // The first arm selects its next state with an if/elseif tree whose
    // leaves all lead to arms that return. The call values are chosen so that
    // every leaf is exercised: below the outer bound, above the first nested
    // test, between the two nested tests, and below both of them.
    let b = rng.range(5, 20);
    let t = b + rng.range(3, 8);
    let t2 = b + rng.range(1, 2);
    let a0 = rng.range(1, b);
    let a1 = rng.range(t + 1, t + 20);
    let a2 = rng.range(t2 + 1, t);
    let a3 = rng.range(b + 1, t2);
    let calls = [a0, a1, a2, a3];
    let source = format!(
        "local function run(a)\n\
         local st = 1\n\
         local r = a\n\
         while true do\n\
         if st == 1 then\n\
         if r > {b} then\n\
         if a > {t} then\n\
         st = 2\n\
         elseif a > {t2} then\n\
         st = 3\n\
         else\n\
         st = 4\n\
         end\n\
         else\n\
         st = 5\n\
         end\n\
         elseif st == 2 then\n\
         r = r * 2\n\
         st = 9\n\
         elseif st == 3 then\n\
         r = r - 1\n\
         st = 9\n\
         elseif st == 4 then\n\
         r = r + 3\n\
         st = 9\n\
         elseif st == 5 then\n\
         r = r + 7\n\
         st = 9\n\
         elseif st == 9 then\n\
         return r\n\
         end\n\
         end\n\
         end\n\
         return tostring(run({})) .. \",\" .. tostring(run({})) .. \",\" .. tostring(run({})) .. \",\" .. tostring(run({}))\n",
        calls[0], calls[1], calls[2], calls[3]
    );
    let expected = calls
        .iter()
        .map(|a| choice_outcome(*a, b, t, t2).to_string())
        .collect::<Vec<_>>()
        .join(",");
    Program { source, expected }
}

fn build_goto_exit_family(rng: &mut Rng) -> Program {
    // The last arm leaves the loop with a `goto` to a label directly after it,
    // so the exit is a break in disguise and the chain should be recovered as
    // straight-line work followed by the label.
    let states = 2 + rng.below(3) as i64;
    let start = rng.range(1, 30);
    let adds: Vec<i64> = (0..states).map(|_| rng.range(1, 9)).collect();
    let mut arms = String::new();
    for i in 1..=states {
        let keyword = if i == 1 { "if" } else { "elseif" };
        arms.push_str(&format!(
            "  {keyword} st == {i} then\n    r = r + {}\n    st = {}\n",
            adds[(i - 1) as usize],
            i + 1
        ));
    }
    arms.push_str(&format!(
        "  elseif st == {} then\n    goto done\n  end\n",
        states + 1
    ));
    let source = format!(
        "local st = 1\nlocal r = {start}\nwhile true do\n{arms}end\n::done::\nreturn tostring(r)\n"
    );
    Program {
        source,
        expected: (start + adds.iter().sum::<i64>()).to_string(),
    }
}
fn build_return_cycle_family(rng: &mut Rng) -> Program {
    // A payload loop whose exit is the returning side of a fork and whose
    // storing side runs one more arm before it re-enters the fork. The state
    // machine is a `while true` with the return as its only exit.
    let start = rng.range(1, 20);
    let add = rng.range(1, 9);
    let factor = rng.range(2, 4);
    let limit = start + add + rng.range(1, 9);
    let mut value = start;
    loop {
        value += add;
        if value > limit {
            break;
        }
        value *= factor;
    }
    let source = format!(
        "local st = 1\nlocal r = {start}\nwhile true do\n  if st == 1 then\n    r = r + {add}\n    if r > {limit} then\n      return tostring(r)\n    else\n      st = 2\n    end\n  elseif st == 2 then\n    r = r * {factor}\n    st = 1\n  end\nend\n"
    );
    Program {
        source,
        expected: value.to_string(),
    }
}

fn build_cell_cycle_family(rng: &mut Rng) -> Program {
    let word = word(rng);
    let step = rng.range(1, 6);
    let start = rng.range(0, 9);
    let limit = start + step + rng.range(1, 7);
    // The cell arm runs, then the fork repeats the arm until the bound is
    // reached; the last lap writes the returning state.
    let mut value = start;
    let mut laps = 0i64;
    loop {
        value += step;
        laps += 1;
        if value >= limit {
            break;
        }
    }
    let source = format!(
        "local tb = {{1}}\nlocal r = {start}\nlocal out = \"\"\nwhile true do\n  local s = tb[1]\n  if s == 1 then\n    r = r + {step}\n    out = out .. \"{word}\"\n    if r < {limit} then\n      tb[1] = 1\n    else\n      tb[1] = 2\n    end\n  elseif s == 2 then\n    return out .. \"|\" .. tostring(r)\n  end\nend\n"
    );
    Program {
        source,
        expected: format!("{}|{}", word.repeat(laps as usize), value),
    }
}

fn build_split_fork_family(rng: &mut Rng) -> Program {
    let then_word = word(rng);
    let else_word = word(rng);
    let then_add = rng.range(1, 9);
    let else_add = rng.range(1, 9);
    let then_state = 10 + rng.range(0, 5);
    let mut else_state = 10 + rng.range(0, 5);
    if else_state == then_state {
        else_state += 6;
    }
    // Both variants are generated: a returned state must be written on each
    // side, a dead state must not be written at all.
    let live = rng.below(2) == 0;
    let live_return = if live { " .. \"|\" .. tostring(pc)" } else { "" };
    let branch = |word: &str, add: i64, state: i64| {
        let mut text = format!("{word}|{add}");
        if live {
            text.push('|');
            text.push_str(&state.to_string());
        }
        text
    };
    let source = format!(
        "local function go(flag)\n  local pc = 1\n  local n = 0\n  local out = \"\"\n  while pc < 10 do\n    if pc == 1 then\n      if flag then out = out .. \"{then_word}\" pc = 2 else out = out .. \"{else_word}\" pc = 3 end\n    elseif pc == 2 then\n      n = n + {then_add}\n      pc = {then_state}\n    elseif pc == 3 then\n      n = n + {else_add}\n      pc = {else_state}\n    end\n  end\n  return out .. \"|\" .. tostring(n){live_return}\nend\nreturn go(true) .. \"/\" .. go(false)\n"
    );
    Program {
        source,
        expected: format!(
            "{}/{}",
            branch(&then_word, then_add, then_state),
            branch(&else_word, else_add, else_state)
        ),
    }
}

fn build_nested_split_family(rng: &mut Rng) -> Program {
    let outer_word = word(rng);
    let else_word = word(rng);
    let inner_word = word(rng);
    let inner_else_word = word(rng);
    let tail_word = word(rng);
    let inner_add = rng.range(1, 9);
    let else_add = rng.range(1, 9);
    let then_state = 10 + rng.range(0, 5);
    let mut inner_else_state = 10 + rng.range(0, 5);
    if inner_else_state == then_state {
        // Slide three slots around the six-state exit window: a different
        // literal while both stay outside the dispatch.
        inner_else_state = 10 + (inner_else_state - 10 + 3) % 6;
    }
    // Both variants are generated: a returned state must be written inside
    // each branch, a dead state must not be written at all.
    let live = rng.below(2) == 0;
    let live_return = if live { " .. \"|\" .. tostring(pc)" } else { "" };
    let branch = |out: &str, n: i64, state: i64| {
        let mut text = format!("{out}|{n}");
        if live {
            text.push('|');
            text.push_str(&state.to_string());
        }
        text
    };
    let source = format!(
        "local function go(outer, inner)\n  local pc = 1\n  local n = 0\n  local out = \"\"\n  while pc < 10 do\n    if pc == 1 then\n      if outer then out = out .. \"{outer_word}\" pc = 2 else out = out .. \"{else_word}\" pc = 3 end\n    elseif pc == 2 then\n      n = n + {inner_add}\n      if inner then out = out .. \"{inner_word}\" pc = {then_state} else out = out .. \"{inner_else_word}\" pc = {inner_else_state} end\n    elseif pc == 3 then\n      out = out .. \"{tail_word}\"\n      n = n + {else_add}\n      pc = {then_state}\n    end\n  end\n  return out .. \"|\" .. tostring(n){live_return}\nend\nreturn go(true, true) .. \"/\" .. go(true, false) .. \"/\" .. go(false, true)\n"
    );
    Program {
        source,
        expected: format!(
            "{}/{}/{}",
            branch(&format!("{outer_word}{inner_word}"), inner_add, then_state),
            branch(
                &format!("{outer_word}{inner_else_word}"),
                inner_add,
                inner_else_state
            ),
            branch(&format!("{else_word}{tail_word}"), else_add, then_state),
        ),
    }
}

fn build_split_return_family(rng: &mut Rng) -> Program {
    // The second arm leaves the dispatcher from both sides of a test over a
    // call's results, so every path of the trailing branch returns. The call
    // keeps the condition out of constant propagation.
    let first_word = word(rng);
    let value_word = word(rng);
    let refused_word = word(rng);
    let source = format!(
        "local pick = function(a, b) return a, b end\nlocal function go(flag)\n  local pc = 1\n  local out = \"\"\n  while pc < 10 do\n    if pc == 1 then\n      out = out .. \"{first_word}\"\n      pc = 2\n    elseif pc == 2 then\n      local q, d = pick(flag, \"{value_word}\")\n      if not q then\n        return out .. \"!{refused_word}\"\n      else\n        return out .. \"|\" .. d\n      end\n    end\n  end\n  return out\nend\nreturn go(true) .. \"/\" .. go(false)\n"
    );
    Program {
        source,
        expected: format!("{first_word}|{value_word}/{first_word}!{refused_word}"),
    }
}

fn build_path_return_family(rng: &mut Rng) -> Program {
    // A fork side reaches an arm whose trailing `if` returns on one side and
    // stores a state the path already visited on the other. The visits between
    // become one lap whose only exit is that return, so the dispatcher collapses
    // to the loop it always was. The other fork side stops at the loop exit.
    let first_word = word(rng);
    let lap_word = word(rng);
    let tail_word = word(rng);
    let result_word = word(rng);
    let source = format!(
        "local function go(flag, laps)\n  local pc = 1\n  local out = \"\"\n  local count = 0\n  while pc < 10 do\n    if pc == 1 then\n      if flag then out = out .. \"{first_word}\" pc = 2 else out = out .. \"{tail_word}\" pc = 9 end\n    elseif pc == 2 then\n      count = count + 1\n      out = out .. \"{lap_word}\"\n      pc = 3\n    elseif pc == 3 then\n      if count >= laps then\n        return out .. \"{result_word}\"\n      else\n        pc = 2\n      end\n    elseif pc == 9 then\n      out = out .. \"!{tail_word}\"\n      pc = 10\n    end\n  end\n  return out\nend\nreturn go(true, 3) .. \"/\" .. go(false, 3)\n"
    );
    Program {
        source,
        expected: format!(
            "{first_word}{lap_word}{lap_word}{lap_word}{result_word}/{tail_word}!{tail_word}"
        ),
    }
}

/// Case count for one randomized family.
///
/// The committed defaults keep the suite fast. `BAKA_FUZZ_CASES=N` reuses the
/// same generators over N seeds, so a local sweep can hunt for a counterexample
/// without changing what CI runs.
fn cases(default: u64) -> u64 {
    std::env::var("BAKA_FUZZ_CASES")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|value: &u64| *value > 0)
        .unwrap_or(default)
}

/// The printed spelling of a folded string value.
///
/// The printer escapes a backslash, a quote and the control characters, so a
/// substring check against the raw value misses a result that needed an escape.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

#[test]
fn randomized_obfuscation_round_trips() {
    let options = EngineOptions::default();
    for case in 0..cases(40) {
        let seed = 0x9E37_79B9_7F4A_7C15u64
            .wrapping_mul(case + 1)
            .rotate_left(17)
            ^ 0xBA5E_5EED;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build(&mut rng, case as usize % 6);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("dec("),
            "seed {seed}: the decoder was not evaluated\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("state ="),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_combined_payloads_round_trip() {
    let options = EngineOptions::default();
    for case in 0..cases(18) {
        let seed = 0xD1B5_4A32_D192_ED03u64
            .wrapping_mul(case + 1)
            .rotate_left(29)
            ^ 0x0BAD_F00D;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_combined(&mut rng, case as usize % 3);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("load"),
            "seed {seed}: the payload loader survived\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.code.contains(&format!("\"{}\"", program.expected)),
            "seed {seed}: the payload was not folded to its value\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_buffer_payloads_round_trip() {
    let options = EngineOptions::default();
    for case in 0..cases(12) {
        let seed = 0x8C4B_2A17_5E9D_31F7u64
            .wrapping_mul(case + 1)
            .rotate_left(11)
            ^ 0xB0FF_EE00;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_buffer_payload(&mut rng, case as usize % 3);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("dec("),
            "seed {seed}: the buffer decoder was not evaluated\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("B.fromstring") && !report.code.contains("B.writeu8"),
            "seed {seed}: the buffer construction survived\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.code.contains(&format!("\"{}\"", program.expected)),
            "seed {seed}: the payload was not folded to its value\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_table_result_decoders_round_trip() {
    // Isolate the call evaluator: whole-program and closed-region evaluation
    // would execute the entire sample and hide whether the table result was
    // rebuilt at the call site.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(24) {
        let seed = 0x7A3C_1B95_D2E4_8F60u64
            .wrapping_mul(case + 1)
            .rotate_left(19)
            ^ 0x0BAD_C0DE_1234;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_table_result_family(&mut rng, case as usize % 6);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("dec("),
            "seed {seed}: the table-returning decoder was not evaluated\n--- output ---\n{}",
            report.code
        );
        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_state_families_round_trip() {
    // The structural recovery is what is under test here, so the whole-program
    // fold stays off and the dispatcher must be reconstructed explicitly.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    for case in 0..cases(24) {
        let seed = 0x51F2_9D3C_7A48_B6E1u64
            .wrapping_mul(case + 1)
            .rotate_left(23)
            ^ 0x5EED_1234;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_state_family(&mut rng, case as usize % 10);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("while") && !report.code.contains("repeat"),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("dec("),
            "seed {seed}: the decoder was not evaluated\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.code.contains(&format!("\"{}\"", program.expected)),
            "seed {seed}: the state machine was not folded to its value\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_cycle_families_round_trip() {
    // The counted cycle must become a loop (or be unrolled afterwards), but the
    // flattened tree has to disappear in either case, and the counter the work
    // arm reads has to keep its per-lap value. Prefix and whole-program
    // evaluation stay off so the structural pass is what recovers the loop.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(24) {
        let seed = 0xC2B2_AE3D_27D4_EB4Fu64
            .wrapping_mul(case + 1)
            .rotate_left(19)
            ^ 0x0C1C_1E5A;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_cycle_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("state <=") && !report.code.contains("state ~="),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_arm_local_cycles_are_recovered() {
    // A repeated arm that declares a local is printed as a loop only when the
    // declaration is hoisted: the pre-loop copy and the lap tail then store
    // into one binding, so the loop test and the work arm observe the same
    // cell the MIR has. The report must verify and the output must run.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(12) {
        let seed = 0x9E37_79B9_7F4A_7C15u64
            .wrapping_mul(case + 1)
            .rotate_left(29)
            ^ 0x5DEE_CE66_D1D5_1D2F;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_arm_local_cycle_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the reprint was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("state <=") && !report.code.contains("state ~="),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_function_table_families_round_trip() {
    // A shared update calls a helper from a fresh literal table, so the table
    // is a transition map written as functions. Every state adds a random
    // amount once and the last state returns the sum.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(12) {
        let seed = 0x2545_F491_4F6C_DD1Du64
            .wrapping_mul(case + 1)
            .rotate_left(23)
            ^ 0x1319_8A2E;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_function_table_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("step[") && !report.code.contains("st == 1"),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_goto_exit_families_round_trip() {
    // Every working state adds a random amount and the last arm leaves the
    // loop through a forward goto, so the dispatcher has no break arm at all.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(12) {
        let seed = 0x9E37_79B9_7F4A_7C15u64
            .wrapping_mul(case + 1)
            .rotate_left(17)
            ^ 0x51ED_270B;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_goto_exit_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("goto") && !report.code.contains("st == 1"),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}
#[test]
fn randomized_choice_tree_families_round_trip() {
    // The first arm selects its next state through a nested if/elseif tree,
    // every leaf reaches an arm that returns, and the calls exercise every
    // leaf, so the whole dispatcher has to collapse into the branches.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(12) {
        let seed = 0xD1B5_4A32_D192_ED03u64
            .wrapping_mul(case + 1)
            .rotate_left(11)
            ^ 0x2545_F491_4F6C_DD1D;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_choice_tree_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("while") && !report.code.contains("st == 1"),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_return_cycle_families_round_trip() {
    // The cycle closes through the storing side of a return fork, so the
    // recovered loop can only leave through the return. Prefix and
    // whole-program evaluation stay off so the structural pass is what
    // recovers the loop.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(12) {
        let seed = 0x7F4A_7C15_9E37_79B9u64
            .wrapping_mul(case + 1)
            .rotate_left(13)
            ^ 0x5DEE_CE66;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_return_cycle_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("st == 1"),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_cell_cycle_families_round_trip() {
    // The counted cycle again, but the dispatcher state is a cell of a fresh
    // table. The fork's repeating side writes the cell value it observed, so
    // the whole arm becomes a loop body and the flattening disappears.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(24) {
        let seed = 0x3D19_7A4C_E2B8_05F7u64
            .wrapping_mul(case + 1)
            .rotate_left(11)
            ^ 0x6A09_E667_F3BC_C908u64;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_cell_cycle_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("s == 1") && !report.code.contains("tb[1] =="),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_split_fork_families_round_trip() {
    // A fork whose two sides leave the loop at different states: the state
    // must be written on each side when the program returns it, and left
    // alone when nothing reads it after the loop. The flattened tree has to
    // disappear in both variants.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(24) {
        let seed = 0x9A3C_51D7_2B0E_84F1u64
            .wrapping_mul(case + 1)
            .rotate_left(23)
            ^ 0x517C_C1B7_3A2D_9E4Bu64;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_split_fork_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("pc <") && !report.code.contains("pc =="),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_nested_split_families_round_trip() {
    // A fork met while following a path whose own sides leave at different
    // states. Each nested side must write its value when the state is read
    // after the loop, and write nothing when it is dead. The dispatcher must
    // vanish in both variants.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(18) {
        let seed = 0x6F2A_9C41_D8B7_3E05u64
            .wrapping_mul(case + 1)
            .rotate_left(11)
            ^ 0x2D8E_4B17_6A3C_95F1u64;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_nested_split_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("pc <") && !report.code.contains("pc =="),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_split_return_families_round_trip() {
    // A leaf that returns from both sides of a trailing test must end the
    // dispatcher like a bare return: the branch stays where it ran and the
    // loop disappears on every seed.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(16) {
        let seed = 0x3C81_D0F5_7A2E_469Bu64
            .wrapping_mul(case + 1)
            .rotate_left(23)
            ^ 0x9B4D_2E71_C05A_68F3u64;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_split_return_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("pc ==") && !report.code.contains("while"),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_path_return_families_round_trip() {
    // A returning fork met on a fork path stores a state the path already
    // visited, so the region becomes one lap ending at that return. The output
    // must keep that lap as a loop, carry no state comparison and still return
    // the same value on every seed.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    // Keep the pure call so the recovered lap stays visible: with call
    // evaluation on, the whole call folds to one literal string.
    options.transform.evaluate_calls = false;
    for case in 0..cases(16) {
        let seed = 0x64A3_1C29_F8D5_7B0Eu64
            .wrapping_mul(case + 1)
            .rotate_left(17)
            ^ 0xD2F8_6B31_9E4A_05C7u64;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_path_return_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.transform.unflattened_dispatchers >= 1,
            "seed {seed}: the unflatten pass recovered nothing\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains("pc =="),
            "seed {seed}: the dispatcher was not reconstructed\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.code.contains("while true"),
            "seed {seed}: the lap was not rebuilt as a loop\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}


#[test]
fn randomized_flag_families_round_trip() {
    // A dispatcher whose loop condition is a separate control flag: the flag
    // must vanish with the loop while the selected arms keep their order and
    // their effects. A flag read, capture or non-trailing store is covered by
    // the pipeline refusals; here every generated shape is recoverable.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    for case in 0..cases(24) {
        let seed = 0x9E37_79B9_7F4A_7C15u64
            .wrapping_mul(case + 1)
            .rotate_left(29)
            ^ 0xF1A6_5EED;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let program = build_flag_family(&mut rng);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value
{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}
--- source ---
{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified
--- source ---
{}
--- output ---
{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("while") && !report.code.contains("repeat"),
            "seed {seed}: the flag dispatcher was not reconstructed
--- output ---
{}",
            report.code
        );
        assert!(
            !report.code.contains("dec("),
            "seed {seed}: the decoder was not evaluated
--- output ---
{}",
            report.code
        );
        assert!(
            report.code.contains(&quoted(&program.expected)),
            "seed {seed}: the state sequence was not folded to its value
--- output ---
{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed}: reconstructed output changed behaviour
--- output ---
{}",
            report.code
        );
    }
}

#[test]
fn randomized_structural_families_round_trip() {
    // The structural recovery is what is under test here, so the whole-program
    // fold stays off and every shape has to be folded by its own pass.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    for case in 0..cases(60) {
        let seed = 0xC2B2_AE35_3C6E_F372u64
            .wrapping_mul(case + 1)
            .rotate_left(19)
            ^ 0x7A11_0C0D;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let variant = case as usize % 26;
        let program = build_structural_family(&mut rng, variant);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        match variant {
            0 => {
                assert!(!report.code.contains("goto"), "seed {seed}: goto survived\n{}", report.code);
                assert!(!report.code.contains("::"), "seed {seed}: label survived\n{}", report.code);
            }
            10 => {
                assert!(!report.code.contains("repeat"), "seed {seed}: repeat survived\n{}", report.code);
            }
            11 => {
                assert!(!report.code.contains("for "), "seed {seed}: payload loop survived\n{}", report.code);
            }
            12 => {
                assert!(!report.code.contains("ipairs"), "seed {seed}: ipairs survived\n{}", report.code);
            }
            1 | 2 | 3 | 7 | 9 | 13 | 14 | 15 | 16 | 20 | 21 | 22 => {
                assert!(
                    !report.code.contains("while") && !report.code.contains("repeat"),
                    "seed {seed} variant {variant}: dispatcher survived\n{}",
                    report.code
                );
            }
            23 | 24 | 25 => {
                assert!(
                    !report.code.contains("state == "),
                    "seed {seed} variant {variant}: dispatcher survived\n{}",
                    report.code
                );
            }
            17 => {
                assert!(
                    !report.code.contains("split("),
                    "seed {seed}: truncated helper call survived\n{}",
                    report.code
                );
            }
            18 => {
                assert!(
                    !report.code.contains("pair("),
                    "seed {seed}: expanded helper call survived\n{}",
                    report.code
                );
            }
            19 => {
                assert!(
                    !report.code.contains("outer(inner)"),
                    "seed {seed}: nested helper call survived\n{}",
                    report.code
                );
            }
            4 => {
                assert!(!report.code.contains("junk"), "seed {seed}: dead table survived\n{}", report.code);
            }
            5 | 8 => {
                assert!(!report.code.contains("gsub"), "seed {seed}: gsub call survived\n{}", report.code);
            }
            _ => {
                assert!(
                    !report.code.contains("table.concat"),
                    "seed {seed}: table.concat survived\n{}",
                    report.code
                );
            }
        }
        // A data-dependent loop count stays a loop by design; every other
        // shape has to collapse to its primitive result.
        assert!(
            variant == 0
                || variant == 20
                || variant == 23
                || variant == 24
                || variant == 25
                || report.code.contains(&format!("\"{}\"", program.expected))
                || report.code.contains(&program.expected),
            "seed {seed} variant {variant}: result was not folded\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_handler_upvalue_round_trip() {
    // Handler expansion is what is under test here, so the whole-program fold
    // stays off and the dispatch call has to be copied by the handler pass.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    for case in 0..cases(16) {
        let seed = 0x5D2C_81F4_1B7A_9E63u64
            .wrapping_mul(case + 1)
            .rotate_left(23)
            ^ 0x0F1E_2D3C;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let add = rng.range(1, 50);
        let variant = case as usize % 2;
        let source = if variant == 0 {
            format!(
                "local acc = 0\nlocal state = 1\nlocal vm = {{\n  step = function(self, n)\n    acc = acc + {}\n    state = 0\n    return state\n  end,\n}}\nwhile state ~= 0 do\n  state = vm:step(state)\nend\nreturn tostring(acc)\n",
                obf_int(&mut rng, add)
            )
        } else {
            format!(
                "local regs = {{ 0 }}\nlocal state = 1\nlocal vm = {{\n  step = function(self, n)\n    regs[1] = regs[1] + {}\n    return self:finish(n)\n  end,\n  finish = function(self, n)\n    state = 0\n    return state\n  end,\n}}\nwhile state ~= 0 do\n  state = vm:step(state)\nend\nreturn tostring(regs[1])\n",
                obf_int(&mut rng, add)
            )
        };
        let expected = add.to_string();

        let before = run(&source);
        assert_eq!(
            before, expected,
            "seed {seed}: the generator itself produced the wrong value\n{source}"
        );

        let report = baka_core::deobfuscate(&source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{source}",
            report.status,
            report.diagnostics.summary()
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{source}\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains(":step("),
            "seed {seed} variant {variant}: dispatch call survived\n{}",
            report.code
        );
        if variant == 1 {
            assert!(
                !report.code.contains("self:finish("),
                "seed {seed}: nested handler call survived\n{}",
                report.code
            );
        }

        let after = run(&report.code);
        assert_eq!(
            after, expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_vararg_handler_round_trip() {
    // Vararg handler expansion is what is under test here, so the
    // whole-program fold stays off and the dispatch call has to be copied by
    // the handler pass.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    for case in 0..cases(16) {
        let seed = 0x71C3_9A5E_D482_06BFu64
            .wrapping_mul(case + 1)
            .rotate_left(17)
            ^ 0x2B4D_91E7;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let first = rng.range(1, 40);
        let second = rng.range(1, 40);
        let factor = rng.range(2, 9);
        let variant = case as usize % 3;
        let (source, expected) = match variant {
            0 => (
                format!(
                    "local acc = 0\nlocal state = 1\nlocal vm = {{\n  step = function(self, n, ...)\n    local a, b = ...\n    acc = acc + n + a + b + select(\"#\", ...)\n    state = 0\n    return state\n  end,\n}}\nwhile state ~= 0 do\n  state = vm:step(state, {}, {})\nend\nreturn tostring(acc)\n",
                    obf_int(&mut rng, first),
                    obf_int(&mut rng, second)
                ),
                (1 + first + second + 2).to_string(),
            ),
            1 => (
                format!(
                    "local acc = 0\nlocal state = 1\nlocal vm = {{\n  step = function(self, n, ...)\n    state = self:finish(...)\n    return state\n  end,\n  finish = function(self, a, b)\n    acc = acc + a * {} + b\n    state = 0\n    return state\n  end,\n}}\nwhile state ~= 0 do\n  state = vm:step(state, {}, {})\nend\nreturn tostring(acc)\n",
                    factor,
                    obf_int(&mut rng, first),
                    obf_int(&mut rng, second)
                ),
                (first * factor + second).to_string(),
            ),
            _ => (
                format!(
                    "local vm = {{\n  step = function(self, ...)\n    return ...\n  end,\n}}\nlocal a, b = vm:step({}, {})\nreturn tostring(a * 10 + b)\n",
                    obf_int(&mut rng, first),
                    obf_int(&mut rng, second)
                ),
                (first * 10 + second).to_string(),
            ),
        };

        let before = run(&source);
        assert_eq!(
            before, expected,
            "seed {seed}: the generator itself produced the wrong value\n{source}"
        );

        let report = baka_core::deobfuscate(&source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{source}",
            report.status,
            report.diagnostics.summary()
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{source}\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains(":step("),
            "seed {seed} variant {variant}: dispatch call survived\n{}",
            report.code
        );
        if variant == 1 {
            assert!(
                !report.code.contains("self:finish("),
                "seed {seed}: nested handler call survived\n{}",
                report.code
            );
        }

        let after = run(&report.code);
        assert_eq!(
            after, expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_function_sugar_handler_round_trip() {
    // The table is declared empty and filled by function declarations, so the
    // handler pass has to take it from the contiguous stores rather than from
    // one constructor.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    for case in 0..cases(12) {
        let seed = 0x71C3_5A0E_D92B_46F1u64
            .wrapping_mul(case + 1)
            .rotate_left(13)
            ^ 0x2B8D_64E5;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let add = rng.range(1, 80);
        let variant = case as usize % 2;
        let source = if variant == 0 {
            format!(
                "local acc = 0\nlocal state = 1\nlocal vm = {{}}\nfunction vm:step(n)\n  acc = acc + {}\n  state = 0\n  return state\nend\nwhile state ~= 0 do\n  state = vm:step(state)\nend\nreturn tostring(acc)\n",
                obf_int(&mut rng, add)
            )
        } else {
            format!(
                "local regs = {{ 0 }}\nlocal state = 1\nlocal vm = {{}}\nfunction vm:step(n)\n  regs[1] = regs[1] + {}\n  return self:finish(n)\nend\nfunction vm:finish(n)\n  state = 0\n  return state\nend\nwhile state ~= 0 do\n  state = vm.step(vm, state)\nend\nreturn tostring(regs[1])\n",
                obf_int(&mut rng, add)
            )
        };
        let expected = add.to_string();

        let before = run(&source);
        assert_eq!(
            before, expected,
            "seed {seed}: the generator itself produced the wrong value\n{source}"
        );

        let report = baka_core::deobfuscate(&source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{source}",
            report.status,
            report.diagnostics.summary()
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{source}\n--- output ---\n{}",
            report.code
        );
        assert!(
            !dispatch_call_survives(&report.code),
            "seed {seed} variant {variant}: a dispatch call survived\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_captured_handler_table_round_trip() {
    // The dispatch loop lives in a closure that captures the table, so the
    // handler pass tracks an upvalue and still has to prove the table stable.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    for case in 0..cases(12) {
        let seed = 0x5E1B_9C47_A2D8_307Fu64
            .wrapping_mul(case + 1)
            .rotate_left(9)
            ^ 0x1F6A_52C3;
        let mut rng = Rng::new(seed);
        trace(case, seed);
        let add = rng.range(1, 80);
        let variant = case as usize % 2;
        let source = if variant == 0 {
            format!(
                "local acc = 0\nlocal state = 1\nlocal vm = {{\n  step = function(self, n)\n    acc = acc + {}\n    state = 0\n    return state\n  end,\n}}\nlocal function drive()\n  while state ~= 0 do\n    state = vm:step(state)\n  end\nend\ndrive()\nreturn tostring(acc)\n",
                obf_int(&mut rng, add)
            )
        } else {
            format!(
                "local regs = {{ 0 }}\nlocal state = 1\nlocal vm = {{}}\nfunction vm:step(n)\n  regs[1] = regs[1] + {}\n  return self:finish(n)\nend\nfunction vm:finish(n)\n  state = 0\n  return state\nend\nlocal function drive()\n  while state ~= 0 do\n    state = vm.step(vm, state)\n  end\nend\ndrive()\nreturn tostring(regs[1])\n",
                obf_int(&mut rng, add)
            )
        };
        let expected = add.to_string();

        let before = run(&source);
        assert_eq!(
            before, expected,
            "seed {seed}: the generator itself produced the wrong value\n{source}"
        );

        let report = baka_core::deobfuscate(&source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{source}",
            report.status,
            report.diagnostics.summary()
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{source}\n--- output ---\n{}",
            report.code
        );
        assert!(
            !dispatch_call_survives(&report.code),
            "seed {seed} variant {variant}: a dispatch call survived\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_explicit_self_handler_round_trip() {
    // Explicit-self dispatch is what is under test here, so the whole-program
    // fold stays off and the call has to be copied by the handler pass.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    for case in 0..cases(16) {
        let seed = 0x4C7A_1D93_E5B2_8F06u64
            .wrapping_mul(case + 1)
            .rotate_left(11)
            ^ 0x6D2F_03A9;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let add = rng.range(1, 50);
        let variant = case as usize % 2;
        let source = if variant == 0 {
            format!(
                "local acc = 0\nlocal state = 1\nlocal vm = {{\n  step = function(self, n)\n    acc = acc + {}\n    state = 0\n    return state\n  end,\n}}\nwhile state ~= 0 do\n  state = vm.step(vm, state)\nend\nreturn tostring(acc)\n",
                obf_int(&mut rng, add)
            )
        } else {
            format!(
                "local regs = {{ 0 }}\nlocal state = 1\nlocal vm = {{\n  step = function(self, n)\n    regs[1] = regs[1] + {}\n    return self.finish(self, n)\n  end,\n  finish = function(self, n)\n    state = 0\n    return state\n  end,\n}}\nwhile state ~= 0 do\n  state = vm.step(vm, state)\nend\nreturn tostring(regs[1])\n",
                obf_int(&mut rng, add)
            )
        };
        let expected = add.to_string();

        let before = run(&source);
        assert_eq!(
            before, expected,
            "seed {seed}: the generator itself produced the wrong value\n{source}"
        );

        let report = baka_core::deobfuscate(&source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{source}",
            report.status,
            report.diagnostics.summary()
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{source}\n--- output ---\n{}",
            report.code
        );
        assert!(
            !report.code.contains(":step(") && !report.code.contains(".step("),
            "seed {seed} variant {variant}: dispatch call survived\n{}",
            report.code
        );
        if variant == 1 {
            assert!(
                !report.code.contains(".finish("),
                "seed {seed}: nested explicit-self call survived\n{}",
                report.code
            );
        }

        let after = run(&report.code);
        assert_eq!(
            after, expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_numeric_handler_round_trip() {
    // Numeric and positional handler keys are what is under test here, so the
    // whole-program fold stays off and every dispatch call has to be copied by
    // the handler pass.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    for case in 0..cases(18) {
        let seed = 0x9E37_79B9_7F4A_7C15u64
            .wrapping_mul(case + 1)
            .rotate_left(7)
            ^ 0x51ED_270B;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let add = rng.range(1, 50);
        let mul = rng.range(2, 9);
        let sub = rng.range(0, 20);
        let expected = ((add * mul) - sub).to_string();
        let handlers = format!(
            "local acc = 0
local ops = {{
  function(vm)
    acc = acc + {}
    return acc
  end,
  [3] = function(vm)
    acc = acc * {}
    return acc
  end,
  [5] = function(vm)
    acc = acc - {}
    return acc
  end,
}}
",
            obf_int(&mut rng, add),
            obf_int(&mut rng, mul),
            obf_int(&mut rng, sub)
        );
        let variant = case as usize % 3;
        let source = match variant {
            0 => format!(
                "{handlers}local x = ops[1]({{ pc = 1 }})
local y = ops[3]({{ pc = 2 }})
local z = ops[5]({{ pc = 3 }})
return tostring(acc)
"
            ),
            1 => format!(
                "{handlers}local code = {{ 1, 3, 5 }}
for pc = 1, 3 do
  ops[code[pc]]({{ pc = pc }})
end
return tostring(acc)
"
            ),
            _ => {
                let mut stored = String::from("local acc = 0
local ops = {}
");
                stored.push_str(&format!(
                    "ops[1] = function(vm)
  acc = acc + {}
  return acc
end
ops[3] = function(vm)
  acc = acc * {}
  return acc
end
ops[5] = function(vm)
  acc = acc - {}
  return acc
end
",
                    obf_int(&mut rng, add),
                    obf_int(&mut rng, mul),
                    obf_int(&mut rng, sub)
                ));
                stored.push_str(
                    "local x = ops[1]({ pc = 1 })
local y = ops[3]({ pc = 2 })
local z = ops[5]({ pc = 3 })
return tostring(acc)
",
                );
                stored
            }
        };

        let before = run(&source);
        assert_eq!(
            before, expected,
            "seed {seed}: the generator itself produced the wrong value\n{source}"
        );

        let report = baka_core::deobfuscate(&source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{source}",
            report.status,
            report.diagnostics.summary()
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{source}\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.transform.handler_sites > 0,
            "seed {seed} variant {variant}: no numeric dispatch was expanded\n{}",
            report.code
        );
        for dispatch in ["ops[1](", "ops[3](", "ops[5]("] {
            assert!(
                !report.code.contains(dispatch),
                "seed {seed} variant {variant}: {dispatch} survived\n{}",
                report.code
            );
        }

        let after = run(&report.code);
        assert_eq!(
            after, expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_prefix_families_round_trip() {
    // Prefix folding is what is under test here, so the whole-program fold
    // stays off and the host read after the payload keeps the chunk open.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    for case in 0..cases(25) {
        let seed = 0xA24B_AED4_963E_E407u64
            .wrapping_mul(case + 1)
            .rotate_left(31)
            ^ 0x0FF1_CE00;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let variant = case as usize % 5;
        let program = build_prefix_family(&mut rng, variant);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        match variant {
            0 => assert!(
                !report.code.contains("gmatch"),
                "seed {seed}: the gmatch decoder survived\n{}",
                report.code
            ),
            1 => assert!(
                !report.code.contains("table.insert"),
                "seed {seed}: the insert loop survived\n{}",
                report.code
            ),
            2 => assert!(
                !report.code.contains("upper"),
                "seed {seed}: the library alias call survived\n{}",
                report.code
            ),
            3 => assert!(
                !report.code.contains("table.sort"),
                "seed {seed}: the sort survived\n{}",
                report.code
            ),
            _ => assert!(
                !report.code.contains("table.remove"),
                "seed {seed}: the drain loop survived\n{}",
                report.code
            ),
        }
        // The string shapes fold to a literal, so the check has to look for the
        // printed spelling; the byte shape can legitimately contain a backslash.
        let printed = if variant <= 2 {
            quoted(&program.expected)
        } else {
            program.expected.clone()
        };
        assert!(
            report.code.contains(&printed),
            "seed {seed} variant {variant}: the prefix was not folded\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_goto_families_round_trip() {
    // The goto-specific counter proof is under test, so every closed program
    // here must be folded by unroll before whole-program or prefix evaluation
    // could hide whether the label and back edge were actually recovered.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(48) {
        let seed = 0x6D5A_3F41_B27C_E919u64
            .wrapping_mul(case + 1)
            .rotate_left(27)
            ^ 0x0BAD_CAFE;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let variant = case as usize % 8;
        let program = build_goto_family(&mut rng, variant);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("goto") && !report.code.contains("::"),
            "seed {seed} variant {variant}: the goto loop survived\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.code.contains(&program.expected),
            "seed {seed} variant {variant}: the loop was not folded to its value\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_iteration_families_round_trip() {
    // Generalized iteration is order-unspecified, so the integer-accumulator
    // certificate is what makes these folds sound. The whole-program pass
    // handles the closed shapes, the helper evaluator handles the two calls and
    // prefix evaluation handles the trailing host read.
    let options = EngineOptions::default();
    for case in 0..cases(42) {
        let seed = 0xC41B_7E20_5D93_A6F1u64
            .wrapping_mul(case + 1)
            .rotate_left(19)
            ^ 0x1234_5678;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let variant = case as usize % 7;
        let program = build_iteration_family(&mut rng, variant);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("for "),
            "seed {seed} variant {variant}: the iteration survived\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.code.contains(&program.expected),
            "seed {seed} variant {variant}: the iteration was not folded to its value\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_table_state_families_round_trip() {
    // Table-flow and constant propagation must recover these on their own, so
    // the program-level evaluators are disabled. Every program is closed and
    // its only observable result is the folded integer.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(48) {
        let seed = 0x51D7_9C2A_E6B3_407Fu64
            .wrapping_mul(case + 1)
            .rotate_left(41)
            ^ 0x0F1E_2D3C;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let variant = case as usize % 10;
        let program = build_table_state_family(&mut rng, variant);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            report.code.contains(&program.expected),
            "seed {seed} variant {variant}: the table state was not folded to its value\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_table_field_loop_families_round_trip() {
    // Whole-program and prefix folds stay off, so only the unroll pass can
    // remove these loops and the table-field counter proof is what is tested.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(40) {
        let seed = 0x7A19_C5E3_2B84_D06Fu64
            .wrapping_mul(case + 1)
            .rotate_left(37)
            ^ 0x2468_ACE0;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let variant = case as usize % 6;
        let program = build_table_loop_family(&mut rng, variant);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("while") && !report.code.contains("repeat"),
            "seed {seed} variant {variant}: the loop survived\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.code.contains(&program.expected),
            "seed {seed} variant {variant}: the loop was not folded to its value\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_construction_families_round_trip() {
    // A fresh table filled from a literal subject is order-independent only
    // under the construction proof. These shapes exercise whole-program and
    // closed-region replay of a built table, including the inverse-map decoder
    // and the multi-value final return.
    let options = EngineOptions::default();
    for case in 0..cases(42) {
        let seed = 0x3C95_1F6A_E0B2_74D8u64
            .wrapping_mul(case + 1)
            .rotate_left(23)
            ^ 0x6D2B_9E47;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let variant = case as usize % 7;
        let program = build_construction_family(&mut rng, variant);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("pairs") && !report.code.contains("for "),
            "seed {seed} variant {variant}: the construction loop survived\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.code.contains(&program.expected),
            "seed {seed} variant {variant}: the built table was not folded to its value\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_mixed_dialect_round_trip() {
    // The union grammar accepts Lua labels and goto next to Luau type
    // annotations, compound assignment, continue, if-expressions and
    // interpolated strings. A closed chunk must fold as one unit even when no
    // single real dialect would accept every statement.
    let options = EngineOptions::default();
    for case in 0..cases(36) {
        let seed = 0x9E37_79B9_7F4A_7C15u64
            .wrapping_mul(case + 1)
            .rotate_left(23)
            ^ 0xA5A5_5A5A;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let variant = case as usize % 3;
        let program = build_mixed_dialect_family(&mut rng, variant);

        let before = run(&program.source);
        assert_eq!(
            before, program.expected,
            "seed {seed}: the generator itself produced the wrong value\n{}",
            program.source
        );

        let report = baka_core::deobfuscate(&program.source, &options);
        assert!(
            report.ok,
            "seed {seed} variant {variant}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            program.source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed} variant {variant}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            program.source,
            report.code
        );
        assert!(
            !report.code.contains("for ") && !report.code.contains("goto") && !report.code.contains("::"),
            "seed {seed} variant {variant}: a mixed-dialect statement survived\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.code.contains(&format!("return {}", program.expected)),
            "seed {seed} variant {variant}: the chunk was not folded to its value\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, program.expected,
            "seed {seed} variant {variant}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}

#[test]
fn randomized_invoked_closures_round_trip() {
    // A guard literal wrapped in a closure invoked in place. The library write
    // disables whole-call evaluation, and region and whole-program folding stay
    // off, so only the position-local inlining rule can expose the value.
    let mut options = EngineOptions::default();
    options.transform.whole_program = false;
    options.transform.closed_region = false;
    for case in 0..cases(40) {
        let seed = 0x51ED_270B_9C3A_D4F1u64
            .wrapping_mul(case + 1)
            .rotate_left(23)
            ^ 0x0BAD_5EED;
        trace(case, seed);
        let mut rng = Rng::new(seed);
        let first = rng.range(-90, 90);
        let second = rng.range(1, 50);
        let third = rng.range(1, 30);
        let source = format!(
            "string.custom = {}\nlocal a = (function() return {} end)()\nlocal b = (function() return a + {} end)()\nlocal c = (function() return b * {} end)()\nreturn tostring(c)\n",
            rng.range(1, 9),
            obf_int(&mut rng, first),
            obf_int(&mut rng, second),
            obf_int(&mut rng, third),
        );
        let expected = ((first + second) * third).to_string();

        let before = run(&source);
        assert_eq!(
            before, expected,
            "seed {seed}: the generator itself produced the wrong value\n{source}"
        );

        let report = baka_core::deobfuscate(&source, &options);
        assert!(
            report.ok,
            "seed {seed}: status {:?}, diagnostics: {}\n--- source ---\n{}",
            report.status,
            report.diagnostics.summary(),
            source
        );
        assert_eq!(
            report.status,
            Status::Verified,
            "seed {seed}: the rewrite was not verified\n--- source ---\n{}\n--- output ---\n{}",
            source,
            report.code
        );
        assert!(
            !report.code.contains("function"),
            "seed {seed}: the invoked closure survived\n--- output ---\n{}",
            report.code
        );
        assert!(
            report.transform.inlined_sites >= 1,
            "seed {seed}: nothing was inlined\n--- output ---\n{}",
            report.code
        );

        let after = run(&report.code);
        assert_eq!(
            after, expected,
            "seed {seed}: reconstructed output changed behaviour\n--- output ---\n{}",
            report.code
        );
    }
}
