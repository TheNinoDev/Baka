use crate::mir::*;
use baka_parser::{ast, Chunk, Language, Span};
use std::collections::{BTreeMap, HashMap};

/// Does the chunk assign the implicit Lua 5.2+ `_ENV` upvalue?
///
/// Every function of a chunk shares one `_ENV` upvalue, and `_ENV = t` rebinds
/// it for the whole chunk. Lowering models that shared binding as a chunk-level
/// cell only when such a write exists: a plain read, or a `local _ENV`
/// declaration, needs no synthetic cell. Field keys that happen to be spelled
/// `_ENV` are ordinary names and never count.
fn implicit_env_assignment(block: &ast::Block) -> bool {
    // Scan statements in order. The second result reports whether an `_ENV`
    // binding is visible after the last statement of the block.
    fn in_block(block: &ast::Block, mut bound: bool) -> (bool, bool) {
        let mut found = false;
        for stmt in &block.stmts {
            match &stmt.kind {
                ast::StmtKind::Local { names, values } => {
                    found |= values.iter().any(|v| in_expr(v, bound));
                    if names.iter().any(|n| n.name == "_ENV") {
                        bound = true;
                    }
                }
                ast::StmtKind::Assign { targets, values } => {
                    for t in targets {
                        if !bound && matches!(&t.kind, ast::ExprKind::Name(n) if n == "_ENV") {
                            found = true;
                        }
                        found |= in_expr(t, bound);
                    }
                    found |= values.iter().any(|v| in_expr(v, bound));
                }
                ast::StmtKind::CompoundAssign { target, value, .. } => {
                    if !bound && matches!(&target.kind, ast::ExprKind::Name(n) if n == "_ENV") {
                        found = true;
                    }
                    found |= in_expr(target, bound) | in_expr(value, bound);
                }
                ast::StmtKind::Call(e) => found |= in_expr(e, bound),
                ast::StmtKind::Do(b) => found |= in_block(b, bound).0,
                ast::StmtKind::While { cond, body } => {
                    found |= in_expr(cond, bound);
                    found |= in_block(body, bound).0;
                }
                ast::StmtKind::Repeat { body, cond } => {
                    let (f, after) = in_block(body, bound);
                    found |= f | in_expr(cond, after);
                }
                ast::StmtKind::If { branches, else_block } => {
                    for (c, b) in branches {
                        found |= in_expr(c, bound);
                        found |= in_block(b, bound).0;
                    }
                    if let Some(b) = else_block {
                        found |= in_block(b, bound).0;
                    }
                }
                ast::StmtKind::NumericFor { name, start, limit, step, body } => {
                    found |= in_expr(start, bound) | in_expr(limit, bound);
                    if let Some(s) = step {
                        found |= in_expr(s, bound);
                    }
                    found |= in_block(body, bound || name.name == "_ENV").0;
                }
                ast::StmtKind::GenericFor { names, exprs, body } => {
                    found |= exprs.iter().any(|e| in_expr(e, bound));
                    found |= in_block(body, bound || names.iter().any(|n| n.name == "_ENV")).0;
                }
                ast::StmtKind::FunctionDecl { target, body } => {
                    // `function _ENV() end` has no field path: it assigns the
                    // implicit upvalue itself. `function _ENV.f() end` only
                    // indexes the environment table and needs no cell.
                    if !bound
                        && target.base == "_ENV"
                        && target.fields.is_empty()
                        && target.method.is_none()
                    {
                        found = true;
                    }
                    found |= in_body(body, bound);
                }
                ast::StmtKind::LocalFunction { name, body } => {
                    // `local function _ENV` binds the name in its own body too.
                    found |= in_body(body, bound || name.name == "_ENV");
                    if name.name == "_ENV" {
                        bound = true;
                    }
                }
                ast::StmtKind::Return { values } => found |= values.iter().any(|v| in_expr(v, bound)),
                ast::StmtKind::Break
                | ast::StmtKind::Continue
                | ast::StmtKind::Goto(_)
                | ast::StmtKind::Label(_)
                | ast::StmtKind::TypeAlias { .. } => {}
            }
        }
        (found, bound)
    }
    fn in_body(body: &ast::FuncBody, bound: bool) -> bool {
        let bound = bound || body.params.iter().any(|p| p.name == "_ENV");
        in_block(&body.body, bound).0
    }
    fn in_expr(expr: &ast::Expr, bound: bool) -> bool {
        use ast::ExprKind::*;
        match &expr.kind {
            Name(_) | Nil | Bool(_) | Number { .. } | Str(_) | Vararg => false,
            Index { obj, key } => in_expr(obj, bound) || in_expr(key, bound),
            Field { obj, .. } => in_expr(obj, bound),
            Call { func, args, .. } => in_expr(func, bound) || args.iter().any(|a| in_expr(a, bound)),
            Closure(f) => in_body(f, bound),
            Table { fields } => fields.iter().any(|f| match f {
                ast::TableField::Value(v) => in_expr(v, bound),
                ast::TableField::Named { value, .. } => in_expr(value, bound),
                ast::TableField::Indexed { key, value } => in_expr(key, bound) || in_expr(value, bound),
            }),
            Binary { lhs, rhs, .. } => in_expr(lhs, bound) || in_expr(rhs, bound),
            Unary { operand, .. } => in_expr(operand, bound),
            Paren(inner) => in_expr(inner, bound),
            IfExpr { cond, then_body, else_body } => {
                in_expr(cond, bound) || in_expr(then_body, bound) || in_expr(else_body, bound)
            }
            TypeAssert { expr, .. } => in_expr(expr, bound),
            Interp { parts } => parts.iter().any(|p| match p {
                ast::InterpPartAst::Expr(e) => in_expr(e, bound),
                ast::InterpPartAst::Str(_) => false,
            }),
        }
    }
    in_block(block, false).0
}

