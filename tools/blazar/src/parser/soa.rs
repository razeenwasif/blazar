use super::*;

impl Parser {
    fn soa_word(&mut self, word: &str) -> Result<(), Diagnostic> {
        if matches!(&self.peek().kind,TokenKind::Ident(n) if n==word) {
            self.advance();
            Ok(())
        } else {
            Err(self.err(format!("expected `{word}`")))
        }
    }

    pub(super) fn flat_record(&mut self) -> Result<FlatRecord, Diagnostic> {
        let type_error = match self.peek().kind {
            TokenKind::KwStruct => "E-LAYOUT-002",
            _ => "E-TYPE", // contextual snapshot declaration
        };
        let line = self.advance().line;
        let (name, _) = self.expect_ident("struct name")?;
        self.expect(TokenKind::LBrace, "expected `{` after struct name")?;

        let mut fields = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in struct body"));
            }
            let (field_name, _) = self.expect_ident("field name")?;
            self.expect(TokenKind::Colon, "expected `:` after field name")?;
            self.check_stored_type()?;
            let ty = self.parse_flat_field_type(type_error)?;
            fields.push((field_name, ty));

            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else if self.peek().kind != TokenKind::RBrace {
                return Err(self.err("expected `,` or `}` after struct field"));
            }
        }
        self.expect(TokenKind::RBrace, "expected `}` to close struct")?;

        Ok(FlatRecord { name, fields, line })
    }

    fn parse_flat_field_type(&mut self, type_error: &'static str) -> Result<String, Diagnostic> {
        let tok_line = self.peek().line;
        match &self.peek().kind {
            TokenKind::Ident(_) => {
                let (ty, line) = self.expect_ident("field type")?;
                if matches!(self.peek().kind, TokenKind::LAngle | TokenKind::ColonColon) {
                    return Err(Diagnostic::new(
                        type_error,
                        line,
                        format!("unsupported generic or path field type `{ty}` in flat record"),
                    ));
                }
                Ok(ty)
            }
            TokenKind::Amp
            | TokenKind::LParen
            | TokenKind::LBracket
            | TokenKind::KwImpl
            | TokenKind::KwLinear => Err(Diagnostic::new(
                type_error,
                tok_line,
                "unsupported non-scalar field type in flat record",
            )),
            _ => Err(self.err("expected field type")),
        }
    }

    pub(super) fn soa_fn(&mut self) -> Result<SoaFn, Diagnostic> {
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

        let (rows_binding, _) = self.checked_binding("rows parameter name")?;
        self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
        self.expect(TokenKind::Amp, "expected `&` in `SoA` parameter type")?;
        let mutable = self.peek().kind == TokenKind::KwMut;
        if mutable {
            self.advance();
        }
        self.soa_word("SoA")?;
        self.expect(TokenKind::LAngle, "expected `<` after `SoA`")?;
        let (row_ty, row_line) = self
            .expect_ident("SoA element type")
            .map_err(|e| Diagnostic::new("E-LAYOUT-002", e.line, "expected plain record type"))?;
        if row_ty == "StreamGuard"
            || matches!(self.peek().kind, TokenKind::LAngle | TokenKind::ColonColon)
        {
            return Err(Diagnostic::new(
                "E-LAYOUT-002",
                row_line,
                format!("unsupported `SoA` element type `{row_ty}`"),
            ));
        }
        self.expect(TokenKind::RAngle, "expected `>` after SoA element type")?;

        let offset_param = if self.peek().kind == TokenKind::Comma {
            self.advance();
            if self.peek().kind == TokenKind::RParen {
                None
            } else {
                let (pname, pname_line) = self.checked_binding("offset parameter name")?;
                if pname == rows_binding {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        pname_line,
                        format!("duplicate parameter name `{pname}`"),
                    ));
                }
                self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
                let (pty, pty_line) = self.expect_ident("`f32`")?;
                if pty != "f32" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        pty_line,
                        format!("expected `f32`, found `{pty}`"),
                    ));
                }
                if self.peek().kind == TokenKind::Comma {
                    self.advance();
                }
                Some(pname)
            }
        } else {
            None
        };
        self.expect(TokenKind::RParen, "expected `)` after parameters")?;

        let has_result_ret = if self.peek().kind == TokenKind::Arrow {
            let arrow_line = self.advance().line;
            if self.peek().kind == TokenKind::Amp {
                return Err(Diagnostic::new(
                    "E-LAYOUT-001",
                    arrow_line,
                    "cannot return contiguous row reference from `SoA`",
                ));
            }
            let (res_ty, res_line) = self.expect_ident("`Result`")?;
            if res_ty != "Result" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    res_line,
                    format!("expected `Result`, found `{res_ty}`"),
                ));
            }
            self.expect(TokenKind::LAngle, "expected `<` after `Result`")?;
            self.expect(
                TokenKind::LParen,
                "expected `(` in `Result<(), AllocError>`",
            )?;
            self.expect(
                TokenKind::RParen,
                "expected `)` in `Result<(), AllocError>`",
            )?;
            self.expect(TokenKind::Comma, "expected `,` after `()`")?;
            let (err_ty, err_line) = self.expect_ident("`AllocError`")?;
            if err_ty != "AllocError" {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    err_line,
                    format!("expected `AllocError`, found `{err_ty}`"),
                ));
            }
            self.expect(TokenKind::RAngle, "expected `>` after `AllocError`")?;
            true
        } else {
            false
        };

        self.expect(TokenKind::LBrace, "expected `{` before function body")?;

        if self.peek().kind == TokenKind::RBrace {
            if has_result_ret || offset_param.is_some() {
                return Err(self.err("expected function body"));
            }
            self.advance();
            return Ok(SoaFn {
                public,
                name,
                row: row_ty,
                line,
                body: SoaBody::Empty { mutable },
            });
        }

        // Handle standalone R10 (`let (ys1, ys2) = rows.cols_mut::<y, y>(); ...`)
        // and contiguous row access/return errors before requiring the full A10 body.
        match &self.peek().kind {
            TokenKind::KwLet => {
                self.parse_soa_cols_mut_only(&rows_binding, offset_param.as_deref())?;
                return Err(self.err("unsupported `SoA` function body"));
            }
            TokenKind::KwReturn => {
                let ret_line = self.advance().line;
                if self.peek().kind == TokenKind::Amp {
                    return Err(Diagnostic::new(
                        "E-LAYOUT-001",
                        ret_line,
                        "cannot return contiguous row reference from `SoA`",
                    ));
                }
                return Err(self.err("unsupported `return` statement in `SoA` function"));
            }
            TokenKind::Amp => {
                let amp_line = self.advance().line;
                if self.peek().kind == TokenKind::KwMut {
                    self.advance();
                }
                if matches!(&self.peek().kind, TokenKind::Ident(id) if id == &rows_binding) {
                    return Err(Diagnostic::new(
                        "E-LAYOUT-001",
                        amp_line,
                        "cannot fabricate contiguous row reference from `SoA`",
                    ));
                }
                return Err(self.err("unexpected `&` in `SoA` function body"));
            }
            _ => {}
        }

        // Statement 1: `rows.push(Row { field: lit, ... })?;`
        self.soa_word(&rows_binding)?;
        if self.peek().kind == TokenKind::LBracket {
            return Err(Diagnostic::new(
                "E-LAYOUT-001",
                self.peek().line,
                "contiguous row indexing on `SoA` is not allowed",
            ));
        }
        self.expect(TokenKind::Dot, "expected `.` after rows binding")?;
        let (method, method_line) = self.expect_ident("`push`")?;
        if matches!(
            method.as_str(),
            "row" | "row_ref" | "row_mut" | "get" | "get_mut" | "as_slice" | "as_mut_slice"
        ) {
            return Err(Diagnostic::new(
                "E-LAYOUT-001",
                method_line,
                format!("contiguous row access `{method}` on `SoA` is not allowed"),
            ));
        }
        if !mutable {
            return Err(self.err("expected mutable column storage"));
        }
        if method != "push" {
            return Err(Diagnostic::new(
                "E-PARSE",
                method_line,
                format!("expected `push`, found `{method}`"),
            ));
        }
        self.expect(TokenKind::LParen, "expected `(` after `push`")?;
        self.soa_word(&row_ty)?;
        self.expect(TokenKind::LBrace, "expected `{` after record name")?;

        let mut values = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in record literal"));
            }
            let (fname, _) = self.expect_ident("field name")?;
            self.expect(TokenKind::Colon, "expected `:` after field name")?;
            let val = self.parse_soa_literal()?;
            values.push((fname, val));

            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else if self.peek().kind != TokenKind::RBrace {
                return Err(self.err("expected `,` or `}` after field value"));
            }
        }
        self.expect(TokenKind::RBrace, "expected `}` after record literal")?;
        self.expect(TokenKind::RParen, "expected `)` after `push` argument")?;
        self.expect(TokenKind::Question, "expected `?` after `push(...)`")?;
        self.expect(TokenKind::Semi, "expected `;` after `push(...)`")?;

        // Statement 2: `let (ys, heights) = rows.cols_mut::<y, height>();`
        let (ys_binding, heights_binding, first, second) =
            self.parse_soa_cols_mut(&rows_binding, offset_param.as_deref())?;

        let offset_name = offset_param.ok_or_else(|| {
            self.err("expected `offset: f32` parameter for compact `SoA` function")
        })?;
        if !has_result_ret {
            return Err(self.err("expected `-> Result<(), AllocError>` for compact `SoA` function"));
        }

        // Statement 3: `let mut cursor = offset;`
        self.expect(TokenKind::KwLet, "expected `let`")?;
        self.expect(TokenKind::KwMut, "expected `mut` after `let`")?;
        let (cursor_binding, cursor_line) = self.checked_binding("cursor binding")?;
        if cursor_binding == rows_binding
            || cursor_binding == offset_name
            || cursor_binding == ys_binding
            || cursor_binding == heights_binding
        {
            return Err(Diagnostic::new(
                "E-PARSE",
                cursor_line,
                format!("binding `{cursor_binding}` shadows an existing binding"),
            ));
        }
        self.expect(TokenKind::Eq, "expected `=` after cursor binding")?;
        self.soa_word(&offset_name)?;
        self.expect(TokenKind::Semi, "expected `;` after `let mut` statement")?;

        // Statement 4: `for i in 0..ys.len() { ys[i] = cursor; cursor += heights[i]; }`
        self.expect(TokenKind::KwFor, "expected `for`")?;
        let (idx_binding, idx_line) = self.checked_binding("loop index binding")?;
        if idx_binding == rows_binding
            || idx_binding == offset_name
            || idx_binding == ys_binding
            || idx_binding == heights_binding
            || idx_binding == cursor_binding
        {
            return Err(Diagnostic::new(
                "E-PARSE",
                idx_line,
                format!("binding `{idx_binding}` shadows an existing binding"),
            ));
        }
        self.expect(TokenKind::KwIn, "expected `in` after loop index")?;
        if self.peek().kind != TokenKind::Int(0) {
            return Err(self.err("expected `0` at start of range"));
        }
        self.advance();
        self.expect(TokenKind::DotDot, "expected `..` in range")?;
        self.soa_word(&ys_binding)?;
        self.expect(TokenKind::Dot, "expected `.` before `len()`")?;
        self.soa_word("len")?;
        self.expect(TokenKind::LParen, "expected `(` after `len`")?;
        self.expect(TokenKind::RParen, "expected `)` after `len(`")?;
        self.expect(TokenKind::LBrace, "expected `{` before `for` loop body")?;

        // `ys[i] = cursor;`
        self.soa_word(&ys_binding)?;
        self.expect(TokenKind::LBracket, "expected `[`")?;
        self.soa_word(&idx_binding)?;
        self.expect(TokenKind::RBracket, "expected `]`")?;
        self.expect(TokenKind::Eq, "expected `=`")?;
        self.soa_word(&cursor_binding)?;
        self.expect(TokenKind::Semi, "expected `;`")?;

        // `cursor += heights[i];`
        self.soa_word(&cursor_binding)?;
        self.expect(TokenKind::PlusEq, "expected `+=`")?;
        self.soa_word(&heights_binding)?;
        self.expect(TokenKind::LBracket, "expected `[`")?;
        self.soa_word(&idx_binding)?;
        self.expect(TokenKind::RBracket, "expected `]`")?;
        self.expect(TokenKind::Semi, "expected `;`")?;
        self.expect(TokenKind::RBrace, "expected `}` after `for` loop body")?;

        // Statement 5: `Ok(())`
        self.soa_word("Ok")?;
        self.expect(TokenKind::LParen, "expected `(` after `Ok`")?;
        self.expect(TokenKind::LParen, "expected `(` in `Ok(())`")?;
        self.expect(TokenKind::RParen, "expected `)` in `Ok(())`")?;
        self.expect(TokenKind::RParen, "expected `)` after `Ok(())`")?;
        self.expect(TokenKind::RBrace, "expected `}` to close function body")?;

        Ok(SoaFn {
            public,
            name,
            row: row_ty,
            line,
            body: SoaBody::Compact {
                values,
                first,
                second,
            },
        })
    }

    fn parse_soa_cols_mut_only(
        &mut self,
        rows_binding: &str,
        offset_param: Option<&str>,
    ) -> Result<(), Diagnostic> {
        self.expect(TokenKind::KwLet, "expected `let`")?;
        if self.peek().kind != TokenKind::LParen {
            if matches!(
                self.peek().kind,
                TokenKind::Ident(_) | TokenKind::Underscore
            ) {
                self.advance();
            } else {
                return Err(self.err("expected binding after `let`"));
            }
            self.expect(TokenKind::Eq, "expected `=`")?;
            if self.peek().kind == TokenKind::Amp {
                let amp_line = self.advance().line;
                if self.peek().kind == TokenKind::KwMut {
                    self.advance();
                }
                if matches!(&self.peek().kind, TokenKind::Ident(id) if id == rows_binding) {
                    return Err(Diagnostic::new(
                        "E-LAYOUT-001",
                        amp_line,
                        "cannot fabricate contiguous row reference from `SoA`",
                    ));
                }
            } else if matches!(&self.peek().kind, TokenKind::Ident(id) if id == rows_binding) {
                let id_line = self.advance().line;
                if self.peek().kind == TokenKind::LBracket {
                    return Err(Diagnostic::new(
                        "E-LAYOUT-001",
                        id_line,
                        "contiguous row indexing on `SoA` is not allowed",
                    ));
                }
                if self.peek().kind == TokenKind::Dot {
                    self.advance();
                    if matches!(
                        &self.peek().kind,
                        TokenKind::Ident(m)
                            if matches!(
                                m.as_str(),
                                "row"
                                    | "row_ref"
                                    | "row_mut"
                                    | "get"
                                    | "get_mut"
                                    | "as_slice"
                                    | "as_mut_slice"
                            )
                    ) {
                        return Err(Diagnostic::new(
                            "E-LAYOUT-001",
                            id_line,
                            "contiguous row access on `SoA` is not allowed",
                        ));
                    }
                }
            }
            return Err(self.err("unsupported `let` statement in `SoA` function"));
        }
        self.parse_soa_cols_mut_inner(rows_binding, offset_param)?;
        Ok(())
    }

    fn parse_soa_cols_mut(
        &mut self,
        rows_binding: &str,
        offset_param: Option<&str>,
    ) -> Result<(String, String, String, String), Diagnostic> {
        self.expect(TokenKind::KwLet, "expected `let`")?;
        self.parse_soa_cols_mut_inner(rows_binding, offset_param)
    }

    fn parse_soa_cols_mut_inner(
        &mut self,
        rows_binding: &str,
        offset_param: Option<&str>,
    ) -> Result<(String, String, String, String), Diagnostic> {
        self.expect(TokenKind::LParen, "expected `(` in `let (first, second)`")?;
        let (ys_binding, ys_line) = self.checked_binding("first column binding")?;
        if ys_binding == rows_binding || Some(ys_binding.as_str()) == offset_param {
            return Err(Diagnostic::new(
                "E-PARSE",
                ys_line,
                format!("binding `{ys_binding}` shadows an existing binding"),
            ));
        }
        self.expect(TokenKind::Comma, "expected `,` after first column binding")?;
        let (heights_binding, heights_line) = self.checked_binding("second column binding")?;
        if heights_binding == ys_binding
            || heights_binding == rows_binding
            || Some(heights_binding.as_str()) == offset_param
        {
            return Err(Diagnostic::new(
                "E-PARSE",
                heights_line,
                format!("binding `{heights_binding}` shadows an existing binding"),
            ));
        }
        self.expect(TokenKind::RParen, "expected `)` after column bindings")?;
        self.expect(TokenKind::Eq, "expected `=` after column bindings")?;

        self.soa_word(rows_binding)?;
        self.expect(TokenKind::Dot, "expected `.` after rows binding")?;
        self.soa_word("cols_mut")?;
        self.expect(TokenKind::ColonColon, "expected `::` after `cols_mut`")?;
        self.expect(TokenKind::LAngle, "expected `<` after `cols_mut::`")?;
        let (first, first_line) = self.expect_ident("first column field")?;
        self.expect(TokenKind::Comma, "expected `,` between column fields")?;
        let (second, _) = self.expect_ident("second column field")?;
        if first == second {
            return Err(Diagnostic::new(
                "E-LAYOUT-001",
                first_line,
                format!("column `{first}` cannot be borrowed mutably twice"),
            ));
        }
        self.expect(TokenKind::RAngle, "expected `>` after column fields")?;
        self.expect(TokenKind::LParen, "expected `(` after `cols_mut::<...>`")?;
        self.expect(TokenKind::RParen, "expected `)` after `cols_mut::<...>(`")?;
        self.expect(TokenKind::Semi, "expected `;` after `cols_mut` statement")?;

        Ok((ys_binding, heights_binding, first, second))
    }

    fn parse_soa_literal(&mut self) -> Result<String, Diagnostic> {
        match &self.peek().kind {
            TokenKind::KwTrue => {
                self.advance();
                Ok("true".to_string())
            }
            TokenKind::KwFalse => {
                self.advance();
                Ok("false".to_string())
            }
            TokenKind::Int(n) => {
                let s = n.to_string();
                self.advance();
                Ok(s)
            }
            TokenKind::Decimal(_) => {
                let tok = self.advance();
                if let TokenKind::Decimal(s) = tok.kind {
                    Ok(s)
                } else {
                    unreachable!()
                }
            }
            _ => Err(self.err("expected scalar literal")),
        }
    }
}
