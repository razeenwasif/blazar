use super::*;

impl Parser {
    pub(super) fn is_dispatch_entry(&self, start: usize, generics: &HashSet<String>) -> bool {
        let Some(open) = self.tokens[start..]
            .iter()
            .position(|t| t.kind == TokenKind::LBrace)
        else {
            return false;
        };
        let body = &self.tokens[start + open + 1..];
        matches!(body,[Token{kind:TokenKind::Ident(name),..},Token{kind:TokenKind::LParen,..},..] if generics.contains(name))
            || body
                .iter()
                .take_while(|t| t.kind != TokenKind::RBrace)
                .any(|t| t.kind == TokenKind::KwBind)
    }

    fn invalid_binding(&self) -> Diagnostic {
        Diagnostic::new(
            "E-TRAIT-002",
            self.peek().line,
            "bind requires a scoped erased view; it cannot escape",
        )
    }

    fn unexpected_use(&self, local: &str) -> Diagnostic {
        if self.tokens[self.pos..]
            .iter()
            .take_while(|t| t.kind != TokenKind::RBrace)
            .any(|t| matches!(&t.kind,TokenKind::Ident(n) if n==local))
        {
            self.invalid_binding()
        } else {
            self.err("expected a single method call on the erased view")
        }
    }

    pub(super) fn region_trait(&mut self) -> Result<RegionTrait, Diagnostic> {
        let line = self.expect(TokenKind::KwTrait, "expected `trait`")?;
        let (name, _) = self.expect_ident("trait name")?;
        self.expect(TokenKind::LBrace, "expected `{` after trait name")?;

        let mut regions = Vec::new();
        while self.peek().kind == TokenKind::KwRegion {
            self.advance();
            let (region, _) = self.expect_ident("region name")?;
            self.expect(TokenKind::Semi, "expected `;` after region declaration")?;
            regions.push(region);
        }

        self.expect(TokenKind::KwFn, "expected `fn` in trait")?;
        let (method, _) = self.expect_ident("trait method name")?;
        self.parse_self_view_sig()?;
        let effects = self.parse_effects(TokenKind::Semi)?;
        self.expect(TokenKind::Semi, "expected `;` after trait method")?;
        self.expect(TokenKind::RBrace, "expected `}` to close trait")?;

        Ok(RegionTrait {
            name,
            regions,
            method,
            effects,
            line,
        })
    }

