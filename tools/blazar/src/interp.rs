//! Phase 1B: Fast built-in Blazar interpreter over checked, monomorphized `MonoPlan`.
//!
//! Delivers Go-like <5ms dev turnaround (`blazar run --fast`, `blazar test --fast`)
//! with 100% real thread-backed `Chan<T>`, `scope`/`spawn`, fair blocking `select`,
//! and LIFO `defer`, while inheriting Blazar's full static type & exhaustiveness checks.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicU64 as StdAtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::generics::*;
use crate::impl_trait::{AssignOp, BinOp, SelfMode};

type Waiter = Arc<(Mutex<bool>, Condvar)>;

static INTERP_SELECT_TICK: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
struct ChanInner {
    buf: VecDeque<Value>,
    closed: bool,
    waiters: Vec<Waiter>,
}

#[derive(Clone, Debug)]
pub struct InterpChan {
    cap: usize,
    state: Arc<(Mutex<ChanInner>, Condvar)>,
}

impl PartialEq for InterpChan {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }
}
impl Eq for InterpChan {}

impl InterpChan {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            state: Arc::new((
                Mutex::new(ChanInner {
                    buf: VecDeque::with_capacity(cap.min(1024)),
                    closed: false,
                    waiters: Vec::new(),
                }),
                Condvar::new(),
            )),
        }
    }

    fn notify_waiters(waiters: &[Waiter]) {
        for w in waiters {
            if let Ok(mut ready) = w.0.lock() {
                *ready = true;
                w.1.notify_all();
            }
        }
    }

    pub fn send(&self, val: Value) -> bool {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        while g.buf.len() >= self.cap && !g.closed {
            g = self.state.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        if g.closed {
            return false;
        }
        g.buf.push_back(val);
        let ws = g.waiters.clone();
        self.state.1.notify_all();
        drop(g);
        Self::notify_waiters(&ws);
        true
    }

    pub fn try_send(&self, val: Value) -> bool {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed || g.buf.len() >= self.cap {
            return false;
        }
        g.buf.push_back(val);
        let ws = g.waiters.clone();
        self.state.1.notify_all();
        drop(g);
        Self::notify_waiters(&ws);
        true
    }

    pub fn recv(&self) -> Option<Value> {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        while g.buf.is_empty() && !g.closed {
            g = self.state.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        let item = g.buf.pop_front();
        if item.is_some() {
            self.state.1.notify_all();
        }
        item
    }

    pub fn try_recv(&self) -> Option<Value> {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        let item = g.buf.pop_front();
        if item.is_some() {
            self.state.1.notify_all();
        }
        item
    }

    fn try_recv_select(&self) -> Result<Option<Value>, ()> {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = g.buf.pop_front() {
            self.state.1.notify_all();
            Ok(Some(v))
        } else if g.closed {
            Ok(None)
        } else {
            Err(())
        }
    }

    pub fn close(&self) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.closed = true;
        let ws = g.waiters.clone();
        self.state.1.notify_all();
        drop(g);
        Self::notify_waiters(&ws);
    }

    pub fn len(&self) -> u64 {
        let g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.buf.len() as u64
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_closed(&self) -> bool {
        let g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.closed
    }

    fn register_waiter(&self, w: &Waiter) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        if !g.waiters.iter().any(|x| Arc::ptr_eq(x, w)) {
            g.waiters.push(Arc::clone(w));
        }
    }

    fn unregister_waiter(&self, w: &Waiter) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.waiters.retain(|x| !Arc::ptr_eq(x, w));
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MapKey {
    U64(u64),
    I32(i32),
    I64(i64),
    Bool(bool),
    Str(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnumPayload {
    Unit,
    Tuple(Vec<Value>),
    Struct(BTreeMap<String, Value>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Unit,
    U64(u64),
    I32(i32),
    I64(i64),
    Bool(bool),
    Str(String),
    Bytes(Vec<u8>),
    Tuple(Vec<Value>),
    Vec(Vec<Value>),
    Map(BTreeMap<MapKey, Value>),
    Option(Option<Box<Value>>),
    Result(Result<Box<Value>, Box<Value>>),
    Struct {
        name: String,
        fields: BTreeMap<String, Value>,
    },
    Enum {
        enum_name: String,
        variant: String,
        payload: EnumPayload,
    },
    Chan(InterpChan),
    WaitGroup(InterpWaitGroup),
    AtomicU64(InterpAtomicU64),
}

#[derive(Clone, Debug)]
pub struct InterpWaitGroup {
    state: Arc<(Mutex<u64>, Condvar)>,
}
impl PartialEq for InterpWaitGroup {
    fn eq(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.state, &o.state)
    }
}
impl Eq for InterpWaitGroup {}
impl Default for InterpWaitGroup {
    fn default() -> Self {
        Self::new()
    }
}
impl InterpWaitGroup {
    pub fn new() -> Self {
        Self {
            state: Arc::new((Mutex::new(0), Condvar::new())),
        }
    }
    pub fn add(&self, n: u64) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        *g = g.saturating_add(n);
    }
    pub fn done(&self) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        *g = g.saturating_sub(1);
        if *g == 0 {
            self.state.1.notify_all();
        }
    }
    pub fn wait(&self) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        while *g > 0 {
            g = self.state.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

#[derive(Clone, Debug)]
pub struct InterpAtomicU64 {
    inner: Arc<StdAtomicU64>,
}
impl PartialEq for InterpAtomicU64 {
    fn eq(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &o.inner)
    }
}
impl Eq for InterpAtomicU64 {}
impl InterpAtomicU64 {
    pub fn new(v: u64) -> Self {
        Self {
            inner: Arc::new(StdAtomicU64::new(v)),
        }
    }
    pub fn load(&self) -> u64 {
        self.inner.load(Ordering::SeqCst)
    }
    pub fn store(&self, v: u64) {
        self.inner.store(v, Ordering::SeqCst);
    }
    pub fn add(&self, d: u64) -> u64 {
        self.inner.fetch_add(d, Ordering::SeqCst).wrapping_add(d)
    }
    pub fn sub(&self, d: u64) -> u64 {
        self.inner.fetch_sub(d, Ordering::SeqCst).wrapping_sub(d)
    }
    pub fn cas(&self, exp: u64, nv: u64) -> bool {
        self.inner
            .compare_exchange(exp, nv, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Unit => write!(f, "()"),
            Value::U64(v) => write!(f, "{v}"),
            Value::I32(v) => write!(f, "{v}"),
            Value::I64(v) => write!(f, "{v}"),
            Value::Bool(v) => write!(f, "{v}"),
            Value::Str(s) => write!(f, "{s:?}"),
            Value::Bytes(b) => write!(f, "{b:?}"),
            Value::Tuple(es) => {
                write!(f, "(")?;
                for (i, e) in es.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{e}")?;
                }
                write!(f, ")")
            }
            Value::Vec(es) => {
                write!(f, "[")?;
                for (i, e) in es.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{e}")?;
                }
                write!(f, "]")
            }
            Value::Map(m) => write!(f, "{m:?}"),
            Value::Option(Some(v)) => write!(f, "Some({v})"),
            Value::Option(None) => write!(f, "None"),
            Value::Result(Ok(v)) => write!(f, "Ok({v})"),
            Value::Result(Err(v)) => write!(f, "Err({v})"),
            Value::Struct { name, fields } => write!(f, "{name} {fields:?}"),
            Value::Enum {
                variant, payload, ..
            } => match payload {
                EnumPayload::Unit => write!(f, "{variant}"),
                EnumPayload::Tuple(ts) => write!(f, "{variant}({ts:?})"),
                EnumPayload::Struct(fs) => write!(f, "{variant} {fs:?}"),
            },
            Value::Chan(c) => write!(f, "Chan(len={}, closed={})", c.len(), c.is_closed()),
            Value::WaitGroup(_) => write!(f, "WaitGroup"),
            Value::AtomicU64(a) => write!(f, "AtomicU64({})", a.load()),
        }
    }
}

