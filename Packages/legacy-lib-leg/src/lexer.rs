//! Tokeniser for the Leg language.

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tok {
    Num(i64),
    Str(String),
    Ident(String),
    Let,
    If,
    Else,
    While,
    Print,
    True,
    False,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    EqEq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Semi,
    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError {
    pub line: u32,
    pub msg: String,
}

fn err(line: u32, msg: &str) -> LexError {
    LexError { line, msg: String::from(msg) }
}

pub fn lex(src: &str) -> Result<Vec<Token>, LexError> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut line = 1u32;
    let mut out = Vec::new();
    let push = |out: &mut Vec<Token>, tok: Tok, line: u32| out.push(Token { tok, line });
    while i < b.len() {
        let c = b[i];
        match c {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b' ' | b'\t' | b'\r' => i += 1,
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'0'..=b'9' => {
                let start = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                // A number glued to a letter (`12ab`) is almost certainly a typo.
                if i < b.len() && (b[i].is_ascii_alphabetic() || b[i] == b'_') {
                    return Err(err(line, "invalid number"));
                }
                let n: i64 = src[start..i].parse().map_err(|_| err(line, "number too large"))?;
                push(&mut out, Tok::Num(n), line);
            }
            b'"' => {
                i += 1;
                let mut s = String::new();
                loop {
                    match b.get(i) {
                        None | Some(b'\n') => return Err(err(line, "unterminated string")),
                        Some(b'"') => {
                            i += 1;
                            break;
                        }
                        Some(b'\\') => {
                            let e = b.get(i + 1).copied().ok_or_else(|| err(line, "unterminated string"))?;
                            s.push(match e {
                                b'n' => '\n',
                                b't' => '\t',
                                b'"' => '"',
                                b'\\' => '\\',
                                _ => return Err(err(line, "unknown escape")),
                            });
                            i += 2;
                        }
                        Some(&ch) if ch < 0x80 => {
                            s.push(ch as char);
                            i += 1;
                        }
                        Some(_) => return Err(err(line, "only ASCII text is supported in strings")),
                    }
                }
                push(&mut out, Tok::Str(s), line);
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let word = &src[start..i];
                let t = match word {
                    "let" => Tok::Let,
                    "if" => Tok::If,
                    "else" => Tok::Else,
                    "while" => Tok::While,
                    "print" => Tok::Print,
                    "true" => Tok::True,
                    "false" => Tok::False,
                    _ => Tok::Ident(String::from(word)),
                };
                push(&mut out, t, line);
            }
            _ => {
                let two = |n: u8| b.get(i + 1) == Some(&n);
                let (t, len) = match c {
                    b'+' => (Tok::Plus, 1),
                    b'-' => (Tok::Minus, 1),
                    b'*' => (Tok::Star, 1),
                    b'/' => (Tok::Slash, 1),
                    b'%' => (Tok::Percent, 1),
                    b'(' => (Tok::LParen, 1),
                    b')' => (Tok::RParen, 1),
                    b'{' => (Tok::LBrace, 1),
                    b'}' => (Tok::RBrace, 1),
                    b';' => (Tok::Semi, 1),
                    b'=' if two(b'=') => (Tok::EqEq, 2),
                    b'=' => (Tok::Eq, 1),
                    b'!' if two(b'=') => (Tok::Ne, 2),
                    b'!' => (Tok::Bang, 1),
                    b'<' if two(b'=') => (Tok::Le, 2),
                    b'<' => (Tok::Lt, 1),
                    b'>' if two(b'=') => (Tok::Ge, 2),
                    b'>' => (Tok::Gt, 1),
                    b'&' if two(b'&') => (Tok::AndAnd, 2),
                    b'|' if two(b'|') => (Tok::OrOr, 2),
                    _ => return Err(err(line, "unexpected character")),
                };
                push(&mut out, t, line);
                i += len;
            }
        }
    }
    push(&mut out, Tok::Eof, line);
    Ok(out)
}
