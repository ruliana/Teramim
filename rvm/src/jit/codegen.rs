//! Bytecode to Cranelift IR. One Cranelift block per bytecode pc; slots
//! are memory operands on the VM frame (`fpp + 8*slot`).

use super::helpers as h;
use super::{RETURN, TAILCALL};
use crate::code::{self, Func, bytecode::*};
use crate::interp::thread::Thread;
use crate::object::{FALSE, Value};
use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::types::{I32, I64};
use cranelift_codegen::ir::{AbiParam, Block, InstBuilder, MemFlagsData as MemFlags, SigRef, Signature, Type, Value as CV};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module, default_libcall_names};
use std::collections::HashMap;
use std::mem::offset_of;

pub struct Jit {
    module: JITModule,
    ctx: Context,
    fctx: FunctionBuilderContext,
    count: usize,
}

// The JIT lives behind a mutex; its raw pointers are to its own memory.
unsafe impl Send for Jit {}

fn entry_sig(cc: CallConv) -> Signature {
    let mut s = Signature::new(cc);
    for ty in [I64, I64, I64, I32] {
        s.params.push(AbiParam::new(ty));
    }
    s.returns.push(AbiParam::new(I32));
    s
}

impl Jit {
    pub fn new() -> Jit {
        let mut fb = settings::builder();
        fb.set("opt_level", "speed").unwrap();
        fb.set("use_colocated_libcalls", "false").unwrap();
        fb.set("is_pic", "false").unwrap();
        let isa = cranelift_native::builder()
            .expect("host ISA not supported by Cranelift")
            .finish(settings::Flags::new(fb))
            .expect("Cranelift ISA");
        let module = JITModule::new(JITBuilder::with_isa(isa, default_libcall_names()));
        let ctx = module.make_context();
        Jit {
            module,
            ctx,
            fctx: FunctionBuilderContext::new(),
            count: 0,
        }
    }

    pub fn compile(&mut self, f: &'static Func) -> Result<*const u8, String> {
        let cc = self.module.isa().default_call_conv();
        let sig = entry_sig(cc);
        let fcfg = self.module.isa().frontend_config();
        self.module.clear_context(&mut self.ctx);
        self.ctx.func.signature = sig.clone();
        {
            let b = FunctionBuilder::new(&mut self.ctx.func, &mut self.fctx);
            let mut g = Gen::new(b, f, cc);
            g.translate()?;
            g.b.seal_all_blocks();
            g.b.finalize(fcfg);
        }
        if std::env::var("RVM_JIT_DUMP").is_ok() {
            eprintln!("{}", self.ctx.func.display());
        }
        let name = format!("rvm_f{}_{}", f.id, self.count);
        self.count += 1;
        let id = self
            .module
            .declare_function(&name, Linkage::Local, &sig)
            .map_err(|e| e.to_string())?;
        self.module
            .define_function(id, &mut self.ctx)
            .map_err(|e| format!("{:?}", e))?;
        self.module.clear_context(&mut self.ctx);
        self.module.finalize_definitions().map_err(|e| e.to_string())?;
        Ok(self.module.get_finalized_function(id))
    }
}

const T_POLL: i32 = offset_of!(Thread, poll) as i32;
const T_STACK: i32 = offset_of!(Thread, stack) as i32;
const T_FP: i32 = offset_of!(Thread, fp) as i32;
const T_FUNC: i32 = offset_of!(Thread, func) as i32;
const T_PC: i32 = offset_of!(Thread, pc) as i32;
const T_NRET: i32 = offset_of!(Thread, nret) as i32;
const T_NARGS: i32 = offset_of!(Thread, nargs) as i32;
const T_TAIL_FUNC: i32 = offset_of!(Thread, tail_func) as i32;
const T_NATIVE_LIMIT: i32 = offset_of!(Thread, native_limit) as i32;
const T_LIMIT: i32 = offset_of!(Thread, limit) as i32;

struct Gen<'a> {
    b: FunctionBuilder<'a>,
    f: &'static Func,
    cc: CallConv,
    t: CV,
    fpi: CV,
    fpp: CV,
    nargs: Variable,
    nret: Variable,
    blocks: Vec<Block>,
    err: Block,
    sigs: HashMap<(Vec<Type>, Option<Type>), SigRef>,
}

