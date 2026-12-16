//! Registries across the C ABI, out through `export_registry` and back
//! through `ForeignRegistry`.
//!
//! The main things checked: values keep their type, and a group is released
//! after `batch_end`, after the caller drops its reference, or both.

use std::ffi::CStr;
use std::sync::{Arc, Mutex};

use aspn::{
    MeasurementPosition, MeasurementPositionErrorModel, MeasurementPositionReferenceFrame, Message,
    SquareMatrix, TypeHeader, TypeTimestamp,
};
use pntos_abi::layout::{Context, Len, Ptr, lend};
use pntos_abi::{CStrRef, ForeignRef, Managed, Receiver, export_registry, sys};
use pntos_api::{PntosMessage, RawFormat, Registry, Value};
use pntos_test_support::MemoryRegistry;

/// The receiver C would pass to one of `target`'s functions.
fn recv<S: Managed>(target: &ForeignRef<S>) -> Receiver<'_, S> {
    // SAFETY: every use here passes it to one of `target`'s functions.
    unsafe { Receiver::from_raw(target.as_ptr()) }
}

fn c(text: &CStr) -> Option<CStrRef<'_>> {
    Some(CStrRef::new(text))
}

/// A value callback as one function pointer. C gives a function one address,
/// but Rust (and Miri) may give each use of a function item a new one, and
/// `remove_notify` matches on the address.
type OnChange = for<'r, 'k> extern "C" fn(
    Context<'r>,
    Option<CStrRef<'_>>,
    Ptr<'k, Option<CStrRef<'_>>>,
    Len<'k>,
    Option<ForeignRef<sys::PntosKeyValueStore>>,
);

/// Export a registry and import it straight back.
fn round_trip(registry: Arc<dyn Registry>) -> ForeignRef<sys::PntosRegistry> {
    export_registry(registry)
}

fn imported(handle: &ForeignRef<sys::PntosRegistry>) -> pntos_abi::ForeignRegistry {
    pntos_abi::ForeignRegistry::new(handle.clone())
}

fn message() -> PntosMessage {
    PntosMessage::new(
        Message::from(MeasurementPosition {
            header: TypeHeader {
                vendor_id: 0x2353_4143,
                device_id: 3,
                context_id: 0,
                sequence_id: 11,
            },
            time_of_validity: TypeTimestamp {
                elapsed_nsec: 1_234_567_890,
            },
            reference_frame: MeasurementPositionReferenceFrame::Geodetic,
            term1: Some(-0.557_6),
            term2: Some(2.022_1),
            term3: Some(24.5),
            covariance: SquareMatrix::from_row_major(vec![
                1.0, 0.0, 0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 9.0,
            ])
            .unwrap(),
            error_model: MeasurementPositionErrorModel::None,
            error_model_params: Box::new([]),
            integrity: Box::new([]),
        }),
        "/config",
    )
}

/// Every value type survives Rust -> C -> Rust.
#[test]
fn every_value_kind_keeps_its_type_across_the_abi() {
    let registry = Arc::new(MemoryRegistry::new());
    {
        let mut group = registry.open("sensor");
        group.set("name", Value::Str("receiver-a".into())).unwrap();
        group
            .set(
                "channels",
                Value::StrArray(vec!["nav".into(), "raw".into()]),
            )
            .unwrap();
        group.set("baud", Value::Int(460_800)).unwrap();
        group.set("enabled", Value::Bool(true)).unwrap();
        group.set("rate_hz", Value::Double(10.0)).unwrap();
        group
            .set("lever_arm", Value::DoubleArray(vec![0.1, -0.2, 1.5]))
            .unwrap();
        group
            .set("mounting", Value::Message(Arc::new(message())))
            .unwrap();
        group
            .set(
                "blob",
                Value::Raw {
                    format: RawFormat::Unspecified,
                    data: vec![0xDE, 0xAD, 0x00, 0xBE, 0xEF],
                },
            )
            .unwrap();
    }

    let handle = round_trip(registry);
    let foreign = imported(&handle);
    let group = foreign.open("sensor");

    assert_eq!(group.get("name"), Some(Value::Str("receiver-a".into())));
    assert_eq!(
        group.get("channels"),
        Some(Value::StrArray(vec!["nav".into(), "raw".into()]))
    );
    assert_eq!(group.get("baud"), Some(Value::Int(460_800)));
    assert_eq!(group.get("enabled"), Some(Value::Bool(true)));
    assert_eq!(group.get("rate_hz"), Some(Value::Double(10.0)));
    assert_eq!(
        group.get("lever_arm"),
        Some(Value::DoubleArray(vec![0.1, -0.2, 1.5]))
    );
    match group.get("blob") {
        Some(Value::Raw { data, .. }) => assert_eq!(data, vec![0xDE, 0xAD, 0x00, 0xBE, 0xEF]),
        other => panic!("expected raw bytes, got {other:?}"),
    }
    match group.get("mounting") {
        Some(Value::Message(m)) => {
            assert_eq!(m.time_of_validity().elapsed_nsec, 1_234_567_890);
        }
        other => panic!("expected a message, got {other:?}"),
    }

    assert_eq!(group.get("absent"), None);
}

