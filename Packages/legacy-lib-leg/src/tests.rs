//! Tests run the generated machine code natively on the host CPU (mmap'd executable page) and
//! compare it with the reference interpreter. A host `print_fn` captures what the program prints.

use super::*;
use std::string::String;
use std::sync::Mutex;
use std::vec::Vec;

extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}

static CAPTURE: Mutex<Vec<u8>> = Mutex::new(Vec::new());
/// Native execution shares the capture buffer, so tests that run code must not overlap.
static RUN_LOCK: Mutex<()> = Mutex::new(());

static MISALIGNED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

// A naked-style shim: records rsp before any Rust prologue can change it, then tail-calls the real
// handler. At the call instruction the stack was aligned iff rsp (after the return address push) is 8 mod 16.
core::arch::global_asm!(
    ".globl leg_test_print_shim",
    "leg_test_print_shim:",
    "mov rax, rsp",
    "and rax, 15",
    "cmp rax, 8",
    "je 2f",
    "lock inc qword ptr [rip + {mis}]",
    "2:",
    "jmp {real}",
    mis = sym MISALIGNED,
    real = sym host_print_real,
);

extern "C" {
    fn leg_test_print_shim(ptr: *const u8, len: usize);
}

extern "sysv64" fn host_print_real(ptr: *const u8, len: usize) {
    let s = unsafe { core::slice::from_raw_parts(ptr, len) };
    CAPTURE.lock().unwrap().extend_from_slice(s);
}

/// Mirrors `LegacyRuntimeApi` from legacy-lib-sys; only the layout up to `print_fn` matters.
#[repr(C)]
struct FakeApi {
    abi_version: u32,
    tsc_mhz: u32,
    pit_ticks: u64,
    usable_mib: u64,
    free_frames: usize,
    pkg_count: usize,
    kl_count: usize,
    print_fn: extern "sysv64" fn(*const u8, usize),
}

fn run_native(payload: &[u8]) -> (i64, String) {
    let _g = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    CAPTURE.lock().unwrap().clear();
    MISALIGNED.store(0, std::sync::atomic::Ordering::SeqCst);
    let api = FakeApi { abi_version: 1, tsc_mhz: 1000, pit_ticks: 0, usable_mib: 0, free_frames: 0, pkg_count: 0, kl_count: 0, print_fn: unsafe { core::mem::transmute(leg_test_print_shim as unsafe extern "C" fn(*const u8, usize)) } };
    // print_fn must sit at the offset the generator hard-codes.
    assert_eq!(core::mem::offset_of!(FakeApi, print_fn), codegen::API_PRINT_FN as usize);
    unsafe {
        // PROT_READ|WRITE|EXEC = 7, MAP_PRIVATE|MAP_ANONYMOUS = 0x22
        let page = mmap(core::ptr::null_mut(), 4096, 7, 0x22, -1, 0);
        assert!(page as isize != -1, "mmap failed");
        core::ptr::write_bytes(page, 0xCC, 4096);
        core::ptr::copy_nonoverlapping(payload.as_ptr(), page, payload.len());
        let f: extern "sysv64" fn(*const FakeApi) -> i64 = core::mem::transmute(page);
        let code = f(&api);
        munmap(page, 4096);
        let out = String::from_utf8(CAPTURE.lock().unwrap().clone()).unwrap();
        assert_eq!(MISALIGNED.load(std::sync::atomic::Ordering::SeqCst), 0, "generated code called print_fn with a misaligned stack");
        (code, out)
    }
}

/// Compiles and runs natively; also checks the result against the reference interpreter.
fn check(src: &str) -> (i64, String) {
    let prog = parse(src).unwrap_or_else(|d| panic!("{}: {}", src, d.render()));
    let payload = codegen::compile(&prog).unwrap_or_else(|e| panic!("compile {}: {:?}", src, e));
    let (code, out) = run_native(&payload);
    let (outcome, expect) = interp::run(&prog, 5_000_000);
    match outcome {
        interp::Outcome::Done => assert_eq!(code, 0, "exit code for {}", src),
        interp::Outcome::DivideByZero => assert_eq!(code, codegen::EXIT_DIV_ZERO, "div0 exit for {}", src),
        interp::Outcome::StepLimit => panic!("test program does not terminate: {}", src),
    }
    assert_eq!(out, expect, "native output differs from the interpreter for:\n{}", src);
    (code, out)
}

#[test]
fn hello_and_numbers() {
    assert_eq!(check("print \"hi\\n\";").1, "hi\n");
    assert_eq!(check("print 42;").1, "42\n");
    assert_eq!(check("print 0;").1, "0\n");
    assert_eq!(check("print -7;").1, "-7\n");
}

