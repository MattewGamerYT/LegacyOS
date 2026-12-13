#![no_std]

//! Leg: a small compiled language for LegacyOS (`libleg.kl`).
//!
//! `compile_to_payload` turns source text into native x86-64 machine code for an LXEX executable;
//! the kernel's `lc` command wraps it in the real `.ex` container and the normal loader runs it.
//! Programs have 64-bit integers, `let`/assignment, arithmetic, comparisons, `&&`/`||`/`!`,
//! `if`/`else`, `while`, and `print` of numbers and string literals.

extern crate alloc;

pub mod ast;
pub mod codegen;
pub mod highlight;
pub mod interp;
pub mod lexer;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub const LEG_ABI_VERSION: u32 = 0x0001_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: u32,
    pub message: String,
}

impl Diagnostic {
    pub fn render(&self) -> String {
        if self.line == 0 { format!("error: {}", self.message) } else { format!("error (line {}): {}", self.line, self.message) }
    }
}

/// Parses source into a syntax tree.
pub fn parse(src: &str) -> Result<Vec<ast::Stmt>, Diagnostic> {
    let toks = lexer::lex(src).map_err(|e| Diagnostic { line: e.line, message: e.msg })?;
    ast::Parser::new(toks).program().map_err(|e| Diagnostic { line: e.line, message: e.msg })
}

/// Compiles source text to the machine code payload of an LXEX executable.
pub fn compile_to_payload(src: &str) -> Result<Vec<u8>, Diagnostic> {
    let prog = parse(src)?;
    codegen::compile(&prog).map_err(|e| Diagnostic { line: e.line, message: e.msg })
}

#[no_mangle]
pub extern "C" fn leg_abi_version() -> u32 {
    LEG_ABI_VERSION
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests;
