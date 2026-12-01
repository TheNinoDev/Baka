use crate::span::Span;

/// A parsed source file.
#[derive(Clone, Debug)]
pub struct Chunk {
    pub block: Block,
    pub language: crate::Language,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

impl Block {
    pub fn is_empty(&self) -> bool {
        self.stmts.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    Assign {
        targets: Vec<Expr>,
        values: Vec<Expr>,
    },
    Local {
        names: Vec<LocalName>,
        values: Vec<Expr>,
    },
    /// Luau compound assignment (e.g. `health += 10`). Kept distinct from
    /// Assign so that the target is evaluated exactly once.
    CompoundAssign {
        target: Expr,
        op: BinOp,
        value: Expr,
    },
    Call(Expr),
    Do(Block),
    While {
        cond: Expr,
        body: Block,
    },
    Repeat {
        body: Block,
        cond: Expr,
    },
    If {
        branches: Vec<(Expr, Block)>,
        else_block: Option<Block>,
    },
    NumericFor {
        name: LocalName,
        start: Expr,
        limit: Expr,
        step: Option<Expr>,
        body: Block,
    },
    GenericFor {
        names: Vec<LocalName>,
        exprs: Vec<Expr>,
        body: Block,
    },
    FunctionDecl {
        target: FuncName,
        body: FuncBody,
    },
    LocalFunction {
        name: LocalName,
        body: FuncBody,
    },
    Return {
        values: Vec<Expr>,
    },
    Break,
    Continue,
    Goto(String),
    Label(String),
    /// Luau `type X = ...` / `export type X = ...`; retained for analysis fidelity.
    TypeAlias {
        exported: bool,
        name: String,
        raw: String,
    },
}

#[derive(Clone, Debug)]
pub struct LocalName {
    pub name: String,
    pub ty: Option<String>,
    pub attrib: Option<String>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct FuncName {
    pub base: String,
    pub fields: Vec<String>,
    pub method: Option<String>,
    pub span: Span,
}

impl FuncName {
    pub fn dotted(&self) -> String {
        let mut s = self.base.clone();
        for f in &self.fields {
            s.push('.');
            s.push_str(f);
        }
        s
    }
}

#[derive(Clone, Debug)]
pub struct FuncBody {
    pub params: Vec<Param>,
    pub is_vararg: bool,
    pub vararg_ty: Option<String>,
    pub return_type: Option<String>,
    pub body: Block,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub ty: Option<String>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Self { kind, span }
    }

    pub fn nil(span: Span) -> Self {
        Self::new(ExprKind::Nil, span)
    }

    pub fn name(n: impl Into<String>, span: Span) -> Self {
        Self::new(ExprKind::Name(n.into()), span)
    }

    pub fn is_call(&self) -> bool {
        matches!(self.kind, ExprKind::Call { .. })
    }

