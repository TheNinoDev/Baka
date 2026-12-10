use baka_ir::*;
use baka_parser::{BinOp, Language, UnOp};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputMode {
    Faithful,
    Clean,
    Aggressive,
    Analysis,
}

impl OutputMode {
    pub fn as_str(self) -> &'static str {
        match self {
            OutputMode::Faithful => "faithful",
            OutputMode::Clean => "clean",
            OutputMode::Aggressive => "aggressive",
            OutputMode::Analysis => "analysis",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dialect {
    MatchInput,
    Lua,
    Luau,
}

#[derive(Clone, Debug)]
pub struct CodegenConfig {
    pub indent: usize,
    pub mode: OutputMode,
    pub dialect: Dialect,
    pub emit_types: bool,
    pub blank_lines: bool,
}

impl Default for CodegenConfig {
    fn default() -> Self {
        Self {
            indent: 2,
            mode: OutputMode::Clean,
            dialect: Dialect::MatchInput,
            emit_types: true,
            blank_lines: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct GeneratedSource {
    pub code: String,
    pub lines: usize,
    pub bytes: usize,
    pub warnings: Vec<String>,
}

pub fn generate(module: &Module, config: &CodegenConfig) -> GeneratedSource {
    let dialect = match config.dialect {
        Dialect::MatchInput => {
            if module.language == Language::Luau {
                Language::Luau
            } else {
                Language::Lua
            }
        }
        Dialect::Lua => Language::Lua,
        Dialect::Luau => Language::Luau,
    };
    let emit_types = config.emit_types && dialect == Language::Luau && matches!(config.mode, OutputMode::Faithful | OutputMode::Analysis);
    let names = build_names(module, dialect);
    let mut e = Emitter {
        module,
        cfg: config,
        names,
        out: String::with_capacity(module.source_len.max(256)),
        dialect,
        emit_types,
        warnings: Vec::new(),
        loop_stack: Vec::new(),
        loop_counter: 0,
        current_vararg: module.functions[module.main as usize].vararg,
        label_prefix: pick_label_prefix(module),
    };
    e.emit_chunk();
    let mut code = e.out;
    while code.ends_with('\n') {
        code.pop();
    }
    if !code.is_empty() {
        code.push('\n');
    }
    let lines = code.lines().count();
    let bytes = code.len();
    GeneratedSource { code, lines, bytes, warnings: e.warnings }
}

/// Render a single expression in the context of a module. Used by the
/// constant-pool recovery pass to stage materialised values without generating
/// a whole chunk.
pub fn generate_expression(module: &Module, expr: &Expr, config: &CodegenConfig) -> String {
    let dialect = match config.dialect {
        Dialect::MatchInput => module.language,
        Dialect::Lua => Language::Lua,
        Dialect::Luau => Language::Luau,
    };
    let mut e = Emitter {
        module,
        cfg: config,
        names: build_names(module, dialect),
        out: String::with_capacity(64),
        dialect,
        emit_types: config.emit_types && dialect == Language::Luau,
        warnings: Vec::new(),
        loop_stack: Vec::new(),
        loop_counter: 0,
        current_vararg: module.functions[module.main as usize].vararg,
        label_prefix: pick_label_prefix(module),
    };
    e.emit_expr(expr, 0, false, 0);
    e.out
}

struct Emitter<'a> {
    module: &'a Module,
    cfg: &'a CodegenConfig,
    names: Vec<String>,
    out: String,
    dialect: Language,
    emit_types: bool,
    warnings: Vec<String>,
    loop_stack: Vec<Option<String>>,
    loop_counter: u32,
    current_vararg: bool,
    label_prefix: String,
}

impl<'a> Emitter<'a> {
    fn emit_chunk(&mut self) {
        let body = self.module.main_body().clone();
        self.emit_block(&body, 0, true);
    }

    fn push(&mut self, s: &str) {
        self.out.push_str(s);
    }

    fn push_name(&mut self, id: VarId) {
        let name = self.names[id as usize].clone();
        self.push(&name);
    }

    fn newline(&mut self) {
        self.out.push('\n');
    }

    fn write_indent(&mut self, indent: usize) {
        for _ in 0..indent * self.cfg.indent {
            self.out.push(' ');
        }
    }

    fn emit_block(&mut self, block: &Block, indent: usize, top_level: bool) {
        let mut prev_was_def = false;
        for (i, st) in block.stmts.iter().enumerate() {
            let is_def = is_definition(st);
            if top_level && self.cfg.blank_lines && prev_was_def && is_def {
                self.newline();
            }
            if top_level && self.cfg.blank_lines && !prev_was_def && i > 0 && matches!(st.kind, StmtKind::TypeAlias { .. }) {
                self.newline();
            }
            if i > 0 && self.stmt_starts_with_paren(st) {
                self.separate_paren_statement();
            }
            self.emit_stmt(st, indent);
            prev_was_def = is_def;
        }
    }

    /// Whether a statement's first emitted token is `(`.
    ///
    /// A newline is not a statement boundary: `f()` followed by
    /// `(function() ... end)()` reparses as one call `f()(function() ... end)()`.
    /// The emitter therefore needs a `;` between the two.
    fn stmt_starts_with_paren(&self, st: &Statement) -> bool {
        match &st.kind {
            StmtKind::Expr(e) => expr_starts_with_paren(e, self.emit_types),
            StmtKind::Assign { targets, values } => {
                let function_decl = targets.len() == 1
                    && values.len() == 1
                    && matches!(values[0], Expr::Closure(_))
                    && !matches!(targets[0], Place::Var(_))
                    && place_path(&targets[0], &self.names, self.prints_env_as_global_field()).is_some();
                !function_decl && targets.first().is_some_and(|t| place_starts_with_paren(t, self.emit_types))
            }
            _ => false,
        }
    }

    /// Put a `;` at the end of the previous statement, before its newline, so a
    /// following statement that begins with `(` cannot continue its last
    /// expression as a call.
    fn separate_paren_statement(&mut self) {
        if self.out.is_empty() {
            return;
        }
        let mut newlines = 0;
        while self.out.ends_with('\n') {
            self.out.pop();
            newlines += 1;
        }
        self.out.push(';');
        for _ in 0..newlines {
            self.out.push('\n');
        }
    }

    fn emit_stmt(&mut self, st: &Statement, indent: usize) {
        match &st.kind {
            StmtKind::Local { vars, values } => self.emit_local(vars, values, indent),
            StmtKind::Assign { targets, values } => self.emit_assign(targets, values, indent),
            StmtKind::Expr(e) => {
                self.write_indent(indent);
                self.emit_expr(e, 0, false, indent);
                self.newline();
            }
            StmtKind::Do(b) => {
                self.write_indent(indent);
                self.push("do");
                self.newline();
                self.emit_block(b, indent + 1, false);
                self.write_indent(indent);
                self.push("end");
                self.newline();
            }
            StmtKind::If { branches, else_block } => {
                if branches.is_empty() {
                    if let Some(eb) = else_block {
                        self.emit_block(eb, indent, false);
                    }
                    return;
                }
                for (i, (cond, body)) in branches.iter().enumerate() {
                    self.write_indent(indent);
                    if i == 0 {
                        self.push("if ");
                    } else {
                        self.push("elseif ");
                    }
                    self.emit_expr(cond, 0, false, indent);
                    self.push(" then");
                    self.newline();
                    self.emit_block(body, indent + 1, false);
                }
                if let Some(eb) = else_block {
                    self.write_indent(indent);
                    self.push("else");
                    self.newline();
                    self.emit_block(eb, indent + 1, false);
                }
                self.write_indent(indent);
                self.push("end");
                self.newline();
            }
            StmtKind::While { cond, body } => {
                self.write_indent(indent);
                self.push("while ");
                self.emit_expr(cond, 0, false, indent);
                self.push(" do");
                self.newline();
                self.begin_loop(body);
                self.emit_loop_body(body, indent + 1);
                self.end_loop(body, indent + 1, indent);
                self.write_indent(indent);
                self.push("end");
                self.newline();
                self.loop_stack.pop();
            }
            StmtKind::Repeat { body, cond } => {
                self.write_indent(indent);
                self.push("repeat");
                self.newline();
                self.begin_loop(body);
                self.emit_loop_body(body, indent + 1);
                self.end_loop(body, indent + 1, indent);
                self.write_indent(indent);
                self.push("until ");
                self.emit_expr(cond, 0, false, indent);
                self.newline();
                self.loop_stack.pop();
            }
            StmtKind::NumericFor { var, start, limit, step, body } => {
                self.write_indent(indent);
                self.push("for ");
                self.push_name(*var);
                self.push(" = ");
                self.emit_expr(start, 0, false, indent);
                self.push(", ");
                self.emit_expr(limit, 0, false, indent);
                if let Some(step) = step {
                    self.push(", ");
                    self.emit_expr(step, 0, false, indent);
                }
                self.push(" do");
                self.newline();
                self.begin_loop(body);
                self.emit_loop_body(body, indent + 1);
                self.end_loop(body, indent + 1, indent);
                self.write_indent(indent);
                self.push("end");
                self.newline();
                self.loop_stack.pop();
            }
            StmtKind::GenericFor { vars, exprs, body } => {
                self.write_indent(indent);
                self.push("for ");
                for (i, v) in vars.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.push_name(*v);
                }
                self.push(" in ");
                for (i, e) in exprs.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.emit_expr(e, 0, false, indent);
                }
                self.push(" do");
                self.newline();
                self.begin_loop(body);
                self.emit_loop_body(body, indent + 1);
                self.end_loop(body, indent + 1, indent);
                self.write_indent(indent);
                self.push("end");
                self.newline();
                self.loop_stack.pop();
            }
            StmtKind::Return { values } => {
                self.write_indent(indent);
                self.push("return");
                if !values.is_empty() {
                    self.push(" ");
                    for (i, v) in values.iter().enumerate() {
                        if i > 0 {
                            self.push(", ");
                        }
                        self.emit_expr(v, 0, false, indent);
                    }
                }
                self.newline();
            }
            StmtKind::Break => {
                self.write_indent(indent);
                self.push("break");
                self.newline();
            }
            StmtKind::Continue => {
                self.write_indent(indent);
                if self.dialect == Language::Luau {
                    self.push("continue");
                } else if let Some(Some(label)) = self.loop_stack.last().cloned() {
                    self.push("goto ");
                    self.push(&label);
                } else {
                    self.push("-- continue (unresolved: no active loop label)");
                    self.warnings.push("continue outside a loop was preserved as a comment".into());
                }
                self.newline();
            }
            StmtKind::Goto(name) => {
                self.write_indent(indent);
                if self.dialect == Language::Luau {
                    self.warnings.push(format!("Luau does not support goto '{name}'; output may need manual review"));
                }
                self.push("goto ");
                self.push(name);
                self.newline();
            }
            StmtKind::Label(name) => {
                self.write_indent(indent);
                self.push("::");
                self.push(name);
                self.push("::");
                self.newline();
            }
            StmtKind::TypeAlias { raw } => {
                if self.dialect == Language::Luau && self.emit_types {
                    self.write_indent(indent);
                    self.push(raw);
                    self.newline();
                }
            }
        }
    }

    fn begin_loop(&mut self, body: &Block) {
        if self.dialect == Language::Lua && loop_has_direct_continue(body) {
            self.loop_counter += 1;
            let label = format!("{}continue_{}", self.label_prefix, self.loop_counter);
            self.loop_stack.push(Some(label));
        } else {
            self.loop_stack.push(None);
        }
    }

    fn end_loop(&mut self, body: &Block, body_indent: usize, _loop_indent: usize) {
        let label = self.loop_stack.last().cloned().flatten();
        if let Some(label) = label {
            if loop_has_direct_continue(body) {
                self.write_indent(body_indent);
                self.push("::");
                self.push(&label);
                self.push("::");
                self.newline();
            }
        }
    }

    /// Emit the body of a loop. In the Lua dialect a body that contains a
    /// `continue` needs preparation because `continue` is printed as a
    /// `goto` to a label at the end of the body.
    ///
    /// Nothing is changed for Luau output or for bodies without a continue:
    /// then the regular block emission is already valid.
    fn emit_loop_body(&mut self, body: &Block, indent: usize) {
        if self.dialect == Language::Lua && loop_has_direct_continue(body) {
            self.emit_lua_continue_body(body, indent);
        } else {
            self.emit_block(body, indent, false);
        }
    }

    /// Emit a loop body that ends in a continue label.
    ///
    /// Lua forbids a `goto` that jumps into the scope of a local and a label
    /// that follows a `return`. Block-level local declarations are therefore
    /// hoisted to the top of the block as bare declarations (their initialiser
    /// stays where it was, as an assignment), and a trailing return is wrapped
    /// in a `do ... end` block. Only the locals directly in this block matter:
    /// locals of nested blocks have left scope before the label, and a
    /// `repeat` condition still sees the body's locals because the hoisted
    /// declaration is inside the same block.
    fn emit_lua_continue_body(&mut self, body: &Block, indent: usize) {
        let mut hoisted: Vec<VarId> = Vec::new();
        for st in &body.stmts {
            if let StmtKind::Local { vars, .. } = &st.kind {
                hoisted.extend(vars.iter().copied());
            }
        }
        if !hoisted.is_empty() {
            self.write_indent(indent);
            self.push("local ");
            for (i, v) in hoisted.iter().enumerate() {
                if i > 0 {
                    self.push(", ");
                }
                self.push_name(*v);
            }
            self.newline();
        }
        let last = body.stmts.len().saturating_sub(1);
        let mut wrote = !hoisted.is_empty();
        for (i, st) in body.stmts.iter().enumerate() {
            match &st.kind {
                StmtKind::Local { vars, values } => {
                    if values.is_empty() {
                        continue;
                    }
                    let targets: Vec<Place> = vars.iter().map(|v| Place::Var(*v)).collect();
                    self.emit_assign(&targets, values, indent);
                }
                StmtKind::Return { values } if i == last => {
                    self.emit_wrapped_return(values, indent);
                }
                _ => {
                    if wrote && self.stmt_starts_with_paren(st) {
                        self.separate_paren_statement();
                    }
                    self.emit_stmt(st, indent);
                }
            }
            wrote = true;
        }
    }

    fn emit_wrapped_return(&mut self, values: &[Expr], indent: usize) {
        self.write_indent(indent);
        self.push("do return");
        if !values.is_empty() {
            self.push(" ");
            for (i, v) in values.iter().enumerate() {
                if i > 0 {
                    self.push(", ");
                }
                self.emit_expr(v, 0, false, indent);
            }
        }
        self.push(" end");
        self.newline();
    }

    fn emit_local(&mut self, vars: &[VarId], values: &[Expr], indent: usize) {
        if let Some(stmt) = self.try_local_function(vars, values, indent) {
            let _ = stmt;
            return;
        }
        self.write_indent(indent);
        self.push("local ");
        for (i, v) in vars.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.push_name(*v);
            if self.emit_types {
                if let Some(ty) = &self.module.var(*v).ty {
                    self.push(": ");
                    self.push(ty);
                }
            }
        }
        if !values.is_empty() {
            self.push(" = ");
            for (i, v) in values.iter().enumerate() {
                if i > 0 {
                    self.push(", ");
                }
                self.emit_expr(v, 0, false, indent);
            }
        }
        self.newline();
    }

    fn try_local_function(&mut self, vars: &[VarId], values: &[Expr], indent: usize) -> Option<()> {
        if vars.len() != 1 || values.len() != 1 {
            return None;
        }
        let fid = match &values[0] {
            Expr::Closure(fid) => *fid,
            _ => return None,
        };
        if self.module.var(vars[0]).ty.is_some() {
            return None;
        }
        let chosen = self.names[vars[0] as usize].clone();
        if !self.local_function_safe(vars[0], fid, &chosen) {
            return None;
        }
        self.write_indent(indent);
        self.push("local function ");
        self.push(&chosen);
        self.emit_function_signature(fid, false, indent);
        self.newline();
        self.emit_function_body(fid, indent);
        self.write_indent(indent);
        self.push("end");
        self.newline();
        Some(())
    }

    fn local_function_safe(&self, var: VarId, fid: FuncId, chosen: &str) -> bool {
        let f = self.module.function(fid);
        if let Some(name) = &f.name {
            if name.contains('.') || name.contains(':') {
                return false;
            }
        }
        let mut refs = Vec::new();
        let mut globals = HashSet::new();
        collect_function_refs(self.module, fid, &mut refs, &mut globals, false);
        for r in refs {
            if r != var && self.names[r as usize] == chosen {
                return false;
            }
        }
        !globals.contains(chosen)
    }

    fn emit_assign(&mut self, targets: &[Place], values: &[Expr], indent: usize) {
        if targets.len() == 1 && values.len() == 1 {
            if let Some(()) = self.try_function_decl(&targets[0], &values[0], indent) {
                return;
            }
        }
        self.write_indent(indent);
        for (i, t) in targets.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.emit_place(t, indent);
        }
        self.push(" = ");
        for (i, v) in values.iter().enumerate() {
            if i > 0 {
                self.push(", ");
            }
            self.emit_expr(v, 0, false, indent);
        }
        self.newline();
    }