impl Value {
    fn to_map_key(&self) -> Result<MapKey, String> {
        match self {
            Value::U64(v) => Ok(MapKey::U64(*v)),
            Value::I32(v) => Ok(MapKey::I32(*v)),
            Value::I64(v) => Ok(MapKey::I64(*v)),
            Value::Bool(v) => Ok(MapKey::Bool(*v)),
            Value::Str(s) => Ok(MapKey::Str(s.clone())),
            other => Err(format!("unsupported Map key at runtime: {other}")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct InterpOutput {
    pub stdout: Vec<String>,
    pub return_val: Value,
}

#[derive(Debug, Clone)]
pub struct TestRunResult {
    pub name: String,
    pub passed: bool,
    pub error: Option<String>,
    pub duration_us: u128,
    pub stdout: Vec<String>,
}

enum Flow {
    None,
    Return(Value),
    Break,
    Continue,
}

#[derive(Clone, Default)]
struct Env {
    frames: Vec<HashMap<String, Value>>,
}

impl Env {
    fn new() -> Self {
        Self {
            frames: vec![HashMap::new()],
        }
    }
    fn push(&mut self) {
        self.frames.push(HashMap::new());
    }
    fn pop(&mut self) {
        self.frames.pop();
    }
    fn define(&mut self, name: String, val: Value) {
        if let Some(top) = self.frames.last_mut() {
            top.insert(name, val);
        }
    }
    fn get(&self, name: &str) -> Option<&Value> {
        for f in self.frames.iter().rev() {
            if let Some(v) = f.get(name) {
                return Some(v);
            }
        }
        None
    }
    fn get_mut(&mut self, name: &str) -> Option<&mut Value> {
        for f in self.frames.iter_mut().rev() {
            if let Some(v) = f.get_mut(name) {
                return Some(v);
            }
        }
        None
    }
    fn snapshot_captures(&self, names: &[(String, GType)]) -> Env {
        let mut out = Env::new();
        for (n, _) in names {
            if let Some(v) = self.get(n) {
                out.define(n.clone(), v.clone());
            }
        }
        out
    }
}

struct Runtime<'a> {
    fns: HashMap<&'a str, &'a MonoFn>,
    impls: HashMap<(String, String), &'a MonoImplMethod>,
    stdout: Arc<Mutex<Vec<String>>>,
    live_print: bool,
}

impl<'a> Runtime<'a> {
    fn new(mono: &'a MonoPlan, live_print: bool) -> Self {
        let mut fns = HashMap::new();
        for f in &mono.functions {
            fns.insert(f.mangled_name.as_str(), f);
        }
        let mut impls = HashMap::new();
        for imp in &mono.impls {
            let tkey = imp.target.mangle();
            for m in &imp.methods {
                impls.insert((format!("{tkey}::{}", imp.trait_name), m.name.clone()), m);
            }
        }
        Self {
            fns,
            impls,
            stdout: Arc::new(Mutex::new(Vec::new())),
            live_print,
        }
    }

    fn call_fn(&self, name: &str, args: Vec<Value>) -> Result<Value, String> {
        let f = self
            .fns
            .get(name)
            .ok_or_else(|| format!("unknown function `{name}`"))?;
        if f.params.len() != args.len() {
            return Err(format!(
                "function `{name}` expects {} args, got {}",
                f.params.len(),
                args.len()
            ));
        }
        let mut env = Env::new();
        for (p, a) in f.params.iter().zip(args) {
            env.define(p.name.clone(), a);
        }
        let (val, flow) = self.eval_block(&f.body, &mut env, None)?;
        Ok(match flow {
            Flow::Return(v) => v,
            _ => val,
        })
    }

    fn eval_block<'s, 'e>(
        &'e self,
        block: &'e GBlock,
        env: &mut Env,
        scope: Option<(&'s std::thread::Scope<'s, 'e>, &'e Mutex<Option<String>>)>,
    ) -> Result<(Value, Flow), String> {
        env.push();
        let mut defers: Vec<&'e GBlock> = Vec::new();
        let mut flow = Flow::None;
        let mut result: Result<Value, String> = Ok(Value::Unit);

        for s in &block.stmts {
            if let GStmtKind::Defer(dblock) = &s.kind {
                defers.push(dblock);
                continue;
            }
            match self.eval_stmt(s, env, scope) {
                Ok(Flow::None) => {}
                Ok(f) => {
                    flow = f;
                    break;
                }
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        if result.is_ok()
            && matches!(flow, Flow::None)
            && let Some(tail) = &block.tail
        {
            result = self.eval_expr(tail, env);
        }
        for d in defers.into_iter().rev() {
            let _ = self.eval_block(d, env, scope);
        }
        env.pop();
        result.map(|v| (v, flow))
    }

    fn eval_stmt<'s, 'e>(
        &'e self,
        stmt: &'e GStmt,
        env: &mut Env,
        scope: Option<(&'s std::thread::Scope<'s, 'e>, &'e Mutex<Option<String>>)>,
    ) -> Result<Flow, String> {
        match &stmt.kind {
            GStmtKind::Let { name, init, .. } => {
                let v = self.eval_expr(init, env)?;
                env.define(name.clone(), v);
                Ok(Flow::None)
            }
            GStmtKind::Assign {
                target,
                field,
                op,
                value,
            } => {
                let rhs = self.eval_expr(value, env)?;
                let slot = env
                    .get_mut(target)
                    .ok_or_else(|| format!("unknown variable `{target}`"))?;
                let target_slot = if let Some(fname) = field {
                    match slot {
                        Value::Struct { fields, .. } => fields
                            .get_mut(fname)
                            .ok_or_else(|| format!("unknown field `{fname}`"))?,
                        _ => return Err(format!("cannot assign field `{fname}` on non-struct")),
                    }
                } else {
                    slot
                };
                match op {
                    AssignOp::Set => *target_slot = rhs,
                    AssignOp::AddAssign => {
                        *target_slot = eval_binop(BinOp::Add, target_slot.clone(), rhs)?
                    }
                    AssignOp::SubAssign => {
                        *target_slot = eval_binop(BinOp::Sub, target_slot.clone(), rhs)?
                    }
                }
                Ok(Flow::None)
            }
            GStmtKind::Expr(e) => {
                let _ = self.eval_expr(e, env)?;
                Ok(Flow::None)
            }
            GStmtKind::Return(opt) => {
                let v = if let Some(e) = opt {
                    self.eval_expr(e, env)?
                } else {
                    Value::Unit
                };
                Ok(Flow::Return(v))
            }
            GStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                if self.eval_expr(cond, env)? == Value::Bool(true) {
                    Ok(self.eval_block(then_branch, env, scope)?.1)
                } else if let Some(eb) = else_branch {
                    Ok(self.eval_block(eb, env, scope)?.1)
                } else {
                    Ok(Flow::None)
                }
            }
            GStmtKind::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let sv = self.eval_expr(start, env)?;
                let ev = self.eval_expr(end, env)?;
                let iters: Vec<Value> = match (sv, ev) {
                    (Value::U64(a), Value::U64(b)) => (a..b).map(Value::U64).collect(),
                    (Value::I32(a), Value::I32(b)) => (a..b).map(Value::I32).collect(),
                    (Value::I64(a), Value::I64(b)) => (a..b).map(Value::I64).collect(),
                    _ => return Err("for range expects matching integer bounds".into()),
                };
                for val in iters {
                    env.push();
                    env.define(var.clone(), val);
                    let (_, fl) = self.eval_block(body, env, scope)?;
                    env.pop();
                    match fl {
                        Flow::None | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                }
                Ok(Flow::None)
            }
            GStmtKind::While { cond, body } => {
                while self.eval_expr(cond, env)? == Value::Bool(true) {
                    let (_, fl) = self.eval_block(body, env, scope)?;
                    match fl {
                        Flow::None | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                }
                Ok(Flow::None)
            }
            GStmtKind::Break => Ok(Flow::Break),
            GStmtKind::Continue => Ok(Flow::Continue),
            GStmtKind::Defer(_) => Ok(Flow::None),
            GStmtKind::Scope(body) => {
                let err_slot: Mutex<Option<String>> = Mutex::new(None);
                let res_flow = std::thread::scope(|s| -> Result<Flow, String> {
                    let (_, fl) = self.eval_block(body, env, Some((s, &err_slot)))?;
                    Ok(fl)
                })?;
                if let Some(e) = err_slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
                    return Err(e);
                }
                Ok(res_flow)
            }
            GStmtKind::Spawn { body, captures } => {
                let (s, err_slot) =
                    scope.ok_or_else(|| "`spawn` executed outside `scope`".to_string())?;
                let mut cap_env = env.snapshot_captures(captures);
                let rt = self;
                let blk: &'e GBlock = body;
                s.spawn(move || {
                    if let Err(e) = rt.eval_block(blk, &mut cap_env, None) {
                        let mut g = err_slot.lock().unwrap_or_else(|e| e.into_inner());
                        if g.is_none() {
                            *g = Some(e);
                        }
                    }
                });
                Ok(Flow::None)
            }
            GStmtKind::Select { arms } => self.eval_select(arms, env, scope),
            GStmtKind::Assert { cond } => {
                if self.eval_expr(cond, env)? != Value::Bool(true) {
                    return Err(format!("assertion failed at line {}", stmt.line));
                }
                Ok(Flow::None)
            }
            GStmtKind::AssertEq { left, right } => {
                let l = self.eval_expr(left, env)?;
                let r = self.eval_expr(right, env)?;
                if l != r {
                    return Err(format!(
                        "assertion failed at line {}: left `{l}` != right `{r}`",
                        stmt.line
                    ));
                }
                Ok(Flow::None)
            }
            GStmtKind::Println(e) => {
                let line = format!("{}", self.eval_expr(e, env)?);
                if self.live_print {
                    println!("{line}");
                }
                self.stdout
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(line);
                Ok(Flow::None)
            }
        }
    }

    fn eval_select<'s, 'e>(
        &'e self,
        arms: &'e [GSelectArm],
        env: &mut Env,
        scope: Option<(&'s std::thread::Scope<'s, 'e>, &'e Mutex<Option<String>>)>,
    ) -> Result<Flow, String> {
        let mut recvs: Vec<(InterpChan, Option<&str>, &'e GBlock)> = Vec::new();
        let mut timeout_arm: Option<(Duration, &'e GBlock)> = None;
        let mut default_arm: Option<&'e GBlock> = None;

        for arm in arms {
            match arm {
                GSelectArm::Recv {
                    chan,
                    binding,
                    body,
                    ..
                } => {
                    let Value::Chan(ch) = self.eval_expr(chan, env)? else {
                        return Err("select recv expects Chan".into());
                    };
                    recvs.push((ch, binding.as_deref(), body));
                }
                GSelectArm::Timeout { ms, body, .. } => {
                    let Value::U64(m) = self.eval_expr(ms, env)? else {
                        return Err("select timeout expects u64".into());
                    };
                    timeout_arm = Some((Duration::from_millis(m), body));
                }
                GSelectArm::Default { body, .. } => default_arm = Some(body),
            }
        }
        let n = recvs.len();
        if n == 0 {
            if let Some((d, body)) = timeout_arm {
                if !d.is_zero() {
                    std::thread::sleep(d);
                }
                return Ok(self.eval_block(body, env, scope)?.1);
            }
            if let Some(body) = default_arm {
                return Ok(self.eval_block(body, env, scope)?.1);
            }
            return Ok(Flow::None);
        }
        let start = INTERP_SELECT_TICK.fetch_add(1, Ordering::Relaxed) % n;
        let deadline = timeout_arm.as_ref().map(|(d, _)| Instant::now() + *d);
        let waiter: Option<Waiter> = if default_arm.is_none() {
            let w: Waiter = Arc::new((Mutex::new(false), Condvar::new()));
            for (ch, _, _) in &recvs {
                ch.register_waiter(&w);
            }
            Some(w)
        } else {
            None
        };

        let chosen = loop {
            let mut found = None;
            for step in 0..n {
                let idx = (start + step) % n;
                if let Ok(opt_val) = recvs[idx].0.try_recv_select() {
                    found = Some((idx, opt_val));
                    break;
                }
            }
            if let Some(hit) = found {
                break Some(hit);
            }
            if default_arm.is_some() {
                break None;
            }
            if let Some(dl) = deadline {
                let now = Instant::now();
                if now >= dl {
                    break None;
                }
                let w = waiter.as_ref().unwrap();
                let mut g = w.0.lock().unwrap_or_else(|e| e.into_inner());
                if !*g {
                    let (ng, _) =
                        w.1.wait_timeout(g, dl.saturating_duration_since(now))
                            .unwrap_or_else(|e| e.into_inner());
                    g = ng;
                }
                *g = false;
            } else {
                let w = waiter.as_ref().unwrap();
                let mut g = w.0.lock().unwrap_or_else(|e| e.into_inner());
                if !*g {
                    g = w.1.wait(g).unwrap_or_else(|e| e.into_inner());
                }
                *g = false;
            }
        };
        if let Some(w) = &waiter {
            for (ch, _, _) in &recvs {
                ch.unregister_waiter(w);
            }
        }
        if let Some((idx, opt_val)) = chosen {
            let (_, binding, body) = &recvs[idx];
            env.push();
            if let Some(b) = binding {
                env.define((*b).to_string(), Value::Option(opt_val.map(Box::new)));
            }
            let fl = self.eval_block(body, env, scope)?.1;
            env.pop();
            Ok(fl)
        } else if let Some(body) = default_arm {
            Ok(self.eval_block(body, env, scope)?.1)
        } else if let Some((_, body)) = timeout_arm {
            Ok(self.eval_block(body, env, scope)?.1)
        } else {
            Ok(Flow::None)
        }
    }

    fn eval_expr(&self, expr: &GExpr, env: &mut Env) -> Result<Value, String> {
        match &expr.kind {
            GExprKind::Int(v) => Ok(Value::U64(*v)),
            GExprKind::TypedInt { value, ty } => match ty {
                GType::I32 => Ok(Value::I32(*value as i32)),
                GType::I64 => Ok(Value::I64(*value as i64)),
                _ => Ok(Value::U64(*value as u64)),
            },
            GExprKind::Bool(b) => Ok(Value::Bool(*b)),
            GExprKind::Str(s) | GExprKind::StringFrom(s) => Ok(Value::Str(s.clone())),
            GExprKind::StringNew => Ok(Value::Str(String::new())),
            GExprKind::Unit => Ok(Value::Unit),
            GExprKind::Var(n) => env
                .get(n)
                .cloned()
                .ok_or_else(|| format!("unknown variable `{n}`")),
            GExprKind::SelfVal => env
                .get("self")
                .cloned()
                .ok_or_else(|| "missing `self`".into()),
            GExprKind::FieldAccess { base, field } => match self.eval_expr(base, env)? {
                Value::Struct { fields, .. } => fields
                    .get(field)
                    .cloned()
                    .ok_or_else(|| format!("unknown field `{field}`")),
                Value::Tuple(es) => {
                    let idx: usize = field
                        .parse()
                        .map_err(|_| format!("invalid tuple field `{field}`"))?;
                    es.get(idx)
                        .cloned()
                        .ok_or_else(|| format!("tuple index {idx} out of bounds"))
                }
                b => Err(format!("cannot access field `{field}` on `{b}`")),
            },
            GExprKind::BinOp { op, left, right } => {
                if *op == BinOp::And {
                    return if self.eval_expr(left, env)? == Value::Bool(false) {
                        Ok(Value::Bool(false))
                    } else {
                        self.eval_expr(right, env)
                    };
                }
                if *op == BinOp::Or {
                    return if self.eval_expr(left, env)? == Value::Bool(true) {
                        Ok(Value::Bool(true))
                    } else {
                        self.eval_expr(right, env)
                    };
                }
                let l = self.eval_expr(left, env)?;
                let r = self.eval_expr(right, env)?;
                eval_binop(*op, l, r)
            }
            GExprKind::UnaryNot(e) => match self.eval_expr(e, env)? {
                Value::Bool(b) => Ok(Value::Bool(!b)),
                other => Err(format!("unary `!` expects bool, got {other}")),
            },
            GExprKind::UnaryNeg(e) => match self.eval_expr(e, env)? {
                Value::I32(v) => v
                    .checked_neg()
                    .map(Value::I32)
                    .ok_or_else(|| "i32 neg overflow".into()),
                Value::I64(v) => v
                    .checked_neg()
                    .map(Value::I64)
                    .ok_or_else(|| "i64 neg overflow".into()),
                other => Err(format!("unary `-` expects signed int, got {other}")),
            },
            GExprKind::Cast { expr: e, target } => eval_cast(self.eval_expr(e, env)?, target),
            GExprKind::VecNew(_) => Ok(Value::Vec(Vec::new())),
            GExprKind::VecWithCapacity(_, cap) => {
                let Value::U64(c) = self.eval_expr(cap, env)? else {
                    return Err("capacity must be u64".into());
                };
                Ok(Value::Vec(Vec::with_capacity((c as usize).min(1_048_576))))
            }
            GExprKind::SaturatingRangeCap { start, end, stride } => {
                let sv = int_as_i128(&self.eval_expr(start, env)?)?;
                let ev = int_as_i128(&self.eval_expr(end, env)?)?;
                let span = u64::try_from(ev.saturating_sub(sv)).unwrap_or(0);
                Ok(Value::U64(span.saturating_mul(*stride).min(1_048_576)))
            }
            GExprKind::MapNew(_) => Ok(Value::Map(BTreeMap::new())),
            GExprKind::BytesNew => Ok(Value::Bytes(Vec::new())),
            GExprKind::BytesWithCapacity(cap) => {
                let Value::U64(c) = self.eval_expr(cap, env)? else {
                    return Err("capacity must be u64".into());
                };
                Ok(Value::Bytes(Vec::with_capacity(
                    (c as usize).min(1_048_576),
                )))
            }
            GExprKind::WaitGroupNew => Ok(Value::WaitGroup(InterpWaitGroup::new())),
            GExprKind::AtomicU64New(init) => {
                let Value::U64(v) = self.eval_expr(init, env)? else {
                    return Err("AtomicU64::new expects u64".into());
                };
                Ok(Value::AtomicU64(InterpAtomicU64::new(v)))
            }
            GExprKind::ChanNew(_, cap) => {
                let Value::U64(c) = self.eval_expr(cap, env)? else {
                    return Err("Chan::new capacity must be u64".into());
                };
                Ok(Value::Chan(InterpChan::new(c as usize)))
            }
            GExprKind::SomeVal(v) => Ok(Value::Option(Some(Box::new(self.eval_expr(v, env)?)))),
            GExprKind::NoneVal(_) => Ok(Value::Option(None)),
            GExprKind::OkVal(v) => Ok(Value::Result(Ok(Box::new(self.eval_expr(v, env)?)))),
            GExprKind::ErrVal(v) => Ok(Value::Result(Err(Box::new(self.eval_expr(v, env)?)))),
            GExprKind::Tuple(es) => {
                let mut out = Vec::with_capacity(es.len());
                for e in es {
                    out.push(self.eval_expr(e, env)?);
                }
                Ok(Value::Tuple(out))
            }
            GExprKind::StructLit { name, fields, .. } => {
                let mut map = BTreeMap::new();
                for (fnm, fe) in fields {
                    map.insert(fnm.clone(), self.eval_expr(fe, env)?);
                }
                Ok(Value::Struct {
                    name: name.clone(),
                    fields: map,
                })
            }
            GExprKind::EnumLit {
                enum_name,
                variant,
                payload,
                ..
            } => {
                let p = match payload {
                    GEnumLitPayload::Unit => EnumPayload::Unit,
                    GEnumLitPayload::Tuple(es) => {
                        let mut vs = Vec::with_capacity(es.len());
                        for e in es {
                            vs.push(self.eval_expr(e, env)?);
                        }
                        EnumPayload::Tuple(vs)
                    }
                    GEnumLitPayload::Struct(fs) => {
                        let mut m = BTreeMap::new();
                        for (fnm, fe) in fs {
                            m.insert(fnm.clone(), self.eval_expr(fe, env)?);
                        }
                        EnumPayload::Struct(m)
                    }
                };
                Ok(Value::Enum {
                    enum_name: enum_name.clone(),
                    variant: variant.clone(),
                    payload: p,
                })
            }
            GExprKind::Match { scrutinee, arms } => {
                let sv = self.eval_expr(scrutinee, env)?;
                for arm in arms {
                    let mut bindings = Vec::new();
                    if match_pattern(&arm.pattern, &sv, &mut bindings) {
                        env.push();
                        for (bn, bv) in bindings {
                            env.define(bn, bv);
                        }
                        let res = self.eval_expr(&arm.body, env);
                        env.pop();
                        return res;
                    }
                }
                Err(format!("non-exhaustive match at line {}", expr.line))
            }
            GExprKind::Block(blk) => {
                let (v, fl) = self.eval_block(blk, env, None)?;
                Ok(match fl {
                    Flow::Return(rv) => rv,
                    _ => v,
                })
            }
            GExprKind::Call { callee, args, .. } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval_expr(a, env)?);
                }
                self.call_fn(callee, vals)
            }
            GExprKind::StdCall { module, func, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval_expr(a, env)?);
                }
                crate::stdlib::eval_std_call(module, func, &vals)
            }
            GExprKind::MethodCall {
                recv,
                method,
                args,
                resolved_trait,
                builtin,
            } => self.eval_method_call(recv, method, args, resolved_trait.as_ref(), *builtin, env),
            GExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                if self.eval_expr(cond, env)? == Value::Bool(true) {
                    Ok(self.eval_block(then_branch, env, None)?.0)
                } else if let Some(eb) = else_branch {
                    Ok(self.eval_block(eb, env, None)?.0)
                } else {
                    Ok(Value::Unit)
                }
            }
        }
    }

