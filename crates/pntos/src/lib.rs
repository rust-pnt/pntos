//! Write a [pntOS](https://www.pntos.com/) plugin in Rust.
//!
//! ```toml
//! [lib]
//! crate-type = ["cdylib"]
//!
//! [dependencies]
//! pntos = "1"
//! ```
//!
//! Implement [`Plugin`], the trait for your plugin type and [`AnyPlugin`],
//! then export it with [`pntos_plugins!`]:
//!
//! ```no_run
//! use std::sync::Arc;
//!
//! use pntos::{
//!     AnyPlugin, Plugin, PluginContext, PluginId, PluginKind, PluginType, PntosMessage, Result,
//!     TransportPlugin, pntos_plugins,
//! };
//!
//! struct MyTransport {
//!     id: PluginId,
//! }
//!
//! impl MyTransport {
//!     fn new() -> Self {
//!         Self { id: PluginId::new(PluginType::Transport, "my-transport") }
//!     }
//! }
//!
//! impl Plugin for MyTransport {
//!     fn id(&self) -> &PluginId { &self.id }
//!     fn init(&self, _context: PluginContext) -> Result<()> { Ok(()) }
//!     fn shutdown(&self) {}
//! }
//!
//! impl TransportPlugin for MyTransport {
//!     fn start_listening(&self) -> Result<()> { Ok(()) }
//!     fn stop_listening(&self) {}
//!     fn broadcast(&self, _message: Arc<PntosMessage>, _channel: Option<&str>) -> Result<()> {
//!         Ok(())
//!     }
//! }
//!
//! impl AnyPlugin for MyTransport {
//!     fn into_kind(self: Arc<Self>) -> PluginKind { PluginKind::Transport(self) }
//! }
//!
//! pntos_plugins![MyTransport::new()];
//! ```
//!
//! This re-exports [`pntos_api`], plus the export macro from `pntos-abi` with
//! the `std` feature. Without `std` it's `no_std` and needs `alloc`.

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use pntos_api::*;

#[cfg(feature = "std")]
pub use pntos_abi::{BridgeError, ExportedPlugin, pntos_plugins};
