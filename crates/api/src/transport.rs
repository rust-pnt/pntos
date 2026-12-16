//! Transport plugins.

use alloc::sync::Arc;

use crate::error::Result;
use crate::message::PntosMessage;
use crate::plugin::Plugin;

/// Moves messages between pntOS and the outside world, translating between
/// ASPN and whatever the network uses.
pub trait TransportPlugin: Plugin {
    /// Start receiving, passing each message to
    /// [`crate::Mediator::process_message`] as it arrives. Doesn't block.
    fn start_listening(&self) -> Result<()>;

    /// Stop receiving. Calling it twice is fine.
    fn stop_listening(&self);

    /// Send a message to the network. `channel` is a topic or channel name;
    /// `None` lets the transport pick.
    fn broadcast(&self, message: Arc<PntosMessage>, channel: Option<&str>) -> Result<()>;
}
