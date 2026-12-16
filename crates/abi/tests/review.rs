//! Regression tests for the second review: registry semantics from
//! `common.h`, the plugin loader function, and Rust objects that come back
//! from C as themselves.

use std::ffi::{CStr, CString};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pntos_abi::layout::{Context, Len, Ptr};
use pntos_abi::{
    BridgeError, CStrRef, ExportedPlugin, ForeignRef, Managed, Receiver, export_any,
    export_mediator, export_message, export_registry, import_mediator, import_message,
    import_registry, sys, wrap,
};
use pntos_api::{
    AnyPlugin, CommonPluginType, KeyValueStore, MarkerMessage, Mediator, Plugin, PluginContext,
    PluginId, PluginKind, PluginType, PntosMessage, Registry, TransportPlugin, Value,
    ValueObserver,
};
use pntos_test_support::{MemoryRegistry, Recorder};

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

fn cstring(text: &str) -> CString {
    CString::new(text).unwrap()
}

/// Open `group` of `handle` as C does.
fn batch(
    handle: &ForeignRef<sys::PntosRegistry>,
    group: &str,
) -> ForeignRef<sys::PntosKeyValueStore> {
    let group = cstring(group);
    (handle.get().batch_start.unwrap())(recv(handle), c(&group)).unwrap()
}

struct Transport(PluginId);

impl Plugin for Transport {
    fn id(&self) -> &PluginId {
        &self.0
    }
    fn init(&self, _: PluginContext) -> pntos_api::Result<()> {
        Ok(())
    }
    fn shutdown(&self) {}
}

impl TransportPlugin for Transport {
    fn start_listening(&self) -> pntos_api::Result<()> {
        Ok(())
    }
    fn stop_listening(&self) {}
    fn broadcast(&self, _: Arc<PntosMessage>, _: Option<&str>) -> pntos_api::Result<()> {
        Ok(())
    }
}

impl AnyPlugin for Transport {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Transport(self)
    }
}

/// A plugin exported as a bare `PntosCommonPlugin` with any type value.
struct Common(PluginId, CommonPluginType);

impl Plugin for Common {
    fn id(&self) -> &PluginId {
        &self.0
    }
    fn init(&self, _: PluginContext) -> pntos_api::Result<()> {
        Ok(())
    }
    fn shutdown(&self) {}
}

impl AnyPlugin for Common {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Common(self.1)
    }
}

/// C would read a bare `PntosCommonPlugin` tagged as a transport as a
/// `PntosTransportPlugin`, and call its memory vtable as `start_listening`.
#[test]
fn a_common_plugin_cannot_claim_a_type_with_its_own_struct() {
    let transport = sys::PntosPluginTypes::PNTOS_TRANSPORT_PLUGIN;
    let plugin = Arc::new(Common(
        PluginId::new(PluginType::Unrecognized(transport), "fake"),
        CommonPluginType::Unrecognized(transport),
    ));
    assert_eq!(
        export_any(plugin).err(),
        Some(BridgeError::UnsupportedPluginKind)
    );

    let newer = Arc::new(Common(
        PluginId::new(PluginType::Unrecognized(1000), "newer"),
        CommonPluginType::Unrecognized(1000),
    ));
    let exported = export_any(newer).expect("an unknown type still exports");
    assert_eq!(exported.as_common().plugin_type(), 1000);
}

fn failing_factory() -> Result<Vec<ExportedPlugin>, BridgeError> {
    Err(BridgeError::NullMessage)
}

fn panicking_factory() -> Result<Vec<ExportedPlugin>, BridgeError> {
    panic!("the plugin factory panicked")
}

/// `loader.h` doesn't allow a NULL array, and a panic mustn't unwind into C.
#[test]
fn a_failing_or_panicking_factory_gives_an_empty_array() {
    for factory in [failing_factory as fn() -> _, panicking_factory] {
        let array = pntos_abi::__load_plugins("review", factory);
        let array = NonNull::new(array).expect("never NULL");
        // SAFETY: the loader function hands over one reference.
        let array = unsafe { ForeignRef::from_owned(array) };
        assert_eq!(array.plugins().map(|p| p.len()), Some(0));
    }
}