    fn try_function_decl(&mut self, target: &Place, value: &Expr, indent: usize) -> Option<()> {
        let fid = match value {
            Expr::Closure(fid) => *fid,
            _ => return None,
        };
        let f = self.module.function(fid);
        let path = place_path(target, &self.names, self.prints_env_as_global_field())?;
        if matches!(target, Place::Var(_)) {
            return None;
        }
        self.write_indent(indent);
        self.push("function ");
        if f.origin == FunctionOrigin::Method {
            if let Some((base, method)) = path.rsplit_once('.') {
                if f.params.len() >= 1 {
                    self.push(base);
                    self.push(":");
                    self.push(method);
                    self.emit_function_signature(fid, true, indent);
                    self.newline();
                    self.emit_function_body(fid, indent);
                    self.write_indent(indent);
                    self.push("end");
                    self.newline();
                    return Some(());
                }
            }
        }
        self.push(&path);
        self.emit_function_signature(fid, false, indent);
        self.newline();
        self.emit_function_body(fid, indent);
        self.write_indent(indent);
        self.push("end");
        self.newline();
        Some(())
    }

    fn emit_function_signature(&mut self, fid: FuncId, skip_self: bool, _indent: usize) {
        let f = self.module.function(fid);
        self.push("(");
        let start = if skip_self { 1 } else { 0 };
        let mut first = true;
        for p in f.params.iter().skip(start) {
            if !first {
                self.push(", ");
            }
            first = false;
            self.push_name(*p);
            if self.emit_types {
                if let Some(ty) = &self.module.var(*p).ty {
                    self.push(": ");
                    self.push(ty);
                }
            }
        }
        if f.vararg {
            if !first {
                self.push(", ");
            }
            self.push("...");
            if self.emit_types {
                if let Some(ty) = &f.vararg_ty {
                    self.push(": ");
                    self.push(ty);
                }
            }
        }
        self.push(")");
        if self.emit_types {
            if let Some(rt) = &f.return_type {
                self.push(": ");
                self.push(rt);
            }
        }
    }

