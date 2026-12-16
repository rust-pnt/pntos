//! Exporting a Rust [`Registry`] to C.
//!
//! [`Registry::open`] returns a guard that closes the batch on drop, but C
//! ends the batch with `batch_end` and releases the object later. So the
//! exported store keeps an `Option` of the guard: `batch_end` drops it, and
//! `batch_restart` opens a new one.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use pntos_api::{GroupObserver, KeyValueStore, RawFormat, Registry, Value, ValueObserver};

use crate::boundary::{Failure, Report, contain};
use crate::containers;
use crate::memory::ForeignRef;
use crate::message::{export_message, import_message};
use crate::observers::{GroupCallback, ValueCallback};
use crate::sys;
use crate::sys::PntosKeyValueStoreType as T;
use crate::vtables::{
    ExportKeyValueStore, ExportRegistry, KeyValueStoreFields, RegistryFields,
    export_key_value_store, export_registry as export_c_registry,
};

/// Export a registry to C, returning one reference.
pub fn export_registry(registry: Arc<dyn Registry>) -> ForeignRef<sys::PntosRegistry> {
    if let Some(wrapped) = crate::import::ForeignRegistry::unwrap(&*registry) {
        return wrapped;
    }
    let payload = RegistryPayload {
        registry,
        notifications: Arc::default(),
    };
    export_c_registry(payload, RegistryFields {})
}

/// An exported registry. Notifications are stored here because they outlast
/// any batch.
pub(crate) struct RegistryPayload {
    pub(crate) registry: Arc<dyn Registry>,
    /// Registered C callbacks. They last until `remove_notify`.
    notifications: Notifications,
}

/// Registrations, shared by the registry and every group opened from it.
type Notifications = Arc<Mutex<Vec<(Registration, Arc<CValueObserver>)>>>;

/// Registry functions can't report errors in C.
impl Report for RegistryPayload {
    fn report(&self, _method: &'static str, _failure: Failure) {}
}

impl ExportRegistry for RegistryPayload {
    fn batch_start(
        &self,
        group: &str,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosKeyValueStore>>> {
        Ok(Some(export_store(
            Arc::clone(&self.registry),
            group.into(),
            Arc::clone(&self.notifications),
        )))
    }

    fn get_group_array(&self) -> pntos_api::Result<Option<ForeignRef<sys::PntosStringArray>>> {
        Ok(Some(containers::string_array(self.registry.groups())?))
    }

    fn has_group(&self, group: &str) -> pntos_api::Result<bool> {
        Ok(self.registry.has_group(group))
    }

    fn request_notify_new_group(&self, callback: GroupCallback) -> pntos_api::Result<bool> {
        Ok(self
            .registry
            .on_new_group(Arc::new(CGroupObserver(callback)))
            .is_ok())
    }
}

/// A C callback as a [`GroupObserver`].
struct CGroupObserver(GroupCallback);

impl GroupObserver for CGroupObserver {
    fn group_created(&self, group: &str) {
        // An unwind from C aborts.
        contain((), || {
            let _ = self.0.call(group);
        });
    }
}

struct StorePayload {
    /// The open guard, or `None` after `batch_end`. Declared before
    /// `registry` so it drops first, since it borrows from it.
    store: Mutex<Option<Box<dyn KeyValueStore + 'static>>>,
    registry: Arc<dyn Registry>,
    group: String,
    /// The store's `data_format`, which `set_raw` parses by.
    format: RawFormat,
    /// Shares the registry's notification table. See [`RegistryPayload`].
    notifications: Notifications,
}

impl StorePayload {
    /// Open `group`, extending the guard's lifetime to the store's.
    #[allow(unsafe_code)]
    fn open(registry: &Arc<dyn Registry>, group: &str) -> Box<dyn KeyValueStore + 'static> {
        let store: Box<dyn KeyValueStore + '_> = registry.open(group);
        // SAFETY: the guard borrows the registry's heap allocation, which the
        // clone in `registry` keeps alive. `store` drops first and the guard
        // is never moved out.
        unsafe {
            core::mem::transmute::<Box<dyn KeyValueStore + '_>, Box<dyn KeyValueStore + 'static>>(
                store,
            )
        }
    }

    /// Run `body` on the guard, or return `fallback` if the batch has ended.
    fn with<R>(&self, fallback: R, body: impl FnOnce(&mut dyn KeyValueStore) -> R) -> R {
        let Ok(mut slot) = self.store.lock() else {
            return fallback;
        };
        match slot.as_deref_mut() {
            Some(store) => body(store),
            None => fallback,
        }
    }

