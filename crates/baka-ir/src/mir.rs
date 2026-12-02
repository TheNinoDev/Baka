use baka_parser::{BinOp, Language, Span, UnOp};
use std::collections::BTreeMap;

pub type VarId = u32;
pub type FuncId = u32;

#[derive(Clone, Debug, PartialEq)]
pub enum Literal {
    Nil,
    Bool(bool),
    Int(i64),
    Num(f64),
    Str(Vec<u8>),
}

impl Literal {
    pub fn type_name(&self) -> &'static str {
        match self {
            Literal::Nil => "nil",
            Literal::Bool(_) => "boolean",
            Literal::Int(_) | Literal::Num(_) => "number",
            Literal::Str(_) => "string",
        }
    }

    pub fn truthy(&self) -> bool {
        !matches!(self, Literal::Nil | Literal::Bool(false))
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Literal::Int(i) => Some(*i as f64),
            Literal::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Literal::Int(i) => Some(*i),
            Literal::Num(n) if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 => Some(*n as i64),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&[u8]> {
        match self {
            Literal::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn key_bits(&self) -> String {
        match self {
            Literal::Nil => "nil".into(),
            Literal::Bool(b) => format!("b:{b}"),
            Literal::Int(i) => format!("i:{i}"),
            Literal::Num(n) => format!("n:{:016x}", n.to_bits()),
            Literal::Str(s) => format!("s:{}", hex(s)),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[derive(Clone, Debug)]
pub struct Var {
    pub id: VarId,
    pub name: String,
    pub func: FuncId,
    pub is_param: bool,
    pub synthetic: bool,
    /// Luau type annotation retained for faithful output.
    pub ty: Option<String>,
    /// Deterministic readable name chosen by the naming analysis.
    pub hint: Option<String>,
    pub decl_span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FunctionOrigin {
    Main,
    Local,
    Global,
    Field,
    Method,
    Anonymous,
    Synthetic,
}

#[derive(Clone, Debug)]
pub struct Function {
    pub id: FuncId,
    pub name: Option<String>,
    pub params: Vec<VarId>,
    pub vararg: bool,
    pub body: Block,
    pub parent: Option<FuncId>,
    pub upvalues: Vec<VarId>,
    pub span: Span,
    pub origin: FunctionOrigin,
    pub return_type: Option<String>,
    pub vararg_ty: Option<String>,
}

impl Function {
    pub fn placeholder(id: FuncId, parent: Option<FuncId>, span: Span) -> Self {
        Self {
            id,
            name: None,
            params: Vec::new(),
            vararg: false,
            body: Block::default(),
            parent,
            upvalues: Vec::new(),
            span,
            origin: FunctionOrigin::Anonymous,
            return_type: None,
            vararg_ty: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Module {
    pub language: Language,
    pub main: FuncId,
    pub functions: Vec<Function>,
    pub vars: Vec<Var>,
    pub globals: BTreeMap<String, u32>,
    pub warnings: Vec<LowerWarning>,
    pub source_len: usize,
    /// The cell that holds the Lua 5.2+ implicit `_ENV` upvalue, when the
    /// chunk assigns it. Free names lower to indexes on this cell and nested
    /// functions capture it, so `_ENV = t` rebinds the environment for the
    /// whole chunk exactly as the reference compiler does. The runtime seeds
    /// the cell with the active environment before the main chunk runs; the
    /// cell is implicit and never printed as a declaration.
    pub env: Option<VarId>,
}

impl Module {
    pub fn function(&self, id: FuncId) -> &Function {
        &self.functions[id as usize]
    }

    pub fn function_mut(&mut self, id: FuncId) -> &mut Function {
        &mut self.functions[id as usize]
    }

    pub fn var(&self, id: VarId) -> &Var {
        &self.vars[id as usize]
    }

    pub fn var_mut(&mut self, id: VarId) -> &mut Var {
        &mut self.vars[id as usize]
    }

    pub fn main_body(&self) -> &Block {
        &self.functions[self.main as usize].body
    }

    pub fn used_global(&self, name: &str) -> bool {
        self.globals.contains_key(name)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Block {
    pub stmts: Vec<Statement>,
}

impl Block {
    pub fn new(stmts: Vec<Statement>) -> Self {
        Self { stmts }
    }

    pub fn is_empty(&self) -> bool {
        self.stmts.is_empty()
    }

    pub fn push(&mut self, stmt: Statement) {
        self.stmts.push(stmt);
    }
}

#[derive(Clone, Debug)]
pub struct Statement {
    pub kind: StmtKind,
    pub span: Span,
}

impl Statement {
    pub fn new(kind: StmtKind, span: Span) -> Self {
        Self { kind, span }
    }
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    Local {
        vars: Vec<VarId>,
        values: Vec<Expr>,
    },
    Assign {
        targets: Vec<Place>,
        values: Vec<Expr>,
    },
    Expr(Expr),
    Do(Block),
    If {
        branches: Vec<(Expr, Block)>,
        else_block: Option<Block>,
    },
    While {
        cond: Expr,
        body: Block,
    },
    Repeat {
        body: Block,
        cond: Expr,
    },
    NumericFor {
        var: VarId,
        start: Expr,
        limit: Expr,
        step: Option<Expr>,
        body: Block,
    },
    GenericFor {
        vars: Vec<VarId>,
        exprs: Vec<Expr>,
        body: Block,
    },
    Return {
        values: Vec<Expr>,
    },
    Break,
    Continue,
    Goto(String),
    Label(String),
    TypeAlias {
        raw: String,
    },
}

#[derive(Clone, Debug)]
pub enum Place {
    Var(VarId),
    Global(String),
    Index { obj: Expr, key: Expr },
}

impl Place {
    pub fn read_expr(&self) -> Expr {
        match self {
            Place::Var(v) => Expr::Var(*v),
            Place::Global(name) => Expr::Global(name.clone()),
            Place::Index { obj, key } => Expr::Index(Box::new(obj.clone()), Box::new(key.clone())),
        }
    }

    pub fn is_var(&self) -> bool {
        matches!(self, Place::Var(_))
    }
}

#[derive(Clone, Debug)]
pub enum TableEntry {
    Value(Expr),
    Named { name: Vec<u8>, value: Expr },
    Indexed { key: Expr, value: Expr },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastPowKind {
    /// `x ^ 2` evaluated as `x * x`.
    Square,
    /// `x ^ 3` evaluated as `x * x * x`.
    Cube,
    /// `x ^ 0.5` evaluated as `sqrt(x)`.
    Sqrt,
}

impl FastPowKind {
    /// The exponent text the node was created from.
    pub fn exponent(self) -> &'static str {
        match self {
            FastPowKind::Square => "2",
            FastPowKind::Cube => "3",
            FastPowKind::Sqrt => "0.5",
        }
    }

    /// The exponent as written in the reference interpreter.
    pub fn exponent_value(self) -> f64 {
        match self {
            FastPowKind::Square => 2.0,
            FastPowKind::Cube => 3.0,
            FastPowKind::Sqrt => 0.5,
        }
    }

    /// The VM's constant-power shortcut, if this exponent has one.
    pub fn from_exponent(exponent: f64) -> Option<FastPowKind> {
        if exponent == 2.0 {
            Some(FastPowKind::Square)
        } else if exponent == 3.0 {
            Some(FastPowKind::Cube)
        } else if exponent == 0.5 {
            Some(FastPowKind::Sqrt)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug)]
pub enum InterpPartIr {
    Str(Vec<u8>),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub enum Expr {
    Const(Literal),
    Var(VarId),
    Global(String),
    Index(Box<Expr>, Box<Expr>),
    Call {
        func: Box<Expr>,
        args: Vec<Expr>,
    },
    MethodCall {
        obj: Box<Expr>,
        method: Vec<u8>,
        args: Vec<Expr>,
    },
    Closure(FuncId),
    Table(Vec<TableEntry>),
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Unary {
        op: UnOp,
        operand: Box<Expr>,
    },
    /// Parenthesised call/vararg: observable multi-return is truncated to one.
    Truncate(Box<Expr>),
    /// A Luau `^` whose right operand was a compile-time constant.
    ///
    /// The compiler emits `LOP_POWK` whenever the exponent is a constant,
    /// and the VM evaluates `^2`, `^3` and `^0.5` as `x*x`, `x*x*x` and
    /// `sqrt(x)` instead of `pow`. Those can differ from `pow` in the last
    /// bit, which is observable through `tostring`. The node keeps that
    /// distinction: an exponent that BAKA's later constant propagation
    /// resolves — a written local, a call result — keeps plain `pow`, because
    /// the reference compiler had no constant at that point. A non-number base
    /// still takes the ordinary `pow` path, including metamethods.
    FastPow {
        base: Box<Expr>,
        kind: FastPowKind,
    },
    Vararg,
    IfExpr {
        cond: Box<Expr>,
        then_body: Box<Expr>,
        else_body: Box<Expr>,
    },
    Interp(Vec<InterpPartIr>),
    TypeAssert(Box<Expr>, String),
}

impl Expr {
    pub fn const_(lit: Literal) -> Expr {
        Expr::Const(lit)
    }

    pub fn int(v: i64) -> Expr {
        Expr::Const(Literal::Int(v))
    }

    pub fn num(v: f64) -> Expr {
        Expr::Const(Literal::Num(v))
    }

    pub fn bool_(v: bool) -> Expr {
        Expr::Const(Literal::Bool(v))
    }

    pub fn str(v: impl Into<Vec<u8>>) -> Expr {
        Expr::Const(Literal::Str(v.into()))
    }

    pub fn nil() -> Expr {
        Expr::Const(Literal::Nil)
    }

    pub fn as_const(&self) -> Option<&Literal> {
        match self {
            Expr::Const(l) => Some(l),
            _ => None,
        }
    }

    pub fn as_literal(&self) -> Option<Literal> {
        self.as_const().cloned()
    }

    pub fn as_var(&self) -> Option<VarId> {
        match self {
            Expr::Var(v) => Some(*v),
            _ => None,
        }
    }

    pub fn is_literal(&self) -> bool {
        matches!(self, Expr::Const(_))
    }

    pub fn is_nil(&self) -> bool {
        matches!(self, Expr::Const(Literal::Nil))
    }

    pub fn is_truthy_literal(&self) -> Option<bool> {
        self.as_const().map(|l| l.truthy())
    }

    pub fn is_call(&self) -> bool {
        matches!(self, Expr::Call { .. } | Expr::MethodCall { .. })
    }

    /// Conservative side-effect analysis under standard Lua semantics.
    ///
    /// Global reads are treated as impure because `_ENV` may carry an
    /// `__index` metamethod. Indexing a freshly constructed table or a string
    /// fallback method table is treated as pure. Calls are never pure here;
    /// constant evaluation proves specific builtin calls separately.
    pub fn is_pure(&self) -> bool {
        match self {
            Expr::Const(_) | Expr::Var(_) | Expr::Closure(_) => true,
            Expr::Global(_) => false,
            Expr::Index(obj, key) => {
                if !key.is_pure() {
                    return false;
                }
                match obj.as_ref() {
                    Expr::Table(_) => true,
                    Expr::Const(Literal::Str(_)) => matches!(key.as_ref(), Expr::Const(Literal::Str(_))),
                    _ => false,
                }
            }
            Expr::Table(entries) => entries.iter().all(|e| match e {
                TableEntry::Value(v) => v.is_pure(),
                TableEntry::Named { value, .. } => value.is_pure(),
                TableEntry::Indexed { key, value } => key.is_pure() && value.is_pure(),
            }),
            Expr::Binary { op, lhs, rhs } => {
                if op.is_logical() {
                    lhs.is_pure() && rhs.is_pure()
                } else if lhs.is_number_expr() && rhs.is_number_expr() {
                    true
                } else {
                    matches!(lhs.as_const(), Some(Literal::Str(_))) && matches!(rhs.as_const(), Some(Literal::Str(_))) && *op == BinOp::Concat
                }
            }
            Expr::Unary { op: UnOp::Not, operand } => operand.is_pure(),
            Expr::Unary { op: UnOp::Len, operand } => {
                matches!(operand.as_ref(), Expr::Const(Literal::Str(_)) | Expr::Table(_))
            }
            Expr::Unary { op: UnOp::Neg | UnOp::BNot, operand } => operand.is_number_expr(),
            Expr::Truncate(inner) => inner.is_pure(),
            // Only a numeric base evaluates without a metamethod or coercion.
            Expr::FastPow { base, .. } => base.is_number_expr(),
            Expr::IfExpr { cond, then_body, else_body } => cond.is_pure() && then_body.is_pure() && else_body.is_pure(),
            Expr::Interp(parts) => parts.iter().all(|p| match p {
                InterpPartIr::Str(_) => true,
                InterpPartIr::Expr(e) => e.is_pure(),
            }),
            Expr::TypeAssert(inner, _) => inner.is_pure(),
            Expr::Call { .. } | Expr::MethodCall { .. } | Expr::Vararg => false,
        }
    }

    pub fn is_numeric_literal(&self) -> bool {
        matches!(self.as_const(), Some(Literal::Int(_)) | Some(Literal::Num(_)))
    }

    pub fn is_number_expr(&self) -> bool {
        match self {
            Expr::Const(Literal::Int(_)) | Expr::Const(Literal::Num(_)) => true,
            Expr::Unary { op: UnOp::Neg, operand } => operand.is_number_expr(),
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LowerWarning {
    pub message: String,
    pub span: Span,
    pub kind: WarningKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WarningKind {
    Semantics,
    Unsupported,
    Dialect,
    Performance,
}

#[derive(Clone, Debug)]
pub struct LowerError {
    pub message: String,
    pub span: Span,
}

impl std::fmt::Display for LowerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "lowering error: {}", self.message)
    }
}

impl std::error::Error for LowerError {}
