//! Registering Rust observers with C, and routing callbacks back to them.
//!
//! C keeps the receiver but never dereferences it, so we use it as a token:
//! each observer gets an integer key in a table, sent to C as a pointer with
//! no provenance ([`core::ptr::without_provenance_mut`]).
//!
//! Value observers are held weakly, so a late callback for a dropped observer
//! finds nothing. Group observers are held strongly, since there is no way to
//! remove one.

use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::ffi::c_void;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use pntos_api::{GroupObserver, KeyValueStore, Value, ValueObserver};

use crate::boundary::{CStrRef, CStrings, c_string, contain, lossy};
use crate::import::ForeignStore;
use crate::layout::{self, Context, Len, Ptr};
use crate::{BridgeError, ForeignRef, sys};

/// The `void* receiver` given to C. Deliberately just an integer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Token(usize);

impl Token {
    /// As the `void*` C passes back.
    pub fn as_receiver(self) -> *mut c_void {
        // No provenance: there's nothing to point at.
        core::ptr::without_provenance_mut(self.0)
    }

    /// The token from a callback's receiver. Only the address is used, so a
    /// bad pointer is harmless.
    pub fn from_receiver(receiver: *mut c_void) -> Self {
        Self(receiver.addr())
    }
}

/// `request_notify` registrations made through one C registry, shared by
/// its groups. Each records its group and key, since `remove_notify` matches
/// on both.
pub(crate) type Registrations = Arc<Mutex<Vec<(String, Option<String>, Token)>>>;

