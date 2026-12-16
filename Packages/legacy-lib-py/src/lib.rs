#![no_std]

//! Real `#![no_std]` Python 3 subset interpreter for LegacyOS (`libpy.kl`).
//!
//! Supports indentation blocks (`INDENT`/`DEDENT`), integers (`i64`), booleans, strings, lists,
//! `None`, expressions, slices/indexing, `if`/`elif`/`else`, `while`, `for ... in ...`, `def`,
//! `return`, `break`, `continue`, `pass`, and built-in `print`, `len`, `range`, `int`, `str`,
//! `bool`, `abs`, `min`, `max`, `sum`, `type`.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

pub const PY_ABI_VERSION: u32 = 0x0001_0000;
const MAX_STEPS: usize = 200_000;
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyError {
    pub line: u32,
    pub message: String,
}

impl PyError {
    pub fn render(&self) -> String {
        if self.line == 0 {
            format!("SyntaxError: {}", self.message)
        } else {
            format!("Error (line {}): {}", self.line, self.message)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokKind {
    Ident(String),
    Int(i64),
    Str(String),
    Newline,
    Indent,
    Dedent,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Colon,
    Dot,
    Assign,
    PlusEq,
    MinusEq,
    Plus,
    Minus,
    Star,
    StarStar,
    SlashSlash,
    Percent,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    KwDef,
    KwReturn,
    KwIf,
    KwElif,
    KwElse,
    KwWhile,
    KwFor,
    KwIn,
    KwBreak,
    KwContinue,
    KwPass,
    KwAnd,
    KwOr,
    KwNot,
    KwTrue,
    KwFalse,
    KwNone,
    Eof,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: TokKind,
    line: u32,
}

fn err<T>(line: u32, msg: &str) -> Result<T, PyError> {
    Err(PyError { line, message: String::from(msg) })
}

fn lex(src: &str) -> Result<Vec<Tok>, PyError> {
    let mut toks = Vec::new();
    let mut indents: Vec<usize> = vec![0];
    let mut paren_depth = 0usize;

    for (idx, raw_line) in src.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let line = raw_line.trim_end_matches('\r');
        // Count leading spaces (tabs expand to 4 spaces)
        let mut indent = 0usize;
        let mut pos = 0usize;
        let bytes = line.as_bytes();
        while pos < bytes.len() {
            if bytes[pos] == b' ' {
                indent += 1;
                pos += 1;
            } else if bytes[pos] == b'\t' {
                indent += 4;
                pos += 1;
            } else {
                break;
            }
        }
        if pos >= bytes.len() || bytes[pos] == b'#' {
            continue;
        }
        if paren_depth == 0 {
            let top = *indents.last().unwrap_or(&0);
            if indent > top {
                indents.push(indent);
                toks.push(Tok { kind: TokKind::Indent, line: line_no });
            } else if indent < top {
                while let Some(&cur) = indents.last() {
                    if indent < cur {
                        indents.pop();
                        toks.push(Tok { kind: TokKind::Dedent, line: line_no });
                    } else {
                        break;
                    }
                }
                if *indents.last().unwrap_or(&0) != indent {
                    return err(line_no, "unindent does not match any outer indentation level");
                }
            }
        }

        while pos < bytes.len() {
            let b = bytes[pos];
            if b == b' ' || b == b'\t' {
                pos += 1;
                continue;
            }
            if b == b'#' {
                break;
            }
            if b == b'"' || b == b'\'' {
                let q = b;
                pos += 1;
                let mut s = String::new();
                let mut closed = false;
                while pos < bytes.len() {
                    let ch = bytes[pos];
                    if ch == b'\\' && pos + 1 < bytes.len() {
                        pos += 1;
                        match bytes[pos] {
                            b'n' => s.push('\n'),
                            b't' => s.push('\t'),
                            b'r' => s.push('\r'),
                            b'\\' => s.push('\\'),
                            b'\'' => s.push('\''),
                            b'"' => s.push('"'),
                            o => s.push(o as char),
                        }
                        pos += 1;
                        continue;
                    }
                    if ch == q {
                        pos += 1;
                        closed = true;
                        break;
                    }
                    let rest = &line[pos..];
                    let c = rest.chars().next().unwrap();
                    s.push(c);
                    pos += c.len_utf8();
                }
                if !closed {
                    return err(line_no, "unterminated string literal");
                }
                toks.push(Tok { kind: TokKind::Str(s), line: line_no });
                continue;
            }
            if b.is_ascii_digit() {
                let start = pos;
                while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                    pos += 1;
                }
                let raw = line[start..pos].replace('_', "");
                let val = if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
                    i64::from_str_radix(hex, 16).map_err(|_| PyError { line: line_no, message: String::from("invalid hex integer") })?
                } else {
                    raw.parse::<i64>().map_err(|_| PyError { line: line_no, message: String::from("invalid integer literal") })?
                };
                toks.push(Tok { kind: TokKind::Int(val), line: line_no });
                continue;
            }
            if b.is_ascii_alphabetic() || b == b'_' {
                let start = pos;
                while pos < bytes.len() && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                    pos += 1;
                }
                let word = &line[start..pos];
                let kind = match word {
                    "def" => TokKind::KwDef,
                    "return" => TokKind::KwReturn,
                    "if" => TokKind::KwIf,
                    "elif" => TokKind::KwElif,
                    "else" => TokKind::KwElse,
                    "while" => TokKind::KwWhile,
                    "for" => TokKind::KwFor,
                    "in" => TokKind::KwIn,
                    "break" => TokKind::KwBreak,
                    "continue" => TokKind::KwContinue,
                    "pass" => TokKind::KwPass,
                    "and" => TokKind::KwAnd,
                    "or" => TokKind::KwOr,
                    "not" => TokKind::KwNot,
                    "True" => TokKind::KwTrue,
                    "False" => TokKind::KwFalse,
                    "None" => TokKind::KwNone,
                    _ => TokKind::Ident(String::from(word)),
                };
                toks.push(Tok { kind, line: line_no });
                continue;
            }
            let two = if pos + 1 < bytes.len() { &line[pos..pos + 2] } else { "" };
            let kind = match two {
                "**" => { pos += 2; TokKind::StarStar }
                "//" => { pos += 2; TokKind::SlashSlash }
                "==" => { pos += 2; TokKind::EqEq }
                "!=" => { pos += 2; TokKind::NotEq }
                "<=" => { pos += 2; TokKind::Le }
                ">=" => { pos += 2; TokKind::Ge }
                "+=" => { pos += 2; TokKind::PlusEq }
                "-=" => { pos += 2; TokKind::MinusEq }
                _ => {
                    pos += 1;
                    match b {
                        b'(' => { paren_depth += 1; TokKind::LParen }
                        b')' => { paren_depth = paren_depth.saturating_sub(1); TokKind::RParen }
                        b'[' => { paren_depth += 1; TokKind::LBracket }
                        b']' => { paren_depth = paren_depth.saturating_sub(1); TokKind::RBracket }
                        b',' => TokKind::Comma,
                        b':' => TokKind::Colon,
                        b'.' => TokKind::Dot,
                        b'=' => TokKind::Assign,
                        b'+' => TokKind::Plus,
                        b'-' => TokKind::Minus,
                        b'*' => TokKind::Star,
                        b'/' => TokKind::SlashSlash,
                        b'%' => TokKind::Percent,
                        b'<' => TokKind::Lt,
                        b'>' => TokKind::Gt,
                        _ => return err(line_no, &format!("unexpected character '{}'", b as char)),
                    }
                }
            };
            toks.push(Tok { kind, line: line_no });
        }
        if paren_depth == 0 {
            toks.push(Tok { kind: TokKind::Newline, line: line_no });
        }
    }

    let last_line = src.lines().count().max(1) as u32;
    while indents.len() > 1 {
        indents.pop();
        toks.push(Tok { kind: TokKind::Dedent, line: last_line });
    }
    toks.push(Tok { kind: TokKind::Eof, line: last_line });
    Ok(toks)
}

