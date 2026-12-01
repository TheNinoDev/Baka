use crate::span::Span;

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    pub fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }

    pub fn describe(&self) -> String {
        match &self.kind {
            TokenKind::Name(n) => format!("name ''{n}'"),
            TokenKind::Number(n) => format!("number ''{}'", n.raw),
            TokenKind::Str(_) => "string".to_string(),
            TokenKind::Interp(_) => "interpolated string".to_string(),
            TokenKind::Kw(k) => format!("''{k}'"),
            TokenKind::Sym(s) => format!("''{s}'"),
            TokenKind::Eof => "end of file".to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    Name(String),
    Number(NumberTok),
    Str(Vec<u8>),
    Interp(Vec<InterpPart>),
    Kw(Keyword),
    Sym(Sym),
    Eof,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NumberTok {
    pub raw: String,
    pub value: f64,
    /// Exact integer value when the numeral denotes an integer. Kept separate
    /// from `value` because a Lua integer above 2^53 cannot round-trip through
    /// `f64`.
    pub int_value: Option<i64>,
    pub is_int: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InterpPart {
    Str(Vec<u8>),
    Expr(String, Span),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Keyword {
    And,
    Break,
    Do,
    Else,
    Elseif,
    End,
    False,
    For,
    Function,
    Goto,
    If,
    In,
    Local,
    Nil,
    Not,
    Or,
    Repeat,
    Return,
    Then,
    True,
    Until,
    While,
    Continue,
}

impl Keyword {
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "and" => Keyword::And,
            "break" => Keyword::Break,
            "do" => Keyword::Do,
            "else" => Keyword::Else,
            "elseif" => Keyword::Elseif,
            "end" => Keyword::End,
            "false" => Keyword::False,
            "for" => Keyword::For,
            "function" => Keyword::Function,
            "goto" => Keyword::Goto,
            "if" => Keyword::If,
            "in" => Keyword::In,
            "local" => Keyword::Local,
            "nil" => Keyword::Nil,
            "not" => Keyword::Not,
            "or" => Keyword::Or,
            "repeat" => Keyword::Repeat,
            "return" => Keyword::Return,
            "then" => Keyword::Then,
            "true" => Keyword::True,
            "until" => Keyword::Until,
            "while" => Keyword::While,
            "continue" => Keyword::Continue,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Keyword::And => "and",
            Keyword::Break => "break",
            Keyword::Do => "do",
            Keyword::Else => "else",
            Keyword::Elseif => "elseif",
            Keyword::End => "end",
            Keyword::False => "false",
            Keyword::For => "for",
            Keyword::Function => "function",
            Keyword::Goto => "goto",
            Keyword::If => "if",
            Keyword::In => "in",
            Keyword::Local => "local",
            Keyword::Nil => "nil",
            Keyword::Not => "not",
            Keyword::Or => "or",
            Keyword::Repeat => "repeat",
            Keyword::Return => "return",
            Keyword::Then => "then",
            Keyword::True => "true",
            Keyword::Until => "until",
            Keyword::While => "while",
            Keyword::Continue => "continue",
        }
    }
}

impl std::fmt::Display for Keyword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Sym {
    Plus,
    Minus,
    Star,
    Slash,
    SlashSlash,
    Percent,
    Caret,
    Hash,
    Amp,
    Tilde,
    Pipe,
    Shl,
    Shr,
    Eq,
    EqEq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Dot,
    DotDot,
    Ellipsis,
    Comma,
    Semicolon,
    Colon,
    DoubleColon,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Arrow,
    Question,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    SlashSlashEq,
    PercentEq,
    CaretEq,
    ConcatEq,
    AmpEq,
    PipeEq,
    ShlEq,
    ShrEq,
}

impl Sym {
    pub fn as_str(self) -> &'static str {
        match self {
            Sym::Plus => "+",
            Sym::Minus => "-",
            Sym::Star => "*",
            Sym::Slash => "/",
            Sym::SlashSlash => "//",
            Sym::Percent => "%",
            Sym::Caret => "^",
            Sym::Hash => "#",
            Sym::Amp => "&",
            Sym::Tilde => "~",
            Sym::Pipe => "|",
            Sym::Shl => "<<",
            Sym::Shr => ">>",
            Sym::Eq => "=",
            Sym::EqEq => "==",
            Sym::NotEq => "~=",
            Sym::Lt => "<",
            Sym::LtEq => "<=",
            Sym::Gt => ">",
            Sym::GtEq => ">=",
            Sym::Dot => ".",
            Sym::DotDot => "..",
            Sym::Ellipsis => "...",
            Sym::Comma => ",",
            Sym::Semicolon => ";",
            Sym::Colon => ":",
            Sym::DoubleColon => "::",
            Sym::LParen => "(",
            Sym::RParen => ")",
            Sym::LBrace => "{",
            Sym::RBrace => "}",
            Sym::LBracket => "[",
            Sym::RBracket => "]",
            Sym::Arrow => "->",
            Sym::Question => "?",
            Sym::PlusEq => "+=",
            Sym::MinusEq => "-=",
            Sym::StarEq => "*=",
            Sym::SlashEq => "/=",
            Sym::SlashSlashEq => "//=",
            Sym::PercentEq => "%=",
            Sym::CaretEq => "^=",
            Sym::ConcatEq => "..=",
            Sym::AmpEq => "&=",
            Sym::PipeEq => "|=",
            Sym::ShlEq => "<<=",
            Sym::ShrEq => ">>=",
        }
    }
}

impl std::fmt::Display for Sym {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