    /// Get a value, or `None` if it's missing or the batch has ended.
    fn value(&self, key: &str) -> Option<Value> {
        self.with(None, |store| store.get(key))
    }

    /// Set a value. Errors are dropped, since the C setters return `void`.
    fn set(&self, key: &str, value: Value) -> pntos_api::Result<()> {
        self.with(Ok(()), |store| store.set(key, value))
    }

    /// The group as INI. Values INI can't represent become comments.
    fn ini(&self) -> String {
        let keys = self.with(Vec::new(), |s| s.keys());
        let mut out = String::new();
        for key in keys {
            let Some(value) = self.value(&key) else {
                continue;
            };
            match value.to_ini() {
                Some(ini) => out.push_str(&alloc::format!("{key} = {ini}\n")),
                None => out.push_str(&alloc::format!(
                    "; {key} = <{} not representable in INI>\n",
                    value.kind()
                )),
            }
        }
        out
    }

    /// Apply `key = value` lines from INI, ignoring section headers since a
    /// batch is one group.
    fn set_ini(&self, text: &str) {
        self.with((), |store| {
            for line in text.lines() {
                let line = strip_comment(line).trim();
                if line.is_empty() || line.starts_with('[') {
                    continue;
                }
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                let _ = store.set(key.trim(), Value::from_ini(value));
            }
        });
    }
}

fn export_store(
    registry: Arc<dyn Registry>,
    group: String,
    notifications: Notifications,
) -> ForeignRef<sys::PntosKeyValueStore> {
    let store = StorePayload::open(&registry, &group);
    // Read now, while the store is open: `batch_end` empties the mutex, and
    // the C field is fixed for the export's lifetime.
    let format = store.data_format();
    let payload = StorePayload {
        store: Mutex::new(Some(store)),
        registry,
        group,
        format,
        notifications,
    };
    export_key_value_store(
        payload,
        KeyValueStoreFields {
            data_format: raw_format_to_c(format),
        },
    )
}

/// The C `data_format` for a [`RawFormat`]. The reverse of
/// `import::raw_format`.
fn raw_format_to_c(format: RawFormat) -> sys::PntosKeyValueStoreDataFormat::Type {
    match format {
        RawFormat::Ini => sys::PntosKeyValueStoreDataFormat::PNTOS_KV_STORE_INI,
        RawFormat::Unspecified => sys::PntosKeyValueStoreDataFormat::PNTOS_KV_STORE_UNSPECIFIED,
        // Unknown formats round-trip.
        RawFormat::Unrecognized(raw) => raw,
        _ => sys::PntosKeyValueStoreDataFormat::PNTOS_KV_STORE_UNSPECIFIED,
    }
}

/// Store functions can't report errors in C.
impl Report for StorePayload {
    fn report(&self, _method: &'static str, _failure: Failure) {}
}

impl ExportKeyValueStore for StorePayload {
    fn get_key_array(&self) -> pntos_api::Result<Option<ForeignRef<sys::PntosStringArray>>> {
        Ok(Some(containers::string_array(
            self.with(Vec::new(), |s| s.keys()),
        )?))
    }

    fn has_key(&self, key: &str) -> pntos_api::Result<bool> {
        Ok(self.with(false, |s| s.has_key(key)))
    }

    fn get_type(&self, key: &str) -> pntos_api::Result<sys::PntosKeyValueStoreType::Type> {
        Ok(match self.value(key) {
            Some(Value::Str(_)) => T::PNTOS_KV_STORE_TYPE_STR,
            Some(Value::StrArray(_)) => T::PNTOS_KV_STORE_TYPE_STR_ARRAY,
            Some(Value::Int(_)) => T::PNTOS_KV_STORE_TYPE_INT,
            Some(Value::Bool(_)) => T::PNTOS_KV_STORE_TYPE_BOOL,
            Some(Value::Double(_)) => T::PNTOS_KV_STORE_TYPE_DOUBLE,
            Some(Value::DoubleArray(_)) => T::PNTOS_KV_STORE_TYPE_DOUBLE_ARRAY,
            Some(Value::Message(_)) => T::PNTOS_KV_STORE_TYPE_MESSAGE,
            Some(Value::Raw { .. }) => T::PNTOS_KV_STORE_TYPE_RAW,
            None => T::PNTOS_KV_STORE_KEY_DNE,
        })
    }

