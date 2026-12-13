//! Reference interpreter for Leg. It is the specification the native code generator is checked
//! against in tests, and it gives the kernel a way to run programs without executable memory.

use crate::ast::{BinOp, Expr, Stmt};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    DivideByZero,
    StepLimit,
}

pub struct Interp {
    vars: BTreeMap<String, i64>,
    pub out: String,
    steps: u64,
    limit: u64,
}

impl Interp {
    pub fn new(step_limit: u64) -> Self {
        Self { vars: BTreeMap::new(), out: String::new(), steps: 0, limit: step_limit }
    }

    pub fn run(&mut self, prog: &[Stmt]) -> Outcome {
        match self.block(prog) {
            Ok(()) => Outcome::Done,
            Err(o) => o,
        }
    }

    fn tick(&mut self) -> Result<(), Outcome> {
        self.steps += 1;
        if self.steps > self.limit { Err(Outcome::StepLimit) } else { Ok(()) }
    }

    fn block(&mut self, list: &[Stmt]) -> Result<(), Outcome> {
        for s in list {
            self.tick()?;
            match s {
                Stmt::Let(n, e, _) | Stmt::Assign(n, e, _) => {
                    let v = self.eval(e)?;
                    self.vars.insert(n.clone(), v);
                }
                Stmt::PrintExpr(e) => {
                    let v = self.eval(e)?;
                    self.out.push_str(&alloc::format!("{}\n", v));
                }
                Stmt::PrintStr(t) => self.out.push_str(t),
                Stmt::If(c, t, e) => {
                    if self.eval(c)? != 0 {
                        self.block(t)?;
                    } else {
                        self.block(e)?;
                    }
                }
                Stmt::While(c, b) => {
                    while self.eval(c)? != 0 {
                        self.tick()?;
                        self.block(b)?;
                    }
                }
                Stmt::Block(b) => self.block(b)?,
            }
        }
        Ok(())
    }

    fn eval(&mut self, e: &Expr) -> Result<i64, Outcome> {
        Ok(match e {
            Expr::Num(n) => *n,
            Expr::Var(n, _) => *self.vars.get(n).unwrap_or(&0),
            Expr::Neg(i) => self.eval(i)?.wrapping_neg(),
            Expr::Not(i) => (self.eval(i)? == 0) as i64,
            Expr::Bin(BinOp::And, l, r) => (self.eval(l)? != 0 && self.eval(r)? != 0) as i64,
            Expr::Bin(BinOp::Or, l, r) => (self.eval(l)? != 0 || self.eval(r)? != 0) as i64,
            Expr::Bin(op, l, r) => {
                let (a, b) = (self.eval(l)?, self.eval(r)?);
                match op {
                    BinOp::Add => a.wrapping_add(b),
                    BinOp::Sub => a.wrapping_sub(b),
                    BinOp::Mul => a.wrapping_mul(b),
                    BinOp::Div | BinOp::Rem if b == 0 => return Err(Outcome::DivideByZero),
                    BinOp::Div => a.wrapping_div(b),
                    BinOp::Rem => a.wrapping_rem(b),
                    BinOp::Eq => (a == b) as i64,
                    BinOp::Ne => (a != b) as i64,
                    BinOp::Lt => (a < b) as i64,
                    BinOp::Le => (a <= b) as i64,
                    BinOp::Gt => (a > b) as i64,
                    BinOp::Ge => (a >= b) as i64,
                    BinOp::And | BinOp::Or => unreachable!(),
                }
            }
        })
    }
}

/// Convenience: run a parsed program and return its output.
pub fn run(prog: &[Stmt], step_limit: u64) -> (Outcome, String) {
    let mut i = Interp::new(step_limit);
    let o = i.run(prog);
    (o, core::mem::take(&mut i.out))
}

/// Names of variables a program declares (used by tools and tests).
pub fn declared(prog: &[Stmt]) -> Vec<String> {
    let mut v = Vec::new();
    fn walk(list: &[Stmt], v: &mut Vec<String>) {
        for s in list {
            match s {
                Stmt::Let(n, _, _) if !v.contains(n) => v.push(n.clone()),
                Stmt::If(_, a, b) => {
                    walk(a, v);
                    walk(b, v);
                }
                Stmt::While(_, b) | Stmt::Block(b) => walk(b, v),
                _ => {}
            }
        }
    }
    walk(prog, &mut v);
    v
}
