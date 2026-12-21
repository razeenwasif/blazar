//! Lower checked `SoA<T>` records and functions to safe Rust. Each record
//! becomes a row struct and a columns struct with private column vectors.
//! `push` reserves in every column before it writes to any column, so a
//! failed reservation leaves every column unchanged.
use super::*;
use ::std::fmt::Write;

pub(super) fn emit(records: &[FlatRecord], functions: &[SoaFn]) -> String {
    let mut out = String::from(
        "#[allow(dead_code)]\npub type AllocError = ::std::collections::TryReserveError;\n\n",
    );
    for record in records {
        emit_record(&mut out, record);
    }
    for function in functions {
        emit_function(&mut out, function);
    }
    out
}

fn emit_record(out: &mut String, record: &FlatRecord) {
    let name = &record.name;
    let _ = writeln!(
        out,
        "// SoA record `{name}` declared at line {}.",
        record.line
    );
    out.push_str("#[allow(dead_code)]\n#[derive(Debug, Clone, PartialEq)]\n");
    let _ = writeln!(out, "pub struct {name} {{");
    for (field, ty) in &record.fields {
        let _ = writeln!(out, "    pub {field}: {ty},");
    }
    out.push_str("}\n\n");

    let columns = format!("{name}Columns");
    out.push_str("#[allow(dead_code)]\n#[derive(Default)]\n");
    let _ = writeln!(out, "pub struct {columns} {{");
    for (field, ty) in &record.fields {
        let _ = writeln!(out, "    {field}: ::std::vec::Vec<{ty}>,");
    }
    out.push_str("}\n\n");

    out.push_str("#[allow(dead_code)]\n");
    let _ = writeln!(out, "impl {columns} {{");
    emit_push(out, record);
    emit_len_and_remove(out, record);
    emit_columns(out, record);
    out.push_str("}\n\n");
}

fn emit_push(out: &mut String, record: &FlatRecord) {
    let name = &record.name;
    let _ = writeln!(
        out,
        "    pub fn push(&mut self, row: {name}) -> Result<usize, AllocError> {{"
    );
    out.push_str("        let index = self.len();\n");
    for (field, _) in &record.fields {
        let _ = writeln!(out, "        self.{field}.try_reserve(1)?;");
    }
    for (field, _) in &record.fields {
        let _ = writeln!(out, "        self.{field}.push(row.{field});");
    }
    out.push_str("        Ok(index)\n    }\n\n");
}

fn emit_len_and_remove(out: &mut String, record: &FlatRecord) {
    let name = &record.name;
    let len = match record.fields.first() {
        Some((field, _)) => format!("self.{field}.len()"),
        None => "0".to_owned(),
    };
    let _ = writeln!(
        out,
        "    pub fn len(&self) -> usize {{\n        {len}\n    }}\n"
    );
    let _ = writeln!(
        out,
        "    pub fn swap_remove(&mut self, index: usize) -> {name} {{"
    );
    out.push_str("        let len = self.len();\n");
    out.push_str(
        "        assert!(index < len, \"swap_remove index {index} out of bounds for length {len}\");\n",
    );
    let _ = writeln!(out, "        {name} {{");
    for (field, _) in &record.fields {
        let _ = writeln!(out, "            {field}: self.{field}.swap_remove(index),");
    }
    out.push_str("        }\n    }\n\n");
}

fn emit_columns(out: &mut String, record: &FlatRecord) {
    for (field, ty) in &record.fields {
        let _ = writeln!(
            out,
            "    pub fn col_ref_{field}(&self) -> &[{ty}] {{\n        &self.{field}[..]\n    }}\n"
        );
        let _ = writeln!(
            out,
            "    pub fn col_mut_{field}(&mut self) -> &mut [{ty}] {{\n        &mut self.{field}[..]\n    }}\n"
        );
    }
    for (a, ta) in &record.fields {
        for (b, tb) in &record.fields {
            if a == b {
                continue;
            }
            let _ = writeln!(
                out,
                "    pub fn cols_mut_{a}_{b}(&mut self) -> (&mut [{ta}], &mut [{tb}]) {{\n        (&mut self.{a}[..], &mut self.{b}[..])\n    }}\n"
            );
        }
    }
}

fn emit_function(out: &mut String, function: &SoaFn) {
    let vis = if function.public { "pub " } else { "" };
    let name = &function.name;
    let columns = format!("{}Columns", function.row);
    let _ = writeln!(
        out,
        "// SoA function `{name}` declared at line {}.",
        function.line
    );
    match &function.body {
        SoaBody::Empty { mutable } => {
            let borrow = if *mutable { "&mut " } else { "&" };
            let _ = writeln!(
                out,
                "#[allow(dead_code)]\n{vis}fn {name}(_rows: {borrow}{columns}) {{}}\n"
            );
        }
        SoaBody::Compact {
            values,
            first,
            second,
        } => {
            let row = &function.row;
            let literal = values
                .iter()
                .map(|(field, value)| format!("{field}: {value}"))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(
                out,
                "#[allow(dead_code)]\n{vis}fn {name}(rows: &mut {columns}, offset: f32) -> Result<(), AllocError> {{"
            );
            let _ = writeln!(out, "    rows.push({row} {{ {literal} }})?;");
            let _ = writeln!(
                out,
                "    let (first_col, second_col) = rows.cols_mut_{first}_{second}();"
            );
            out.push_str(
                "    let mut cursor = offset;\n    for i in 0..first_col.len() {\n        first_col[i] = cursor;\n        cursor += second_col[i];\n    }\n    Ok(())\n}\n\n",
            );
        }
    }
}
