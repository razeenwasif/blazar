// Inline trait sink (SPEC §15, CORPUS A09).
//
// Accepts exactly one checked shape (identifiers may be renamed):
//
//   trait DeltaSink { fn on_delta(&mut self, chunk: &str); fn on_done(&mut self); }
//
//   [pub] fn f(chunks: &[&str]) -> (String, bool) {
//       comptime { ... }                        // zero or more, checks only
//       let mut out = String::new();
//       let mut done = false;
//       let mut sink = impl DeltaSink {
//           fn on_delta(&mut self, chunk: &str) { out.push_str(chunk); }
//           fn on_done(&mut self) { done = true; }
//       };
//       for &c in chunks { sink.on_delta(c); }
//       sink.on_done();
//       (out, done)
//   }
//
// Anything else fails closed with `E-PARSE`; a sink that is returned or
// used as the tail expression fails with `E-CAPTURE-002`.

use super::*;

const SINK_DELTA: &str = "on_delta";
const SINK_DONE: &str = "on_done";

impl Parser {
    /// Parses `trait NAME { fn on_delta(&mut self, chunk: &str); fn on_done(&mut self); }`.
    /// Returns the trait name and the line of the `trait` keyword.
    pub(super) fn sink_trait(&mut self) -> Result<(String, usize), Diagnostic> {
        let line = self.expect(TokenKind::KwTrait, "expected `trait`")?;
        let (name, _) = self.expect_ident("trait name")?;
        self.expect(TokenKind::LBrace, "expected `{` after trait name")?;
        self.sink_trait_method(SINK_DELTA, true)?;
        self.sink_trait_method(SINK_DONE, false)?;
        self.expect(TokenKind::RBrace, "expected `}` to close trait")?;
        Ok((name, line))
    }