/// Counts C callbacks and the keys in each.
static CALLS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

fn record(receiver: Context<'_>, num_keys: usize) {
    CALLS
        .lock()
        .unwrap()
        .push((receiver.as_ptr().addr(), num_keys));
}

extern "C" fn first<'keys>(
    receiver: Context<'_>,
    _group: Option<CStrRef<'_>>,
    _keys: Ptr<'keys, Option<CStrRef<'_>>>,
    num_keys: Len<'keys>,
    _values: Option<ForeignRef<sys::PntosKeyValueStore>>,
) {
    record(receiver, *num_keys.get());
}

extern "C" fn second<'keys>(
    receiver: Context<'_>,
    _group: Option<CStrRef<'_>>,
    _keys: Ptr<'keys, Option<CStrRef<'_>>>,
    num_keys: Len<'keys>,
    _values: Option<ForeignRef<sys::PntosKeyValueStore>>,
) {
    record(receiver, *num_keys.get() + 1000);
}

fn calls_for(receiver: usize) -> Vec<usize> {
    CALLS
        .lock()
        .unwrap()
        .iter()
        .filter(|(r, _)| *r == receiver)
        .map(|(_, n)| *n)
        .collect()
}

fn token(n: usize) -> Context<'static> {
    // SAFETY: the store never dereferences a receiver.
    unsafe { Context::from_raw(std::ptr::without_provenance_mut(n)) }
}

/// A registry with a strong reference to every observer, as the trait
/// allows.
#[derive(Default)]
struct Strong {
    inner: MemoryRegistry,
    held: Arc<Mutex<Vec<Arc<dyn ValueObserver>>>>,
}

struct StrongStore<'a> {
    inner: Box<dyn KeyValueStore + 'a>,
    held: Arc<Mutex<Vec<Arc<dyn ValueObserver>>>>,
}

impl KeyValueStore for StrongStore<'_> {
    fn keys(&self) -> Vec<String> {
        self.inner.keys()
    }
    fn has_key(&self, key: &str) -> bool {
        self.inner.has_key(key)
    }
    fn get(&self, key: &str) -> Option<Value> {
        self.inner.get(key)
    }
    fn set(&mut self, key: &str, value: Value) -> pntos_api::Result<()> {
        self.inner.set(key, value)
    }
    fn remove(&mut self, key: &str) -> bool {
        self.inner.remove(key)
    }
    fn set_permanent(&mut self, permanent: bool) -> pntos_api::Result<()> {
        self.inner.set_permanent(permanent)
    }
    fn observe(&mut self, key: &str, observer: Arc<dyn ValueObserver>) -> pntos_api::Result<()> {
        self.held.lock().unwrap().push(Arc::clone(&observer));
        self.inner.observe(key, observer)
    }
    fn remove_observer(&mut self, key: &str) -> bool {
        self.inner.remove_observer(key)
    }
}

impl Registry for Strong {
    fn open(&self, group: &str) -> Box<dyn KeyValueStore + '_> {
        Box::new(StrongStore {
            inner: self.inner.open(group),
            held: Arc::clone(&self.held),
        })
    }
    fn groups(&self) -> Vec<String> {
        self.inner.groups()
    }
    fn has_group(&self, group: &str) -> bool {
        self.inner.has_group(group)
    }
    fn on_new_group(&self, o: Arc<dyn pntos_api::GroupObserver>) -> pntos_api::Result<()> {
        self.inner.on_new_group(o)
    }
}