    fn emit_function_body(&mut self, fid: FuncId, indent: usize) {
        let body = self.module.function(fid).body.clone();
        let prev_vararg = self.current_vararg;
        self.current_vararg = self.module.function(fid).vararg;
        self.emit_block(&body, indent + 1, false);
        self.current_vararg = prev_vararg;
    }

    fn emit_closure(&mut self, fid: FuncId, indent: usize) {
        self.push("function");
        self.emit_function_signature(fid, false, indent);
        self.newline();
        self.emit_function_body(fid, indent);
        self.write_indent(indent);
        self.push("end");
    }

    /// A Luau global named `_ENV` is an ordinary global. In Lua output a bare
    /// `_ENV` is the environment upvalue itself, so the field of the
    /// environment is indexed instead; a Lua source keeps the load-bearing
    /// spelling. Using the upvalue rather than `_G` survives a chunk that
    /// reassigns the `_G` field.
    fn prints_env_as_global_field(&self) -> bool {
        self.module.language == Language::Luau && self.dialect == Language::Lua
    }

    fn push_global_name(&mut self, name: &str) {
        if name == "_ENV" && self.prints_env_as_global_field() {
            self.push("_ENV._ENV");
        } else {
            self.push(name);
        }
    }

    fn emit_place(&mut self, place: &Place, indent: usize) {
        match place {
            Place::Var(v) => self.push_name(*v),
            Place::Global(g) => self.push_global_name(g),
            Place::Index { obj, key } => self.emit_index(obj, key, indent),
        }
    }

    fn emit_index(&mut self, obj: &Expr, key: &Expr, indent: usize) {
        self.emit_prefix(obj, indent);
        if let Some(name) = field_name(key) {
            self.push(".");
            self.push(&name);
        } else {
            self.push("[");
            self.emit_expr(key, 0, false, indent);
            self.push("]");
        }
    }

    fn emit_prefix(&mut self, e: &Expr, indent: usize) {
        match e {
            Expr::Var(_) | Expr::Global(_) | Expr::Index(_, _) | Expr::Call { .. } | Expr::MethodCall { .. } => {
                self.emit_expr(e, 100, false, indent)
            }
            Expr::Truncate(_) => self.emit_expr(e, 100, false, indent),
            _ => {
                self.push("(");
                self.emit_expr(e, 0, false, indent);
                self.push(")");
            }
        }
    }

