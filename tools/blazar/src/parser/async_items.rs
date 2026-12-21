//! Cancellation-safe async functions, `LinearCancel` trait, and `LinearCancel` impls.
use super::*;
use TokenKind::*;

const MAX_ASYNC_DEPTH: usize = 32;

impl Parser {
    fn async_fixed(&mut self, name: &str) -> Result<(), Diagnostic> {
        let (got, line) = self.expect_ident(name)?;
        if got != name {
            return Err(Diagnostic::new(
                "E-PARSE",
                line,
                format!("expected `{name}`, got `{got}`"),
            ));
        }
        Ok(())
    }

    pub(super) fn cancel_trait(&mut self) -> Result<(), Diagnostic> {
        self.expect(KwLinear, "expected `linear`")?;
        self.expect(KwTrait, "expected `trait`")?;
        self.async_fixed("LinearCancel")?;
        self.expect(LBrace, "expected `{`")?;
        self.expect(KwConsume, "expected `consume`")?;
        self.expect(KwFn, "expected `fn`")?;
        self.expect(KwCancel, "expected `cancel`")?;
        self.expect(LParen, "expected `(`")?;
        self.expect(KwSelfValue, "expected `self`")?;
        self.expect(RParen, "expected `)`")?;
        self.expect(Semi, "expected `;`")?;
        self.expect(RBrace, "expected `}`")?;
        Ok(())
    }

    pub(super) fn cancel_impl(&mut self) -> Result<(String, String, usize), Diagnostic> {
        let line = self.expect(KwImpl, "expected `impl`")?;
        self.async_fixed("LinearCancel")?;
        self.expect(KwFor, "expected `for`")?;
        let (ty, _) = self.expect_ident("type name")?;
        self.expect(LBrace, "expected `{`")?;
        self.expect(KwConsume, "expected `consume`")?;
        self.expect(KwFn, "expected `fn`")?;
        self.expect(KwCancel, "expected `cancel`")?;
        self.expect(LParen, "expected `(`")?;
        self.expect(KwSelfValue, "expected `self`")?;
        self.expect(RParen, "expected `)`")?;
        self.expect(LBrace, "expected `{`")?;
        self.async_fixed("abort_turn_nonblocking")?;
        self.expect(LParen, "expected `(`")?;
        self.expect(KwSelfValue, "expected `self`")?;
        self.expect(Dot, "expected `.`")?;
        let (field, _) = self.expect_ident("field name")?;
        self.expect(RParen, "expected `)`")?;
        self.expect(Semi, "expected `;`")?;
        self.expect(RBrace, "expected `}`")?;
        self.expect(RBrace, "expected `}`")?;
        Ok((ty, field, line))
    }