/// `Bool(false)`, `Double(0.0)` and `Int(0)` stay distinct, which they
/// wouldn't if the bridge just tried each getter in turn.
#[test]
fn falsey_values_are_not_confused_with_each_other() {
    let registry = Arc::new(MemoryRegistry::new());
    {
        let mut group = registry.open("edge");
        group.set("flag", Value::Bool(false)).unwrap();
        group.set("count", Value::Int(0)).unwrap();
        group.set("scale", Value::Double(0.0)).unwrap();
        // `get_double` returns NaN for missing too, so go by the stored
        // type.
        group.set("unknown", Value::Double(f64::NAN)).unwrap();
    }

    let handle = round_trip(registry);
    let foreign = imported(&handle);
    let group = foreign.open("edge");

    assert_eq!(group.get("flag"), Some(Value::Bool(false)));
    assert_eq!(group.get("count"), Some(Value::Int(0)));
    assert_eq!(group.get("scale"), Some(Value::Double(0.0)));
    match group.get("unknown") {
        Some(Value::Double(v)) => assert!(v.is_nan(), "a NaN double is still a double"),
        other => panic!("expected a double, got {other:?}"),
    }
}

#[test]
fn a_foreign_write_reaches_the_real_registry() {
    let registry = Arc::new(MemoryRegistry::new());
    let handle = round_trip(registry.clone());

    {
        let foreign = imported(&handle);
        let mut group = foreign.open("written-by-c");
        group.set("baud", Value::Int(115_200)).unwrap();
        group
            .set("lever_arm", Value::DoubleArray(vec![1.0, 2.0, 3.0]))
            .unwrap();
        group.set("name", Value::Str("gps-153".into())).unwrap();
    }

    // Read it back on the Rust side.
    assert!(registry.has_group("written-by-c"));
    let group = registry.open("written-by-c");
    assert_eq!(group.get("baud"), Some(Value::Int(115_200)));
    assert_eq!(
        group.get("lever_arm"),
        Some(Value::DoubleArray(vec![1.0, 2.0, 3.0]))
    );
    assert_eq!(group.get("name"), Some(Value::Str("gps-153".into())));
}

#[test]
fn groups_are_visible_across_the_bridge() {
    let registry = Arc::new(MemoryRegistry::new());
    for name in ["alpha", "beta", "gamma"] {
        registry.open(name).set("k", Value::Int(1)).unwrap();
    }

    let handle = round_trip(registry);
    let foreign = imported(&handle);

    let mut groups = foreign.groups();
    groups.sort();
    assert_eq!(groups, vec!["alpha", "beta", "gamma"]);
    assert!(foreign.has_group("beta"));
    assert!(!foreign.has_group("delta"));
}

/// `batch_end` releases the group, and the object can still be released
/// afterwards.
#[test]
fn ending_a_batch_releases_the_group_without_freeing_the_store() {
    let registry = Arc::new(MemoryRegistry::new());
    registry.open("g").set("k", Value::Int(7)).unwrap();

    let handle = round_trip(registry);
    let vtable = handle.get();
    let name = std::ffi::CString::new("g").unwrap();

    let store = (vtable.batch_start.unwrap())(recv(&handle), c(&name));
    let store = store.expect("a group opens");
    let kv = store.get();
    let key = std::ffi::CString::new("k").unwrap();

    assert_eq!((kv.get_int.unwrap())(recv(&store), c(&key)), 7);

    (kv.batch_end.unwrap())(recv(&store));
    assert_eq!(
        (kv.get_int.unwrap())(recv(&store), c(&key)),
        i64::MAX,
        "reading after batch_end gives the absent value, not a use-after-free"
    );

    // A leaked guard would block this.
    (kv.batch_restart.unwrap())(recv(&store));
    assert_eq!(
        (kv.get_int.unwrap())(recv(&store), c(&key)),
        7,
        "batch_restart re-opens the same group"
    );

    drop(store);
}

#[test]
fn dropping_the_store_without_batch_end_still_releases_the_group() {
    let registry = Arc::new(MemoryRegistry::new());
    registry.open("g").set("k", Value::Int(1)).unwrap();

    let handle = round_trip(registry);
    let vtable = handle.get();
    let name = std::ffi::CString::new("g").unwrap();

    for _ in 0..3 {
        let raw = (vtable.batch_start.unwrap())(recv(&handle), c(&name));
        let store = raw.unwrap();
        // Deliberately no `batch_end`.
        drop(store);
    }

    // Would block if the store above still held the group.
    let raw = (vtable.batch_start.unwrap())(recv(&handle), c(&name));
    let store = raw.unwrap();
    let kv = store.get();
    let key = std::ffi::CString::new("k").unwrap();
    assert_eq!((kv.get_int.unwrap())(recv(&store), c(&key)), 1);
}

#[test]
fn a_null_group_name_is_refused() {
    let registry = Arc::new(MemoryRegistry::new());
    let handle = round_trip(registry);
    let vtable = handle.get();

    let raw = (vtable.batch_start.unwrap())(recv(&handle), None);
    assert!(raw.is_none(), "a null group name yields no store");
    assert!(!(vtable.has_group.unwrap())(recv(&handle), None));
}

