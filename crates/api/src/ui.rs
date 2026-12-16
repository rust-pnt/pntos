//! UI plugins, "designed for developer/research style UIs and not production
//! environments".
//!
//! A UI only has its [`crate::Mediator`]: the registry, solutions, filters,
//! sending messages and logging. It can't subscribe to messages (only
//! orchestration plugins get
//! [`MessageStreams`](crate::orchestration::MessageStreams)) or read the log.
//!
//! Only one plugin can have the main thread. If two ask for it, the
//! controller must reject the second.

use crate::Plugin;

/// A user interface.
pub trait UiPlugin: Plugin {
    /// Whether this plugin needs the process's main thread.
    fn requires_main_thread(&self) -> bool;

    /// Run on the main thread. Only called if [`Self::requires_main_thread`]
    /// returned `true`. Can block for the life of the system, and the system
    /// keeps running if it returns.
    fn run_main_thread(&self);
}
