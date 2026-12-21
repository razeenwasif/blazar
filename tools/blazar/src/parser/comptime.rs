//! Bounded compile-time metaprogramming (`comptime`) parser.
use super::*;
use TokenKind::*;

const MAX_CT_DEPTH: usize = 32;

impl Parser {
    pub(super) fn ct_fn(&mut self) -> Result<CtFn, Diagnostic> {
        let line = self.expect(KwComptime, "expected `comptime`")?;
        self.expect(KwFn, "expected `fn`")?;
        let (name, _) = self.expect_ident("function name")?;
        let param = if self.peek().kind == LAngle {
            self.advance();
            let (tp, _) = self.expect_ident("type parameter")?;
            self.expect(RAngle, "expected `>`")?;
            Some(tp)
        } else {
            None
        };
        self.expect(LParen, "expected `(`")?;
        self.expect(RParen, "expected `)`")?;
        if self.peek().kind == Arrow {
            let arrow_line = self.advance().line;
            return Err(Diagnostic::new(
                "E-CT-001",
                arrow_line,
                "compile-time functions cannot have runtime return annotations",
            ));
        }
        let body = self.ct_stmt_block(0)?;
        Ok(CtFn {
            name,
            param,
            body,
            line,
        })
    }

    pub(super) fn ct_block(&mut self) -> Result<Vec<CtStmt>, Diagnostic> {
        self.expect(KwComptime, "expected `comptime`")?;
        self.ct_stmt_block(0)
    }

    fn ct_stmt_block(&mut self, depth: usize) -> Result<Vec<CtStmt>, Diagnostic> {
        let open_line = self.expect(LBrace, "expected `{`")?;
        if depth > MAX_CT_DEPTH {
            return Err(Diagnostic::new(
                "E-PARSE",
                open_line,
                format!("comptime nesting exceeds maximum depth of {MAX_CT_DEPTH}"),
            ));
        }

        let mut stmts = Vec::new();
        while self.peek().kind != RBrace {
            if self.peek().kind == Eof {
                return Err(self.err("unexpected end of file in comptime block"));
            }
            stmts.push(self.ct_stmt(depth)?);
        }
        self.expect(RBrace, "expected `}` to close comptime block")?;
        Ok(stmts)
    }