/// A new token. Never reused, so a late callback can't reach a different
/// observer.
fn next_token() -> Token {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    Token(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Group observers by token, held strongly.
static GROUPS: Mutex<BTreeMap<usize, Arc<dyn GroupObserver>>> = Mutex::new(BTreeMap::new());

/// A value observer, held weakly, and the registrations of the registry it
/// was registered through.
struct Watch {
    observer: Weak<dyn ValueObserver>,
    registered: Registrations,
}

/// Value observers by token.
static VALUES: Mutex<BTreeMap<usize, Watch>> = Mutex::new(BTreeMap::new());

fn insert_group(observer: &Arc<dyn GroupObserver>) -> Token {
    let token = next_token();
    if let Ok(mut groups) = GROUPS.lock() {
        groups.insert(token.0, Arc::clone(observer));
    }
    token
}

fn remove_group(token: Token) -> bool {
    GROUPS
        .lock()
        .is_ok_and(|mut groups| groups.remove(&token.0).is_some())
}

fn insert_value(observer: &Arc<dyn ValueObserver>, registered: &Registrations) -> Token {
    let token = next_token();
    if let Ok(mut values) = VALUES.lock() {
        values.insert(
            token.0,
            Watch {
                observer: Arc::downgrade(observer),
                registered: Arc::clone(registered),
            },
        );
        // Prune dead entries while we hold the lock.
        values.retain(|_, watch| watch.observer.strong_count() > 0);
    }
    token
}

fn remove_value(token: Token) -> bool {
    VALUES
        .lock()
        .is_ok_and(|mut values| values.remove(&token.0).is_some())
}

/// The group observer for a callback's receiver.
pub fn group_observer(receiver: *mut c_void) -> Option<Arc<dyn GroupObserver>> {
    GROUPS
        .lock()
        .ok()?
        .get(&Token::from_receiver(receiver).0)
        .cloned()
}

/// The value observer for a callback's receiver, if still alive.
#[cfg(test)]
fn value_observer(receiver: *mut c_void) -> Option<Arc<dyn ValueObserver>> {
    watched(receiver).map(|(observer, _)| observer)
}

/// The value observer for a callback's receiver, if still alive, and the
/// registrations of its registry.
fn watched(receiver: *mut c_void) -> Option<(Arc<dyn ValueObserver>, Registrations)> {
    let values = VALUES.lock().ok()?;
    let watch = values.get(&Token::from_receiver(receiver).0)?;
    Some((watch.observer.upgrade()?, Arc::clone(&watch.registered)))
}

/// A group callback function.
pub type GroupFn<'r> = extern "C" fn(receiver: Context<'r>, new_group: Option<CStrRef<'_>>);

/// A value callback function.
pub type ValueFn<'r> = for<'keys> extern "C" fn(
    receiver: Context<'r>,
    modified_group: Option<CStrRef<'_>>,
    modified_keys: Ptr<'keys, Option<CStrRef<'_>>>,
    num_modified_keys: Len<'keys>,
    modified_values: Option<ForeignRef<sys::PntosKeyValueStore>>,
);

/// A `request_notify_new_group` callback with its receiver.
pub struct GroupCallback {
    receiver: *mut c_void,
    function: GroupFn<'static>,
}

/// A `request_notify` callback with its receiver.
pub struct ValueCallback {
    receiver: *mut c_void,
    function: ValueFn<'static>,
}

// SAFETY: these hold a C function pointer and a receiver that Rust never
// dereferences. `common.h` puts no limit on which thread a registry notifies
// from, so a C plugin that registers a callback has to accept calls from any
// thread.
unsafe impl Send for GroupCallback {}
// SAFETY: as above.
unsafe impl Sync for GroupCallback {}
// SAFETY: as above.
unsafe impl Send for ValueCallback {}
// SAFETY: as above.
unsafe impl Sync for ValueCallback {}

impl GroupCallback {
    /// The callback C passed with `receiver`, or `None` if null.
    pub fn new<'r>(receiver: Context<'r>, function: Option<GroupFn<'r>>) -> Option<Self> {
        Some(Self {
            receiver: receiver.as_ptr(),
            // SAFETY: the shared brand `'r` means the function came with
            // `receiver` in the same call, and `lend` only ever hands them
            // back together.
            function: unsafe { core::mem::transmute::<GroupFn<'r>, GroupFn<'static>>(function?) },
        })
    }

    /// The callback for a Rust observer, whose receiver is a token that
    /// `group_created` never dereferences.
    fn token(token: Token) -> Self {
        Self {
            receiver: token.as_receiver(),
            function: GROUP_CREATED,
        }
    }

    /// Call `f` with the receiver and its function, sharing a brand.
    pub fn lend<R>(&self, f: impl for<'r> FnOnce(Context<'r>, GroupFn<'r>) -> R) -> R {
        // SAFETY: `new` and `token` always pair a receiver with its function.
        let receiver = unsafe { Context::from_raw(self.receiver) };
        // SAFETY: as above.
        f(receiver, unsafe {
            core::mem::transmute::<GroupFn<'static>, GroupFn<'_>>(self.function)
        })
    }

    /// Notify C that `group` was added.
    pub(crate) fn call(&self, group: &str) -> Result<(), BridgeError> {
        let group = c_string(group, "new_group")?;
        self.lend(|receiver, function| function(receiver, Some(CStrRef::new(&group))));
        Ok(())
    }
}

impl ValueCallback {
    /// Like [`GroupCallback::new`].
    pub fn new<'r>(receiver: Context<'r>, function: Option<ValueFn<'r>>) -> Option<Self> {
        Some(Self {
            receiver: receiver.as_ptr(),
            // SAFETY: as in `GroupCallback::new`.
            function: unsafe { core::mem::transmute::<ValueFn<'r>, ValueFn<'static>>(function?) },
        })
    }

    /// Like [`GroupCallback::token`].
    fn token(token: Token) -> Self {
        Self {
            receiver: token.as_receiver(),
            function: VALUE_CHANGED,
        }
    }

    /// Like [`GroupCallback::lend`].
    pub fn lend<R>(&self, f: impl for<'r> FnOnce(Context<'r>, ValueFn<'r>) -> R) -> R {
        // SAFETY: as in `GroupCallback::lend`.
        let receiver = unsafe { Context::from_raw(self.receiver) };
        // SAFETY: as above.
        f(receiver, unsafe {
            core::mem::transmute::<ValueFn<'static>, ValueFn<'_>>(self.function)
        })
    }

    /// The receiver's address, which `remove_notify` matches on.
    pub(crate) fn receiver_addr(&self) -> usize {
        self.receiver.addr()
    }

    /// The function's address, which `remove_notify` matches on.
    pub(crate) fn function_addr(&self) -> usize {
        self.function as usize
    }

    /// Tell C that `keys` changed in `group`, handing it a reference to
    /// `values`.
    pub(crate) fn call(
        &self,
        group: &str,
        keys: &[&str],
        values: Option<ForeignRef<sys::PntosKeyValueStore>>,
    ) -> Result<(), BridgeError> {
        let group = c_string(group, "modified_group")?;
        let keys = CStrings::new(keys.iter().map(Some), "modified_keys")?;
        self.lend(|receiver, function| {
            layout::lend(keys.params(), |keys, num_keys| {
                function(receiver, Some(CStrRef::new(&group)), keys, num_keys, values);
            });
        });
        Ok(())
    }
}

