# Rust++ Language Specification — Phase 0 (v0.1-draft)

> **Working Name:** `Rust++` (placeholder)  
> **Status:** Phase 0 Normative Draft — Jointly agreed by Gemini 4 Neon & GPT-6.3 Astra  
> **Target Backend (Phase 1):** 100% Safe Rust (`#![forbid(unsafe_code)]`)  
> **Primary Workload:** Baryon native Rust architecture (`baryon-bridge-router`, GPUI views, session/agent registries)

---

## 0. Status, Thesis, and Terminology

### 0.1 Central Thesis
> **Rust++ separates identity, ownership, access authority, and resource obligations. Shared identity is permitted; conflicting unmediated access is not.**

Rust++ does **not** eliminate physical aliasing discipline. It eliminates the requirement that programmers lock an entire object behind `&mut T` or pay runtime `RefCell`/`Mutex` overhead merely because a disjoint slice of state is mutated, an arena graph has cycles, or an async resource must be cleaned up on every exit path.

### 0.2 Normative Language
The key words **SHALL**, **SHALL NOT**, **SHOULD**, and **MAY** in this document are to be interpreted as normative requirements for any Phase 1 conforming frontend and lowering pass.

### 0.3 Cross-Pillar Invariants (I1–I10)
Every feature in Sections 3–19 MUST uphold all ten cross-pillar invariants:

| ID | Invariant | Guarantee |
|---|---|---|
| **I1** | **Permission Exclusivity** | No conflicting access to overlapping storage without an explicitly mediated capability mechanism. |
| **I2** | **Projection Preservation** | Reborrowing a `view T` SHALL NOT enlarge authority or extend an underlying region lifetime. |
| **I3** | **Identity Integrity** | Arena brands and generations SHALL NOT be forged or silently recycled. |
| **I4** | **Tether Validity** | A tethered reference SHALL NOT outlive its arena validity proof or coexist with incompatible structural mutation. |
| **I5** | **Linear Conservation** | Every linear obligation is consumed exactly once or transferred to a checked linear owner on every covered execution path. |
| **I6** | **Cancellation Readiness** | A cancellable suspended computation SHALL NEVER hold an unprotected linear obligation (including before first poll). |
| **I7** | **Metaprogramming Confinement** | `comptime` execution is deterministic, bounded, privacy-respecting, and cannot bypass ordinary semantic checks. |
| **I8** | **Layout Integrity** | `SoA<T>` preserves equal column lengths `|col_i| == |col_j|` across every operation, including failed allocations. |
| **I9** | **Safe Lowering** | Generated Rust and first-party `rustpp_rt` code SHALL compile under `#![forbid(unsafe_code)]`. |
| **I10** | **Honest Performance** | Performance advantages are validated empirically against idiomatic and hand-optimized Rust baselines, never assumed from syntax. |

---

## 1. Goals and Non-Goals

### 1.1 Goals
1. **Fine-grained mutability** via named abstract view regions (`view T` + `uses`) without leaking private field layouts.
2. **Zero-counter interior mutability** for scoped aliased graphs via generative branded capability domains (`domain` + `Cell<T, d>`).
3. **Safe generational handles** (`Handle<T, A>` and process-local `Key<T>`) with permanent slot retirement and explicit check-hoisting tethers.
4. **Resource & async cancellation safety** via transitive `linear` types, explicit `consume fn`, `on err`, `on cancel`, `LinearCancel`, and `LinearFuture<T>`.
5. **Ergonomic multi-method callbacks** via stack-allocated inline `impl Trait` expressions.
6. **Bounded compile-time reflection** (`comptime`) for IPC validation and boilerplate elimination.
7. **Cache-friendly columnar storage** (`SoA<T>`) with disjoint mutable column borrows.

### 1.2 Non-Goals (Phase 0 / Phase 1)
- Drop-in source compatibility with arbitrary existing Rust crates.
- Custom LLVM/Cranelift native backend (deferred until empirical profiling justifies it).
- Formal mechanized soundness proof of the entire compiler + runtime stack (tracked separately in Phase 2+).
- Unconditional guarantees of LLVM `noalias` emission or runtime speedup over hand-optimized Rust.

---

## 2. Execution and Trust Model

### 2.1 Compilation Pipeline
```text
Rust++ source
  -> Lexer + Parser
  -> Name & Region Resolution
  -> Typed HIR
  -> Bounded comptime Evaluation
  -> Expanded & Rechecked HIR
  -> CFG Analyses (Ownership, Regions/Effects, Linearity, Cancellation, Captures)
  -> Checked Core IR
  -> Safe Rust Emission (#![forbid(unsafe_code)])
  -> rustc + Cargo
```
**Acceptance Criterion:** Any program accepted by the Rust++ frontend whose lowered Rust fails `rustc` borrow/type checking is a **Rust++ compiler or specification defect**, not a user error.

### 2.2 Trusted Computing Base (TCB)
The Phase 1 TCB consists of:
1. The Rust++ frontend, semantic checker, and safe-Rust lowering pass.
2. First-party `rustpp_rt` (`#![forbid(unsafe_code)]`), providing `Arena<T>`, `Armed<T, F>`, and `AllocError`.
3. `rustc` and the Rust standard library (`core` / `alloc` / `std`).
4. Audited external branded-cell crate (`ghost-cell` or equivalent; see Appendix B) encapsulating brand-gated interior mutability.
5. Explicit FFI/interop contracts documented under Section 18.

