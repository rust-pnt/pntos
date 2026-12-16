//! Platform integration plugins: the vehicle-specific part of a system.
//!
//! Per the header, a PIP handles "platform specific outputs; responding to
//! moding commands from platform. Routing situational awareness information
//! to other pntOS plugins (via registry convention)". Threading, plugin
//! initialisation and message routing stay with the controller.
//!
//! The controller calls the PIP once all plugins are initialised, passing
//! whichever subset it picks. The PIP mustn't initialise them again.
//!
//! A PIP only has its mediator: solutions, filters, the registry, sending
//! messages and logging. It can't subscribe to messages, so it polls for
//! solutions or reads the registry.
//!
//! The C header marks this `UNSTABLE`.

use alloc::string::String;

use crate::{Plugin, PluginSet, Result};

/// The vehicle-specific part of a system.
pub trait PlatformIntegrationPlugin: Plugin {
    /// Take secondary control once the controller has initialised the
    /// plugins.
    ///
    /// `plugins` is the subset the controller picked, already initialised.
    /// `initial_config` is the same string the controller got.
    ///
    /// Like [`crate::ControllerPlugin::take_control`] this can block for the
    /// life of the system, and the system keeps running if it returns.
    fn take_control(&self, plugins: PluginSet, initial_config: Option<String>) -> Result<()>;
}
