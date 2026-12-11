use crate::ast::*;
use crate::error::ParseError;
use crate::lexer::Lexer;
use crate::span::Span;
use crate::token::{InterpPart, Keyword, Sym, Token, TokenKind};

const MAX_DEPTH: u32 = 120;

pub struct Parser<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    lex_error: Option<ParseError>,
    depth: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    None,
    End,
    EndOrElse,
    Until,
}

impl<'a> Parser<'a> {
    pub fn new(src: &'a str) -> Self {
        let (tokens, lex_error) = match Lexer::new(src).tokenize() {
            Ok(tokens) => (tokens, None),
            Err(err) => (
                vec![Token::new(TokenKind::Eof, Span::new(err.span.start as usize, err.span.start as usize))],
                Some(err),
            ),
        };
        Self { src, tokens, pos: 0, lex_error, depth: 0 }
    }

    pub fn parse_chunk(mut self) -> Result<Chunk, ParseError> {
        if let Some(err) = self.lex_error.take() {
            return Err(err);
        }
        let block = self.parse_block(Stop::None)?;
        if !matches!(self.peek().kind, TokenKind::Eof) {
            return Err(self.error_here("unexpected token after end of chunk"));
        }
        let language = crate::detect_language_for(self.src, &block);
        let span = Span::new(0, self.src.len());
        Ok(Chunk { block, language, span })
    }

    pub fn parse_expression_only(mut self) -> Result<Expr, ParseError> {
        if let Some(err) = self.lex_error.take() {
            return Err(err);
        }
        let expr = self.parse_expr()?;
        if !matches!(self.peek().kind, TokenKind::Eof) {
            return Err(self.error_here("unexpected token after expression"));
        }
        Ok(expr)
    }

    // -- token helpers -----------------------------------------------------