pub fn lower_chunk(chunk: &Chunk) -> Result<Module, LowerError> {
    lower_chunk_as(chunk, chunk.language)
}

/// Lower a parsed chunk under an explicit language. The union parser accepts
/// both dialects, so verification of generated Luau must force Luau semantics
/// instead of re-detecting them from comments the printer does not emit.
pub fn lower_chunk_as(chunk: &Chunk, language: baka_parser::Language) -> Result<Module, LowerError> {
    // Lua 5.2+ compiles every free name to `_ENV.name`, where `_ENV` is a
    // lexical binding. A `local _ENV` is an ordinary variable and needs no
    // special machinery; only a write to the *implicit* upvalue (`_ENV = t`
    // with no visible `_ENV` binding) requires a shared chunk-level cell, so
    // that closures created before the write observe the new table. Luau has
    // no implicit `_ENV`, so there the name is an ordinary variable.
    let env_mode = language != Language::Luau && implicit_env_assignment(&chunk.block);
    let mut l = Lowerer::new(language, chunk.span.end as usize);
    l.env_mode = env_mode;
    let body = l.lower_top(&chunk.block)?;
    l.finish_main(body, chunk.span);
    crate::luau_pow::classify(&mut l.module);
    Ok(l.module)
}

struct Lowerer {
    module: Module,
    scopes: Vec<HashMap<String, VarId>>,
    func_stack: Vec<FuncId>,
    vararg_stack: Vec<bool>,
    loop_depth: u32,
    temp_counter: u32,
    /// The language has Lua 5.2+ `_ENV` semantics: a lexical `_ENV` redirects
    /// every unqualified free name.
    lua_env: bool,
    /// Compile free names through a synthetic chunk-level `_ENV` cell.
    env_mode: bool,
}