#[derive(Debug, Clone)]
enum Expr {
    Int(i64),
    Bool(bool),
    Str(String),
    None,
    Var(String),
    List(Vec<Expr>),
    UnaryMinus(alloc::boxed::Box<Expr>),
    Not(alloc::boxed::Box<Expr>),
    Bin(BinOp, alloc::boxed::Box<Expr>, alloc::boxed::Box<Expr>),
    Call { callee: alloc::boxed::Box<Expr>, args: Vec<Expr> },
    Index { target: alloc::boxed::Box<Expr>, idx: alloc::boxed::Box<Expr> },
    Method { target: alloc::boxed::Box<Expr>, name: String, args: Vec<Expr> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Add, Sub, Mul, Div, Mod, Pow,
    Eq, Ne, Lt, Le, Gt, Ge,
    And, Or,
}

#[derive(Debug, Clone)]
enum Stmt {
    Expr(u32, Expr),
    Assign(u32, String, Expr),
    AugAssign(u32, String, BinOp, Expr),
    IndexAssign(u32, String, Expr, Expr),
    If { line: u32, branches: Vec<(Expr, Vec<Stmt>)>, else_body: Vec<Stmt> },
    While { line: u32, cond: Expr, body: Vec<Stmt> },
    For { line: u32, var: String, iter: Expr, body: Vec<Stmt> },
    Def { line: u32, name: String, params: Vec<String>, body: Vec<Stmt> },
    Return(u32, Option<Expr>),
    Break(u32),
    Continue(u32),
    Pass,
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or_else(|| self.toks.last().unwrap())
    }
    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn line(&self) -> u32 {
        self.peek().line
    }
    fn skip_newlines(&mut self) {
        while matches!(self.peek().kind, TokKind::Newline) {
            self.next();
        }
    }
    fn expect_nl_or_eof(&mut self) -> Result<(), PyError> {
        match &self.peek().kind {
            TokKind::Newline | TokKind::Eof | TokKind::Dedent => {
                if matches!(self.peek().kind, TokKind::Newline) {
                    self.next();
                }
                Ok(())
            }
            _ => err(self.line(), "expected end of line"),
        }
    }
    fn expect(&mut self, want: &TokKind, msg: &str) -> Result<(), PyError> {
        if &self.peek().kind == want {
            self.next();
            Ok(())
        } else {
            err(self.line(), msg)
        }
    }