    fn peek(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn peek_at(&self, n: usize) -> &Token {
        let i = (self.pos + n).min(self.tokens.len() - 1);
        &self.tokens[i]
    }

    fn prev_end(&self) -> usize {
        if self.pos == 0 {
            0
        } else {
            self.tokens[self.pos - 1].span.end as usize
        }
    }

    fn advance(&mut self) -> Token {
        let tok = self.tokens[self.pos.min(self.tokens.len() - 1)].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn check_sym(&self, s: Sym) -> bool {
        matches!(&self.peek().kind, TokenKind::Sym(x) if *x == s)
    }

    fn check_kw(&self, k: Keyword) -> bool {
        matches!(&self.peek().kind, TokenKind::Kw(x) if *x == k)
    }

    fn check_name(&self) -> bool {
        matches!(&self.peek().kind, TokenKind::Name(_))
    }

    fn eat_sym(&mut self, s: Sym) -> bool {
        if self.check_sym(s) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn eat_kw(&mut self, k: Keyword) -> bool {
        if self.check_kw(k) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_sym(&mut self, s: Sym) -> Result<Token, ParseError> {
        if self.check_sym(s) {
            Ok(self.advance())
        } else {
            Err(self.error_here(format!("expected '{}' but found {}", s, self.peek().describe())))
        }
    }

    fn expect_kw(&mut self, k: Keyword) -> Result<Token, ParseError> {
        if self.check_kw(k) {
            Ok(self.advance())
        } else {
            Err(self.error_here(format!("expected '{}' but found {}", k, self.peek().describe())))
        }
    }

    fn take_name(&mut self) -> Result<(String, Span), ParseError> {
        let tok = self.peek().clone();
        if let Some(name) = contextual_name(&tok.kind) {
            let name = name.to_string();
            self.advance();
            Ok((name, tok.span))
        } else {
            Err(self.error_here(format!("expected a name but found {}", tok.describe())))
        }
    }

    /// Is the token after the current one a name (including a contextual
    /// keyword such as `continue` used as a label)?
    fn next_is_name(&self) -> bool {
        contextual_name(&self.peek_at(1).kind).is_some()
    }

    /// Does the current contextual keyword start a suffix chain or an
    /// assignment, so it is really an identifier? `continue.x = 1`,
    /// `continue()`, `goto = 1`.
    fn starts_suffix_or_assignment(&self) -> bool {
        matches!(
            self.peek_at(1).kind,
            TokenKind::Sym(
                Sym::Eq
                    | Sym::Comma
                    | Sym::Dot
                    | Sym::Colon
                    | Sym::LBracket
                    | Sym::LParen
                    | Sym::LBrace
            ) | TokenKind::Str(_)
                | TokenKind::Interp(_)
        )
    }

    fn error_here(&self, msg: impl Into<String>) -> ParseError {
        ParseError::new(self.src, self.peek().span, msg)
    }

    fn at_stop(&self, stop: Stop) -> bool {
        match stop {
            Stop::None => matches!(self.peek().kind, TokenKind::Eof),
            Stop::End => matches!(self.peek().kind, TokenKind::Kw(Keyword::End) | TokenKind::Eof),
            Stop::EndOrElse => matches!(
                self.peek().kind,
                TokenKind::Kw(Keyword::End) | TokenKind::Kw(Keyword::Else) | TokenKind::Kw(Keyword::Elseif) | TokenKind::Eof
            ),
            Stop::Until => matches!(self.peek().kind, TokenKind::Kw(Keyword::Until) | TokenKind::Eof),
        }
    }

    fn enter(&mut self) -> Result<(), ParseError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.error_here("nesting depth limit exceeded (malformed or adversarial input)"));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    // -- blocks and statements --------------------------------------------

    fn parse_block(&mut self, stop: Stop) -> Result<Block, ParseError> {
        self.enter()?;
        let start = self.peek().span.start;
        let mut stmts = Vec::new();
        loop {
            while self.eat_sym(Sym::Semicolon) {}
            if self.at_stop(stop) {
                break;
            }
            let stmt = self.parse_statement()?;
            let is_return = matches!(stmt.kind, StmtKind::Return { .. });
            stmts.push(stmt);
            if is_return {
                while self.eat_sym(Sym::Semicolon) {}
                if !self.at_stop(stop) {
                    return Err(self.error_here("unexpected statement after return"));
                }
                break;
            }
        }
        self.leave();
        let end = self.prev_end().max(start as usize) as u32;
        Ok(Block { stmts, span: Span { start, end } })
    }

    fn parse_statement(&mut self) -> Result<Stmt, ParseError> {
        self.enter()?;
        let start = self.peek().span.start;
        let result = self.parse_statement_inner();
        self.leave();
        let stmt = result?;
        let end = self.prev_end() as u32;
        Ok(Stmt { kind: stmt, span: Span { start, end: end.max(start) } })
    }

    fn parse_statement_inner(&mut self) -> Result<StmtKind, ParseError> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::Kw(Keyword::Local) => self.parse_local(),
            TokenKind::Kw(Keyword::If) => self.parse_if(),
            TokenKind::Kw(Keyword::While) => self.parse_while(),
            TokenKind::Kw(Keyword::Repeat) => self.parse_repeat(),
            TokenKind::Kw(Keyword::For) => self.parse_for(),
            TokenKind::Kw(Keyword::Do) => {
                self.advance();
                let body = self.parse_block(Stop::End)?;
                self.expect_kw(Keyword::End)?;
                Ok(StmtKind::Do(body))
            }
            TokenKind::Kw(Keyword::Function) => self.parse_function_decl(),
            TokenKind::Kw(Keyword::Return) => self.parse_return(),
            TokenKind::Kw(Keyword::Break) => {
                self.advance();
                Ok(StmtKind::Break)
            }
            // `continue` and `goto` are keywords only in the dialect that has
            // them. Lua 5.1 and LuaJIT accept them as ordinary identifiers
            // (`local continue = 1`, and the standard `goto continue` idiom),
            // so a following suffix or assignment turns them back into a name.
            TokenKind::Kw(Keyword::Continue) if !self.starts_suffix_or_assignment() => {
                self.advance();
                Ok(StmtKind::Continue)
            }
            TokenKind::Kw(Keyword::Goto) if self.next_is_name() => {
                self.advance();
                let (name, _) = self.take_name()?;
                Ok(StmtKind::Goto(name))
            }
            TokenKind::Sym(Sym::DoubleColon) => {
                self.advance();
                let (name, _) = self.take_name()?;
                self.expect_sym(Sym::DoubleColon)?;
                Ok(StmtKind::Label(name))
            }
            TokenKind::Name(name) if name == "type" || name == "export" => {
                if self.looks_like_type_alias() {
                    return self.parse_type_alias();
                }
                self.parse_assignment_or_call()
            }
            _ => self.parse_assignment_or_call(),
        }
    }

    fn looks_like_type_alias(&self) -> bool {
        match &self.peek().kind {
            TokenKind::Name(n) if n == "export" => {
                matches!(&self.peek_at(1).kind, TokenKind::Name(x) if x == "type")
            }
            TokenKind::Name(n) if n == "type" => matches!(&self.peek_at(1).kind, TokenKind::Name(_)),
            _ => false,
        }
    }

    fn parse_type_alias(&mut self) -> Result<StmtKind, ParseError> {
        let start = self.peek().span.start as usize;
        let exported = self.eat_kw_name("export");
        if !self.eat_kw_name("type") {
            return Err(self.error_here("expected 'type'"));
        }
        let (name, _) = self.take_name()?;
        if self.eat_sym(Sym::Lt) {
            self.skip_balanced_angle()?;
        }
        if self.eat_sym(Sym::Eq) {
            self.skip_type_alias_body()?;
        }
        let end = self.prev_end();
        Ok(StmtKind::TypeAlias {
            exported,
            name,
            raw: self.src[start..end].to_string(),
        })
    }

    fn eat_kw_name(&mut self, expected: &str) -> bool {
        if let TokenKind::Name(n) = &self.peek().kind {
            if n == expected {
                self.advance();
                return true;
            }
        }
        false
    }

    /// Consume a type alias body up to the statement it ends at.
    ///
    /// A top-level semicolon always ends the alias: no legal type expression
    /// contains one, and leaving it for `parse_block` keeps the statements
    /// after it instead of swallowing them into the alias text.
    fn skip_type_alias_body(&mut self) -> Result<(), ParseError> {
        let mut depth = 0i32;
        // Only the transition to a later source line matters, so the bytes
        // between two consecutive tokens answer the question directly. Asking
        // `line_col` instead walks from the start of the file for every token,
        // which is quadratic in a type-heavy module with one large alias.
        let mut previous_start = self.peek().span.start;
        loop {
            let tok = self.peek().clone();
            if matches!(tok.kind, TokenKind::Eof) {
                break;
            }
            if depth == 0 && matches!(tok.kind, TokenKind::Sym(Sym::Semicolon)) {
                break;
            }
            let starts_line = tok.span.start > previous_start
                && self.src[previous_start as usize..tok.span.start as usize].contains('\n');
            if depth == 0 && starts_line && self.starts_statement() {
                break;
            }
            match tok.kind {
                TokenKind::Sym(Sym::LBrace) | TokenKind::Sym(Sym::LParen) | TokenKind::Sym(Sym::LBracket) | TokenKind::Sym(Sym::Lt) => depth += 1,
                TokenKind::Sym(Sym::RBrace) | TokenKind::Sym(Sym::RParen) | TokenKind::Sym(Sym::RBracket) | TokenKind::Sym(Sym::Gt) => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                TokenKind::Sym(Sym::Shr) => {
                    depth = (depth - 2).max(0);
                }
                _ => {}
            }
            previous_start = tok.span.start;
            self.advance();
            if depth == 0 && matches!(self.peek().kind, TokenKind::Sym(Sym::Comma)) {
                // A trailing comma cannot continue a type alias.
                break;
            }
        }
        Ok(())
    }

    fn starts_statement(&self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::Kw(Keyword::Local)
                | TokenKind::Kw(Keyword::If)
                | TokenKind::Kw(Keyword::While)
                | TokenKind::Kw(Keyword::Repeat)
                | TokenKind::Kw(Keyword::For)
                | TokenKind::Kw(Keyword::Do)
                | TokenKind::Kw(Keyword::Function)
                | TokenKind::Kw(Keyword::Return)
                | TokenKind::Kw(Keyword::Break)
                | TokenKind::Kw(Keyword::Goto)
                | TokenKind::Kw(Keyword::Continue)
                | TokenKind::Name(_)
        )
    }

