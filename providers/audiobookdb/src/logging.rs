use std::sync::Arc;

/// Minimal line logger. Tests replace the sink to inspect everything the provider logs.
#[derive(Clone)]
pub struct Logger {
    sink: Arc<dyn Fn(&str) + Send + Sync>,
}

impl Logger {
    pub fn stderr() -> Self {
        Self {
            sink: Arc::new(|line| eprintln!("{line}")),
        }
    }

    pub fn new<F>(sink: F) -> Self
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        Self {
            sink: Arc::new(sink),
        }
    }

    pub fn line(&self, message: &str) {
        (self.sink)(message);
    }
}
