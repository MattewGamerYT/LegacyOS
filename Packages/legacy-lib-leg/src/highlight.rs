//! Syntax classification for the code editor. Works on one line at a time (Leg has no multi-line
//! tokens), so the editor can colour only the lines it draws.

use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Plain,
    Keyword,
    Number,
    Str,
    Comment,
    Operator,
    Ident,
}

/// Returns one class per byte of `line`.
pub fn classify_line(line: &str) -> Vec<Class> {
    let b = line.as_bytes();
    let mut out = alloc::vec![Class::Plain; b.len()];
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            for k in i..b.len() {
                out[k] = Class::Comment;
            }
            break;
        } else if c == b'"' {
            let start = i;
            i += 1;
            while i < b.len() {
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            for k in start..i.min(b.len()) {
                out[k] = Class::Str;
            }
        } else if c.is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            for k in start..i {
                out[k] = Class::Number;
            }
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let class = match &line[start..i] {
                "let" | "if" | "else" | "while" | "print" | "true" | "false" => Class::Keyword,
                _ => Class::Ident,
            };
            for k in start..i {
                out[k] = class;
            }
        } else {
            if b"+-*/%=<>!&|".contains(&c) {
                out[i] = Class::Operator;
            }
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(line: &str) -> Vec<(&str, Class)> {
        let cls = classify_line(line);
        let mut out: Vec<(&str, Class)> = Vec::new();
        let mut start = 0;
        for i in 1..=line.len() {
            if i == line.len() || cls[i] != cls[start] {
                out.push((&line[start..i], cls[start]));
                start = i;
            }
        }
        out
    }

    #[test]
    fn keywords_numbers_and_identifiers() {
        let r = runs("let x1 = 42;");
        assert_eq!(r[0], ("let", Class::Keyword));
        assert!(r.contains(&("x1", Class::Ident)));
        assert!(r.contains(&("42", Class::Number)));
        assert!(r.contains(&("=", Class::Operator)));
    }

    #[test]
    fn keyword_prefixes_are_identifiers() {
        assert!(runs("letter = 1;").contains(&("letter", Class::Ident)));
        assert!(runs("printer;").contains(&("printer", Class::Ident)));
    }

    #[test]
    fn strings_with_escapes_and_comments() {
        let r = runs("print \"a \\\" b\"; // note");
        assert!(r.contains(&("\"a \\\" b\"", Class::Str)));
        assert_eq!(r.last().unwrap(), &("// note", Class::Comment));
        // A // inside a string is not a comment.
        let r2 = runs("print \"http://x\";");
        assert!(r2.contains(&("\"http://x\"", Class::Str)));
        assert!(!r2.iter().any(|(_, c)| *c == Class::Comment));
    }

    #[test]
    fn unterminated_string_runs_to_end_without_panicking() {
        let cls = classify_line("print \"abc");
        assert_eq!(cls.len(), 10);
        assert_eq!(cls[6], Class::Str);
        assert_eq!(classify_line("").len(), 0);
    }
}
