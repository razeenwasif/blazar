#![forbid(unsafe_code)]

mod arena_check;
mod arena_emit;
mod async_check;
mod async_emit;
mod async_gen;
mod async_gen_check;
mod async_gen_emit;
mod check;
pub mod compat;
mod comptime;
mod ct_budget;
pub mod doc;
mod domain_check;
mod domain_emit;
mod emit;
pub mod fix;
pub mod fmt;
mod generics;
mod generics_check;
mod generics_emit;
mod generics_opt;
pub mod interp;
pub(crate) mod stdlib;
pub(crate) mod stdlib_emit;
pub mod toolchain;
pub mod upgrade;
pub mod vet;
pub use generics_opt::OptStats;
mod impl_trait;
mod impl_trait_check;
mod impl_trait_emit;
pub mod json;
mod linear_check;
mod linear_emit;
mod lines;
use lines::LinePipeline;
pub mod lsp;
pub mod modules;
pub use modules::{
    ModuleDiagnostic, ResolvedProject, compile_modules, compile_modules_unoptimized,
    compile_project, compile_project_unoptimized, generate_lockfile, resolve_manifest,
};
mod parser;
mod soa_check;
mod soa_emit;
pub mod symbols;

#[derive(Debug)]
struct FlatRecord {
    name: String,
    fields: Vec<(String, String)>,
    line: usize,
}
#[derive(Debug)]
struct SoaFn {
    public: bool,
    name: String,
    row: String,
    line: usize,
    body: SoaBody,
}
#[derive(Debug)]
enum SoaBody {
    Empty {
        mutable: bool,
    },
    Compact {
        values: Vec<(String, String)>,
        first: String,
        second: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}: {}", self.line, self.code, self.message)
    }
}

