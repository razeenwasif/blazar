//! Phase 3b parser for generics, trait constraints, generic structs, `impl Trait for Type`,
//! `where` clauses, and turbofish calls.

use super::*;
use crate::generics::*;
use crate::impl_trait::{AssignOp, BinOp, SelfMode};

impl Parser {
    /// Detects whether this source file is a Phase 3b generics & trait-constraints module.
    ///
    /// Returns true when the token stream contains NO legacy Phase 1/2/3a markers
    /// (`view`, `region`, `comptime`, `async`, `domain`, `arena`, `SoA<`, `|`, `move`,
    /// `linear`, `lines`) AND contains at least one Phase 3b marker:
    /// - `struct Ident <` (generic struct)
    /// - `impl <` (generic impl block)
    /// - `impl Ident for` where `Ident != "Drop"` and `Ident != "LinearCancel"`
    /// - `fn Ident <` (generic function)
    pub(super) fn is_generics_module(&self) -> bool {
        let toks = &self.tokens;
        for (idx, t) in toks.iter().enumerate() {
            match &t.kind {
                TokenKind::KwView
                | TokenKind::KwRegion
                | TokenKind::KwComptime
                | TokenKind::KwAsync
                | TokenKind::KwDomain
                | TokenKind::KwArena
                | TokenKind::KwLinear
                | TokenKind::KwTether
                | TokenKind::KwWith
                | TokenKind::KwOn
                | TokenKind::KwErr
                | TokenKind::KwUses
                | TokenKind::KwBind
                | TokenKind::KwCancel
                | TokenKind::KwAwait
                | TokenKind::KwLoop
                | TokenKind::KwExtern
                | TokenKind::Question
                | TokenKind::LBracket
                | TokenKind::Pipe
                | TokenKind::KwMove => return false,
                TokenKind::OrOr
                    if matches!(
                        toks.get(idx.saturating_sub(1)).map(|p| &p.kind),
                        Some(
                            TokenKind::Eq
                                | TokenKind::LParen
                                | TokenKind::Comma
                                | TokenKind::KwReturn
                                | TokenKind::LBrace
                                | TokenKind::FatArrow
                                | TokenKind::Colon
                        )
                    ) =>
                {
                    return false;
                }
                TokenKind::KwImpl
                    if matches!(
                        toks.get(idx + 1).map(|n| &n.kind),
                        Some(TokenKind::Ident(name))
                            if matches!(name.as_str(), "Fn" | "FnMut" | "FnOnce")
                    ) =>
                {
                    return false;
                }
                TokenKind::Ident(n) if n == "SoA" || n == "lines" || n == "snapshot" => {
                    return false;
                }
                _ => {}
            }
        }
        for i in 0..toks.len() {
            match &toks[i].kind {
                TokenKind::KwEnum
                | TokenKind::KwType
                | TokenKind::At
                | TokenKind::KwMatch
                | TokenKind::KwWhile
                | TokenKind::KwBreak
                | TokenKind::KwContinue
                | TokenKind::AndAnd
                | TokenKind::OrOr
                | TokenKind::KwAs => return true,
                TokenKind::Ident(n) if n == "requires" || n == "ensures" => return true,
                TokenKind::Minus
                    if matches!(
                        toks.get(i.saturating_sub(1)).map(|p| &p.kind),
                        Some(
                            TokenKind::KwReturn
                                | TokenKind::Eq
                                | TokenKind::LParen
                                | TokenKind::Comma
                                | TokenKind::Colon
                                | TokenKind::FatArrow
                        )
                    ) =>
                {
                    return true;
                }
                TokenKind::KwStruct => {
                    if matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokenKind::Ident(_)))
                        && matches!(toks.get(i + 2).map(|t| &t.kind), Some(TokenKind::LAngle))
                    {
                        return true;
                    }
                }
                TokenKind::KwImpl => {
                    if matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokenKind::LAngle)) {
                        return true;
                    }
                    if let (
                        Some(Token {
                            kind: TokenKind::Ident(tr),
                            ..
                        }),
                        Some(Token {
                            kind: TokenKind::KwFor,
                            ..
                        }),
                    ) = (toks.get(i + 1), toks.get(i + 2))
                        && tr != "Drop"
                        && tr != "LinearCancel"
                    {
                        return true;
                    }
                }
                TokenKind::KwFn
                    if matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokenKind::Ident(_)))
                        && matches!(toks.get(i + 2).map(|t| &t.kind), Some(TokenKind::LAngle)) =>
                {
                    return true;
                }
                TokenKind::Ident(n)
                    if matches!(
                        n.as_str(),
                        "Vec" | "Map" | "Bytes" | "Option" | "Result" | "Chan"
                    ) && matches!(
                        toks.get(i + 1).map(|t| &t.kind),
                        Some(TokenKind::LAngle | TokenKind::ColonColon)
                    ) =>
                {
                    return true;
                }
                TokenKind::Ident(n)
                    if n == "test"
                        && matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokenKind::Str(_))) =>
                {
                    return true;
                }
                TokenKind::Ident(n)
                    if n == "bench"
                        && matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokenKind::Str(_))) =>
                {
                    return true;
                }
                TokenKind::Ident(n) if matches!(n.as_str(), "WaitGroup" | "AtomicU64") => {
                    return true;
                }
                TokenKind::Ident(n)
                    if (n == "std" || crate::stdlib::is_std_module(n))
                        && matches!(
                            toks.get(i + 1).map(|t| &t.kind),
                            Some(TokenKind::ColonColon)
                        ) =>
                {
                    return true;
                }
                TokenKind::Ident(n)
                    if matches!(n.as_str(), "scope" | "spawn" | "select" | "defer")
                        && matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokenKind::LBrace)) =>
                {
                    return true;
                }
                TokenKind::Ident(n)
                    if matches!(n.as_str(), "assert" | "assert_eq" | "println")
                        && matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokenKind::LParen)) =>
                {
                    return true;
                }
                TokenKind::KwFn
                    if matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokenKind::Ident(name)) if name == "main")
                        && matches!(toks.get(i + 2).map(|t| &t.kind), Some(TokenKind::LParen)) =>
                {
                    return true;
                }
                TokenKind::Ident(n)
                    if matches!(n.as_str(), "Some" | "Ok" | "Err")
                        && matches!(toks.get(i + 1).map(|t| &t.kind), Some(TokenKind::LParen)) =>
                {
                    return true;
                }
                TokenKind::Ident(n) if matches!(n.as_str(), "Bytes" | "None" | "i32" | "i64") => {
                    return true;
                }
                TokenKind::Dot
                    if matches!(
                        toks.get(i + 1).map(|t| &t.kind),
                        Some(TokenKind::Ident(m))
                            if matches!(
                                m.as_str(),
                                "contains"
                                    | "starts_with"
                                    | "ends_with"
                                    | "to_ascii_lowercase"
                                    | "as_bytes"
                                    | "trim"
                                    | "eq_ignore_ascii_case"
                                    | "push_str"
                                    | "saturating_add"
                                    | "saturating_sub"
                                    | "wrapping_add"
                                    | "wrapping_sub"
                                    | "wrapping_mul"
                                    | "checked_add"
                                    | "checked_sub"
                                    | "checked_mul"
                                    | "checked_div"
                                    | "checked_rem"
                                    | "try_to_i32"
                                    | "try_to_i64"
                                    | "try_to_u64"
                            )
                    ) =>
                {
                    return true;
                }
                _ => {}
            }
        }
        // Plain Core functions may have no collection, test or main marker.
        // Preserve the dedicated legacy trait and impl dialects.
        toks.iter().any(|t| t.kind == TokenKind::KwFn)
            && (toks
                .iter()
                .any(|t| matches!(t.kind, TokenKind::KwLet | TokenKind::KwReturn))
                || toks.windows(2).any(|w| {
                    matches!(w[0].kind, TokenKind::LParen | TokenKind::KwFn)
                        && w[1].kind == TokenKind::LBrace
                }))
            && !toks
                .iter()
                .any(|t| matches!(t.kind, TokenKind::KwTrait | TokenKind::KwImpl))
    }

    pub(super) fn g_std_use_decl(&mut self) -> Result<(), Diagnostic> {
        let _ = self.expect(TokenKind::KwUse, "expected `use`")?;
        let (root_ns, rline) = self.expect_ident("`std`")?;
        if root_ns != "std" {
            return Err(Diagnostic::new(
                "E-PARSE",
                rline,
                format!("single-file `use` only supports `use std::...;`, found `{root_ns}`"),
            ));
        }
        self.expect(TokenKind::ColonColon, "expected `::` after `std`")?;
        if self.peek().kind == TokenKind::LBrace {
            self.advance();
            loop {
                let (m, mline) = self.expect_ident("std module name")?;
                if !crate::stdlib::is_std_module(&m) {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        mline,
                        format!("unknown standard library module `std::{m}`"),
                    ));
                }
                if self.peek().kind == TokenKind::Comma {
                    self.advance();
                    if self.peek().kind == TokenKind::RBrace {
                        break;
                    }
                } else {
                    break;
                }
            }
            self.expect(TokenKind::RBrace, "expected `}` closing `use std::{...}`")?;
        } else {
            let (m, mline) = self.expect_ident("std module name")?;
            if !crate::stdlib::is_std_module(&m) {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    mline,
                    format!("unknown standard library module `std::{m}`"),
                ));
            }
        }
        self.expect(TokenKind::Semi, "expected `;` after `use std::...`")?;
        Ok(())
    }

    pub(super) fn g_bench_def(&mut self) -> Result<GBenchDef, Diagnostic> {
        let (_, line) = self.expect_ident("`bench`")?;
        let name = match self.peek().kind.clone() {
            TokenKind::Str(s) => {
                self.advance();
                s
            }
            _ => return Err(self.err("expected string literal benchmark name after `bench`")),
        };
        let body = self.g_block()?;
        Ok(GBenchDef { name, body, line })
    }

    pub(super) fn g_test_def(&mut self) -> Result<GTestDef, Diagnostic> {
        let (_, line) = self.expect_ident("`test`")?;
        let name = match self.peek().kind.clone() {
            TokenKind::Str(s) => {
                self.advance();
                s
            }
            _ => return Err(self.err("expected string literal test name after `test`")),
        };
        let body = self.g_block()?;
        Ok(GTestDef { name, body, line })
    }

    pub(super) fn g_trait_def(&mut self) -> Result<GTraitDef, Diagnostic> {
        let line = self.expect(TokenKind::KwTrait, "expected `trait`")?;
        let (name, _) = self.expect_ident("trait name")?;
        self.expect(TokenKind::LBrace, "expected `{` after trait name")?;
        let mut methods = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in trait body"));
            }
            methods.push(self.g_method_sig()?);
            self.expect(TokenKind::Semi, "expected `;` after trait method signature")?;
        }
        self.expect(TokenKind::RBrace, "expected `}` to close trait")?;
        Ok(GTraitDef {
            name,
            methods,
            line,
        })
    }

    fn g_method_sig(&mut self) -> Result<GMethodSig, Diagnostic> {
        let is_consume = if self.peek().kind == TokenKind::KwConsume {
            self.advance();
            true
        } else {
            false
        };
        let line = self.expect(TokenKind::KwFn, "expected `fn` in method")?;
        let (name, _) = self.expect_ident("method name")?;
        self.expect(TokenKind::LParen, "expected `(` after method name")?;
        let self_mode = self.g_self_param(is_consume)?;
        let mut params = Vec::new();
        while self.peek().kind == TokenKind::Comma {
            self.advance();
            if self.peek().kind == TokenKind::RParen {
                break;
            }
            let (pname, _) = self.expect_ident("method parameter name")?;
            self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
            let pty = self.g_type()?;
            params.push((pname, pty));
        }
        self.expect(TokenKind::RParen, "expected `)` after method parameters")?;
        let ret = if self.peek().kind == TokenKind::Arrow {
            self.advance();
            self.g_type()?
        } else {
            GType::Unit
        };
        Ok(GMethodSig {
            name,
            self_mode,
            params,
            ret,
            line,
        })
    }

    fn g_self_param(&mut self, is_consume: bool) -> Result<SelfMode, Diagnostic> {
        if self.peek().kind == TokenKind::Amp {
            self.advance();
            if self.peek().kind == TokenKind::KwMut {
                self.advance();
                self.expect(TokenKind::KwSelfValue, "expected `self` after `&mut`")?;
                if is_consume {
                    return Err(self.err("`consume fn` must take `self` by value"));
                }
                Ok(SelfMode::MutRef)
            } else {
                self.expect(TokenKind::KwSelfValue, "expected `self` after `&`")?;
                if is_consume {
                    return Err(self.err("`consume fn` must take `self` by value"));
                }
                Ok(SelfMode::Ref)
            }
        } else {
            self.expect(
                TokenKind::KwSelfValue,
                "expected `&self`, `&mut self`, or `self`",
            )?;
            Ok(SelfMode::Consume)
        }
    }

    fn g_type_params(&mut self) -> Result<Vec<TypeParam>, Diagnostic> {
        if self.peek().kind != TokenKind::LAngle {
            return Ok(Vec::new());
        }
        self.advance();
        let mut params = Vec::new();
        while self.peek().kind != TokenKind::RAngle {
            let (name, line) = self.expect_ident("type parameter name")?;
            let mut bounds = Vec::new();
            if self.peek().kind == TokenKind::Colon {
                self.advance();
                loop {
                    let (b, _) = self.expect_ident("trait bound name")?;
                    bounds.push(b);
                    if self.peek().kind == TokenKind::Plus {
                        self.advance();
                    } else {
                        break;
                    }
                }
            }
            params.push(TypeParam { name, bounds, line });
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RAngle, "expected `>` closing type parameters")?;
        Ok(params)
    }

    fn g_where_clause(&mut self) -> Result<Vec<WherePred>, Diagnostic> {
        if self.peek().kind != TokenKind::KwWhere {
            return Ok(Vec::new());
        }
        self.advance();
        let mut preds = Vec::new();
        while self.peek().kind != TokenKind::LBrace
            && self.peek().kind != TokenKind::Eof
            && !matches!(
                &self.peek().kind,
                TokenKind::Ident(s) if s == "requires" || s == "ensures"
            )
        {
            let (ty_param, line) = self.expect_ident("type parameter in `where` clause")?;
            self.expect(TokenKind::Colon, "expected `:` in `where` predicate")?;
            let mut bounds = Vec::new();
            loop {
                let (b, _) = self.expect_ident("trait bound in `where` clause")?;
                bounds.push(b);
                if self.peek().kind == TokenKind::Plus {
                    self.advance();
                } else {
                    break;
                }
            }
            preds.push(WherePred {
                ty_param,
                bounds,
                line,
            });
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        Ok(preds)
    }

    fn g_type(&mut self) -> Result<GType, Diagnostic> {
        match self.peek().kind.clone() {
            TokenKind::KwSelfType => {
                self.advance();
                Ok(GType::SelfTy)
            }
            TokenKind::LParen => {
                self.advance();
                if self.peek().kind == TokenKind::RParen {
                    self.advance();
                    return Ok(GType::Unit);
                }
                let mut elems = Vec::new();
                loop {
                    elems.push(self.g_type()?);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                        if self.peek().kind == TokenKind::RParen {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                self.expect(TokenKind::RParen, "expected `)` closing tuple type")?;
                Ok(GType::Tuple(elems))
            }
            TokenKind::Amp => {
                self.advance();
                let (word, line) = self.expect_ident("referenced type")?;
                if word != "str" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        line,
                        format!("unsupported reference type `&{word}`; expected `&str`"),
                    ));
                }
                Ok(GType::Str)
            }
            TokenKind::Ident(name) => {
                self.advance();
                match name.as_str() {
                    "u64" => Ok(GType::U64),
                    "i32" => Ok(GType::I32),
                    "i64" => Ok(GType::I64),
                    "bool" => Ok(GType::Bool),
                    "String" => Ok(GType::String),
                    "Bytes" => Ok(GType::Bytes),
                    "WaitGroup" => Ok(GType::WaitGroup),
                    "AtomicU64" => Ok(GType::AtomicU64),
                    "Chan" => {
                        let mut args = self.g_type_args()?;
                        if args.len() != 1 {
                            return Err(self.err("`Chan<T>` expects 1 type argument"));
                        }
                        Ok(GType::Chan(Box::new(args.remove(0))))
                    }
                    "Vec" => {
                        let mut args = self.g_type_args()?;
                        if args.len() != 1 {
                            return Err(self.err("`Vec<T>` expects 1 type argument"));
                        }
                        Ok(GType::Vec(Box::new(args.remove(0))))
                    }
                    "Option" => {
                        let mut args = self.g_type_args()?;
                        if args.len() != 1 {
                            return Err(self.err("`Option<T>` expects 1 type argument"));
                        }
                        Ok(GType::Option(Box::new(args.remove(0))))
                    }
                    "Map" => {
                        let mut args = self.g_type_args()?;
                        if args.len() != 2 {
                            return Err(self.err("`Map<K, V>` expects 2 type arguments"));
                        }
                        let v = args.pop().unwrap();
                        let k = args.pop().unwrap();
                        Ok(GType::Map(Box::new(k), Box::new(v)))
                    }
                    "Result" => {
                        let mut args = self.g_type_args()?;
                        if args.len() != 2 {
                            return Err(self.err("`Result<T, E>` expects 2 type arguments"));
                        }
                        let e = args.pop().unwrap();
                        let ok = args.pop().unwrap();
                        Ok(GType::Result(Box::new(ok), Box::new(e)))
                    }
                    _ => {
                        let args = self.g_type_args()?;
                        Ok(GType::Named { name, args })
                    }
                }
            }
            _ => Err(self.err("expected type")),
        }
    }

    fn g_type_args(&mut self) -> Result<Vec<GType>, Diagnostic> {
        if self.peek().kind != TokenKind::LAngle {
            return Ok(Vec::new());
        }
        self.advance();
        let mut args = Vec::new();
        while self.peek().kind != TokenKind::RAngle {
            args.push(self.g_type()?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RAngle, "expected `>` closing type arguments")?;
        Ok(args)
    }

    pub(super) fn g_struct_def(&mut self) -> Result<GStructDef, Diagnostic> {
        let public = if self.peek().kind == TokenKind::KwPub {
            self.advance();
            true
        } else {
            false
        };
        let line = self.expect(TokenKind::KwStruct, "expected `struct`")?;
        let (name, _) = self.expect_ident("struct name")?;
        let type_params = self.g_type_params()?;
        self.expect(TokenKind::LBrace, "expected `{` after struct header")?;
        let mut fields = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in struct body"));
            }
            if self.peek().kind == TokenKind::KwPub {
                self.advance();
            }
            let (fname, fline) = self.expect_ident("field name")?;
            self.expect(TokenKind::Colon, "expected `:` after field name")?;
            let fty = self.g_type()?;
            fields.push((fname, fty, fline));
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RBrace, "expected `}` to close struct")?;
        Ok(GStructDef {
            public,
            name,
            type_params,
            fields,
            line,
        })
    }

    pub(super) fn g_enum_def(&mut self) -> Result<GEnumDef, Diagnostic> {
        let public = if self.peek().kind == TokenKind::KwPub {
            self.advance();
            true
        } else {
            false
        };
        let line = self.expect(TokenKind::KwEnum, "expected `enum`")?;
        let (name, _) = self.expect_ident("enum name")?;
        let type_params = self.g_type_params()?;
        self.expect(TokenKind::LBrace, "expected `{` after enum header")?;
        let mut variants = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in enum body"));
            }
            let (vname, vline) = self.expect_ident("enum variant name")?;
            let kind = if self.peek().kind == TokenKind::LParen {
                self.advance();
                let mut payload = Vec::new();
                while self.peek().kind != TokenKind::RParen {
                    payload.push(self.g_type()?);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.expect(TokenKind::RParen, "expected `)` closing tuple variant")?;
                GVariantKind::Tuple(payload)
            } else if self.peek().kind == TokenKind::LBrace {
                self.advance();
                let mut fields = Vec::new();
                while self.peek().kind != TokenKind::RBrace {
                    if self.peek().kind == TokenKind::Eof {
                        return Err(self.err("unexpected end of file in struct variant"));
                    }
                    let (fname, fline) = self.expect_ident("variant field name")?;
                    self.expect(TokenKind::Colon, "expected `:` after variant field name")?;
                    let fty = self.g_type()?;
                    fields.push((fname, fty, fline));
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.expect(TokenKind::RBrace, "expected `}` closing struct variant")?;
                GVariantKind::Struct(fields)
            } else {
                GVariantKind::Unit
            };
            variants.push(GEnumVariant {
                name: vname,
                kind,
                line: vline,
            });
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RBrace, "expected `}` to close enum")?;
        Ok(GEnumDef {
            public,
            name,
            type_params,
            variants,
            line,
        })
    }

    fn format_token_range(&self, start: usize, end: usize) -> String {
        let mut out = String::new();
        let slice = &self.tokens[start..end.min(self.tokens.len())];
        for (idx, tok) in slice.iter().enumerate() {
            let text = match &tok.kind {
                TokenKind::Ident(s) => s.clone(),
                TokenKind::Int(n) => n.to_string(),
                TokenKind::Decimal(s) => s.clone(),
                TokenKind::Str(s) => format!("{s:?}"),
                TokenKind::KwTrue => "true".into(),
                TokenKind::KwFalse => "false".into(),
                TokenKind::KwSelfValue => "self".into(),
                TokenKind::KwSelfType => "Self".into(),
                TokenKind::KwAs => "as".into(),
                TokenKind::KwIf => "if".into(),
                TokenKind::KwElse => "else".into(),
                TokenKind::KwMatch => "match".into(),
                TokenKind::KwLet => "let".into(),
                TokenKind::KwMut => "mut".into(),
                TokenKind::Underscore => "_".into(),
                TokenKind::LBrace => "{".into(),
                TokenKind::RBrace => "}".into(),
                TokenKind::LParen => "(".into(),
                TokenKind::RParen => ")".into(),
                TokenKind::Comma => ",".into(),
                TokenKind::Semi => ";".into(),
                TokenKind::Colon => ":".into(),
                TokenKind::Dot => ".".into(),
                TokenKind::ColonColon => "::".into(),
                TokenKind::Eq => "=".into(),
                TokenKind::FatArrow => "=>".into(),
                TokenKind::Plus => "+".into(),
                TokenKind::Minus => "-".into(),
                TokenKind::Star => "*".into(),
                TokenKind::Slash => "/".into(),
                TokenKind::Percent => "%".into(),
                TokenKind::EqEq => "==".into(),
                TokenKind::NotEq => "!=".into(),
                TokenKind::LAngle => "<".into(),
                TokenKind::RAngle => ">".into(),
                TokenKind::Le => "<=".into(),
                TokenKind::Ge => ">=".into(),
                TokenKind::AndAnd => "&&".into(),
                TokenKind::OrOr => "||".into(),
                TokenKind::Bang => "!".into(),
                TokenKind::Amp => "&".into(),
                TokenKind::Pipe => "|".into(),
                TokenKind::Caret => "^".into(),
                _ => String::new(),
            };
            if text.is_empty() {
                continue;
            }
            if idx > 0 {
                let prev = &slice[idx - 1].kind;
                let no_space = tok.joined
                    || matches!(
                        tok.kind,
                        TokenKind::RParen
                            | TokenKind::Comma
                            | TokenKind::Dot
                            | TokenKind::ColonColon
                    )
                    || matches!(
                        prev,
                        TokenKind::LParen
                            | TokenKind::Dot
                            | TokenKind::ColonColon
                            | TokenKind::Bang
                    )
                    || (tok.kind == TokenKind::LParen && matches!(prev, TokenKind::Ident(_)));
                if !no_space {
                    out.push(' ');
                }
            }
            out.push_str(&text);
        }
        out
    }

    pub(super) fn g_refinement_def(&mut self) -> Result<GRefinementDef, Diagnostic> {
        let public = if self.peek().kind == TokenKind::KwPub {
            self.advance();
            true
        } else {
            false
        };
        let line = self.expect(TokenKind::KwType, "expected `type`")?;
        let (name, _) = self.expect_ident("refinement type name")?;
        self.expect(TokenKind::Eq, "expected `=` after refinement type name")?;
        let base = self.g_type()?;
        self.expect(
            TokenKind::KwWhere,
            "expected `where <predicate>` in refinement type definition",
        )?;
        let pred_start = self.pos;
        let prev = self.no_struct_lit;
        self.no_struct_lit = true;
        let pred_res = self.g_expr();
        self.no_struct_lit = prev;
        let predicate = pred_res?;
        let pred_text = self.format_token_range(pred_start, self.pos);
        if self.peek().kind == TokenKind::Semi {
            self.advance();
        }
        Ok(GRefinementDef {
            public,
            name,
            base,
            predicate,
            pred_text,
            line,
        })
    }

    fn g_opt_budget_attr(&mut self) -> Result<Option<BudgetSpec>, Diagnostic> {
        if self.peek().kind != TokenKind::At {
            return Ok(None);
        }
        let line = self.advance().line;
        let (attr_name, attr_line) = self.expect_ident("attribute name after `@`")?;
        if attr_name != "budget" {
            return Err(Diagnostic::new(
                "E-PARSE",
                attr_line,
                format!("unknown attribute `@{attr_name}`; expected `@budget(...)`"),
            ));
        }
        self.expect(TokenKind::LParen, "expected `(` after `@budget`")?;
        let mut max_heap_allocs: Option<u64> = None;
        let mut max_buffer_copies: Option<u64> = None;
        let mut max_alloc_bytes: Option<u64> = None;
        while self.peek().kind != TokenKind::RParen {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in `@budget(...)`"));
            }
            let (key, kline) = self.expect_ident("budget key")?;
            self.expect(TokenKind::Eq, "expected `=` after budget key")?;
            let val = match self.peek().kind {
                TokenKind::Int(n) => {
                    self.advance();
                    n
                }
                _ => {
                    return Err(Diagnostic::new(
                        "E-BUDGET-002",
                        kline,
                        format!(
                            "budget key `{key}` requires a non-negative integer literal"
                        ),
                    ));
                }
            };
            match key.as_str() {
                "max_heap_allocs" => {
                    if max_heap_allocs.replace(val).is_some() {
                        return Err(Diagnostic::new(
                            "E-BUDGET-002",
                            kline,
                            "duplicate `max_heap_allocs` key in `@budget(...)`",
                        ));
                    }
                }
                "max_buffer_copies" => {
                    if max_buffer_copies.replace(val).is_some() {
                        return Err(Diagnostic::new(
                            "E-BUDGET-002",
                            kline,
                            "duplicate `max_buffer_copies` key in `@budget(...)`",
                        ));
                    }
                }
                "max_alloc_bytes" => {
                    if max_alloc_bytes.replace(val).is_some() {
                        return Err(Diagnostic::new(
                            "E-BUDGET-002",
                            kline,
                            "duplicate `max_alloc_bytes` key in `@budget(...)`",
                        ));
                    }
                }
                other => {
                    return Err(Diagnostic::new(
                        "E-BUDGET-002",
                        kline,
                        format!(
                            "unknown `@budget` key `{other}`; expected `max_heap_allocs`, `max_buffer_copies`, or `max_alloc_bytes`"
                        ),
                    ));
                }
            }
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RParen, "expected `)` closing `@budget(...)`")?;
        if max_heap_allocs.is_none() && max_buffer_copies.is_none() && max_alloc_bytes.is_none() {
            return Err(Diagnostic::new(
                "E-BUDGET-002",
                line,
                "`@budget(...)` must specify at least one of `max_heap_allocs`, `max_buffer_copies`, or `max_alloc_bytes`",
            ));
        }
        if self.peek().kind == TokenKind::At {
            return Err(Diagnostic::new(
                "E-BUDGET-002",
                self.peek().line,
                "duplicate attribute; combine limits into a single `@budget(...)`",
            ));
        }
        Ok(Some(BudgetSpec {
            max_heap_allocs,
            max_buffer_copies,
            max_alloc_bytes,
            line,
        }))
    }

    fn g_contracts(&mut self) -> Result<(Vec<ContractClause>, Vec<ContractClause>), Diagnostic> {
        let mut requires = Vec::new();
        let mut ensures = Vec::new();
        loop {
            let is_req = match &self.peek().kind {
                TokenKind::Ident(s) if s == "requires" => true,
                TokenKind::Ident(s) if s == "ensures" => false,
                _ => break,
            };
            let line = self.advance().line;
            let expr_start = self.pos;
            let prev = self.no_struct_lit;
            self.no_struct_lit = true;
            let expr_res = self.g_expr();
            self.no_struct_lit = prev;
            let expr = expr_res?;
            let text = self.format_token_range(expr_start, self.pos);
            let clause = ContractClause { expr, text, line };
            if is_req {
                requires.push(clause);
            } else {
                ensures.push(clause);
            }
        }
        Ok((requires, ensures))
    }

    pub(super) fn g_impl_def(&mut self) -> Result<GImplDef, Diagnostic> {
        let line = self.expect(TokenKind::KwImpl, "expected `impl`")?;
        let type_params = self.g_type_params()?;
        let (trait_name, _) = self.expect_ident("trait name in `impl`")?;
        self.expect(TokenKind::KwFor, "expected `for` in `impl Trait for Type`")?;
        let target = self.g_type()?;
        let where_preds = self.g_where_clause()?;
        self.expect(TokenKind::LBrace, "expected `{` before `impl` body")?;
        let mut methods = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in `impl` body"));
            }
            let budget = self.g_opt_budget_attr()?;
            let sig = self.g_method_sig()?;
            let (requires, ensures) = self.g_contracts()?;
            let body = self.g_block()?;
            methods.push(GImplMethod {
                name: sig.name,
                self_mode: sig.self_mode,
                params: sig.params,
                ret: sig.ret,
                requires,
                ensures,
                budget,
                body,
                line: sig.line,
            });
        }
        self.expect(TokenKind::RBrace, "expected `}` to close `impl`")?;
        Ok(GImplDef {
            type_params,
            trait_name,
            target,
            where_preds,
            methods,
            line,
        })
    }

    pub(super) fn g_fn_def(&mut self) -> Result<GFnDef, Diagnostic> {
        let budget = self.g_opt_budget_attr()?;
        let public = if self.peek().kind == TokenKind::KwPub {
            self.advance();
            true
        } else {
            false
        };
        let is_asm = matches!(&self.peek().kind, TokenKind::Ident(s) if s == "asm");
        let asm_line = if is_asm { Some(self.advance().line) } else { None };
        let line = self.expect(TokenKind::KwFn, "expected `fn`")?;
        let (name, _) = self.expect_ident("function name")?;
        let type_params = self.g_type_params()?;
        self.expect(TokenKind::LParen, "expected `(` after function name")?;
        let mut params = Vec::new();
        while self.peek().kind != TokenKind::RParen {
            let mutable = if self.peek().kind == TokenKind::KwMut {
                self.advance();
                true
            } else {
                false
            };
            let (pname, pline) = self.expect_ident("parameter name")?;
            self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
            let ty = self.g_type()?;
            params.push(GParam {
                mutable,
                name: pname,
                ty,
                line: pline,
            });
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RParen, "expected `)` after parameters")?;
        let ret = if self.peek().kind == TokenKind::Arrow {
            self.advance();
            self.g_type()?
        } else {
            GType::Unit
        };
        let where_preds = self.g_where_clause()?;
        let (mut requires, mut ensures) = self.g_contracts()?;
        let asm_kernel = if matches!(&self.peek().kind, TokenKind::Ident(s) if s == "kernel") {
            let kline = self.advance().line;
            let spec = match self.peek().kind.clone() {
                TokenKind::Str(s) => {
                    self.advance();
                    s
                }
                _ => {
                    return Err(Diagnostic::new(
                        "E-ASM-001",
                        self.peek().line,
                        "expected string literal kernel specifier after `kernel`, e.g. `kernel \"bytes.sasm::find_byte\"`",
                    ));
                }
            };
            if !is_asm {
                return Err(Diagnostic::new(
                    "E-ASM-001",
                    kline,
                    "`kernel` clause is only valid on `asm fn` declarations",
                ));
            }
            let (more_req, more_ens) = self.g_contracts()?;
            requires.extend(more_req);
            ensures.extend(more_ens);
            Some(AsmKernelSpec { spec, line: kline })
        } else if is_asm {
            return Err(Diagnostic::new(
                "E-ASM-001",
                asm_line.unwrap_or(line),
                "`asm fn` requires a `kernel \"<file>.sasm::<name>\"` clause before its safe fallback body",
            ));
        } else {
            None
        };
        let body = self.g_block()?;
        Ok(GFnDef {
            public,
            name,
            type_params,
            params,
            ret,
            where_preds,
            requires,
            ensures,
            budget,
            asm_kernel,
            body,
            line,
        })
    }

    fn is_g_stmt_start(&self) -> bool {
        matches!(
            self.peek().kind,
            TokenKind::KwLet
                | TokenKind::KwReturn
                | TokenKind::KwFor
                | TokenKind::KwWhile
                | TokenKind::KwIf
                | TokenKind::KwBreak
                | TokenKind::KwContinue
                | TokenKind::KwMatch
                | TokenKind::Ident(_)
        )
    }

    fn g_block(&mut self) -> Result<GBlock, Diagnostic> {
        self.expect(TokenKind::LBrace, "expected `{`")?;
        let mut stmts = Vec::new();
        let mut tail = None;
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in block"));
            }
            let before_pos = self.pos;
            match self.g_block_stmt(&mut stmts, &mut tail) {
                Ok(true) => break,
                Ok(false) => {}
                Err(d) => {
                    let is_missing_semi = d
                        .suggested_fix
                        .as_ref()
                        .is_some_and(|f| f.replacement == ";");
                    self.record_error(d);
                    if self.errors.len() >= crate::MAX_ERRORS {
                        break;
                    }
                    if is_missing_semi
                        && self.pos > before_pos
                        && (self.is_g_stmt_start() || self.peek().kind == TokenKind::RBrace)
                    {
                        continue;
                    }
                    self.sync_to_next_stmt();
                }
            }
        }
        if self.peek().kind == TokenKind::RBrace {
            self.advance();
        } else if self.errors.is_empty() {
            return Err(self.err("expected `}` to close block"));
        }
        Ok(GBlock { stmts, tail })
    }

    fn g_block_stmt(
        &mut self,
        stmts: &mut Vec<GStmt>,
        tail: &mut Option<Box<GExpr>>,
    ) -> Result<bool, Diagnostic> {
        match self.peek().kind {
            TokenKind::KwLet => {
                let line = self.advance().line;
                let mutable = if self.peek().kind == TokenKind::KwMut {
                    self.advance();
                    true
                } else {
                    false
                };
                let (name, _) = if self.peek().kind == TokenKind::Underscore {
                    (String::from("_"), self.advance().line)
                } else {
                    self.expect_ident("variable name")?
                };
                let ty = if self.peek().kind == TokenKind::Colon {
                    self.advance();
                    Some(self.g_type()?)
                } else {
                    None
                };
                self.expect(TokenKind::Eq, "expected `=` in `let`")?;
                let init = self.g_expr()?;
                self.expect(TokenKind::Semi, "expected `;` after `let`")?;
                stmts.push(GStmt {
                    line,
                    kind: GStmtKind::Let {
                        mutable,
                        name,
                        ty,
                        init,
                    },
                });
            }
            TokenKind::KwReturn => {
                let line = self.advance().line;
                let val = if self.peek().kind == TokenKind::Semi {
                    None
                } else {
                    Some(self.g_expr()?)
                };
                self.expect(TokenKind::Semi, "expected `;` after `return`")?;
                stmts.push(GStmt {
                    line,
                    kind: GStmtKind::Return(val),
                });
            }
            TokenKind::KwFor => {
                let line = self.advance().line;
                let (var, _) = self.expect_ident("loop variable")?;
                self.expect(TokenKind::KwIn, "expected `in`")?;
                let start = self.g_expr()?;
                self.expect(TokenKind::DotDot, "expected `..`")?;
                let end = self.g_expr_no_struct()?;
                let body = self.g_block()?;
                stmts.push(GStmt {
                    line,
                    kind: GStmtKind::ForRange {
                        var,
                        start,
                        end,
                        body,
                    },
                });
            }
            TokenKind::KwWhile => {
                let line = self.advance().line;
                let cond = self.g_expr_no_struct()?;
                let body = self.g_block()?;
                stmts.push(GStmt {
                    line,
                    kind: GStmtKind::While { cond, body },
                });
            }
            TokenKind::KwBreak => {
                let line = self.advance().line;
                self.expect(TokenKind::Semi, "expected `;` after `break`")?;
                stmts.push(GStmt {
                    line,
                    kind: GStmtKind::Break,
                });
            }
            TokenKind::KwContinue => {
                let line = self.advance().line;
                self.expect(TokenKind::Semi, "expected `;` after `continue`")?;
                stmts.push(GStmt {
                    line,
                    kind: GStmtKind::Continue,
                });
            }
            TokenKind::Ident(ref n)
                if matches!(n.as_str(), "defer" | "scope" | "spawn" | "select")
                    && matches!(
                        self.tokens.get(self.pos + 1).map(|t| &t.kind),
                        Some(TokenKind::LBrace)
                    ) =>
            {
                let (kw, line) = self.expect_ident("concurrency statement")?;
                let kind = match kw.as_str() {
                    "defer" => GStmtKind::Defer(Box::new(self.g_block()?)),
                    "scope" => GStmtKind::Scope(Box::new(self.g_block()?)),
                    "spawn" => GStmtKind::Spawn {
                        body: Box::new(self.g_block()?),
                        captures: Vec::new(),
                    },
                    "select" => GStmtKind::Select {
                        arms: self.g_select_arms()?,
                    },
                    _ => unreachable!(),
                };
                if self.peek().kind == TokenKind::Semi {
                    self.advance();
                }
                stmts.push(GStmt { line, kind });
            }
            TokenKind::Ident(ref n)
                if matches!(n.as_str(), "assert" | "assert_eq" | "println")
                    && matches!(
                        self.tokens.get(self.pos + 1).map(|t| &t.kind),
                        Some(TokenKind::LParen)
                    ) =>
            {
                let (kw, line) = self.expect_ident("builtin statement")?;
                let mut args = self.g_arg_list()?;
                self.expect(TokenKind::Semi, "expected `;` after builtin statement")?;
                let kind = match kw.as_str() {
                    "assert" => {
                        if args.len() != 1 {
                            return Err(Diagnostic::new(
                                "E-PARSE",
                                line,
                                "`assert(...)` expects 1 argument",
                            ));
                        }
                        GStmtKind::Assert {
                            cond: Box::new(args.remove(0)),
                        }
                    }
                    "assert_eq" => {
                        if args.len() != 2 {
                            return Err(Diagnostic::new(
                                "E-PARSE",
                                line,
                                "`assert_eq(a, b)` expects 2 arguments",
                            ));
                        }
                        let right = args.pop().unwrap();
                        let left = args.pop().unwrap();
                        GStmtKind::AssertEq {
                            left: Box::new(left),
                            right: Box::new(right),
                        }
                    }
                    "println" => {
                        if args.len() != 1 {
                            return Err(Diagnostic::new(
                                "E-PARSE",
                                line,
                                "`println(...)` expects 1 argument",
                            ));
                        }
                        GStmtKind::Println(Box::new(args.remove(0)))
                    }
                    _ => unreachable!(),
                };
                stmts.push(GStmt { line, kind });
            }
            TokenKind::KwMatch => {
                let mexpr = self.g_match_expr()?;
                if self.peek().kind == TokenKind::RBrace {
                    *tail = Some(Box::new(mexpr));
                    return Ok(true);
                }
                if self.peek().kind == TokenKind::Semi {
                    self.advance();
                }
                stmts.push(GStmt {
                    line: mexpr.line,
                    kind: GStmtKind::Expr(mexpr),
                });
            }
            TokenKind::KwIf => {
                let line = self.peek().line;
                let (cond, then_branch, else_branch) = self.g_if_parts()?;
                if self.peek().kind == TokenKind::RBrace {
                    *tail = Some(Box::new(GExpr {
                        line,
                        kind: GExprKind::If {
                            cond: Box::new(cond),
                            then_branch,
                            else_branch,
                        },
                    }));
                    return Ok(true);
                }
                if self.peek().kind == TokenKind::Semi {
                    self.advance();
                }
                stmts.push(GStmt {
                    line,
                    kind: GStmtKind::If {
                        cond,
                        then_branch,
                        else_branch,
                    },
                });
            }
            // `x = expr;` / `x += expr;` / `x.f = expr;` / `self.f = expr;` / `*self = expr;`
            TokenKind::Ident(_) | TokenKind::KwSelfValue if self.is_g_assign_start() => {
                let (target, line) = if self.peek().kind == TokenKind::KwSelfValue {
                    (String::from("self"), self.advance().line)
                } else {
                    self.expect_ident("assignment target")?
                };
                let field = if self.peek().kind == TokenKind::Dot {
                    self.advance();
                    Some(self.expect_ident("field name")?.0)
                } else {
                    None
                };
                let op = match self.advance().kind {
                    TokenKind::Eq => AssignOp::Set,
                    TokenKind::PlusEq => AssignOp::AddAssign,
                    TokenKind::MinusEq => AssignOp::SubAssign,
                    _ => unreachable!(),
                };
                let value = self.g_expr()?;
                self.expect(TokenKind::Semi, "expected `;` after assignment")?;
                stmts.push(GStmt {
                    line,
                    kind: GStmtKind::Assign {
                        target,
                        field,
                        op,
                        value,
                    },
                });
            }
            _ => {
                let line = self.peek().line;
                let expr = self.g_expr()?;
                let is_block_expr = matches!(expr.kind, GExprKind::Block(_));
                if self.peek().kind == TokenKind::Semi {
                    self.advance();
                    stmts.push(GStmt {
                        line,
                        kind: GStmtKind::Expr(expr),
                    });
                } else if self.peek().kind == TokenKind::RBrace {
                    *tail = Some(Box::new(expr));
                    return Ok(true);
                } else if is_block_expr {
                    stmts.push(GStmt {
                        line,
                        kind: GStmtKind::Expr(expr),
                    });
                } else {
                    return Err(self.missing_semi_err("expected `;` or `}` after expression"));
                }
            }
        }
        Ok(false)
    }

    fn g_select_arms(&mut self) -> Result<Vec<GSelectArm>, Diagnostic> {
        self.expect(TokenKind::LBrace, "expected `{` after `select`")?;
        let mut arms = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in `select`"));
            }
            let (kw, line) = self.expect_ident("`recv`, `timeout`, or `default`")?;
            let arm = match kw.as_str() {
                "recv" => {
                    self.expect(TokenKind::LParen, "expected `(` after `recv`")?;
                    let chan = self.g_expr()?;
                    self.expect(TokenKind::RParen, "expected `)` after channel in `recv`")?;
                    let binding = if self.peek().kind == TokenKind::KwAs {
                        self.advance();
                        Some(self.expect_ident("binding name after `as`")?.0)
                    } else {
                        None
                    };
                    self.expect(TokenKind::FatArrow, "expected `=>` in `select` arm")?;
                    GSelectArm::Recv {
                        chan,
                        binding,
                        body: self.g_block()?,
                        line,
                    }
                }
                "timeout" => {
                    self.expect(TokenKind::LParen, "expected `(` after `timeout`")?;
                    let ms = self.g_expr()?;
                    self.expect(
                        TokenKind::RParen,
                        "expected `)` after duration in `timeout`",
                    )?;
                    self.expect(TokenKind::FatArrow, "expected `=>` in `select` arm")?;
                    GSelectArm::Timeout {
                        ms,
                        body: self.g_block()?,
                        line,
                    }
                }
                "default" => {
                    self.expect(TokenKind::FatArrow, "expected `=>` after `default`")?;
                    GSelectArm::Default {
                        body: self.g_block()?,
                        line,
                    }
                }
                other => {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        line,
                        format!(
                            "unexpected `select` arm `{other}`; expected `recv`, `timeout`, or `default`"
                        ),
                    ));
                }
            };
            arms.push(arm);
            if matches!(self.peek().kind, TokenKind::Comma | TokenKind::Semi) {
                self.advance();
            }
        }
        self.expect(TokenKind::RBrace, "expected `}` to close `select`")?;
        Ok(arms)
    }

    fn is_g_assign_start(&self) -> bool {
        if matches!(
            self.tokens.get(self.pos + 1).map(|t| &t.kind),
            Some(TokenKind::Eq | TokenKind::PlusEq | TokenKind::MinusEq)
        ) {
            return true;
        }
        matches!(
            self.tokens.get(self.pos + 1).map(|t| &t.kind),
            Some(TokenKind::Dot)
        ) && matches!(
            self.tokens.get(self.pos + 2).map(|t| &t.kind),
            Some(TokenKind::Ident(_))
        ) && matches!(
            self.tokens.get(self.pos + 3).map(|t| &t.kind),
            Some(TokenKind::Eq | TokenKind::PlusEq | TokenKind::MinusEq)
        )
    }

    fn g_if_parts(&mut self) -> Result<(GExpr, GBlock, Option<GBlock>), Diagnostic> {
        self.expect(TokenKind::KwIf, "expected `if`")?;
        let cond = self.g_expr_no_struct()?;
        let then_branch = self.g_block()?;
        let else_branch = if self.peek().kind == TokenKind::KwElse {
            self.advance();
            if self.peek().kind == TokenKind::KwIf {
                let line = self.peek().line;
                let (c2, t2, e2) = self.g_if_parts()?;
                Some(GBlock {
                    stmts: Vec::new(),
                    tail: Some(Box::new(GExpr {
                        line,
                        kind: GExprKind::If {
                            cond: Box::new(c2),
                            then_branch: t2,
                            else_branch: e2,
                        },
                    })),
                })
            } else {
                Some(self.g_block()?)
            }
        } else {
            None
        };
        Ok((cond, then_branch, else_branch))
    }

    fn g_expr_no_struct(&mut self) -> Result<GExpr, Diagnostic> {
        let prev = self.no_struct_lit;
        self.no_struct_lit = true;
        let res = self.g_expr();
        self.no_struct_lit = prev;
        res
    }

    fn g_expr(&mut self) -> Result<GExpr, Diagnostic> {
        if self.peek().kind == TokenKind::KwIf {
            let line = self.peek().line;
            let (cond, then_branch, else_branch) = self.g_if_parts()?;
            return Ok(GExpr {
                line,
                kind: GExprKind::If {
                    cond: Box::new(cond),
                    then_branch,
                    else_branch,
                },
            });
        }
        if self.peek().kind == TokenKind::KwMatch {
            return self.g_match_expr();
        }
        self.g_or()
    }

    fn g_match_expr(&mut self) -> Result<GExpr, Diagnostic> {
        let line = self.expect(TokenKind::KwMatch, "expected `match`")?;
        let scrutinee = self.g_expr_no_struct()?;
        self.expect(TokenKind::LBrace, "expected `{` after `match` scrutinee")?;
        let mut arms = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in `match` expression"));
            }
            let arm_line = self.peek().line;
            let pattern = self.g_pattern()?;
            self.expect(TokenKind::FatArrow, "expected `=>` after match pattern")?;
            let prev_no_struct = self.no_struct_lit;
            self.no_struct_lit = false;
            let body = if self.peek().kind == TokenKind::LBrace {
                let blk_line = self.peek().line;
                let blk = self.g_block()?;
                GExpr {
                    line: blk_line,
                    kind: GExprKind::Block(blk),
                }
            } else {
                self.g_expr()?
            };
            self.no_struct_lit = prev_no_struct;
            let is_block = matches!(
                body.kind,
                GExprKind::Block(_) | GExprKind::If { .. } | GExprKind::Match { .. }
            );
            arms.push(GMatchArm {
                pattern,
                body,
                line: arm_line,
            });
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else if !is_block && self.peek().kind != TokenKind::RBrace {
                return Err(self.err("expected `,` or `}` after match arm"));
            }
        }
        self.expect(TokenKind::RBrace, "expected `}` to close `match`")?;
        Ok(GExpr {
            line,
            kind: GExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
        })
    }

    fn g_pattern(&mut self) -> Result<GPattern, Diagnostic> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Underscore => {
                self.advance();
                Ok(GPattern::Wildcard)
            }
            TokenKind::KwTrue => {
                self.advance();
                Ok(GPattern::Bool(true))
            }
            TokenKind::KwFalse => {
                self.advance();
                Ok(GPattern::Bool(false))
            }
            TokenKind::Int(v) => {
                self.advance();
                Ok(GPattern::Int {
                    negative: false,
                    value: v,
                    ty: None,
                })
            }
            TokenKind::Minus => {
                self.advance();
                match self.peek().kind {
                    TokenKind::Int(v) => {
                        self.advance();
                        Ok(GPattern::Int {
                            negative: true,
                            value: v,
                            ty: None,
                        })
                    }
                    _ => Err(self.err("expected integer literal after `-` in pattern")),
                }
            }
            TokenKind::Ident(name) => {
                self.advance();
                if name == "None" && self.peek().kind != TokenKind::ColonColon {
                    return Ok(GPattern::None);
                }
                if name == "Some" && self.peek().kind == TokenKind::LParen {
                    self.advance();
                    let inner = self.g_pattern()?;
                    self.expect(TokenKind::RParen, "expected `)` in `Some(...)` pattern")?;
                    return Ok(GPattern::Some(Box::new(inner)));
                }
                if name == "Ok" && self.peek().kind == TokenKind::LParen {
                    self.advance();
                    let inner = self.g_pattern()?;
                    self.expect(TokenKind::RParen, "expected `)` in `Ok(...)` pattern")?;
                    return Ok(GPattern::Ok(Box::new(inner)));
                }
                if name == "Err" && self.peek().kind == TokenKind::LParen {
                    self.advance();
                    let inner = self.g_pattern()?;
                    self.expect(TokenKind::RParen, "expected `)` in `Err(...)` pattern")?;
                    return Ok(GPattern::Err(Box::new(inner)));
                }
                if self.peek().kind == TokenKind::ColonColon {
                    self.advance();
                    let (variant, _) = self.expect_ident("enum variant name in pattern")?;
                    let payload = if self.peek().kind == TokenKind::LParen {
                        self.advance();
                        let mut pats = Vec::new();
                        while self.peek().kind != TokenKind::RParen {
                            pats.push(self.g_pattern()?);
                            if self.peek().kind == TokenKind::Comma {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                        self.expect(TokenKind::RParen, "expected `)` closing tuple pattern")?;
                        GPatPayload::Tuple(pats)
                    } else if self.peek().kind == TokenKind::LBrace {
                        self.advance();
                        let mut fields = Vec::new();
                        while self.peek().kind != TokenKind::RBrace {
                            let (fname, _) = self.expect_ident("field name in struct pattern")?;
                            let fpat = if self.peek().kind == TokenKind::Colon {
                                self.advance();
                                self.g_pattern()?
                            } else {
                                GPattern::Binding(fname.clone())
                            };
                            fields.push((fname, fpat));
                            if self.peek().kind == TokenKind::Comma {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                        self.expect(TokenKind::RBrace, "expected `}` closing struct pattern")?;
                        GPatPayload::Struct(fields)
                    } else {
                        GPatPayload::Unit
                    };
                    return Ok(GPattern::Enum {
                        enum_name: name,
                        variant,
                        payload,
                    });
                }
                Ok(GPattern::Binding(name))
            }
            _ => Err(self.err("expected match pattern")),
        }
    }

    fn g_or(&mut self) -> Result<GExpr, Diagnostic> {
        let mut left = self.g_and()?;
        while self.peek().kind == TokenKind::OrOr {
            let line = self.advance().line;
            let right = self.g_and()?;
            left = GExpr {
                line,
                kind: GExprKind::BinOp {
                    op: BinOp::Or,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn g_and(&mut self) -> Result<GExpr, Diagnostic> {
        let mut left = self.g_cmp()?;
        while self.peek().kind == TokenKind::AndAnd {
            let line = self.advance().line;
            let right = self.g_cmp()?;
            left = GExpr {
                line,
                kind: GExprKind::BinOp {
                    op: BinOp::And,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn g_cmp(&mut self) -> Result<GExpr, Diagnostic> {
        let mut left = self.g_xor()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::EqEq => BinOp::Eq,
                TokenKind::NotEq => BinOp::Ne,
                TokenKind::LAngle => BinOp::Lt,
                TokenKind::Le => BinOp::Le,
                TokenKind::RAngle => BinOp::Gt,
                TokenKind::Ge => BinOp::Ge,
                _ => break,
            };
            let line = self.advance().line;
            let right = self.g_xor()?;
            left = GExpr {
                line,
                kind: GExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn g_xor(&mut self) -> Result<GExpr, Diagnostic> {
        let mut left = self.g_shift()?;
        while self.peek().kind == TokenKind::Caret {
            let line = self.advance().line;
            let right = self.g_shift()?;
            left = GExpr {
                line,
                kind: GExprKind::BinOp {
                    op: BinOp::BitXor,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn g_shift(&mut self) -> Result<GExpr, Diagnostic> {
        let mut left = self.g_add()?;
        while let Some(op) = self.peek_shift() {
            self.advance();
            let line = self.advance().line;
            let right = self.g_add()?;
            left = GExpr {
                line,
                kind: GExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn g_add(&mut self) -> Result<GExpr, Diagnostic> {
        let mut left = self.g_mul()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            let line = self.advance().line;
            let right = self.g_mul()?;
            left = GExpr {
                line,
                kind: GExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn g_mul(&mut self) -> Result<GExpr, Diagnostic> {
        let mut left = self.g_cast()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Rem,
                _ => break,
            };
            let line = self.advance().line;
            let right = self.g_cast()?;
            left = GExpr {
                line,
                kind: GExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn g_cast(&mut self) -> Result<GExpr, Diagnostic> {
        let mut expr = self.g_unary()?;
        while self.peek().kind == TokenKind::KwAs {
            let line = self.advance().line;
            let target = self.g_type()?;
            expr = GExpr {
                line,
                kind: GExprKind::Cast {
                    expr: Box::new(expr),
                    target,
                },
            };
        }
        Ok(expr)
    }

    fn g_unary(&mut self) -> Result<GExpr, Diagnostic> {
        if self.peek().kind == TokenKind::Bang {
            let line = self.advance().line;
            let inner = self.g_unary()?;
            return Ok(GExpr {
                line,
                kind: GExprKind::UnaryNot(Box::new(inner)),
            });
        }
        if self.peek().kind == TokenKind::Minus {
            let line = self.advance().line;
            let inner = self.g_unary()?;
            return Ok(GExpr {
                line,
                kind: GExprKind::UnaryNeg(Box::new(inner)),
            });
        }
        self.g_postfix()
    }

    fn g_postfix(&mut self) -> Result<GExpr, Diagnostic> {
        let mut expr = self.g_primary()?;
        while self.peek().kind == TokenKind::Dot {
            let line = self.advance().line;
            if let TokenKind::Int(idx) = self.peek().kind {
                self.advance();
                expr = GExpr {
                    line,
                    kind: GExprKind::FieldAccess {
                        base: Box::new(expr),
                        field: idx.to_string(),
                    },
                };
                continue;
            }
            let (member, _) = self.expect_ident("field or method name")?;
            if self.peek().kind == TokenKind::LParen {
                let args = self.g_arg_list()?;
                expr = GExpr {
                    line,
                    kind: GExprKind::MethodCall {
                        recv: Box::new(expr),
                        method: member,
                        args,
                        resolved_trait: None,
                        builtin: None,
                    },
                };
            } else {
                expr = GExpr {
                    line,
                    kind: GExprKind::FieldAccess {
                        base: Box::new(expr),
                        field: member,
                    },
                };
            }
        }
        Ok(expr)
    }

    fn g_arg_list(&mut self) -> Result<Vec<GExpr>, Diagnostic> {
        let prev = self.no_struct_lit;
        self.no_struct_lit = false;
        self.expect(TokenKind::LParen, "expected `(`")?;
        let mut args = Vec::new();
        while self.peek().kind != TokenKind::RParen {
            args.push(self.g_expr()?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RParen, "expected `)`")?;
        self.no_struct_lit = prev;
        Ok(args)
    }

    fn g_struct_lit_fields(&mut self) -> Result<Vec<(String, GExpr)>, Diagnostic> {
        let prev = self.no_struct_lit;
        self.no_struct_lit = false;
        self.expect(TokenKind::LBrace, "expected `{` for struct literal")?;
        let mut fields = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            let (fname, _) = self.expect_ident("field name")?;
            self.expect(TokenKind::Colon, "expected `:` after field name")?;
            let val = self.g_expr()?;
            fields.push((fname, val));
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RBrace, "expected `}` closing struct literal")?;
        self.no_struct_lit = prev;
        Ok(fields)
    }

    fn is_struct_lit_brace(&self) -> bool {
        if self.no_struct_lit {
            return false;
        }
        // Distinguish `Pair { first: 1, ... }` from `if x { ... }`
        if self.peek().kind != TokenKind::LBrace {
            return false;
        }
        matches!(
            (
                self.tokens.get(self.pos + 1).map(|t| &t.kind),
                self.tokens.get(self.pos + 2).map(|t| &t.kind),
            ),
            (Some(TokenKind::Ident(_)), Some(TokenKind::Colon)) | (Some(TokenKind::RBrace), _)
        )
    }

    fn g_primary(&mut self) -> Result<GExpr, Diagnostic> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Int(v) => {
                self.advance();
                Ok(GExpr {
                    line: tok.line,
                    kind: GExprKind::Int(v),
                })
            }
            TokenKind::KwTrue => {
                self.advance();
                Ok(GExpr {
                    line: tok.line,
                    kind: GExprKind::Bool(true),
                })
            }
            TokenKind::KwFalse => {
                self.advance();
                Ok(GExpr {
                    line: tok.line,
                    kind: GExprKind::Bool(false),
                })
            }
            TokenKind::Str(s) => {
                self.advance();
                Ok(GExpr {
                    line: tok.line,
                    kind: GExprKind::Str(s),
                })
            }
            TokenKind::KwSelfValue => {
                self.advance();
                Ok(GExpr {
                    line: tok.line,
                    kind: GExprKind::SelfVal,
                })
            }
            TokenKind::LParen => {
                let prev = self.no_struct_lit;
                self.no_struct_lit = false;
                self.advance();
                if self.peek().kind == TokenKind::RParen {
                    self.advance();
                    self.no_struct_lit = prev;
                    return Ok(GExpr {
                        line: tok.line,
                        kind: GExprKind::Unit,
                    });
                }
                let first = self.g_expr()?;
                if self.peek().kind == TokenKind::Comma {
                    let mut elems = vec![first];
                    while self.peek().kind == TokenKind::Comma {
                        self.advance();
                        if self.peek().kind == TokenKind::RParen {
                            break;
                        }
                        elems.push(self.g_expr()?);
                    }
                    self.expect(TokenKind::RParen, "expected `)`")?;
                    self.no_struct_lit = prev;
                    Ok(GExpr {
                        line: tok.line,
                        kind: GExprKind::Tuple(elems),
                    })
                } else {
                    self.expect(TokenKind::RParen, "expected `)`")?;
                    self.no_struct_lit = prev;
                    Ok(first)
                }
            }
            TokenKind::LBrace if !self.no_struct_lit => {
                let blk = self.g_block()?;
                Ok(GExpr {
                    line: tok.line,
                    kind: GExprKind::Block(blk),
                })
            }
            TokenKind::Ident(name) => {
                self.advance();
                // Turbofish or Enum::Variant / Assoc::fn
                if self.peek().kind == TokenKind::ColonColon {
                    self.advance();
                    if self.peek().kind == TokenKind::LAngle {
                        let mut type_args = self.g_type_args()?;
                        if name == "None" && type_args.len() == 1 {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::NoneVal(Some(type_args.remove(0))),
                            });
                        }
                        if self.peek().kind == TokenKind::ColonColon {
                            self.advance();
                            let (ctor, _) = self.expect_ident("associated item or variant name")?;
                            if name == "Vec"
                                && type_args.len() == 1
                                && self.peek().kind == TokenKind::LParen
                            {
                                let mut args = self.g_arg_list()?;
                                let elem = type_args.remove(0);
                                if ctor == "new" && args.is_empty() {
                                    return Ok(GExpr {
                                        line: tok.line,
                                        kind: GExprKind::VecNew(Some(elem)),
                                    });
                                }
                                if ctor == "with_capacity" && args.len() == 1 {
                                    return Ok(GExpr {
                                        line: tok.line,
                                        kind: GExprKind::VecWithCapacity(
                                            Some(elem),
                                            Box::new(args.remove(0)),
                                        ),
                                    });
                                }
                            }
                            if name == "Map"
                                && type_args.len() == 2
                                && ctor == "new"
                                && self.peek().kind == TokenKind::LParen
                            {
                                let args = self.g_arg_list()?;
                                if args.is_empty() {
                                    let v = type_args.pop().unwrap();
                                    let k = type_args.pop().unwrap();
                                    return Ok(GExpr {
                                        line: tok.line,
                                        kind: GExprKind::MapNew(Some((k, v))),
                                    });
                                }
                            }
                            if name == "Chan"
                                && type_args.len() == 1
                                && ctor == "new"
                                && self.peek().kind == TokenKind::LParen
                            {
                                let mut args = self.g_arg_list()?;
                                if args.len() == 1 {
                                    return Ok(GExpr {
                                        line: tok.line,
                                        kind: GExprKind::ChanNew(
                                            Some(type_args.remove(0)),
                                            Box::new(args.remove(0)),
                                        ),
                                    });
                                }
                            }
                            if name == "Vec" || name == "Map" || name == "Chan" {
                                return Err(Diagnostic::new(
                                    "E-PARSE",
                                    tok.line,
                                    format!(
                                        "unsupported turbofish associated call `{name}::<...>::{ctor}`"
                                    ),
                                ));
                            }
                            // Generic enum variant constructor: `Either::<u64, String>::Left(1)`
                            let payload = if self.peek().kind == TokenKind::LParen {
                                GEnumLitPayload::Tuple(self.g_arg_list()?)
                            } else if self.is_struct_lit_brace() {
                                GEnumLitPayload::Struct(self.g_struct_lit_fields()?)
                            } else {
                                GEnumLitPayload::Unit
                            };
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::EnumLit {
                                    enum_name: name,
                                    type_args,
                                    variant: ctor,
                                    payload,
                                },
                            });
                        }
                        if self.peek().kind == TokenKind::LParen {
                            let args = self.g_arg_list()?;
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::Call {
                                    callee: name,
                                    type_args,
                                    args,
                                },
                            });
                        }
                        if self.is_struct_lit_brace() {
                            let fields = self.g_struct_lit_fields()?;
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::StructLit {
                                    name,
                                    type_args,
                                    fields,
                                },
                            });
                        }
                        return Err(self.err("expected `(...)` or `{...}` after turbofish"));
                    }
                    let (ctor, _) = self.expect_ident("associated function or variant name")?;
                    if name == "std" && self.peek().kind == TokenKind::ColonColon {
                        self.advance();
                        let (func, _) = self.expect_ident("std function name")?;
                        let args = self.g_arg_list()?;
                        return Ok(GExpr {
                            line: tok.line,
                            kind: GExprKind::StdCall {
                                module: ctor,
                                func,
                                args,
                            },
                        });
                    }
                    if crate::stdlib::is_std_module(&name) && self.peek().kind == TokenKind::LParen
                    {
                        let args = self.g_arg_list()?;
                        return Ok(GExpr {
                            line: tok.line,
                            kind: GExprKind::StdCall {
                                module: name,
                                func: ctor,
                                args,
                            },
                        });
                    }
                    if matches!(
                        name.as_str(),
                        "String" | "Vec" | "Map" | "Bytes" | "Chan" | "WaitGroup" | "AtomicU64"
                    ) {
                        let mut args = self.g_arg_list()?;
                        if name == "String" && ctor == "new" && args.is_empty() {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::StringNew,
                            });
                        }
                        if name == "String"
                            && ctor == "from"
                            && args.len() == 1
                            && let GExprKind::Str(s) = &args[0].kind
                        {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::StringFrom(s.clone()),
                            });
                        }
                        if name == "Vec" && ctor == "new" && args.is_empty() {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::VecNew(None),
                            });
                        }
                        if name == "Vec" && ctor == "with_capacity" && args.len() == 1 {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::VecWithCapacity(None, Box::new(args.remove(0))),
                            });
                        }
                        if name == "WaitGroup" && ctor == "new" && args.is_empty() {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::WaitGroupNew,
                            });
                        }
                        if name == "AtomicU64" && ctor == "new" && args.len() == 1 {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::AtomicU64New(Box::new(args.remove(0))),
                            });
                        }
                        if name == "Chan" && ctor == "new" && args.len() == 1 {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::ChanNew(None, Box::new(args.remove(0))),
                            });
                        }
                        if name == "Map" && ctor == "new" && args.is_empty() {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::MapNew(None),
                            });
                        }
                        if name == "Bytes" && ctor == "new" && args.is_empty() {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::BytesNew,
                            });
                        }
                        if name == "Bytes" && ctor == "with_capacity" && args.len() == 1 {
                            return Ok(GExpr {
                                line: tok.line,
                                kind: GExprKind::BytesWithCapacity(Box::new(args.remove(0))),
                            });
                        }
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            tok.line,
                            format!("unsupported associated call `{name}::{ctor}`"),
                        ));
                    }
                    // Enum variant literal: `Color::Red`, `Msg::Move(1, 2)`, `Msg::Say { text: s }`
                    let payload = if self.peek().kind == TokenKind::LParen {
                        GEnumLitPayload::Tuple(self.g_arg_list()?)
                    } else if self.is_struct_lit_brace() {
                        GEnumLitPayload::Struct(self.g_struct_lit_fields()?)
                    } else {
                        GEnumLitPayload::Unit
                    };
                    return Ok(GExpr {
                        line: tok.line,
                        kind: GExprKind::EnumLit {
                            enum_name: name,
                            type_args: Vec::new(),
                            variant: ctor,
                            payload,
                        },
                    });
                }
                if self.peek().kind == TokenKind::LParen {
                    let mut args = self.g_arg_list()?;
                    if name == "Some" && args.len() == 1 {
                        return Ok(GExpr {
                            line: tok.line,
                            kind: GExprKind::SomeVal(Box::new(args.remove(0))),
                        });
                    }
                    if name == "Ok" && args.len() == 1 {
                        return Ok(GExpr {
                            line: tok.line,
                            kind: GExprKind::OkVal(Box::new(args.remove(0))),
                        });
                    }
                    if name == "Err" && args.len() == 1 {
                        return Ok(GExpr {
                            line: tok.line,
                            kind: GExprKind::ErrVal(Box::new(args.remove(0))),
                        });
                    }
                    return Ok(GExpr {
                        line: tok.line,
                        kind: GExprKind::Call {
                            callee: name,
                            type_args: Vec::new(),
                            args,
                        },
                    });
                }
                if name == "None" {
                    return Ok(GExpr {
                        line: tok.line,
                        kind: GExprKind::NoneVal(None),
                    });
                }
                if self.is_struct_lit_brace() {
                    let fields = self.g_struct_lit_fields()?;
                    return Ok(GExpr {
                        line: tok.line,
                        kind: GExprKind::StructLit {
                            name,
                            type_args: Vec::new(),
                            fields,
                        },
                    });
                }
                Ok(GExpr {
                    line: tok.line,
                    kind: GExprKind::Var(name),
                })
            }
            _ => Err(self.err("expected expression")),
        }
    }
}
