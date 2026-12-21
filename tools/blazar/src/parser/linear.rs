use super::*;

const MAX_LINEAR_DEPTH: usize = 40;

impl Parser {
    pub(super) fn linear_block(&mut self, depth: usize) -> Result<Vec<LStmt>, Diagnostic> {
        let open_line = self.expect(TokenKind::LBrace, "expected `{`")?;
        if depth > MAX_LINEAR_DEPTH {
            return Err(Diagnostic::new(
                "E-PARSE",
                open_line,
                format!("linear nesting exceeds maximum depth of {MAX_LINEAR_DEPTH}"),
            ));
        }

        let mut stmts = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in linear block"));
            }
            stmts.push(self.parse_linear_stmt(depth)?);
        }
        self.expect(TokenKind::RBrace, "expected `}` to close linear block")?;
        Ok(stmts)
    }

    fn parse_linear_stmt(&mut self, depth: usize) -> Result<LStmt, Diagnostic> {
        match &self.peek().kind {
            TokenKind::KwLet => self.parse_linear_let(depth),
            TokenKind::KwIf => self.parse_linear_if(depth),
            TokenKind::KwLoop => {
                let line = self.advance().line;
                let body = self.linear_block(depth + 1)?;
                Ok(LStmt {
                    line,
                    kind: LKind::Loop(body),
                })
            }
            TokenKind::KwBreak => {
                let line = self.advance().line;
                self.expect(TokenKind::Semi, "expected `;` after `break`")?;
                Ok(LStmt {
                    line,
                    kind: LKind::Break,
                })
            }
            TokenKind::KwContinue => {
                let line = self.advance().line;
                self.expect(TokenKind::Semi, "expected `;` after `continue`")?;
                Ok(LStmt {
                    line,
                    kind: LKind::Continue,
                })
            }
            TokenKind::KwReturn => self.parse_linear_return(),
            TokenKind::Ident(_) => {
                let stmt = self.parse_linear_ident_stmt()?;
                if depth > 0 && matches!(stmt.kind, LKind::Return(_)) {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        stmt.line,
                        "nested exits require explicit return",
                    ));
                }
                Ok(stmt)
            }
            _ => Err(self.err("unexpected token in linear block")),
        }
    }

    fn consume_linear_escape(&mut self) -> Result<(), Diagnostic> {
        while !matches!(
            self.peek().kind,
            TokenKind::Semi | TokenKind::RBrace | TokenKind::Eof
        ) {
            self.advance();
        }
        self.expect(TokenKind::Semi, "expected `;`")?;
        Ok(())
    }

    fn parse_linear_let(&mut self, depth: usize) -> Result<LStmt, Diagnostic> {
        let line = self.expect(TokenKind::KwLet, "expected `let`")?;

        if self.peek().kind == TokenKind::Underscore {
            self.advance();
            self.expect(TokenKind::Eq, "expected `=` after `_`")?;
            self.consume_linear_escape()?;
            return Ok(LStmt {
                line,
                kind: LKind::Forbidden,
            });
        }

        let (name, _) = self.expect_ident("variable name")?;
        self.expect(TokenKind::Eq, "expected `=` after variable name")?;

        if matches!(&self.peek().kind, TokenKind::Ident(n) if n == "fetch_response") {
            self.advance();
            self.expect(TokenKind::LParen, "expected `(` after `fetch_response`")?;
            self.expect(TokenKind::RParen, "expected `)` after `fetch_response(`")?;
            self.expect(TokenKind::Question, "expected `?` after `fetch_response()`")?;
            let handler = if self.peek().kind == TokenKind::KwOn {
                self.advance();
                self.expect(TokenKind::KwErr, "expected `err` after `on`")?;
                self.expect(TokenKind::LParen, "expected `(` after `err`")?;
                let (err_name, _) = self.expect_ident("error binding name")?;
                self.expect(TokenKind::RParen, "expected `)` after error binding")?;
                let body = self.linear_block(depth + 1)?;
                Some((err_name, body))
            } else {
                None
            };
            self.expect(TokenKind::Semi, "expected `;` after `let` statement")?;
            return Ok(LStmt {
                line,
                kind: LKind::Fetch(name, handler),
            });
        }

        let expr = self.parse_linear_expr(depth)?;
        self.expect(TokenKind::Semi, "expected `;` after `let` binding")?;
        Ok(LStmt {
            line,
            kind: LKind::Bind(name, expr),
        })
    }

    fn parse_linear_expr(&mut self, depth: usize) -> Result<LExpr, Diagnostic> {
        if depth > MAX_LINEAR_DEPTH {
            return Err(Diagnostic::new(
                "E-PARSE",
                self.peek().line,
                format!("linear nesting exceeds maximum depth of {MAX_LINEAR_DEPTH}"),
            ));
        }

        match &self.peek().kind {
            TokenKind::KwIf => {
                self.advance();
                let cond = self.parse_linear_cond()?;
                self.expect(TokenKind::LBrace, "expected `{` after `if` condition")?;
                let then_expr = self.parse_linear_expr(depth + 1)?;
                self.expect(
                    TokenKind::RBrace,
                    "expected `}` after `if` branch expression",
                )?;
                self.expect(TokenKind::KwElse, "expected `else` after `if` branch")?;
                self.expect(TokenKind::LBrace, "expected `{` after `else`")?;
                let else_expr = self.parse_linear_expr(depth + 1)?;
                self.expect(
                    TokenKind::RBrace,
                    "expected `}` after `else` branch expression",
                )?;
                Ok(LExpr::Phi(cond, Box::new(then_expr), Box::new(else_expr)))
            }
            TokenKind::Ident(_) => {
                let (ident, _) = self.expect_ident("expression")?;
                if self.peek().kind == TokenKind::ColonColon {
                    self.advance();
                    let (method, method_line) = self.expect_ident("`begin`")?;
                    if method != "begin" {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            method_line,
                            format!("expected `begin`, found `{method}`"),
                        ));
                    }
                    self.expect(TokenKind::LParen, "expected `(` after `begin`")?;
                    let arg = match &self.peek().kind {
                        TokenKind::Int(n) => {
                            let val = n.to_string();
                            self.advance();
                            val
                        }
                        TokenKind::Ident(_) => self.expect_ident("variable name")?.0,
                        _ => {
                            return Err(
                                self.err("expected integer literal or variable in `begin(...)`")
                            );
                        }
                    };
                    self.expect(TokenKind::RParen, "expected `)` after `begin` argument")?;
                    Ok(LExpr::Begin(ident, arg))
                } else if self.peek().kind == TokenKind::LParen {
                    let args = self.parse_linear_call_args()?;
                    Ok(LExpr::Call(ident, args))
                } else if self.peek().kind == TokenKind::Dot {
                    self.advance();
                    let (method, m_line) = self.expect_ident("method name")?;
                    if method == "clone" {
                        return Err(Diagnostic::new(
                            "E-LIN-004",
                            m_line,
                            "cloning a linear value is forbidden",
                        ));
                    }
                    Err(Diagnostic::new(
                        "E-PARSE",
                        m_line,
                        format!("unexpected method call `.{method}` in linear expression"),
                    ))
                } else {
                    Ok(LExpr::Move(ident))
                }
            }
            _ => Err(self.err("expected linear expression")),
        }
    }

    fn parse_linear_cond(&mut self) -> Result<String, Diagnostic> {
        match &self.peek().kind {
            TokenKind::KwTrue => {
                self.advance();
                Ok("true".to_string())
            }
            TokenKind::KwFalse => {
                self.advance();
                Ok("false".to_string())
            }
            TokenKind::Ident(_) => Ok(self.expect_ident("condition")?.0),
            _ => Err(self.err("expected boolean variable, `true`, or `false`")),
        }
    }

    fn parse_linear_if(&mut self, depth: usize) -> Result<LStmt, Diagnostic> {
        let line = self.expect(TokenKind::KwIf, "expected `if`")?;
        let cond = self.parse_linear_cond()?;
        let then_block = self.linear_block(depth + 1)?;
        let else_block = if self.peek().kind == TokenKind::KwElse {
            self.advance();
            if self.peek().kind == TokenKind::KwIf {
                vec![self.parse_linear_if(depth + 1)?]
            } else {
                self.linear_block(depth + 1)?
            }
        } else {
            Vec::new()
        };
        Ok(LStmt {
            line,
            kind: LKind::If(cond, then_block, else_block),
        })
    }

    fn parse_linear_return(&mut self) -> Result<LStmt, Diagnostic> {
        let line = self.expect(TokenKind::KwReturn, "expected `return`")?;
        if self.peek().kind == TokenKind::Semi {
            self.advance();
            return Ok(LStmt {
                line,
                kind: LKind::Return(LExit::Unit),
            });
        }
        if self.peek().kind == TokenKind::RBrace {
            return Ok(LStmt {
                line,
                kind: LKind::Return(LExit::Unit),
            });
        }

        let (ident, _) = self.expect_ident("`Ok`, `Err`, or variable name")?;
        let exit = if ident == "Ok" && self.peek().kind == TokenKind::LParen {
            self.advance();
            let (var, _) = self.expect_ident("variable name inside `Ok(...)`")?;
            self.expect(TokenKind::RParen, "expected `)` after `Ok` argument")?;
            LExit::Ok(var)
        } else if ident == "Err" && self.peek().kind == TokenKind::LParen {
            self.advance();
            let (var, _) = self.expect_ident("variable name inside `Err(...)`")?;
            self.expect(TokenKind::RParen, "expected `)` after `Err` argument")?;
            LExit::Err(var)
        } else {
            LExit::Owner(ident)
        };

        if self.peek().kind == TokenKind::Semi {
            self.advance();
        } else if self.peek().kind != TokenKind::RBrace {
            return Err(self.err("expected `;` after `return`"));
        }

        Ok(LStmt {
            line,
            kind: LKind::Return(exit),
        })
    }

    fn parse_linear_ident_stmt(&mut self) -> Result<LStmt, Diagnostic> {
        let (ident, line) = self.expect_ident("identifier")?;

        if matches!(ident.as_str(), "std" | "mem" | "Box")
            && self.peek().kind == TokenKind::ColonColon
        {
            return Err(Diagnostic::new(
                "E-LIN-004",
                line,
                "unchecked external calls cannot take linear owners",
            ));
        }

        if self.peek().kind == TokenKind::Dot {
            self.advance();
            let (method, _) = self.expect_ident("method name")?;
            self.expect(TokenKind::LParen, "expected `(` after method name")?;
            if method == "clone" {
                self.expect(TokenKind::RParen, "expected `)` after `clone(`")?;
                self.expect(TokenKind::Semi, "expected `;` after `clone()`")?;
                return Ok(LStmt {
                    line,
                    kind: LKind::Forbidden,
                });
            }
            let arg = match &self.peek().kind {
                TokenKind::RParen => LValue::None,
                TokenKind::Amp => {
                    self.advance();
                    let (var, _) = self.expect_ident("variable name after `&`")?;
                    LValue::Ref(var)
                }
                TokenKind::Str(_) => {
                    let s = self.expect_string("string literal")?;
                    LValue::Literal(s)
                }
                _ => {
                    return Err(self.err("expected `&ident`, string literal, or `)`"));
                }
            };
            self.expect(TokenKind::RParen, "expected `)` after method argument")?;
            self.expect(TokenKind::Semi, "expected `;` after method call")?;
            return Ok(LStmt {
                line,
                kind: LKind::Consume(ident, method, arg),
            });
        }

        if self.peek().kind == TokenKind::LParen {
            if ident == "Ok" {
                self.advance();
                let (var, _) = self.expect_ident("variable name inside `Ok(...)`")?;
                self.expect(TokenKind::RParen, "expected `)` after `Ok` argument")?;
                if self.peek().kind != TokenKind::RBrace {
                    return Err(self.err("expected `}` after tail `Ok(...)` expression"));
                }
                return Ok(LStmt {
                    line,
                    kind: LKind::Return(LExit::Ok(var)),
                });
            }
            if ident == "Err" {
                self.advance();
                let (var, _) = self.expect_ident("variable name inside `Err(...)`")?;
                self.expect(TokenKind::RParen, "expected `)` after `Err` argument")?;
                if self.peek().kind != TokenKind::RBrace {
                    return Err(self.err("expected `}` after tail `Err(...)` expression"));
                }
                return Ok(LStmt {
                    line,
                    kind: LKind::Return(LExit::Err(var)),
                });
            }

            let args = self.parse_linear_call_args()?;
            self.expect(TokenKind::Semi, "expected `;` after call statement")?;
            return Ok(LStmt {
                line,
                kind: LKind::Call(ident, args),
            });
        }

        if self.peek().kind == TokenKind::RBrace {
            return Ok(LStmt {
                line,
                kind: LKind::Return(LExit::Owner(ident)),
            });
        }

        Err(self.err("unexpected identifier in linear block"))
    }

    fn parse_linear_call_args(&mut self) -> Result<Vec<String>, Diagnostic> {
        self.expect(TokenKind::LParen, "expected `(` before call arguments")?;
        let mut args = Vec::new();
        while self.peek().kind != TokenKind::RParen {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in call arguments"));
            }
            let (arg, _) = self.expect_ident("argument variable name")?;
            args.push(arg);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else if self.peek().kind != TokenKind::RParen {
                return Err(self.err("expected `,` or `)` in call arguments"));
            }
        }
        self.expect(TokenKind::RParen, "expected `)` after call arguments")?;
        Ok(args)
    }
}