    fn ct_stmt(&mut self, depth: usize) -> Result<CtStmt, Diagnostic> {
        match &self.peek().kind {
            KwLet => Err(Diagnostic::new(
                "E-CT-001",
                self.peek().line,
                "runtime bindings are unavailable in comptime",
            )),
            KwFor => {
                let line = self.advance().line;
                let (binding, _) = self.expect_ident("loop binding")?;
                self.expect(KwIn, "expected `in`")?;
                self.expect(At, "expected `@`")?;
                let (intr, intr_line) = self.expect_ident("reflection intrinsic")?;
                let is_regions = match intr.as_str() {
                    "fields" => false,
                    "regions" => true,
                    _ => {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            intr_line,
                            format!("expected `fields` or `regions`, got `{intr}`"),
                        ));
                    }
                };
                self.expect(LParen, "expected `(`")?;
                let (type_name, _) = self.expect_ident("type name")?;
                self.expect(RParen, "expected `)`")?;
                let body = self.ct_stmt_block(depth + 1)?;
                Ok(CtStmt {
                    line,
                    kind: CtKind::For(binding, is_regions, type_name, body),
                })
            }
            KwIf => {
                let line = self.advance().line;
                let negated = if self.peek().kind == Bang {
                    self.advance();
                    true
                } else {
                    false
                };
                self.expect(At, "expected `@`")?;
                let (intr, intr_line) = self.expect_ident("`has_trait`")?;
                if intr != "has_trait" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        intr_line,
                        format!("expected `has_trait`, got `{intr}`"),
                    ));
                }
                self.expect(LParen, "expected `(`")?;
                let ty = self.ct_type()?;
                self.expect(Comma, "expected `,`")?;
                let (trait_name, _) = self.expect_ident("trait name")?;
                self.expect(RParen, "expected `)`")?;
                let body = self.ct_stmt_block(depth + 1)?;
                Ok(CtStmt {
                    line,
                    kind: CtKind::If(negated, ty, trait_name, body),
                })
            }
            At => {
                let line = self.advance().line;
                let (intr, intr_line) = self.expect_ident("comptime intrinsic")?;
                match intr.as_str() {
                    "compile_error" => {
                        self.expect(LParen, "expected `(`")?;
                        let parts = self.ct_text_list()?;
                        self.expect(RParen, "expected `)`")?;
                        self.expect(Semi, "expected `;`")?;
                        Ok(CtStmt {
                            line,
                            kind: CtKind::Error(parts),
                        })
                    }
                    "field_type" => {
                        let ty = self.ct_field_type_args()?;
                        self.expect(Semi, "expected `;`")?;
                        Ok(CtStmt {
                            line,
                            kind: CtKind::Inspect(ty),
                        })
                    }
                    _ => Err(Diagnostic::new(
                        "E-PARSE",
                        intr_line,
                        format!("unsupported comptime intrinsic `@{intr}`"),
                    )),
                }
            }
            Ident(_) => {
                let (name, line) = self.expect_ident("comptime statement")?;
                if self.peek().kind == ColonColon {
                    return Err(Diagnostic::new(
                        "E-CT-001",
                        line,
                        format!("forbidden runtime access `{name}::...` in `comptime`"),
                    ));
                }
                let arg = if self.peek().kind == LAngle {
                    self.advance();
                    let (ty, _) = self.expect_ident("type argument")?;
                    self.expect(RAngle, "expected `>`")?;
                    Some(ty)
                } else {
                    None
                };
                self.expect(LParen, "expected `(`")?;
                if self.peek().kind != RParen {
                    return Err(Diagnostic::new(
                        "E-CT-001",
                        line,
                        "runtime arguments are unavailable in comptime",
                    ));
                }
                self.advance();
                self.expect(Semi, "expected `;`")?;
                Ok(CtStmt {
                    line,
                    kind: CtKind::Call(name, arg),
                })
            }
            _ => Err(self.err("unexpected token in comptime block")),
        }
    }

    fn ct_type(&mut self) -> Result<CtType, Diagnostic> {
        match &self.peek().kind {
            At => {
                self.advance();
                let (intr, intr_line) = self.expect_ident("`field_type`")?;
                if intr != "field_type" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        intr_line,
                        format!("expected `field_type`, got `{intr}`"),
                    ));
                }
                self.ct_field_type_args()
            }
            Ident(_) => {
                let (ident, _) = self.expect_ident("type")?;
                if self.peek().kind == Dot {
                    self.advance();
                    self.expect(KwType, "expected `type`")?;
                    Ok(CtType::Member(ident))
                } else {
                    Ok(CtType::Named(ident))
                }
            }
            _ => Err(self.err("expected type expression in comptime")),
        }
    }

    fn ct_field_type_args(&mut self) -> Result<CtType, Diagnostic> {
        self.expect(LParen, "expected `(`")?;
        let (ty_name, _) = self.expect_ident("type name")?;
        self.expect(Comma, "expected `,`")?;
        let field_name = self.expect_string("field name string")?;
        self.expect(RParen, "expected `)`")?;
        Ok(CtType::Field(ty_name, field_name))
    }

    fn ct_text_list(&mut self) -> Result<Vec<CtText>, Diagnostic> {
        let mut parts = vec![self.ct_text_atom()?];
        while self.peek().kind == Plus {
            self.advance();
            parts.push(self.ct_text_atom()?);
        }
        Ok(parts)
    }

    fn ct_text_atom(&mut self) -> Result<CtText, Diagnostic> {
        match &self.peek().kind {
            Str(_) => Ok(CtText::Literal(self.expect_string("string literal")?)),
            Ident(_) => {
                let (binding, _) = self.expect_ident("binding name")?;
                self.expect(Dot, "expected `.`")?;
                let (member, member_line) = self.expect_ident("`name`")?;
                if member != "name" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        member_line,
                        format!("expected `name`, got `{member}`"),
                    ));
                }
                Ok(CtText::Name(binding))
            }
            At => {
                self.advance();
                let (intr, intr_line) = self.expect_ident("`type_name`")?;
                if intr != "type_name" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        intr_line,
                        format!("expected `type_name`, got `{intr}`"),
                    ));
                }
                self.expect(LParen, "expected `(`")?;
                let ty = self.ct_type()?;
                self.expect(RParen, "expected `)`")?;
                Ok(CtText::TypeName(ty))
            }
            _ => Err(self.err("expected string literal, `<binding>.name`, or `@type_name(...)`")),
        }
    }
}