    fn eval_method_call(
        &self,
        recv: &GExpr,
        method: &str,
        args: &[GExpr],
        resolved_trait: Option<&(GType, String, SelfMode)>,
        builtin: Option<BuiltinMethod>,
        env: &mut Env,
    ) -> Result<Value, String> {
        let mut arg_vals = Vec::with_capacity(args.len());
        for a in args {
            arg_vals.push(self.eval_expr(a, env)?);
        }

        if let Some((target_ty, trait_name, self_mode)) = resolved_trait {
            let key = (
                format!("{}::{trait_name}", target_ty.mangle()),
                method.to_string(),
            );
            let m = self
                .impls
                .get(&key)
                .ok_or_else(|| format!("missing impl method `{}`", key.1))?;
            let recv_val = self.eval_expr(recv, env)?;
            let mut menv = Env::new();
            menv.define("self".into(), recv_val);
            for ((pn, _), av) in m.params.iter().zip(arg_vals) {
                menv.define(pn.clone(), av);
            }
            let (val, flow) = self.eval_block(&m.body, &mut menv, None)?;
            if *self_mode == SelfMode::MutRef
                && let Some(updated_self) = menv.get("self").cloned()
            {
                write_back_place(recv, updated_self, env);
            }
            return Ok(match flow {
                Flow::Return(v) => v,
                _ => val,
            });
        }

        let mut recv_val = self.eval_expr(recv, env)?;
        let (res, mutated) = eval_builtin_method(&mut recv_val, method, arg_vals, builtin)?;
        if mutated {
            write_back_place(recv, recv_val, env);
        }
        Ok(res)
    }
}

