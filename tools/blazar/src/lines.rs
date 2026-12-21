use std::fmt::Write;

#[derive(Debug)]
pub(super) struct LinePipeline {
    pub name: String,
    pub line: usize,
    pub filters: Vec<Filter>,
    pub limit: Option<u64>,
}

#[derive(Debug)]
pub(super) enum Filter {
    Trim,
    StripPrefix(String),
    Nonempty,
}

impl LinePipeline {
    pub fn emit(&self, out: &mut String) {
        if let Some(limit) = self.limit {
            let _ = writeln!(
                out,
                "pub mod {} {{\npub const LIMIT: usize = {limit};",
                self.name
            );
            out.push_str(include_str!("stream_template.rs"));
            out.push_str("\nfn select(line: &str) -> Option<&str> {\n");
            for filter in &self.filters {
                match filter {
                    Filter::Trim => out.push_str("    let line = line.trim();\n"),
                    Filter::StripPrefix(prefix) => {
                        let _ = writeln!(out, "    let line = line.strip_prefix({prefix:?})?;");
                    }
                    Filter::Nonempty => out.push_str("    if line.is_empty() { return None; }\n"),
                }
            }
            out.push_str("    Some(line)\n}\n}\n");
            return;
        }
        let _ = writeln!(
            out,
            "pub fn {}(buffer: &mut ::std::string::String, bytes: &[::std::primitive::u8], mut send: impl ::std::ops::FnMut(&::std::primitive::str)) {{",
            self.name
        );
        // Split only at ASCII LF. The callback cannot retain the buffer borrow.
        out.push_str(
            r"    buffer.push_str(&::std::string::String::from_utf8_lossy(bytes));
    let mut consumed = 0;
    for frame in buffer.split_inclusive('\n') {
        let Some(line) = frame.strip_suffix('\n') else { break; };
        consumed += frame.len();
",
        );
        for filter in &self.filters {
            match filter {
                Filter::Trim => out.push_str("        let line = line.trim();\n"),
                Filter::StripPrefix(prefix) => {
                    let _ = writeln!(
                        out,
                        "        let Some(line) = line.strip_prefix({prefix:?}) else {{ continue; }};"
                    );
                }
                Filter::Nonempty => out.push_str("        if line.is_empty() { continue; }\n"),
            }
        }
        out.push_str(
            "        send(line);
    }
    if consumed != 0 { buffer.drain(..consumed); }
}\n\n",
        );
    }
}