    pub(super) fn region_impl(&mut self) -> Result<RegionImpl, Diagnostic> {
        self.expect(TokenKind::KwImpl, "expected `impl`")?;
        let (trait_name, _) = self.expect_ident("trait name")?;
        self.expect(TokenKind::KwFor, "expected `for` after trait name")?;
        let (record_name, _) = self.expect_ident("record name")?;
        self.expect(TokenKind::LBrace, "expected `{` after record name")?;

        let mut mappings = Vec::new();
        while self.peek().kind == TokenKind::KwRegion {
            self.advance();
            let (abs_name, _) = self.expect_ident("abstract region name")?;
            self.expect(TokenKind::Eq, "expected `=` after region name")?;
            let concrete = self.parse_dotted_ident("concrete region name")?;
            self.expect(TokenKind::Semi, "expected `;` after region mapping")?;
            mappings.push((abs_name, concrete));
        }

        let fn_line = self.expect(TokenKind::KwFn, "expected `fn` in trait impl")?;
        let (method_name, _) = self.expect_ident("method name")?;
        let self_line = self.parse_self_view_sig()?;
        let effects = self.parse_effects(TokenKind::LBrace)?;
        self.expect(TokenKind::LBrace, "expected `{` before impl method body")?;

        let mut body = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in impl method body"));
            }
            let stmt = self.parse_stmt()?;
            validate_impl_stmt(&stmt)?;
            body.push(stmt);
        }
        self.expect(TokenKind::RBrace, "expected `}` to close impl method body")?;
        self.expect(TokenKind::RBrace, "expected `}` to close impl")?;

        let method = Function {
            name: method_name,
            public: false,
            params: vec![Param {
                name: "self".to_string(),
                mode: Mode::View,
                ty: record_name,
                line: self_line,
            }],
            effects,
            result: None,
            tail: None,
            body,
            line: fn_line,
        };
        Ok(RegionImpl {
            trait_name,
            mappings,
            method,
        })
    }

    pub(super) fn generic_call(&mut self) -> Result<GenericCall, Diagnostic> {
        if self.peek().kind == TokenKind::KwPub {
            return Err(self.err("generic dispatch helpers must be private"));
        }
        let line = self.expect(TokenKind::KwFn, "expected `fn`")?;
        let (name, _) = self.expect_ident("generic function name")?;
        self.expect(TokenKind::LAngle, "expected `<` after function name")?;
        let (type_param, _) = self.checked_binding("generic type parameter")?;
        self.expect(TokenKind::Colon, "expected `:` after type parameter")?;
        let (trait_name, _) = self.expect_ident("trait bound name")?;
        if type_param == trait_name {
            return Err(Diagnostic::new(
                "E-TYPE",
                line,
                "type parameter shadows its trait bound",
            ));
        }
        self.expect(TokenKind::RAngle, "expected `>` after trait bound")?;

        self.expect(TokenKind::LParen, "expected `(` after generic parameters")?;
        let (param_name, _) = self.checked_binding("parameter name")?;
        self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
        self.expect(TokenKind::KwView, "expected `view` parameter mode")?;
        let (param_ty, ty_line) = self.expect_ident("parameter type")?;
        if param_ty != type_param {
            return Err(Diagnostic::new(
                "E-PARSE",
                ty_line,
                format!("expected `{type_param}`, found `{param_ty}`"),
            ));
        }
        self.expect(TokenKind::RParen, "expected `)` after parameter")?;
        self.expect(TokenKind::LBrace, "expected `{` before function body")?;

        let (recv, recv_line) = self.expect_ident("receiver name")?;
        if recv != param_name {
            return Err(Diagnostic::new(
                "E-PARSE",
                recv_line,
                format!("expected `{param_name}`, found `{recv}`"),
            ));
        }
        self.expect(TokenKind::Dot, "expected `.` before method name")?;
        let (method, _) = self.expect_ident("method name")?;
        self.expect(TokenKind::LParen, "expected `(` after method name")?;
        self.expect(TokenKind::RParen, "expected `)` after method call")?;
        self.expect(TokenKind::Semi, "expected `;` after method call")?;
        self.expect(TokenKind::RBrace, "expected `}` to close function body")?;

        Ok(GenericCall {
            name,
            trait_name,
            method,
            line,
        })
    }

    pub(super) fn dispatch_entry(&mut self) -> Result<DispatchEntry, Diagnostic> {
        let public = if self.peek().kind == TokenKind::KwPub {
            self.advance();
            true
        } else {
            false
        };
        let line = self.expect(TokenKind::KwFn, "expected `fn`")?;
        let (name, _) = self.expect_ident("function name")?;
        self.expect(TokenKind::LParen, "expected `(` after function name")?;
        let (param_name, _) = self.checked_binding("parameter name")?;
        self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
        self.expect(TokenKind::Amp, "expected `&` in parameter type")?;
        let mutable = if self.peek().kind == TokenKind::KwMut {
            self.advance();
            true
        } else {
            false
        };
        let (record, _) = self.expect_ident("record type name")?;
        self.expect(TokenKind::RParen, "expected `)` after parameter")?;

        let bind = self.tokens[self.pos..]
            .iter()
            .take_while(|t| t.kind != TokenKind::RBrace)
            .position(|t| t.kind == TokenKind::KwBind)
            .map(|offset| self.pos + offset);
        if self.peek().kind == TokenKind::Arrow && bind.is_some() {
            return Err(self.invalid_binding());
        }
        self.expect(TokenKind::LBrace, "expected unit function body")?;
        if let Some(at) = bind {
            let prefix = &self.tokens[self.pos..at];
            if !matches!(
                prefix,
                [
                    Token {
                        kind: TokenKind::KwLet,
                        ..
                    },
                    ..
                ]
            ) || !matches!(prefix.len(), 3 | 4)
            {
                return Err(self.invalid_binding());
            }
        }
        let call = match self.peek().kind {
            TokenKind::KwLet => {
                self.advance();
                let local_mut = self.peek().kind == TokenKind::KwMut;
                if local_mut {
                    self.advance();
                }
                let (local, _) = self.checked_binding("local variable name")?;
                if self.peek().kind != TokenKind::Eq {
                    return Err(self.invalid_binding());
                }
                self.advance();
                self.expect(TokenKind::KwBind, "expected bind")?;
                if self.peek().kind == TokenKind::Star {
                    self.advance();
                }
                let (bound, bound_line) = self.expect_ident("bound variable name")?;
                if bound != param_name {
                    return Err(Diagnostic::new(
                        "E-TRAIT-002",
                        bound_line,
                        format!("expected `{param_name}`, found `{bound}`"),
                    ));
                }
                self.expect(TokenKind::KwAs, "expected `as` after bound expression")?;
                self.expect(TokenKind::KwDyn, "expected `dyn` after `as`")?;
                let (trait_name, _) = self.expect_ident("trait name after `dyn`")?;
                self.expect(TokenKind::Semi, "expected `;` after `bind` statement")?;

                if !matches!(&self.peek().kind,TokenKind::Ident(n) if n==&local) {
                    return Err(self.unexpected_use(&local));
                }
                self.advance();
                if self.peek().kind != TokenKind::Dot {
                    return Err(self.invalid_binding());
                }
                if !local_mut {
                    return Err(Diagnostic::new(
                        "E-PERM-001",
                        line,
                        "erased calls require a mutable binding",
                    ));
                }
                self.expect(TokenKind::Dot, "expected `.` after erased variable")?;
                let (method, _) = self.expect_ident("method name")?;
                self.expect(TokenKind::LParen, "expected `(` after method name")?;
                self.expect(TokenKind::RParen, "expected `)` after method call")?;
                self.expect(TokenKind::Semi, "expected `;` after method call")?;
                if self.peek().kind != TokenKind::RBrace {
                    return Err(self.unexpected_use(&local));
                }
                self.expect(TokenKind::RBrace, "expected `}` to close function body")?;
                DispatchCall::Erased { trait_name, method }
            }
            TokenKind::KwReturn | TokenKind::KwBind => {
                return Err(Diagnostic::new(
                    "E-TRAIT-002",
                    self.peek().line,
                    "erased `dyn` view cannot escape",
                ));
            }
            TokenKind::Ident(_) => {
                let (callee, _) = self.expect_ident("callee function name")?;
                self.expect(TokenKind::LParen, "expected `(` after callee name")?;
                let (arg, arg_line) = self.expect_ident("argument name")?;
                if callee == param_name {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        "parameter shadows generic helper",
                    ));
                }
                if arg != param_name {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        arg_line,
                        format!("expected `{param_name}`, found `{arg}`"),
                    ));
                }
                self.expect(TokenKind::RParen, "expected `)` after argument")?;
                self.expect(TokenKind::Semi, "expected `;` after call")?;
                self.expect(TokenKind::RBrace, "expected `}` to close function body")?;
                DispatchCall::Static(callee)
            }
            _ => return Err(self.err("expected `let` or static dispatch call")),
        };

        Ok(DispatchEntry {
            name,
            public,
            record,
            mutable,
            call,
            line,
        })
    }

    fn parse_self_view_sig(&mut self) -> Result<usize, Diagnostic> {
        self.expect(TokenKind::LParen, "expected `(` after method name")?;
        let self_line = self.expect(TokenKind::KwSelfValue, "expected `self` parameter")?;
        self.expect(TokenKind::Colon, "expected `:` after `self`")?;
        self.expect(TokenKind::KwView, "expected `view` in `self: view Self`")?;
        self.expect(
            TokenKind::KwSelfType,
            "expected `Self` in `self: view Self`",
        )?;
        self.expect(TokenKind::RParen, "expected `)` after `self: view Self`")?;
        Ok(self_line)
    }
}

fn validate_impl_stmt(stmt: &Stmt) -> Result<(), Diagnostic> {
    let (path, line) = match stmt {
        Stmt::Borrow { path, line, .. }
        | Stmt::SetBool { path, line, .. }
        | Stmt::Increment { path, line, .. } => (path, *line),
        Stmt::Call { line, .. } => {
            return Err(Diagnostic::new(
                "E-PARSE",
                *line,
                "calls are not allowed in trait impl method body",
            ));
        }
        Stmt::SetSome { line, .. } => {
            return Err(Diagnostic::new(
                "E-PARSE",
                *line,
                "unsupported statement in trait impl method body",
            ));
        }
    };
    if path.first().map(String::as_str) != Some("self") || path.len() < 2 {
        return Err(Diagnostic::new(
            "E-PARSE",
            line,
            "trait impl method statements must access `self` fields",
        ));
    }
    Ok(())
}
