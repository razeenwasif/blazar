//! Phase 3d parser for generalized resource-safe async control flow.

use super::*;
use crate::async_gen::*;
use crate::impl_trait::{AssignOp, BinOp};

impl Parser {
    /// Returns true when the module uses `async` WITHOUT Phase 1's hardcoded
    /// `StreamTurnRequest`/`read_sse`/`StreamError`/`yield_once` async fixtures.
    pub(super) fn is_async_gen_module(&self) -> bool {
        let mut saw_async = false;
        let mut saw_gen_marker = false;
        for t in &self.tokens {
            match &t.kind {
                TokenKind::KwAsync => saw_async = true,
                TokenKind::KwExtern => saw_gen_marker = true,
                TokenKind::Ident(n) if n == "join" || n == "race" => saw_gen_marker = true,
                TokenKind::KwDomain
                | TokenKind::KwArena
                | TokenKind::KwView
                | TokenKind::KwComptime => {
                    return false;
                }
                TokenKind::Ident(n)
                    if matches!(
                        n.as_str(),
                        "StreamTurnRequest"
                            | "read_sse"
                            | "abort_turn_nonblocking"
                            | "log_cancel"
                            | "StreamError"
                            | "yield_once"
                    ) =>
                {
                    return false;
                }
                _ => {}
            }
        }
        saw_async && saw_gen_marker
    }

    /// Parses `extern [async] fn name(p: T, ...) [-> Ret];`
    pub(super) fn ag_extern_fn(&mut self) -> Result<AgExternFn, Diagnostic> {
        let line = self.expect(TokenKind::KwExtern, "expected `extern`")?;
        let is_async = if self.peek().kind == TokenKind::KwAsync {
            self.advance();
            true
        } else {
            false
        };
        self.expect(TokenKind::KwFn, "expected `fn` after `extern`")?;
        let (name, _) = self.expect_ident("extern function name")?;
        self.expect(TokenKind::LParen, "expected `(`")?;
        let mut params = Vec::new();
        while self.peek().kind != TokenKind::RParen {
            let (pn, _) = self.expect_ident("parameter name")?;
            self.expect(TokenKind::Colon, "expected `:`")?;
            let pt = self.ag_type()?;
            params.push((pn, pt));
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RParen, "expected `)`")?;
        let ret = if self.peek().kind == TokenKind::Arrow {
            self.advance();
            self.ag_type()?
        } else {
            AgType::Unit
        };
        self.expect(TokenKind::Semi, "expected `;` after extern fn")?;
        Ok(AgExternFn {
            is_async,
            name,
            params,
            ret,
            line,
        })
    }

    /// Parses `linear struct Name { f: T, ... } impl Name { pub fn ctor(...) -> Self { Self { ... } } pub consume fn m(self, ...) { ... } }`
    pub(super) fn ag_linear_struct(&mut self) -> Result<AgLinearStruct, Diagnostic> {
        let line = self.expect(TokenKind::KwLinear, "expected `linear`")?;
        self.expect(TokenKind::KwStruct, "expected `struct` after `linear`")?;
        let (name, _) = self.expect_ident("linear struct name")?;
        self.expect(TokenKind::LBrace, "expected `{`")?;
        let mut fields = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::KwPub {
                self.advance();
            }
            let (fname, fline) = self.expect_ident("field name")?;
            self.expect(TokenKind::Colon, "expected `:`")?;
            let fty = self.ag_type()?;
            fields.push((fname, fty, fline));
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RBrace, "expected `}`")?;

