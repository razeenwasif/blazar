use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll, Waker},
};

fn poll<F: Future>(f: &mut Pin<Box<F>>) -> Poll<F::Output> {
    f.as_mut().poll(&mut Context::from_waker(Waker::noop()))
}
fn events(expected: &[&str]) {
    assert_eq!(
        std::mem::take(&mut *blazar_host::EVENTS.lock().unwrap()),
        expected
    );
}
fn main() {
    drop(choose(StreamGuard::begin(1), true));
    events(&["abort:1"]);

    let mut suspended = Box::pin(choose(StreamGuard::begin(2), true));
    assert!(poll(&mut suspended).is_pending());
    drop(suspended);
    events(&["abort:2"]);

    let mut normal = Box::pin(choose(StreamGuard::begin(3), true));
    assert!(poll(&mut normal).is_pending());
    assert!(matches!(poll(&mut normal), Poll::Ready(())));
    drop(normal);
    events(&["finish:3"]);

    let mut forever = Box::pin(endless(StreamGuard::begin(4)));
    assert!(poll(&mut forever).is_pending());
    events(&[]);
    drop(forever);
    events(&["abort:4"]);

    let mut transferred = Box::pin(transfer(StreamGuard::begin(5)));
    assert!(matches!(poll(&mut transferred), Poll::Ready(())));
    drop(transferred);
    events(&["abort:5"]);

    let request = || StreamTurnRequest(Ok(String::from("reply")));
    let mut repeating = Box::pin(choose(StreamGuard::begin(6), false));
    for _ in 0..3 {
        assert!(poll(&mut repeating).is_pending());
        events(&[]);
    }
    drop(repeating);
    events(&["abort:6"]);

    for flag in [false, true] {
        for stop in 0..=2 {
            let mut pending = Box::pin(result_flow(request(), flag));
            for _ in 0..stop {
                assert!(poll(&mut pending).is_pending());
            }
            events(&[]);
            drop(pending);
            if stop == 0 {
                events(&[]);
            } else {
                events(&["abort:40"]);
            }
        }
    }
    let mut branch = Box::pin(result_flow(request(), true));
    assert!(poll(&mut branch).is_pending());
    assert!(poll(&mut branch).is_pending());
    assert!(matches!(poll(&mut branch), Poll::Ready(Ok(text)) if text == "reply"));
    drop(branch);
    events(&["finish:40"]);

    let mut failed = Box::pin(result_flow(StreamTurnRequest(Err(StreamError {})), false));
    assert!(poll(&mut failed).is_pending());
    assert!(poll(&mut failed).is_pending());
    assert!(matches!(poll(&mut failed), Poll::Ready(Err(_))));
    drop(failed);
    events(&["fail:40"]);
}
