//! Wrapping C objects in Rust traits, such as a `PntosMediator*` as a
//! [`pntos_api::Mediator`].

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use aspn::TypeTimestamp;
use pntos_api::{
    Error, GroupObserver, KeyValueStore, LogLevel, Mediator, PntosMessage, RawFormat, Registry,
    Result, Value, ValueObserver,
};

use crate::BridgeError;
use crate::boundary::contain;
use crate::memory::ForeignRef;
use crate::message::{export_message, import_message};
use crate::observers::{self, Registrations};
use crate::sys;

/// A C mediator as a [`Mediator`]. One that [`crate::export_mediator`] made
/// comes back as the Rust mediator it was.
pub fn import_mediator(mediator: ForeignRef<sys::PntosMediator>) -> Arc<dyn Mediator> {
    match mediator.exported::<(
        crate::export::MediatorPayload,
        crate::vtables::MediatorFields,
    )>() {
        Some((payload, _)) => Arc::clone(&payload.mediator),
        None => Arc::new(ForeignMediator::new(mediator)),
    }
}

/// A C registry as a [`Registry`]. One that [`crate::export_registry`] made
/// comes back as the Rust registry it was.
pub fn import_registry(registry: ForeignRef<sys::PntosRegistry>) -> Arc<dyn Registry> {
    match registry.exported::<(
        crate::export_registry::RegistryPayload,
        crate::vtables::RegistryFields,
    )>() {
        Some((payload, _)) => Arc::clone(&payload.registry),
        None => Arc::new(ForeignRegistry::new(registry)),
    }
}

/// A C controller's mediator as a [`Mediator`].
pub struct ForeignMediator {
    mediator: ForeignRef<sys::PntosMediator>,
    registry: Arc<dyn Registry>,
}

impl ForeignMediator {
    /// Wrap the mediator given to `init_plugin`. Its registry goes through
    /// [`import_registry`].
    pub fn new(mediator: ForeignRef<sys::PntosMediator>) -> Self {
        let registry = match mediator.registry() {
            Some(registry) => import_registry(registry),
            None => Arc::new(ForeignRegistry::absent()),
        };
        Self { mediator, registry }
    }

    /// Convert a message to C, or log why not and return `None`.
    fn export_or_log(&self, message: &PntosMessage) -> Option<ForeignRef<sys::PntosMessage>> {
        match export_message(message) {
            Ok(exported) => Some(exported),
            Err(e) => {
                self.log(
                    LogLevel::Error,
                    &alloc::format!(
                        "dropped a {:?} message from `{}`: {e}",
                        message.message_type(),
                        message.source()
                    ),
                );
                None
            }
        }
    }
}

impl Mediator for ForeignMediator {
    fn filter_descriptions(&self) -> Vec<String> {
        strings(self.mediator.get_filter_description_list())
    }

    fn request_solutions(
        &self,
        times: &[TypeTimestamp],
        filter: Option<&str>,
    ) -> Result<Vec<Option<Arc<PntosMessage>>>> {
        let stamps: Vec<sys::AspnTypeTimestamp> = times
            .iter()
            .map(|t| sys::AspnTypeTimestamp {
                elapsed_nsec: t.elapsed_nsec,
            })
            .collect();
        // A filter with a NUL can't exist, so treat it as unknown. `None`
        // means the default filter.
        let array = match self.mediator.request_solutions(&stamps, filter) {
            Ok(Some(array)) => array,
            Ok(None) | Err(BridgeError::InteriorNul(_)) => return Err(unknown_filter(filter)),
            Err(e) => return Err(e.into()),
        };
        let messages = array.messages().ok_or_else(|| {
            Error::Other(String::from(
                "`PntosMessageArray.data` is null and `num_messages` is not 0",
            ))
        })?;
        Ok(messages
            .into_iter()
            .map(|m| m.and_then(|m| import_message(&m).ok()).map(Arc::new))
            .collect())
    }