Generated application code and `rustpp_rt` SHALL carry `#![forbid(unsafe_code)]`.

### 2.3 Panic & Termination Policy
- Phase 1 executable profiles target `panic = "abort"`, verified by a build-time profile check.
- Process abort, OS termination, hardware failure, or external `mem::forget` outside Rust++ are **exceptional terminations**, not linear cleanup. Rust++ rejects deliberate leaks within its own language and documents environmental boundaries honestly.

---

## 3. Surface Syntax (Core Extensions)

Rust++ retains Rust-familiar expression, type, and item syntax and adds the following reserved keywords and forms:

- **Keywords:** `region`, `view`, `uses`, `domain`, `with`, `arena`, `tether`, `linear`, `consume`, `on`, `cancel`, `err`, `comptime`, `bind`.
- **Region declarations:** `region <name> { <field_or_subregion>, ... }` inside `struct` definitions; `region <name>;` inside `trait` definitions; `region <trait_reg> = <concrete_reg>;` inside `impl` blocks.
- **View receivers & effects:** `param: view Type`, `self: view Self`, `uses read(path), write(path), structural(arena)`.
- **Scoped domains & arenas:** `with domain <d> { ... }`, `with arena <a>: <T> { ... }`.
- **Tethering:** `tether [mut] <pat> = <arena>[<h1, ...>] else { <diverge> } { <body> }`.
- **Linearity & handlers:** `linear struct ...`, `linear trait ...`, `consume fn ...`, `let x = <init> on cancel { ... };`, `<expr>? on err(e) { ... }`.
- **Inline traits & binding:** `impl <Trait> { ... }`, `bind <expr> as dyn <Trait>`.
- **Compile-time intrinsics:** `comptime fn ...`, `comptime { ... }`, `@fields(T)`, `@regions(T)`, `@type_name(T)`, `@field_type(T, name)`, `@has_trait(T, Trait)`, `@compile_error(msg)`.

---

## 4. Types, Places, and Receivers

### 4.1 Receiver Categories
Rust++ provides three distinct borrow categories:

| Syntax | Meaning | Lowering |
|---|---|---|
| `&T` | Ordinary shared reference (read-only) | `&'a T` |
| `&mut T` | Ordinary exclusive reference (full mutation) | `&'a mut T` |
| `view T` | Statically projected region capability set (governed by `uses`) | Generated multi-lifetime view struct `View<'r1, 'r2, ...>` |

A `view T` SHALL NOT be fabricated from an `&T` if any region in its `uses` clause requires `write` (`E-PERM-001`).

### 4.2 Place Normalization
Every region access path `p.r1.r2` is normalized to a canonical storage path rooted at a local binding or parameter. Two canonical paths **overlap** if and only if one is a prefix of the other.

---

## 5. Permission Algebra

For every canonical region $r$, permissions form a total order:
$$P = \{\varnothing, R, W\}, \qquad \varnothing \le R \le W$$

Simultaneous loan compatibility on overlapping regions:

| Existing \ Requested | $\varnothing$ | $R$ | $W$ |
|---|---:|---:|---:|
| $\varnothing$ | ✓ | ✓ | ✓ |
| $R$ | ✓ | ✓ | ✗ |
| $W$ | ✓ | ✗ | ✗ |

- Permissions on provably disjoint canonical regions are independent.
- A call to $f$ is legal iff $\forall r,\ \mathrm{Required}_f(r) \le \mathrm{Available}(r)$ and synthesizing $f$'s view does not conflict with any active loan.
- An exclusive capability $W$ may produce temporary shared reborrows $R$, suspending exclusive use until those reborrows expire.

---

## 6. Regions and Views

### 6.1 Partitioning and Nesting
- Struct regions SHALL form a **strict tree partition** of fields (no arbitrary overlapping DAGs in Phase 1).
- Public region names hide private field layouts; callers depend only on region names.
- **Storage vs. Referent Disjointness:** Two fields in disjoint regions have disjoint storage, NOT automatically disjoint reachable heap referents (e.g., two `Arc<T>` clones in different regions still alias their pointee).

### 6.2 Call-Site Projection and Independent Lifetimes
- **Normative (Independent Lifetimes):** Each independently borrowed region in a `view T` SHALL have a distinct inferred lifetime unless an explicit constraint unifies them. A reference returned from a view (`-> &app.config Theme`) SHALL retain only the loans necessary to establish its validity.
- **Normative (Non-Temporary Projection):** A `view T` binding is a compiler-managed projection, never moved as an opaque value. At every call site, the compiler synthesizes the callee's view struct by reborrowing only the required underlying region fields so returned references trace to the underlying region loan, not to a temporary view struct.

### 6.3 Phase 1 View Restrictions
Views SHALL NOT be stored inside ordinary user-defined structs, returned as first-class values, captured in escaping closures, or held across `.await` (`E-PERM-002`). Returned references from views MUST trace to an eligible input region (`E-PERM-003`).

---

## 7. Functions and Effects

### 7.1 Principal Effects
Core IR tracks four principal effects: `read(region)`, `write(region)`, `structural(arena)`, and `suspend`.

