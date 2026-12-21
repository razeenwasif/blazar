//! Phase 3d AST for generalized resource-safe async control flow:
//! user-defined linear resources, `LinearCancel`, `async fn`, `on cancel` handlers,
//! `LinearFuture` handles, and structured `join` / `race` combinators.

use std::collections::HashSet;

use crate::impl_trait::{AssignOp, BinOp};

#[derive(Debug, Default)]
pub(crate) struct AsyncGenProgram {
    pub(crate) externs: Vec<AgExternFn>,
    pub(crate) linear_structs: Vec<AgLinearStruct>,
    pub(crate) cancel_impls: Vec<AgCancelImpl>,
    pub(crate) functions: Vec<AgFn>,
    /// Populated by `async_gen_check`: `(fn_name, var_name)` of variables wrapped in `__BlzArmed`.
    pub(crate) armed_vars: HashSet<(String, String)>,
}

impl AsyncGenProgram {
    pub(crate) fn is_empty(&self) -> bool {
        self.externs.is_empty()
            && self.linear_structs.is_empty()
            && self.cancel_impls.is_empty()
            && self.functions.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgType {
    Unit,
    U64,
    I64,
    Bool,
    Str,
    String,
    Tuple(Vec<AgType>),
    Linear(String),
    LinearFuture(Box<AgType>),
}

impl AgType {
    pub(crate) fn is_linear(&self) -> bool {
        match self {
            AgType::Linear(_) | AgType::LinearFuture(_) => true,
            AgType::Tuple(elems) => elems.iter().any(AgType::is_linear),
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AgExternFn {
    pub(crate) is_async: bool,
    pub(crate) name: String,
    pub(crate) params: Vec<(String, AgType)>,
    pub(crate) ret: AgType,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct AgLinearStruct {
    pub(crate) name: String,
    pub(crate) fields: Vec<(String, AgType, usize)>,
    pub(crate) ctors: Vec<AgCtor>,
    pub(crate) methods: Vec<AgConsumeMethod>,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct AgCtor {
    pub(crate) name: String,
    pub(crate) params: Vec<(String, AgType)>,
    pub(crate) field_inits: Vec<(String, AgExpr)>,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct AgConsumeMethod {
    pub(crate) name: String,
    pub(crate) params: Vec<(String, AgType)>,
    pub(crate) ret: AgType,
    pub(crate) body: AgBlock,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct AgCancelImpl {
    pub(crate) target: String,
    pub(crate) body: AgBlock,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct AgParam {
    pub(crate) mutable: bool,
    pub(crate) name: String,
    pub(crate) ty: AgType,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct AgFn {
    pub(crate) public: bool,
    pub(crate) is_async: bool,
    pub(crate) name: String,
    pub(crate) params: Vec<AgParam>,
    pub(crate) ret: AgType,
    pub(crate) body: AgBlock,
    pub(crate) line: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct AgBlock {
    pub(crate) stmts: Vec<AgStmt>,
    pub(crate) tail: Option<Box<AgExpr>>,
}

#[derive(Debug, Clone)]
pub(crate) struct AgStmt {
    pub(crate) line: usize,
    pub(crate) kind: AgStmtKind,
}

#[derive(Debug, Clone)]
pub(crate) enum AgStmtKind {
    Let {
        mutable: bool,
        name: String,
        ty: Option<AgType>,
        init: AgExpr,
        on_cancel: Option<AgBlock>,
    },
    Assign {
        target: String,
        op: AssignOp,
        value: AgExpr,
    },
    Expr(AgExpr),
    Return(Option<AgExpr>),
    If {
        cond: AgExpr,
        then_branch: AgBlock,
        else_branch: Option<AgBlock>,
    },
    ForRange {
        var: String,
        start: AgExpr,
        end: AgExpr,
        body: AgBlock,
    },
    Cancel(String),
}

#[derive(Debug, Clone)]
pub(crate) struct AgExpr {
    pub(crate) line: usize,
    pub(crate) kind: AgExprKind,
}

#[derive(Debug, Clone)]
pub(crate) enum AgExprKind {
    Int(u64),
    Bool(bool),
    Str(String),
    Unit,
    Var(String),
    SelfField(String),
    BinOp {
        op: BinOp,
        left: Box<AgExpr>,
        right: Box<AgExpr>,
    },
    UnaryNot(Box<AgExpr>),
    Tuple(Vec<AgExpr>),
    CtorCall {
        ty: String,
        ctor: String,
        args: Vec<AgExpr>,
    },
    Call {
        callee: String,
        args: Vec<AgExpr>,
    },
    MethodCall {
        recv: String,
        method: String,
        args: Vec<AgExpr>,
    },
    Await(Box<AgExpr>),
    Join(String, String),
    Race(String, String),
}