    fn parse_local(&mut self) -> Result<StmtKind, ParseError> {
        self.expect_kw(Keyword::Local)?;
        if self.eat_kw(Keyword::Function) {
            let (name, span) = self.take_name()?;
            let local = LocalName { name, ty: None, attrib: None, span };
            let body = self.parse_func_body()?;
            return Ok(StmtKind::LocalFunction { name: local, body });
        }
        let mut names = Vec::new();
        loop {
            let (name, span) = self.take_name()?;
            let mut attrib = None;
            if self.check_sym(Sym::Lt) {
                let attr_start = self.advance().span;
                let (a, a_span) = self.take_name()?;
                self.expect_sym(Sym::Gt)?;
                let _ = attr_start;
                attrib = Some(a);
                let _ = a_span;
            }
            let ty = if self.eat_sym(Sym::Colon) { Some(self.take_type_text()?) } else { None };
            names.push(LocalName { name, ty, attrib, span });
            if !self.eat_sym(Sym::Comma) {
                break;
            }
        }
        let values = if self.eat_sym(Sym::Eq) { self.parse_expr_list()? } else { Vec::new() };
        Ok(StmtKind::Local { names, values })
    }

    fn parse_if(&mut self) -> Result<StmtKind, ParseError> {
        self.expect_kw(Keyword::If)?;
        let mut branches = Vec::new();
        let cond = self.parse_expr()?;
        self.expect_kw(Keyword::Then)?;
        let body = self.parse_block(Stop::EndOrElse)?;
        branches.push((cond, body));
        while self.eat_kw(Keyword::Elseif) {
            let cond = self.parse_expr()?;
            self.expect_kw(Keyword::Then)?;
            let body = self.parse_block(Stop::EndOrElse)?;
            branches.push((cond, body));
        }
        let else_block = if self.eat_kw(Keyword::Else) {
            Some(self.parse_block(Stop::End)?)
        } else {
            None
        };
        self.expect_kw(Keyword::End)?;
        Ok(StmtKind::If { branches, else_block })
    }

    fn parse_while(&mut self) -> Result<StmtKind, ParseError> {
        self.expect_kw(Keyword::While)?;
        let cond = self.parse_expr()?;
        self.expect_kw(Keyword::Do)?;
        let body = self.parse_block(Stop::End)?;
        self.expect_kw(Keyword::End)?;
        Ok(StmtKind::While { cond, body })
    }

    fn parse_repeat(&mut self) -> Result<StmtKind, ParseError> {
        self.expect_kw(Keyword::Repeat)?;
        let body = self.parse_block(Stop::Until)?;
        self.expect_kw(Keyword::Until)?;
        let cond = self.parse_expr()?;
        Ok(StmtKind::Repeat { body, cond })
    }