    fn process_message(&self, message: Arc<PntosMessage>) {
        if let Some(exported) = self.export_or_log(&message) {
            // If the function is missing, drop the message, which is allowed.
            let _ = self.mediator.process_pntos_message(exported);
        }
    }

    fn broadcast(
        &self,
        message: Arc<PntosMessage>,
        transport: Option<&str>,
        destination: Option<&str>,
    ) {
        let Some(exported) = self.export_or_log(&message) else {
            return;
        };
        if let Err(BridgeError::InteriorNul(_)) =
            self.mediator
                .broadcast_aspn_message(exported, transport, destination)
        {
            self.log(
                LogLevel::Error,
                "dropped a broadcast: the transport or the destination contains a NUL",
            );
        }
    }

    fn log(&self, level: LogLevel, message: &str) {
        // Turn NULs into spaces so the line isn't cut short.
        let _ = self
            .mediator
            .log_message(log_level(level), &message.replace('\0', " "));
    }

    fn registry(&self) -> &dyn Registry {
        &*self.registry
    }
}

/// The error for a function a C registry or store doesn't have.
fn unsupported(what: &str) -> Error {
    Error::Unsupported(String::from(what))
}

/// The C value for a log level.
pub fn log_level(level: LogLevel) -> sys::PntosLoggingLevel::Type {
    match level {
        LogLevel::Error => sys::PntosLoggingLevel::PNTOS_LOG_LEVEL_ERROR,
        LogLevel::Warn => sys::PntosLoggingLevel::PNTOS_LOG_LEVEL_WARN,
        LogLevel::Info => sys::PntosLoggingLevel::PNTOS_LOG_LEVEL_INFO,
        LogLevel::Debug => sys::PntosLoggingLevel::PNTOS_LOG_LEVEL_DEBUG,
        // Unknown levels become the most severe, like in `from_log_level`.
        _ => sys::PntosLoggingLevel::PNTOS_LOG_LEVEL_ERROR,
    }
}

/// The log level for a C value. Unknown levels become [`LogLevel::Error`] so
/// they're never filtered out.
pub fn from_log_level(level: sys::PntosLoggingLevel::Type) -> LogLevel {
    match level {
        sys::PntosLoggingLevel::PNTOS_LOG_LEVEL_ERROR => LogLevel::Error,
        sys::PntosLoggingLevel::PNTOS_LOG_LEVEL_WARN => LogLevel::Warn,
        sys::PntosLoggingLevel::PNTOS_LOG_LEVEL_INFO => LogLevel::Info,
        sys::PntosLoggingLevel::PNTOS_LOG_LEVEL_DEBUG => LogLevel::Debug,
        _ => LogLevel::Error,
    }
}

/// A string array's entries, skipping null and invalid UTF-8.
pub(crate) fn read_string_array(array: &ForeignRef<sys::PntosStringArray>) -> Vec<String> {
    array
        .strings()
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .filter_map(|s| s.to_str().ok())
        .map(String::from)
        .collect()
}

/// A string array's entries, or `None` if any is null (skipping it would
/// shift the rest).
pub(crate) fn whole_list(list: Option<Vec<Option<&core::ffi::CStr>>>) -> Option<Vec<String>> {
    list?
        .into_iter()
        .map(|s| s.map(crate::boundary::lossy))
        .collect()
}

/// A returned string array's entries, or none on error.
fn strings(
    array: core::result::Result<Option<ForeignRef<sys::PntosStringArray>>, BridgeError>,
) -> Vec<String> {
    match array {
        Ok(Some(array)) => read_string_array(&array),
        _ => Vec::new(),
    }
}

fn raw_format(format: sys::PntosKeyValueStoreDataFormat::Type) -> RawFormat {
    match format {
        sys::PntosKeyValueStoreDataFormat::PNTOS_KV_STORE_INI => RawFormat::Ini,
        sys::PntosKeyValueStoreDataFormat::PNTOS_KV_STORE_UNSPECIFIED => RawFormat::Unspecified,
        // Keep unknown formats as they are, so they round-trip.
        other => RawFormat::Unrecognized(other),
    }
}

