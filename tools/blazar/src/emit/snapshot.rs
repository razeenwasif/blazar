use super::*;
use std::fmt::Write;

pub(super) fn emit(out: &mut String, record: &FlatRecord, layout: SnapshotLayout) {
    let name = &record.name;
    out.push_str(&format!("#[derive(Clone, Debug)]\npub struct {name} {{\n"));
    for (field, ty) in &record.fields {
        let module = if ty == "String" {
            "string"
        } else {
            "primitive"
        };
        out.push_str(&format!("    pub {field}: ::std::{module}::{ty},\n"));
    }
    out.push_str("}\n");
    if matches!(layout, SnapshotLayout::Adaptive) {
        return emit_adaptive(out, record);
    }
    if matches!(layout, SnapshotLayout::Fields) {
        emit_fields(out, record);
        return;
    }
    {
        let (storage, init, edit) = if matches!(layout, SnapshotLayout::Owned) {
            (name.clone(), "value", "self.0")
        } else {
            (
                format!("::std::sync::Arc<{name}>"),
                "::std::sync::Arc::new(value)",
                "::std::sync::Arc::make_mut(&mut self.0)",
            )
        };
        let _ = writeln!(
            out,
            "#[derive(Clone, Debug)]
pub struct {name}Snapshot({storage});
impl ::std::convert::From<{name}> for {name}Snapshot {{
    fn from(value: {name}) -> Self {{ Self({init}) }}
}}
impl {name}Snapshot {{"
        );
        for (field, ty) in &record.fields {
            let (ret, prefix, module) = if ty == "String" {
                ("&::std::primitive::str".to_string(), "&", "string")
            } else {
                (format!("::std::primitive::{ty}"), "", "primitive")
            };
            let _ = writeln!(
                out,
                "    pub fn get_{field}(&self) -> {ret} {{ {prefix}self.0.{field} }}
    pub fn edit_{field}(&mut self) -> &mut ::std::{module}::{ty} {{ &mut ({edit}).{field} }}"
            );
        }
        out.push_str("}\n\n");
    }
    if matches!(layout, SnapshotLayout::Owned) {
        return;
    }
    out.push_str(&format!(
        r#"
impl ::std::ops::Deref for {name}Snapshot {{
    type Target = {name};
    fn deref(&self) -> &Self::Target {{ &self.0 }}
}}
impl {name}Snapshot {{
    pub fn edit(&mut self) -> &mut {name} {{ ::std::sync::Arc::make_mut(&mut self.0) }}
}}

"#
    ));
}

// One outer reference count per clone. Only the first writer to a shared
// table copies handles; each touched string then detaches independently.
fn emit_fields(out: &mut String, record: &FlatRecord) {
    let name = &record.name;
    let (strings, scalars): (Vec<_>, Vec<_>) =
        record.fields.iter().partition(|(_, t)| t == "String");
    let _ = writeln!(out, "#[derive(Clone, Debug)]\npub struct {name}Snapshot {{");
    if !strings.is_empty() {
        let _ = writeln!(
            out,
            "    strings: ::std::sync::Arc<[::std::sync::Arc<::std::string::String>; {}]>,",
            strings.len()
        );
    }
    for (field, ty) in &scalars {
        let _ = writeln!(out, "    scalar_{field}: ::std::primitive::{ty},");
    }
    let _ = writeln!(
        out,
        "}}\nimpl ::std::convert::From<{name}> for {name}Snapshot {{\n    fn from(value: {name}) -> Self {{\n        Self {{"
    );
    if !strings.is_empty() {
        out.push_str("            strings: ::std::sync::Arc::new([\n");
        for (field, _) in &strings {
            let _ = writeln!(out, "                ::std::sync::Arc::new(value.{field}),");
        }
        out.push_str("            ]),\n");
    }
    for (field, _) in &scalars {
        let _ = writeln!(out, "            scalar_{field}: value.{field},");
    }
    let _ = writeln!(out, "        }}\n    }}\n}}\nimpl {name}Snapshot {{");
    for (field, ty) in scalars {
        let _ = writeln!(
            out,
            "    pub fn get_{field}(&self) -> ::std::primitive::{ty} {{ self.scalar_{field} }}
    pub fn edit_{field}(&mut self) -> &mut ::std::primitive::{ty} {{ &mut self.scalar_{field} }}"
        );
    }
    for (i, (field, _)) in strings.iter().enumerate() {
        let _ = writeln!(out, "    pub fn get_{field}(&self) -> &::std::primitive::str {{ self.strings[{i}].as_str() }}
    pub fn edit_{field}(&mut self) -> &mut ::std::string::String {{
        let table = ::std::sync::Arc::make_mut(&mut self.strings);
        ::std::sync::Arc::make_mut(&mut table[{i}])
    }}");
    }
    out.push_str("}\n\n");
}

// The original record stays shared. Overrides belong to each snapshot,
// with one optional COW table for all changed strings.
fn emit_compact(out: &mut String, record: &FlatRecord, strings: usize) {
    out.push_str(
        "    pub fn compact(&mut self) -> bool {
        use ::std::sync::Arc as Shared;
        let Some(base) = Shared::get_mut(&mut self.base) else { return false; };
",
    );
    if strings != 0 {
        // A concurrent drop can release the base before the table or its slots.
        out.push_str(
            "        if let Some(shared) = &mut self.overrides {
            let Some(table) = Shared::get_mut(shared) else { return false; };
            if table.iter_mut().flatten().any(|s| Shared::get_mut(s).is_none()) {
                return false;
            }
",
        );
        for (i, (field, _)) in record
            .fields
            .iter()
            .filter(|(_, t)| t == "String")
            .enumerate()
        {
            let _ = writeln!(
                out,
                "            if let Some(value) = table[{i}].take() {{
                base.{field} = Shared::try_unwrap(value).expect(\"exclusive override\");
            }}"
            );
        }
        out.push_str("            self.overrides = None;\n        }\n");
    }
    for (field, _) in record.fields.iter().filter(|(_, t)| t != "String") {
        let _ = writeln!(
            out,
            "        if let Some(value) = self.scalar_{field}.take() {{ base.{field} = value; }}"
        );
    }
    out.push_str("        true\n    }\n");
}

fn emit_adaptive(out: &mut String, record: &FlatRecord) {
    let name = &record.name;
    let strings = record.fields.iter().filter(|(_, t)| t == "String").count();
    let _ = writeln!(
        out,
        "#[derive(Clone)]\npub struct {name}Snapshot {{\n    base: ::std::sync::Arc<{name}>,"
    );
    let mut init = String::from("base: ::std::sync::Arc::new(value),");
    if strings != 0 {
        let _ = writeln!(
            out,
            "    overrides: ::std::option::Option<::std::sync::Arc<[::std::option::Option<::std::sync::Arc<::std::string::String>>; {strings}]>>,"
        );
        init.push_str(" overrides: ::std::option::Option::None,");
    }
    for (field, ty) in &record.fields {
        if ty != "String" {
            let _ = writeln!(
                out,
                "    scalar_{field}: ::std::option::Option<::std::primitive::{ty}>,"
            );
            let _ = write!(init, " scalar_{field}: ::std::option::Option::None,");
        }
    }
    let _ = writeln!(
        out,
        "}}
impl ::std::convert::From<{name}> for {name}Snapshot {{
    fn from(value: {name}) -> Self {{ Self {{ {init} }} }}
}}
impl ::std::fmt::Debug for {name}Snapshot {{
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {{
        f.debug_struct(\"{name}Snapshot\")"
    );
    for (field, _) in &record.fields {
        let _ = writeln!(out, "            .field(\"{field}\", &self.get_{field}())");
    }
    let _ = writeln!(
        out,
        "            .finish()\n    }}\n}}\nimpl {name}Snapshot {{"
    );
    emit_compact(out, record, strings);
    let mut i = 0;
    for (field, ty) in &record.fields {
        if ty == "String" {
            let _ = writeln!(
                out,
                "    pub fn get_{field}(&self) -> &::std::primitive::str {{
        self.overrides.as_ref().and_then(|t| t[{i}].as_deref())
            .unwrap_or(&self.base.{field}).as_str()
    }}
    pub fn edit_{field}(&mut self) -> &mut ::std::string::String {{
        use ::std::sync::Arc as Shared;
        if self.overrides.as_ref().is_none_or(|t| t[{i}].is_none()) && Shared::strong_count(&self.base) == 1 {{
            return &mut Shared::make_mut(&mut self.base).{field};
        }}
        let table = self.overrides.get_or_insert_with(|| Shared::new(
            ::std::array::from_fn(|_| ::std::option::Option::None)));
        let slot = &mut Shared::make_mut(table)[{i}];
        Shared::make_mut(slot.get_or_insert_with(|| Shared::new(self.base.{field}.clone())))
    }}"
            );
            i += 1;
        } else {
            let _ = writeln!(
                out,
                "    pub fn get_{field}(&self) -> ::std::primitive::{ty} {{
        self.scalar_{field}.unwrap_or(self.base.{field})
    }}
    pub fn edit_{field}(&mut self) -> &mut ::std::primitive::{ty} {{
        if self.scalar_{field}.is_none() && ::std::sync::Arc::strong_count(&self.base) == 1 {{
            return &mut ::std::sync::Arc::make_mut(&mut self.base).{field};
        }}
        self.scalar_{field}.get_or_insert(self.base.{field})
    }}"
            );
        }
    }
    out.push_str("}\n\n");
}