fn write_back_place(place: &GExpr, val: Value, env: &mut Env) {
    match &place.kind {
        GExprKind::Var(n) => {
            if let Some(slot) = env.get_mut(n) {
                *slot = val;
            }
        }
        GExprKind::SelfVal => {
            if let Some(slot) = env.get_mut("self") {
                *slot = val;
            }
        }
        GExprKind::FieldAccess { base, field } => {
            let target = match &base.kind {
                GExprKind::Var(n) => Some(n.as_str()),
                GExprKind::SelfVal => Some("self"),
                _ => None,
            };
            if let Some(n) = target
                && let Some(Value::Struct { fields, .. }) = env.get_mut(n)
            {
                fields.insert(field.clone(), val);
            }
        }
        _ => {}
    }
}

fn eval_builtin_method(
    recv: &mut Value,
    method: &str,
    mut args: Vec<Value>,
    builtin: Option<BuiltinMethod>,
) -> Result<(Value, bool), String> {
    if let Value::WaitGroup(wg) = recv {
        return Ok(match builtin.unwrap_or(BuiltinMethod::Plain) {
            BuiltinMethod::WgAdd => {
                let Value::U64(n) = args[0] else {
                    return Err("WaitGroup::add expects u64".into());
                };
                wg.add(n);
                (Value::Unit, false)
            }
            BuiltinMethod::WgDone => {
                wg.done();
                (Value::Unit, false)
            }
            BuiltinMethod::WgWait => {
                wg.wait();
                (Value::Unit, false)
            }
            BuiltinMethod::WgClone => (Value::WaitGroup(wg.clone()), false),
            _ => return Err(format!("unknown WaitGroup method `{method}`")),
        });
    }
    if let Value::AtomicU64(at) = recv {
        return Ok(match builtin.unwrap_or(BuiltinMethod::Plain) {
            BuiltinMethod::AtomicLoad => (Value::U64(at.load()), false),
            BuiltinMethod::AtomicStore => {
                let Value::U64(v) = args[0] else {
                    return Err("AtomicU64::store expects u64".into());
                };
                at.store(v);
                (Value::Unit, false)
            }
            BuiltinMethod::AtomicAdd => {
                let Value::U64(d) = args[0] else {
                    return Err("AtomicU64::add expects u64".into());
                };
                (Value::U64(at.add(d)), false)
            }
            BuiltinMethod::AtomicSub => {
                let Value::U64(d) = args[0] else {
                    return Err("AtomicU64::sub expects u64".into());
                };
                (Value::U64(at.sub(d)), false)
            }
            BuiltinMethod::AtomicCas => {
                let (Value::U64(e), Value::U64(nv)) = (&args[0], &args[1]) else {
                    return Err("AtomicU64::cas expects (u64, u64)".into());
                };
                (Value::Bool(at.cas(*e, *nv)), false)
            }
            BuiltinMethod::AtomicClone => (Value::AtomicU64(at.clone()), false),
            _ => return Err(format!("unknown AtomicU64 method `{method}`")),
        });
    }
    if let Value::Chan(ch) = recv {
        return Ok(match builtin.unwrap_or(BuiltinMethod::Plain) {
            BuiltinMethod::ChanSend => (Value::Bool(ch.send(args.remove(0))), false),
            BuiltinMethod::ChanTrySend => (Value::Bool(ch.try_send(args.remove(0))), false),
            BuiltinMethod::ChanRecv => (Value::Option(ch.recv().map(Box::new)), false),
            BuiltinMethod::ChanTryRecv => (Value::Option(ch.try_recv().map(Box::new)), false),
            BuiltinMethod::ChanClose => {
                ch.close();
                (Value::Unit, false)
            }
            BuiltinMethod::ChanLen => (Value::U64(ch.len()), false),
            BuiltinMethod::ChanIsClosed => (Value::Bool(ch.is_closed()), false),
            BuiltinMethod::ChanClone => (Value::Chan(ch.clone()), false),
            _ => return Err(format!("unknown Chan method `{method}`")),
        });
    }
    match recv {
        Value::Vec(v) => match method {
            "len" => Ok((Value::U64(v.len() as u64), false)),
            "capacity" => Ok((Value::U64(v.capacity() as u64), false)),
            "is_empty" => Ok((Value::Bool(v.is_empty()), false)),
            "push" => {
                v.push(args.remove(0));
                Ok((Value::Unit, true))
            }
            "pop" => Ok((Value::Option(v.pop().map(Box::new)), true)),
            "get" => {
                let Value::U64(i) = args[0] else {
                    return Err("Vec::get expects u64".into());
                };
                Ok((
                    Value::Option(v.get(i as usize).cloned().map(Box::new)),
                    false,
                ))
            }
            "reserve" => {
                let Value::U64(n) = args[0] else {
                    return Err("Vec::reserve expects u64".into());
                };
                v.reserve((n as usize).min(1_048_576));
                Ok((Value::Unit, true))
            }
            "clear" => {
                v.clear();
                Ok((Value::Unit, true))
            }
            _ => Err(format!("unknown Vec method `{method}`")),
        },
        Value::Map(m) => match method {
            "len" => Ok((Value::U64(m.len() as u64), false)),
            "is_empty" => Ok((Value::Bool(m.is_empty()), false)),
            "insert" => {
                let k = args[0].to_map_key()?;
                Ok((
                    Value::Option(m.insert(k, args.remove(1)).map(Box::new)),
                    true,
                ))
            }
            "get" => {
                let k = args[0].to_map_key()?;
                Ok((Value::Option(m.get(&k).cloned().map(Box::new)), false))
            }
            "remove" => {
                let k = args[0].to_map_key()?;
                Ok((Value::Option(m.remove(&k).map(Box::new)), true))
            }
            "contains_key" => {
                let k = args[0].to_map_key()?;
                Ok((Value::Bool(m.contains_key(&k)), false))
            }
            "clear" => {
                m.clear();
                Ok((Value::Unit, true))
            }
            _ => Err(format!("unknown Map method `{method}`")),
        },
        Value::Bytes(b) => match method {
            "len" => Ok((Value::U64(b.len() as u64), false)),
            "capacity" => Ok((Value::U64(b.capacity() as u64), false)),
            "is_empty" => Ok((Value::Bool(b.is_empty()), false)),
            "push_byte" => {
                let Value::U64(byte) = args[0] else {
                    return Err("push_byte expects u64".into());
                };
                b.push(u8::try_from(byte).map_err(|_| "byte out of range")?);
                Ok((Value::Unit, true))
            }
            "extend_str" => {
                let Value::Str(s) = &args[0] else {
                    return Err("extend_str expects str".into());
                };
                b.extend_from_slice(s.as_bytes());
                Ok((Value::Unit, true))
            }
            "get_byte" => {
                let Value::U64(i) = args[0] else {
                    return Err("get_byte expects u64".into());
                };
                Ok((
                    Value::Option(
                        b.get(i as usize)
                            .map(|x| Box::new(Value::U64(u64::from(*x)))),
                    ),
                    false,
                ))
            }
            "to_ascii_lowercase" => Ok((Value::Bytes(b.to_ascii_lowercase()), false)),
            "contains" => {
                let Value::Str(s) = &args[0] else {
                    return Err("contains expects str".into());
                };
                let pat = s.as_bytes();
                Ok((
                    Value::Bool(pat.is_empty() || b.windows(pat.len()).any(|w| w == pat)),
                    false,
                ))
            }
            "starts_with" => {
                let Value::Str(s) = &args[0] else {
                    return Err("starts_with expects str".into());
                };
                Ok((Value::Bool(b.starts_with(s.as_bytes())), false))
            }
            "ends_with" => {
                let Value::Str(s) = &args[0] else {
                    return Err("ends_with expects str".into());
                };
                Ok((Value::Bool(b.ends_with(s.as_bytes())), false))
            }
            "clear" => {
                b.clear();
                Ok((Value::Unit, true))
            }
            _ => Err(format!("unknown Bytes method `{method}`")),
        },
        Value::Str(s) => match method {
            "len" => Ok((Value::U64(s.len() as u64), false)),
            "is_empty" => Ok((Value::Bool(s.is_empty()), false)),
            "contains" => {
                let Value::Str(p) = &args[0] else {
                    return Err("contains expects str".into());
                };
                Ok((Value::Bool(s.contains(p.as_str())), false))
            }
            "starts_with" => {
                let Value::Str(p) = &args[0] else {
                    return Err("starts_with expects str".into());
                };
                Ok((Value::Bool(s.starts_with(p.as_str())), false))
            }
            "ends_with" => {
                let Value::Str(p) = &args[0] else {
                    return Err("ends_with expects str".into());
                };
                Ok((Value::Bool(s.ends_with(p.as_str())), false))
            }
            "to_ascii_lowercase" => Ok((Value::Str(s.to_ascii_lowercase()), false)),
            "as_bytes" => Ok((Value::Bytes(s.as_bytes().to_vec()), false)),
            "trim" => Ok((Value::Str(s.trim().to_string()), false)),
            "eq_ignore_ascii_case" => {
                let Value::Str(p) = &args[0] else {
                    return Err("eq_ignore_ascii_case expects str".into());
                };
                Ok((Value::Bool(s.eq_ignore_ascii_case(p)), false))
            }
            "to_string" => Ok((Value::Str(s.clone()), false)),
            "push_str" => {
                let Value::Str(p) = &args[0] else {
                    return Err("push_str expects str".into());
                };
                s.push_str(p);
                Ok((Value::Unit, true))
            }
            _ => Err(format!("unknown String/str method `{method}`")),
        },
        Value::Option(opt) => match method {
            "is_some" => Ok((Value::Bool(opt.is_some()), false)),
            "is_none" => Ok((Value::Bool(opt.is_none()), false)),
            "unwrap_or" => Ok((
                opt.as_deref().cloned().unwrap_or_else(|| args.remove(0)),
                false,
            )),
            _ => Err(format!("unknown Option method `{method}`")),
        },
        Value::Result(res) => match method {
            "is_ok" => Ok((Value::Bool(res.is_ok()), false)),
            "is_err" => Ok((Value::Bool(res.is_err()), false)),
            "unwrap_or" => Ok((
                res.as_ref()
                    .map(|v| (**v).clone())
                    .unwrap_or_else(|_| args.remove(0)),
                false,
            )),
            _ => Err(format!("unknown Result method `{method}`")),
        },
        Value::U64(n) => eval_int_method_u64(*n, method, args),
        Value::I32(n) => eval_int_method_i32(*n, method, args),
        Value::I64(n) => eval_int_method_i64(*n, method, args),
        other => Err(format!("no method `{method}` on `{other}`")),
    }
}