/// The `void*` receiver is only used as a token, never dereferenced.
#[test]
fn a_new_group_reaches_an_observer_across_the_abi() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Seen(Mutex<Vec<String>>, AtomicUsize);

    impl pntos_api::GroupObserver for Seen {
        fn group_created(&self, group: &str) {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0.lock().unwrap().push(group.to_owned());
        }
    }

    let registry = Arc::new(MemoryRegistry::new());
    let handle = round_trip(registry.clone());
    let foreign = imported(&handle);

    let observer = Arc::new(Seen::default());
    assert!(
        foreign.on_new_group(observer.clone()).is_ok(),
        "the capability should be reported as present"
    );

    // Create the group in Rust and see it arrive through the bridge.
    registry.open("sensor").set("k", Value::Int(1)).unwrap();
    registry.open("nav").set("k", Value::Int(2)).unwrap();

    let seen = observer.0.lock().unwrap().clone();
    assert!(seen.contains(&"sensor".to_owned()), "{seen:?}");
    assert!(seen.contains(&"nav".to_owned()), "{seen:?}");
}

/// A watcher sees a key change, with the new value.
#[test]
fn a_changed_key_reaches_an_observer_across_the_abi() {
    #[derive(Default)]
    struct Seen(Mutex<Vec<(String, Value)>>);

    impl pntos_api::ValueObserver for Seen {
        fn value_changed(&self, key: &str, value: &Value) {
            self.0.lock().unwrap().push((key.to_owned(), value.clone()));
        }
    }

    let registry = Arc::new(MemoryRegistry::new());
    registry
        .open("receiver")
        .set("baud", Value::Int(9_600))
        .unwrap();

    let handle = round_trip(registry.clone());
    let foreign = imported(&handle);

    let observer = Arc::new(Seen::default());
    {
        let mut group = foreign.open("receiver");
        assert!(group.observe("baud", observer.clone()).is_ok());
    }

    // Change it from Rust.
    registry
        .open("receiver")
        .set("baud", Value::Int(460_800))
        .unwrap();

    let seen = observer.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].0, "baud");
    assert_eq!(
        seen[0].1,
        Value::Int(460_800),
        "the observer gets the new value"
    );
}

/// A callback after the observer is dropped finds nothing, and doesn't touch
/// a stale receiver.
#[test]
fn a_notification_after_the_observer_is_dropped_is_harmless() {
    struct Noisy;
    impl pntos_api::GroupObserver for Noisy {
        fn group_created(&self, _group: &str) {
            panic!("a dropped observer must never be called");
        }
    }

    let registry = Arc::new(MemoryRegistry::new());
    let handle = round_trip(registry.clone());
    let foreign = imported(&handle);

    {
        let observer: Arc<dyn pntos_api::GroupObserver> = Arc::new(Noisy);
        assert!(foreign.on_new_group(observer).is_ok());
        // Dropped here, while C still has the token.
    }

    // If the stale token still reached the observer, this would panic.
    registry.open("after").set("k", Value::Int(1)).unwrap();
    assert!(registry.has_group("after"));
}

/// The other direction: a C plugin watches a key in a Rust registry with
/// `request_notify`, then calls `remove_notify`.
#[test]
fn a_foreign_watcher_can_register_and_unregister() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static FIRED: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn on_change<'keys>(
        _receiver: Context<'_>,
        _group: Option<CStrRef<'_>>,
        _keys: Ptr<'keys, Option<CStrRef<'_>>>,
        num_keys: Len<'keys>,
        values: Option<ForeignRef<sys::PntosKeyValueStore>>,
    ) {
        FIRED.fetch_add(*num_keys.get(), Ordering::SeqCst);

        // Release it through the vtable, like a C plugin that ignores the
        // argument would.
        let values = values
            .expect("a store comes with the notification")
            .into_raw();
        unsafe {
            let memory = (*values.as_ptr()).memory.as_ptr();
            ((*memory).dec_ref.unwrap())(values.as_ptr().cast());
        }
    }

    let on_change: OnChange = on_change;

    let registry = Arc::new(MemoryRegistry::new());
    registry.open("g").set("k", Value::Int(1)).unwrap();

    let handle = round_trip(registry.clone());
    let vtable = handle.get();
    let group = std::ffi::CString::new("g").unwrap();
    let key = std::ffi::CString::new("k").unwrap();

    let raw = (vtable.batch_start.unwrap())(recv(&handle), c(&group));
    let store = raw.unwrap();
    let kv = store.get();

    // A C plugin's receiver. The store keeps it but never dereferences it.
    let receiver = || unsafe { Context::from_raw(std::ptr::without_provenance_mut(0xC0FFEE)) };
    assert!(
        (kv.request_notify.unwrap())(recv(&store), c(&key), receiver(), Some(on_change),),
        "the exported store should accept a watcher"
    );
    // The watch outlives the batch that registered it.
    (kv.batch_end.unwrap())(recv(&store));

    registry.open("g").set("k", Value::Int(2)).unwrap();
    assert_eq!(
        FIRED.load(Ordering::SeqCst),
        1,
        "the watcher should have fired"
    );

    // Unregister with the same three arguments, as the header requires.
    (kv.batch_restart.unwrap())(recv(&store));
    assert!((kv.remove_notify.unwrap())(
        recv(&store),
        c(&key),
        receiver(),
        Some(on_change)
    ));
    (kv.batch_end.unwrap())(recv(&store));

    registry.open("g").set("k", Value::Int(3)).unwrap();
    assert_eq!(
        FIRED.load(Ordering::SeqCst),
        1,
        "nothing more should arrive after remove_notify"
    );

    // An unregistered receiver is rejected.
    (kv.batch_restart.unwrap())(recv(&store));
    assert!(!(kv.remove_notify.unwrap())(
        recv(&store),
        c(&key),
        unsafe { Context::from_raw(std::ptr::without_provenance_mut(0xDEAD)) },
        Some(on_change),
    ));
    // So is an unwatched key.
    let other = std::ffi::CString::new("not-watched").unwrap();
    assert!(!(kv.remove_notify.unwrap())(
        recv(&store),
        c(&other),
        receiver(),
        Some(on_change)
    ));
    drop(store);
}

