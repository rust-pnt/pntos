//! Preprocessors, which sit between transports and the system.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::error::Result;
use crate::message::PntosMessage;
use crate::plugin::Plugin;

/// Fixes up messages from a transport: repairing ones that don't match the
/// ASPN data model, or converting measurements into a form an available
/// processor can use.
pub trait Preprocessor: core::any::Any + Send + Sync {
    /// Process one message. Return nothing to drop it. A preprocessor can also
    /// buffer, returning nothing for a while and then several messages at
    /// once.
    fn process(&self, message: Arc<PntosMessage>) -> Vec<Arc<PntosMessage>>;
}

/// Creates [`Preprocessor`]s.
pub trait PreprocessorPlugin: Plugin {
    /// The kinds of preprocessor this plugin can create. Pass an index into
    /// this list to [`PreprocessorPlugin::new_preprocessor`].
    fn kinds(&self) -> Vec<&str>;

    /// Create a preprocessor. `config_group` is the registry group holding
    /// its configuration, if it has any.
    fn new_preprocessor(
        &self,
        index: usize,
        config_group: Option<&str>,
    ) -> Result<Box<dyn Preprocessor>>;
}
