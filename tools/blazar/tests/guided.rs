use std::{fs, process::Command};

#[test]
fn one_caller_for_all_profiles() {
    let dir = std::env::temp_dir().join(format!("blazar-guided-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let source = "snapshot Config { muted: bool, model: String }";
    fs::write(dir.join("in.blz"), source).unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_blazar"))
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap()
    };
    fs::write(
        dir.join("main.rs"),
        r#"
mod generated;
use generated::*;
fn main(){
    let mut a=ConfigSnapshot::from(Config{muted:false,model:"A".into()});
    let b=a.clone();
    *a.edit_muted()=true;
    a.edit_model().push('B');
    assert_eq!((a.get_muted(),a.get_model()),(true,"AB"));
    assert_eq!((b.get_muted(),b.get_model()),(false,"A"));
}
"#,
    )
    .unwrap();
    for (costs, name) in [("1 2 3", "owned"), ("2 1 3", "whole"), ("3 2 1", "fields")] {
        fs::write(dir.join("p"), format!("blazar-v1 {costs}\n{source}")).unwrap();
        let selected = cli(&["emit", "in.blz", "--profile", "p"]);
        assert!(selected.status.success());
        assert_eq!(
            selected.stdout,
            cli(&["emit", "in.blz", "--layout", name]).stdout
        );
        if name == "whole" {
            assert_eq!(selected.stdout, cli(&["emit", "in.blz"]).stdout);
        }
        fs::write(dir.join("generated.rs"), selected.stdout).unwrap();
        assert!(
            Command::new("rustc")
                .current_dir(&dir)
                .args(["--edition=2024", "main.rs", "-o", "check"])
                .status()
                .unwrap()
                .success()
        );
        assert!(Command::new(dir.join("check")).status().unwrap().success());
    }
    fs::write(dir.join("in.blz"), format!("{source}\n")).unwrap();
    for cmd in ["emit", "check"] {
        let rejected = cli(&[cmd, "in.blz", "--profile", "p"]);
        assert!(!rejected.status.success() && rejected.stdout.is_empty());
    }
    fs::remove_dir_all(dir).unwrap();
}