/// A C notification outlives the batch that registered it, which it wouldn't
/// if its `Arc` lived on the open group.
#[test]
fn a_notification_survives_the_batch_that_registered_it() {
    #[derive(Default)]
    struct Seen(Mutex<Vec<(String, Value)>>);
    impl pntos_api::ValueObserver for Seen {
        fn value_changed(&self, key: &str, value: &Value) {
            self.0.lock().unwrap().push((key.to_owned(), value.clone()));
        }
    }

    let registry = Arc::new(MemoryRegistry::new());
    registry
        .open("receiver")
        .set("baud", Value::Int(9_600))
        .unwrap();

    let handle = round_trip(registry.clone());
    let foreign = imported(&handle);

    let observer = Arc::new(Seen::default());
    {
        let mut group = foreign.open("receiver");
        assert!(group.observe("baud", observer.clone()).is_ok());
        // End the batch.
    }

    for value in [460_800, 921_600] {
        registry
            .open("receiver")
            .set("baud", Value::Int(value))
            .unwrap();
    }

    let seen = observer.0.lock().unwrap().clone();
    assert_eq!(
        seen.len(),
        2,
        "both changes, after the batch closed: {seen:?}"
    );
    assert_eq!(seen[1].1, Value::Int(921_600));
}

/// Unregistering one watcher leaves the others. (`remove_observer` removes
/// them all, so `remove_notify` can't use it.)
#[test]
fn one_watcher_leaving_does_not_take_the_others() {
    #[derive(Default)]
    struct Seen(Mutex<usize>);
    impl pntos_api::ValueObserver for Seen {
        fn value_changed(&self, _key: &str, _value: &Value) {
            *self.0.lock().unwrap() += 1;
        }
    }

    let registry = Arc::new(MemoryRegistry::new());
    registry
        .open("receiver")
        .set("baud", Value::Int(9_600))
        .unwrap();

    let watching = Arc::new(Seen::default());
    let _ = registry.open("receiver").observe(
        "baud",
        watching.clone() as Arc<dyn pntos_api::ValueObserver>,
    );

    let handle = round_trip(registry.clone());
    let foreign = imported(&handle);
    let leaving = Arc::new(Seen::default());
    {
        let mut group = foreign.open("receiver");
        let _ = group.observe("baud", leaving.clone() as Arc<dyn pntos_api::ValueObserver>);
    }

    registry
        .open("receiver")
        .set("baud", Value::Int(115_200))
        .unwrap();
    assert_eq!(*watching.0.lock().unwrap(), 1);
    assert_eq!(*leaving.0.lock().unwrap(), 1);

    drop(leaving);
    registry
        .open("receiver")
        .set("baud", Value::Int(230_400))
        .unwrap();

    assert_eq!(
        *watching.0.lock().unwrap(),
        2,
        "the interface should still be watching after the other left"
    );
}

