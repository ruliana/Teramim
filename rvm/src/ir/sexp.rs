//! Reader for the s-expressions that Guile's `write` produces in exported
//! CPS. It builds Rust data, not heap objects: only constants that reach
//! the code become (immortal) heap values, through `to_literal`.

use crate::object::{self, Value};
use std::sync::Arc as Rc;

#[derive(Debug, Clone, PartialEq)]
pub enum Sexp {
    Int(i64),
    /// Exact number outside the fixnum range, a rational or a complex
    /// number, kept as text.
    BigInt(String),
    Flo(f64),
    Sym(Rc<str>),
    Str(Rc<str>),
    Char(char),
    Bool(bool),
    Keyword(Rc<str>),
    /// Proper or dotted list; `()` is `List([], None)`.
    List(Vec<Sexp>, Option<Box<Sexp>>),
    Vector(Vec<Sexp>),
    /// `#nil`, `#<eof>` and other unusual constants.
    Special(Value),
}

pub const NIL: Sexp = Sexp::List(Vec::new(), None);

impl Sexp {
    pub fn sym(&self) -> Option<&str> {
        match self {
            Sexp::Sym(s) => Some(s),
            _ => None,
        }
    }
    pub fn items(&self) -> Option<&[Sexp]> {
        match self {
            Sexp::List(v, None) => Some(v),
            _ => None,
        }
    }
    pub fn int(&self) -> Option<i64> {
        match self {
            Sexp::Int(i) => Some(*i),
            _ => None,
        }
    }
    pub fn is_false(&self) -> bool {
        matches!(self, Sexp::Bool(false))
    }
    pub fn is_nil(&self) -> bool {
        matches!(self, Sexp::List(v, None) if v.is_empty())
    }
    /// `(a . b)` pair parts.
    pub fn pair(&self) -> Option<(&Sexp, Sexp)> {
        match self {
            Sexp::List(v, tail) if !v.is_empty() => {
                let rest = if v.len() == 1 {
                    match tail {
                        Some(t) => (**t).clone(),
                        None => NIL,
                    }
                } else {
                    Sexp::List(v[1..].to_vec(), tail.clone())
                };
                Some((&v[0], rest))
            }
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Sexp::Int(i) => Some(*i as f64),
            Sexp::Flo(f) => Some(*f),
            Sexp::BigInt(t) => match crate::runtime::numbers::parse(t, 10)? {
                crate::runtime::numbers::Num::C(..) => None,
                n => Some(n.f64()),
            },
            _ => None,
        }
    }

    /// Convert to an immortal, read-only heap value.
    pub fn to_literal(&self) -> Value {
        let v = self.to_literal_inner();
        crate::code::cache::note(v, || crate::code::cache::Recipe::Lit(self.clone()));
        v
    }

    pub(crate) fn to_literal_inner(&self) -> Value {
        match self {
            Sexp::Int(i) => Value::fix(*i),
            Sexp::BigInt(s) => match crate::runtime::numbers::parse(s, 10) {
                Some(n) => crate::runtime::numbers::literal(n),
                None => object::literal_flonum(f64::NAN),
            },
            Sexp::Flo(f) => object::literal_flonum(*f),
            Sexp::Sym(s) => object::intern(s),
            Sexp::Str(s) => object::literal_string(s),
            Sexp::Char(c) => Value::chr(*c),
            Sexp::Bool(b) => Value::bool(*b),
            Sexp::Keyword(s) => object::keyword(object::intern(s)),
            Sexp::List(items, None) if matches!(items.first(), Some(Sexp::Sym(m)) if m.starts_with("%%rvm:")) => {
                let Some(Sexp::Sym(m)) = items.first() else { unreachable!() };
                let name = &m[6..m.len() - 2];
                let args: Vec<Value> = items[1..].iter().map(|x| x.to_literal()).collect();
                match object::literal_ctor(name) {
                    Some(f) => f(&args),
                    None => panic!("no literal constructor for {}", name),
                }
            }
            Sexp::List(items, tail) => {
                let mut acc = match tail {
                    Some(t) => t.to_literal(),
                    None => object::NIL,
                };
                for x in items.iter().rev() {
                    acc = object::literal_pair(x.to_literal(), acc);
                }
                acc
            }
            Sexp::Vector(items) => {
                let vs: Vec<Value> = items.iter().map(|x| x.to_literal()).collect();
                object::literal_vector(&vs)
            }
            Sexp::Special(v) => *v,
        }
    }
}

pub struct Reader<'a> {
    s: &'a [u8],
    pos: usize,
}

pub type RResult<T> = Result<T, String>;

