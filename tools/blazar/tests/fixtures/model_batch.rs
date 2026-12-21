// Batch independent accepted programs as modules and let rustc itself
// verify that the emitted physical loans are possible. Inner crate attributes
// remain at the start of each module. No emitted statement is rewritten.
#[derive(Default)]
pub struct Batch {
    source: String,
    accepted: usize,
}
impl Batch {
    pub fn verify(self, name: &str) {
        use std::{fs, process::Command};
        assert!(self.accepted > 0);
        let dir = std::env::temp_dir().join(format!("blazar-model-{}-{name}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("cases.rs"), self.source).unwrap();
        let result = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .current_dir(&dir)
            .args([
                "--edition=2024",
                "--crate-type=lib",
                "--emit=metadata",
                "-Funsafe-code",
                "-Dwarnings",
                "cases.rs",
            ])
            .output()
            .unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        println!("{name}: {} accepted lowerings verified", self.accepted);
    }

    pub fn add(&mut self, rust: String) {
        assert!(rust.starts_with("#![forbid(unsafe_code)]"));
        self.source
            .push_str(&format!("mod case{} {{\n{rust}\n}}\n", self.accepted));
        self.accepted += 1;
    }
}