    fn emit_expr(&mut self, e: &Expr, parent_prec: u8, right: bool, indent: usize) {
        match e {
            Expr::Const(lit) => self.emit_literal(lit),
            Expr::Var(v) => self.push_name(*v),
            Expr::Global(g) => self.push_global_name(g),
            Expr::Index(obj, key) => self.emit_index(obj, key, indent),
            Expr::Call { func, args } => {
                self.emit_prefix(func, indent);
                self.push("(");
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.emit_expr(a, 0, false, indent);
                }
                self.push(")");
            }
            Expr::MethodCall { obj, method, args } => {
                self.emit_prefix(obj, indent);
                self.push(":");
                self.push(&String::from_utf8_lossy(method));
                self.push("(");
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        self.push(", ");
                    }
                    self.emit_expr(a, 0, false, indent);
                }
                self.push(")");
            }
            Expr::Closure(fid) => self.emit_closure(*fid, indent),
            Expr::Table(entries) => self.emit_table(entries, indent),
            Expr::Binary { op, lhs, rhs } => {
                let prec = op.precedence();
                let need_parens = prec < parent_prec;
                if need_parens {
                    self.push("(");
                }
                let lp = if op.is_right_assoc() { prec + 1 } else { prec };
                let rp = if op.is_right_assoc() { prec } else { prec + 1 };
                // Unary minus binds tighter than every binary operator except
                // `^`, so a left operand that prints with a leading '-' needs
                // parentheses for a power: `-4.7 ^ 2` reparses as
                // `-(4.7 ^ 2)`, but the operand is the negative number.
                let lhs_parens = lp > 11 && self.starts_with_negative_literal(lhs);
                if lhs_parens {
                    self.push("(");
                }
                self.emit_expr(lhs, lp, false, indent);
                if lhs_parens {
                    self.push(")");
                }
                if *op == BinOp::Concat {
                    self.push(" .. ");
                } else {
                    self.push(" ");
                    self.push(op.as_str());
                    self.push(" ");
                }
                self.emit_expr(rhs, rp, true, indent);
                if need_parens {
                    self.push(")");
                }
            }
            Expr::FastPow { base, kind } => {
                // `^` binds tighter than anything on the left and is
                // right-associative, so the base is printed at one level
                // tighter than the operator.
                let prec = BinOp::Pow.precedence();
                let need_parens = prec < parent_prec;
                if need_parens {
                    self.push("(");
                }
                // The base is printed at one level tighter than `^`, and a
                // negative literal must not be left bare: `-4.7 ^ 2` reparses
                // as `-(4.7 ^ 2)`.
                let base_parens = self.starts_with_negative_literal(base);
                if base_parens {
                    self.push("(");
                }
                self.emit_expr(base, prec + 1, false, indent);
                if base_parens {
                    self.push(")");
                }
                self.push(" ^ ");
                self.push(kind.exponent());
                if need_parens {
                    self.push(")");
                }
            }
            Expr::Unary { op, operand } => {
                let need = 11 < parent_prec;
                if need {
                    self.push("(");
                }
                match op {
                    UnOp::Not => {
                        self.push("not ");
                        self.emit_expr(operand, 11, false, indent);
                    }
                    UnOp::Neg | UnOp::BNot => {
                        // A negative numeric literal already prints its own
                        // leading '-', so negating it without parentheses
                        // would produce a comment and swallow the line.
                        let nested = matches!(&**operand, Expr::Unary { .. });
                        let negative_literal = self.starts_with_negative_literal(operand);
                        if nested || negative_literal {
                            // Print the operator before the parenthesis. The
                            // other order would put the two '-' (or '~')
                            // characters next to each other and start a
                            // comment.
                            self.push(op.as_str());
                            self.push("(");
                            // The parentheses already isolate the operand, so
                            // it is printed at the lowest precedence. Passing
                            // a high precedence would add another pair and
                            // break the printer fixed point.
                            self.emit_expr(operand, 0, false, indent);
                            self.push(")");
                        } else {
                            self.push(op.as_str());
                            self.emit_expr(operand, 11, false, indent);
                        }
                    }
                    UnOp::Len => {
                        self.push("#");
                        self.emit_expr(operand, 11, false, indent);
                    }
                }
                if need {
                    self.push(")");
                }
            }
            Expr::Truncate(inner) => {
                self.push("(");
                self.emit_expr(inner, 0, false, indent);
                self.push(")");
            }
            Expr::Vararg => self.push("..."),
            Expr::IfExpr { cond, then_body, else_body } => {
                if self.dialect == Language::Luau {
                    // An if-expression has the lowest possible precedence. It
                    // must be parenthesised whenever it is printed as an
                    // operand, otherwise `if a then 1 else 2 + 10` would bind
                    // the `+` to the else branch.
                    let need_parens = parent_prec > 0;
                    if need_parens {
                        self.push("(");
                    }
                    self.push("if ");
                    self.emit_expr(cond, 0, false, indent);
                    self.push(" then ");
                    self.emit_expr(then_body, 0, false, indent);
                    self.push(" else ");
                    self.emit_expr(else_body, 0, false, indent);
                    if need_parens {
                        self.push(")");
                    }
                } else {
                    // Plain Lua has no if-expression, so it is reproduced as an
                    // immediately invoked closure. The body must use the same
                    // layout as a real closure: an inline body would parse back
                    // as a closure and print differently on the next pass,
                    // breaking the printer fixed point.
                    let uses_vararg = self.current_vararg
                        && (expr_uses_vararg(cond)
                            || expr_uses_vararg(then_body)
                            || expr_uses_vararg(else_body));
                    self.push("(function(");
                    if uses_vararg {
                        self.push("...");
                    }
                    self.push(")");
                    self.newline();

                    self.write_indent(indent + 1);
                    self.push("if ");
                    self.emit_expr(cond, 0, false, indent + 1);
                    self.push(" then");
                    self.newline();

                    self.write_indent(indent + 2);
                    self.push("return ");
                    self.emit_expr(then_body, 0, false, indent + 2);
                    self.newline();

                    self.write_indent(indent + 1);
                    self.push("else");
                    self.newline();

                    self.write_indent(indent + 2);
                    self.push("return ");
                    self.emit_expr(else_body, 0, false, indent + 2);
                    self.newline();

                    self.write_indent(indent + 1);
                    self.push("end");
                    self.newline();

                    self.write_indent(indent);
                    self.push("end)(");
                    if uses_vararg {
                        self.push("...");
                    }
                    self.push(")");
                }
            }
            Expr::Interp(parts) => self.emit_interp(parts, indent),
            Expr::TypeAssert(inner, ty) => {
                if self.emit_types {
                    self.push("(");
                    self.emit_expr(inner, 0, false, indent);
                    self.push(") :: ");
                    self.push(ty);
                } else {
                    self.emit_expr(inner, parent_prec, right, indent);
                }
            }
        }
    }

    fn emit_interp(&mut self, parts: &[InterpPartIr], indent: usize) {
        if parts.len() == 1 {
            if let InterpPartIr::Str(s) = &parts[0] {
                self.emit_string(s);
                return;
            }
        }
        if self.dialect == Language::Luau {
            self.push("`");
            for p in parts {
                match p {
                    InterpPartIr::Str(s) => {
                        let escaped = escape_interp(s);
                        self.push(&escaped);
                    }
                    InterpPartIr::Expr(e) => {
                        self.push("{");
                        self.emit_expr(e, 0, false, indent);
                        self.push("}");
                    }
                }
            }
            self.push("`");
        } else {
            // The expansion is a concatenation, which has a higher precedence
            // than `#`, `not` and every binary operator that could sit
            // outside the interpolated string. Always parenthesise it so a
            // unary operator cannot steal the first string part.
            self.push("(");
            let mut first = true;
            for p in parts {
                match p {
                    InterpPartIr::Str(s) if s.is_empty() => {}
                    InterpPartIr::Str(s) => {
                        if !first {
                            self.push(" .. ");
                        }
                        self.emit_string(s);
                        first = false;
                    }
                    InterpPartIr::Expr(e) => {
                        if !first {
                            self.push(" .. ");
                        }
                        self.push("tostring(");
                        self.emit_expr(e, 0, false, indent);
                        self.push(")");
                        first = false;
                    }
                }
            }
            if first {
                self.push("\"\"");
            }
            self.push(")");
        }
    }

    fn emit_table(&mut self, entries: &[TableEntry], indent: usize) {
        if entries.is_empty() {
            self.push("{}");
            return;
        }
        let multiline = entries.len() > 3
            || entries
                .iter()
                .any(|entry| table_entry_is_multiline(entry, self.dialect));
        if !multiline {
            self.push("{ ");
            for (i, entry) in entries.iter().enumerate() {
                if i > 0 {
                    self.push(", ");
                }
                self.emit_table_field(entry, indent + 1);
            }
            self.push(" }");
            return;
        }
        self.push("{");
        self.newline();
        for entry in entries {
            self.write_indent(indent + 1);
            self.emit_table_field(entry, indent + 1);
            self.push(",");
            self.newline();
        }
        self.write_indent(indent);
        self.push("}");
    }

    fn emit_table_field(&mut self, entry: &TableEntry, indent: usize) {
        match entry {
            TableEntry::Value(v) => self.emit_expr(v, 0, false, indent),
            TableEntry::Named { name, value } => {
                if let Some(n) = bytes_to_field(name) {
                    self.push(&n);
                    self.push(" = ");
                } else {
                    self.push("[");
                    self.emit_string(name);
                    self.push("] = ");
                }
                self.emit_expr(value, 0, false, indent);
            }
            TableEntry::Indexed { key, value } => {
                if let Some(name) = field_name(key) {
                    self.push(&name);
                    self.push(" = ");
                } else {
                    self.push("[");
                    self.emit_expr(key, 0, false, indent);
                    self.push("] = ");
                }
                self.emit_expr(value, 0, false, indent);
            }
        }
    }

    /// True when the expression prints with a leading '-': a negative
    /// numeric literal, or a type assertion that forwards to one because types
    /// are not emitted. A unary operator directly in front of such an operand
    /// would otherwise form a comment.
    fn starts_with_negative_literal(&self, e: &Expr) -> bool {
        match e {
            Expr::Const(Literal::Int(v)) => *v < 0,
            Expr::Const(Literal::Num(n)) => n.is_sign_negative(),
            Expr::TypeAssert(inner, _) if !self.emit_types => {
                self.starts_with_negative_literal(inner)
            }
            _ => false,
        }
    }

    fn emit_literal(&mut self, lit: &Literal) {
        match lit {
            Literal::Nil => self.push("nil"),
            Literal::Bool(true) => self.push("true"),
            Literal::Bool(false) => self.push("false"),
            Literal::Int(i) => {
                // Decimal MIN does not parse as an integer: Lua reads
                // `9223372036854775808` as a float and the unary minus then
                // keeps it a float. The 64-bit hex form wraps to MIN in Lua
                // 5.3+ and preserves `math.type`.
                if *i == i64::MIN {
                    self.push("0x8000000000000000");
                } else {
                    self.push(&i.to_string());
                }
            }
            Literal::Num(n) => {
                // NaN has no literal spelling. The folding passes refuse to
                // turn a computed NaN into a literal, so this arm is only a
                // defensive last resort.
                if n.is_nan() {
                    self.push("(0/0)");
                } else if n.is_infinite() {
                    // A decimal constant with an overflowing exponent reads as
                    // infinity in Lua, and it re-parses as a numeric literal.
                    // Writing the division instead would re-parse as a binary
                    // expression whose second print drops the parentheses, so
                    // the printer never reached a fixed point.
                    if *n > 0.0 {
                        self.push("1e9999");
                    } else {
                        self.push("-1e9999");
                    }
                } else if self.dialect == Language::Luau {
                    // Luau has one number type, so `5.0` and `5` are the same
                    // value. Rust's shortest round-trip spelling already
                    // re-parses to the identical double; dropping the trailing
                    // `.0` gives the spelling Luau source and `tostring` use.
                    let mut s = format!("{n:?}");
                    if let Some(stem) = s.strip_suffix(".0") {
                        s.truncate(stem.len());
                    }
                    self.push(&s);
                } else {
                    let s = format!("{n:?}");
                    if s.contains('.') || s.contains('e') || s.contains('E') {
                        self.push(&s);
                    } else {
                        self.push(&s);
                        self.push(".0");
                    }
                }
            }
            Literal::Str(s) => self.emit_string(s),
        }
    }

    fn emit_string(&mut self, s: &[u8]) {
        let quoted = quoted_string(s);
        if let Some(long) = long_bracket_string(s) {
            if long.len() < quoted.len() {
                self.push(&long);
                return;
            }
        }
        self.push(&quoted);
    }
}

