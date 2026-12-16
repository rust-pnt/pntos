//! The [pntOS](https://www.pntos.com/) plugin API as Rust traits.
//!
//! A plugin implements [`Plugin`] plus the trait for its type. `pntos-abi`
//! exports these over the C ABI, and wraps plugins loaded from shared
//! libraries in the same traits.
//!
//! ```no_run
//! use alloc::sync::Arc;
//! # extern crate alloc;
//! use pntos_api::*;
//!
//! struct MyTransport { id: PluginId }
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
//!     fn broadcast(&self, _m: Arc<PntosMessage>, _c: Option<&str>) -> Result<()> { Ok(()) }
//! }
//! ```
//!
//! Plugin methods take `&self`, and plugins are `Send + Sync`. See [`Plugin`]
//! for the threading rules.
//!
//! The pntOS spec marks the estimation API as unstable: the
//! [`state_modeling`], [`fusion`], [`fusion_strategy`], [`inertial`],
//! [`initialization`] and [`orchestration`] modules. Only
//! [`FusionType::Standard`](state_modeling::FusionType::Standard) is
//! implemented.
//!
//! Without the `std` feature the crate is `no_std` and needs `alloc`.

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

#[cfg(any(test, feature = "std"))]
extern crate std;

pub mod controller;
pub mod error;
pub mod fusion;
pub mod fusion_strategy;
pub mod inertial;
pub mod initialization;
pub mod logging;
pub mod mediator;
pub mod message;
pub mod orchestration;
pub mod platform_integration;
pub mod plugin;
pub mod preprocessor;
pub mod registry;
pub mod state_modeling;
pub mod transport;
pub mod ui;

// Re-export what every plugin type needs. Type-specific items stay in their
// modules.
#[doc(hidden)]
pub use alloc::sync::Arc as __Arc;
pub use controller::ControllerPlugin;
pub use error::{Error, Result};

pub use fusion::FusionPlugin;
pub use fusion_strategy::FusionStrategyPlugin;
pub use inertial::InertialPlugin;
pub use initialization::InitializationPlugin;
pub use logging::{LogLevel, LoggingPlugin};
pub use mediator::Mediator;
pub use message::{MarkerMessage, Payload, PntosMessage, PntosMessageType, SerializedMessage};
pub use orchestration::{Delivery, MessageStreams, OrchestrationPlugin, Selection, Stream};
pub use platform_integration::PlatformIntegrationPlugin;
pub use plugin::{
    AnyPlugin, BoxedPlugin, CommonPluginType, Plugin, PluginContext, PluginEntry, PluginId,
    PluginKind, PluginSet, PluginType,
};
pub use preprocessor::{Preprocessor, PreprocessorPlugin};
pub use registry::{
    GroupObserver, KeyValueStore, RawFormat, Registry, RegistryPlugin, Value, ValueObserver,
};
pub use state_modeling::StateModelingPlugin;
pub use transport::TransportPlugin;
pub use ui::UiPlugin;

/// `PNTOS_PLUGIN_API_VERSION`. The loader rejects plugins built against a
/// different version.
pub const PLUGIN_API_VERSION: u32 = 2;

/// `PNTOS_LOADER_API_VERSION`. Covers only the symbols and types the loader
/// uses to find plugins, and changes independently of [`PLUGIN_API_VERSION`].
pub const LOADER_API_VERSION: u32 = 2;