impl Diagnostic {
    fn new(code: &'static str, line: usize, message: impl Into<String>) -> Self {
        Self {
            code,
            line,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum SnapshotLayout {
    Whole,
    Fields,
    Adaptive,
    Owned,
}

#[derive(Debug)]
struct Program {
    lines: Vec<LinePipeline>,
    dispatch: Dispatch,
    rows: Vec<FlatRecord>,
    snapshots: Vec<(FlatRecord, SnapshotLayout)>,
    soa_functions: Vec<SoaFn>,
    structs: Vec<Record>,
    functions: Vec<Function>,
    domains: Vec<DomainFn>,
    arenas: Vec<ArenaFn>,
    linear_types: Vec<LinearType>,
    linear_fns: Vec<LinearFn>,
    asynchronous: AsyncProgram,
    ct: CtProgram,
    impl_traits: impl_trait::ImplTraitProgram,
    generics: generics::GenericsProgram,
    async_gen: async_gen::AsyncGenProgram,
}
// A cell parameter carries a domain name; None is an owned String.
// An effect's flag distinguishes write from read.
#[derive(Debug)]
struct DomainFn {
    name: String,
    public: bool,
    line: usize,
    params: Vec<(String, Option<String>)>,
    effect: Option<(String, bool)>,
    body: Vec<DStmt>,
}
#[derive(Debug)]
struct DStmt {
    line: usize,
    kind: DKind,
}
#[derive(Debug)]
enum DKind {
    Scope(String, Vec<DStmt>),
    New(String, String),
    Alias(String, String),
    Borrow(String, String),
    Len(String),
    Set(String, DArg),
    Call(String, Vec<DArg>),
    Assert(String, String),
    Return(String),
    Await,
}
#[derive(Debug)]
enum DArg {
    Var(String),
    Literal(String),
}

#[derive(Debug)]
struct Record {
    name: String,
    regions: Vec<Region>,
    line: usize,
}
#[derive(Debug)]
struct Region {
    name: String,
    fields: Vec<(String, String)>,
    line: usize,
}
#[derive(Debug)]
struct Function {
    name: String,
    public: bool,
    params: Vec<Param>,
    effects: Vec<Effect>,
    result: Option<ReturnRef>,
    tail: Option<Vec<String>>,
    body: Vec<Stmt>,
    line: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    View,
    Shared,
    Exclusive,
    Value,
}
#[derive(Debug)]
struct Param {
    name: String,
    mode: Mode,
    ty: String,
    line: usize,
}
#[derive(Debug)]
struct Effect {
    root: String,
    region: String,
    write: bool,
    line: usize,
}
#[derive(Debug)]
struct ReturnRef {
    root: String,
    region: String,
    ty: String,
    line: usize,
}
#[derive(Debug)]
enum Stmt {
    SetBool {
        path: Vec<String>,
        value: bool,
        line: usize,
    },
    Borrow {
        local: String,
        path: Vec<String>,
        line: usize,
    },
    SetSome {
        path: Vec<String>,
        value: String,
        line: usize,
    },
    Increment {
        path: Vec<String>,
        amount: u64,
        wrapping: bool,
        line: usize,
    },
    Call {
        name: String,
        args: Vec<String>,
        line: usize,
    },
}

pub fn compile(source: &str) -> Result<String, Diagnostic> {
    compile_with_token(source, TokenBinding::Fixture)
}

pub fn compile_unoptimized(source: &str) -> Result<String, Diagnostic> {
    compile_with_token_and_opt(source, TokenBinding::Fixture, false).map(|(rs, _)| rs)
}

pub fn compile_with_opt_report(source: &str) -> Result<(String, OptStats), Diagnostic> {
    compile_with_token_and_opt(source, TokenBinding::Fixture, true)
}

/// Select the Rust host type for the opaque, move-only token.
#[derive(Clone, Copy)]
pub enum TokenBinding {
    Fixture,
    Tokio,
}

pub fn compile_with_token(source: &str, token: TokenBinding) -> Result<String, Diagnostic> {
    compile_with_token_and_opt(source, token, true).map(|(rs, _)| rs)
}

pub fn compile_with_token_and_opt(
    source: &str,
    token: TokenBinding,
    optimize: bool,
) -> Result<(String, OptStats), Diagnostic> {
    let program = parser::parse(source)?;
    let mut checked = check::verify(program)?;
    let stats = if optimize {
        checked.optimize_mono()
    } else {
        OptStats::default()
    };
    Ok((emit::rust(&checked, token), stats))
}

pub(crate) fn check_program_source(source: &str) -> Result<Program, Diagnostic> {
    let program = parser::parse(source)?;
    let mut checked = check::verify(program)?;
    let _ = checked.optimize_mono();
    Ok(checked.into_program())
}

pub(crate) fn check_linked_unit(
    source: &str,
    struct_field_vis: std::collections::HashMap<
        String,
        (String, std::collections::HashMap<String, bool>),
    >,
    fn_owner_mod: std::collections::HashMap<String, String>,
    optimize: bool,
) -> Result<Program, Diagnostic> {
    let mut program = parser::parse_linked_unit(source)?;
    program.generics.struct_field_vis = struct_field_vis;
    program.generics.fn_owner_mod = fn_owner_mod;
    let mut checked = check::verify(program)?;
    if optimize {
        let _ = checked.optimize_mono();
    }
    Ok(checked.into_program())
}

pub(crate) fn check_program_path(path: &std::path::Path) -> Result<Program, String> {
    if path.file_name().and_then(|n| n.to_str()) == Some("blazar.toml") {
        modules::check_project_program(path)
            .map_err(|e| format!("{}:{}: {}: {}", e.file, e.line, e.code, e.message))
    } else {
        let src = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let has_mod_or_use = src.lines().any(|l| {
            let t = l.trim_start();
            t.starts_with("mod ")
                || t.starts_with("pub mod ")
                || t.starts_with("pub use ")
                || (t.starts_with("use ") && !t.starts_with("use std::"))
        });
        if has_mod_or_use {
            modules::check_project_program(path)
                .map_err(|e| format!("{}:{}: {}: {}", e.file, e.line, e.code, e.message))
        } else {
            check_program_source(&src)
                .map_err(|d| format!("{}:{}: {}: {}", path.display(), d.line, d.code, d.message))
        }
    }
}

pub(crate) fn emit_checked_program(program: &Program) -> String {
    emit::rust_program(program, TokenBinding::Fixture, false)
}

pub(crate) fn emit_checked_program_with_tests(program: &Program) -> String {
    emit::rust_program(program, TokenBinding::Fixture, true)
}

pub(crate) fn emit_checked_program_with_benches(program: &Program) -> String {
    emit::rust_program_with_benches(program, TokenBinding::Fixture)
}

pub fn compile_guided(source: &str, token: TokenBinding, choice: &str) -> Result<String, String> {
    let mut program =
        parser::parse(source).map_err(|e| format!("{}:{}: {}", e.line, e.code, e.message))?;
    let [(_, layout @ SnapshotLayout::Whole)] = program.snapshots.as_mut_slice() else {
        return Err("guided emission requires exactly one plain snapshot".into());
    };
    *layout = match choice {
        "owned" => SnapshotLayout::Owned,
        "whole" => SnapshotLayout::Whole,
        "fields" => SnapshotLayout::Fields,
        "adaptive" => SnapshotLayout::Adaptive,
        _ => return Err("expected owned, whole, fields or adaptive".into()),
    };
    let checked =
        check::verify(program).map_err(|e| format!("{}:{}: {}", e.line, e.code, e.message))?;
    Ok(emit::rust(&checked, token))
}

fn needs_cells(functions: &[DomainFn]) -> bool {
    functions
        .iter()
        .any(|f| !f.params.is_empty() || !f.body.is_empty())
}

const ARENA_NAMES: &[&str] = &[
    "Node",
    "Session",
    "TetherError",
    "Arena",
    "Key",
    "AllocError",
    "Result",
    "rustpp_rt",
];
#[derive(Debug)]
struct ArenaFn {
    name: String,
    public: bool,
    line: usize,
    params: Vec<(String, APType)>,
    ret: ARet,
    body: Vec<AStmt>,
}
#[derive(Debug, PartialEq, Eq)]
enum APType {
    Arena(String),
    Key(String),
    Deltas,
}
#[derive(Debug, PartialEq, Eq)]
enum ARet {
    Unit,
    Lifecycle,
    Step,
}
#[derive(Debug)]
struct AStmt {
    line: usize,
    kind: AKind,
}
#[derive(Debug)]
enum AKind {
    Scope(String, Vec<AStmt>),
    Insert {
        local: String,
        brand: String,
        arena: String,
        label: String,
        fallible: bool,
    },
    Key(String, String, String),
    Op(String, String, String),
    Stale(String, String, String),
    Tether {
        mutable: bool,
        locals: Vec<String>,
        arena: String,
        keys: Vec<String>,
        invalid_pair: bool,
        body: Vec<AStmt>,
    },
    Loop {
        delta: String,
        slice: String,
        updates: Vec<(String, bool)>,
    },
    Touch(String),
    Call(String, Vec<String>),
    OkUnit,
    Escape,
}

const LINEAR_NAMES: &[&str] = &["StreamError", "fetch_response", "Result", "FnMut", "str"];
#[derive(Debug)]
struct LinearType {
    opaque: bool,
    name: String,
    field: String,
    methods: Vec<(String, LArg)>,
    line: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LArg {
    None,
    Text,
    Error,
}
#[derive(Debug)]
struct LinearFn {
    name: String,
    public: bool,
    line: usize,
    params: Vec<(String, String)>,
    ret: LRet,
    body: Vec<LStmt>,
}
#[derive(Debug, PartialEq, Eq)]
enum LRet {
    Unit,
    Result,
    Owner(String),
}
#[derive(Debug)]
struct LStmt {
    line: usize,
    kind: LKind,
}
#[derive(Debug)]
enum LKind {
    Bind(String, LExpr),
    Fetch(String, Option<(String, Vec<LStmt>)>),
    Consume(String, String, LValue),
    Call(String, Vec<String>),
    If(String, Vec<LStmt>, Vec<LStmt>),
    Loop(Vec<LStmt>),
    Break,
    Continue,
    Return(LExit),
    Forbidden,
}
#[derive(Debug)]
enum LExit {
    Unit,
    Ok(String),
    Err(String),
    Owner(String),
}
#[derive(Debug)]
enum LExpr {
    Begin(String, String),
    Move(String),
    Phi(String, Box<LExpr>, Box<LExpr>),
    Call(String, Vec<String>),
}
#[derive(Debug)]
enum LValue {
    None,
    Ref(String),
    Literal(String),
}

#[derive(Debug, Default)]
struct AsyncProgram {
    protocol: bool,
    implementations: Vec<(String, String, usize)>,
    functions: Vec<AsyncFn>,
}
#[derive(Debug)]
struct AsyncFn {
    name: String,
    public: bool,
    line: usize,
    params: Vec<(String, String)>,
    result: bool,
    body: Vec<AsyncStmt>,
}
#[derive(Debug)]
struct AsyncStmt {
    line: usize,
    kind: AsyncKind,
}
#[derive(Debug)]
enum AsyncKind {
    If(String, Vec<AsyncStmt>, Vec<AsyncStmt>),
    Loop(Vec<AsyncStmt>),
    Break,
    Continue,
    Return,
    Acquire {
        local: String,
        ty: String,
        id: String,
        handler: Option<Vec<AsyncStmt>>,
    },
    Read {
        local: String,
        request: String,
        handler: Option<(String, Vec<AsyncStmt>)>,
    },
    Yield,
    Consume(String, String, LValue),
    Log(String),
    Ok(String),
    Err(String),
    Start(String, String, Vec<String>),
    Await(String),
    Cancel(String),
    Discard(String),
}
impl AsyncProgram {
    fn present(&self) -> bool {
        self.protocol || !self.implementations.is_empty() || !self.functions.is_empty()
    }
}
const ASYNC_NAMES: &[&str] = &[
    "LinearCancel",
    "StreamTurnRequest",
    "abort_turn_nonblocking",
    "yield_once",
    "read_sse",
    "log_cancel",
    "blazar_host",
    "rustpp_rt",
];

#[derive(Debug, Default)]
struct CtProgram {
    functions: Vec<CtFn>,
    blocks: Vec<Vec<CtStmt>>,
    traits: Vec<(String, usize)>,
    sinks: Vec<Sink>,
}
#[derive(Debug)]
struct CtFn {
    name: String,
    param: Option<String>,
    body: Vec<CtStmt>,
    line: usize,
}
#[derive(Debug)]
struct CtStmt {
    line: usize,
    kind: CtKind,
}
#[derive(Debug)]
enum CtKind {
    Call(String, Option<String>),
    For(String, bool, String, Vec<CtStmt>),
    If(bool, CtType, String, Vec<CtStmt>),
    Error(Vec<CtText>),
    Inspect(CtType),
}
#[derive(Debug)]
enum CtType {
    Named(String),
    Member(String),
    Field(String, String),
}
#[derive(Debug)]
enum CtText {
    Literal(String),
    Name(String),
    TypeName(CtType),
}
#[derive(Debug)]
struct Sink {
    name: String,
    public: bool,
    line: usize,
    trait_name: String,
    checks: Vec<Vec<CtStmt>>,
}

#[derive(Default, Debug)]
struct Dispatch {
    traits: Vec<RegionTrait>,
    impls: Vec<RegionImpl>,
    generics: Vec<GenericCall>,
    entries: Vec<DispatchEntry>,
}
#[derive(Debug)]
struct RegionTrait {
    name: String,
    regions: Vec<String>,
    method: String,
    effects: Vec<Effect>,
    line: usize,
}
#[derive(Debug)]
struct RegionImpl {
    trait_name: String,
    mappings: Vec<(String, String)>,
    // Receiver is the implementing record. Checking replaces the explicit
    // effect ceiling with the trait's full concrete projection for lowering.
    method: Function,
}
#[derive(Debug)]
struct GenericCall {
    name: String,
    trait_name: String,
    method: String,
    line: usize,
}
#[derive(Debug)]
struct DispatchEntry {
    name: String,
    public: bool,
    record: String,
    mutable: bool,
    call: DispatchCall,
    line: usize,
}
#[derive(Debug)]
enum DispatchCall {
    Erased { trait_name: String, method: String },
    Static(String),
}