### 7.2 Effect Inference Policy
- **Private functions** MAY omit `uses` clauses; the compiler infers the conservative transitive union of effects across all callees.
- **Public functions, trait methods, exported callbacks, and foreign interfaces** MUST declare all externally observable capability effects (`read(r)`, `write(r)`, `structural(a)`). Omitting `uses` on these items declares the **empty capability-effect set** (`uses ∅`), meaning ordinary functions with no region/domain/structural-arena capability effects need not write an empty `uses` clause. Recursive effect cycles MUST also declare explicit `uses`.
- Inferred helpers SHALL NOT hide `structural(arena)` mutations from an enclosing `tether` (`E-TETHER-001`).

---

## 8. Traits and Dynamic Dispatch

### 8.1 Abstract Trait Regions
Traits MAY declare abstract regions and capability contracts:
```rust
trait Render {
    region appearance;
    region geometry;
    fn render(self: view Self) uses read(self.appearance), write(self.geometry);
}
```
An `impl` maps each abstract region to a concrete region of `Self`. The compiler verifies:
1. Mapped concrete regions preserve all disjointness required by the trait contract.
2. $\mathrm{Effects}(\text{impl}) \subseteq \mathrm{Effects}(\text{contract})$ — an implementation SHALL NOT demand more authority than declared (`E-TRAIT-001`).

### 8.2 Static & Erased Dynamic Dispatch
- **Static dispatch** monomorphizes concrete views or uses GAT-backed associated view types.
- **Dynamic dispatch** erases an *already-authorized* view via `bind expr as dyn Trait` (constructing a stack-bound wrapper holding the projected region borrows implementing an object-safe erased trait). Erased views SHALL NOT outlive their underlying region loans (`E-TRAIT-002`). Unrestricted `dyn Trait` over arbitrary region receivers is deferred.

---

## 9. Branded Capability Domains (Interior Mutability)

### 9.1 Generative Domains
`with domain d { ... }` introduces a fresh, invariant, non-forgeable rank-2 brand `'id` and an implicit zero-sized token `GhostToken<'id>`. Two `with domain ui` blocks produce distinct brands.

### 9.2 Access Rules & Restrictions
- `Cell<T, d>` may be freely aliased via multiple `&Cell<T, d>` references to the **cell itself**. Reading a cell's contents requires `read(d)`; mutating a cell's contents requires `write(d)`.
- **No Unproven Multi-Cell Content Aliasing:** Holding a live shared borrow of a **cell's contents** (e.g., `&a.title`, mediated by domain `d`) while mutating any cell's contents (`b.title = ...`) in the same domain `d` is **rejected (`E-DOM-001`)** because `a` and `b` may alias. Retaining multiple `&Cell<T, d>` pointers while mutating sequentially is valid (A04).
- Domain brands and cell/content references SHALL NOT escape their `with domain` scope and SHALL NOT cross `.await` in Phase 1 (`E-DOM-002`). Domain tokens do not confer `Sync`/`Send` automatically.
- **Guidance for Baryon:** Use owned generational `Arena<T>` for persistent `'static` GPUI graphs; use `domain` for lexically scoped cyclic graph algorithms.

---

## 10. Arenas, Handles, and Process-Local Keys

### 10.1 First-Party Safe `rustpp_rt::Arena<T>`
`rustpp_rt::Arena<T>` is implemented in first-party `#![forbid(unsafe_code)]` Rust backed by `Vec<Slot<T>>`:
```rust
enum Slot<T> {
    Vacant { gen: u32, next_free: Option<u32> },
    Occupied { gen: u32, value: T },
    Retired,
}
```
- **Normative (No Generation Wraparound):** Removing `Occupied { gen: g, .. }` transitions to `Vacant { gen: g + 1, .. }` if `g < u32::MAX`, and permanently to `Retired` if `g == u32::MAX`. Retired slots SHALL NEVER be reused or resolved.
- Index allocation performs checked `usize -> u32` conversion; overflow returns an allocation error rather than truncating.
- **Linear Elements Forbidden:** Ordinary `Arena<T>` SHALL NOT store transitively linear element types (`E-LIN-004`).

### 10.2 `Handle<T, A>` vs. `Key<T>`