fn eval_int_method_u64(n: u64, method: &str, args: Vec<Value>) -> Result<(Value, bool), String> {
    match method {
        "saturating_add" => {
            let Value::U64(r) = args[0] else {
                return Err("u64 expected".into());
            };
            Ok((Value::U64(n.saturating_add(r)), false))
        }
        "saturating_sub" => {
            let Value::U64(r) = args[0] else {
                return Err("u64 expected".into());
            };
            Ok((Value::U64(n.saturating_sub(r)), false))
        }
        "checked_add" => {
            let Value::U64(r) = args[0] else {
                return Err("u64 expected".into());
            };
            Ok((
                Value::Option(n.checked_add(r).map(|x| Box::new(Value::U64(x)))),
                false,
            ))
        }
        "checked_sub" => {
            let Value::U64(r) = args[0] else {
                return Err("u64 expected".into());
            };
            Ok((
                Value::Option(n.checked_sub(r).map(|x| Box::new(Value::U64(x)))),
                false,
            ))
        }
        "try_to_i32" => Ok((
            Value::Option(i32::try_from(n).ok().map(|x| Box::new(Value::I32(x)))),
            false,
        )),
        "try_to_i64" => Ok((
            Value::Option(i64::try_from(n).ok().map(|x| Box::new(Value::I64(x)))),
            false,
        )),
        "try_to_u64" => Ok((Value::Option(Some(Box::new(Value::U64(n)))), false)),
        _ => Err(format!("unknown u64 method `{method}`")),
    }
}