/// Watch `registry` for new groups. `Ok(false)` if it declined. The observer
/// is held for the life of the process, since C has no way to remove it.
pub(crate) fn watch_group(
    registry: &ForeignRef<sys::PntosRegistry>,
    observer: &Arc<dyn GroupObserver>,
) -> Result<bool, BridgeError> {
    let token = insert_group(observer);
    let out = registry.request_notify_new_group(&GroupCallback::token(token));
    if out != Ok(true) {
        remove_group(token);
    }
    out
}

/// Watch `key` in `store`, or every key with `None`, and record it in
/// `registered`. `Ok(false)` if it declined.
pub(crate) fn watch_value(
    store: &ForeignRef<sys::PntosKeyValueStore>,
    group: &str,
    key: Option<&str>,
    observer: &Arc<dyn ValueObserver>,
    registered: &Registrations,
) -> Result<bool, BridgeError> {
    let token = insert_value(observer, registered);
    let out = store.request_notify(key, &ValueCallback::token(token));
    match out {
        Ok(true) => {
            if let Ok(mut live) = registered.lock() {
                live.push((String::from(group), key.map(String::from), token));
            }
        }
        _ => {
            remove_value(token);
        }
    }
    out
}

/// Undo [`watch_value`]. `Ok(false)` if there was nothing to remove.
pub(crate) fn unwatch_value(
    store: &ForeignRef<sys::PntosKeyValueStore>,
    key: Option<&str>,
    token: Token,
) -> Result<bool, BridgeError> {
    let out = store.remove_notify(key, &ValueCallback::token(token));
    remove_value(token);
    out
}

/// The callbacks as single function pointers. `remove_notify` matches on the
/// address, and each use of a function item may get a new one.
static GROUP_CREATED: GroupFn<'static> = group_created;
static VALUE_CHANGED: ValueFn<'static> = value_changed;

/// Called by C when a group is added to a [`watch_group`] registry.
extern "C" fn group_created(receiver: Context<'_>, group: Option<CStrRef<'_>>) {
    let Some(observer) = group_observer(receiver.as_ptr()) else {
        return;
    };
    let Some(group) = group else {
        return;
    };
    let group = lossy(group.as_c_str());
    contain((), || observer.group_created(&group));
}