/// The callee releases the store it's given with a notification, through the
/// C vtable, like a correct C callback.
#[test]
fn a_notification_hands_its_store_to_the_callback() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEEN: AtomicUsize = AtomicUsize::new(0);
    static REFS_AT_CALLBACK: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn callback<'keys>(
        _receiver: Context<'_>,
        _group: Option<CStrRef<'_>>,
        _keys: Ptr<'keys, Option<CStrRef<'_>>>,
        num_keys: Len<'keys>,
        values: Option<ForeignRef<sys::PntosKeyValueStore>>,
    ) {
        SEEN.fetch_add(*num_keys.get(), Ordering::SeqCst);

        // `foo->memory->dec_ref(foo)`, passing the object itself.
        let values = values
            .expect("a store comes with the notification")
            .into_raw()
            .as_ptr();
        let memory = unsafe { (*values).memory.as_ptr() };
        let count = unsafe { ((*memory).num_refs.unwrap())(values.cast()) };
        REFS_AT_CALLBACK.store(count, Ordering::SeqCst);

        unsafe { ((*memory).dec_ref.unwrap())(values.cast()) };
    }

    let registry = Arc::new(MemoryRegistry::new());
    registry
        .open("receiver")
        .set("baud", Value::Int(9_600))
        .unwrap();

    let handle = round_trip(registry.clone());
    let exported = handle.get();

    let group = std::ffi::CString::new("receiver").unwrap();
    let key = std::ffi::CString::new("baud").unwrap();

    let store = (exported.batch_start.unwrap())(recv(&handle), c(&group)).expect("a group opens");
    let registered = {
        (store.get().request_notify.unwrap())(
            recv(&store),
            c(&key),
            unsafe { Context::from_raw(std::ptr::null_mut()) },
            Some(callback),
        )
    };
    assert!(registered, "the export side should accept a named key");

    // The registration outlives the batch.
    drop(store);

    registry
        .open("receiver")
        .set("baud", Value::Int(460_800))
        .unwrap();

    assert_eq!(
        SEEN.load(Ordering::SeqCst),
        1,
        "the callback should have run"
    );
    assert_eq!(
        REFS_AT_CALLBACK.load(Ordering::SeqCst),
        1,
        "the callee should get exactly one reference. More means the caller \
         kept one it should have handed over, and fewer means it released one \
         it had already given away"
    );
}

// `set_raw` and `get_raw` with a NULL key work on the whole group. Neither
// can report a no-op (`set_raw` is `void`, and `get_raw` uses NULL for a
// missing key), so these tests check the effect.

/// Open a group on an exported registry. Dropping the result ends the batch.
fn batch(
    handle: &ForeignRef<sys::PntosRegistry>,
    group: &str,
) -> ForeignRef<sys::PntosKeyValueStore> {
    let vtable = handle.get();
    let name = std::ffi::CString::new(group).unwrap();
    let raw = (vtable.batch_start.unwrap())(recv(handle), c(&name));
    raw.unwrap()
}

/// Read a `PntosByteArray` and release it.
fn take_bytes(at: Option<ForeignRef<sys::PntosByteArray>>) -> Option<Vec<u8>> {
    at.map(|a| a.bytes().unwrap_or_default().to_vec())
}

/// `set_raw(NULL, ...)` writes every key in the INI body.
#[test]
fn a_null_key_set_raw_loads_the_whole_group() {
    let registry = Arc::new(MemoryRegistry::new());
    let handle = round_trip(registry.clone());

    let body = b"; a receiver, configured in bulk\n\
                 [ignored]\n\
                 baud = 460800\n\
                 device = \"/dev/ttyUSB0\"\n\
                 rate_hz = 10.0\n\
                 enabled = true\n\
                 gains = [1.5, 2.5]\n";

    {
        let store = batch(&handle, "receiver");
        let kv = store.get();
        lend(&body[..], |bytes, num_bytes| {
            (kv.set_raw.unwrap())(recv(&store), None, bytes, num_bytes)
        });
        (kv.batch_end.unwrap())(recv(&store));
    }

    let group = registry.open("receiver");
    assert_eq!(group.get("baud"), Some(Value::Int(460_800)));
    assert_eq!(
        group.get("device"),
        Some(Value::Str(String::from("/dev/ttyUSB0")))
    );
    assert_eq!(group.get("rate_hz"), Some(Value::Double(10.0)));
    assert_eq!(group.get("enabled"), Some(Value::Bool(true)));
    assert_eq!(group.get("gains"), Some(Value::DoubleArray(vec![1.5, 2.5])));
}

/// Section headers in a bulk body are ignored. Keys go to the open group.
#[test]
fn a_bulk_body_cannot_write_outside_its_group() {
    let registry = Arc::new(MemoryRegistry::new());
    let handle = round_trip(registry.clone());

    let body = b"[elsewhere]\nsecret = 1\n";
    {
        let store = batch(&handle, "mine");
        let kv = store.get();
        lend(&body[..], |bytes, num_bytes| {
            (kv.set_raw.unwrap())(recv(&store), None, bytes, num_bytes)
        });
        (kv.batch_end.unwrap())(recv(&store));
    }

    assert_eq!(
        registry.open("mine").get("secret"),
        Some(Value::Int(1)),
        "the key belongs to the group that was opened"
    );
    assert_eq!(
        registry.open("elsewhere").get("secret"),
        None,
        "the section header must not redirect the write"
    );
}