fn is_delim(c: u8) -> bool {
    c.is_ascii_whitespace() || matches!(c, b'(' | b')' | b'"' | b';')
}

impl<'a> Reader<'a> {
    pub fn new(s: &'a str) -> Self {
        Reader {
            s: s.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_ascii_whitespace() {
                self.pos += 1;
            } else if c == b';' {
                while let Some(c) = self.peek() {
                    self.pos += 1;
                    if c == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn err<T>(&self, msg: &str) -> RResult<T> {
        Err(format!("read error at byte {}: {}", self.pos, msg))
    }

    /// Read the next datum; Ok(None) at end of input.
    pub fn read(&mut self) -> RResult<Option<Sexp>> {
        self.skip_ws();
        let c = match self.peek() {
            None => return Ok(None),
            Some(c) => c,
        };
        match c {
            b'(' | b'[' => {
                self.pos += 1;
                self.read_list_tail(if c == b'(' { b')' } else { b']' })
                    .map(Some)
            }
            b')' | b']' => self.err("unexpected close paren"),
            b'\'' => self.read_quoted("quote", 1),
            b'`' => self.read_quoted("quasiquote", 1),
            b',' => {
                if self.s.get(self.pos + 1) == Some(&b'@') {
                    self.read_quoted("unquote-splicing", 2)
                } else {
                    self.read_quoted("unquote", 1)
                }
            }
            b'"' => {
                self.pos += 1;
                self.read_string().map(|s| Some(Sexp::Str(s.into())))
            }
            b'#' => self.read_hash().map(Some),
            _ => self.read_atom().map(Some),
        }
    }

    fn read_quoted(&mut self, name: &str, skip: usize) -> RResult<Option<Sexp>> {
        self.pos += skip;
        let d = self.read()?.ok_or("eof after quote")?;
        Ok(Some(Sexp::List(vec![Sexp::Sym(name.into()), d], None)))
    }

    /// `#vu8(...)`, `#u8(...)`, `#f64(...)`...: becomes the bytevector
    /// literal constructor's encoding `(%%rvm:bytevector%% etype byte...)`.
    fn read_uniform(&mut self, t: &str) -> RResult<Sexp> {
        use crate::runtime::bytevectors::ETYPES;
        let Some(et) = ETYPES.iter().position(|(n, _)| *n == t) else {
            return self.err(&format!("unsupported # syntax: #{}", t));
        };
        self.pos += 1;
        let Sexp::List(items, None) = self.read_list_tail(b')')? else {
            return self.err("dotted uniform vector");
        };
        let mut bytes: Vec<u8> = Vec::new();
        for x in &items {
            let i = x.int();
            let f = x.as_f64();
            match t {
                "vu8" | "u8" | "s8" => bytes.push(i.ok_or("bad element")? as u8),
                "u16" | "s16" => bytes.extend((i.ok_or("bad element")? as u16).to_ne_bytes()),
                "u32" | "s32" => bytes.extend((i.ok_or("bad element")? as u32).to_ne_bytes()),
                "u64" | "s64" => {
                    let v = match x {
                        Sexp::BigInt(s) => s.parse::<u64>().map_err(|e| e.to_string())?,
                        _ => i.ok_or("bad element")? as u64,
                    };
                    bytes.extend(v.to_ne_bytes())
                }
                "f32" => bytes.extend((f.ok_or("bad element")? as f32).to_ne_bytes()),
                "f64" => bytes.extend(f.ok_or("bad element")?.to_ne_bytes()),
                _ => return self.err(&format!("unsupported literal #{}", t)),
            }
        }
        let mut out = vec![Sexp::Sym("%%rvm:bytevector%%".into()), Sexp::Int(et as i64)];
        out.extend(bytes.into_iter().map(|b| Sexp::Int(b as i64)));
        Ok(Sexp::List(out, None))
    }

    fn read_list_tail(&mut self, close: u8) -> RResult<Sexp> {
        let mut items = Vec::new();
        let mut tail = None;
        loop {
            self.skip_ws();
            match self.peek() {
                None => return self.err("eof in list"),
                Some(c) if c == close => {
                    self.pos += 1;
                    break;
                }
                Some(b'.') if self.s.get(self.pos + 1).is_none_or(|&c| is_delim(c)) => {
                    self.pos += 1;
                    let t = self.read()?.ok_or("eof after dot")?;
                    self.skip_ws();
                    if self.peek() != Some(close) {
                        return self.err("expected close paren after dotted tail");
                    }
                    self.pos += 1;
                    // normalize (a . (b c)) into (a b c)
                    match t {
                        Sexp::List(more, t2) => {
                            items.extend(more);
                            tail = t2;
                        }
                        t => tail = Some(Box::new(t)),
                    }
                    break;
                }
                _ => items.push(self.read()?.ok_or("eof in list")?),
            }
        }
        Ok(Sexp::List(items, tail))
    }

    fn read_string(&mut self) -> RResult<String> {
        let mut out = String::new();
        loop {
            let c = match self.next_char() {
                None => return self.err("eof in string"),
                Some(c) => c,
            };
            match c {
                '"' => break,
                '\\' => {
                    let e = self.next_char().ok_or("eof in escape")?;
                    match e {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        'a' => out.push('\x07'),
                        'f' => out.push('\x0c'),
                        'v' => out.push('\x0b'),
                        'b' => out.push('\x08'),
                        '0' => out.push('\0'),
                        // Guile's writer: \xNN, \uNNNN, \UNNNNNN (fixed width).
                        'x' | 'u' | 'U' => {
                            let width = match e {
                                'x' => 2,
                                'u' => 4,
                                _ => 6,
                            };
                            let mut hex = String::new();
                            for _ in 0..width {
                                hex.push(self.next_char().ok_or("eof in escape")?);
                            }
                            let n = u32::from_str_radix(&hex, 16).map_err(|e| e.to_string())?;
                            out.push(char::from_u32(n).ok_or("bad code point")?);
                        }
                        '\n' => {
                            while matches!(self.peek(), Some(b' ' | b'\t')) {
                                self.pos += 1;
                            }
                        }
                        c => out.push(c),
                    }
                }
                c => out.push(c),
            }
        }
        Ok(out)
    }

    fn next_char(&mut self) -> Option<char> {
        let rest = &self.s[self.pos..];
        let len = match rest.first()? {
            b if *b < 0x80 => 1,
            b if *b >= 0xf0 => 4,
            b if *b >= 0xe0 => 3,
            _ => 2,
        };
        let c = std::str::from_utf8(rest.get(..len)?).ok()?.chars().next()?;
        self.pos += len;
        Some(c)
    }

    fn token(&mut self) -> String {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if is_delim(c) {
                break;
            }
            self.pos += 1;
        }
        String::from_utf8_lossy(&self.s[start..self.pos]).into_owned()
    }

    fn read_hash(&mut self) -> RResult<Sexp> {
        let next = self.s.get(self.pos + 1).copied();
        match next {
            Some(b'(') => {
                self.pos += 2;
                match self.read_list_tail(b')')? {
                    Sexp::List(items, None) => Ok(Sexp::Vector(items)),
                    _ => self.err("dotted vector"),
                }
            }
            Some(b'\\') => {
                self.pos += 2;
                let first = self.next_char().ok_or("eof in char")?;
                let mut name = first.to_string();
                while let Some(c) = self.peek() {
                    if is_delim(c) {
                        break;
                    }
                    name.push(self.next_char().unwrap());
                }
                if name.chars().count() == 1 {
                    return Ok(Sexp::Char(first));
                }
                let c = match name.as_str() {
                    "space" => ' ',
                    "newline" | "linefeed" | "nl" => '\n',
                    "tab" => '\t',
                    "return" => '\r',
                    "nul" | "null" => '\0',
                    "alarm" => '\x07',
                    "backspace" => '\x08',
                    "delete" | "del" | "rubout" => '\x7f',
                    "esc" | "escape" => '\x1b',
                    "page" => '\x0c',
                    "vtab" => '\x0b',
                    n if n.starts_with('x') => {
                        let cp = u32::from_str_radix(&n[1..], 16).map_err(|e| e.to_string())?;
                        char::from_u32(cp).ok_or("bad char")?
                    }
                    // Guile writes other non-graphic characters in octal.
                    n if n.len() > 1 && n.bytes().all(|b| (b'0'..=b'7').contains(&b)) => {
                        let cp = u32::from_str_radix(n, 8).map_err(|e| e.to_string())?;
                        char::from_u32(cp).ok_or("bad char")?
                    }
                    "soh" => '\x01', "stx" => '\x02', "etx" => '\x03', "eot" => '\x04',
                    "enq" => '\x05', "ack" => '\x06', "bs" => '\x08', "ht" => '\t',
                    "lf" => '\n', "vt" => '\x0b', "ff" => '\x0c', "cr" => '\r',
                    "so" => '\x0e', "si" => '\x0f', "dle" => '\x10', "dc1" => '\x11',
                    "dc2" => '\x12', "dc3" => '\x13', "dc4" => '\x14', "nak" => '\x15',
                    "syn" => '\x16', "etb" => '\x17', "can" => '\x18', "em" => '\x19',
                    "sub" => '\x1a', "fs" => '\x1c', "gs" => '\x1d', "rs" => '\x1e',
                    "us" => '\x1f', "sp" => ' ',
                    n => return self.err(&format!("unknown char name {}", n)),
                };
                Ok(Sexp::Char(c))
            }
            Some(b'*') => {
                // #*0101: a bitvector literal.
                self.pos += 2;
                let t = self.token();
                let mut out = vec![Sexp::Sym("%%rvm:bitvector%%".into())];
                for ch in t.bytes() {
                    match ch {
                        b'0' => out.push(Sexp::Int(0)),
                        b'1' => out.push(Sexp::Int(1)),
                        _ => return self.err("bad bitvector literal"),
                    }
                }
                Ok(Sexp::List(out, None))
            }
            Some(b':') => {
                self.pos += 2;
                let t = self.token();
                Ok(Sexp::Keyword(t.into()))
            }
            Some(b'{') => {
                self.pos += 2;
                let start = self.pos;
                while self.pos + 1 < self.s.len()
                    && !(self.s[self.pos] == b'}' && self.s[self.pos + 1] == b'#')
                {
                    self.pos += 1;
                }
                let name = String::from_utf8_lossy(&self.s[start..self.pos]).into_owned();
                self.pos += 2;
                Ok(Sexp::Sym(name.into()))
            }
            Some(b'<') => {
                // #<eof>, #<unspecified>, ...
                self.pos += 2;
                let start = self.pos;
                while self.peek().is_some_and(|c| c != b'>') {
                    self.pos += 1;
                }
                let name = String::from_utf8_lossy(&self.s[start..self.pos]).into_owned();
                self.pos += 1;
                Ok(Sexp::Special(match name.as_str() {
                    "eof" => object::EOF,
                    "unspecified" => object::UNSPECIFIED,
                    _ => return self.err(&format!("unreadable #<{}>", name)),
                }))
            }
            _ => {
                self.pos += 1;
                let t = self.token();
                match t.as_str() {
                    "t" | "true" => Ok(Sexp::Bool(true)),
                    "f" | "false" => Ok(Sexp::Bool(false)),
                    "nil" => Ok(Sexp::Special(object::ELISP_NIL)),
                    "eof" => Ok(Sexp::Special(object::EOF)),
                    _ if self.peek() == Some(b'(') => self.read_uniform(&t),
                    _ => self.err(&format!("unsupported # syntax: #{}", t)),
                }
            }
        }
    }

    fn read_atom(&mut self) -> RResult<Sexp> {
        let t = self.token();
        if let Some(n) = parse_number(&t) {
            return Ok(n);
        }
        if t.starts_with('|') && t.ends_with('|') && t.len() >= 2 {
            return Ok(Sexp::Sym(t[1..t.len() - 1].into()));
        }
        Ok(Sexp::Sym(t.into()))
    }
}

pub fn parse_number(t: &str) -> Option<Sexp> {
    match t {
        "+inf.0" => return Some(Sexp::Flo(f64::INFINITY)),
        "-inf.0" => return Some(Sexp::Flo(f64::NEG_INFINITY)),
        "+nan.0" | "-nan.0" => return Some(Sexp::Flo(f64::NAN)),
        _ => {}
    }
    let first = t.as_bytes().first()?;
    if !(first.is_ascii_digit() || *first == b'-' || *first == b'+' || *first == b'.') {
        return None;
    }
    if let Ok(i) = t.parse::<i64>() {
        if Value::fits_fix(i) {
            return Some(Sexp::Int(i));
        }
        return Some(Sexp::BigInt(t.into()));
    }
    if t.chars().any(|c| c.is_ascii_digit()) {
        if let Ok(f) = t.parse::<f64>() {
            if t.bytes().any(|c| matches!(c, b'.' | b'e' | b'E')) && !t.contains("inf") && !t.contains("nan") {
                return Some(Sexp::Flo(f));
            }
        }
    }
    // Bignums, rationals, complex numbers: kept as text (parsed again,
    // with heap access, when the literal is made).
    match crate::runtime::numbers::parse(t, 10) {
        Some(crate::runtime::numbers::Num::F(f)) => Some(Sexp::Flo(f)),
        Some(_) => Some(Sexp::BigInt(t.into())),
        None => None,
    }
}

pub fn read_all(s: &str) -> RResult<Vec<Sexp>> {
    let mut r = Reader::new(s);
    let mut out = Vec::new();
    while let Some(v) = r.read()? {
        out.push(v);
    }
    Ok(out)
}
