//! A host for the ABI fixture, for `mise run otel-e2e` to trace.
//!
//! It loads the fixture through pntos-abi's loader, gives each plugin a
//! mediator, has the transport send its fix and the logger log, three times
//! each.

use std::error::Error;
use std::sync::Arc;

use pntos_api::{LogLevel, Mediator, PluginContext, PluginKind};
use pntos_test_support::Recorder;

fn main() -> Result<(), Box<dyn Error>> {
    let library = std::env::args()
        .nth(1)
        .ok_or("usage: drive <libpntos_abi_fixture.so>")?;
    let plugins = pntos_abi::Loader::new().load(&library)?;
    let mediator: Arc<dyn Mediator> = Arc::new(Recorder::new());
    for plugin in &plugins {
        plugin.init(PluginContext {
            mediator: Some(Arc::clone(&mediator)),
            resources: None,
        })?;
    }
    for _ in 0..3 {
        for plugin in &plugins {
            match plugin.kind() {
                PluginKind::Transport(transport) => transport.start_listening()?,
                PluginKind::Logging(logger) => logger.log(plugin.id(), LogLevel::Info, "driven"),
                _ => {}
            }
        }
    }
    for plugin in &plugins {
        plugin.shutdown();
    }
    Ok(())
}
