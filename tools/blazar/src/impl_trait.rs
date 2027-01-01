//! Phase 3a AST and checked-capture metadata for `impl Trait` via closures
//! and general stack-allocated inline `impl Trait { ... }` expressions.

use std::collections::HashMap;

#[derive(Debug, Default)]
pub(crate) struct ImplTraitProgram {
    pub(crate) traits: Vec<ItTraitDef>,
    pub(crate) functions: Vec<ItFn>,
    /// Populated by `impl_trait_check`: site_id -> resolved captures in declaration order.
    pub(crate) resolved_captures: HashMap<usize, Vec<ResolvedCapture>>,
    /// Populated by `impl_trait_check`: fn_name -> parameter names that require `mut` in Rust.
    pub(crate) mut_params: HashMap<String, Vec<String>>,
    /// Populated by `impl_trait_check`: site_id -> resolved closure parameter types & return type.
    pub(crate) resolved_closures: HashMap<usize, ResolvedClosureSig>,
    /// Populated by `impl_trait_check`: (line, recv_name) of `String::len()` calls needing `as u64`.
    pub(crate) string_len_calls: std::collections::HashSet<(usize, String)>,
}

impl ImplTraitProgram {
    pub(crate) fn is_empty(&self) -> bool {
        self.traits.is_empty() && self.functions.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedCapture {
    pub(crate) name: String,
    pub(crate) ty: ItType,
    pub(crate) mode: CaptureMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureMode {
    SharedRef,
    MutRef,
    Move,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedClosureSig {
    pub(crate) params: Vec<(String, ItType)>,
    pub(crate) ret: ItType,
    pub(crate) kind: FnKind,
    pub(crate) is_move: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItTraitDef {
    pub(crate) name: String,
    pub(crate) is_linear: bool,
    pub(crate) methods: Vec<ItMethodSig>,
    pub(crate) line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelfMode {
    Ref,
    MutRef,
    Consume,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItMethodSig {
    pub(crate) name: String,
    pub(crate) self_mode: SelfMode,
    pub(crate) params: Vec<(String, ItType)>,
    pub(crate) ret: ItType,
    pub(crate) line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FnKind {
    Fn,
    FnMut,
    FnOnce,
}

impl FnKind {
    /// Returns true if a closure with capability `self` satisfies a required bound `required`.
    /// Hierarchy: Fn <: FnMut <: FnOnce.
    pub(crate) fn satisfies(self, required: FnKind) -> bool {
        self <= required
    }

    pub(crate) fn rust_name(self) -> &'static str {
        match self {
            FnKind::Fn => "Fn",
            FnKind::FnMut => "FnMut",
            FnKind::FnOnce => "FnOnce",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ItBound {
    Fn {
        kind: FnKind,
        params: Vec<ItType>,
        ret: Box<ItType>,
    },
    Named(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ItType {
    Unit,
    U64,
    I64,
    Bool,
    Str,
    String,
    Tuple(Vec<ItType>),
    Linear(String),
    ImplTrait(ItBound),
}

impl ItType {
    pub(crate) fn is_copy(&self) -> bool {
        match self {
            ItType::Unit | ItType::U64 | ItType::I64 | ItType::Bool | ItType::Str => true,
            ItType::Tuple(elems) => elems.iter().all(ItType::is_copy),
            ItType::String | ItType::Linear(_) | ItType::ImplTrait(_) => false,
        }
    }

    pub(crate) fn is_linear(&self) -> bool {
        matches!(self, ItType::Linear(_))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ItParam {
    pub(crate) mutable: bool,
    pub(crate) name: String,
    pub(crate) ty: ItType,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct ItFn {
    pub(crate) public: bool,
    pub(crate) name: String,
    pub(crate) params: Vec<ItParam>,
    pub(crate) ret: ItType,
    pub(crate) body: ItBlock,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct ItBlock {
    pub(crate) stmts: Vec<ItStmt>,
    pub(crate) tail: Option<Box<ItExpr>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssignOp {
    Set,
    AddAssign,
    SubAssign,
}

#[derive(Debug, Clone)]
pub(crate) struct ItStmt {
    pub(crate) line: usize,
    pub(crate) kind: ItStmtKind,
}

#[derive(Debug, Clone)]
pub(crate) enum ItStmtKind {
    Let {
        mutable: bool,
        name: String,
        ty: Option<ItType>,
        init: ItExpr,
    },
    Assign {
        target: String,
        op: AssignOp,
        value: ItExpr,
    },
    Expr(ItExpr),
    Return(Option<ItExpr>),
    If {
        cond: ItExpr,
        then_branch: ItBlock,
        else_branch: Option<ItBlock>,
    },
    ForRange {
        var: String,
        start: ItExpr,
        end: ItExpr,
        body: ItBlock,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinOp {
    Add,
    Sub,
    Mul,
    /// Truncating integer division; a zero divisor or `MIN / -1` panics.
    Div,
    /// Integer remainder with the sign of the dividend; panics like `Div`.
    Rem,
    BitXor,
    /// Shifts keep Rust's rule: arithmetic `>>` on signed types, and the amount must be below the
    /// width or the operation overflows like `+`.
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Debug, Clone)]
pub(crate) struct ItExpr {
    pub(crate) line: usize,
    pub(crate) kind: ItExprKind,
}

#[derive(Debug, Clone)]
pub(crate) struct InlineMethod {
    pub(crate) name: String,
    pub(crate) self_mode: SelfMode,
    pub(crate) params: Vec<(String, ItType)>,
    pub(crate) ret: ItType,
    pub(crate) body: ItBlock,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) enum ItExprKind {
    Int(u64),
    Bool(bool),
    Str(String),
    Unit,
    Var(String),
    BinOp {
        op: BinOp,
        left: Box<ItExpr>,
        right: Box<ItExpr>,
    },
    UnaryNot(Box<ItExpr>),
    StringNew,
    StringFrom(String),
    Tuple(Vec<ItExpr>),
    LinearNew {
        ty: String,
        ctor: String,
        arg: Box<ItExpr>,
    },
    Call {
        callee: String,
        args: Vec<ItExpr>,
    },
    MethodCall {
        recv: String,
        method: String,
        args: Vec<ItExpr>,
    },
    If {
        cond: Box<ItExpr>,
        then_branch: ItBlock,
        else_branch: Option<ItBlock>,
    },
    Closure {
        site_id: usize,
        is_move: bool,
        params: Vec<(String, Option<ItType>)>,
        ret: Option<ItType>,
        body: ItBlock,
    },
    InlineImpl {
        site_id: usize,
        is_move: bool,
        trait_name: String,
        methods: Vec<InlineMethod>,
    },
}
