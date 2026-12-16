#![no_std]

//! Multi-language compiler & x86_64 assembler toolchain for LegacyOS (`libcc.kl`).
//!
//! Compiles C, C++, Rust, and Intel-style x86_64 Assembly source into flat position-independent
//! x86_64 machine code payloads executed by the kernel LXEX (`.ex`) loader using
//! `LegacyRuntimeApi` (`rdi = *const LegacyRuntimeApi`, `[rbx + 0x30] = print_fn`).

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub const CC_ABI_VERSION: u32 = 0x0001_0000;
pub const MAX_PAYLOAD: usize = 32768;
const API_PRINT_FN: u8 = 0x30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    C,
    Cpp,
    Rust,
    Python,
    Asm,
    Leg,
}

impl Language {
    pub fn from_path(path: &str) -> Self {
        let low = path.to_ascii_lowercase();
        if low.ends_with(".cpp") || low.ends_with(".cc") || low.ends_with(".cxx") || low.ends_with(".hpp") {
            Language::Cpp
        } else if low.ends_with(".c") || low.ends_with(".h") {
            Language::C
        } else if low.ends_with(".rs") {
            Language::Rust
        } else if low.ends_with(".py") {
            Language::Python
        } else if low.ends_with(".asm") || low.ends_with(".s") {
            Language::Asm
        } else if low.ends_with(".leg") {
            Language::Leg
        } else {
            Language::C
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Language::C => "C",
            Language::Cpp => "C++",
            Language::Rust => "Rust",
            Language::Python => "Python",
            Language::Asm => "x86_64 ASM",
            Language::Leg => "Leg",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Language::C => ".c",
            Language::Cpp => ".cpp",
            Language::Rust => ".rs",
            Language::Python => ".py",
            Language::Asm => ".asm",
            Language::Leg => ".leg",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Language::C => Language::Cpp,
            Language::Cpp => Language::Rust,
            Language::Rust => Language::Python,
            Language::Python => Language::Asm,
            Language::Asm => Language::Leg,
            Language::Leg => Language::C,
        }
    }

