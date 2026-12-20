//! Bytecode to Cranelift IR. One Cranelift block per bytecode pc; slots
//! are memory operands on the VM frame (`fpp + 8*slot`).

use super::helpers as h;
use super::{RETURN, TAILCALL};
use crate::code::{self, Func, bytecode::*};
use crate::interp::thread::Thread;
use crate::object::{self as o, FALSE, Value};
use crate::runtime::bytevectors as bv;
use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types::{F32, F64, I8, I16, I32, I64};
use cranelift_codegen::ir::{AbiParam, Block, FuncRef, InstBuilder, MemFlagsData as MemFlags, SigRef, Signature, Type, Value as CV};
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
    /// Trampolines for helper calls on cold paths: [without, with] the
    /// thread as the helper's first argument.
    tramp: [usize; 2],
}

// The JIT lives behind a mutex; its raw pointers are to its own memory.
unsafe impl Send for Jit {}

/// A trampoline's signature: the helper's address and four arguments;
/// no register is clobbered. (The result goes through `Thread::ret`:
/// Cranelift's PreserveAll epilogue restores the return register too.)
fn tramp_sig() -> Signature {
    let mut s = Signature::new(CallConv::PreserveAll);
    s.params.push(AbiParam::new(I64));
    s
}

/// The host-callable wrapper: thread, frame index, argument count,
/// entry pc.
fn entry_sig(cc: CallConv) -> Signature {
    let mut s = Signature::new(cc);
    for ty in [I64, I64, I64, I32] {
        s.params.push(AbiParam::new(ty));
    }
    s.returns.push(AbiParam::new(I32));
    s
}

/// A native body: frame address, argument count, entry pc; the thread
/// is in the pinned register. It returns, all in registers:
/// - its status;
/// - its frame's address: with that the caller finds its own frame
///   again (a constant below), so the address never has to survive a
///   call in a register;
/// - on RETURN, the number of values and the first value. The other
///   values are in the frame from slot 1; slot 0 and `Thread::nret` are
///   written only for callers that are not native bodies (the host
///   wrapper does it).
fn body_sig() -> Signature {
    let mut s = Signature::new(CallConv::Tail);
    for ty in [I64, I64, I32] {
        s.params.push(AbiParam::new(ty));
    }
    for ty in [I32, I64, I64, I64] {
        s.returns.push(AbiParam::new(ty));
    }
    s
}

impl Jit {
    pub fn new() -> Jit {
        let mut fb = settings::builder();
        fb.set("opt_level", &std::env::var("RVM_JIT_OPT").unwrap_or_else(|_| "none".into())).unwrap();
        fb.set("use_colocated_libcalls", "false").unwrap();
        fb.set("is_pic", "false").unwrap();
        fb.set("preserve_frame_pointers", "true").unwrap();
        // The thread pointer lives in the pinned register (r15 on x86-64)
        // in every native body: no argument, no register to save.
        fb.set("enable_pinned_reg", "true").unwrap();
        // The IR verifier costs ~4% of run time on large programs; on only
        // when asked (RVM_JIT_VERIFY=1) or in debug builds.
        let verify = cfg!(debug_assertions) || std::env::var_os("RVM_JIT_VERIFY").is_some();
        fb.set("enable_verifier", if verify { "true" } else { "false" }).unwrap();
        if let Ok(ra) = std::env::var("RVM_JIT_REGALLOC") {
            fb.set("regalloc_algorithm", &ra).unwrap();
        }
        let isa = cranelift_native::builder()
            .expect("host ISA not supported by Cranelift")
            .finish(settings::Flags::new(fb))
            .expect("Cranelift ISA");
        let module = JITModule::new(JITBuilder::with_isa(isa, default_libcall_names()));
        let ctx = module.make_context();
        let mut jit = Jit {
            module,
            ctx,
            fctx: FunctionBuilderContext::new(),
            count: 0,
            tramp: [0; 2],
        };
        jit.tramp = [jit.trampoline(false), jit.trampoline(true)];
        jit
    }

    /// Call `helper(thread, a1..a4)` (or `helper(a1..a4)`) with the host
    /// convention, leave its result in `Thread::ret`, and return with
    /// every register as it was.
    fn trampoline(&mut self, with_t: bool) -> usize {
        let host = self.module.isa().default_call_conv();
        let fcfg = self.module.isa().frontend_config();
        let sig = tramp_sig();
        self.module.clear_context(&mut self.ctx);
        self.ctx.func.signature = sig.clone();
        let id = self
            .module
            .declare_function(&format!("rvm_tramp{}", with_t as u8), Linkage::Local, &sig)
            .expect("trampoline");
        {
            let mut b = FunctionBuilder::new(&mut self.ctx.func, &mut self.fctx);
            let blk = b.create_block();
            b.append_block_params_for_function_params(blk);
            b.switch_to_block(blk);
            let t = b.block_params(blk)[0];
            let helper = b.ins().load(I64, mf(), t, T_TARG);
            let mut args: Vec<CV> = if with_t { vec![t] } else { Vec::new() };
            for i in 1..5 {
                args.push(b.ins().load(I64, mf(), t, T_TARG + 8 * i));
            }
            let mut hs = Signature::new(host);
            for _ in &args {
                hs.params.push(AbiParam::new(I64));
            }
            hs.returns.push(AbiParam::new(I64));
            let sr = b.import_signature(hs);
            let call = b.ins().call_indirect(sr, helper, &args);
            let r = b.inst_results(call)[0];
            let t = b.ins().get_pinned_reg(I64);
            b.ins().store(mf(), r, t, T_RET);
            b.ins().return_(&[]);
            b.seal_all_blocks();
            b.finalize(fcfg);
        }
        self.module.define_function(id, &mut self.ctx).expect("trampoline");
        self.module.clear_context(&mut self.ctx);
        self.module.finalize_definitions().expect("trampoline");
        self.module.get_finalized_function(id) as usize
    }

    /// Give back what compiling a large function left in the reusable
    /// buffers (tens of megabytes for a function of thousands of
    /// instructions).
    pub fn trim(&mut self) {
        self.ctx = self.module.make_context();
        self.fctx = FunctionBuilderContext::new();
    }

    /// Compile `f`; returns its host-callable wrapper and its body.
    pub fn compile(&mut self, f: &'static Func) -> Result<(*const u8, *const u8), String> {
        let cc = self.module.isa().default_call_conv();
        let sig = body_sig();
        let fcfg = self.module.isa().frontend_config();
        self.module.clear_context(&mut self.ctx);
        self.ctx.func.signature = sig.clone();
        let name = format!("rvm_f{}_{}", f.id, self.count);
        self.count += 1;
        let id = self
            .module
            .declare_function(&name, Linkage::Local, &sig)
            .map_err(|e| e.to_string())?;
        // The function itself, for self calls.
        let me = self.module.declare_func_in_func(id, &mut self.ctx.func);
        {
            let b = FunctionBuilder::new(&mut self.ctx.func, &mut self.fctx);
            let mut g = Gen::new(b, f, cc, me, self.tramp);
            g.translate()?;
            g.b.seal_all_blocks();
            g.b.finalize(fcfg);
        }
        if std::env::var("RVM_JIT_DUMP").is_ok() {
            eprintln!("; function {} {} hints {:?}", f.id, crate::printer::to_string(f.name, true), f.call_hints.iter().map(|h| (h.0, crate::printer::to_string(h.1, true))).collect::<Vec<_>>());
            for (pc, i) in f.code.iter().enumerate() {
                eprintln!(";   {} {:?}", pc, i);
            }
            if std::env::var("RVM_JIT_DUMP").map_or(false, |v| v == "2") { eprintln!("{}", self.ctx.func.display()); }
        }
        if std::env::var_os("RVM_JIT_TIMES").is_some() {
            let func = &self.ctx.func;
            let (mut insts, mut cold) = (0, 0);
            for b in func.layout.blocks() {
                let n = func.layout.block_insts(b).count();
                insts += n;
                if func.layout.is_cold(b) {
                    cold += n;
                }
            }
            eprintln!("[jit-ir] {} {} instrs {} slots: {} insts {} cold {} blocks", crate::printer::to_string(f.name, true), f.code.len(), f.frame_len, insts, cold, func.layout.blocks().count());
        }
        let disasm = std::env::var("RVM_JIT_DISASM").is_ok();
        self.ctx.set_disasm(disasm);
        self.module
            .define_function(id, &mut self.ctx)
            .map_err(|e| format!("{:?}", e))?;
        if disasm {
            if let Some(cc) = self.ctx.compiled_code() {
                eprintln!("; function {}\n{}", f.id, cc.vcode.as_deref().unwrap_or(""));
            }
        }
        let body_len = self.ctx.compiled_code().map_or(0, |c| c.code_buffer().len());
        self.module.clear_context(&mut self.ctx);

        // Wrapper with the host calling convention.
        let wsig = entry_sig(cc);
        let wid = self
            .module
            .declare_function(&format!("{}_host", name), Linkage::Local, &wsig)
            .map_err(|e| e.to_string())?;
        self.ctx.func.signature = wsig;
        {
            let mut b = FunctionBuilder::new(&mut self.ctx.func, &mut self.fctx);
            let blk = b.create_block();
            b.append_block_params_for_function_params(blk);
            b.switch_to_block(blk);
            let args = b.block_params(blk).to_vec();
            // The host's pinned register is ours for the call: it holds
            // the thread, and gets its value back before returning.
            let host_pinned = b.ins().get_pinned_reg(I64);
            b.ins().set_pinned_reg(args[0]);
            // Frame index (interpreter) to frame address (native bodies).
            let stack = b.ins().load(I64, mf(), args[0], T_STACK);
            let off = b.ins().ishl_imm_s(args[1], 3);
            let fpp = b.ins().iadd(stack, off);
            let fref = self.module.declare_func_in_func(id, b.func);
            let call = b.ins().call(fref, &[fpp, args[2], args[3]]);
            let rs = b.inst_results(call).to_vec();
            // Returned values where the host looks for them.
            let (put, out) = (b.create_block(), b.create_block());
            b.ins().brif(rs[0], out, &[], put, &[]);
            b.switch_to_block(put);
            b.ins().store(mf(), rs[2], args[0], T_NRET);
            b.ins().store(mf(), rs[3], fpp, 0);
            b.ins().jump(out, &[]);
            b.switch_to_block(out);
            b.ins().set_pinned_reg(host_pinned);
            b.ins().return_(&[rs[0]]);
            b.seal_all_blocks();
            b.finalize(fcfg);
        }
        self.module
            .define_function(wid, &mut self.ctx)
            .map_err(|e| format!("{:?}", e))?;
        self.module.clear_context(&mut self.ctx);
        self.module.finalize_definitions().map_err(|e| e.to_string())?;
        let body = self.module.get_finalized_function(id);
        // RVM_JIT_BIN=DIR: write each body's machine code to
        // DIR/f<id>-<address>.bin (for `objdump -b binary` and perf).
        if let Ok(dir) = std::env::var("RVM_JIT_BIN") {
            let bytes = unsafe { std::slice::from_raw_parts(body, body_len) };
            let _ = std::fs::write(format!("{}/f{}-{:x}.bin", dir, f.id, body as usize), bytes);
        }
        // RVM_PERF_MAP=1: append "addr size name" to /tmp/perf-<pid>.map
        // so `perf report` names JIT code.
        if std::env::var_os("RVM_PERF_MAP").is_some() {
            use std::io::Write;
            let fname = crate::printer::to_string(f.name, false);
            if let Ok(mut fh) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(format!("/tmp/perf-{}.map", std::process::id()))
            {
                let _ = writeln!(fh, "{:x} {:x} jit:{}#{}", body as usize, body_len, fname, f.id);
            }
        }
        Ok((self.module.get_finalized_function(wid), body))
    }
}

const T_POLL: i32 = offset_of!(Thread, poll) as i32;
/// The allocation buffer's cursor; its limit is the next word.
const T_ALLOC: i32 = (offset_of!(Thread, mutator) + offset_of!(crate::heap::Mutator, local)) as i32;
const T_STACK: i32 = offset_of!(Thread, cx.stack) as i32;
const T_FP: i32 = offset_of!(Thread, fp) as i32;
const T_FUNC: i32 = offset_of!(Thread, func) as i32;
const T_PC: i32 = offset_of!(Thread, pc) as i32;
const T_NRET: i32 = offset_of!(Thread, nret) as i32;
const T_RET: i32 = offset_of!(Thread, ret) as i32;
const T_TARG: i32 = offset_of!(Thread, targ) as i32;
const T_NARGS: i32 = offset_of!(Thread, nargs) as i32;
const T_TAIL_FUNC: i32 = offset_of!(Thread, tail_func) as i32;
const T_NATIVE_LIMIT: i32 = offset_of!(Thread, native_limit) as i32;
const T_LIMIT_PTR: i32 = offset_of!(Thread, cx.limit_ptr) as i32;
const OFF_NATIVE_BODY: i32 = offset_of!(code::Func, native_body) as i32;
const OFF_FRAME_LEN: i32 = offset_of!(code::Func, frame_len) as i32;

/// What a hinted call site calls (`Gen::hint_target`).
enum Callee {
    Func(u32),
    Prim(u16),
}

struct Gen<'a> {
    b: FunctionBuilder<'a>,
    f: &'static Func,
    cc: CallConv,
    /// This function (self calls are direct).
    me: FuncRef,
    /// Stands for the thread pointer in argument lists (`Gen::call`
    /// reads the pinned register in its place).
    t: CV,
    /// The frame's address; after a call to a native body, what the
    /// callee returned less the callee frame's offset (`body_sig`).
    fpv: Variable,
    nargs: Variable,
    /// After a call: the number of values returned and the first one
    /// (`body_sig`).
    nret: Variable,
    rv: Variable,
    blocks: Vec<Block>,
    /// The error exit, and the raise in this frame (`Gen::raise_here`):
    /// its parameter is the pc.
    err: Block,
    raise: Block,
    /// Raise a stack overflow in the callee frame at the address and of
    /// the function that are its parameters.
    overflow: Block,
    /// Raise "wrong number of values" (`h::E_VALUES` with the value that
    /// is its first parameter) at the pc that is its second.
    values_err: Block,
    /// Return the status that is its parameter (a callee's that is not
    /// `RETURN`), passing it to this function's caller.
    pass: Block,
    sigs: HashMap<(Vec<Type>, Option<Type>), SigRef>,
    vars: Vec<Variable>,
    regs: bool,
    /// The block being filled is cold (marked so, or made on a cold
    /// path, or run-once code: `cold_pcs`): helper calls from it go
    /// through a trampoline that keeps every register (`Gen::call`), so
    /// a cold path costs the rest of the function no saved register.
    cold: bool,
    cold_blocks: std::collections::HashSet<Block>,
    region_cold: bool,
    /// Lazy saves: the body slots whose frame copy may be behind their
    /// variable at the instruction being compiled (`Gen::flush`).
    dirty: Vec<u64>,
    /// `dirty` as the instruction being compiled found it. A cold call
    /// is on a path the instruction's own lazy store is not on (the
    /// store ends the fast path), so it saves this set: the variable of
    /// the destination still holds what was there before.
    dirty0: Vec<u64>,
    /// The slot the instruction being compiled may leave unsaved.
    lazy_def: Option<S>,
    /// The two register-preserving trampolines (`Jit::trampoline`).
    tramp: [usize; 2],
    /// `tail_sources`, and the pcs of the moves it makes unnecessary.
    tail_src: HashMap<usize, Vec<S>>,
    /// `read_sets`, for `after_call`.
    read: Vec<u64>,
    tail_moved: Vec<bool>,
    /// Body slots kept in Cranelift variables; the others are read and
    /// written in the frame.
    in_reg: Vec<bool>,
    /// What is known of each body slot at the instruction being
    /// compiled (`type_facts`), and of the operands of the operation.
    facts: Vec<u8>,
    kx: u8,
    ky: u8,
}

/// Instructions that may run with unsaved slots: their code reaches the
/// frame only through `Gen::call`, which flushes, and the raises after it. The
/// rest (calls, returns of lists, arity, prompts, winds) read or hand out
/// the frame directly and start from a saved frame.
/// Instructions that run at most a few times: what follows a miss of a
/// binding cache (`passes::toplevel`: the lookup and `cache-set!`) and
/// what follows a `class-of` that Rust could not answer. Both are the
/// fall-through side of "is the value just read a heap object?", up to
/// the pc where the other side goes on.
fn cold_pcs(f: &Func) -> Vec<bool> {
    let mut cold = vec![false; f.code.len()];
    for pc in 1..f.code.len().saturating_sub(1) {
        if let (I::Op1 { op: O1::VarRef | O1::ClassOf, d, .. }, I::Br1 { op: B1::HeapObject, neg: true, a, t }, I::Jmp(hit)) =
            (f.code[pc - 1], f.code[pc], f.code[pc + 1])
        {
            if d == a && t as usize == pc + 2 && hit as usize > pc + 2 {
                cold[pc + 2..hit as usize].fill(true);
            }
        }
    }
    cold
}

/// Tail calls whose arguments the instructions just before them move
/// into the outgoing area (`Mov(f + i, s)`, one per argument, nothing
/// jumping into the run): the tail call's pc, with the source slots in
/// argument order. Native code moves such arguments from their sources
/// straight to the frame base, and leaves in place what is already there.
fn tail_sources(f: &Func) -> HashMap<usize, Vec<S>> {
    let n = f.code.len();
    let mut target = vec![false; n + 1];
    let mut succs = Vec::new();
    for pc in 0..n {
        successors(f, pc, &mut succs);
        for &t in &succs {
            target[t] |= t != pc + 1;
        }
        if let I::Prompt { handler, .. } = f.code[pc] {
            target[handler as usize] = true;
        }
    }
    for &e in f.entries.iter() {
        target[e as usize] = true;
    }
    let mut out = HashMap::new();
    for pc in 0..n {
        let (I::TailCall { f: fs, nargs } | I::TailCallK { f: fs, nargs, .. }) = f.code[pc] else { continue };
        let k = nargs as usize + 1;
        if pc < k || (pc + 1 - k..=pc).any(|p| target[p]) {
            continue;
        }
        let mut srcs: Vec<Option<S>> = vec![None; k];
        for p in pc - k..pc {
            if let I::Mov(d, s) = f.code[p] {
                if d >= fs && ((d - fs) as usize) < k {
                    srcs[(d - fs) as usize] = Some(s);
                }
            }
        }
        if let Some(srcs) = srcs.into_iter().collect::<Option<Vec<S>>>() {
            out.insert(pc, srcs);
        }
    }
    out
}

