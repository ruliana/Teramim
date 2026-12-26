//! Reader for the s-expressions that Guile's `write` produces in exported
//! CPS. It builds Rust data, not heap objects: only constants that reach
//! the code become (immortal) heap values, through `to_literal`.

use crate::object::{self, Value};
use std::sync::Arc as Rc;

thread_local! {
    /// Literals of the unit that are one object wherever they occur:
    /// constructor forms, by their text.
    static LIT_INTERN: std::cell::RefCell<std::collections::HashMap<String, Value>> = Default::default();
    /// The objects of `(%%rvm:shared%% ID ...)` forms, by id.
    static LIT_SHARED: std::cell::RefCell<std::collections::HashMap<i64, Value>> = Default::default();
}

/// The form `(%%rvm:shared%% ID PARTS...)` behind a `Sexp::Shared`. Its
/// id says all there is to say about it: it prints as nothing.
#[derive(Clone)]
pub struct SharedForm(pub Rc<Sexp>);
impl std::fmt::Debug for SharedForm {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Ok(())
    }
}
impl PartialEq for SharedForm {
    fn eq(&self, o: &Self) -> bool {
        Rc::ptr_eq(&self.0, &o.0) || self.0 == o.0
    }
}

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
    /// A constant the program reaches from several places (lower.scm):
    /// written `(%%rvm:shared%% ID PARTS...)` once and `(%%rvm:shared%%
    /// ID)` after that, read as the first form each time.
    Shared(i64, SharedForm),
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
            // An i64 outside the fixnum range (s64 immediates).
            Sexp::BigInt(t) => t.parse::<i64>().ok(),
            _ => None,
        }
    }
    /// A raw 64-bit word: the parameter of a u64 or an s64 operation.
    pub fn word(&self) -> Option<u64> {
        match self {
            Sexp::BigInt(t) => t.parse::<u64>().ok().or_else(|| self.int().map(|i| i as u64)),
            _ => self.int().map(|i| i as u64),
        }
    }
    pub fn is_false(&self) -> bool {
        matches!(self, Sexp::Bool(false))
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

    /// Start a new compilation unit: literals are shared only within one.
    pub fn new_literal_unit() {
        LIT_INTERN.with(|t| t.borrow_mut().clear());
        LIT_SHARED.with(|t| t.borrow_mut().clear());
    }

    /// Convert to an immortal, read-only heap value.
    pub fn to_literal(&self) -> Value {
        // A quoted list, vector or string is a fresh object per
        // occurrence, as in Guile's evaluator, except the ones the
        // exporter found the program reaches twice.
        if let Sexp::Shared(id, form) = self {
            if let Some(v) = LIT_SHARED.with(|t| t.borrow().get(id).copied()) {
                return v;
            }
            let v = form.0.to_literal_inner();
            crate::code::cache::note(v, || crate::code::cache::Recipe::Lit(self.clone()));
            LIT_SHARED.with(|t| t.borrow_mut().insert(*id, v));
            return v;
        }
        if matches!(self, Sexp::List(items, None) if matches!(items.first(), Some(Sexp::Sym(m)) if m.starts_with("%%rvm:"))) {
            let key = format!("{:?}", self);
            if let Some(v) = LIT_INTERN.with(|t| t.borrow().get(&key).copied()) {
                return v;
            }
            let v = self.to_literal_inner();
            crate::code::cache::note(v, || crate::code::cache::Recipe::Lit(self.clone()));
            LIT_INTERN.with(|t| t.borrow_mut().insert(key, v));
            return v;
        }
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
            Sexp::Shared(..) => self.to_literal(),
        }
    }
}

