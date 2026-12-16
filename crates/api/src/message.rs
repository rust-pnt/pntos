//! Messages passed between plugins: ASPN messages plus two pntOS extensions,
//! each tagged with its source.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::fmt;

use aspn::{Message, MessageType, TypeTimestamp};

/// A message and where it came from.
///
/// A message is immutable. To change one, build a new one from
/// [`PntosMessage::into_parts`].
#[derive(Clone)]
pub struct PntosMessage {
    payload: Payload,
    source: String,
    origin: Option<Arc<dyn Any + Send + Sync>>,
}

impl PntosMessage {
    /// Create a message.
    pub fn new(payload: impl Into<Payload>, source: impl Into<String>) -> Self {
        Self {
            payload: payload.into(),
            source: source.into(),
            origin: None,
        }
    }

    /// The message itself.
    pub fn payload(&self) -> &Payload {
        &self.payload
    }

    /// Where the message came from. Transports use the channel or topic.
    /// Other plugins use whatever makes sense for them.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The payload and the source.
    pub fn into_parts(self) -> (Payload, String) {
        (self.payload, self.source)
    }

    /// The message type.
    pub fn message_type(&self) -> PntosMessageType {
        self.payload.message_type()
    }

    /// When the content is valid, which is unrelated to when it arrived.
    pub fn time_of_validity(&self) -> TypeTimestamp {
        self.payload.time_of_validity()
    }

    /// For pntos-abi only, and not part of the API. The same message, with
    /// the C object it was copied from, which pntos-abi passes on unchanged.
    #[doc(hidden)]
    #[must_use]
    pub fn with_origin(mut self, origin: Arc<dyn Any + Send + Sync>) -> Self {
        self.origin = Some(origin);
        self
    }

    /// For pntos-abi only, and not part of the API. The C object set by
    /// [`with_origin`](Self::with_origin).
    #[doc(hidden)]
    pub fn origin(&self) -> Option<&(dyn Any + Send + Sync)> {
        self.origin.as_deref()
    }
}

impl fmt::Debug for PntosMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PntosMessage")
            .field("payload", &self.payload)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// Two messages are equal when their payloads and sources are.
impl PartialEq for PntosMessage {
    fn eq(&self, other: &Self) -> bool {
        self.payload == other.payload && self.source == other.source
    }
}

/// An ASPN message, or one of the pntOS extensions.
///
/// The ASPN variant is large, but messages are passed as `Arc<PntosMessage>`
/// so boxing it wouldn't save anything.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    /// An ASPN message.
    Aspn(Message),
    /// Just a timestamp, to move a filter forward when there's no
    /// measurement.
    Marker(MarkerMessage),
    /// Opaque bytes for plugins that agree on the format.
    Serialized(SerializedMessage),
}

impl Payload {
    /// The message type.
    pub fn message_type(&self) -> PntosMessageType {
        match self {
            Self::Aspn(m) => PntosMessageType::Aspn(m.message_type()),
            Self::Marker(_) => PntosMessageType::Marker,
            Self::Serialized(_) => PntosMessageType::Serialized,
        }
    }

    /// When the content is valid.
    pub fn time_of_validity(&self) -> TypeTimestamp {
        match self {
            Self::Aspn(m) => m.time_of_validity(),
            Self::Marker(m) => TypeTimestamp {
                elapsed_nsec: m.elapsed_nsec,
            },
            Self::Serialized(m) => TypeTimestamp {
                elapsed_nsec: m.elapsed_nsec,
            },
        }
    }

    /// The ASPN message, if it is one.
    pub fn as_aspn(&self) -> Option<&Message> {
        match self {
            Self::Aspn(m) => Some(m),
            _ => None,
        }
    }

    /// Mutable [`Payload::as_aspn`], so a publisher can set the sequence
    /// number in the ASPN header.
    pub fn as_aspn_mut(&mut self) -> Option<&mut Message> {
        match self {
            Self::Aspn(m) => Some(m),
            _ => None,
        }
    }
}

impl From<Message> for Payload {
    fn from(m: Message) -> Self {
        Self::Aspn(m)
    }
}

impl From<MarkerMessage> for Payload {
    fn from(m: MarkerMessage) -> Self {
        Self::Marker(m)
    }
}

impl From<SerializedMessage> for Payload {
    fn from(m: SerializedMessage) -> Self {
        Self::Serialized(m)
    }
}

/// A timestamp-only heartbeat that moves a filter forward when there's no
/// measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MarkerMessage {
    /// Nanoseconds since the ASPN epoch (negative before it).
    pub elapsed_nsec: i64,
}

/// Opaque data for plugins that agree on its format, keyed by `identifier`.
///
/// Matches `extended_messages.h`, with a `uint32_t` length and a timestamp.
/// The API document shows a `uint8_t data_len` and no timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SerializedMessage {
    /// Nanoseconds since the ASPN epoch.
    pub elapsed_nsec: i64,
    /// The format of `data`.
    pub identifier: String,
    /// The payload.
    pub data: Vec<u8>,
}

impl SerializedMessage {
    /// The largest payload the C ABI's `uint32_t data_len` allows.
    pub const MAX_LEN: usize = u32::MAX as usize;
}