/// `get_raw(NULL)` returns the whole group, round-tripping what was written.
#[test]
fn a_null_key_get_raw_returns_the_whole_group() {
    let registry = Arc::new(MemoryRegistry::new());
    {
        let mut group = registry.open("receiver");
        group.set("baud", Value::Int(460_800)).unwrap();
        group.set("rate_hz", Value::Double(10.0)).unwrap();
        group
            .set("device", Value::Str(String::from("/dev/ttyUSB0")))
            .unwrap();
    }

    let handle = round_trip(registry.clone());
    let store = batch(&handle, "receiver");
    let kv = store.get();
    let bytes = take_bytes((kv.get_raw.unwrap())(recv(&store), None))
        .expect("the bulk form must not return NULL");
    (kv.batch_end.unwrap())(recv(&store));

    let text = String::from_utf8(bytes).expect("INI is text");
    assert!(text.contains("baud = 460800"), "got:\n{text}");
    assert!(text.contains("rate_hz = 10.0"), "got:\n{text}");
    assert!(text.contains("device = \"/dev/ttyUSB0\""), "got:\n{text}");

    // Feeding it to `set_raw` on a new registry recreates the group.
    let second = Arc::new(MemoryRegistry::new());
    let handle = round_trip(second.clone());
    {
        let store = batch(&handle, "receiver");
        let kv = store.get();
        lend(text.as_bytes(), |bytes, num_bytes| {
            (kv.set_raw.unwrap())(recv(&store), None, bytes, num_bytes)
        });
        (kv.batch_end.unwrap())(recv(&store));
    }
    let group = second.open("receiver");
    assert_eq!(group.get("baud"), Some(Value::Int(460_800)));
    assert_eq!(group.get("rate_hz"), Some(Value::Double(10.0)));
    assert_eq!(
        group.get("device"),
        Some(Value::Str(String::from("/dev/ttyUSB0")))
    );
}

/// Values INI can't represent show up as comments.
#[test]
fn a_value_ini_cannot_carry_is_named_in_the_dump() {
    let registry = Arc::new(MemoryRegistry::new());
    {
        let mut group = registry.open("mixed");
        group.set("baud", Value::Int(9600)).unwrap();
        group
            .set("cal", Value::Message(Arc::new(message())))
            .unwrap();
    }

    let handle = round_trip(registry.clone());
    let store = batch(&handle, "mixed");
    let kv = store.get();
    let bytes = take_bytes((kv.get_raw.unwrap())(recv(&store), None))
        .expect("the bulk form must not return NULL");
    (kv.batch_end.unwrap())(recv(&store));

    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("baud = 9600"), "got:\n{text}");
    assert!(
        text.contains("; cal =") && text.contains("message"),
        "the key must be named, as a comment, rather than dropped: got\n{text}"
    );
    // A parser skips the comment and reads the rest.
    assert_eq!(Value::from_ini("9600"), Value::Int(9600));
}

/// `get_raw` never returns NULL for a key that `has_key` reports.
#[test]
fn get_raw_answers_for_any_key_has_key_reports() {
    let registry = Arc::new(MemoryRegistry::new());
    {
        let mut group = registry.open("g");
        group.set("i", Value::Int(7)).unwrap();
        group.set("d", Value::Double(1.5)).unwrap();
        group.set("s", Value::Str(String::from("x"))).unwrap();
        group.set("b", Value::Bool(true)).unwrap();
        group
            .set(
                "raw",
                Value::Raw {
                    format: RawFormat::Unspecified,
                    data: vec![1, 2, 3],
                },
            )
            .unwrap();
    }

    let handle = round_trip(registry.clone());
    let store = batch(&handle, "g");
    let kv = store.get();

    for key in ["i", "d", "s", "b", "raw"] {
        let name = std::ffi::CString::new(key).unwrap();
        assert!(
            (kv.has_key.unwrap())(recv(&store), c(&name)),
            "`{key}` should be present"
        );
        let bytes = take_bytes((kv.get_raw.unwrap())(recv(&store), c(&name)));
        assert!(
            bytes.is_some(),
            "`get_raw` returned NULL for `{key}`, which `has_key` says is there"
        );
    }

    // Raw bytes come back as is.
    let name = std::ffi::CString::new("raw").unwrap();
    let bytes = take_bytes((kv.get_raw.unwrap())(recv(&store), c(&name)));
    assert_eq!(bytes, Some(vec![1, 2, 3]));

    // A genuinely missing key gets NULL.
    let missing = std::ffi::CString::new("nope").unwrap();
    assert!(
        take_bytes((kv.get_raw.unwrap())(recv(&store), c(&missing))).is_none(),
        "an absent key is the one case NULL is for"
    );

    (kv.batch_end.unwrap())(recv(&store));
}

/// `request_notify(NULL)` watches the whole group, including keys added
/// later.
#[test]
fn a_null_key_watch_covers_keys_that_do_not_exist_yet() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static FIRED: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn on_change<'keys>(
        _receiver: Context<'_>,
        _group: Option<CStrRef<'_>>,
        _keys: Ptr<'keys, Option<CStrRef<'_>>>,
        num_keys: Len<'keys>,
        values: Option<ForeignRef<sys::PntosKeyValueStore>>,
    ) {
        FIRED.fetch_add(*num_keys.get(), Ordering::SeqCst);
        // We're handed a reference to the store, so release it.
        let values = values
            .expect("a store comes with the notification")
            .into_raw();
        unsafe {
            let memory = (*values.as_ptr()).memory.as_ptr();
            ((*memory).dec_ref.unwrap())(values.as_ptr().cast());
        }
    }

    let registry = Arc::new(MemoryRegistry::new());
    // The group exists but is empty, as when one plugin watches before
    // another writes.
    registry.open("solution").set("_", Value::Int(0)).unwrap();

    let handle = round_trip(registry.clone());
    let store = batch(&handle, "solution");
    let kv = store.get();

    // A C plugin's receiver. The store keeps it but never dereferences it.
    let receiver = || unsafe { Context::from_raw(std::ptr::without_provenance_mut(0xBEEF)) };
    assert!(
        (kv.request_notify.unwrap())(recv(&store), None, receiver(), Some(on_change),),
        "a NULL key means the whole group, and must be accepted"
    );
    (kv.batch_end.unwrap())(recv(&store));

    // The key didn't exist when the watch started.
    registry
        .open("solution")
        .set("latitude", Value::Double(-0.5576))
        .unwrap();
    registry
        .open("solution")
        .set("longitude", Value::Double(2.0221))
        .unwrap();

    assert_eq!(
        FIRED.load(Ordering::SeqCst),
        2,
        "both new keys should have reached the group watcher"
    );

    // Changes in other groups aren't reported.
    registry
        .open("other")
        .set("latitude", Value::Int(1))
        .unwrap();
    assert_eq!(
        FIRED.load(Ordering::SeqCst),
        2,
        "a group watch is scoped to its group"
    );
}