/// Whether the first emitted token of an expression is `(`.
///
/// Only prefix positions matter here: a name or a chain built on one starts
/// with that name, a parenthesised call or a truncated call starts with `(`,
/// and every other expression is wrapped in parentheses by `emit_prefix`.
fn expr_starts_with_paren(e: &Expr, emit_types: bool) -> bool {
    match e {
        Expr::Var(_) | Expr::Global(_) => false,
        Expr::Index(obj, _) => expr_starts_with_paren(obj, emit_types),
        Expr::Call { func, .. } => expr_starts_with_paren(func, emit_types),
        Expr::MethodCall { obj, .. } => expr_starts_with_paren(obj, emit_types),
        Expr::Truncate(_) => true,
        Expr::TypeAssert(inner, _) => emit_types || expr_starts_with_paren(inner, emit_types),
        _ => true,
    }
}

fn place_starts_with_paren(p: &Place, emit_types: bool) -> bool {
    match p {
        Place::Var(_) | Place::Global(_) => false,
        Place::Index { obj, .. } => expr_starts_with_paren(obj, emit_types),
    }
}

fn is_definition(st: &Statement) -> bool {
    match &st.kind {
        StmtKind::Local { values, .. } => values.iter().any(|v| matches!(v, Expr::Closure(_))),
        StmtKind::Assign { values, targets, .. } => {
            values.iter().any(|v| matches!(v, Expr::Closure(_)))
                && targets.iter().any(|t| matches!(t, Place::Global(_) | Place::Index { .. }))
        }
        _ => false,
    }
}

fn collect_function_refs(
    module: &Module,
    fid: FuncId,
    vars: &mut Vec<VarId>,
    globals: &mut HashSet<String>,
    include_self: bool,
) {
    let f = module.function(fid);
    collect_block_refs(module, &f.body, vars, globals, include_self);
}

fn collect_block_refs(
    module: &Module,
    b: &Block,
    vars: &mut Vec<VarId>,
    globals: &mut HashSet<String>,
    include_self: bool,
) {
    for st in &b.stmts {
        match &st.kind {
            StmtKind::Local { values, .. } => {
                for e in values {
                    collect_expr_refs(module, e, vars, globals, include_self);
                }
            }
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    if let Place::Index { obj, key } = t {
                        collect_expr_refs(module, obj, vars, globals, include_self);
                        collect_expr_refs(module, key, vars, globals, include_self);
                    }
                }
                for e in values {
                    collect_expr_refs(module, e, vars, globals, include_self);
                }
            }
            StmtKind::Expr(e) => collect_expr_refs(module, e, vars, globals, include_self),
            StmtKind::Do(b) => collect_block_refs(module, b, vars, globals, include_self),
            StmtKind::If { branches, else_block } => {
                for (c, b) in branches {
                    collect_expr_refs(module, c, vars, globals, include_self);
                    collect_block_refs(module, b, vars, globals, include_self);
                }
                if let Some(b) = else_block {
                    collect_block_refs(module, b, vars, globals, include_self);
                }
            }
            StmtKind::While { cond, body } => {
                collect_expr_refs(module, cond, vars, globals, include_self);
                collect_block_refs(module, body, vars, globals, include_self);
            }
            StmtKind::Repeat { body, cond } => {
                collect_block_refs(module, body, vars, globals, include_self);
                collect_expr_refs(module, cond, vars, globals, include_self);
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                collect_expr_refs(module, start, vars, globals, include_self);
                collect_expr_refs(module, limit, vars, globals, include_self);
                if let Some(s) = step {
                    collect_expr_refs(module, s, vars, globals, include_self);
                }
                collect_block_refs(module, body, vars, globals, include_self);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                for e in exprs {
                    collect_expr_refs(module, e, vars, globals, include_self);
                }
                collect_block_refs(module, body, vars, globals, include_self);
            }
            StmtKind::Return { values } => {
                for e in values {
                    collect_expr_refs(module, e, vars, globals, include_self);
                }
            }
            _ => {}
        }
    }
}