/// A message type as numbered in the C ABI: ASPN messages, then pntOS's own,
/// then a user range.
///
/// The ICD doesn't number messages. The C bindings add `Aspn23MessageType`,
/// with 0 as `ASPN_UNDEFINED` and the messages from 1 in
/// [`MessageType::ALL`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PntosMessageType {
    /// `ASPN_UNDEFINED`: zeroed memory, no message written.
    Undefined,
    /// An ASPN message.
    Aspn(MessageType),
    /// [`MarkerMessage`], the first pntOS extension.
    Marker,
    /// [`SerializedMessage`].
    Serialized,
    /// A user-defined message. The plugins using it must agree on what it
    /// contains.
    UserExtended(u16),
    /// Anything else. Values between [`Self::LAST_PNTOS`] and
    /// [`Self::USER_EXTENDED_BEGIN`] are reserved for future pntOS revisions.
    Unrecognized(u16),
}

impl PntosMessageType {
    /// Where pntOS's own message types start.
    pub const EXTENDED_BEGIN: u16 = 0x2000;
    /// The last message type pntOS defines.
    pub const LAST_PNTOS: u16 = 0x2001;
    /// Start of the user range.
    pub const USER_EXTENDED_BEGIN: u16 = 0xC000;
    /// End of the user range, inclusive.
    pub const USER_EXTENDED_END: u16 = 0xFFFF;

    /// From a C `message_type` value.
    pub fn from_ordinal(ordinal: u16) -> Self {
        match ordinal {
            0 => Self::Undefined,
            Self::EXTENDED_BEGIN => Self::Marker,
            Self::LAST_PNTOS => Self::Serialized,
            Self::USER_EXTENDED_BEGIN..=Self::USER_EXTENDED_END => Self::UserExtended(ordinal),
            other => match MessageType::ALL.get(usize::from(other) - 1) {
                Some(message) => Self::Aspn(*message),
                None => Self::Unrecognized(other),
            },
        }
    }

    /// The C `message_type` value.
    pub fn ordinal(self) -> u16 {
        match self {
            Self::Undefined => 0,
            // `MessageType::ALL` is in variant order, so the discriminant is
            // the index.
            Self::Aspn(t) => t as u16 + 1,
            Self::Marker => Self::EXTENDED_BEGIN,
            Self::Serialized => Self::LAST_PNTOS,
            Self::UserExtended(v) | Self::Unrecognized(v) => v,
        }
    }
}

impl fmt::Display for PntosMessageType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undefined => f.write_str("aspn_undefined"),
            Self::Aspn(t) => t.fmt(f),
            Self::Marker => f.write_str("aspn_extended_marker_message"),
            Self::Serialized => f.write_str("aspn_extended_serialized_message"),
            Self::UserExtended(v) => write!(f, "<user extension {v:#06x}>"),
            Self::Unrecognized(v) => write!(f, "<unknown message type {v:#06x}>"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn aspn_ordinals_pass_through_unchanged() {
        let ty = PntosMessageType::from_ordinal(35);
        assert_eq!(ty, PntosMessageType::Aspn(MessageType::MeasurementPosition));
        assert_eq!(ty.ordinal(), 35);
        assert_eq!(ty.to_string(), "measurement_position");
    }

    #[test]
    fn pntos_extensions_sit_at_the_start_of_the_reserved_range() {
        assert_eq!(PntosMessageType::Marker.ordinal(), 0x2000);
        assert_eq!(PntosMessageType::Serialized.ordinal(), 0x2001);
        assert_eq!(
            PntosMessageType::from_ordinal(0x2000),
            PntosMessageType::Marker
        );
    }

    #[test]
    fn the_user_range_is_distinct_from_merely_unknown() {
        assert_eq!(
            PntosMessageType::from_ordinal(0xC000),
            PntosMessageType::UserExtended(0xC000)
        );
        // Reserved for future pntOS revisions.
        assert_eq!(
            PntosMessageType::from_ordinal(0x3000),
            PntosMessageType::Unrecognized(0x3000)
        );
    }

    /// `message_types.tsv` is a copy of `Aspn23MessageType` from `aspn-c`'s
    /// `types.h`.
    #[test]
    fn the_aspn_ordinals_are_the_ones_of_the_c_enum() {
        let mut rows = 0;
        for line in include_str!("../tests/message_types.tsv").lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (ordinal, name) = line.split_once('\t').expect("a tab between the columns");
            let ordinal: u16 = ordinal.parse().expect("a number");
            let expected = match ordinal {
                0 => PntosMessageType::Undefined,
                _ => PntosMessageType::Aspn(
                    MessageType::from_icd_name(name).expect("an ICD message name"),
                ),
            };
            assert_eq!(PntosMessageType::from_ordinal(ordinal), expected, "{name}");
            assert_eq!(expected.ordinal(), ordinal, "{name}");
            rows += 1;
        }
        assert_eq!(rows, MessageType::ALL.len() + 1);
    }

    #[test]
    fn every_ordinal_round_trips() {
        for ordinal in [0u16, 1, 35, 49, 0x2000, 0x2001, 0x3000, 0xC000, 0xFFFF] {
            assert_eq!(PntosMessageType::from_ordinal(ordinal).ordinal(), ordinal);
        }
    }

    #[test]
    fn a_marker_reports_its_own_time() {
        let m = PntosMessage::new(MarkerMessage { elapsed_nsec: 99 }, "clock");
        assert_eq!(m.time_of_validity().elapsed_nsec, 99);
        assert_eq!(m.message_type(), PntosMessageType::Marker);
    }
}
