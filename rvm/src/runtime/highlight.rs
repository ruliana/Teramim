//! Scheme text on a terminal: where the tokens of an expression are, for
//! the colors of the line editor and of the REPL's results, and to know
//! whether a line ends inside an expression.
//!
//! The lexer never fails: what it can't classify is a symbol. It is not
//! the reader (`#|` nests, `#\(` is a character, and that is all it
//! knows about `#`).

use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Open,
    Close,
    Str,
    Comment,
    /// `#:key`, `:key` stays a symbol.
    Keyword,
    Number,
    /// `#t`, `#nil`, `#\a`: other values that `#` starts.
    Constant,
    Symbol,
}

struct Token {
    kind: Kind,
    start: usize,
    end: usize,
    /// A string or a block comment without its end.
    open_ended: bool,
}

fn delimiter(c: char) -> bool {
    c.is_whitespace() || "()[]{}\";".contains(c)
}

fn number(s: &str) -> bool {
    let t = s.strip_prefix(['+', '-']).unwrap_or(s);
    let t = t.strip_prefix('.').unwrap_or(t);
    // Not `1+` or `1-`, which are procedures.
    t.starts_with(|c: char| c.is_ascii_digit())
        && !t.ends_with(['+', '-'])
        && s.chars().all(|c| c.is_ascii_digit() || "+-./eEiI@".contains(c))
        || matches!(s, "+inf.0" | "-inf.0" | "+nan.0")
}

fn lex(s: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(c) = s[i..].chars().next() {
        let start = i;
        let rest = &s[i..];
        let mut open_ended = false;
        let kind = if c.is_whitespace() || "'`,".contains(c) {
            i += c.len_utf8();
            continue;
        } else if "([{".contains(c) || rest.starts_with("#(") {
            i += if c == '#' { 2 } else { 1 };
            Kind::Open
        } else if ")]}".contains(c) {
            i += 1;
            Kind::Close
        } else if c == ';' {
            i += rest.find('\n').unwrap_or(rest.len());
            Kind::Comment
        } else if c == '"' {
            let mut escaped = false;
            let end = rest[1..].char_indices().find(|&(_, c)| {
                let end = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                end
            });
            open_ended = end.is_none();
            i += end.map_or(rest.len(), |(at, _)| at + 2);
            Kind::Str
        } else if rest.starts_with("#|") {
            let mut depth = 0;
            let b = rest.as_bytes();
            let mut j = 0;
            while j < b.len() {
                match &b[j..(j + 2).min(b.len())] {
                    b"#|" => (depth, j) = (depth + 1, j + 2),
                    b"|#" => (depth, j) = (depth - 1, j + 2),
                    _ => j += 1,
                }
                if depth == 0 {
                    break;
                }
            }
            open_ended = depth != 0;
            i += j;
            Kind::Comment
        } else {
            // `#\` takes the next character whatever it is.
            let head = match rest.strip_prefix("#\\") {
                Some(r) => 2 + r.chars().next().map_or(0, char::len_utf8),
                None => c.len_utf8(),
            };
            i += head + rest[head..].find(delimiter).unwrap_or(rest.len() - head);
            let t = &s[start..i];
            if t.starts_with("#:") {
                Kind::Keyword
            } else if t.starts_with('#') && t.len() > 1 {
                Kind::Constant
            } else if number(t) {
                Kind::Number
            } else {
                Kind::Symbol
            }
        };
        out.push(Token { kind, start, end: i, open_ended });
    }
    out
}

/// Whether `s` ends inside a list, a string or a block comment.
pub fn incomplete(s: &str) -> bool {
    let mut depth = 0i32;
    for t in lex(s) {
        match t.kind {
            Kind::Open => depth += 1,
            Kind::Close => depth -= 1,
            _ if t.open_ended => return true,
            _ => {}
        }
        // A close too many: the reader says so.
        if depth < 0 {
            return false;
        }
    }
    depth > 0
}

