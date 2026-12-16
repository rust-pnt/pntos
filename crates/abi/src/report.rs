//! Logging for wrapped C objects whose functions can't return errors.

use alloc::sync::Arc;
use core::fmt;

use pntos_api::{LogLevel, Mediator};

/// The owning plugin's mediator, if any.
#[derive(Clone, Default)]
pub(crate) struct Reporter(Option<Arc<dyn Mediator>>);

impl Reporter {
    pub(crate) fn to(mediator: Option<Arc<dyn Mediator>>) -> Self {
        Self(mediator)
    }

    /// Log that `who` couldn't be given a message, and why.
    pub(crate) fn dropped(&self, who: &str, why: &dyn fmt::Display) {
        if let Some(mediator) = &self.0 {
            mediator.log(
                LogLevel::Error,
                &alloc::format!("{who} did not get a message: {why}"),
            );
        }
    }
}
