//! Exhaustively compare two-region permissions to a component-wise oracle.
//! Effects are indexed by concrete field order after mapping.
#[path = "fixtures/model_batch.rs"]
mod model_batch;
use model_batch::Batch;

fn permissions(n: usize) -> [usize; 2] {
    [n % 3, n / 3]
}
fn covers(grant: [usize; 2], need: [usize; 2]) -> bool {
    grant.into_iter().zip(need).all(|(g, n)| g >= n)
}
fn effects(names: [&str; 2], levels: [usize; 2]) -> String {
    names
        .into_iter()
        .zip(levels)
        .filter(|(_, p)| *p != 0)
        .map(|(name, p)| format!("{}(self.{name})", if p == 1 { "read" } else { "write" }))
        .collect::<Vec<_>>()
        .join(", ")
}
fn operations(levels: [usize; 2]) -> String {
    ["left", "right"]
        .into_iter()
        .zip(levels)
        .map(|(r, p)| match p {
            0 => String::new(),
            1 => format!("let _ = &self.{r}.flag;"),
            _ => format!("self.{r}.flag = false;"),
        })
        .collect()
}

#[test]
fn effect_containment_across_permutations() {
    let mut batch = Batch::default();
    for swap in [false, true] {
        let [x, y] = if swap {
            ["right", "left"]
        } else {
            ["left", "right"]
        };
        for grant in 1..9 {
            let mut ceiling = permissions(grant);
            let contract = effects(["alpha", "beta"], ceiling);
            if swap {
                ceiling.reverse();
            }
            for declared in 0..9 {
                let explicit = permissions(declared);
                let (clause, allowed) = if declared == 0 {
                    (String::new(), ceiling)
                } else {
                    (
                        format!("uses {}", effects(["left", "right"], explicit)),
                        explicit,
                    )
                };
                for actual in 0..9 {
                    let need = permissions(actual);
                    let body = operations(need);
                    let src = format!(
                        "trait Change {{
                        region alpha; region beta;
                        fn update(self:view Self) uses {contract};
                    }}
                    struct Pair {{region left {{flag:bool}} region right {{flag:bool}}}}
                    impl Change for Pair {{
                        region alpha={x}; region beta={y};
                        fn update(self:view Self) {clause} {{ {body} }}
                    }}
                    fn change_any<T: Change>(target:view T) {{ target.update(); }}
                    pub fn by_type(item:&mut Pair) {{ change_any(item); }}
                    pub fn erased(item:&mut Pair) {{
                        let mut obj=bind *item as dyn Change;
                        obj.update();
                    }}"
                    );
                    let result = blazar::compile(&src);
                    if covers(ceiling, allowed) && covers(allowed, need) {
                        batch.add(result.unwrap_or_else(|err| panic!("{err:?}: {src}")));
                    } else {
                        assert_eq!(result.unwrap_err().code, "E-TRAIT-001", "{src}");
                    }
                }
            }
        }
    }
    batch.verify("trait_matrix");
}

const EXAMPLE: &str = include_str!("../examples/dispatch.blz");
#[test]
fn shared_input_is_governed_by_contract_not_body() {
    let no_write = EXAMPLE
        .replace("self.layout.dirty = false;", "")
        .replace("&mut Panel", "&Panel");
    assert_eq!(blazar::compile(&no_write).unwrap_err().code, "E-PERM-001");
    let read_only = no_write.replace("write(self.geometry)", "read(self.geometry)");
    let mut batch = Batch::default();
    batch.add(blazar::compile(&read_only).unwrap());
    batch.verify("shared_trait");
}

#[test]
fn malformed_mappings_do_not_reach_codegen() {
    for (a, b) in [
        ("region appearance = config;", ""),
        ("region geometry   = layout;", "region geometry = config;"),
        (
            "region appearance = config;",
            "region appearance = unknown;",
        ),
        (
            "region appearance = config;",
            "region appearance = config; region appearance = config;",
        ),
        ("region geometry;", "region appearance;"),
    ] {
        let bad = EXAMPLE.replace(a, b);
        assert_ne!(bad, EXAMPLE);
        assert_eq!(
            blazar::compile(&bad).unwrap_err().code,
            "E-TRAIT-001",
            "{bad}"
        );
    }
}

#[test]
fn forward_calls_and_multiple_implementors() {
    let src = format!(
        r#"
        pub fn paint_other(p:&mut Card) {{invoke(p);}}
        pub fn paint_static(p:&mut Panel) {{invoke(p);}}
        fn invoke<R:Render>(r:view R) {{ r.render(); }}
        {EXAMPLE}
        struct Card {{
            region nested {{
                region look {{theme:Theme}}
                region state {{dirty:bool}}
            }}
        }}
        impl Render for Card {{
            region geometry = nested.state;
            region appearance = nested.look;
            fn render(self:view Self) uses write(self.nested.state) {{
                self.nested.state.dirty=true;
            }}
        }}
    "#
    );
    let mut batch = Batch::default();
    batch.add(blazar::compile(&src).unwrap());
    batch.verify("multiple_implementors");
    for (from, to, code) in [
        (
            "appearance = nested.look",
            "appearance = nested",
            "E-TRAIT-001",
        ),
        (
            "uses write(self.nested.state)",
            "uses read(self.nested.state)",
            "E-TRAIT-001",
        ),
        (
            "paint_other(p:&mut Card)",
            "paint_other(p:&Card)",
            "E-PERM-001",
        ),
    ] {
        assert_eq!(
            blazar::compile(&src.replace(from, to)).unwrap_err().code,
            code
        );
    }
}