    pub fn template(self) -> &'static str {
        match self {
            Language::C => "#include <stdio.h>\n\nint fib(int n) {\n    if (n <= 1) return n;\n    return fib(n - 1) + fib(n - 2);\n}\n\nint main() {\n    printf(\"LegacyOS C Compiler\\n\");\n    for (int i = 0; i < 8; i = i + 1) {\n        printf(\"fib(%d) = %d\\n\", i, fib(i));\n    }\n    return 0;\n}\n",
            Language::Cpp => "#include <iostream>\n\nint square(int x) {\n    return x * x;\n}\n\nint main() {\n    std::cout << \"LegacyOS C++20 Native Binary\" << std::endl;\n    int total = 0;\n    for (int i = 1; i <= 5; i = i + 1) {\n        total = total + square(i);\n        std::cout << \"i=\" << i << \" sq=\" << square(i) << std::endl;\n    }\n    std::cout << \"sum=\" << total << std::endl;\n    return total;\n}\n",
            Language::Rust => "fn fact(n: i64) -> i64 {\n    if n <= 1 {\n        return 1;\n    }\n    return n * fact(n - 1);\n}\n\nfn main() -> i64 {\n    println!(\"LegacyOS Rust Native Target\");\n    for i in 1..7 {\n        println!(\"fact({}) = {}\", i, fact(i));\n    }\n    return 0;\n}\n",
            Language::Python => "# LegacyOS Python 3 Interpreter\ndef fib(n):\n    if n <= 1:\n        return n\n    return fib(n - 1) + fib(n - 2)\n\nprint(\"LegacyOS Python Runtime\")\nnums = []\nfor i in range(8):\n    nums.append(fib(i))\nprint(\"Fib:\", nums, \"Sum:\", sum(nums))\n",
            Language::Asm => "; LegacyOS x86_64 Bare-Metal Assembler\n; rbx holds *const LegacyRuntimeApi on entry\nmain:\n    print \"Hello from native x86_64 ASM!\\n\"\n    mov rax, 10\n    mov rcx, 32\n    add rax, rcx\n    ret\n",
            Language::Leg => "// LegacyOS Leg Native Compiler\nlet a = 6;\nlet b = 7;\nprint \"6 * 7 = \";\nprint a * b;\nprint \"\\n\";\n",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileError {
    pub line: u32,
    pub message: String,
}

impl CompileError {
    pub fn render(&self) -> String {
        if self.line == 0 {
            format!("error: {}", self.message)
        } else {
            format!("error (line {}): {}", self.line, self.message)
        }
    }
}

fn cerr<T>(line: u32, msg: &str) -> Result<T, CompileError> {
    Err(CompileError { line, message: String::from(msg) })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxClass {
    Plain,
    Keyword,
    Type,
    Number,
    Str,
    Comment,
    Operator,
    Ident,
    Directive,
}

pub fn classify_line(lang: Language, line: &str) -> Vec<SyntaxClass> {
    let b = line.as_bytes();
    let mut out = vec![SyntaxClass::Plain; b.len()];
    let trimmed = line.trim_start();
    if matches!(lang, Language::C | Language::Cpp) && trimmed.starts_with('#') {
        out.fill(SyntaxClass::Directive);
        return out;
    }
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        let is_comment = match lang {
            Language::Python => c == b'#',
            Language::Asm => c == b';' || (c == b'/' && b.get(i + 1) == Some(&b'/')),
            _ => c == b'/' && b.get(i + 1) == Some(&b'/'),
        };
        if is_comment {
            for k in i..b.len() {
                out[k] = SyntaxClass::Comment;
            }
            break;
        } else if c == b'"' || (c == b'\'' && lang == Language::Python) {
            let q = c;
            let start = i;
            i += 1;
            while i < b.len() {
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if b[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            for k in start..i.min(b.len()) {
                out[k] = SyntaxClass::Str;
            }
        } else if c.is_ascii_digit() {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            for k in start..i {
                out[k] = SyntaxClass::Number;
            }
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let w = &line[start..i];
            let cls = if is_type_word(lang, w) {
                SyntaxClass::Type
            } else if is_kw_word(lang, w) {
                SyntaxClass::Keyword
            } else {
                SyntaxClass::Ident
            };
            for k in start..i {
                out[k] = cls;
            }
        } else {
            if b"+-*/%=<>!&|^:".contains(&c) {
                out[i] = SyntaxClass::Operator;
            }
            i += 1;
        }
    }
    out
}

fn is_type_word(lang: Language, w: &str) -> bool {
    match lang {
        Language::C | Language::Cpp => matches!(w, "int" | "long" | "short" | "char" | "bool" | "void" | "auto" | "size_t" | "uint64_t" | "int64_t" | "std" | "string"),
        Language::Rust => matches!(w, "i64" | "i32" | "u64" | "u32" | "usize" | "isize" | "bool" | "str" | "String"),
        Language::Asm => matches!(w, "rax" | "rbx" | "rcx" | "rdx" | "rsi" | "rdi" | "rbp" | "rsp" | "r8" | "r9" | "r10" | "r11" | "r12" | "r13" | "r14" | "r15"),
        _ => false,
    }
}

fn is_kw_word(lang: Language, w: &str) -> bool {
    match lang {
        Language::C | Language::Cpp => matches!(w, "if" | "else" | "while" | "for" | "return" | "break" | "continue" | "const" | "true" | "false" | "class" | "struct" | "namespace" | "using" | "printf" | "puts" | "cout" | "endl"),
        Language::Rust => matches!(w, "fn" | "let" | "mut" | "if" | "else" | "while" | "for" | "in" | "return" | "break" | "continue" | "true" | "false" | "println" | "print"),
        Language::Python => matches!(w, "def" | "return" | "if" | "elif" | "else" | "while" | "for" | "in" | "break" | "continue" | "pass" | "and" | "or" | "not" | "True" | "False" | "None" | "print" | "len" | "range"),
        Language::Asm => matches!(w, "mov" | "add" | "sub" | "imul" | "xor" | "and" | "or" | "inc" | "dec" | "cmp" | "test" | "jmp" | "je" | "jz" | "jne" | "jnz" | "jl" | "jle" | "jg" | "jge" | "push" | "pop" | "call" | "ret" | "nop" | "print"),
        Language::Leg => matches!(w, "let" | "if" | "else" | "while" | "print" | "true" | "false"),
    }
}

// ================================================================================================
// Shared Lexer & AST for Structured C / C++ / Rust Compiler Frontends
// ================================================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokKind {
    Ident(String),
    Int(i64),
    Str(String),
    Char(i64),
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Colon,
    ColonColon,
    Arrow,
    DotDot,
    Bang,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    AmpAmp,
    PipePipe,
    Amp,
    Pipe,
    Caret,
    Shl,
    Shr,
    Assign,
    PlusEq,
    MinusEq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Eof,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: TokKind,
    line: u32,
}

fn lex_c_like(src: &str, is_rust: bool) -> Result<Vec<Tok>, CompileError> {
    let mut toks = Vec::new();
    let lines: Vec<&str> = src.lines().collect();
    let mut in_block_comment = false;

    for (idx, raw) in lines.iter().enumerate() {
        let line_no = (idx + 1) as u32;
        let line = raw.trim_end_matches('\r');
        if !is_rust && !in_block_comment && line.trim_start().starts_with('#') {
            continue; // skip #include / #define / #pragma cleanly
        }
        let b = line.as_bytes();
        let mut i = 0usize;
        while i < b.len() {
            if in_block_comment {
                if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    in_block_comment = false;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            let c = b[i];
            if c.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            if c == b'/' && b.get(i + 1) == Some(&b'/') {
                break;
            }
            if c == b'/' && b.get(i + 1) == Some(&b'*') {
                in_block_comment = true;
                i += 2;
                continue;
            }
            if c == b'"' {
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < b.len() {
                    if b[i] == b'\\' && i + 1 < b.len() {
                        i += 1;
                        match b[i] {
                            b'n' => s.push('\n'),
                            b't' => s.push('\t'),
                            b'r' => s.push('\r'),
                            b'\\' => s.push('\\'),
                            b'"' => s.push('"'),
                            o => s.push(o as char),
                        }
                        i += 1;
                        continue;
                    }
                    if b[i] == b'"' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    let ch = line[i..].chars().next().unwrap();
                    s.push(ch);
                    i += ch.len_utf8();
                }
                if !closed {
                    return cerr(line_no, "unterminated string literal");
                }
                toks.push(Tok { kind: TokKind::Str(s), line: line_no });
                continue;
            }
            if c == b'\'' && (!is_rust || (b.get(i + 1).is_some() && b.get(i + 2) == Some(&b'\''))) {
                i += 1;
                let val = if b.get(i) == Some(&b'\\') && i + 1 < b.len() {
                    i += 1;
                    let esc = match b[i] {
                        b'n' => '\n' as i64,
                        b't' => '\t' as i64,
                        b'0' => 0,
                        o => o as i64,
                    };
                    i += 1;
                    esc
                } else if i < b.len() {
                    let v = b[i] as i64;
                    i += 1;
                    v
                } else {
                    return cerr(line_no, "empty char literal");
                };
                if b.get(i) != Some(&b'\'') {
                    return cerr(line_no, "expected closing quote on char literal");
                }
                i += 1;
                toks.push(Tok { kind: TokKind::Char(val), line: line_no });
                continue;
            }
            if c.is_ascii_digit() {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let raw_num = line[start..i].trim_end_matches(|ch: char| matches!(ch, 'u' | 'U' | 'l' | 'L')).replace('_', "");
                let val = if let Some(hex) = raw_num.strip_prefix("0x").or_else(|| raw_num.strip_prefix("0X")) {
                    i64::from_str_radix(hex, 16).map_err(|_| CompileError { line: line_no, message: String::from("invalid hex constant") })?
                } else {
                    raw_num.parse::<i64>().map_err(|_| CompileError { line: line_no, message: String::from("invalid integer constant") })?
                };
                toks.push(Tok { kind: TokKind::Int(val), line: line_no });
                continue;
            }
            if c.is_ascii_alphabetic() || c == b'_' {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let mut ident = String::from(&line[start..i]);
                if is_rust && b.get(i) == Some(&b'!') {
                    ident.push('!');
                    i += 1;
                }
                toks.push(Tok { kind: TokKind::Ident(ident), line: line_no });
                continue;
            }
            let two = if i + 1 < b.len() { &line[i..i + 2] } else { "" };
            let kind = match two {
                "::" => { i += 2; TokKind::ColonColon }
                "->" => { i += 2; TokKind::Arrow }
                ".." => { i += 2; TokKind::DotDot }
                "&&" => { i += 2; TokKind::AmpAmp }
                "||" => { i += 2; TokKind::PipePipe }
                "<<" => { i += 2; TokKind::Shl }
                ">>" => { i += 2; TokKind::Shr }
                "==" => { i += 2; TokKind::EqEq }
                "!=" => { i += 2; TokKind::NotEq }
                "<=" => { i += 2; TokKind::Le }
                ">=" => { i += 2; TokKind::Ge }
                "+=" => { i += 2; TokKind::PlusEq }
                "-=" => { i += 2; TokKind::MinusEq }
                _ => {
                    i += 1;
                    match c {
                        b'(' => TokKind::LParen,
                        b')' => TokKind::RParen,
                        b'{' => TokKind::LBrace,
                        b'}' => TokKind::RBrace,
                        b',' => TokKind::Comma,
                        b';' => TokKind::Semi,
                        b':' => TokKind::Colon,
                        b'!' => TokKind::Bang,
                        b'+' => TokKind::Plus,
                        b'-' => TokKind::Minus,
                        b'*' => TokKind::Star,
                        b'/' => TokKind::Slash,
                        b'%' => TokKind::Percent,
                        b'&' => TokKind::Amp,
                        b'|' => TokKind::Pipe,
                        b'^' => TokKind::Caret,
                        b'=' => TokKind::Assign,
                        b'<' => TokKind::Lt,
                        b'>' => TokKind::Gt,
                        _ => return cerr(line_no, &format!("unexpected token '{}'", c as char)),
                    }
                }
            };
            toks.push(Tok { kind, line: line_no });
        }
    }
    let last_line = lines.len().max(1) as u32;
    toks.push(Tok { kind: TokKind::Eof, line: last_line });
    Ok(toks)
}

#[derive(Debug, Clone)]
enum PrintPart {
    Str(String),
    Int(Expr),
}

#[derive(Debug, Clone)]
enum Expr {
    Int(i64),
    Var(String),
    UnaryNeg(alloc::boxed::Box<Expr>),
    UnaryNot(alloc::boxed::Box<Expr>),
    Bin(BinOp, alloc::boxed::Box<Expr>, alloc::boxed::Box<Expr>),
    Call(String, Vec<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Add, Sub, Mul, Div, Mod,
    Shl, Shr, BitAnd, BitOr, BitXor,
    Eq, Ne, Lt, Le, Gt, Ge,
    And, Or,
}

#[derive(Debug, Clone)]
enum Stmt {
    VarDecl(u32, String, Expr),
    Assign(u32, String, Expr),
    Return(u32, Option<Expr>),
    Expr(u32, Expr),
    Print(u32, Vec<PrintPart>),
    If(u32, Expr, Vec<Stmt>, Vec<Stmt>),
    While(u32, Expr, Vec<Stmt>),
    For(u32, Option<alloc::boxed::Box<Stmt>>, Option<Expr>, Option<alloc::boxed::Box<Stmt>>, Vec<Stmt>),
    Break(u32),
    Continue(u32),
}

#[derive(Debug, Clone)]
struct Function {
    name: String,
    params: Vec<String>,
    body: Vec<Stmt>,
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    is_rust: bool,
}

impl Parser {
    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or_else(|| self.toks.last().unwrap())
    }
    fn peek_n(&self, n: usize) -> &Tok {
        self.toks.get(self.pos + n).unwrap_or_else(|| self.toks.last().unwrap())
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
    fn expect(&mut self, kind: &TokKind, msg: &str) -> Result<(), CompileError> {
        if &self.peek().kind == kind {
            self.next();
            Ok(())
        } else {
            cerr(self.line(), msg)
        }
    }
    fn peek_ident(&self, s: &str) -> bool {
        matches!(&self.peek().kind, TokKind::Ident(w) if w == s)
    }

    fn is_c_type(&self) -> bool {
        matches!(
            &self.peek().kind,
            TokKind::Ident(w) if matches!(
                w.as_str(),
                "int" | "long" | "short" | "char" | "bool" | "void" | "auto" | "size_t" | "uint64_t" | "int64_t" | "unsigned" | "const"
            )
        )
    }

    fn skip_c_type(&mut self) -> bool {
        let mut any = false;
        while self.is_c_type() {
            self.next();
            any = true;
        }
        while matches!(self.peek().kind, TokKind::Star | TokKind::Amp) {
            self.next();
        }
        any
    }

    fn parse_program(&mut self) -> Result<Vec<Function>, CompileError> {
        let mut funcs = Vec::new();
        let mut top_stmts = Vec::new();

        while !matches!(self.peek().kind, TokKind::Eof) {
            if !self.is_rust && (self.peek_ident("using") || self.peek_ident("namespace")) {
                while !matches!(self.peek().kind, TokKind::Semi | TokKind::LBrace | TokKind::Eof) {
                    self.next();
                }
                if matches!(self.peek().kind, TokKind::Semi) {
                    self.next();
                }
                continue;
            }
            if self.is_rust {
                if self.peek_ident("fn") {
                    funcs.push(self.parse_rust_fn()?);
                    continue;
                }
            } else if self.is_c_fn_ahead() {
                funcs.push(self.parse_c_fn()?);
                continue;
            }
            top_stmts.push(self.parse_stmt()?);
        }

        if !top_stmts.is_empty() && !funcs.iter().any(|f| f.name == "main") {
            funcs.push(Function {
                name: String::from("main"),
                params: Vec::new(),
                body: top_stmts,
            });
        }
        if funcs.is_empty() {
            return cerr(1, "no functions or statements to compile");
        }
        Ok(funcs)
    }

    fn is_c_fn_ahead(&self) -> bool {
        let mut p = self.pos;
        let mut saw_type = false;
        while let Some(t) = self.toks.get(p) {
            if matches!(
                &t.kind,
                TokKind::Ident(w) if matches!(w.as_str(), "int" | "long" | "short" | "char" | "bool" | "void" | "uint64_t" | "int64_t" | "unsigned" | "const" | "static")
            ) {
                saw_type = true;
                p += 1;
            } else {
                break;
            }
        }
        if !saw_type {
            return false;
        }
        if let Some(Tok { kind: TokKind::Ident(_), .. }) = self.toks.get(p) {
            if let Some(Tok { kind: TokKind::LParen, .. }) = self.toks.get(p + 1) {
                return true;
            }
        }
        false
    }

    fn parse_c_fn(&mut self) -> Result<Function, CompileError> {
        let line = self.line();
        if matches!(&self.peek().kind, TokKind::Ident(w) if w == "static") {
            self.next();
        }
        if !self.skip_c_type() {
            return cerr(line, "expected return type");
        }
        let name = match self.next().kind {
            TokKind::Ident(s) => s,
            _ => return cerr(line, "expected function name"),
        };
        self.expect(&TokKind::LParen, "expected '('")?;
        let mut params = Vec::new();
        while !matches!(self.peek().kind, TokKind::RParen) {
            if self.peek_ident("void") && matches!(self.peek_n(1).kind, TokKind::RParen) {
                self.next();
                break;
            }
            let _ = self.skip_c_type();
            if let TokKind::Ident(p) = self.next().kind {
                params.push(p);
            } else {
                return cerr(self.line(), "expected parameter name");
            }
            if matches!(self.peek().kind, TokKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        self.expect(&TokKind::RParen, "expected ')'")?;
        let body = self.parse_block()?;
        Ok(Function { name, params, body })
    }

    fn parse_rust_fn(&mut self) -> Result<Function, CompileError> {
        let line = self.line();
        self.next(); // fn
        let name = match self.next().kind {
            TokKind::Ident(s) => s,
            _ => return cerr(line, "expected function name after 'fn'"),
        };
        self.expect(&TokKind::LParen, "expected '('")?;
        let mut params = Vec::new();
        while !matches!(self.peek().kind, TokKind::RParen) {
            let p = match self.next().kind {
                TokKind::Ident(s) => s,
                _ => return cerr(self.line(), "expected parameter name"),
            };
            self.expect(&TokKind::Colon, "expected ':' after Rust parameter")?;
            let _ty = self.next();
            params.push(p);
            if matches!(self.peek().kind, TokKind::Comma) {
                self.next();
            } else {
                break;
            }
        }
        self.expect(&TokKind::RParen, "expected ')'")?;
        if matches!(self.peek().kind, TokKind::Arrow) {
            self.next();
            let _ret_ty = self.next();
        }
        let body = self.parse_block()?;
        Ok(Function { name, params, body })
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, CompileError> {
        self.expect(&TokKind::LBrace, "expected '{'")?;
        let mut out = Vec::new();
        while !matches!(self.peek().kind, TokKind::RBrace | TokKind::Eof) {
            out.push(self.parse_stmt()?);
        }
        self.expect(&TokKind::RBrace, "expected '}'")?;
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, CompileError> {
        let line = self.line();
        if matches!(self.peek().kind, TokKind::Semi) {
            self.next();
            return Ok(Stmt::Expr(line, Expr::Int(0)));
        }
        if self.peek_ident("return") {
            self.next();
            let val = if matches!(self.peek().kind, TokKind::Semi) {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect(&TokKind::Semi, "expected ';' after return")?;
            return Ok(Stmt::Return(line, val));
        }
        if self.peek_ident("break") {
            self.next();
            self.expect(&TokKind::Semi, "expected ';' after break")?;
            return Ok(Stmt::Break(line));
        }
        if self.peek_ident("continue") {
            self.next();
            self.expect(&TokKind::Semi, "expected ';' after continue")?;
            return Ok(Stmt::Continue(line));
        }
        if self.peek_ident("if") {
            self.next();
            let cond = if !self.is_rust && matches!(self.peek().kind, TokKind::LParen) {
                self.next();
                let e = self.parse_expr()?;
                self.expect(&TokKind::RParen, "expected ')'")?;
                e
            } else {
                self.parse_expr()?
            };
            let then_b = if matches!(self.peek().kind, TokKind::LBrace) {
                self.parse_block()?
            } else {
                vec![self.parse_stmt()?]
            };
            let else_b = if self.peek_ident("else") {
                self.next();
                if matches!(self.peek().kind, TokKind::LBrace) {
                    self.parse_block()?
                } else {
                    vec![self.parse_stmt()?]
                }
            } else {
                Vec::new()
            };
            return Ok(Stmt::If(line, cond, then_b, else_b));
        }
        if self.peek_ident("while") {
            self.next();
            let cond = if !self.is_rust && matches!(self.peek().kind, TokKind::LParen) {
                self.next();
                let e = self.parse_expr()?;
                self.expect(&TokKind::RParen, "expected ')'")?;
                e
            } else {
                self.parse_expr()?
            };
            let body = if matches!(self.peek().kind, TokKind::LBrace) {
                self.parse_block()?
            } else {
                vec![self.parse_stmt()?]
            };
            return Ok(Stmt::While(line, cond, body));
        }
        if self.peek_ident("for") {
            self.next();
            if self.is_rust {
                let var = match self.next().kind {
                    TokKind::Ident(s) => s,
                    _ => return cerr(line, "expected loop variable after 'for'"),
                };
                if !self.peek_ident("in") {
                    return cerr(line, "expected 'in' in Rust for-loop");
                }
                self.next();
                let start = self.parse_expr()?;
                self.expect(&TokKind::DotDot, "expected '..' in range expression")?;
                let end = self.parse_expr()?;
                let body = self.parse_block()?;
                let init = Stmt::VarDecl(line, var.clone(), start);
                let cond = Expr::Bin(BinOp::Lt, Expr::Var(var.clone()).into(), end.into());
                let step = Stmt::Assign(line, var.clone(), Expr::Bin(BinOp::Add, Expr::Var(var).into(), Expr::Int(1).into()));
                return Ok(Stmt::For(line, Some(init.into()), Some(cond), Some(step.into()), body));
            } else {
                self.expect(&TokKind::LParen, "expected '(' after 'for'")?;
                let init = if matches!(self.peek().kind, TokKind::Semi) {
                    self.next();
                    None
                } else {
                    Some(self.parse_simple_stmt_no_semi(true)?.into())
                };
                let cond = if matches!(self.peek().kind, TokKind::Semi) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.expect(&TokKind::Semi, "expected ';' after for-condition")?;
                let step = if matches!(self.peek().kind, TokKind::RParen) {
                    None
                } else {
                    Some(self.parse_simple_stmt_no_semi(false)?.into())
                };
                self.expect(&TokKind::RParen, "expected ')'")?;
                let body = if matches!(self.peek().kind, TokKind::LBrace) {
                    self.parse_block()?
                } else {
                    vec![self.parse_stmt()?]
                };
                return Ok(Stmt::For(line, init, cond, step, body));
            }
        }
        if self.peek_ident("printf") || self.peek_ident("println!") || self.peek_ident("print!") {
            return self.parse_printf_stmt(line);
        }
        if self.peek_ident("puts") {
            self.next();
            self.expect(&TokKind::LParen, "expected '('")?;
            let s = match self.next().kind {
                TokKind::Str(v) => v,
                _ => return cerr(line, "puts() expects string literal"),
            };
            self.expect(&TokKind::RParen, "expected ')'")?;
            self.expect(&TokKind::Semi, "expected ';'")?;
            return Ok(Stmt::Print(line, vec![PrintPart::Str(format!("{}\n", s))]));
        }
        if !self.is_rust
            && ((self.peek_ident("std") && matches!(self.peek_n(1).kind, TokKind::ColonColon))
                || self.peek_ident("cout"))
        {
            return self.parse_cout_stmt(line);
        }

        self.parse_simple_stmt_no_semi(true)
    }

    fn parse_simple_stmt_no_semi(&mut self, consume_semi: bool) -> Result<Stmt, CompileError> {
        let line = self.line();
        if self.is_rust && self.peek_ident("let") {
            self.next();
            if self.peek_ident("mut") {
                self.next();
            }
            let name = match self.next().kind {
                TokKind::Ident(s) => s,
                _ => return cerr(line, "expected variable name after 'let'"),
            };
            if matches!(self.peek().kind, TokKind::Colon) {
                self.next();
                let _ty = self.next();
            }
            self.expect(&TokKind::Assign, "expected '=' in let binding")?;
            let val = self.parse_expr()?;
            if consume_semi {
                self.expect(&TokKind::Semi, "expected ';'")?;
            }
            return Ok(Stmt::VarDecl(line, name, val));
        }
        if !self.is_rust && self.is_c_type() {
            self.skip_c_type();
            let name = match self.next().kind {
                TokKind::Ident(s) => s,
                _ => return cerr(line, "expected variable name"),
            };
            let val = if matches!(self.peek().kind, TokKind::Assign) {
                self.next();
                self.parse_expr()?
            } else {
                Expr::Int(0)
            };
            if consume_semi {
                self.expect(&TokKind::Semi, "expected ';'")?;
            }
            return Ok(Stmt::VarDecl(line, name, val));
        }
        if let TokKind::Ident(name) = self.peek().kind.clone() {
            if matches!(self.peek_n(1).kind, TokKind::Assign | TokKind::PlusEq | TokKind::MinusEq) {
                self.next();
                let op = self.next().kind;
                let rhs = self.parse_expr()?;
                if consume_semi {
                    self.expect(&TokKind::Semi, "expected ';'")?;
                }
                let final_expr = match op {
                    TokKind::PlusEq => Expr::Bin(BinOp::Add, Expr::Var(name.clone()).into(), rhs.into()),
                    TokKind::MinusEq => Expr::Bin(BinOp::Sub, Expr::Var(name.clone()).into(), rhs.into()),
                    _ => rhs,
                };
                return Ok(Stmt::Assign(line, name, final_expr));
            }
        }
        let e = self.parse_expr()?;
        if consume_semi {
            self.expect(&TokKind::Semi, "expected ';'")?;
        }
        Ok(Stmt::Expr(line, e))
    }

    fn parse_printf_stmt(&mut self, line: u32) -> Result<Stmt, CompileError> {
        let kw = match self.next().kind {
            TokKind::Ident(s) => s,
            _ => unreachable!(),
        };
        let is_println = kw == "println!";
        self.expect(&TokKind::LParen, "expected '('")?;
        let fmt = match self.next().kind {
            TokKind::Str(s) => s,
            _ => return cerr(line, "first argument must be a format string literal"),
        };
        let mut args = Vec::new();
        while matches!(self.peek().kind, TokKind::Comma) {
            self.next();
            args.push(self.parse_expr()?);
        }
        self.expect(&TokKind::RParen, "expected ')'")?;
        self.expect(&TokKind::Semi, "expected ';'")?;

        let mut parts = Vec::new();
        let mut lit = String::new();
        let mut arg_idx = 0usize;
        let b = fmt.as_bytes();
        let mut i = 0usize;
        while i < b.len() {
            if b[i] == b'%' && i + 1 < b.len() {
                if b[i + 1] == b'%' {
                    lit.push('%');
                    i += 2;
                    continue;
                }
                let mut j = i + 1;
                if fmt[j..].starts_with("ll") { j += 2; }
                else if fmt[j..].starts_with('l') { j += 1; }
                if j < b.len() && matches!(b[j], b'd' | b'i' | b'u' | b'x') {
                    if !lit.is_empty() {
                        parts.push(PrintPart::Str(core::mem::take(&mut lit)));
                    }
                    if let Some(a) = args.get(arg_idx).cloned() {
                        parts.push(PrintPart::Int(a));
                    }
                    arg_idx += 1;
                    i = j + 1;
                    continue;
                }
            } else if fmt[i..].starts_with("{}") {
                if !lit.is_empty() {
                    parts.push(PrintPart::Str(core::mem::take(&mut lit)));
                }
                if let Some(a) = args.get(arg_idx).cloned() {
                    parts.push(PrintPart::Int(a));
                }
                arg_idx += 1;
                i += 2;
                continue;
            }
            let ch = fmt[i..].chars().next().unwrap();
            lit.push(ch);
            i += ch.len_utf8();
        }
        if is_println {
            lit.push('\n');
        }
        if !lit.is_empty() {
            parts.push(PrintPart::Str(lit));
        }
        Ok(Stmt::Print(line, parts))
    }

    fn parse_cout_stmt(&mut self, line: u32) -> Result<Stmt, CompileError> {
        if self.peek_ident("std") {
            self.next();
            self.expect(&TokKind::ColonColon, "expected '::'")?;
        }
        if !self.peek_ident("cout") {
            return cerr(line, "expected 'cout'");
        }
        self.next();
        let mut parts = Vec::new();
        while matches!(self.peek().kind, TokKind::Shl) {
            self.next();
            if self.peek_ident("std") && matches!(self.peek_n(1).kind, TokKind::ColonColon) {
                self.next();
                self.next();
            }
            if self.peek_ident("endl") {
                self.next();
                parts.push(PrintPart::Str(String::from("\n")));
            } else if let TokKind::Str(s) = self.peek().kind.clone() {
                self.next();
                parts.push(PrintPart::Str(s));
            } else {
                parts.push(PrintPart::Int(self.parse_expr()?));
            }
        }
        self.expect(&TokKind::Semi, "expected ';' after cout statement")?;
        Ok(Stmt::Print(line, parts))
    }

    fn parse_expr(&mut self) -> Result<Expr, CompileError> {
        self.parse_or()
    }
    fn parse_or(&mut self) -> Result<Expr, CompileError> {
        let mut l = self.parse_and()?;
        while matches!(self.peek().kind, TokKind::PipePipe) {
            self.next();
            l = Expr::Bin(BinOp::Or, l.into(), self.parse_and()?.into());
        }
        Ok(l)
    }
    fn parse_and(&mut self) -> Result<Expr, CompileError> {
        let mut l = self.parse_bitor()?;
        while matches!(self.peek().kind, TokKind::AmpAmp) {
            self.next();
            l = Expr::Bin(BinOp::And, l.into(), self.parse_bitor()?.into());
        }
        Ok(l)
    }
    fn parse_bitor(&mut self) -> Result<Expr, CompileError> {
        let mut l = self.parse_bitxor()?;
        while matches!(self.peek().kind, TokKind::Pipe) {
            self.next();
            l = Expr::Bin(BinOp::BitOr, l.into(), self.parse_bitxor()?.into());
        }
        Ok(l)
    }
    fn parse_bitxor(&mut self) -> Result<Expr, CompileError> {
        let mut l = self.parse_bitand()?;
        while matches!(self.peek().kind, TokKind::Caret) {
            self.next();
            l = Expr::Bin(BinOp::BitXor, l.into(), self.parse_bitand()?.into());
        }
        Ok(l)
    }
    fn parse_bitand(&mut self) -> Result<Expr, CompileError> {
        let mut l = self.parse_eq()?;
        while matches!(self.peek().kind, TokKind::Amp) {
            self.next();
            l = Expr::Bin(BinOp::BitAnd, l.into(), self.parse_eq()?.into());
        }
        Ok(l)
    }
    fn parse_eq(&mut self) -> Result<Expr, CompileError> {
        let mut l = self.parse_rel()?;
        loop {
            let op = match self.peek().kind {
                TokKind::EqEq => BinOp::Eq,
                TokKind::NotEq => BinOp::Ne,
                _ => break,
            };
            self.next();
            l = Expr::Bin(op, l.into(), self.parse_rel()?.into());
        }
        Ok(l)
    }
    fn parse_rel(&mut self) -> Result<Expr, CompileError> {
        let mut l = self.parse_shift()?;
        loop {
            let op = match self.peek().kind {
                TokKind::Lt => BinOp::Lt,
                TokKind::Le => BinOp::Le,
                TokKind::Gt => BinOp::Gt,
                TokKind::Ge => BinOp::Ge,
                _ => break,
            };
            self.next();
            l = Expr::Bin(op, l.into(), self.parse_shift()?.into());
        }
        Ok(l)
    }
    fn parse_shift(&mut self) -> Result<Expr, CompileError> {
        let mut l = self.parse_add()?;
        loop {
            let op = match self.peek().kind {
                TokKind::Shl => BinOp::Shl,
                TokKind::Shr => BinOp::Shr,
                _ => break,
            };
            self.next();
            l = Expr::Bin(op, l.into(), self.parse_add()?.into());
        }
        Ok(l)
    }
    fn parse_add(&mut self) -> Result<Expr, CompileError> {
        let mut l = self.parse_mul()?;
        loop {
            let op = match self.peek().kind {
                TokKind::Plus => BinOp::Add,
                TokKind::Minus => BinOp::Sub,
                _ => break,
            };
            self.next();
            l = Expr::Bin(op, l.into(), self.parse_mul()?.into());
        }
        Ok(l)
    }
    fn parse_mul(&mut self) -> Result<Expr, CompileError> {
        let mut l = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokKind::Star => BinOp::Mul,
                TokKind::Slash => BinOp::Div,
                TokKind::Percent => BinOp::Mod,
                _ => break,
            };
            self.next();
            l = Expr::Bin(op, l.into(), self.parse_unary()?.into());
        }
        Ok(l)
    }
    fn parse_unary(&mut self) -> Result<Expr, CompileError> {
        match self.peek().kind {
            TokKind::Minus => {
                self.next();
                Ok(Expr::UnaryNeg(self.parse_unary()?.into()))
            }
            TokKind::Bang => {
                self.next();
                Ok(Expr::UnaryNot(self.parse_unary()?.into()))
            }
            _ => self.parse_primary(),
        }
    }
    fn parse_primary(&mut self) -> Result<Expr, CompileError> {
        let t = self.next();
        match t.kind {
            TokKind::Int(n) | TokKind::Char(n) => Ok(Expr::Int(n)),
            TokKind::LParen => {
                let e = self.parse_expr()?;
                self.expect(&TokKind::RParen, "expected ')'")?;
                Ok(e)
            }
            TokKind::Ident(s) => {
                if s == "true" { return Ok(Expr::Int(1)); }
                if s == "false" { return Ok(Expr::Int(0)); }
                if matches!(self.peek().kind, TokKind::LParen) {
                    self.next();
                    let mut args = Vec::new();
                    while !matches!(self.peek().kind, TokKind::RParen) {
                        args.push(self.parse_expr()?);
                        if matches!(self.peek().kind, TokKind::Comma) {
                            self.next();
                        } else {
                            break;
                        }
                    }
                    self.expect(&TokKind::RParen, "expected ')'")?;
                    return Ok(Expr::Call(s, args));
                }
                Ok(Expr::Var(s))
            }
            _ => cerr(t.line, "expected expression"),
        }
    }
}

// ================================================================================================
// Native x86_64 Machine Code Emitter (sysv64 LXEX Payload)
// ================================================================================================

struct Emitter {
    code: Vec<u8>,
    fn_offsets: BTreeMap<String, usize>,
    fn_calls: Vec<(usize, String)>,
    call_print_int: Vec<usize>,
    jmp_div_zero: Vec<usize>,
    strings: Vec<(usize, String)>,
}

impl Emitter {
    fn new() -> Self {
        Self {
            code: Vec::new(),
            fn_offsets: BTreeMap::new(),
            fn_calls: Vec::new(),
            call_print_int: Vec::new(),
            jmp_div_zero: Vec::new(),
            strings: Vec::new(),
        }
    }

    fn emit(&mut self, b: &[u8]) {
        self.code.extend_from_slice(b);
    }

    fn rel32(&mut self) -> usize {
        let p = self.code.len();
        self.emit(&[0, 0, 0, 0]);
        p
    }

    fn patch_rel32(&mut self, field: usize, target: usize) {
        let rel = (target as isize - (field as isize + 4)) as i32;
        self.code[field..field + 4].copy_from_slice(&rel.to_le_bytes());
    }

    fn emit_mov_rax_imm64(&mut self, v: i64) {
        if let Ok(v32) = i32::try_from(v) {
            if v32 >= 0 {
                self.emit(&[0xB8]); // mov eax, imm32 (zero-extends to rax)
                self.emit(&(v32 as u32).to_le_bytes());
            } else {
                self.emit(&[0x48, 0xC7, 0xC0]); // mov rax, sign-ext imm32
                self.emit(&v32.to_le_bytes());
            }
        } else {
            self.emit(&[0x48, 0xB8]);
            self.emit(&v.to_le_bytes());
        }
    }

    fn emit_load_slot(&mut self, slot: u32) {
        let disp = -((slot as i32) * 8);
        if (-128..=127).contains(&disp) {
            self.emit(&[0x48, 0x8B, 0x45, disp as u8]);
        } else {
            self.emit(&[0x48, 0x8B, 0x85]);
            self.emit(&disp.to_le_bytes());
        }
    }

    fn emit_store_slot(&mut self, slot: u32) {
        let disp = -((slot as i32) * 8);
        if (-128..=127).contains(&disp) {
            self.emit(&[0x48, 0x89, 0x45, disp as u8]);
        } else {
            self.emit(&[0x48, 0x89, 0x85]);
            self.emit(&disp.to_le_bytes());
        }
    }

    fn emit_print_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        for chunk in s.as_bytes().chunks(512) {
            let txt = String::from(core::str::from_utf8(chunk).unwrap_or(""));
            self.emit(&[0x48, 0x8D, 0x3D]); // lea rdi, [rip + rel32]
            let pos = self.rel32();
            self.strings.push((pos, txt));
            self.emit(&[0xBE]); // mov esi, imm32
            self.emit(&(chunk.len() as u32).to_le_bytes());
            self.emit(&[0xFF, 0x53, API_PRINT_FN]); // call qword ptr [rbx + 0x30]
        }
    }

    fn compile_module(&mut self, funcs: &[Function]) -> Result<Vec<u8>, CompileError> {
        let main_idx = funcs
            .iter()
            .position(|f| f.name == "main")
            .ok_or_else(|| CompileError { line: 1, message: String::from("missing main() entry point") })?;

        // Entry wrapper jumps straight into main so any helper functions placed before/after execute only when called.
        // Entry sequence: push rbx; push rbp; push r12; mov rbx, rdi; call main; pop r12; pop rbp; pop rbx; ret
        self.emit(&[0x53, 0x55, 0x41, 0x54]);
        self.emit(&[0x48, 0x89, 0xFB]); // mov rbx, rdi
        self.emit(&[0xE8]); // call main
        let call_main = self.rel32();
        self.fn_calls.push((call_main, String::from("main")));
        self.emit(&[0x41, 0x5C, 0x5D, 0x5B, 0xC3]); // pop r12; pop rbp; pop rbx; ret

        // Emit main first, then all helper functions
        self.compile_fn(&funcs[main_idx])?;
        for (i, f) in funcs.iter().enumerate() {
            if i != main_idx {
                self.compile_fn(f)?;
            }
        }

        // Helpers: print_int (input rax = i64, uses [rbx + 0x30]) & div_zero trap
        let print_int_addr = self.emit_print_int_helper();
        for p in core::mem::take(&mut self.call_print_int) {
            self.patch_rel32(p, print_int_addr);
        }

        let div_zero_addr = self.code.len();
        self.emit_mov_rax_imm64(-1);
        self.emit(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]); // mov rsp, rbp; pop rbp; ret
        for p in core::mem::take(&mut self.jmp_div_zero) {
            self.patch_rel32(p, div_zero_addr);
        }

        // Patch function calls
        let calls = core::mem::take(&mut self.fn_calls);
        for (field, target_name) in calls {
            let target = self
                .fn_offsets
                .get(&target_name)
                .copied()
                .ok_or_else(|| CompileError { line: 1, message: format!("undefined function '{}'", target_name) })?;
            self.patch_rel32(field, target);
        }

        // Append read-only string pool
        let strings = core::mem::take(&mut self.strings);
        for (field, text) in strings {
            let addr = self.code.len();
            self.emit(text.as_bytes());
            self.patch_rel32(field, addr);
        }

        if self.code.len() > MAX_PAYLOAD {
            return cerr(0, "compiled binary exceeds 32 KiB LXEX limit");
        }
        Ok(core::mem::take(&mut self.code))
    }

    fn compile_fn(&mut self, f: &Function) -> Result<(), CompileError> {
        let start = self.code.len();
        self.fn_offsets.insert(f.name.clone(), start);
        if f.params.len() > 6 {
            return cerr(1, "functions support at most 6 parameters");
        }

        let mut vars: BTreeMap<String, u32> = BTreeMap::new();
        let mut next_slot = 1u32;
        for p in &f.params {
            vars.insert(p.clone(), next_slot);
            next_slot += 1;
        }

        // Prologue: push rbp; mov rbp, rsp; sub rsp, frame16
        self.emit(&[0x55, 0x48, 0x89, 0xE5]);
        self.emit(&[0x48, 0x81, 0xEC]);
        let frame_fixup = self.rel32();

        // Save incoming arg registers into parameter slots
        const ARG_STORES: [[u8; 4]; 6] = [
            [0x48, 0x89, 0x7D, 0x00], // rdi -> [rbp + disp]
            [0x48, 0x89, 0x75, 0x00], // rsi
            [0x48, 0x89, 0x55, 0x00], // rdx
            [0x48, 0x89, 0x4D, 0x00], // rcx
            [0x4C, 0x89, 0x45, 0x00], // r8
            [0x4C, 0x89, 0x4D, 0x00], // r9
        ];
        for i in 0..f.params.len() {
            let disp = (-(((i as i32) + 1) * 8)) as u8;
            let mut insn = ARG_STORES[i];
            insn[3] = disp;
            self.emit(&insn);
        }

        let mut loop_stack: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
        let mut ret_jumps: Vec<usize> = Vec::new();
        for st in &f.body {
            self.compile_stmt(st, &mut vars, &mut next_slot, &mut loop_stack, &mut ret_jumps)?;
        }
        // Default return 0 if fell off end
        self.emit(&[0x31, 0xC0]); // xor eax, eax

        let epilogue = self.code.len();
        for rj in ret_jumps {
            self.patch_rel32(rj, epilogue);
        }
        let nvars = (next_slot - 1).max(1) as u32;
        let frame_bytes = (nvars * 8 + 15) & !15;
        self.code[frame_fixup..frame_fixup + 4].copy_from_slice(&frame_bytes.to_le_bytes());

        self.emit(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]); // mov rsp, rbp; pop rbp; ret
        Ok(())
    }

    fn compile_stmt(
        &mut self,
        st: &Stmt,
        vars: &mut BTreeMap<String, u32>,
        next_slot: &mut u32,
        loops: &mut Vec<(Vec<usize>, Vec<usize>)>,
        rets: &mut Vec<usize>,
    ) -> Result<(), CompileError> {
        match st {
            Stmt::VarDecl(_line, name, expr) => {
                self.compile_expr(expr, vars, *line_of(st))?;
                let slot = if let Some(&s) = vars.get(name) {
                    s
                } else {
                    let s = *next_slot;
                    *next_slot += 1;
                    vars.insert(name.clone(), s);
                    s
                };
                self.emit_store_slot(slot);
            }
            Stmt::Assign(line, name, expr) => {
                self.compile_expr(expr, vars, *line)?;
                let slot = *vars.get(name).ok_or_else(|| CompileError {
                    line: *line,
                    message: format!("undeclared variable '{}'", name),
                })?;
                self.emit_store_slot(slot);
            }
            Stmt::Return(line, opt_e) => {
                if let Some(e) = opt_e {
                    self.compile_expr(e, vars, *line)?;
                } else {
                    self.emit(&[0x31, 0xC0]);
                }
                self.emit(&[0xE9]);
                let p = self.rel32();
                rets.push(p);
            }
            Stmt::Expr(line, e) => {
                self.compile_expr(e, vars, *line)?;
            }
            Stmt::Print(line, parts) => {
                for p in parts {
                    match p {
                        PrintPart::Str(s) => self.emit_print_str(s),
                        PrintPart::Int(e) => {
                            self.compile_expr(e, vars, *line)?;
                            self.emit(&[0xE8]);
                            let c = self.rel32();
                            self.call_print_int.push(c);
                        }
                    }
                }
            }
            Stmt::Break(line) => {
                let Some(top) = loops.last_mut() else {
                    return cerr(*line, "'break' outside of loop");
                };
                self.emit(&[0xE9]);
                let p = self.rel32();
                top.0.push(p);
            }
            Stmt::Continue(line) => {
                let Some(top) = loops.last_mut() else {
                    return cerr(*line, "'continue' outside of loop");
                };
                self.emit(&[0xE9]);
                let p = self.rel32();
                top.1.push(p);
            }
            Stmt::If(line, cond, then_b, else_b) => {
                self.compile_expr(cond, vars, *line)?;
                self.emit(&[0x48, 0x85, 0xC0, 0x0F, 0x84]); // test rax, rax; jz else
                let jz_else = self.rel32();
                for s in then_b {
                    self.compile_stmt(s, vars, next_slot, loops, rets)?;
                }
                if else_b.is_empty() {
                    let end = self.code.len();
                    self.patch_rel32(jz_else, end);
                } else {
                    self.emit(&[0xE9]); // jmp end
                    let jmp_end = self.rel32();
                    let else_start = self.code.len();
                    self.patch_rel32(jz_else, else_start);
                    for s in else_b {
                        self.compile_stmt(s, vars, next_slot, loops, rets)?;
                    }
                    let end = self.code.len();
                    self.patch_rel32(jmp_end, end);
                }
            }
            Stmt::While(line, cond, body) => {
                let head = self.code.len();
                self.compile_expr(cond, vars, *line)?;
                self.emit(&[0x48, 0x85, 0xC0, 0x0F, 0x84]);
                let jz_exit = self.rel32();
                loops.push((Vec::new(), Vec::new()));
                for s in body {
                    self.compile_stmt(s, vars, next_slot, loops, rets)?;
                }
                let (breaks, conts) = loops.pop().unwrap();
                for c in conts {
                    self.patch_rel32(c, head);
                }
                self.emit(&[0xE9]);
                let back = self.rel32();
                self.patch_rel32(back, head);
                let exit = self.code.len();
                self.patch_rel32(jz_exit, exit);
                for b in breaks {
                    self.patch_rel32(b, exit);
                }
            }
            Stmt::For(line, init, cond, step, body) => {
                if let Some(i) = init {
                    self.compile_stmt(i, vars, next_slot, loops, rets)?;
                }
                let head = self.code.len();
                let jz_exit = if let Some(c) = cond {
                    self.compile_expr(c, vars, *line)?;
                    self.emit(&[0x48, 0x85, 0xC0, 0x0F, 0x84]);
                    Some(self.rel32())
                } else {
                    None
                };
                loops.push((Vec::new(), Vec::new()));
                for s in body {
                    self.compile_stmt(s, vars, next_slot, loops, rets)?;
                }
                let step_addr = self.code.len();
                if let Some(st_s) = step {
                    self.compile_stmt(st_s, vars, next_slot, loops, rets)?;
                }
                let (breaks, conts) = loops.pop().unwrap();
                for c in conts {
                    self.patch_rel32(c, step_addr);
                }
                self.emit(&[0xE9]);
                let back = self.rel32();
                self.patch_rel32(back, head);
                let exit = self.code.len();
                if let Some(jz) = jz_exit {
                    self.patch_rel32(jz, exit);
                }
                for b in breaks {
                    self.patch_rel32(b, exit);
                }
            }
        }
        Ok(())
    }

    fn compile_expr(&mut self, expr: &Expr, vars: &BTreeMap<String, u32>, line: u32) -> Result<(), CompileError> {
        match expr {
            Expr::Int(n) => self.emit_mov_rax_imm64(*n),
            Expr::Var(name) => {
                let slot = *vars.get(name).ok_or_else(|| CompileError {
                    line,
                    message: format!("undeclared variable '{}'", name),
                })?;
                self.emit_load_slot(slot);
            }
            Expr::UnaryNeg(x) => {
                self.compile_expr(x, vars, line)?;
                self.emit(&[0x48, 0xF7, 0xD8]); // neg rax
            }
            Expr::UnaryNot(x) => {
                self.compile_expr(x, vars, line)?;
                self.emit(&[0x48, 0x85, 0xC0, 0x0F, 0x94, 0xC0, 0x48, 0x0F, 0xB6, 0xC0]);
            }
            Expr::Bin(BinOp::And, l, r) => {
                self.compile_expr(l, vars, line)?;
                self.emit(&[0x48, 0x85, 0xC0, 0x0F, 0x84]);
                let jf = self.rel32();
                self.compile_expr(r, vars, line)?;
                self.emit(&[0x48, 0x85, 0xC0, 0x0F, 0x95, 0xC0, 0x48, 0x0F, 0xB6, 0xC0, 0xEB, 0x02]);
                let f = self.code.len();
                self.patch_rel32(jf, f);
                self.emit(&[0x31, 0xC0]);
            }
            Expr::Bin(BinOp::Or, l, r) => {
                self.compile_expr(l, vars, line)?;
                self.emit(&[0x48, 0x85, 0xC0, 0x0F, 0x85]);
                let jt = self.rel32();
                self.compile_expr(r, vars, line)?;
                self.emit(&[0x48, 0x85, 0xC0, 0x0F, 0x95, 0xC0, 0x48, 0x0F, 0xB6, 0xC0, 0xEB, 0x05]);
                let t = self.code.len();
                self.patch_rel32(jt, t);
                self.emit(&[0xB8, 0x01, 0x00, 0x00, 0x00]);
            }
            Expr::Bin(op, l, r) => {
                self.compile_expr(l, vars, line)?;
                self.emit(&[0x50]); // push rax
                self.compile_expr(r, vars, line)?;
                self.emit(&[0x48, 0x89, 0xC1, 0x58]); // mov rcx, rax; pop rax
                match op {
                    BinOp::Add => self.emit(&[0x48, 0x01, 0xC8]),
                    BinOp::Sub => self.emit(&[0x48, 0x29, 0xC8]),
                    BinOp::Mul => self.emit(&[0x48, 0x0F, 0xAF, 0xC1]),
                    BinOp::Div | BinOp::Mod => {
                        self.emit(&[0x48, 0x85, 0xC9, 0x0F, 0x84]);
                        let jz = self.rel32();
                        self.jmp_div_zero.push(jz);
                        self.emit(&[0x48, 0x99, 0x48, 0xF7, 0xF9]);
                        if *op == BinOp::Mod {
                            self.emit(&[0x48, 0x89, 0xD0]); // mov rax, rdx
                        }
                    }
                    BinOp::BitAnd => self.emit(&[0x48, 0x21, 0xC8]),
                    BinOp::BitOr => self.emit(&[0x48, 0x09, 0xC8]),
                    BinOp::BitXor => self.emit(&[0x48, 0x31, 0xC8]),
                    BinOp::Shl => self.emit(&[0x48, 0xD3, 0xE0]),
                    BinOp::Shr => self.emit(&[0x48, 0xD3, 0xF8]),
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        let cc = match op {
                            BinOp::Eq => 0x94,
                            BinOp::Ne => 0x95,
                            BinOp::Lt => 0x9C,
                            BinOp::Le => 0x9E,
                            BinOp::Gt => 0x9F,
                            BinOp::Ge => 0x9D,
                            _ => 0x94,
                        };
                        self.emit(&[0x48, 0x39, 0xC8, 0x0F, cc, 0xC0, 0x48, 0x0F, 0xB6, 0xC0]);
                    }
                    BinOp::And | BinOp::Or => unreachable!(),
                }
            }
            Expr::Call(name, args) => {
                if args.len() > 6 {
                    return cerr(line, "calls support at most 6 arguments");
                }
                for a in args {
                    self.compile_expr(a, vars, line)?;
                    self.emit(&[0x50]); // push rax
                }
                for idx in (0..args.len()).rev() {
                    match idx {
                        0 => self.emit(&[0x5F]),
                        1 => self.emit(&[0x5E]),
                        2 => self.emit(&[0x5A]),
                        3 => self.emit(&[0x59]),
                        4 => self.emit(&[0x41, 0x58]),
                        5 => self.emit(&[0x41, 0x59]),
                        _ => {}
                    }
                }
                self.emit(&[0xE8]);
                let p = self.rel32();
                self.fn_calls.push((p, name.clone()));
            }
        }
        Ok(())
    }

    fn emit_print_int_helper(&mut self) -> usize {
        let addr = self.code.len();
        // push rbp; mov rbp, rsp; sub rsp, 48
        self.emit(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xEC, 48]);
        // rdi = rbp - 1 (walk backwards), r10 = rbp, r8d = neg flag
        self.emit(&[0x48, 0x8D, 0x7D, 0xFF]); // lea rdi, [rbp - 1]
        self.emit(&[0x49, 0x89, 0xEA]); // mov r10, rbp
        self.emit(&[0x45, 0x31, 0xC0]); // xor r8d, r8d
        self.emit(&[0x48, 0x85, 0xC0]); // test rax, rax
        self.emit(&[0x79, 0x06]); // jns +6
        self.emit(&[0x48, 0xF7, 0xD8]); // neg rax
        self.emit(&[0x41, 0xB0, 0x01]); // mov r8b, 1
        // mov ecx, 10
        self.emit(&[0xB9, 10, 0, 0, 0]);
        // loop:
        let loop_top = self.code.len();
        self.emit(&[0x31, 0xD2]); // xor edx, edx
        self.emit(&[0x48, 0xF7, 0xF1]); // div rcx (unsigned rax / 10 -> rax, rdx)
        self.emit(&[0x80, 0xC2, b'0']); // add dl, '0'
        self.emit(&[0x88, 0x17]); // mov [rdi], dl
        self.emit(&[0x48, 0xFF, 0xCF]); // dec rdi
        self.emit(&[0x48, 0x85, 0xC0]); // test rax, rax
        let rel = (loop_top as isize - (self.code.len() as isize + 2)) as i8;
        self.emit(&[0x75, rel as u8]); // jnz loop_top
        // if r8b != 0 write '-'
        self.emit(&[0x45, 0x84, 0xC0]); // test r8b, r8b
        self.emit(&[0x74, 0x06]); // jz +6
        self.emit(&[0xC6, 0x07, b'-']); // mov byte ptr [rdi], '-'
        self.emit(&[0x48, 0xFF, 0xCF]); // dec rdi
        // start = rdi + 1, len = r10 - start
        self.emit(&[0x48, 0xFF, 0xC7]); // inc rdi
        self.emit(&[0x4C, 0x89, 0xD6]); // mov rsi, r10
        self.emit(&[0x48, 0x29, 0xFE]); // sub rsi, rdi
        self.emit(&[0xFF, 0x53, API_PRINT_FN]); // call qword ptr [rbx + 0x30]
        self.emit(&[0x48, 0x89, 0xEC, 0x5D, 0xC3]); // mov rsp, rbp; pop rbp; ret
        addr
    }
}

fn line_of(s: &Stmt) -> &u32 {
    match s {
        Stmt::VarDecl(l, _, _)
        | Stmt::Assign(l, _, _)
        | Stmt::Return(l, _)
        | Stmt::Expr(l, _)
        | Stmt::Print(l, _)
        | Stmt::If(l, _, _, _)
        | Stmt::While(l, _, _)
        | Stmt::For(l, _, _, _, _)
        | Stmt::Break(l)
        | Stmt::Continue(l) => l,
    }
}

/// Compiles C source to a native `x86_64` LXEX code payload.
pub fn compile_c_to_payload(src: &str) -> Result<Vec<u8>, CompileError> {
    let toks = lex_c_like(src, false)?;
    let funcs = Parser { toks, pos: 0, is_rust: false }.parse_program()?;
    Emitter::new().compile_module(&funcs)
}

/// Compiles C++ source (including `std::cout << ... << std::endl`) to a native `x86_64` LXEX code payload.
pub fn compile_cpp_to_payload(src: &str) -> Result<Vec<u8>, CompileError> {
    compile_c_to_payload(src)
}

/// Compiles Rust subset source (`fn`, `let`, `println!`, `for i in a..b`) to a native `x86_64` LXEX code payload.
pub fn compile_rust_to_payload(src: &str) -> Result<Vec<u8>, CompileError> {
    let toks = lex_c_like(src, true)?;
    let funcs = Parser { toks, pos: 0, is_rust: true }.parse_program()?;
    Emitter::new().compile_module(&funcs)
}

// ================================================================================================
// Real x86_64 Intel-Syntax Assembler (`compile_asm_to_payload`)
// ================================================================================================

fn reg_code(name: &str) -> Option<(u8, bool)> {
    // Returns (3-bit reg code, requires REX.B/R ext bit)
    match name.to_ascii_lowercase().as_str() {
        "rax" | "eax" => Some((0, false)),
        "rcx" | "ecx" => Some((1, false)),
        "rdx" | "edx" => Some((2, false)),
        "rbx" | "ebx" => Some((3, false)),
        "rsp" | "esp" => Some((4, false)),
        "rbp" | "ebp" => Some((5, false)),
        "rsi" | "esi" => Some((6, false)),
        "rdi" | "edi" => Some((7, false)),
        "r8"  | "r8d" => Some((0, true)),
        "r9"  | "r9d" => Some((1, true)),
        "r10" | "r10d" => Some((2, true)),
        "r11" | "r11d" => Some((3, true)),
        "r12" | "r12d" => Some((4, true)),
        "r13" | "r13d" => Some((5, true)),
        "r14" | "r14d" => Some((6, true)),
        "r15" | "r15d" => Some((7, true)),
        _ => None,
    }
}

fn parse_imm(s: &str) -> Option<i64> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()
    } else if let Some(neg) = t.strip_prefix("-0x").or_else(|| t.strip_prefix("-0X")) {
        i64::from_str_radix(neg, 16).ok().map(|v| -v)
    } else {
        t.parse::<i64>().ok()
    }
}

fn unescape_asm_str(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(o) => out.push(o),
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Assembles Intel-syntax `x86_64` assembly with labels, GPR ops, branches, calls, and `print "..."`.
pub fn compile_asm_to_payload(src: &str) -> Result<Vec<u8>, CompileError> {
    let mut code: Vec<u8> = Vec::new();
    let mut labels: BTreeMap<String, usize> = BTreeMap::new();
    let mut rel_fixups: Vec<(usize, String, u32)> = Vec::new();
    let mut strings: Vec<(usize, String)> = Vec::new();

    // Wrapper preserves rbx, rbp, r12 across user assembly and sets rbx = LegacyRuntimeApi ptr
    code.extend_from_slice(&[0x53, 0x55, 0x41, 0x54, 0x48, 0x89, 0xFB, 0xE8]);
    let entry_call = code.len();
    code.extend_from_slice(&[0, 0, 0, 0]);
    code.extend_from_slice(&[0x41, 0x5C, 0x5D, 0x5B, 0xC3]);

    let user_start = code.len();
    let mut saw_main = false;

    for (idx, raw) in src.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let line = raw.split(';').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let line = if let Some((lbl, rest)) = line.split_once(':') {
            let lname = lbl.trim();
            if !lname.is_empty() && !lname.contains(' ') {
                if lname == "main" {
                    saw_main = true;
                }
                labels.insert(String::from(lname), code.len());
                rest.trim()
            } else {
                line
            }
        } else {
            line
        };
        if line.is_empty() {
            continue;
        }

        let (op, rest) = match line.find(|c: char| c.is_whitespace()) {
            Some(sp) => (&line[..sp], line[sp..].trim()),
            None => (line, ""),
        };
        let op_low = op.to_ascii_lowercase();
        match op_low.as_str() {
            "nop" => code.push(0x90),
            "ret" => code.push(0xC3),
            "print" => {
                let s = rest.trim();
                if !(s.starts_with('"') && s.ends_with('"') && s.len() >= 2) {
                    return cerr(line_no, "print expects quoted string literal");
                }
                let text = unescape_asm_str(&s[1..s.len() - 1]);
                code.extend_from_slice(&[0x48, 0x8D, 0x3D]);
                let p = code.len();
                code.extend_from_slice(&[0, 0, 0, 0]);
                strings.push((p, text.clone()));
                code.push(0xBE);
                code.extend_from_slice(&(text.len() as u32).to_le_bytes());
                code.extend_from_slice(&[0xFF, 0x53, API_PRINT_FN]);
            }
            "push" | "pop" | "inc" | "dec" => {
                let (rc, ext) = reg_code(rest).ok_or_else(|| CompileError { line: line_no, message: format!("unknown register '{}'", rest) })?;
                match op_low.as_str() {
                    "push" => {
                        if ext { code.push(0x41); }
                        code.push(0x50 + rc);
                    }
                    "pop" => {
                        if ext { code.push(0x41); }
                        code.push(0x58 + rc);
                    }
                    "inc" => {
                        code.push(if ext { 0x49 } else { 0x48 });
                        code.extend_from_slice(&[0xFF, 0xC0 + rc]);
                    }
                    _ => {
                        code.push(if ext { 0x49 } else { 0x48 });
                        code.extend_from_slice(&[0xFF, 0xC8 + rc]);
                    }
                }
            }
            "jmp" | "call" | "je" | "jz" | "jne" | "jnz" | "jl" | "jle" | "jg" | "jge" => {
                if rest.is_empty() {
                    return cerr(line_no, "missing jump/call target label");
                }
                match op_low.as_str() {
                    "jmp" => code.push(0xE9),
                    "call" => code.push(0xE8),
                    "je" | "jz" => code.extend_from_slice(&[0x0F, 0x84]),
                    "jne" | "jnz" => code.extend_from_slice(&[0x0F, 0x85]),
                    "jl" => code.extend_from_slice(&[0x0F, 0x8C]),
                    "jle" => code.extend_from_slice(&[0x0F, 0x8E]),
                    "jg" => code.extend_from_slice(&[0x0F, 0x8F]),
                    "jge" => code.extend_from_slice(&[0x0F, 0x8D]),
                    _ => {}
                }
                let p = code.len();
                code.extend_from_slice(&[0, 0, 0, 0]);
                rel_fixups.push((p, String::from(rest), line_no));
            }
            "mov" | "add" | "sub" | "xor" | "and" | "or" | "cmp" | "test" | "imul" => {
                let (dst_s, src_s) = rest.split_once(',').ok_or_else(|| CompileError {
                    line: line_no,
                    message: String::from("expected 'dst, src' operands"),
                })?;
                let (dc, dext) = reg_code(dst_s.trim()).ok_or_else(|| CompileError {
                    line: line_no,
                    message: format!("unknown destination register '{}'", dst_s.trim()),
                })?;
                let src_t = src_s.trim();
                if let Some((sc, sext)) = reg_code(src_t) {
                    if op_low == "imul" {
                        let rex = 0x48 | if dext { 4 } else { 0 } | if sext { 1 } else { 0 };
                        code.extend_from_slice(&[rex, 0x0F, 0xAF, 0xC0 | (dc << 3) | sc]);
                    } else {
                        let opc = match op_low.as_str() {
                            "mov" => 0x89,
                            "add" => 0x01,
                            "sub" => 0x29,
                            "xor" => 0x31,
                            "and" => 0x21,
                            "or" => 0x09,
                            "cmp" => 0x39,
                            "test" => 0x85,
                            _ => 0x89,
                        };
                        let rex = 0x48 | if sext { 4 } else { 0 } | if dext { 1 } else { 0 };
                        code.extend_from_slice(&[rex, opc, 0xC0 | (sc << 3) | dc]);
                    }
                } else if let Some(imm) = parse_imm(src_t) {
                    if op_low == "mov" {
                        if let Ok(v32) = i32::try_from(imm) {
                            let rex = 0x48 | if dext { 1 } else { 0 };
                            code.extend_from_slice(&[rex, 0xC7, 0xC0 | dc]);
                            code.extend_from_slice(&v32.to_le_bytes());
                        } else {
                            let rex = 0x48 | if dext { 1 } else { 0 };
                            code.extend_from_slice(&[rex, 0xB8 + dc]);
                            code.extend_from_slice(&imm.to_le_bytes());
                        }
                    } else if op_low == "imul" {
                        let imm32 = i32::try_from(imm).map_err(|_| CompileError { line: line_no, message: String::from("immediate out of 32-bit range") })?;
                        let rex = 0x48 | if dext { 5 } else { 0 };
                        code.extend_from_slice(&[rex, 0x69, 0xC0 | (dc << 3) | dc]);
                        code.extend_from_slice(&imm32.to_le_bytes());
                    } else {
                        let imm32 = i32::try_from(imm).map_err(|_| CompileError { line: line_no, message: String::from("immediate out of 32-bit range") })?;
                        let sub_op = match op_low.as_str() {
                            "add" => 0,
                            "or" => 1,
                            "and" => 4,
                            "sub" => 5,
                            "xor" => 6,
                            "cmp" => 7,
                            _ => return cerr(line_no, "immediate not supported for this mnemonic"),
                        };
                        let rex = 0x48 | if dext { 1 } else { 0 };
                        code.extend_from_slice(&[rex, 0x81, 0xC0 | (sub_op << 3) | dc]);
                        code.extend_from_slice(&imm32.to_le_bytes());
                    }
                } else {
                    return cerr(line_no, &format!("invalid source operand '{}'", src_t));
                }
            }
            _ => return cerr(line_no, &format!("unsupported x86_64 instruction '{}'", op)),
        }
    }

    if code.last() != Some(&0xC3) {
        code.push(0xC3); // safe implicit ret
    }

    let entry_target = if saw_main {
        *labels.get("main").unwrap_or(&user_start)
    } else {
        user_start
    };
    let entry_rel = (entry_target as isize - (entry_call as isize + 4)) as i32;
    code[entry_call..entry_call + 4].copy_from_slice(&entry_rel.to_le_bytes());

    for (field, lbl, line_no) in rel_fixups {
        let tgt = labels.get(&lbl).copied().ok_or_else(|| CompileError {
            line: line_no,
            message: format!("undefined label '{}'", lbl),
        })?;
        let rel = (tgt as isize - (field as isize + 4)) as i32;
        code[field..field + 4].copy_from_slice(&rel.to_le_bytes());
    }

    for (field, text) in strings {
        let addr = code.len();
        code.extend_from_slice(text.as_bytes());
        let rel = (addr as isize - (field as isize + 4)) as i32;
        code[field..field + 4].copy_from_slice(&rel.to_le_bytes());
    }

    if code.len() > MAX_PAYLOAD {
        return cerr(0, "assembled binary exceeds 32 KiB LXEX limit");
    }
    Ok(code)
}

#[no_mangle]
pub extern "C" fn cc_abi_version() -> u32 {
    CC_ABI_VERSION
}
