//! Phase 3b AST and explicit monomorphization plan for generics and trait constraints.

use std::collections::{BTreeSet, HashMap};

use crate::impl_trait::{AssignOp, BinOp, SelfMode};
use crate::stdlib::Capability;

#[derive(Debug, Clone)]
pub(crate) struct CapLineSpan {
    pub(crate) start_line: usize,
    pub(crate) end_line: usize,
    pub(crate) pkg_name: String,
    pub(crate) mod_id: String,
    pub(crate) file: String,
    pub(crate) allowed_caps: Option<BTreeSet<Capability>>,
    /// Mangled function names declared in or imported by this module (`None` for single-file units).
    pub(crate) visible_fns: Option<BTreeSet<String>>,
    /// Packages reachable from `pkg_name` (`{pkg_name} ∪ transitive_deps`, `None` for single-file units).
    pub(crate) visible_pkgs: Option<BTreeSet<String>>,
}

#[derive(Debug, Default)]
pub(crate) struct GenericsProgram {
    pub(crate) traits: Vec<GTraitDef>,
    pub(crate) refinements: Vec<GRefinementDef>,
    pub(crate) structs: Vec<GStructDef>,
    pub(crate) enums: Vec<GEnumDef>,
    pub(crate) impls: Vec<GImplDef>,
    pub(crate) functions: Vec<GFnDef>,
    pub(crate) tests: Vec<GTestDef>,
    pub(crate) benches: Vec<GBenchDef>,
    /// Populated by `generics_check`: concrete monomorphized items ready for zero-generic Rust emission.
    pub(crate) struct_field_vis: HashMap<String, (String, HashMap<String, bool>)>,
    pub(crate) fn_owner_mod: HashMap<String, String>,
    /// Per-module line spans in a linked unit carrying package provenance & capability ceilings.
    pub(crate) cap_spans: Vec<CapLineSpan>,
    /// Original source text for column-span resolution and machine-applicable fixes.
    pub(crate) source_text: String,
    /// Line threshold used by `query::QueryDb::check_module`: non-generic functions/impls before
    /// this line are imported interface stubs whose empty `{}` bodies skip body-checking/mono.
    pub(crate) stub_only_before_line: usize,
    pub(crate) mono: MonoPlan,
}