        let mut ctors = Vec::new();
        let mut methods = Vec::new();
        if self.peek().kind == TokenKind::KwImpl
            && matches!(self.tokens.get(self.pos + 1).map(|t| &t.kind), Some(TokenKind::Ident(n)) if n == &name)
        {
            self.advance(); // impl
            self.advance(); // Name
            self.expect(TokenKind::LBrace, "expected `{` in linear impl")?;
            while self.peek().kind != TokenKind::RBrace {
                if self.peek().kind == TokenKind::KwPub {
                    self.advance();
                }
                if self.peek().kind == TokenKind::KwConsume {
                    let mline = self.advance().line;
                    self.expect(TokenKind::KwFn, "expected `fn` after `consume`")?;
                    let (mname, _) = self.expect_ident("consuming method name")?;
                    self.expect(TokenKind::LParen, "expected `(`")?;
                    self.expect(TokenKind::KwSelfValue, "expected `self`")?;
                    let mut params = Vec::new();
                    while self.peek().kind == TokenKind::Comma {
                        self.advance();
                        if self.peek().kind == TokenKind::RParen {
                            break;
                        }
                        let (pn, _) = self.expect_ident("param name")?;
                        self.expect(TokenKind::Colon, "expected `:`")?;
                        let pt = self.ag_type()?;
                        params.push((pn, pt));
                    }
                    self.expect(TokenKind::RParen, "expected `)`")?;
                    let ret = if self.peek().kind == TokenKind::Arrow {
                        self.advance();
                        self.ag_type()?
                    } else {
                        AgType::Unit
                    };
                    let body = self.ag_block()?;
                    methods.push(AgConsumeMethod {
                        name: mname,
                        params,
                        ret,
                        body,
                        line: mline,
                    });
                } else {
                    let cline = self.expect(TokenKind::KwFn, "expected `fn` constructor")?;
                    let (cname, _) = self.expect_ident("constructor name")?;
                    self.expect(TokenKind::LParen, "expected `(`")?;
                    let mut params = Vec::new();
                    while self.peek().kind != TokenKind::RParen {
                        let (pn, _) = self.expect_ident("param name")?;
                        self.expect(TokenKind::Colon, "expected `:`")?;
                        let pt = self.ag_type()?;
                        params.push((pn, pt));
                        if self.peek().kind == TokenKind::Comma {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    self.expect(TokenKind::RParen, "expected `)`")?;
                    self.expect(TokenKind::Arrow, "expected `-> Self`")?;
                    self.expect(TokenKind::KwSelfType, "expected `Self`")?;
                    self.expect(TokenKind::LBrace, "expected `{`")?;
                    self.expect(TokenKind::KwSelfType, "expected `Self { ... }`")?;
                    self.expect(TokenKind::LBrace, "expected `{`")?;
                    let mut field_inits = Vec::new();
                    while self.peek().kind != TokenKind::RBrace {
                        let (fnm, fline) = self.expect_ident("field name")?;
                        let val = if self.peek().kind == TokenKind::Colon {
                            self.advance();
                            self.ag_expr()?
                        } else {
                            AgExpr {
                                line: fline,
                                kind: AgExprKind::Var(fnm.clone()),
                            }
                        };
                        field_inits.push((fnm, val));
                        if self.peek().kind == TokenKind::Comma {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    self.expect(TokenKind::RBrace, "expected `}`")?;
                    self.expect(TokenKind::RBrace, "expected `}`")?;
                    ctors.push(AgCtor {
                        name: cname,
                        params,
                        field_inits,
                        line: cline,
                    });
                }
            }
            self.expect(TokenKind::RBrace, "expected `}`")?;
        }

        Ok(AgLinearStruct {
            name,
            fields,
            ctors,
            methods,
            line,
        })
    }

    /// Parses `impl LinearCancel for Name { consume fn cancel(self) { ... } }`
    pub(super) fn ag_cancel_impl(&mut self) -> Result<AgCancelImpl, Diagnostic> {
        let line = self.expect(TokenKind::KwImpl, "expected `impl`")?;
        let (tr, _) = self.expect_ident("`LinearCancel`")?;
        if tr != "LinearCancel" {
            return Err(Diagnostic::new(
                "E-PARSE",
                line,
                format!("expected `impl LinearCancel for ...`, got `{tr}`"),
            ));
        }
        self.expect(TokenKind::KwFor, "expected `for`")?;
        let (target, _) = self.expect_ident("linear type name")?;
        self.expect(TokenKind::LBrace, "expected `{`")?;
        if self.peek().kind == TokenKind::KwConsume {
            self.advance();
        }
        self.expect(TokenKind::KwFn, "expected `fn cancel(self)`")?;
        self.expect(TokenKind::KwCancel, "expected `cancel`")?;
        self.expect(TokenKind::LParen, "expected `(`")?;
        self.expect(TokenKind::KwSelfValue, "expected `self`")?;
        self.expect(TokenKind::RParen, "expected `)`")?;
        let body = self.ag_block()?;
        self.expect(TokenKind::RBrace, "expected `}`")?;
        Ok(AgCancelImpl { target, body, line })
    }

    pub(super) fn ag_fn(&mut self) -> Result<AgFn, Diagnostic> {
        let public = if self.peek().kind == TokenKind::KwPub {
            self.advance();
            true
        } else {
            false
        };
        let is_async = if self.peek().kind == TokenKind::KwAsync {
            self.advance();
            true
        } else {
            false
        };
        let line = self.expect(TokenKind::KwFn, "expected `fn`")?;
        let (name, _) = self.expect_ident("function name")?;
        self.expect(TokenKind::LParen, "expected `(`")?;
        let mut params = Vec::new();
        while self.peek().kind != TokenKind::RParen {
            let mutable = if self.peek().kind == TokenKind::KwMut {
                self.advance();
                true
            } else {
                false
            };
            let (pn, pline) = self.expect_ident("parameter name")?;
            self.expect(TokenKind::Colon, "expected `:`")?;
            let ty = self.ag_type()?;
            params.push(AgParam {
                mutable,
                name: pn,
                ty,
                line: pline,
            });
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RParen, "expected `)`")?;
        let ret = if self.peek().kind == TokenKind::Arrow {
            self.advance();
            self.ag_type()?
        } else {
            AgType::Unit
        };
        let body = self.ag_block()?;
        Ok(AgFn {
            public,
            is_async,
            name,
            params,
            ret,
            body,
            line,
        })
    }

    fn ag_type(&mut self) -> Result<AgType, Diagnostic> {
        match self.peek().kind.clone() {
            TokenKind::LParen => {
                self.advance();
                if self.peek().kind == TokenKind::RParen {
                    self.advance();
                    return Ok(AgType::Unit);
                }
                let mut elems = Vec::new();
                loop {
                    elems.push(self.ag_type()?);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                        if self.peek().kind == TokenKind::RParen {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                self.expect(TokenKind::RParen, "expected `)`")?;
                Ok(AgType::Tuple(elems))
            }
            TokenKind::Amp => {
                self.advance();
                let (w, l) = self.expect_ident("str")?;
                if w != "str" {
                    return Err(Diagnostic::new("E-PARSE", l, "expected `&str`"));
                }
                Ok(AgType::Str)
            }
            TokenKind::Ident(name) => {
                self.advance();
                match name.as_str() {
                    "u64" => Ok(AgType::U64),
                    "i64" => Ok(AgType::I64),
                    "bool" => Ok(AgType::Bool),
                    "String" => Ok(AgType::String),
                    _ => Ok(AgType::Linear(name)),
                }
            }
            _ => Err(self.err("expected type")),
        }
    }

    fn ag_block(&mut self) -> Result<AgBlock, Diagnostic> {
        self.expect(TokenKind::LBrace, "expected `{`")?;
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
                        Some(self.ag_type()?)
                    } else {
                        None
                    };
                    self.expect(TokenKind::Eq, "expected `=`")?;
                    let init = self.ag_expr()?;
                    let on_cancel = if self.peek().kind == TokenKind::KwOn {
                        self.advance();
                        self.expect(TokenKind::KwCancel, "expected `cancel` after `on`")?;
                        Some(self.ag_block()?)
                    } else {
                        None
                    };
                    self.expect(TokenKind::Semi, "expected `;` after `let`")?;
                    stmts.push(AgStmt {
                        line,
                        kind: AgStmtKind::Let {
                            mutable,
                            name,
                            ty,
                            init,
                            on_cancel,
                        },
                    });
                }
                TokenKind::KwCancel => {
                    let line = self.advance().line;
                    self.expect(TokenKind::LParen, "expected `(` after `cancel`")?;
                    let (target, _) = self.expect_ident("future variable")?;
                    self.expect(TokenKind::RParen, "expected `)`")?;
                    self.expect(TokenKind::Semi, "expected `;`")?;
                    stmts.push(AgStmt {
                        line,
                        kind: AgStmtKind::Cancel(target),
                    });
                }
                TokenKind::KwReturn => {
                    let line = self.advance().line;
                    let val = if self.peek().kind == TokenKind::Semi {
                        None
                    } else {
                        Some(self.ag_expr()?)
                    };
                    self.expect(TokenKind::Semi, "expected `;`")?;
                    stmts.push(AgStmt {
                        line,
                        kind: AgStmtKind::Return(val),
                    });
                }
                TokenKind::KwFor => {
                    let line = self.advance().line;
                    let (var, _) = self.expect_ident("loop variable")?;
                    self.expect(TokenKind::KwIn, "expected `in`")?;
                    let start = self.ag_expr()?;
                    self.expect(TokenKind::DotDot, "expected `..`")?;
                    let end = self.ag_expr()?;
                    let body = self.ag_block()?;
                    stmts.push(AgStmt {
                        line,
                        kind: AgStmtKind::ForRange {
                            var,
                            start,
                            end,
                            body,
                        },
                    });
                }
                TokenKind::KwIf => {
                    let line = self.advance().line;
                    let cond = self.ag_expr()?;
                    let then_branch = self.ag_block()?;
                    let else_branch = if self.peek().kind == TokenKind::KwElse {
                        self.advance();
                        Some(self.ag_block()?)
                    } else {
                        None
                    };
                    stmts.push(AgStmt {
                        line,
                        kind: AgStmtKind::If {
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
                    let value = self.ag_expr()?;
                    self.expect(TokenKind::Semi, "expected `;`")?;
                    stmts.push(AgStmt {
                        line,
                        kind: AgStmtKind::Assign { target, op, value },
                    });
                }
                _ => {
                    let line = self.peek().line;
                    let expr = self.ag_expr()?;
                    if self.peek().kind == TokenKind::Semi {
                        self.advance();
                        stmts.push(AgStmt {
                            line,
                            kind: AgStmtKind::Expr(expr),
                        });
                    } else if self.peek().kind == TokenKind::RBrace {
                        tail = Some(Box::new(expr));
                        break;
                    } else {
                        return Err(self.err("expected `;` or `}`"));
                    }
                }
            }
        }
        self.expect(TokenKind::RBrace, "expected `}`")?;
        Ok(AgBlock { stmts, tail })
    }

    fn ag_expr(&mut self) -> Result<AgExpr, Diagnostic> {
        self.ag_cmp()
    }

    fn ag_cmp(&mut self) -> Result<AgExpr, Diagnostic> {
        let mut left = self.ag_xor()?;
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
            let right = self.ag_xor()?;
            left = AgExpr {
                line,
                kind: AgExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn ag_xor(&mut self) -> Result<AgExpr, Diagnostic> {
        let mut left = self.ag_shift()?;
        while self.peek().kind == TokenKind::Caret {
            let line = self.advance().line;
            let right = self.ag_shift()?;
            left = AgExpr {
                line,
                kind: AgExprKind::BinOp {
                    op: BinOp::BitXor,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn ag_shift(&mut self) -> Result<AgExpr, Diagnostic> {
        let mut left = self.ag_add()?;
        while let Some(op) = self.peek_shift() {
            self.advance();
            let line = self.advance().line;
            let right = self.ag_add()?;
            left = AgExpr {
                line,
                kind: AgExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn ag_add(&mut self) -> Result<AgExpr, Diagnostic> {
        let mut left = self.ag_mul()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            let line = self.advance().line;
            let right = self.ag_mul()?;
            left = AgExpr {
                line,
                kind: AgExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn ag_mul(&mut self) -> Result<AgExpr, Diagnostic> {
        let mut left = self.ag_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Rem,
                _ => break,
            };
            let line = self.advance().line;
            let right = self.ag_unary()?;
            left = AgExpr {
                line,
                kind: AgExprKind::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
            };
        }
        Ok(left)
    }

    fn ag_unary(&mut self) -> Result<AgExpr, Diagnostic> {
        if self.peek().kind == TokenKind::Bang {
            let line = self.advance().line;
            let inner = self.ag_unary()?;
            return Ok(AgExpr {
                line,
                kind: AgExprKind::UnaryNot(Box::new(inner)),
            });
        }
        self.ag_postfix()
    }

    fn ag_postfix(&mut self) -> Result<AgExpr, Diagnostic> {
        let mut expr = self.ag_primary()?;
        while self.peek().kind == TokenKind::Dot {
            let line = self.advance().line;
            if self.peek().kind == TokenKind::KwAwait {
                self.advance();
                expr = AgExpr {
                    line,
                    kind: AgExprKind::Await(Box::new(expr)),
                };
            } else {
                let (member, _) = self.expect_ident("method or field name")?;
                if self.peek().kind == TokenKind::LParen {
                    let args = self.ag_args()?;
                    let AgExprKind::Var(recv) = expr.kind else {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            line,
                            "method receiver must be a variable",
                        ));
                    };
                    expr = AgExpr {
                        line,
                        kind: AgExprKind::MethodCall {
                            recv,
                            method: member,
                            args,
                        },
                    };
                } else {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        line,
                        "expected `.await` or method call",
                    ));
                }
            }
        }
        Ok(expr)
    }

    fn ag_args(&mut self) -> Result<Vec<AgExpr>, Diagnostic> {
        self.expect(TokenKind::LParen, "expected `(`")?;
        let mut args = Vec::new();
        while self.peek().kind != TokenKind::RParen {
            args.push(self.ag_expr()?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(TokenKind::RParen, "expected `)`")?;
        Ok(args)
    }

    fn ag_primary(&mut self) -> Result<AgExpr, Diagnostic> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Int(v) => {
                self.advance();
                Ok(AgExpr {
                    line: tok.line,
                    kind: AgExprKind::Int(v),
                })
            }
            TokenKind::KwTrue => {
                self.advance();
                Ok(AgExpr {
                    line: tok.line,
                    kind: AgExprKind::Bool(true),
                })
            }
            TokenKind::KwFalse => {
                self.advance();
                Ok(AgExpr {
                    line: tok.line,
                    kind: AgExprKind::Bool(false),
                })
            }
            TokenKind::Str(s) => {
                self.advance();
                Ok(AgExpr {
                    line: tok.line,
                    kind: AgExprKind::Str(s),
                })
            }
            TokenKind::KwSelfValue => {
                self.advance();
                self.expect(TokenKind::Dot, "expected `self.<field>`")?;
                let (field, _) = self.expect_ident("field name")?;
                Ok(AgExpr {
                    line: tok.line,
                    kind: AgExprKind::SelfField(field),
                })
            }
            TokenKind::LParen => {
                self.advance();
                if self.peek().kind == TokenKind::RParen {
                    self.advance();
                    return Ok(AgExpr {
                        line: tok.line,
                        kind: AgExprKind::Unit,
                    });
                }
                let first = self.ag_expr()?;
                if self.peek().kind == TokenKind::Comma {
                    let mut elems = vec![first];
                    while self.peek().kind == TokenKind::Comma {
                        self.advance();
                        if self.peek().kind == TokenKind::RParen {
                            break;
                        }
                        elems.push(self.ag_expr()?);
                    }
                    self.expect(TokenKind::RParen, "expected `)`")?;
                    Ok(AgExpr {
                        line: tok.line,
                        kind: AgExprKind::Tuple(elems),
                    })
                } else {
                    self.expect(TokenKind::RParen, "expected `)`")?;
                    Ok(first)
                }
            }
            TokenKind::Ident(name) => {
                self.advance();
                if self.peek().kind == TokenKind::ColonColon {
                    self.advance();
                    let (ctor, _) = self.expect_ident("constructor name")?;
                    let args = self.ag_args()?;
                    return Ok(AgExpr {
                        line: tok.line,
                        kind: AgExprKind::CtorCall {
                            ty: name,
                            ctor,
                            args,
                        },
                    });
                }
                if self.peek().kind == TokenKind::LParen {
                    let args = self.ag_args()?;
                    if name == "join" || name == "race" {
                        if args.len() != 2 {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                tok.line,
                                format!("`{name}` expects 2 future variables"),
                            ));
                        }
                        let (AgExprKind::Var(a), AgExprKind::Var(b)) =
                            (&args[0].kind, &args[1].kind)
                        else {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                tok.line,
                                format!("`{name}` arguments must be future variables"),
                            ));
                        };
                        return Ok(AgExpr {
                            line: tok.line,
                            kind: if name == "join" {
                                AgExprKind::Join(a.clone(), b.clone())
                            } else {
                                AgExprKind::Race(a.clone(), b.clone())
                            },
                        });
                    }
                    return Ok(AgExpr {
                        line: tok.line,
                        kind: AgExprKind::Call { callee: name, args },
                    });
                }
                Ok(AgExpr {
                    line: tok.line,
                    kind: AgExprKind::Var(name),
                })
            }
            _ => Err(self.err("expected expression")),
        }
    }
}
