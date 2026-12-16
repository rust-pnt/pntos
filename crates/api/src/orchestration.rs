//! Orchestration plugins, which turn measurements into solutions.
//!
//! At initialisation a plugin uses [`MessageStreams`] to pick, per message
//! type (and optionally per source), whether to get messages sorted by time
//! of validity or as they arrive. Without a subscription, the order is up to
//! the controller.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use aspn::TypeTimestamp;

use crate::{Plugin, PluginSet, PntosMessage, PntosMessageType, Result};

/// The two message streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    /// Sorted by time of validity, once every stream has passed it.
    Sequenced,
    /// As they arrive.
    Immediate,
}

/// Which messages a subscription covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection<'a> {
    /// Everything.
    All,
    /// One message type, from any source.
    Type(PntosMessageType),
    /// One message type from one source.
    TypeFrom(PntosMessageType, &'a str),
}

impl<'a> Selection<'a> {
    /// One message type, from `source` or from anywhere.
    pub fn of(message_type: PntosMessageType, source: Option<&'a str>) -> Self {
        match source {
            Some(source) => Self::TypeFrom(message_type, source),
            None => Self::Type(message_type),
        }
    }
}

/// How a message was delivered: the C API's `sequenced` flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Delivery {
    /// In timestamp order, on the sequenced stream.
    Sequenced,
    /// Not in timestamp order. Either on the immediate stream, or on the
    /// sequenced stream too late to sort.
    Unsequenced,
}

impl Delivery {
    /// The C API's `sequenced` flag.
    pub fn is_sequenced(self) -> bool {
        self == Self::Sequenced
    }

    /// From the C API's `sequenced` flag.
    pub fn from_sequenced(sequenced: bool) -> Self {
        if sequenced {
            Self::Sequenced
        } else {
            Self::Unsequenced
        }
    }
}

/// How an orchestration plugin selects its messages. Separate from
/// [`crate::Mediator`] so other plugins can't change what it receives.
///
/// The streams are independent: subscribe to a type on both and you get each
/// message twice.
pub trait MessageStreams: core::any::Any + Send + Sync {
    /// Subscribe to `selection` on `stream`.
    fn subscribe(&self, stream: Stream, selection: Selection<'_>);

    /// Unsubscribe from `selection` on `stream`. Can carve one type out of a
    /// [`Selection::All`] subscription.
    fn unsubscribe(&self, stream: Stream, selection: Selection<'_>);
}

/// Takes measurements and produces solutions.
pub trait OrchestrationPlugin: Plugin {
    /// Get the plugins and set up subscriptions. Called after
    /// [`Plugin::init`], before anything else. `plugins` may be empty.
    ///
    /// `streams` is an `Arc` because C plugins need to keep it.
    fn init_orchestration(
        &self,
        plugins: PluginSet,
        streams: Arc<dyn MessageStreams>,
    ) -> Result<()>;

    /// Handle a message.
    fn process_message(&self, message: Arc<PntosMessage>, delivery: Delivery);

    /// The filters this plugin offers. Use [`filter_description`] to build
    /// names in the expected format.
    fn filter_descriptions(&self) -> Vec<String>;

    /// One entry per time in `times`, `None` where there's no solution.
    /// Returns [`Error::NotFound`](crate::Error::NotFound) for an unknown
    /// filter.
    fn request_solutions(
        &self,
        times: &[TypeTimestamp],
        filter: Option<&str>,
    ) -> Result<Vec<Option<Arc<PntosMessage>>>>;
}

/// Build a filter name in the ICD's format: `UPPER_SNAKE_CASE`, with `BEST`
/// for the primary solution or `DEAD_RECKONING` for relative movement, ending
/// in the ASPN message type and `_ESTIMATE`.
///
/// ```
/// # use pntos_api::orchestration::filter_description;
/// # use aspn::MessageType;
/// assert_eq!(
///     filter_description("MY", true, MessageType::MeasurementPositionVelocityAttitude),
///     "MY_BEST_ASPN_MEASUREMENT_POSITION_VELOCITY_ATTITUDE_ESTIMATE"
/// );
/// ```
pub fn filter_description(prefix: &str, best: bool, produces: aspn::MessageType) -> String {
    let mut out = String::from(prefix);
    if best {
        out.push_str("_BEST");
    }
    out.push_str("_ASPN_");
    // The ICD's snake-case name, upper-cased.
    for c in produces.icd_name().chars() {
        out.push(c.to_ascii_uppercase());
    }
    out.push_str("_ESTIMATE");
    out
}