    /// Parses one inline-sink function (see module docs) and returns its checked description.
    pub(super) fn sink_fn(&mut self) -> Result<Sink, Diagnostic> {
        let public = self.peek().kind == TokenKind::KwPub;
        if public {
            self.advance();
        }
        let line = self.expect(TokenKind::KwFn, "expected `fn`")?;
        let (name, _) = self.expect_ident("function name")?;

        // Signature: (chunks: &[&str]) -> (String, bool)
        self.expect(TokenKind::LParen, "expected `(` after function name")?;
        let (chunks, _) = self.expect_ident("chunks parameter")?;
        self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
        self.expect(TokenKind::Amp, "expected `&[&str]` parameter type")?;
        self.expect(TokenKind::LBracket, "expected `&[&str]` parameter type")?;
        self.sink_str_ref()?;
        self.expect(TokenKind::RBracket, "expected `]` in `&[&str]`")?;
        self.expect(TokenKind::RParen, "expected `)` after parameters")?;
        self.expect(TokenKind::Arrow, "expected `-> (String, bool)`")?;
        if self.peek().kind == TokenKind::KwImpl {
            return Err(Diagnostic::new(
                "E-CAPTURE-002",
                line,
                "inline sink cannot escape its captures",
            ));
        }
        self.expect(TokenKind::LParen, "expected `(String, bool)` return type")?;
        self.sink_word("String")?;
        self.expect(TokenKind::Comma, "expected `,` in return type")?;
        self.sink_word("bool")?;
        self.expect(TokenKind::RParen, "expected `)` closing return type")?;
        self.expect(TokenKind::LBrace, "expected `{` before function body")?;

        // Comptime checks: checked and kept for diagnostics, never emitted at runtime.
        let mut checks = Vec::new();
        while self.peek().kind == TokenKind::KwComptime {
            checks.push(self.ct_block()?);
        }

        // let mut out = String::new();
        self.expect(TokenKind::KwLet, "expected `let` for capture `out`")?;
        self.expect(TokenKind::KwMut, "expected `mut` for capture `out`")?;
        let (out, _) = self.expect_ident("capture name")?;
        self.expect(TokenKind::Eq, "expected `=` in capture `out`")?;
        self.sink_word("String")?;
        self.expect(TokenKind::ColonColon, "expected `String::new()`")?;
        self.sink_word("new")?;
        self.expect(TokenKind::LParen, "expected `String::new()`")?;
        self.expect(TokenKind::RParen, "expected `String::new()`")?;
        self.expect(TokenKind::Semi, "expected `;` after capture `out`")?;

        // let mut done = false;
        self.expect(TokenKind::KwLet, "expected `let` for capture `done`")?;
        self.expect(TokenKind::KwMut, "expected `mut` for capture `done`")?;
        let (done, _) = self.expect_ident("capture name")?;
        self.expect(TokenKind::Eq, "expected `=` in capture `done`")?;
        self.expect(
            TokenKind::KwFalse,
            "expected `false` initializer for `done`",
        )?;
        self.expect(TokenKind::Semi, "expected `;` after capture `done`")?;

        if out == done || out == chunks || done == chunks {
            return Err(Diagnostic::new(
                "E-PARSE",
                line,
                "inline sink captures must be two distinct mutable locals",
            ));
        }

        // let mut sink = impl DeltaSink { ... };
        self.expect(TokenKind::KwLet, "expected `let` for inline sink")?;
        self.expect(TokenKind::KwMut, "expected `mut` for inline sink")?;
        let (sink, _) = self.expect_ident("sink name")?;
        self.expect(TokenKind::Eq, "expected `=` in inline sink")?;
        self.expect(TokenKind::KwImpl, "expected `impl` in inline sink")?;
        let (trait_name, _) = self.expect_ident("trait name after `impl`")?;
        self.expect(TokenKind::LBrace, "expected `{` after `impl` trait name")?;

        if sink == out || sink == done || sink == chunks {
            return Err(Diagnostic::new(
                "E-PARSE",
                line,
                "inline sink name must differ from its captures",
            ));
        }

        // fn on_delta(&mut self, chunk: &str) { out.push_str(chunk); }
        self.expect(TokenKind::KwFn, "expected `fn on_delta`")?;
        self.sink_word(SINK_DELTA)?;
        self.expect(TokenKind::LParen, "expected `(` after `on_delta`")?;
        self.sink_receiver()?;
        self.expect(TokenKind::Comma, "expected `,` after receiver")?;
        let (chunk, _) = self.expect_ident("chunk parameter")?;
        if chunk == out {
            return Err(self.err("chunk shadows captured output"));
        }
        self.expect(TokenKind::Colon, "expected `:` after chunk parameter")?;
        self.sink_str_ref()?;
        self.expect(
            TokenKind::RParen,
            "expected `)` after `on_delta` parameters",
        )?;
        self.expect(TokenKind::LBrace, "expected `{` in `on_delta`")?;
        self.sink_word(&out)?;
        self.expect(TokenKind::Dot, "expected `out.push_str(chunk)`")?;
        self.sink_word("push_str")?;
        self.expect(TokenKind::LParen, "expected `out.push_str(chunk)`")?;
        self.sink_word(&chunk)?;
        self.expect(TokenKind::RParen, "expected `out.push_str(chunk)`")?;
        self.expect(TokenKind::Semi, "expected `;` in `on_delta`")?;
        self.expect(TokenKind::RBrace, "expected `}` closing `on_delta`")?;

        // fn on_done(&mut self) { done = true; }
        self.expect(TokenKind::KwFn, "expected `fn on_done`")?;
        self.sink_word(SINK_DONE)?;
        self.expect(TokenKind::LParen, "expected `(` after `on_done`")?;
        self.sink_receiver()?;
        self.expect(TokenKind::RParen, "expected `)` after receiver")?;
        self.expect(TokenKind::LBrace, "expected `{` in `on_done`")?;
        self.sink_word(&done)?;
        self.expect(TokenKind::Eq, "expected `done = true`")?;
        self.expect(TokenKind::KwTrue, "expected `done = true`")?;
        self.expect(TokenKind::Semi, "expected `;` in `on_done`")?;
        self.expect(TokenKind::RBrace, "expected `}` closing `on_done`")?;

        self.expect(TokenKind::RBrace, "expected `}` closing inline sink")?;
        self.expect(TokenKind::Semi, "expected `;` after inline sink")?;

        // for &c in chunks { sink.on_delta(c); }
        self.expect(TokenKind::KwFor, "expected `for &x in chunks`")?;
        self.expect(TokenKind::Amp, "expected `&` pattern in loop")?;
        let (elem, _) = self.expect_ident("loop variable")?;
        if elem == sink {
            return Err(self.err("loop variable shadows inline sink"));
        }
        self.expect(TokenKind::KwIn, "expected `in` in loop")?;
        self.sink_word(&chunks)?;
        self.expect(TokenKind::LBrace, "expected `{` after loop head")?;
        self.sink_word(&sink)?;
        self.expect(TokenKind::Dot, "expected `sink.on_delta(x)`")?;
        self.sink_word(SINK_DELTA)?;
        self.expect(TokenKind::LParen, "expected `sink.on_delta(x)`")?;
        self.sink_word(&elem)?;
        self.expect(TokenKind::RParen, "expected `sink.on_delta(x)`")?;
        self.expect(TokenKind::Semi, "expected `;` after `on_delta` call")?;
        self.expect(TokenKind::RBrace, "expected `}` closing loop")?;

        // sink.on_done();
        self.sink_word(&sink)?;
        self.expect(TokenKind::Dot, "expected `sink.on_done()`")?;
        self.sink_word(SINK_DONE)?;
        self.expect(TokenKind::LParen, "expected `sink.on_done()`")?;
        self.expect(TokenKind::RParen, "expected `sink.on_done()`")?;
        self.expect(TokenKind::Semi, "expected `;` after `on_done` call")?;

        // Escape check before the tail: a sink may not be returned or used as the value.
        self.sink_escape_check(&sink)?;

        // (out, done)
        self.expect(TokenKind::LParen, "expected return tuple `(out, done)`")?;
        self.sink_word(&out)?;
        self.expect(TokenKind::Comma, "expected `,` in return tuple")?;
        self.sink_word(&done)?;
        self.expect(TokenKind::RParen, "expected `)` closing return tuple")?;
        self.expect(TokenKind::RBrace, "expected `}` closing function")?;

        Ok(Sink {
            name,
            public,
            line,
            trait_name,
            checks,
        })
    }