fn collect_expr_refs(
    module: &Module,
    e: &Expr,
    vars: &mut Vec<VarId>,
    globals: &mut HashSet<String>,
    include_self: bool,
) {
    match e {
        Expr::Var(v) => vars.push(*v),
        Expr::Global(g) => {
            globals.insert(g.clone());
        }
        Expr::Index(a, b) => {
            collect_expr_refs(module, a, vars, globals, include_self);
            collect_expr_refs(module, b, vars, globals, include_self);
        }
        Expr::Call { func, args } => {
            collect_expr_refs(module, func, vars, globals, include_self);
            for a in args {
                collect_expr_refs(module, a, vars, globals, include_self);
            }
        }
        Expr::MethodCall { obj, args, .. } => {
            collect_expr_refs(module, obj, vars, globals, include_self);
            for a in args {
                collect_expr_refs(module, a, vars, globals, include_self);
            }
        }
        Expr::Closure(fid) => {
            if include_self {
                collect_function_refs(module, *fid, vars, globals, true);
            } else {
                collect_function_refs(module, *fid, vars, globals, true);
            }
        }
        Expr::Table(entries) => {
            for entry in entries {
                match entry {
                    TableEntry::Value(v) => collect_expr_refs(module, v, vars, globals, include_self),
                    TableEntry::Named { value, .. } => collect_expr_refs(module, value, vars, globals, include_self),
                    TableEntry::Indexed { key, value } => {
                        collect_expr_refs(module, key, vars, globals, include_self);
                        collect_expr_refs(module, value, vars, globals, include_self);
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            collect_expr_refs(module, lhs, vars, globals, include_self);
            collect_expr_refs(module, rhs, vars, globals, include_self);
        }
        Expr::Unary { operand, .. } => collect_expr_refs(module, operand, vars, globals, include_self),
        Expr::Truncate(inner) => collect_expr_refs(module, inner, vars, globals, include_self),
        Expr::IfExpr { cond, then_body, else_body } => {
            collect_expr_refs(module, cond, vars, globals, include_self);
            collect_expr_refs(module, then_body, vars, globals, include_self);
            collect_expr_refs(module, else_body, vars, globals, include_self);
        }
        Expr::Interp(parts) => {
            for p in parts {
                if let InterpPartIr::Expr(e) = p {
                    collect_expr_refs(module, e, vars, globals, include_self);
                }
            }
        }
        Expr::TypeAssert(inner, _) => collect_expr_refs(module, inner, vars, globals, include_self),
        _ => {}
    }
}

fn place_path(p: &Place, names: &[String], env_is_global: bool) -> Option<String> {
    match p {
        Place::Var(v) => Some(names[*v as usize].clone()),
        Place::Global(g) if env_is_global && g == "_ENV" => Some("_ENV._ENV".to_string()),
        Place::Global(g) if valid_ident(g.as_bytes()) => Some(g.clone()),
        Place::Index { obj, key } => {
            let base = expr_path(obj, names, env_is_global)?;
            let name = field_name(key)?;
            Some(format!("{base}.{name}"))
        }
        _ => None,
    }
}

fn expr_path(e: &Expr, names: &[String], env_is_global: bool) -> Option<String> {
    match e {
        Expr::Var(v) => Some(names[*v as usize].clone()),
        Expr::Global(g) if env_is_global && g == "_ENV" => Some("_ENV._ENV".to_string()),
        Expr::Global(g) if valid_ident(g.as_bytes()) => Some(g.clone()),
        Expr::Index(obj, key) => {
            let base = expr_path(obj, names, env_is_global)?;
            let name = field_name(key)?;
            Some(format!("{base}.{name}"))
        }
        _ => None,
    }
}

fn expr_uses_vararg(e: &Expr) -> bool {
    match e {
        Expr::Vararg => true,
        Expr::Index(a, b) => expr_uses_vararg(a) || expr_uses_vararg(b),
        Expr::Call { func, args } => expr_uses_vararg(func) || args.iter().any(expr_uses_vararg),
        Expr::MethodCall { obj, args, .. } => expr_uses_vararg(obj) || args.iter().any(expr_uses_vararg),
        Expr::Table(entries) => entries.iter().any(|entry| match entry {
            TableEntry::Value(v) => expr_uses_vararg(v),
            TableEntry::Named { value, .. } => expr_uses_vararg(value),
            TableEntry::Indexed { key, value } => expr_uses_vararg(key) || expr_uses_vararg(value),
        }),
        Expr::Binary { lhs, rhs, .. } => expr_uses_vararg(lhs) || expr_uses_vararg(rhs),
        Expr::Unary { operand, .. } => expr_uses_vararg(operand),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => expr_uses_vararg(inner),
        Expr::IfExpr { cond, then_body, else_body } => {
            expr_uses_vararg(cond) || expr_uses_vararg(then_body) || expr_uses_vararg(else_body)
        }
        Expr::Interp(parts) => parts.iter().any(|p| matches!(p, InterpPartIr::Expr(e) if expr_uses_vararg(e))),
        Expr::Closure(_) => false,
        _ => false,
    }
}

fn field_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Const(Literal::Str(b)) => bytes_to_field(b),
        _ => None,
    }
}

fn bytes_to_field(b: &[u8]) -> Option<String> {
    if !valid_ident(b) {
        return None;
    }
    let s = std::str::from_utf8(b).ok()?;
    if is_keyword(s) {
        return None;
    }
    Some(s.to_string())
}

fn valid_ident(b: &[u8]) -> bool {
    if b.is_empty() {
        return false;
    }
    let first = b[0];
    if !(first == b'_' || first.is_ascii_alphabetic()) {
        return false;
    }
    b.iter().all(|c| *c == b'_' || c.is_ascii_alphanumeric())
}

fn is_keyword(s: &str) -> bool {
    matches!(
        s,
        "and"
            | "break"
            | "do"
            | "else"
            | "elseif"
            | "end"
            | "false"
            | "for"
            | "function"
            | "goto"
            | "if"
            | "in"
            | "local"
            | "nil"
            | "not"
            | "or"
            | "repeat"
            | "return"
            | "then"
            | "true"
            | "until"
            | "while"
            | "continue"
    )
}

fn table_entry_is_multiline(e: &TableEntry, dialect: Language) -> bool {
    match e {
        TableEntry::Value(v) | TableEntry::Named { value: v, .. } => expr_is_multiline(v, dialect),
        TableEntry::Indexed { key, value } => {
            expr_is_multiline(key, dialect) || expr_is_multiline(value, dialect)
        }
    }
}

fn expr_is_multiline(e: &Expr, dialect: Language) -> bool {
    match e {
        Expr::Closure(_) => true,
        Expr::Table(entries) => {
            entries.len() > 3
                || entries
                    .iter()
                    .any(|entry| table_entry_is_multiline(entry, dialect))
        }
        Expr::Interp(parts) => parts
            .iter()
            .any(|p| matches!(p, InterpPartIr::Expr(e) if expr_is_multiline(e, dialect))),
        Expr::IfExpr { cond, then_body, else_body } => {
            // A Luau if-expression is printed inline. Plain Lua has no
            // if-expression, so it is synthesised as a multi-line closure and
            // must make the enclosing table multi-line as well.
            dialect == Language::Lua
                || expr_is_multiline(cond, dialect)
                || expr_is_multiline(then_body, dialect)
                || expr_is_multiline(else_body, dialect)
        }
        Expr::Call { func, args } => {
            expr_is_multiline(func, dialect) || args.iter().any(|a| expr_is_multiline(a, dialect))
        }
        Expr::MethodCall { obj, args, .. } => {
            expr_is_multiline(obj, dialect) || args.iter().any(|a| expr_is_multiline(a, dialect))
        }
        Expr::Binary { lhs, rhs, .. } => {
            expr_is_multiline(lhs, dialect) || expr_is_multiline(rhs, dialect)
        }
        Expr::Unary { operand, .. } => expr_is_multiline(operand, dialect),
        Expr::Index(a, b) => expr_is_multiline(a, dialect) || expr_is_multiline(b, dialect),
        Expr::Truncate(inner) | Expr::TypeAssert(inner, _) => expr_is_multiline(inner, dialect),
        _ => false,
    }
}

fn loop_has_direct_continue(b: &Block) -> bool {
    fn block(b: &Block) -> bool {
        b.stmts.iter().any(stmt)
    }
    fn stmt(s: &Statement) -> bool {
        match &s.kind {
            StmtKind::Continue => true,
            StmtKind::Do(b) => block(b),
            StmtKind::If { branches, else_block } => {
                branches.iter().any(|(_, b)| block(b)) || else_block.as_ref().is_some_and(block)
            }
            // Continues inside nested loops belong to those loops.
            StmtKind::While { .. } | StmtKind::Repeat { .. } | StmtKind::NumericFor { .. } | StmtKind::GenericFor { .. } => false,
            _ => false,
        }
    }
    block(b)
}

fn pick_label_prefix(module: &Module) -> String {
    let mut used = HashSet::new();
    fn scan_block(b: &Block, used: &mut HashSet<String>) {
        for s in &b.stmts {
            match &s.kind {
                StmtKind::Goto(n) | StmtKind::Label(n) => {
                    used.insert(n.clone());
                }
                StmtKind::Do(b) => scan_block(b, used),
                StmtKind::If { branches, else_block } => {
                    for (_, b) in branches {
                        scan_block(b, used);
                    }
                    if let Some(b) = else_block {
                        scan_block(b, used);
                    }
                }
                StmtKind::While { body, .. }
                | StmtKind::Repeat { body, .. }
                | StmtKind::NumericFor { body, .. }
                | StmtKind::GenericFor { body, .. } => scan_block(body, used),
                _ => {}
            }
        }
    }
    for f in &module.functions {
        scan_block(&f.body, &mut used);
    }
    let mut prefix = "__baka_".to_string();
    let mut i = 0;
    while used.iter().any(|u| u.starts_with(&prefix)) {
        i += 1;
        prefix = format!("__baka{i}_");
    }
    prefix
}

fn escape_interp(s: &[u8]) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'`' => out.push_str("\\`"),
            b'{' => out.push_str("\\{"),
            b'}' => out.push_str("\\}"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\{b:03}")),
        }
    }
    out
}

