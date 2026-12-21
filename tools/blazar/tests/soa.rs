use std::{fs, process::Command};

fn snippet(id: &str) -> &'static str {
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

fn run(cmd: &mut Command) {
    let result = cmd.output().unwrap();
    assert!(
        result.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn generated_soa_columns_are_transactional_and_safe() {
    let src = format!(
        "{}\nstruct Flags {{ count: u64, enabled: bool, }} struct Alloc {{ region error {{ n:u64 }} }} struct Re {{ region sult {{ n:u64 }} }}",
        snippet("A10")
    );
    let rust = blazar::compile(&src).unwrap();
    assert!(rust.starts_with("#![forbid(unsafe_code)]"));
    assert!(rust.contains("struct RowLayoutColumns"));
    assert!(rust.contains("struct FlagsColumns"));

    let dir = std::env::temp_dir().join(format!("blazar-soa-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let output = dir.join("run");
    let main = dir.join("main.rs");
    let harness = r#"
fn main() {
    let mut rows = RowLayoutColumns::default();
    assert_eq!(rows.len(), 0);
    assert_eq!(rows.push(RowLayout { y: 1.0, height: 2.0, unread: false }).unwrap(), 0);
    assert_eq!(rows.push(RowLayout { y: 3.0, height: 4.0, unread: true }).unwrap(), 1);
    {
        let (ys, heights) = rows.cols_mut_y_height();
        ys[0] = 10.0;
        heights[1] = 40.0;
    }
    rows.col_mut_y()[1] = 30.0;
    assert_eq!(rows.col_ref_y(), &[10.0, 30.0]);
    let removed = rows.swap_remove(0);
    assert_eq!(removed.y, 10.0);
    assert_eq!(removed.height, 2.0);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.col_ref_y(), &[30.0]);
    assert_eq!(rows.col_ref_height(), &[40.0]);
    assert_eq!(rows.col_ref_unread(), &[true]);

    let before = (rows.col_ref_y().to_vec(), rows.col_ref_height().to_vec(), rows.col_ref_unread().to_vec());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rows.swap_remove(1)));
    assert!(result.is_err());
    assert_eq!(rows.col_ref_y(), before.0);
    assert_eq!(rows.col_ref_height(), before.1);
    assert_eq!(rows.col_ref_unread(), before.2);

    compact_rows(&mut rows, 8.0).unwrap();
    assert_eq!(rows.col_ref_y(), &[8.0,48.0]);
    assert_eq!(rows.col_ref_height(), &[40.0,28.0]);
    assert_eq!(rows.col_ref_unread(), &[true,false]);
    let mut flags = FlagsColumns::default();
    assert_eq!(flags.push(Flags { count: 9, enabled: true }).unwrap(), 0);
    assert_eq!(flags.col_ref_count(), &[9]);
    assert_eq!(flags.col_ref_enabled(), &[true]);
}
"#;
    fs::write(&main, format!("{rust}\n{harness}")).unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    run(Command::new(&rustc)
        .args(["--edition=2024", "-Dwarnings", "-Funsafe-code"])
        .arg(&main)
        .arg("-o")
        .arg(&output));
    run(&mut Command::new(&output));

    let injected = rust.replace(
        "self.unread.try_reserve(1)?;",
        "self.unread.try_reserve(if self.unread.is_empty() { 1 } else { usize::MAX })?;",
    );
    assert_ne!(
        injected, rust,
        "third-column reservation injection not found"
    );
    let fail_harness = r#"
fn main() {
    let mut rows = RowLayoutColumns::default();
    assert_eq!(rows.push(RowLayout { y: 1.0, height: 2.0, unread: false }).unwrap(), 0);
    let result = rows.push(RowLayout { y: 3.0, height: 4.0, unread: true });
    assert!(result.is_err());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.col_ref_y(), &[1.0]);
    assert_eq!(rows.col_ref_height(), &[2.0]);
    assert_eq!(rows.col_ref_unread(), &[false]);
}
"#;
    fs::write(&main, format!("{injected}\n{fail_harness}")).unwrap();
    run(Command::new(&rustc)
        .args(["--edition=2024", "-Dwarnings", "-Funsafe-code"])
        .arg(&main)
        .arg("-o")
        .arg(&output));
    run(&mut Command::new(&output));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn corpus_contract() {
    assert_eq!(snippet("A10"), include_str!("../examples/soa.blz"));
    assert_eq!(
        blazar::compile(snippet("R10")).unwrap_err().code,
        "E-LAYOUT-001"
    );
}

#[test]
fn external_column_api_matches_row_vector() {
    let dir = std::env::temp_dir().join(format!("blazar-column-api-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("rows.rs"),
        blazar::compile(snippet("A10")).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("parity.rs"),
        include_str!("fixtures/soa_parity.rs"),
    )
    .unwrap();
    fs::write(
        dir.join("private.rs"),
        "fn main(){rows::RowLayoutColumns::default().y.push(1.0);}",
    )
    .unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compile = || {
        let mut cmd = Command::new(&rustc);
        cmd.current_dir(&dir)
            .args(["--edition=2024", "-Funsafe-code", "-Dwarnings"]);
        cmd
    };
    run(compile().args(["--crate-type", "lib", "rows.rs"]));
    run(compile().args(["--extern", "rows=librows.rlib", "parity.rs"]));
    run(&mut Command::new(dir.join("parity")));
    let err = compile()
        .args(["--extern", "rows=librows.rlib", "private.rs"])
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(!err.status.success());
    assert!(String::from_utf8_lossy(&err.stderr).contains("E0616"));
}
