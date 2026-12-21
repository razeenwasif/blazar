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
    let req = || StreamTurnRequest(Ok(String::from("reply")));
    drop(stream_turn(StreamGuard::begin(1), req()));
    events(&["abort:1"]);
    let mut pending = Box::pin(stream_turn(StreamGuard::begin(2), req()));
    assert!(poll(&mut pending).is_pending());
    events(&[]);
    drop(pending);
    events(&["abort:2"]);

    let mut ok = Box::pin(stream_turn(StreamGuard::begin(3), req()));
    assert!(poll(&mut ok).is_pending());
    assert!(matches!(poll(&mut ok),Poll::Ready(Ok(text)) if text=="reply"));
    drop(ok);
    events(&["finish:3"]);
    let mut err = Box::pin(stream_turn(
        StreamGuard::begin(4),
        StreamTurnRequest(Err(StreamError {})),
    ));
    assert!(poll(&mut err).is_pending());
    assert!(matches!(poll(&mut err), Poll::Ready(Err(_))));
    drop(err);
    events(&["fail:4"]);

    drop(local("unpolled".into(), 5));
    events(&[]);
    let mut active = Box::pin(local("captured".into(), 6));
    assert!(poll(&mut active).is_pending());
    drop(active);
    events(&["captured", "abort:6"]);
    let mut done = Box::pin(local("unused".into(), 7));
    assert!(poll(&mut done).is_pending());
    assert!(poll(&mut done).is_ready());
    drop(done);
    events(&["finish:7"]);

    let mut nested = Box::pin(parent(StreamGuard::begin(8)));
    assert!(poll(&mut nested).is_pending());
    drop(nested);
    events(&["abort:8"]);
    let mut cancelled = Box::pin(stop(StreamGuard::begin(9)));
    assert!(poll(&mut cancelled).is_ready());
    drop(cancelled);
    events(&["abort:9"]);
    let mut awaited = Box::pin(parent(StreamGuard::begin(10)));
    assert!(poll(&mut awaited).is_pending());
    assert!(poll(&mut awaited).is_ready());
    drop(awaited);
    events(&["finish:10"]);

    // An owner with no syntactic use still belongs to the pending future.
    let mut never = Box::pin(forever(StreamGuard::begin(11)));
    events(&[]);
    for _ in 0..3 {
        assert!(poll(&mut never).is_pending());
        events(&[]);
    }
    drop(never);
    events(&["abort:11"]);

    // Cancellation before poll, at the loop yield, during the fallible
    // read, and in the success or error continuation, then ordinary exit.
    for failed in [false, true] {
        for defer in [false, true] {
            let pending = if defer { 3 } else { 2 };
            for stop in 0..=pending + 1 {
                let request = if failed {
                    StreamTurnRequest(Err(StreamError {}))
                } else {
                    req()
                };
                let mut task = Box::pin(poll_turn(StreamGuard::begin(12), request, false, defer));
                events(&[]);
                for _ in 0..stop.min(pending) {
                    assert!(poll(&mut task).is_pending());
                    events(&[]);
                }
                if stop > pending {
                    match poll(&mut task) {
                        Poll::Ready(v) => assert_eq!(v.is_err(), failed),
                        _ => panic!("expected completion"),
                    }
                    events(&[if failed { "fail:12" } else { "finish:12" }]);
                    drop(task);
                    events(&[]);
                } else {
                    drop(task);
                    events(&["abort:12"]);
                }
            }
        }
    }
    let mut paused = Box::pin(poll_turn(StreamGuard::begin(13), req(), true, false));
    for _ in 0..5 {
        assert!(poll(&mut paused).is_pending());
        events(&[]);
    }
    drop(paused);
    events(&["abort:13"]);
}