/// `remove_notify(NULL, ...)` ends a whole-group watch.
#[test]
fn a_group_watch_can_be_withdrawn() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static FIRED: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn on_change<'keys>(
        _receiver: Context<'_>,
        _group: Option<CStrRef<'_>>,
        _keys: Ptr<'keys, Option<CStrRef<'_>>>,
        num_keys: Len<'keys>,
        values: Option<ForeignRef<sys::PntosKeyValueStore>>,
    ) {
        FIRED.fetch_add(*num_keys.get(), Ordering::SeqCst);
        let values = values
            .expect("a store comes with the notification")
            .into_raw();
        unsafe {
            let memory = (*values.as_ptr()).memory.as_ptr();
            ((*memory).dec_ref.unwrap())(values.as_ptr().cast());
        }
    }

    let on_change: OnChange = on_change;

    let registry = Arc::new(MemoryRegistry::new());
    registry.open("g").set("_", Value::Int(0)).unwrap();

    let handle = round_trip(registry.clone());
    let store = batch(&handle, "g");
    let kv = store.get();
    // A C plugin's receiver. The store keeps it but never dereferences it.
    let receiver = || unsafe { Context::from_raw(std::ptr::without_provenance_mut(0xFEED)) };

    assert!((kv.request_notify.unwrap())(
        recv(&store),
        None,
        receiver(),
        Some(on_change)
    ));
    registry.open("g").set("k", Value::Int(1)).unwrap();
    assert_eq!(FIRED.load(Ordering::SeqCst), 1);

    assert!(
        (kv.remove_notify.unwrap())(recv(&store), None, receiver(), Some(on_change),),
        "the group watch should be found and removed"
    );
    (kv.batch_end.unwrap())(recv(&store));

    registry.open("g").set("k", Value::Int(2)).unwrap();
    assert_eq!(
        FIRED.load(Ordering::SeqCst),
        1,
        "nothing should arrive after the watch was withdrawn"
    );
}

/// An exported store's `set_permanent` returns the setting after the call.
/// Uses the raw vtable, since a round trip would hide a mismatch.
#[test]
fn set_permanent_answers_c_with_the_resulting_state() {
    let registry = Arc::new(MemoryRegistry::new());
    let handle = round_trip(registry);
    let vtable = handle.get();
    let name = std::ffi::CString::new("receiver").unwrap();

    let store = (vtable.batch_start.unwrap())(recv(&handle), c(&name));
    let store = store.expect("a group opens");
    let kv = store.get();
    let set_permanent = kv.set_permanent.unwrap();

    assert!(
        set_permanent(recv(&store), true),
        "asked for permanence and this registry offers it, so it is now on"
    );
    assert!(
        !set_permanent(recv(&store), false),
        "persistence was turned off, so this should return `false`. Returning \
         `true` would flush at `batch_end` against the caller's wishes"
    );
}

/// A store that can't persist reports it in both directions.
#[test]
fn a_store_that_declines_permanence_is_not_read_as_having_turned_it_on() {
    let registry = Arc::new(MemoryRegistry::new());
    let handle = round_trip(registry.clone());
    let foreign = imported(&handle);

    let mut group = foreign.open("receiver");
    assert!(
        group.set_permanent(true).is_ok(),
        "this registry does support permanence"
    );
    assert!(
        group.set_permanent(false).is_ok(),
        "and turning it off is the call succeeding, not the store declining"
    );
}

