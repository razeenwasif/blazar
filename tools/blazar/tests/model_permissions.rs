//! Gate 1 (docs/lang/SPEC.md §21): Exhaustive finite-region static permission
//! model checking `blazar::compile` against an independent permission oracle.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Perm {
    None = 0,
    Read = 1,
    Write = 2,
}

impl Perm {
    const ALL: [Self; 3] = [Self::None, Self::Read, Self::Write];

    fn from_index(n: usize) -> [Self; 3] {
        [
            Self::ALL[n % 3],
            Self::ALL[(n / 3) % 3],
            Self::ALL[(n / 9) % 3],
        ]
    }
}

type PermVec = [Perm; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Receiver {
    Shared,
    Exclusive,
    View(PermVec),
}

impl Receiver {
    fn available(self) -> PermVec {
        match self {
            Self::Shared => [Perm::Read; 3],
            Self::Exclusive => [Perm::Write; 3],
            Self::View(p) => p,
        }
    }

    fn signature_with_return(self, name: &str, ret: Option<&str>) -> String {
        let ret_part = ret.map_or_else(String::new, |r| format!(" {r}"));
        match self {
            Self::Shared => format!("{name}(x: &Model){ret_part}"),
            Self::Exclusive => format!("{name}(x: &mut Model){ret_part}"),
            Self::View(p) => {
                let uses = format_uses(p);
                if uses.is_empty() {
                    format!("{name}(x: view Model){ret_part}")
                } else {
                    format!("{name}(x: view Model){ret_part} uses {uses}")
                }
            }
        }
    }

    fn signature(self, name: &str) -> String {
        self.signature_with_return(name, None)
    }
}

const REGIONS: [&str; 3] = ["a", "tree.b", "tree.c"];

const RECORD: &str = r#"struct Model {
    region a { n: u64, flag: bool }
    region tree {
        region b { n: u64 }
        region c { flag: bool }
    }
}
"#;

fn allows(avail: PermVec, req: PermVec) -> bool {
    avail[0] >= req[0] && avail[1] >= req[1] && avail[2] >= req[2]
}

fn max_vec(a: PermVec, b: PermVec) -> PermVec {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])]
}