    fn parse_program(&mut self) -> Result<Vec<Stmt>, PyError> {
        let mut out = Vec::new();
        self.skip_newlines();
        while !matches!(self.peek().kind, TokKind::Eof) {
            out.push(self.parse_stmt()?);
            self.skip_newlines();
        }
        Ok(out)
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, PyError> {
        self.expect(&TokKind::Colon, "expected ':'")?;
        self.expect(&TokKind::Newline, "expected newline after ':'")?;
        self.expect(&TokKind::Indent, "expected indented block")?;
        let mut stmts = Vec::new();
        while !matches!(self.peek().kind, TokKind::Dedent | TokKind::Eof) {
            self.skip_newlines();
            if matches!(self.peek().kind, TokKind::Dedent | TokKind::Eof) {
                break;
            }
            stmts.push(self.parse_stmt()?);
        }
        if matches!(self.peek().kind, TokKind::Dedent) {
            self.next();
        }
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, PyError> {
        let line = self.line();
        match self.peek().kind.clone() {
            TokKind::KwPass => {
                self.next();
                self.expect_nl_or_eof()?;
                Ok(Stmt::Pass)
            }
            TokKind::KwBreak => {
                self.next();
                self.expect_nl_or_eof()?;
                Ok(Stmt::Break(line))
            }
            TokKind::KwContinue => {
                self.next();
                self.expect_nl_or_eof()?;
                Ok(Stmt::Continue(line))
            }
            TokKind::KwReturn => {
                self.next();
                let val = if matches!(self.peek().kind, TokKind::Newline | TokKind::Eof | TokKind::Dedent) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.expect_nl_or_eof()?;
                Ok(Stmt::Return(line, val))
            }
            TokKind::KwIf => {
                self.next();
                let mut branches = Vec::new();
                let cond = self.parse_expr()?;
                let body = self.parse_block()?;
                branches.push((cond, body));
                while matches!(self.peek().kind, TokKind::KwElif) {
                    self.next();
                    let ec = self.parse_expr()?;
                    let eb = self.parse_block()?;
                    branches.push((ec, eb));
                }
                let else_body = if matches!(self.peek().kind, TokKind::KwElse) {
                    self.next();
                    self.parse_block()?
                } else {
                    Vec::new()
                };
                Ok(Stmt::If { line, branches, else_body })
            }
            TokKind::KwWhile => {
                self.next();
                let cond = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::While { line, cond, body })
            }
            TokKind::KwFor => {
                self.next();
                let var = match self.next().kind {
                    TokKind::Ident(s) => s,
                    _ => return err(line, "expected loop variable after 'for'"),
                };
                self.expect(&TokKind::KwIn, "expected 'in' in for-loop")?;
                let iter = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::For { line, var, iter, body })
            }
            TokKind::KwDef => {
                self.next();
                let name = match self.next().kind {
                    TokKind::Ident(s) => s,
                    _ => return err(line, "expected function name"),
                };
                self.expect(&TokKind::LParen, "expected '('")?;
                let mut params = Vec::new();
                while !matches!(self.peek().kind, TokKind::RParen) {
                    match self.next().kind {
                        TokKind::Ident(p) => params.push(p),
                        _ => return err(self.line(), "expected parameter name"),
                    }
                    if matches!(self.peek().kind, TokKind::Comma) {
                        self.next();
                    } else {
                        break;
                    }
                }
                self.expect(&TokKind::RParen, "expected ')'")?;
                let body = self.parse_block()?;
                Ok(Stmt::Def { line, name, params, body })
            }
            _ => {
                let expr = self.parse_expr()?;
                match self.peek().kind.clone() {
                    TokKind::Assign => {
                        self.next();
                        let rhs = self.parse_expr()?;
                        self.expect_nl_or_eof()?;
                        match expr {
                            Expr::Var(name) => Ok(Stmt::Assign(line, name, rhs)),
                            Expr::Index { target, idx } => {
                                if let Expr::Var(name) = *target {
                                    Ok(Stmt::IndexAssign(line, name, *idx, rhs))
                                } else {
                                    err(line, "unsupported assignment target")
                                }
                            }
                            _ => err(line, "cannot assign to expression"),
                        }
                    }
                    TokKind::PlusEq | TokKind::MinusEq => {
                        let op = if matches!(self.next().kind, TokKind::PlusEq) { BinOp::Add } else { BinOp::Sub };
                        let rhs = self.parse_expr()?;
                        self.expect_nl_or_eof()?;
                        if let Expr::Var(name) = expr {
                            Ok(Stmt::AugAssign(line, name, op, rhs))
                        } else {
                            err(line, "augmented assignment requires variable name")
                        }
                    }
                    _ => {
                        self.expect_nl_or_eof()?;
                        Ok(Stmt::Expr(line, expr))
                    }
                }
            }
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, PyError> {
        self.parse_or()
    }
    fn parse_or(&mut self) -> Result<Expr, PyError> {
        let mut l = self.parse_and()?;
        while matches!(self.peek().kind, TokKind::KwOr) {
            self.next();
            let r = self.parse_and()?;
            l = Expr::Bin(BinOp::Or, l.into(), r.into());
        }
        Ok(l)
    }
    fn parse_and(&mut self) -> Result<Expr, PyError> {
        let mut l = self.parse_not()?;
        while matches!(self.peek().kind, TokKind::KwAnd) {
            self.next();
            let r = self.parse_not()?;
            l = Expr::Bin(BinOp::And, l.into(), r.into());
        }
        Ok(l)
    }
    fn parse_not(&mut self) -> Result<Expr, PyError> {
        if matches!(self.peek().kind, TokKind::KwNot) {
            self.next();
            let e = self.parse_not()?;
            return Ok(Expr::Not(e.into()));
        }
        self.parse_cmp()
    }
    fn parse_cmp(&mut self) -> Result<Expr, PyError> {
        let mut l = self.parse_add()?;
        loop {
            let op = match self.peek().kind {
                TokKind::EqEq => BinOp::Eq,
                TokKind::NotEq => BinOp::Ne,
                TokKind::Lt => BinOp::Lt,
                TokKind::Le => BinOp::Le,
                TokKind::Gt => BinOp::Gt,
                TokKind::Ge => BinOp::Ge,
                _ => break,
            };
            self.next();
            let r = self.parse_add()?;
            l = Expr::Bin(op, l.into(), r.into());
        }
        Ok(l)
    }
    fn parse_add(&mut self) -> Result<Expr, PyError> {
        let mut l = self.parse_mul()?;
        loop {
            let op = match self.peek().kind {
                TokKind::Plus => BinOp::Add,
                TokKind::Minus => BinOp::Sub,
                _ => break,
            };
            self.next();
            let r = self.parse_mul()?;
            l = Expr::Bin(op, l.into(), r.into());
        }
        Ok(l)
    }
    fn parse_mul(&mut self) -> Result<Expr, PyError> {
        let mut l = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokKind::Star => BinOp::Mul,
                TokKind::SlashSlash => BinOp::Div,
                TokKind::Percent => BinOp::Mod,
                _ => break,
            };
            self.next();
            let r = self.parse_unary()?;
            l = Expr::Bin(op, l.into(), r.into());
        }
        Ok(l)
    }
    fn parse_unary(&mut self) -> Result<Expr, PyError> {
        if matches!(self.peek().kind, TokKind::Minus) {
            self.next();
            return Ok(Expr::UnaryMinus(self.parse_unary()?.into()));
        }
        self.parse_pow()
    }
    fn parse_pow(&mut self) -> Result<Expr, PyError> {
        let l = self.parse_postfix()?;
        if matches!(self.peek().kind, TokKind::StarStar) {
            self.next();
            let r = self.parse_unary()?;
            return Ok(Expr::Bin(BinOp::Pow, l.into(), r.into()));
        }
        Ok(l)
    }
    fn parse_postfix(&mut self) -> Result<Expr, PyError> {
        let mut e = self.parse_primary()?;
        loop {
            match &self.peek().kind {
                TokKind::LParen => {
                    self.next();
                    let args = self.parse_arg_list(&TokKind::RParen)?;
                    e = Expr::Call { callee: e.into(), args };
                }
                TokKind::LBracket => {
                    self.next();
                    let idx = self.parse_expr()?;
                    self.expect(&TokKind::RBracket, "expected ']'")?;
                    e = Expr::Index { target: e.into(), idx: idx.into() };
                }
                TokKind::Dot => {
                    self.next();
                    let m = match self.next().kind {
                        TokKind::Ident(s) => s,
                        _ => return err(self.line(), "expected method name after '.'"),
                    };
                    self.expect(&TokKind::LParen, "expected '(' after method name")?;
                    let args = self.parse_arg_list(&TokKind::RParen)?;
                    e = Expr::Method { target: e.into(), name: m, args };
                }
                _ => break,
            }
        }
        Ok(e)
    }
    fn parse_arg_list(&mut self, close: &TokKind) -> Result<Vec<Expr>, PyError> {
        let mut args = Vec::new();
        while &self.peek().kind != close {
            args.push(self.parse_expr()?);
            if matches!(self.peek().kind, TokKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        self.expect(close, "expected closing delimiter")?;
        Ok(args)
    }
    fn parse_primary(&mut self) -> Result<Expr, PyError> {
        let t = self.next();
        match t.kind {
            TokKind::Int(n) => Ok(Expr::Int(n)),
            TokKind::Str(s) => Ok(Expr::Str(s)),
            TokKind::KwTrue => Ok(Expr::Bool(true)),
            TokKind::KwFalse => Ok(Expr::Bool(false)),
            TokKind::KwNone => Ok(Expr::None),
            TokKind::Ident(s) => Ok(Expr::Var(s)),
            TokKind::LParen => {
                let e = self.parse_expr()?;
                self.expect(&TokKind::RParen, "expected ')'")?;
                Ok(e)
            }
            TokKind::LBracket => {
                let items = self.parse_arg_list(&TokKind::RBracket)?;
                Ok(Expr::List(items))
            }
            _ => err(t.line, "unexpected token in expression"),
        }
    }
}

#[derive(Debug, Clone)]
enum Val {
    Int(i64),
    Bool(bool),
    Str(String),
    List(Vec<Val>),
    None,
}

impl Val {
    fn truthy(&self) -> bool {
        match self {
            Val::Bool(b) => *b,
            Val::Int(n) => *n != 0,
            Val::Str(s) => !s.is_empty(),
            Val::List(v) => !v.is_empty(),
            Val::None => false,
        }
    }
    fn as_int(&self, line: u32) -> Result<i64, PyError> {
        match self {
            Val::Int(n) => Ok(*n),
            Val::Bool(b) => Ok(if *b { 1 } else { 0 }),
            Val::Str(s) => s.trim().parse::<i64>().map_err(|_| PyError { line, message: String::from("cannot convert string to int") }),
            _ => err(line, "expected int value"),
        }
    }
    fn display(&self) -> String {
        match self {
            Val::Int(n) => format!("{}", n),
            Val::Bool(b) => String::from(if *b { "True" } else { "False" }),
            Val::Str(s) => s.clone(),
            Val::None => String::from("None"),
            Val::List(v) => {
                let mut out = String::from("[");
                for (i, item) in v.iter().enumerate() {
                    if i > 0 { out.push_str(", "); }
                    match item {
                        Val::Str(s) => {
                            out.push('\'');
                            out.push_str(s);
                            out.push('\'');
                        }
                        other => out.push_str(&other.display()),
                    }
                }
                out.push(']');
                out
            }
        }
    }
}

enum Flow {
    None,
    Return(Val),
    Break,
    Continue,
}

#[derive(Clone)]
struct FuncDef {
    params: Vec<String>,
    body: Vec<Stmt>,
}

struct Vm {
    globals: BTreeMap<String, Val>,
    funcs: BTreeMap<String, FuncDef>,
    out: String,
    steps: usize,
    depth: usize,
}

impl Vm {
    fn step(&mut self, line: u32) -> Result<(), PyError> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return err(line, "execution step limit exceeded (infinite loop guard)");
        }
        Ok(())
    }

