//! Bounded differential check for the linear-obligation CFG rules.
#[path = "fixtures/model_batch.rs"]
mod model_batch;
use model_batch::Batch;

const OWNER: &str = "linear struct Ticket { id: u64 } impl Ticket { pub fn begin(id:u64)->Self { Self{id} } pub consume fn close(self) {} }";

// Each base-three digit is one owner's action: preserve, close or transfer.
// A consuming callee discharges the transferred owner exactly once.
fn edge(code: usize) -> String {
    ["a", "b"]
        .into_iter()
        .enumerate()
        .map(|(i, n)| match code / 3usize.pow(i as u32) % 3 {
            0 => String::new(),
            1 => format!("{n}.close();"),
            _ => format!("settle({n});"),
        })
        .collect()
}
fn once(path: &[usize]) -> bool {
    [1, 3]
        .iter()
        .all(|div| path.iter().filter(|code| **code / div % 3 != 0).count() == 1)
}
fn check(batch: &mut Batch, src: &str, want: bool) {
    let result = blazar::compile(src);
    if let Err(e) = &result {
        assert!(e.code.starts_with("E-LIN-"), "{e:?}: {src}");
    }
    assert_eq!(result.is_ok(), want, "{:?} {src}", result.as_ref().err());
    if let Ok(rust) = result {
        batch.add(rust);
    }
}
fn source(body: &str) -> String {
    format!(
        "{OWNER} fn settle(x:Ticket) {{x.close();}} fn run(flag:bool) {{ let a=Ticket::begin(1); let b=Ticket::begin(2); {body} }}"
    )
}
#[test]
fn bounded_branch_loop_and_transfer_edges() {
    let mut batch = Batch::default();
    for left in 0..9 {
        for right in 0..9 {
            for after in 0..9 {
                let (a, b, c) = (edge(left), edge(right), edge(after));
                let valid = once(&[left, after]) && once(&[right, after]);
                check(
                    &mut batch,
                    &source(&format!("if flag {{ {a} }} else {{ {b} }} {c}")),
                    valid,
                );
                check(
                    &mut batch,
                    &source(&format!(
                        "loop {{ if flag {{ {a} break; }} else {{ {b} break; }} }} {c}"
                    )),
                    valid,
                );
                // Zero or arbitrarily many backedges followed by exactly one break.
                check(
                    &mut batch,
                    &source(&format!(
                        "loop {{ if flag {{ {a} continue; }} {b} break; }} {c}"
                    )),
                    left == 0 && once(&[right, after]),
                );
            }
        }
    }
    batch.verify("bounded_branch_loop_and_transfer_edges");
}
#[test]
fn bounded_error_edges() {
    let mut batch = Batch::default();
    for before in 0..9 {
        for success in 0..9 {
            for failure in 0..=9 {
                let handler = if failure == 9 {
                    String::new()
                } else {
                    format!("on err(e) {{ {} return Err(e); }}", edge(failure))
                };
                let src=format!("{OWNER} fn settle(x:Ticket) {{x.close();}} fn run()->Result<String,StreamError> {{
                let a=Ticket::begin(1); let b=Ticket::begin(2);
                {} let text=fetch_response()? {handler}; {} Ok(text) }}",edge(before),edge(success));
                check(
                    &mut batch,
                    &src,
                    once(&[before, success]) && once(&[before, failure % 9]),
                );
            }
        }
    }
    batch.verify("bounded_error_edges");
}
#[test]
fn bounded_await_success_error_and_cancel() {
    let src = include_str!("../examples/async.blz");
    for ok in 0..3 {
        for err in 0..3 {
            for cancel in 0..2 {
                let mut case = src
                    .replace("guard.finish(&text);", &"guard.finish(&text);".repeat(ok))
                    .replace("guard.fail(&e);", &"guard.fail(&e);".repeat(err));
                if cancel == 0 {
                    case = case[case.find("pub async fn").unwrap()..].to_owned();
                }
                let result = blazar::compile(&case);
                let expected = match (cancel, err, ok) {
                    (0, _, _) => Some("E-CANCEL-001"),
                    (_, 0, _) | (_, 1, 0) => Some("E-LIN-003"),
                    (_, 1, 1) => None,
                    _ => Some("E-LIN-004"),
                };
                assert_eq!(
                    result.err().map(|e| e.code),
                    expected,
                    "ok={ok} err={err} cancel={cancel}"
                );
            }
        }
    }
}
