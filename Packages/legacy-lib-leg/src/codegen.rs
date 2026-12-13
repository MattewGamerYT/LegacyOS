//! x86-64 code generator for Leg.
//!
//! Output is a flat position-independent payload for the LXEX loader: it is entered with the
//! runtime API pointer in `rdi` (System V ABI) and returns the exit code in `rax`.
//!
//! Register use: `rbx` = API pointer (preserved), `rbp` = frame base, `rax` = expression result,
//! `rcx` = right operand. Every variable lives in an 8-byte stack slot below `rbp`.

use crate::ast::{BinOp, Expr, Stmt};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// Offset of `print_fn` inside `LegacyRuntimeApi` (u32 + u32 + 4 * u64 + ... see legacy-lib-sys).
pub const API_PRINT_FN: u8 = 0x30;
/// The loader maps one 4 KiB page.
pub const MAX_PAYLOAD: usize = 4096;
/// Exit code returned when the program divides by zero.
pub const EXIT_DIV_ZERO: i64 = -1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileError {
    pub line: u32,
    pub msg: String,
}

struct Gen {
    code: Vec<u8>,
    vars: BTreeMap<String, u32>,
    nvars: u32,
    /// Positions of `rel32` fields to patch with the address of the shared helpers.
    call_print_int: Vec<usize>,
    jmp_div_zero: Vec<usize>,
    /// String literals: (position of the `lea` displacement, text).
    strings: Vec<(usize, String)>,
    /// Positions of `sub rsp, imm32` frame sizes, patched once the variable count is known.
    frame_fixups: Vec<usize>,
}

fn err<T>(line: u32, msg: &str) -> Result<T, CompileError> {
    Err(CompileError { line, msg: String::from(msg) })
}

impl Gen {
    fn emit(&mut self, b: &[u8]) {
        self.code.extend_from_slice(b);
    }

    fn rel32_placeholder(&mut self) -> usize {
        let p = self.code.len();
        self.emit(&[0, 0, 0, 0]);
        p
    }

    fn patch_rel32(&mut self, field: usize, target: usize) {
        let rel = target as i64 - (field as i64 + 4);
        self.code[field..field + 4].copy_from_slice(&(rel as i32).to_le_bytes());
    }

    fn slot(&self, name: &str, line: u32) -> Result<i32, CompileError> {
        match self.vars.get(name) {
            Some(i) => Ok(-8 * (*i as i32 + 1)),
            None => err(line, &alloc::format!("unknown variable '{}'", name)),
        }
    }

    fn load_const(&mut self, n: i64) {
        if n == 0 {
            self.emit(&[0x31, 0xC0]); // xor eax, eax
        } else if (i32::MIN as i64..=i32::MAX as i64).contains(&n) {
            self.emit(&[0x48, 0xC7, 0xC0]); // mov rax, imm32 (sign extended)
            self.emit(&(n as i32).to_le_bytes());
        } else {
            self.emit(&[0x48, 0xB8]); // movabs rax, imm64
            self.emit(&n.to_le_bytes());
        }
    }

    fn expr(&mut self, e: &Expr) -> Result<(), CompileError> {
        match e {
            Expr::Num(n) => self.load_const(*n),
            Expr::Var(name, line) => {
                let d = self.slot(name, *line)?;
                self.emit(&[0x48, 0x8B, 0x85]); // mov rax, [rbp + disp32]
                self.emit(&d.to_le_bytes());
            }
            Expr::Neg(inner) => {
                self.expr(inner)?;
                self.emit(&[0x48, 0xF7, 0xD8]); // neg rax
            }
            Expr::Not(inner) => {
                self.expr(inner)?;
                self.emit(&[0x48, 0x85, 0xC0]); // test rax, rax
                self.emit(&[0x0F, 0x94, 0xC0]); // sete al
                self.emit(&[0x48, 0x0F, 0xB6, 0xC0]); // movzx rax, al
            }
            Expr::Bin(BinOp::And, l, r) => self.short_circuit(l, r, true)?,
            Expr::Bin(BinOp::Or, l, r) => self.short_circuit(l, r, false)?,
            Expr::Bin(op, l, r) => {
                self.expr(l)?;
                self.emit(&[0x50]); // push rax
                self.expr(r)?;
                self.emit(&[0x48, 0x89, 0xC1]); // mov rcx, rax
                self.emit(&[0x58]); // pop rax   (left in rax, right in rcx)
                self.binop(*op);
            }
        }
        Ok(())
    }