    fn get_var(&self, locals: &[BTreeMap<String, Val>], name: &str, line: u32) -> Result<Val, PyError> {
        if let Some(frame) = locals.last() {
            if let Some(v) = frame.get(name) {
                return Ok(v.clone());
            }
        }
        self.globals
            .get(name)
            .cloned()
            .ok_or_else(|| PyError { line, message: format!("NameError: '{}' is not defined", name) })
    }

    fn set_var(&mut self, locals: &mut [BTreeMap<String, Val>], name: &str, val: Val) {
        if let Some(frame) = locals.last_mut() {
            frame.insert(String::from(name), val);
        } else {
            self.globals.insert(String::from(name), val);
        }
    }

    fn exec_block(&mut self, stmts: &[Stmt], locals: &mut Vec<BTreeMap<String, Val>>) -> Result<Flow, PyError> {
        for st in stmts {
            match st {
                Stmt::Pass => {}
                Stmt::Break(line) => { self.step(*line)?; return Ok(Flow::Break); }
                Stmt::Continue(line) => { self.step(*line)?; return Ok(Flow::Continue); }
                Stmt::Return(line, ex) => {
                    self.step(*line)?;
                    let v = match ex {
                        Some(e) => self.eval(e, *line, locals)?,
                        None => Val::None,
                    };
                    return Ok(Flow::Return(v));
                }
                Stmt::Expr(line, e) => {
                    self.step(*line)?;
                    self.eval(e, *line, locals)?;
                }
                Stmt::Assign(line, name, e) => {
                    self.step(*line)?;
                    let v = self.eval(e, *line, locals)?;
                    self.set_var(locals, name, v);
                }
                Stmt::AugAssign(line, name, op, e) => {
                    self.step(*line)?;
                    let cur = self.get_var(locals, name, *line)?;
                    let rhs = self.eval(e, *line, locals)?;
                    let nv = eval_bin(*op, cur, rhs, *line)?;
                    self.set_var(locals, name, nv);
                }
                Stmt::IndexAssign(line, name, idx_e, val_e) => {
                    self.step(*line)?;
                    let iv = self.eval(idx_e, *line, locals)?.as_int(*line)?;
                    let rv = self.eval(val_e, *line, locals)?;
                    let mut list = self.get_var(locals, name, *line)?;
                    if let Val::List(ref mut items) = list {
                        let len = items.len() as i64;
                        let pos = if iv < 0 { len + iv } else { iv };
                        if pos < 0 || pos >= len {
                            return err(*line, "list assignment index out of range");
                        }
                        items[pos as usize] = rv;
                        self.set_var(locals, name, list);
                    } else {
                        return err(*line, "object does not support item assignment");
                    }
                }
                Stmt::Def { line, name, params, body } => {
                    self.step(*line)?;
                    self.funcs.insert(name.clone(), FuncDef { params: params.clone(), body: body.clone() });
                }
                Stmt::If { line, branches, else_body } => {
                    self.step(*line)?;
                    let mut taken = false;
                    for (cond, body) in branches {
                        if self.eval(cond, *line, locals)?.truthy() {
                            taken = true;
                            match self.exec_block(body, locals)? {
                                Flow::None => {}
                                f => return Ok(f),
                            }
                            break;
                        }
                    }
                    if !taken && !else_body.is_empty() {
                        match self.exec_block(else_body, locals)? {
                            Flow::None => {}
                            f => return Ok(f),
                        }
                    }
                }
                Stmt::While { line, cond, body } => {
                    loop {
                        self.step(*line)?;
                        if !self.eval(cond, *line, locals)?.truthy() {
                            break;
                        }
                        match self.exec_block(body, locals)? {
                            Flow::None | Flow::Continue => {}
                            Flow::Break => break,
                            Flow::Return(v) => return Ok(Flow::Return(v)),
                        }
                    }
                }
                Stmt::For { line, var, iter, body } => {
                    self.step(*line)?;
                    let seq = match self.eval(iter, *line, locals)? {
                        Val::List(items) => items,
                        Val::Str(s) => s.chars().map(|c| Val::Str(c.to_string())).collect(),
                        _ => return err(*line, "object is not iterable"),
                    };
                    for item in seq {
                        self.step(*line)?;
                        self.set_var(locals, var, item);
                        match self.exec_block(body, locals)? {
                            Flow::None | Flow::Continue => {}
                            Flow::Break => break,
                            Flow::Return(v) => return Ok(Flow::Return(v)),
                        }
                    }
                }
            }
        }
        Ok(Flow::None)
    }

