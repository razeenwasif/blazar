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
use crate::sched::{BlockReason, DetScheduler, ResourceId, ScopeId, TaskId};

type Waiter = Arc<(Mutex<bool>, Condvar)>;

static INTERP_SELECT_TICK: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
struct ChanInner {
    buf: VecDeque<Value>,
    closed: bool,
    waiters: Vec<Waiter>,
    det_send_waiters: Vec<TaskId>,
    det_recv_waiters: Vec<TaskId>,
}

#[derive(Clone, Debug)]
pub struct InterpChan {
    id: ResourceId,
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
    pub fn new(cap: usize) -> Self { Self::new_with_id(cap, 0) }

    pub fn new_with_id(cap: usize, id: ResourceId) -> Self {
        let cap = cap.max(1);
        Self {
            id, cap,
            state: Arc::new((
                Mutex::new(ChanInner {
                    buf: VecDeque::with_capacity(cap.min(1024)),
                    closed: false, waiters: Vec::new(),
                    det_send_waiters: Vec::new(), det_recv_waiters: Vec::new(),
                }),
                Condvar::new(),
            )),
        }
    }

    fn send_det(&self, val: Value, sched: &DetScheduler) -> Result<bool, String> {
        sched.yield_point(&format!("chan#{}.send", self.id))?;
        let mut pending = Some(val);
        loop {
            let woken = {
                let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
                if g.closed { return Ok(false); }
                if g.buf.len() < self.cap {
                    g.buf.push_back(pending.take().unwrap());
                    Some(std::mem::take(&mut g.det_recv_waiters))
                } else {
                    if let Some(tid) = crate::sched::current_task_id() && !g.det_send_waiters.contains(&tid) {
                        g.det_send_waiters.push(tid);
                    }
                    None
                }
            };
            if let Some(r) = woken {
                sched.wake_tasks(&r, &format!("chan#{}.send", self.id));
                sched.yield_point(&format!("chan#{}.send.post", self.id))?;
                return Ok(true);
            }
            sched.park_current(BlockReason::ChanSend(self.id))?;
        }
    }

    fn try_send_det(&self, val: Value, sched: &DetScheduler) -> Result<bool, String> {
        sched.yield_point(&format!("chan#{}.try_send", self.id))?;
        let woken = {
            let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed || g.buf.len() >= self.cap { return Ok(false); }
            g.buf.push_back(val);
            std::mem::take(&mut g.det_recv_waiters)
        };
        sched.wake_tasks(&woken, &format!("chan#{}.try_send", self.id));
        Ok(true)
    }

    fn recv_det(&self, sched: &DetScheduler) -> Result<Option<Value>, String> {
        sched.yield_point(&format!("chan#{}.recv", self.id))?;
        loop {
            enum Step { Got(Option<Value>, Vec<TaskId>), Block }
            let step = {
                let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(v) = g.buf.pop_front() {
                    Step::Got(Some(v), std::mem::take(&mut g.det_send_waiters))
                } else if g.closed {
                    Step::Got(None, Vec::new())
                } else {
                    if let Some(tid) = crate::sched::current_task_id() && !g.det_recv_waiters.contains(&tid) {
                        g.det_recv_waiters.push(tid);
                    }
                    Step::Block
                }
            };
            match step {
                Step::Got(v, s) => { sched.wake_tasks(&s, &format!("chan#{}.recv", self.id)); return Ok(v); }
                Step::Block => { sched.park_current(BlockReason::ChanRecv(self.id))?; }
            }
        }
    }

    fn try_recv_det(&self, sched: &DetScheduler) -> Result<Option<Value>, String> {
        sched.yield_point(&format!("chan#{}.try_recv", self.id))?;
        let (item, s) = {
            let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
            let item = g.buf.pop_front();
            let s = if item.is_some() { std::mem::take(&mut g.det_send_waiters) } else { Vec::new() };
            (item, s)
        };
        sched.wake_tasks(&s, &format!("chan#{}.try_recv", self.id));
        Ok(item)
    }

    fn close_det(&self, sched: &DetScheduler) -> Result<(), String> {
        sched.yield_point(&format!("chan#{}.close", self.id))?;
        let mut all = {
            let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
            g.closed = true;
            let mut v = std::mem::take(&mut g.det_recv_waiters);
            v.extend(std::mem::take(&mut g.det_send_waiters));
            v
        };
        all.sort_unstable(); all.dedup();
        sched.wake_tasks(&all, &format!("chan#{}.close", self.id));
        Ok(())
    }

    fn is_recv_ready_det(&self) -> bool {
        let g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        !g.buf.is_empty() || g.closed
    }

    fn try_recv_select_det(&self, sched: &DetScheduler) -> Result<Option<Value>, ()> {
        let (res, s) = {
            let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(v) = g.buf.pop_front() { (Ok(Some(v)), std::mem::take(&mut g.det_send_waiters)) }
            else if g.closed { (Ok(None), Vec::new()) }
            else { (Err(()), Vec::new()) }
        };
        if !s.is_empty() { sched.wake_tasks(&s, &format!("chan#{}.select_recv", self.id)); }
        res
    }

    fn register_det_recv_waiter(&self, tid: TaskId) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        if !g.det_recv_waiters.contains(&tid) { g.det_recv_waiters.push(tid); }
    }

    fn unregister_det_recv_waiter(&self, tid: TaskId) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.det_recv_waiters.retain(|&t| t != tid);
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
    Bytes(Vec<u8>),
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
    Refined {
        ty: String,
        inner: Box<Value>,
    },
    Chan(InterpChan),
    WaitGroup(InterpWaitGroup),
    AtomicU64(InterpAtomicU64),
}

#[derive(Debug)]
struct WaitGroupInner { count: u64, det_waiters: Vec<TaskId> }