    pub fn as_name(&self) -> Option<&str> {
        match &self.kind {
            ExprKind::Name(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_number(&self) -> Option<f64> {
        match &self.kind {
            ExprKind::Number { value, .. } => Some(*value),
            ExprKind::Unary { op: UnOp::Neg, operand } => match &operand.kind {
                ExprKind::Number { value, .. } => Some(-value),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&[u8]> {
        match &self.kind {
            ExprKind::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Strip redundant parentheses.
    pub fn unparen(&self) -> &Expr {
        match &self.kind {
            ExprKind::Paren(inner) => inner.unparen(),
            _ => self,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Nil,
    Bool(bool),
    Number {
        value: f64,
        /// Exact integer payload when `is_int` is set and the numeral fits.
        int_value: Option<i64>,
        raw: String,
        is_int: bool,
    },
    Str(Vec<u8>),
    Vararg,
    Name(String),
    Index {
        obj: Box<Expr>,
        key: Box<Expr>,
    },
    Field {
        obj: Box<Expr>,
        name: String,
    },
    Call {
        func: Box<Expr>,
        args: Vec<Expr>,
        method: Option<String>,
    },
    Closure(FuncBody),
    Table {
        fields: Vec<TableField>,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Unary {
        op: UnOp,
        operand: Box<Expr>,
    },
    Paren(Box<Expr>),
    IfExpr {
        cond: Box<Expr>,
        then_body: Box<Expr>,
        else_body: Box<Expr>,
    },
    TypeAssert {
        expr: Box<Expr>,
        ty: String,
    },
    Interp {
        parts: Vec<InterpPartAst>,
    },
}

#[derive(Clone, Debug)]
pub enum InterpPartAst {
    Str(Vec<u8>),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub enum TableField {
    Value(Expr),
    Named { name: String, value: Expr },
    Indexed { key: Expr, value: Expr },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    IDiv,
    Mod,
    Pow,
    Concat,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BAnd,
    BOr,
    BXor,
    Shl,
    Shr,
}

impl BinOp {
    pub fn as_str(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::IDiv => "//",
            BinOp::Mod => "%",
            BinOp::Pow => "^",
            BinOp::Concat => "..",
            BinOp::Eq => "==",
            BinOp::Ne => "~=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "and",
            BinOp::Or => "or",
            BinOp::BAnd => "&",
            BinOp::BOr => "|",
            BinOp::BXor => "~",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
        }
    }

    /// Binding power (higher binds tighter), matching Lua/Luau precedence.
    pub fn precedence(self) -> u8 {
        match self {
            BinOp::Or => 1,
            BinOp::And => 2,
            BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge | BinOp::Ne | BinOp::Eq => 3,
            BinOp::BOr => 4,
            BinOp::BXor => 5,
            BinOp::BAnd => 6,
            BinOp::Shl | BinOp::Shr => 7,
            BinOp::Concat => 8,
            BinOp::Add | BinOp::Sub => 9,
            BinOp::Mul | BinOp::Div | BinOp::IDiv | BinOp::Mod => 10,
            BinOp::Pow => 12,
        }
    }

    pub fn is_right_assoc(self) -> bool {
        matches!(self, BinOp::Concat | BinOp::Pow)
    }

    pub fn is_comparison(self) -> bool {
        matches!(self, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge)
    }

    pub fn is_logical(self) -> bool {
        matches!(self, BinOp::And | BinOp::Or)
    }

    pub fn is_bitwise(self) -> bool {
        matches!(self, BinOp::BAnd | BinOp::BOr | BinOp::BXor | BinOp::Shl | BinOp::Shr)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    Len,
    BNot,
}

impl UnOp {
    pub fn as_str(self) -> &'static str {
        match self {
            UnOp::Neg => "-",
            UnOp::Not => "not ",
            UnOp::Len => "#",
            UnOp::BNot => "~",
        }
    }
}

/// Counts used in reports.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct AstStats {
    pub statements: usize,
    pub expressions: usize,
    pub functions: usize,
    pub locals: usize,
    pub tables: usize,
    pub calls: usize,
    pub loops: usize,
    pub branches: usize,
    pub max_depth: usize,
}

pub fn ast_stats(chunk: &Chunk) -> AstStats {
    let mut s = AstStats::default();
    walk_block(&chunk.block, 0, &mut s);
    s
}

fn walk_block(block: &Block, depth: usize, s: &mut AstStats) {
    s.max_depth = s.max_depth.max(depth);
    for st in &block.stmts {
        s.statements += 1;
        match &st.kind {
            StmtKind::Assign { targets, values } => {
                for t in targets {
                    walk_expr(t, depth + 1, s);
                }
                for v in values {
                    walk_expr(v, depth + 1, s);
                }
            }
            StmtKind::Local { names, values } => {
                s.locals += names.len();
                for v in values {
                    walk_expr(v, depth + 1, s);
                }
            }
            StmtKind::CompoundAssign { target, value, .. } => {
                walk_expr(target, depth + 1, s);
                walk_expr(value, depth + 1, s);
            }
            StmtKind::Call(e) => walk_expr(e, depth + 1, s),
            StmtKind::Do(b) => walk_block(b, depth + 1, s),
            StmtKind::While { cond, body } => {
                s.loops += 1;
                walk_expr(cond, depth + 1, s);
                walk_block(body, depth + 1, s);
            }
            StmtKind::Repeat { body, cond } => {
                s.loops += 1;
                walk_block(body, depth + 1, s);
                walk_expr(cond, depth + 1, s);
            }
            StmtKind::If { branches, else_block } => {
                s.branches += 1;
                for (c, b) in branches {
                    walk_expr(c, depth + 1, s);
                    walk_block(b, depth + 1, s);
                }
                if let Some(b) = else_block {
                    walk_block(b, depth + 1, s);
                }
            }
            StmtKind::NumericFor { start, limit, step, body, .. } => {
                s.loops += 1;
                walk_expr(start, depth + 1, s);
                walk_expr(limit, depth + 1, s);
                if let Some(st) = step {
                    walk_expr(st, depth + 1, s);
                }
                walk_block(body, depth + 1, s);
            }
            StmtKind::GenericFor { exprs, body, .. } => {
                s.loops += 1;
                for e in exprs {
                    walk_expr(e, depth + 1, s);
                }
                walk_block(body, depth + 1, s);
            }
            StmtKind::FunctionDecl { body, .. } => {
                s.functions += 1;
                walk_func(body, depth + 1, s);
            }
            StmtKind::LocalFunction { body, .. } => {
                s.functions += 1;
                s.locals += 1;
                walk_func(body, depth + 1, s);
            }
            StmtKind::Return { values } => {
                for v in values {
                    walk_expr(v, depth + 1, s);
                }
            }
            _ => {}
        }
    }
}

fn walk_func(f: &FuncBody, depth: usize, s: &mut AstStats) {
    s.locals += f.params.len();
    walk_block(&f.body, depth + 1, s);
}

fn walk_expr(e: &Expr, depth: usize, s: &mut AstStats) {
    s.expressions += 1;
    s.max_depth = s.max_depth.max(depth);
    match &e.kind {
        ExprKind::Index { obj, key } => {
            walk_expr(obj, depth + 1, s);
            walk_expr(key, depth + 1, s);
        }
        ExprKind::Field { obj, .. } => walk_expr(obj, depth + 1, s),
        ExprKind::Call { func, args, .. } => {
            s.calls += 1;
            walk_expr(func, depth + 1, s);
            for a in args {
                walk_expr(a, depth + 1, s);
            }
        }
        ExprKind::Closure(f) => {
            s.functions += 1;
            walk_func(f, depth + 1, s);
        }
        ExprKind::Table { fields } => {
            s.tables += 1;
            for f in fields {
                match f {
                    TableField::Value(v) => walk_expr(v, depth + 1, s),
                    TableField::Named { value, .. } => walk_expr(value, depth + 1, s),
                    TableField::Indexed { key, value } => {
                        walk_expr(key, depth + 1, s);
                        walk_expr(value, depth + 1, s);
                    }
                }
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            walk_expr(lhs, depth + 1, s);
            walk_expr(rhs, depth + 1, s);
        }
        ExprKind::Unary { operand, .. } => walk_expr(operand, depth + 1, s),
        ExprKind::Paren(inner) => walk_expr(inner, depth + 1, s),
        ExprKind::IfExpr { cond, then_body, else_body } => {
            walk_expr(cond, depth + 1, s);
            walk_expr(then_body, depth + 1, s);
            walk_expr(else_body, depth + 1, s);
        }
        ExprKind::TypeAssert { expr, .. } => walk_expr(expr, depth + 1, s),
        ExprKind::Interp { parts } => {
            for p in parts {
                if let InterpPartAst::Expr(e) = p {
                    walk_expr(e, depth + 1, s);
                }
            }
        }
        _ => {}
    }
}