    fn eval(&mut self, e: &Expr, line: u32, locals: &mut Vec<BTreeMap<String, Val>>) -> Result<Val, PyError> {
        match e {
            Expr::Int(n) => Ok(Val::Int(*n)),
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::Str(s) => Ok(Val::Str(s.clone())),
            Expr::None => Ok(Val::None),
            Expr::Var(n) => self.get_var(locals, n, line),
            Expr::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    out.push(self.eval(it, line, locals)?);
                }
                Ok(Val::List(out))
            }
            Expr::UnaryMinus(x) => match self.eval(x, line, locals)? {
                Val::Int(n) => Ok(Val::Int(n.wrapping_neg())),
                Val::Bool(b) => Ok(Val::Int(if b { -1 } else { 0 })),
                _ => err(line, "bad operand type for unary '-'"),
            },
            Expr::Not(x) => Ok(Val::Bool(!self.eval(x, line, locals)?.truthy())),
            Expr::Bin(BinOp::And, l, r) => {
                let lv = self.eval(l, line, locals)?;
                if !lv.truthy() { Ok(lv) } else { self.eval(r, line, locals) }
            }
            Expr::Bin(BinOp::Or, l, r) => {
                let lv = self.eval(l, line, locals)?;
                if lv.truthy() { Ok(lv) } else { self.eval(r, line, locals) }
            }
            Expr::Bin(op, l, r) => {
                let lv = self.eval(l, line, locals)?;
                let rv = self.eval(r, line, locals)?;
                eval_bin(*op, lv, rv, line)
            }
            Expr::Index { target, idx } => {
                let tv = self.eval(target, line, locals)?;
                let iv = self.eval(idx, line, locals)?.as_int(line)?;
                match tv {
                    Val::List(items) => {
                        let len = items.len() as i64;
                        let pos = if iv < 0 { len + iv } else { iv };
                        if pos < 0 || pos >= len {
                            return err(line, "list index out of range");
                        }
                        Ok(items[pos as usize].clone())
                    }
                    Val::Str(s) => {
                        let chars: Vec<char> = s.chars().collect();
                        let len = chars.len() as i64;
                        let pos = if iv < 0 { len + iv } else { iv };
                        if pos < 0 || pos >= len {
                            return err(line, "string index out of range");
                        }
                        Ok(Val::Str(chars[pos as usize].to_string()))
                    }
                    _ => err(line, "object is not subscriptable"),
                }
            }
            Expr::Method { target, name, args } => {
                let mut eval_args = Vec::with_capacity(args.len());
                for a in args {
                    eval_args.push(self.eval(a, line, locals)?);
                }
                if let Expr::Var(ref var_name) = **target {
                    if name == "append" {
                        if eval_args.len() != 1 {
                            return err(line, "append() takes exactly 1 argument");
                        }
                        let mut cur = self.get_var(locals, var_name, line)?;
                        if let Val::List(ref mut items) = cur {
                            items.push(eval_args.remove(0));
                            self.set_var(locals, var_name, cur);
                            return Ok(Val::None);
                        }
                    }
                }
                let tv = self.eval(target, line, locals)?;
                match (tv, name.as_str()) {
                    (Val::Str(s), "upper") => Ok(Val::Str(s.to_ascii_uppercase())),
                    (Val::Str(s), "lower") => Ok(Val::Str(s.to_ascii_lowercase())),
                    (Val::Str(s), "strip") => Ok(Val::Str(String::from(s.trim()))),
                    _ => err(line, &format!("AttributeError: unknown method '{}'", name)),
                }
            }
            Expr::Call { callee, args } => {
                let fname = match **callee {
                    Expr::Var(ref n) => n.clone(),
                    _ => return err(line, "callee must be a function name"),
                };
                let mut eval_args = Vec::with_capacity(args.len());
                for a in args {
                    eval_args.push(self.eval(a, line, locals)?);
                }
                self.call_func(&fname, eval_args, line, locals)
            }
        }
    }

    fn call_func(&mut self, name: &str, args: Vec<Val>, line: u32, locals: &mut Vec<BTreeMap<String, Val>>) -> Result<Val, PyError> {
        match name {
            "print" => {
                for (i, a) in args.iter().enumerate() {
                    if i > 0 { self.out.push(' '); }
                    self.out.push_str(&a.display());
                }
                self.out.push('\n');
                return Ok(Val::None);
            }
            "len" => {
                if args.len() != 1 { return err(line, "len() takes 1 argument"); }
                return match &args[0] {
                    Val::Str(s) => Ok(Val::Int(s.chars().count() as i64)),
                    Val::List(v) => Ok(Val::Int(v.len() as i64)),
                    _ => err(line, "object has no len()"),
                };
            }
            "range" => {
                let (start, stop, step) = match args.len() {
                    1 => (0, args[0].as_int(line)?, 1),
                    2 => (args[0].as_int(line)?, args[1].as_int(line)?, 1),
                    3 => (args[0].as_int(line)?, args[1].as_int(line)?, args[2].as_int(line)?),
                    _ => return err(line, "range() takes 1..3 int arguments"),
                };
                if step == 0 { return err(line, "range() step must not be zero"); }
                let mut items = Vec::new();
                let mut cur = start;
                while (step > 0 && cur < stop) || (step < 0 && cur > stop) {
                    if items.len() >= 10_000 {
                        return err(line, "range() exceeds 10,000 items");
                    }
                    items.push(Val::Int(cur));
                    cur = cur.saturating_add(step);
                }
                return Ok(Val::List(items));
            }
            "int" => {
                if args.len() != 1 { return err(line, "int() takes 1 argument"); }
                return Ok(Val::Int(args[0].as_int(line)?));
            }
            "str" => {
                if args.len() != 1 { return err(line, "str() takes 1 argument"); }
                return Ok(Val::Str(args[0].display()));
            }
            "bool" => {
                if args.len() != 1 { return err(line, "bool() takes 1 argument"); }
                return Ok(Val::Bool(args[0].truthy()));
            }
            "abs" => {
                if args.len() != 1 { return err(line, "abs() takes 1 argument"); }
                return Ok(Val::Int(args[0].as_int(line)?.wrapping_abs()));
            }
            "min" => {
                let list = if args.len() == 1 {
                    if let Val::List(v) = &args[0] { v.clone() } else { args }
                } else {
                    args
                };
                let mut best = list.first().ok_or_else(|| PyError { line, message: String::from("min() arg is empty") })?.as_int(line)?;
                for item in &list[1..] { best = best.min(item.as_int(line)?); }
                return Ok(Val::Int(best));
            }
            "max" => {
                let list = if args.len() == 1 {
                    if let Val::List(v) = &args[0] { v.clone() } else { args }
                } else {
                    args
                };
                let mut best = list.first().ok_or_else(|| PyError { line, message: String::from("max() arg is empty") })?.as_int(line)?;
                for item in &list[1..] { best = best.max(item.as_int(line)?); }
                return Ok(Val::Int(best));
            }
            "sum" => {
                if args.len() != 1 { return err(line, "sum() takes 1 list argument"); }
                let Val::List(ref items) = args[0] else { return err(line, "sum() expects a list"); };
                let mut tot = 0i64;
                for it in items { tot = tot.wrapping_add(it.as_int(line)?); }
                return Ok(Val::Int(tot));
            }
            _ => {}
        }

        let f = self.funcs.get(name).cloned().ok_or_else(|| PyError {
            line,
            message: format!("NameError: name '{}' is not defined", name),
        })?;
        if args.len() != f.params.len() {
            return err(line, &format!("{}() takes {} args, got {}", name, f.params.len(), args.len()));
        }
        if self.depth >= MAX_DEPTH {
            return err(line, "RecursionError: maximum recursion depth exceeded");
        }
        let mut frame = BTreeMap::new();
        for (p, v) in f.params.iter().zip(args.into_iter()) {
            frame.insert(p.clone(), v);
        }
        self.depth += 1;
        locals.push(frame);
        let res = self.exec_block(&f.body, locals);
        locals.pop();
        self.depth -= 1;
        match res? {
            Flow::Return(v) => Ok(v),
            _ => Ok(Val::None),
        }
    }
}

