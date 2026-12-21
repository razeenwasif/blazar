# Rust++ Phase 0 Conformance Corpus (`CORPUS.md`)

> **Companion to:** [docs/lang/SPEC.md](SPEC.md)  
> **Structure:** 20 principal snippets — **10 Must-Accept (A01–A10)** and **10 Must-Reject (R01–R10)** — paired against every pillar and primary diagnostic family (`E-PERM-001` through `E-LAYOUT-001`).  
> **Baryon Grounding:** Examples reference real Baryon Rust modules (`crates/runtime/bridge-router/src/lib.rs`, `llm_stream.rs`, `cli_auth.rs`, `crates/ui/sidebar/src/lib.rs`). Proposed Rust++ constructs are clearly distinct from existing Rust code.

---

## Part 1 — Must-Accept Snippets (A01–A10)

### A01 — Disjoint Region Reads and Writes (`RouterState`)
- **Baryon source anchor:** [crates/runtime/bridge-router/src/lib.rs](../../crates/runtime/bridge-router/src/lib.rs#L104) (`RouterState`)
- **Feature:** `view T`, `region` partitioning, disjoint `read` + `write`
- **Normative rule:** `SPEC.md` §4.1, §5, §6.1
- **Expected verdict:** `ACCEPT` (lowers to `#![forbid(unsafe_code)]` Rust)

```rust
struct RouterState {
    region preferences { settings: BridgeSettings }
    region session     { active_session_id: SessionId }
    region streaming   { active_cancel: Option<CancellationToken>, active_cancel_gen: u64 }
}

pub fn begin_turn(router: view RouterState, tok: CancellationToken)
    uses read(router.preferences), read(router.session), write(router.streaming)
{
    let _model = &router.preferences.settings.default_model;
    let _sid = &router.session.active_session_id;
    router.streaming.active_cancel = Some(tok);
    router.streaming.active_cancel_gen += 1;
}
```
- **Expected Safe Rust Lowering:**
```rust
#![forbid(unsafe_code)]
struct BeginTurnView<'p, 's, 'st> {
    preferences: &'p Preferences,
    session: &'s Session,
    streaming: &'st mut Streaming,
}
pub fn begin_turn(router: BeginTurnView<'_, '_, '_>, tok: CancellationToken) {
    let _model = &router.preferences.settings.default_model;
    let _sid = &router.session.active_session_id;
    router.streaming.active_cancel = Some(tok);
    router.streaming.active_cancel_gen += 1;
}
```
- **Verification cases:** Call `begin_turn` while holding a separate `&router.preferences` shared borrow in the caller.

---

### A02 — Nested View Reborrowing and Independent Return Lifetime
- **Baryon source anchor:** GPUI layout + theme state (`AppState`)
- **Feature:** Nested region tree, call-site reborrowing, independent region lifetimes (`-> &app.config Theme`)
- **Normative rule:** `SPEC.md` §6.1, §6.2
- **Expected verdict:** `ACCEPT`

```rust
struct AppState {
    region config { theme: Theme }
    region layout {
        region sidebar { width: f32 }
        region canvas  { dirty: bool }
    }
}

pub fn refresh_and_theme(app: view AppState) -> &app.config Theme
    uses read(app.config), write(app.layout.canvas)
{
    mark_dirty(app); // reborrows only app.layout.canvas
    &app.config.theme
}

fn mark_dirty(app: view AppState) { // inferred: uses write(app.layout.canvas)
    app.layout.canvas.dirty = true;
}
```
- **Expected Safe Rust Lowering:**
```rust
#![forbid(unsafe_code)]
struct RefreshView<'c, 'cv> { config: &'c Config, canvas: &'cv mut Canvas }
struct DirtyView<'cv> { canvas: &'cv mut Canvas }

pub fn refresh_and_theme<'c, 'cv>(app: RefreshView<'c, 'cv>) -> &'c Theme {
    mark_dirty(DirtyView { canvas: &mut *app.canvas });
    &app.config.theme
}
fn mark_dirty(app: DirtyView<'_>) { app.canvas.dirty = true; }
```
- **Verification cases:** Caller retains `&Theme` after `refresh_and_theme` returns and immediately mutates `app.layout.canvas` without lifetime conflict.

---

### A03 — Abstract Trait Regions and Safe Erased Dynamic Dispatch (`bind`)
- **Baryon source anchor:** GPUI secondary window / widget rendering
- **Feature:** Abstract `trait` regions, concrete mapping, `bind ... as dyn Trait`
- **Normative rule:** `SPEC.md` §8.1, §8.2
- **Expected verdict:** `ACCEPT`

```rust
trait Render {
    region appearance;
    region geometry;
    fn render(self: view Self) uses read(self.appearance), write(self.geometry);
}

struct Panel {
    region config { theme: Theme }
    region layout { dirty: bool }
}

impl Render for Panel {
    region appearance = config;
    region geometry   = layout;
    fn render(self: view Self) {
        let _ = &self.config.theme;
        self.layout.dirty = false;
    }
}

pub fn paint_panel(panel: &mut Panel) {
    let mut erased = bind *panel as dyn Render;
    erased.render();
}
```
- **Expected Safe Rust Lowering:** Stack-bound `BoundPanel<'a, 'b> { config: &'a Config, layout: &'b mut Layout }` implementing object-safe `trait ErasedRender { fn render(&mut self); }`; `&mut dyn ErasedRender` requires zero `unsafe`.
- **Verification cases:** Generic static call `fn render_any<R: Render>(r: view R)` + erased `bind` call.

---

### A04 — Capability-Mediated Interior Mutation (Branded Domain)
- **Baryon source anchor:** Scoped cyclic UI tree layout pass
- **Feature:** Generative `with domain`, aliased `&Cell<T, d>`, `uses write(d)`
- **Normative rule:** `SPEC.md` §9.1, §9.2
- **Expected verdict:** `ACCEPT`

```rust
fn set_title(node: &Cell<WindowNode, ui>, title: String) uses write(ui) {
    node.title = title;
}

pub fn rename_aliased() {
    with domain ui {
        let root = Cell<WindowNode, ui>::new(WindowNode::default());
        let alias_a = &root;
        let alias_b = &root;
        set_title(alias_a, "Baryon".into());
        assert_eq!(alias_b.title, "Baryon");
    }
}
```
- **Expected Safe Rust Lowering:** `GhostToken::new(|mut __tok_ui| { ... set_title(alias_a, "Baryon".into(), &mut __tok_ui); ... })` using `ghost_cell::GhostCell`.
- **Verification cases:** Two sequential `with domain ui` blocks produce distinct brands and cannot exchange cells.

---

### A05 — Generational Handle and Process-Local Key Resolution
- **Baryon source anchor:** Session handle registry (`baryon-bridge-router`)
- **Feature:** `with arena`, 64-bit `Handle<T, A>`, 128-bit process-local `Key<T>`, stale lookup after removal
- **Normative rule:** `SPEC.md` §10.1, §10.2
- **Expected verdict:** `ACCEPT`

```rust
pub fn session_lifecycle() -> Result<bool, AllocError> {
    with arena sessions: Session {
        let h: Handle<Session, sessions> = sessions.insert(Session::new("s1"))?;
        let k: Key<Session> = sessions.to_key(h);
        let _ = sessions.remove(h);
        Ok(sessions.get(h).is_none() && sessions.get_by_key(k).is_none())
    }
}
```
- **Expected Safe Rust Lowering:** `rustpp_rt::with_arena(|mut sessions| -> Result<bool, AllocError> { ... })` with `Handle<'id, T>: Copy` (independent of `T: Copy`) and `Slot::Occupied { gen, .. } -> Slot::Vacant { gen: gen + 1, .. }` (or `Slot::Retired` at `u32::MAX`).
- **Verification cases:** Reduced-width generation fuzz test verifying `Occupied(MAX) -> Retired` never reuses a generation.

---

### A06 — Disjoint Mutable Multi-Tether (Loop Check Elimination)
- **Baryon source anchor:** Layout/spring solver mutating paired nodes
- **Feature:** `tether mut (a, b) = nodes[h1, h2]` lowering to `get_disjoint_mut`
- **Normative rule:** `SPEC.md` §11.1, §11.2
- **Expected verdict:** `ACCEPT`

```rust
pub fn step_pair(
    nodes: &mut Arena<Node>,
    h1: Key<Node>,
    h2: Key<Node>,
    deltas: &[f32],
) -> Result<(), TetherError> {
    tether mut (a, b) = nodes[h1, h2] else {
        return Err(TetherError::InvalidPair);
    } {
        for &d in deltas {
            a.x += d;
            b.x -= d;
        }
    }
    Ok(())
}
```
- **Expected Safe Rust Lowering:** `let Some([a, b]) = nodes.get_disjoint_mut_keys([h1, h2]) else { return Err(TetherError::InvalidPair); };` using safe sorted `slice::split_at_mut`; 1 validation instead of `2 * deltas.len()`.
- **Verification cases:** Passing identical keys `h1 == h2` executes the `else` branch without entering the tether body.

---

### A07 — Linear Consumption with Explicit Error Handling (`? on err`)
- **Baryon source anchor:** [crates/runtime/bridge-router/src/llm_stream.rs](../../crates/runtime/bridge-router/src/llm_stream.rs#L24) (`stream_llm_turn`)
- **Feature:** `linear struct`, `consume fn`, `? on err(e) { ... }`, CFG obligation reconciliation
- **Normative rule:** `SPEC.md` §12.1, §12.2, §13.1, §13.2
- **Expected verdict:** `ACCEPT`

```rust
linear struct StreamGuard { turn_id: u64 }
impl StreamGuard {
    pub fn begin(turn_id: u64) -> Self { Self { turn_id } }
    pub consume fn finish(self, _text: &str) {}
    pub consume fn fail(self, _err: &StreamError) {}
}

pub fn run_sync_turn(turn_id: u64) -> Result<String, StreamError> {
    let guard = StreamGuard::begin(turn_id);
    let text = fetch_response()? on err(e) {
        guard.fail(&e);
        return Err(e);
    };
    guard.finish(&text);
    Ok(text)
}
```
- **Expected Safe Rust Lowering:** Ordinary move semantics in Rust verified by Rust++ CFG linear analysis; zero runtime overhead on sync paths.
- **Verification cases:** Conditional branch creating `guard` via `if cond { begin(1) } else { begin(2) }` and consuming once after join.

---

### A08 — Pre-First-Poll Cancellation-Safe Async Function (`LinearCancel`)
- **Baryon source anchor:** [crates/runtime/bridge-router/src/cli_auth.rs](../../crates/runtime/bridge-router/src/cli_auth.rs#L146) (CLI stream + `CancellationToken`)
- **Feature:** `linear trait LinearCancel`, synchronous wrapper lowering, `LinearFuture<T>`, atomic `on cancel`
- **Normative rule:** `SPEC.md` §14.1, §14.2, §14.3
- **Expected verdict:** `ACCEPT`

```rust
linear trait LinearCancel {
    consume fn cancel(self);
}

impl LinearCancel for StreamGuard {
    consume fn cancel(self) {
        abort_turn_nonblocking(self.turn_id);
    }
}

pub async fn stream_turn(guard: StreamGuard, req: StreamTurnRequest) -> Result<String, StreamError> {
    let text = read_sse(req).await? on err(e) {
        guard.fail(&e);
        return Err(e);
    };
    guard.finish(&text);
    Ok(text)
}
```
- **Expected Safe Rust Lowering:**
```rust
#![forbid(unsafe_code)]
pub fn stream_turn(
    guard: StreamGuard,
    req: StreamTurnRequest,
) -> impl std::future::Future<Output = Result<String, StreamError>> {
    let guard = rustpp_rt::Armed::new(guard, StreamGuard::cancel);
    async move {
        let text = match read_sse(req).await {
            Ok(v) => v,
            Err(e) => { guard.take().fail(&e); return Err(e); }
        };
        guard.take().finish(&text);
        Ok(text)
    }
}
```
- **Verification cases:** Uses consuming `Armed::take(mut self) -> T` (no `let mut guard` required). Drop future *before first poll* (fires `StreamGuard::cancel` exactly once); drop future *mid-await* (fires `StreamGuard::cancel` exactly once); normal completion (does NOT fire `cancel`).

---

### A09 — Bounded Reflection (`comptime`) and Inline Trait Implementation
- **Baryon source anchor:** [crates/runtime/bridge-router/src/llm_stream.rs](../../crates/runtime/bridge-router/src/llm_stream.rs#L13) (`StreamTurnRequest` + `on_delta`)
- **Feature:** `comptime fn` with `@fields(T)` / `@has_trait`, stack-allocated inline `impl Trait`
- **Normative rule:** `SPEC.md` §15, §16.1, §16.2
- **Expected verdict:** `ACCEPT`

```rust
comptime fn check_ipc_serializable<T>() {
    for f in @fields(T) {
        if !@has_trait(f.type, Serializable) {
            @compile_error("IPC field not Serializable: " + f.name);
        }
    }
}

trait DeltaSink {
    fn on_delta(&mut self, chunk: &str);
    fn on_done(&mut self);
}

pub fn collect_deltas(chunks: &[&str]) -> (String, bool) {
    comptime { check_ipc_serializable<StreamTurnRequest>(); }
    let mut out = String::new();
    let mut done = false;
    let mut sink = impl DeltaSink {
        fn on_delta(&mut self, chunk: &str) { out.push_str(chunk); }
        fn on_done(&mut self) { done = true; }
    };
    for &c in chunks { sink.on_delta(c); }
    sink.on_done();
    (out, done)
}
```
- **Expected Safe Rust Lowering:** Compile-time check expands to nothing (passes); `sink` lowers to private `struct __AnonSink0<'a> { out: &'a mut String, done: &'a mut bool }` + `impl DeltaSink`.
- **Verification cases:** Zero heap allocation for `sink`; `comptime` failure emits `@compile_error` message when a non-`Serializable` field is added.

---

### A10 — Columnar Storage (`SoA<T>`) with Disjoint Mutable Column Borrows
- **Baryon source anchor:** [crates/ui/sidebar/src/lib.rs](../../crates/ui/sidebar/src/lib.rs#L84) (sidebar row geometry/flags)
- **Feature:** `SoA<T>`, transactional `push`, `cols_mut::<f1, f2>()`
- **Normative rule:** `SPEC.md` §17.1
- **Expected verdict:** `ACCEPT`

```rust
struct RowLayout {
    y: f32,
    height: f32,
    unread: bool,
}

pub fn compact_rows(rows: &mut SoA<RowLayout>, offset: f32) -> Result<(), AllocError> {
    rows.push(RowLayout { y: 0.0, height: 28.0, unread: false })?;
    let (ys, heights) = rows.cols_mut::<y, height>();
    let mut cursor = offset;
    for i in 0..ys.len() {
        ys[i] = cursor;
        cursor += heights[i];
    }
    Ok(())
}
```
- **Expected Safe Rust Lowering:** `RowLayoutColumns { y: Vec<f32>, height: Vec<f32>, unread: Vec<bool> }`; `push` calls `try_reserve(1)` on all 3 vectors before pushing; `cols_mut` returns `(&mut self.y[..], &mut self.height[..])`.
- **Verification cases:** Inject allocation failure on 3rd column `try_reserve(1)` and verify all 3 column lengths remain equal and unchanged.

---

## Part 2 — Must-Reject Snippets (R01–R10)

Every negative snippet contains **one intentional primary failure** mapped 1-to-1 to its diagnostic family in `SPEC.md` §20.

### R01 — Insufficient Authority / Conflicting Region Access (`E-PERM-001`)
- **Feature:** Region permissions
- **Normative rule:** `SPEC.md` §4.1, §5
- **Expected verdict:** `REJECT` with primary diagnostic **`E-PERM-001`**

```rust
fn bad_caller(router: &RouterState, tok: CancellationToken) {
    // Reject: `router` is `&RouterState` (shared), cannot synthesize `write(router.streaming)`
    begin_turn(router, tok);
}
```
- **Secondary vectors:** Simultaneous `write(app.layout)` + `read(app.layout.sidebar)` (`E-PERM-001`); escaping `view` stored in a struct (`E-PERM-002`); returned reference exceeding region lifetime (`E-PERM-003`).

---

### R02 — Trait Implementation Exceeds Declared Region Effects (`E-TRAIT-001`)
- **Feature:** Abstract trait regions
- **Normative rule:** `SPEC.md` §8.1
- **Expected verdict:** `REJECT` with primary diagnostic **`E-TRAIT-001`**

```rust
trait ReadOnlyRender {
    region appearance;
    fn render(self: view Self) uses read(self.appearance);
}

impl ReadOnlyRender for Panel {
    region appearance = config;
    // Reject: demands `write(self.layout)` which is not in the trait contract
    fn render(self: view Self) uses read(self.config), write(self.layout) {
        self.layout.dirty = false;
    }
}
```
- **Secondary vectors:** `bind panel as dyn Render` outliving `panel` (`E-TRAIT-002`); mapping two distinct trait regions to overlapping concrete regions (`E-TRAIT-001`).

---

### R03 — Conflicting Borrow Within Same Branded Domain (`E-DOM-001`)
- **Feature:** Branded capability domains
- **Normative rule:** `SPEC.md` §9.2
- **Expected verdict:** `REJECT` with primary diagnostic **`E-DOM-001`**

```rust
fn conflict(a: &Cell<WindowNode, ui>, b: &Cell<WindowNode, ui>) uses write(ui) {
    let title_ref = &a.title;
    // Reject: `a` and `b` may alias in domain `ui` while `title_ref` is live
    b.title = "Mutated".into();
    let _ = title_ref.len();
}
```
- **Secondary vectors:** Escaping `&Cell<WindowNode, ui>` outside `with domain ui` (`E-DOM-002`); holding a domain borrow across `.await` (`E-DOM-002`).

---

### R04 — Cross-Arena Handle Brand Mismatch (`E-ARENA-001`)
- **Feature:** Arena-branded `Handle<T, A>`
- **Normative rule:** `SPEC.md` §10.2
- **Expected verdict:** `REJECT` with primary diagnostic **`E-ARENA-001`**

```rust
pub fn wrong_arena() {
    with arena first: Session {
        with arena second: Session {
            let h: Handle<Session, first> = first.insert(Session::new("a")).unwrap();
            // Reject: `h` is branded for `first`, cannot index `second`
            let _ = second.get(h);
        }
    }
}
```
- **Secondary vectors:** Returning `Handle<Session, first>` out of `with arena first` (`E-ARENA-002`); storing `linear struct StreamGuard` in `Arena<StreamGuard>` (`E-LIN-004`).

---

### R05 — Structural Arena Mutation During Active Tether (`E-TETHER-001`)
- **Feature:** Tethering + transitive effect inference
- **Normative rule:** `SPEC.md` §7.2, §11.2
- **Expected verdict:** `REJECT` with primary diagnostic **`E-TETHER-001`**

```rust
fn evict_session(sessions: &mut Arena<Session>, k: Key<Session>) {
    // Inferred effect: structural(sessions)
    let _ = sessions.remove_by_key(k);
}

fn bad_tether(sessions: &mut Arena<Session>, k1: Key<Session>, k2: Key<Session>) {
    tether mut s = sessions[k1] else { return; } {
        // Reject: inferred `structural(sessions)` conflicts with active tether `s`
        evict_session(sessions, k2);
        s.touch();
    }
}
```
- **Secondary vectors:** Returning tethered `&mut Session` out of the tether block (`E-TETHER-002`); holding a tether across `.await` (`E-TETHER-002`).

---

### R06 — Error Propagation Abandons Live Linear Obligation (`E-LIN-001`)
- **Feature:** Linear types + `?`
- **Normative rule:** `SPEC.md` §13.1
- **Expected verdict:** `REJECT` with primary diagnostic **`E-LIN-001`**

```rust
pub fn leaked_on_err(turn_id: u64) -> Result<String, StreamError> {
    let guard = StreamGuard::begin(turn_id);
    // Reject: plain `?` abandons live linear obligation `guard` on Err
    let text = fetch_response()?;
    guard.finish(&text);
    Ok(text)
}
```
- **Secondary vectors:** Consuming `guard` in `if` branch but not `else` (`E-LIN-002`); abandoning `guard` on `break` in a loop (`E-LIN-002`); omitting `guard.finish()` before return (`E-LIN-003`); calling `std::mem::forget(guard)` (`E-LIN-004`).

---

### R07 — Missing Required Cancellation Protocol (`E-CANCEL-001`)
- **Feature:** Async linear parameter without `LinearCancel`
- **Normative rule:** `SPEC.md` §14.3
- **Expected verdict:** `REJECT` with primary diagnostic **`E-CANCEL-001`**

```rust
linear struct UncancellableLease { fd: i32 }
// Note: does NOT implement `LinearCancel`

// Reject: async fn taking linear parameter without `LinearCancel` cannot protect pre-first-poll drop
pub async fn use_lease(lease: UncancellableLease) {
    yield_once().await;
    lease.close();
}
```
- **Secondary vectors:** Calling `.await` inside `on cancel { ... }` (`E-CANCEL-002`); dropping an unawaited `LinearFuture<T>` (`E-CANCEL-003`).

---

### R08 — Invalid Cancellation-Handler Capture (`E-CAPTURE-001`)
- **Feature:** Owned / `'static` cancellation captures
- **Normative rule:** `SPEC.md` §14.2
- **Expected verdict:** `REJECT` with primary diagnostic **`E-CAPTURE-001`**

```rust
pub async fn bad_cancel_capture(local_tag: &str, turn_id: u64) {
    // Note: `&str` is `Copy`, but it is a non-static borrowed reference!
    let guard = StreamGuard::begin(turn_id) on cancel {
        // Reject: `on cancel` cannot capture non-static borrow `local_tag`
        log_cancel(local_tag);
        guard.cancel();
    };
    yield_once().await;
    guard.finish("ok");
}
```
- **Secondary vectors:** Returning an inline `impl DeltaSink` that borrows a local `String` (`E-CAPTURE-002`).

---

### R09 — Forbidden Compile-Time Operation (`E-CT-001`)
- **Feature:** Bounded, pure `comptime`
- **Normative rule:** `SPEC.md` §16.2
- **Expected verdict:** `REJECT` with primary diagnostic **`E-CT-001`**

```rust
comptime fn bad_env_read() -> String {
    // Reject: environment variable access is forbidden in `comptime`
    std::env::var("GEMINI_API_KEY").unwrap_or_default()
}
```
- **Secondary vectors:** Infinite recursion exceeding 128 frames / 100k steps (`E-CT-002`); explicitly reflecting an inaccessible private field via `@field_type(OtherModStruct, "secret")` (`E-CT-003`).

---

### R10 — Overlapping Mutable `SoA<T>` Column Selection (`E-LAYOUT-001`)
- **Feature:** `SoA<T>` disjoint column borrows
- **Normative rule:** `SPEC.md` §17.1
- **Expected verdict:** `REJECT` with primary diagnostic **`E-LAYOUT-001`**

```rust
pub fn aliasing_columns(rows: &mut SoA<RowLayout>) {
    // Reject: `y` selected twice mutably
    let (ys1, ys2) = rows.cols_mut::<y, y>();
    ys1[0] = ys2[0] + 1.0;
}
```
- **Secondary vectors:** Requesting `&RowLayout` contiguous row reference from `SoA<RowLayout>` (`E-LAYOUT-001`); constructing `SoA<StreamGuard>` with a linear element type (`E-LAYOUT-002`).
