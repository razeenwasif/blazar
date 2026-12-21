//! Phase 3d: Generalized resource-safe async control flow.
//!
//! Verifies:
//! 1. Deterministic poll-by-poll cancellation (pre-first-poll drop, mid-await drop,
//!    explicit `cancel(fut)`, `on cancel` handlers, structured `join` & `race` loser cancel)
//! 2. Real OS FD + live-task leak gate (0 live tasks, 0 leaked FDs across every path)
//! 3. Differential execution in BOTH debug and `-O` builds under `--edition=2024 -Funsafe-code -Dwarnings`
//! 4. Static diagnostics (`E-CANCEL-001`, `E-CANCEL-002`, `E-CANCEL-003`, `E-LIN-001`, `E-LIN-002`)

use std::{
    fs,
    path::Path,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn rustc() -> std::ffi::OsString {
    std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into())
}

fn build_and_run(dir: &Path, rust: &str, optimized: bool) -> String {
    let tag = if optimized { "opt" } else { "dbg" };
    let src = dir.join(format!("{tag}.rs"));
    let bin = dir.join(format!("{tag}-bin"));
    fs::write(&src, rust).unwrap();
    let mut cmd = Command::new(rustc());
    cmd.current_dir(dir);
    if optimized {
        cmd.arg("-O");
    }
    let build = cmd
        .args(["--edition=2024", "-Funsafe-code", "-Dwarnings"])
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "rustc ({tag}) failed:\n{}\n--- source ---\n{rust}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&bin).output().unwrap();
    assert!(
        run.status.success(),
        "binary ({tag}) failed: {:?}\n{}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).unwrap()
}

fn differential(rust: &str) -> String {
    let dir = std::env::temp_dir().join(format!(
        "blazar-ag-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&dir).unwrap();
    let debug = std::panic::catch_unwind(|| build_and_run(&dir, rust, false));
    let opt = std::panic::catch_unwind(|| build_and_run(&dir, rust, true));
    fs::remove_dir_all(&dir).unwrap();
    let unwrap =
        |r: std::thread::Result<String>| r.unwrap_or_else(|e| std::panic::resume_unwind(e));
    let (debug, opt) = (unwrap(debug), unwrap(opt));
    assert_eq!(debug, opt, "debug and -O stdout diverge");
    debug
}

fn rejects(src: &str, code: &str) {
    let e = blazar::compile(src).expect_err(&format!("unexpected acceptance:\n{src}"));
    assert_eq!(e.code, code, "{e:?}\n{src}");
}

const HOST_HARNESS: &str = r#"
use std::fs::File;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

static OPEN_FDS: Mutex<Vec<Option<File>>> = Mutex::new(Vec::new());
static CLOSED_COUNT: AtomicUsize = AtomicUsize::new(0);
static CANCEL_COUNT: AtomicUsize = AtomicUsize::new(0);
static LIVE_TASKS: AtomicUsize = AtomicUsize::new(0);

fn open_real_fd() -> u64 {
    let f = File::open("/dev/null").expect("open /dev/null");
    let mut table = OPEN_FDS.lock().unwrap();
    let slot = table.len() as u64;
    table.push(Some(f));
    slot
}

fn live_fd_slots() -> usize {
    OPEN_FDS.lock().unwrap().iter().filter(|x| x.is_some()).count()
}

fn count_os_fds() -> usize {
    std::fs::read_dir("/dev/fd")
        .or_else(|_| std::fs::read_dir("/proc/self/fd"))
        .map(|it| it.count())
        .unwrap_or(0)
}

fn host_close(slot: u64) {
    let mut table = OPEN_FDS.lock().unwrap();
    assert!(table[slot as usize].take().is_some(), "double close on slot {slot}");
    CLOSED_COUNT.fetch_add(1, Ordering::SeqCst);
}

fn host_cancel(slot: u64) {
    let mut table = OPEN_FDS.lock().unwrap();
    assert!(table[slot as usize].take().is_some(), "double cancel on slot {slot}");
    CANCEL_COUNT.fetch_add(1, Ordering::SeqCst);
}

struct YieldTask {
    remaining: u64,
    initial: u64,
    active: bool,
}

impl YieldTask {
    fn new(ticks: u64) -> Self {
        LIVE_TASKS.fetch_add(1, Ordering::SeqCst);
        Self { remaining: ticks, initial: ticks, active: true }
    }
}

impl Future for YieldTask {
    type Output = u64;
    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<u64> {
        if self.remaining == 0 {
            if self.active {
                self.active = false;
                LIVE_TASKS.fetch_sub(1, Ordering::SeqCst);
            }
            Poll::Ready(self.initial)
        } else {
            self.remaining -= 1;
            Poll::Pending
        }
    }
}

impl Drop for YieldTask {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            LIVE_TASKS.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn host_yield(ticks: u64) -> YieldTask {
    YieldTask::new(ticks)
}

fn drive<F: Future>(fut: F) -> F::Output {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut fut = std::pin::pin!(fut);
    loop {
        if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
            return v;
        }
    }
}
"#;

#[test]
fn real_os_fd_and_task_leak_gates_pass_differentially() {
    let src = include_str!("../examples/async_gen.blz");
    let rust = blazar::compile(src).unwrap();
    assert!(rust.starts_with("#![forbid(unsafe_code)]"));
    assert!(
        !rust
            .replacen("#![forbid(unsafe_code)]", "", 1)
            .contains("unsafe")
    );

    let main_code = r#"
fn main() {
    let base_os_fds = count_os_fds();

    // 1. Normal completion: closes cleanly, 0 cancels
    let s0 = open_real_fd();
    let r1 = drive(worker(FdHandle::open(s0), 2));
    assert_eq!(r1, 12);
    assert_eq!(CLOSED_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(CANCEL_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(LIVE_TASKS.load(Ordering::SeqCst), 0);
    assert_eq!(live_fd_slots(), 0);

    // 2. Pre-first-poll drop: NEVER polled, LinearCancel::cancel fires exact 1x!
    let s1 = open_real_fd();
    {
        let _unpolled = worker(FdHandle::open(s1), 3);
    }
    assert_eq!(CANCEL_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(LIVE_TASKS.load(Ordering::SeqCst), 0);
    assert_eq!(live_fd_slots(), 0);

    // 3. Mid-await drop on `on cancel` local resource: poll once -> Pending -> drop!
    let s2 = open_real_fd();
    {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut fut = std::pin::pin!(local_armed(s2, 3));
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        assert_eq!(LIVE_TASKS.load(Ordering::SeqCst), 1);
        assert_eq!(live_fd_slots(), 1);
    }
    assert_eq!(CLOSED_COUNT.load(Ordering::SeqCst), 2);
    assert_eq!(LIVE_TASKS.load(Ordering::SeqCst), 0);
    assert_eq!(live_fd_slots(), 0);

    // 4. Explicit `cancel(fut)` inside parent async fn
    let s3 = open_real_fd();
    let r4 = drive(explicit_cancel_child(s3));
    assert_eq!(r4, 99);
    assert_eq!(CANCEL_COUNT.load(Ordering::SeqCst), 2);
    assert_eq!(LIVE_TASKS.load(Ordering::SeqCst), 0);
    assert_eq!(live_fd_slots(), 0);

    // 5. Structured `join(f1, f2)` normal completion AND mid-join drop!
    let s4 = open_real_fd();
    let s5 = open_real_fd();
    let (j1, j2) = drive(run_join(s4, s5));
    assert_eq!((j1, j2), (11, 12));
    assert_eq!(LIVE_TASKS.load(Ordering::SeqCst), 0);
    assert_eq!(live_fd_slots(), 0);

    let s6 = open_real_fd();
    let s7 = open_real_fd();
    {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut fut = std::pin::pin!(run_join(s6, s7));
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        assert_eq!(LIVE_TASKS.load(Ordering::SeqCst), 2);
        assert_eq!(live_fd_slots(), 2);
    }
    assert_eq!(CANCEL_COUNT.load(Ordering::SeqCst), 4);
    assert_eq!(LIVE_TASKS.load(Ordering::SeqCst), 0);
    assert_eq!(live_fd_slots(), 0);

    // 6. Structured `race(fast, slow)`: fast wins -> slow's FD is cancelled synchronously!
    let s8 = open_real_fd();
    let s9 = open_real_fd();
    let winner = drive(run_race(s8, s9));
    assert_eq!(winner, 11);
    assert_eq!(CANCEL_COUNT.load(Ordering::SeqCst), 5);
    assert_eq!(LIVE_TASKS.load(Ordering::SeqCst), 0);
    assert_eq!(live_fd_slots(), 0);

    // Verify real OS FD table returned to baseline (0 leaked OS FDs!)
    let final_os_fds = count_os_fds();
    assert_eq!(final_os_fds, base_os_fds, "leaked OS FDs: base={base_os_fds}, final={final_os_fds}");
    println!("gate-ok closed={} cancelled={} tasks={} fds=0",
        CLOSED_COUNT.load(Ordering::SeqCst),
        CANCEL_COUNT.load(Ordering::SeqCst),
        LIVE_TASKS.load(Ordering::SeqCst));
}
"#;

    let out = differential(&format!("{rust}\n{HOST_HARNESS}\n{main_code}"));
    assert_eq!(out, "gate-ok closed=5 cancelled=5 tasks=0 fds=0\n");
}

#[test]
fn rejects_cancellation_and_linearity_violations() {
    let base = r#"
extern fn host_close(slot: u64);
extern async fn host_yield(ticks: u64) -> u64;
linear struct RawFd { slot: u64 }
impl RawFd {
    pub fn open(slot: u64) -> Self { Self { slot } }
    pub consume fn close(self) { host_close(self.slot); }
}
"#;

    // 1. E-CANCEL-001: async fn linear parameter without `impl LinearCancel`
    rejects(
        &format!(
            "{base}
pub async fn bad_param(h: RawFd) {{
    host_yield(1).await;
    h.close();
}}"
        ),
        "E-CANCEL-001",
    );

    // 2. E-CANCEL-002: local linear resource held across `.await` without `on cancel`
    rejects(
        &format!(
            "{base}
pub async fn bad_unarmed(s: u64) {{
    let h = RawFd::open(s);
    host_yield(1).await;
    h.close();
}}"
        ),
        "E-CANCEL-002",
    );

    // 3. E-CANCEL-002: `.await` forbidden inside `on cancel` handler
    rejects(
        &format!(
            "{base}
pub async fn bad_await_in_cancel(s: u64) {{
    let h = RawFd::open(s) on cancel {{
        host_yield(1).await;
        h.close();
    }};
    h.close();
}}"
        ),
        "E-CANCEL-002",
    );

    // 4. E-CANCEL-003: discarding a `LinearFuture` without awaiting or cancelling
    rejects(
        &format!(
            "{base}
pub async fn bad_discard_fut() {{
    host_yield(1);
}}"
        ),
        "E-CANCEL-003",
    );

    // 5. E-CANCEL-003: leaving a `LinearFuture` unconsumed at scope exit
    rejects(
        &format!(
            "{base}
pub async fn bad_drop_fut() {{
    let _f = host_yield(1);
}}"
        ),
        "E-CANCEL-003",
    );

    // 6. E-LIN-001: early return leaking linear resource
    rejects(
        &format!(
            "{base}
pub async fn bad_early_ret(s: u64, flag: bool) -> u64 {{
    let h = RawFd::open(s);
    if flag {{ return 1; }}
    h.close();
    return 0;
}}"
        ),
        "E-LIN-001",
    );

    // 7. E-LIN-002: double-awaiting / double-cancelling a LinearFuture
    rejects(
        &format!(
            "{base}
pub async fn bad_double_fut() {{
    let f = host_yield(1);
    cancel(f);
    cancel(f);
}}"
        ),
        "E-LIN-002",
    );

    // 8. E-LIN-002: passing same future twice to `race(f, f)`
    rejects(
        &format!(
            "{base}
pub async fn bad_same_race() -> u64 {{
    let f = host_yield(1);
    return race(f, f);
}}"
        ),
        "E-LIN-002",
    );
}

#[test]
fn council_rejects_partial_eval_await_linear_join_tuple_param_reassign_and_nested_linear() {
    let base = r#"
extern fn host_close(slot: u64);
extern async fn host_yield(ticks: u64) -> u64;
linear struct RawFd { slot: u64 }
impl RawFd {
    pub fn open(slot: u64) -> Self { Self { slot } }
    pub consume fn close(self) { host_close(self.slot); }
    pub consume fn close_with(self, _n: u64) { host_close(self.slot); }
}
impl LinearCancel for RawFd {
    consume fn cancel(self) { host_close(self.slot); }
}
"#;

    // 1. Suspension after linear receiver in method args (`h.close_with(host_yield(1).await)`) -> E-CANCEL-002
    rejects(
        &format!(
            "{base}
pub async fn bad_arg_await(h: RawFd) {{
    h.close_with(host_yield(1).await);
}}"
        ),
        "E-CANCEL-002",
    );

    // 2. Suspension after linear arg in call (`take_two(RawFd::open(1), host_yield(1).await)`) -> E-CANCEL-002
    rejects(
        &format!(
            "{base}
fn take_two(h: RawFd, _x: u64) {{ h.close(); }}
pub async fn bad_call_arg_await() {{
    take_two(RawFd::open(1), host_yield(1).await);
}}"
        ),
        "E-CANCEL-002",
    );

    // 3. `join` returning a linear resource -> E-CANCEL-002
    rejects(
        &format!(
            "{base}
async fn make_fd(s: u64) -> RawFd {{ return RawFd::open(s); }}
pub async fn bad_linear_join() {{
    let f1 = make_fd(1);
    let f2 = make_fd(2);
    let _p = join(f1, f2);
}}"
        ),
        "E-CANCEL-002",
    );

    // 4. Tuple-wrapped linear async param -> E-CANCEL-001
    rejects(
        &format!(
            "{base}
pub async fn bad_tuple_param(t: (RawFd, u64)) -> (RawFd, u64) {{
    return t;
}}"
        ),
        "E-CANCEL-001",
    );

    // 5. Reassigning a consumed linear variable -> E-LIN-002
    rejects(
        &format!(
            "{base}
pub async fn bad_reassign() {{
    let mut h = RawFd::open(1);
    h.close();
    h = RawFd::open(2);
}}"
        ),
        "E-LIN-002",
    );

    // 6. Nested linear field inside `linear struct` -> E-LIN-001
    rejects(
        &format!(
            "{base}
linear struct Wrapper {{ inner: RawFd }}
pub async fn noop() {{}}"
        ),
        "E-LIN-001",
    );

    // 7. `on cancel` returning linear resource instead of consuming it -> E-LIN-001
    rejects(
        &format!(
            "{base}
pub async fn bad_handler_tail() {{
    let h = RawFd::open(1) on cancel {{ h }};
    h.close();
}}"
        ),
        "E-LIN-001",
    );

    // 8. Comparing linear values with `==` -> E-TYPE
    rejects(
        &format!(
            "{base}
pub async fn bad_cmp() -> bool {{
    let a = RawFd::open(1);
    let b = RawFd::open(2);
    return a == b;
}}"
        ),
        "E-TYPE",
    );
}

#[test]
fn council_loop_local_armed_resources_and_shadowing_work_differentially() {
    let src = r#"
extern fn host_close(slot: u64);
extern fn host_cancel(slot: u64);
extern async fn host_yield(ticks: u64) -> u64;

linear struct FdHandle { slot: u64 }
impl FdHandle {
    pub fn open(slot: u64) -> Self { Self { slot } }
    pub consume fn close(self) { host_close(self.slot); }
}
impl LinearCancel for FdHandle {
    consume fn cancel(self) { host_cancel(self.slot); }
}

pub async fn loop_local_and_shadow(base: u64) -> u64 {
    let mut acc: u64 = 0;
    for i in 0..3 {
        let h = FdHandle::open(base + i) on cancel { h.close(); };
        let w = host_yield(1).await;
        h.close();
        // Shadowing `h` with a plain u64 after consuming the armed guard!
        let h: u64 = w + 1;
        acc += h;
    }
    return acc;
}
"#;
    let rust = blazar::compile(src).unwrap();
    let main_code = r#"
fn main() {
    let s0 = open_real_fd();
    let _s1 = open_real_fd();
    let _s2 = open_real_fd();
    let out = drive(loop_local_and_shadow(s0));
    assert_eq!(out, 6);
    assert_eq!(CLOSED_COUNT.load(Ordering::SeqCst), 3);
    assert_eq!(LIVE_TASKS.load(Ordering::SeqCst), 0);
    assert_eq!(live_fd_slots(), 0);
    println!("loop-ok {}", out);
}
"#;
    let out = differential(&format!("{rust}\n{HOST_HARNESS}\n{main_code}"));
    assert_eq!(out, "loop-ok 6\n");
}