impl Lowerer {
    fn new(language: Language, source_len: usize) -> Self {
        let module = Module {
            language,
            main: 0,
            functions: vec![Function::placeholder(0, None, Span::default())],
            vars: Vec::new(),
            globals: BTreeMap::new(),
            warnings: Vec::new(),
            source_len,
            env: None,
        };
        Self {
            module,
            scopes: Vec::new(),
            func_stack: vec![0],
            vararg_stack: vec![true],
            loop_depth: 0,
            temp_counter: 0,
            lua_env: language != Language::Luau,
            env_mode: false,
        }
    }

    fn lower_top(&mut self, block: &ast::Block) -> Result<Block, LowerError> {
        self.push_scope();
        let span = block.stmts.first().map(|s| s.span).unwrap_or_default();
        if self.env_mode {
            // The implicit `_ENV` upvalue of the main chunk. It stays in the
            // chunk's top scope so every free name below resolves through it
            // and closures capture it like any other upvalue. The runtime
            // seeds the cell with the active environment; nothing is printed
            // for the declaration because `_ENV` is implicit in Lua source.
            let env = self.add_var("_ENV", None, false, span);
            self.module.env = Some(env);
        }
        let out = self.lower_block_scoped(block)?;
        self.pop_scope();
        Ok(out)
    }

    fn finish_main(&mut self, body: Block, span: Span) {
        let f = &mut self.module.functions[0];
        f.name = Some("main".to_string());
        f.body = body;
        f.vararg = true;
        f.origin = FunctionOrigin::Main;
        f.span = span;
        self.module.main = 0;
    }