#[test]
fn integer_extremes_print_correctly() {
    assert_eq!(check("print 9223372036854775807;").1, "9223372036854775807\n");
    assert_eq!(check("print -9223372036854775807 - 1;").1, "-9223372036854775808\n");
    assert_eq!(check("let m = -9223372036854775807 - 1; print m; print -(m + 1);").1, "-9223372036854775808\n9223372036854775807\n");
    assert_eq!(check("print 1000000007 * 1000000007;").1, "1000000014000000049\n");
}

#[test]
fn arithmetic_precedence_and_associativity() {
    assert_eq!(check("print 2 + 3 * 4;").1, "14\n");
    assert_eq!(check("print (2 + 3) * 4;").1, "20\n");
    assert_eq!(check("print 100 - 30 - 20;").1, "50\n"); // left associative
    assert_eq!(check("print 100 / 5 / 2;").1, "10\n");
    assert_eq!(check("print 17 % 5;").1, "2\n");
    assert_eq!(check("print -17 / 5;").1, "-3\n"); // truncates toward zero
    assert_eq!(check("print -17 % 5;").1, "-2\n");
    assert_eq!(check("print 17 % -5;").1, "2\n");
    assert_eq!(check("print - - 5;").1, "5\n");
}

#[test]
fn comparisons_and_logic() {
    assert_eq!(check("print 3 < 4; print 4 < 3; print 3 <= 3; print 3 >= 4; print 5 == 5; print 5 != 5;").1, "1\n0\n1\n0\n1\n0\n");
    assert_eq!(check("print true && false; print true || false; print !0; print !5; print !!7;").1, "0\n1\n1\n0\n1\n");
    // -3 < 2 must use signed comparison
    assert_eq!(check("print -3 < 2; print -3 > 2;").1, "1\n0\n");
}

#[test]
fn short_circuit_does_not_evaluate_the_right_side() {
    // The right side would divide by zero if it were evaluated.
    assert_eq!(check("print 0 && 1 / 0; print 1 || 1 / 0;").1, "0\n1\n");
    // And when it is evaluated, the failure is reported cleanly.
    let (code, _) = check("print 1 && 1 / 0;");
    assert_eq!(code, codegen::EXIT_DIV_ZERO);
}

#[test]
fn division_edge_cases_do_not_fault_the_cpu() {
    assert_eq!(check("print 5 / 0;").0, codegen::EXIT_DIV_ZERO);
    assert_eq!(check("print 5 % 0;").0, codegen::EXIT_DIV_ZERO);
    // i64::MIN / -1 overflows idiv and would raise #DE; the generator handles it.
    assert_eq!(check("let m = -9223372036854775807 - 1; print m / -1; print m % -1;").1, "-9223372036854775808\n0\n");
    // Output printed before the fault is kept.
    let (code, out) = check("print 1; print 2 / 0; print 3;");
    assert_eq!((code, out.as_str()), (codegen::EXIT_DIV_ZERO, "1\n"));
}

#[test]
fn variables_assignment_and_scopes() {
    assert_eq!(check("let a = 5; let b = a * 2; a = a + b; print a; print b;").1, "15\n10\n");
    // Redeclaring reuses the slot.
    assert_eq!(check("let x = 1; let x = x + 1; print x;").1, "2\n");
    // Variables declared in a block remain usable afterwards (single function scope).
    assert_eq!(check("if true { let z = 9; } print z;").1, "9\n");
}

#[test]
fn control_flow() {
    assert_eq!(check("if 1 < 2 { print \"yes\"; } else { print \"no\"; }").1, "yes");
    assert_eq!(check("if 1 > 2 { print \"yes\"; } else { print \"no\"; }").1, "no");
    assert_eq!(check("let n = 5; if n < 3 { print 1; } else if n < 10 { print 2; } else { print 3; }").1, "2\n");
    assert_eq!(check("let i = 0; while i < 5 { print i; i = i + 1; }").1, "0\n1\n2\n3\n4\n");
    assert_eq!(check("let i = 3; while i > 0 { let j = i; while j > 0 { print j; j = j - 1; } i = i - 1; }").1, "3\n2\n1\n2\n1\n1\n");
    assert_eq!(check("while false { print 1; } print 2;").1, "2\n");
}

#[test]
fn real_programs() {
    // Fibonacci
    assert_eq!(check("let n = 10; let a = 0; let b = 1; while n > 0 { print a; let t = a + b; a = b; b = t; n = n - 1; }").1, "0\n1\n1\n2\n3\n5\n8\n13\n21\n34\n");
    // Factorial of 20 (largest that fits in i64)
    assert_eq!(check("let f = 1; let i = 1; while i <= 20 { f = f * i; i = i + 1; } print f;").1, "2432902008176640000\n");
    // Sum of primes below 50 by trial division
    let primes = "let sum = 0; let n = 2; while n < 50 { let p = 1; let d = 2; while d * d <= n { if n % d == 0 { p = 0; } d = d + 1; } if p { sum = sum + n; } n = n + 1; } print sum;";
    assert_eq!(check(primes).1, "328\n");
    // Collatz steps for 27
    assert_eq!(check("let n = 27; let c = 0; while n != 1 { if n % 2 == 0 { n = n / 2; } else { n = 3 * n + 1; } c = c + 1; } print c;").1, "111\n");
    // GCD
    assert_eq!(check("let a = 1071; let b = 462; while b != 0 { let t = b; b = a % b; a = t; } print a;").1, "21\n");
}