/// `remove_notify` matches the callback too, and a registry with strong
/// references to its observers calls C no more after it.
#[test]
fn remove_notify_matches_the_callback_and_silences_a_strong_registry() {
    let registry = Arc::new(Strong::default());
    let handle = export_registry(registry.clone());
    let store = batch(&handle, "g");
    let kv = store.get();
    let key = cstring("k");
    const RECEIVER: usize = 0x5EED;
    let first: OnChange = first;
    let second: OnChange = second;

    assert!((kv.request_notify.unwrap())(
        recv(&store),
        c(&key),
        token(RECEIVER),
        Some(first)
    ));
    assert!((kv.request_notify.unwrap())(
        recv(&store),
        c(&key),
        token(RECEIVER),
        Some(second)
    ));
    assert!(
        (kv.remove_notify.unwrap())(recv(&store), c(&key), token(RECEIVER), Some(first)),
        "the first callback was registered"
    );
    (kv.batch_end.unwrap())(recv(&store));

    registry.open("g").set("k", Value::Int(1)).unwrap();
    assert_eq!(
        calls_for(RECEIVER),
        vec![1001],
        "only the second callback is still registered"
    );

    (kv.batch_restart.unwrap())(recv(&store));
    assert!((kv.remove_notify.unwrap())(
        recv(&store),
        c(&key),
        token(RECEIVER),
        Some(second)
    ));
    (kv.batch_end.unwrap())(recv(&store));
    registry.open("g").set("k", Value::Int(2)).unwrap();
    assert_eq!(
        calls_for(RECEIVER),
        vec![1001],
        "the strong registry kept calling C"
    );
}

/// One callback per batch, with every key the batch changed.
#[test]
fn a_c_observer_gets_one_callback_per_batch() {
    let registry = Arc::new(MemoryRegistry::new());
    let handle = export_registry(registry.clone());
    let store = batch(&handle, "batched");
    const RECEIVER: usize = 0xBA7C;
    assert!((store.get().request_notify.unwrap())(
        recv(&store),
        None,
        token(RECEIVER),
        Some(first)
    ));
    (store.get().batch_end.unwrap())(recv(&store));

    {
        let mut group = registry.open("batched");
        group.set("a", Value::Int(1)).unwrap();
        group.set("b", Value::Int(2)).unwrap();
        group.set("c", Value::Int(3)).unwrap();
    }
    assert_eq!(calls_for(RECEIVER), vec![3]);
}

/// `set_message(key, NULL)` releases the stored message.
#[test]
fn setting_a_null_message_releases_the_stored_one() {
    let registry = Arc::new(MemoryRegistry::new());
    let handle = export_registry(registry.clone());
    let message =
        export_message(&PntosMessage::new(MarkerMessage { elapsed_nsec: 5 }, "m")).unwrap();
    let store = batch(&handle, "g");
    let key = cstring("m");
    let kv = store.get();

    (kv.set_message.unwrap())(recv(&store), c(&key), Some(message.clone()));
    (kv.batch_end.unwrap())(recv(&store));
    assert_eq!(message.ref_count(), Some(2), "the registry owns one");

    (kv.batch_restart.unwrap())(recv(&store));
    (kv.set_message.unwrap())(recv(&store), c(&key), None);
    (kv.batch_end.unwrap())(recv(&store));
    assert_eq!(message.ref_count(), Some(1), "the registry still owns it");
    assert!(!registry.open("g").has_key("m"));
}

/// One `set_raw` value is INI in an INI store, so it retains its type, and a
/// missing int reads as `INT64_MAX`.
#[test]
fn raw_values_and_missing_ints_follow_the_header() {
    let registry = Arc::new(MemoryRegistry::new());
    let handle = export_registry(registry.clone());
    let store = batch(&handle, "g");
    let kv = store.get();
    assert_eq!(
        kv.data_format,
        sys::PntosKeyValueStoreDataFormat::PNTOS_KV_STORE_INI
    );

    store.set_raw(Some("n"), b"42").unwrap();
    store.set_raw(Some("s"), b"\"0001\"").unwrap();
    assert_eq!(store.get_int("missing").unwrap(), i64::MAX);
    (kv.batch_end.unwrap())(recv(&store));

    let group = registry.open("g");
    assert_eq!(group.get("n"), Some(Value::Int(42)));
    assert_eq!(group.get("s"), Some(Value::Str(String::from("0001"))));
}

/// `;` and `#` inside quotes are part of the value.
#[test]
fn bulk_ini_keeps_comment_characters_inside_quotes() {
    let registry = Arc::new(MemoryRegistry::new());
    let handle = export_registry(registry.clone());
    let store = batch(&handle, "g");
    let text = "a = \"x;y\" ; comment\nb = '/pntos/#'\nc = O'Brien ; gone\nd = [\"p#q\", \"r\"]\n";
    store.set_raw(None, text.as_bytes()).unwrap();
    (store.get().batch_end.unwrap())(recv(&store));

    let group = registry.open("g");
    assert_eq!(group.get("a"), Some(Value::Str(String::from("x;y"))));
    assert_eq!(group.get("b"), Some(Value::Str(String::from("/pntos/#"))));
    assert_eq!(group.get("c"), Some(Value::Str(String::from("O'Brien"))));
    assert_eq!(
        group.get("d"),
        Some(Value::StrArray(vec![
            String::from("p#q"),
            String::from("r")
        ]))
    );
}

