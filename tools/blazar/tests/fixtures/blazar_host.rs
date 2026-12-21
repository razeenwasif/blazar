//! Deterministic host for the async compiler tests, not a Baryon transport.
use super::StreamError;
use std::future::poll_fn;
use std::sync::Mutex;
use std::task::Poll;

pub static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
pub fn abort_turn_nonblocking(id: u64) {
    EVENTS.lock().unwrap().push(format!("abort:{id}"));
}
pub fn log_cancel(tag: String) {
    EVENTS.lock().unwrap().push(tag);
}
pub struct StreamTurnRequest(pub Result<String, StreamError>);
pub async fn read_sse(req: StreamTurnRequest) -> Result<String, StreamError> {
    yield_once().await;
    req.0
}
pub async fn yield_once() {
    let mut first = true;
    poll_fn(move |cx| {
        if std::mem::take(&mut first) {
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
}