/// The quoted spelling of a byte string.
///
/// A decimal escape always carries three digits, so a following digit cannot be
/// swallowed. Non-ASCII text is kept as UTF-8 when the remainder of the string
/// is valid text; otherwise every byte is escaped, which keeps the output
/// byte-exact for encoded payloads.
fn quoted_string(s: &[u8]) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut i = 0;
    while i < s.len() {
        let b = s[i];
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            7 => out.push_str("\\a"),
            8 => out.push_str("\\b"),
            11 => out.push_str("\\v"),
            12 => out.push_str("\\f"),
            0x20..=0x7e => out.push(b as char),
            _ => {
                if b >= 0x80 {
                    let rest = &s[i..];
                    if let Ok(text) = std::str::from_utf8(rest) {
                        if let Some(ch) = text.chars().next() {
                            if !ch.is_control() {
                                let mut buf = [0u8; 4];
                                out.push_str(ch.encode_utf8(&mut buf));
                                i += ch.len_utf8();
                                continue;
                            }
                        }
                    }
                }
                out.push_str(&format!("\\{b:03}"));
            }
        }
        i += 1;
    }
    out.push('"');
    out
}

/// A long-bracket spelling of `s`, when it reproduces the bytes exactly.
///
/// The quoted form escapes every quote, backslash, newline and control byte, so
/// an encoded payload grows by a third. A long bracket keeps those bytes as
/// they are. It is only used for text that a long string round-trips without
/// normalisation: valid UTF-8 without a carriage return or a control character
/// other than tab and newline. The closing delimiter and a trailing `]` are
/// refused, because either would form the delimiter across the boundary. A
/// leading newline is doubled, since Lua skips the first newline after the
/// opening bracket.
fn long_bracket_string(s: &[u8]) -> Option<String> {
    const MIN: usize = 64;
    if s.len() < MIN || s.last() == Some(&b']') {
        return None;
    }
    let text = std::str::from_utf8(s).ok()?;
    if s.iter().any(|&b| (b < 0x20 && b != b'\n' && b != b'\t') || b == 0x7f) {
        return None;
    }
    let mut level = 0usize;
    while level <= 8 {
        let close = format!("]{}]", "=".repeat(level));
        if !text.as_bytes().windows(close.len()).any(|w| w == close.as_bytes()) {
            let mut out = String::with_capacity(text.len() + 2 * level + 4);
            out.push('[');
            out.extend(std::iter::repeat('=').take(level));
            out.push('[');
            if s.first() == Some(&b'\n') {
                out.push('\n');
            }
            out.push_str(text);
            out.push(']');
            out.extend(std::iter::repeat('=').take(level));
            out.push(']');
            return Some(out);
        }
        level += 1;
    }
    None
}

// -- deterministic naming -------------------------------------------------

fn build_names(module: &Module, output: Language) -> Vec<String> {
    let mut reserved: HashSet<String> = HashSet::new();
    for kw in [
        "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "goto", "if", "in", "local",
        "nil", "not", "or", "repeat", "return", "then", "true", "until", "while", "continue", "export", "type",
    ] {
        reserved.insert(kw.to_string());
    }
    // A local must never take the spelling of a global or a standard library
    // name: a global reference is printed by name, so a visible local with the
    // same spelling would silently capture it.
    for g in module.globals.keys() {
        reserved.insert(g.clone());
    }
    for b in BUILTINS {
        reserved.insert((*b).to_string());
    }

    let mut namer = Namer {
        module,
        reserved,
        output,
        names: vec![String::new(); module.vars.len()],
        scopes: vec![HashSet::new()],
    };
    let module = namer.module;
    namer.block(module.main_body());
    namer.assign_rest();
    namer.names
}

/// Scope-aware deterministic naming.
///
/// A name is unique within its scope and against every enclosing scope, but two
/// sibling scopes may reuse it. That keeps the output stable under a
/// parse/lower/print round trip - a reprint sees the same lexical structure and
/// picks the same spellings - and avoids the `a1`/`a12` noise a flat allocator
/// produces for repeated local names. Globals, standard library names and
/// keywords stay reserved everywhere so a local can never capture one.
struct Namer<'a> {
    module: &'a Module,
    reserved: HashSet<String>,
    /// The dialect the module is being printed as.
    output: Language,
    names: Vec<String>,
    scopes: Vec<HashSet<String>>,
}

impl<'a> Namer<'a> {
    fn enter(&mut self) {
        self.scopes.push(HashSet::new());
    }

    fn leave(&mut self) {
        self.scopes.pop();
    }

    fn is_visible(&self, name: &str) -> bool {
        self.scopes.iter().any(|scope| scope.contains(name))
    }

    /// True when `_ENV` in the emitted text is the environment binding rather
    /// than an ordinary name. Luau has no implicit `_ENV`, so a Luau module
    /// printed as Lua must rename a variable that merely carries the spelling;
    /// otherwise an ordinary local would silently become the environment.
    fn env_name_is_load_bearing(&self) -> bool {
        !(self.module.language == Language::Luau && self.output == Language::Lua)
    }

    /// Choose a spelling for `var` in the current scope. A variable that
    /// already has a name (an unrolled body re-declared in a sibling scope)
    /// keeps it, which is exactly what makes unrolled output reparse-stable.
    fn bind(&mut self, var: VarId) {
        let existing = self.names[var as usize].clone();
        if !existing.is_empty() {
            self.scopes.last_mut().expect("scope").insert(existing);
            return;
        }
        // `_ENV` is load-bearing in Lua 5.2+ source: free names in the scope of
        // a local `_ENV` resolve through it. Preserve the spelling even when
        // another `_ENV` binding is visible, because a second `local _ENV`
        // shadows the first exactly as the input did.
        if self.env_name_is_load_bearing() && self.module.var(var).name == "_ENV" {
            self.names[var as usize] = "_ENV".to_string();
            self.scopes.last_mut().expect("scope").insert("_ENV".to_string());
            return;
        }
        let mut base = candidate_name(self.module.var(var));
        if base.is_empty() {
            base = "value".to_string();
        }
        let mut n = 1u32;
        let chosen = loop {
            let cand = if n == 1 {
                base.clone()
            } else {
                format!("{base}{n}")
            };
            if !self.reserved.contains(&cand) && !self.is_visible(&cand) {
                break cand;
            }
            n += 1;
        };
        self.names[var as usize] = chosen.clone();
        self.scopes.last_mut().expect("scope").insert(chosen);
    }

    fn declare(&mut self, vars: &[VarId]) {
        for v in vars {
            self.bind(*v);
        }
    }

    fn block(&mut self, b: &Block) {
        for st in &b.stmts {
            self.stmt(st);
        }
    }

