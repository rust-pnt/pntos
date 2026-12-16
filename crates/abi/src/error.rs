//! Errors from crossing the C ABI.

use core::fmt;

use crate::AbiError;
use crate::layout::LayoutError;

/// Something couldn't cross the C ABI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    /// An ASPN message couldn't be converted.
    Aspn(AbiError),

    /// A string contains a NUL, which a `char*` can't contain.
    InteriorNul(&'static str),

    /// A serialized payload is too long for the C ABI's `uint32_t` length.
    SerializedTooLong(usize),

    /// A `PntosMessage` with no message in it.
    NullMessage,

    /// A message type this build can't read, usually a user extension.
    UnsupportedMessageType(u16),

    /// The C struct doesn't have this function.
    Absent(&'static str),

    /// Two arrays that should match have different lengths.
    Length(&'static str),

    /// An array doesn't match its count.
    Layout(LayoutError),

    /// A plugin type with no vtable here. It can still be identified and
    /// initialised.
    UnsupportedPluginKind,
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Aspn(e) => write!(f, "{e}"),
            Self::Layout(e) => write!(f, "{e}"),
            Self::InteriorNul(field) => {
                write!(f, "`{field}` contains a NUL and cannot be a C string")
            }
            Self::SerializedTooLong(len) => write!(
                f,
                "serialized payload of {len} bytes exceeds the {max} the C ABI's \
                 `uint32_t data_len` can describe",
                max = u32::MAX
            ),
            Self::NullMessage => f.write_str("PntosMessage.wrapped_message is null"),
            Self::Absent(function) => write!(f, "the C struct has no `{function}`"),
            Self::Length(array) => write!(f, "`{array}` has the wrong length"),
            Self::UnsupportedPluginKind => {
                f.write_str("this plugin kind cannot yet be presented to C")
            }
            Self::UnsupportedMessageType(t) => {
                write!(f, "message type {t:#06x} cannot be read by this build")
            }
        }
    }
}

impl core::error::Error for BridgeError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Aspn(e) => Some(e),
            Self::Layout(e) => Some(e),
            _ => None,
        }
    }
}

impl From<AbiError> for BridgeError {
    fn from(e: AbiError) -> Self {
        Self::Aspn(e)
    }
}

impl From<LayoutError> for BridgeError {
    fn from(e: LayoutError) -> Self {
        Self::Layout(e)
    }
}

impl From<BridgeError> for pntos_api::Error {
    fn from(e: BridgeError) -> Self {
        match e {
            BridgeError::Absent(_) | BridgeError::UnsupportedPluginKind => {
                Self::Unsupported(e.to_string())
            }
            BridgeError::InteriorNul(_) => Self::Config(e.to_string()),
            _ => Self::Other(e.to_string()),
        }
    }
}
