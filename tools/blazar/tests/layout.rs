const A10: &str = include_str!("../examples/soa.blz");
fn reject(source: &str, code: &str) {
    let err = blazar::compile(source).expect_err("accepted invalid layout");
    assert_eq!(err.code, code, "{err:?}");
}
#[test]
fn movable_products_only() {
    for ty in [
        "StreamGuard",
        "CancellationToken",
        "String",
        "Pin<u64>",
        "Other",
    ] {
        reject(&format!("struct R {{a:{ty}}}"), "E-LAYOUT-002");
    }
    for row in ["StreamGuard", "Missing", "Empty"] {
        reject(
            &format!("struct Empty {{}} fn f(rows: &mut SoA<{row}>) {{}}"),
            "E-LAYOUT-002",
        );
    }
    reject("struct R {x:bool,x:u64}", "E-LAYOUT-002");
    reject("struct R {a_b:bool,c:u64,a:u64,b_c:u64}", "E-LAYOUT-002");
    let many = (0..33).map(|i| format!("f{i}:u64,")).collect::<String>();
    reject(&format!("struct R {{{many}}}"), "E-LAYOUT-002");
}
#[test]
fn selectors_and_literals_are_checked() {
    for pair in ["y, y", "height, height", "y, missing"] {
        reject(
            &A10.replace("::<y, height>", &format!("::<{pair}>")),
            "E-LAYOUT-001",
        );
    }
    for bad in ["unread: 1", "height: 0.0", "unknown: false"] {
        reject(&A10.replace("unread: false", bad), "E-TYPE");
    }
    reject(&A10.replace("::<y, height>", "::<y, unread>"), "E-TYPE");
    reject(
        "struct R { v:bool } fn row(rows: &mut SoA<R>) -> &R { &rows[0] }",
        "E-LAYOUT-001",
    );
}
#[test]
fn names_and_shapes() {
    blazar::compile(
        &A10.replace("RowLayout", "Tile")
            .replace("compact_rows", "pack")
            .replace("y: 0.0, height: 28.0", "height: 28.0, y: 0.0"),
    )
    .unwrap();
    assert!(blazar::compile("struct R {x:u64} struct RColumns {z:bool}").is_err());
    assert!(blazar::compile(&A10.replace("cursor += heights[i]", "cursor += ys[i]")).is_err());
}

#[test]
fn row_declarations_override_reflection_fixtures() {
    let s = r#"struct StreamTurnRequest { index: u64 }
        comptime { for f in @fields(StreamTurnRequest) { @compile_error(f.name); } }"#;
    let err = blazar::compile(s).unwrap_err();
    assert_eq!(err.code, "E-CT-ERROR");
    assert_eq!(err.message, "index");
}

#[test]
fn rejects_destructors_and_shared_row_references() {
    reject(
        "struct R { x: f32 } impl Drop for R { fn drop(&mut self) {} }",
        "E-LAYOUT-002",
    );
    reject(
        "struct R { x: f32 } fn get(rows: &SoA<R>) -> &R { &rows[0] }",
        "E-LAYOUT-001",
    );
}

#[test]
fn renamed_bindings_and_range_tokens() {
    for (from, to) in [
        ("rows", "Ok"),
        ("offset", "None"),
        ("cursor", "Err"),
        ("ys", "Some"),
        ("heights", "Theme"),
        ("0..", "0 . . "),
    ] {
        assert!(
            blazar::compile(&A10.replace(from, to)).is_err(),
            "{from} -> {to}"
        );
    }
    assert!(
        blazar::compile(
            &A10.replace("for i in", "for SessionId in")
                .replace("[i]", "[SessionId]")
        )
        .is_err()
    );
}
#[test]
fn layout_diagnostics_are_order_independent() {
    for bad in [
        "impl Drop for R { fn drop(&mut self) {} } struct R { x:f32 }",
        "fn f(rows:&mut SoA<&R>) {}",
        "fn f(rows:&mut SoA<std::pin::Pin<R>>) {}",
        "fn f(rows:&SoA<Missing>) {}",
    ] {
        reject(bad, "E-LAYOUT-002");
    }
    reject(
        "struct R { x:f32 } fn get(rows:&SoA<R>) { let _ = &rows[0]; }",
        "E-LAYOUT-001",
    );
}
