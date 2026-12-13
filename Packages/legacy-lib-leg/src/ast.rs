//! Syntax tree and recursive-descent parser for Leg.
//!
//! Precedence, lowest to highest: `||`, `&&`, equality, comparison, `+ -`, `* / %`, unary.

use crate::lexer::{Tok, Token};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    Num(i64),
    Var(String, u32),
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stmt {
    Let(String, Expr, u32),
    Assign(String, Expr, u32),
    PrintExpr(Expr),
    PrintStr(String),
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    While(Expr, Vec<Stmt>),
    Block(Vec<Stmt>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: u32,
    pub msg: String,
}

pub struct Parser {
    toks: Vec<Token>,
    pos: usize,
}

type R<T> = Result<T, ParseError>;

impl Parser {
    pub fn new(toks: Vec<Token>) -> Self {
        Self { toks, pos: 0 }
    }

    fn peek(&self) -> &Tok {
        &self.toks[self.pos.min(self.toks.len() - 1)].tok
    }
    fn line(&self) -> u32 {
        self.toks[self.pos.min(self.toks.len() - 1)].line
    }
    fn bump(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }
    fn fail<T>(&self, msg: &str) -> R<T> {
        Err(ParseError { line: self.line(), msg: String::from(msg) })
    }
    fn expect(&mut self, t: Tok, what: &str) -> R<()> {
        if *self.peek() == t {
            self.bump();
            Ok(())
        } else {
            self.fail(what)
        }
    }

    pub fn program(&mut self) -> R<Vec<Stmt>> {
        let mut out = Vec::new();
        while *self.peek() != Tok::Eof {
            out.push(self.stmt()?);
        }
        Ok(out)
    }

    fn block(&mut self) -> R<Vec<Stmt>> {
        self.expect(Tok::LBrace, "expected '{'")?;
        let mut out = Vec::new();
        while *self.peek() != Tok::RBrace {
            if *self.peek() == Tok::Eof {
                return self.fail("missing '}'");
            }
            out.push(self.stmt()?);
        }
        self.bump();
        Ok(out)
    }

    fn stmt(&mut self) -> R<Stmt> {
        let line = self.line();
        match self.peek().clone() {
            Tok::Let => {
                self.bump();
                let Tok::Ident(name) = self.bump() else { return self.fail("expected a name after 'let'") };
                self.expect(Tok::Eq, "expected '=' in declaration")?;
                let e = self.expr()?;
                self.expect(Tok::Semi, "expected ';'")?;
                Ok(Stmt::Let(name, e, line))
            }
            Tok::Print => {
                self.bump();
                let s = if let Tok::Str(s) = self.peek().clone() {
                    self.bump();
                    Stmt::PrintStr(s)
                } else {
                    Stmt::PrintExpr(self.expr()?)
                };
                self.expect(Tok::Semi, "expected ';'")?;
                Ok(s)
            }
            Tok::If => {
                self.bump();
                let c = self.expr()?;
                let then = self.block()?;
                let els = if *self.peek() == Tok::Else {
                    self.bump();
                    if *self.peek() == Tok::If { alloc::vec![self.stmt()?] } else { self.block()? }
                } else {
                    Vec::new()
                };
                Ok(Stmt::If(c, then, els))
            }
            Tok::While => {
                self.bump();
                let c = self.expr()?;
                Ok(Stmt::While(c, self.block()?))
            }
            Tok::LBrace => Ok(Stmt::Block(self.block()?)),
            Tok::Ident(name) => {
                self.bump();
                self.expect(Tok::Eq, "expected '=' (only assignments can start with a name)")?;
                let e = self.expr()?;
                self.expect(Tok::Semi, "expected ';'")?;
                Ok(Stmt::Assign(name, e, line))
            }
            _ => self.fail("expected a statement"),
        }
    }

    pub fn expr(&mut self) -> R<Expr> {
        self.binary(0)
    }

    fn level(t: &Tok) -> Option<(u8, BinOp)> {
        Some(match t {
            Tok::OrOr => (0, BinOp::Or),
            Tok::AndAnd => (1, BinOp::And),
            Tok::EqEq => (2, BinOp::Eq),
            Tok::Ne => (2, BinOp::Ne),
            Tok::Lt => (3, BinOp::Lt),
            Tok::Le => (3, BinOp::Le),
            Tok::Gt => (3, BinOp::Gt),
            Tok::Ge => (3, BinOp::Ge),
            Tok::Plus => (4, BinOp::Add),
            Tok::Minus => (4, BinOp::Sub),
            Tok::Star => (5, BinOp::Mul),
            Tok::Slash => (5, BinOp::Div),
            Tok::Percent => (5, BinOp::Rem),
            _ => return None,
        })
    }

    /// Precedence climbing; every operator is left associative.
    fn binary(&mut self, min: u8) -> R<Expr> {
        let mut lhs = self.unary()?;
        while let Some((lvl, op)) = Self::level(self.peek()) {
            if lvl < min {
                break;
            }
            self.bump();
            let rhs = self.binary(lvl + 1)?;
            lhs = Expr::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> R<Expr> {
        match self.peek() {
            Tok::Minus => {
                self.bump();
                Ok(Expr::Neg(Box::new(self.unary()?)))
            }
            Tok::Bang => {
                self.bump();
                Ok(Expr::Not(Box::new(self.unary()?)))
            }
            _ => self.primary(),
        }
    }

    fn primary(&mut self) -> R<Expr> {
        let line = self.line();
        match self.bump() {
            Tok::Num(n) => Ok(Expr::Num(n)),
            Tok::True => Ok(Expr::Num(1)),
            Tok::False => Ok(Expr::Num(0)),
            Tok::Ident(n) => Ok(Expr::Var(n, line)),
            Tok::LParen => {
                let e = self.expr()?;
                self.expect(Tok::RParen, "expected ')'")?;
                Ok(e)
            }
            _ => Err(ParseError { line, msg: String::from("expected a value") }),
        }
    }
}