/// Called by C when keys change in a [`watch_value`] store.
extern "C" fn value_changed<'keys>(
    receiver: Context<'_>,
    group: Option<CStrRef<'_>>,
    keys: Ptr<'keys, Option<CStrRef<'_>>>,
    num_keys: Len<'keys>,
    values: Option<ForeignRef<sys::PntosKeyValueStore>>,
) {
    let Some((observer, registered)) = watched(receiver.as_ptr()) else {
        return;
    };
    let group = group.map(|g| lossy(g.as_c_str())).unwrap_or_default();
    // The header doesn't allow writing through this store. Observers
    // registered through it are recorded with the registry's others.
    let store = values.map(|s| ForeignStore::notified(s, group, registered));
    let Ok(keys) = layout::slice(keys, &num_keys) else {
        return;
    };
    contain((), || {
        // No value: removed, or the store declined.
        let changes: Vec<(String, Value)> = keys
            .iter()
            .flatten()
            .map(|k| lossy(k.as_c_str()))
            .filter_map(|key| {
                let value = store.as_ref()?.get(&key)?;
                Some((key, value))
            })
            .collect();
        if !changes.is_empty() {
            observer.values_changed(&changes);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Counting(AtomicUsize);

    impl GroupObserver for Counting {
        fn group_created(&self, _group: &str) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl ValueObserver for Counting {
        fn value_changed(&self, _key: &str, _value: &Value) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn insert(observer: &Arc<dyn ValueObserver>) -> Token {
        insert_value(observer, &Registrations::default())
    }

    #[test]
    fn a_token_survives_the_round_trip_through_a_void_pointer() {
        let observer: Arc<dyn ValueObserver> = Arc::new(Counting::default());
        let token = insert(&observer);

        let back = value_observer(token.as_receiver()).expect("still alive");
        assert_eq!(
            Arc::as_ptr(&observer) as *const (),
            Arc::as_ptr(&back) as *const (),
            "the token should name the observer it was taken for"
        );
    }

    /// A callback after the observer is dropped finds nothing.
    #[test]
    fn a_token_outliving_its_observer_resolves_to_nothing() {
        let receiver = {
            let observer: Arc<dyn ValueObserver> = Arc::new(Counting::default());
            insert(&observer).as_receiver()
        };

        assert!(
            value_observer(receiver).is_none(),
            "a stale receiver must not resolve to anything"
        );
    }

    /// Tokens aren't reused, so a late callback can't reach a newer observer.
    #[test]
    fn a_token_is_never_reused() {
        let first = {
            let observer: Arc<dyn ValueObserver> = Arc::new(Counting::default());
            insert(&observer)
        };
        let second_observer: Arc<dyn ValueObserver> = Arc::new(Counting::default());
        let second = insert(&second_observer);

        assert_ne!(first, second);
        assert!(value_observer(first.as_receiver()).is_none());
        assert!(value_observer(second.as_receiver()).is_some());
    }

    #[test]
    fn a_value_observer_can_be_forgotten() {
        let observer: Arc<dyn ValueObserver> = Arc::new(Counting::default());
        let token = insert(&observer);
        assert!(value_observer(token.as_receiver()).is_some());

        assert!(remove_value(token));
        assert!(value_observer(token.as_receiver()).is_none());
        assert!(!remove_value(token), "forgetting twice is not an error");
    }

    /// There's no way to remove a group observer, so it is held strongly: a
    /// caller that passes `Arc::new(observer)` still gets called.
    #[test]
    fn a_group_observer_is_held_strongly() {
        let counting = Arc::new(Counting::default());
        let token = insert_group(&(Arc::clone(&counting) as Arc<dyn GroupObserver>));
        group_observer(token.as_receiver())
            .expect("held by the table")
            .group_created("g");
        assert_eq!(counting.0.load(Ordering::SeqCst), 1);
        assert!(remove_group(token));
    }

    /// Group and value tokens are separate, even though C sees both as a
    /// bare `void*`.
    #[test]
    fn group_and_value_tokens_do_not_collide() {
        let group: Arc<dyn GroupObserver> = Arc::new(Counting::default());
        let value: Arc<dyn ValueObserver> = Arc::new(Counting::default());
        let g = insert_group(&group);
        let v = insert(&value);

        assert!(group_observer(g.as_receiver()).is_some());
        assert!(value_observer(g.as_receiver()).is_none());
        assert!(value_observer(v.as_receiver()).is_some());
        assert!(group_observer(v.as_receiver()).is_none());
        remove_group(g);
    }
}
