//! Plugin errors.

use alloc::string::{String, ToString};
use core::fmt;

/// The result of a plugin operation.
pub type Result<T, E = Error> = core::result::Result<T, E>;

/// An error from a plugin operation.
///
/// The C ABI has no error channel, so at the boundary this becomes a `NULL`
/// or nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A plugin asked for its mediator but was started without one. Only
    /// controllers start without one, since they're the other end of it.
    NoMediator,

    /// Missing or invalid configuration, or a reference to something
    /// unknown.
    Config(String),

    /// A required bus, device or file isn't accessible.
    Unavailable(String),

    /// An index or identifier that doesn't match anything in this plugin.
    NotFound(String),

    /// The plugin doesn't support this operation.
    Unsupported(String),

    /// A matrix or vector with the wrong shape.
    ///
    /// Most estimation errors are this: a Jacobian whose columns don't match
    /// its declared states, a non-square covariance, an estimate whose width
    /// doesn't match its block. It's a bug in whatever built the matrix, not
    /// something an operator can fix.
    ///
    /// The message must include both shapes.
    Dimension(String),

    /// Anything else.
    Other(String),
}

impl Error {
    /// A shape mismatch. The message includes both shapes, so the reader
    /// doesn't have to look up the expected one.
    pub fn dimension(what: &str, expected: &str, actual: &str) -> Self {
        Self::Dimension(alloc::format!("{what} must be {expected}, got {actual}"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoMediator => f.write_str("plugin was initialised without a mediator"),
            Self::Config(m) => write!(f, "configuration error: {m}"),
            Self::Unavailable(m) => write!(f, "unavailable: {m}"),
            Self::NotFound(m) => write!(f, "not found: {m}"),
            Self::Unsupported(m) => write!(f, "unsupported: {m}"),
            Self::Dimension(m) => write!(f, "dimension mismatch: {m}"),
            Self::Other(m) => f.write_str(m),
        }
    }
}

impl core::error::Error for Error {}

/// Map a `pnt-primitives` error:
///
/// - a bad shape becomes [`Error::Dimension`]
/// - an out-of-domain value becomes [`Error::Config`], since it came from a
///   setting or a caller the plugin is responsible for
/// - a range over states the filter doesn't have becomes [`Error::NotFound`]
/// - a singular matrix becomes [`Error::Other`]: `common.h` has nothing for
///   numerical failures
/// - malformed parser input becomes [`Error::Config`], since a setting chose
///   the file
impl From<pnt_primitives::Error> for Error {
    fn from(e: pnt_primitives::Error) -> Self {
        match e {
            pnt_primitives::Error::Dimension(why) => Self::Dimension(why),
            pnt_primitives::Error::Domain(why) => Self::Config(why),
            pnt_primitives::Error::OutOfRange(why) => Self::NotFound(why),
            pnt_primitives::Error::Singular(why) => Self::Other(why),
            pnt_primitives::Error::Parse(why) => Self::Config(why),
            _ => Self::Other(e.to_string()),
        }
    }
}