#[derive(Clone, Debug)]
pub struct InterpWaitGroup {
    id: ResourceId,
    state: Arc<(Mutex<WaitGroupInner>, Condvar)>,
}
impl PartialEq for InterpWaitGroup {
    fn eq(&self, o: &Self) -> bool { Arc::ptr_eq(&self.state, &o.state) }
}
impl Eq for InterpWaitGroup {}
impl Default for InterpWaitGroup { fn default() -> Self { Self::new() } }
impl InterpWaitGroup {
    pub fn new() -> Self { Self::new_with_id(0) }
    pub fn new_with_id(id: ResourceId) -> Self {
        Self {
            id,
            state: Arc::new((Mutex::new(WaitGroupInner { count: 0, det_waiters: Vec::new() }), Condvar::new())),
        }
    }
    pub fn add(&self, n: u64) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.count = g.count.saturating_add(n);
    }
    pub fn done(&self) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.count = g.count.saturating_sub(1);
        if g.count == 0 { self.state.1.notify_all(); }
    }
    pub fn wait(&self) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        while g.count > 0 { g = self.state.1.wait(g).unwrap_or_else(|e| e.into_inner()); }
    }
    fn add_det(&self, n: u64, sched: &DetScheduler) -> Result<(), String> {
        sched.yield_point(&format!("wg#{}.add", self.id))?;
        self.add(n);
        Ok(())
    }
    fn done_det(&self, sched: &DetScheduler) -> Result<(), String> {
        let woken = {
            let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
            g.count = g.count.saturating_sub(1);
            if g.count == 0 { std::mem::take(&mut g.det_waiters) } else { Vec::new() }
        };
        sched.wake_tasks(&woken, &format!("wg#{}.done", self.id));
        sched.yield_point(&format!("wg#{}.done", self.id))
    }
    fn wait_det(&self, sched: &DetScheduler) -> Result<(), String> {
        sched.yield_point(&format!("wg#{}.wait", self.id))?;
        loop {
            let done = {
                let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
                if g.count == 0 { true } else {
                    if let Some(tid) = crate::sched::current_task_id() && !g.det_waiters.contains(&tid) {
                        g.det_waiters.push(tid);
                    }
                    false
                }
            };
            if done { return Ok(()); }
            sched.park_current(BlockReason::WaitGroup(self.id))?;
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
            Value::Refined { ty, inner } => write!(f, "{ty}({inner})"),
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
            Value::Bytes(b) => Ok(MapKey::Bytes(b.clone())),
            Value::Refined { inner, .. } => inner.to_map_key(),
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

pub(crate) enum Flow {
    None,
    Return(Value),
    Break,
    Continue,
}

/// Why evaluation of an expression stopped early. An `if`, `match` or block in expression position
/// can still `return`, `break` or `continue`, which has to unwind to the enclosing block.
enum Stop {
    Error(String),
    Flow(Flow),
}

impl From<&str> for Stop {
    fn from(error: &str) -> Self {
        Self::Error(error.into())
    }
}

impl From<String> for Stop {
    fn from(error: String) -> Self {
        Self::Error(error)
    }
}

#[derive(Clone, Default)]
pub(crate) struct Env {
    frames: Vec<HashMap<String, Value>>,
}

impl Env {
    pub(crate) fn new() -> Self {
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

/// Exact safe allocation & buffer-copy telemetry collected in `--fast` interpreter mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllocStats {
    pub heap_allocs: u64,
    pub buffer_copies: u64,
    pub alloc_bytes: u64,
    pub peak_bytes: u64,
}

#[derive(Debug, Default, Clone, Copy)]
struct ThreadAllocState {
    heap_allocs: u64,
    buffer_copies: u64,
    alloc_bytes: u64,
    live_bytes: u64,
    peak_bytes: u64,
    paused: usize,
}

thread_local! {
    static INTERP_THREAD_ALLOCS: std::cell::RefCell<ThreadAllocState> =
        const { std::cell::RefCell::new(ThreadAllocState {
            heap_allocs: 0,
            buffer_copies: 0,
            alloc_bytes: 0,
            live_bytes: 0,
            peak_bytes: 0,
            paused: 0,
        }) };
}

#[derive(Debug, Default)]
pub(crate) struct AllocCounters;

pub(crate) struct AllocPauseGuard;

impl Drop for AllocPauseGuard {
    fn drop(&mut self) {
        let _ = INTERP_THREAD_ALLOCS.try_with(|s| {
            let mut st = s.borrow_mut();
            st.paused = st.paused.saturating_sub(1);
        });
    }
}

impl AllocCounters {
    pub(crate) fn pause(&self) -> AllocPauseGuard {
        let _ = INTERP_THREAD_ALLOCS.try_with(|s| {
            let mut st = s.borrow_mut();
            st.paused = st.paused.saturating_add(1);
        });
        AllocPauseGuard
    }

    pub(crate) fn record_alloc(&self, bytes: u64) {
        let _ = INTERP_THREAD_ALLOCS.try_with(|s| {
            let mut st = s.borrow_mut();
            if st.paused > 0 {
                return;
            }
            st.heap_allocs = st.heap_allocs.saturating_add(1);
            st.alloc_bytes = st.alloc_bytes.saturating_add(bytes);
            st.live_bytes = st.live_bytes.saturating_add(bytes);
            if st.live_bytes > st.peak_bytes {
                st.peak_bytes = st.live_bytes;
            }
        });
    }

    /// Record a logical buffer copy (does not double-count a heap allocation;
    /// callers that also allocate call `record_alloc` explicitly).
    pub(crate) fn record_copy(&self, bytes: u64) {
        let _ = INTERP_THREAD_ALLOCS.try_with(|s| {
            let mut st = s.borrow_mut();
            if st.paused > 0 {
                return;
            }
            st.buffer_copies = st.buffer_copies.saturating_add(1);
            let _ = bytes;
        });
    }

    pub(crate) fn reset(&self) {
        let _ = INTERP_THREAD_ALLOCS.try_with(|s| {
            let mut st = s.borrow_mut();
            st.heap_allocs = 0;
            st.buffer_copies = 0;
            st.alloc_bytes = 0;
            st.live_bytes = 0;
            st.peak_bytes = 0;
        });
    }

    pub(crate) fn snapshot(&self) -> AllocStats {
        INTERP_THREAD_ALLOCS
            .try_with(|s| {
                let st = s.borrow();
                AllocStats {
                    heap_allocs: st.heap_allocs,
                    buffer_copies: st.buffer_copies,
                    alloc_bytes: st.alloc_bytes,
                    peak_bytes: st.peak_bytes,
                }
            })
            .unwrap_or_default()
    }
}

const MAX_CALL_DEPTH: u64 = 64;

struct CallDepthGuard<'a> {
    counter: &'a StdAtomicU64,
}

impl Drop for CallDepthGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) struct Runtime<'a> {
    refinements: HashMap<&'a str, &'a MonoRefinement>,
    fns: HashMap<&'a str, &'a MonoFn>,
    impls: HashMap<(String, String), &'a MonoImplMethod>,
    pub(crate) stdout: Arc<Mutex<Vec<String>>>,
    live_print: bool,
    pub(crate) allocs: Arc<AllocCounters>,
    enforce_contracts: bool,
    enforce_budgets: bool,
    deadline: Option<Instant>,
    timeout_ms: u64,
    steps: Arc<StdAtomicU64>,
    call_depth: Arc<StdAtomicU64>,
    pub(crate) scheduler: Option<Arc<DetScheduler>>,
}

struct AbortOnPanicGuard<'a> { sched: &'a DetScheduler, armed: bool }
impl Drop for AbortOnPanicGuard<'_> {
    fn drop(&mut self) {
        if self.armed { self.sched.abort("internal panic in scheduled task".to_string()); }
    }
}

type InterpScope<'s, 'e> = (&'s std::thread::Scope<'s, 'e>, &'e Mutex<Option<String>>, Option<ScopeId>);