fn lazy_ins(ins: I) -> bool {
    matches!(
        ins,
        I::Mov(..)
            | I::Const(..)
            | I::Raw(..)
            | I::Code(..)
            | I::Jmp(_)
            | I::Loop(_)
            | I::Enter
            | I::Br1 { .. }
            | I::BrFalse { .. }
            | I::Br2 { .. }
            | I::BrEq { .. }
            | I::BrLt { .. }
            | I::BrNumEq { .. }
            | I::BrConst { .. }
            | I::BrImm { .. }
            | I::BrCmpI { .. }
            | I::Switch { .. }
            | I::Add { .. }
            | I::Sub { .. }
            | I::AddImm { .. }
            | I::SubImm { .. }
            | I::Op1 { .. }
            | I::Op2 { .. }
            | I::OpI { .. }
            | I::Set2 { .. }
            | I::Set3 { .. }
            | I::SetI { .. }
            | I::MakeClosure { .. }
            | I::SetCode { .. }
            | I::MakePairEnv { .. }
            | I::Ret1(_)
    )
}

/// The slot a lazy instruction writes, if it is kept in a variable
/// (`in_reg`).
fn lazy_def(in_reg: &[bool], ins: I) -> Option<S> {
    let d = match ins {
        I::Mov(d, _) | I::Const(d, _) | I::Raw(d, _) | I::Code(d, _) => d,
        I::Add { d, .. } | I::Sub { d, .. } | I::AddImm { d, .. } | I::SubImm { d, .. } => d,
        I::Op1 { d, .. } | I::Op2 { d, .. } | I::OpI { d, .. } => d,
        I::MakeClosure { d, .. } | I::MakePairEnv { d } => d,
        _ => return None,
    };
    in_reg.get(d as usize).copied().unwrap_or(false).then_some(d)
}

// What is known of the value in a slot (`type_facts`).
const K_FIX: u8 = 1;
/// A pointer to an object with a header (not a pair).
const K_HEAP: u8 = 2;
/// A pair (always mutable: Guile has no read-only pairs).
const K_PAIR: u8 = 4;
const K_VEC: u8 = 16;
/// A vector that is not read-only.
const K_MVEC: u8 = 32;
const K_STRUCT: u8 = 64;
/// A variable (a constant one: types never change).
const K_VAR: u8 = 128;

/// For each pc and body slot (`nslots` bytes per pc), what every path to
/// that pc has established about the slot's value: a type test that
/// branched this way, an operation that would have raised otherwise, or
/// the operation that made the value. The JIT leaves out the checks
/// these facts cover (`(if (pair? x) (car x))` tests once).
///
/// A forward must-analysis: the meet is AND, and a pc that control
/// reaches other than along the bytecode's own edges (the function's
/// entry, prompt handlers, the next arity clause) starts with nothing
/// known. A fact is about a value, whose type and read-only bit
/// never change; a slot changes only through the instructions below, and
/// one whose writes are not listed forgets every slot.
/// What is known of a constant.
fn const_fact(v: Value) -> u8 {
    if v.is_fix() {
        K_FIX
    } else if o::is_variable(v) {
        K_HEAP | K_VAR
    } else {
        0
    }
}

fn type_facts(f: &Func) -> Vec<u8> {
    let n = f.code.len();
    let ns = f.nslots as usize;
    let mut st = vec![0xffu8; n * ns];
    let mut entry = vec![false; n];
    // A loop head the interpreter tiers up at is not such a pc: the
    // interpreter came to it along the same bytecode paths, where the
    // same tests and checks hold.
    entry[0] = true;
    for ins in f.code.iter() {
        match *ins {
            I::Prompt { handler, .. } => entry[handler as usize] = true,
            I::Arity { alt, .. } | I::ArityKw { alt, .. } if (alt as usize) < n => entry[alt as usize] = true,
            _ => {}
        }
    }
    for pc in (0..n).filter(|&pc| entry[pc]) {
        st[pc * ns..(pc + 1) * ns].fill(0);
    }
    let mut out = vec![0u8; ns];
    let mut succs: Vec<usize> = Vec::new();
    let mut changed = true;
    while changed {
        changed = false;
        for pc in 0..n {
            out.copy_from_slice(&st[pc * ns..(pc + 1) * ns]);
            let learn = |out: &mut [u8], s: S, k: u8| {
                if (s as usize) < ns {
                    out[s as usize] |= k;
                }
            };
            let set = |out: &mut [u8], s: S, k: u8| {
                if (s as usize) < ns {
                    out[s as usize] = k;
                }
            };
            // The edge a true test takes, and what it shows.
            let mut on_true: Option<(usize, S, u8)> = None;
            match f.code[pc] {
                I::Mov(d, a) => {
                    let k = if (a as usize) < ns { out[a as usize] } else { 0 };
                    set(&mut out, d, k);
                }
                I::Const(d, v) => set(&mut out, d, const_fact(v)),
                I::Raw(d, _) | I::Code(d, _) => set(&mut out, d, 0),
                I::Jmp(_) | I::Loop(_) | I::Enter | I::Switch { .. } => {}
                I::BrFalse { .. } | I::Br2 { .. } | I::BrEq { .. } | I::BrLt { .. } | I::BrNumEq { .. } => {}
                I::BrConst { .. } | I::BrImm { .. } | I::BrCmpI { .. } => {}
                I::Call { .. } | I::CallK { .. } | I::SetCode { .. } => {}
                I::Br1 { op, neg, a, t } => {
                    let k = match op {
                        // A header object or a pair: nothing a guard can use.
                        B1::HeapObject => 0,
                        B1::Pair => K_PAIR,
                        B1::Vector => K_HEAP | K_VEC,
                        B1::Struct => K_HEAP | K_STRUCT,
                        B1::Fixnum => K_FIX,
                        _ => 0,
                    };
                    on_true = Some((if neg { pc + 1 } else { t as usize }, a, k));
                }
                I::Add { d, .. } | I::Sub { d, .. } | I::AddImm { d, .. } | I::SubImm { d, .. } => set(&mut out, d, 0),
                I::Op1 { op, d, a } => {
                    let (ka, kd) = match op {
                        O1::Car | O1::Cdr => (K_PAIR, 0),
                        O1::VectorLength => (K_HEAP | K_VEC, K_FIX),
                        O1::StructVtable => (K_HEAP | K_STRUCT, 0),
                        O1::TagFixnum | O1::StringLength | O1::CharToInteger => (0, K_FIX),
                        O1::AllocVector => (0, K_HEAP | K_VEC | K_MVEC),
                        _ => (0, 0),
                    };
                    learn(&mut out, a, ka);
                    set(&mut out, d, kd);
                }
                I::Op2 { op, d, a, b } => {
                    let (ka, kb, kd) = match op {
                        O2::VectorRef => (K_HEAP | K_VEC, K_FIX, 0),
                        O2::Cons => (0, 0, K_PAIR),
                        O2::MakeVector => (0, 0, K_HEAP | K_VEC | K_MVEC),
                        _ => (0, 0, 0),
                    };
                    learn(&mut out, a, ka);
                    learn(&mut out, b, kb);
                    set(&mut out, d, kd);
                }
                I::OpI { op, d, a, .. } => {
                    let (ka, kd) = match op {
                        OI::VectorRefImm => (K_HEAP | K_VEC, 0),
                        OI::StructRefImm => (K_HEAP | K_STRUCT, 0),
                        OI::MakeVectorImm => (0, K_HEAP | K_VEC | K_MVEC),
                        OI::AllocStruct => (0, K_HEAP | K_STRUCT),
                        _ => (0, 0),
                    };
                    learn(&mut out, a, ka);
                    set(&mut out, d, kd);
                }
                I::Set2 { op, a, .. } => {
                    if matches!(op, O2Set::SetCar | O2Set::SetCdr) {
                        learn(&mut out, a, K_PAIR);
                    }
                }
                I::Set3 { op, a, b, .. } => match op {
                    O3Set::VectorSet => {
                        learn(&mut out, a, K_HEAP | K_VEC | K_MVEC);
                        learn(&mut out, b, K_FIX);
                    }
                    O3Set::StructSet => learn(&mut out, a, K_HEAP | K_STRUCT),
                    _ => {}
                },
                I::SetI { op, a, .. } => match op {
                    OISet::VectorSetImm => learn(&mut out, a, K_HEAP | K_VEC | K_MVEC),
                    OISet::StructSetImm => learn(&mut out, a, K_HEAP | K_STRUCT),
                    OISet::FreeSet | OISet::PairSet => {}
                },
                I::MakeClosure { d, .. } => set(&mut out, d, K_HEAP),
                I::MakePairEnv { d } => set(&mut out, d, K_PAIR),
                _ => out.fill(0),
            }
            successors(f, pc, &mut succs);
            for &t in &succs {
                if entry[t] {
                    continue;
                }
                for s in 0..ns {
                    let mut k = out[s];
                    if let Some((tt, a, ka)) = on_true {
                        if tt == t && a as usize == s {
                            k |= ka;
                        }
                    }
                    let old = st[t * ns + s];
                    if old & k != old {
                        st[t * ns + s] = old & k;
                        changed = true;
                    }
                }
            }
        }
    }
    // A pc no listed edge reaches keeps nothing.
    for pc in 0..n {
        let row = &mut st[pc * ns..(pc + 1) * ns];
        if ns > 0 && row.iter().all(|&k| k == 0xff) {
            row.fill(0);
        }
    }
    st
}

/// The body slots to keep in registers: every slot of a function without
/// loops; in a function with loops, the slots its loops read or write.
/// A slot that is only live through a loop would compete for a register
/// with the loop's own values over the whole loop, and the allocator
/// does not know which of them is hot.
fn reg_slots(f: &Func) -> Vec<bool> {
    let ns = f.nslots as usize;
    let mut in_loop = vec![false; f.code.len()];
    let mut any = false;
    for (pc, ins) in f.code.iter().enumerate() {
        if let I::Loop(t) = *ins {
            if (t as usize) <= pc {
                any = true;
                in_loop[t as usize..=pc].fill(true);
            }
        }
    }
    if !any {
        return vec![true; ns];
    }
    let mut reg = vec![false; ns];
    for (pc, ins) in f.code.iter().enumerate() {
        if !in_loop[pc] {
            continue;
        }
        let slots: [S; 3] = match *ins {
            I::Mov(d, a) => [d, a, S::MAX],
            I::Const(d, _) | I::Raw(d, _) | I::Code(d, _) => [d, S::MAX, S::MAX],
            I::Br1 { a, .. } | I::BrFalse { a, .. } | I::BrConst { a, .. } | I::BrImm { a, .. } | I::BrCmpI { a, .. } => {
                [a, S::MAX, S::MAX]
            }
            I::Br2 { a, b, .. } | I::BrEq { a, b, .. } | I::BrLt { a, b, .. } | I::BrNumEq { a, b, .. } => {
                [a, b, S::MAX]
            }
            I::Switch { a, .. } => [a, S::MAX, S::MAX],
            I::Add { d, a, b } | I::Sub { d, a, b } | I::Op2 { d, a, b, .. } => [d, a, b],
            I::AddImm { d, a, .. } | I::SubImm { d, a, .. } | I::Op1 { d, a, .. } | I::OpI { d, a, .. } => {
                [d, a, S::MAX]
            }
            I::Set2 { a, b, .. } | I::SetI { a, b, .. } => [a, b, S::MAX],
            I::Set3 { a, b, c, .. } => [a, b, c],
            _ => continue,
        };
        for s in slots {
            if (s as usize) < ns {
                reg[s as usize] = true;
            }
        }
    }
    reg
}

/// Where control can go after the instruction at `pc` (a pc past the end
/// is left out).
fn successors(f: &Func, pc: usize, out: &mut Vec<usize>) {
    out.clear();
    match f.code[pc] {
        I::Jmp(t) | I::Loop(t) => out.push(t as usize),
        I::Br1 { t, .. }
        | I::BrFalse { t, .. }
        | I::Br2 { t, .. }
        | I::BrEq { t, .. }
        | I::BrLt { t, .. }
        | I::BrNumEq { t, .. }
        | I::BrConst { t, .. }
        | I::BrImm { t, .. }
        | I::BrCmpI { t, .. } => out.extend([t as usize, pc + 1]),
        I::Switch { table, .. } => out.extend(f.tables[table as usize].iter().map(|&t| t as usize)),
        I::Ret1(_) | I::Ret { .. } | I::TailCall { .. } | I::TailCallK { .. } | I::Unreachable => {}
        _ => out.push(pc + 1),
    }
    out.retain(|&t| t < f.code.len());
}

/// For each pc, the slots that may be unsaved when it starts: a forward
/// union over the paths of lazy instructions (an instruction that is not
/// lazy saves everything first). `nslots.div_ceil(64)` words per pc.
fn dirty_sets(f: &Func, in_reg: &[bool]) -> Vec<u64> {
    let n = f.code.len();
    let words = (f.nslots as usize).div_ceil(64);
    let mut sets = vec![0u64; n * words];
    let mut out = vec![0u64; words];
    let mut succs: Vec<usize> = Vec::new();
    let mut changed = true;
    while changed {
        changed = false;
        for pc in 0..n {
            let ins = f.code[pc];
            if !lazy_ins(ins) {
                continue;
            }
            out.copy_from_slice(&sets[pc * words..(pc + 1) * words]);
            if let Some(d) = lazy_def(in_reg, ins) {
                out[d as usize / 64] |= 1 << (d % 64);
            }
            successors(f, pc, &mut succs);
            for &t in &succs {
                if t >= n {
                    continue;
                }
                for w in 0..words {
                    let old = sets[t * words + w];
                    let new = old | out[w];
                    if new != old {
                        sets[t * words + w] = new;
                        changed = true;
                    }
                }
            }
        }
    }
    sets
}

/// The body slots instruction `ins` reads from their variables, or
/// `None` for "any" (an instruction this does not know reads them all).
fn reads(f: &Func, tail_src: &HashMap<usize, Vec<S>>, pc: usize, out: &mut Vec<S>) -> bool {
    out.clear();
    match f.code[pc] {
        I::Const(..) | I::Raw(..) | I::Code(..) | I::Jmp(_) | I::Loop(_) | I::Enter | I::Unreachable => {}
        // The outgoing area and the values received are in memory.
        I::Call { .. } | I::CallK { .. } | I::Recv1 { .. } | I::Recv { .. } => {}
        I::TailCall { .. } | I::TailCallK { .. } => out.extend(tail_src.get(&pc).into_iter().flatten()),
        I::Mov(_, a)
        | I::Br1 { a, .. }
        | I::BrFalse { a, .. }
        | I::BrConst { a, .. }
        | I::BrImm { a, .. }
        | I::BrCmpI { a, .. }
        | I::Switch { a, .. }
        | I::AddImm { a, .. }
        | I::SubImm { a, .. }
        | I::Op1 { a, .. }
        | I::OpI { a, .. }
        | I::Ret1(a) => out.push(a),
        I::Br2 { a, b, .. }
        | I::BrEq { a, b, .. }
        | I::BrLt { a, b, .. }
        | I::BrNumEq { a, b, .. }
        | I::Add { a, b, .. }
        | I::Sub { a, b, .. }
        | I::Op2 { a, b, .. }
        | I::Set2 { a, b, .. }
        | I::SetI { a, b, .. } => out.extend([a, b]),
        I::Set3 { a, b, c, .. } => out.extend([a, b, c]),
        I::Ret { list } => out.extend(f.lists[list as usize].iter().copied()),
        _ => return false,
    }
    true
}

/// For each pc, the body slots that may be read from their variables at
/// or after it before the next call (a backward union; a call reloads
/// what it needs itself). After a call only these come back from the
/// frame: the others are reloaded by a later call before they are read.
/// A slot reloaded nowhere on some path keeps its value from before the
/// call (the collector does not move objects), so this is about how much
/// is reloaded, not what is correct. `nslots.div_ceil(64)` words per pc.
fn read_sets(f: &Func, tail_src: &HashMap<usize, Vec<S>>) -> Vec<u64> {
    let n = f.code.len();
    let words = (f.nslots as usize).div_ceil(64);
    let mut sets = vec![0u64; n * words];
    let mut used = vec![0u64; n * words];
    let mut all = vec![false; n];
    let mut rs = Vec::new();
    for pc in 0..n {
        if reads(f, tail_src, pc, &mut rs) {
            for &s in &rs {
                if (s as usize) < f.nslots as usize {
                    used[pc * words + s as usize / 64] |= 1 << (s % 64);
                }
            }
        } else {
            all[pc] = true;
        }
    }
    let mut succs = Vec::new();
    let mut acc = vec![0u64; words];
    let mut changed = true;
    while changed {
        changed = false;
        for pc in (0..n).rev() {
            if all[pc] {
                let set = &mut sets[pc * words..(pc + 1) * words];
                if set.iter().any(|&w| w != !0) {
                    set.fill(!0);
                    changed = true;
                }
                continue;
            }
            acc.copy_from_slice(&used[pc * words..(pc + 1) * words]);
            if !matches!(f.code[pc], I::Call { .. } | I::CallK { .. }) {
                successors(f, pc, &mut succs);
                for &t in &succs {
                    for w in 0..words {
                        acc[w] |= sets[t * words + w];
                    }
                }
            }
            for w in 0..words {
                let old = sets[pc * words + w];
                if acc[w] | old != old {
                    sets[pc * words + w] = acc[w] | old;
                    changed = true;
                }
            }
        }
    }
    sets
}