    fn current_func(&self) -> FuncId {
        *self.func_stack.last().unwrap_or(&0)
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn err(&self, span: Span, msg: impl Into<String>) -> LowerError {
        LowerError { message: msg.into(), span }
    }

    fn note_global(&mut self, name: &str) {
        *self.module.globals.entry(name.to_string()).or_insert(0) += 1;
    }

    fn add_var(&mut self, name: &str, ty: Option<String>, is_param: bool, span: Span) -> VarId {
        let id = self.module.vars.len() as VarId;
        self.module.vars.push(Var {
            id,
            name: name.to_string(),
            func: self.current_func(),
            is_param,
            synthetic: false,
            ty,
            hint: None,
            decl_span: span,
        });
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), id);
        }
        id
    }

    fn new_temp(&mut self, hint: &str, span: Span) -> VarId {
        let id = self.module.vars.len() as VarId;
        self.temp_counter += 1;
        self.module.vars.push(Var {
            id,
            name: format!("__{hint}{}", self.temp_counter),
            func: self.current_func(),
            is_param: false,
            synthetic: true,
            ty: None,
            hint: None,
            decl_span: span,
        });
        id
    }

    /// Bind a visible variable in the current function, recording the capture
    /// when the binding lives in an enclosing function.
    fn bind_var(&mut self, id: VarId) -> Expr {
        let cur = self.current_func();
        if self.module.vars[id as usize].func != cur {
            let f = &mut self.module.functions[cur as usize];
            if !f.upvalues.contains(&id) {
                f.upvalues.push(id);
            }
        }
        Expr::Var(id)
    }

    fn lookup_name(&self, name: &str) -> Option<VarId> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name).copied())
    }

    fn resolve_name(&mut self, name: &str, span: Span) -> Expr {
        if let Some(id) = self.lookup_name(name) {
            return self.bind_var(id);
        }
        if name == "_ENV" {
            // No lexical `_ENV` is visible: reading the implicit upvalue yields
            // the active environment table, which the runtime provides.
            let _ = span;
            self.note_global(name);
            return Expr::Global("_ENV".to_string());
        }
        // A visible `_ENV` binding redirects free names in the Lua dialect:
        // either an explicit `local _ENV` or the synthetic cell of a chunk that
        // assigns the implicit upvalue. Luau has no such rule; there `_ENV` is
        // an ordinary local. The global counter still records the spelling so
        // capability analysis sees a possible library use through `__index`.
        if self.lua_env {
            if let Some(env) = self.lookup_name("_ENV") {
                self.note_global(name);
                let base = self.bind_var(env);
                return Expr::Index(Box::new(base), Box::new(Expr::str(name.to_string())));
            }
        }
        let _ = span;
        self.note_global(name);
        Expr::Global(name.to_string())
    }

    fn lower_block(&mut self, block: &ast::Block) -> Result<Block, LowerError> {
        self.push_scope();
        let out = self.lower_block_scoped(block)?;
        self.pop_scope();
        Ok(out)
    }

    fn lower_block_scoped(&mut self, block: &ast::Block) -> Result<Block, LowerError> {
        let mut stmts = Vec::with_capacity(block.stmts.len());
        for stmt in &block.stmts {
            self.lower_stmt(stmt, &mut stmts)?;
        }
        Ok(Block::new(stmts))
    }

    fn lower_stmt(&mut self, stmt: &ast::Stmt, out: &mut Vec<Statement>) -> Result<(), LowerError> {
        let span = stmt.span;
        match &stmt.kind {
            ast::StmtKind::Assign { targets, values } => {
                let mut tps = Vec::with_capacity(targets.len());
                for t in targets {
                    tps.push(self.lower_place(t)?);
                }
                let mut vals = Vec::with_capacity(values.len());
                for v in values {
                    vals.push(self.lower_expr(v)?);
                }
                out.push(Statement::new(StmtKind::Assign { targets: tps, values: vals }, span));
            }
            ast::StmtKind::CompoundAssign { target, op, value } => {
                let value = self.lower_expr(value)?;
                match &target.kind {
                    ast::ExprKind::Name(_) | ast::ExprKind::Field { .. } | ast::ExprKind::Index { .. } => {
                        let place = self.lower_place(target)?;
                        match &place {
                            Place::Var(_) | Place::Global(_) => {
                                let read = place.read_expr();
                                let bin = Expr::Binary { op: *op, lhs: Box::new(read), rhs: Box::new(value) };
                                out.push(Statement::new(StmtKind::Assign { targets: vec![place], values: vec![bin] }, span));
                            }
                            Place::Index { .. } => {
                                let (obj, key) = match place {
                                    Place::Index { obj, key } => (obj, key),
                                    _ => unreachable!(),
                                };
                                let obj_var = self.new_temp("receiver", span);
                                let key_var = self.new_temp("key", span);
                                out.push(Statement::new(
                                    StmtKind::Local { vars: vec![obj_var, key_var], values: vec![obj, key] },
                                    span,
                                ));
                                let obj_read = Expr::Var(obj_var);
                                let key_read = Expr::Var(key_var);
                                let current = Expr::Index(Box::new(obj_read.clone()), Box::new(key_read.clone()));
                                let bin = Expr::Binary { op: *op, lhs: Box::new(current), rhs: Box::new(value) };
                                out.push(Statement::new(
                                    StmtKind::Assign {
                                        targets: vec![Place::Index { obj: obj_read, key: key_read }],
                                        values: vec![bin],
                                    },
                                    span,
                                ));
                            }
                        }
                    }
                    _ => return Err(self.err(target.span, "invalid compound assignment target")),
                }
            }
            ast::StmtKind::Local { names, values } => {
                let mut vals = Vec::with_capacity(values.len());
                for v in values {
                    vals.push(self.lower_expr(v)?);
                }
                let mut vars = Vec::with_capacity(names.len());
                for n in names {
                    if n.attrib.as_deref() == Some("close") {
                        return Err(self.err(
                            n.span,
                            "to-be-closed variables ('<close>') are not modelled by the sandbox",
                        ));
                    }
                    vars.push(self.add_var(&n.name, n.ty.clone(), false, n.span));
                }
                out.push(Statement::new(StmtKind::Local { vars, values: vals }, span));
            }
            ast::StmtKind::Call(e) => {
                let e = self.lower_expr(e)?;
                out.push(Statement::new(StmtKind::Expr(e), span));
            }
            ast::StmtKind::Do(b) => {
                let b = self.lower_block(b)?;
                out.push(Statement::new(StmtKind::Do(b), span));
            }
            ast::StmtKind::While { cond, body } => {
                let cond = self.lower_expr(cond)?;
                self.loop_depth += 1;
                let body = self.lower_block(body);
                self.loop_depth -= 1;
                out.push(Statement::new(StmtKind::While { cond, body: body? }, span));
            }
            ast::StmtKind::Repeat { body, cond } => {
                self.push_scope();
                self.loop_depth += 1;
                let body = self.lower_block_scoped(body);
                self.loop_depth -= 1;
                let body = body?;
                let cond = self.lower_expr(cond);
                self.pop_scope();
                out.push(Statement::new(StmtKind::Repeat { body, cond: cond? }, span));
            }
            ast::StmtKind::If { branches, else_block } => {
                let mut bs = Vec::with_capacity(branches.len());
                for (c, b) in branches {
                    let c = self.lower_expr(c)?;
                    let b = self.lower_block(b)?;
                    bs.push((c, b));
                }
                let eb = match else_block {
                    Some(b) => Some(self.lower_block(b)?),
                    None => None,
                };
                out.push(Statement::new(StmtKind::If { branches: bs, else_block: eb }, span));
            }
            ast::StmtKind::NumericFor { name, start, limit, step, body } => {
                let start = self.lower_expr(start)?;
                let limit = self.lower_expr(limit)?;
                let step = match step {
                    Some(s) => Some(self.lower_expr(s)?),
                    None => None,
                };
                self.push_scope();
                let var = self.add_var(&name.name, name.ty.clone(), false, name.span);
                self.loop_depth += 1;
                let body = self.lower_block_scoped(body);
                self.loop_depth -= 1;
                self.pop_scope();
                out.push(Statement::new(
                    StmtKind::NumericFor { var, start, limit, step, body: body? },
                    span,
                ));
            }
            ast::StmtKind::GenericFor { names, exprs, body } => {
                let mut es = Vec::with_capacity(exprs.len());
                for e in exprs {
                    es.push(self.lower_expr(e)?);
                }
                self.push_scope();
                let mut vars = Vec::with_capacity(names.len());
                for n in names {
                    vars.push(self.add_var(&n.name, n.ty.clone(), false, n.span));
                }
                self.loop_depth += 1;
                let body = self.lower_block_scoped(body);
                self.loop_depth -= 1;
                self.pop_scope();
                out.push(Statement::new(StmtKind::GenericFor { vars, exprs: es, body: body? }, span));
            }
            ast::StmtKind::FunctionDecl { target, body } => {
                let place = self.lower_func_name(target)?;
                let implicit_self = target.method.is_some();
                let mut name = target.dotted();
                if let Some(m) = &target.method {
                    name.push(':');
                    name.push_str(m);
                }
                let origin = if target.method.is_some() {
                    FunctionOrigin::Method
                } else if !target.fields.is_empty() {
                    FunctionOrigin::Field
                } else if matches!(place, Place::Var(_)) {
                    FunctionOrigin::Local
                } else {
                    FunctionOrigin::Global
                };
                let id = self.lower_function(Some(name), body, implicit_self, origin, span)?;
                out.push(Statement::new(
                    StmtKind::Assign { targets: vec![place], values: vec![Expr::Closure(id)] },
                    span,
                ));
            }
            ast::StmtKind::LocalFunction { name, body } => {
                let var = self.add_var(&name.name, name.ty.clone(), false, name.span);
                let id = self.lower_function(Some(name.name.clone()), body, false, FunctionOrigin::Local, span)?;
                out.push(Statement::new(
                    StmtKind::Local { vars: vec![var], values: vec![Expr::Closure(id)] },
                    span,
                ));
            }
            ast::StmtKind::Return { values } => {
                let mut vals = Vec::with_capacity(values.len());
                for v in values {
                    vals.push(self.lower_expr(v)?);
                }
                out.push(Statement::new(StmtKind::Return { values: vals }, span));
            }
            ast::StmtKind::Break => {
                if self.loop_depth == 0 {
                    return Err(self.err(span, "'break' outside a loop"));
                }
                out.push(Statement::new(StmtKind::Break, span));
            }
            ast::StmtKind::Continue => {
                if self.loop_depth == 0 {
                    return Err(self.err(span, "'continue' outside a loop"));
                }
                out.push(Statement::new(StmtKind::Continue, span));
            }
            ast::StmtKind::Goto(name) => out.push(Statement::new(StmtKind::Goto(name.clone()), span)),
            ast::StmtKind::Label(name) => out.push(Statement::new(StmtKind::Label(name.clone()), span)),
            ast::StmtKind::TypeAlias { raw, .. } => {
                out.push(Statement::new(StmtKind::TypeAlias { raw: raw.clone() }, span));
            }
        }
        Ok(())
    }

    fn lower_place(&mut self, target: &ast::Expr) -> Result<Place, LowerError> {
        match &target.kind {
            ast::ExprKind::Name(name) => {
                let resolved = self.resolve_name(name, target.span);
                Ok(match resolved {
                    Expr::Var(v) => Place::Var(v),
                    // Writing `_ENV` with no visible binding is a write to the
                    // implicit upvalue; the pre-pass always allocates a cell for
                    // it, so reaching here means the chunk shape was not proven.
                    Expr::Global(g) if self.lua_env && g == "_ENV" => {
                        return Err(self.err(
                            target.span,
                            "cannot assign to the implicit Lua environment '_ENV'",
                        ));
                    }
                    Expr::Global(g) => Place::Global(g),
                    Expr::Index(obj, key) => Place::Index { obj: *obj, key: *key },
                    _ => unreachable!(),
                })
            }
            ast::ExprKind::Field { obj, name } => {
                let obj = self.lower_expr(obj)?;
                Ok(Place::Index { obj, key: Expr::str(name.clone()) })
            }
            ast::ExprKind::Index { obj, key } => {
                let obj = self.lower_expr(obj)?;
                let key = self.lower_expr(key)?;
                Ok(Place::Index { obj, key })
            }
            ast::ExprKind::Paren(inner) => self.lower_place(inner),
            _ => Err(self.err(target.span, "invalid assignment target")),
        }
    }

    fn lower_func_name(&mut self, target: &ast::FuncName) -> Result<Place, LowerError> {
        let mut e = self.resolve_name(&target.base, target.span);
        for field in &target.fields {
            e = Expr::Index(Box::new(e), Box::new(Expr::str(field.clone())));
        }
        if let Some(method) = &target.method {
            e = Expr::Index(Box::new(e), Box::new(Expr::str(method.clone())));
        }
        match e {
            Expr::Var(v) => Ok(Place::Var(v)),
            Expr::Global(g) if self.lua_env && g == "_ENV" => Err(self.err(
                target.span,
                "cannot assign to the implicit Lua environment '_ENV'",
            )),
            Expr::Global(g) => Ok(Place::Global(g)),
            Expr::Index(obj, key) => Ok(Place::Index { obj: *obj, key: *key }),
            _ => Err(self.err(target.span, "invalid function declaration target")),
        }
    }

    fn lower_function(
        &mut self,
        name: Option<String>,
        fb: &ast::FuncBody,
        implicit_self: bool,
        origin: FunctionOrigin,
        decl_span: Span,
    ) -> Result<FuncId, LowerError> {
        let id = self.module.functions.len() as FuncId;
        let parent = Some(self.current_func());
        self.module.functions.push(Function::placeholder(id, parent, fb.span));
        let outer_scope_len = self.scopes.len();
        self.func_stack.push(id);
        self.vararg_stack.push(fb.is_vararg);
        let saved_loop = std::mem::replace(&mut self.loop_depth, 0);
        self.push_scope();
        let mut params = Vec::new();
        if implicit_self {
            params.push(self.add_var("self", None, true, decl_span));
        }
        for p in &fb.params {
            params.push(self.add_var(&p.name, p.ty.clone(), true, p.span));
        }
        let body = self.lower_block(&fb.body);
        self.pop_scope();
        self.scopes.truncate(outer_scope_len);
        self.loop_depth = saved_loop;
        self.vararg_stack.pop();
        self.func_stack.pop();
        let body = body?;
        let f = &mut self.module.functions[id as usize];
        f.name = name;
        f.params = params;
        f.vararg = fb.is_vararg;
        f.body = body;
        f.origin = origin;
        f.span = decl_span;
        f.return_type = fb.return_type.clone();
        f.vararg_ty = fb.vararg_ty.clone();
        Ok(id)
    }

    fn lower_expr(&mut self, e: &ast::Expr) -> Result<Expr, LowerError> {
        let span = e.span;
        Ok(match &e.kind {
            ast::ExprKind::Nil => Expr::nil(),
            ast::ExprKind::Bool(b) => Expr::bool_(*b),
            ast::ExprKind::Number { value, int_value, raw, .. } => {
                if self.module.language == Language::Luau {
                    // Luau has a single number type. The lexer keeps Lua 5.4's
                    // exact integer payload, so a numeral is re-read as a
                    // double instead of being wrapped from that payload.
                    Expr::num(luau_number(*value, raw))
                } else {
                    match int_value {
                        Some(i) => Expr::int(*i),
                        None => Expr::num(*value),
                    }
                }
            }
            ast::ExprKind::Str(s) => Expr::str(s.clone()),
            ast::ExprKind::Vararg => {
                if !self.vararg_stack.last().copied().unwrap_or(false) {
                    return Err(self.err(span, "cannot use '...' outside a vararg function"));
                }
                Expr::Vararg
            }
            ast::ExprKind::Name(name) => self.resolve_name(name, span),
            ast::ExprKind::Index { obj, key } => {
                let obj = self.lower_expr(obj)?;
                let key = self.lower_expr(key)?;
                Expr::Index(Box::new(obj), Box::new(key))
            }
            ast::ExprKind::Field { obj, name } => {
                let obj = self.lower_expr(obj)?;
                Expr::Index(Box::new(obj), Box::new(Expr::str(name.clone())))
            }
            ast::ExprKind::Call { func, args, method } => match method {
                Some(m) => {
                    let obj = self.lower_expr(func)?;
                    let mut ir_args = Vec::with_capacity(args.len());
                    for a in args {
                        ir_args.push(self.lower_expr(a)?);
                    }
                    Expr::MethodCall { obj: Box::new(obj), method: m.as_bytes().to_vec(), args: ir_args }
                }
                None => {
                    let f = self.lower_expr(func)?;
                    let mut ir_args = Vec::with_capacity(args.len());
                    for a in args {
                        ir_args.push(self.lower_expr(a)?);
                    }
                    Expr::Call { func: Box::new(f), args: ir_args }
                }
            },
            ast::ExprKind::Closure(fb) => {
                let id = self.lower_function(None, fb, false, FunctionOrigin::Anonymous, span)?;
                Expr::Closure(id)
            }
            ast::ExprKind::Table { fields } => {
                let mut entries = Vec::with_capacity(fields.len());
                for f in fields {
                    match f {
                        ast::TableField::Value(v) => entries.push(TableEntry::Value(self.lower_expr(v)?)),
                        ast::TableField::Named { name, value } => entries.push(TableEntry::Named {
                            name: name.as_bytes().to_vec(),
                            value: self.lower_expr(value)?,
                        }),
                        ast::TableField::Indexed { key, value } => entries.push(TableEntry::Indexed {
                            key: self.lower_expr(key)?,
                            value: self.lower_expr(value)?,
                        }),
                    }
                }
                Expr::Table(entries)
            }
            ast::ExprKind::Binary { op, lhs, rhs } => {
                let lhs = self.lower_expr(lhs)?;
                let rhs = self.lower_expr(rhs)?;
                Expr::Binary { op: *op, lhs: Box::new(lhs), rhs: Box::new(rhs) }
            }
            ast::ExprKind::Unary { op, operand } => {
                let operand = self.lower_expr(operand)?;
                Expr::Unary { op: *op, operand: Box::new(operand) }
            }
            ast::ExprKind::Paren(inner) => {
                let inner = self.lower_expr(inner)?;
                match inner {
                    Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg => Expr::Truncate(Box::new(inner)),
                    other => other,
                }
            }
            ast::ExprKind::IfExpr { cond, then_body, else_body } => Expr::IfExpr {
                cond: Box::new(self.lower_expr(cond)?),
                then_body: Box::new(self.lower_expr(then_body)?),
                else_body: Box::new(self.lower_expr(else_body)?),
            },
            ast::ExprKind::TypeAssert { expr, ty } => {
                // A Luau type assertion is parenthesised syntax: `f() :: T`
                // keeps only the first value of a multi-return call, exactly as
                // `(f())` does in Lua. Without the truncation wrapper the
                // assertion silently expands to all returns.
                let inner = self.lower_expr(expr)?;
                let inner = match inner {
                    Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg => {
                        Expr::Truncate(Box::new(inner))
                    }
                    other => other,
                };
                Expr::TypeAssert(Box::new(inner), ty.clone())
            }
            ast::ExprKind::Interp { parts } => {
                let mut out = Vec::with_capacity(parts.len());
                for p in parts {
                    match p {
                        ast::InterpPartAst::Str(s) => out.push(InterpPartIr::Str(s.clone())),
                        ast::InterpPartAst::Expr(e) => out.push(InterpPartIr::Expr(self.lower_expr(e)?)),
                    }
                }
                Expr::Interp(out)
            }
        })
    }
}

