pub struct Armed<T, F: FnOnce(T)> {
    armed: Option<(T, F)>,
}

impl<T, F: FnOnce(T)> Armed<T, F> {
    pub fn new(value: T, fallback: F) -> Self {
        Self {
            armed: Some((value, fallback)),
        }
    }

    pub fn take(mut self) -> T {
        self.armed
            .take()
            .expect("Armed::take called after disarming")
            .0
    }
}

impl<T, F: FnOnce(T)> Drop for Armed<T, F> {
    fn drop(&mut self) {
        if let Some((value, fallback)) = self.armed.take() {
            fallback(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Armed;
    use std::cell::Cell;
    use std::rc::Rc;

    struct Capture(Rc<Cell<usize>>);

    impl Drop for Capture {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn armed_drop_runs_fallback_once_and_drops_capture() {
        let calls = Rc::new(Cell::new(0));
        let drops = Rc::new(Cell::new(0));
        let capture = Capture(Rc::clone(&drops));
        let fallback = Rc::clone(&calls);

        drop(Armed::new(7, move |value| {
            let _capture = capture;
            assert_eq!(value, 7);
            fallback.set(fallback.get() + 1);
        }));

        assert_eq!(calls.get(), 1);
        assert_eq!(drops.get(), 1);
    }

    #[test]
    fn take_disarms_without_running_fallback() {
        let calls = Rc::new(Cell::new(0));
        let drops = Rc::new(Cell::new(0));
        let capture = Capture(Rc::clone(&drops));
        let fallback = Rc::clone(&calls);

        let value = Armed::new(9, move |_| {
            let _capture = capture;
            fallback.set(fallback.get() + 1);
        })
        .take();

        assert_eq!(value, 9);
        assert_eq!(calls.get(), 0);
        assert_eq!(drops.get(), 1);
    }
}
