//! Tier 2 (RFC §5.2 #4): Interpreter-Only Deterministic Concurrency Scheduler.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`), zero external dependencies.
//! Implements a single-permit serialized scheduler (Shuttle/Loom pattern) over
//! `interp.rs` tasks (`scope`/`spawn`, `Chan`, `select`, `WaitGroup`, `AtomicU64`,
//! `std::time::{sleep_ms, monotonic_ms, now_unix_ms}`, and bounded loop quanta):
//! - At most one task holds the scheduler permit at any instant (zero OS-thread races).
//! - Virtual clock advances instantaneously to the earliest timer when no task is ready.
//! - Instant deterministic deadlock detection (`E-SCHED-DEADLOCK`) with task/resource trace.
//! - Policies: PCT (Probabilistic Concurrency Testing, depth 3), `random`, and `rr`.
//! - Self-contained `bs1_<hex>` schedule (+ optional tape) replay tokens.

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};

pub type TaskId = u64;
pub type ScopeId = u64;
pub type ResourceId = u64;

/// Default statement quantum between cooperative loop-backedge yields.
pub const DEFAULT_QUANTUM_STEPS: u64 = 32;
/// Virtual Unix epoch base (`2026-01-01T00:00:00Z` in ms) for deterministic `now_unix_ms()`.
pub const VIRTUAL_UNIX_EPOCH_MS: u64 = 1_767_225_600_000;
const MAX_TRACE_EVENTS: usize = 128;
const MAX_REPLAY_BYTES: usize = 65_536;

thread_local! {
    static CURRENT_TID: Cell<Option<TaskId>> = const { Cell::new(None) };
}