/// A Rust plugin that goes out to C and comes back is the same plugin, and
/// every reference taken on the way is released.
#[test]
fn a_plugin_comes_back_from_c_as_itself() {
    let plugin: Arc<dyn AnyPlugin> = Arc::new(Transport(PluginId::new(PluginType::Transport, "t")));
    let before = Arc::strong_count(&plugin);
    {
        let exported = export_any(Arc::clone(&plugin)).unwrap();
        let back = wrap(exported.as_common().clone()).expect("a known plugin");
        assert!(std::ptr::addr_eq(Arc::as_ptr(&back), Arc::as_ptr(&plugin)));
        assert_eq!(exported.as_common().ref_count(), Some(1));
    }
    assert_eq!(Arc::strong_count(&plugin), before);
}

#[test]
fn a_mediator_and_a_registry_come_back_from_c_as_themselves() {
    let mediator: Arc<dyn Mediator> = Arc::new(Recorder::new());
    let before = Arc::strong_count(&mediator);
    {
        let exported = export_mediator(Arc::clone(&mediator));
        let back = import_mediator(exported.as_foreign().clone());
        assert!(std::ptr::addr_eq(
            Arc::as_ptr(&back),
            Arc::as_ptr(&mediator)
        ));
        assert_eq!(exported.as_foreign().ref_count(), Some(1));
    }
    assert_eq!(Arc::strong_count(&mediator), before);

    let registry: Arc<dyn Registry> = Arc::new(MemoryRegistry::new());
    let before = Arc::strong_count(&registry);
    {
        let exported = export_registry(Arc::clone(&registry));
        let back = import_registry(exported.clone());
        assert!(std::ptr::addr_eq(
            Arc::as_ptr(&back),
            Arc::as_ptr(&registry)
        ));
        assert_eq!(exported.ref_count(), Some(1));
    }
    assert_eq!(Arc::strong_count(&registry), before);
}

/// A message C allocated is copied on export, since C may change or free it.
/// One of ours passes through.
#[test]
fn only_our_own_messages_pass_through() {
    static RELEASED: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn keep(_: *mut core::ffi::c_void) {}
    unsafe extern "C" fn release(_: *mut core::ffi::c_void) {
        RELEASED.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "C" fn untracked(_: *mut core::ffi::c_void) -> usize {
        0
    }
    static MEMORY: sys::PntosManagedMemory = sys::PntosManagedMemory {
        inc_ref: Some(keep),
        dec_ref: Some(release),
        num_refs: Some(untracked),
    };

    // A C-allocated message: the export of one of ours, copied into memory
    // with C's own vtable.
    let ours = export_message(&PntosMessage::new(MarkerMessage { elapsed_nsec: 9 }, "c")).unwrap();
    let mut copy = Box::new(unsafe { core::ptr::read(ours.as_ptr()) });
    // SAFETY: `memory` is the first field, and `MEMORY` is static.
    unsafe {
        core::ptr::from_mut(&mut *copy)
            .cast::<*const sys::PntosManagedMemory>()
            .write(&raw const MEMORY);
    }
    // SAFETY: `copy` is a live message with a valid vtable for this test.
    let theirs = unsafe { ForeignRef::from_owned(NonNull::from(&mut *copy)) };

    let imported = import_message(&theirs).unwrap();
    let again = export_message(&imported).unwrap();
    assert_ne!(again.as_ptr(), theirs.as_ptr(), "a C message is copied");

    let ours_back = export_message(&import_message(&ours).unwrap()).unwrap();
    assert_eq!(ours_back.as_ptr(), ours.as_ptr(), "ours passes through");

    drop(theirs);
    assert_eq!(RELEASED.load(Ordering::SeqCst), 1);
}