/// A C controller's registry as a [`Registry`].
pub struct ForeignRegistry {
    /// `None` if the controller didn't provide one.
    registry: Option<ForeignRef<sys::PntosRegistry>>,
    /// `request_notify` registrations, kept here because they outlast their
    /// batch.
    registered: Registrations,
}

impl ForeignRegistry {
    /// The C registry behind `registry`, if it is a `ForeignRegistry`.
    pub(crate) fn unwrap(
        registry: &dyn pntos_api::Registry,
    ) -> Option<ForeignRef<sys::PntosRegistry>> {
        let registry: &dyn core::any::Any = registry;
        registry.downcast_ref::<Self>()?.registry.clone()
    }

    /// Wrap a C registry. Normally done by [`ForeignMediator::new`].
    pub fn new(registry: ForeignRef<sys::PntosRegistry>) -> Self {
        Self {
            registry: Some(registry),
            registered: Arc::default(),
        }
    }

    /// Stands in for a missing registry. It's always empty.
    pub fn absent() -> Self {
        Self {
            registry: None,
            registered: Arc::default(),
        }
    }
}

impl Registry for ForeignRegistry {
    fn open(&self, group: &str) -> Box<dyn KeyValueStore + '_> {
        // `batch_start` starts a batch and returns a reference;
        // `ForeignStore::drop` ends the batch and releases it.
        let store = self
            .registry
            .as_ref()
            .and_then(|r| r.batch_start(group).ok().flatten());
        Box::new(ForeignStore {
            store,
            group: String::from(group),
            registered: Arc::clone(&self.registered),
            opened_here: true,
        })
    }

    fn groups(&self) -> Vec<String> {
        self.registry
            .as_ref()
            .map_or_else(Vec::new, |r| strings(r.get_group_array()))
    }

    fn has_group(&self, group: &str) -> bool {
        self.registry
            .as_ref()
            .is_some_and(|r| r.has_group(group).unwrap_or(false))
    }

    fn on_new_group(&self, observer: Arc<dyn GroupObserver>) -> Result<()> {
        let Some(registry) = self.registry.as_ref() else {
            return Err(unsupported("this registry has gone away"));
        };
        match observers::watch_group(registry, &observer) {
            Ok(true) => Ok(()),
            Ok(false) => Err(unsupported("this registry declined the observer")),
            Err(BridgeError::Absent(_)) => {
                Err(unsupported("this registry does not notify on new groups"))
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// An open C registry group.
pub(crate) struct ForeignStore {
    store: Option<ForeignRef<sys::PntosKeyValueStore>>,
    /// The group name, so removals only touch this group's registrations.
    group: String,
    /// The registry's registrations, so `remove_observer` can undo `observe`.
    registered: Registrations,
    /// Whether we started the batch and should end it on drop. Stores given to
    /// notification callbacks belong to the C registry.
    opened_here: bool,
}

impl ForeignStore {
    /// Wrap the store a notification callback receives. `registered` are the
    /// registrations of the registry the callback was registered through, so
    /// an observer added here can be withdrawn through any store of it.
    pub(crate) fn notified(
        store: ForeignRef<sys::PntosKeyValueStore>,
        group: String,
        registered: Registrations,
    ) -> Self {
        Self {
            store: Some(store),
            group,
            registered,
            opened_here: false,
        }
    }

    /// A value from a store with no `get_type`: parsed from `get_raw` in an
    /// INI store, else a string.
    fn untyped(store: &ForeignRef<sys::PntosKeyValueStore>, key: &str) -> Option<Value> {
        let format = raw_format(store.data_format());
        if format == RawFormat::Ini
            && let Ok(Some(bytes)) = store.get_raw(Some(key))
        {
            return Some(Value::from_ini(core::str::from_utf8(bytes.bytes()?).ok()?));
        }
        if let Ok(Some(s)) = store.get_str(key) {
            return Some(Value::Str(String::from(s.text()?.to_str().ok()?)));
        }
        let bytes = store.get_raw(Some(key)).ok()??;
        Some(Value::Raw {
            format,
            data: bytes.bytes()?.to_vec(),
        })
    }
}

impl KeyValueStore for ForeignStore {
    /// The format the C store declares. (The trait's default would wrongly return
    /// `Ini` for `PNTOS_KV_STORE_UNSPECIFIED`.)
    fn data_format(&self) -> RawFormat {
        self.store
            .as_ref()
            .map_or(RawFormat::Unspecified, |s| raw_format(s.data_format()))
    }

    fn keys(&self) -> Vec<String> {
        self.store
            .as_ref()
            .map_or_else(Vec::new, |s| strings(s.get_key_array()))
    }

    fn has_key(&self, key: &str) -> bool {
        self.store
            .as_ref()
            .is_some_and(|s| s.has_key(key).unwrap_or(false))
    }

    fn get(&self, key: &str) -> Option<Value> {
        use sys::PntosKeyValueStoreType as T;

        let store = self.store.as_ref()?;
        // `get_double` works on integers too, so ask for the type first.
        let kind = match store.get_type(key) {
            Ok(kind) => kind,
            // `get_type` is optional.
            Err(BridgeError::Absent(_)) => return Self::untyped(store, key),
            Err(_) => return None,
        };
        match kind {
            T::PNTOS_KV_STORE_TYPE_STR => {
                let s = store.get_str(key).ok()??;
                Some(Value::Str(String::from(s.text()?.to_str().ok()?)))
            }
            T::PNTOS_KV_STORE_TYPE_STR_ARRAY => Some(Value::StrArray(read_string_array(
                &store.get_str_array(key).ok()??,
            ))),
            T::PNTOS_KV_STORE_TYPE_INT => store.get_int(key).ok().map(Value::Int),
            T::PNTOS_KV_STORE_TYPE_BOOL => store.get_bool(key).ok().map(Value::Bool),
            T::PNTOS_KV_STORE_TYPE_DOUBLE => store.get_double(key).ok().map(Value::Double),
            T::PNTOS_KV_STORE_TYPE_DOUBLE_ARRAY => {
                let array = store.get_double_array(key).ok()??;
                Some(Value::DoubleArray(array.values()?.to_vec()))
            }
            T::PNTOS_KV_STORE_TYPE_MESSAGE => {
                let message = store.get_message(key).ok()??;
                Some(Value::Message(Arc::new(import_message(&message).ok()?)))
            }
            T::PNTOS_KV_STORE_TYPE_RAW => {
                let array = store.get_raw(Some(key)).ok()??;
                Some(Value::Raw {
                    format: raw_format(store.data_format()),
                    data: array.bytes()?.to_vec(),
                })
            }
            // `PNTOS_KV_STORE_KEY_DNE`, or an unknown type.
            _ => None,
        }
    }

    fn set(&mut self, key: &str, value: Value) -> Result<()> {
        let kind = match &value {
            Value::Double(_) => "double",
            Value::Int(_) => "int",
            Value::Bool(_) => "bool",
            Value::Str(_) => "string",
            Value::StrArray(_) => "string array",
            Value::DoubleArray(_) => "double array",
            Value::Message(_) => "message",
            Value::Raw { .. } => "raw",
        };
        let cannot_store =
            || Error::Unsupported(alloc::format!("the loaded registry cannot store a {kind}"));
        let Some(store) = self.store.as_ref() else {
            return Err(cannot_store());
        };

        let sent = match value {
            Value::Double(v) => store.set_double(key, v),
            Value::Int(v) => store.set_int(key, v),
            Value::Bool(v) => store.set_bool(key, v),
            Value::Str(v) => store.set_str(key, &v),
            Value::StrArray(values) => {
                let values: Vec<Option<&str>> = values.iter().map(|v| Some(v.as_str())).collect();
                store.set_str_array(key, Some(&values))
            }
            Value::DoubleArray(values) => store.set_double_array(key, &values),
            Value::Message(message) => {
                let exported =
                    export_message(&message).map_err(|e| Error::Config(alloc::format!("{e}")))?;
                store.set_message(key, Some(exported))
            }
            // Raw values are written in the store's format.
            Value::Raw { data, .. } => store.set_raw(Some(key), &data),
        };

        // A NUL in a key or value is a config error.
        sent.map_err(|e| match e {
            BridgeError::Absent(_) => cannot_store(),
            BridgeError::InteriorNul("key") => {
                Error::Config(alloc::format!("key `{key}` contains a NUL"))
            }
            BridgeError::InteriorNul(_) => Error::Config(String::from("value contains a NUL")),
            e => e.into(),
        })
    }

    fn remove(&mut self, key: &str) -> bool {
        self.store
            .as_ref()
            .is_some_and(|s| s.remove_key(key).unwrap_or(false))
    }

    /// C returns the setting after the call, so turning persistence off
    /// returns `false` on success.
    fn set_permanent(&mut self, permanent: bool) -> Result<()> {
        let Some(store) = self.store.as_ref() else {
            return Err(unsupported("this store has gone away"));
        };
        match store.set_permanent(permanent) {
            Ok(now) if now == permanent => Ok(()),
            Ok(_) => Err(unsupported(
                "this store refused to change its permanent storage setting",
            )),
            Err(BridgeError::Absent(_)) => Err(unsupported("this store has no permanent storage")),
            Err(e) => Err(e.into()),
        }
    }

    fn observe(&mut self, key: &str, observer: Arc<dyn ValueObserver>) -> Result<()> {
        self.request(Some(key), &observer)
    }

    /// Watch the whole group (a NULL key in C).
    fn observe_group(&mut self, observer: Arc<dyn ValueObserver>) -> Result<()> {
        self.request(None, &observer)
    }

    /// Remove every observer on `key`.
    fn remove_observer(&mut self, key: &str) -> bool {
        self.withdraw(Some(key))
    }

    fn remove_group_observer(&mut self) -> bool {
        self.withdraw(None)
    }
}

impl ForeignStore {
    /// `request_notify` for a key, or the whole group with `None`.
    fn request(&mut self, key: Option<&str>, observer: &Arc<dyn ValueObserver>) -> Result<()> {
        let Some(store) = self.store.as_ref() else {
            return Err(unsupported("this store has gone away"));
        };
        match observers::watch_value(store, &self.group, key, observer, &self.registered) {
            Ok(true) => Ok(()),
            Ok(false) => Err(unsupported("this store declined the observer")),
            Err(BridgeError::Absent(_)) => {
                Err(unsupported("this store does not support observers"))
            }
            // A key with a NUL mustn't turn into the whole-group NULL key.
            Err(BridgeError::InteriorNul(_)) => {
                Err(unsupported("a key with an interior NUL cannot be watched"))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// `remove_notify` for a key, or the whole group with `None`.
    fn withdraw(&mut self, key: Option<&str>) -> bool {
        let Some(store) = self.store.as_ref() else {
            return false;
        };
        let Ok(mut live) = self.registered.lock() else {
            return false;
        };
        // Take each registration out of the list before calling C, so none is
        // removed twice.
        let (matching, keep): (Vec<_>, Vec<_>) = core::mem::take(&mut *live)
            .into_iter()
            .partition(|(group, k, _)| *group == self.group && k.as_deref() == key);
        *live = keep;
        let mut removed = false;
        for (_, _, token) in matching {
            removed |= observers::unwatch_value(store, key, token).unwrap_or(false);
        }
        removed
    }
}

impl Drop for ForeignStore {
    fn drop(&mut self) {
        // End the batch before releasing the reference: `dec_ref` doesn't end
        // it. `batch_end` also unlocks, flushes persistent keys and fires
        // queued notifications. Registrations stay, since they outlast the
        // batch.
        if self.opened_here
            && let Some(store) = self.store.as_ref()
        {
            contain((), || {
                let _ = store.batch_end();
            });
        }
    }
}

/// The error when `request_solutions` returns null.
pub(crate) fn unknown_filter(filter: Option<&str>) -> Error {
    Error::NotFound(match filter {
        Some(name) => alloc::format!("no filter has the description {name:?}"),
        None => String::from("no solution filter is available"),
    })
}

#[cfg(test)]
#[allow(unsafe_code, clippy::undocumented_unsafe_blocks)]
mod tests {
    //! These use a hand-written C store, since with `export_registry`
    //! `batch_end` and `dec_ref` can't be told apart.

    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};

    /// What the test store received. One per store, since tests run in
    /// parallel.
    #[derive(Default)]
    struct Counters {
        ended: AtomicUsize,
        removed: AtomicUsize,
        null_notify: AtomicUsize,
        named_notify: AtomicUsize,
    }

    unsafe fn counters<'a>(at: *mut sys::PntosKeyValueStore) -> &'a Arc<Counters> {
        unsafe { crate::memory::payload::<sys::PntosKeyValueStore, Arc<Counters>>(at) }
    }

    extern "C" fn counting_batch_end(self_: crate::Receiver<'_, sys::PntosKeyValueStore>) {
        unsafe { counters(self_.as_ptr()) }
            .ended
            .fetch_add(1, Ordering::SeqCst);
    }

    extern "C" fn counting_request_notify<'r>(
        self_: crate::Receiver<'_, sys::PntosKeyValueStore>,
        key: Option<crate::CStrRef<'_>>,
        _receiver: crate::layout::Context<'r>,
        _callback: Option<crate::observers::ValueFn<'r>>,
    ) -> bool {
        let counters = unsafe { counters(self_.as_ptr()) };
        if key.is_none() {
            counters.null_notify.fetch_add(1, Ordering::SeqCst);
        } else {
            counters.named_notify.fetch_add(1, Ordering::SeqCst);
        }
        true
    }

    extern "C" fn counting_remove_notify<'r>(
        self_: crate::Receiver<'_, sys::PntosKeyValueStore>,
        _key: Option<crate::CStrRef<'_>>,
        _receiver: crate::layout::Context<'r>,
        _callback: Option<crate::observers::ValueFn<'r>>,
    ) -> bool {
        unsafe { counters(self_.as_ptr()) }
            .removed
            .fetch_add(1, Ordering::SeqCst);
        true
    }

    /// A `PntosKeyValueStore` with only the methods under test. The rest are
    /// `None`, which the import side has to handle.
    fn counting_store() -> (ForeignRef<sys::PntosKeyValueStore>, Arc<Counters>) {
        let seen = Arc::new(Counters::default());
        let at = crate::memory::export_plain(Arc::clone(&seen), |_| {
            crate::layout::Build::new(sys::PntosKeyValueStore {
                batch_end: Some(counting_batch_end),
                request_notify: Some(counting_request_notify),
                remove_notify: Some(counting_remove_notify),
                ..Default::default()
            })
            .finish()
        });
        (at, seen)
    }

    fn store_over(at: &ForeignRef<sys::PntosKeyValueStore>) -> ForeignStore {
        ForeignStore {
            store: Some(at.clone()),
            group: String::from("g"),
            registered: Arc::default(),
            opened_here: true,
        }
    }

    struct Ignore;
    impl pntos_api::ValueObserver for Ignore {
        fn value_changed(&self, _key: &str, _value: &pntos_api::Value) {}
    }

    #[test]
    fn dropping_an_opened_store_ends_its_batch() {
        let (at, seen) = counting_store();
        drop(store_over(&at));
        assert_eq!(
            seen.ended.load(Ordering::SeqCst),
            1,
            "batch_end must be called"
        );
    }

    /// A store from a notification callback isn't ours to end.
    #[test]
    fn dropping_a_callbacks_store_does_not_end_a_batch_we_did_not_start() {
        let (at, seen) = counting_store();
        let mut store = store_over(&at);
        store.opened_here = false;
        drop(store);
        assert_eq!(seen.ended.load(Ordering::SeqCst), 0);
    }

    /// `remove_observer` calls C's `remove_notify`.
    #[test]
    fn remove_observer_deregisters_with_the_foreign_store() {
        let (at, seen) = counting_store();
        let mut store = store_over(&at);

        assert!(store.observe("k", Arc::new(Ignore)).is_ok());
        assert!(
            store.remove_observer("k"),
            "the withdrawal should reach the store"
        );
        assert_eq!(seen.removed.load(Ordering::SeqCst), 1);

        // Exactly once: removing it again could use a freed receiver.
        assert!(!store.remove_observer("k"));
        assert_eq!(seen.removed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn remove_observer_withdraws_only_the_named_key() {
        let (at, seen) = counting_store();
        let mut store = store_over(&at);

        assert!(store.observe("a", Arc::new(Ignore)).is_ok());
        assert!(store.observe("b", Arc::new(Ignore)).is_ok());
        assert!(store.remove_observer("a"));
        assert_eq!(seen.removed.load(Ordering::SeqCst), 1);

        assert!(store.remove_observer("b"), "`b` should still be registered");
        assert_eq!(seen.removed.load(Ordering::SeqCst), 2);
    }

    /// `observe_group` passes a NULL key, meaning the whole group.
    #[test]
    fn observing_a_group_passes_a_null_key() {
        let (at, seen) = counting_store();
        let mut store = store_over(&at);

        assert!(store.observe("k", Arc::new(Ignore)).is_ok());
        assert_eq!(
            seen.null_notify.load(Ordering::SeqCst),
            0,
            "a named key was sent as NULL, which subscribes to everything \
             when the caller asked for one key"
        );
        assert_eq!(seen.named_notify.load(Ordering::SeqCst), 1);

        assert!(store.observe_group(Arc::new(Ignore)).is_ok());
        assert_eq!(seen.null_notify.load(Ordering::SeqCst), 1);
    }

    /// Keys containing a NUL are rejected.
    #[test]
    fn a_key_that_cannot_cross_is_not_mistaken_for_a_group_watch() {
        let (at, seen) = counting_store();
        let mut store = store_over(&at);

        assert!(store.observe("a\0b", Arc::new(Ignore)).is_err());
        assert_eq!(seen.null_notify.load(Ordering::SeqCst), 0);
        assert_eq!(seen.named_notify.load(Ordering::SeqCst), 0);
    }

    /// `get_type` is optional. Without it, an INI store's values are parsed
    /// from `get_raw`.
    #[test]
    fn a_store_without_get_type_still_reads_typed_values() {
        let registry = Arc::new(pntos_test_support::MemoryRegistry::new());
        let handle = crate::export_registry(registry);
        let at = handle.batch_start("g").unwrap().unwrap();
        at.set_int("n", 42).unwrap();
        at.set_str("s", "x").unwrap();
        unsafe { (*at.as_ptr()).get_type = None };

        let store = store_over(&at);
        assert_eq!(store.get("n"), Some(Value::Int(42)));
        assert_eq!(store.get("s"), Some(Value::Str(String::from("x"))));
        assert_eq!(store.get("missing"), None);
    }

    /// An observer added through a store a callback received can be removed
    /// through another store of the same registry.
    #[test]
    fn an_observer_added_in_a_callback_can_be_withdrawn() {
        let (at, seen) = counting_store();
        let registered = Registrations::default();
        let mut notified =
            ForeignStore::notified(at.clone(), String::from("g"), Arc::clone(&registered));
        assert!(notified.observe("k", Arc::new(Ignore)).is_ok());
        drop(notified);

        let mut later = store_over(&at);
        later.registered = registered;
        assert!(later.remove_observer("k"));
        assert_eq!(seen.removed.load(Ordering::SeqCst), 1);
    }
}