#[test]
fn many_variables_keep_the_stack_aligned() {
    // Frame sizes of every residue mod 16 must keep print_fn calls aligned (checked in host_print).
    for n in 0..=9 {
        let mut src = String::new();
        for i in 0..n {
            src.push_str(&format!("let v{} = {}; ", i, i * 11));
        }
        src.push_str("print 7; print \"x\\n\";");
        let (_, out) = check(&src);
        assert_eq!(out, "7\nx\n", "with {} variables", n);
    }
}

#[test]
fn comments_whitespace_and_escapes() {
    assert_eq!(check("// header\nprint 1; // trailing\n\n   print\t2;").1, "1\n2\n");
    assert_eq!(check("print \"a\\tb\\\\c\\\"d\\\"\\n\";").1, "a\tb\\c\"d\"\n");
}

#[test]
fn compile_errors_have_line_numbers() {
    let e = compile_to_payload("let a = 1;\nprint b;").unwrap_err();
    assert_eq!((e.line, e.message.as_str()), (2, "unknown variable 'b'"));
    let e = compile_to_payload("a = 1;").unwrap_err();
    assert!(e.message.contains("unknown variable"));
    assert_eq!(compile_to_payload("print 1").unwrap_err().message, "expected ';'");
    assert_eq!(compile_to_payload("if 1 { print 1;").unwrap_err().message, "missing '}'");
    assert_eq!(compile_to_payload("let = 5;").unwrap_err().message, "expected a name after 'let'");
    assert_eq!(compile_to_payload("print 1 +;").unwrap_err().message, "expected a value");
    assert_eq!(compile_to_payload("print \"oops;").unwrap_err().message, "unterminated string");
    assert_eq!(compile_to_payload("print 12ab;").unwrap_err().message, "invalid number");
    assert_eq!(compile_to_payload("print 99999999999999999999;").unwrap_err().message, "number too large");
    assert_eq!(compile_to_payload("print @;").unwrap_err().message, "unexpected character");
    assert_eq!(compile_to_payload("\n\nprint (1;").unwrap_err().line, 3);
    assert_eq!(compile_to_payload("print 1;").unwrap_err_or_ok(), Ok(()));
}

trait Flat {
    fn unwrap_err_or_ok(self) -> Result<(), Diagnostic>;
}
impl Flat for Result<Vec<u8>, Diagnostic> {
    fn unwrap_err_or_ok(self) -> Result<(), Diagnostic> {
        self.map(|_| ())
    }
}

#[test]
fn oversized_programs_are_rejected_instead_of_truncated() {
    let mut src = String::new();
    for i in 0..400 {
        src.push_str(&format!("print {};", i * 1000 + 7));
    }
    let e = compile_to_payload(&src).unwrap_err();
    assert!(e.message.contains("too large"), "{}", e.message);
}

#[test]
fn randomised_expressions_agree_with_the_interpreter() {
    // A small deterministic generator (xorshift) builds many expressions from a fixed variable set.
    let mut s: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    fn gen(depth: u32, r: &mut dyn FnMut() -> u64) -> String {
        if depth == 0 || r() % 5 == 0 {
            return match r() % 4 {
                0 => format!("{}", (r() % 2001) as i64 - 1000),
                1 => "a".into(),
                2 => "b".into(),
                _ => "c".into(),
            };
        }
        let ops = ["+", "-", "*", "<", "<=", ">", ">=", "==", "!=", "&&", "||"];
        match r() % 8 {
            0 => format!("(-{})", gen(depth - 1, r)),
            1 => format!("(!{})", gen(depth - 1, r)),
            _ => format!("({} {} {})", gen(depth - 1, r), ops[(r() % ops.len() as u64) as usize], gen(depth - 1, r)),
        }
    }
    for _ in 0..300 {
        let e = gen(4, &mut next);
        let src = format!("let a = 37; let b = -12; let c = 1000003; print {};", e);
        check(&src);
    }
}

#[test]
fn payload_is_small_and_position_independent() {
    let p = compile_to_payload("print \"hello\\n\";").unwrap();
    assert!(p.len() < 200, "{}", p.len());
    // Running it from two different addresses must work (no absolute addresses baked in).
    let a = run_native(&p);
    let b = run_native(&p);
    assert_eq!(a, (0, String::from("hello\n")));
    assert_eq!(a, b);
}