    pub(super) fn async_fn(&mut self) -> Result<AsyncFn, Diagnostic> {
        let public = self.peek().kind == KwPub;
        if public {
            self.advance();
        }
        let line = self.expect(KwAsync, "expected `async`")?;
        self.expect(KwFn, "expected `fn`")?;
        let (name, _) = self.expect_ident("function name")?;
        self.expect(LParen, "expected `(`")?;

        let mut params = Vec::new();
        while self.peek().kind != RParen {
            let (local, _) = self.expect_ident("parameter name")?;
            self.expect(Colon, "expected `:`")?;
            let ty = if self.peek().kind == Amp {
                self.advance();
                self.async_fixed("str")?;
                "&str".to_string()
            } else {
                let (ident, _) = self.expect_ident("parameter type")?;
                if self.peek().kind == LAngle {
                    return Err(self.err("unsupported generic parameter type in async fn"));
                }
                ident
            };
            params.push((local, ty));
            if self.peek().kind == Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(RParen, "expected `)`")?;

        let result = if self.peek().kind == Arrow {
            self.advance();
            self.async_fixed("Result")?;
            self.expect(LAngle, "expected `<`")?;
            self.async_fixed("String")?;
            self.expect(Comma, "expected `,`")?;
            self.async_fixed("StreamError")?;
            self.expect(RAngle, "expected `>`")?;
            true
        } else {
            false
        };

        let body = self.async_block(0, false)?;
        Ok(AsyncFn {
            name,
            public,
            line,
            params,
            result,
            body,
        })
    }

    fn async_block(
        &mut self,
        depth: usize,
        in_handler: bool,
    ) -> Result<Vec<AsyncStmt>, Diagnostic> {
        let open_line = self.expect(LBrace, "expected `{`")?;
        if depth > MAX_ASYNC_DEPTH {
            return Err(Diagnostic::new(
                "E-PARSE",
                open_line,
                format!("async nesting exceeds maximum depth of {MAX_ASYNC_DEPTH}"),
            ));
        }

        let mut stmts = Vec::new();
        while self.peek().kind != RBrace {
            if self.peek().kind == Eof {
                return Err(self.err("unexpected end of file in async block"));
            }
            if in_handler
                && self.tokens[self.pos..]
                    .iter()
                    .take_while(|t| !matches!(t.kind, Semi | RBrace))
                    .any(|t| matches!(t.kind, Question | KwAwait))
            {
                return Err(Diagnostic::new(
                    "E-CANCEL-002",
                    self.peek().line,
                    "cancellation cannot suspend or propagate errors",
                ));
            }
            let explicit = self.peek().kind == KwReturn;
            let stmt = self.parse_async_stmt(depth, in_handler)?;
            if depth > 0 && !explicit && matches!(stmt.kind, AsyncKind::Ok(_) | AsyncKind::Err(_)) {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    stmt.line,
                    "nested exits require explicit return",
                ));
            }
            stmts.push(stmt);
        }
        self.expect(RBrace, "expected `}` to close async block")?;
        Ok(stmts)
    }

    fn parse_async_stmt(
        &mut self,
        depth: usize,
        in_handler: bool,
    ) -> Result<AsyncStmt, Diagnostic> {
        if in_handler
            && matches!(
                self.peek().kind,
                KwIf | KwLoop | KwBreak | KwContinue | KwReturn
            )
        {
            return Err(Diagnostic::new(
                "E-CANCEL-002",
                self.peek().line,
                "cancellation handler must be straight-line synchronous code",
            ));
        }
        match &self.peek().kind {
            KwLet => self.parse_async_let(depth, in_handler),
            KwCancel => {
                let line = self.advance().line;
                self.expect(LParen, "expected `(` after `cancel`")?;
                let (var, _) = self.expect_ident("future variable")?;
                self.expect(RParen, "expected `)` after `cancel` argument")?;
                self.expect(Semi, "expected `;` after `cancel(...)`")?;
                Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::Cancel(var),
                })
            }
            KwIf => {
                let line = self.advance().line;
                let (flag, _) = self.expect_ident("condition variable")?;
                let yes = self.async_block(depth + 1, in_handler)?;
                let no = if self.peek().kind == KwElse {
                    self.advance();
                    self.async_block(depth + 1, in_handler)?
                } else {
                    Vec::new()
                };
                Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::If(flag, yes, no),
                })
            }
            KwLoop => {
                let line = self.advance().line;
                let body = self.async_block(depth + 1, in_handler)?;
                Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::Loop(body),
                })
            }
            KwBreak => {
                let line = self.advance().line;
                self.expect(Semi, "expected `;` after `break`")?;
                Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::Break,
                })
            }
            KwContinue => {
                let line = self.advance().line;
                self.expect(Semi, "expected `;` after `continue`")?;
                Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::Continue,
                })
            }
            KwReturn => self.parse_async_return(),
            Ident(_) => self.parse_async_ident_stmt(),
            _ => Err(self.err("unexpected token in async block")),
        }
    }

    fn parse_async_let(&mut self, depth: usize, in_handler: bool) -> Result<AsyncStmt, Diagnostic> {
        let line = self.expect(KwLet, "expected `let`")?;

        if self.peek().kind == Underscore {
            self.advance();
            self.expect(Eq, "expected `=` after `_`")?;
            let (name, _) = self.expect_ident("function name")?;
            if self.peek().kind == Semi {
                self.advance();
                return Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::Discard(name),
                });
            }
            self.parse_async_call_args()?;
            self.expect(Semi, "expected `;` after `let _` statement")?;
            return Err(Diagnostic::new(
                "E-CANCEL-003",
                line,
                "unawaited linear future cannot be discarded with `let _`",
            ));
        }

        let (local, _) = self.expect_ident("variable name")?;
        self.expect(Eq, "expected `=` after variable name")?;

        let (ident, _) = self.expect_ident("expression")?;
        if self.peek().kind == ColonColon {
            self.advance();
            self.async_fixed("begin")?;
            self.expect(LParen, "expected `(` after `begin`")?;
            let id = match &self.peek().kind {
                Int(n) => {
                    let val = n.to_string();
                    self.advance();
                    val
                }
                Ident(_) => self.expect_ident("variable name")?.0,
                _ => {
                    return Err(self.err("expected integer literal or variable in `begin(...)`"));
                }
            };
            self.expect(RParen, "expected `)` after `begin` argument")?;
            let handler = if self.peek().kind == KwOn {
                self.advance();
                self.expect(KwCancel, "expected `cancel` after `on`")?;
                Some(self.async_block(depth + 1, true)?)
            } else {
                None
            };
            self.expect(Semi, "expected `;` after `let` statement")?;
            return Ok(AsyncStmt {
                line,
                kind: AsyncKind::Acquire {
                    local,
                    ty: ident,
                    id,
                    handler,
                },
            });
        }

        if ident == "read_sse" && self.peek().kind == LParen {
            self.advance();
            let (request, _) = self.expect_ident("request variable")?;
            self.expect(RParen, "expected `)` after `read_sse` argument")?;
            self.expect(Dot, "expected `.` after `read_sse(...)`")?;
            self.expect(KwAwait, "expected `await`")?;
            self.expect(Question, "expected `?` after `.await`")?;
            let handler = if self.peek().kind == KwOn {
                self.advance();
                self.expect(KwErr, "expected `err` after `on`")?;
                self.expect(LParen, "expected `(` after `err`")?;
                let (err_name, _) = self.expect_ident("error binding name")?;
                self.expect(RParen, "expected `)` after error binding")?;
                let body = self.async_block(depth + 1, in_handler)?;
                Some((err_name, body))
            } else {
                None
            };
            self.expect(Semi, "expected `;` after `let` statement")?;
            return Ok(AsyncStmt {
                line,
                kind: AsyncKind::Read {
                    local,
                    request,
                    handler,
                },
            });
        }

        if self.peek().kind == LParen {
            let args = self.parse_async_call_args()?;
            self.expect(Semi, "expected `;` after `let` statement")?;
            return Ok(AsyncStmt {
                line,
                kind: AsyncKind::Start(local, ident, args),
            });
        }

        Err(self.err("expected `Type::begin(...)`, `read_sse(...).await?`, or async helper call"))
    }

    fn parse_async_return(&mut self) -> Result<AsyncStmt, Diagnostic> {
        let line = self.expect(KwReturn, "expected `return`")?;
        if self.peek().kind == Semi {
            self.advance();
            return Ok(AsyncStmt {
                line,
                kind: AsyncKind::Return,
            });
        }
        let (ident, _) = self.expect_ident("`Ok` or `Err`")?;
        let is_ok = match ident.as_str() {
            "Ok" => true,
            "Err" => false,
            _ => return Err(self.err("expected `Ok(...)` or `Err(...)` after `return`")),
        };
        self.expect(LParen, "expected `(`")?;
        let (var, _) = self.expect_ident("variable name")?;
        self.expect(RParen, "expected `)`")?;
        if self.peek().kind == Semi {
            self.advance();
        } else if self.peek().kind != RBrace {
            return Err(self.err("expected `;` after `return`"));
        }
        Ok(AsyncStmt {
            line,
            kind: if is_ok {
                AsyncKind::Ok(var)
            } else {
                AsyncKind::Err(var)
            },
        })
    }

    fn parse_async_ident_stmt(&mut self) -> Result<AsyncStmt, Diagnostic> {
        let (ident, line) = self.expect_ident("identifier")?;

        if matches!(ident.as_str(), "std" | "mem") && self.peek().kind == ColonColon {
            self.advance();
            if ident == "std" {
                self.async_fixed("mem")?;
                self.expect(ColonColon, "expected `::`")?;
            }
            self.async_fixed("forget")?;
            self.expect(LParen, "expected `(` after `forget`")?;
            let (var, _) = self.expect_ident("future variable")?;
            self.expect(RParen, "expected `)` after `forget` argument")?;
            self.expect(Semi, "expected `;` after `std::mem::forget(...)`")?;
            return Ok(AsyncStmt {
                line,
                kind: AsyncKind::Discard(var),
            });
        }

        if self.peek().kind == Dot {
            self.advance();
            if self.peek().kind == KwAwait {
                self.advance();
                self.expect(Semi, "expected `;` after `.await`")?;
                return Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::Await(ident),
                });
            }
            if self.peek().kind == KwCancel {
                self.advance();
                self.expect(LParen, "expected `(` after `cancel`")?;
                self.expect(RParen, "expected `)` after `cancel(`")?;
                self.expect(Semi, "expected `;` after `cancel()`")?;
                return Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::Consume(ident, "cancel".to_string(), LValue::None),
                });
            }
            let (method, _) = self.expect_ident("method name")?;
            self.expect(LParen, "expected `(` after method name")?;
            let arg = match &self.peek().kind {
                RParen => LValue::None,
                Amp => {
                    self.advance();
                    let (var, _) = self.expect_ident("variable name after `&`")?;
                    LValue::Ref(var)
                }
                Str(_) => {
                    let s = self.expect_string("string literal")?;
                    LValue::Literal(s)
                }
                _ => return Err(self.err("expected `&ident`, string literal, or `)`")),
            };
            self.expect(RParen, "expected `)` after method argument")?;
            self.expect(Semi, "expected `;` after method call")?;
            return Ok(AsyncStmt {
                line,
                kind: AsyncKind::Consume(ident, method, arg),
            });
        }

        if self.peek().kind == LParen {
            if ident == "yield_once" {
                self.advance();
                self.expect(RParen, "expected `)` after `yield_once(`")?;
                self.expect(Dot, "expected `.` after `yield_once()`")?;
                self.expect(KwAwait, "expected `await` after `yield_once().`")?;
                self.expect(Semi, "expected `;` after `yield_once().await`")?;
                return Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::Yield,
                });
            }
            if ident == "log_cancel" {
                self.advance();
                let (tag, _) = self.expect_ident("tag variable")?;
                self.expect(RParen, "expected `)` after `log_cancel` argument")?;
                self.expect(Semi, "expected `;` after `log_cancel(...)`")?;
                return Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::Log(tag),
                });
            }
            if ident == "drop" {
                self.advance();
                let (var, _) = self.expect_ident("future variable")?;
                self.expect(RParen, "expected `)` after `drop` argument")?;
                self.expect(Semi, "expected `;` after `drop(...)`")?;
                return Ok(AsyncStmt {
                    line,
                    kind: AsyncKind::Discard(var),
                });
            }
            if ident == "Ok" || ident == "Err" {
                self.advance();
                let (var, _) = self.expect_ident("variable name")?;
                self.expect(RParen, "expected `)`")?;
                if self.peek().kind != RBrace {
                    return Err(self.err("expected `}` after tail exit expression"));
                }
                return Ok(AsyncStmt {
                    line,
                    kind: if ident == "Ok" {
                        AsyncKind::Ok(var)
                    } else {
                        AsyncKind::Err(var)
                    },
                });
            }

            let _args = self.parse_async_call_args()?;
            self.expect(Semi, "expected `;` after call")?;
            return Err(Diagnostic::new(
                "E-CANCEL-003",
                line,
                "unawaited linear future cannot be dropped",
            ));
        }

        Err(self.err("unexpected statement in async block"))
    }

    fn parse_async_call_args(&mut self) -> Result<Vec<String>, Diagnostic> {
        self.expect(LParen, "expected `(`")?;
        let mut args = Vec::new();
        while self.peek().kind != RParen {
            let (arg, _) = self.expect_ident("argument")?;
            args.push(arg);
            if self.peek().kind == Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(RParen, "expected `)`")?;
        Ok(args)
    }
}