    fn stmt(&mut self, st: &Statement) {
        match &st.kind {
            StmtKind::Local { vars, values } => {
                // The initializer runs before the new bindings exist, so a
                // closure inside it is named against the enclosing scope.
                for value in values {
                    self.expr(value);
                }
                self.declare(vars);
            }
            StmtKind::Assign { targets, values } => {
                for target in targets {
                    if let Place::Index { obj, key } = target {
                        self.expr(obj);
                        self.expr(key);
                    }
                }
                for value in values {
                    self.expr(value);
                }
            }
            StmtKind::Expr(e) => self.expr(e),
            StmtKind::Do(b) => {
                self.enter();
                self.block(b);
                self.leave();
            }
            StmtKind::If { branches, else_block } => {
                for (cond, body) in branches {
                    self.expr(cond);
                    self.enter();
                    self.block(body);
                    self.leave();
                }
                if let Some(body) = else_block {
                    self.enter();
                    self.block(body);
                    self.leave();
                }
            }
            StmtKind::While { cond, body } => {
                self.expr(cond);
                self.enter();
                self.block(body);
                self.leave();
            }
            StmtKind::Repeat { body, cond } => {
                // The `until` expression sees the body's locals in Lua.
                self.enter();
                self.block(body);
                self.expr(cond);
                self.leave();
            }
            StmtKind::NumericFor { var, start, limit, step, body } => {
                self.expr(start);
                self.expr(limit);
                if let Some(step) = step {
                    self.expr(step);
                }
                self.enter();
                self.bind(*var);
                self.block(body);
                self.leave();
            }
            StmtKind::GenericFor { vars, exprs, body } => {
                for e in exprs {
                    self.expr(e);
                }
                self.enter();
                self.declare(vars);
                self.block(body);
                self.leave();
            }
            StmtKind::Return { values } => {
                for value in values {
                    self.expr(value);
                }
            }
            StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Goto(_)
            | StmtKind::Label(_)
            | StmtKind::TypeAlias { .. } => {}
        }
    }

    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Const(_) | Expr::Var(_) | Expr::Global(_) | Expr::Vararg => {}
            Expr::Index(obj, key) => {
                self.expr(obj);
                self.expr(key);
            }
            Expr::Call { func, args } => {
                self.expr(func);
                for a in args {
                    self.expr(a);
                }
            }
            Expr::MethodCall { obj, args, .. } => {
                self.expr(obj);
                for a in args {
                    self.expr(a);
                }
            }
            Expr::Closure(fid) => self.closure(*fid),
            Expr::Table(entries) => {
                for entry in entries {
                    match entry {
                        TableEntry::Value(v) => self.expr(v),
                        TableEntry::Named { value, .. } => self.expr(value),
                        TableEntry::Indexed { key, value } => {
                            self.expr(key);
                            self.expr(value);
                        }
                    }
                }
            }
            Expr::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            Expr::FastPow { base, .. } => self.expr(base),
            Expr::Unary { operand, .. } => self.expr(operand),
            Expr::Truncate(inner) => self.expr(inner),
            Expr::IfExpr { cond, then_body, else_body } => {
                self.expr(cond);
                self.expr(then_body);
                self.expr(else_body);
            }
            Expr::Interp(parts) => {
                for part in parts {
                    if let InterpPartIr::Expr(inner) = part {
                        self.expr(inner);
                    }
                }
            }
            Expr::TypeAssert(inner, _) => self.expr(inner),
        }
    }

    fn closure(&mut self, fid: FuncId) {
        let module = self.module;
        let f = module.function(fid);
        self.enter();
        self.declare(&f.params);
        self.block(&f.body);
        self.leave();
    }

    /// Give every variable that was never declared in the emitted code a unique
    /// fallback spelling. Such a variable is unreachable, but an external writer
    /// examining the module must never see an empty name.
    fn assign_rest(&mut self) {
        let mut used: HashSet<String> = self
            .names
            .iter()
            .filter(|name| !name.is_empty())
            .cloned()
            .collect();
        for var in &self.module.vars {
            if !self.names[var.id as usize].is_empty() {
                continue;
            }
            // The synthetic `_ENV` cell has no declaration statement, so this
            // fallback is the only place that names it. It must keep the exact
            // spelling: in Lua 5.2+ source `_ENV` is the implicit upvalue every
            // free name resolves through, and a renamed cell would turn into an
            // ordinary global.
            if self.env_name_is_load_bearing() && var.name == "_ENV" {
                self.names[var.id as usize] = "_ENV".to_string();
                used.insert("_ENV".to_string());
                continue;
            }
            let mut base = candidate_name(var);
            if base.is_empty() {
                base = "value".to_string();
            }
            let mut n = 1u32;
            let chosen = loop {
                let cand = if n == 1 {
                    base.clone()
                } else {
                    format!("{base}{n}")
                };
                if !self.reserved.contains(&cand) && !used.contains(&cand) {
                    break cand;
                }
                n += 1;
            };
            used.insert(chosen.clone());
            self.names[var.id as usize] = chosen;
        }
    }
}

fn candidate_name(var: &Var) -> String {
    if let Some(hint) = &var.hint {
        let cleaned = sanitize_identifier(hint);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    if var.synthetic {
        let stripped = var.name.trim_start_matches("__");
        let trailing = stripped.trim_end_matches(|c: char| c.is_ascii_digit());
        let mut s = sanitize_identifier(if trailing.is_empty() { "temp" } else { trailing });
        if s.is_empty() {
            s = "temp".into();
        }
        return s;
    }
    if !is_obfuscated_name(&var.name) {
        let cleaned = sanitize_identifier(&var.name);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    if var.is_param {
        "arg".to_string()
    } else {
        "value".to_string()
    }
}

fn sanitize_identifier(name: &str) -> String {
    let mut out = String::new();
    for (i, ch) in name.chars().enumerate() {
        let ok = ch == '_' || ch.is_ascii_alphanumeric();
        if !ok {
            if i == 0 || out.ends_with('_') {
                continue;
            }
            out.push('_');
            continue;
        }
        if i == 0 && ch.is_ascii_digit() {
            out.push('_');
        }
        out.push(ch);
    }
    if out.is_empty() {
        String::new()
    } else if out.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') {
        out
    } else {
        format!("v{out}")
    }
}

/// The printer's rule for a spelling that carries no meaning.
///
/// This is the single source of truth: the optional renaming step uses it to
/// decide which locals may be offered for a readable name, so the namer and the
/// printer can never disagree about which spellings are worth replacing.
pub fn is_obfuscated_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("_0x") || lower.starts_with("0x") {
        return true;
    }
    if name.len() > 32 {
        return true;
    }
    if name.len() >= 3 && name.chars().all(|c| matches!(c, 'l' | 'I' | '1' | 'O' | '0')) {
        return true;
    }
    if name.len() >= 8 && !name.chars().any(|c| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u' | 'A' | 'E' | 'I' | 'O' | 'U')) {
        return true;
    }
    false
}

/// Names the printer reserves because they are Lua or Roblox globals. A hint
/// may never take one of these spellings, so a naming pass can reject them
/// before the printer has to resolve a collision.
pub const BUILTINS: &[&str] = &[
    "_G", "_VERSION", "_ENV", "assert", "collectgarbage", "dofile", "error", "getfenv", "getmetatable",
    "ipairs", "load", "loadfile", "loadstring", "next", "pairs", "pcall", "print", "rawequal", "rawget",
    "rawlen", "rawset", "require", "select", "setfenv", "setmetatable", "tonumber", "tostring", "type",
    "unpack", "xpcall", "coroutine", "debug", "io", "math", "os", "package", "string", "table", "utf8",
    "bit32", "task", "game", "workspace", "script", "shared", "Instance", "Vector2", "Vector3", "CFrame",
    "Color3", "UDim", "UDim2", "Enum", "wait", "spawn", "delay", "tick", "warn", "typeof", "printidentity",
    "settings", "plugin", "tostring", "buffer", "vector", "bit32",
];
