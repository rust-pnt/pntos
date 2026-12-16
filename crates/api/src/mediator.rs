//! How a plugin talks to the system.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use aspn::TypeTimestamp;

use crate::error::Result;
use crate::logging::LogLevel;
use crate::message::PntosMessage;
use crate::registry::Registry;

/// A plugin's handle to pntOS, implemented by the controller.
///
/// Behind a call there might be a direct function call, a channel to another
/// thread, or IPC to another process. A plugin can call these methods from any
/// thread it owns, but mustn't rely on the order of two different calls: the
/// system may reorder or serialise them.
pub trait Mediator: core::any::Any + Send + Sync {
    /// Filters available to [`Mediator::request_solutions`].
    ///
    /// Names are `UPPER_SNAKE_CASE`, contain `BEST` for the primary solution
    /// or `DEAD_RECKONING` for relative movement, and end with the solution's
    /// message type followed by `_ESTIMATE`. Callers can match on a substring.
    fn filter_descriptions(&self) -> Vec<String>;

    /// One entry per time in `times`, `None` where no solution was available.
    ///
    /// A `filter` of `None` uses the best filter. Returns
    /// [`Error::NotFound`](crate::Error::NotFound) for an unknown filter, and
    /// [`Error::Unavailable`](crate::Error::Unavailable) if the system can't
    /// answer right now.
    fn request_solutions(
        &self,
        times: &[TypeTimestamp],
        filter: Option<&str>,
    ) -> Result<Vec<Option<Arc<PntosMessage>>>>;

    /// Send a message into the system. Use [`Mediator::broadcast`] to send one
    /// out to the network.
    fn process_message(&self, message: Arc<PntosMessage>);

    /// Send a message out to the network.
    ///
    /// `transport` picks one [`crate::TransportPlugin`], or `None` for all of
    /// them. `destination` is the transport's channel or topic.
    fn broadcast(
        &self,
        message: Arc<PntosMessage>,
        transport: Option<&str>,
        destination: Option<&str>,
    );

    /// Log a message.
    fn log(&self, level: LogLevel, message: &str);

    /// The system registry.
    fn registry(&self) -> &dyn Registry;
}