    fn binop(&mut self, op: BinOp) {
        match op {
            BinOp::Add => self.emit(&[0x48, 0x01, 0xC8]), // add rax, rcx
            BinOp::Sub => self.emit(&[0x48, 0x29, 0xC8]), // sub rax, rcx
            BinOp::Mul => self.emit(&[0x48, 0x0F, 0xAF, 0xC1]), // imul rax, rcx
            BinOp::Div | BinOp::Rem => {
                self.emit(&[0x48, 0x85, 0xC9]); // test rcx, rcx
                self.emit(&[0x0F, 0x84]); // jz div_zero (rel32)
                let f = self.rel32_placeholder();
                self.jmp_div_zero.push(f);
                // INT64_MIN / -1 raises #DE (overflow) on x86, which would take the kernel down.
                // Handle it: dividing by -1 is the same as negating, and the remainder is 0.
                self.emit(&[0x48, 0x83, 0xF9, 0xFF]); // cmp rcx, -1
                self.emit(&[0x75]); // jne normal
                let jne = self.code.len();
                self.emit(&[0]);
                if op == BinOp::Div {
                    self.emit(&[0x48, 0xF7, 0xD8]); // neg rax
                } else {
                    self.emit(&[0x31, 0xC0]); // xor eax, eax
                }
                self.emit(&[0xEB]); // jmp done
                let jmp = self.code.len();
                self.emit(&[0]);
                self.code[jne] = (self.code.len() - jne - 1) as u8;
                self.emit(&[0x48, 0x99]); // cqo
                self.emit(&[0x48, 0xF7, 0xF9]); // idiv rcx
                if op == BinOp::Rem {
                    self.emit(&[0x48, 0x89, 0xD0]); // mov rax, rdx
                }
                self.code[jmp] = (self.code.len() - jmp - 1) as u8;
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                self.emit(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
                let setcc = match op {
                    BinOp::Eq => 0x94,
                    BinOp::Ne => 0x95,
                    BinOp::Lt => 0x9C,
                    BinOp::Le => 0x9E,
                    BinOp::Gt => 0x9F,
                    _ => 0x9D,
                };
                self.emit(&[0x0F, setcc, 0xC0]); // setcc al
                self.emit(&[0x48, 0x0F, 0xB6, 0xC0]); // movzx rax, al
            }
            BinOp::And | BinOp::Or => unreachable!("handled by short_circuit"),
        }
    }

    /// `a && b` / `a || b`: the right side is only evaluated when it can change the result.
    fn short_circuit(&mut self, l: &Expr, r: &Expr, is_and: bool) -> Result<(), CompileError> {
        self.expr(l)?;
        self.emit(&[0x48, 0x85, 0xC0]); // test rax, rax
        // and: skip right if left == 0 (jz); or: skip right if left != 0 (jnz)
        self.emit(&[0x0F, if is_and { 0x84 } else { 0x85 }]);
        let skip = self.rel32_placeholder();
        self.expr(r)?;
        let end = self.code.len();
        self.patch_rel32(skip, end);
        // Normalise either path to 0 or 1.
        self.emit(&[0x48, 0x85, 0xC0]); // test rax, rax
        self.emit(&[0x0F, 0x95, 0xC0]); // setne al
        self.emit(&[0x48, 0x0F, 0xB6, 0xC0]); // movzx rax, al
        Ok(())
    }

    fn stmts(&mut self, list: &[Stmt]) -> Result<(), CompileError> {
        for s in list {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), CompileError> {
        match s {
            Stmt::Let(name, e, line) => {
                self.expr(e)?;
                // A redeclaration reuses the slot, so loops cannot grow the frame.
                let idx = match self.vars.get(name) {
                    Some(i) => *i,
                    None => {
                        let i = self.nvars;
                        self.nvars += 1;
                        self.vars.insert(name.clone(), i);
                        i
                    }
                };
                let _ = line;
                self.emit(&[0x48, 0x89, 0x85]); // mov [rbp + disp32], rax
                self.emit(&(-8 * (idx as i32 + 1)).to_le_bytes());
            }
            Stmt::Assign(name, e, line) => {
                self.expr(e)?;
                let d = self.slot(name, *line)?;
                self.emit(&[0x48, 0x89, 0x85]);
                self.emit(&d.to_le_bytes());
            }
            Stmt::PrintExpr(e) => {
                self.expr(e)?;
                self.emit(&[0xE8]); // call print_int
                let f = self.rel32_placeholder();
                self.call_print_int.push(f);
            }
            Stmt::PrintStr(text) => {
                // lea rdi, [rip + str]; mov esi, len; call [rbx + 0x30]
                self.emit(&[0x48, 0x8D, 0x3D]);
                let f = self.rel32_placeholder();
                self.strings.push((f, text.clone()));
                self.emit(&[0xBE]);
                self.emit(&(text.len() as u32).to_le_bytes());
                self.emit(&[0xFF, 0x53, API_PRINT_FN]); // call [rbx + 0x30]
            }
            Stmt::If(cond, then, els) => {
                self.expr(cond)?;
                self.emit(&[0x48, 0x85, 0xC0]);
                self.emit(&[0x0F, 0x84]); // jz else
                let to_else = self.rel32_placeholder();
                self.stmts(then)?;
                if els.is_empty() {
                    let end = self.code.len();
                    self.patch_rel32(to_else, end);
                } else {
                    self.emit(&[0xE9]); // jmp end
                    let to_end = self.rel32_placeholder();
                    let else_at = self.code.len();
                    self.patch_rel32(to_else, else_at);
                    self.stmts(els)?;
                    let end = self.code.len();
                    self.patch_rel32(to_end, end);
                }
            }
            Stmt::While(cond, body) => {
                let top = self.code.len();
                self.expr(cond)?;
                self.emit(&[0x48, 0x85, 0xC0]);
                self.emit(&[0x0F, 0x84]);
                let to_end = self.rel32_placeholder();
                self.stmts(body)?;
                self.emit(&[0xE9]); // jmp top
                let back = self.rel32_placeholder();
                self.patch_rel32(back, top);
                let end = self.code.len();
                self.patch_rel32(to_end, end);
            }
            Stmt::Block(b) => self.stmts(b)?,
        }
        Ok(())
    }

    /// Subroutine: prints `rax` as a signed decimal number followed by a newline.
    ///
    /// The digits are produced backwards into a stack buffer, so the sign and the longest value
    /// (`-9223372036854775808`, 20 characters plus newline) both fit in 40 bytes. The value is handled
    /// as unsigned after taking its absolute value, which also covers `i64::MIN`.
    fn emit_print_int(&mut self) -> usize {
        let start = self.code.len();
        self.emit(&[0x48, 0x83, 0xEC, 0x28]); // sub rsp, 40   (call pushed 8 => stays 16-aligned for the call below)
        self.emit(&[0x48, 0x8D, 0x74, 0x24, 0x27]); // lea rsi, [rsp + 39]
        self.emit(&[0xC6, 0x06, 0x0A]); // mov byte [rsi], 10
        self.emit(&[0x45, 0x31, 0xC0]); // xor r8d, r8d            ; r8 = "negative" flag
        self.emit(&[0x48, 0x85, 0xC0]); // test rax, rax
        self.emit(&[0x79]); // jns positive
        let jns = self.code.len();
        self.emit(&[0]);
        let neg_start = self.code.len();
        self.emit(&[0x41, 0xB8, 1, 0, 0, 0]); // mov r8d, 1
        self.emit(&[0x48, 0xF7, 0xD8]); // neg rax
        self.code[jns] = (self.code.len() - neg_start) as u8;
        self.emit(&[0x49, 0xB9, 10, 0, 0, 0, 0, 0, 0, 0]); // mov r9, 10
        let digit_loop = self.code.len();
        self.emit(&[0x31, 0xD2]); // xor edx, edx
        self.emit(&[0x49, 0xF7, 0xF1]); // div r9                  ; unsigned: rax = rax / 10, rdx = rax % 10
        self.emit(&[0x80, 0xC2, 0x30]); // add dl, '0'
        self.emit(&[0x48, 0xFF, 0xCE]); // dec rsi
        self.emit(&[0x88, 0x16]); // mov [rsi], dl
        self.emit(&[0x48, 0x85, 0xC0]); // test rax, rax
        self.emit(&[0x75]); // jnz digit_loop
        let rel = (digit_loop as i64 - (self.code.len() as i64 + 1)) as i8;
        self.emit(&[rel as u8]);
        self.emit(&[0x45, 0x85, 0xC0]); // test r8d, r8d
        self.emit(&[0x74]); // jz skip_sign
        let jz = self.code.len();
        self.emit(&[0]);
        let sign_start = self.code.len();
        self.emit(&[0x48, 0xFF, 0xCE]); // dec rsi
        self.emit(&[0xC6, 0x06, 0x2D]); // mov byte [rsi], '-'
        self.code[jz] = (self.code.len() - sign_start) as u8;
        // print_fn(ptr = rsi, len = (rsp + 40) - rsi)
        self.emit(&[0x48, 0x8D, 0x54, 0x24, 0x28]); // lea rdx, [rsp + 40]
        self.emit(&[0x48, 0x29, 0xF2]); // sub rdx, rsi            ; rdx = length
        self.emit(&[0x48, 0x89, 0xF7]); // mov rdi, rsi            ; arg0 = pointer
        self.emit(&[0x48, 0x89, 0xD6]); // mov rsi, rdx            ; arg1 = length
        self.emit(&[0xFF, 0x53, API_PRINT_FN]); // call [rbx + 0x30]
        self.emit(&[0x48, 0x83, 0xC4, 0x28]); // add rsp, 40
        self.emit(&[0xC3]); // ret
        start
    }
}

/// Compiles a parsed program into an LXEX code payload.
pub fn compile(prog: &[Stmt]) -> Result<Vec<u8>, CompileError> {
    let mut g = Gen { code: Vec::new(), vars: BTreeMap::new(), nvars: 0, call_print_int: Vec::new(), jmp_div_zero: Vec::new(), strings: Vec::new(), frame_fixups: Vec::new() };

    // Prologue: save rbx and rbp, keep the API pointer in rbx, open the frame (size patched later).
    g.emit(&[0x55]); // push rbp
    g.emit(&[0x53]); // push rbx
    g.emit(&[0x48, 0x89, 0xFB]); // mov rbx, rdi
    g.emit(&[0x48, 0x89, 0xE5]); // mov rbp, rsp
    g.emit(&[0x48, 0x81, 0xEC]); // sub rsp, imm32
    let frame = g.rel32_placeholder();
    g.frame_fixups.push(frame);

    g.stmts(prog)?;

    // Epilogue: exit code 0.
    g.emit(&[0x31, 0xC0]); // xor eax, eax
    let epilogue = g.code.len();
    g.emit(&[0x48, 0x89, 0xEC]); // mov rsp, rbp
    g.emit(&[0x5B]); // pop rbx
    g.emit(&[0x5D]); // pop rbp
    g.emit(&[0xC3]); // ret

    // Divide-by-zero exit: return -1 instead of letting the CPU fault.
    let div_zero = g.code.len();
    g.emit(&[0x48, 0xC7, 0xC0]); // mov rax, imm32
    g.emit(&(EXIT_DIV_ZERO as i32).to_le_bytes());
    g.emit(&[0xE9]); // jmp epilogue
    let j = g.rel32_placeholder();
    g.patch_rel32(j, epilogue);
    // (the `xor eax, eax` before the epilogue label is skipped by jumping straight to the label)

    // Shared helper.
    let print_int = if g.call_print_int.is_empty() { None } else { Some(g.emit_print_int()) };

    // Strings follow the code.
    let mut str_fixups = core::mem::take(&mut g.strings);
    for (field, text) in str_fixups.drain(..) {
        let at = g.code.len();
        g.code.extend_from_slice(text.as_bytes());
        g.patch_rel32(field, at);
    }

    // Patch helper references and the frame size (keep rsp 16-byte aligned: two pushes + ret addr = 24,
    // so the frame needs to be 8 mod 16).
    for f in core::mem::take(&mut g.jmp_div_zero) {
        g.patch_rel32(f, div_zero);
    }
    if let Some(p) = print_int {
        for f in core::mem::take(&mut g.call_print_int) {
            g.patch_rel32(f, p);
        }
    }
    // Two pushes plus the return address leave rsp 8 (mod 16); a frame of 8 (mod 16) re-aligns it for calls.
    let frame_bytes = (g.nvars * 8 + 15) / 16 * 16 + 8;
    for f in core::mem::take(&mut g.frame_fixups) {
        g.code[f..f + 4].copy_from_slice(&frame_bytes.to_le_bytes());
    }

    if g.code.len() > MAX_PAYLOAD {
        return err(0, &alloc::format!("program is too large: {} bytes of code, the limit is {}", g.code.len(), MAX_PAYLOAD));
    }
    Ok(g.code)
}
