//! Wave E4A (`T1.5`): Deterministic `Tape` property testing, `bt1_` replay tokens, delta shrinking,
//! 5-label structured test verdicts (`blazar test --json`), finite-state `Model` checking, and
//! bounded semantic mutation testing (`blazar test --mutate`).
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`), zero external dependencies.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::time::Instant;

use crate::generics::MonoPlan;
use crate::interp::{Env, Runtime, TestRunResult, Value};
use crate::sched::{DetScheduler, SchedPolicy, decode_sched_replay_token, encode_sched_replay_token};
use crate::json::JsonValue;

pub const DEFAULT_SEED: u64 = 0x5EED_B1A2_u64;
pub const DEFAULT_TAPE_LEN: usize = 256;
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MAX_REPLAY_BYTES: usize = 65_536;
pub const MAX_SHRINK_STEPS: usize = 256;
pub const MAX_MUTANTS_DEFAULT: usize = 48;

// ---------------------------------------------------------------------------
// 1. Deterministic SplitMix64 Tape Generator & `bt1_` Replay Codec
// ---------------------------------------------------------------------------

#[inline]
fn splitmix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Deterministically generate `len` tape bytes from `(seed, case_idx)` using SplitMix64.
/// Matches the compiled Rust runtime (`MOD_TESTING`) bit-for-bit, including `--seed 0`.
pub fn generate_case_bytes(seed: u64, case_idx: u64, len: usize) -> Vec<u8> {
    let s0 = splitmix64(seed ^ 0x9e37_79b9_7f4a_7c15);
    let c0 = splitmix64(case_idx.wrapping_add(1).wrapping_mul(0xbf58_476d_1ce4_e5b9));
    let mut state = s0.wrapping_add(c0);
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let word = splitmix64(state);
        for b in word.to_le_bytes() {
            if out.len() < len {
                out.push(b);
            }
        }
    }
    out
}

/// Encode raw tape bytes as a compact, shell/JSON-safe replay token `bt1_<hex>`.
pub fn encode_replay_token(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(4 + bytes.len() * 2);
    out.push_str("bt1_");
    for &b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Decode a `bt1_<hex>` replay token into raw tape bytes.
pub fn decode_replay_token(token: &str) -> Result<Vec<u8>, String> {
    let trimmed = token.trim();
    let Some(hex) = trimmed.strip_prefix("bt1_") else {
        return Err(format!(
            "invalid replay token `{trimmed}`: expected `bt1_<hex>` prefix"
        ));
    };
    if !hex.len().is_multiple_of(2) {
        return Err(format!(
            "invalid replay token `{trimmed}`: odd hex length ({})",
            hex.len()
        ));
    }
    let byte_len = hex.len() / 2;
    if byte_len > MAX_REPLAY_BYTES {
        return Err(format!(
            "replay token exceeds maximum size ({byte_len} > {MAX_REPLAY_BYTES} bytes)"
        ));
    }
    let raw = hex.as_bytes();
    let mut out = Vec::with_capacity(byte_len);
    for i in (0..raw.len()).step_by(2) {
        let hi = hex_nibble(raw[i])
            .ok_or_else(|| format!("invalid hex digit in replay token `{trimmed}`"))?;
        let lo = hex_nibble(raw[i + 1])
            .ok_or_else(|| format!("invalid hex digit in replay token `{trimmed}`"))?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Deterministic byte-driven tape shrinking: binary chunk deletion followed by byte reduction.
pub fn shrink_tape_bytes<F>(initial: &[u8], mut fails: F) -> Vec<u8>
where
    F: FnMut(&[u8]) -> bool,
{
    let mut best = initial.to_vec();
    let mut steps = 0usize;

    // Quick check: empty tape fails?
    if !best.is_empty() && steps < MAX_SHRINK_STEPS {
        steps += 1;
        if fails(&[]) {
            return Vec::new();
        }
    }

    // Phase 1: Binary chunk deletion (ddmin-style).
    let mut chunk = (best.len() / 2).max(1);
    while !best.is_empty() && steps < MAX_SHRINK_STEPS {
        let mut removed_any = false;
        let mut pos = 0usize;
        while pos < best.len() && steps < MAX_SHRINK_STEPS {
            let end = (pos + chunk).min(best.len());
            if pos == 0 && end == best.len() {
                break;
            }
            let mut cand = Vec::with_capacity(best.len() - (end - pos));
            cand.extend_from_slice(&best[..pos]);
            cand.extend_from_slice(&best[end..]);
            steps += 1;
            if fails(&cand) {
                best = cand;
                removed_any = true;
            } else {
                pos += chunk;
            }
        }
        if !removed_any {
            if chunk == 1 {
                break;
            }
            chunk = (chunk / 2).max(1);
        } else {
            chunk = chunk.min(best.len().max(1));
        }
    }

    // Phase 2: Byte value reduction (binary search towards 0).
    for idx in 0..best.len() {
        if steps >= MAX_SHRINK_STEPS {
            break;
        }
        let orig = best[idx];
        if orig == 0 {
            continue;
        }
        // Try 0 first.
        best[idx] = 0;
        steps += 1;
        if fails(&best) {
            continue;
        }
        best[idx] = orig;

        let mut lo: u8 = 0;
        let mut hi: u8 = orig;
        while lo + 1 < hi && steps < MAX_SHRINK_STEPS {
            let mid = lo + (hi - lo) / 2;
            best[idx] = mid;
            steps += 1;
            if fails(&best) {
                hi = mid;
            } else {
                lo = mid;
                best[idx] = hi;
            }
        }
        best[idx] = hi;
    }

    best
}

// ---------------------------------------------------------------------------
// 2. Thread-Local Active Tape & Finite-State Model Explorer (Interpreter Runtime)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct ActiveTape {
    bytes: Vec<u8>,
    cursor: usize,
    max_read: usize,
    used: bool,
}

impl ActiveTape {
    fn reset_bytes(&mut self, bytes: Vec<u8>) {
        self.bytes = bytes;
        self.cursor = 0;
        self.max_read = 0;
        self.used = false;
    }

    fn next_byte(&mut self) -> u8 {
        self.used = true;
        let b = self.bytes.get(self.cursor).copied().unwrap_or(0);
        self.cursor = self.cursor.saturating_add(1);
        if self.cursor > self.max_read {
            self.max_read = self.cursor;
        }
        b
    }

    fn next_u64(&mut self) -> u64 {
        let mut buf = [0u8; 8];
        for slot in &mut buf {
            *slot = self.next_byte();
        }
        u64::from_le_bytes(buf)
    }

    fn next_i64(&mut self) -> i64 {
        let mut buf = [0u8; 8];
        for slot in &mut buf {
            *slot = self.next_byte();
        }
        i64::from_le_bytes(buf)
    }

    fn next_bool(&mut self) -> bool {
        (self.next_byte() & 1) == 1
    }

    fn next_range(&mut self, lo: u64, hi: u64) -> u64 {
        if hi <= lo {
            self.used = true;
            return lo;
        }
        let span = hi - lo;
        if span == u64::MAX {
            self.next_u64()
        } else {
            lo + (self.next_u64() % (span + 1))
        }
    }

    fn next_bytes(&mut self, max_len: u64) -> Vec<u8> {
        let cap = max_len.min(4096);
        let len = if cap == 0 {
            self.used = true;
            0usize
        } else if cap <= 255 {
            ((self.next_byte() as u64) % (cap + 1)) as usize
        } else {
            self.next_range(0, cap) as usize
        };
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.next_byte());
        }
        out
    }

    fn next_ascii_str(&mut self, max_len: u64) -> String {
        let raw = self.next_bytes(max_len);
        raw.into_iter().map(|b| (32 + (b % 95)) as char).collect()
    }

    fn consumed_slice(&self) -> Vec<u8> {
        let n = self.max_read.min(self.bytes.len());
        self.bytes[..n].to_vec()
    }
}

#[derive(Debug, Clone)]
struct ModelExplorer {
    max_states: usize,
    max_depth: usize,
    visited: BTreeSet<String>,
    queue: VecDeque<(String, usize, Vec<String>)>,
    current_depth: usize,
    current_trace: Vec<String>,
    truncated: bool,
}

impl ModelExplorer {
    fn new(init_key: String, max_states: u64, max_depth: u64) -> Self {
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        visited.insert(init_key.clone());
        queue.push_back((init_key, 0, Vec::new()));
        Self {
            max_states: (max_states as usize).clamp(1, 200_000),
            max_depth: (max_depth as usize).min(256),
            visited,
            queue,
            current_depth: 0,
            current_trace: Vec::new(),
            truncated: false,
        }
    }

    fn pop(&mut self) -> Option<String> {
        let (key, depth, trace) = self.queue.pop_front()?;
        self.current_depth = depth;
        self.current_trace = trace;
        Some(key)
    }

    fn push(&mut self, next_key: String, action_label: String) -> bool {
        if self.visited.contains(&next_key) {
            return false;
        }
        let next_depth = self.current_depth + 1;
        if next_depth > self.max_depth || self.visited.len() >= self.max_states {
            self.truncated = true;
            return false;
        }
        self.visited.insert(next_key.clone());
        let mut trace = self.current_trace.clone();
        trace.push(action_label);
        self.queue.push_back((next_key, next_depth, trace));
        true
    }
}

#[derive(Debug, Default)]
struct ModelRegistry {
    next_id: u64,
    models: BTreeMap<u64, ModelExplorer>,
}

impl ModelRegistry {
    fn clear(&mut self) {
        self.next_id = 0;
        self.models.clear();
    }
}

pub(crate) type SharedTape = Arc<Mutex<ActiveTape>>;

thread_local! {
    static ACTIVE_TAPE: RefCell<SharedTape> = RefCell::new(Arc::new(Mutex::new(ActiveTape::default())));
    static MODELS: RefCell<ModelRegistry> = RefCell::new(ModelRegistry::default());
}

pub(crate) struct ActiveTapeGuard {
    prev: SharedTape,
}

impl Drop for ActiveTapeGuard {
    fn drop(&mut self) {
        ACTIVE_TAPE.with(|slot| *slot.borrow_mut() = Arc::clone(&self.prev));
    }
}

pub(crate) fn snapshot_active_tape() -> SharedTape {
    ACTIVE_TAPE.with(|slot| Arc::clone(&slot.borrow()))
}

pub(crate) fn bind_active_tape(tape: SharedTape) -> ActiveTapeGuard {
    let prev = ACTIVE_TAPE.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), tape));
    ActiveTapeGuard { prev }
}

fn with_active_tape<R>(f: impl FnOnce(&mut ActiveTape) -> R) -> R {
    let arc = snapshot_active_tape();
    let mut guard = arc.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

pub(crate) fn reset_runtime_testing_state(tape_bytes: Vec<u8>) {
    let fresh = Arc::new(Mutex::new(ActiveTape::default()));
    fresh.lock().unwrap_or_else(|e| e.into_inner()).reset_bytes(tape_bytes);
    ACTIVE_TAPE.with(|slot| *slot.borrow_mut() = fresh);
    MODELS.with(|m| m.borrow_mut().clear());
}

pub(crate) fn active_tape_was_used() -> bool {
    with_active_tape(|t| t.used)
}

pub(crate) fn active_tape_consumed() -> Vec<u8> {
    with_active_tape(|t| t.consumed_slice())
}

/// Evaluate a `std::testing::*` call inside the Blazar interpreter (`--fast`).
pub(crate) fn eval_std_testing(func: &str, args: &[Value]) -> Result<Value, String> {
    let get_u64 = |idx: usize| -> Result<u64, String> {
        match args.get(idx) {
            Some(Value::U64(n)) => Ok(*n),
            other => Err(format!("std::testing::{func}: expected u64 at arg {idx}, got {other:?}")),
        }
    };
    let get_str = |idx: usize| -> Result<&str, String> {
        match args.get(idx) {
            Some(Value::Str(s)) => Ok(s.as_str()),
            other => Err(format!("std::testing::{func}: expected string at arg {idx}, got {other:?}")),
        }
    };
    match func {
        "tape_u64" => Ok(Value::U64(with_active_tape(ActiveTape::next_u64))),
        "tape_i64" => Ok(Value::I64(with_active_tape(ActiveTape::next_i64))),
        "tape_bool" => Ok(Value::Bool(with_active_tape(ActiveTape::next_bool))),
        "tape_range" => {
            let lo = get_u64(0)?;
            let hi = get_u64(1)?;
            Ok(Value::U64(
                with_active_tape(|t| t.next_range(lo, hi)),
            ))
        }
        "tape_bytes" => {
            let max_len = get_u64(0)?;
            Ok(Value::Bytes(
                with_active_tape(|t| t.next_bytes(max_len)),
            ))
        }
        "tape_ascii_str" => {
            let max_len = get_u64(0)?;
            Ok(Value::Str(
                with_active_tape(|t| t.next_ascii_str(max_len)),
            ))
        }
        "tape_load_token" => {
            let tok = get_str(0)?;
            match decode_replay_token(tok) {
                Ok(bytes) => {
                    with_active_tape(|t| t.reset_bytes(bytes));
                    Ok(Value::Result(Ok(Box::new(Value::Unit))))
                }
                Err(e) => Ok(Value::Result(Err(Box::new(Value::Str(e))))),
            }
        }
        "tape_load_seed" => {
            let seed = get_u64(0)?;
            let bytes = generate_case_bytes(seed, 0, DEFAULT_TAPE_LEN);
            with_active_tape(|t| t.reset_bytes(bytes));
            Ok(Value::Unit)
        }
        "tape_token" => {
            let consumed = active_tape_consumed();
            Ok(Value::Str(encode_replay_token(&consumed)))
        }
        "model_new" => {
            let init_key = get_str(0)?.to_string();
            let max_states = get_u64(1)?;
            let max_depth = get_u64(2)?;
            let id = MODELS.with(|reg| {
                let mut r = reg.borrow_mut();
                r.next_id += 1;
                let id = r.next_id;
                r.models
                    .insert(id, ModelExplorer::new(init_key, max_states, max_depth));
                id
            });
            Ok(Value::U64(id))
        }
        "model_pop" => {
            let id = get_u64(0)?;
            let popped = MODELS.with(|reg| {
                reg.borrow_mut()
                    .models
                    .get_mut(&id)
                    .and_then(ModelExplorer::pop)
            });
            Ok(Value::Option(popped.map(|s| Box::new(Value::Str(s)))))
        }
        "model_push" => {
            let id = get_u64(0)?;
            let next_key = get_str(1)?.to_string();
            let label = get_str(2)?.to_string();
            let pushed = MODELS.with(|reg| {
                reg.borrow_mut()
                    .models
                    .get_mut(&id)
                    .is_some_and(|m| m.push(next_key, label))
            });
            Ok(Value::Bool(pushed))
        }
        "model_depth" => {
            let id = get_u64(0)?;
            let depth = MODELS.with(|reg| {
                reg.borrow()
                    .models
                    .get(&id)
                    .map(|m| m.current_depth as u64)
                    .unwrap_or(0)
            });
            Ok(Value::U64(depth))
        }
        "model_visited" => {
            let id = get_u64(0)?;
            let visited = MODELS.with(|reg| {
                reg.borrow()
                    .models
                    .get(&id)
                    .map(|m| m.visited.len() as u64)
                    .unwrap_or(0)
            });
            Ok(Value::U64(visited))
        }
        "model_trace" => {
            let id = get_u64(0)?;
            let trace = MODELS.with(|reg| {
                reg.borrow()
                    .models
                    .get(&id)
                    .map(|m| m.current_trace.clone())
                    .unwrap_or_default()
            });
            Ok(Value::Vec(trace.into_iter().map(Value::Str).collect()))
        }
        "model_truncated" => {
            let id = get_u64(0)?;
            let trunc = MODELS.with(|reg| {
                reg.borrow()
                    .models
                    .get(&id)
                    .map(|m| m.truncated)
                    .unwrap_or(false)
            });
            Ok(Value::Bool(trunc))
        }
        "model_fail" => {
            let id = get_u64(0)?;
            let msg = get_str(1)?;
            let summary = MODELS.with(|reg| {
                if let Some(m) = reg.borrow().models.get(&id) {
                    let trace_str = if m.current_trace.is_empty() {
                        "<initial>".to_string()
                    } else {
                        m.current_trace.join(" -> ")
                    };
                    format!(
                        "model invariant failed: {msg} (depth={}, visited={}, trace=[{trace_str}])",
                        m.current_depth,
                        m.visited.len()
                    )
                } else {
                    format!("model invariant failed: {msg}")
                }
            });
            Err(summary)
        }
        _ => Err(format!("unknown std::testing::{func}")),
    }
}

// ---------------------------------------------------------------------------
// 3. 5-Label Test Verdicts, Options & JSON Envelope (`blazar test --json`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestVerdict {
    Passed,
    Failed,
    Crashed,
    Timeout,
    Skipped,
}

impl TestVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            TestVerdict::Passed => "passed",
            TestVerdict::Failed => "failed",
            TestVerdict::Crashed => "crashed",
            TestVerdict::Timeout => "timeout",
            TestVerdict::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TestOptions {
    pub fast: bool,
    pub filter: Option<String>,
    pub seed: u64,
    pub cases: u64,
    pub replay: Option<String>,
    pub timeout_ms: u64,
    pub mutate_file: Option<String>,
    pub det_sched: bool,
    pub sched_policy: SchedPolicy,
    pub sched_trace: bool,
}

impl Default for TestOptions {
    fn default() -> Self {
        Self {
            fast: true,
            filter: None,
            seed: DEFAULT_SEED,
            cases: 1,
            replay: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            mutate_file: None,
            det_sched: false,
            sched_policy: SchedPolicy::Pct,
            sched_trace: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TestCaseReport {
    pub name: String,
    pub verdict: TestVerdict,
    pub cases_run: u64,
    pub duration_us: u128,
    pub replay_token: Option<String>,
    pub error: Option<String>,
    pub stdout: Vec<String>,
    pub schedule_trace: Vec<String>,
}

impl TestCaseReport {
    pub fn to_legacy(&self) -> TestRunResult {
        TestRunResult {
            name: self.name.clone(),
            passed: self.verdict == TestVerdict::Passed,
            error: self.error.clone(),
            duration_us: self.duration_us,
            stdout: self.stdout.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TestSuiteReport {
    pub schema_version: u64,
    pub mode: &'static str,
    pub seed: u64,
    pub cases: u64,
    pub passed: usize,
    pub failed: usize,
    pub crashed: usize,
    pub timeout: usize,
    pub skipped: usize,
    pub replay_tokens: Vec<String>,
    pub tests: Vec<TestCaseReport>,
}

impl TestSuiteReport {
    pub fn from_cases(mode: &'static str, seed: u64, cases: u64, tests: Vec<TestCaseReport>) -> Self {
        let mut passed = 0usize;
        let mut failed = 0usize;
        let mut crashed = 0usize;
        let mut timeout = 0usize;
        let mut skipped = 0usize;
        let mut replay_tokens = Vec::new();
        for t in &tests {
            match t.verdict {
                TestVerdict::Passed => passed += 1,
                TestVerdict::Failed => failed += 1,
                TestVerdict::Crashed => crashed += 1,
                TestVerdict::Timeout => timeout += 1,
                TestVerdict::Skipped => skipped += 1,
            }
            if let Some(tok) = &t.replay_token {
                replay_tokens.push(tok.clone());
            }
        }
        Self {
            schema_version: 1,
            mode,
            seed,
            cases,
            passed,
            failed,
            crashed,
            timeout,
            skipped,
            replay_tokens,
            tests,
        }
    }

    pub fn has_failures(&self) -> bool {
        self.failed > 0 || self.crashed > 0 || self.timeout > 0
    }

    pub fn to_json(&self) -> JsonValue {
        let tokens = self
            .replay_tokens
            .iter()
            .map(|t| JsonValue::from(t.as_str()))
            .collect();
        let test_items = self
            .tests
            .iter()
            .map(|t| {
                let mut fields: Vec<(&str, JsonValue)> = vec![
                    ("name", JsonValue::from(t.name.as_str())),
                    ("verdict", JsonValue::from(t.verdict.as_str())),
                    ("cases_run", JsonValue::Int(t.cases_run as i64)),
                    ("duration_us", JsonValue::Int(t.duration_us as i64)),
                    ("replay_token", match &t.replay_token { Some(tok) => JsonValue::from(tok.as_str()), None => JsonValue::Null }),
                    ("error", match &t.error { Some(e) => JsonValue::from(e.as_str()), None => JsonValue::Null }),
                ];
                if !t.schedule_trace.is_empty() {
                    fields.push(("schedule_trace", JsonValue::Array(t.schedule_trace.iter().map(|l| JsonValue::from(l.as_str())).collect())));
                }
                JsonValue::from_obj(fields)
            })
            .collect();
        JsonValue::from_obj([
            ("schema_version", JsonValue::Int(self.schema_version as i64)),
            ("mode", JsonValue::from(self.mode)),
            ("seed", JsonValue::Int(self.seed as i64)),
            ("cases", JsonValue::Int(self.cases as i64)),
            ("passed", JsonValue::Int(self.passed as i64)),
            ("failed", JsonValue::Int(self.failed as i64)),
            ("crashed", JsonValue::Int(self.crashed as i64)),
            ("timeout", JsonValue::Int(self.timeout as i64)),
            ("skipped", JsonValue::Int(self.skipped as i64)),
            ("replay_tokens", JsonValue::Array(tokens)),
            ("tests", JsonValue::Array(test_items)),
        ])
    }
}

/// Run tests in the Blazar interpreter (`--fast`) with seeded `Tape` multi-case execution,
/// delta shrinking, `bt1_` replay tokens, and 5-label verdicts.
pub(crate) fn run_tests_interp_with_options(
    mono: &MonoPlan,
    opts: &TestOptions,
) -> Result<TestSuiteReport, String> {
    let mut det_sched = opts.det_sched;
    let mut policy = opts.sched_policy;
    let mut eff_seed = opts.seed;
    let mut replay_case_idx: Option<u64> = None;
    let mut replay_bytes: Option<Vec<u8>> = None;

    if let Some(tok) = &opts.replay {
        if tok.trim().starts_with("bs1_") {
            let sr = decode_sched_replay_token(tok)?;
            det_sched = true; policy = sr.policy; eff_seed = sr.seed;
            replay_case_idx = Some(sr.case_idx); replay_bytes = Some(sr.tape_bytes);
        } else {
            replay_bytes = Some(decode_replay_token(tok)?);
        }
    }

    let max_cases = opts.cases.max(1);
    let mut reports = Vec::new();
    let cfg = InterpTestCfg {
        seed: eff_seed, max_cases, replay_case_idx,
        replay_bytes: replay_bytes.as_deref(), det_sched, policy,
        keep_trace_on_pass: opts.sched_trace,
    };

    for t in &mono.tests {
        if let Some(f) = &opts.filter && !t.name.contains(f.as_str()) {
            reports.push(TestCaseReport {
                name: t.name.clone(), verdict: TestVerdict::Skipped, cases_run: 0, duration_us: 0,
                replay_token: None, error: None, stdout: Vec::new(), schedule_trace: Vec::new(),
            });
            continue;
        }
        reports.push(run_single_interp_test(&t.name, &cfg, |tape, sched| {
            reset_runtime_testing_state(tape);
            let mut rt = Runtime::new(mono, false).with_timeout_ms(opts.timeout_ms);
            let _root = sched.as_ref().map(|sc| sc.bind_root());
            if let Some(sc) = &sched { rt = rt.with_scheduler(std::sync::Arc::clone(sc)); }
            let mut env = Env::new();
            let mut res = rt.eval_block(&t.body, &mut env, None).map(|_| ());
            if let Some(sc) = &sched {
                if let Err(ref e) = res { sc.abort(e.clone()); }
                if let Some(ab) = sc.aborted_error() { res = Err(ab); }
            }
            let stdout = rt.stdout.lock().unwrap_or_else(|e| e.into_inner()).clone();
            (res, stdout)
        }));
    }

    for f in &mono.functions {
        if !f.mangled_name.starts_with("test_") || !f.params.is_empty() { continue; }
        if let Some(flt) = &opts.filter && !f.mangled_name.contains(flt.as_str()) {
            reports.push(TestCaseReport {
                name: f.mangled_name.clone(), verdict: TestVerdict::Skipped, cases_run: 0, duration_us: 0,
                replay_token: None, error: None, stdout: Vec::new(), schedule_trace: Vec::new(),
            });
            continue;
        }
        let fn_name = f.mangled_name.clone();
        reports.push(run_single_interp_test(&fn_name, &cfg, |tape, sched| {
            reset_runtime_testing_state(tape);
            let mut rt = Runtime::new(mono, false).with_timeout_ms(opts.timeout_ms);
            let _root = sched.as_ref().map(|sc| sc.bind_root());
            if let Some(sc) = &sched { rt = rt.with_scheduler(std::sync::Arc::clone(sc)); }
            let mut res = rt.call_fn(&fn_name, Vec::new()).map(|_| ());
            if let Some(sc) = &sched {
                if let Err(ref e) = res { sc.abort(e.clone()); }
                if let Some(ab) = sc.aborted_error() { res = Err(ab); }
            }
            let stdout = rt.stdout.lock().unwrap_or_else(|e| e.into_inner()).clone();
            (res, stdout)
        }));
    }
    Ok(TestSuiteReport::from_cases("interp", eff_seed, max_cases, reports))
}

struct InterpTestCfg<'a> {
    seed: u64, max_cases: u64, replay_case_idx: Option<u64>, replay_bytes: Option<&'a [u8]>,
    det_sched: bool, policy: SchedPolicy, keep_trace_on_pass: bool,
}

fn run_single_interp_test<F>(name: &str, cfg: &InterpTestCfg<'_>, mut exec: F) -> TestCaseReport
where F: FnMut(Vec<u8>, Option<std::sync::Arc<DetScheduler>>) -> (Result<(), String>, Vec<String>) {
    let start = Instant::now();
    let total_cases: u64 = if cfg.replay_case_idx.is_some() || cfg.replay_bytes.is_some() {
        1
    } else {
        cfg.max_cases
    };
    let mut last_stdout = Vec::new();
    let mut last_trace = Vec::new();

    for run_num in 0..total_cases {
        let case_idx = cfg.replay_case_idx.unwrap_or(run_num);
        let tape = match cfg.replay_bytes {
            Some(rb) => rb.to_vec(),
            None => generate_case_bytes(cfg.seed, case_idx, DEFAULT_TAPE_LEN),
        };
        let sched = cfg.det_sched.then(|| DetScheduler::new(cfg.policy, cfg.seed, case_idx));
        let (res, stdout) = exec(tape, sched.clone());
        last_stdout = stdout;
        let used_tape = active_tape_was_used();
        let used_conc = sched.as_ref().is_some_and(|s| s.had_concurrency());
        if cfg.keep_trace_on_pass && let Some(s) = &sched { last_trace = s.trace_lines(); }
        match res {
            Ok(()) => {
                if !used_tape && !used_conc {
                    return TestCaseReport {
                        name: name.to_string(), verdict: TestVerdict::Passed,
                        cases_run: run_num + 1, duration_us: start.elapsed().as_micros(),
                        replay_token: None, error: None, stdout: last_stdout, schedule_trace: last_trace,
                    };
                }
            }
            Err(err_msg) => {
                let verdict = classify_error_verdict(&err_msg);
                let orig_sig = failure_signature(&err_msg);
                let trace = sched.as_ref().map(|s| s.trace_lines()).unwrap_or_default();
                let replay_token = if cfg.det_sched {
                    let shrunk = if used_tape {
                        let prefix = active_tape_consumed();
                        if cfg.replay_bytes.is_some() || verdict == TestVerdict::Timeout { prefix } else {
                            shrink_tape_bytes(&prefix, |cand| {
                                let sc = DetScheduler::new(cfg.policy, cfg.seed, case_idx);
                                matches!(exec(cand.to_vec(), Some(sc)).0, Err(e) if failure_signature(&e) == orig_sig)
                            })
                        }
                    } else { Vec::new() };
                    Some(encode_sched_replay_token(cfg.policy, cfg.seed, case_idx, &shrunk))
                } else if used_tape && verdict != TestVerdict::Timeout {
                    let prefix = active_tape_consumed();
                    let shrunk = if cfg.replay_bytes.is_some() { prefix } else {
                        shrink_tape_bytes(&prefix, |cand| {
                            matches!(exec(cand.to_vec(), None).0, Err(e) if failure_signature(&e) == orig_sig)
                        })
                    };
                    Some(encode_replay_token(&shrunk))
                } else { None };
                return TestCaseReport {
                    name: name.to_string(), verdict, cases_run: run_num + 1,
                    duration_us: start.elapsed().as_micros(), replay_token, error: Some(err_msg),
                    stdout: last_stdout, schedule_trace: trace,
                };
            }
        }
    }
    TestCaseReport {
        name: name.to_string(), verdict: TestVerdict::Passed,
        cases_run: total_cases, duration_us: start.elapsed().as_micros(),
        replay_token: None, error: None, stdout: last_stdout, schedule_trace: last_trace,
    }
}

/// Unified 5-label error classifier shared by `--fast` and `--compiled` test modes.
pub(crate) fn classify_error_verdict(msg: &str) -> TestVerdict {
    let lower = msg.to_ascii_lowercase();
    if lower.starts_with("timeout:") || lower.contains("timed out") {
        return TestVerdict::Timeout;
    }
    // Explicit test assertions, contracts, budgets, and model failures are always `Failed`,
    // even if their user message mentions words like "shift" or "overflow".
    if lower.starts_with("assertion failed")
        || lower.starts_with("assert_eq failed")
        || lower.starts_with("model invariant failed")
        || lower.starts_with("e-contract-001")
        || lower.starts_with("e-budget-001")
        || lower.starts_with("e-sched-deadlock")
    {
        return TestVerdict::Failed;
    }
    if lower.contains("overflow")
        || lower.contains("divide by zero")
        || lower.contains("division by zero")
        || lower.contains("divisor of zero")
        || lower.contains("remainder by zero")
        || lower.contains("remainder of zero")
        || lower.contains("attempt to shift")
        || lower.contains("shift overflow")
        || lower.contains("index out of bounds")
        || lower.contains("stack overflow")
    {
        TestVerdict::Crashed
    } else {
        TestVerdict::Failed
    }
}

/// Normalize a failure message to `(verdict, stable_prefix)` so delta shrinking preserves
/// the exact failure kind and cannot silently shrink into an unrelated panic or crash.
pub(crate) fn failure_signature(msg: &str) -> (TestVerdict, String) {
    let verdict = classify_error_verdict(msg);
    let first_line = msg.lines().next().unwrap_or(msg).trim();
    if first_line.starts_with("E-SCHED-DEADLOCK:") {
        // Preserve the blocked task/resource set (stripping only the timestamp) so shrinking
        // never replaces one deadlock with a different deadlock.
        let key = first_line
            .find('(')
            .map(|idx| format!("E-SCHED-DEADLOCK {}", &first_line[idx..]))
            .unwrap_or_else(|| first_line.to_string());
        return (verdict, key);
    }
    let prefix = if let Some((head, _)) = first_line.split_once(" (depth=") {
        head
    } else if let Some((head, _)) = first_line.split_once(':') {
        head
    } else {
        first_line
    };
    (verdict, prefix.trim().to_string())
}

// ---------------------------------------------------------------------------
// 4. Bounded Semantic Mutation Testing (`blazar test --mutate`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MutantSite {
    pub file: String,
    pub line: usize,
    pub kind: &'static str,
    pub original: String,
    pub replacement: String,
    pub byte_start: usize,
    pub byte_end: usize,
}

#[derive(Debug, Clone)]
pub struct MutantOutcome {
    pub site: MutantSite,
    pub killed: bool,
    pub skipped: bool,
    pub killed_by: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MutationReport {
    pub total_mutants: usize,
    pub killed: usize,
    pub survived: usize,
    pub skipped: usize,
    pub truncated: bool,
    pub files_scanned: Vec<String>,
    pub outcomes: Vec<MutantOutcome>,
}

impl MutationReport {
    pub fn kill_rate(&self) -> f64 {
        let active = self.killed + self.survived;
        if active == 0 {
            if self.total_mutants > 0 { 0.0 } else { 1.0 }
        } else {
            (self.killed as f64) / (active as f64)
        }
    }

    pub fn to_json(&self) -> JsonValue {
        let survived_items: Vec<JsonValue> = self
            .outcomes
            .iter()
            .filter(|o| !o.killed && !o.skipped)
            .map(|o| {
                JsonValue::from_obj([
                    ("file", JsonValue::from(o.site.file.as_str())),
                    ("line", JsonValue::Int(o.site.line as i64)),
                    ("kind", JsonValue::from(o.site.kind)),
                    ("original", JsonValue::from(o.site.original.as_str())),
                    ("replacement", JsonValue::from(o.site.replacement.as_str())),
                ])
            })
            .collect();
        let files_json: Vec<JsonValue> = self
            .files_scanned
            .iter()
            .map(|f| JsonValue::from(f.as_str()))
            .collect();
        JsonValue::from_obj([
            ("schema_version", JsonValue::Int(1)),
            ("total_mutants", JsonValue::Int(self.total_mutants as i64)),
            ("killed", JsonValue::Int(self.killed as i64)),
            ("survived", JsonValue::Int(self.survived as i64)),
            ("skipped", JsonValue::Int(self.skipped as i64)),
            ("truncated", JsonValue::Bool(self.truncated)),
            (
                "kill_rate_pct",
                JsonValue::Int((self.kill_rate() * 100.0).round() as i64),
            ),
            ("files_scanned", JsonValue::Array(files_json)),
            ("survived_mutants", JsonValue::Array(survived_items)),
        ])
    }
}

/// Scan a `.blz` source string for bounded semantic mutation sites inside top-level `fn` and
/// `impl` method bodies, skipping `test`/`bench`/`test_*`/`bench_*`, comments, and string literals.
pub fn discover_mutant_sites(file: &str, src: &str, max_mutants: usize) -> Vec<MutantSite> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut depth = 0usize;
    let mut fn_body_depth: Option<usize> = None;
    let mut impl_depth: Option<usize> = None;
    let mut expect_impl_brace = false;
    let mut skip_block_depth: Option<usize> = None;
    let mut expect_fn_brace = false;
    let mut in_fn_contract = false;
    let mut expect_contract_brace = false;
    let mut just_saw_contract_kw = false;
    let mut contract_block_depth: Option<usize> = None;
    let mut sites = Vec::new();

    while i < len && sites.len() < max_mutants {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            let mut cd = 1usize;
            while i < len && cd > 0 {
                if bytes[i] == b'\n' {
                    line += 1;
                    i += 1;
                } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    cd += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    cd -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if b == b'"' {
            i += 1;
            while i < len && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
            if i < len {
                i += 1;
            }
            continue;
        }

        if b == b'{' {
            depth += 1;
            if (expect_contract_brace || just_saw_contract_kw) && contract_block_depth.is_none() {
                contract_block_depth = Some(depth);
                expect_contract_brace = false;
                just_saw_contract_kw = false;
            } else if expect_impl_brace && skip_block_depth.is_none() {
                impl_depth = Some(depth);
                expect_impl_brace = false;
            } else if expect_fn_brace
                && skip_block_depth.is_none()
                && contract_block_depth.is_none()
            {
                fn_body_depth = Some(depth);
                expect_fn_brace = false;
                in_fn_contract = false;
                expect_contract_brace = false;
                just_saw_contract_kw = false;
            }
            i += 1;
            continue;
        }
        if b == b'}' {
            depth = depth.saturating_sub(1);
            if let Some(cd) = contract_block_depth
                && depth < cd
            {
                contract_block_depth = None;
            }
            if let Some(sd) = skip_block_depth
                && depth <= sd
            {
                skip_block_depth = None;
            }
            if let Some(fd) = fn_body_depth
                && depth < fd
            {
                fn_body_depth = None;
            }
            if let Some(id) = impl_depth
                && depth < id
            {
                impl_depth = None;
            }
            i += 1;
            continue;
        }

        // Item-level keywords at depth 0 or directly inside an `impl { ... }` block.
        let at_item_level = depth == 0 || impl_depth == Some(depth);
        if at_item_level
            && fn_body_depth.is_none()
            && contract_block_depth.is_none()
            && (b.is_ascii_alphabetic() || b == b'_')
        {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &src[start..i];
            if expect_fn_brace && matches!(word, "requires" | "ensures") {
                in_fn_contract = true;
                expect_contract_brace = false;
                just_saw_contract_kw = true;
            } else if expect_fn_brace && in_fn_contract && matches!(word, "if" | "else" | "match")
            {
                expect_contract_brace = true;
                just_saw_contract_kw = false;
            } else {
                just_saw_contract_kw = false;
                if depth == 0 && matches!(word, "test" | "bench") {
                    skip_block_depth = Some(0);
                    expect_impl_brace = false;
                    expect_fn_brace = false;
                    in_fn_contract = false;
                    expect_contract_brace = false;
                } else if depth == 0 && word == "impl" {
                    expect_impl_brace = true;
                } else if word == "fn" {
                    let mut k = i;
                    while k < len && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    let nstart = k;
                    while k < len && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_') {
                        k += 1;
                    }
                    let fname = &src[nstart..k];
                    if fname.starts_with("test_") || fname.starts_with("bench_") {
                        skip_block_depth = Some(depth);
                        expect_fn_brace = false;
                    } else {
                        expect_fn_brace = true;
                    }
                    in_fn_contract = false;
                    expect_contract_brace = false;
                }
            }
            continue;
        }
        if !b.is_ascii_whitespace() {
            just_saw_contract_kw = false;
        }

        if fn_body_depth.is_none() || skip_block_depth.is_some() {
            i += 1;
            continue;
        }

        // Inside production function bodies: detect bounded semantic mutation sites!
        if i + 1 < len {
            let pair = &src[i..i + 2];
            let op_mut = match pair {
                "<=" => Some(("cmp_flip", "<")),
                ">=" => Some(("cmp_flip", ">")),
                "==" => Some(("cmp_flip", "!=")),
                "!=" => Some(("cmp_flip", "==")),
                "&&" => Some(("logic_flip", "||")),
                "||" => Some(("logic_flip", "&&")),
                _ => None,
            };
            if let Some((kind, repl)) = op_mut {
                sites.push(MutantSite {
                    file: file.to_string(),
                    line,
                    kind,
                    original: pair.to_string(),
                    replacement: repl.to_string(),
                    byte_start: i,
                    byte_end: i + 2,
                });
                i += 2;
                continue;
            }
            // Skip `->`, `=>`, `<<`, `>>`, `+=`, `-=`
            if matches!(pair, "->" | "=>" | "<<" | ">>" | "+=" | "-=") {
                i += 2;
                continue;
            }
        }

        if b == b'<' || b == b'>' {
            // Avoid mutating generic angle brackets (`Vec<u64>`, `Option<...>`): require spaces around `<`/`>`.
            let prev_ws = i > 0 && bytes[i - 1].is_ascii_whitespace();
            let next_ws = i + 1 < len && bytes[i + 1].is_ascii_whitespace();
            if prev_ws && next_ws {
                let repl = if b == b'<' { "<=" } else { ">=" };
                sites.push(MutantSite {
                    file: file.to_string(),
                    line,
                    kind: "boundary_cmp",
                    original: (b as char).to_string(),
                    replacement: repl.to_string(),
                    byte_start: i,
                    byte_end: i + 1,
                });
                i += 1;
                continue;
            }
        }

        if b == b'+' || b == b'-' {
            let prev_ws = i > 0 && bytes[i - 1].is_ascii_whitespace();
            let next_ws = i + 1 < len && bytes[i + 1].is_ascii_whitespace();
            if prev_ws && next_ws {
                let repl = if b == b'+' { "-" } else { "+" };
                sites.push(MutantSite {
                    file: file.to_string(),
                    line,
                    kind: "arith_flip",
                    original: (b as char).to_string(),
                    replacement: repl.to_string(),
                    byte_start: i,
                    byte_end: i + 1,
                });
                i += 1;
                continue;
            }
        }

        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &src[start..i];
            if word == "true" || word == "false" {
                let repl = if word == "true" { "false" } else { "true" };
                sites.push(MutantSite {
                    file: file.to_string(),
                    line,
                    kind: "bool_flip",
                    original: word.to_string(),
                    replacement: repl.to_string(),
                    byte_start: start,
                    byte_end: i,
                });
            }
            continue;
        }

        i += 1;
    }

    sites
}

struct TempDirGuard(std::path::PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn create_exclusive_temp_dir(prefix: &str) -> Result<std::path::PathBuf, String> {
    let base = std::env::temp_dir();
    for _ in 0..32 {
        let candidate = base.join(format!("{prefix}-{}", crate::cache::next_temp_suffix()));
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "create exclusive temp dir `{}`: {e}",
                    candidate.display()
                ));
            }
        }
    }
    Err(format!("failed to allocate unique temp dir for `{prefix}`"))
}

fn collect_blz_files_recursive(
    root: &Path,
    dir: &Path,
    out: &mut Vec<std::path::PathBuf>,
) -> std::io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        let meta = std::fs::symlink_metadata(&p)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.')
            || name_str.starts_with("blazar-mutate-")
            || matches!(name_str.as_ref(), "target" | "node_modules")
        {
            continue;
        }
        if meta.is_dir() {
            collect_blz_files_recursive(root, &p, out)?;
        } else if name_str.ends_with(".blz") {
            out.push(p);
        }
    }
    let _ = root;
    Ok(())
}

fn source_references_local_modules(src: &str) -> bool {
    src.lines().any(|line| {
        let trimmed = line.trim();
        (trimmed.starts_with("mod ") || trimmed.starts_with("pub mod ")) && trimmed.ends_with(';')
    })
}

/// Run bounded semantic mutation testing against a `.blz` file or project (`blazar test --mutate`).
pub fn run_mutation_testing(
    input: &Path,
    opts: &TestOptions,
    max_mutants: usize,
) -> Result<MutationReport, String> {
    let canon_input = std::fs::canonicalize(input)
        .map_err(|e| format!("resolve `{}`: {e}", input.display()))?;

    // 1. Verify baseline passes first!
    let baseline = crate::toolchain::run_tests_with_options(&canon_input, opts)?;
    let ran_any = baseline
        .tests
        .iter()
        .any(|t| t.verdict != TestVerdict::Skipped);
    if !ran_any {
        return Err(format!(
            "no tests found in `{}` for mutation testing",
            input.display()
        ));
    }
    if baseline.has_failures() {
        return Err(
            "baseline test suite failed; fix failing tests before running `--mutate`".into(),
        );
    }

    // 2. Determine project root and collect ALL target `.blz` source files (multi-module aware!).
    let manifest_path = if canon_input.file_name().and_then(|s| s.to_str()) == Some("blazar.toml") {
        Some(canon_input.clone())
    } else {
        crate::modules::find_enclosing_manifest(&canon_input)
    };

    let (copy_root, is_single_standalone, blz_files) = if let Some(ref mp) = manifest_path {
        let root = mp
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let mut files = Vec::new();
        collect_blz_files_recursive(&root, &root, &mut files)
            .map_err(|e| format!("scan `{}`: {e}", root.display()))?;
        (root, false, files)
    } else {
        let src = std::fs::read_to_string(&canon_input)
            .map_err(|e| format!("read `{}`: {e}", canon_input.display()))?;
        let parent = canon_input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        if source_references_local_modules(&src) {
            let mut files = Vec::new();
            collect_blz_files_recursive(&parent, &parent, &mut files)
                .map_err(|e| format!("scan `{}`: {e}", parent.display()))?;
            (parent, false, files)
        } else {
            (parent, true, vec![canon_input.clone()])
        }
    };

    // Collect candidate mutants across selected files; if the total exceeds `max_mutants`,
    // select evenly strided sites across the full range so later files and file tails are covered.
    let limit = max_mutants.max(1);
    let mut file_sources: Vec<(std::path::PathBuf, String, String)> = Vec::new();
    let mut all_planned: Vec<(usize, MutantSite)> = Vec::new();

    for fpath in &blz_files {
        let display_name = fpath
            .strip_prefix(&copy_root)
            .map(|r| r.display().to_string())
            .unwrap_or_else(|_| fpath.display().to_string());
        if let Some(ref mf) = opts.mutate_file {
            let base = Path::new(&display_name)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if display_name != *mf && base != mf.as_str() {
                continue;
            }
        }
        let src = std::fs::read_to_string(fpath)
            .map_err(|e| format!("read `{}`: {e}", fpath.display()))?;
        let fidx = file_sources.len();
        file_sources.push((fpath.clone(), display_name.clone(), src));
        let found = discover_mutant_sites(&display_name, &file_sources[fidx].2, usize::MAX);
        for site in found {
            all_planned.push((fidx, site));
        }
    }
    if let Some(ref mf) = opts.mutate_file {
        if file_sources.is_empty() {
            return Err(format!("`--mutate-file {mf}` matched no `.blz` files in `{}`", copy_root.display()));
        }
    }
    let truncated = all_planned.len() > limit;
    let planned: Vec<(usize, MutantSite)> = if truncated {
        let total = all_planned.len();
        (0..limit)
            .map(|k| all_planned[(k * total) / limit].clone())
            .collect()
    } else {
        all_planned
    };

    let files_scanned: Vec<String> = file_sources.iter().map(|(_, d, _)| d.clone()).collect();
    let mut mutant_opts = opts.clone();
    // Bound per-mutant runtime tightly so infinite-loop mutants become `Timeout` kills cleanly.
    mutant_opts.timeout_ms = opts.timeout_ms.clamp(250, 2_500);

    let mut outcomes = Vec::with_capacity(planned.len());
    let mut killed = 0usize;
    let mut survived = 0usize;
    let mut skipped = 0usize;

    // Fast in-memory path ONLY for single standalone `.blz` files in `--fast` mode.
    if is_single_standalone && opts.fast {
        for (fidx, site) in planned {
            let orig_src = &file_sources[fidx].2;
            let mut mutated = String::with_capacity(orig_src.len() + 4);
            mutated.push_str(&orig_src[..site.byte_start]);
            mutated.push_str(&site.replacement);
            mutated.push_str(&orig_src[site.byte_end..]);

            let suite_res = match crate::check_program_source(&mutated) {
                Ok(prog) => run_tests_interp_with_options(&prog.generics.mono, &mutant_opts).ok(),
                Err(_) => None,
            };
            record_mutant_outcome(
                site,
                suite_res,
                &mut killed,
                &mut survived,
                &mut skipped,
                &mut outcomes,
            );
        }
    } else {
        // Prepare ONE isolated, exclusive temp workspace and verify unmutated baseline works inside it.
        let tmp_dir = create_exclusive_temp_dir("blazar-mutate")?;
        let _guard = TempDirGuard(tmp_dir.clone());

        if is_single_standalone {
            let fname = canon_input
                .file_name()
                .ok_or_else(|| format!("invalid file name `{}`", canon_input.display()))?;
            std::fs::copy(&canon_input, tmp_dir.join(fname))
                .map_err(|e| format!("copy `{}` to temp workspace: {e}", canon_input.display()))?;
        } else {
            copy_blz_project_dir(&copy_root, &tmp_dir, &tmp_dir)
                .map_err(|e| format!("copy `{}` to temp workspace: {e}", copy_root.display()))?;
        }

        let rel_in = canon_input
            .strip_prefix(&copy_root)
            .map_err(|_| format!("input `{}` outside project root", canon_input.display()))?;
        let tmp_input = tmp_dir.join(rel_in);

        // H1 safeguard: verify the unmutated temp workspace runs cleanly before testing mutants!
        let tmp_base = crate::toolchain::run_tests_with_options(&tmp_input, &mutant_opts)
            .map_err(|e| format!("mutation workspace baseline failed: {e}"))?;
        if tmp_base.has_failures() {
            return Err("mutation workspace baseline failed unexpectedly".into());
        }

        for (fidx, site) in planned {
            let (orig_path, _, orig_src) = &file_sources[fidx];
            let rel_target = orig_path.strip_prefix(&copy_root).map_err(|_| {
                format!("target `{}` outside project root", orig_path.display())
            })?;
            let tmp_target = tmp_dir.join(rel_target);

            let mut mutated = String::with_capacity(orig_src.len() + 4);
            mutated.push_str(&orig_src[..site.byte_start]);
            mutated.push_str(&site.replacement);
            mutated.push_str(&orig_src[site.byte_end..]);

            std::fs::write(&tmp_target, &mutated)
                .map_err(|e| format!("write mutant `{}`: {e}", tmp_target.display()))?;
            let suite_res = crate::toolchain::run_tests_with_options(&tmp_input, &mutant_opts).ok();
            // Restore original file before next mutant.
            std::fs::write(&tmp_target, orig_src)
                .map_err(|e| format!("restore `{}`: {e}", tmp_target.display()))?;

            record_mutant_outcome(
                site,
                suite_res,
                &mut killed,
                &mut survived,
                &mut skipped,
                &mut outcomes,
            );
        }
    }

    if !outcomes.is_empty() && killed + survived == 0 {
        return Err(format!(
            "mutation testing skipped all {} mutant(s); no mutants were executed",
            outcomes.len()
        ));
    }

    Ok(MutationReport {
        total_mutants: outcomes.len(),
        killed,
        survived,
        skipped,
        truncated,
        files_scanned,
        outcomes,
    })
}

fn record_mutant_outcome(
    site: MutantSite,
    suite_res: Option<TestSuiteReport>,
    killed: &mut usize,
    survived: &mut usize,
    skipped: &mut usize,
    outcomes: &mut Vec<MutantOutcome>,
) {
    match suite_res {
        None => {
            *skipped += 1;
            outcomes.push(MutantOutcome {
                site,
                killed: false,
                skipped: true,
                killed_by: None,
            });
        }
        Some(rep) => {
            if rep.has_failures() {
                *killed += 1;
                let killer = rep
                    .tests
                    .iter()
                    .find(|t| {
                        !matches!(t.verdict, TestVerdict::Passed | TestVerdict::Skipped)
                    })
                    .map(|t| t.name.clone());
                outcomes.push(MutantOutcome {
                    site,
                    killed: true,
                    skipped: false,
                    killed_by: killer,
                });
            } else {
                *survived += 1;
                outcomes.push(MutantOutcome {
                    site,
                    killed: false,
                    skipped: false,
                    killed_by: None,
                });
            }
        }
    }
}

fn copy_blz_project_dir(src: &Path, dst: &Path, skip_dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let p = entry.path();
        if p == skip_dir {
            continue;
        }
        let meta = std::fs::symlink_metadata(&p)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.')
            || name_str.starts_with("blazar-mutate-")
            || matches!(name_str.as_ref(), "target" | "node_modules")
        {
            continue;
        }
        let dst_p = dst.join(&name);
        if meta.is_dir() {
            std::fs::create_dir_all(&dst_p)?;
            copy_blz_project_dir(&p, &dst_p, skip_dir)?;
        } else if name_str.ends_with(".blz") || name_str == "blazar.toml" {
            // Intentionally omit `blazar.lock` so mutated sources aren't rejected by lock checksums.
            std::fs::copy(&p, &dst_p)?;
        }
    }
    Ok(())
}
