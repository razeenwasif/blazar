//! Phase 3a parser for `impl Trait` via closures and general inline `impl Trait { ... }`.

use super::*;
use crate::impl_trait::*;

impl Parser {
    /// Returns true if the `trait` at `self.pos` is the exact legacy A09 `DeltaSink`
    /// shape (`on_delta` + `on_done`), preserving Phase 1 `tests/comptime.rs`.
    pub(super) fn is_legacy_sink_trait(&self) -> bool {
        // trait <Name> { fn on_delta ( ... ) ; fn on_done ( ... ) ; }
        let mut i = self.pos;
        if !matches!(
            self.tokens.get(i).map(|t| &t.kind),
            Some(TokenKind::KwTrait)
        ) {
            return false;
        }
        i += 1;
        if !matches!(
            self.tokens.get(i).map(|t| &t.kind),
            Some(TokenKind::Ident(_))
        ) {
            return false;
        }
        i += 1;
        if !matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::LBrace)) {
            return false;
        }
        let mut depth = 0usize;
        let mut saw_delta = false;
        let mut saw_done = false;
        let mut fn_count = 0usize;
        while let Some(tok) = self.tokens.get(i) {
            match &tok.kind {
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        break;
                    }
                }
                TokenKind::KwFn => {
                    fn_count += 1;
                    if let Some(Token {
                        kind: TokenKind::Ident(m),
                        ..
                    }) = self.tokens.get(i + 1)
                    {
                        if m == "on_delta" {
                            saw_delta = true;
                        } else if m == "on_done" {
                            saw_done = true;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
        saw_delta && saw_done && fn_count == 2
    }

    /// Returns true if the `fn` at `self.pos` is a legacy Phase 1 A09 inline-sink function
    /// (has `comptime` in body or takes a `&[&str]` slice parameter).
    pub(super) fn is_legacy_sink_fn(&self) -> bool {
        let mut i = self.pos;
        let mut in_sig = true;
        let mut depth = 0usize;
        while let Some(tok) = self.tokens.get(i) {
            if in_sig {
                if tok.kind == TokenKind::LBrace {
                    in_sig = false;
                    depth = 1;
                    i += 1;
                    continue;
                }
                // Check for `&[&str]` in signature
                if tok.kind == TokenKind::Amp
                    && matches!(
                        self.tokens.get(i + 1).map(|t| &t.kind),
                        Some(TokenKind::LBracket)
                    )
                    && matches!(
                        self.tokens.get(i + 2).map(|t| &t.kind),
                        Some(TokenKind::Amp)
                    )
                    && matches!(
                        self.tokens.get(i + 3).map(|t| &t.kind),
                        Some(TokenKind::Ident(s)) if s == "str"
                    )
                {
                    return true;
                }
            } else {
                match tok.kind {
                    TokenKind::LBrace => depth += 1,
                    TokenKind::RBrace => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    TokenKind::KwComptime => return true,
                    _ => {}
                }
            }
            if tok.kind == TokenKind::Eof {
                break;
            }
            i += 1;
        }
        false
    }

    /// Returns true if the `fn` at `self.pos` belongs to the Phase 3a `impl Trait` slice.
    pub(super) fn is_impl_trait_fn(
        &self,
        impl_traits: &ImplTraitProgram,
        _owners: &HashSet<String>,
    ) -> bool {
        let mut i = self.pos;
        let mut in_sig = true;
        let mut depth = 0usize;
        let mut has_it_syntax = false;
        let mut has_legacy_syntax = false;

        while let Some(tok) = self.tokens.get(i) {
            if in_sig {
                match &tok.kind {
                    TokenKind::LBrace => {
                        in_sig = false;
                        depth = 1;
                    }
                    TokenKind::KwImpl => has_it_syntax = true,
                    TokenKind::KwView | TokenKind::KwDomain | TokenKind::KwArena => {
                        has_legacy_syntax = true;
                    }
                    TokenKind::Ident(n)
                        if matches!(n.as_str(), "Cell" | "Result" | "Arena" | "Key")
                            && matches!(
                                self.tokens.get(i + 1).map(|t| &t.kind),
                                Some(TokenKind::LAngle)
                            ) =>
                    {
                        has_legacy_syntax = true;
                    }
                    TokenKind::Eof => break,
                    _ => {}
                }
            } else {
                match &tok.kind {
                    TokenKind::LBrace => depth += 1,
                    TokenKind::RBrace => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    TokenKind::KwImpl | TokenKind::Pipe | TokenKind::KwMove => {
                        has_it_syntax = true;
                    }
                    TokenKind::OrOr
                        if matches!(
                            self.tokens.get(i.saturating_sub(1)).map(|t| &t.kind),
                            Some(
                                TokenKind::KwMove
                                    | TokenKind::Eq
                                    | TokenKind::LParen
                                    | TokenKind::Comma
                                    | TokenKind::KwReturn
                                    | TokenKind::LBrace
                            )
                        ) =>
                    {
                        has_it_syntax = true;
                    }
                    TokenKind::KwDomain
                    | TokenKind::KwArena
                    | TokenKind::KwTether
                    | TokenKind::KwOn => {
                        has_legacy_syntax = true;
                    }
                    TokenKind::Ident(n) if n == "fetch_response" => {
                        has_legacy_syntax = true;
                    }
                    TokenKind::Eof => break,
                    _ => {}
                }
            }
            i += 1;
        }

        if has_it_syntax {
            return true;
        }
        if has_legacy_syntax {
            return false;
        }
        // If this module already uses Phase 3a traits/functions, or later items do,
        // plain helper functions (e.g. `pub fn run() -> u64`) belong to Phase 3a too.
        !impl_traits.is_empty()
            || self.tokens[self.pos..]
                .iter()
                .any(|t| matches!(t.kind, TokenKind::Pipe | TokenKind::KwMove))
    }

    /// Parses `[linear] trait Name { ... }`.
    pub(super) fn it_trait_def(&mut self) -> Result<ItTraitDef, Diagnostic> {
        let mut line = self.peek().line;
        let is_linear = if self.peek().kind == TokenKind::KwLinear {
            line = self.advance().line;
            true
        } else {
            false
        };
        let trait_line = self.expect(TokenKind::KwTrait, "expected `trait`")?;
        if line == 0 {
            line = trait_line;
        }
        let (name, _) = self.expect_ident("trait name")?;
        self.expect(TokenKind::LBrace, "expected `{` after trait name")?;
        let mut methods = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in trait body"));
            }
            methods.push(self.it_method_sig()?);
            self.expect(TokenKind::Semi, "expected `;` after trait method signature")?;
        }
        self.expect(TokenKind::RBrace, "expected `}` to close trait")?;
        Ok(ItTraitDef {
            name,
            is_linear,
            methods,
            line,
        })
    }

    fn it_method_sig(&mut self) -> Result<ItMethodSig, Diagnostic> {
        let is_consume = if self.peek().kind == TokenKind::KwConsume {
            self.advance();
            true
        } else {
            false
        };
        let line = self.expect(TokenKind::KwFn, "expected `fn` in trait method")?;
        let (name, _) = self.expect_ident("method name")?;
        self.expect(TokenKind::LParen, "expected `(` after method name")?;
        let self_mode = self.it_self_param(is_consume)?;
        let mut params = Vec::new();
        while self.peek().kind == TokenKind::Comma {
            self.advance();
            if self.peek().kind == TokenKind::RParen {
                break;
            }
            let (pname, _) = self.expect_ident("method parameter name")?;
            self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
            let pty = self.it_type()?;
            params.push((pname, pty));
        }
        self.expect(TokenKind::RParen, "expected `)` after method parameters")?;
        let ret = if self.peek().kind == TokenKind::Arrow {
            self.advance();
            self.it_type()?
        } else {
            ItType::Unit
        };
        Ok(ItMethodSig {
            name,
            self_mode,
            params,
            ret,
            line,
        })
    }

    fn it_self_param(&mut self, is_consume: bool) -> Result<SelfMode, Diagnostic> {
        if self.peek().kind == TokenKind::Amp {
            self.advance();
            if self.peek().kind == TokenKind::KwMut {
                self.advance();
                self.expect(TokenKind::KwSelfValue, "expected `self` after `&mut`")?;
                if is_consume {
                    return Err(self.err("`consume fn` must take `self` by value, not `&mut self`"));
                }
                Ok(SelfMode::MutRef)
            } else {
                self.expect(TokenKind::KwSelfValue, "expected `self` after `&`")?;
                if is_consume {
                    return Err(self.err("`consume fn` must take `self` by value, not `&self`"));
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

    pub(super) fn it_type(&mut self) -> Result<ItType, Diagnostic> {
        match self.peek().kind.clone() {
            TokenKind::KwImpl => {
                self.advance();
                let bound = self.it_bound()?;
                Ok(ItType::ImplTrait(bound))
            }
            TokenKind::LParen => {
                self.advance();
                if self.peek().kind == TokenKind::RParen {
                    self.advance();
                    return Ok(ItType::Unit);
                }
                let mut elems = Vec::new();
                loop {
                    elems.push(self.it_type()?);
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
                Ok(ItType::Tuple(elems))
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
                Ok(ItType::Str)
            }
            TokenKind::Ident(name) => {
                self.advance();
                Ok(match name.as_str() {
                    "u64" => ItType::U64,
                    "i64" => ItType::I64,
                    "bool" => ItType::Bool,
                    "String" => ItType::String,
                    _ => ItType::Linear(name),
                })
            }
            _ => Err(self.err("expected type")),
        }
    }

    fn it_bound(&mut self) -> Result<ItBound, Diagnostic> {
        let (name, _) = self.expect_ident("trait name after `impl`")?;
        let fn_kind = match name.as_str() {
            "Fn" => Some(FnKind::Fn),
            "FnMut" => Some(FnKind::FnMut),
            "FnOnce" => Some(FnKind::FnOnce),
            _ => None,
        };
        if let Some(kind) = fn_kind {
            self.expect(TokenKind::LParen, "expected `(` after closure trait name")?;
            let mut params = Vec::new();
            while self.peek().kind != TokenKind::RParen {
                params.push(self.it_type()?);
                if self.peek().kind == TokenKind::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
            self.expect(TokenKind::RParen, "expected `)` after closure trait params")?;
            let ret = if self.peek().kind == TokenKind::Arrow {
                self.advance();
                self.it_type()?
            } else {
                ItType::Unit
            };
            Ok(ItBound::Fn {
                kind,
                params,
                ret: Box::new(ret),
            })
        } else {
            Ok(ItBound::Named(name))
        }
    }

    pub(super) fn it_fn(&mut self) -> Result<ItFn, Diagnostic> {
        let public = if self.peek().kind == TokenKind::KwPub {
            self.advance();
            true
        } else {
            false
        };
        let line = self.expect(TokenKind::KwFn, "expected `fn`")?;
        let (name, _) = self.expect_ident("function name")?;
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
            let ty = self.it_type()?;
            params.push(ItParam {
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
        self.expect(TokenKind::RParen, "expected `)` after function parameters")?;
        let ret = if self.peek().kind == TokenKind::Arrow {
            self.advance();
            self.it_type()?
        } else {
            ItType::Unit
        };
        let body = self.it_block()?;
        Ok(ItFn {
            public,
            name,
            params,
            ret,
            body,
            line,
        })
    }

    fn it_block(&mut self) -> Result<ItBlock, Diagnostic> {
        self.expect(TokenKind::LBrace, "expected `{` to start block")?;
        let mut stmts = Vec::new();
        let mut tail = None;

        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in block"));
            }
            match self.peek().kind {
                TokenKind::KwLet => {
                    let line = self.advance().line;
                    let mutable = if self.peek().kind == TokenKind::KwMut {
                        self.advance();
                        true
                    } else {
                        false
                    };
                    let (name, _) = self.expect_ident("local variable name")?;
                    let ty = if self.peek().kind == TokenKind::Colon {
                        self.advance();
                        Some(self.it_type()?)
                    } else {
                        None
                    };
                    self.expect(TokenKind::Eq, "expected `=` in `let` binding")?;
                    let init = self.it_expr()?;
                    self.expect(TokenKind::Semi, "expected `;` after `let` binding")?;
                    stmts.push(ItStmt {
                        line,
                        kind: ItStmtKind::Let {
                            mutable,
                            name,
                            ty,
                            init,
                        },
                    });
                }
                TokenKind::KwReturn => {
                    let line = self.advance().line;
                    let value = if self.peek().kind == TokenKind::Semi {
                        None
                    } else {
                        Some(self.it_expr()?)
                    };
                    self.expect(TokenKind::Semi, "expected `;` after `return`")?;
                    stmts.push(ItStmt {
                        line,
                        kind: ItStmtKind::Return(value),
                    });
                }
                TokenKind::KwFor => {
                    let line = self.advance().line;
                    let (var, _) = self.expect_ident("loop variable")?;
                    self.expect(TokenKind::KwIn, "expected `in` after loop variable")?;
                    let start = self.it_expr()?;
                    self.expect(TokenKind::DotDot, "expected `..` in range loop")?;
                    let end = self.it_expr()?;
                    let body = self.it_block()?;
                    stmts.push(ItStmt {
                        line,
                        kind: ItStmtKind::ForRange {
                            var,
                            start,
                            end,
                            body,
                        },
                    });
                }
                TokenKind::KwIf => {
                    let line = self.peek().line;
                    let (cond, then_branch, else_branch) = self.it_if_parts()?;
                    if self.peek().kind == TokenKind::RBrace {
                        tail = Some(Box::new(ItExpr {
                            line,
                            kind: ItExprKind::If {
                                cond: Box::new(cond),
                                then_branch,
                                else_branch,
                            },
                        }));
                        break;
                    }
                    if self.peek().kind == TokenKind::Semi {
                        self.advance();
                    }
                    stmts.push(ItStmt {
                        line,
                        kind: ItStmtKind::If {
                            cond,
                            then_branch,
                            else_branch,
                        },
                    });
                }
                TokenKind::Ident(_)
                    if matches!(
                        self.tokens.get(self.pos + 1).map(|t| &t.kind),
                        Some(TokenKind::Eq | TokenKind::PlusEq | TokenKind::MinusEq)
                    ) =>
                {
                    let (target, line) = self.expect_ident("assignment target")?;
                    let op = match self.advance().kind {
                        TokenKind::Eq => AssignOp::Set,
                        TokenKind::PlusEq => AssignOp::AddAssign,
                        TokenKind::MinusEq => AssignOp::SubAssign,
                        _ => unreachable!(),
                    };
                    let value = self.it_expr()?;
                    self.expect(TokenKind::Semi, "expected `;` after assignment")?;
                    stmts.push(ItStmt {
                        line,
                        kind: ItStmtKind::Assign { target, op, value },
                    });
                }
                _ => {
                    let line = self.peek().line;
                    let expr = self.it_expr()?;
                    if self.peek().kind == TokenKind::Semi {
                        self.advance();
                        stmts.push(ItStmt {
                            line,
                            kind: ItStmtKind::Expr(expr),
                        });
                    } else if self.peek().kind == TokenKind::RBrace {
                        tail = Some(Box::new(expr));
                        break;
                    } else {
                        return Err(self.err("expected `;` or `}` after expression"));
                    }
                }
            }
        }

        self.expect(TokenKind::RBrace, "expected `}` to close block")?;
        Ok(ItBlock { stmts, tail })
    }

    fn it_if_parts(&mut self) -> Result<(ItExpr, ItBlock, Option<ItBlock>), Diagnostic> {
        self.expect(TokenKind::KwIf, "expected `if`")?;
        let cond = self.it_expr()?;
        let then_branch = self.it_block()?;
        let else_branch = if self.peek().kind == TokenKind::KwElse {
            self.advance();
            if self.peek().kind == TokenKind::KwIf {
                let line = self.peek().line;
                let (c2, t2, e2) = self.it_if_parts()?;
                Some(ItBlock {
                    stmts: Vec::new(),
                    tail: Some(Box::new(ItExpr {
                        line,
                        kind: ItExprKind::If {
                            cond: Box::new(c2),
                            then_branch: t2,
                            else_branch: e2,
                        },
                    })),
                })
            } else {
                Some(self.it_block()?)
            }
        } else {
            None
        };
        Ok((cond, then_branch, else_branch))
    }

    fn it_expr(&mut self) -> Result<ItExpr, Diagnostic> {
        // Closures and inline impls at expression root
        match self.peek().kind {
            TokenKind::KwMove => {
                if matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(TokenKind::Pipe | TokenKind::OrOr)
                ) {
                    return self.it_closure();
                }
                if matches!(
                    self.tokens.get(self.pos + 1).map(|t| &t.kind),
                    Some(TokenKind::KwImpl)
                ) {
                    return self.it_inline_impl();
                }
                return Err(self.err("expected closure `|...|` or `impl Trait` after `move`"));
            }
            TokenKind::Pipe | TokenKind::OrOr => return self.it_closure(),
            TokenKind::KwImpl => return self.it_inline_impl(),
            TokenKind::KwIf => {
                let line = self.peek().line;
                let (cond, then_branch, else_branch) = self.it_if_parts()?;
                return Ok(ItExpr {
                    line,
                    kind: ItExprKind::If {
                        cond: Box::new(cond),
                        then_branch,
                        else_branch,
                    },
                });
            }
            _ => {}
        }
        self.it_cmp()
    }

    fn it_closure(&mut self) -> Result<ItExpr, Diagnostic> {
        let line = self.peek().line;
        let is_move = if self.peek().kind == TokenKind::KwMove {
            self.advance();
            true
        } else {
            false
        };
        let mut params = Vec::new();
        if self.peek().kind == TokenKind::OrOr {
            self.advance();
        } else {
            self.expect(TokenKind::Pipe, "expected `|` to start closure parameters")?;
            while self.peek().kind != TokenKind::Pipe {
                let (pname, _) = self.expect_ident("closure parameter name")?;
                let pty = if self.peek().kind == TokenKind::Colon {
                    self.advance();
                    Some(self.it_type()?)
                } else {
                    None
                };
                params.push((pname, pty));
                if self.peek().kind == TokenKind::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
            self.expect(TokenKind::Pipe, "expected `|` to close closure parameters")?;
        }
        let ret = if self.peek().kind == TokenKind::Arrow {
            self.advance();
            Some(self.it_type()?)
        } else {
            None
        };
        let body = if self.peek().kind == TokenKind::LBrace {
            self.it_block()?
        } else {
            let expr = self.it_expr()?;
            ItBlock {
                stmts: Vec::new(),
                tail: Some(Box::new(expr)),
            }
        };
        let site_id = self.alloc_site_id();
        Ok(ItExpr {
            line,
            kind: ItExprKind::Closure {
                site_id,
                is_move,
                params,
                ret,
                body,
            },
        })
    }

    fn it_inline_impl(&mut self) -> Result<ItExpr, Diagnostic> {
        let line = self.peek().line;
        let is_move = if self.peek().kind == TokenKind::KwMove {
            self.advance();
            true
        } else {
            false
        };
        self.expect(TokenKind::KwImpl, "expected `impl`")?;
        let (trait_name, _) = self.expect_ident("trait name after `impl`")?;
        self.expect(TokenKind::LBrace, "expected `{` after `impl Trait`")?;
        let mut methods = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in inline `impl` body"));
            }
            let sig = self.it_method_sig()?;
            let body = self.it_block()?;
            methods.push(InlineMethod {
                name: sig.name,
                self_mode: sig.self_mode,
                params: sig.params,
                ret: sig.ret,
                body,
                line: sig.line,
            });
        }
        self.expect(TokenKind::RBrace, "expected `}` to close inline `impl`")?;
        let site_id = self.alloc_site_id();
        Ok(ItExpr {
            line,
            kind: ItExprKind::InlineImpl {
                site_id,
                is_move,
                trait_name,
                methods,
            },
        })
    }

    fn it_cmp(&mut self) -> Result<ItExpr, Diagnostic> {
        let mut left = self.it_xor()?;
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
            let right = self.it_xor()?;
            left = ItExpr {
                line,
                kind: ItExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn it_xor(&mut self) -> Result<ItExpr, Diagnostic> {
        let mut left = self.it_shift()?;
        while self.peek().kind == TokenKind::Caret {
            let line = self.advance().line;
            let right = self.it_shift()?;
            left = ItExpr {
                line,
                kind: ItExprKind::BinOp {
                    op: BinOp::BitXor,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn it_shift(&mut self) -> Result<ItExpr, Diagnostic> {
        let mut left = self.it_add()?;
        while let Some(op) = self.peek_shift() {
            self.advance();
            let line = self.advance().line;
            let right = self.it_add()?;
            left = ItExpr {
                line,
                kind: ItExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn it_add(&mut self) -> Result<ItExpr, Diagnostic> {
        let mut left = self.it_mul()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            let line = self.advance().line;
            let right = self.it_mul()?;
            left = ItExpr {
                line,
                kind: ItExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn it_mul(&mut self) -> Result<ItExpr, Diagnostic> {
        let mut left = self.it_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Rem,
                _ => break,
            };
            let line = self.advance().line;
            let right = self.it_unary()?;
            left = ItExpr {
                line,
                kind: ItExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn it_unary(&mut self) -> Result<ItExpr, Diagnostic> {
        if self.peek().kind == TokenKind::Bang {
            let line = self.advance().line;
            let inner = self.it_unary()?;
            return Ok(ItExpr {
                line,
                kind: ItExprKind::UnaryNot(Box::new(inner)),
            });
        }
        self.it_primary()
    }

    fn it_arg_list(&mut self) -> Result<Vec<ItExpr>, Diagnostic> {
        self.expect(TokenKind::LParen, "expected `(` for argument list")?;
        let mut args = Vec::new();
        while self.peek().kind != TokenKind::RParen {
            args.push(self.it_expr()?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RParen, "expected `)` after arguments")?;
        Ok(args)
    }

    fn it_primary(&mut self) -> Result<ItExpr, Diagnostic> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Int(v) => {
                self.advance();
                Ok(ItExpr {
                    line: tok.line,
                    kind: ItExprKind::Int(v),
                })
            }
            TokenKind::KwTrue => {
                self.advance();
                Ok(ItExpr {
                    line: tok.line,
                    kind: ItExprKind::Bool(true),
                })
            }
            TokenKind::KwFalse => {
                self.advance();
                Ok(ItExpr {
                    line: tok.line,
                    kind: ItExprKind::Bool(false),
                })
            }
            TokenKind::Str(s) => {
                self.advance();
                Ok(ItExpr {
                    line: tok.line,
                    kind: ItExprKind::Str(s),
                })
            }
            TokenKind::LParen => {
                self.advance();
                if self.peek().kind == TokenKind::RParen {
                    self.advance();
                    return Ok(ItExpr {
                        line: tok.line,
                        kind: ItExprKind::Unit,
                    });
                }
                let first = self.it_expr()?;
                if self.peek().kind == TokenKind::Comma {
                    let mut elems = vec![first];
                    while self.peek().kind == TokenKind::Comma {
                        self.advance();
                        if self.peek().kind == TokenKind::RParen {
                            break;
                        }
                        elems.push(self.it_expr()?);
                    }
                    self.expect(TokenKind::RParen, "expected `)` closing tuple")?;
                    Ok(ItExpr {
                        line: tok.line,
                        kind: ItExprKind::Tuple(elems),
                    })
                } else {
                    self.expect(TokenKind::RParen, "expected `)` closing parenthesized expr")?;
                    Ok(first)
                }
            }
            TokenKind::Ident(name) => {
                self.advance();
                if self.peek().kind == TokenKind::ColonColon {
                    self.advance();
                    let (ctor, _) = self.expect_ident("associated function name")?;
                    let args = self.it_arg_list()?;
                    if name == "String" && ctor == "new" && args.is_empty() {
                        return Ok(ItExpr {
                            line: tok.line,
                            kind: ItExprKind::StringNew,
                        });
                    }
                    if name == "String" && ctor == "from" && args.len() == 1 {
                        if let ItExprKind::Str(s) = &args[0].kind {
                            return Ok(ItExpr {
                                line: tok.line,
                                kind: ItExprKind::StringFrom(s.clone()),
                            });
                        }
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            tok.line,
                            "String::from expects a string literal",
                        ));
                    }
                    if args.len() == 1 {
                        return Ok(ItExpr {
                            line: tok.line,
                            kind: ItExprKind::LinearNew {
                                ty: name,
                                ctor,
                                arg: Box::new(args.into_iter().next().unwrap()),
                            },
                        });
                    }
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        tok.line,
                        format!("unsupported associated call `{name}::{ctor}`"),
                    ));
                }
                if self.peek().kind == TokenKind::LParen {
                    let args = self.it_arg_list()?;
                    return Ok(ItExpr {
                        line: tok.line,
                        kind: ItExprKind::Call { callee: name, args },
                    });
                }
                if self.peek().kind == TokenKind::Dot {
                    self.advance();
                    let (method, _) = self.expect_ident("method name")?;
                    let args = self.it_arg_list()?;
                    return Ok(ItExpr {
                        line: tok.line,
                        kind: ItExprKind::MethodCall {
                            recv: name,
                            method,
                            args,
                        },
                    });
                }
                Ok(ItExpr {
                    line: tok.line,
                    kind: ItExprKind::Var(name),
                })
            }
            _ => Err(self.err("expected expression")),
        }
    }
}