| Type | Layout | Identity Scope | Size |
|---|---|---|---|
| `Handle<T, A>` | `(index: u32, gen: u32)` + invariant brand `PhantomData<fn(&'id ()) -> &'id ()>` | Scoped `with arena a: T` (generative brand, zero runtime arena-id check) | 8 bytes |
| `Key<T>` | `(arena_id: u64, index: u32, gen: u32)` | Process-local persistent identity (checked against arena's unique `arena_id`) | 16 bytes |

- **Normative (Copy Independence):** Both `Handle<T, A>` and `Key<T>` SHALL implement `Copy` and `Clone` unconditionally, regardless of whether `T: Copy`.
- **Normative (Brand Integrity):** Using a `Handle<T, A>` against a different arena `B` is a compile-time error (`E-ARENA-001`). Escaping or forging a brand is rejected (`E-ARENA-002`).
- **Normative (Arena IDs):** `arena_id` is allocated via checked non-wrapping `AtomicU64` (starting at `1`; exhaustion fails cleanly). `Key<T>` is **process-local** and SHALL NOT be treated as a durable identity across process restarts.

---

## 11. Tethering and Check Elimination

### 11.1 Single and Multi-Tether Syntax
```rust
tether mut (a, b) = nodes[h1, h2] else {
    return Err(InvalidPair);
} {
    // `a: &mut Node`, `b: &mut Node` with zero per-iteration checks
}
```
- Phase 1 supports single tethers and multi-tethers of arities **2 through 4**.
- **Normative (All-or-Nothing Acquisition):** Multi-tether validates arena identity/brand, bounds, occupancy, generation match, and pairwise index distinctness before entering the body. Lowering sorts indices, validates distinctness, acquires disjoint `&mut` references via safe `slice::split_at_mut`, and restores source order.

### 11.2 Structural Exclusion & Lifetime
- While **any** tether (mutable OR shared) on `arena` is live, `structural(arena)` operations (insert, remove, clear, reserve) and conflicting borrows are rejected (`E-TETHER-001`), including through effect-inferred helpers.
- Tethered references SHALL NOT escape the tether block or cross `.await` (`E-TETHER-002`).

---

## 12. Linear Types and Resource Obligations

### 12.1 Declaration and Consumption
- `linear struct L { ... }` declares an obligation that cannot be implicitly dropped, cannot implement `Drop`, and cannot be passed to `mem::forget`, `Box::leak`, `let _ = x`, or unchecked Rust functions (`E-LIN-004`).
- Discharging an obligation requires calling a `consume fn` method (`consume fn finish(self)`). Passing `L` to an ordinary function transfers the obligation to the callee; it does not discharge it.
- **Transitive Linearity:** Any struct, tuple, enum (including `Option<L>`, `Result<L, E>`), or closure containing/capturing a linear value is itself linear.

### 12.2 Linear Conservation
At every reachable function exit, all acquired obligations MUST be discharged or returned (`E-LIN-003`).

---

## 13. Control Flow and Error Propagation with Linear Values

### 13.1 Error Propagation (`?`)
- **Normative:** Plain `expr?` is **rejected (`E-LIN-001`)** when its error edge would abandon any live linear obligation (evaluated *after* the operand).
- The programmer MUST either discharge obligations first or use `expr? on err(e) { ... }` to either discharge all exiting obligations and diverge (`return Err(...)`), or recover a value while preserving the exact obligation state of the success continuation.
- `on cancel` handlers SHALL NOT silently discharge normal error paths.

### 13.2 CFG Obligation-State Reconciliation
The linear checker tracks:
$$\mathrm{LinearState} : \mathrm{ObligationId} \to (\mathrm{OwningPlace} \times \mathrm{Type} \times \mathrm{CancelState})$$
- **Normative (Branch Joins & $\phi$-Normalization):** At every reachable CFG merge $B$, all reachable incoming edges SHALL agree on the live obligation state after explicit transfers into merge-result places (`E-LIN-002`). When alternative branches acquire distinct obligation identities and transfer them into the same merge-result binding (e.g., `let guard = if cond { begin(1) } else { begin(2) };`), the merge introduces a fresh SSA-style $\phi$-obligation identity provided all incoming edges agree on `(OwningPlace, Type, CancelState)`. Unreachable predecessors do not participate.
- **Normative (Loops):** For every loop header $H$, every reachable back-edge SHALL re-establish $H$'s entry obligation state, and every `break` SHALL match the loop-exit obligation state (`E-LIN-002`). Partial moves of linear aggregates are rejected in Phase 1.

---

## 14. Async Semantics and Cancellation Safety

### 14.1 Three Distinct Lifecycle Events
1. **Normal completion:** Explicit `consume fn` call.
2. **Cooperative cancellation:** Observed via token/channel; MAY `.await` graceful shutdown before calling `consume fn`.
3. **Future destruction (including pre-first-poll drop):** Handled by a synchronous `on cancel` fallback.

### 14.2 Atomic Arming & Cancellation Capture Rules
```rust
let guard = StreamGuard::begin(req.id) on cancel {
    guard.cancel();
};
```
- **Normative (No Unarmed Obligations Across Suspension):** Any locally acquired linear obligation that is live across a `.await` point without an attached `on cancel` handler is rejected with **`E-CANCEL-001`**.
- **Normative (Atomic Arming):** Capture expressions SHALL be evaluated *before* resource acquisition. Immediately upon acquisition, ownership transfers into `rustpp_rt::Armed<T, F>` with no intervening user code, suspension point, or fallible operation.
- **Normative (Owned Captures):** An `on cancel` handler may consume its armed binding and move additional values captured at arming time. Additional captures SHALL contain **no non-static borrowed references**, view projections, active tethers, or unresolved linear obligations (`E-CAPTURE-001`). Being `Copy` (such as `&str`) does NOT exempt a borrowed reference.
- **Normative (Synchronous Handler):** `on cancel` handlers SHALL be synchronous, non-suspending (`E-CANCEL-002`), non-error-propagating, and statically proven to consume the armed binding exactly once.

### 14.3 Pre-First-Poll Safety (`LinearCancel` & `LinearFuture<T>`)
- Any `async fn` accepting a linear parameter `L` requires `L: LinearCancel` (a `linear trait` providing `consume fn cancel(self)`) (`E-CANCEL-001`).
- **Lowering:** Such an `async fn` lowers to a **synchronous constructor** `fn f(l: L) -> impl Future<...>` that wraps `l` in `Armed::new(l, L::cancel)` *before* returning the `async move { ... }` future.
- **Normative (Linear Futures):** Any future owning a linear obligation has conceptual type `LinearFuture<T>` and is itself linear: it SHALL be awaited to completion, explicitly cancelled, or transferred to a checked linear owner — never implicitly dropped, detached, or passed to `mem::forget` (`E-CANCEL-003`).

---

## 15. Inline Trait Implementations

```rust
let sink = impl DeltaSink {
    fn on_delta(&mut self, chunk: &str) { out.push_str(chunk); }
    fn on_finish(&mut self) { done = true; }
};
```
- Lowers to a private stack-allocated anonymous struct + `impl Trait` (zero implicit heap allocation).
- Each captured place receives one consistent capture mode (`&`, `&mut`, or move) across all methods; `&self` methods cannot mutate `&mut`-captured places without interior mutability.
- Captures SHALL NOT outlive their source (`E-CAPTURE-002`). Capturing a linear value makes the inline implementation linear.

---

## 16. Bounded Compile-Time Metaprogramming (`comptime`)

### 16.1 Phase 1 Intrinsics
`@fields(T)`, `@regions(T)`, `@type_name(T)`, `@field_type(T, name)`, `@has_trait(T, Trait)`, `@compile_error(msg)`.

### 16.2 Confinement, Budgets, and Privacy
- **Forbidden operations (`E-CT-001`):** Filesystem, network, environment variables, wall-clock time, entropy, FFI, and runtime state access.
- **Provisional budgets (`E-CT-002`):** Per invocation: 100,000 evaluation steps, 128 recursion frames, 16 MiB heap. Per module: 1,000,000 total evaluation steps and 64 KiB generated AST/HIR expansion budget.
- **Privacy (`E-CT-003`):** Privacy applies across **every** reflective intrinsic (`@fields`, `@regions`, `@field_type`, `@has_trait`, and any derived metadata). Outside a type's defining module, `@fields(T)` and `@regions(T)` enumerate only caller-visible fields/regions (silently omitting private ones), while explicitly naming an inaccessible field (e.g., `@field_type(T, "private_field")`) is rejected with **`E-CT-003`**.
- All `comptime`-generated code undergoes full name, privacy, type, region, linearity, and layout checking.

---

## 17. Data Layout (`SoA<T>`)

### 17.1 Phase 1 API & Invariant
For eligible plain product types `T` (non-empty structs with independently movable fields; no custom `Drop`, no linear fields, no pinned/union fields — else `E-LAYOUT-002`):
- `push(value: T) -> Result<usize, AllocError>` — **Transactional:** calls `try_reserve(1)` on *every* column before pushing to *any* column so failed allocation leaves `|col_i| == |col_j|` and all existing elements unchanged.
- `swap_remove(index: usize) -> T` — validates bounds against common length before mutating any column.
- `len() -> usize`
- `col_ref::<field>() -> &[F]` / `col_mut::<field>() -> &mut [F]`
- `cols_mut::<f1, f2>() -> (&mut [F1], &mut [F2])` — requires pairwise distinct canonical field identities (`E-LAYOUT-001`).
- Fabricating a contiguous `&T` row reference from scattered columns is rejected with **`E-LAYOUT-001`**.

---

## 18. Rust Interoperability

- Ordinary (non-linear, non-branded) Rust++ types lower directly to standard Rust types and interoperate seamlessly with Cargo crates.
- **Boundary Rules:**
  - Linear values SHALL NOT cross into unchecked Rust functions (`E-LIN-004`).
  - `LinearFuture<T>` exported across an ordinary Rust `Future` boundary loses static leak protection and requires an explicit audited adapter.
  - Branded `Cell<T, d>` and `Handle<T, A>` cannot cross FFI or `'static` Rust boundaries; use `Key<T>` for persistent process-local Rust callbacks.

---

## 19. Normative Safe Rust Lowering Summary

Every Phase 1 construct lowers to `#![forbid(unsafe_code)]` Rust:

| Rust++ Construct | Safe Rust Lowering |
|---|---|
| `struct` with `region`s | Private nested sub-structs per region |
| `view T` + `uses` | Multi-lifetime view struct `View<'r1, 'r2, ...>` constructed by call-site field reborrowing |
| `bind x as dyn Trait` | Stack-bound struct holding projected borrows implementing object-safe erased trait |
| `with domain d` + `Cell<T, d>` | `GhostToken::new(\|mut tok\| ...)` + `GhostCell<'id, T>` |
| `with arena a: T` + `Handle<T, a>` | `rustpp_rt::with_arena` + `rustpp_rt::Arena<'id, T>` + 8-byte `Handle<'id, T>` |
| `tether mut (a, b) = arena[h1, h2]` | `arena.get_disjoint_mut([h1, h2])` via safe `slice::split_at_mut` |
| `linear` + `on cancel` | `rustpp_rt::Armed<T, F>` (`Option<T>`, consuming `fn take(mut self) -> T`, and `Drop` invoking `F` if still `Some`) |
| `async fn(l: L)` (`L: LinearCancel`) | Sync wrapper constructing `Armed::new(l, L::cancel)` before `async move { ... }` |
| `impl Trait { ... }` | Private anonymous capture struct + `impl Trait` |
| `SoA<T>` | Struct of parallel `Vec<F_i>` with transactional `try_reserve` + direct disjoint slice borrows |

---

## 20. Diagnostic Taxonomy

| Code | Category | Meaning |
|---|---|---|
| `E-PERM-001` | Permissions | Conflicting overlapping region access or insufficient authority (e.g., `write` from `&T`) |
| `E-PERM-002` | Permissions | Escaping view projection (stored in struct, returned, escaping closure, or across `.await`) |
| `E-PERM-003` | Permissions | Invalid returned-region lifetime |
| `E-TRAIT-001` | Traits | Trait implementation exceeds declared region effects |
| `E-TRAIT-002` | Traits | Invalid erased-view region binding or escaping `bind ... as dyn Trait` |
| `E-DOM-001` | Domains | Unproven cell/domain disjointness (conflicting content borrow in same domain) |
| `E-DOM-002` | Domains | Escaping domain brand/reference or holding domain borrow across `.await` |
| `E-ARENA-001` | Arenas | `Handle<T, A>` used with incompatible arena brand `B` |
| `E-ARENA-002` | Arenas | Escaping or forged arena brand |
| `E-TETHER-001` | Tethering | Structural arena mutation during an active tether (direct or inferred) |
| `E-TETHER-002` | Tethering | Tethered reference escaping its permitted lifetime or crossing `.await` |
| `E-LIN-001` | Linearity | Error propagation (`?`) abandons a live linear obligation |
| `E-LIN-002` | Linearity | Inconsistent linear obligation state at CFG merge or loop back-edge/`break` |
| `E-LIN-003` | Linearity | Unconsumed linear obligation at scope/function exit |
| `E-LIN-004` | Linearity | Illegal duplication, linear container violation, `mem::forget`, or unchecked Rust escape |
| `E-CANCEL-001` | Cancellation | Missing required cancellation protocol (`LinearCancel` or `on cancel`) |
| `E-CANCEL-002` | Cancellation | Suspending (`.await`) or forbidden operation inside `on cancel` handler |
| `E-CANCEL-003` | Cancellation | Unsettled `LinearFuture<T>` discarded or detached |
| `E-CAPTURE-001` | Captures | Invalid `on cancel` capture (non-static borrow, view, tether, or linear value) |
| `E-CAPTURE-002` | Captures | Escaping inline trait / closure captures restricted borrow or capability |
| `E-CT-001` | Comptime | Forbidden `comptime` operation (I/O, env, network, clock, FFI) |
| `E-CT-002` | Comptime | `comptime` evaluation budget exceeded (steps, depth, heap, expansion) |
| `E-CT-003` | Comptime | `comptime` privacy violation (reflecting inaccessible fields/metadata) |
| `E-LAYOUT-001` | Layout | Overlapping mutable `SoA<T>` column selection or invalid row reference |
| `E-LAYOUT-002` | Layout | Unsupported `SoA<T>` element type (custom `Drop`, linear, pinned, union) |

---

## 21. Conformance & Validation Gates

A Phase 1 prototype conforms to Phase 0 only when it passes five independent gates:
1. **Static Permission Model:** Exhaustive finite-region enumeration verifies no accepted configuration creates conflicting physical loans.
2. **Linear CFG Model:** Exhaustive CFG generator (branches, loops, `?`, transfers, `.await`) verifies every terminating path discharges or transfers each obligation exactly once.
3. **Arena Identity Model:** Reduced-width generation fuzzing verifies insert, remove, reuse, stale lookup, `Occupied(MAX) -> Retired`, and cross-arena isolation.
4. **Safe Lowering (`CORPUS.md`):** All A01–A10 lowerings compile cleanly under `rustc` with `#![forbid(unsafe_code)]`; all R01–R10 fail frontend checking with their exact primary diagnostic code.
5. **Empirical Baryon Benchmarks:** Compare idiomatic Baryon Rust vs. hand-optimized safe Rust vs. Rust++-generated safe Rust across throughput, p50/p99 latency, allocations, check counts, and compile time.

---

## Appendix A — Unified Core IR Judgment

The checked Core IR evaluates expressions under four orthogonal environments:
$$\Gamma;\ \Pi;\ \Lambda;\ \mathcal{E} \vdash e : T \dashv \Pi';\ \Lambda'$$

- $\Gamma$: Types, ownership, places, brands, and region lifetimes.
- $\Pi$: Available region/domain capabilities and active loans (regions, tethers).
- $\Lambda$: Live linear obligations ($\mathrm{ObligationId} \to \mathrm{OwningPlace} \times \mathrm{Type} \times \mathrm{CancelState}$).
- $\mathcal{E}$: Permitted effects (`read(r)`, `write(r)`, `structural(a)`, `suspend`) and context flags (`in_cancel`, `in_comptime`).

---

## Appendix B — Trusted Dependency Inventory (Phase 1)

| Crate | Role | Required Invariant | Public Surface Used |
|---|---|---|---|
| `std` / `core` / `alloc` | Base runtime | Rust memory safety, `Vec::try_reserve`, `slice::split_at_mut`, `AtomicU64` | Standard safe APIs |
| `ghost-cell` (pinned audited version) | Branded interior mutability | Generative invariant `'id` brand; `GhostToken<'id>` mediates exclusive access to `GhostCell<'id, T>` | `GhostToken::new`, `GhostCell::new`, `borrow`, `borrow_mut` |
| `rustpp_rt` (first-party, `#![forbid(unsafe_code)]`) | Arenas, armed guards, errors | Non-wrapping retirement (`Occupied(MAX) -> Retired`), checked `AtomicU64` arena IDs, `Armed<T, F>` drop-once | `Arena`, `Handle`, `Key`, `Armed`, `AllocError` |

---

## Appendix C — Explicitly Deferred Features

Deferred beyond Phase 1 (tracked for future phases):
- Overlapping region DAGs and user-asserted unchecked disjointness.
- Unrestricted `dyn Trait` projection without explicit `bind`.
- General asynchronous `Drop` / awaiting inside destructors.
- Holding `view T` or `tether` borrows across `.await`.
- Unrestricted Zig-style AST metaprogramming.
- Ubiquitous implicit generational references or global implicit arena selection.
- Arbitrary foreign Rust FFI for linear values.
- Custom native LLVM/Cranelift backend.

---

## Appendix D — Core Arithmetic Parity, Package Capabilities & Evolution Roadmap

- **Integer Arithmetic Parity:** In Blazar Core (`edition = "2026"`), `+`, `-`, `*`, `+=`, `-=`, unary `-`, `/`, `%`, `<<`, and `>>` trap on overflow, division by zero, `MIN / -1`, and out-of-range shifts identically across `--fast`, debug, `--release`, and `blazar bench` (`-C overflow-checks=on`). Use `.wrapping_{add,sub,mul}`, `.saturating_{add,sub}`, or `.checked_{add,sub,mul,div,rem}` for explicit wrapping, saturating, or fallible math. See [COMPATIBILITY.md](COMPATIBILITY.md).
- **Package Capability Ceilings (`[package].caps`):** Packages may declare a closed capability ceiling in `blazar.toml` (`caps = []` for pure packages, or a subset of `fs`, `net`, `env`, `clock`, `stdout`, `threads`). Disallowed operations fail compile-time checking with `E-CAP-001` uniformly across functions, `impl` methods, `test`, and `bench` blocks; transitive dependency escalation or omitting `caps` under a capped parent fails with `E-CAP-002`. `blazar vet --strict-caps` emits `W-CAP-001` for non-`full` packages missing an explicit `caps` field.
- **Diagnostics v2 (Wave E2):** `check` and `check-project` report up to 25 errors. Core parsing recovers at statement and item boundaries; lexical, graph and legacy failures may stop early. With `--json` both print an array (empty on success) retaining `file`, `line`, `code`, `severity`, `message` and optionally adding `col`, `end_line`, `end_col`, `help`, `suggested_fix`. Spans and edits count Unicode scalar values from 1, end exclusive. Each edit specifies line/col, end_line/end_col, replacement and description in that file. LSP ranges use zero-based UTF-16. Unambiguous local fixes include semicolons, mutable bindings and spelling; changes to capability or profile policy require manual review. See the [tested Core skill](../../skills/blazar/SKILL.md).
- **Tracked Queries, Early Cutoff & Canonical Cache (Wave E3):** `blazar::cache` provides one domain-separated, length-prefixed SHA-256 `CacheKeyBuilder` (`blazar-bin-v2`, `blazar-test-v2`, `blazar-bench-v2`, `blazar-simd-rlib-v2`) and atomic artifact publication (`atomic_publish_file`). Module-scoped emitted items use stable module-path hashes (`blzm_<hash8>_`; both `blzm_<hex>_` and legacy `blzm<digits>_` user identifiers fail with `E-MOD-001`). `blazar::query::QueryDb` tracks `file_text`, `file_exists` (including negative lookups for absence invalidation), and `manifest` inputs beneath memoized `parse_module`, `module_interface`, `module_impls`, `check_module`, `mono_plan`, and `emit_rust` queries, backing `blazar lsp` with early-cutoff incremental checking and automatic republishing across open buffers.
- **Deterministic Testing, Mutation & Profiling (Wave E4A):** Pure `std::testing` (`caps = []`) provides deterministic SplitMix64 byte-tape generators (`tape_u64`, `tape_i64`, `tape_bool`, `tape_range`, `tape_bytes`, `tape_ascii_str`, `tape_load_token`, `tape_load_seed`, `tape_token`) with failure-signature-preserving delta shrinking and `bt1_<hex>` replay tokens identical across `--fast` and `--compiled`, plus bounded BFS finite-state exploration (`model_new`, `model_pop`, `model_push`, `model_depth`, `model_visited`, `model_trace`, `model_truncated`, `model_fail`). `blazar test` supports `--seed`, `--cases`, `--replay`, `--timeout-ms`, `--json` (5-label `passed`/`failed`/`crashed`/`timeout`/`skipped` verdicts), and multi-module / `impl`-aware `--mutate` (`--max-mutants`). `blazar profile` provides multi-sample median/p95 profiling, `--against` (mode-checked JSON baselines or paired rotating `AB/BA` Blazar targets with missing-benchmark warnings), `--alloc` (logical per-op counts in `--fast`; outer `GlobalAlloc` with inner `#![forbid(unsafe_code)]` in `--compiled`), and `--self-profile` compiler phase timings.
- **Refinement Types, Executable Contracts & Runtime `@budget(...)` (Wave E4B):** `[pub] type Name = Base where pred` lowers to a `#![forbid(unsafe_code)]` private-field newtype over owned bases (`u64`, `i32`, `i64`, `bool`, `String`, `Bytes`, concrete `Vec<T>`) with `.check(v) -> Option<Name>`, compile-time folded `Name::const_new(v)` (`E-REFINE-001`), `.get()`, `.into_inner()`, `.as_str()` (`String`), `.len()`/`.is_empty()`, multi-module linking, and `QueryDb` early cutoff; impure predicates or direct struct construction fail with `E-REFINE-002`. Functions and `impl` methods accept pure `requires` / `ensures` clauses (`E-CONTRACT-002` statically, `E-CONTRACT-001` at runtime across early returns and tail exits; active in `test`, `bench`, `--fast`, and debug builds, stripped to zero overhead in `--release` unless `--enforce-contracts`) and `@budget(max_heap_allocs, max_buffer_copies, max_alloc_bytes)` (`E-BUDGET-002` statically, `E-BUDGET-001` at runtime in both `--fast` and `--compiled` via outer `GlobalAlloc` + safe copy counters with inner `#[forbid(unsafe_code)]`; active in `test`/`bench` and opt-in `--enforce-budgets`).
- **Evolution Roadmap:** Blazar ↔ Singularity dual-body `asm fn` integration (Wave E5) is specified in [BLAZAR_EVOLUTION_RFC.md](BLAZAR_EVOLUTION_RFC.md).
- **Singularity Dual-Body `asm fn` & S1–S3 Gate (Wave E5A):** `[pub] asm fn name(params) -> Ret kernel "<file>.sasm::<name>" [requires ...] [ensures ...] { safe_fallback }` binds audited pure Singularity byte kernels (`bytes.sasm::find_byte`, `bytes.sasm::count_byte`, `bytes.sasm::find_json_escape`) using contextual keywords (`asm`, `kernel`) while keeping emitted Blazar Rust `#![forbid(unsafe_code)]` and `caps = []`-compatible. Invalid syntax/specs, unaudited kernels, signature mismatches, generics, or empty fallbacks fail compile-time checking with `E-ASM-001`..`E-ASM-005`. Compiled output delegates through `::blazar_simd::singularity` (audited Rust NEON/SSE2/scalar SIMD in `tools/blazar/simd/src/kernels.rs` separated from safe `specs.rs`, multi-file SHA-256 digested in `blazar::cache`, and verified against `PROT_NONE` guard pages) gated by `BARYON_BLAZAR_ASM=0` and host target support; `blazar test --compiled` executes BOTH bodies and panics with `E-ASM-006` on any mismatch; `--fast`, `BARYON_BLAZAR_ASM=0`, and unsupported targets execute the safe Blazar fallback body with identical `requires`/`ensures`/`@budget` enforcement. `Bytes::find_json_escape(from: u64) -> Option<u64>` is exposed across `--fast` and `--compiled`, and `tools/singularity` exports `singularity contract [--json]` plus byte-kernel `singularity faults` (6 planted faults/kernel including `PROT_NONE` guard-page bypasses) gated in `scripts/blazar-ci-check.mts`.
- **Singularity `.S` Embedding & Evidence-Gated Dispatch (Wave E5B / S4):** `tools/blazar/simd/src/singularity_asm.rs` embeds Singularity-emitted `find_byte`, `count_byte`, and `find_json_escape` assembly via zero-dependency `core::arch::global_asm!` (`aarch64` NEON `m6-run2`, Unix `x86_64` runtime-gated AVX-512/AVX2), verified by `tools/blazar/simd/sync_singularity_asm.py --check`, `PROT_NONE` guard-page tests, and SHA-256 cache digesting in `tools/blazar/src/toolchain.rs`. Per paired `AB/BA` benchmarks on Apple M6 and Apple M2 Pro ([BLAZAR_E5B_VERDICT.md](BLAZAR_E5B_VERDICT.md)), `count_byte` defaults to Singularity `.S` on Unix `aarch64` while `x86_64`/Windows and `find_byte`/`find_json_escape` default to audited Rust SIMD; `BARYON_BLAZAR_ASM` accepts `auto` (default), `singularity`/`asm`, `rust-simd`/`simd`, or `0`/`false`/`off`/`no`/`disabled` (which always takes precedence over in-process overrides).
- **Deterministic Concurrency Scheduler (Tier 2):** Opt-in `--det-sched` (plus `--sched-policy pct|random|rr`, `--sched-trace`, and `--replay bs1_<hex>` / `--replay-sched bs1_<hex>`) on `blazar test --fast` and `blazar run --fast` executes `scope`/`spawn`, `Chan`, `select`, `WaitGroup`, `AtomicU64`, `std::time::{sleep_ms, monotonic_ms, now_unix_ms}`, and bounded loop quanta under a single-permit deterministic scheduler (`tools/blazar/src/sched.rs`) with zero changes to `--compiled` OS-thread lowering. Features starvation-free PCT (depth 3) scheduling, instant virtual clock advancement for sleeps and `select` timeouts, instant `E-SCHED-DEADLOCK` detection with resource IDs (`chan#`, `wg#`, `scope#`), and self-contained `bs1_<hex>` replay tokens (combining schedule seed/policy/case with any shrunk `Tape` bytes) plus additive `schedule_trace` in `blazar test --json`.