fn mf() -> MemFlags {
    MemFlags::trusted()
}

impl<'a> Gen<'a> {
    fn new(b: FunctionBuilder<'a>, f: &'static Func, cc: CallConv, me: FuncRef, tramp: [usize; 2]) -> Gen<'a> {
        let mut b = b;
        let fpv = b.declare_var(I64);
        let nargs = b.declare_var(I64);
        let nret = b.declare_var(I64);
        let rv = b.declare_var(I64);
        let vars = (0..f.nslots).map(|_| b.declare_var(I64)).collect();
        let dummy = CV::from_u32(0);
        Gen {
            b,
            f,
            cc,
            me,
            t: dummy,
            fpv,
            nargs,
            nret,
            rv,
            blocks: Vec::new(),
            err: Block::from_u32(0),
            raise: Block::from_u32(0),
            pass: Block::from_u32(0),
            overflow: Block::from_u32(0),
            values_err: Block::from_u32(0),
            sigs: HashMap::new(),
            vars,
            cold: false,
            regs: std::env::var("RVM_JIT_NOREGS").is_err(),
            dirty: Vec::new(),
            dirty0: Vec::new(),
            cold_blocks: Default::default(),
            region_cold: false,
            lazy_def: None,
            tramp,
            tail_src: HashMap::new(),
            read: Vec::new(),
            tail_moved: Vec::new(),
            in_reg: Vec::new(),
            facts: Vec::new(),
            kx: 0,
            ky: 0,
        }
    }

    /// What is known of slot `s` here.
    fn fact(&self, s: S) -> u8 {
        self.facts.get(s as usize).copied().unwrap_or(0)
    }
    /// Whether slot `s` lives in a Cranelift variable (`reg_slots`).
    fn is_var(&self, s: S) -> bool {
        self.in_reg.get(s as usize).copied().unwrap_or(false)
    }
    fn iconst(&mut self, ty: Type, v: i64) -> CV {
        self.b.ins().iconst(ty, v)
    }
    /// Read slot `s`: body slots live in Cranelift variables (registers),
    /// the outgoing call area in memory.
    fn ld(&mut self, s: S) -> CV {
        if self.is_var(s) {
            self.b.use_var(self.vars[s as usize])
        } else {
            self.mem_ld(s)
        }
    }
    /// Write slot `s`. A body slot's value goes to its variable; the
    /// frame gets it now (write-through), or, for the slot an
    /// instruction may leave unsaved, at the next `flush`.
    fn st(&mut self, s: S, v: CV) {
        if self.is_var(s) {
            self.b.def_var(self.vars[s as usize], v);
            if self.lazy_def == Some(s) {
                self.dirty[s as usize / 64] |= 1 << (s % 64);
                return;
            }
        }
        self.mem_st(s, v);
    }
    /// Lazy saves. Everything that looks at the frame (the collector,
    /// the interpreter, a handler, a helper) does so after a helper call
    /// or an exit from this code, or in an instruction that is not lazy
    /// (`lazy_ins`). `flush` runs before each of them and writes the
    /// slots that may be unsaved, so the frame they see is the one
    /// write-through would have left. A slot that is in the set but was
    /// saved on the path taken is written again with the same value.
    fn flush(&mut self) {
        self.flush_set(self.cold);
    }
    /// Save the dirty slots; `before`: those dirty before this
    /// instruction's own store (cold calls and raises).
    fn flush_set(&mut self, before: bool) {
        for w in 0..self.dirty.len() {
            let mut bits = if before { self.dirty0[w] } else { self.dirty[w] };
            while bits != 0 {
                let s = w * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let v = self.b.use_var(self.vars[s]);
                self.mem_st(s as S, v);
            }
        }
    }
    fn sw(&mut self, b: Block) {
        self.b.switch_to_block(b);
        self.cold = self.region_cold || self.cold_blocks.contains(&b);
    }
    fn mark_cold(&mut self, b: Block) {
        self.b.set_cold_block(b);
        self.cold_blocks.insert(b);
    }
    /// A new block; cold if made on a cold path.
    fn blk(&mut self) -> Block {
        let b = self.b.create_block();
        if self.cold {
            self.mark_cold(b);
        }
        b
    }
    /// The thread pointer.
    fn thread(&mut self) -> CV {
        self.b.ins().get_pinned_reg(I64)
    }
    /// The frame's address.
    fn fpp(&mut self) -> CV {
        self.b.use_var(self.fpv)
    }
    /// After `call` to a native body with its frame `fs` slots up:
    /// the status, and this frame's address from the callee's.
    fn called(&mut self, call: cranelift_codegen::ir::Inst, fs: S) -> CV {
        let rs = self.b.inst_results(call).to_vec();
        let v = self.b.ins().iadd_imm_s(rs[1], -8 * fs as i64);
        self.b.def_var(self.fpv, v);
        self.b.def_var(self.nret, rs[2]);
        self.b.def_var(self.rv, rs[3]);
        rs[0]
    }
    /// After a helper ran the callee in the frame `fs` slots up: the
    /// number of values and the first value come from where helpers
    /// leave them.
    fn returned(&mut self, fs: S) {
        let n = self.tload(I64, T_NRET);
        self.b.def_var(self.nret, n);
        let v = self.mem_ld(fs);
        self.b.def_var(self.rv, v);
    }
    /// Return status `r` with the values where a helper left them
    /// (`Thread::nret`, the frame).
    fn ret(&mut self, r: CV) {
        let n = self.tload(I64, T_NRET);
        let v = self.mem_ld(0);
        self.ret_with(r, n, v);
    }
    fn ret_with(&mut self, r: CV, n: CV, v: CV) {
        let fp = self.fpp();
        self.b.ins().return_(&[r, fp, n, v]);
    }
    fn mem_ld(&mut self, s: S) -> CV {
        let fp = self.fpp();
        self.b.ins().load(I64, mf(), fp, 8 * s as i32)
    }
    fn mem_st(&mut self, s: S, v: CV) {
        let fp = self.fpp();
        self.b.ins().store(mf(), v, fp, 8 * s as i32);
    }
    /// Write body slots back to the frame.
    /// Re-read body slots from the frame (after the GC or a helper).
    fn reload(&mut self, slots: &[usize]) {
        for &s in slots {
            self.reload_slot(s as S);
        }
    }
    fn reload_slot(&mut self, s: S) {
        if self.is_var(s) {
            let v = self.mem_ld(s);
            self.b.def_var(self.vars[s as usize], v);
        }
    }
    fn body_slots(&self, bits: Option<&[u64]>) -> Vec<usize> {
        let n = self.f.nslots as usize;
        match bits {
            Some(b) => code::StackMaps::slots(b).filter(|&s| s < n).collect(),
            None => (0..n).collect(),
        }
    }
    fn call_live(&self, pc: usize) -> Vec<usize> {
        self.body_slots(self.f.maps.at_call((pc + 1) as u32))
    }
    fn all_slots(&self) -> Vec<usize> {
        (0..self.f.nslots as usize).collect()
    }
    /// The frame's index in the VM stack, computed where needed (slow
    /// paths and helpers): native code keeps only the frame's address.
    fn fpi(&mut self) -> CV {
        let stack = self.tload(I64, T_STACK);
        let fp = self.fpp();
        let d = self.b.ins().isub(fp, stack);
        self.b.ins().ushr_imm(d, 3)
    }
    /// Address of the frame `fs` slots above this one.
    fn nfpp(&mut self, fs: S) -> CV {
        let fp = self.fpp();
        self.b.ins().iadd_imm_s(fp, 8 * fs as i64)
    }
    /// Raise in this frame at `pc`. Every raise follows the helper call
    /// that made the error, and that call saved the frame (`Gen::call`),
    /// so nothing is flushed here.
    fn raise_here(&mut self, pc: usize) {
        let pcv = self.iconst(I32, pc as i64);
        self.b.ins().jump(self.raise, &[pcv.into()]);
    }
    fn tload(&mut self, ty: Type, off: i32) -> CV {
        let t = self.thread();
        self.b.ins().load(ty, mf(), t, off)
    }
    fn tstore(&mut self, v: CV, off: i32) {
        let t = self.thread();
        self.b.ins().store(mf(), v, t, off);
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
        self.flush();
        // A trampoline passes the thread and four more integers.
        let ints = params.iter().chain(ret.iter()).all(|t| t.is_int());
        if self.cold && ints && args.len() - (args.first() == Some(&self.t)) as usize <= 4 {
            return self.tramp_call(addr, params, ret, args);
        }
        let callee = self.iconst(I64, addr as i64);
        let mut args = args.to_vec();
        for a in args.iter_mut() {
            if *a == self.t {
                *a = self.thread();
            }
        }
        let inst = self.b.ins().call_indirect(sr, callee, &args);
        self.b.inst_results(inst).first().copied()
    }

    /// `call` on a cold path.
    fn cold_call(&mut self, addr: usize, params: &[Type], ret: Option<Type>, args: &[CV]) -> Option<CV> {
        let was = std::mem::replace(&mut self.cold, true);
        let r = self.call(addr, params, ret, args);
        self.cold = was;
        r
    }

    /// A helper call that clobbers no register: through a trampoline
    /// that saves them all (`Jit::trampoline`). The paths of a loop that
    /// are never taken then cost the loop's values nothing: none of them
    /// has to leave its register. The result comes back in `Thread::ret`.
    fn tramp_call(&mut self, addr: usize, params: &[Type], ret: Option<Type>, args: &[CV]) -> Option<CV> {
        let with_t = args.first() == Some(&self.t);
        let rest = if with_t { &args[1..] } else { args };
        let rest_tys = if with_t { &params[1..] } else { params };
        // The arguments go through `Thread::targ`: an argument register
        // would be a fixed register at this call, and a loop's values
        // would be split around it (fib was 17% slower).
        let av = self.iconst(I64, addr as i64);
        let t = self.thread();
        self.b.ins().store(mf(), av, t, T_TARG);
        for (i, (&v, &ty)) in rest.iter().zip(rest_tys).enumerate() {
            let v = if ty == I64 { v } else { self.b.ins().uextend(I64, v) };
            self.b.ins().store(mf(), v, t, T_TARG + 8 * (1 + i as i32));
        }
        let key = (vec![I8], None);
        let sr = match self.sigs.get(&key) {
            Some(s) => *s,
            None => {
                let sr = self.b.import_signature(tramp_sig());
                self.sigs.insert(key, sr);
                sr
            }
        };
        let callee = self.iconst(I64, self.tramp[with_t as usize] as i64);
        self.b.ins().call_indirect(sr, callee, &[t]);
        ret.map(|ty| self.b.ins().load(ty, mf(), t, T_RET))
    }

    /// Continue in a new block if `c` is zero; else go to a new cold
    /// block that `exit` fills and ends. (The arguments of a shared
    /// block are made there, not on the path that goes on.)
    fn cold_exit(&mut self, c: CV, exit: impl FnOnce(&mut Self)) {
        let ok = self.blk();
        let bad = self.b.create_block();
        self.mark_cold(bad);
        self.b.ins().brif(c, bad, &[], ok, &[]);
        let was = self.cold;
        self.sw(bad);
        exit(self);
        self.sw(ok);
        self.cold = was;
    }

    /// Continue in a new block if `st` is zero; else raise at `pc`.
    fn check(&mut self, st: CV, pc: usize) {
        self.cold_exit(st, |g| g.raise_here(pc));
    }

    /// Continue in a new block unless `bad`: then raise "wrong number of
    /// values" (`n` returned, `want` expected) at `pc`.
    fn values_check(&mut self, bad: CV, n: CV, want: usize, pc: usize) {
        self.cold_exit(bad, |g| {
            let v = g.b.ins().bor_imm_s(n, (want as i64) << 32);
            let pcv = g.iconst(I32, pc as i64);
            g.b.ins().jump(g.values_err, &[v.into(), pcv.into()]);
        });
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

    /// Nonzero unless both are fixnums (tag `01`: taking one off clears
    /// the low two bits of a fixnum and of nothing else).
    fn not_both_fix(&mut self, x: CV, y: CV) -> CV {
        let a = self.b.ins().iadd_imm_s(x, -1);
        let c = self.b.ins().iadd_imm_s(y, -1);
        let u = self.b.ins().bor(a, c);
        self.b.ins().band_imm_s(u, 3)
    }

    /// Nonzero unless `x` is a fixnum.
    fn not_fix(&mut self, x: CV) -> CV {
        let a = self.b.ins().iadd_imm_s(x, -1);
        self.b.ins().band_imm_s(a, 3)
    }

    /// Both are immediate (self-tagged) flonums.
    fn both_flo(&mut self, x: CV, y: CV) -> CV {
        let a = self.b.ins().band(x, y);
        let a = self.b.ins().band_imm_s(a, 6);
        self.b.ins().icmp_imm_s(IntCC::Equal, a, 6)
    }
    fn flo_decode(&mut self, x: CV) -> CV {
        use crate::object::value::enc::{FLO_BIAS, FLO_ROT};
        let b = self.b.ins().iadd_imm_s(x, (FLO_BIAS as i64).wrapping_neg());
        let k = self.iconst(I64, FLO_ROT as i64);
        let b = self.b.ins().rotr(b, k);
        self.f64_of(b)
    }
    /// Encode `f` as an immediate flonum, or go to `slow` (out of range, NaN).
    fn flo_encode(&mut self, f: CV, slow: Block) -> CV {
        use crate::object::value::enc::{FLO_BIAS, FLO_ROT};
        // A NaN is encoded by the slow path, which makes it the one NaN
        // (`Value::imm_flonum`).
        let ord = self.b.ins().fcmp(FloatCC::Ordered, f, f);
        self.guard(ord, slow);
        let b = self.bits_of(f);
        let k = self.iconst(I64, FLO_ROT as i64);
        let r = self.b.ins().rotl(b, k);
        let r = self.b.ins().iadd_imm_s(r, FLO_BIAS as i64);
        let t = self.b.ins().band_imm_s(r, 6);
        let g = self.b.ins().icmp_imm_s(IntCC::Equal, t, 6);
        self.guard(g, slow);
        r
    }
    fn flo_op(&mut self, op: O2, x: CV, y: CV) -> CV {
        let (a, b) = (self.flo_decode(x), self.flo_decode(y));
        match op {
            O2::FAdd => self.b.ins().fadd(a, b),
            O2::FSub => self.b.ins().fsub(a, b),
            O2::FMul => self.b.ins().fmul(a, b),
            _ => self.b.ins().fdiv(a, b),
        }
    }

    fn poll(&mut self, pc: usize) {
        let p = self.tload(I32, T_POLL);
        let slow = self.blk();
        self.mark_cold(slow);
        let cont = self.blk();
        self.b.ins().brif(p, slow, &[], cont, &[]);
        self.sw(slow);
        let fu = self.iconst(I32, self.f.id as i64);
        let pcv = self.iconst(I32, pc as i64);
        let fi = self.fpi();
        let r = self.cold_call(h::poll as usize, &[I64, I64, I32, I32], Some(I32), &[self.t, fi, fu, pcv]).unwrap();
        // Asyncs to run: leave through the error exit; the interpreter
        // runs them and takes this poll again.
        let leave = self.blk();
        self.mark_cold(leave);
        let stay = self.blk();
        self.mark_cold(stay);
        self.b.ins().brif(r, leave, &[], stay, &[]);
        self.sw(leave);
        self.raise_here(pc);
        self.sw(stay);
        self.b.ins().jump(cont, &[]);
        self.sw(cont);
    }

    /// Fixnum fast path for `d = x OP y` (`yt` the tagged y), with the
    /// generic helper on overflow or non-fixnum input.
    fn arith(&mut self, pc: usize, d: S, x: CV, y: CV, imm: Option<i64>, notfix_c: CV, sub: bool) {
        let fast = self.blk();
        let slow = self.blk();
        self.mark_cold(slow);
        let done = self.blocks[pc + 1];
        let notfix = self.blk();
        self.b.ins().brif(notfix_c, notfix, &[], fast, &[]);
        // Two immediate flonums: inline double arithmetic.
        self.sw(notfix);
        let g = self.both_flo(x, y);
        let flo = self.blk();
        self.b.ins().brif(g, flo, &[], slow, &[]);
        self.sw(flo);
        let f = self.flo_op(if sub { O2::FSub } else { O2::FAdd }, x, y);
        let r = self.flo_encode(f, slow);
        self.st(d, r);
        self.b.ins().jump(done, &[]);
        self.sw(fast);
        let y1 = match imm {
            Some(i) => self.iconst(I64, i << 2),
            None => self.b.ins().iadd_imm_s(y, -1),
        };
        let (r, of) = if sub {
            self.b.ins().ssub_overflow(x, y1)
        } else {
            self.b.ins().sadd_overflow(x, y1)
        };
        let store = self.blk();
        self.b.ins().brif(of, slow, &[], store, &[]);
        self.sw(store);
        self.st(d, r);
        self.b.ins().jump(done, &[]);
        self.sw(slow);
        let st = self.slow(pc);
        self.check(st, pc);
        self.reload_slot(d);
        self.b.ins().jump(done, &[]);
    }

    /// The two ends of a call: `ok` continues after status RETURN, `bad`
    /// (cold) takes any other status as its parameter.
    fn call_ends(&mut self) -> (Block, Block) {
        let ok = self.blk();
        let bad = self.blk();
        self.mark_cold(bad);
        self.b.append_block_param(bad, I32);
        (ok, bad)
    }

    /// A callee returned status `r`: one branch on the hot path.
    fn status(&mut self, r: CV, (ok, bad): (Block, Block)) {
        self.b.ins().brif(r, bad, &[r.into()], ok, &[]);
    }

    /// Close a call to the frame `fs` slots up, made at `pc`. RETURN:
    /// pick up `t.nret` and go on at `pc + 1`. TAILCALL (the callee was
    /// replaced by a call it could not jump to): dispatch it here, so
    /// tail calls keep the native stack constant. Anything else is
    /// passed on to our caller.
    fn after_call(&mut self, fs: S, pc: usize, (ok, bad): (Block, Block)) {
        self.sw(bad);
        let r = self.b.block_params(bad)[0];
        let site = self.iconst(I64, &self.f.code[pc] as *const I as i64);
        let fp = self.fpp();
        let r2 = self
            .cold_call(h::call_slow as usize, &[I64, I64, I64, I32], Some(I32), &[self.t, fp, site, r])
            .unwrap();
        self.returned(fs);
        self.b.ins().brif(r2, self.pass, &[r2.into()], ok, &[]);
        self.sw(ok);
        // The live slots read before the next call come back from the
        // frame (`read_sets`): no value has to survive the call in a
        // register.
        let words = (self.f.nslots as usize).div_ceil(64);
        let next = pc + 1;
        let mut live = self.call_live(pc);
        if next < self.f.code.len() {
            let r = &self.read[next * words..(next + 1) * words];
            live.retain(|&s| r[s / 64] & (1 << (s % 64)) != 0);
        }
        self.reload(&live);
        self.b.ins().jump(self.blocks[pc + 1], &[]);
    }

    /// A cold block that hands the call to `call_slow` (`bad`, the
    /// call's slow end) as not made.
    fn not_called(&mut self, bad: Block) -> Block {
        let miss = self.b.create_block();
        self.mark_cold(miss);
        let cur = self.b.current_block().unwrap();
        let was = self.cold;
        self.sw(miss);
        let v = self.iconst(I32, h::NOT_CALLED as i64);
        self.b.ins().jump(bad, &[v.into()]);
        self.b.switch_to_block(cur);
        self.cold = was;
        miss
    }

    /// The procedure a hinted call site calls (a primitive constant, or
    /// what its top-level binding holds now), if it is immortal (never
    /// moves or dies, so its address can be compiled in) and `nargs`
    /// arguments can be passed to it without the dispatcher: a closure,
    /// or a primitive that takes that many.
    fn hint_target(&self, pc: usize, nargs: u16) -> Option<(Value, Callee)> {
        if std::env::var_os("RVM_NO_HINTS").is_some() { return None; }
        let hs = &self.f.call_hints;
        let i = hs.binary_search_by_key(&(pc as u32), |&(p, _)| p).ok()?;
        let hint = hs[i].1;
        let c = if o::is(hint, o::T_PRIM) {
            hint
        } else {
            let var = o::get(hint, 0);
            if !o::is_variable(var) {
                return None;
            }
            o::get(var, 0)
        };
        if !c.is_heap() || o::header(c) & o::F_RO == 0 {
            return None;
        }
        if o::is_closure(c) {
            let id = o::closure_code(c);
            code::try_get(id)?;
            return Some((c, Callee::Func(id)));
        }
        if o::is(c, o::T_PRIM) {
            let id = o::prim_id(c);
            let pd = &crate::runtime::registry().prims[id as usize];
            let n = nargs as usize;
            if pd.flags & crate::runtime::CONTROL == 0 && n >= pd.min && n <= pd.max {
                return Some((c, Callee::Prim(id)));
            }
        }
        None
    }

    /// The value of primitive `id` applied to the `nargs` arguments above
    /// the frame at address `base`, when the arguments are the common
    /// kind (characters for a comparison, a port with a buffered
    /// character for a read), else 0 (no value is 0): the caller then
    /// makes the call. None: this primitive has no short form.
    fn fast_prim(&mut self, id: u16, base: CV, nargs: u16) -> Option<CV> {
        let name = crate::runtime::registry().prims[id as usize].name;
        let arg = |g: &mut Self, i: i32| g.b.ins().load(I64, mf(), base, 8 * (i + 1));
        let cc = match (name, nargs) {
            ("char=?", 2) => IntCC::Equal,
            ("char<?", 2) => IntCC::UnsignedLessThan,
            ("char>?", 2) => IntCC::UnsignedGreaterThan,
            ("char<=?", 2) => IntCC::UnsignedLessThanOrEqual,
            ("char>=?", 2) => IntCC::UnsignedGreaterThanOrEqual,
            ("read-char", 1) | ("peek-char", 1) | ("char-whitespace?", 1) | ("char-alphabetic?", 1) | ("char-numeric?", 1) => {
                let x = arg(self, 0);
                let f = match name {
                    "read-char" => h::read_char_fast as usize,
                    "peek-char" => h::peek_char_fast as usize,
                    "char-whitespace?" => h::char_whitespace_fast as usize,
                    "char-alphabetic?" => h::char_alphabetic_fast as usize,
                    _ => h::char_numeric_fast as usize,
                };
                return self.call(f, &[I64], Some(I64), &[x]);
            }
            ("write-char", 2) => {
                let (x, y) = (arg(self, 0), arg(self, 1));
                return self.call(h::write_char_fast as usize, &[I64, I64], Some(I64), &[x, y]);
            }
            ("even?", 1) | ("odd?", 1) => {
                // A fixnum (tag 01): its lowest bit is bit 2 of the word.
                let x = arg(self, 0);
                let low = self.b.ins().band_imm_s(x, 3);
                let fix = self.b.ins().icmp_imm_s(IntCC::Equal, low, 1);
                let bit = self.b.ins().band_imm_s(x, 4);
                let cc = if name == "even?" { IntCC::Equal } else { IntCC::NotEqual };
                let c = self.b.ins().icmp_imm_s(cc, bit, 0);
                let (tv, fv, zero) = (self.iconst(I64, crate::object::TRUE.0 as i64), self.iconst(I64, FALSE.0 as i64), self.iconst(I64, 0));
                let v = self.b.ins().select(c, tv, fv);
                return Some(self.b.ins().select(fix, v, zero));
            }
            ("number?" | "complex?" | "real?" | "rational?" | "integer?" | "exact-integer?" | "exact?", 1) => {
                // True of a fixnum (tag 01); the primitive answers the rest.
                let x = arg(self, 0);
                let low = self.b.ins().band_imm_s(x, 3);
                let fix = self.b.ins().icmp_imm_s(IntCC::Equal, low, 1);
                let (tv, zero) = (self.iconst(I64, crate::object::TRUE.0 as i64), self.iconst(I64, 0));
                return Some(self.b.ins().select(fix, tv, zero));
            }
            ("eq?", 2) | ("eqv?", 2) | ("equal?", 2) => {
                // The same word, or two different words one of which is
                // immediate (one representation per number, character,
                // constant): decided here; two heap objects go to the
                // primitive.
                let (a, b) = (arg(self, 0), arg(self, 1));
                let heap = |g: &mut Self, x: CV| {
                    let low = g.b.ins().band_imm_s(x, 7);
                    let obj = g.b.ins().icmp_imm_s(IntCC::Equal, low, 0);
                    let pair = g.b.ins().icmp_imm_s(IntCC::Equal, low, crate::object::PAIR_TAG as i64);
                    g.b.ins().bor(obj, pair)
                };
                let (ha, hb) = (heap(self, a), heap(self, b));
                let both = self.b.ins().band(ha, hb);
                let same = self.b.ins().icmp(IntCC::Equal, a, b);
                let (tv, fv, zero) = (self.iconst(I64, crate::object::TRUE.0 as i64), self.iconst(I64, FALSE.0 as i64), self.iconst(I64, 0));
                let differ = self.b.ins().select(both, zero, fv);
                return Some(self.b.ins().select(same, tv, differ));
            }
            ("eof-object?", 1) => {
                let x = arg(self, 0);
                let c = self.b.ins().icmp_imm_s(IntCC::Equal, x, crate::object::EOF.0 as i64);
                let (tv, fv) = (self.iconst(I64, crate::object::TRUE.0 as i64), self.iconst(I64, FALSE.0 as i64));
                return Some(self.b.ins().select(c, tv, fv));
            }
            _ => return None,
        };
        // Two characters: their words order as their code points do.
        let (a, b) = (arg(self, 0), arg(self, 1));
        let tag = Value::chr('\0').0 as i64;
        let (ta, tb) = (self.b.ins().bxor_imm_s(a, tag), self.b.ins().bxor_imm_s(b, tag));
        let both = self.b.ins().bor(ta, tb);
        let low = self.b.ins().band_imm_s(both, 7);
        let chars = self.b.ins().icmp_imm_s(IntCC::Equal, low, 0);
        let c = self.b.ins().icmp(cc, a, b);
        let (tv, fv, zero) = (self.iconst(I64, crate::object::TRUE.0 as i64), self.iconst(I64, FALSE.0 as i64), self.iconst(I64, 0));
        let v = self.b.ins().select(c, tv, fv);
        Some(self.b.ins().select(chars, v, zero))
    }

    /// Call primitive `id` with the frame at address `base` (`h::prim`).
    fn prim_call(&mut self, base: CV, nargs: u16, id: u16, tail: bool) -> CV {
        let na = self.iconst(I64, nargs as i64);
        let iv = self.iconst(I32, id as i64);
        let tl = self.iconst(I32, tail as i64);
        self.call(h::prim as usize, &[I64, I64, I64, I32, I32], Some(I32), &[self.t, base, na, iv, tl]).unwrap()
    }

    /// Call function `target` with the frame `fs` slots up (arguments
    /// already in place); its status goes to `ends`.
    fn known_call(&mut self, fs: S, nargs: u16, target: u32, ends: (Block, Block)) {
        // The whole function: its `native_body` is the one that gets
        // compiled (a header's would stay null).
        let tf = code::full(target);
        let nfpp = self.nfpp(fs);
        // Stack overflow check for the callee frame.
        let top = self.b.ins().iadd_imm_s(nfpp, 8 * tf.frame_len as i64);
        let lim = self.tload(I64, T_LIMIT_PTR);
        let over = self.b.ins().icmp(IntCC::UnsignedGreaterThan, top, lim);
        self.cold_exit(over, |g| {
            let tv = g.iconst(I32, target as i64);
            g.b.ins().jump(g.overflow, &[nfpp.into(), tv.into()]);
        });

        let na = self.iconst(I64, nargs as i64);
        let zero = self.iconst(I32, 0);
        let args = [nfpp, na, zero];
        // Native code is never replaced or freed: a callee compiled
        // before this function is called at its address.
        let body = tf.native_body.load(std::sync::atomic::Ordering::Acquire);
        if target == self.f.id {
            let call = self.b.ins().call(self.me, &args);
            let r = self.called(call, fs);
            return self.status(r, ends);
        }
        let sr = self.b.import_signature(body_sig());
        if !body.is_null() {
            let p = self.iconst(I64, body as i64);
            let call = self.b.ins().call_indirect(sr, p, &args);
            let r = self.called(call, fs);
            return self.status(r, ends);
        }
        let addr = self.iconst(I64, &tf.native_body as *const _ as i64);
        let p = self.b.ins().load(I64, MemFlags::trusted(), addr, 0);
        let nat = self.blk();
        let interp = self.blk();
        self.b.ins().brif(p, nat, &[], interp, &[]);
        self.sw(nat);
        let call = self.b.ins().call_indirect(sr, p, &args);
        let r = self.called(call, fs);
        self.status(r, ends);
        // Interpreted callee.
        self.sw(interp);
        let miss = self.not_called(ends.1);
        self.b.ins().jump(miss, &[]);
    }

    /// Tail call to function `target` (arguments already moved to the
    /// frame base): jump to its native code if it is compiled and its
    /// frame fits, else return `TAILCALL` for the trampoline.
    fn known_tail(&mut self, target: u32, nargs: u16) {
        let tf = code::full(target);
        let addr = self.iconst(I64, &tf.native_body as *const _ as i64);
        let p = self.b.ins().load(I64, MemFlags::trusted(), addr, 0);
        let fp = self.fpp();
        let top = self.b.ins().iadd_imm_s(fp, 8 * tf.frame_len as i64);
        let lim = self.tload(I64, T_LIMIT_PTR);
        let fits = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, top, lim);
        let nz = self.b.ins().icmp_imm_s(IntCC::NotEqual, p, 0);
        let go = self.b.ins().band(fits, nz);
        let jb = self.blk();
        let slow = self.blk();
        self.mark_cold(slow);
        self.b.ins().brif(go, jb, &[], slow, &[]);
        self.sw(jb);
        let sr = self.b.import_signature(body_sig());
        let na = self.iconst(I64, nargs as i64);
        let zero = self.iconst(I32, 0);
        let fp = self.fpp();
        self.b.ins().return_call_indirect(sr, p, &[fp, na, zero]);
        self.sw(slow);
        self.tail_out(target, nargs);
    }

    /// Return the tail call to `target` (u32::MAX: the procedure in slot
    /// 0) with `nargs` arguments for the caller to make (`TAILCALL`).
    fn tail_out(&mut self, target: u32, nargs: u16) {
        let na = self.iconst(I64, nargs as i64);
        self.tstore(na, T_NARGS);
        let tk = self.iconst(I32, target as i64);
        self.tstore(tk, T_TAIL_FUNC);
        let fu = self.iconst(I32, self.f.id as i64);
        self.tstore(fu, T_FUNC);
        let r = self.iconst(I32, TAILCALL as i64);
        self.ret(r);
    }

    fn header(&mut self, f: S, pc: usize) {
        let d = self.iconst(I64, f as i64);
        self.mem_st(f - 2, d);
        let r = self.iconst(I64, ra(self.f.id, (pc + 1) as u32) as i64);
        self.mem_st(f - 1, r);
    }


    /// Allocate `words` words: bump the thread's allocation buffer; the
    /// refill is a helper call (`heap::alloc_words` is the same code).
    fn alloc(&mut self, words: usize) -> CV {
        let wv = self.iconst(I64, words as i64);
        // The alloc-stats build counts every allocation in the helper;
        // large objects are the collector's to place.
        if cfg!(feature = "alloc-stats") || 8 * words > crate::heap::MAX_FAST_BYTES {
            return self.call(h::alloc as usize, &[I64], Some(I64), &[wv]).unwrap();
        }
        let cur = self.tload(I64, T_ALLOC);
        let new = self.b.ins().iadd_imm_s(cur, 8 * words as i64);
        let lim = self.tload(I64, T_ALLOC + 8);
        let fits = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, new, lim);
        let fast = self.blk();
        let slow = self.blk();
        self.mark_cold(slow);
        let done = self.blk();
        self.b.append_block_param(done, I64);
        self.b.ins().brif(fits, fast, &[], slow, &[]);
        self.sw(fast);
        self.tstore(new, T_ALLOC);
        self.b.ins().jump(done, &[cur.into()]);
        self.sw(slow);
        let p = self.cold_call(h::alloc as usize, &[I64], Some(I64), &[wv]).unwrap();
        self.b.ins().jump(done, &[p.into()]);
        self.sw(done);
        self.b.block_params(done)[0]
    }

    /// A new object of type `ty` whose payload is `fields` (as the
    /// constructors in `object` build it).
    fn new_obj(&mut self, ty: u16, flags: u64, fields: &[CV]) -> CV {
        let p = self.alloc(1 + fields.len());
        let hd = self.iconst(I64, o::make_header(ty, flags, fields.len() as u32) as i64);
        self.b.ins().store(mf(), hd, p, 0);
        for (i, &f) in fields.iter().enumerate() {
            self.b.ins().store(mf(), f, p, 8 * (1 + i as i32));
        }
        p
    }

    /// A new pair (`object::cons`): two words and no header.
    fn new_pair(&mut self, car: CV, cdr: CV) -> CV {
        let p = self.alloc(2);
        self.b.ins().store(mf(), car, p, 0);
        self.b.ins().store(mf(), cdr, p, 8);
        self.b.ins().bor_imm_s(p, o::PAIR_TAG as i64)
    }

    // ---- inline fast paths (optimization pass 1) ----

    /// Continue in a new block when `c` holds, else go to `slow`.
    fn guard(&mut self, c: CV, slow: Block) {
        let ok = self.blk();
        self.b.ins().brif(c, ok, &[], slow, &[]);
        self.sw(ok);
    }

    /// Continue in a new block when `c` is zero, else go to `slow`.
    fn guard_zero(&mut self, c: CV, slow: Block) {
        let ok = self.blk();
        self.b.ins().brif(c, slow, &[], ok, &[]);
        self.sw(ok);
    }

    /// Guard that `x` is a heap pointer: two test-and-branch pairs.
    fn heap_guard(&mut self, x: CV, slow: Block) {
        let lo = self.b.ins().band_imm_s(x, 7);
        self.guard_zero(lo, slow);
        self.guard(x, slow);
    }

    /// `x` is a pair: its pointer tag (a pair has no header).
    fn is_pair(&mut self, x: CV) -> CV {
        let t = self.b.ins().band_imm_s(x, 7);
        self.b.ins().icmp_imm_s(IntCC::Equal, t, o::PAIR_TAG as i64)
    }

    /// `x` (a heap pointer) has type `ty` (and is mutable if `mutable`):
    /// one compare against the header in memory.
    fn has_type(&mut self, x: CV, ty: u16, mutable: bool) -> CV {
        debug_assert!(ty != o::T_PAIR, "pairs have no header: is_pair");
        if mutable {
            // Type and the read-only flag: header bits 0 to 16.
            let hd = self.b.ins().load(I32, mf(), x, 0);
            let tyb = self.b.ins().band_imm_s(hd, (o::TYPE_MASK | o::F_RO) as i64);
            self.b.ins().icmp_imm_s(IntCC::Equal, tyb, ty as i64)
        } else {
            let hd = self.b.ins().load(I16, mf(), x, 0);
            self.b.ins().icmp_imm_s(IntCC::Equal, hd, ty as i64)
        }
    }

    /// `type_guard` unless the facts `k` already say so (`has`: the
    /// fact that covers the whole test).
    fn type_guard_k(&mut self, k: u8, has: u8, x: CV, ty: u16, mutable: bool, slow: Block) {
        if k & has != 0 {
            return;
        }
        if ty == o::T_PAIR {
            let c = self.is_pair(x);
            return self.guard(c, slow);
        }
        if k & K_HEAP == 0 {
            self.heap_guard(x, slow);
        }
        let c = self.has_type(x, ty, mutable);
        self.guard(c, slow);
    }

    /// Guard that `x` is a heap object of type `ty` (and mutable if
    /// `mutable`).
    fn type_guard(&mut self, x: CV, ty: u16, mutable: bool, slow: Block) {
        if ty == o::T_PAIR {
            let c = self.is_pair(x);
            return self.guard(c, slow);
        }
        self.heap_guard(x, slow);
        let c = self.has_type(x, ty, mutable);
        self.guard(c, slow);
    }

    /// `type_guard`, returning the object's length (payload words).
    fn type_guard_len(&mut self, x: CV, ty: u16, mutable: bool, slow: Block) -> CV {
        self.type_guard(x, ty, mutable, slow);
        self.b.ins().uload32(mf(), x, 4)
    }

    fn fix_guard(&mut self, x: CV, slow: Block) {
        let c = self.not_fix(x);
        self.guard_zero(c, slow);
    }

    /// Guard `0 <= idx < len` for a fixnum `y`; returns the untagged
    /// index.
    fn index_guard(&mut self, len: CV, y: CV, slow: Block) -> CV {
        self.index_guard_k(0, len, y, slow)
    }
    fn index_guard_k(&mut self, ky: u8, len: CV, y: CV, slow: Block) -> CV {
        if ky & K_FIX == 0 {
            self.fix_guard(y, slow);
        }
        self.index_only(len, y, slow)
    }
    fn index_only(&mut self, len: CV, y: CV, slow: Block) -> CV {
        let i = self.b.ins().sshr_imm_s(y, 2);
        let c = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
        self.guard(c, slow);
        i
    }

    /// Address of payload word `i` (a value) of object `x`.
    fn payload_addr(&mut self, x: CV, i: CV) -> CV {
        let off = self.b.ins().ishl_imm_s(i, 3);
        let a = self.b.ins().iadd(x, off);
        self.b.ins().iadd_imm_s(a, 8)
    }

    fn f64_of(&mut self, x: CV) -> CV {
        self.b.ins().bitcast(F64, MemFlags::new(), x)
    }
    fn bits_of(&mut self, x: CV) -> CV {
        self.b.ins().bitcast(I64, MemFlags::new(), x)
    }

    /// Store `v` at `addr` (payload word of `obj`) through the write barrier.
    fn barrier_store(&mut self, obj: CV, idx: CV, addr: CV, v: CV) {
        let flag_addr = self.iconst(I64, crate::heap::barrier_flag() as i64);
        let flag = self.b.ins().load(I8, mf(), flag_addr, 0);
        let slow = self.blk();
        self.mark_cold(slow);
        let done = self.blk();
        self.b.ins().brif(flag, slow, &[], done, &[]);
        self.sw(slow);
        self.cold_call(h::barrier as usize, &[I64, I64, I64], None, &[obj, idx, v]);
        self.b.ins().jump(done, &[]);
        self.sw(done);
        self.b.ins().store(mf(), v, addr, 0);
    }

    /// If `x` is a closure whose code is compiled and whose frame fits
    /// above the frame address `nfp`, continue in a new block with its native body (returned);
    /// otherwise jump to `slow` (marked cold).
    fn native_closure(&mut self, x: CV, nfp: CV, slow: Block) -> CV {
        self.mark_cold(slow);
        self.type_guard(x, o::T_CLOSURE, false, slow);
        let id = self.b.ins().uload32(mf(), x, 8);
        let id = self.b.ins().ishl_imm_s(id, 3);
        let base = self.iconst(I64, code::slots() as i64);
        let a = self.b.ins().iadd(base, id);
        let func = self.b.ins().load(I64, MemFlags::trusted(), a, 0);
        let nb = self.b.ins().load(I64, MemFlags::trusted(), func, OFF_NATIVE_BODY);
        let fl = self.b.ins().uload32(MemFlags::trusted(), func, OFF_FRAME_LEN);
        let fl = self.b.ins().ishl_imm_s(fl, 3);
        let top = self.b.ins().iadd(nfp, fl);
        let lim = self.tload(I64, T_LIMIT_PTR);
        let fits = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, top, lim);
        let has = self.b.ins().icmp_imm_s(IntCC::NotEqual, nb, 0);
        let go = self.b.ins().band(fits, has);
        self.guard(go, slow);
        nb
    }

    /// `native_closure` for a callee `x` in slot 0 of the frame at `nfp`,
    /// after replacing an applicable struct by its procedure (as
    /// `h::dispatch` does).
    fn native_callee(&mut self, x: CV, nfp: CV, slow: Block) -> CV {
        let (tryb, hot, miss) = (self.blk(), self.blk(), self.blk());
        self.b.append_block_param(tryb, I64);
        self.b.append_block_param(hot, I64);
        self.b.ins().jump(tryb, &[x.into()]);
        self.sw(tryb);
        let xp = self.b.block_params(tryb)[0];
        let nb = self.native_closure(xp, nfp, miss);
        self.b.ins().jump(hot, &[nb.into()]);
        self.sw(miss);
        self.heap_guard(xp, slow);
        let hd = self.b.ins().load(I32, mf(), xp, 0);
        let m = self.b.ins().band_imm_s(hd, (o::TYPE_MASK | o::F_APPLICABLE) as i64);
        let ok = self.b.ins().icmp_imm_s(IntCC::Equal, m, (o::T_STRUCT as u64 | o::F_APPLICABLE) as i64);
        self.guard(ok, slow);
        let proc_ = self.load_field(xp, 16);
        self.b.ins().store(mf(), proc_, nfp, 0);
        self.b.ins().jump(tryb, &[proc_.into()]);
        self.sw(hot);
        self.b.block_params(hot)[0]
    }

    /// G1, `object::closure_init_free`: clear the closure `x`'s deep bit
    /// unless the capture `y` keeps it deep.
    fn capture_deep(&mut self, x: CV, y: CV) {
        let clear = self.blk();
        let done = self.blk();
        // A pair is never deep.
        let pair = self.is_pair(y);
        let hd = self.blk();
        self.b.ins().brif(pair, clear, &[], hd, &[]);
        self.sw(hd);
        self.heap_guard(y, done);
        let hy = self.b.ins().load(I64, mf(), y, 0);
        let d = self.b.ins().band_imm_s(hy, o::F_DEEP as i64);
        let deep = self.b.ins().icmp_imm_s(IntCC::NotEqual, d, 0);
        let ty = self.b.ins().band_imm_s(hy, o::TYPE_MASK as i64);
        let notclo = self.b.ins().icmp_imm_s(IntCC::NotEqual, ty, o::T_CLOSURE as i64);
        let len = self.b.ins().ushr_imm_s(hy, 32);
        let nofree = self.b.ins().icmp_imm_s(IntCC::Equal, len, 1);
        let either = self.b.ins().bor(notclo, nofree);
        let ok = self.b.ins().band(deep, either);
        self.b.ins().brif(ok, done, &[], clear, &[]);
        self.sw(clear);
        let hx = self.b.ins().load(I64, mf(), x, 0);
        let hx2 = self.b.ins().band_imm_s(hx, !o::F_DEEP as i64);
        self.b.ins().store(mf(), hx2, x, 0);
        self.b.ins().jump(done, &[]);
        self.sw(done);
    }

    /// G3: every load of a Scheme value from a heap object goes through
    /// here (and `object::get` on the Rust side).
    #[inline]
    fn load_field(&mut self, base: CV, off: i32) -> CV {
        self.b.ins().load(I64, mf(), base, off)
    }

    /// Fast path of `d = op1(a)`; jumps to `slow` when it does not apply.
    /// Returns false when there is no fast path.
    fn fast_op1(&mut self, op: O1, x: CV, slow: Block) -> Option<CV> {
        Some(match op {
            O1::Car | O1::Cdr => {
                self.type_guard_k(self.kx, K_PAIR, x, o::T_PAIR, false, slow);
                let off = if op == O1::Car { 0 } else { 8 } - o::PAIR_TAG as i32;
                self.load_field(x, off)
            }
            O1::VarRef | O1::VarRefChecked => {
                self.type_guard_k(self.kx, K_VAR, x, o::T_VARIABLE, false, slow);
                let v = self.load_field(x, 8);
                if op == O1::VarRefChecked {
                    let c = self.b.ins().icmp_imm_s(IntCC::NotEqual, v, crate::object::UNDEFINED.0 as i64);
                    self.guard(c, slow);
                }
                v
            }
            O1::VectorLength => {
                self.type_guard_k(self.kx, K_VEC, x, o::T_VECTOR, false, slow);
                let len = self.b.ins().uload32(mf(), x, 4);
                let t = self.b.ins().ishl_imm_s(len, 2);
                self.b.ins().bor_imm_s(t, 1)
            }
            O1::ScmToF64 => {
                // Fixnum, or immediate flonum; boxed flonums go slow.
                let notfix = self.not_fix(x);
                let fixb = self.blk();
                let other = self.blk();
                let done = self.blk();
                self.b.append_block_param(done, I64);
                self.b.ins().brif(notfix, other, &[], fixb, &[]);
                self.sw(fixb);
                let i = self.b.ins().sshr_imm_s(x, 2);
                let f = self.b.ins().fcvt_from_sint(F64, i);
                let r = self.bits_of(f);
                self.b.ins().jump(done, &[r.into()]);
                self.sw(other);
                let t = self.b.ins().band_imm_s(x, 6);
                let c = self.b.ins().icmp_imm_s(IntCC::Equal, t, 6);
                self.guard(c, slow);
                let r = self.b.ins().iadd_imm_s(x, -(crate::object::enc::FLO_BIAS as i64));
                let r = self.b.ins().rotr_imm_s(r, crate::object::enc::FLO_ROT as i64);
                self.b.ins().jump(done, &[r.into()]);
                self.sw(done);
                self.b.block_params(done)[0]
            }
            O1::F64ToScm => {
                let r = self.b.ins().rotl_imm_s(x, crate::object::enc::FLO_ROT as i64);
                let r = self.b.ins().iadd_imm_s(r, crate::object::enc::FLO_BIAS as i64);
                let t = self.b.ins().band_imm_s(r, 6);
                let c = self.b.ins().icmp_imm_s(IntCC::Equal, t, 6);
                self.guard(c, slow);
                r
            }
            O1::BoxNew => {
                let fv = self.iconst(I64, FALSE.0 as i64);
                self.new_obj(o::T_VARIABLE, 0, &[x, fv])
            }
            O1::UntagFixnum => self.b.ins().sshr_imm_s(x, 2),
            O1::TagFixnum => {
                let t = self.b.ins().ishl_imm_s(x, 2);
                self.b.ins().bor_imm_s(t, 1)
            }
            O1::UntagChar => self.b.ins().ushr_imm_s(x, 3),
            O1::TagChar => {
                let t = self.b.ins().ishl_imm_s(x, 3);
                self.b.ins().bor_imm_s(t, 4)
            }
            O1::Identity => x,
            O1::ScmToS64 => {
                self.fix_guard(x, slow);
                self.b.ins().sshr_imm_s(x, 2)
            }
            O1::ScmToU64Truncate => {
                self.fix_guard(x, slow);
                self.b.ins().sshr_imm_s(x, 2)
            }
            O1::ScmToU64 => {
                // A fixnum that is not negative: tag 01, sign bit clear.
                let m = self.b.ins().band_imm_s(x, (3 | 1u64 << 63) as i64);
                let c = self.b.ins().icmp_imm_s(IntCC::Equal, m, 1);
                self.guard(c, slow);
                self.b.ins().sshr_imm_s(x, 2)
            }
            O1::FSqrt | O1::FAbs | O1::FNeg | O1::FFloor | O1::FCeiling => {
                let f = self.f64_of(x);
                let r = match op {
                    O1::FSqrt => self.b.ins().sqrt(f),
                    O1::FAbs => self.b.ins().fabs(f),
                    O1::FNeg => self.b.ins().fneg(f),
                    O1::FFloor => self.b.ins().floor(f),
                    _ => self.b.ins().ceil(f),
                };
                self.bits_of(r)
            }
            O1::S64ToF64 => {
                let f = self.b.ins().fcvt_from_sint(F64, x);
                self.bits_of(f)
            }
            O1::U64ToF64 => {
                let f = self.b.ins().fcvt_from_uint(F64, x);
                self.bits_of(f)
            }
            O1::StringLength => {
                let (_, n) = self.string_guard(x, false, slow);
                self.tag_fix(n)
            }
            O1::BvLength => {
                self.type_guard(x, bv::ty(), false, slow);
                self.load_field(x, 8)
            }
            O1::SymbolHash => {
                self.type_guard(x, o::T_SYMBOL, false, slow);
                self.load_field(x, 8)
            }
            O1::StructVtable => {
                self.type_guard(x, o::T_STRUCT, false, slow);
                self.load_field(x, 8)
            }
            O1::ClassOf => {
                // An instance of a GOOPS class (direct slots): its vtable.
                use crate::runtime::goops::{F_GOOPS_CLASS, F_GOOPS_INDIRECT};
                self.type_guard(x, o::T_STRUCT, false, slow);
                let vt = self.load_field(x, 8);
                let fl = self.load_field(vt, 8 * (2 + crate::runtime::structs::I_FLAGS as i32));
                let m = self.b.ins().band_imm_s(fl, (F_GOOPS_CLASS | F_GOOPS_INDIRECT) << 2);
                let ok = self.b.ins().icmp_imm_s(IntCC::Equal, m, F_GOOPS_CLASS << 2);
                self.guard(ok, slow);
                vt
            }
            O1::CharToInteger => {
                self.char_guard(x, slow);
                // (c << 3 | 4) to (c << 2 | 1).
                let h = self.b.ins().ushr_imm_s(x, 1);
                self.b.ins().bxor_imm_s(h, 3)
            }
            O1::IntegerToChar => {
                // A fixnum that is a Unicode scalar value.
                self.fix_guard(x, slow);
                let i = self.b.ins().sshr_imm_s(x, 2);
                let low = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, i, 0xd800);
                let t = self.b.ins().iadd_imm_s(i, -0xe000);
                let high = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, t, 0x110000 - 0xe000);
                let c = self.b.ins().bor(low, high);
                self.guard(c, slow);
                let t = self.b.ins().ishl_imm_s(i, 3);
                self.b.ins().bor_imm_s(t, 4)
            }
            O1::Lognot => {
                self.fix_guard(x, slow);
                self.b.ins().bxor_imm_s(x, !3)
            }
            O1::S64ToScm => {
                let t = self.b.ins().ishl_imm_s(x, 2);
                let back = self.b.ins().sshr_imm_s(t, 2);
                let fits = self.b.ins().icmp(IntCC::Equal, back, x);
                self.guard(fits, slow);
                self.b.ins().bor_imm_s(t, 1)
            }
            O1::U64ToScm => {
                let top = self.b.ins().ushr_imm_s(x, 61);
                self.guard_zero(top, slow);
                self.tag_fix(x)
            }
            _ => return None,
        })
    }

    fn fast_op2(&mut self, op: O2, x: CV, y: CV, slow: Block) -> Option<CV> {
        Some(match op {
            O2::FAdd | O2::FSub | O2::FMul | O2::FDiv => {
                let (a, b) = (self.f64_of(x), self.f64_of(y));
                let r = match op {
                    O2::FAdd => self.b.ins().fadd(a, b),
                    O2::FSub => self.b.ins().fsub(a, b),
                    O2::FMul => self.b.ins().fmul(a, b),
                    _ => self.b.ins().fdiv(a, b),
                };
                self.bits_of(r)
            }
            O2::UAdd | O2::SAdd => self.b.ins().iadd(x, y),
            O2::USub | O2::SSub => self.b.ins().isub(x, y),
            O2::UMul | O2::SMul => self.b.ins().imul(x, y),
            O2::ULogand => self.b.ins().band(x, y),
            O2::ULogior => self.b.ins().bor(x, y),
            O2::ULogxor => self.b.ins().bxor(x, y),
            O2::ULogsub => self.b.ins().band_not(x, y),
            O2::Quo | O2::Rem | O2::Mod => {
                // Fixnums with a non-zero divisor; the rest (and a
                // quotient that leaves the fixnum range) in the runtime.
                let g = self.not_both_fix(x, y);
                self.guard_zero(g, slow);
                let nz = self.b.ins().icmp_imm_s(IntCC::NotEqual, y, Value::fix(0).0 as i64);
                self.guard(nz, slow);
                let a = self.b.ins().sshr_imm_s(x, 2);
                let d = self.b.ins().sshr_imm_s(y, 2);
                let r = match op {
                    O2::Quo => self.b.ins().sdiv(a, d),
                    O2::Rem => self.b.ins().srem(a, d),
                    _ => {
                        // Floor modulo: add the divisor when the signs
                        // of a non-zero remainder and the divisor differ.
                        let m = self.b.ins().srem(a, d);
                        let x1 = self.b.ins().bxor(m, d);
                        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x1, 0);
                        let nzm = self.b.ins().icmp_imm_s(IntCC::NotEqual, m, 0);
                        let adj = self.b.ins().band(neg, nzm);
                        let md = self.b.ins().iadd(m, d);
                        self.b.ins().select(adj, md, m)
                    }
                };
                let t = self.b.ins().ishl_imm_s(r, 2);
                let back = self.b.ins().sshr_imm_s(t, 2);
                let fits = self.b.ins().icmp(IntCC::Equal, back, r);
                self.guard(fits, slow);
                self.b.ins().bor_imm_s(t, 1)
            }
            O2::Mul | O2::Div => {
                let merge = self.blk();
                self.b.append_block_param(merge, I64);
                let notfix = self.blk();
                if op == O2::Mul {
                    let g = self.not_both_fix(x, y);
                    let fixb = self.blk();
                    self.b.ins().brif(g, notfix, &[], fixb, &[]);
                    self.sw(fixb);
                    let a = self.b.ins().iadd_imm_s(x, -1);
                    let j = self.b.ins().sshr_imm_s(y, 2);
                    let (r, of) = self.b.ins().smul_overflow(a, j);
                    let nof = self.b.ins().bxor_imm_s(of, 1);
                    self.guard(nof, slow);
                    let r = self.b.ins().bor_imm_s(r, 1);
                    self.b.ins().jump(merge, &[r.into()]);
                } else {
                    self.b.ins().jump(notfix, &[]);
                }
                self.sw(notfix);
                let g = self.both_flo(x, y);
                self.guard(g, slow);
                let f = self.flo_op(if op == O2::Mul { O2::FMul } else { O2::FDiv }, x, y);
                let r = self.flo_encode(f, slow);
                self.b.ins().jump(merge, &[r.into()]);
                self.sw(merge);
                self.b.block_params(merge)[0]
            }
            O2::VectorRef => {
                self.type_guard_k(self.kx, K_VEC, x, o::T_VECTOR, false, slow);
                let len = self.b.ins().uload32(mf(), x, 4);
                let i = self.index_guard_k(self.ky, len, y, slow);
                let a = self.payload_addr(x, i);
                self.load_field(a, 0)
            }
            O2::Cons => self.new_pair(x, y),
            O2::Logand | O2::Logior | O2::Logxor | O2::Logsub => {
                let g = self.not_both_fix(x, y);
                self.guard_zero(g, slow);
                match op {
                    O2::Logand => self.b.ins().band(x, y),
                    O2::Logior => self.b.ins().bor(x, y),
                    O2::Logxor => {
                        let r = self.b.ins().bxor(x, y);
                        self.b.ins().bor_imm_s(r, 1)
                    }
                    _ => {
                        let r = self.b.ins().band_not(x, y);
                        self.b.ins().bor_imm_s(r, 1)
                    }
                }
            }
            O2::Rsh => {
                // A fixnum by an unboxed count: an arithmetic shift,
                // the count held at 63.
                self.fix_guard(x, slow);
                let k63 = self.iconst(I64, 63);
                let k = self.b.ins().umin(y, k63);
                let r = self.b.ins().sshr(x, k);
                let r = self.b.ins().band_imm_s(r, !3);
                self.b.ins().bor_imm_s(r, 1)
            }
            O2::URsh | O2::ULsh => {
                let r = if op == O2::URsh { self.b.ins().ushr(x, y) } else { self.b.ins().ishl(x, y) };
                let zero = self.iconst(I64, 0);
                let c = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, y, 64);
                self.b.ins().select(c, r, zero)
            }
            O2::SRsh => {
                let k63 = self.iconst(I64, 63);
                let k = self.b.ins().umin(y, k63);
                self.b.ins().sshr(x, k)
            }
            O2::StringRef => {
                let (buf, len) = self.string_guard(x, false, slow);
                self.ascii_guard(buf, len, slow);
                let i = self.index_guard(len, y, slow);
                let a = self.b.ins().iadd(buf, i);
                let c = self.b.ins().uload8(I64, mf(), a, 16);
                let t = self.b.ins().ishl_imm_s(c, 3);
                self.b.ins().bor_imm_s(t, 4)
            }
            O2::StructRef => {
                // The header length counts the vtable word.
                let len = self.type_guard_len(x, o::T_STRUCT, false, slow);
                let n = self.b.ins().iadd_imm_s(len, -1);
                let i = self.index_guard(n, y, slow);
                let a = self.payload_addr(x, i);
                self.load_field(a, 8)
            }
            O2::BvU8Ref | O2::BvS8Ref | O2::BvU16Ref | O2::BvS16Ref | O2::BvU32Ref | O2::BvS32Ref | O2::BvU64Ref
            | O2::BvS64Ref | O2::BvF32Ref | O2::BvF64Ref => {
                let k = op as u8 - O2::BvU8Ref as u8;
                let a = self.bv_addr(x, y, crate::interp::ops::bv_size(k) as i64, false, slow);
                match op {
                    O2::BvU8Ref => self.b.ins().uload8(I64, mf(), a, 0),
                    O2::BvS8Ref => self.b.ins().sload8(I64, mf(), a, 0),
                    O2::BvU16Ref => self.b.ins().uload16(I64, mf(), a, 0),
                    O2::BvS16Ref => self.b.ins().sload16(I64, mf(), a, 0),
                    O2::BvU32Ref => self.b.ins().uload32(mf(), a, 0),
                    O2::BvS32Ref => self.b.ins().sload32(mf(), a, 0),
                    O2::BvF32Ref => {
                        let f = self.b.ins().load(F32, mf(), a, 0);
                        let d = self.b.ins().fpromote(F64, f);
                        self.bits_of(d)
                    }
                    _ => self.b.ins().load(I64, mf(), a, 0),
                }
            }
            _ => return None,
        })
    }

    fn fast_opi(&mut self, op: OI, x: CV, imm: i64, slow: Block) -> Option<CV> {
        Some(match op {
            OI::FreeRef => self.load_field(x, (8 * (2 + imm)) as i32),
            OI::PairRef => self.load_field(x, (8 * imm - o::PAIR_TAG as i64) as i32),
            OI::StructRefImm => {
                // The header length counts the vtable word.
                self.type_guard_k(self.kx, K_STRUCT, x, o::T_STRUCT, false, slow);
                let len = self.b.ins().uload32(mf(), x, 4);
                let c = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, len, imm + 1);
                self.guard(c, slow);
                self.load_field(x, (8 * (2 + imm)) as i32)
            }
            OI::AllocStruct => {
                // `structs::alloc` for a vtable whose instances are plain:
                // not applicable, no unboxed fields. Everything else is
                // the helper's.
                use crate::runtime::structs as st;
                self.type_guard(x, o::T_STRUCT, false, slow);
                let vv = self.load_field(x, 8);
                self.type_guard(vv, o::T_STRUCT, false, slow);
                let vf = self.load_field(vv, 8 * (2 + st::I_FLAGS as i32));
                let is_vt = self.b.ins().band_imm_s(vf, (st::F_VTABLE << 2) | 3);
                let c = self.b.ins().icmp_imm_s(IntCC::Equal, is_vt, (st::F_VTABLE << 2) | 1);
                self.guard(c, slow);
                let xf = self.load_field(x, 8 * (2 + st::I_FLAGS as i32));
                let app = self.b.ins().band_imm_s(xf, st::F_APPLICABLE << 2);
                self.guard_zero(app, slow);
                let ub = self.load_field(x, 8 * (2 + st::I_UNBOXED as i32));
                let c = self.b.ins().icmp_imm_s(IntCC::Equal, ub, Value::fix(0).0 as i64);
                self.guard(c, slow);
                let f = self.iconst(I64, FALSE.0 as i64);
                let mut fields = vec![x];
                fields.resize(1 + imm as usize, f);
                self.new_obj(o::T_STRUCT, 0, &fields)
            }
            OI::VectorRefImm => {
                self.type_guard_k(self.kx, K_VEC, x, o::T_VECTOR, false, slow);
                let len = self.b.ins().uload32(mf(), x, 4);
                let c = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, len, imm);
                self.guard(c, slow);
                self.load_field(x, (8 * (1 + imm)) as i32)
            }
            OI::UAddImm | OI::SAddImm => self.b.ins().iadd_imm_s(x, imm),
            OI::USubImm | OI::SSubImm => self.b.ins().iadd_imm_s(x, imm.wrapping_neg()),
            OI::UMulImm | OI::SMulImm => self.b.ins().imul_imm_s(x, imm),
            OI::URshImm => self.b.ins().ushr_imm_s(x, imm),
            OI::ULshImm => self.b.ins().ishl_imm_s(x, imm),
            OI::SRshImm => self.b.ins().sshr_imm_s(x, imm),
            OI::RshImm => {
                self.fix_guard(x, slow);
                let r = self.b.ins().sshr_imm_s(x, imm);
                let r = self.b.ins().band_imm_s(r, !3);
                self.b.ins().bor_imm_s(r, 1)
            }
            OI::MulImm => {
                // (n << 2) * imm overflows exactly when n * imm is no fixnum.
                self.fix_guard(x, slow);
                let a = self.b.ins().iadd_imm_s(x, -1);
                let k = self.iconst(I64, imm);
                let (r, of) = self.b.ins().smul_overflow(a, k);
                self.guard_zero(of, slow);
                self.b.ins().bor_imm_s(r, 1)
            }
            OI::LshImm => {
                self.fix_guard(x, slow);
                let a = self.b.ins().iadd_imm_s(x, -1);
                let t = self.b.ins().ishl_imm_s(a, imm);
                let back = self.b.ins().sshr_imm_s(t, imm);
                let fits = self.b.ins().icmp(IntCC::Equal, back, a);
                self.guard(fits, slow);
                self.b.ins().bor_imm_s(t, 1)
            }
            _ => return None,
        })
    }

    /// `x << 2 | 1`.
    fn tag_fix(&mut self, x: CV) -> CV {
        let t = self.b.ins().ishl_imm_s(x, 2);
        self.b.ins().bor_imm_s(t, 1)
    }

    fn char_guard(&mut self, x: CV, slow: Block) {
        let t = self.b.ins().band_imm_s(x, 7);
        let c = self.b.ins().icmp_imm_s(IntCC::Equal, t, 4);
        self.guard(c, slow);
    }

    /// Guard that `x` is a string that holds its own characters (and
    /// is mutable if `mutable`); returns its buffer and its length.
    fn string_guard(&mut self, x: CV, mutable: bool, slow: Block) -> (CV, CV) {
        self.heap_guard(x, slow);
        let hd = self.b.ins().load(I32, mf(), x, 0);
        let mask = o::TYPE_MASK | o::F_SHARED | if mutable { o::F_RO } else { 0 };
        let tyb = self.b.ins().band_imm_s(hd, mask as i64);
        let c = self.b.ins().icmp_imm_s(IntCC::Equal, tyb, o::T_STRING as i64);
        self.guard(c, slow);
        let buf = self.load_field(x, 8);
        let len = self.b.ins().uload32(mf(), buf, 12);
        (buf, len)
    }

    /// Guard that a string buffer is ASCII: UTF-8 with as many bytes as
    /// characters (a wide buffer has four times as many).
    fn ascii_guard(&mut self, buf: CV, len: CV, slow: Block) {
        let blen = self.b.ins().uload32(mf(), buf, 8);
        let c = self.b.ins().icmp(IntCC::Equal, blen, len);
        self.guard(c, slow);
    }

    /// Guard that `x` is a bytevector (mutable if `mutable`) whose host
    /// copy is current and that the `size` bytes at the unboxed index
    /// `i` are inside it; returns their address.
    fn bv_addr(&mut self, x: CV, i: CV, size: i64, mutable: bool, slow: Block) -> CV {
        self.type_guard(x, bv::ty(), mutable, slow);
        let res = self.load_field(x, 8 * (1 + bv::W_RES as i32));
        let host = self.b.ins().icmp_imm_s(IntCC::Equal, res, bv::HOST as i64);
        self.guard(host, slow);
        let len = self.load_field(x, 8);
        let c = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
        self.guard(c, slow);
        if size > 1 {
            let e = self.b.ins().iadd_imm_s(i, size);
            let c = self.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, e, len);
            self.guard(c, slow);
        }
        let p = self.load_field(x, 8 * (1 + bv::W_PTR as i32));
        let inl = self.b.ins().iadd_imm_s(x, 8 * (1 + bv::HEADER_WORDS as i64));
        let base = self.b.ins().select(p, p, inl);
        self.b.ins().iadd(base, i)
    }

    /// Inline `Op1`/`Op2`/`OpI`: fast path, else the generic helper.
    fn op_inline(&mut self, pc: usize, d: S, ins: I) -> bool {
        let has = match ins {
            I::Op1 { op, .. } => matches!(
                op,
                O1::Car
                    | O1::Cdr
                    | O1::VarRef
                    | O1::VarRefChecked
                    | O1::VectorLength
                    | O1::BoxNew
                    | O1::ScmToF64
                    | O1::F64ToScm
                    | O1::UntagFixnum
                    | O1::TagFixnum
                    | O1::UntagChar
                    | O1::TagChar
                    | O1::Identity
                    | O1::ScmToU64
                    | O1::ScmToU64Truncate
                    | O1::ScmToS64
                    | O1::FSqrt
                    | O1::FAbs
                    | O1::FNeg
                    | O1::FFloor
                    | O1::FCeiling
                    | O1::S64ToF64
                    | O1::U64ToF64
                    | O1::StringLength
                    | O1::BvLength
                    | O1::SymbolHash
                    | O1::StructVtable
                    | O1::ClassOf
                    | O1::CharToInteger
                    | O1::IntegerToChar
                    | O1::Lognot
                    | O1::S64ToScm
                    | O1::U64ToScm
            ),
            I::Op2 { op, .. } => matches!(
                op,
                O2::FAdd
                    | O2::FSub
                    | O2::FMul
                    | O2::FDiv
                    | O2::UAdd
                    | O2::SAdd
                    | O2::USub
                    | O2::SSub
                    | O2::UMul
                    | O2::SMul
                    | O2::ULogand
                    | O2::ULogior
                    | O2::ULogxor
                    | O2::ULogsub
                    | O2::Mul
                    | O2::Div
                    | O2::Quo
                    | O2::Rem
                    | O2::Mod
                    | O2::VectorRef
                    | O2::Cons
                    | O2::Logand
                    | O2::Logior
                    | O2::Logxor
                    | O2::Logsub
                    | O2::Rsh
                    | O2::URsh
                    | O2::ULsh
                    | O2::SRsh
                    | O2::StringRef
                    | O2::StructRef
                    | O2::BvU8Ref
                    | O2::BvS8Ref
                    | O2::BvU16Ref
                    | O2::BvS16Ref
                    | O2::BvU32Ref
                    | O2::BvS32Ref
                    | O2::BvU64Ref
                    | O2::BvS64Ref
                    | O2::BvF32Ref
                    | O2::BvF64Ref
            ),
            I::OpI { op, imm, .. } => matches!(
                op,
                OI::FreeRef
                    | OI::PairRef
                    | OI::StructRefImm
                    | OI::VectorRefImm
                    | OI::UAddImm
                    | OI::SAddImm
                    | OI::USubImm
                    | OI::SSubImm
                    | OI::UMulImm
                    | OI::SMulImm
                    | OI::URshImm
                    | OI::ULshImm
                    | OI::SRshImm
                    | OI::RshImm
                    | OI::MulImm
            ) || (op == OI::LshImm && (0..62).contains(&imm))
                || (op == OI::AllocStruct && (0..=16).contains(&imm)),
            _ => false,
        };
        if !has {
            return false;
        }
        let slow = self.blk();
        self.mark_cold(slow);
        let v = match ins {
            I::Op1 { op, a, .. } => {
                let x = self.ld(a);
                self.kx = self.fact(a);
                self.fast_op1(op, x, slow)
            }
            I::Op2 { op, a, b, .. } => {
                let (x, y) = (self.ld(a), self.ld(b));
                (self.kx, self.ky) = (self.fact(a), self.fact(b));
                self.fast_op2(op, x, y, slow)
            }
            I::OpI { op, a, imm, .. } => {
                let x = self.ld(a);
                self.kx = self.fact(a);
                self.fast_opi(op, x, imm, slow)
            }
            _ => None,
        }
        .expect("fast path listed but missing");
        self.st(d, v);
        self.b.ins().jump(self.blocks[pc + 1], &[]);
        if self.slow_reached(slow) {
            let was = std::mem::replace(&mut self.cold, true);
            self.generic_op(pc, d);
            self.cold = was;
        }
        true
    }

    /// Switch to `slow`, the slow path of the instruction being compiled,
    /// if its fast path can branch there (facts can remove every guard).
    fn slow_reached(&mut self, slow: Block) -> bool {
        // Every branch to it is in: the fast path is done.
        self.b.seal_block(slow);
        self.sw(slow);
        !self.b.is_unreachable()
    }

    /// The generic path of `Op1`/`Op2`/`OpI` at `pc`.
    fn generic_op(&mut self, pc: usize, d: S) {
        let st = self.slow(pc);
        self.check(st, pc);
        self.reload_slot(d);
        self.b.ins().jump(self.blocks[pc + 1], &[]);
    }

    /// The instruction at `pc` done by `h::slow` (on its frame): its
    /// status.
    fn slow(&mut self, pc: usize) -> CV {
        let site = self.iconst(I64, &self.f.code[pc] as *const I as i64);
        let fp = self.fpp();
        self.call(h::slow as usize, &[I64, I64, I64], Some(I32), &[self.t, fp, site]).unwrap()
    }

    /// Inline stores (`Set2`/`Set3`/`SetI`); false when there is none.
    fn set_inline(&mut self, pc: usize, ins: I) -> bool {
        let has = matches!(
            ins,
            I::Set2 { op: O2Set::SetCar | O2Set::SetCdr | O2Set::VarSet, .. } | I::Set3 { .. } | I::SetI { .. }
        );
        if !has {
            return false;
        }
        let slow = self.blk();
        self.mark_cold(slow);
        let ok = match ins {
            I::Set2 { op: op @ (O2Set::SetCar | O2Set::SetCdr), a, b } => {
                let (x, y) = (self.ld(a), self.ld(b));
                self.type_guard_k(self.fact(a), K_PAIR, x, o::T_PAIR, true, slow);
                let i = (op == O2Set::SetCdr) as i64;
                let iv = self.iconst(I64, i);
                let addr = self.b.ins().iadd_imm_s(x, 8 * i - o::PAIR_TAG as i64);
                self.barrier_store(x, iv, addr, y);
                true
            }
            I::Set2 { op: O2Set::VarSet, a, b } => {
                let (x, y) = (self.ld(a), self.ld(b));
                self.type_guard(x, o::T_VARIABLE, false, slow);
                let iv = self.iconst(I64, 0);
                let addr = self.b.ins().iadd_imm_s(x, 8);
                self.barrier_store(x, iv, addr, y);
                true
            }
            I::Set3 { op: O3Set::VectorSet, a, b, c } => {
                let (x, y, z) = (self.ld(a), self.ld(b), self.ld(c));
                self.type_guard_k(self.fact(a), K_MVEC, x, o::T_VECTOR, true, slow);
                let len = self.b.ins().uload32(mf(), x, 4);
                let i = self.index_guard_k(self.fact(b), len, y, slow);
                let addr = self.payload_addr(x, i);
                self.barrier_store(x, i, addr, z);
                true
            }
            I::Set3 { op: O3Set::StructSet, a, b, c } => {
                let (x, y, z) = (self.ld(a), self.ld(b), self.ld(c));
                let len = self.type_guard_len(x, o::T_STRUCT, false, slow);
                let n = self.b.ins().iadd_imm_s(len, -1);
                let i = self.index_guard(n, y, slow);
                let w = self.b.ins().iadd_imm_s(i, 1);
                let addr = self.payload_addr(x, w);
                self.barrier_store(x, w, addr, z);
                true
            }
            I::Set3 { op: O3Set::StringSet, a, b, c } => {
                let (x, y, z) = (self.ld(a), self.ld(b), self.ld(c));
                // An ASCII character into an ASCII string: one byte.
                let (buf, len) = self.string_guard(x, true, slow);
                self.ascii_guard(buf, len, slow);
                let i = self.index_guard(len, y, slow);
                self.char_guard(z, slow);
                let ch = self.b.ins().ushr_imm_s(z, 3);
                let c = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, ch, 128);
                self.guard(c, slow);
                let addr = self.b.ins().iadd(buf, i);
                self.b.ins().istore8(mf(), ch, addr, 16);
                true
            }
            I::Set3 { op, a, b, c } => {
                // The bytevector stores: unboxed index and value.
                let (x, y, z) = (self.ld(a), self.ld(b), self.ld(c));
                let k = op as u8 - O3Set::BvU8Set as u8;
                let addr = self.bv_addr(x, y, crate::interp::ops::bv_size(k) as i64, true, slow);
                match op {
                    O3Set::BvU8Set | O3Set::BvS8Set => self.b.ins().istore8(mf(), z, addr, 0),
                    O3Set::BvU16Set | O3Set::BvS16Set => self.b.ins().istore16(mf(), z, addr, 0),
                    O3Set::BvU32Set | O3Set::BvS32Set => self.b.ins().istore32(mf(), z, addr, 0),
                    O3Set::BvF32Set => {
                        let d = self.f64_of(z);
                        let f = self.b.ins().fdemote(F32, d);
                        self.b.ins().store(mf(), f, addr, 0)
                    }
                    _ => self.b.ins().store(mf(), z, addr, 0),
                };
                true
            }
            I::SetI { op, a, b, imm } => {
                let (x, y) = (self.ld(a), self.ld(b));
                let word = match op {
                    OISet::FreeSet => {
                        self.capture_deep(x, y);
                        Some(1 + imm)
                    }
                    OISet::PairSet => Some(imm),
                    OISet::StructSetImm => {
                        let len = self.type_guard_len(x, o::T_STRUCT, false, slow);
                        let c = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, len, imm + 1);
                        self.guard(c, slow);
                        Some(1 + imm)
                    }
                    OISet::VectorSetImm => {
                        self.type_guard_k(self.fact(a), K_MVEC, x, o::T_VECTOR, true, slow);
                        let len = self.b.ins().uload32(mf(), x, 4);
                        let c = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, len, imm);
                        self.guard(c, slow);
                        Some(imm)
                    }
                };
                let w = word.unwrap();
                let iv = self.iconst(I64, w);
                // Payload word `w`: after the header, or of a pair (no header).
                let off = if op == OISet::PairSet { 8 * w - o::PAIR_TAG as i64 } else { 8 * (1 + w) };
                let addr = self.b.ins().iadd_imm_s(x, off);
                self.barrier_store(x, iv, addr, y);
                true
            }
            _ => false,
        };
        debug_assert!(ok);
        self.b.ins().jump(self.blocks[pc + 1], &[]);
        if self.slow_reached(slow) {
            let was = std::mem::replace(&mut self.cold, true);
            self.generic_set(pc);
            self.cold = was;
        }
        true
    }

    fn generic_set(&mut self, pc: usize) {
        let st = self.slow(pc);
        self.check(st, pc);
        self.b.ins().jump(self.blocks[pc + 1], &[]);
    }

    /// Inline type tests for `Br1`: branch to `yes` or `no`. False when
    /// the test has no inline form (nothing is emitted).
    fn br1(&mut self, op: B1, x: CV, yes: Block, no: Block) -> bool {
        // One OR and one compare (`object::value`).
        let masked = |g: &mut Self, mask: u64, v: Value| -> CV {
            let m = g.b.ins().bor_imm_s(x, mask as i64);
            g.b.ins().icmp_imm_s(IntCC::Equal, m, (v.0 | mask) as i64)
        };
        let ty = match op {
            B1::Pair => {
                let c = self.is_pair(x);
                self.b.ins().brif(c, yes, &[], no, &[]);
                return true;
            }
            B1::Vector => o::T_VECTOR,
            B1::Struct => o::T_STRUCT,
            B1::Variable => o::T_VARIABLE,
            B1::String => o::T_STRING,
            B1::Symbol => o::T_SYMBOL,
            B1::Bignum => o::T_BIGNUM,
            B1::Flonum => {
                // Immediate, or boxed.
                let t = self.b.ins().band_imm_s(x, 6);
                let imm = self.b.ins().icmp_imm_s(IntCC::Equal, t, 6);
                let boxed = self.blk();
                self.b.ins().brif(imm, yes, &[], boxed, &[]);
                self.sw(boxed);
                o::T_FLONUM
            }
            _ => {
                let c = match op {
                    B1::Null => masked(self, o::NULL_MASK, o::NIL),
                    B1::Nil => masked(self, o::LISP_FALSE_MASK, o::NIL),
                    B1::Undefined => self.b.ins().icmp_imm_s(IntCC::Equal, x, o::UNDEFINED.0 as i64),
                    B1::HeapObject => {
                        let c = self.is_pair(x);
                        let other = self.blk();
                        self.b.ins().brif(c, yes, &[], other, &[]);
                        self.sw(other);
                        self.heap_guard(x, no);
                        self.b.ins().jump(yes, &[]);
                        return true;
                    }
                    B1::Fixnum => {
                        let c = self.not_fix(x);
                        self.b.ins().brif(c, no, &[], yes, &[]);
                        return true;
                    }
                    B1::Char => {
                        let lo = self.b.ins().band_imm_s(x, 7);
                        self.b.ins().icmp_imm_s(IntCC::Equal, lo, 4)
                    }
                    B1::Never => self.iconst(I8, 0),
                    _ => return false,
                };
                self.b.ins().brif(c, yes, &[], no, &[]);
                return true;
            }
        };
        if self.kx & K_HEAP == 0 || op == B1::Flonum {
            self.heap_guard(x, no);
        }
        let c = self.has_type(x, ty, false);
        self.b.ins().brif(c, yes, &[], no, &[]);
        true
    }

    fn fast_br2(&mut self, op: B2, x: CV, y: CV) -> Option<CV> {
        Some(match op {
            B2::U64Eq | B2::S64Eq => self.b.ins().icmp(IntCC::Equal, x, y),
            B2::U64Lt => self.b.ins().icmp(IntCC::UnsignedLessThan, x, y),
            B2::S64Lt => self.b.ins().icmp(IntCC::SignedLessThan, x, y),
            B2::F64Lt | B2::F64Le | B2::F64Eq => {
                let (a, b) = (self.f64_of(x), self.f64_of(y));
                let cc = match op {
                    B2::F64Lt => FloatCC::LessThan,
                    B2::F64Le => FloatCC::LessThanOrEqual,
                    _ => FloatCC::Equal,
                };
                self.b.ins().fcmp(cc, a, b)
            }
            _ => return None,
        })
    }

    fn translate(&mut self) -> Result<(), String> {
        let f = self.f;
        let n = f.code.len();
        if n == 0 {
            return Err("empty function".into());
        }
        let entry = self.blk();
        self.b.append_block_params_for_function_params(entry);
        self.sw(entry);
        let ps = self.b.block_params(entry).to_vec();
        self.t = self.b.ins().get_pinned_reg(I64);
        // Native bodies take their frame's address (the host wrapper
        // converts the interpreter's frame index).
        self.b.def_var(self.fpv, ps[0]);
        self.b.def_var(self.nargs, ps[1]);
        let entry_pc = ps[2];
        let zero = self.iconst(I64, 0);
        self.b.def_var(self.nret, zero);
        self.b.def_var(self.rv, zero);
        if self.regs {
            self.in_reg = reg_slots(f);
        }
        let all = self.all_slots();
        self.reload(&all);

        self.blocks = (0..=n).map(|_| self.blk()).collect();
        self.err = self.blk();
        self.mark_cold(self.err);
        self.b.append_block_param(self.err, I64);
        self.b.append_block_param(self.err, I32);
        self.b.append_block_param(self.err, I32);
        self.raise = self.blk();
        self.mark_cold(self.raise);
        self.b.append_block_param(self.raise, I32);
        self.pass = self.blk();
        self.mark_cold(self.pass);
        self.b.append_block_param(self.pass, I32);
        self.overflow = self.blk();
        self.mark_cold(self.overflow);
        self.b.append_block_param(self.overflow, I64);
        self.b.append_block_param(self.overflow, I32);
        self.values_err = self.blk();
        self.mark_cold(self.values_err);
        self.b.append_block_param(self.values_err, I64);
        self.b.append_block_param(self.values_err, I32);

        // Machine stack check (native recursion).
        let sp = self.b.ins().get_stack_pointer(I64);
        let lim = self.tload(I64, T_NATIVE_LIMIT);
        let over = self.b.ins().icmp(IntCC::UnsignedLessThan, sp, lim);
        let ovb = self.blk();
        let go = self.blk();
        self.b.ins().brif(over, ovb, &[], go, &[]);
        self.sw(ovb);
        let k = self.iconst(I32, h::E_OVERFLOW as i64);
        let z = self.iconst(I64, 0);
        self.cold_call(h::error as usize, &[I64, I32, I64], None, &[self.t, k, z]);
        self.raise_here(RA_PC_MASK as usize);
        self.sw(go);
        let mut sw = Switch::new();
        for &e in f.entries.iter() {
            if e != 0 {
                sw.set_entry(e as u128, self.blocks[e as usize]);
            }
        }
        sw.emit(&mut self.b, entry_pc, self.blocks[0]);

        // Error exit.
        self.sw(self.err);
        let eps = self.b.block_params(self.err).to_vec();
        let stack = self.tload(I64, T_STACK);
        let d = self.b.ins().isub(eps[0], stack);
        let efp = self.b.ins().ushr_imm(d, 3);
        self.tstore(efp, T_FP);
        self.tstore(eps[1], T_FUNC);
        self.tstore(eps[2], T_PC);
        let r = self.iconst(I32, super::ERROR as i64);
        self.ret(r);
        self.sw(self.raise);
        let pcv = self.b.block_params(self.raise)[0];
        let (fp, fu) = (self.fpp(), self.iconst(I32, f.id as i64));
        self.b.ins().jump(self.err, &[fp.into(), fu.into(), pcv.into()]);
        self.sw(self.pass);
        let r = self.b.block_params(self.pass)[0];
        self.ret(r);
        self.sw(self.overflow);
        let ops = self.b.block_params(self.overflow).to_vec();
        let k = self.iconst(I32, h::E_OVERFLOW as i64);
        let z = self.iconst(I64, 0);
        self.cold_call(h::error as usize, &[I64, I32, I64], None, &[self.t, k, z]);
        let pcv = self.iconst(I32, RA_PC_MASK as i64);
        self.b.ins().jump(self.err, &[ops[0].into(), ops[1].into(), pcv.into()]);
        self.sw(self.values_err);
        let vps = self.b.block_params(self.values_err).to_vec();
        let k = self.iconst(I32, h::E_VALUES as i64);
        self.cold_call(h::error as usize, &[I64, I32, I64], None, &[self.t, k, vps[0]]);
        self.b.ins().jump(self.raise, &[vps[1].into()]);

        // Past the end (never reached).
        self.sw(self.blocks[n]);
        self.b.ins().trap(cranelift_codegen::ir::TrapCode::unwrap_user(1));

        // RVM_JIT_EAGER=1: write every slot through (to tell a lazy-save
        // bug from another one).
        let lazy = self.regs && std::env::var_os("RVM_JIT_EAGER").is_none();
        let dirty_in = if lazy { dirty_sets(f, &self.in_reg) } else { Vec::new() };
        let words = (f.nslots as usize).div_ceil(64);
        // RVM_JIT_NOFACTS=1: every check stays (to tell a wrong fact
        // from another bug).
        let facts = if std::env::var_os("RVM_JIT_NOFACTS").is_none() { type_facts(f) } else { Vec::new() };
        let ns = f.nslots as usize;
        let cold = cold_pcs(f);
        self.tail_src = tail_sources(f);
        self.read = read_sets(f, &self.tail_src);
        self.tail_moved = vec![false; n];
        for (&pc, srcs) in &self.tail_src {
            self.tail_moved[pc - srcs.len()..pc].fill(true);
        }
        for pc in 0..n {
            // Run-once code: laid out apart, cold as a whole.
            self.region_cold = cold[pc];
            if cold[pc] {
                self.b.set_cold_block(self.blocks[pc]);
            }
            self.sw(self.blocks[pc]);
            let ins = f.code[pc];
            if !facts.is_empty() {
                self.facts = facts[pc * ns..(pc + 1) * ns].to_vec();
            }
            if lazy {
                self.dirty = dirty_in[pc * words..(pc + 1) * words].to_vec();
                if lazy_ins(ins) {
                    self.lazy_def = lazy_def(&self.in_reg, ins);
                } else {
                    match ins {
                        // The frame is given up: only the arguments are
                        // read again, and the tail call moves them.
                        I::TailCall { .. } | I::TailCallK { .. } => {}
                        // (A call saves every unsaved slot, not only the
                        // ones in its stack map: the map lists what the
                        // collector scans, and a slot with a raw number
                        // is read by a handler all the same.)
                        _ => {
                            self.flush_set(false);
                            self.dirty.fill(0);
                        }
                    }
                    self.lazy_def = None;
                }
            }
            self.dirty0.clone_from(&self.dirty);
            self.cold = cold[pc];
            self.ins(pc, ins)?;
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
            // `compile_now` takes the whole function (`code::full`).
            I::Decode => unreachable!("compiling a function whose body is not decoded"),
            // An argument of the tail call that follows: moved there.
            I::Mov(..) if self.tail_moved[pc] => fallthrough!(),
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
            I::Code(d, v) => {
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
                let m = self.b.ins().bor_imm(x, crate::object::FALSE_MASK as i64);
                let c = self.b.ins().icmp_imm_s(IntCC::Equal, m, (FALSE.0 | crate::object::FALSE_MASK) as i64);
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
                let (taken, fall) = (self.blocks[t as usize], self.blocks[next]);
                let (yes, no) = if neg { (fall, taken) } else { (taken, fall) };
                // A test the facts already answer is a jump.
                let k = self.fact(a);
                let known = match op {
                    B1::HeapObject if k & (K_HEAP | K_PAIR) != 0 => Some(true),
                    B1::Pair if k & K_PAIR != 0 => Some(true),
                    B1::Vector if k & K_VEC != 0 => Some(true),
                    B1::Struct if k & K_STRUCT != 0 => Some(true),
                    B1::Fixnum if k & K_FIX != 0 => Some(true),
                    B1::HeapObject | B1::Pair | B1::Vector | B1::Struct if k & K_FIX != 0 => Some(false),
                    B1::Fixnum | B1::Null | B1::Nil | B1::Char if k & (K_HEAP | K_PAIR) != 0 => Some(false),
                    B1::Vector | B1::Struct if k & K_PAIR != 0 => Some(false),
                    B1::Pair if k & K_HEAP != 0 => Some(false),
                    _ => None,
                };
                if let Some(v) = known {
                    self.b.ins().jump(if v { yes } else { no }, &[]);
                    return Ok(());
                }
                self.kx = k;
                if self.br1(op, x, yes, no) {
                    return Ok(());
                }
                let r = self.slow(pc);
                self.branch_result(r, pc, neg, t);
            }
            I::BrLt { neg, a, b, t } | I::BrNumEq { neg, a, b, t } | I::Br2 { op: B2::Le, neg, a, b, t } => {
                let (cc, fc) = match ins {
                    I::BrLt { .. } => (IntCC::SignedLessThan, FloatCC::LessThan),
                    I::BrNumEq { .. } => (IntCC::Equal, FloatCC::Equal),
                    _ => (IntCC::SignedLessThanOrEqual, FloatCC::LessThanOrEqual),
                };
                let (x, y) = (self.ld(a), self.ld(b));
                let g = self.not_both_fix(x, y);
                let fast = self.blk();
                let slow = self.blk();
                self.mark_cold(slow);
                let notfix = self.blk();
                self.b.ins().brif(g, notfix, &[], fast, &[]);
                self.sw(notfix);
                let gf = self.both_flo(x, y);
                let flo = self.blk();
                self.b.ins().brif(gf, flo, &[], slow, &[]);
                self.sw(flo);
                let (fa, fb) = (self.flo_decode(x), self.flo_decode(y));
                let c = self.b.ins().fcmp(fc, fa, fb);
                self.branch(c, neg, t, next);
                self.sw(fast);
                let c = self.b.ins().icmp(cc, x, y);
                self.branch(c, neg, t, next);
                self.sw(slow);
                let r = self.slow(pc);
                self.branch_result(r, pc, neg, t);
            }
            I::Br2 { op, neg, a, b, t } => {
                let (x, y) = (self.ld(a), self.ld(b));
                if let Some(c) = self.fast_br2(op, x, y) {
                    self.branch(c, neg, t, next);
                    return Ok(());
                }
                let r = self.slow(pc);
                self.branch_result(r, pc, neg, t);
            }
            I::BrCmpI { op, neg, a, t, imm } => {
                let x = self.ld(a);
                let g = self.not_fix(x);
                let fast = self.blk();
                let slow = self.blk();
                self.mark_cold(slow);
                self.b.ins().brif(g, slow, &[], fast, &[]);
                self.sw(fast);
                let cc = match op {
                    CmpI::Lt => IntCC::SignedLessThan,
                    CmpI::Gt => IntCC::SignedGreaterThan,
                    CmpI::Le => IntCC::SignedLessThanOrEqual,
                    CmpI::Ge => IntCC::SignedGreaterThanOrEqual,
                    CmpI::Eq => IntCC::Equal,
                };
                let c = self.b.ins().icmp_imm_s(cc, x, Value::fix(imm as i64).0 as i64);
                self.branch(c, neg, t, next);
                self.sw(slow);
                let r = self.slow(pc);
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
                let ok = if rest {
                    self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, n, req as i64)
                } else {
                    // req <= n <= req + opt, as one unsigned compare.
                    let d = self.b.ins().iadd_imm_s(n, -(req as i64));
                    self.b.ins().icmp_imm_s(IntCC::UnsignedLessThanOrEqual, d, opt as i64)
                };
                let okb = self.blk();
                let bad = self.blk();
                if alt == NO_ALT {
                    self.mark_cold(bad);
                }
                self.b.ins().brif(ok, okb, &[], bad, &[]);
                self.sw(bad);
                if alt == NO_ALT {
                    let k = self.iconst(I32, self.f.id as i64);
                    let p = self.ld(0);
                    self.cold_call(h::arity_error as usize, &[I64, I32, I64], None, &[self.t, k, p]);
                    self.raise_here(RA_PC_MASK as usize);
                } else {
                    self.b.ins().jump(self.blocks[alt as usize], &[]);
                }
                self.sw(okb);
                if opt > 0 || rest {
                    let (r, o, rs) = (
                        self.iconst(I32, req as i64),
                        self.iconst(I32, opt as i64),
                        self.iconst(I32, rest as i64),
                    );
                    let fpi_v = self.fpi();
                    self.call(
                        h::arity_fill as usize,
                        &[I64, I64, I64, I32, I32, I32],
                        None,
                        &[self.t, fpi_v, n, r, o, rs],
                    );
                    let all = self.all_slots();
                    self.reload(&all);
                }
                fallthrough!();
            }
            I::ArityKw { req, opt, rest, alt, kw } => {
                let n = self.b.use_var(self.nargs);
                let ok = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, n, req as i64);
                let okb = self.blk();
                let bad = self.blk();
                self.b.ins().brif(ok, okb, &[], bad, &[]);
                self.sw(bad);
                if alt == NO_ALT {
                    let k = self.iconst(I32, self.f.id as i64);
                    let p = self.ld(0);
                    self.cold_call(h::arity_error as usize, &[I64, I32, I64], None, &[self.t, k, p]);
                    self.raise_here(RA_PC_MASK as usize);
                } else {
                    self.b.ins().jump(self.blocks[alt as usize], &[]);
                }
                self.sw(okb);
                let packed =
                    (req as u32) | ((opt as u32) << 16) | (((alt != NO_ALT) as u32) << 30) | ((rest as u32) << 31);
                let (fu, kwv, pk) = (
                    self.iconst(I32, fid as i64),
                    self.iconst(I32, kw as i64),
                    self.iconst(I32, packed as i64),
                );
                let fpi_v = self.fpi();
                let st = self
                    .call(
                        h::bind_kw as usize,
                        &[I64, I64, I64, I32, I32, I32],
                        Some(I32),
                        &[self.t, fpi_v, n, fu, kwv, pk],
                    )
                    .unwrap();
                let good = self.blk();
                let err = self.blk();
                self.mark_cold(err);
                self.b.ins().brif(st, err, &[], good, &[]);
                self.sw(err);
                if alt == NO_ALT {
                    self.raise_here(RA_PC_MASK as usize);
                } else {
                    let raised = self.blk();
                    let no_match = self.b.ins().icmp_imm_s(IntCC::Equal, st, 2);
                    self.b.ins().brif(no_match, self.blocks[alt as usize], &[], raised, &[]);
                    self.sw(raised);
                    self.raise_here(RA_PC_MASK as usize);
                }
                self.sw(good);
                let all = self.all_slots();
                self.reload(&all);
                fallthrough!();
            }
            I::Call { f: fs, nargs } => {
                self.header(fs, pc);
                let nfpp = self.nfpp(fs);
                let na = self.iconst(I64, nargs as i64);
                let ends = self.call_ends();
                let x = self.mem_ld(fs);
                let miss = self.not_called(ends.1);
                if let Some((c, callee)) = self.hint_target(pc, nargs) {
                    // Callee read from a top-level binding: while it still
                    // holds the procedure it held when this was compiled,
                    // call that function or primitive directly; once it
                    // holds another, `call_slow` calls that.
                    let same = self.b.ins().icmp_imm_s(IntCC::Equal, x, c.0 as i64);
                    let known = self.blk();
                    self.b.ins().brif(same, known, &[], miss, &[]);
                    self.sw(known);
                    match callee {
                        Callee::Func(target) => self.known_call(fs, nargs, target, ends),
                        Callee::Prim(id) => {
                            if let Some(v) = self.fast_prim(id, nfpp, nargs) {
                                let fast = self.blk();
                                let general = self.blk();
                                self.b.ins().brif(v, fast, &[], general, &[]);
                                self.sw(fast);
                                self.mem_st(fs, v);
                                let one = self.iconst(I64, 1);
                                self.b.def_var(self.nret, one);
                                self.b.def_var(self.rv, v);
                                self.b.ins().jump(ends.0, &[]);
                                self.sw(general);
                            }
                            let r = self.prim_call(nfpp, nargs, id, false);
                            self.returned(fs);
                            self.status(r, ends);
                        }
                    }
                } else {
                    // Unknown callee: a compiled closure is called directly
                    // (as `CallK` does), and so is a primitive (`(map car
                    // l)`, `(sort l <)`: a hot case, too dear through the
                    // trampoline); anything else goes to `call_slow`.
                    let notc = self.blk();
                    let nb = self.native_callee(x, nfpp, notc);
                    let sr = self.b.import_signature(body_sig());
                    let zero = self.iconst(I32, 0);
                    let call = self.b.ins().call_indirect(sr, nb, &[nfpp, na, zero]);
                    let r = self.called(call, fs);
                    self.status(r, ends);
                    self.sw(notc);
                    let primb = self.blk();
                    let callee = self.b.ins().load(I64, mf(), nfpp, 0);
                    self.heap_guard(callee, miss);
                    let is_prim = self.has_type(callee, o::T_PRIM, false);
                    self.b.ins().brif(is_prim, primb, &[], miss, &[]);
                    self.sw(primb);
                    let was = std::mem::replace(&mut self.cold, false);
                    let r = self.call(h::prim_object as usize, &[I64, I64, I64], Some(I32), &[self.t, nfpp, na]).unwrap();
                    self.cold = was;
                    self.returned(fs);
                    self.status(r, ends);
                }
                self.after_call(fs, pc, ends);
            }
            I::CallK { f: fs, nargs, func: target } => {
                self.header(fs, pc);
                let ends = self.call_ends();
                self.known_call(fs, nargs, target, ends);
                self.after_call(fs, pc, ends);
            }
            I::TailCall { f: fs, nargs } | I::TailCallK { f: fs, nargs, .. } => {
                // The arguments go to the frame base, in memory and (for a
                // self tail call) in the slot variables: from their
                // sources when known (`tail_sources`; one already in its
                // place, and saved, stays), else from the outgoing area.
                let srcs = self.tail_src.get(&pc).cloned();
                let vals: Vec<CV> = match &srcs {
                    Some(srcs) => srcs.iter().map(|&s| self.ld(s)).collect(),
                    None => (0..=nargs as S).map(|i| self.mem_ld(fs + i)).collect(),
                };
                for (i, &v) in vals.iter().enumerate() {
                    let unsaved = self.is_var(i as S) && self.dirty.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 != 0);
                    let in_place = srcs.as_ref().is_some_and(|srcs| srcs[i] as usize == i) && !unsaved;
                    if !in_place {
                        self.mem_st(i as S, v);
                    }
                    if (i as u32) < f.nslots {
                        self.b.def_var(self.vars[i], v);
                    }
                }
                self.dirty.fill(0);
                self.dirty0.fill(0);
                let target = match ins {
                    I::TailCallK { func, .. } => func,
                    _ => u32::MAX,
                };
                if target == fid {
                    let na = self.iconst(I64, nargs as i64);
                    self.b.def_var(self.nargs, na);
                    self.b.ins().jump(self.blocks[0], &[]);
                } else {
                    let hinted = if target == u32::MAX { self.hint_target(pc, nargs) } else { None };
                    if let Some((c, callee)) = hinted {
                        // Callee from a top-level binding still holding
                        // the procedure seen at compile time: jump to it.
                        let x = self.mem_ld(0);
                        let same = self.b.ins().icmp_imm_s(IntCC::Equal, x, c.0 as i64);
                        let known = self.blk();
                        let other = self.blk();
                        self.mark_cold(other);
                        self.b.ins().brif(same, known, &[], other, &[]);
                        self.sw(known);
                        match callee {
                            Callee::Func(ht) if ht == fid => {
                                let na = self.iconst(I64, nargs as i64);
                                self.b.def_var(self.nargs, na);
                                self.b.ins().jump(self.blocks[0], &[]);
                            }
                            Callee::Func(ht) => self.known_tail(ht, nargs),
                            Callee::Prim(id) => {
                                // Its value is this frame's return value.
                                let fu = self.iconst(I32, fid as i64);
                                self.tstore(fu, T_FUNC);
                                let fp = self.fpp();
                                if let Some(v) = self.fast_prim(id, fp, nargs) {
                                    let fast = self.blk();
                                    let general = self.blk();
                                    self.b.ins().brif(v, fast, &[], general, &[]);
                                    self.sw(fast);
                                    let (ok, one) = (self.iconst(I32, 0), self.iconst(I64, 1));
                                    self.ret_with(ok, one, v);
                                    self.sw(general);
                                }
                                let r = self.prim_call(fp, nargs, id, true);
                                self.ret(r);
                            }
                        }
                        // Another procedure: the tail call is returned.
                        self.sw(other);
                    } else if target == u32::MAX {
                        // Unknown callee: jump straight to a compiled
                        // closure that fits (constant native stack).
                        let x = self.mem_ld(0);
                        let slow = self.blk();
                        let fp = self.fpp();
                        let nb = self.native_callee(x, fp, slow);
                        let sr = self.b.import_signature(body_sig());
                        let na = self.iconst(I64, nargs as i64);
                        let zero = self.iconst(I32, 0);
                        let fp = self.fpp();
                        self.b.ins().return_call_indirect(sr, nb, &[fp, na, zero]);
                        self.sw(slow);
                    }
                    if target != u32::MAX {
                        // A compiled target with room for its frame: jump
                        // straight to it (constant native stack).
                        self.known_tail(target, nargs);
                    } else {
                        self.tail_out(target, nargs);
                    }
                }
            }
            I::Recv1 { d, .. } => {
                let n = self.b.use_var(self.nret);
                let bad = self.b.ins().icmp_imm_s(IntCC::NotEqual, n, 1);
                self.values_check(bad, n, 1, pc);
                let v = self.b.use_var(self.rv);
                self.st(d, v);
                fallthrough!();
            }
            I::Recv { f: fs, rest, list } if rest >= DROP_REST => {
                // No rest list: count check, then the values move inline.
                let ds: Vec<S> = f.lists[list as usize].to_vec();
                let n = self.b.use_var(self.nret);
                let bad_cc = if rest == NO_REST { IntCC::NotEqual } else { IntCC::SignedLessThan };
                let bad = self.b.ins().icmp_imm_s(bad_cc, n, ds.len() as i64);
                self.values_check(bad, n, ds.len(), pc);
                for (i, d) in ds.into_iter().enumerate() {
                    let v = if i == 0 { self.b.use_var(self.rv) } else { self.ld(fs + i as S) };
                    self.st(d, v);
                }
                fallthrough!();
            }
            I::Recv { f: fs, rest, list } => {
                let n = self.b.use_var(self.nret);
                // `h::recv` reads every value from the frame.
                let v0 = self.b.use_var(self.rv);
                self.mem_st(fs, v0);
                let fu = self.iconst(I32, fid as i64);
                let (a, r, l) = (
                    self.iconst(I32, fs as i64),
                    self.iconst(I32, rest as i64),
                    self.iconst(I32, list as i64),
                );
                let fpi_v = self.fpi();
                let st = self
                    .call(
                        h::recv as usize,
                        &[I64, I64, I32, I32, I32, I32, I64],
                        Some(I32),
                        &[self.t, fpi_v, fu, a, r, l, n],
                    )
                    .unwrap();
                self.check(st, pc);
                let ds: Vec<S> = f.lists[list as usize].to_vec();
                for d in ds {
                    self.reload_slot(d);
                }
                if rest < DROP_REST {
                    self.reload_slot(rest);
                }
                fallthrough!();
            }
            I::Ret1(s) => {
                let v = self.ld(s);
                let one = self.iconst(I64, 1);
                let r = self.iconst(I32, RETURN as i64);
                self.ret_with(r, one, v);
            }
            I::Ret { list } => {
                let fu = self.iconst(I32, fid as i64);
                let l = self.iconst(I32, list as i64);
                let fpi_v = self.fpi();
                self.call(h::ret_list as usize, &[I64, I64, I32, I32], None, &[self.t, fpi_v, fu, l]);
                let r = self.iconst(I32, RETURN as i64);
                self.ret(r);
            }
            I::Add { d, a, b } | I::Sub { d, a, b } => {
                let sub = matches!(ins, I::Sub { .. });
                let (x, y) = (self.ld(a), self.ld(b));
                let g = self.not_both_fix(x, y);
                self.arith(pc, d, x, y, None, g, sub);
            }
            I::AddImm { d, a, imm } | I::SubImm { d, a, imm } => {
                let sub = matches!(ins, I::SubImm { .. });
                let x = self.ld(a);
                let y = self.iconst(I64, Value::fix(imm).0 as i64);
                let g = self.not_fix(x);
                self.arith(pc, d, x, y, Some(imm), g, sub);
            }
            I::Op1 { d, .. } | I::Op2 { d, .. } | I::OpI { d, .. } => {
                if !self.op_inline(pc, d, ins) {
                    self.generic_op(pc, d);
                }
            }
            I::Set2 { .. } | I::Set3 { .. } | I::SetI { .. } => {
                if !self.set_inline(pc, ins) {
                    self.generic_set(pc);
                }
            }
            I::MakeClosure { d, nfree } => {
                // `object::closure`: no code yet, free variables #f.
                let code = self.iconst(I64, u32::MAX as i64);
                let fv = self.iconst(I64, FALSE.0 as i64);
                let mut fields = vec![code];
                fields.resize(1 + nfree as usize, fv);
                let v = self.new_obj(o::T_CLOSURE, o::F_DEEP, &fields);
                self.st(d, v);
                fallthrough!();
            }
            I::SetCode { c, code: cs } => {
                let (x, y) = (self.ld(c), self.ld(cs));
                self.b.ins().store(mf(), y, x, 8);
                fallthrough!();
            }
            I::MakePairEnv { d } => {
                let fv = self.iconst(I64, FALSE.0 as i64);
                let v = self.new_pair(fv, fv);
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
                let fpi_v = self.fpi();
                let st = self
                    .call(
                        h::prim_call as usize,
                        &[I64, I64, I32, I32, I32, I32],
                        Some(I32),
                        &[self.t, fpi_v, dv, iv, fv, nv],
                    )
                    .unwrap();
                self.check(st, pc);
                self.reload_slot(d);
                fallthrough!();
            }
            I::Throw { idx, list } => {
                let fu = self.iconst(I32, fid as i64);
                let (iv, lv) = (self.iconst(I32, idx as i64), self.iconst(I32, list as i64));
                let fpi_v = self.fpi();
                self.call(
                    h::throw as usize,
                    &[I64, I64, I32, I32, I32],
                    Some(I32),
                    &[self.t, fpi_v, fu, iv, lv],
                );
                self.raise_here(pc);
            }
            I::Prompt { tag, escape, handler } => {
                let tv = self.ld(tag);
                let fu = self.iconst(I32, fid as i64);
                let (ev, hv) = (self.iconst(I32, escape as i64), self.iconst(I32, handler as i64));
                let fpi_v = self.fpi();
                self.call(
                    h::prompt as usize,
                    &[I64, I64, I32, I64, I32, I32],
                    None,
                    &[self.t, fpi_v, fu, tv, ev, hv],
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
                self.cold_call(h::error as usize, &[I64, I32, I64], None, &[self.t, k, z]);
                self.raise_here(pc);
            }
        }
        Ok(())
    }
}