/// The delimiters at or just before `pos` and its partner.
fn partners(tokens: &[Token], pos: usize) -> Option<(usize, usize)> {
    let bracket = |t: &Token| matches!(t.kind, Kind::Open | Kind::Close);
    let at = tokens
        .iter()
        .position(|t| bracket(t) && t.start == pos)
        .or_else(|| tokens.iter().position(|t| bracket(t) && t.end == pos))?;
    let forward = tokens[at].kind == Kind::Open;
    let mut depth = 0;
    let mut i = at;
    loop {
        match tokens[i].kind {
            Kind::Open => depth += 1,
            Kind::Close => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some((at, i));
        }
        i = if forward { i + 1 } else { i.checked_sub(1)? };
        if i == tokens.len() {
            return None;
        }
    }
}

/// `s` with ANSI colors; the paren at the cursor `pos` and its partner
/// are bold.
pub fn highlight(s: &str, pos: Option<usize>) -> Cow<'_, str> {
    let tokens = lex(s);
    let pair = pos.and_then(|p| partners(&tokens, p));
    let mut out = String::with_capacity(s.len() * 2);
    let mut done = 0;
    for (i, t) in tokens.iter().enumerate() {
        let style = match t.kind {
            _ if pair.is_some_and(|(a, b)| i == a || i == b) => "1;34",
            Kind::Str => "32",
            Kind::Comment => "2",
            Kind::Keyword => "36",
            Kind::Number => "33",
            Kind::Constant => "35",
            Kind::Open | Kind::Close | Kind::Symbol => continue,
        };
        out.push_str(&s[done..t.start]);
        out.push_str(&format!("\x1b[{style}m{}\x1b[0m", &s[t.start..t.end]));
        done = t.end;
    }
    if done == 0 {
        return Cow::Borrowed(s);
    }
    out.push_str(&s[done..]);
    Cow::Owned(out)
}

/// The same expression on one line, for the history file: comments go,
/// a line break and its indentation become a space, and a line break in
/// a string becomes `\n`.
pub fn one_line(s: &str) -> String {
    if !s.contains('\n') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut done = 0;
    let gap = |out: &mut String, g: &str| {
        if g.contains('\n') {
            out.truncate(out.trim_end().len());
            out.push(' ');
        } else {
            out.push_str(g);
        }
    };
    for t in lex(s) {
        gap(&mut out, &s[done..t.start]);
        if t.kind != Kind::Comment {
            out.push_str(&s[t.start..t.end].replace('\n', "\\n"));
        }
        done = t.end;
    }
    gap(&mut out, &s[done..]);
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfinished_input() {
        for s in ["(a", "(a \")\"", "\"a", "\"a\\\"", "#| a", "#| #| |#", "(display #\\)", "[(])["] {
            assert!(incomplete(s), "{s}");
        }
        for s in ["", "a", "(a)", "(a))", ") (", "\"\\\\\"", "; (", "#\\(", "#| ( |#", ",help", "'(1 #(2))"] {
            assert!(!incomplete(s), "{s}");
        }
    }

    #[test]
    fn colors() {
        assert_eq!(highlight("(f x)", None), "(f x)");
        assert_eq!(highlight("(f 1)", Some(0)), "\x1b[1;34m(\x1b[0mf \x1b[33m1\x1b[0m\x1b[1;34m)\x1b[0m");
        assert_eq!(highlight("(f 1)", Some(5)), highlight("(f 1)", Some(0)));
        assert_eq!(highlight("\"é(\" #:k #t", None), "\x1b[32m\"é(\"\x1b[0m \x1b[36m#:k\x1b[0m \x1b[35m#t\x1b[0m");
        for s in ["- + ... 1+ -a", "a1"] {
            assert_eq!(highlight(s, None), s);
        }
        for s in ["-1.5e3", "1/2", "+inf.0", ".5"] {
            assert_ne!(highlight(s, None), s);
        }
    }

    #[test]
    fn history_lines() {
        assert_eq!(one_line("(a  b)"), "(a  b)");
        assert_eq!(one_line("(define (f x) ; twice\n  (* x 2))"), "(define (f x) (* x 2))");
        assert_eq!(one_line("(f \"a\nb\"\n   1)"), "(f \"a\\nb\" 1)");
    }
}