fn eval_int_method_i32(n: i32, method: &str, args: Vec<Value>) -> Result<(Value, bool), String> {
    match method {
        "saturating_add" => {
            let Value::I32(r) = args[0] else {
                return Err("i32 expected".into());
            };
            Ok((Value::I32(n.saturating_add(r)), false))
        }
        "saturating_sub" => {
            let Value::I32(r) = args[0] else {
                return Err("i32 expected".into());
            };
            Ok((Value::I32(n.saturating_sub(r)), false))
        }
        "checked_add" => {
            let Value::I32(r) = args[0] else {
                return Err("i32 expected".into());
            };
            Ok((
                Value::Option(n.checked_add(r).map(|x| Box::new(Value::I32(x)))),
                false,
            ))
        }
        "checked_sub" => {
            let Value::I32(r) = args[0] else {
                return Err("i32 expected".into());
            };
            Ok((
                Value::Option(n.checked_sub(r).map(|x| Box::new(Value::I32(x)))),
                false,
            ))
        }
        "try_to_i32" => Ok((Value::Option(Some(Box::new(Value::I32(n)))), false)),
        "try_to_i64" => Ok((
            Value::Option(Some(Box::new(Value::I64(i64::from(n))))),
            false,
        )),
        "try_to_u64" => Ok((
            Value::Option(u64::try_from(n).ok().map(|x| Box::new(Value::U64(x)))),
            false,
        )),
        _ => Err(format!("unknown i32 method `{method}`")),
    }
}