    /// Parses one trait method declaration in the exact DeltaSink shape.
    fn sink_trait_method(&mut self, method: &str, has_chunk: bool) -> Result<(), Diagnostic> {
        self.expect(TokenKind::KwFn, "expected `fn` in trait")?;
        self.sink_word(method)?;
        self.expect(TokenKind::LParen, "expected `(` after method name")?;
        self.sink_receiver()?;
        if has_chunk {
            self.expect(TokenKind::Comma, "expected `,` after receiver")?;
            self.expect_ident("chunk parameter")?;
            self.expect(TokenKind::Colon, "expected `:` after chunk parameter")?;
            self.sink_str_ref()?;
        }
        self.expect(TokenKind::RParen, "expected `)` after parameters")?;
        self.expect(TokenKind::Semi, "expected `;` after trait method")?;
        Ok(())
    }

    /// Consumes `&mut self`.
    fn sink_receiver(&mut self) -> Result<(), Diagnostic> {
        self.expect(TokenKind::Amp, "expected `&mut self` receiver")?;
        self.expect(TokenKind::KwMut, "expected `&mut self` receiver")?;
        self.expect(TokenKind::KwSelfValue, "expected `&mut self` receiver")?;
        Ok(())
    }

    /// Consumes `&str`.
    fn sink_str_ref(&mut self) -> Result<(), Diagnostic> {
        self.expect(TokenKind::Amp, "expected `&str`")?;
        self.sink_word("str")
    }

    /// Consumes the identifier `want` exactly.
    fn sink_word(&mut self, want: &str) -> Result<(), Diagnostic> {
        if matches!(&self.peek().kind, TokenKind::Ident(n) if n.as_str() == want) {
            self.advance();
            Ok(())
        } else {
            Err(self.err(format!("inline sink shape mismatch: expected `{want}`")))
        }
    }

    fn sink_escape_check(&self, sink: &str) -> Result<(), Diagnostic> {
        let escapes = self.tokens[self.pos..]
            .iter()
            .take_while(|t| t.kind != TokenKind::RBrace)
            .any(|t| matches!(&t.kind, TokenKind::Ident(n) if n == sink));
        if escapes {
            return Err(Diagnostic::new(
                "E-CAPTURE-002",
                self.peek().line,
                format!("inline sink `{sink}` escapes its defining function"),
            ));
        }
        Ok(())
    }
}

impl Sink {
    /// Emits the checked function only (the trait is emitted elsewhere).
    /// Locals are normalized to `__`-prefixed names. The sink is a private stack
    /// struct holding borrows of the two captures, so it allocates nothing on the heap.
    /// `checks` are compile-time only and emit no runtime code.
    pub(crate) fn rust(&self) -> String {
        let vis = if self.public { "pub " } else { "" };
        format!(
            "{vis}fn {name}(__chunks: &[&str]) -> (String, bool) {{
    struct __InlineSink<'a> {{ __out: &'a mut String, __done: &'a mut bool }}
    impl {trait_name} for __InlineSink<'_> {{
        fn on_delta(&mut self, __chunk: &str) {{ self.__out.push_str(__chunk); }}
        fn on_done(&mut self) {{ *self.__done = true; }}
    }}
    let mut __out = String::new();
    let mut __done = false;
    {{
        let mut __sink = __InlineSink {{ __out: &mut __out, __done: &mut __done }};
        for &__c in __chunks {{ __sink.on_delta(__c); }}
        __sink.on_done();
    }}
    (__out, __done)
}}
",
            name = self.name,
            trait_name = self.trait_name,
        )
    }
}
