use super::Diagnostic;

const MAX_STEPS_INVOCATION: usize = 100_000;
const MAX_STEPS_MODULE: usize = 1_000_000;
const MAX_HEAP_INVOCATION: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 128;
const MAX_EXPANSION_MODULE: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct Budget {
    steps_invocation: usize,
    steps_module: usize,
    heap_invocation: usize,
    expansion_module: usize,
}

impl Budget {
    pub(super) fn begin(&mut self) {
        self.steps_invocation = 0;
        self.heap_invocation = 0;
    }

    pub(super) fn step(&mut self, line: usize) -> Result<(), Diagnostic> {
        let invocation = self.steps_invocation.checked_add(1);
        let module = self.steps_module.checked_add(1);
        match (invocation, module) {
            (Some(i), Some(m)) if i <= MAX_STEPS_INVOCATION && m <= MAX_STEPS_MODULE => {
                self.steps_invocation = i;
                self.steps_module = m;
                Ok(())
            }
            _ => Err(exceeded(line, "step budget exceeded")),
        }
    }

    pub(super) fn heap(&mut self, bytes: usize, line: usize) -> Result<(), Diagnostic> {
        let total = self.heap_invocation.checked_add(bytes);
        match total {
            Some(total) if total <= MAX_HEAP_INVOCATION => {
                self.heap_invocation = total;
                Ok(())
            }
            _ => Err(exceeded(line, "heap budget exceeded")),
        }
    }

    pub(super) fn depth(&self, frames: usize, line: usize) -> Result<(), Diagnostic> {
        if frames <= MAX_DEPTH {
            Ok(())
        } else {
            Err(exceeded(line, "depth budget exceeded"))
        }
    }

    pub(super) fn expansion(&mut self, bytes: usize, line: usize) -> Result<(), Diagnostic> {
        let total = self.expansion_module.checked_add(bytes);
        match total {
            Some(total) if total <= MAX_EXPANSION_MODULE => {
                self.expansion_module = total;
                Ok(())
            }
            _ => Err(exceeded(line, "expansion budget exceeded")),
        }
    }
}

fn exceeded(line: usize, message: &'static str) -> Diagnostic {
    Diagnostic::new("E-CT-002", line, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_exact_limits() {
        let mut budget = Budget::default();
        for i in 0..MAX_STEPS_MODULE {
            if i % MAX_STEPS_INVOCATION == 0 {
                budget.begin();
            }
            budget.step(8).unwrap();
        }
        // A fresh invocation has room; the module does not.
        budget.begin();
        assert_eq!(budget.step(9).unwrap_err().code, "E-CT-002");

        budget.heap(MAX_HEAP_INVOCATION, 10).unwrap();
        budget.begin();
        budget.heap(MAX_HEAP_INVOCATION, 11).unwrap();
        budget.depth(MAX_DEPTH, 12).unwrap();
        budget.expansion(MAX_EXPANSION_MODULE, 13).unwrap();
    }

    #[test]
    fn rejects_overflow_and_limits() {
        let mut budget = Budget::default();
        budget.heap(usize::MAX, 3).unwrap_err();
        assert_eq!(budget.heap(MAX_HEAP_INVOCATION + 1, 4).unwrap_err().line, 4);
        budget.depth(MAX_DEPTH + 1, 5).unwrap_err();
        budget.expansion(MAX_EXPANSION_MODULE, 6).unwrap();
        budget.expansion(1, 7).unwrap_err();
        let mut steps = Budget::default();
        for _ in 0..MAX_STEPS_INVOCATION {
            steps.step(8).unwrap();
        }
        steps.step(9).unwrap_err();
    }
}
