//! Test doubles for the host side: a registry, mediator and stream
//! subscriptions.

#![forbid(unsafe_code)]

extern crate alloc;

mod lock;
mod mediator;
mod registry;

pub use mediator::{NoStreams, Recorder};
pub use registry::{MemoryRegistry, seed_from_ini};