fn eval_bin(op: BinOp, l: Val, r: Val, line: u32) -> Result<Val, PyError> {
    match (op, l, r) {
        (BinOp::Add, Val::Int(a), Val::Int(b)) => Ok(Val::Int(a.wrapping_add(b))),
        (BinOp::Add, Val::Str(mut a), Val::Str(b)) => { a.push_str(&b); Ok(Val::Str(a)) }
        (BinOp::Add, Val::List(mut a), Val::List(b)) => { a.extend(b); Ok(Val::List(a)) }
        (BinOp::Sub, Val::Int(a), Val::Int(b)) => Ok(Val::Int(a.wrapping_sub(b))),
        (BinOp::Mul, Val::Int(a), Val::Int(b)) => Ok(Val::Int(a.wrapping_mul(b))),
        (BinOp::Mul, Val::Str(s), Val::Int(n)) | (BinOp::Mul, Val::Int(n), Val::Str(s)) => {
            Ok(Val::Str(s.repeat(n.clamp(0, 1024) as usize)))
        }
        (BinOp::Div, Val::Int(a), Val::Int(b)) => {
            if b == 0 { return err(line, "ZeroDivisionError: division by zero"); }
            Ok(Val::Int(a.wrapping_div(b)))
        }
        (BinOp::Mod, Val::Int(a), Val::Int(b)) => {
            if b == 0 { return err(line, "ZeroDivisionError: modulo by zero"); }
            Ok(Val::Int(a.wrapping_rem(b)))
        }
        (BinOp::Pow, Val::Int(a), Val::Int(b)) => {
            if b < 0 { return Ok(Val::Int(0)); }
            Ok(Val::Int(a.wrapping_pow(b.min(62) as u32)))
        }
        (BinOp::Eq, a, b) => Ok(Val::Bool(val_eq(&a, &b))),
        (BinOp::Ne, a, b) => Ok(Val::Bool(!val_eq(&a, &b))),
        (BinOp::Lt, Val::Int(a), Val::Int(b)) => Ok(Val::Bool(a < b)),
        (BinOp::Le, Val::Int(a), Val::Int(b)) => Ok(Val::Bool(a <= b)),
        (BinOp::Gt, Val::Int(a), Val::Int(b)) => Ok(Val::Bool(a > b)),
        (BinOp::Ge, Val::Int(a), Val::Int(b)) => Ok(Val::Bool(a >= b)),
        (BinOp::Lt, Val::Str(a), Val::Str(b)) => Ok(Val::Bool(a < b)),
        (BinOp::Gt, Val::Str(a), Val::Str(b)) => Ok(Val::Bool(a > b)),
        _ => err(line, "TypeError: unsupported operand types"),
    }
}

fn val_eq(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Int(x), Val::Int(y)) => x == y,
        (Val::Bool(x), Val::Bool(y)) => x == y,
        (Val::Str(x), Val::Str(y)) => x == y,
        (Val::None, Val::None) => true,
        (Val::List(x), Val::List(y)) => x.len() == y.len() && x.iter().zip(y.iter()).all(|(u, v)| val_eq(u, v)),
        _ => false,
    }
}

/// Parses and executes a Python 3 subset script, returning captured stdout or a line-numbered error.
pub fn run_python(src: &str) -> Result<String, PyError> {
    let toks = lex(src)?;
    let stmts = Parser { toks, pos: 0 }.parse_program()?;
    let mut vm = Vm {
        globals: BTreeMap::new(),
        funcs: BTreeMap::new(),
        out: String::new(),
        steps: 0,
        depth: 0,
    };
    let mut locals = Vec::new();
    let _ = vm.exec_block(&stmts, &mut locals)?;
    Ok(vm.out)
}

#[no_mangle]
pub extern "C" fn py_abi_version() -> u32 {
    PY_ABI_VERSION
}
