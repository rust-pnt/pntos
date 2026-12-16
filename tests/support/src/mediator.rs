use std::sync::{Arc, Mutex};

use aspn::TypeTimestamp;
use pntos_api::orchestration::{MessageStreams, Selection, Stream};
use pntos_api::{LogLevel, Mediator, PntosMessage, Registry, Result};

use crate::lock::Locked;
use crate::registry::MemoryRegistry;

/// A mediator that records every message and log line it receives.
/// It has no filters or solutions.
#[derive(Default)]
pub struct Recorder {
    registry: MemoryRegistry,
    processed: Mutex<Vec<Arc<PntosMessage>>>,
    broadcast: Mutex<Vec<Arc<PntosMessage>>>,
    lines: Mutex<Vec<(LogLevel, String)>>,
}

impl Recorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Messages passed to [`Mediator::process_message`], oldest first.
    pub fn processed(&self) -> Vec<Arc<PntosMessage>> {
        self.processed.locked().clone()
    }

    /// Messages passed to [`Mediator::broadcast`], oldest first.
    pub fn broadcast(&self) -> Vec<Arc<PntosMessage>> {
        self.broadcast.locked().clone()
    }

    /// Log lines, oldest first.
    pub fn lines(&self) -> Vec<(LogLevel, String)> {
        self.lines.locked().clone()
    }
}

impl Mediator for Recorder {
    fn filter_descriptions(&self) -> Vec<String> {
        Vec::new()
    }

    fn request_solutions(
        &self,
        times: &[TypeTimestamp],
        _filter: Option<&str>,
    ) -> Result<Vec<Option<Arc<PntosMessage>>>> {
        Ok(vec![None; times.len()])
    }

    fn process_message(&self, message: Arc<PntosMessage>) {
        self.processed.locked().push(message);
    }

    fn broadcast(
        &self,
        message: Arc<PntosMessage>,
        _transport: Option<&str>,
        _destination: Option<&str>,
    ) {
        self.broadcast.locked().push(message);
    }

    fn log(&self, level: LogLevel, message: &str) {
        self.lines.locked().push((level, message.to_owned()));
    }

    fn registry(&self) -> &dyn Registry {
        &self.registry
    }
}

/// Stream subscriptions that do nothing.
pub struct NoStreams;

impl MessageStreams for NoStreams {
    fn subscribe(&self, _stream: Stream, _selection: Selection<'_>) {}

    fn unsubscribe(&self, _stream: Stream, _selection: Selection<'_>) {}
}
