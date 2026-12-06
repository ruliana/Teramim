//! Reader for the s-expressions that Guile's `write` produces in exported CPS.

use crate::value::*;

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
    pub fn read(&mut self) -> RResult<Option<Value>> {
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
                self.read_string().map(Some)
            }
            b'#' => self.read_hash().map(Some),
            _ => self.read_atom().map(Some),
        }
    }

    fn read_quoted(&mut self, name: &str, skip: usize) -> RResult<Option<Value>> {
        self.pos += skip;
        let d = self.read()?.ok_or("eof after quote")?;
        Ok(Some(list(&[intern(name), d])))
    }

    fn read_list_tail(&mut self, close: u8) -> RResult<Value> {
        let mut items = Vec::new();
        let mut tail = NIL;
        loop {
            self.skip_ws();
            match self.peek() {
                None => return self.err("eof in list"),
                Some(c) if c == close => {
                    self.pos += 1;
                    break;
                }
                Some(b'.') if self.s.get(self.pos + 1).map_or(true, |&c| is_delim(c)) => {
                    self.pos += 1;
                    tail = self.read()?.ok_or("eof after dot")?;
                    self.skip_ws();
                    if self.peek() != Some(close) {
                        return self.err("expected close paren after dotted tail");
                    }
                    self.pos += 1;
                    break;
                }
                _ => items.push(self.read()?.ok_or("eof in list")?),
            }
        }
        Ok(list_with_tail(&items, tail))
    }

    fn read_string(&mut self) -> RResult<Value> {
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
                        'x' => {
                            let mut hex = String::new();
                            loop {
                                let h = self.next_char().ok_or("eof in \\x escape")?;
                                if h == ';' {
                                    break;
                                }
                                hex.push(h);
                            }
                            let n = u32::from_str_radix(&hex, 16).map_err(|e| e.to_string())?;
                            out.push(char::from_u32(n).ok_or("bad code point")?);
                        }
                        '\n' => {
                            // line continuation: skip leading whitespace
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
        Ok(string(&out))
    }

    fn next_char(&mut self) -> Option<char> {
        let rest = std::str::from_utf8(&self.s[self.pos..]).ok()?;
        let c = rest.chars().next()?;
        self.pos += c.len_utf8();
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

    fn read_hash(&mut self) -> RResult<Value> {
        // at '#'
        let next = self.s.get(self.pos + 1).copied();
        match next {
            Some(b'(') => {
                self.pos += 2;
                let l = self.read_list_tail(b')')?;
                Ok(vector(list_to_vec(l).ok_or("dotted vector")?))
            }
            Some(b'\\') => {
                self.pos += 2;
                let first = self.next_char().ok_or("eof in char")?;
                // a multi-char name follows only if the next byte isn't a delimiter
                let mut name = first.to_string();
                while let Some(c) = self.peek() {
                    if is_delim(c) {
                        break;
                    }
                    name.push(self.next_char().unwrap());
                }
                if name.chars().count() == 1 {
                    return Ok(Value::chr(first));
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
                    n => return self.err(&format!("unknown char name {}", n)),
                };
                Ok(Value::chr(c))
            }
            Some(b':') => {
                self.pos += 2;
                let t = self.token();
                Ok(keyword(intern(&t)))
            }
            Some(b'{') => {
                // #{weird symbol}#
                self.pos += 2;
                let start = self.pos;
                while self.pos + 1 < self.s.len()
                    && !(self.s[self.pos] == b'}' && self.s[self.pos + 1] == b'#')
                {
                    self.pos += 1;
                }
                let name = String::from_utf8_lossy(&self.s[start..self.pos]).into_owned();
                self.pos += 2;
                Ok(intern(&name))
            }
            _ => {
                self.pos += 1;
                let t = self.token();
                match t.as_str() {
                    "t" | "true" => Ok(TRUE),
                    "f" | "false" => Ok(FALSE),
                    "nil" => Ok(ELISP_NIL),
                    "eof" => Ok(EOF),
                    _ => self.err(&format!("unsupported # syntax: #{}", t)),
                }
            }
        }
    }

    fn read_atom(&mut self) -> RResult<Value> {
        let t = self.token();
        if let Some(n) = parse_number(&t) {
            return Ok(n);
        }
        if t.starts_with('|') && t.ends_with('|') && t.len() >= 2 {
            return Ok(intern(&t[1..t.len() - 1]));
        }
        Ok(intern(&t))
    }
}

pub fn parse_number(t: &str) -> Option<Value> {
    match t {
        "+inf.0" => return Some(flonum(f64::INFINITY)),
        "-inf.0" => return Some(flonum(f64::NEG_INFINITY)),
        "+nan.0" | "-nan.0" => return Some(flonum(f64::NAN)),
        _ => {}
    }
    let first = t.as_bytes().first()?;
    if !(first.is_ascii_digit() || *first == b'-' || *first == b'+' || *first == b'.') {
        return None;
    }
    if let Ok(i) = t.parse::<i64>() {
        if (FIX_MIN..=FIX_MAX).contains(&i) {
            return Some(Value::fix(i));
        }
        return None; // bignum: unsupported in M1
    }
    if t.chars().any(|c| c.is_ascii_digit()) {
        if let Ok(f) = t.parse::<f64>() {
            return Some(flonum(f));
        }
    }
    None
}

pub fn read_all(s: &str) -> RResult<Vec<Value>> {
    let mut r = Reader::new(s);
    let mut out = Vec::new();
    while let Some(v) = r.read()? {
        out.push(v);
    }
    Ok(out)
}