fn eval_int_method_i64(n: i64, method: &str, args: Vec<Value>) -> Result<(Value, bool), String> {
    match method {
        "saturating_add" => {
            let Value::I64(r) = args[0] else {
                return Err("i64 expected".into());
            };
            Ok((Value::I64(n.saturating_add(r)), false))
        }
        "saturating_sub" => {
            let Value::I64(r) = args[0] else {
                return Err("i64 expected".into());
            };
            Ok((Value::I64(n.saturating_sub(r)), false))
        }
        "checked_add" => {
            let Value::I64(r) = args[0] else {
                return Err("i64 expected".into());
            };
            Ok((
                Value::Option(n.checked_add(r).map(|x| Box::new(Value::I64(x)))),
                false,
            ))
        }
        "checked_sub" => {
            let Value::I64(r) = args[0] else {
                return Err("i64 expected".into());
            };
            Ok((
                Value::Option(n.checked_sub(r).map(|x| Box::new(Value::I64(x)))),
                false,
            ))
        }
        "try_to_i32" => Ok((
            Value::Option(i32::try_from(n).ok().map(|x| Box::new(Value::I32(x)))),
            false,
        )),
        "try_to_i64" => Ok((Value::Option(Some(Box::new(Value::I64(n)))), false)),
        "try_to_u64" => Ok((
            Value::Option(u64::try_from(n).ok().map(|x| Box::new(Value::U64(x)))),
            false,
        )),
        _ => Err(format!("unknown i64 method `{method}`")),
    }
}

fn int_as_i128(v: &Value) -> Result<i128, String> {
    match v {
        Value::U64(n) => Ok(i128::from(*n)),
        Value::I32(n) => Ok(i128::from(*n)),
        Value::I64(n) => Ok(i128::from(*n)),
        other => Err(format!("expected integer, got {other}")),
    }
}

fn eval_cast(v: Value, target: &GType) -> Result<Value, String> {
    match (v, target) {
        (Value::U64(n), GType::I32) => Ok(Value::I32(n as i32)),
        (Value::U64(n), GType::I64) => Ok(Value::I64(n as i64)),
        (Value::U64(n), GType::U64) => Ok(Value::U64(n)),
        (Value::I32(n), GType::I64) => Ok(Value::I64(n as i64)),
        (Value::I32(n), GType::U64) => Ok(Value::U64(n as u64)),
        (Value::I32(n), GType::I32) => Ok(Value::I32(n)),
        (Value::I64(n), GType::I32) => Ok(Value::I32(n as i32)),
        (Value::I64(n), GType::U64) => Ok(Value::U64(n as u64)),
        (Value::I64(n), GType::I64) => Ok(Value::I64(n)),
        (Value::Bool(b), GType::U64) => Ok(Value::U64(u64::from(b))),
        (Value::Bool(b), GType::I32) => Ok(Value::I32(i32::from(b))),
        (Value::Bool(b), GType::I64) => Ok(Value::I64(i64::from(b))),
        (other, t) => Err(format!("unsupported cast from `{other}` to `{t:?}`")),
    }
}

fn eval_binop(op: BinOp, l: Value, r: Value) -> Result<Value, String> {
    match op {
        BinOp::Eq => return Ok(Value::Bool(l == r)),
        BinOp::Ne => return Ok(Value::Bool(l != r)),
        _ => {}
    }
    match (l, r) {
        (Value::U64(a), Value::U64(b)) => Ok(match op {
            BinOp::Add => Value::U64(a.checked_add(b).ok_or("u64 add overflow")?),
            BinOp::Sub => Value::U64(a.checked_sub(b).ok_or("u64 sub overflow")?),
            BinOp::Mul => Value::U64(a.checked_mul(b).ok_or("u64 mul overflow")?),
            BinOp::Lt => Value::Bool(a < b),
            BinOp::Le => Value::Bool(a <= b),
            BinOp::Gt => Value::Bool(a > b),
            BinOp::Ge => Value::Bool(a >= b),
            _ => return Err("invalid u64 binop".into()),
        }),
        (Value::I32(a), Value::I32(b)) => Ok(match op {
            BinOp::Add => Value::I32(a.checked_add(b).ok_or("i32 add overflow")?),
            BinOp::Sub => Value::I32(a.checked_sub(b).ok_or("i32 sub overflow")?),
            BinOp::Mul => Value::I32(a.checked_mul(b).ok_or("i32 mul overflow")?),
            BinOp::Lt => Value::Bool(a < b),
            BinOp::Le => Value::Bool(a <= b),
            BinOp::Gt => Value::Bool(a > b),
            BinOp::Ge => Value::Bool(a >= b),
            _ => return Err("invalid i32 binop".into()),
        }),
        (Value::I64(a), Value::I64(b)) => Ok(match op {
            BinOp::Add => Value::I64(a.checked_add(b).ok_or("i64 add overflow")?),
            BinOp::Sub => Value::I64(a.checked_sub(b).ok_or("i64 sub overflow")?),
            BinOp::Mul => Value::I64(a.checked_mul(b).ok_or("i64 mul overflow")?),
            BinOp::Lt => Value::Bool(a < b),
            BinOp::Le => Value::Bool(a <= b),
            BinOp::Gt => Value::Bool(a > b),
            BinOp::Ge => Value::Bool(a >= b),
            _ => return Err("invalid i64 binop".into()),
        }),
        (Value::Str(a), Value::Str(b)) => Ok(match op {
            BinOp::Lt => Value::Bool(a < b),
            BinOp::Le => Value::Bool(a <= b),
            BinOp::Gt => Value::Bool(a > b),
            BinOp::Ge => Value::Bool(a >= b),
            _ => return Err("invalid str binop".into()),
        }),
        (a, b) => Err(format!("incompatible binop `{op:?}` on `{a}` and `{b}`")),
    }
}