impl<'a> Runtime<'a> {
    pub(crate) fn new(mono: &'a MonoPlan, live_print: bool) -> Self {
        let mut refinements = HashMap::new();
        for rf in &mono.refinements {
            refinements.insert(rf.mangled_name.as_str(), rf);
        }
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
            refinements,
            fns,
            impls,
            stdout: Arc::new(Mutex::new(Vec::new())),
            live_print,
            allocs: Arc::new(AllocCounters::default()),
            enforce_contracts: true,
            enforce_budgets: true,
            deadline: None,
            timeout_ms: 0,
            steps: Arc::new(StdAtomicU64::new(0)),
            call_depth: Arc::new(StdAtomicU64::new(0)),
            scheduler: None,
        }
    }

    pub(crate) fn with_enforcement(
        mut self,
        enforce_contracts: bool,
        enforce_budgets: bool,
    ) -> Self {
        self.enforce_contracts = enforce_contracts;
        self.enforce_budgets = enforce_budgets;
        self
    }

    pub(crate) fn with_scheduler(mut self, sched: Arc<DetScheduler>) -> Self {
        self.scheduler = Some(sched);
        self
    }

    pub(crate) fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        if timeout_ms > 0 {
            self.timeout_ms = timeout_ms;
            self.deadline = Some(Instant::now() + std::time::Duration::from_millis(timeout_ms));
        }
        self
    }

    #[inline]
    fn check_budget(&self) -> Result<(), String> {
        let s = self.steps.fetch_add(1, Ordering::Relaxed);
        if let Some(dl) = self.deadline
            && (s & 255) == 0
            && Instant::now() >= dl
        {
            let msg = format!("timeout: test timed out after {}ms", self.timeout_ms);
            if let Some(sched) = &self.scheduler {
                sched.abort(msg.clone());
            }
            return Err(msg);
        }
        if let Some(sched) = &self.scheduler {
            sched.maybe_quantum_yield()?;
        }
        Ok(())
    }

    fn enter_call(&self) -> Result<CallDepthGuard<'_>, String> {
        let prev = self.call_depth.fetch_add(1, Ordering::Relaxed);
        if prev >= MAX_CALL_DEPTH {
            self.call_depth.fetch_sub(1, Ordering::Relaxed);
            return Err(format!(
                "stack overflow: maximum recursion depth ({MAX_CALL_DEPTH}) exceeded"
            ));
        }
        Ok(CallDepthGuard {
            counter: &self.call_depth,
        })
    }

    fn check_contract_clauses<'e>(
        &'e self,
        kind: &str,
        fn_label: &str,
        clauses: &'e [ContractClause],
        env: &mut Env,
    ) -> Result<(), String> {
        if !self.enforce_contracts || clauses.is_empty() {
            return Ok(());
        }
        let _pause = self.allocs.pause();
        for c in clauses {
            let val = match self.eval_expr(&c.expr, env, None) {
                Ok(v) => v,
                Err(Stop::Error(e)) => return Err(e),
                Err(Stop::Flow(_)) => {
                    return Err(format!(
                        "E-CONTRACT-001: unexpected control flow in {kind} of `{fn_label}`"
                    ));
                }
            };
            if val != Value::Bool(true) {
                return Err(format!(
                    "E-CONTRACT-001: {kind} failed in `{fn_label}` (line {}): {}",
                    c.line, c.text
                ));
            }
        }
        Ok(())
    }

    fn verify_call_budget(
        &self,
        fn_label: &str,
        budget: Option<BudgetSpec>,
        start: AllocStats,
    ) -> Result<(), String> {
        let Some(b) = budget else {
            return Ok(());
        };
        if !self.enforce_budgets {
            return Ok(());
        }
        let end = self.allocs.snapshot();
        let used_allocs = end.heap_allocs.saturating_sub(start.heap_allocs);
        let used_copies = end.buffer_copies.saturating_sub(start.buffer_copies);
        let used_bytes = end.alloc_bytes.saturating_sub(start.alloc_bytes);
        if let Some(lim) = b.max_heap_allocs
            && used_allocs > lim
        {
            return Err(format!(
                "E-BUDGET-001: budget exceeded in `{fn_label}`: heap_allocs = {used_allocs} > limit {lim}"
            ));
        }
        if let Some(lim) = b.max_buffer_copies
            && used_copies > lim
        {
            return Err(format!(
                "E-BUDGET-001: budget exceeded in `{fn_label}`: buffer_copies = {used_copies} > limit {lim}"
            ));
        }
        if let Some(lim) = b.max_alloc_bytes
            && used_bytes > lim
        {
            return Err(format!(
                "E-BUDGET-001: budget exceeded in `{fn_label}`: alloc_bytes = {used_bytes} > limit {lim}"
            ));
        }
        Ok(())
    }

    pub(crate) fn call_fn(&self, name: &str, args: Vec<Value>) -> Result<Value, String> {
        self.check_budget()?;
        let _guard = self.enter_call()?;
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
        self.check_contract_clauses("precondition", name, &f.requires, &mut env)?;
        let mut post_env = if self.enforce_contracts && !f.ensures.is_empty() {
            Some(env.clone())
        } else {
            None
        };
        let start_allocs = self.allocs.snapshot();
        let (val, flow) = self.eval_block(&f.body, &mut env, None)?;
        let ret_val = match flow {
            Flow::Return(v) => v,
            _ => val,
        };
        self.verify_call_budget(name, f.budget, start_allocs)?;
        if let Some(mut pe) = post_env.take() {
            pe.define("result".into(), ret_val.clone());
            self.check_contract_clauses("postcondition", name, &f.ensures, &mut pe)?;
        }
        Ok(ret_val)
    }

    pub(crate) fn eval_block<'s, 'e>(
        &'e self,
        block: &'e GBlock,
        env: &mut Env,
        scope: Option<InterpScope<'s, 'e>>,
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
                Err(Stop::Flow(f)) => {
                    flow = f;
                    break;
                }
                Err(Stop::Error(e)) => {
                    result = Err(e);
                    break;
                }
            }
        }
        if result.is_ok()
            && matches!(flow, Flow::None)
            && let Some(tail) = &block.tail
        {
            match self.eval_expr(tail, env, scope) {
                Ok(v) => result = Ok(v),
                Err(Stop::Flow(f)) => flow = f,
                Err(Stop::Error(e)) => result = Err(e),
            }
        }
        for d in defers.into_iter().rev() {
            let _ = self.eval_block(d, env, scope);
        }
        env.pop();
        result.map(|v| (v, flow))
    }

    fn eval_block_expr<'s, 'e>(
        &'e self,
        block: &'e GBlock,
        env: &mut Env,
        scope: Option<InterpScope<'s, 'e>>,
    ) -> Result<Value, Stop> {
        match self.eval_block(block, env, scope)? {
            (value, Flow::None) => Ok(value),
            (_, flow) => Err(Stop::Flow(flow)),
        }
    }

    fn eval_stmt<'s, 'e>(
        &'e self,
        stmt: &'e GStmt,
        env: &mut Env,
        scope: Option<InterpScope<'s, 'e>>,
    ) -> Result<Flow, Stop> {
        self.check_budget()?;
        match &stmt.kind {
            GStmtKind::Let { name, init, .. } => {
                let v = self.eval_expr(init, env, scope)?;
                env.define(name.clone(), v);
                Ok(Flow::None)
            }
            GStmtKind::Assign {
                target,
                field,
                op,
                value,
            } => {
                let rhs = self.eval_expr(value, env, scope)?;
                let slot = env
                    .get_mut(target)
                    .ok_or_else(|| format!("unknown variable `{target}`"))?;
                let target_slot = if let Some(fname) = field {
                    match slot {
                        Value::Struct { fields, .. } => fields
                            .get_mut(fname)
                            .ok_or_else(|| format!("unknown field `{fname}`"))?,
                        _ => {
                            return Err(
                                format!("cannot assign field `{fname}` on non-struct").into()
                            );
                        }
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
                let _ = self.eval_expr(e, env, scope)?;
                Ok(Flow::None)
            }
            GStmtKind::Return(opt) => {
                let v = if let Some(e) = opt {
                    self.eval_expr(e, env, scope)?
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
                if self.eval_expr(cond, env, scope)? == Value::Bool(true) {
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
                let sv = self.eval_expr(start, env, scope)?;
                let ev = self.eval_expr(end, env, scope)?;
                let iters: Vec<Value> = match (sv, ev) {
                    (Value::U64(a), Value::U64(b)) => (a..b).map(Value::U64).collect(),
                    (Value::I32(a), Value::I32(b)) => (a..b).map(Value::I32).collect(),
                    (Value::I64(a), Value::I64(b)) => (a..b).map(Value::I64).collect(),
                    _ => return Err("for range expects matching integer bounds".into()),
                };
                for val in iters {
                    env.push();
                    env.define(var.clone(), val);
                    let result = self.eval_block(body, env, scope);
                    env.pop();
                    match result?.1 {
                        Flow::None | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                }
                Ok(Flow::None)
            }
            GStmtKind::While { cond, body } => {
                while self.eval_expr(cond, env, scope)? == Value::Bool(true) {
                    self.check_budget()?;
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
                if let Some(sched) = &self.scheduler {
                    let sid = sched.enter_scope();
                    let res = std::thread::scope(|s| -> Result<Flow, String> {
                        let mut panic_guard = AbortOnPanicGuard { sched, armed: true };
                        let out = match self.eval_block(body, env, Some((s, &err_slot, Some(sid)))) {
                            Ok((_, fl)) => { sched.wait_scope_children(sid)?; Ok(fl) }
                            Err(e) => { sched.abort(e.clone()); Err(e) }
                        };
                        panic_guard.armed = false;
                        out
                    });
                    if let Some(e) = err_slot.into_inner().unwrap_or_else(|e| e.into_inner()) { return Err(e.into()); }
                    if let Some(e) = sched.aborted_error() { return Err(e.into()); }
                    return Ok(res?);
                }
                let res_flow = std::thread::scope(|s| -> Result<Flow, String> {
                    let (_, fl) = self.eval_block(body, env, Some((s, &err_slot, None)))?;
                    Ok(fl)
                })?;
                if let Some(e) = err_slot.into_inner().unwrap_or_else(|e| e.into_inner()) { return Err(e.into()); }
                Ok(res_flow)
            }
            GStmtKind::Spawn { body, captures } => {
                let (s, err_slot, scope_id) =
                    scope.ok_or_else(|| "`spawn` executed outside `scope`".to_string())?;
                let mut cap_env = env.snapshot_captures(captures);
                let rt = self;
                let blk: &'e GBlock = body;
                let inherited_tape = crate::testing::snapshot_active_tape();
                let inherited_cli = crate::stdlib::snapshot_interp_cli_args();
                if let Some(sched) = &self.scheduler {
                    let sid = scope_id.ok_or_else(|| "internal: missing deterministic scope id".to_string())?;
                    let tid = sched.register_spawn(sid);
                    let sched_c = Arc::clone(sched);
                    s.spawn(move || {
                        let _tape_guard = crate::testing::bind_active_tape(inherited_tape);
                        crate::stdlib::set_interp_cli_args(inherited_cli);
                        let _guard = match sched_c.enter_task(tid) { Ok(g) => g, Err(_) => { crate::stdlib::set_interp_cli_args(None); return; } };
                        let mut panic_guard = AbortOnPanicGuard { sched: &sched_c, armed: true };
                        if let Err(e) = rt.eval_block(blk, &mut cap_env, Some((s, err_slot, Some(sid)))) {
                            let mut g = err_slot.lock().unwrap_or_else(|e| e.into_inner());
                            if g.is_none() { *g = Some(e.clone()); }
                            drop(g);
                            sched_c.abort(e);
                        }
                        panic_guard.armed = false;
                        crate::stdlib::set_interp_cli_args(None);
                    });
                    sched.yield_point("spawn")?;
                    return Ok(Flow::None);
                }
                s.spawn(move || {
                    let _tape_guard = crate::testing::bind_active_tape(inherited_tape);
                    crate::stdlib::set_interp_cli_args(inherited_cli);
                    if let Err(e) = rt.eval_block(blk, &mut cap_env, Some((s, err_slot, None))) {
                        let mut g = err_slot.lock().unwrap_or_else(|e| e.into_inner());
                        if g.is_none() { *g = Some(e); }
                    }
                    crate::stdlib::set_interp_cli_args(None);
                });
                Ok(Flow::None)
            }
            GStmtKind::Select { arms } => self.eval_select(arms, env, scope),
            GStmtKind::Assert { cond } => {
                if self.eval_expr(cond, env, scope)? != Value::Bool(true) {
                    return Err(format!("assertion failed at line {}", stmt.line).into());
                }
                Ok(Flow::None)
            }
            GStmtKind::AssertEq { left, right } => {
                let l = self.eval_expr(left, env, scope)?;
                let r = self.eval_expr(right, env, scope)?;
                if l != r {
                    return Err(format!(
                        "assertion failed at line {}: left `{l}` != right `{r}`",
                        stmt.line
                    )
                    .into());
                }
                Ok(Flow::None)
            }
            GStmtKind::Println(e) => {
                let line = format!("{}", self.eval_expr(e, env, scope)?);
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
        scope: Option<InterpScope<'s, 'e>>,
    ) -> Result<Flow, Stop> {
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
                    let Value::Chan(ch) = self.eval_expr(chan, env, scope)? else {
                        return Err("select recv expects Chan".into());
                    };
                    recvs.push((ch, binding.as_deref(), body));
                }
                GSelectArm::Timeout { ms, body, .. } => {
                    let Value::U64(m) = self.eval_expr(ms, env, scope)? else {
                        return Err("select timeout expects u64".into());
                    };
                    timeout_arm = Some((Duration::from_millis(m), body));
                }
                GSelectArm::Default { body, .. } => default_arm = Some(body),
            }
        }
        let n = recvs.len();
        if let Some(sched) = &self.scheduler {
            sched.yield_point("select")?;
            if n == 0 {
                if let Some((d, body)) = timeout_arm {
                    sched.sleep_ms(d.as_millis().min(u64::MAX as u128) as u64)?;
                    return Ok(self.eval_block(body, env, scope)?.1);
                }
                if let Some(body) = default_arm { return Ok(self.eval_block(body, env, scope)?.1); }
                return Ok(Flow::None);
            }
            let deadline_ms = timeout_arm.as_ref().map(|(d, _)| {
                sched.virtual_clock_ms().saturating_add(d.as_millis().min(u64::MAX as u128) as u64)
            });
            let chosen = loop {
                let ready_idxs: Vec<usize> = recvs.iter().enumerate()
                    .filter_map(|(i, (ch, _, _))| ch.is_recv_ready_det().then_some(i))
                    .collect();
                if !ready_idxs.is_empty() {
                    let pick = ready_idxs[sched.choose_index(ready_idxs.len(), "select")];
                    if let Ok(opt_val) = recvs[pick].0.try_recv_select_det(sched) {
                        break Some((pick, opt_val));
                    }
                    continue;
                }
                if default_arm.is_some() { break None; }
                if let Some(dl) = deadline_ms && sched.virtual_clock_ms() >= dl { break None; }
                let tid = crate::sched::current_task_id().unwrap_or(0);
                let chan_ids: Vec<ResourceId> = recvs.iter().map(|(ch, _, _)| ch.id).collect();
                for (ch, _, _) in &recvs { ch.register_det_recv_waiter(tid); }
                let park_res = sched.park_current(BlockReason::Select { chans: chan_ids, wake_at_ms: deadline_ms });
                for (ch, _, _) in &recvs { ch.unregister_det_recv_waiter(tid); }
                let _ = park_res?;
            };
            if let Some((idx, opt_val)) = chosen {
                let (_, binding, body) = &recvs[idx];
                env.push();
                if let Some(b) = binding { env.define((*b).to_string(), Value::Option(opt_val.map(Box::new))); }
                let result = self.eval_block(body, env, scope);
                env.pop();
                return Ok(result?.1);
            } else if let Some(body) = default_arm {
                return Ok(self.eval_block(body, env, scope)?.1);
            } else if let Some((_, body)) = timeout_arm {
                return Ok(self.eval_block(body, env, scope)?.1);
            } else {
                return Ok(Flow::None);
            }
        }
        if n == 0 {
            if let Some((d, body)) = timeout_arm {
                if !d.is_zero() { std::thread::sleep(d); }
                return Ok(self.eval_block(body, env, scope)?.1);
            }
            if let Some(body) = default_arm { return Ok(self.eval_block(body, env, scope)?.1); }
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
            let result = self.eval_block(body, env, scope);
            env.pop();
            Ok(result?.1)
        } else if let Some(body) = default_arm {
            Ok(self.eval_block(body, env, scope)?.1)
        } else if let Some((_, body)) = timeout_arm {
            Ok(self.eval_block(body, env, scope)?.1)
        } else {
            Ok(Flow::None)
        }
    }

    fn eval_expr<'s, 'e>(
        &'e self,
        expr: &'e GExpr,
        env: &mut Env,
        scope: Option<InterpScope<'s, 'e>>,
    ) -> Result<Value, Stop> {
        match &expr.kind {
            GExprKind::Int(v) => Ok(Value::U64(*v)),
            GExprKind::TypedInt { value, ty } => match ty {
                GType::I32 => Ok(Value::I32(*value as i32)),
                GType::I64 => Ok(Value::I64(*value as i64)),
                _ => Ok(Value::U64(*value as u64)),
            },
            GExprKind::Bool(b) => Ok(Value::Bool(*b)),
            GExprKind::Str(s) => Ok(Value::Str(s.clone())),
            GExprKind::StringFrom(s) => {
                if !s.is_empty() {
                    self.allocs.record_alloc(s.len() as u64);
                }
                Ok(Value::Str(s.clone()))
            }
            GExprKind::StringNew => Ok(Value::Str(String::new())),
            GExprKind::Unit => Ok(Value::Unit),
            GExprKind::Var(n) => env
                .get(n)
                .cloned()
                .ok_or_else(|| format!("unknown variable `{n}`").into()),
            GExprKind::SelfVal => env
                .get("self")
                .cloned()
                .ok_or_else(|| "missing `self`".into()),
            GExprKind::FieldAccess { base, field } => match self.eval_expr(base, env, scope)? {
                Value::Struct { fields, .. } => fields
                    .get(field)
                    .cloned()
                    .ok_or_else(|| format!("unknown field `{field}`").into()),
                Value::Tuple(es) => {
                    let idx: usize = field
                        .parse()
                        .map_err(|_| format!("invalid tuple field `{field}`"))?;
                    es.get(idx)
                        .cloned()
                        .ok_or_else(|| format!("tuple index {idx} out of bounds").into())
                }
                b => Err(format!("cannot access field `{field}` on `{b}`").into()),
            },
            GExprKind::BinOp { op, left, right } => {
                if *op == BinOp::And {
                    return if self.eval_expr(left, env, scope)? == Value::Bool(false) {
                        Ok(Value::Bool(false))
                    } else {
                        self.eval_expr(right, env, scope)
                    };
                }
                if *op == BinOp::Or {
                    return if self.eval_expr(left, env, scope)? == Value::Bool(true) {
                        Ok(Value::Bool(true))
                    } else {
                        self.eval_expr(right, env, scope)
                    };
                }
                let l = self.eval_expr(left, env, scope)?;
                let r = self.eval_expr(right, env, scope)?;
                Ok(eval_binop(*op, l, r)?)
            }
            GExprKind::UnaryNot(e) => match self.eval_expr(e, env, scope)? {
                Value::Bool(b) => Ok(Value::Bool(!b)),
                other => Err(format!("unary `!` expects bool, got {other}").into()),
            },
            GExprKind::UnaryNeg(e) => match self.eval_expr(e, env, scope)? {
                Value::I32(v) => v
                    .checked_neg()
                    .map(Value::I32)
                    .ok_or_else(|| "i32 neg overflow".into()),
                Value::I64(v) => v
                    .checked_neg()
                    .map(Value::I64)
                    .ok_or_else(|| "i64 neg overflow".into()),
                other => Err(format!("unary `-` expects signed int, got {other}").into()),
            },
            GExprKind::Cast { expr: e, target } => {
                Ok(eval_cast(self.eval_expr(e, env, scope)?, target)?)
            }
            GExprKind::VecNew(_) => Ok(Value::Vec(Vec::new())),
            GExprKind::VecWithCapacity(_, cap) => {
                let Value::U64(c) = self.eval_expr(cap, env, scope)? else {
                    return Err("capacity must be u64".into());
                };
                let n = (c as usize).min(1_048_576);
                if n > 0 {
                    self.allocs.record_alloc((n as u64).saturating_mul(8));
                }
                Ok(Value::Vec(Vec::with_capacity(n)))
            }
            GExprKind::SaturatingRangeCap { start, end, stride } => {
                let sv = int_as_i128(&self.eval_expr(start, env, scope)?)?;
                let ev = int_as_i128(&self.eval_expr(end, env, scope)?)?;
                let span = u64::try_from(ev.saturating_sub(sv)).unwrap_or(0);
                Ok(Value::U64(span.saturating_mul(*stride).min(1_048_576)))
            }
            GExprKind::MapNew(_) => Ok(Value::Map(BTreeMap::new())),
            GExprKind::BytesNew => Ok(Value::Bytes(Vec::new())),
            GExprKind::BytesWithCapacity(cap) => {
                let Value::U64(c) = self.eval_expr(cap, env, scope)? else {
                    return Err("capacity must be u64".into());
                };
                let n = (c as usize).min(1_048_576);
                if n > 0 {
                    self.allocs.record_alloc(n as u64);
                }
                Ok(Value::Bytes(Vec::with_capacity(n)))
            }
            GExprKind::WaitGroupNew => Ok(Value::WaitGroup(match &self.scheduler { Some(sc) => InterpWaitGroup::new_with_id(sc.alloc_resource_id()), None => InterpWaitGroup::new() })),
            GExprKind::AtomicU64New(init) => {
                let Value::U64(v) = self.eval_expr(init, env, scope)? else {
                    return Err("AtomicU64::new expects u64".into());
                };
                Ok(Value::AtomicU64(InterpAtomicU64::new(v)))
            }
            GExprKind::ChanNew(_, cap) => {
                let Value::U64(c) = self.eval_expr(cap, env, scope)? else {
                    return Err("Chan::new capacity must be u64".into());
                };
                Ok(Value::Chan(match &self.scheduler { Some(sc) => InterpChan::new_with_id(c as usize, sc.alloc_resource_id()), None => InterpChan::new(c as usize) }))
            }
            GExprKind::SomeVal(v) => Ok(Value::Option(Some(Box::new(
                self.eval_expr(v, env, scope)?,
            )))),
            GExprKind::NoneVal(_) => Ok(Value::Option(None)),
            GExprKind::OkVal(v) => Ok(Value::Result(Ok(Box::new(self.eval_expr(v, env, scope)?)))),
            GExprKind::ErrVal(v) => {
                Ok(Value::Result(Err(Box::new(self.eval_expr(v, env, scope)?))))
            }
            GExprKind::Tuple(es) => {
                let mut out = Vec::with_capacity(es.len());
                for e in es {
                    out.push(self.eval_expr(e, env, scope)?);
                }
                Ok(Value::Tuple(out))
            }
            GExprKind::StructLit { name, fields, .. } => {
                let mut map = BTreeMap::new();
                for (fnm, fe) in fields {
                    map.insert(fnm.clone(), self.eval_expr(fe, env, scope)?);
                }
                Ok(Value::Struct {
                    name: name.clone(),
                    fields: map,
                })
            }
            GExprKind::RefineCheck { ty_name, arg } => {
                let val = self.eval_expr(arg, env, scope)?;
                let rf = self
                    .refinements
                    .get(ty_name.as_str())
                    .ok_or_else(|| format!("unknown refinement type `{ty_name}`"))?;
                let mut penv = Env::new();
                penv.define("self".into(), val.clone());
                let ok = self.eval_expr(&rf.predicate, &mut penv, scope)? == Value::Bool(true);
                if ok {
                    Ok(Value::Option(Some(Box::new(Value::Refined {
                        ty: ty_name.clone(),
                        inner: Box::new(val),
                    }))))
                } else {
                    Ok(Value::Option(None))
                }
            }
            GExprKind::RefineConstNew { ty_name, arg } => {
                let val = self.eval_expr(arg, env, scope)?;
                let rf = self
                    .refinements
                    .get(ty_name.as_str())
                    .ok_or_else(|| format!("unknown refinement type `{ty_name}`"))?;
                let mut penv = Env::new();
                penv.define("self".into(), val.clone());
                let ok = self.eval_expr(&rf.predicate, &mut penv, scope)? == Value::Bool(true);
                if ok {
                    Ok(Value::Refined {
                        ty: ty_name.clone(),
                        inner: Box::new(val),
                    })
                } else {
                    Err(format!(
                        "E-REFINE-001: refinement predicate failed for `{ty_name}` ({})",
                        rf.pred_text
                    )
                    .into())
                }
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
                            vs.push(self.eval_expr(e, env, scope)?);
                        }
                        EnumPayload::Tuple(vs)
                    }
                    GEnumLitPayload::Struct(fs) => {
                        let mut m = BTreeMap::new();
                        for (fnm, fe) in fs {
                            m.insert(fnm.clone(), self.eval_expr(fe, env, scope)?);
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
                let sv = self.eval_expr(scrutinee, env, scope)?;
                for arm in arms {
                    let mut bindings = Vec::new();
                    if match_pattern(&arm.pattern, &sv, &mut bindings) {
                        env.push();
                        for (bn, bv) in bindings {
                            env.define(bn, bv);
                        }
                        let res = self.eval_expr(&arm.body, env, scope);
                        env.pop();
                        return res;
                    }
                }
                Err(format!("non-exhaustive match at line {}", expr.line).into())
            }
            GExprKind::Block(blk) => self.eval_block_expr(blk, env, scope),
            GExprKind::Call { callee, args, .. } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval_expr(a, env, scope)?);
                }
                Ok(self.call_fn(callee, vals)?)
            }
            GExprKind::StdCall { module, func, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval_expr(a, env, scope)?);
                }
                if let Some(sched) = &self.scheduler && module == "time" {
                    match func.as_str() {
                        "sleep_ms" => {
                            let Value::U64(ms) = vals.first().ok_or_else(|| "time::sleep_ms expects u64".to_string())? else {
                                return Err("time::sleep_ms expects u64".into());
                            };
                            sched.sleep_ms(*ms)?;
                            return Ok(Value::Unit);
                        }
                        "monotonic_ms" => return Ok(Value::U64(sched.virtual_clock_ms())),
                        "now_unix_ms" => return Ok(Value::U64(sched.virtual_unix_ms())),
                        _ => {}
                    }
                }
                Ok(crate::stdlib::eval_std_call(module, func, &vals)?)
            }
            GExprKind::MethodCall {
                recv,
                method,
                args,
                resolved_trait,
                builtin,
            } => self.eval_method_call(
                recv,
                method,
                args,
                resolved_trait.as_ref(),
                *builtin,
                env,
                scope,
            ),
            GExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                if self.eval_expr(cond, env, scope)? == Value::Bool(true) {
                    self.eval_block_expr(then_branch, env, scope)
                } else if let Some(eb) = else_branch {
                    self.eval_block_expr(eb, env, scope)
                } else {
                    Ok(Value::Unit)
                }
            }
        }
    }

    fn eval_method_call<'s, 'e>(
        &'e self,
        recv: &'e GExpr,
        method: &str,
        args: &'e [GExpr],
        resolved_trait: Option<&(GType, String, SelfMode)>,
        builtin: Option<BuiltinMethod>,
        env: &mut Env,
        scope: Option<InterpScope<'s, 'e>>,
    ) -> Result<Value, Stop> {
        // Receiver first, as in Rust: an argument may reassign a copied receiver. The exception is an
        // indexed read of a plain place, which the emitter performs after computing the index.
        let index_first = recv.is_place()
            && matches!(
                builtin,
                Some(BuiltinMethod::VecGet | BuiltinMethod::BytesGetByte)
            );
        let mut recv_val = if index_first {
            Value::Unit
        } else {
            self.eval_expr(recv, env, scope)?
        };
        let mut arg_vals = Vec::with_capacity(args.len());
        for a in args {
            arg_vals.push(self.eval_expr(a, env, scope)?);
        }
        if index_first {
            recv_val = self.eval_expr(recv, env, scope)?;
        }

        if let Some((target_ty, trait_name, self_mode)) = resolved_trait {
            self.check_budget()?;
            let _guard = self.enter_call()?;
            let key = (
                format!("{}::{trait_name}", target_ty.mangle()),
                method.to_string(),
            );
            let m = self
                .impls
                .get(&key)
                .ok_or_else(|| format!("missing impl method `{}`", key.1))?;
            let fn_label = format!("{}::{}", target_ty.mangle(), m.name);
            let mut menv = Env::new();
            menv.define("self".into(), recv_val);
            for ((pn, _), av) in m.params.iter().zip(arg_vals) {
                menv.define(pn.clone(), av);
            }
            self.check_contract_clauses("precondition", &fn_label, &m.requires, &mut menv)?;
            let mut post_env = if self.enforce_contracts && !m.ensures.is_empty() {
                Some(menv.clone())
            } else {
                None
            };
            let start_allocs = self.allocs.snapshot();
            let (val, flow) = self.eval_block(&m.body, &mut menv, None)?;
            let ret_val = match flow {
                Flow::Return(v) => v,
                _ => val,
            };
            self.verify_call_budget(&fn_label, m.budget, start_allocs)?;
            if *self_mode == SelfMode::MutRef
                && let Some(updated_self) = menv.get("self").cloned()
            {
                if let Some(pe) = post_env.as_mut() {
                    pe.define("self".into(), updated_self.clone());
                }
                write_back_place(recv, updated_self, env);
            }
            if let Some(mut pe) = post_env.take() {
                pe.define("result".into(), ret_val.clone());
                self.check_contract_clauses("postcondition", &fn_label, &m.ensures, &mut pe)?;
            }
            return Ok(ret_val);
        }

        let (res, mutated) =
            eval_builtin_method(&mut recv_val, method, arg_vals, builtin, &self.allocs, self.scheduler.as_deref())?;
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
    allocs: &AllocCounters,
    sched: Option<&DetScheduler>,
) -> Result<(Value, bool), String> {
    if let Value::Refined { inner, .. } = recv {
        return match builtin.unwrap_or(BuiltinMethod::Plain) {
            BuiltinMethod::RefineGet | BuiltinMethod::RefineIntoInner => {
                Ok(((**inner).clone(), false))
            }
            BuiltinMethod::RefineGetClone => {
                let bytes = match inner.as_ref() {
                    Value::Str(s) => s.len() as u64,
                    Value::Bytes(b) => b.len() as u64,
                    Value::Vec(v) => (v.len() as u64).saturating_mul(8),
                    _ => 0,
                };
                if bytes > 0 {
                    allocs.record_alloc(bytes);
                }
                allocs.record_copy(bytes);
                Ok(((**inner).clone(), false))
            }
            BuiltinMethod::RefineAsStr => match inner.as_ref() {
                Value::Str(s) => Ok((Value::Str(s.clone()), false)),
                other => Err(format!("as_str expects String refinement, got {other}")),
            },
            BuiltinMethod::RefineLen => match inner.as_ref() {
                Value::Str(s) => Ok((Value::U64(s.len() as u64), false)),
                Value::Bytes(b) => Ok((Value::U64(b.len() as u64), false)),
                Value::Vec(v) => Ok((Value::U64(v.len() as u64), false)),
                other => Err(format!("len expects collection refinement, got {other}")),
            },
            BuiltinMethod::RefineIsEmpty => match inner.as_ref() {
                Value::Str(s) => Ok((Value::Bool(s.is_empty()), false)),
                Value::Bytes(b) => Ok((Value::Bool(b.is_empty()), false)),
                Value::Vec(v) => Ok((Value::Bool(v.is_empty()), false)),
                other => Err(format!("is_empty expects collection refinement, got {other}")),
            },
            _ => Err(format!("unknown refinement method `{method}`")),
        };
    }
    if let Value::WaitGroup(wg) = recv {
        return Ok(match builtin.unwrap_or(BuiltinMethod::Plain) {
            BuiltinMethod::WgAdd => {
                let Value::U64(n) = args[0] else { return Err("WaitGroup::add expects u64".into()); };
                if let Some(sc) = sched { wg.add_det(n, sc)?; } else { wg.add(n); }
                (Value::Unit, false)
            }
            BuiltinMethod::WgDone => {
                if let Some(sc) = sched { wg.done_det(sc)?; } else { wg.done(); }
                (Value::Unit, false)
            }
            BuiltinMethod::WgWait => {
                if let Some(sc) = sched { wg.wait_det(sc)?; } else { wg.wait(); }
                (Value::Unit, false)
            }
            BuiltinMethod::WgClone => (Value::WaitGroup(wg.clone()), false),
            _ => return Err(format!("unknown WaitGroup method `{method}`")),
        });
    }
    if let Value::AtomicU64(at) = recv {
        return Ok(match builtin.unwrap_or(BuiltinMethod::Plain) {
            BuiltinMethod::AtomicLoad => {
                if let Some(sc) = sched { sc.yield_point("atomic.load")?; }
                let v = at.load();
                if let Some(sc) = sched { sc.yield_point("atomic.load.post")?; }
                (Value::U64(v), false)
            }
            BuiltinMethod::AtomicStore => {
                let Value::U64(v) = args[0] else { return Err("AtomicU64::store expects u64".into()); };
                if let Some(sc) = sched { sc.yield_point("atomic.store")?; }
                at.store(v);
                if let Some(sc) = sched { sc.yield_point("atomic.store.post")?; }
                (Value::Unit, false)
            }
            BuiltinMethod::AtomicAdd => {
                let Value::U64(d) = args[0] else { return Err("AtomicU64::add expects u64".into()); };
                if let Some(sc) = sched { sc.yield_point("atomic.add")?; }
                let out = at.add(d);
                if let Some(sc) = sched { sc.yield_point("atomic.add.post")?; }
                (Value::U64(out), false)
            }
            BuiltinMethod::AtomicSub => {
                let Value::U64(d) = args[0] else { return Err("AtomicU64::sub expects u64".into()); };
                if let Some(sc) = sched { sc.yield_point("atomic.sub")?; }
                let out = at.sub(d);
                if let Some(sc) = sched { sc.yield_point("atomic.sub.post")?; }
                (Value::U64(out), false)
            }
            BuiltinMethod::AtomicCas => {
                let (Value::U64(e), Value::U64(nv)) = (&args[0], &args[1]) else {
                    return Err("AtomicU64::cas expects (u64, u64)".into());
                };
                if let Some(sc) = sched { sc.yield_point("atomic.cas")?; }
                let ok = at.cas(*e, *nv);
                if let Some(sc) = sched { sc.yield_point("atomic.cas.post")?; }
                (Value::Bool(ok), false)
            }
            BuiltinMethod::AtomicClone => (Value::AtomicU64(at.clone()), false),
            _ => return Err(format!("unknown AtomicU64 method `{method}`")),
        });
    }
    if let Value::Chan(ch) = recv {
        return Ok(match builtin.unwrap_or(BuiltinMethod::Plain) {
            BuiltinMethod::ChanSend => {
                let v = args.remove(0);
                let ok = if let Some(sc) = sched { ch.send_det(v, sc)? } else { ch.send(v) };
                (Value::Bool(ok), false)
            }
            BuiltinMethod::ChanTrySend => {
                let v = args.remove(0);
                let ok = if let Some(sc) = sched { ch.try_send_det(v, sc)? } else { ch.try_send(v) };
                (Value::Bool(ok), false)
            }
            BuiltinMethod::ChanRecv => {
                let item = if let Some(sc) = sched { ch.recv_det(sc)? } else { ch.recv() };
                (Value::Option(item.map(Box::new)), false)
            }
            BuiltinMethod::ChanTryRecv => {
                let item = if let Some(sc) = sched { ch.try_recv_det(sc)? } else { ch.try_recv() };
                (Value::Option(item.map(Box::new)), false)
            }
            BuiltinMethod::ChanClose => {
                if let Some(sc) = sched { ch.close_det(sc)?; } else { ch.close(); }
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
                let prev_cap = v.capacity();
                v.push(args.remove(0));
                if v.capacity() > prev_cap {
                    allocs.record_alloc(((v.capacity() - prev_cap) as u64).saturating_mul(8));
                }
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
                let prev_cap = v.capacity();
                v.reserve((n as usize).min(1_048_576));
                if v.capacity() > prev_cap {
                    allocs.record_alloc(((v.capacity() - prev_cap) as u64).saturating_mul(8));
                }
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
                let is_new = !m.contains_key(&k);
                let prev_len = m.len();
                let res = m.insert(k, args.remove(1)).map(Box::new);
                if is_new && (prev_len == 0 || prev_len % 11 == 0) {
                    allocs.record_alloc(64);
                }
                Ok((Value::Option(res), true))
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
                let prev_cap = b.capacity();
                b.push(u8::try_from(byte).map_err(|_| "byte out of range")?);
                if b.capacity() > prev_cap {
                    allocs.record_alloc((b.capacity() - prev_cap) as u64);
                }
                Ok((Value::Unit, true))
            }
            "extend_str" => {
                let Value::Str(s) = &args[0] else {
                    return Err("extend_str expects str".into());
                };
                let prev_cap = b.capacity();
                b.extend_from_slice(s.as_bytes());
                allocs.record_copy(s.len() as u64);
                if b.capacity() > prev_cap {
                    allocs.record_alloc((b.capacity() - prev_cap) as u64);
                }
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
            "find_byte" => {
                let (Value::U64(byte), Value::U64(from)) = (&args[0], &args[1]) else {
                    return Err("find_byte expects (u64, u64)".into());
                };
                let found = if *byte > 255 {
                    None
                } else if let Ok(start) = usize::try_from(*from) {
                    if start >= b.len() {
                        None
                    } else {
                        let target = *byte as u8;
                        b[start..]
                            .iter()
                            .position(|&x| x == target)
                            .map(|off| Box::new(Value::U64((start + off) as u64)))
                    }
                } else {
                    None
                };
                Ok((Value::Option(found), false))
            }
            "find_byte2" => {
                let (Value::U64(a), Value::U64(c), Value::U64(from)) =
                    (&args[0], &args[1], &args[2])
                else {
                    return Err("find_byte2 expects (u64, u64, u64)".into());
                };
                let found = if let Ok(start) = usize::try_from(*from) {
                    if start >= b.len() {
                        None
                    } else {
                        b[start..]
                            .iter()
                            .position(|&x| u64::from(x) == *a || u64::from(x) == *c)
                            .map(|off| Box::new(Value::U64((start + off) as u64)))
                    }
                } else {
                    None
                };
                Ok((Value::Option(found), false))
            }
            "rfind_byte" => {
                let (Value::U64(byte), Value::U64(start), Value::U64(end)) =
                    (&args[0], &args[1], &args[2])
                else {
                    return Err("rfind_byte expects (u64, u64, u64)".into());
                };
                let found = if *byte > 255 {
                    None
                } else if let Ok(s) = usize::try_from(*start) {
                    let e = usize::try_from(*end).unwrap_or(usize::MAX).min(b.len());
                    if s >= e {
                        None
                    } else {
                        let target = *byte as u8;
                        b[s..e]
                            .iter()
                            .rposition(|&x| x == target)
                            .map(|off| Box::new(Value::U64((s + off) as u64)))
                    }
                } else {
                    None
                };
                Ok((Value::Option(found), false))
            }
            "count_byte" => {
                let (Value::U64(byte), Value::U64(start), Value::U64(end)) =
                    (&args[0], &args[1], &args[2])
                else {
                    return Err("count_byte expects (u64, u64, u64)".into());
                };
                let count = if *byte > 255 {
                    0u64
                } else if let Ok(s) = usize::try_from(*start) {
                    let e = usize::try_from(*end).unwrap_or(usize::MAX).min(b.len());
                    if s >= e {
                        0u64
                    } else {
                        let target = *byte as u8;
                        b[s..e].iter().filter(|&&x| x == target).count() as u64
                    }
                } else {
                    0u64
                };
                Ok((Value::U64(count), false))
            }
            "find_json_escape" => {
                let Value::U64(from) = &args[0] else {
                    return Err("find_json_escape expects (u64)".into());
                };
                let found = if let Ok(start) = usize::try_from(*from)
                    && start < b.len()
                {
                    b[start..]
                        .iter()
                        .position(|&c| c < 0x20 || c == b'"' || c == b'\\')
                        .map(|off| Box::new(Value::U64((start + off) as u64)))
                } else {
                    None
                };
                Ok((Value::Option(found), false))
            }
            "to_ascii_lowercase" => {
                if !b.is_empty() {
                    allocs.record_alloc(b.len() as u64);
                }
                allocs.record_copy(b.len() as u64);
                Ok((Value::Bytes(b.to_ascii_lowercase()), false))
            }
            "contains" => {
                let pat: &[u8] = match &args[0] {
                    Value::Bytes(p) => p.as_slice(),
                    Value::Str(s) => s.as_bytes(),
                    _ => return Err("contains expects Bytes or str".into()),
                };
                Ok((
                    Value::Bool(pat.is_empty() || b.windows(pat.len()).any(|w| w == pat)),
                    false,
                ))
            }
            "starts_with" => {
                let pat: &[u8] = match &args[0] {
                    Value::Bytes(p) => p.as_slice(),
                    Value::Str(s) => s.as_bytes(),
                    _ => return Err("starts_with expects Bytes or str".into()),
                };
                Ok((Value::Bool(b.starts_with(pat)), false))
            }
            "ends_with" => {
                let pat: &[u8] = match &args[0] {
                    Value::Bytes(p) => p.as_slice(),
                    Value::Str(s) => s.as_bytes(),
                    _ => return Err("ends_with expects Bytes or str".into()),
                };
                Ok((Value::Bool(b.ends_with(pat)), false))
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
            "to_ascii_lowercase" => {
                if !s.is_empty() {
                    allocs.record_alloc(s.len() as u64);
                }
                allocs.record_copy(s.len() as u64);
                Ok((Value::Str(s.to_ascii_lowercase()), false))
            }
            "as_bytes" => {
                if !s.is_empty() {
                    allocs.record_alloc(s.len() as u64);
                }
                allocs.record_copy(s.len() as u64);
                Ok((Value::Bytes(s.as_bytes().to_vec()), false))
            }
            "trim" => {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    allocs.record_alloc(trimmed.len() as u64);
                }
                allocs.record_copy(trimmed.len() as u64);
                Ok((Value::Str(trimmed.to_string()), false))
            }
            "eq_ignore_ascii_case" => {
                let Value::Str(p) = &args[0] else {
                    return Err("eq_ignore_ascii_case expects str".into());
                };
                Ok((Value::Bool(s.eq_ignore_ascii_case(p)), false))
            }
            "to_string" => {
                if !s.is_empty() {
                    allocs.record_alloc(s.len() as u64);
                }
                allocs.record_copy(s.len() as u64);
                Ok((Value::Str(s.clone()), false))
            }
            "push_str" => {
                let Value::Str(p) = &args[0] else {
                    return Err("push_str expects str".into());
                };
                let prev_cap = s.capacity();
                s.push_str(p);
                allocs.record_copy(p.len() as u64);
                if s.capacity() > prev_cap {
                    allocs.record_alloc((s.capacity() - prev_cap) as u64);
                }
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
        "wrapping_add" => {
            let Value::U64(r) = args[0] else {
                return Err("u64 expected".into());
            };
            Ok((Value::U64(n.wrapping_add(r)), false))
        }
        "wrapping_sub" => {
            let Value::U64(r) = args[0] else {
                return Err("u64 expected".into());
            };
            Ok((Value::U64(n.wrapping_sub(r)), false))
        }
        "wrapping_mul" => {
            let Value::U64(r) = args[0] else {
                return Err("u64 expected".into());
            };
            Ok((Value::U64(n.wrapping_mul(r)), false))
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
        "checked_mul" => {
            let Value::U64(r) = args[0] else {
                return Err("u64 expected".into());
            };
            Ok((
                Value::Option(n.checked_mul(r).map(|x| Box::new(Value::U64(x)))),
                false,
            ))
        }
        "checked_div" => {
            let Value::U64(r) = args[0] else {
                return Err("u64 expected".into());
            };
            Ok((
                Value::Option(n.checked_div(r).map(|x| Box::new(Value::U64(x)))),
                false,
            ))
        }
        "checked_rem" => {
            let Value::U64(r) = args[0] else {
                return Err("u64 expected".into());
            };
            Ok((
                Value::Option(n.checked_rem(r).map(|x| Box::new(Value::U64(x)))),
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
        "wrapping_add" => {
            let Value::I32(r) = args[0] else {
                return Err("i32 expected".into());
            };
            Ok((Value::I32(n.wrapping_add(r)), false))
        }
        "wrapping_sub" => {
            let Value::I32(r) = args[0] else {
                return Err("i32 expected".into());
            };
            Ok((Value::I32(n.wrapping_sub(r)), false))
        }
        "wrapping_mul" => {
            let Value::I32(r) = args[0] else {
                return Err("i32 expected".into());
            };
            Ok((Value::I32(n.wrapping_mul(r)), false))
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
        "checked_mul" => {
            let Value::I32(r) = args[0] else {
                return Err("i32 expected".into());
            };
            Ok((
                Value::Option(n.checked_mul(r).map(|x| Box::new(Value::I32(x)))),
                false,
            ))
        }
        "checked_div" => {
            let Value::I32(r) = args[0] else {
                return Err("i32 expected".into());
            };
            Ok((
                Value::Option(n.checked_div(r).map(|x| Box::new(Value::I32(x)))),
                false,
            ))
        }
        "checked_rem" => {
            let Value::I32(r) = args[0] else {
                return Err("i32 expected".into());
            };
            Ok((
                Value::Option(n.checked_rem(r).map(|x| Box::new(Value::I32(x)))),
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
        "wrapping_add" => {
            let Value::I64(r) = args[0] else {
                return Err("i64 expected".into());
            };
            Ok((Value::I64(n.wrapping_add(r)), false))
        }
        "wrapping_sub" => {
            let Value::I64(r) = args[0] else {
                return Err("i64 expected".into());
            };
            Ok((Value::I64(n.wrapping_sub(r)), false))
        }
        "wrapping_mul" => {
            let Value::I64(r) = args[0] else {
                return Err("i64 expected".into());
            };
            Ok((Value::I64(n.wrapping_mul(r)), false))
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
        "checked_mul" => {
            let Value::I64(r) = args[0] else {
                return Err("i64 expected".into());
            };
            Ok((
                Value::Option(n.checked_mul(r).map(|x| Box::new(Value::I64(x)))),
                false,
            ))
        }
        "checked_div" => {
            let Value::I64(r) = args[0] else {
                return Err("i64 expected".into());
            };
            Ok((
                Value::Option(n.checked_div(r).map(|x| Box::new(Value::I64(x)))),
                false,
            ))
        }
        "checked_rem" => {
            let Value::I64(r) = args[0] else {
                return Err("i64 expected".into());
            };
            Ok((
                Value::Option(n.checked_rem(r).map(|x| Box::new(Value::I64(x)))),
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

const SHIFT_FAULT: &str = "shift amount out of range";

/// Names the two faults Rust panics on for `/` and `%`.
fn div_fault(zero: bool) -> &'static str {
    if zero {
        "division by zero"
    } else {
        "division overflow"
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
            BinOp::Div => Value::U64(a.checked_div(b).ok_or(div_fault(b == 0))?),
            BinOp::Rem => Value::U64(a.checked_rem(b).ok_or(div_fault(b == 0))?),
            BinOp::BitXor => Value::U64(a ^ b),
            BinOp::Shl | BinOp::Shr => {
                let n = u32::try_from(b).map_err(|_| SHIFT_FAULT)?;
                let v = if op == BinOp::Shl {
                    a.checked_shl(n)
                } else {
                    a.checked_shr(n)
                };
                Value::U64(v.ok_or(SHIFT_FAULT)?)
            }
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
            BinOp::Div => Value::I32(a.checked_div(b).ok_or(div_fault(b == 0))?),
            BinOp::Rem => Value::I32(a.checked_rem(b).ok_or(div_fault(b == 0))?),
            BinOp::BitXor => Value::I32(a ^ b),
            BinOp::Shl | BinOp::Shr => {
                let n = u32::try_from(b).map_err(|_| SHIFT_FAULT)?;
                let v = if op == BinOp::Shl {
                    a.checked_shl(n)
                } else {
                    a.checked_shr(n)
                };
                Value::I32(v.ok_or(SHIFT_FAULT)?)
            }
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
            BinOp::Div => Value::I64(a.checked_div(b).ok_or(div_fault(b == 0))?),
            BinOp::Rem => Value::I64(a.checked_rem(b).ok_or(div_fault(b == 0))?),
            BinOp::BitXor => Value::I64(a ^ b),
            BinOp::Shl | BinOp::Shr => {
                let n = u32::try_from(b).map_err(|_| SHIFT_FAULT)?;
                let v = if op == BinOp::Shl {
                    a.checked_shl(n)
                } else {
                    a.checked_shr(n)
                };
                Value::I64(v.ok_or(SHIFT_FAULT)?)
            }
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
        (Value::Bytes(a), Value::Bytes(b)) => Ok(match op {
            BinOp::Lt => Value::Bool(a < b),
            BinOp::Le => Value::Bool(a <= b),
            BinOp::Gt => Value::Bool(a > b),
            BinOp::Ge => Value::Bool(a >= b),
            _ => return Err("invalid Bytes binop".into()),
        }),
        (Value::Bool(a), Value::Bool(b)) => Ok(match op {
            BinOp::Lt => Value::Bool(a < b),
            BinOp::Le => Value::Bool(a <= b),
            BinOp::Gt => Value::Bool(a > b),
            BinOp::Ge => Value::Bool(a >= b),
            _ => return Err("invalid bool binop".into()),
        }),
        (
            Value::Refined { ty: t1, inner: a },
            Value::Refined { ty: t2, inner: b },
        ) if t1 == t2 => eval_binop(op, *a, *b),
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
    run_main_project_with_options(path, live_print, true, false)
}

pub fn run_main_project_with_scheduler(
    path: &Path,
    live_print: bool,
    extra_args: &[String],
    enforce_contracts: bool,
    enforce_budgets: bool,
    sched: Arc<DetScheduler>,
) -> Result<(InterpOutput, Vec<String>), (String, Vec<String>)> {
    let program = crate::check_program_path(path).map_err(|e| (e, Vec::new()))?;
    let _root = sched.bind_root();
    crate::stdlib::set_interp_cli_args(Some(extra_args.to_vec()));
    let rt = Runtime::new(&program.generics.mono, live_print)
        .with_enforcement(enforce_contracts, enforce_budgets)
        .with_scheduler(Arc::clone(&sched));
    let res = rt.call_fn("main", Vec::new());
    crate::stdlib::set_interp_cli_args(None);
    let trace = sched.trace_lines();
    match res {
        Ok(val) => {
            if let Some(err) = sched.aborted_error() { return Err((err, trace)); }
            let stdout = rt.stdout.lock().unwrap_or_else(|e| e.into_inner()).clone();
            Ok((InterpOutput { stdout, return_val: val }, trace))
        }
        Err(e) => {
            sched.abort(e.clone());
            Err((sched.aborted_error().unwrap_or(e), sched.trace_lines()))
        }
    }
}

pub fn run_main_project_with_options(
    path: &Path,
    live_print: bool,
    enforce_contracts: bool,
    enforce_budgets: bool,
) -> Result<InterpOutput, String> {
    let program = crate::check_program_path(path)?;
    let rt = Runtime::new(&program.generics.mono, live_print)
        .with_enforcement(enforce_contracts, enforce_budgets);
    let val = rt.call_fn("main", Vec::new())?;
    let stdout = rt.stdout.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(InterpOutput {
        stdout,
        return_val: val,
    })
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

pub(crate) fn run_bench_mono_with_alloc(
    mono: &MonoPlan,
    filter: Option<&str>,
    fixed_iters: Option<u64>,
) -> Result<Vec<(BenchRunResult, AllocStats)>, String> {
    let mut results = Vec::new();
    for b in &mono.benches {
        if let Some(flt) = filter
            && !b.name.contains(flt)
        {
            continue;
        }
        let rt = Runtime::new(mono, false);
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
            let target_ns: u128 = 50_000_000;
            ((target_ns / one_ns) as u64).clamp(1, 100_000)
        };
        let start = Instant::now();
        for _ in 0..iters {
            let mut env = Env::new();
            rt.eval_block(&b.body, &mut env, None)?;
        }
        let total_ns = start.elapsed().as_nanos().max(1);
        // Measure one clean post-warmup iteration for per-op logical allocations/copies and peak bytes.
        rt.allocs.reset();
        {
            let mut env = Env::new();
            rt.eval_block(&b.body, &mut env, None)?;
        }
        let stats = rt.allocs.snapshot();
        results.push((
            BenchRunResult {
                name: b.name.clone(),
                iters,
                total_ns,
                ns_per_op: (total_ns as f64) / (iters as f64),
            },
            stats,
        ));
    }
    for f in &mono.functions {
        if !f.mangled_name.starts_with("bench_") || !f.params.is_empty() {
            continue;
        }
        if let Some(flt) = filter
            && !f.mangled_name.contains(flt)
        {
            continue;
        }
        let rt = Runtime::new(mono, false);
        let _ = rt.call_fn(&f.mangled_name, Vec::new())?;
        let iters = if let Some(n) = fixed_iters {
            n.max(1)
        } else {
            let probe_start = Instant::now();
            let _ = rt.call_fn(&f.mangled_name, Vec::new())?;
            let one_ns = probe_start.elapsed().as_nanos().max(1);
            let target_ns: u128 = 50_000_000;
            ((target_ns / one_ns) as u64).clamp(1, 100_000)
        };
        let start = Instant::now();
        for _ in 0..iters {
            let _ = rt.call_fn(&f.mangled_name, Vec::new())?;
        }
        let total_ns = start.elapsed().as_nanos().max(1);
        rt.allocs.reset();
        let _ = rt.call_fn(&f.mangled_name, Vec::new())?;
        let stats = rt.allocs.snapshot();
        results.push((
            BenchRunResult {
                name: f.mangled_name.clone(),
                iters,
                total_ns,
                ns_per_op: (total_ns as f64) / (iters as f64),
            },
            stats,
        ));
    }
    Ok(results)
}

pub fn run_benches_project_with_alloc(
    path: &Path,
    filter: Option<&str>,
    fixed_iters: Option<u64>,
) -> Result<Vec<(BenchRunResult, AllocStats)>, String> {
    let program = crate::check_program_path(path)?;
    run_bench_mono_with_alloc(&program.generics.mono, filter, fixed_iters)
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