impl GenericsProgram {
    pub(crate) fn is_empty(&self) -> bool {
        self.traits.is_empty()
            && self.refinements.is_empty()
            && self.structs.is_empty()
            && self.enums.is_empty()
            && self.impls.is_empty()
            && self.functions.is_empty()
            && self.tests.is_empty()
            && self.benches.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TypeParam {
    pub(crate) name: String,
    pub(crate) bounds: Vec<String>,
    pub(crate) line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WherePred {
    pub(crate) ty_param: String,
    pub(crate) bounds: Vec<String>,
    pub(crate) line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum GType {
    Unit,
    U64,
    I32,
    I64,
    Bool,
    Str,
    String,
    Tuple(Vec<GType>),
    /// Either a type parameter `T` or a concrete/generic struct or enum `Pair<A, B>`.
    Named {
        name: String,
        args: Vec<GType>,
    },
    /// `Self` inside a trait or impl block.
    SelfTy,
    Vec(Box<GType>),
    Map(Box<GType>, Box<GType>),
    Option(Box<GType>),
    Result(Box<GType>, Box<GType>),
    Bytes,
    Chan(Box<GType>),
    WaitGroup,
    AtomicU64,
}

impl GType {
    pub(crate) fn is_int(&self) -> bool {
        matches!(self, GType::U64 | GType::I32 | GType::I64)
    }

    pub(crate) fn is_signed_int(&self) -> bool {
        matches!(self, GType::I32 | GType::I64)
    }

    /// Collision-proof, arity-tagged mangling for concrete types.
    /// User identifiers containing `__` are rejected during validation so mangled
    /// names are injective and never collide with user-defined items.
    pub(crate) fn mangle(&self) -> String {
        match self {
            GType::Unit => "unit".into(),
            GType::U64 => "u64".into(),
            GType::I32 => "i32".into(),
            GType::I64 => "i64".into(),
            GType::Bool => "bool".into(),
            GType::Str => "str".into(),
            GType::String => "String".into(),
            GType::SelfTy => "Self".into(),
            GType::Bytes => "Bytes".into(),
            GType::WaitGroup => "WaitGroup".into(),
            GType::AtomicU64 => "AtomicU64".into(),
            GType::Chan(t) => format!("Chan__1__{}__end", t.mangle()),
            GType::Vec(t) => format!("Vec__1__{}__end", t.mangle()),
            GType::Map(k, v) => format!("Map__2__{}__{}__end", k.mangle(), v.mangle()),
            GType::Option(t) => format!("Option__1__{}__end", t.mangle()),
            GType::Result(ok, err) => format!("Result__2__{}__{}__end", ok.mangle(), err.mangle()),
            GType::Tuple(elems) => {
                let inner: Vec<_> = elems.iter().map(GType::mangle).collect();
                format!("tup{}__{}__end", elems.len(), inner.join("__"))
            }
            GType::Named { name, args } => {
                if args.is_empty() {
                    name.clone()
                } else {
                    let inner: Vec<_> = args.iter().map(GType::mangle).collect();
                    format!("{name}__{}__{}__end", args.len(), inner.join("__"))
                }
            }
        }
    }

    pub(crate) fn substitute(
        &self,
        map: &HashMap<String, GType>,
        self_ty: Option<&GType>,
    ) -> GType {
        match self {
            GType::Unit
            | GType::U64
            | GType::I32
            | GType::I64
            | GType::Bool
            | GType::Str
            | GType::String
            | GType::Bytes
            | GType::WaitGroup
            | GType::AtomicU64 => self.clone(),
            GType::Chan(t) => GType::Chan(Box::new(t.substitute(map, self_ty))),
            GType::Vec(t) => GType::Vec(Box::new(t.substitute(map, self_ty))),
            GType::Map(k, v) => GType::Map(
                Box::new(k.substitute(map, self_ty)),
                Box::new(v.substitute(map, self_ty)),
            ),
            GType::Option(t) => GType::Option(Box::new(t.substitute(map, self_ty))),
            GType::Result(ok, err) => GType::Result(
                Box::new(ok.substitute(map, self_ty)),
                Box::new(err.substitute(map, self_ty)),
            ),
            GType::SelfTy => self_ty.cloned().unwrap_or(GType::SelfTy),
            GType::Tuple(elems) => {
                GType::Tuple(elems.iter().map(|e| e.substitute(map, self_ty)).collect())
            }
            GType::Named { name, args } => {
                if args.is_empty()
                    && let Some(rep) = map.get(name)
                {
                    return rep.clone();
                }
                GType::Named {
                    name: name.clone(),
                    args: args.iter().map(|a| a.substitute(map, self_ty)).collect(),
                }
            }
        }
    }

    pub(crate) fn contains_str(&self) -> bool {
        match self {
            GType::Str => true,
            GType::Tuple(elems) => elems.iter().any(GType::contains_str),
            GType::Named { args, .. } => args.iter().any(GType::contains_str),
            GType::Vec(t) | GType::Option(t) | GType::Chan(t) => t.contains_str(),
            GType::Map(a, b) | GType::Result(a, b) => a.contains_str() || b.contains_str(),
            _ => false,
        }
    }

    pub(crate) fn collect_type_params<'a>(
        &'a self,
        tp_set: &std::collections::HashSet<&str>,
        out: &mut std::collections::HashSet<&'a str>,
    ) {
        match self {
            GType::Named { name, args } => {
                if args.is_empty() && tp_set.contains(name.as_str()) {
                    out.insert(name.as_str());
                }
                for a in args {
                    a.collect_type_params(tp_set, out);
                }
            }
            GType::Tuple(elems) => {
                for e in elems {
                    e.collect_type_params(tp_set, out);
                }
            }
            GType::Vec(t) | GType::Option(t) | GType::Chan(t) => t.collect_type_params(tp_set, out),
            GType::Map(a, b) | GType::Result(a, b) => {
                a.collect_type_params(tp_set, out);
                b.collect_type_params(tp_set, out);
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct GTraitDef {
    pub(crate) name: String,
    pub(crate) methods: Vec<GMethodSig>,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GMethodSig {
    pub(crate) name: String,
    pub(crate) self_mode: SelfMode,
    pub(crate) params: Vec<(String, GType)>,
    pub(crate) ret: GType,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GRefinementDef {
    pub(crate) public: bool,
    pub(crate) name: String,
    pub(crate) base: GType,
    pub(crate) predicate: GExpr,
    pub(crate) pred_text: String,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct ContractClause {
    pub(crate) expr: GExpr,
    pub(crate) text: String,
    pub(crate) line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BudgetSpec {
    pub(crate) max_heap_allocs: Option<u64>,
    pub(crate) max_buffer_copies: Option<u64>,
    pub(crate) max_alloc_bytes: Option<u64>,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GStructDef {
    pub(crate) public: bool,
    pub(crate) name: String,
    pub(crate) type_params: Vec<TypeParam>,
    pub(crate) fields: Vec<(String, GType, usize)>,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GEnumDef {
    pub(crate) public: bool,
    pub(crate) name: String,
    pub(crate) type_params: Vec<TypeParam>,
    pub(crate) variants: Vec<GEnumVariant>,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GEnumVariant {
    pub(crate) name: String,
    pub(crate) kind: GVariantKind,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) enum GVariantKind {
    Unit,
    Tuple(Vec<GType>),
    Struct(Vec<(String, GType, usize)>),
}

#[derive(Debug, Clone)]
pub(crate) struct GImplDef {
    pub(crate) type_params: Vec<TypeParam>,
    pub(crate) trait_name: String,
    pub(crate) target: GType,
    pub(crate) where_preds: Vec<WherePred>,
    pub(crate) methods: Vec<GImplMethod>,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GImplMethod {
    pub(crate) name: String,
    pub(crate) self_mode: SelfMode,
    pub(crate) params: Vec<(String, GType)>,
    pub(crate) ret: GType,
    pub(crate) requires: Vec<ContractClause>,
    pub(crate) ensures: Vec<ContractClause>,
    pub(crate) budget: Option<BudgetSpec>,
    pub(crate) body: GBlock,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GParam {
    pub(crate) mutable: bool,
    pub(crate) name: String,
    pub(crate) ty: GType,
    pub(crate) line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AsmKernelSpec {
    pub(crate) spec: String,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GFnDef {
    pub(crate) public: bool,
    pub(crate) name: String,
    pub(crate) type_params: Vec<TypeParam>,
    pub(crate) params: Vec<GParam>,
    pub(crate) ret: GType,
    pub(crate) where_preds: Vec<WherePred>,
    pub(crate) requires: Vec<ContractClause>,
    pub(crate) ensures: Vec<ContractClause>,
    pub(crate) budget: Option<BudgetSpec>,
    pub(crate) asm_kernel: Option<AsmKernelSpec>,
    pub(crate) body: GBlock,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GTestDef {
    pub(crate) name: String,
    pub(crate) body: GBlock,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct GBenchDef {
    pub(crate) name: String,
    pub(crate) body: GBlock,
    #[allow(dead_code)]
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) enum GSelectArm {
    Recv {
        chan: GExpr,
        binding: Option<String>,
        body: GBlock,
        line: usize,
    },
    Timeout {
        ms: GExpr,
        body: GBlock,
        line: usize,
    },
    Default {
        body: GBlock,
        line: usize,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct GBlock {
    pub(crate) stmts: Vec<GStmt>,
    pub(crate) tail: Option<Box<GExpr>>,
}

#[derive(Debug, Clone)]
pub(crate) struct GStmt {
    pub(crate) line: usize,
    pub(crate) kind: GStmtKind,
}

#[derive(Debug, Clone)]
pub(crate) enum GStmtKind {
    Let {
        mutable: bool,
        name: String,
        ty: Option<GType>,
        init: GExpr,
    },
    Assign {
        target: String,
        field: Option<String>,
        op: AssignOp,
        value: GExpr,
    },
    Expr(GExpr),
    Return(Option<GExpr>),
    If {
        cond: GExpr,
        then_branch: GBlock,
        else_branch: Option<GBlock>,
    },
    ForRange {
        var: String,
        start: GExpr,
        end: GExpr,
        body: GBlock,
    },
    While {
        cond: GExpr,
        body: GBlock,
    },
    Break,
    Continue,
    Defer(Box<GBlock>),
    Scope(Box<GBlock>),
    Spawn {
        body: Box<GBlock>,
        captures: Vec<(String, GType)>,
    },
    Select {
        arms: Vec<GSelectArm>,
    },
    Assert {
        cond: Box<GExpr>,
    },
    AssertEq {
        left: Box<GExpr>,
        right: Box<GExpr>,
    },
    Println(Box<GExpr>),
}

#[derive(Debug, Clone)]
pub(crate) struct GExpr {
    pub(crate) line: usize,
    pub(crate) kind: GExprKind,
}

impl GExpr {
    /// A variable, `self`, or a field of one: reading it has no side effects.
    pub(crate) fn is_place(&self) -> bool {
        match &self.kind {
            GExprKind::Var(_) | GExprKind::SelfVal => true,
            GExprKind::FieldAccess { base, .. } => base.is_place(),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltinMethod {
    Plain,
    LenAsU64,
    CapAsU64,
    VecGet,
    VecReserve,
    MapGet,
    MapRemove,
    MapContainsKey,
    BytesPushByte,
    BytesExtendStr,
    BytesGetByte,
    BytesFindByte,
    BytesFindByte2,
    BytesRfindByte,
    BytesCountByte,
    BytesFindJsonEscape,
    BytesIsEmpty,
    BytesToAsciiLowercase,
    BytesContains,
    BytesStartsWith,
    BytesEndsWith,
    StrContains,
    StrStartsWith,
    StrEndsWith,
    StrToAsciiLowercase,
    StrAsBytes,
    StrTrim,
    StrIsEmpty,
    StrEqIgnoreAsciiCase,
    StrToString,
    StringPushStr,
    IntSaturatingAdd,
    IntSaturatingSub,
    IntWrappingAdd,
    IntWrappingSub,
    IntWrappingMul,
    IntCheckedAdd,
    IntCheckedSub,
    IntCheckedMul,
    IntCheckedDiv,
    IntCheckedRem,
    IntTryToI32,
    IntTryToI64,
    IntTryToU64,
    ChanSend,
    ChanTrySend,
    ChanRecv,
    ChanTryRecv,
    ChanClose,
    ChanLen,
    ChanIsClosed,
    ChanClone,
    WgAdd,
    WgDone,
    WgWait,
    WgClone,
    AtomicLoad,
    AtomicStore,
    AtomicAdd,
    AtomicSub,
    AtomicCas,
    AtomicClone,
    RefineGet,
    RefineGetClone,
    RefineIntoInner,
    RefineAsStr,
    RefineLen,
    RefineIsEmpty,
}

#[derive(Debug, Clone)]
pub(crate) enum GEnumLitPayload {
    Unit,
    Tuple(Vec<GExpr>),
    Struct(Vec<(String, GExpr)>),
}

#[derive(Debug, Clone)]
pub(crate) struct GMatchArm {
    pub(crate) pattern: GPattern,
    pub(crate) body: GExpr,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) enum GPatPayload {
    Unit,
    Tuple(Vec<GPattern>),
    Struct(Vec<(String, GPattern)>),
}

#[derive(Debug, Clone)]
pub(crate) enum GPattern {
    Wildcard,
    Bool(bool),
    Int {
        negative: bool,
        value: u64,
        ty: Option<GType>,
    },
    Some(Box<GPattern>),
    None,
    Ok(Box<GPattern>),
    Err(Box<GPattern>),
    Binding(String),
    Enum {
        enum_name: String,
        variant: String,
        payload: GPatPayload,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum GExprKind {
    Int(u64),
    TypedInt {
        value: i128,
        ty: GType,
    },
    Bool(bool),
    Str(String),
    Unit,
    Var(String),
    SelfVal,
    FieldAccess {
        base: Box<GExpr>,
        field: String,
    },
    BinOp {
        op: BinOp,
        left: Box<GExpr>,
        right: Box<GExpr>,
    },
    UnaryNot(Box<GExpr>),
    UnaryNeg(Box<GExpr>),
    Cast {
        expr: Box<GExpr>,
        target: GType,
    },
    StringNew,
    StringFrom(String),
    VecNew(Option<GType>),
    VecWithCapacity(Option<GType>, Box<GExpr>),
    SaturatingRangeCap {
        start: Box<GExpr>,
        end: Box<GExpr>,
        stride: u64,
    },
    MapNew(Option<(GType, GType)>),
    BytesNew,
    BytesWithCapacity(Box<GExpr>),
    ChanNew(Option<GType>, Box<GExpr>),
    WaitGroupNew,
    AtomicU64New(Box<GExpr>),
    SomeVal(Box<GExpr>),
    NoneVal(Option<GType>),
    OkVal(Box<GExpr>),
    ErrVal(Box<GExpr>),
    Tuple(Vec<GExpr>),
    StructLit {
        name: String,
        type_args: Vec<GType>,
        fields: Vec<(String, GExpr)>,
    },
    EnumLit {
        enum_name: String,
        type_args: Vec<GType>,
        variant: String,
        payload: GEnumLitPayload,
    },
    RefineCheck {
        ty_name: String,
        arg: Box<GExpr>,
    },
    RefineConstNew {
        ty_name: String,
        arg: Box<GExpr>,
    },
    Match {
        scrutinee: Box<GExpr>,
        arms: Vec<GMatchArm>,
    },
    Block(GBlock),
    Call {
        callee: String,
        type_args: Vec<GType>,
        args: Vec<GExpr>,
    },
    StdCall {
        module: String,
        func: String,
        args: Vec<GExpr>,
    },
    MethodCall {
        recv: Box<GExpr>,
        method: String,
        args: Vec<GExpr>,
        /// Populated during monomorphization: `(target_ty, trait_name, self_mode)` for
        /// unambiguous qualified dispatch `<Target as Trait>::method(...)`.
        resolved_trait: Option<(GType, String, SelfMode)>,
        /// Populated during monomorphization for built-in collection/String methods.
        builtin: Option<BuiltinMethod>,
    },
    If {
        cond: Box<GExpr>,
        then_branch: GBlock,
        else_branch: Option<GBlock>,
    },
}

// ---------------------------------------------------------------- Monomorphization Plan

#[derive(Debug, Default, Clone)]
pub(crate) struct MonoPlan {
    pub(crate) refinements: Vec<MonoRefinement>,
    pub(crate) enums: Vec<MonoEnum>,
    pub(crate) structs: Vec<MonoStruct>,
    pub(crate) impls: Vec<MonoImpl>,
    pub(crate) functions: Vec<MonoFn>,
    pub(crate) tests: Vec<MonoTest>,
    pub(crate) benches: Vec<MonoBench>,
}

#[derive(Debug, Clone)]
pub(crate) struct MonoRefinement {
    pub(crate) public: bool,
    pub(crate) mangled_name: String,
    pub(crate) base: GType,
    pub(crate) predicate: GExpr,
    pub(crate) pred_text: String,
}

#[derive(Debug, Clone)]
pub(crate) struct MonoTest {
    pub(crate) name: String,
    pub(crate) body: GBlock,
}

#[derive(Debug, Clone)]
pub(crate) struct MonoBench {
    pub(crate) name: String,
    pub(crate) body: GBlock,
}

#[derive(Debug, Clone)]
pub(crate) struct MonoEnum {
    pub(crate) public: bool,
    pub(crate) mangled_name: String,
    pub(crate) variants: Vec<MonoVariant>,
}

#[derive(Debug, Clone)]
pub(crate) struct MonoVariant {
    pub(crate) name: String,
    pub(crate) kind: MonoVariantKind,
}

#[derive(Debug, Clone)]
pub(crate) enum MonoVariantKind {
    Unit,
    Tuple(Vec<GType>),
    Struct(Vec<(String, GType)>),
}

#[derive(Debug, Clone)]
pub(crate) struct MonoStruct {
    pub(crate) public: bool,
    pub(crate) mangled_name: String,
    pub(crate) fields: Vec<(String, GType)>,
}

#[derive(Debug, Clone)]
pub(crate) struct MonoImpl {
    pub(crate) trait_name: String,
    pub(crate) target: GType,
    pub(crate) methods: Vec<MonoImplMethod>,
}

#[derive(Debug, Clone)]
pub(crate) struct MonoImplMethod {
    pub(crate) name: String,
    pub(crate) self_mode: SelfMode,
    pub(crate) params: Vec<(String, GType)>,
    pub(crate) ret: GType,
    pub(crate) requires: Vec<ContractClause>,
    pub(crate) ensures: Vec<ContractClause>,
    pub(crate) budget: Option<BudgetSpec>,
    pub(crate) body: GBlock,
}

#[derive(Debug, Clone)]
pub(crate) struct MonoFn {
    pub(crate) public: bool,
    pub(crate) mangled_name: String,
    pub(crate) params: Vec<GParam>,
    pub(crate) ret: GType,
    pub(crate) requires: Vec<ContractClause>,
    pub(crate) ensures: Vec<ContractClause>,
    pub(crate) budget: Option<BudgetSpec>,
    pub(crate) asm_kernel: Option<AsmKernelSpec>,
    pub(crate) body: GBlock,
}