    fn parse_for(&mut self) -> Result<StmtKind, ParseError> {
        self.expect_kw(Keyword::For)?;
        let (first_name, first_span) = self.take_name()?;
        let first_ty = if self.eat_sym(Sym::Colon) { Some(self.take_type_text()?) } else { None };
        let first = LocalName { name: first_name, ty: first_ty, attrib: None, span: first_span };
        if self.eat_sym(Sym::Eq) {
            let start = self.parse_expr()?;
            self.expect_sym(Sym::Comma)?;
            let limit = self.parse_expr()?;
            let step = if self.eat_sym(Sym::Comma) { Some(self.parse_expr()?) } else { None };
            self.expect_kw(Keyword::Do)?;
            let body = self.parse_block(Stop::End)?;
            self.expect_kw(Keyword::End)?;
            return Ok(StmtKind::NumericFor { name: first, start, limit, step, body });
        }
        let mut names = vec![first];
        while self.eat_sym(Sym::Comma) {
            let (name, span) = self.take_name()?;
            let ty = if self.eat_sym(Sym::Colon) { Some(self.take_type_text()?) } else { None };
            names.push(LocalName { name, ty, attrib: None, span });
        }
        self.expect_kw(Keyword::In)?;
        let exprs = self.parse_expr_list()?;
        self.expect_kw(Keyword::Do)?;
        let body = self.parse_block(Stop::End)?;
        self.expect_kw(Keyword::End)?;
        Ok(StmtKind::GenericFor { names, exprs, body })
    }

    fn parse_function_decl(&mut self) -> Result<StmtKind, ParseError> {
        self.expect_kw(Keyword::Function)?;
        let start = self.prev_end();
        let (base, _) = self.take_name()?;
        let mut fields = Vec::new();
        while self.eat_sym(Sym::Dot) {
            let (f, _) = self.take_name()?;
            fields.push(f);
        }
        let method = if self.eat_sym(Sym::Colon) {
            let (m, _) = self.take_name()?;
            Some(m)
        } else {
            None
        };
        let end = self.prev_end();
        let target = FuncName { base, fields, method, span: Span::new(start, end) };
        if self.check_sym(Sym::Lt) {
            self.advance();
            self.skip_balanced_angle()?;
        }
        let body = self.parse_func_body()?;
        Ok(StmtKind::FunctionDecl { target, body })
    }

    fn parse_return(&mut self) -> Result<StmtKind, ParseError> {
        self.expect_kw(Keyword::Return)?;
        let values = if self.at_return_end() { Vec::new() } else { self.parse_expr_list()? };
        Ok(StmtKind::Return { values })
    }

