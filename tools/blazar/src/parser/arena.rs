use super::*;

const MAX_ARENA_DEPTH: usize = 48;

impl Parser {
    pub(super) fn parse_arena_fn(&mut self) -> Result<ArenaFn, Diagnostic> {
        let (public, line) = if self.peek().kind == TokenKind::KwPub {
            let l = self.advance().line;
            self.expect(TokenKind::KwFn, "expected `fn` after `pub`")?;
            (true, l)
        } else {
            let l = self.expect(TokenKind::KwFn, "expected `fn`")?;
            (false, l)
        };

        let (name, _) = self.expect_ident("function name")?;
        self.expect(TokenKind::LParen, "expected `(` after function name")?;

        let mut params = Vec::new();
        while self.peek().kind != TokenKind::RParen {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in parameter list"));
            }
            let (pname, _) = self.expect_ident("parameter name")?;
            self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
            let ty = self.parse_arena_param_type()?;
            params.push((pname, ty));
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else if self.peek().kind != TokenKind::RParen {
                return Err(self.err("expected `,` or `)` after parameter"));
            }
        }
        self.expect(TokenKind::RParen, "expected `)` after parameters")?;

        let ret = if self.peek().kind == TokenKind::Arrow {
            self.advance();
            let (res_ty, res_line) = self.expect_ident("`Result`")?;
            if res_ty != "Result" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    res_line,
                    format!("expected `Result`, found `{res_ty}`"),
                ));
            }
            self.expect(TokenKind::LAngle, "expected `<` after `Result`")?;
            match &self.peek().kind {
                TokenKind::Ident(ok_ty) if ok_ty == "bool" => {
                    self.advance();
                    self.expect(TokenKind::Comma, "expected `,` after `bool`")?;
                    let (err_ty, err_line) = self.expect_ident("`AllocError`")?;
                    if err_ty != "AllocError" {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            err_line,
                            format!("expected `AllocError`, found `{err_ty}`"),
                        ));
                    }
                    self.expect(TokenKind::RAngle, "expected `>` after `AllocError`")?;
                    ARet::Lifecycle
                }
                TokenKind::LParen => {
                    self.advance();
                    self.expect(TokenKind::RParen, "expected `)` in `()`")?;
                    self.expect(TokenKind::Comma, "expected `,` after `()`")?;
                    let (err_ty, err_line) = self.expect_ident("`TetherError`")?;
                    if err_ty != "TetherError" {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            err_line,
                            format!("expected `TetherError`, found `{err_ty}`"),
                        ));
                    }
                    self.expect(TokenKind::RAngle, "expected `>` after `TetherError`")?;
                    ARet::Step
                }
                _ => {
                    return Err(self
                        .err("expected `Result<bool, AllocError>` or `Result<(), TetherError>`"));
                }
            }
        } else {
            ARet::Unit
        };

        self.expect(TokenKind::LBrace, "expected `{` before function body")?;
        let mut body = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in function body"));
            }
            body.push(self.parse_arena_stmt(0)?);
        }
        self.expect(TokenKind::RBrace, "expected `}` to close function body")?;

        Ok(ArenaFn {
            name,
            public,
            line,
            params,
            ret,
            body,
        })
    }

    fn parse_arena_param_type(&mut self) -> Result<APType, Diagnostic> {
        match &self.peek().kind {
            TokenKind::Amp => {
                self.advance();
                if self.peek().kind == TokenKind::KwMut {
                    self.advance();
                    let (ty, ty_line) = self.expect_ident("`Arena`")?;
                    if ty != "Arena" {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            ty_line,
                            format!("expected `Arena`, found `{ty}`"),
                        ));
                    }
                    self.expect(TokenKind::LAngle, "expected `<` after `Arena`")?;
                    let (elem, elem_line) = self.expect_ident("arena element type")?;
                    if elem != "Node" && elem != "Session" {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            elem_line,
                            format!("expected `Node` or `Session`, found `{elem}`"),
                        ));
                    }
                    self.expect(TokenKind::RAngle, "expected `>` after arena element type")?;
                    Ok(APType::Arena(elem))
                } else if self.peek().kind == TokenKind::LBracket {
                    self.advance();
                    let (elem, elem_line) = self.expect_ident("`f32`")?;
                    if elem != "f32" {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            elem_line,
                            format!("expected `f32`, found `{elem}`"),
                        ));
                    }
                    self.expect(TokenKind::RBracket, "expected `]` after `f32`")?;
                    Ok(APType::Deltas)
                } else {
                    Err(self.err("expected `mut Arena<...>` or `[f32]` after `&`"))
                }
            }
            TokenKind::Ident(name) if name == "Key" => {
                self.advance();
                self.expect(TokenKind::LAngle, "expected `<` after `Key`")?;
                let (elem, _) = self.expect_ident("key element type")?;
                self.expect(TokenKind::RAngle, "expected `>` after key element type")?;
                Ok(APType::Key(elem))
            }
            _ => Err(self.err("expected `&mut Arena<...>`, `Key<...>`, or `&[f32]`")),
        }
    }

    fn has_await_before_semi(&self) -> bool {
        self.tokens[self.pos..]
            .iter()
            .take_while(|t| !matches!(t.kind, TokenKind::Semi | TokenKind::RBrace))
            .any(|t| t.kind == TokenKind::KwAwait)
    }

    fn consume_escape(&mut self) -> Result<(), Diagnostic> {
        while !matches!(
            self.peek().kind,
            TokenKind::Semi | TokenKind::RBrace | TokenKind::Eof
        ) {
            self.advance();
        }
        if self.peek().kind != TokenKind::RBrace {
            self.expect(TokenKind::Semi, "expected `;`")?;
        }
        Ok(())
    }

    fn parse_arena_stmt(&mut self, depth: usize) -> Result<AStmt, Diagnostic> {
        match &self.peek().kind {
            TokenKind::KwWith => self.parse_arena_scope(depth),
            TokenKind::KwTether => self.parse_arena_tether(depth),
            TokenKind::KwFor => self.parse_arena_loop(),
            TokenKind::KwReturn => {
                let line = self.advance().line;
                if depth == 0 {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        line,
                        "`return` is only allowed inside `with arena` or `tether`",
                    ));
                }
                self.consume_escape()?;
                Ok(AStmt {
                    line,
                    kind: AKind::Escape,
                })
            }
            TokenKind::KwLet => self.parse_arena_let(depth),
            TokenKind::Ident(_) => self.parse_arena_ident_stmt(depth),
            _ => Err(self.err("unexpected token in arena function")),
        }
    }

    fn parse_arena_scope(&mut self, depth: usize) -> Result<AStmt, Diagnostic> {
        let line = self.expect(TokenKind::KwWith, "expected `with`")?;
        let next_depth = depth + 1;
        if next_depth > MAX_ARENA_DEPTH {
            return Err(Diagnostic::new(
                "E-PARSE",
                line,
                format!("arena nesting exceeds maximum depth of {MAX_ARENA_DEPTH}"),
            ));
        }
        self.expect(TokenKind::KwArena, "expected `arena` after `with`")?;
        let (name, _) = self.expect_ident("arena name")?;
        self.expect(TokenKind::Colon, "expected `:` after arena name")?;
        let (elem, elem_line) = self.expect_ident("`Session`")?;
        if elem != "Session" {
            return Err(Diagnostic::new(
                "E-PARSE",
                elem_line,
                format!("expected `Session`, found `{elem}`"),
            ));
        }
        self.expect(TokenKind::LBrace, "expected `{` after `Session`")?;
        let mut stmts = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in `with arena` block"));
            }
            stmts.push(self.parse_arena_stmt(next_depth)?);
        }
        self.expect(
            TokenKind::RBrace,
            "expected `}` to close `with arena` block",
        )?;
        Ok(AStmt {
            line,
            kind: AKind::Scope(name, stmts),
        })
    }

    fn parse_arena_tether(&mut self, depth: usize) -> Result<AStmt, Diagnostic> {
        let line = self.expect(TokenKind::KwTether, "expected `tether`")?;
        let next_depth = depth + 1;
        if next_depth > MAX_ARENA_DEPTH {
            return Err(Diagnostic::new(
                "E-PARSE",
                line,
                format!("tether nesting exceeds maximum depth of {MAX_ARENA_DEPTH}"),
            ));
        }

        let mutable = if self.peek().kind == TokenKind::KwMut {
            self.advance();
            true
        } else {
            false
        };

        let locals = if self.peek().kind == TokenKind::LParen {
            self.advance();
            let mut list = Vec::new();
            while self.peek().kind != TokenKind::RParen {
                if self.peek().kind == TokenKind::Eof {
                    return Err(self.err("unexpected end of file in tether bindings"));
                }
                let (local, _) = self.expect_ident("tether binding name")?;
                list.push(local);
                if self.peek().kind == TokenKind::Comma {
                    self.advance();
                } else if self.peek().kind != TokenKind::RParen {
                    return Err(self.err("expected `,` or `)` in tether bindings"));
                }
            }
            self.expect(TokenKind::RParen, "expected `)` after tether bindings")?;
            if !(2..=4).contains(&list.len()) {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    line,
                    "multi-tether supports 2 to 4 bindings",
                ));
            }
            list
        } else {
            let (local, _) = self.expect_ident("tether binding name")?;
            vec![local]
        };

        self.expect(TokenKind::Eq, "expected `=` after tether binding")?;
        let (arena, _) = self.expect_ident("arena name")?;
        self.expect(TokenKind::LBracket, "expected `[` after arena name")?;

        let mut keys = Vec::new();
        while self.peek().kind != TokenKind::RBracket {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in tether keys"));
            }
            let (k, _) = self.expect_ident("key name")?;
            keys.push(k);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else if self.peek().kind != TokenKind::RBracket {
                return Err(self.err("expected `,` or `]` in tether keys"));
            }
        }
        self.expect(TokenKind::RBracket, "expected `]` after tether keys")?;

        if keys.len() != locals.len() {
            return Err(Diagnostic::new(
                "E-PARSE",
                line,
                format!(
                    "tether binding count ({}) does not match key count ({})",
                    locals.len(),
                    keys.len()
                ),
            ));
        }

        self.expect(TokenKind::KwElse, "expected `else` after tether keys")?;
        self.expect(TokenKind::LBrace, "expected `{` after `else`")?;
        self.expect(
            TokenKind::KwReturn,
            "expected `return` in tether `else` block",
        )?;
        let invalid_pair = if self.peek().kind == TokenKind::Semi {
            self.advance();
            false
        } else {
            let (err_ident, err_line) = self.expect_ident("`Err`")?;
            if err_ident != "Err" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    err_line,
                    format!("expected `Err` or `;`, found `{err_ident}`"),
                ));
            }
            self.expect(TokenKind::LParen, "expected `(` after `Err`")?;
            let (te, te_line) = self.expect_ident("`TetherError`")?;
            if te != "TetherError" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    te_line,
                    format!("expected `TetherError`, found `{te}`"),
                ));
            }
            self.expect(TokenKind::ColonColon, "expected `::` after `TetherError`")?;
            let (variant, var_line) = self.expect_ident("`InvalidPair`")?;
            if variant != "InvalidPair" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    var_line,
                    format!("expected `InvalidPair`, found `{variant}`"),
                ));
            }
            self.expect(TokenKind::RParen, "expected `)` after `InvalidPair`")?;
            self.expect(TokenKind::Semi, "expected `;` after `return Err(...)`")?;
            true
        };
        self.expect(
            TokenKind::RBrace,
            "expected `}` to close tether `else` block",
        )?;

        self.expect(TokenKind::LBrace, "expected `{` before tether body")?;
        let mut body = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in tether body"));
            }
            body.push(self.parse_arena_stmt(next_depth)?);
        }
        self.expect(TokenKind::RBrace, "expected `}` to close tether body")?;

        Ok(AStmt {
            line,
            kind: AKind::Tether {
                mutable,
                locals,
                arena,
                keys,
                invalid_pair,
                body,
            },
        })
    }

    fn parse_arena_loop(&mut self) -> Result<AStmt, Diagnostic> {
        let line = self.expect(TokenKind::KwFor, "expected `for`")?;
        self.expect(TokenKind::Amp, "expected `&` after `for`")?;
        let (delta, _) = self.expect_ident("delta variable name")?;
        self.expect(TokenKind::KwIn, "expected `in` after delta variable")?;
        let (slice, _) = self.expect_ident("deltas slice name")?;
        self.expect(TokenKind::LBrace, "expected `{` after slice name")?;

        let mut updates = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in `for` loop"));
            }
            let (local, _) = self.expect_ident("tethered variable name")?;
            self.expect(TokenKind::Dot, "expected `.` after variable name")?;
            let (field, field_line) = self.expect_ident("`x`")?;
            if field != "x" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    field_line,
                    format!("expected `x`, found `{field}`"),
                ));
            }
            let is_add = match self.peek().kind {
                TokenKind::PlusEq => {
                    self.advance();
                    true
                }
                TokenKind::MinusEq => {
                    self.advance();
                    false
                }
                _ => return Err(self.err("expected `+=` or `-=`")),
            };
            let (rhs, rhs_line) = self.expect_ident("delta variable name")?;
            if rhs != delta {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    rhs_line,
                    format!("expected loop delta `{delta}`, found `{rhs}`"),
                ));
            }
            self.expect(TokenKind::Semi, "expected `;` after loop update")?;
            updates.push((local, is_add));
        }
        self.expect(TokenKind::RBrace, "expected `}` to close `for` loop")?;

        Ok(AStmt {
            line,
            kind: AKind::Loop {
                delta,
                slice,
                updates,
            },
        })
    }

    fn parse_arena_let(&mut self, depth: usize) -> Result<AStmt, Diagnostic> {
        let line = self.expect(TokenKind::KwLet, "expected `let`")?;
        if self.has_await_before_semi() {
            if depth == 0 {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    line,
                    "`await` is only allowed inside `with arena` or `tether`",
                ));
            }
            self.consume_escape()?;
            return Ok(AStmt {
                line,
                kind: AKind::Escape,
            });
        }

        if self.peek().kind == TokenKind::Underscore {
            self.advance();
            self.expect(TokenKind::Eq, "expected `=` after `_`")?;
            let (arena, _) = self.expect_ident("arena name")?;
            self.expect(TokenKind::Dot, "expected `.` after arena name")?;
            let (method, method_line) = self.expect_ident("arena method name")?;
            if !matches!(
                method.as_str(),
                "remove" | "get" | "remove_by_key" | "get_by_key" | "clear"
            ) {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    method_line,
                    format!("unsupported arena method `{method}`"),
                ));
            }
            self.expect(TokenKind::LParen, "expected `(` after method name")?;
            let arg = if method == "clear" {
                String::new()
            } else {
                let (a, _) = self.expect_ident("handle or key argument")?;
                a
            };
            self.expect(TokenKind::RParen, "expected `)` after method argument")?;
            self.expect(TokenKind::Semi, "expected `;` after arena operation")?;
            return Ok(AStmt {
                line,
                kind: AKind::Op(arena, method, arg),
            });
        }

        let (local, _) = self.expect_ident("local variable name")?;
        self.expect(TokenKind::Colon, "expected `:` after local variable name")?;
        let (ty_name, ty_line) = self.expect_ident("`Handle` or `Key`")?;
        match ty_name.as_str() {
            "Handle" => {
                self.expect(TokenKind::LAngle, "expected `<` after `Handle`")?;
                let (elem, elem_line) = self.expect_ident("`Session`")?;
                if elem != "Session" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        elem_line,
                        format!("expected `Session`, found `{elem}`"),
                    ));
                }
                self.expect(TokenKind::Comma, "expected `,` after `Session`")?;
                let (brand, _) = self.expect_ident("arena brand")?;
                self.expect(TokenKind::RAngle, "expected `>` after arena brand")?;
                self.expect(TokenKind::Eq, "expected `=` in `let` statement")?;
                let (arena, _) = self.expect_ident("arena name")?;
                self.expect(TokenKind::Dot, "expected `.` after arena name")?;
                let (method, method_line) = self.expect_ident("`insert`")?;
                if method != "insert" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        method_line,
                        format!("expected `insert`, found `{method}`"),
                    ));
                }
                self.expect(TokenKind::LParen, "expected `(` after `insert`")?;
                let (ctor_ty, ctor_ty_line) = self.expect_ident("`Session`")?;
                if ctor_ty != "Session" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        ctor_ty_line,
                        format!("expected `Session`, found `{ctor_ty}`"),
                    ));
                }
                self.expect(TokenKind::ColonColon, "expected `::` after `Session`")?;
                let (ctor, ctor_line) = self.expect_ident("`new`")?;
                if ctor != "new" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        ctor_line,
                        format!("expected `new`, found `{ctor}`"),
                    ));
                }
                self.expect(TokenKind::LParen, "expected `(` after `Session::new`")?;
                let label = self.expect_string("session label string literal")?;
                self.expect(TokenKind::RParen, "expected `)` after session label")?;
                self.expect(TokenKind::RParen, "expected `)` after `insert(...)`")?;

                let fallible = if self.peek().kind == TokenKind::Question {
                    self.advance();
                    true
                } else {
                    self.expect(
                        TokenKind::Dot,
                        "expected `?` or `.unwrap()` after `insert(...)`",
                    )?;
                    let (unwrap_fn, unwrap_line) = self.expect_ident("`unwrap`")?;
                    if unwrap_fn != "unwrap" {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            unwrap_line,
                            format!("expected `unwrap`, found `{unwrap_fn}`"),
                        ));
                    }
                    self.expect(TokenKind::LParen, "expected `(` after `unwrap`")?;
                    self.expect(TokenKind::RParen, "expected `)` after `unwrap(`")?;
                    false
                };
                self.expect(TokenKind::Semi, "expected `;` after `insert` statement")?;

                Ok(AStmt {
                    line,
                    kind: AKind::Insert {
                        local,
                        brand,
                        arena,
                        label,
                        fallible,
                    },
                })
            }
            "Key" => {
                self.expect(TokenKind::LAngle, "expected `<` after `Key`")?;
                let (elem, elem_line) = self.expect_ident("key element type")?;
                if elem != "Session" {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        elem_line,
                        "expected Key<Session>",
                    ));
                }
                self.expect(TokenKind::RAngle, "expected `>` after key element type")?;
                self.expect(TokenKind::Eq, "expected `=` in `let` statement")?;
                let (arena, _) = self.expect_ident("arena name")?;
                self.expect(TokenKind::Dot, "expected `.` after arena name")?;
                let (method, method_line) = self.expect_ident("`to_key`")?;
                if method != "to_key" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        method_line,
                        format!("expected `to_key`, found `{method}`"),
                    ));
                }
                self.expect(TokenKind::LParen, "expected `(` after `to_key`")?;
                let (handle, _) = self.expect_ident("handle name")?;
                self.expect(TokenKind::RParen, "expected `)` after handle name")?;
                self.expect(TokenKind::Semi, "expected `;` after `to_key` statement")?;

                Ok(AStmt {
                    line,
                    kind: AKind::Key(local, arena, handle),
                })
            }
            _ => Err(Diagnostic::new(
                "E-PARSE",
                ty_line,
                format!("expected `Handle` or `Key`, found `{ty_name}`"),
            )),
        }
    }

    fn parse_arena_ident_stmt(&mut self, depth: usize) -> Result<AStmt, Diagnostic> {
        if self.has_await_before_semi() {
            let line = self.peek().line;
            if depth == 0 {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    line,
                    "`await` is only allowed inside `with arena` or `tether`",
                ));
            }
            self.consume_escape()?;
            return Ok(AStmt {
                line,
                kind: AKind::Escape,
            });
        }

        let (ident, line) = self.expect_ident("statement")?;
        if depth > 0 && self.peek().kind == TokenKind::RBrace {
            return Ok(AStmt {
                line,
                kind: AKind::Escape,
            });
        }
        if ident == "Ok" && self.peek().kind == TokenKind::LParen {
            self.advance();
            if self.peek().kind == TokenKind::LParen {
                self.advance();
                self.expect(TokenKind::RParen, "expected `)` in `Ok(())`")?;
                self.expect(TokenKind::RParen, "expected `)` to close `Ok(())`")?;
                return Ok(AStmt {
                    line,
                    kind: AKind::OkUnit,
                });
            }

            let (arena, _) = self.expect_ident("arena name")?;
            self.expect(TokenKind::Dot, "expected `.` after arena name")?;
            let (get_m, get_line) = self.expect_ident("`get`")?;
            if get_m != "get" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    get_line,
                    format!("expected `get`, found `{get_m}`"),
                ));
            }
            self.expect(TokenKind::LParen, "expected `(` after `get`")?;
            let (h, _) = self.expect_ident("handle name")?;
            self.expect(TokenKind::RParen, "expected `)` after handle name")?;
            self.expect(TokenKind::Dot, "expected `.` before `is_none`")?;
            let (none1, none1_line) = self.expect_ident("`is_none`")?;
            if none1 != "is_none" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    none1_line,
                    format!("expected `is_none`, found `{none1}`"),
                ));
            }
            self.expect(TokenKind::LParen, "expected `(` after `is_none`")?;
            self.expect(TokenKind::RParen, "expected `)` after `is_none(`")?;
            self.expect(TokenKind::AndAnd, "expected `&&` in stale check")?;
            let (arena2, arena2_line) = self.expect_ident("arena name")?;
            if arena2 != arena {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    arena2_line,
                    format!("expected same arena `{arena}`, found `{arena2}`"),
                ));
            }
            self.expect(TokenKind::Dot, "expected `.` after arena name")?;
            let (get_k, get_k_line) = self.expect_ident("`get_by_key`")?;
            if get_k != "get_by_key" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    get_k_line,
                    format!("expected `get_by_key`, found `{get_k}`"),
                ));
            }
            self.expect(TokenKind::LParen, "expected `(` after `get_by_key`")?;
            let (k, _) = self.expect_ident("key name")?;
            self.expect(TokenKind::RParen, "expected `)` after key name")?;
            self.expect(TokenKind::Dot, "expected `.` before `is_none`")?;
            let (none2, none2_line) = self.expect_ident("`is_none`")?;
            if none2 != "is_none" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    none2_line,
                    format!("expected `is_none`, found `{none2}`"),
                ));
            }
            self.expect(TokenKind::LParen, "expected `(` after `is_none`")?;
            self.expect(TokenKind::RParen, "expected `)` after `is_none(`")?;
            self.expect(TokenKind::RParen, "expected `)` to close `Ok(...)`")?;
            return Ok(AStmt {
                line,
                kind: AKind::Stale(arena, h, k),
            });
        }

        match self.peek().kind {
            TokenKind::Dot => {
                self.advance();
                let (method, method_line) = self.expect_ident("`touch`")?;
                if method != "touch" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        method_line,
                        format!("expected `touch`, found `{method}`"),
                    ));
                }
                self.expect(TokenKind::LParen, "expected `(` after `touch`")?;
                self.expect(TokenKind::RParen, "expected `)` after `touch(`")?;
                self.expect(TokenKind::Semi, "expected `;` after `touch()`")?;
                Ok(AStmt {
                    line,
                    kind: AKind::Touch(ident),
                })
            }
            TokenKind::LParen => {
                self.advance();
                let mut args = Vec::new();
                while self.peek().kind != TokenKind::RParen {
                    if self.peek().kind == TokenKind::Eof {
                        return Err(self.err("unexpected end of file in call arguments"));
                    }
                    let (arg, _) = self.expect_ident("call argument")?;
                    args.push(arg);
                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    } else if self.peek().kind != TokenKind::RParen {
                        return Err(self.err("expected `,` or `)` in call arguments"));
                    }
                }
                self.expect(TokenKind::RParen, "expected `)` after call arguments")?;
                self.expect(TokenKind::Semi, "expected `;` after call")?;
                Ok(AStmt {
                    line,
                    kind: AKind::Call(ident, args),
                })
            }
            _ => Err(self.err("expected `.touch()` or helper call `(...)`")),
        }
    }
}
