use std::{fs, process::Command};
const A03: &str = include_str!("../examples/dispatch.blz");
const STATIC: &str = r#"
fn render_any<R: Render>(r: view R) { r.render(); }
pub fn paint_static(panel: &mut Panel) { render_any(panel); }
"#;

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

#[test]
fn both_paths_execute_the_same_impl() {
    assert_eq!(corpus("A03"), A03);
    let mut rust = blazar::compile(&format!("{A03}{STATIC}")).unwrap();
    assert!(rust.contains("&mut dyn "));
    assert!(!rust.contains("Box::") && !rust.contains("Box<"));
    rust.push_str(r#"
fn main() {
    let mut panel=Panel { config: PanelConfig{ theme:Theme(73) }, layout: PanelLayout{ dirty:true } };
    for paint in [paint_panel,paint_static] {
        panel.layout.dirty=true;
        paint(&mut panel);
        assert!(!panel.layout.dirty);
        assert_eq!(panel.config.theme.0,73);
    }
}
"#);
    let dir = std::env::temp_dir().join(format!("blazar-dispatch-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("main.rs"), rust).unwrap();
    let build = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .current_dir(&dir)
        .args([
            "--edition=2024",
            "-Dwarnings",
            "-Funsafe-code",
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
fn reject_excess_authority_and_escape() {
    let r02 = corpus("R02");
    for src in [
        r02.to_owned(),
        format!("{A03}{r02}"),
        A03.replace("write(self.geometry)", "read(self.geometry)"),
    ] {
        assert_eq!(blazar::compile(&src).unwrap_err().code, "E-TRAIT-001");
    }
    for escape in [
        "return erased;",
        "erased",
        "erased.render(); return erased;",
        "save(erased);",
    ] {
        assert_eq!(
            blazar::compile(&A03.replace("erased.render();", escape))
                .unwrap_err()
                .code,
            "E-TRAIT-002"
        );
    }
}

#[test]
fn dispatch_names_must_resolve() {
    let src = format!("{A03}{STATIC}");
    for bad in [
        src.replace("erased.render()", "erased.missing()"),
        src.replace("r.render()", "r.missing()"),
        src.replace("as dyn Render", "as dyn Unknown"),
        src.replace("impl Render for Panel", "impl Unknown for Panel"),
        src.replace("fn render_any", "pub fn render_any"),
        src.replace(
            "paint_static(panel: &mut Panel) { render_any(panel);",
            "paint_static(render_any: &mut Panel) { render_any(render_any);",
        ),
        format!("{src}{STATIC}"),
    ] {
        assert!(blazar::compile(&bad).is_err(), "{bad}");
    }
}

#[path = "fixtures/model_batch.rs"]
mod model_batch;

#[test]
fn generated_names_cannot_shadow_helpers_or_records() {
    let mut batch = model_batch::Batch::default();
    for name in ["__blz_input", "__blz_bound"] {
        let src = format!("{A03}{}", STATIC.replace("render_any", name));
        batch.add(blazar::compile(&src).unwrap());
    }
    let src = format!("{A03} struct __ {{ region blz_bound0 {{ flag:bool }} }}");
    batch.add(blazar::compile(&src).unwrap());
    batch.verify("dispatch_hygiene");
}
#[test]
fn normalized_parameters_do_not_hide_invalid_bindings() {
    for bad in [
        A03.replace("panel: &mut Panel", "None: &mut Panel")
            .replace("*panel", "*None"),
        A03.replace("erased", "Some"),
        format!(
            "{A03}{}",
            STATIC
                .replace("r: view R", "Ok: view R")
                .replace("r.render()", "Ok.render()")
        ),
    ] {
        assert!(blazar::compile(&bad).is_err(), "{bad}");
    }
}

#[test]
fn cannot_invent_mutability_or_hide_a_type_parameter() {
    let src = A03.replace("let mut erased", "let erased");
    assert_eq!(blazar::compile(&src).unwrap_err().code, "E-PERM-001");
    for shadow in ["Render", "None", "u64", "String"] {
        let helper = format!("fn f<{shadow}: Render>(r:view {shadow}) {{r.render();}}");
        assert_eq!(
            blazar::compile(&format!("{A03}{helper}")).unwrap_err().code,
            "E-TYPE"
        );
    }
}
#[test]
fn escape_diagnostics_distinguish_non_escapes() {
    for body in [
        "save(bind *panel as dyn Render);",
        "let mut e: &mut dyn Render = bind *panel as dyn Render; return e;",
        "let _ = &panel.config.theme; let mut e = bind *panel as dyn Render; return e;",
    ] {
        let src = format!("{A03} fn leak(panel:&mut Panel) {{ {body} }}");
        assert_eq!(
            blazar::compile(&src).unwrap_err().code,
            "E-TRAIT-002",
            "{body}"
        );
    }
    for invalid in [
        A03.replace("erased.render();", "panel.layout.dirty = true;"),
        format!("{A03}{STATIC} fn invalid(panel:&mut Panel) -> &Theme {{ render_any(panel); }}"),
    ] {
        assert_ne!(blazar::compile(&invalid).unwrap_err().code, "E-TRAIT-002");
    }
}
