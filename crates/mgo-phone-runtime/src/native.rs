use std::sync::Mutex;

use crate::model::{LocalTarget, OperationStatus};

/// Result of a mock/native dispatch attempt. `Pending` models a backend that
/// accepted work but has not yet reported a terminal result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeExecution {
    Completed,
    FailedNoEffect,
    PartialEffect,
    OutcomeUnknown,
    Pending,
}

/// Platform-specific discovery and injection belong behind this seam. The
/// mock implementation is deterministic and performs no device or OS access.
pub trait NativeBridge: Send + Sync {
    fn discover_targets(&self) -> Vec<LocalTarget>;
    fn execute(&self, operation_id: &str, payload: &str) -> Result<NativeExecution, String>;
    fn cancel(&self, operation_id: &str) -> Result<(), String>;
    fn release_held_input(&self) -> Result<(), String>;
}

#[derive(Debug)]
pub struct MockNativeBridge {
    pub targets: Vec<LocalTarget>,
    pub execution: NativeExecution,
    cancellations: Mutex<Vec<String>>,
    held_input_releases: Mutex<usize>,
}

impl Default for MockNativeBridge {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            execution: NativeExecution::Completed,
            cancellations: Mutex::new(Vec::new()),
            held_input_releases: Mutex::new(0),
        }
    }
}

impl MockNativeBridge {
    pub fn with_execution(execution: NativeExecution) -> Self {
        Self {
            targets: Vec::new(),
            execution,
            cancellations: Mutex::new(Vec::new()),
            held_input_releases: Mutex::new(0),
        }
    }

    pub fn cancellations(&self) -> Vec<String> {
        self.cancellations
            .lock()
            .expect("mock cancellation mutex")
            .clone()
    }

    pub fn held_input_release_count(&self) -> usize {
        *self
            .held_input_releases
            .lock()
            .expect("mock held-input mutex")
    }
}

impl NativeBridge for MockNativeBridge {
    fn discover_targets(&self) -> Vec<LocalTarget> {
        self.targets.clone()
    }

    fn execute(&self, _operation_id: &str, _payload: &str) -> Result<NativeExecution, String> {
        Ok(self.execution)
    }

    fn cancel(&self, operation_id: &str) -> Result<(), String> {
        self.cancellations
            .lock()
            .expect("mock cancellation mutex")
            .push(operation_id.to_owned());
        Ok(())
    }

    fn release_held_input(&self) -> Result<(), String> {
        let mut releases = self
            .held_input_releases
            .lock()
            .expect("mock held-input mutex");
        *releases += 1;
        Ok(())
    }
}

pub fn terminal(status: &OperationStatus) -> bool {
    status.state.is_terminal()
}