pub struct Reader<'a> {
    s: &'a [u8],
    pos: usize,
    /// The `(%%rvm:shared%% ID ...)` forms read so far.
    shared: std::collections::HashMap<i64, SharedForm>,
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
            shared: Default::default(),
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

    /// Go into the next datum, a list, for `item` to read its items one by
    /// one: a tree of a whole program takes 15 times the memory of its
    /// text. False at the end of the input.
    pub fn enter(&mut self) -> RResult<bool> {
        self.skip_ws();
        match self.peek() {
            None => Ok(false),
            Some(b'(') => {
                self.pos += 1;
                Ok(true)
            }
            Some(_) => self.err("expected a list"),
        }
    }

    /// The next item of the list entered; None after its last.
    pub fn item(&mut self) -> RResult<Option<Sexp>> {
        self.skip_ws();
        if self.peek() == Some(b')') {
            self.pos += 1;
            return Ok(None);
        }
        self.read()?.ok_or("eof in list".into()).map(Some)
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

    /// `#2((1 2) (3 4))`, `#0f64(1.0)`, `#1@1(a b)`, `#2u32:0:2()`: becomes
    /// `(%%rvm:array%% type rank lb0 len0 ... element...)`.
    fn read_array(&mut self, t: &str) -> RResult<Sexp> {
        let b = t.as_bytes();
        let mut i = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let rank: usize = t[..i].parse().map_err(|_| "bad array rank")?;
        let start = i;
        while i < b.len() && b[i] != b'@' && b[i] != b':' {
            i += 1;
        }
        let tag = &t[start..i];
        let mut specs: Vec<(i64, Option<i64>)> = Vec::new();
        while i < b.len() {
            let (mut lb, mut len) = (0, None);
            let num = |i: &mut usize| -> RResult<i64> {
                let st = *i;
                if *i < b.len() && (b[*i] == b'-' || b[*i] == b'+') {
                    *i += 1;
                }
                while *i < b.len() && b[*i].is_ascii_digit() {
                    *i += 1;
                }
                t[st..*i].parse::<i64>().map_err(|_| "bad array bound".to_string())
            };
            if b[i] == b'@' {
                i += 1;
                lb = num(&mut i)?;
            }
            if i < b.len() && b[i] == b':' {
                i += 1;
                len = Some(num(&mut i)?);
            }
            specs.push((lb, len));
        }
        if !specs.is_empty() && specs.len() != rank {
            return self.err("the number of shape specifications must match the array rank");
        }
        if self.peek() != Some(b'(') {
            return self.err("missing '(' in array literal");
        }
        self.pos += 1;
        let contents = self.read_list_tail(b')')?;
        let mut elems = Vec::new();
        let mut lens = vec![0i64; rank];
        if rank == 0 {
            match contents {
                Sexp::List(mut items, None) if items.len() == 1 => elems.push(items.pop().unwrap()),
                _ => return self.err("rank-0 array literal needs one element"),
            }
        } else {
            // Lengths from the first element at each depth.
            let mut probe = &contents;
            for l in lens.iter_mut() {
                match probe {
                    Sexp::List(items, None) => {
                        *l = items.len() as i64;
                        match items.first() {
                            Some(x) => probe = x,
                            None => break,
                        }
                    }
                    _ => return self.err("bad array literal"),
                }
            }
            fn flat(x: Sexp, depth: usize, out: &mut Vec<Sexp>) -> Result<(), String> {
                if depth == 0 {
                    out.push(x);
                    return Ok(());
                }
                match x {
                    Sexp::List(items, None) => {
                        for it in items {
                            flat(it, depth - 1, out)?;
                        }
                        Ok(())
                    }
                    _ => Err("bad array literal".into()),
                }
            }
            flat(contents, rank, &mut elems)?;
        }
        for (k, (_, len)) in specs.iter().enumerate() {
            if let Some(n) = len {
                lens[k] = *n;
            }
        }
        if lens.iter().product::<i64>() != elems.len() as i64 {
            return self.err("array literal has the wrong number of elements");
        }
        let mut out = vec![
            Sexp::Sym("%%rvm:array%%".into()),
            if tag.is_empty() { Sexp::Bool(true) } else { Sexp::Sym(tag.into()) },
            Sexp::Int(rank as i64),
        ];
        for k in 0..rank {
            out.push(Sexp::Int(specs.get(k).map(|s| s.0).unwrap_or(0)));
            out.push(Sexp::Int(lens[k]));
        }
        out.extend(elems);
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
        if let (None, Some(Sexp::Sym(m)), Some(&Sexp::Int(id))) = (&tail, items.first(), items.get(1)) {
            if &**m == "%%rvm:shared%%" {
                let form = match items.len() {
                    2 => self.shared.get(&id).cloned().ok_or_else(|| format!("shared constant {} is used before it is written", id))?,
                    _ => {
                        let form = SharedForm(Rc::new(Sexp::List(items, None)));
                        self.shared.insert(id, form.clone());
                        form
                    }
                };
                return Ok(Sexp::Shared(id, form));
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
                // Guile writes a combining mark after a dotted circle.
                if first == '\u{25cc}' && name.chars().count() == 2 {
                    return Ok(Sexp::Char(name.chars().nth(1).unwrap()));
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
                let raw = String::from_utf8_lossy(&self.s[start..self.pos]).into_owned();
                self.pos += 2;
                // Guile's #{...}# escapes: \xHH; and \c for a literal c.
                let mut name = String::with_capacity(raw.len());
                let mut it = raw.chars().peekable();
                while let Some(c) = it.next() {
                    if c != '\\' {
                        name.push(c);
                        continue;
                    }
                    match it.next() {
                        Some('x') => {
                            let hex: String = it.by_ref().take_while(|&d| d != ';').collect();
                            match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                                Some(ch) => name.push(ch),
                                None => return self.err("bad \\x escape in #{...}#"),
                            }
                        }
                        Some(o) => name.push(o),
                        None => {}
                    }
                }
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
                    _ if t.as_bytes().first().is_some_and(u8::is_ascii_digit) => self.read_array(&t),
                    "c32" | "c64" if self.peek() == Some(b'(') => self.read_array(&format!("1{}", t)),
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
