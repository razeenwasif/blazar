//! Synchronous, single-field owners and explicit consuming method signatures.
use super::*;
use TokenKind::*;

impl Parser {
    pub(super) fn is_linear_fn(&self, owners: &HashSet<String>) -> bool {
        let mut depth = 0;
        let mut linear = false;
        for tokens in self.tokens[self.pos..].windows(2) {
            match &tokens[0].kind {
                LBrace => depth += 1,
                RBrace if depth <= 1 => break,
                RBrace => depth -= 1,
                KwView | KwDomain => return false,
                Ident(n) if depth == 0 && n == "Cell" && tokens[1].kind == LAngle => return false,
                Ident(n)
                    if owners.contains(n)
                        || (n == "fetch_response" && tokens[1].kind == LParen) =>
                {
                    linear = true
                }
                Ident(n) if depth == 0 && n == "Result" && tokens[1].kind == LAngle => {
                    linear = true
                }
                _ => (),
            }
        }
        linear
    }

    fn fixed(&mut self, name: &str) -> Result<(), Diagnostic> {
        let (got, line) = self.expect_ident(name)?;
        if got != name {
            return Err(Diagnostic::new(
                "E-PARSE",
                line,
                format!("expected {name}, got {got}"),
            ));
        }
        Ok(())
    }

    pub(super) fn linear_type(&mut self) -> Result<LinearType, Diagnostic> {
        let line = self.expect(KwLinear, "expected linear")?;
        self.expect(KwStruct, "expected struct")?;
        let (name, _) = self.expect_ident("linear type")?;
        self.expect(LBrace, "expected {")?;
        let (field, _) = self.expect_ident("field")?;
        self.expect(Colon, "expected :")?;
        let (field_ty, _) = self.expect_ident("u64")?;
        if !matches!(field_ty.as_str(), "u64" | "i32") {
            return Err(self.err("expected u64"));
        }

        if self.peek().kind == Comma {
            self.advance();
        }
        self.expect(RBrace, "expected }")?;
        if self.peek().kind != KwImpl && self.tokens.iter().any(|t| t.kind == KwAsync) {
            // Opaque declarations can identify a missing protocol but cannot
            // be constructed or emitted by this single-field subset.
            return Ok(LinearType {
                name,
                field,
                methods: Vec::new(),
                line,
                opaque: true,
            });
        }
        if field_ty != "u64" {
            return Err(self.err("only u64 owner implementations are supported"));
        }
        self.expect(KwImpl, "expected implementation")?;
        if matches!(&self.peek().kind,Ident(n) if n=="Drop") {
            return Err(Diagnostic::new(
                "E-LIN-004",
                self.peek().line,
                "linear owners cannot implement Drop",
            ));
        }
        self.fixed(&name)?;
        self.expect(LBrace, "expected {")?;
        self.expect(KwPub, "expected pub fn begin")?;
        self.expect(KwFn, "expected fn")?;
        self.fixed("begin")?;
        self.expect(LParen, "expected (")?;
        self.fixed(&field)?;
        self.expect(Colon, "expected :")?;
        self.fixed("u64")?;
        self.expect(RParen, "expected )")?;
        self.expect(Arrow, "expected ->")?;
        self.expect(KwSelfType, "expected Self")?;
        self.expect(LBrace, "expected {")?;
        self.expect(KwSelfType, "expected Self")?;
        self.expect(LBrace, "expected {")?;
        self.fixed(&field)?;
        self.expect(RBrace, "expected }")?;
        self.expect(RBrace, "expected }")?;
        let mut methods = Vec::new();
        while self.peek().kind != RBrace {
            self.expect(KwPub, "expected pub consume fn")?;
            self.expect(KwConsume, "expected consume")?;
            self.expect(KwFn, "expected fn")?;
            let (method, _) = self.expect_ident("consuming method")?;
            self.expect(LParen, "expected (")?;
            self.expect(KwSelfValue, "expected self")?;
            let arg = if self.peek().kind == Comma {
                self.advance();
                self.expect_ident("argument")?;
                self.expect(Colon, "expected :")?;
                self.expect(Amp, "expected &")?;
                match self.expect_ident("argument type")?.0.as_str() {
                    "str" => LArg::Text,
                    "StreamError" => LArg::Error,
                    _ => return Err(self.err("expected str or StreamError")),
                }
            } else {
                LArg::None
            };
            self.expect(RParen, "expected )")?;
            self.expect(LBrace, "expected {")?;
            self.expect(RBrace, "only empty fixture methods are supported")?;
            methods.push((method, arg));
        }
        self.advance();
        Ok(LinearType {
            opaque: false,
            name,
            field,
            methods,
            line,
        })
    }

    pub(super) fn linear_fn(&mut self) -> Result<LinearFn, Diagnostic> {
        let public = self.peek().kind == KwPub;
        if public {
            self.advance();
        }
        let line = self.expect(KwFn, "expected fn")?;
        let (name, _) = self.expect_ident("function")?;
        self.expect(LParen, "expected (")?;
        let mut params = Vec::new();
        while self.peek().kind != RParen {
            let (local, _) = self.expect_ident("parameter")?;
            self.expect(Colon, "expected :")?;
            let (ty, _) = self.expect_ident("parameter type")?;
            if self.peek().kind == LAngle {
                return Err(Diagnostic::new(
                    "E-LIN-004",
                    line,
                    "aggregate linear parameters are unsupported",
                ));
            }
            params.push((local, ty));
            if self.peek().kind != Comma {
                break;
            }
            self.advance();
        }
        self.expect(RParen, "expected )")?;
        let ret = if self.peek().kind == Arrow {
            self.advance();
            let (ty, _) = self.expect_ident("return type")?;
            if ty == "Result" {
                self.expect(LAngle, "expected <")?;
                self.fixed("String")?;
                self.expect(Comma, "expected ,")?;
                self.fixed("StreamError")?;
                self.expect(RAngle, "expected >")?;
                LRet::Result
            } else {
                LRet::Owner(ty)
            }
        } else {
            LRet::Unit
        };
        let body = self.linear_block(0)?;
        Ok(LinearFn {
            name,
            line,
            public,
            params,
            ret,
            body,
        })
    }
}
