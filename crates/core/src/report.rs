//! How long-running steps tell the user what's happening.

/// What a progress count is measuring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Bytes,
    Files,
}

/// Receives progress from install steps. The CLI prints it; a GUI could
/// drive a progress bar from the same calls.
pub trait Reporter {
    /// A new step is starting.
    fn step(&self, message: &str);

    /// Progress within the current step.
    fn progress(&self, _done: u64, _total: Option<u64>, _unit: Unit) {}

    /// The current step's progress is finished.
    fn progress_done(&self) {}
}