    /// Only actual strings, or `get_type` would be wrong.
    fn get_str(&self, key: &str) -> pntos_api::Result<Option<ForeignRef<sys::PntosString>>> {
        Ok(match self.value(key) {
            Some(Value::Str(s)) => Some(containers::string(&s)?),
            _ => None,
        })
    }

    fn get_str_array(
        &self,
        key: &str,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStringArray>>> {
        Ok(match self.value(key) {
            Some(Value::StrArray(v)) => Some(containers::string_array(v)?),
            _ => None,
        })
    }

    /// `INT64_MAX` if missing, as the header asks.
    fn get_int(&self, key: &str) -> pntos_api::Result<i64> {
        Ok(match self.value(key) {
            Some(Value::Int(v)) => v,
            None => i64::MAX,
            Some(_) => 0,
        })
    }

    fn get_bool(&self, key: &str) -> pntos_api::Result<bool> {
        Ok(matches!(self.value(key), Some(Value::Bool(true))))
    }

    /// NaN if missing, ASPN's convention for a null float.
    fn get_double(&self, key: &str) -> pntos_api::Result<f64> {
        Ok(match self.value(key) {
            Some(Value::Double(v)) => v,
            _ => f64::NAN,
        })
    }

    fn get_double_array(
        &self,
        key: &str,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosDoubleArray>>> {
        Ok(match self.value(key) {
            Some(Value::DoubleArray(v)) => Some(containers::double_array(v)),
            _ => None,
        })
    }

    fn get_message(&self, key: &str) -> pntos_api::Result<Option<ForeignRef<sys::PntosMessage>>> {
        Ok(match self.value(key) {
            Some(Value::Message(m)) => Some(export_message(&m)?),
            _ => None,
        })
    }

    fn set_str(&self, key: &str, value: &str) -> pntos_api::Result<()> {
        self.set(key, Value::Str(value.into()))
    }

    fn set_str_array(&self, key: &str, values: Vec<&str>) -> pntos_api::Result<()> {
        self.set(
            key,
            Value::StrArray(values.into_iter().map(String::from).collect()),
        )
    }

    fn set_int(&self, key: &str, value: i64) -> pntos_api::Result<()> {
        self.set(key, Value::Int(value))
    }

    fn set_bool(&self, key: &str, value: bool) -> pntos_api::Result<()> {
        self.set(key, Value::Bool(value))
    }

    fn set_double(&self, key: &str, value: f64) -> pntos_api::Result<()> {
        self.set(key, Value::Double(value))
    }

    fn set_double_array(&self, key: &str, values: &[f64]) -> pntos_api::Result<()> {
        self.set(key, Value::DoubleArray(values.to_vec()))
    }

    fn set_message(
        &self,
        key: &str,
        message: Option<ForeignRef<sys::PntosMessage>>,
    ) -> pntos_api::Result<()> {
        match message {
            Some(message) => self.set(key, Value::Message(Arc::new(import_message(&message)?))),
            // NULL releases a stored message.
            None => {
                self.with((), |store| {
                    if let Some(Value::Message(_)) = store.get(key) {
                        store.remove(key);
                    }
                });
                Ok(())
            }
        }
    }

    fn remove_key(&self, key: &str) -> pntos_api::Result<bool> {
        Ok(self.with(false, |store| store.remove(key)))
    }

    /// A null key sets several values at once from `bytes`. In an INI store,
    /// one value is parsed as INI, so it reads back with its type.
    fn set_raw(&self, key: Option<&str>, bytes: &[u8]) -> pntos_api::Result<()> {
        match key {
            Some(key) => {
                let value = match (self.format, str::from_utf8(bytes)) {
                    (RawFormat::Ini, Ok(text)) => Value::from_ini(text),
                    (format, _) => Value::Raw {
                        format,
                        data: bytes.to_vec(),
                    },
                };
                self.set(key, value)
            }
            None => {
                if let Ok(text) = str::from_utf8(bytes) {
                    self.set_ini(text);
                }
                Ok(())
            }
        }
    }

    /// A null key returns the whole group. For one key, any type is
    /// converted, since the header promises non-NULL for a valid key.
    fn get_raw(
        &self,
        key: Option<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosByteArray>>> {
        let bytes = match key {
            None => Some(self.ini().into_bytes()),
            Some(key) => match self.value(key) {
                Some(Value::Raw { data, .. }) => Some(data),
                Some(value) => value.to_ini().map(String::into_bytes),
                None => None,
            },
        };
        Ok(bytes.map(containers::byte_array))
    }

    /// Dropping the guard ends the batch.
    fn batch_end(&self) -> pntos_api::Result<()> {
        if let Ok(mut slot) = self.store.lock() {
            *slot = None;
        }
        Ok(())
    }

    /// Drop the old guard first, or reopening the group would deadlock.
    fn batch_restart(&self) -> pntos_api::Result<()> {
        if let Ok(mut slot) = self.store.lock() {
            *slot = None;
            *slot = Some(StorePayload::open(&self.registry, &self.group));
        }
        Ok(())
    }

    /// A null key watches the whole group, including keys added later.
    fn request_notify(
        &self,
        key: Option<&str>,
        callback: ValueCallback,
    ) -> pntos_api::Result<bool> {
        let registration = Registration {
            group: self.group.clone(),
            key: key.map(String::from),
            receiver: callback.receiver_addr(),
            function: callback.function_addr(),
        };
        let observer = Arc::new(CValueObserver {
            callback,
            group: self.group.clone(),
            registry: Arc::downgrade(&self.registry),
            removed: AtomicBool::new(false),
        });
        let watching: Arc<dyn ValueObserver> = observer.clone();
        let registered = self.with(false, |store| {
            match key {
                Some(key) => store.observe(key, watching),
                None => store.observe_group(watching),
            }
            .is_ok()
        });
        if registered && let Ok(mut live) = self.notifications.lock() {
            live.push((registration, observer));
        }
        Ok(registered)
    }

    /// Removes every matching callback. The registry may hold the observer
    /// weakly or strongly, so each is also marked removed and never calls C
    /// again.
    fn remove_notify(&self, key: Option<&str>, callback: ValueCallback) -> pntos_api::Result<bool> {
        let wanted = Registration {
            group: self.group.clone(),
            key: key.map(String::from),
            receiver: callback.receiver_addr(),
            function: callback.function_addr(),
        };
        let Ok(mut live) = self.notifications.lock() else {
            return Ok(false);
        };
        let before = live.len();
        live.retain(|(registration, observer)| {
            let matches = *registration == wanted;
            if matches {
                observer.removed.store(true, Ordering::SeqCst);
            }
            !matches
        });
        Ok(live.len() != before)
    }

    /// Returns the setting after the call.
    fn set_permanent(&self, permanent: bool) -> pntos_api::Result<bool> {
        let accepted = self.with(false, |store| store.set_permanent(permanent).is_ok());
        Ok(accepted && permanent)
    }
}

/// A C callback as a [`ValueObserver`]. Holds the registry weakly, since the
/// registry owns it. If the registry is gone, the call is dropped.
struct CValueObserver {
    callback: ValueCallback,
    group: String,
    registry: Weak<dyn Registry>,
    /// Set by `remove_notify`, after which C may free the receiver.
    removed: AtomicBool,
}

impl ValueObserver for CValueObserver {
    fn value_changed(&self, key: &str, value: &Value) {
        self.values_changed(&[(String::from(key), value.clone())]);
    }

    /// One C call for the batch, with every key in it.
    fn values_changed(&self, changes: &[(String, Value)]) {
        if self.removed.load(Ordering::SeqCst) || changes.is_empty() {
            return;
        }
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        // A fresh store on the same group, so notifications triggered from the
        // callback stay with it.
        let store = export_store(registry, self.group.clone(), Arc::default());
        let keys: Vec<&str> = changes.iter().map(|(key, _)| key.as_str()).collect();
        // An unwind from C aborts.
        contain((), || {
            let _ = self.callback.call(&self.group, &keys, Some(store));
        });
    }
}

/// Identifies a registered C observer for `remove_notify`, which matches on
/// group, key, receiver and callback.
#[derive(PartialEq, Eq)]
struct Registration {
    /// Needed because the table is per registry, and groups can share key
    /// names.
    group: String,
    key: Option<String>,
    receiver: usize,
    function: usize,
}

/// `line` up to its comment. `;` and `#` start a comment only outside quotes.
/// A quote opens a string only at the start of a value or a list item, so an
/// apostrophe inside a word is text.
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    let mut previous = None;
    for (at, c) in line.char_indices() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None => match c {
                ';' | '#' => return &line[..at],
                '"' | '\'' if matches!(previous, None | Some('=' | '[' | ',')) => quote = Some(c),
                _ => {}
            },
        }
        if !c.is_whitespace() {
            previous = Some(c);
        }
    }
    line
}
