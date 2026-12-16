//! The [pntOS](https://www.pntos.com/) C ABI for Rust.
//!
//! - [`pntos_plugins!`] exports Rust plugins from a shared library.
//! - [`Loader`] loads plugins from shared libraries, in any language, and
//!   wraps them in the [`pntos_api`] traits.
//! - The `export_*` and `import_*` functions convert individual objects the
//!   macro doesn't cover.
//!
//! # Ownership across the boundary
//!
//! | C | Rust |
//! |---|---|
//! | managed `Pntos*` argument or return | `Arc<T>` by value, taking one reference |
//! | `char*` | `&str`, valid for the call |
//! | `T*` plus count | [`layout::Ptr`] and [`layout::Counted`] sharing a brand, read with [`layout::slice`] |
//! | `void* receiver` plus callback | [`layout::Context`] and a callback sharing a brand |
//! | pointer field in a struct | a [`layout`] type, written with [`layout::Build`] |
//!
//! [`ForeignRef`] owns one reference to a managed C object and releases it
//! on drop.
//!
//! # Safety
//!
//! The [`layout`] pointer types make C pointers safe to use, so safe code here
//! can't read past the end of a C array:
//!
//! - [`layout::Build::finish`] checks every array in a struct against its
//!   count.
//! - An array argument and its count share a brand (a lifetime unique to the
//!   call), and [`layout::slice`] only reads them together.
//!
//! The remaining `unsafe` code is in a few modules, checked in CI by:
//!
//! - Miri, with strict provenance, under stacked and tree borrows.
//! - AddressSanitizer, on the tests that load C plugins from Rust and Rust
//!   plugins from C (`mise run asan`).
//! - Kani, which proves the [`layout`] length checks and the exported
//!   reference count for all inputs up to a bound (`mise run kani`).
//!
//! [`field_of!`] is the type of a C struct field, for extents and
//! [`layout::Build`]. `pntos-gen` writes one for every field in [`sys`].
//!
//! # Generated code
//!
//! `pntos-gen` generates:
//!
//! - [`sys`]: bindgen bindings to the pntOS-C and ASPN C headers, with
//!   [`layout`] types for pointer fields. bindgen's layout assertions fail the
//!   build if a Rust struct doesn't match its C struct.
//! - Conversions between the `aspn` types and their C structs, from the ASPN
//!   ICD, which specifies which fields are optional and how arrays are counted.

#![deny(unsafe_code)]
#![warn(missing_docs)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

extern crate alloc;

mod aspn_cabi;
/// Generated conversions between the `aspn` types and [`sys`]. See
/// [`aspn_cabi`].
///
/// Declared first because `dispatch_message!` has to be in scope before the
/// modules that use it.
#[macro_use]
mod aspn_conv {
    include!("generated/aspn_conv.rs");
}
mod bound;
#[allow(unsafe_code)]
mod boundary;
mod containers;
mod error;
mod export;
mod export_engine;
mod export_inertial;
mod export_initialization;
mod export_plugins;
mod export_registry;
mod export_statemodel;
mod export_strategy;
mod import;
mod import_engine;
mod import_inertial;
mod import_initialization;
mod import_statemodel;
mod import_strategy;
mod inertial_types;
#[allow(unsafe_code)]
pub mod layout;
mod lending;
mod loader;
mod matrix;
#[allow(unsafe_code)]
mod memory;
mod message;
mod model;
#[allow(unsafe_code)]
mod observers;
#[allow(unsafe_code)]
mod probe;
mod report;
#[allow(unsafe_code)]
mod streams;
/// Raw bindings to the headers in `pntOS-C/` and `aspn-generated/`, generated
/// by `pntos-gen`. The lints are turned off here because an `include!` can't
/// have inner attributes.
#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    missing_docs
)]
#[allow(dead_code)]
#[allow(clippy::all, unsafe_code)]
pub mod sys {
    include!("generated/sys.rs");
}
#[allow(dead_code, non_snake_case, clippy::all, unsafe_code)]
mod vtables;

pub use aspn_cabi::{AbiError, Arena, CAbi};
// The generated conversions expect these at the crate root.
#[doc(hidden)]
pub use aspn_cabi::{
    extent, read_matrix, read_opt_matrix, read_opt_slice, read_slice, read_str, read_structs,
};
pub use error::BridgeError;
// The export macro expects this at the crate root.
pub use boundary::CStrRef;
#[doc(hidden)]
pub use export::{__load_plugins, plugin_array};
pub use export::{
    ExportedMediator, ExportedPlugin, export_mediator, export_other, export_transport,
    stream_config,
};
pub use export_engine::{export_fusion_engine, export_fusion_plugin};
pub use export_inertial::{export_inertial, export_inertial_plugin, export_mechanization};
pub use export_initialization::{
    export_ewc_initialization, export_inertial_initialization, export_initialization_plugin,
};
pub use export_plugins::{
    export_any, export_controller, export_logging, export_orchestration,
    export_platform_integration, export_plugin_array, export_preprocessor,
    export_preprocessor_plugin, export_registry_plugin, export_ui,
};
pub use export_registry::export_registry;
pub use export_statemodel::{
    export_processor, export_state_block, export_state_model_provider, export_virtual_block,
};
pub use export_strategy::{export_fusion_strategy, export_fusion_strategy_plugin};
pub use import::{
    ForeignMediator, ForeignRegistry, from_log_level, import_mediator, import_registry, log_level,
};
pub use import_engine::{ForeignEngine, import_engine};
pub use import_inertial::{ForeignInertial, ForeignMechanization};
pub use import_initialization::{ForeignEwcInitialization, ForeignInertialInitialization};
pub use import_statemodel::{
    ForeignProcessor, ForeignStateBlock, ForeignStateModelProvider, ForeignVirtualBlock,
    import_state_block,
};
pub use import_strategy::ForeignStrategy;
pub use inertial_types::{
    export_alignment, export_errors, export_forces_and_rates, import_alignment, import_errors,
};
pub use lending::{ForeignSource, lend};
pub use loader::{DEFAULT_SYMBOL, LoadError, Loader, wrap};
pub use matrix::{
    export_estimate, export_matrix, export_vector, import_estimate, import_matrix, import_vector,
};
pub use memory::{Extends, ForeignRef, ForeignTable, Managed};
pub use message::{export_message, import_message};
pub use model::{export_dynamics, export_measurement, import_dynamics, import_measurement};
pub use observers::{GroupCallback, ValueCallback};
pub use vtables::Receiver;

/// The plugin API version. The loader rejects libraries built against a
/// different one, since the struct layouts may differ.
pub const PLUGIN_API_VERSION: u32 = sys::PNTOS_PLUGIN_API_VERSION;

/// The loader API version.
pub const LOADER_API_VERSION: u32 = sys::PNTOS_LOADER_API_VERSION;
