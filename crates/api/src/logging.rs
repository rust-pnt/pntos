//! Logging plugins and log levels.

use core::fmt;

use crate::plugin::{Plugin, PluginId};

/// Log level (`PntosLoggingLevel`).
///
/// Unlike the other ABI enums there's no variant for unknown values, since
/// loggers filter on `Ord`. A level from a newer pntOS becomes
/// [`Error`](Self::Error), so it's never filtered out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum LogLevel {
    /// Something is wrong and needs an operator.
    Error,
    /// Possibly wrong, but harmless or a symptom of a bug.
    Warn,
    /// Normal operation.
    Info,
    /// Only useful when debugging a plugin.
    Debug,
}

impl LogLevel {
    /// Parse a level name, case-insensitively.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "error" => Some(Self::Error),
            "warn" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            _ => None,
        }
    }

    /// `Error` is 0 and `Debug` is 3. A logger keeps events at or below its
    /// level.
    pub fn severity(self) -> u8 {
        match self {
            Self::Error => 0,
            Self::Warn => 1,
            Self::Info => 2,
            Self::Debug => 3,
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        })
    }
}

/// Writes log events somewhere: a console, a file, the network.
pub trait LoggingPlugin: Plugin {
    /// Log one event from `source`.
    fn log(&self, source: &PluginId, level: LogLevel, message: &str);
}
