//! The key-value registry, for data that plugins share with each other
//! outside the message flow. pntOS doesn't interpret it.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::error::Result;
use crate::message::PntosMessage;
use crate::plugin::Plugin;

/// A value in the registry.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// A string.
    Str(String),
    /// A list of strings.
    StrArray(Vec<String>),
    /// A signed integer.
    Int(i64),
    /// A boolean.
    Bool(bool),
    /// A double-precision number.
    Double(f64),
    /// A list of double-precision numbers.
    DoubleArray(Vec<f64>),
    /// A pntOS message.
    Message(Arc<PntosMessage>),
    /// Bytes in whatever format the reader and writer agree on.
    Raw {
        /// The format of `data`.
        format: RawFormat,
        /// The bytes.
        data: Vec<u8>,
    },
}

/// The format of a [`Value::Raw`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RawFormat {
    /// INI (`PNTOS_KV_STORE_INI`).
    Ini,
    /// Up to the writer.
    Unspecified,
    /// A format from a newer pntOS revision, with its raw value. Treat it as
    /// [`Unspecified`](Self::Unspecified).
    Unrecognized(u32),
}

macro_rules! accessor {
    ($name:ident, $variant:ident, $ty:ty) => {
        #[doc = concat!("The value, if it is a [`Value::", stringify!($variant), "`].")]
        pub fn $name(&self) -> Option<&$ty> {
            match self {
                Self::$variant(v) => Some(v),
                _ => None,
            }
        }
    };
}

impl Value {
    accessor!(as_str, Str, String);
    accessor!(as_str_array, StrArray, Vec<String>);
    accessor!(as_int, Int, i64);
    accessor!(as_bool, Bool, bool);
    accessor!(as_double, Double, f64);
    accessor!(as_double_array, DoubleArray, Vec<f64>);

    /// The value's type, as a short name.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Str(_) => "string",
            Self::StrArray(_) => "string array",
            Self::Int(_) => "int",
            Self::Bool(_) => "bool",
            Self::Double(_) => "double",
            Self::DoubleArray(_) => "double array",
            Self::Message(_) => "message",
            Self::Raw { .. } => "raw",
        }
    }

    /// Parse a value from one INI line.
    ///
    /// The C ABI uses INI for bulk `set_raw` and `get_raw`, but doesn't specify
    /// how typed values are written. This crate uses:
    ///
    /// | INI            | [`Value`]              |
    /// |----------------|------------------------|
    /// | `"x"` or `'x'` | `Str`, quotes stripped |
    /// | `[1, 2]`       | `DoubleArray`          |
    /// | `[a, b]`       | `StrArray`             |
    /// | `true`/`false` | `Bool`                 |
    /// | `7`            | `Int`                  |
    /// | `7.5`          | `Double`               |
    /// | all other text | `Str`                  |
    ///
    /// Quoting makes `7` a string, and a mixed list is a string list. This
    /// never fails.
    pub fn from_ini(text: &str) -> Self {
        let text = text.trim();

        if unquote(text).len() != text.len() {
            return Self::Str(String::from(unquote(text)));
        }

        if let Some(list) = text.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
            let items: Vec<&str> = list
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            // Any quoted element makes it a string list.
            let unquoted: Vec<&str> = items.iter().map(|s| unquote(s)).collect();
            let any_quoted = unquoted.iter().zip(&items).any(|(u, i)| u.len() != i.len());

            if !any_quoted
                && !items.is_empty()
                && let Ok(doubles) = items
                    .iter()
                    .map(|s| s.parse::<f64>())
                    .collect::<core::result::Result<Vec<_>, _>>()
            {
                return Self::DoubleArray(doubles);
            }
            return Self::StrArray(unquoted.into_iter().map(String::from).collect());
        }

        match text {
            "true" => return Self::Bool(true),
            "false" => return Self::Bool(false),
            _ => {}
        }

        if let Ok(i) = text.parse::<i64>() {
            return Self::Int(i);
        }
        if let Ok(d) = text.parse::<f64>() {
            return Self::Double(d);
        }
        Self::Str(String::from(text))
    }

    /// Format the value as one INI line, or `None` for [`Value::Message`] and
    /// [`Value::Raw`], which INI can't represent. Strings are always quoted, so
    /// every value parses back to the same type.
    ///
    /// INI can't escape commas, so a `StrArray` element containing one won't
    /// round-trip. Stores holding such strings report
    /// [`RawFormat::Unspecified`].
    pub fn to_ini(&self) -> Option<String> {
        let joined = |items: &mut dyn Iterator<Item = String>| {
            let mut out = String::from("[");
            for (n, item) in items.enumerate() {
                if n > 0 {
                    out.push_str(", ");
                }
                out.push_str(&item);
            }
            out.push(']');
            out
        };

        Some(match self {
            // Always quote: an unquoted empty value means no value.
            Self::Str(s) => alloc::format!("\"{s}\""),
            Self::StrArray(v) => joined(&mut v.iter().map(|s| alloc::format!("\"{s}\""))),
            Self::Int(i) => alloc::format!("{i}"),
            Self::Bool(b) => alloc::format!("{b}"),
            // `{:?}` keeps the `.0` on whole numbers, so they read back as
            // `Double`.
            Self::Double(d) => alloc::format!("{d:?}"),
            Self::DoubleArray(v) => joined(&mut v.iter().map(|d| alloc::format!("{d:?}"))),
            Self::Message(_) | Self::Raw { .. } => return None,
        })
    }
}

