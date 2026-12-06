//! Output plugin. Ports arrive in M3; until then output goes to a
//! per-thread buffer flushed to stdout.

use super::{Builder, Error, BLOCKS, VARIADIC};
use crate::object::{self as o, UNSPECIFIED, Value};
use crate::{prim, printer};

pub fn register(b: &mut Builder) {
    prim!(b, "display", 1, 2, BLOCKS, |c, a| {
        printer::print(a[0], false, &mut c.out);
        Ok(UNSPECIFIED)
    });
    prim!(b, "write", 1, 2, BLOCKS, |c, a| {
        printer::print(a[0], true, &mut c.out);
        Ok(UNSPECIFIED)
    });
    prim!(b, "newline", 0, 1, BLOCKS, |c, a| {
        c.out.push('\n');
        Ok(UNSPECIFIED)
    });
    prim!(b, "write-char", 1, 2, BLOCKS, |c, a| {
        if !a[0].is_char() {
            return Err(Error::wrong_type("write-char", 1, "character", a[0]));
        }
        c.out.push(a[0].char_val());
        Ok(UNSPECIFIED)
    });
    prim!(b, "write-string", 1, 2, BLOCKS, |c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("write-string", 1, "string", a[0]));
        }
        c.out.push_str(&o::string_to_rust(a[0]));
        Ok(UNSPECIFIED)
    });
    prim!(b, "force-output", 0, 1, BLOCKS, |c, a| {
        c.flush();
        Ok(UNSPECIFIED)
    });
    prim!(b, "exit", 0, 1, BLOCKS, |c, a| {
        let code = match a.first() {
            None => 0,
            Some(&v) if v == o::TRUE => 0,
            Some(&v) if v == o::FALSE => 1,
            Some(&v) if v.is_fix() => v.fix_val() as i32,
            Some(_) => 0,
        };
        c.flush();
        std::process::exit(code);
    });
    let _ = VARIADIC;
    let _: fn(Value) = |_| {};
}