/// Read a numeral as Luau does: every literal is a double, so the value comes
/// from the source spelling rather than from Lua 5.4's wrapped integer payload.
fn luau_number(lua_value: f64, raw: &str) -> f64 {
    let lower = raw.to_ascii_lowercase();
    if let Some(hex) = lower.strip_prefix("0x") {
        if hex.contains('.') || hex.contains('p') {
            // A hexadecimal float is Lua 5.4 syntax that the union parser
            // accepts. Luau rejects it, so the Lua value stays authoritative.
            return lua_value;
        }
        return radix_to_f64(hex, 16).unwrap_or(lua_value);
    }
    if let Some(binary) = lower.strip_prefix("0b") {
        return radix_to_f64(binary, 2).unwrap_or(lua_value);
    }
    raw.replace('_', "").parse::<f64>().unwrap_or(lua_value)
}

/// Exact integer value of a radix literal, rounded once to the nearest double.
/// A literal wider than 128 bits falls back to accumulation in double
/// precision, which is the same lossy path a host `strtod` takes.
fn radix_to_f64(digits: &str, radix: u32) -> Option<f64> {
    let mut exact: u128 = 0;
    let mut overflowed = false;
    for c in digits.chars() {
        if c == '_' {
            continue;
        }
        let digit = c.to_digit(radix)? as u128;
        match exact
            .checked_mul(radix as u128)
            .and_then(|value| value.checked_add(digit))
        {
            Some(value) => exact = value,
            None => {
                overflowed = true;
                break;
            }
        }
    }
    if !overflowed {
        return Some(exact as f64);
    }
    let mut approximate = 0f64;
    for c in digits.chars() {
        if c == '_' {
            continue;
        }
        approximate = approximate * radix as f64 + c.to_digit(radix)? as f64;
    }
    Some(approximate)
}