/// An unknown `data_format` round-trips unchanged.
#[test]
fn an_unknown_data_format_crosses_back_as_itself() {
    const UNKNOWN: u32 = 7;

    struct Opaque(MemoryRegistry);
    struct OpaqueStore<'a>(Box<dyn pntos_api::KeyValueStore + 'a>);

    impl pntos_api::KeyValueStore for OpaqueStore<'_> {
        fn data_format(&self) -> RawFormat {
            RawFormat::Unrecognized(UNKNOWN)
        }
        fn keys(&self) -> Vec<String> {
            self.0.keys()
        }
        fn has_key(&self, key: &str) -> bool {
            self.0.has_key(key)
        }
        fn get(&self, key: &str) -> Option<Value> {
            self.0.get(key)
        }
        fn set(&mut self, key: &str, value: Value) -> pntos_api::Result<()> {
            self.0.set(key, value)
        }
        fn remove(&mut self, key: &str) -> bool {
            self.0.remove(key)
        }
        fn set_permanent(&mut self, permanent: bool) -> pntos_api::Result<()> {
            self.0.set_permanent(permanent)
        }
        fn observe(
            &mut self,
            key: &str,
            observer: Arc<dyn pntos_api::ValueObserver>,
        ) -> pntos_api::Result<()> {
            self.0.observe(key, observer)
        }
        fn remove_observer(&mut self, key: &str) -> bool {
            self.0.remove_observer(key)
        }
    }

    impl Registry for Opaque {
        fn open(&self, group: &str) -> Box<dyn pntos_api::KeyValueStore + '_> {
            Box::new(OpaqueStore(self.0.open(group)))
        }
        fn groups(&self) -> Vec<String> {
            self.0.groups()
        }
        fn has_group(&self, group: &str) -> bool {
            self.0.has_group(group)
        }
        fn on_new_group(
            &self,
            observer: Arc<dyn pntos_api::GroupObserver>,
        ) -> pntos_api::Result<()> {
            self.0.on_new_group(observer)
        }
    }

    // Out to C...
    let handle = round_trip(Arc::new(Opaque(MemoryRegistry::new())));
    let vtable = handle.get();
    let name = std::ffi::CString::new("receiver").unwrap();
    let store = (vtable.batch_start.unwrap())(recv(&handle), c(&name));
    let store = store.expect("a group opens");
    assert_eq!(
        store.get().data_format,
        UNKNOWN,
        "the store's own declaration should reach C unchanged"
    );

    // ...and back.
    let foreign = imported(&handle);
    assert_eq!(
        foreign.open("receiver").data_format(),
        RawFormat::Unrecognized(UNKNOWN),
        "and back, rather than flattening to Unspecified on the way through"
    );
}

/// The exported store reports the Rust store's format, which C uses to parse
/// `get_raw`.
#[test]
fn a_store_declares_its_own_raw_format() {
    /// A registry whose stores contain values INI can't represent.
    struct Opaque(MemoryRegistry);

    struct OpaqueStore<'a>(Box<dyn pntos_api::KeyValueStore + 'a>);

    impl pntos_api::KeyValueStore for OpaqueStore<'_> {
        fn data_format(&self) -> RawFormat {
            RawFormat::Unspecified
        }
        fn keys(&self) -> Vec<String> {
            self.0.keys()
        }
        fn has_key(&self, key: &str) -> bool {
            self.0.has_key(key)
        }
        fn get(&self, key: &str) -> Option<Value> {
            self.0.get(key)
        }
        fn set(&mut self, key: &str, value: Value) -> pntos_api::Result<()> {
            self.0.set(key, value)
        }
        fn remove(&mut self, key: &str) -> bool {
            self.0.remove(key)
        }
        fn set_permanent(&mut self, permanent: bool) -> pntos_api::Result<()> {
            self.0.set_permanent(permanent)
        }
        fn observe(
            &mut self,
            key: &str,
            observer: Arc<dyn pntos_api::ValueObserver>,
        ) -> pntos_api::Result<()> {
            self.0.observe(key, observer)
        }
        fn remove_observer(&mut self, key: &str) -> bool {
            self.0.remove_observer(key)
        }
    }

    impl Registry for Opaque {
        fn open(&self, group: &str) -> Box<dyn pntos_api::KeyValueStore + '_> {
            Box::new(OpaqueStore(self.0.open(group)))
        }
        fn groups(&self) -> Vec<String> {
            self.0.groups()
        }
        fn has_group(&self, group: &str) -> bool {
            self.0.has_group(group)
        }
        fn on_new_group(
            &self,
            observer: Arc<dyn pntos_api::GroupObserver>,
        ) -> pntos_api::Result<()> {
            self.0.on_new_group(observer)
        }
    }

    let declared = |registry: Arc<dyn Registry>| {
        let exported = export_registry(registry);
        let store = exported.batch_start("g").unwrap().unwrap();
        let format = store.data_format();
        store.batch_end().unwrap();
        format
    };

    assert_eq!(
        declared(Arc::new(MemoryRegistry::new())),
        sys::PntosKeyValueStoreDataFormat::PNTOS_KV_STORE_INI,
        "the default is INI, which is what every store in this workspace means"
    );
    assert_eq!(
        declared(Arc::new(Opaque(MemoryRegistry::new()))),
        sys::PntosKeyValueStoreDataFormat::PNTOS_KV_STORE_UNSPECIFIED,
        "a store that declines INI must reach C as declining it"
    );
}

/// A wrapper of a C registry exports as the same registry.
#[test]
fn a_registry_passed_on_exports_as_the_same_c_registry() {
    let exported = export_registry(Arc::new(MemoryRegistry::new()));
    let wrapper = pntos_abi::ForeignRegistry::new(exported.clone());
    let again = export_registry(Arc::new(wrapper));
    assert_eq!(again.as_ptr(), exported.as_ptr());
}
