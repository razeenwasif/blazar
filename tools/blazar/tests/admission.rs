use blazar::{TokenBinding, compile, compile_with_token};

const PILOT: &str = include_str!("../examples/admission.blz");

#[test]
fn wrapping_is_explicit_and_host_independent() {
    let fixture = compile(PILOT).unwrap();
    let real = compile_with_token(PILOT, TokenBinding::Tokio).unwrap();
    assert!(fixture.contains("pub struct CancellationToken"));
    assert!(!real.contains("pub struct CancellationToken"));
    assert!(real.contains("pub use ::tokio_util::sync::CancellationToken;"));
    for output in [fixture, real] {
        assert!(output.contains("active_cancel_gen.wrapping_add(1)"));
    }
    let ordinary = compile(&PILOT.replace("+%=", "+=")).unwrap();
    assert!(ordinary.contains("active_cancel_gen += 1;"));
    assert!(!ordinary.contains("wrapping_add"));
}

#[test]
fn wrapping_requires_exclusive_u64() {
    for bad in [
        PILOT.replace("write(", "read("),
        PILOT.replace(": u64", ": bool"),
    ] {
        assert!(compile_with_token(&bad, TokenBinding::Tokio).is_err());
    }
}