fn match_pattern(pat: &GPattern, val: &Value, bindings: &mut Vec<(String, Value)>) -> bool {
    match pat {
        GPattern::Wildcard => true,
        GPattern::Binding(n) => {
            bindings.push((n.clone(), val.clone()));
            true
        }
        GPattern::Bool(b) => *val == Value::Bool(*b),
        GPattern::Int {
            negative, value, ..
        } => match val {
            Value::U64(n) => !*negative && *n == *value,
            Value::I32(n) => {
                let target = if *negative {
                    -(*value as i128)
                } else {
                    *value as i128
                };
                i128::from(*n) == target
            }
            Value::I64(n) => {
                let target = if *negative {
                    -(*value as i128)
                } else {
                    *value as i128
                };
                i128::from(*n) == target
            }
            _ => false,
        },
        GPattern::None => matches!(val, Value::Option(None)),
        GPattern::Some(inner) => match val {
            Value::Option(Some(v)) => match_pattern(inner, v, bindings),
            _ => false,
        },
        GPattern::Ok(inner) => match val {
            Value::Result(Ok(v)) => match_pattern(inner, v, bindings),
            _ => false,
        },
        GPattern::Err(inner) => match val {
            Value::Result(Err(v)) => match_pattern(inner, v, bindings),
            _ => false,
        },
        GPattern::Enum {
            variant, payload, ..
        } => {
            let Value::Enum {
                variant: v2,
                payload: p2,
                ..
            } = val
            else {
                return false;
            };
            if variant != v2 {
                return false;
            }
            match (payload, p2) {
                (GPatPayload::Unit, EnumPayload::Unit) => true,
                (GPatPayload::Tuple(ps), EnumPayload::Tuple(vs)) => {
                    ps.len() == vs.len()
                        && ps
                            .iter()
                            .zip(vs.iter())
                            .all(|(p, v)| match_pattern(p, v, bindings))
                }
                (GPatPayload::Struct(pfs), EnumPayload::Struct(vfs)) => {
                    pfs.iter().all(|(fnm, fp)| {
                        vfs.get(fnm)
                            .is_some_and(|fv| match_pattern(fp, fv, bindings))
                    })
                }
                _ => false,
            }
        }
    }
}

pub fn eval_fn(source: &str, fn_name: &str, args: Vec<Value>) -> Result<InterpOutput, String> {
    let program = crate::check_program_source(source).map_err(|d| d.to_string())?;
    let rt = Runtime::new(&program.generics.mono, false);
    let val = rt.call_fn(fn_name, args)?;
    let stdout = rt.stdout.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(InterpOutput {
        stdout,
        return_val: val,
    })
}

pub fn run_main_source(source: &str, live_print: bool) -> Result<InterpOutput, String> {
    let program = crate::check_program_source(source).map_err(|d| d.to_string())?;
    run_main_mono(&program.generics.mono, live_print)
}

pub fn run_main_project(path: &Path, live_print: bool) -> Result<InterpOutput, String> {
    let program = crate::check_program_path(path)?;
    run_main_mono(&program.generics.mono, live_print)
}

fn run_main_mono(mono: &MonoPlan, live_print: bool) -> Result<InterpOutput, String> {
    let rt = Runtime::new(mono, live_print);
    let val = rt.call_fn("main", Vec::new())?;
    let stdout = rt.stdout.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(InterpOutput {
        stdout,
        return_val: val,
    })
}

pub fn run_tests_source(source: &str, filter: Option<&str>) -> Result<Vec<TestRunResult>, String> {
    let program = crate::check_program_source(source).map_err(|d| d.to_string())?;
    Ok(run_tests_mono(&program.generics.mono, filter))
}

pub fn run_tests_project(path: &Path, filter: Option<&str>) -> Result<Vec<TestRunResult>, String> {
    let program = crate::check_program_path(path)?;
    Ok(run_tests_mono(&program.generics.mono, filter))
}

fn run_tests_mono(mono: &MonoPlan, filter: Option<&str>) -> Vec<TestRunResult> {
    let mut results = Vec::new();
    for t in &mono.tests {
        if let Some(f) = filter
            && !t.name.contains(f)
        {
            continue;
        }
        let rt = Runtime::new(mono, false);
        let start = Instant::now();
        let mut env = Env::new();
        let res = rt.eval_block(&t.body, &mut env, None);
        let duration_us = start.elapsed().as_micros();
        let stdout = rt.stdout.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match res {
            Ok(_) => results.push(TestRunResult {
                name: t.name.clone(),
                passed: true,
                error: None,
                duration_us,
                stdout,
            }),
            Err(e) => results.push(TestRunResult {
                name: t.name.clone(),
                passed: false,
                error: Some(e),
                duration_us,
                stdout,
            }),
        }
    }
    // Also discover Go-style zero-arg `test_*` functions!
    for f in &mono.functions {
        if !f.mangled_name.starts_with("test_") || !f.params.is_empty() {
            continue;
        }
        if let Some(flt) = filter
            && !f.mangled_name.contains(flt)
        {
            continue;
        }
        let rt = Runtime::new(mono, false);
        let start = Instant::now();
        let res = rt.call_fn(&f.mangled_name, Vec::new());
        let duration_us = start.elapsed().as_micros();
        let stdout = rt.stdout.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match res {
            Ok(_) => results.push(TestRunResult {
                name: f.mangled_name.clone(),
                passed: true,
                error: None,
                duration_us,
                stdout,
            }),
            Err(e) => results.push(TestRunResult {
                name: f.mangled_name.clone(),
                passed: false,
                error: Some(e),
                duration_us,
                stdout,
            }),
        }
    }
    results
}

#[derive(Debug, Clone)]
pub struct BenchRunResult {
    pub name: String,
    pub iters: u64,
    pub total_ns: u128,
    pub ns_per_op: f64,
}

pub fn run_benches_project(
    path: &Path,
    filter: Option<&str>,
    fixed_iters: Option<u64>,
) -> Result<Vec<BenchRunResult>, String> {
    let program = crate::check_program_path(path)?;
    let mono = &program.generics.mono;
    let mut results = Vec::new();
    for b in &mono.benches {
        if let Some(flt) = filter
            && !b.name.contains(flt)
        {
            continue;
        }
        let rt = Runtime::new(mono, false);
        // Warmup 1 iteration
        {
            let mut env = Env::new();
            rt.eval_block(&b.body, &mut env, None)?;
        }
        let iters = if let Some(n) = fixed_iters {
            n.max(1)
        } else {
            let probe_start = Instant::now();
            let mut env = Env::new();
            rt.eval_block(&b.body, &mut env, None)?;
            let one_ns = probe_start.elapsed().as_nanos().max(1);
            let target_ns: u128 = 50_000_000; // 50ms target in interp mode
            ((target_ns / one_ns) as u64).clamp(1, 100_000)
        };
        let start = Instant::now();
        for _ in 0..iters {
            let mut env = Env::new();
            rt.eval_block(&b.body, &mut env, None)?;
        }
        let total_ns = start.elapsed().as_nanos().max(1);
        results.push(BenchRunResult {
            name: b.name.clone(),
            iters,
            total_ns,
            ns_per_op: (total_ns as f64) / (iters as f64),
        });
    }
    Ok(results)
}