fn format_uses(p: PermVec) -> String {
    REGIONS
        .iter()
        .zip(p)
        .filter_map(|(r, perm)| match perm {
            Perm::None => None,
            Perm::Read => Some(format!("read(x.{r})")),
            Perm::Write => Some(format!("write(x.{r})")),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn body_for(req: PermVec) -> String {
    let mut out = String::new();
    for (idx, (region, perm)) in REGIONS.iter().zip(req).enumerate() {
        match perm {
            Perm::None => {}
            Perm::Read => {
                let field = if *region == "tree.c" { "flag" } else { "n" };
                out.push_str(&format!("let _r{idx} = &x.{region}.{field}; "));
            }
            Perm::Write => {
                if *region == "tree.c" {
                    out.push_str(&format!("x.{region}.flag = true; "));
                } else {
                    out.push_str(&format!("x.{region}.n += 1; "));
                }
            }
        }
    }
    out
}

#[path = "fixtures/model_batch.rs"]
mod model_batch;
use model_batch::Batch;
impl Batch {
    fn check_against_oracle(&mut self, src: &str, expected_err: Option<&str>, context: &str) {
        match (blazar::compile(src), expected_err) {
            (Ok(rust), None) => {
                self.add(rust);
            }
            (Err(e), Some(code)) => {
                assert_eq!(e.code, code, "wrong error code for {context}: {e:?}\n{src}");
            }
            (Ok(_), Some(code)) => {
                panic!("oracle expected {code}, but compiler accepted {context}:\n{src}");
            }
            (Err(e), None) => {
                panic!(
                    "oracle expected accept, but compiler rejected {context} with {e:?}:\n{src}"
                );
            }
        }
    }
}
fn all_receivers_including_empty_pub_view() -> Vec<(bool, Receiver)> {
    let mut out = vec![
        (false, Receiver::Shared),
        (false, Receiver::Exclusive),
        // `pub fn` with `view` and no `uses` is not inferred: available = [None; 3].
        (true, Receiver::View([Perm::None; 3])),
    ];
    for n in 1..27 {
        out.push((false, Receiver::View(Perm::from_index(n))));
    }
    out
}

fn all_nonempty_receivers() -> Vec<Receiver> {
    let mut out = vec![Receiver::Shared, Receiver::Exclusive];
    for n in 1..27 {
        out.push(Receiver::View(Perm::from_index(n)));
    }
    out
}

#[test]
fn exhaustive_projection_and_receiver_matrix() {
    let mut batch = Batch::default();
    let receivers = all_receivers_including_empty_pub_view();
    for (is_pub, recv) in receivers {
        let avail = recv.available();
        let vis = if is_pub { "pub " } else { "" };
        for req_idx in 0..27 {
            let req = Perm::from_index(req_idx);
            let sig = recv.signature("check");
            let body = body_for(req);
            let src = format!("{RECORD}{vis}fn {sig} {{ {body} }}");
            let expected = if allows(avail, req) {
                None
            } else {
                Some("E-PERM-001")
            };
            batch.check_against_oracle(&src, expected, &format!("avail={avail:?} req={req:?}"));
        }
    }
    batch.verify("exhaustive_projection_and_receiver_matrix");
}

#[test]
fn exhaustive_call_projection_and_inference_matrix() {
    let mut batch = Batch::default();
    let callers = all_nonempty_receivers();
    for req_idx in 1..27 {
        let req = Perm::from_index(req_idx);
        let declared_callee = format!(
            "fn callee(x: view Model) uses {} {{ {} }}",
            format_uses(req),
            body_for(req)
        );
        let inferred_callee = format!("fn callee(x: view Model) {{ {} }}", body_for(req));

        for caller in &callers {
            let avail = caller.available();
            let expected = if allows(avail, req) {
                None
            } else {
                Some("E-PERM-001")
            };
            let caller_src = format!("fn caller{} {{ callee(x); }}", caller.signature(""));
            for (kind, callee_src) in [
                ("declared", &declared_callee),
                ("inferred", &inferred_callee),
            ] {
                let src = format!("{RECORD}{callee_src}\n{caller_src}");
                batch.check_against_oracle(
                    &src,
                    expected,
                    &format!("{kind} avail={avail:?} req={req:?}"),
                );
            }
        }
    }
    batch.verify("exhaustive_call_projection_and_inference_matrix");
}

#[test]
fn exhaustive_two_call_reborrow_matrix() {
    let mut batch = Batch::default();
    // All 26 non-empty view callers x 8 two-region callees x 8 two-region callees.
    for avail_idx in 1..27 {
        let avail = Perm::from_index(avail_idx);
        let caller = Receiver::View(avail);
        let caller_sig = caller.signature("caller");
        for r1 in 1..9 {
            let req1 = [Perm::ALL[r1 % 3], Perm::ALL[r1 / 3], Perm::None];
            let c1 = format!(
                "fn c1(x: view Model) uses {} {{ {} }}",
                format_uses(req1),
                body_for(req1)
            );
            for r2 in 1..9 {
                let req2 = [Perm::ALL[r2 % 3], Perm::ALL[r2 / 3], Perm::None];
                let c2 = format!(
                    "fn c2(x: view Model) uses {} {{ {} }}",
                    format_uses(req2),
                    body_for(req2)
                );
                let combined = max_vec(req1, req2);
                let expected = if allows(avail, combined) {
                    None
                } else {
                    Some("E-PERM-001")
                };
                let src = format!("{RECORD}{c1}\n{c2}\nfn {caller_sig} {{ c1(x); c2(x); }}");
                batch.check_against_oracle(
                    &src,
                    expected,
                    &format!("two-call avail={avail:?} req1={req1:?} req2={req2:?}"),
                );
            }
        }
    }
    batch.verify("exhaustive_two_call_reborrow_matrix");
}

#[test]
fn conflicting_declarations_and_invalid_call_shapes() {
    let mut batch = Batch::default();
    // Duplicate region in `uses` must always fail with E-PERM-001, even for read+read.
    for region in REGIONS {
        for p1 in ["read", "write"] {
            for p2 in ["read", "write"] {
                let src = format!(
                    "{RECORD}fn dup(x: view Model) uses {p1}(x.{region}), {p2}(x.{region}) {{}}"
                );
                batch.check_against_oracle(
                    &src,
                    Some("E-PERM-001"),
                    &format!("dup {region} {p1}+{p2}"),
                );
            }
        }
    }

    // `uses` on non-view receivers must fail with E-TYPE.
    for mode in ["&Model", "&mut Model"] {
        let src = format!("{RECORD}fn bad(x: {mode}) uses read(x.a) {{}}");
        batch.check_against_oracle(&src, Some("E-TYPE"), &format!("uses on {mode}"));
    }

    // Calling a non-view callee must fail with E-TYPE.
    for mode in ["&Model", "&mut Model"] {
        let src =
            format!("{RECORD}fn target(x: {mode}) {{}} fn caller(x: &mut Model) {{ target(x); }}");
        batch.check_against_oracle(&src, Some("E-TYPE"), &format!("call non-view {mode}"));
    }

    // Shadowing a callee with a local borrow must fail with E-TYPE.
    let shadowed = format!(
        "{RECORD}fn target(x: view Model) uses read(x.a) {{}} fn caller(x: view Model) uses read(x.a) {{ let target = &x.a.n; target(x); }}"
    );
    batch.check_against_oracle(&shadowed, Some("E-TYPE"), "shadowed callee");
}

#[test]
fn exhaustive_return_projection_matrix() {
    let mut batch = Batch::default();
    let region_field_ty = |r: &str| match r {
        "a" | "tree.b" => ("n", "u64"),
        "tree.c" => ("flag", "bool"),
        _ => unreachable!(),
    };

    for recv in all_nonempty_receivers() {
        let avail = recv.available();
        for ret_r in REGIONS {
            let (_, ret_ty) = region_field_ty(ret_r);
            for tail_r in REGIONS {
                let (tail_field, _) = region_field_ty(tail_r);
                let sig =
                    recv.signature_with_return("proj", Some(&format!("-> &x.{ret_r} {ret_ty}")));
                let src = format!("{RECORD}fn {sig} {{ &x.{tail_r}.{tail_field} }}");
                let expected = if !matches!(recv, Receiver::View(_)) || ret_r != tail_r {
                    Some("E-PERM-003")
                } else if avail[REGIONS.iter().position(|&r| r == ret_r).unwrap()] < Perm::Read {
                    Some("E-PERM-001")
                } else {
                    None
                };
                batch.check_against_oracle(
                    &src,
                    expected,
                    &format!("proj recv={recv:?} ret={ret_r} tail={tail_r}"),
                );
            }
        }
    }
    batch.verify("exhaustive_return_projection_matrix");
}

#[test]
fn r01_parent_and_descendant_overlap() {
    for (a, b) in [
        ("write(x.tree)", "read(x.tree.b)"),
        ("write(x.tree.c)", "read(x.tree)"),
        ("write(x.tree)", "write(x.tree.c)"),
    ] {
        for (left, right) in [(a, b), (b, a)] {
            let src = format!("{RECORD} fn f(x:view Model) uses {left}, {right} {{}}");
            assert_eq!(
                blazar::compile(&src).unwrap_err().code,
                "E-PERM-001",
                "{src}"
            );
        }
    }
    for bad in [
        "write(x.tree), read(x.tree.bad)",
        "write(x.t), read(x.tree.b)",
        "write(x.tree), read(other.tree.b)",
    ] {
        let src = format!("{RECORD} fn f(x:view Model) uses {bad} {{}}");
        assert_eq!(blazar::compile(&src).unwrap_err().code, "E-TYPE");
    }
}

#[test]
fn r01_view_cannot_be_stored() {
    for storage in [
        "struct Escape { region saved { x: view Model } }",
        "struct Escape { x: view Model }",
    ] {
        assert_eq!(
            blazar::compile(&format!("{RECORD}{storage}"))
                .unwrap_err()
                .code,
            "E-PERM-002"
        );
    }
}