/// Strip one pair of matching quotes. Callers compare lengths to tell whether
/// it did.
fn unquote(text: &str) -> &str {
    text.strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .or_else(|| text.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')))
        .unwrap_or(text)
}

/// A registry of named groups, each a key-value store.
pub trait Registry: core::any::Any + Send + Sync {
    /// Open `group` for reading and writing.
    ///
    /// Changes made through the guard are batched and only become visible to
    /// others when it's dropped, so drop it quickly.
    ///
    /// Guards on **different** groups must be usable at the same time. Guards
    /// on the **same** group can block.
    fn open(&self, group: &str) -> Box<dyn KeyValueStore + '_>;

    /// The groups in the registry.
    fn groups(&self) -> Vec<String>;

    /// Whether the registry has this group.
    fn has_group(&self, group: &str) -> bool;

    /// Get notified when a group is created. Returns
    /// [`Error::Unsupported`](crate::Error::Unsupported) if the registry can't
    /// do this.
    ///
    /// There is no way to remove a group observer, so the registry owns a
    /// strong reference to `observer` for as long as it can notify it.
    fn on_new_group(&self, observer: Arc<dyn GroupObserver>) -> Result<()>;
}

/// Notified when a group is created. As with [`ValueObserver`], don't call
/// the [`Mediator`](crate::Mediator) from here.
pub trait GroupObserver: Send + Sync {
    /// Called with the new group's name.
    fn group_created(&self, group: &str);
}

/// Notified when a key's value changes.
///
/// **Don't call the mediator from an observer.** `common.h` warns this "may be
/// disallowed by the controller implementation and lead to undefined
/// behavior". Copy what you need and return. Nothing enforces this.
pub trait ValueObserver: Send + Sync {
    /// Called with the key and its new value.
    fn value_changed(&self, key: &str, value: &Value);

    /// Called once for a batch, with each key it changed and the key's new
    /// value. A registry that knows its batches calls this. The default calls
    /// [`value_changed`](Self::value_changed) for each key.
    fn values_changed(&self, changes: &[(String, Value)]) {
        for (key, value) in changes {
            self.value_changed(key, value);
        }
    }
}

/// One open group's keys and values.
pub trait KeyValueStore: Send {
    /// The format used by bulk `get_raw` and `set_raw`. A store holding values
    /// INI can't represent, like strings with commas, must return
    /// [`RawFormat::Unspecified`].
    fn data_format(&self) -> RawFormat {
        RawFormat::Ini
    }

    /// The group's keys.
    fn keys(&self) -> Vec<String>;

    /// Whether the key exists.
    fn has_key(&self, key: &str) -> bool;

    /// The key's value, if set.
    fn get(&self, key: &str) -> Option<Value>;

    /// Set the key to this value.
    fn set(&mut self, key: &str, value: Value) -> Result<()>;

    /// Remove the key. Returns `false` if it wasn't set.
    fn remove(&mut self, key: &str) -> bool;

    /// Set whether the whole group persists across restarts.
    fn set_permanent(&mut self, permanent: bool) -> Result<()>;

    /// Watch a key for changes.
    ///
    /// The registry may reference `observer` weakly or strongly. Retain the
    /// `Arc` for as long as notifications are wanted, since a weak registry
    /// stops once it's dropped. To stop a strong one, call
    /// [`remove_observer`](Self::remove_observer).
    fn observe(&mut self, key: &str, observer: Arc<dyn ValueObserver>) -> Result<()>;

    /// Watch every key in the group, including ones added later. `observer`
    /// is referenced as in [`observe`](Self::observe). Returns
    /// [`Error::Unsupported`](crate::Error::Unsupported) by default.
    fn observe_group(&mut self, observer: Arc<dyn ValueObserver>) -> Result<()> {
        let _ = observer;
        Err(crate::Error::Unsupported(String::from(
            "this store does not support group observers",
        )))
    }

    /// Remove **every** observer on `key`. Only use this if you're the only
    /// observer. Otherwise drop yours, which stops a registry that references
    /// it weakly. Returns `true` if there was one.
    fn remove_observer(&mut self, key: &str) -> bool;

    /// Like [`remove_observer`](Self::remove_observer), for the whole group.
    fn remove_group_observer(&mut self) -> bool {
        false
    }
}

/// Creates registries.
pub trait RegistryPlugin: Plugin {
    /// Create a registry, seeded from `initial_config` in a format this plugin
    /// defines. Its groups must be usable concurrently.
    fn new_registry(&self, initial_config: Option<&str>) -> Result<Arc<dyn Registry>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use alloc::vec;

    #[test]
    fn accessors_return_none_on_a_type_mismatch() {
        let v = Value::Double(1.5);
        assert_eq!(v.as_double(), Some(&1.5));
        assert_eq!(v.as_str(), None);
        assert_eq!(v.as_int(), None);
    }

    #[test]
    fn kinds_are_reportable() {
        assert_eq!(Value::Int(1).kind(), "int");
        assert_eq!(
            Value::StrArray(vec!["a".to_string()]).kind(),
            "string array"
        );
        assert_eq!(
            Value::Raw {
                format: RawFormat::Ini,
                data: vec![]
            }
            .kind(),
            "raw"
        );
    }
}
