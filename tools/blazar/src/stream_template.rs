#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stop {
    Cancelled,
    TooLong,
    InvalidUtf8,
    Closed,
}

#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
    stopped: Option<Stop>,
}

impl Decoder {
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn pending_capacity(&self) -> usize {
        self.pending.capacity()
    }

    fn stop(&mut self, cause: Stop) -> Result<(), Stop> {
        self.pending = Vec::new();
        self.stopped = Some(cause);
        Err(cause)
    }

    pub fn finish(&mut self, cancelled: impl FnOnce() -> bool) -> Result<(), Stop> {
        if let Some(cause) = self.stopped {
            return Err(cause);
        }
        self.pending = Vec::new();
        self.stopped = Some(Stop::Closed);
        if cancelled() {
            return self.stop(Stop::Cancelled);
        }
        Ok(())
    }

    pub fn feed(
        &mut self,
        bytes: &[u8],
        mut cancelled: impl FnMut() -> bool,
        mut send: impl FnMut(&str),
    ) -> Result<(), Stop> {
        if let Some(cause) = self.stopped {
            return Err(cause);
        }
        // A caught panic in either callback must not allow replay.
        self.stopped = Some(Stop::Closed);
        let mut remaining = bytes;
        while !remaining.is_empty() {
            if cancelled() {
                return self.stop(Stop::Cancelled);
            }
            // Restart the scan budget at each LF so short contiguous lines
            // never spill just because they straddle a polling boundary.
            let window = &remaining[..remaining.len().min(4096)];
            let Some(part) = window.split_inclusive(|&b| b == b'\n').next() else {
                break;
            };
            remaining = &remaining[part.len()..];
            let complete = part.strip_suffix(b"\n");
            let raw = complete.unwrap_or(part);
            if raw.len() > LIMIT - self.pending.len() {
                return self.stop(Stop::TooLong);
            }
            let line = if self.pending.is_empty() && complete.is_some() {
                raw
            } else {
                let needed = self.pending.len() + raw.len();
                let capacity = self.pending.capacity();
                if needed > capacity {
                    // LIMIT is checked above and never exceeds 1 MiB.
                    // Vec's implicit doubling could overshoot a non-power-of-two cap.
                    let target = needed.max(64).max(capacity * 2).min(LIMIT);
                    self.pending.reserve_exact(target - self.pending.len());
                }
                self.pending.extend_from_slice(raw);
                if complete.is_none() {
                    continue;
                }
                &self.pending
            };
            let Ok(text) = ::std::str::from_utf8(line) else {
                return self.stop(Stop::InvalidUtf8);
            };
            if let Some(data) = select(text) {
                if cancelled() {
                    return self.stop(Stop::Cancelled);
                }
                send(data);
            }
            self.pending.clear();
        }
        if cancelled() {
            return self.stop(Stop::Cancelled);
        }
        self.stopped = None;
        Ok(())
    }
}