fn mf() -> MemFlags {
    MemFlags::trusted()
}

impl<'a> Gen<'a> {
    fn new(b: FunctionBuilder<'a>, f: &'static Func, cc: CallConv) -> Gen<'a> {
        let mut b = b;
        let nargs = b.declare_var(I64);
        let nret = b.declare_var(I64);
        let dummy = CV::from_u32(0);
        Gen {
            b,
            f,
            cc,
            t: dummy,
            fpi: dummy,
            fpp: dummy,
            nargs,
            nret,
            blocks: Vec::new(),
            err: Block::from_u32(0),
            sigs: HashMap::new(),
        }
    }

    fn iconst(&mut self, ty: Type, v: i64) -> CV {
        self.b.ins().iconst(ty, v)
    }
    fn ld(&mut self, s: S) -> CV {
        self.b.ins().load(I64, mf(), self.fpp, 8 * s as i32)
    }
    fn st(&mut self, s: S, v: CV) {
        self.b.ins().store(mf(), v, self.fpp, 8 * s as i32);
    }
    fn slot_addr(&mut self, s: S) -> CV {
        self.b.ins().iadd_imm_s(self.fpp, 8 * s as i64)
    }
    fn tload(&mut self, ty: Type, off: i32) -> CV {
        self.b.ins().load(ty, mf(), self.t, off)
    }
    fn tstore(&mut self, v: CV, off: i32) {
        self.b.ins().store(mf(), v, self.t, off);
    }

    /// Call the helper at `addr`.
    fn call(&mut self, addr: usize, params: &[Type], ret: Option<Type>, args: &[CV]) -> Option<CV> {
        let key = (params.to_vec(), ret);
        let sr = match self.sigs.get(&key) {
            Some(s) => *s,
            None => {
                let mut s = Signature::new(self.cc);
                for &p in params {
                    s.params.push(AbiParam::new(p));
                }
                if let Some(r) = ret {
                    s.returns.push(AbiParam::new(r));
                }
                let sr = self.b.import_signature(s);
                self.sigs.insert(key, sr);
                sr
            }
        };
        let callee = self.iconst(I64, addr as i64);
        let inst = self.b.ins().call_indirect(sr, callee, args);
        self.b.inst_results(inst).first().copied()
    }

    /// Jump to the error exit: the error was raised in frame `efp`, in
    /// function `efunc` at `epc`.
    fn raise_at(&mut self, efp: CV, efunc: u32, epc: u64) {
        let fu = self.iconst(I32, efunc as i64);
        let pc = self.iconst(I32, epc as i64);
        self.b.ins().jump(self.err, &[efp.into(), fu.into(), pc.into()]);
    }

    /// Continue in a new block if `st` is zero; else raise at `pc`.
    fn check(&mut self, st: CV, pc: usize) {
        let ok = self.b.create_block();
        let bad = self.b.create_block();
        self.b.ins().brif(st, bad, &[], ok, &[]);
        self.b.switch_to_block(bad);
        self.raise_at(self.fpi, self.f.id, pc as u64);
        self.b.switch_to_block(ok);
    }

    /// Branch to pc `tg` if `c` differs from `neg`, else to `next`.
    fn branch(&mut self, c: CV, neg: bool, tg: u32, next: usize) {
        let (bt, bn) = (self.blocks[tg as usize], self.blocks[next]);
        if neg {
            self.b.ins().brif(c, bn, &[], bt, &[]);
        } else {
            self.b.ins().brif(c, bt, &[], bn, &[]);
        }
    }

    /// Branch on a helper's test result (0, 1, or 2 for an error).
    fn branch_result(&mut self, r: CV, pc: usize, neg: bool, tg: u32) {
        let e = self.b.ins().icmp_imm_s(IntCC::Equal, r, 2);
        self.check(e, pc);
        self.branch(r, neg, tg, pc + 1);
    }

    fn both_fix(&mut self, x: CV, y: CV) -> CV {
        let a = self.b.ins().band_imm_s(x, 3);
        let a = self.b.ins().icmp_imm_s(IntCC::Equal, a, 1);
        let c = self.b.ins().band_imm_s(y, 3);
        let c = self.b.ins().icmp_imm_s(IntCC::Equal, c, 1);
        self.b.ins().band(a, c)
    }

    fn is_fix(&mut self, x: CV) -> CV {
        let a = self.b.ins().band_imm_s(x, 3);
        self.b.ins().icmp_imm_s(IntCC::Equal, a, 1)
    }

    fn poll(&mut self, pc: usize) {
        let p = self.tload(I32, T_POLL);
        let slow = self.b.create_block();
        let cont = self.b.create_block();
        self.b.ins().brif(p, slow, &[], cont, &[]);
        self.b.switch_to_block(slow);
        let fu = self.iconst(I32, self.f.id as i64);
        let pcv = self.iconst(I32, pc as i64);
        self.call(h::poll as usize, &[I64, I64, I32, I32], None, &[self.t, self.fpi, fu, pcv]);
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(cont);
    }

    /// Fixnum fast path for `d = x OP y` (`yt` the tagged y), with the
    /// generic helper on overflow or non-fixnum input.
    fn arith(&mut self, pc: usize, d: S, x: CV, y: CV, guard: CV, sub: bool) {
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.blocks[pc + 1];
        self.b.ins().brif(guard, fast, &[], slow, &[]);
        self.b.switch_to_block(fast);
        let y1 = self.b.ins().iadd_imm_s(y, -1);
        let (r, of) = if sub {
            self.b.ins().ssub_overflow(x, y1)
        } else {
            self.b.ins().sadd_overflow(x, y1)
        };
        let store = self.b.create_block();
        self.b.ins().brif(of, slow, &[], store, &[]);
        self.b.switch_to_block(store);
        self.st(d, r);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(slow);
        let out = self.slot_addr(d);
        let helper = if sub { h::sub as usize } else { h::add as usize };
        let st = self.call(helper, &[I64, I64, I64, I64], Some(I32), &[self.t, x, y, out]).unwrap();
        self.check(st, pc);
        self.b.ins().jump(done, &[]);
    }

    /// After a call returned status `r` in the frame at `nfp`: pass on
    /// anything but RETURN, else pick up `t.nret` and go on at `pc + 1`.
    fn after_call(&mut self, r: CV, pc: usize) {
        let ok = self.b.create_block();
        let out = self.b.create_block();
        self.b.ins().brif(r, out, &[], ok, &[]);
        self.b.switch_to_block(out);
        self.b.ins().return_(&[r]);
        self.b.switch_to_block(ok);
        let n = self.tload(I64, T_NRET);
        self.b.def_var(self.nret, n);
        self.b.ins().jump(self.blocks[pc + 1], &[]);
    }

    fn header(&mut self, f: S, pc: usize) {
        let d = self.iconst(I64, f as i64);
        self.st(f - 2, d);
        let r = self.iconst(I64, ra(self.f.id, (pc + 1) as u32) as i64);
        self.st(f - 1, r);
    }

    fn translate(&mut self) -> Result<(), String> {
        let f = self.f;
        let n = f.code.len();
        if n == 0 {
            return Err("empty function".into());
        }
        let entry = self.b.create_block();
        self.b.append_block_params_for_function_params(entry);
        self.b.switch_to_block(entry);
        let ps = self.b.block_params(entry).to_vec();
        self.t = ps[0];
        self.fpi = ps[1];
        self.b.def_var(self.nargs, ps[2]);
        let entry_pc = ps[3];
        let stack = self.tload(I64, T_STACK);
        let off = self.b.ins().ishl_imm_s(self.fpi, 3);
        self.fpp = self.b.ins().iadd(stack, off);
        let nr = self.tload(I64, T_NRET);
        self.b.def_var(self.nret, nr);

        self.blocks = (0..=n).map(|_| self.b.create_block()).collect();
        self.err = self.b.create_block();
        self.b.append_block_param(self.err, I64);
        self.b.append_block_param(self.err, I32);
        self.b.append_block_param(self.err, I32);

        // Machine stack check (native recursion).
        let sp = self.b.ins().get_stack_pointer(I64);
        let lim = self.tload(I64, T_NATIVE_LIMIT);
        let over = self.b.ins().icmp(IntCC::UnsignedLessThan, sp, lim);
        let ovb = self.b.create_block();
        let go = self.b.create_block();
        self.b.ins().brif(over, ovb, &[], go, &[]);
        self.b.switch_to_block(ovb);
        let k = self.iconst(I32, h::E_OVERFLOW as i64);
        let z = self.iconst(I64, 0);
        self.call(h::error as usize, &[I64, I32, I64], None, &[self.t, k, z]);
        self.raise_at(self.fpi, f.id, RA_PC_MASK);
        self.b.switch_to_block(go);
        let mut sw = Switch::new();
        for &e in f.entries.iter() {
            if e != 0 {
                sw.set_entry(e as u128, self.blocks[e as usize]);
            }
        }
        sw.emit(&mut self.b, entry_pc, self.blocks[0]);

        // Error exit.
        self.b.switch_to_block(self.err);
        let eps = self.b.block_params(self.err).to_vec();
        self.tstore(eps[0], T_FP);
        self.tstore(eps[1], T_FUNC);
        self.tstore(eps[2], T_PC);
        let r = self.iconst(I32, super::ERROR as i64);
        self.b.ins().return_(&[r]);

        // Past the end (never reached).
        self.b.switch_to_block(self.blocks[n]);
        self.b.ins().trap(cranelift_codegen::ir::TrapCode::unwrap_user(1));

        for pc in 0..n {
            self.b.switch_to_block(self.blocks[pc]);
            self.ins(pc, f.code[pc])?;
        }
        Ok(())
    }

    fn ins(&mut self, pc: usize, ins: I) -> Result<(), String> {
        let f = self.f;
        let next = pc + 1;
        let fid = f.id;
        macro_rules! fallthrough {
            () => {{
                self.b.ins().jump(self.blocks[next], &[]);
            }};
        }
        match ins {
            I::Mov(d, s) => {
                let v = self.ld(s);
                self.st(d, v);
                fallthrough!();
            }
            I::Const(d, v) => {
                let c = self.iconst(I64, v.0 as i64);
                self.st(d, c);
                fallthrough!();
            }
            I::Raw(d, v) => {
                let c = self.iconst(I64, v as i64);
                self.st(d, c);
                fallthrough!();
            }
            I::Jmp(tg) => {
                self.b.ins().jump(self.blocks[tg as usize], &[]);
            }
            I::Loop(tg) => {
                self.poll(pc);
                self.b.ins().jump(self.blocks[tg as usize], &[]);
            }
            I::Enter => {
                self.poll(pc);
                fallthrough!();
            }
            I::BrFalse { neg, a, t } => {
                let x = self.ld(a);
                let c = self.b.ins().icmp_imm_s(IntCC::Equal, x, FALSE.0 as i64);
                self.branch(c, neg, t, next);
            }
            I::BrEq { neg, a, b, t } => {
                let (x, y) = (self.ld(a), self.ld(b));
                let c = self.b.ins().icmp(IntCC::Equal, x, y);
                self.branch(c, neg, t, next);
            }
            I::BrConst { neg, a, t, c } => {
                let x = self.ld(a);
                let c = self.b.ins().icmp_imm_s(IntCC::Equal, x, c.0 as i64);
                self.branch(c, neg, t, next);
            }
            I::BrImm { op, neg, a, t, imm } => {
                let x = self.ld(a);
                let i = imm as i64;
                let c = match op {
                    BImm::U64Lt => self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, x, i),
                    BImm::ImmU64Lt => self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, x, i),
                    BImm::U64Eq => self.b.ins().icmp_imm_s(IntCC::Equal, x, i),
                    BImm::S64Lt => self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, i),
                    BImm::ImmS64Lt => self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, x, i),
                    BImm::S64Eq => self.b.ins().icmp_imm_s(IntCC::Equal, x, i),
                };
                self.branch(c, neg, t, next);
            }
            I::Br1 { op, neg, a, t } => {
                let x = self.ld(a);
                let o = self.iconst(I32, op as i64);
                let r = self.call(h::br1 as usize, &[I64, I32, I64], Some(I32), &[self.t, o, x]).unwrap();
                self.branch_result(r, pc, neg, t);
            }
            I::Br2 { op, neg, a, b, t } => {
                let (x, y) = (self.ld(a), self.ld(b));
                let o = self.iconst(I32, op as i64);
                let r = self
                    .call(h::br2 as usize, &[I64, I32, I64, I64], Some(I32), &[self.t, o, x, y])
                    .unwrap();
                self.branch_result(r, pc, neg, t);
            }
            I::BrLt { neg, a, b, t } | I::BrNumEq { neg, a, b, t } => {
                let lt = matches!(ins, I::BrLt { .. });
                let (x, y) = (self.ld(a), self.ld(b));
                let g = self.both_fix(x, y);
                let fast = self.b.create_block();
                let slow = self.b.create_block();
                self.b.ins().brif(g, fast, &[], slow, &[]);
                self.b.switch_to_block(fast);
                let cc = if lt { IntCC::SignedLessThan } else { IntCC::Equal };
                let c = self.b.ins().icmp(cc, x, y);
                self.branch(c, neg, t, next);
                self.b.switch_to_block(slow);
                let helper = if lt { h::lt as usize } else { h::num_eq as usize };
                let r = self.call(helper, &[I64, I64, I64], Some(I32), &[self.t, x, y]).unwrap();
                self.branch_result(r, pc, neg, t);
            }
            I::BrCmpI { op, neg, a, t, imm } => {
                let x = self.ld(a);
                let g = self.is_fix(x);
                let fast = self.b.create_block();
                let slow = self.b.create_block();
                self.b.ins().brif(g, fast, &[], slow, &[]);
                self.b.switch_to_block(fast);
                let cc = match op {
                    CmpI::Lt => IntCC::SignedLessThan,
                    CmpI::Gt => IntCC::SignedGreaterThan,
                    CmpI::Le => IntCC::SignedLessThanOrEqual,
                    CmpI::Ge => IntCC::SignedGreaterThanOrEqual,
                    CmpI::Eq => IntCC::Equal,
                };
                let c = self.b.ins().icmp_imm_s(cc, x, Value::fix(imm as i64).0 as i64);
                self.branch(c, neg, t, next);
                self.b.switch_to_block(slow);
                let o = self.iconst(I32, op as i64);
                let iv = self.iconst(I64, imm as i64);
                let r = self
                    .call(h::cmpi as usize, &[I64, I32, I64, I64], Some(I32), &[self.t, o, x, iv])
                    .unwrap();
                self.branch_result(r, pc, neg, t);
            }
            I::Switch { a, table } => {
                let x = self.ld(a);
                let tab = &f.tables[table as usize];
                let mut sw = Switch::new();
                for (i, &tg) in tab.iter().enumerate().take(tab.len() - 1) {
                    sw.set_entry(i as u128, self.blocks[tg as usize]);
                }
                let dflt = self.blocks[*tab.last().unwrap() as usize];
                sw.emit(&mut self.b, x, dflt);
            }
            I::Arity { req, opt, rest, alt } => {
                let n = self.b.use_var(self.nargs);
                let lo = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, n, req as i64);
                let ok = if rest {
                    lo
                } else {
                    let hi = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThanOrEqual, n, (req + opt) as i64);
                    self.b.ins().band(lo, hi)
                };
                let okb = self.b.create_block();
                let bad = self.b.create_block();
                self.b.ins().brif(ok, okb, &[], bad, &[]);
                self.b.switch_to_block(bad);
                if alt == NO_ALT {
                    let k = self.iconst(I32, h::E_ARGS as i64);
                    let p = self.ld(0);
                    self.call(h::error as usize, &[I64, I32, I64], None, &[self.t, k, p]);
                    self.raise_at(self.fpi, fid, RA_PC_MASK);
                } else {
                    self.b.ins().jump(self.blocks[alt as usize], &[]);
                }
                self.b.switch_to_block(okb);
                if opt > 0 || rest {
                    let (r, o, rs) = (
                        self.iconst(I32, req as i64),
                        self.iconst(I32, opt as i64),
                        self.iconst(I32, rest as i64),
                    );
                    self.call(
                        h::arity_fill as usize,
                        &[I64, I64, I64, I32, I32, I32],
                        None,
                        &[self.t, self.fpi, n, r, o, rs],
                    );
                }
                fallthrough!();
            }
            I::Call { f: fs, nargs } => {
                self.header(fs, pc);
                let nfp = self.b.ins().iadd_imm_s(self.fpi, fs as i64);
                let na = self.iconst(I64, nargs as i64);
                let k = self.iconst(I32, u32::MAX as i64);
                let tl = self.iconst(I32, 0);
                let r = self
                    .call(h::dispatch as usize, &[I64, I64, I64, I32, I32], Some(I32), &[self.t, nfp, na, k, tl])
                    .unwrap();
                self.after_call(r, pc);
            }
            I::CallK { f: fs, nargs, func: target } => {
                self.header(fs, pc);
                let nfp = self.b.ins().iadd_imm_s(self.fpi, fs as i64);
                let tf = code::get(target);
                // Stack overflow check for the callee frame.
                let top = self.b.ins().iadd_imm_s(nfp, tf.frame_len as i64);
                let lim = self.tload(I64, T_LIMIT);
                let over = self.b.ins().icmp(IntCC::UnsignedGreaterThan, top, lim);
                let ovb = self.b.create_block();
                let go = self.b.create_block();
                self.b.ins().brif(over, ovb, &[], go, &[]);
                self.b.switch_to_block(ovb);
                let k = self.iconst(I32, h::E_OVERFLOW as i64);
                let z = self.iconst(I64, 0);
                self.call(h::error as usize, &[I64, I32, I64], None, &[self.t, k, z]);
                self.raise_at(nfp, target, RA_PC_MASK);
                self.b.switch_to_block(go);

                let na = self.iconst(I64, nargs as i64);
                let addr = self.iconst(I64, &tf.native as *const _ as i64);
                let p = self.b.ins().load(I64, MemFlags::trusted(), addr, 0);
                let nat = self.b.create_block();
                let interp = self.b.create_block();
                let tailb = self.b.create_block();
                let merge = self.b.create_block();
                self.b.append_block_param(merge, I32);
                self.b.ins().brif(p, nat, &[], interp, &[]);
                // Native callee.
                self.b.switch_to_block(nat);
                let sr = self.b.import_signature(entry_sig(self.cc));
                let zero = self.iconst(I32, 0);
                let call = self.b.ins().call_indirect(sr, p, &[self.t, nfp, na, zero]);
                let r = self.b.inst_results(call)[0];
                let is_tail = self.b.ins().icmp_imm_s(IntCC::Equal, r, TAILCALL as i64);
                self.b.ins().brif(is_tail, tailb, &[], merge, &[r.into()]);
                self.b.switch_to_block(tailb);
                let tn = self.tload(I64, T_NARGS);
                let tk = self.tload(I32, T_TAIL_FUNC);
                let one = self.iconst(I32, 1);
                let r2 = self
                    .call(h::dispatch as usize, &[I64, I64, I64, I32, I32], Some(I32), &[self.t, nfp, tn, tk, one])
                    .unwrap();
                self.b.ins().jump(merge, &[r2.into()]);
                // Interpreted callee.
                self.b.switch_to_block(interp);
                let kk = self.iconst(I32, target as i64);
                let tl = self.iconst(I32, 0);
                let r3 = self
                    .call(h::dispatch as usize, &[I64, I64, I64, I32, I32], Some(I32), &[self.t, nfp, na, kk, tl])
                    .unwrap();
                self.b.ins().jump(merge, &[r3.into()]);
                self.b.switch_to_block(merge);
                let r = self.b.block_params(merge)[0];
                self.after_call(r, pc);
            }
            I::TailCall { f: fs, nargs } | I::TailCallK { f: fs, nargs, .. } => {
                for i in 0..=nargs as S {
                    let v = self.ld(fs + i);
                    self.st(i, v);
                }
                let target = match ins {
                    I::TailCallK { func, .. } => func,
                    _ => u32::MAX,
                };
                if target == fid {
                    let na = self.iconst(I64, nargs as i64);
                    self.b.def_var(self.nargs, na);
                    self.b.ins().jump(self.blocks[0], &[]);
                } else {
                    let na = self.iconst(I64, nargs as i64);
                    self.tstore(na, T_NARGS);
                    let tk = self.iconst(I32, target as i64);
                    self.tstore(tk, T_TAIL_FUNC);
                    let fu = self.iconst(I32, fid as i64);
                    self.tstore(fu, T_FUNC);
                    let r = self.iconst(I32, TAILCALL as i64);
                    self.b.ins().return_(&[r]);
                }
            }
            I::Recv1 { f: fs, d } => {
                let n = self.b.use_var(self.nret);
                let bad = self.b.ins().icmp_imm_s(IntCC::NotEqual, n, 1);
                let badb = self.b.create_block();
                let ok = self.b.create_block();
                self.b.ins().brif(bad, badb, &[], ok, &[]);
                self.b.switch_to_block(badb);
                let k = self.iconst(I32, h::E_VALUES as i64);
                self.call(h::error as usize, &[I64, I32, I64], None, &[self.t, k, n]);
                self.raise_at(self.fpi, fid, pc as u64);
                self.b.switch_to_block(ok);
                let v = self.ld(fs);
                self.st(d, v);
                fallthrough!();
            }
            I::Recv { f: fs, rest, list } => {
                let n = self.b.use_var(self.nret);
                let fu = self.iconst(I32, fid as i64);
                let (a, r, l) = (
                    self.iconst(I32, fs as i64),
                    self.iconst(I32, rest as i64),
                    self.iconst(I32, list as i64),
                );
                let st = self
                    .call(
                        h::recv as usize,
                        &[I64, I64, I32, I32, I32, I32, I64],
                        Some(I32),
                        &[self.t, self.fpi, fu, a, r, l, n],
                    )
                    .unwrap();
                self.check(st, pc);
                fallthrough!();
            }
            I::Ret1(s) => {
                let v = self.ld(s);
                self.st(0, v);
                let one = self.iconst(I64, 1);
                self.tstore(one, T_NRET);
                let r = self.iconst(I32, RETURN as i64);
                self.b.ins().return_(&[r]);
            }
            I::Ret { list } => {
                let fu = self.iconst(I32, fid as i64);
                let l = self.iconst(I32, list as i64);
                self.call(h::ret_list as usize, &[I64, I64, I32, I32], None, &[self.t, self.fpi, fu, l]);
                let r = self.iconst(I32, RETURN as i64);
                self.b.ins().return_(&[r]);
            }
            I::Add { d, a, b } | I::Sub { d, a, b } => {
                let sub = matches!(ins, I::Sub { .. });
                let (x, y) = (self.ld(a), self.ld(b));
                let g = self.both_fix(x, y);
                self.arith(pc, d, x, y, g, sub);
            }
            I::AddImm { d, a, imm } | I::SubImm { d, a, imm } => {
                let sub = matches!(ins, I::SubImm { .. });
                let x = self.ld(a);
                let y = self.iconst(I64, Value::fix(imm).0 as i64);
                let g = self.is_fix(x);
                self.arith(pc, d, x, y, g, sub);
            }
            I::Op1 { op, d, a } => {
                let x = self.ld(a);
                let o = self.iconst(I32, op as i64);
                let out = self.slot_addr(d);
                let st = self
                    .call(h::op1 as usize, &[I64, I32, I64, I64], Some(I32), &[self.t, o, x, out])
                    .unwrap();
                self.check(st, pc);
                fallthrough!();
            }
            I::Op2 { op, d, a, b } => {
                let (x, y) = (self.ld(a), self.ld(b));
                let o = self.iconst(I32, op as i64);
                let out = self.slot_addr(d);
                let st = self
                    .call(h::op2 as usize, &[I64, I32, I64, I64, I64], Some(I32), &[self.t, o, x, y, out])
                    .unwrap();
                self.check(st, pc);
                fallthrough!();
            }
            I::OpI { op, d, a, imm } => {
                let x = self.ld(a);
                let o = self.iconst(I32, op as i64);
                let iv = self.iconst(I64, imm);
                let out = self.slot_addr(d);
                let st = self
                    .call(h::opi as usize, &[I64, I32, I64, I64, I64], Some(I32), &[self.t, o, x, iv, out])
                    .unwrap();
                self.check(st, pc);
                fallthrough!();
            }
            I::Set2 { op, a, b } => {
                let (x, y) = (self.ld(a), self.ld(b));
                let o = self.iconst(I32, op as i64);
                let st = self
                    .call(h::set2 as usize, &[I64, I32, I64, I64], Some(I32), &[self.t, o, x, y])
                    .unwrap();
                self.check(st, pc);
                fallthrough!();
            }
            I::Set3 { op, a, b, c } => {
                let (x, y, z) = (self.ld(a), self.ld(b), self.ld(c));
                let o = self.iconst(I32, op as i64);
                let st = self
                    .call(h::set3 as usize, &[I64, I32, I64, I64, I64], Some(I32), &[self.t, o, x, y, z])
                    .unwrap();
                self.check(st, pc);
                fallthrough!();
            }
            I::SetI { op, a, b, imm } => {
                let (x, y) = (self.ld(a), self.ld(b));
                let o = self.iconst(I32, op as i64);
                let iv = self.iconst(I64, imm);
                let st = self
                    .call(h::seti as usize, &[I64, I32, I64, I64, I64], Some(I32), &[self.t, o, x, iv, y])
                    .unwrap();
                self.check(st, pc);
                fallthrough!();
            }
            I::MakeClosure { d, nfree } => {
                let n = self.iconst(I64, nfree as i64);
                let v = self.call(h::make_closure as usize, &[I64], Some(I64), &[n]).unwrap();
                self.st(d, v);
                fallthrough!();
            }
            I::SetCode { c, code: cs } => {
                let (x, y) = (self.ld(c), self.ld(cs));
                self.call(h::set_code as usize, &[I64, I64], None, &[x, y]);
                fallthrough!();
            }
            I::MakePairEnv { d } => {
                let v = self.call(h::make_pair_env as usize, &[], Some(I64), &[]).unwrap();
                self.st(d, v);
                fallthrough!();
            }
            I::PrimCall { d, id, f: fs, nargs } => {
                let (dv, iv, fv, nv) = (
                    self.iconst(I32, d as i64),
                    self.iconst(I32, id as i64),
                    self.iconst(I32, fs as i64),
                    self.iconst(I32, nargs as i64),
                );
                let st = self
                    .call(
                        h::prim_call as usize,
                        &[I64, I64, I32, I32, I32, I32],
                        Some(I32),
                        &[self.t, self.fpi, dv, iv, fv, nv],
                    )
                    .unwrap();
                self.check(st, pc);
                fallthrough!();
            }
            I::Throw { idx, list } => {
                let fu = self.iconst(I32, fid as i64);
                let (iv, lv) = (self.iconst(I32, idx as i64), self.iconst(I32, list as i64));
                self.call(
                    h::throw as usize,
                    &[I64, I64, I32, I32, I32],
                    Some(I32),
                    &[self.t, self.fpi, fu, iv, lv],
                );
                self.raise_at(self.fpi, fid, pc as u64);
            }
            I::Prompt { tag, escape, handler } => {
                let tv = self.ld(tag);
                let fu = self.iconst(I32, fid as i64);
                let (ev, hv) = (self.iconst(I32, escape as i64), self.iconst(I32, handler as i64));
                self.call(
                    h::prompt as usize,
                    &[I64, I64, I32, I64, I32, I32],
                    None,
                    &[self.t, self.fpi, fu, tv, ev, hv],
                );
                fallthrough!();
            }
            I::Unwind | I::PopFluid => {
                self.call(h::unwind as usize, &[I64], None, &[self.t]);
                fallthrough!();
            }
            I::Wind { a, b } => {
                let (x, y) = (self.ld(a), self.ld(b));
                self.call(h::wind as usize, &[I64, I64, I64], None, &[self.t, x, y]);
                fallthrough!();
            }
            I::PushFluid { a, b } => {
                let (x, y) = (self.ld(a), self.ld(b));
                let st = self
                    .call(h::push_fluid as usize, &[I64, I64, I64], Some(I32), &[self.t, x, y])
                    .unwrap();
                self.check(st, pc);
                fallthrough!();
            }
            I::Unreachable => {
                let k = self.iconst(I32, h::E_UNREACHABLE as i64);
                let z = self.iconst(I64, 0);
                self.call(h::error as usize, &[I64, I32, I64], None, &[self.t, k, z]);
                self.raise_at(self.fpi, fid, pc as u64);
            }
        }
        Ok(())
    }
}
