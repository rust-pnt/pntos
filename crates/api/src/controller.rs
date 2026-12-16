//! The controller: pntOS's `main`.

use alloc::string::String;

use crate::error::Result;
use crate::plugin::{Plugin, PluginSet};

/// Runs the system once the loader has found the plugins.
///
/// The controller picks which plugins to use, how each one runs, and how
/// messages are routed through the [`crate::Mediator`] it provides. It's
/// generic across systems. Logic for a specific system belongs in a platform
/// integration plugin.
pub trait ControllerPlugin: Plugin {
    /// Take control of the system.
    ///
    /// The controller must call [`Plugin::init`], with a mediator, on each
    /// plugin before using it, and mustn't load more plugins.
    ///
    /// `initial_config` is the system configuration: inline text, a path, a
    /// URI or nothing, depending on the controller.
    fn take_control(&self, plugins: PluginSet, initial_config: Option<String>) -> Result<()>;
}
