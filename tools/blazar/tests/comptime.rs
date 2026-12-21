use std::{fs, process::Command};

fn corpus(id: &str) -> &'static str {
    include_str!("../../../docs/lang/CORPUS.md")
        .split_once(&format!("### {id} —"))
        .unwrap()
        .1
        .split_once("```rust\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0
}
fn rejects(src: &str, code: &str) -> blazar::Diagnostic {
    let e = blazar::compile(src).expect_err("unexpected acceptance");
    assert_eq!(e.code, code, "{e:?}");
    e
}

#[test]
fn no_runtime_access() {
    rejects(r#"comptime {read_file("x");}"#, "E-CT-001");
    rejects(r#"comptime {let x = std::env::var("K");}"#, "E-CT-001");
    rejects(corpus("R09"), "E-CT-001");
    for call in [
        "std::fs::read(\"x\")",
        "std::time::Instant::now()",
        "network()",
        "random()",
        "read_runtime_state()",
    ] {
        rejects(&format!("comptime fn unused() {{ {call}; }}"), "E-CT-001");
    }
    rejects(
        "comptime { if @has_trait(u64, Serializable) { } else_bad(); }",
        "E-CT-001",
    );
}

#[test]
fn field_policy_and_local_schema() {
    let src = corpus("A09");
    let local = "struct StreamTurnRequest { region meta { id:u64, enabled:bool } }";
    blazar::compile(&format!("{local}\n{src}")).unwrap();
    let broken = local.replace("enabled:bool", "active: CancellationToken");
    let e = rejects(&format!("{broken}\n{src}"), "E-CT-ERROR");
    assert_eq!(e.message, "IPC field not Serializable: active");
    let info =
        r#"comptime { @compile_error("type: " + @type_name(@field_type(OtherModStruct,"id"))); }"#;
    assert_eq!(rejects(info, "E-CT-ERROR").message, "type: u64");
    rejects(&info.replace("\"id\"", "\"secret\""), "E-CT-003");
    rejects(
        r#"comptime { if @has_trait(@field_type(OtherModStruct,"secret"), Copy) {} }"#,
        "E-CT-003",
    );
    blazar::compile(&src.replace("StreamTurnRequest", "OtherModStruct")).unwrap();
    let reg = "comptime { for r in @regions(OtherModStruct) { @compile_error(r.name); } }";
    assert_eq!(rejects(reg, "E-CT-ERROR").message, "public_data");
}

#[test]
fn recursion_and_step_limits() {
    rejects(
        "comptime fn again() {again();} comptime {again();}",
        "E-CT-002",
    );
    // Finite binary call tree: depth 17, 131071 calls per root.
    let mut defs = String::from("comptime fn f0() {}");
    for i in 1..=16 {
        let j = i - 1;
        defs.push_str(&format!("comptime fn f{i}() {{f{j}(); f{j}();}}"));
    }
    blazar::compile(&format!("{defs} comptime {{ f15(); }}")).unwrap();
    let two = corpus("A09").replace(
        "comptime { check_ipc_serializable<StreamTurnRequest>(); }",
        "comptime {f15();} comptime {f15();}",
    );
    assert!(two.contains("f15"));
    blazar::compile(&format!("{defs} {two}")).unwrap();
    rejects(&format!("{defs} comptime {{f16();}}"), "E-CT-002");
    rejects(
        &format!("{defs} {}", "comptime {f15();}".repeat(16)),
        "E-CT-002",
    );
}
#[test]
fn inline_capture_contract() {
    let a = corpus("A09");
    for bad in [
        a.replace("out.push_str", "done.push_str"),
        a.replace("done = true", "out = true"),
        a.replace("impl DeltaSink", "impl UnknownSink"),
        a.replace("&mut self", "&self"),
    ] {
        assert!(blazar::compile(&bad).is_err());
    }
    rejects(&a.replace("(out, done)", "(out, sink)"), "E-CAPTURE-002");
    rejects(
        &a.replace("-> (String, bool)", "-> impl DeltaSink"),
        "E-CAPTURE-002",
    );
    rejects(&a.replace("(out, done)", "sink"), "E-CAPTURE-002");
}

#[test]
fn executes_inline_sink() {
    let src = corpus("A09");
    assert_eq!(src, include_str!("../examples/comptime.blz"));
    let mut rust = blazar::compile(src).unwrap();
    assert!(rust.starts_with("#![forbid(unsafe_code)]"));
    assert!(rust.contains("impl") && rust.contains("DeltaSink"));
    for forbidden in [
        "check_ipc_serializable",
        "@fields",
        "Box<",
        "Box::",
        "dyn DeltaSink",
        "@compile_error",
    ] {
        assert!(!rust.contains(forbidden));
    }
    rust.push_str(
        r#"
fn main(){
 assert_eq!(collect_deltas(&[]),(String::new(),true));
 assert_eq!(collect_deltas(&["a","","β","🪐"]),(String::from("aβ🪐"),true));
}
"#,
    );
    let dir = std::env::temp_dir().join(format!("blazar-ct-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("main.rs"), rust).unwrap();
    let build = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .current_dir(&dir)
        .args([
            "--edition=2024",
            "-Funsafe-code",
            "-Dwarnings",
            "main.rs",
            "-o",
            "run",
        ])
        .output()
        .unwrap();
    let result = if build.status.success() {
        Command::new(dir.join("run")).output().unwrap()
    } else {
        build
    };
    fs::remove_dir_all(dir).unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn limits_on_actual_programs() {
    let mut defs = String::from("comptime fn d0() {}");
    for i in 1..=128 {
        defs.push_str(&format!("comptime fn d{i}() {{ d{}(); }}", i - 1));
    }
    blazar::compile(&format!("{defs} comptime {{d127();}}")).unwrap();
    assert!(
        rejects(&format!("{defs} comptime {{d128();}}"), "E-CT-002")
            .message
            .contains("depth")
    );

    let message = vec!["r.name"; 4097].join("+");
    let big = format!(
        "struct R {{ region {} {{ a:u64 }} }} comptime {{ for r in @regions(R) {{ @compile_error({message}); }} }}",
        "x".repeat(4096)
    );
    assert!(rejects(&big, "E-CT-002").message.contains("heap"));

    let (header, body) = corpus("A09").split_once("pub fn collect_deltas").unwrap();
    let mut many = header.to_owned();
    for i in 0..130 {
        many.push_str(&format!("pub fn sink{i}{body}"));
    }
    assert!(rejects(&many, "E-CT-002").message.contains("expansion"));
}

#[test]
fn reject_shadowed_sink_bindings() {
    let a = corpus("A09");
    for bad in [
        a.replace("DeltaSink", "__InlineSink"),
        a.replace("chunk:", "out:")
            .replace("push_str(chunk)", "push_str(out)"),
        a.replace("&c in", "&sink in")
            .replace("on_delta(c)", "on_delta(sink)"),
        format!("struct str {{ region base {{ x:u64 }} }} {a}"),
    ] {
        assert!(blazar::compile(&bad).is_err());
    }
}

#[test]
fn privacy_in_unused_and_untaken_code() {
    rejects(
        r#"comptime fn unused(){ @field_type(OtherModStruct,"secret"); }"#,
        "E-CT-003",
    );
    rejects(
        r#"comptime { if !@has_trait(u64,Copy) { @compile_error(@type_name(@field_type(OtherModStruct,"secret"))); } }"#,
        "E-CT-003",
    );
    rejects(
        r#"comptime fn inspect<T>() { @field_type(T,"secret"); } comptime {inspect<OtherModStruct>();}"#,
        "E-CT-003",
    );
}

#[test]
fn reflection_scopes() {
    let src = "comptime { for f in @fields(OtherModStruct) { for r in @regions(OtherModStruct) { @compile_error(f.name + r.name); } } }";
    assert_eq!(rejects(src, "E-CT-ERROR").message, "idpublic_data");
    let inner = "comptime fn inner() { @compile_error(f.name); }";
    rejects(
        &format!("{inner} comptime {{ for f in @fields(OtherModStruct) {{inner();}} }}"),
        "E-TYPE",
    );
}