#[inline]
pub fn current_task_id() -> Option<TaskId> {
    CURRENT_TID.with(Cell::get)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedPolicy {
    Pct,
    Random,
    RoundRobin,
}

impl SchedPolicy {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pct" => Ok(Self::Pct),
            "random" | "rand" => Ok(Self::Random),
            "rr" | "round-robin" | "round_robin" => Ok(Self::RoundRobin),
            other => Err(format!(
                "invalid `--sched-policy` value `{other}`: expected `pct`, `random`, or `rr`"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pct => "pct",
            Self::Random => "random",
            Self::RoundRobin => "rr",
        }
    }

    const fn to_u8(self) -> u8 {
        match self {
            Self::Pct => 0,
            Self::Random => 1,
            Self::RoundRobin => 2,
        }
    }

    fn from_u8(v: u8) -> Result<Self, String> {
        match v {
            0 => Ok(Self::Pct),
            1 => Ok(Self::Random),
            2 => Ok(Self::RoundRobin),
            _ => Err(format!("invalid schedule policy byte `{v}` in `bs1_` token")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedReplay {
    pub policy: SchedPolicy,
    pub seed: u64,
    pub case_idx: u64,
    pub tape_bytes: Vec<u8>,
}

/// Encode a deterministic schedule (+ optional tape bytes) as a compact `bs1_<hex>` token.
pub fn encode_sched_replay_token(
    policy: SchedPolicy,
    seed: u64,
    case_idx: u64,
    tape_bytes: &[u8],
) -> String {
    let tape_bytes = if tape_bytes.len() > MAX_REPLAY_BYTES { &tape_bytes[..MAX_REPLAY_BYTES] } else { tape_bytes };
    let mut raw = Vec::with_capacity(22 + tape_bytes.len());
    raw.push(1u8); // version 1
    raw.push(policy.to_u8());
    raw.extend_from_slice(&seed.to_le_bytes());
    raw.extend_from_slice(&case_idx.to_le_bytes());
    raw.extend_from_slice(&(tape_bytes.len() as u32).to_le_bytes());
    raw.extend_from_slice(tape_bytes);
    let mut out = String::with_capacity(4 + raw.len() * 2);
    out.push_str("bs1_");
    for b in raw {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Decode a `bs1_<hex>` schedule replay token.
pub fn decode_sched_replay_token(token: &str) -> Result<SchedReplay, String> {
    let trimmed = token.trim();
    let Some(hex) = trimmed.strip_prefix("bs1_") else {
        return Err(format!(
            "invalid schedule replay token `{trimmed}`: expected `bs1_<hex>` prefix"
        ));
    };
    if !hex.len().is_multiple_of(2) {
        return Err(format!(
            "invalid schedule replay token `{trimmed}`: odd hex length ({})",
            hex.len()
        ));
    }
    let byte_len = hex.len() / 2;
    if byte_len < 22 || byte_len > 22 + MAX_REPLAY_BYTES {
        return Err(format!(
            "invalid schedule replay token `{trimmed}`: payload size {byte_len} out of range"
        ));
    }
    let mut raw = Vec::with_capacity(byte_len);
    let hb = hex.as_bytes();
    for i in (0..hb.len()).step_by(2) {
        let hi = hex_nibble(hb[i])
            .ok_or_else(|| format!("invalid hex digit in schedule replay token `{trimmed}`"))?;
        let lo = hex_nibble(hb[i + 1])
            .ok_or_else(|| format!("invalid hex digit in schedule replay token `{trimmed}`"))?;
        raw.push((hi << 4) | lo);
    }
    if raw[0] != 1 {
        return Err(format!(
            "unsupported `bs1_` schedule replay version `{}`",
            raw[0]
        ));
    }
    let policy = SchedPolicy::from_u8(raw[1])?;
    let seed = u64::from_le_bytes(raw[2..10].try_into().unwrap());
    let case_idx = u64::from_le_bytes(raw[10..18].try_into().unwrap());
    let tape_len = u32::from_le_bytes(raw[18..22].try_into().unwrap()) as usize;
    if 22 + tape_len != raw.len() {
        return Err(format!(
            "corrupt `bs1_` schedule replay token: declared tape_len={tape_len}, actual={}",
            raw.len() - 22
        ));
    }
    Ok(SchedReplay {
        policy,
        seed,
        case_idx,
        tape_bytes: raw[22..].to_vec(),
    })
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct SplitMixRng {
    state: u64,
}

impl SplitMixRng {
    fn new(seed: u64, case_idx: u64) -> Self {
        let s0 = Self::mix(seed ^ 0x51A6_D375_C4ED_0001);
        let c0 = Self::mix(case_idx.wrapping_add(1).wrapping_mul(0xbf58_476d_1ce4_e5b9));
        Self {
            state: s0.wrapping_add(c0),
        }
    }

    #[inline]
    fn mix(mut z: u64) -> u64 {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        Self::mix(self.state)
    }

    #[inline]
    fn below(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }
}

#[derive(Debug, Clone)]
pub enum BlockReason {
    ChanSend(ResourceId),
    ChanRecv(ResourceId),
    Select { chans: Vec<ResourceId>, wake_at_ms: Option<u64> },
    WaitGroup(ResourceId),
    Sleep { wake_at_ms: u64 },
    ScopeJoin(ScopeId),
}

impl BlockReason {
    fn wake_at_ms(&self) -> Option<u64> {
        match self {
            Self::Sleep { wake_at_ms } => Some(*wake_at_ms),
            Self::Select { wake_at_ms, .. } => *wake_at_ms,
            _ => None,
        }
    }
}

impl fmt::Display for BlockReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChanSend(id) => write!(f, "chan#{id}.send"),
            Self::ChanRecv(id) => write!(f, "chan#{id}.recv"),
            Self::Select { chans, wake_at_ms } => {
                write!(f, "select(")?;
                for (i, c) in chans.iter().enumerate() {
                    if i > 0 { write!(f, ",")?; }
                    write!(f, "chan#{c}")?;
                }
                if let Some(t) = wake_at_ms { write!(f, ",timeout@{t}ms")?; }
                write!(f, ")")
            }
            Self::WaitGroup(id) => write!(f, "wg#{id}.wait"),
            Self::Sleep { wake_at_ms } => write!(f, "sleep@{wake_at_ms}ms"),
            Self::ScopeJoin(sid) => write!(f, "scope#{sid}.join"),
        }
    }
}

#[derive(Debug, Clone)]
enum TaskStatus { Ready, Blocked(BlockReason), Finished }

#[derive(Debug)]
struct TaskEntry {
    gate: Arc<(Mutex<bool>, Condvar)>,
    status: TaskStatus,
    priority: i64,
    parent_scope: Option<ScopeId>,
    timed_out: bool,
    quantum_steps: u64,
    last_run_decision: u64,
}

#[derive(Debug)]
struct ScopeEntry {
    live_children: usize,
    waiting_parent: Option<TaskId>,
}

#[derive(Debug)]
struct SchedState {
    policy: SchedPolicy,
    rng: SplitMixRng,
    tasks: BTreeMap<TaskId, TaskEntry>,
    scopes: BTreeMap<ScopeId, ScopeEntry>,
    running: Option<TaskId>,
    next_tid: TaskId,
    next_scope_id: ScopeId,
    next_resource_id: ResourceId,
    virtual_clock_ms: u64,
    quantum_steps: u64,
    had_concurrency: bool,
    aborted: Option<String>,
    multi_ready_decisions: u64,
    pct_change_points: [u64; 2],
    pct_next_low_prio: i64,
    last_rr_tid: TaskId,
    last_picked_tid: Option<TaskId>,
    consecutive_picks: u64,
    decisions_since_clock: u64,
    trace: VecDeque<String>,
}

impl SchedState {
    fn push_trace(&mut self, msg: String) {
        if self.trace.len() >= MAX_TRACE_EVENTS { self.trace.pop_front(); }
        self.trace.push_back(format!("t={}ms {msg}", self.virtual_clock_ms));
    }

    fn next_initial_priority(&mut self) -> i64 {
        1 + (self.rng.next_u64() % 1_000_000) as i64
    }

    fn wake_gate(gate: &Arc<(Mutex<bool>, Condvar)>) {
        let mut g = gate.0.lock().unwrap_or_else(|e| e.into_inner());
        *g = true;
        gate.1.notify_all();
    }

    fn abort_all_locked(&mut self, reason: String) {
        if self.aborted.is_none() {
            self.push_trace(format!("ABORT: {reason}"));
            self.aborted = Some(reason);
        }
        let gates: Vec<_> = self.tasks.values().map(|t| Arc::clone(&t.gate)).collect();
        for gate in gates { Self::wake_gate(&gate); }
    }

    fn schedule_next_locked(&mut self) {
        if self.aborted.is_some() {
            let gates: Vec<_> = self.tasks.values().map(|t| Arc::clone(&t.gate)).collect();
            for gate in gates { Self::wake_gate(&gate); }
            return;
        }
        loop {
            let ready: Vec<TaskId> = self.tasks.iter()
                .filter_map(|(&tid, e)| matches!(e.status, TaskStatus::Ready).then_some(tid))
                .collect();

            // H2: Advance virtual clock periodically when timers are pending alongside active spinners.
            let pending_timer = self.tasks.values()
                .filter_map(|t| match &t.status { TaskStatus::Blocked(r) => r.wake_at_ms(), _ => None })
                .min();
            if !ready.is_empty() && let Some(target_ms) = pending_timer {
                self.decisions_since_clock = self.decisions_since_clock.saturating_add(1);
                if self.decisions_since_clock >= 32 {
                    self.decisions_since_clock = 0;
                    let rem = target_ms.saturating_sub(self.virtual_clock_ms);
                    let step = rem.div_ceil(4).max(1);
                    let next_clock = self.virtual_clock_ms.saturating_add(step).min(target_ms);
                    let delta = next_clock.saturating_sub(self.virtual_clock_ms);
                    if delta > 0 {
                        self.virtual_clock_ms = next_clock;
                        self.push_trace(format!("[clock +{delta}ms (spin-relief)]"));
                    }
                    let mut woke = false;
                    for entry in self.tasks.values_mut() {
                        let expired = matches!(
                            &entry.status,
                            TaskStatus::Blocked(r) if r.wake_at_ms().is_some_and(|w| w <= next_clock)
                        );
                        if expired {
                            entry.status = TaskStatus::Ready;
                            entry.timed_out = true;
                            woke = true;
                        }
                    }
                    if woke { continue; }
                }
            } else if pending_timer.is_none() {
                self.decisions_since_clock = 0;
            }

            if !ready.is_empty() {
                let next_tid = if ready.len() == 1 {
                    ready[0]
                } else {
                    self.multi_ready_decisions = self.multi_ready_decisions.wrapping_add(1);
                    let step = self.multi_ready_decisions;
                    match self.policy {
                        SchedPolicy::Pct => {
                            if step == self.pct_change_points[0] || step == self.pct_change_points[1] {
                                if let Some(&top) = ready.iter().max_by_key(|&&tid| {
                                    (self.tasks[&tid].priority, std::cmp::Reverse(tid))
                                }) {
                                    let low = self.pct_next_low_prio;
                                    self.pct_next_low_prio -= 1;
                                    if let Some(e) = self.tasks.get_mut(&top) { e.priority = low; }
                                    self.push_trace(format!("PCT priority-drop T{top} -> {low} (step {step})"));
                                }
                            }
                            let best = *ready.iter().max_by_key(|&&tid| {
                                (self.tasks[&tid].priority, std::cmp::Reverse(tid))
                            }).unwrap();
                            let starved = ready.iter().any(|&t| {
                                step.saturating_sub(self.tasks[&t].last_run_decision) >= 32
                            });
                            let picked = if starved || (self.last_picked_tid == Some(best) && self.consecutive_picks >= 16) {
                                *ready.iter().min_by_key(|&&tid| (self.tasks[&tid].last_run_decision, tid)).unwrap()
                            } else {
                                best
                            };
                            if self.last_picked_tid == Some(picked) { self.consecutive_picks += 1; }
                            else { self.last_picked_tid = Some(picked); self.consecutive_picks = 1; }
                            picked
                        }
                        SchedPolicy::Random => ready[self.rng.below(ready.len())],
                        SchedPolicy::RoundRobin => {
                            let picked = ready.iter().copied().find(|&t| t > self.last_rr_tid).unwrap_or(ready[0]);
                            self.last_rr_tid = picked;
                            picked
                        }
                    }
                };
                self.running = Some(next_tid);
                let now_step = self.multi_ready_decisions;
                if let Some(e) = self.tasks.get_mut(&next_tid) {
                    e.last_run_decision = now_step;
                    let gate = Arc::clone(&e.gate);
                    Self::wake_gate(&gate);
                }
                return;
            }

            let min_wake = self.tasks.values()
                .filter_map(|t| match &t.status {
                    TaskStatus::Blocked(r) => r.wake_at_ms(),
                    _ => None,
                })
                .min();

            if let Some(target_ms) = min_wake {
                self.decisions_since_clock = 0;
                let delta = target_ms.saturating_sub(self.virtual_clock_ms);
                self.virtual_clock_ms = self.virtual_clock_ms.max(target_ms);
                self.push_trace(format!("[clock +{delta}ms]"));
                for entry in self.tasks.values_mut() {
                    let expired = matches!(
                        &entry.status,
                        TaskStatus::Blocked(r) if r.wake_at_ms().is_some_and(|w| w <= target_ms)
                    );
                    if expired {
                        entry.status = TaskStatus::Ready;
                        entry.timed_out = true;
                    }
                }
                continue;
            }

            let mut blocked_desc = Vec::new();
            for (&tid, entry) in &self.tasks {
                if let TaskStatus::Blocked(reason) = &entry.status {
                    blocked_desc.push(format!("T{tid} waiting on {reason}"));
                }
            }
            if !blocked_desc.is_empty() {
                let msg = format!(
                    "E-SCHED-DEADLOCK: deterministic deadlock at t={}ms ({} task(s) blocked: {})",
                    self.virtual_clock_ms, blocked_desc.len(), blocked_desc.join(", ")
                );
                self.abort_all_locked(msg);
            }
            return;
        }
    }
}

#[derive(Debug)]
pub struct DetScheduler {
    pub policy: SchedPolicy,
    pub seed: u64,
    pub case_idx: u64,
    inner: Mutex<SchedState>,
}

pub struct RootTaskGuard {
    sched: Arc<DetScheduler>,
    prev_tid: Option<TaskId>,
}

impl Drop for RootTaskGuard {
    fn drop(&mut self) {
        CURRENT_TID.with(|c| c.set(self.prev_tid));
        let mut st = self.sched.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = st.tasks.get_mut(&0) { t.status = TaskStatus::Finished; }
        if st.running == Some(0) {
            st.running = None;
            st.schedule_next_locked();
        }
    }
}

pub struct SpawnedTaskGuard {
    sched: Arc<DetScheduler>,
    tid: TaskId,
    prev_tid: Option<TaskId>,
}

impl Drop for SpawnedTaskGuard {
    fn drop(&mut self) {
        CURRENT_TID.with(|c| c.set(self.prev_tid));
        let mut st = self.sched.inner.lock().unwrap_or_else(|e| e.into_inner());
        let parent_scope = st.tasks.get(&self.tid).and_then(|t| t.parent_scope);
        if let Some(t) = st.tasks.get_mut(&self.tid) { t.status = TaskStatus::Finished; }
        st.push_trace(format!("T{} finish", self.tid));
        if let Some(sid) = parent_scope
            && let Some(sc) = st.scopes.get_mut(&sid)
        {
            sc.live_children = sc.live_children.saturating_sub(1);
            if sc.live_children == 0
                && let Some(parent_tid) = sc.waiting_parent.take()
                && let Some(pt) = st.tasks.get_mut(&parent_tid)
                && matches!(pt.status, TaskStatus::Blocked(BlockReason::ScopeJoin(s)) if s == sid)
            {
                pt.status = TaskStatus::Ready;
            }
        }
        if st.running == Some(self.tid) {
            st.running = None;
            st.schedule_next_locked();
        }
    }
}

impl DetScheduler {
    pub fn new(policy: SchedPolicy, seed: u64, case_idx: u64) -> Arc<Self> {
        let mut rng = SplitMixRng::new(seed, case_idx);
        let window: u64 = match case_idx % 5 { 0 => 4, 1 => 8, 2 => 16, 3 => 32, _ => 96 };
        let mut p1 = 1 + (rng.next_u64() % window);
        let mut p2 = 1 + (rng.next_u64() % window);
        if p1 == p2 { p2 = p1.saturating_add(1); }
        if p1 > p2 { std::mem::swap(&mut p1, &mut p2); }
        let root_prio = 1 + (rng.next_u64() % 1_000_000) as i64;
        let mut tasks = BTreeMap::new();
        tasks.insert(0, TaskEntry {
            gate: Arc::new((Mutex::new(true), Condvar::new())),
            status: TaskStatus::Ready,
            priority: root_prio,
            parent_scope: None,
            timed_out: false,
            quantum_steps: 0,
            last_run_decision: 0,
        });
        Arc::new(Self {
            policy, seed, case_idx,
            inner: Mutex::new(SchedState {
                policy, rng, tasks, scopes: BTreeMap::new(), running: Some(0),
                next_tid: 1, next_scope_id: 1, next_resource_id: 1,
                virtual_clock_ms: 0, quantum_steps: DEFAULT_QUANTUM_STEPS,
                had_concurrency: false, aborted: None, multi_ready_decisions: 0,
                pct_change_points: [p1, p2], pct_next_low_prio: -1, last_rr_tid: 0, last_picked_tid: None, consecutive_picks: 0, decisions_since_clock: 0,
                trace: VecDeque::with_capacity(MAX_TRACE_EVENTS),
            }),
        })
    }

    pub fn bind_root(self: &Arc<Self>) -> RootTaskGuard {
        let prev = CURRENT_TID.with(|c| { let p = c.get(); c.set(Some(0)); p });
        RootTaskGuard { sched: Arc::clone(self), prev_tid: prev }
    }

    pub fn alloc_resource_id(&self) -> ResourceId {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let id = st.next_resource_id;
        st.next_resource_id += 1;
        id
    }

    pub fn mark_concurrency(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).had_concurrency = true;
    }

    pub fn had_concurrency(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).had_concurrency
    }

    pub fn virtual_clock_ms(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).virtual_clock_ms
    }

    pub fn virtual_unix_ms(&self) -> u64 {
        VIRTUAL_UNIX_EPOCH_MS.saturating_add(self.virtual_clock_ms())
    }

    pub fn trace_lines(&self) -> Vec<String> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).trace.iter().cloned().collect()
    }

    pub fn record_trace(&self, msg: &str) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tid) = current_task_id() { st.push_trace(format!("T{tid} {msg}")); }
        else { st.push_trace(msg.to_string()); }
    }

    pub fn abort(&self, reason: String) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).abort_all_locked(reason);
    }

    pub fn aborted_error(&self) -> Option<String> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).aborted.clone()
    }

    pub fn choose_index(&self, len: usize, label: &str) -> usize {
        if len <= 1 { return 0; }
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.had_concurrency = true;
        let idx = st.rng.below(len);
        if let Some(tid) = current_task_id() {
            st.push_trace(format!("T{tid} {label} -> arm#{idx}/{len}"));
        }
        idx
    }

    pub fn enter_scope(&self) -> ScopeId {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let sid = st.next_scope_id;
        st.next_scope_id += 1;
        st.scopes.insert(sid, ScopeEntry { live_children: 0, waiting_parent: None });
        sid
    }

    pub fn register_spawn(&self, sid: ScopeId) -> TaskId {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.had_concurrency = true;
        let tid = st.next_tid;
        st.next_tid += 1;
        let prio = st.next_initial_priority();
        st.tasks.insert(tid, TaskEntry {
            gate: Arc::new((Mutex::new(false), Condvar::new())),
            status: TaskStatus::Ready,
            priority: prio,
            parent_scope: Some(sid),
            timed_out: false,
            quantum_steps: 0,
            last_run_decision: 0,
        });
        if let Some(sc) = st.scopes.get_mut(&sid) { sc.live_children += 1; }
        let parent = current_task_id().unwrap_or(0);
        st.push_trace(format!("T{parent} spawn T{tid} (scope#{sid})"));
        tid
    }

    pub fn enter_task(self: &Arc<Self>, tid: TaskId) -> Result<SpawnedTaskGuard, String> {
        let prev = CURRENT_TID.with(|c| { let p = c.get(); c.set(Some(tid)); p });
        let guard = SpawnedTaskGuard { sched: Arc::clone(self), tid, prev_tid: prev };
        let gate = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(err) = &st.aborted { return Err(err.clone()); }
            if st.running == Some(tid) { return Ok(guard); }
            Arc::clone(&st.tasks[&tid].gate)
        };
        Self::wait_gate(&gate);
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(err) = &st.aborted { return Err(err.clone()); }
        Ok(guard)
    }

    pub fn wait_scope_children(&self, sid: ScopeId) -> Result<(), String> {
        let Some(tid) = current_task_id() else { return Ok(()); };
        loop {
            let gate = {
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(err) = &st.aborted { return Err(err.clone()); }
                if st.scopes.get(&sid).map(|s| s.live_children).unwrap_or(0) == 0 {
                    st.scopes.remove(&sid);
                    return Ok(());
                }
                if let Some(sc) = st.scopes.get_mut(&sid) { sc.waiting_parent = Some(tid); }
                let gate = Arc::clone(&st.tasks[&tid].gate);
                *gate.0.lock().unwrap_or_else(|e| e.into_inner()) = false;
                if let Some(t) = st.tasks.get_mut(&tid) {
                    t.status = TaskStatus::Blocked(BlockReason::ScopeJoin(sid));
                }
                if st.running == Some(tid) {
                    st.running = None;
                    st.schedule_next_locked();
                }
                gate
            };
            Self::wait_gate(&gate);
        }
    }

    pub fn yield_point(&self, label: &str) -> Result<(), String> {
        let Some(tid) = current_task_id() else { return Ok(()); };
        let gate_opt = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(err) = &st.aborted { return Err(err.clone()); }
            if let Some(t) = st.tasks.get_mut(&tid) { t.quantum_steps = 0; }
            let others_active = st.tasks.iter().any(|(&o, e)| {
                o != tid && (matches!(e.status, TaskStatus::Ready)
                    || matches!(&e.status, TaskStatus::Blocked(r) if r.wake_at_ms().is_some()))
            });
            if !others_active { return Ok(()); }
            st.push_trace(format!("T{tid} yield({label})"));
            let gate = Arc::clone(&st.tasks[&tid].gate);
            *gate.0.lock().unwrap_or_else(|e| e.into_inner()) = false;
            if let Some(t) = st.tasks.get_mut(&tid) { t.status = TaskStatus::Ready; }
            if st.running == Some(tid) { st.running = None; }
            st.schedule_next_locked();
            if st.running == Some(tid) { None } else { Some(gate) }
        };
        if let Some(gate) = gate_opt {
            Self::wait_gate(&gate);
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(err) = &st.aborted { return Err(err.clone()); }
        }
        Ok(())
    }

    pub fn maybe_quantum_yield(&self) -> Result<(), String> {
        let Some(tid) = current_task_id() else { return Ok(()); };
        let should_yield = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(err) = &st.aborted { return Err(err.clone()); }
            let q = st.quantum_steps;
            let hit = st.tasks.get_mut(&tid).is_some_and(|t| {
                t.quantum_steps += 1;
                t.quantum_steps >= q
            });
            hit && st.tasks.iter().any(|(&o, e)| o != tid && (matches!(e.status, TaskStatus::Ready) || matches!(&e.status, TaskStatus::Blocked(r) if r.wake_at_ms().is_some())))
        };
        if should_yield { self.yield_point("quantum")?; }
        Ok(())
    }

    pub fn park_current(&self, reason: BlockReason) -> Result<bool, String> {
        let Some(tid) = current_task_id() else { return Ok(false); };
        let gate = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(err) = &st.aborted { return Err(err.clone()); }
            st.had_concurrency = true;
            st.push_trace(format!("T{tid} park({reason})"));
            let gate = Arc::clone(&st.tasks[&tid].gate);
            *gate.0.lock().unwrap_or_else(|e| e.into_inner()) = false;
            if let Some(t) = st.tasks.get_mut(&tid) {
                t.status = TaskStatus::Blocked(reason);
                t.timed_out = false;
                t.quantum_steps = 0;
            }
            if st.running == Some(tid) { st.running = None; }
            st.schedule_next_locked();
            gate
        };
        Self::wait_gate(&gate);
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(err) = &st.aborted { return Err(err.clone()); }
        Ok(st.tasks.get_mut(&tid).map(|t| std::mem::take(&mut t.timed_out)).unwrap_or(false))
    }

    pub fn sleep_ms(&self, ms: u64) -> Result<(), String> {
        self.mark_concurrency();
        if ms == 0 { return self.yield_point("sleep(0)"); }
        let wake_at_ms = self.virtual_clock_ms().saturating_add(ms);
        let _ = self.park_current(BlockReason::Sleep { wake_at_ms })?;
        Ok(())
    }

    pub fn wake_tasks(&self, tids: &[TaskId], label: &str) {
        if tids.is_empty() { return; }
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut woke_any = false;
        for &tid in tids {
            if let Some(t) = st.tasks.get_mut(&tid)
                && matches!(t.status, TaskStatus::Blocked(_))
            {
                t.status = TaskStatus::Ready;
                t.timed_out = false;
                woke_any = true;
            }
        }
        if woke_any {
            if let Some(cur) = current_task_id() {
                st.push_trace(format!("T{cur} wake({label}) -> {tids:?}"));
            }
        }
    }

    fn wait_gate(gate: &Arc<(Mutex<bool>, Condvar)>) {
        let mut g = gate.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*g { g = gate.1.wait(g).unwrap_or_else(|e| e.into_inner()); }
    }
}