    fn at_return_end(&self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::Kw(Keyword::End)
                | TokenKind::Kw(Keyword::Else)
                | TokenKind::Kw(Keyword::Elseif)
                | TokenKind::Kw(Keyword::Until)
                | TokenKind::Sym(Sym::Semicolon)
                | TokenKind::Eof
        )
    }

    fn parse_assignment_or_call(&mut self) -> Result<StmtKind, ParseError> {
        let first = self.parse_suffixed()?;
        if self.check_sym(Sym::Comma) || self.check_sym(Sym::Eq) {
            let mut targets = vec![first];
            while self.eat_sym(Sym::Comma) {
                let target = self.parse_suffixed()?;
                if !is_assignable(&target) {
                    return Err(ParseError::new(self.src, target.span, "assignment target must be a variable or field"));
                }
                targets.push(target);
            }
            for t in &targets {
                if !is_assignable(t) {
                    return Err(ParseError::new(self.src, t.span, "assignment target must be a variable or field"));
                }
            }
            self.expect_sym(Sym::Eq)?;
            let values = self.parse_expr_list()?;
            return Ok(StmtKind::Assign { targets, values });
        }
        if let Some((op, _)) = compound_op(&self.peek().kind) {
            if !is_assignable(&first) {
                return Err(ParseError::new(self.src, first.span, "compound assignment target must be a variable or field"));
            }
            self.advance();
            let value = self.parse_expr()?;
            return Ok(StmtKind::CompoundAssign { target: first, op, value });
        }
        if !first.is_call() {
            return Err(ParseError::new(self.src, first.span, "unexpected expression statement (only calls may be statements)"));
        }
        Ok(StmtKind::Call(first))
    }

    // -- functions ---------------------------------------------------------

    fn parse_func_body(&mut self) -> Result<FuncBody, ParseError> {
        let start = self.peek().span.start;
        if self.eat_sym(Sym::Lt) {
            self.skip_balanced_angle()?;
        }
        self.expect_sym(Sym::LParen)?;
        let mut params = Vec::new();
        let mut is_vararg = false;
        let mut vararg_ty = None;
        if !self.check_sym(Sym::RParen) {
            loop {
                if self.check_sym(Sym::Ellipsis) {
                    self.advance();
                    is_vararg = true;
                    if self.eat_sym(Sym::Colon) {
                        vararg_ty = Some(self.take_type_text()?);
                    }
                    break;
                }
                let (name, span) = self.take_name()?;
                let ty = if self.eat_sym(Sym::Colon) { Some(self.take_type_text()?) } else { None };
                params.push(Param { name, ty, span });
                if !self.eat_sym(Sym::Comma) {
                    break;
                }
            }
        }
        self.expect_sym(Sym::RParen)?;
        let return_type = if self.eat_sym(Sym::Colon) { Some(self.take_type_text()?) } else { None };
        let body = self.parse_block(Stop::End)?;
        self.expect_kw(Keyword::End)?;
        let end = self.prev_end() as u32;
        Ok(FuncBody {
            params,
            is_vararg,
            vararg_ty,
            return_type,
            body,
            span: Span { start, end: end.max(start) },
        })
    }

    // -- expressions -------------------------------------------------------

    fn parse_expr_list(&mut self) -> Result<Vec<Expr>, ParseError> {
        let mut out = vec![self.parse_expr()?];
        while self.eat_sym(Sym::Comma) {
            out.push(self.parse_expr()?);
        }
        Ok(out)
    }

    pub fn parse_expr(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let r = self.parse_binary(0);
        self.leave();
        r
    }

    fn parse_binary(&mut self, min_prec: u8) -> Result<Expr, ParseError> {
        let mut lhs = self.parse_unary()?;
        loop {
            let Some((op, prec, right)) = bin_op(&self.peek().kind) else {
                break;
            };
            if prec < min_prec {
                break;
            }
            self.advance();
            let next_min = if right { prec } else { prec + 1 };
            // Operator chains recurse even though they add no bracket. Count
            // them so a long concatenation cannot exhaust the host stack
            // before the syntactic nesting guard fires.
            self.enter()?;
            let rhs = self.parse_binary(next_min);
            self.leave();
            let rhs = rhs?;
            let span = lhs.span.join(rhs.span);
            lhs = Expr::new(ExprKind::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs) }, span);
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, ParseError> {
        let op = match &self.peek().kind {
            TokenKind::Kw(Keyword::Not) => Some(UnOp::Not),
            TokenKind::Sym(Sym::Minus) => Some(UnOp::Neg),
            TokenKind::Sym(Sym::Hash) => Some(UnOp::Len),
            TokenKind::Sym(Sym::Tilde) => Some(UnOp::BNot),
            _ => None,
        };
        if let Some(op) = op {
            let start = self.advance().span.start;
            // Unary operators recurse through the precedence chain without a
            // bracket, so they have to consume the same depth budget.
            self.enter()?;
            let operand = self.parse_binary(11);
            self.leave();
            let operand = operand?;
            let span = Span::new(start as usize, operand.span.end as usize);
            return Ok(Expr::new(ExprKind::Unary { op, operand: Box::new(operand) }, span));
        }
        self.parse_suffixed()
    }

    fn parse_suffixed(&mut self) -> Result<Expr, ParseError> {
        let mut expr = self.parse_primary()?;
        // Lua and Luau apply an index, field, method or call suffix only to a
        // name or a parenthesised expression (and to a chain already built
        // from one). A table constructor, function literal, string, number or
        // if-expression has to be parenthesised first. Without this boundary a
        // function literal's `end` swallowed the next statement:
        // `end (x)[1] = 2` parsed as a call on the closure and failed at `=`.
        let mut suffixable = matches!(&expr.kind, ExprKind::Name(_) | ExprKind::Paren(_));
        loop {
            // A type assertion is not a suffix in the same sense: Luau allows
            // it on an arbitrary expression (`{1} :: any`, `1 :: number`),
            // while a call after it still needs parentheses.
            if let TokenKind::Sym(Sym::DoubleColon) = self.peek().kind.clone() {
                if self.newline_before_current() || self.looks_like_label_definition() {
                    break;
                }
                self.advance();
                let ty = self.take_type_text()?;
                let span = Span::new(expr.span.start as usize, self.prev_end());
                expr = Expr::new(ExprKind::TypeAssert { expr: Box::new(expr), ty }, span);
                suffixable = false;
                continue;
            }
            if !suffixable {
                break;
            }
            match self.peek().kind.clone() {
                TokenKind::Sym(Sym::Dot) => {
                    self.advance();
                    let (name, _) = self.take_name()?;
                    let span = Span::new(expr.span.start as usize, self.prev_end());
                    expr = Expr::new(ExprKind::Field { obj: Box::new(expr), name }, span);
                }
                TokenKind::Sym(Sym::LBracket) => {
                    self.advance();
                    let key = self.parse_expr()?;
                    self.expect_sym(Sym::RBracket)?;
                    let span = Span::new(expr.span.start as usize, self.prev_end());
                    expr = Expr::new(ExprKind::Index { obj: Box::new(expr), key: Box::new(key) }, span);
                }
                TokenKind::Sym(Sym::Colon) => {
                    self.advance();
                    let (name, _) = self.take_name()?;
                    let args = self.parse_call_args()?;
                    let span = Span::new(expr.span.start as usize, self.prev_end());
                    expr = Expr::new(
                        ExprKind::Call { func: Box::new(expr), args, method: Some(name) },
                        span,
                    );
                }
                TokenKind::Sym(Sym::LParen) | TokenKind::Sym(Sym::LBrace) | TokenKind::Str(_) | TokenKind::Interp(_) => {
                    let args = self.parse_call_args()?;
                    let span = Span::new(expr.span.start as usize, self.prev_end());
                    expr = Expr::new(ExprKind::Call { func: Box::new(expr), args, method: None }, span);
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    /// A Lua label is written ::name::. When that shape follows an
    /// expression on the same line, it starts a new statement; only Luau type
    /// assertions with a different type shape continue the expression.
    fn looks_like_label_definition(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Sym(Sym::DoubleColon))
            && contextual_name(&self.peek_at(1).kind).is_some()
            && matches!(self.peek_at(2).kind, TokenKind::Sym(Sym::DoubleColon))
    }

    fn newline_before_current(&self) -> bool {
        let start = self.peek().span.start as usize;
        let end = self.prev_end().min(start);
        if end >= start {
            return false;
        }
        self.src[end..start].bytes().any(|b| b == b'\n' || b == b'\r')
    }

    fn parse_call_args(&mut self) -> Result<Vec<Expr>, ParseError> {
        match self.peek().kind.clone() {
            TokenKind::Sym(Sym::LParen) => {
                self.advance();
                let args = if self.check_sym(Sym::RParen) { Vec::new() } else { self.parse_expr_list()? };
                self.expect_sym(Sym::RParen)?;
                Ok(args)
            }
            TokenKind::Sym(Sym::LBrace) => Ok(vec![self.parse_table()?]),
            TokenKind::Str(bytes) => {
                let span = self.advance().span;
                Ok(vec![Expr::new(ExprKind::Str(bytes), span)])
            }
            TokenKind::Interp(_) => {
                let span = self.peek().span;
                Ok(vec![self.parse_interp(span)?])
            }
            _ => Err(self.error_here("function arguments expected")),
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let result = self.parse_primary_inner();
        self.leave();
        result
    }

    fn parse_primary_inner(&mut self) -> Result<Expr, ParseError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Kw(Keyword::Nil) => {
                self.advance();
                Ok(Expr::new(ExprKind::Nil, tok.span))
            }
            TokenKind::Kw(Keyword::True) => {
                self.advance();
                Ok(Expr::new(ExprKind::Bool(true), tok.span))
            }
            TokenKind::Kw(Keyword::False) => {
                self.advance();
                Ok(Expr::new(ExprKind::Bool(false), tok.span))
            }
            TokenKind::Kw(Keyword::Function) => {
                self.advance();
                let body = self.parse_func_body()?;
                let span = Span::new(tok.span.start as usize, self.prev_end());
                Ok(Expr::new(ExprKind::Closure(body), span))
            }
            TokenKind::Kw(Keyword::If) => self.parse_if_expr(),
            TokenKind::Number(n) => {
                self.advance();
                Ok(Expr::new(
            ExprKind::Number { value: n.value, int_value: n.int_value, raw: n.raw, is_int: n.is_int },
            tok.span,
        ))
            }
            TokenKind::Str(bytes) => {
                self.advance();
                Ok(Expr::new(ExprKind::Str(bytes), tok.span))
            }
            TokenKind::Interp(_) => {
                let span = tok.span;
                self.parse_interp(span)
            }
            TokenKind::Name(name) => {
                self.advance();
                Ok(Expr::new(ExprKind::Name(name), tok.span))
            }
            TokenKind::Kw(Keyword::Continue) | TokenKind::Kw(Keyword::Goto) => {
                let name = contextual_name(&tok.kind).unwrap_or_default().to_string();
                self.advance();
                Ok(Expr::new(ExprKind::Name(name), tok.span))
            }
            TokenKind::Sym(Sym::Ellipsis) => {
                self.advance();
                Ok(Expr::new(ExprKind::Vararg, tok.span))
            }
            TokenKind::Sym(Sym::LBrace) => self.parse_table(),
            TokenKind::Sym(Sym::LParen) => {
                self.advance();
                let inner = self.parse_expr()?;
                self.expect_sym(Sym::RParen)?;
                let span = Span::new(tok.span.start as usize, self.prev_end());
                Ok(Expr::new(ExprKind::Paren(Box::new(inner)), span))
            }
            TokenKind::Kw(Keyword::Not) => Err(self.error_here("unexpected 'not'")),
            _ => Err(self.error_here(format!("unexpected {} in expression", tok.describe()))),
        }
    }

    fn parse_if_expr(&mut self) -> Result<Expr, ParseError> {
        let start = self.advance().span.start;
        self.parse_if_expr_tail(start)
    }

    /// Parse the part of an if-expression after `if`. An `elseif` branch has
    /// the same shape, so the chain is built recursively; every nested node
    /// keeps the span of the whole expression.
    fn parse_if_expr_tail(&mut self, start: u32) -> Result<Expr, ParseError> {
        // Every branch nests one level deeper, so the chain shares the
        // general nesting budget instead of recursing without a bound.
        self.enter()?;
        let cond = self.parse_expr()?;
        self.expect_kw(Keyword::Then)?;
        let then_body = self.parse_expr()?;
        let else_body = if self.eat_kw(Keyword::Elseif) {
            self.parse_if_expr_tail(start)?
        } else {
            self.expect_kw(Keyword::Else)?;
            self.parse_expr()?
        };
        self.leave();
        let span = Span::new(start as usize, self.prev_end());
        Ok(Expr::new(
            ExprKind::IfExpr {
                cond: Box::new(cond),
                then_body: Box::new(then_body),
                else_body: Box::new(else_body),
            },
            span,
        ))
    }

    fn parse_table(&mut self) -> Result<Expr, ParseError> {
        let start = self.expect_sym(Sym::LBrace)?.span.start;
        let mut fields = Vec::new();
        while !self.check_sym(Sym::RBrace) {
            if self.check_sym(Sym::LBracket) {
                self.advance();
                let key = self.parse_expr()?;
                self.expect_sym(Sym::RBracket)?;
                self.expect_sym(Sym::Eq)?;
                let value = self.parse_expr()?;
                fields.push(TableField::Indexed { key, value });
            } else if let Some(name) = contextual_name(&self.peek().kind).map(str::to_string) {
                if matches!(self.peek_at(1).kind, TokenKind::Sym(Sym::Eq)) {
                    self.advance();
                    self.advance();
                    let value = self.parse_expr()?;
                    fields.push(TableField::Named { name, value });
                } else {
                    let value = self.parse_expr()?;
                    fields.push(TableField::Value(value));
                }
            } else {
                let value = self.parse_expr()?;
                fields.push(TableField::Value(value));
            }
            if !self.eat_sym(Sym::Comma) && !self.eat_sym(Sym::Semicolon) {
                break;
            }
        }
        self.expect_sym(Sym::RBrace)?;
        let span = Span::new(start as usize, self.prev_end());
        Ok(Expr::new(ExprKind::Table { fields }, span))
    }

    fn parse_interp(&mut self, span: Span) -> Result<Expr, ParseError> {
        let tok = self.advance();
        let TokenKind::Interp(parts) = tok.kind else {
            return Err(ParseError::new(self.src, span, "expected interpolated string"));
        };
        let mut out = Vec::new();
        for part in parts {
            match part {
                InterpPart::Str(s) => out.push(InterpPartAst::Str(s)),
                InterpPart::Expr(raw, pspan) => {
                    let parsed = Parser::new(&raw).parse_expression_only().map_err(|e| {
                        ParseError::new(self.src, pspan, format!("invalid expression in interpolated string: {}", e.message))
                    })?;
                    out.push(InterpPartAst::Expr(parsed));
                }
            }
        }
        Ok(Expr::new(ExprKind::Interp { parts: out }, span))
    }

    // -- Luau type annotations --------------------------------------------

    fn take_type_text(&mut self) -> Result<String, ParseError> {
        let start = self.peek().span.start as usize;
        self.parse_type()?;
        let end = self.prev_end();
        if end <= start {
            return Err(self.error_here("expected a type"));
        }
        Ok(self.src[start..end].trim().to_string())
    }

    fn parse_type(&mut self) -> Result<(), ParseError> {
        self.enter()?;
        let r = self.parse_type_union();
        self.leave();
        r
    }

    fn parse_type_union(&mut self) -> Result<(), ParseError> {
        self.parse_type_intersection()?;
        while self.eat_sym(Sym::Pipe) {
            self.parse_type_intersection()?;
        }
        Ok(())
    }

    fn parse_type_intersection(&mut self) -> Result<(), ParseError> {
        self.parse_type_suffix()?;
        while self.eat_sym(Sym::Amp) {
            self.parse_type_suffix()?;
        }
        Ok(())
    }

    fn parse_type_suffix(&mut self) -> Result<(), ParseError> {
        self.parse_type_primary()?;
        loop {
            // Luau type packs: `T...`, `(T, U)...`.
            if self.eat_sym(Sym::Ellipsis) {
                continue;
            }
            if self.eat_sym(Sym::Question) {
                continue;
            }
            if self.eat_sym(Sym::Tilde) {
                self.parse_type_primary()?;
                continue;
            }
            if self.eat_sym(Sym::Arrow) {
                self.parse_type_primary()?;
                continue;
            }
            break;
        }
        Ok(())
    }

    fn parse_type_primary(&mut self) -> Result<(), ParseError> {
        self.enter()?;
        let result = self.parse_type_primary_inner();
        self.leave();
        result
    }

    fn parse_type_primary_inner(&mut self) -> Result<(), ParseError> {
        let tok = self.peek().clone();
        match &tok.kind {
            TokenKind::Name(name) => {
                let name = name.clone();
                self.advance();
                if name == "typeof" && self.check_sym(Sym::LParen) {
                    self.advance();
                    self.skip_balanced_paren()?;
                } else {
                    while self.eat_sym(Sym::Dot) {
                        self.take_name()?;
                    }
                    if self.check_sym(Sym::Lt) {
                        self.advance();
                        self.skip_balanced_angle()?;
                    }
                }
                Ok(())
            }
            TokenKind::Kw(Keyword::Nil)
            | TokenKind::Kw(Keyword::True)
            | TokenKind::Kw(Keyword::False)
            | TokenKind::Str(_)
            | TokenKind::Number(_) => {
                self.advance();
                Ok(())
            }
            TokenKind::Sym(Sym::LBrace) => {
                self.advance();
                self.skip_balanced_brace()?;
                Ok(())
            }
            TokenKind::Sym(Sym::LParen) => {
                self.advance();
                if self.eat_sym(Sym::RParen) {
                    if self.eat_sym(Sym::Arrow) {
                        self.parse_type_suffix()?;
                    }
                    return Ok(());
                }
                loop {
                    self.parse_type()?;
                    if !self.eat_sym(Sym::Comma) {
                        break;
                    }
                }
                self.expect_sym(Sym::RParen)?;
                if self.eat_sym(Sym::Arrow) {
                    self.parse_type_suffix()?;
                }
                Ok(())
            }
            TokenKind::Sym(Sym::Ellipsis) => {
                self.advance();
                if self.check_name() {
                    self.advance();
                }
                Ok(())
            }
            TokenKind::Sym(Sym::Lt) => {
                self.advance();
                self.skip_balanced_angle()?;
                if self.check_sym(Sym::LParen) {
                    self.parse_type_primary()?;
                }
                Ok(())
            }
            TokenKind::Sym(Sym::LBracket) => {
                self.advance();
                self.skip_balanced_brace()?;
                Ok(())
            }
            _ => Err(self.error_here(format!("expected a type but found {}", tok.describe()))),
        }
    }

    fn skip_balanced_paren(&mut self) -> Result<(), ParseError> {
        let mut depth = 1i32;
        while depth > 0 {
            match self.advance().kind {
                TokenKind::Sym(Sym::LParen) => depth += 1,
                TokenKind::Sym(Sym::RParen) => depth -= 1,
                TokenKind::Eof => return Err(self.error_here("unbalanced parentheses")),
                _ => {}
            }
        }
        Ok(())
    }

    fn skip_balanced_brace(&mut self) -> Result<(), ParseError> {
        let mut depth = 1i32;
        while depth > 0 {
            match self.advance().kind {
                TokenKind::Sym(Sym::LBrace) => depth += 1,
                TokenKind::Sym(Sym::RBrace) => depth -= 1,
                TokenKind::Eof => return Err(self.error_here("unbalanced braces")),
                _ => {}
            }
        }
        Ok(())
    }

    fn skip_balanced_angle(&mut self) -> Result<(), ParseError> {
        let mut depth = 1i32;
        while depth > 0 {
            match self.advance().kind {
                TokenKind::Sym(Sym::Lt) => depth += 1,
                TokenKind::Sym(Sym::Gt) => depth -= 1,
                TokenKind::Sym(Sym::Shr) => depth -= 2,
                TokenKind::Sym(Sym::GtEq) => depth -= 1,
                TokenKind::Eof => return Err(self.error_here("unbalanced angle brackets")),
                _ => {}
            }
        }
        Ok(())
    }
}

fn is_assignable(e: &Expr) -> bool {
    // The target itself must be a name, a field or an index; its base may be
    // any prefix expression (`f().x = 1`). A parenthesized or type-asserted
    // value is not a target: both Lua and Luau reject `(x) = 1` and
    // `t.a :: any = 1`, while `(t.a :: any)[1] = 1` is an index whose base is
    // the assertion and stays valid.
    matches!(&e.kind, ExprKind::Name(_) | ExprKind::Index { .. } | ExprKind::Field { .. })
}

fn compound_op(kind: &TokenKind) -> Option<(BinOp, Sym)> {
    let sym = match kind {
        TokenKind::Sym(s) => *s,
        _ => return None,
    };
    Some(match sym {
        Sym::PlusEq => (BinOp::Add, sym),
        Sym::MinusEq => (BinOp::Sub, sym),
        Sym::StarEq => (BinOp::Mul, sym),
        Sym::SlashEq => (BinOp::Div, sym),
        Sym::SlashSlashEq => (BinOp::IDiv, sym),
        Sym::PercentEq => (BinOp::Mod, sym),
        Sym::CaretEq => (BinOp::Pow, sym),
        Sym::ConcatEq => (BinOp::Concat, sym),
        Sym::AmpEq => (BinOp::BAnd, sym),
        Sym::PipeEq => (BinOp::BOr, sym),
        Sym::ShlEq => (BinOp::Shl, sym),
        Sym::ShrEq => (BinOp::Shr, sym),
        _ => return None,
    })
}

fn bin_op(kind: &TokenKind) -> Option<(BinOp, u8, bool)> {
    let op = match kind {
        TokenKind::Kw(Keyword::And) => BinOp::And,
        TokenKind::Kw(Keyword::Or) => BinOp::Or,
        TokenKind::Sym(Sym::Plus) => BinOp::Add,
        TokenKind::Sym(Sym::Minus) => BinOp::Sub,
        TokenKind::Sym(Sym::Star) => BinOp::Mul,
        TokenKind::Sym(Sym::Slash) => BinOp::Div,
        TokenKind::Sym(Sym::SlashSlash) => BinOp::IDiv,
        TokenKind::Sym(Sym::Percent) => BinOp::Mod,
        TokenKind::Sym(Sym::Caret) => BinOp::Pow,
        TokenKind::Sym(Sym::DotDot) => BinOp::Concat,
        TokenKind::Sym(Sym::EqEq) => BinOp::Eq,
        TokenKind::Sym(Sym::NotEq) => BinOp::Ne,
        TokenKind::Sym(Sym::Lt) => BinOp::Lt,
        TokenKind::Sym(Sym::LtEq) => BinOp::Le,
        TokenKind::Sym(Sym::Gt) => BinOp::Gt,
        TokenKind::Sym(Sym::GtEq) => BinOp::Ge,
        TokenKind::Sym(Sym::Amp) => BinOp::BAnd,
        TokenKind::Sym(Sym::Pipe) => BinOp::BOr,
        TokenKind::Sym(Sym::Tilde) => BinOp::BXor,
        TokenKind::Sym(Sym::Shl) => BinOp::Shl,
        TokenKind::Sym(Sym::Shr) => BinOp::Shr,
        _ => return None,
    };
    Some((op, op.precedence(), op.is_right_assoc()))
}

/// Names that are keywords only in some dialects of the union grammar.
fn contextual_name(kind: &TokenKind) -> Option<&str> {
    match kind {
        TokenKind::Name(n) => Some(n.as_str()),
        TokenKind::Kw(Keyword::Continue) => Some("continue"),
        TokenKind::Kw(Keyword::Goto) => Some("goto"),
        _ => None,
    }
}
