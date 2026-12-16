//! An in-memory registry of groups of typed key-value pairs.
//!
//! Observers are notified after a batch is applied, so they can call back
//! into the registry.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

use crate::lock::Locked;
use pntos_api::{Error, GroupObserver, KeyValueStore, Registry, Result, Value, ValueObserver};
use std::sync::{Mutex, MutexGuard};

#[derive(Default)]
struct Group {
    values: BTreeMap<String, Value>,
    /// Weak, so dropping an observer unsubscribes it. The ABI's
    /// `remove_observer` removes every observer on a key, so this is the only
    /// way to remove just one. See [`KeyValueStore::observe`].
    observers: BTreeMap<String, Vec<Weak<dyn ValueObserver>>>,
    /// Observers of the whole group: `request_notify` with a NULL key.
    group_watchers: Vec<Weak<dyn ValueObserver>>,
    /// Whether the group should survive a restart. Nothing here is actually
    /// persisted.
    permanent: bool,
}

/// An in-memory registry.
///
/// Each group has its own lock: `registry.h` requires batches on different
/// groups to run concurrently.
#[derive(Default)]
pub struct MemoryRegistry {
    /// Never held while locking a group, so the locks can't deadlock.
    groups: Mutex<BTreeMap<String, Arc<Mutex<Group>>>>,
    group_observers: Mutex<Vec<Arc<dyn GroupObserver>>>,
}

impl MemoryRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether each group should survive a restart.
    pub fn is_permanent(&self, group: &str) -> bool {
        let found = self.groups.locked().get(group).map(Arc::clone);
        found.is_some_and(|g| g.locked().permanent)
    }

    /// Get or create a group. Returns `true` if it was created.
    fn find(&self, group: &str) -> (Arc<Mutex<Group>>, bool) {
        let mut groups = self.groups.locked();
        let created = !groups.contains_key(group);
        (
            Arc::clone(groups.entry(group.to_string()).or_default()),
            created,
        )
    }
}

impl Registry for MemoryRegistry {
    fn open(&self, group: &str) -> Box<dyn KeyValueStore + '_> {
        let (handle, created) = self.find(group);
        Box::new(MemoryStore {
            registry: self,
            group: handle,
            name: group.to_string(),
            created,
            changes: BTreeMap::new(),
        })
    }

    fn groups(&self) -> Vec<String> {
        // Only locks the map, so this doesn't wait for open batches.
        self.groups.locked().keys().cloned().collect()
    }

    fn has_group(&self, group: &str) -> bool {
        self.groups.locked().contains_key(group)
    }

    fn on_new_group(&self, observer: Arc<dyn GroupObserver>) -> Result<()> {
        self.group_observers.locked().push(observer);
        Ok(())
    }
}

/// The changes in one batch, as an observer gets them.
type Batch = Vec<(String, Value)>;

/// An open group: a batch of changes applied together on drop.
///
/// Reads through this store see its own writes. Other stores see the group as
/// it was when the batch started. If two batches touch the same key, the last
/// one dropped wins.
///
/// `observe` and `remove_observer` take effect immediately, outside the batch.
struct MemoryStore<'a> {
    registry: &'a MemoryRegistry,
    group: Arc<Mutex<Group>>,
    name: String,
    /// Whether `open` created the group, in which case the group observers
    /// are notified on drop.
    created: bool,
    /// Pending changes. `None` removes the key.
    changes: BTreeMap<String, Option<Value>>,
}

impl MemoryStore<'_> {
    fn locked(&self) -> MutexGuard<'_, Group> {
        self.group.locked()
    }
}

impl KeyValueStore for MemoryStore<'_> {
    fn keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.locked().values.keys().cloned().collect();
        for (key, change) in &self.changes {
            match change {
                Some(_) if !keys.contains(key) => keys.push(key.clone()),
                None => keys.retain(|k| k != key),
                _ => {}
            }
        }
        keys.sort();
        keys
    }

    fn has_key(&self, key: &str) -> bool {
        match self.changes.get(key) {
            Some(change) => change.is_some(),
            None => self.locked().values.contains_key(key),
        }
    }

    fn get(&self, key: &str) -> Option<Value> {
        match self.changes.get(key) {
            Some(change) => change.clone(),
            None => self.locked().values.get(key).cloned(),
        }
    }

    fn set(&mut self, key: &str, value: Value) -> Result<()> {
        self.changes.insert(key.to_string(), Some(value));
        Ok(())
    }

    fn remove(&mut self, key: &str) -> bool {
        let was_there = self.has_key(key);
        self.changes.insert(key.to_string(), None);
        was_there
    }

    fn set_permanent(&mut self, permanent: bool) -> Result<()> {
        self.locked().permanent = permanent;
        Ok(())
    }

    fn observe(&mut self, key: &str, observer: Arc<dyn ValueObserver>) -> Result<()> {
        let mut group = self.locked();
        let entry = group.observers.entry(key.to_string()).or_default();

        // Prune dead observers on each `observe` so the list doesn't grow.
        entry.retain(|observer| observer.strong_count() > 0);
        entry.push(Arc::downgrade(&observer));
        Ok(())
    }

    fn observe_group(&mut self, observer: Arc<dyn ValueObserver>) -> Result<()> {
        let mut group = self.locked();
        group.group_watchers.retain(|w| w.strong_count() > 0);
        group.group_watchers.push(Arc::downgrade(&observer));
        Ok(())
    }

    fn remove_observer(&mut self, key: &str) -> bool {
        self.locked().observers.remove(key).is_some()
    }

    fn remove_group_observer(&mut self) -> bool {
        let mut group = self.locked();
        let had = !group.group_watchers.is_empty();
        group.group_watchers.clear();
        had
    }
}

impl Drop for MemoryStore<'_> {
    fn drop(&mut self) {
        // Release the lock before notifying, since an observer may open the
        // registry again.
        // One batch per observer, as `values_changed` takes it.
        let mut value_notifications: Vec<(Arc<dyn ValueObserver>, Batch)> = Vec::new();
        let batch = core::mem::take(&mut self.changes);
        {
            let mut group = self.locked();
            for (key, change) in batch {
                let Some(value) = change else {
                    group.values.remove(&key);
                    continue;
                };
                group.values.insert(key.clone(), value.clone());

                // Group observers see every key.
                let watching = group
                    .observers
                    .get(&key)
                    .into_iter()
                    .flatten()
                    .chain(group.group_watchers.iter());
                for observer in watching.filter_map(Weak::upgrade) {
                    let found = value_notifications
                        .iter_mut()
                        .find(|(o, _)| Arc::ptr_eq(o, &observer));
                    let changes = match found {
                        Some((_, changes)) => changes,
                        None => {
                            value_notifications.push((observer, Vec::new()));
                            &mut value_notifications.last_mut().expect("just pushed").1
                        }
                    };
                    changes.push((key.clone(), value.clone()));
                }
            }
        }

        let group_notifications: Vec<Arc<dyn GroupObserver>> = if self.created {
            self.registry
                .group_observers
                .lock()
                .map(|o| o.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        for observer in group_notifications {
            observer.group_created(&self.name);
        }

        for (observer, changes) in value_notifications {
            observer.values_changed(&changes);
        }
    }
}

/// Fill `registry` from INI text.
///
/// Types are inferred: `true`/`false` is a bool, `42` an int, `4.2` a double,
/// `[1, 2, 3]` a double array, and anything else (or anything quoted) a
/// string.
pub fn seed_from_ini(registry: &dyn Registry, text: &str) -> Result<()> {
    let mut group = String::from("default");
    let mut pending: BTreeMap<String, Vec<(String, Value)>> = BTreeMap::new();

    for (n, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }

        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = section.trim().to_string();
            // An empty section still creates the group.
            pending.entry(group.clone()).or_default();
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            return Err(Error::Config(alloc::format!(
                "line {}: `{line}` is neither a section nor a key",
                n + 1
            )));
        };

        pending
            .entry(group.clone())
            .or_default()
            .push((key.trim().to_string(), Value::from_ini(value.trim())));
    }

    // One group at a time, so each guard locks once.
    for (group, entries) in pending {
        let mut store = registry.open(&group);
        for (key, value) in entries {
            store.set(&key, value)?;
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[derive(Default)]
    struct Recorder {
        seen: Mutex<Vec<String>>,
    }

    impl ValueObserver for Recorder {
        fn value_changed(&self, key: &str, value: &Value) {
            self.seen
                .lock()
                .unwrap()
                .push(alloc::format!("{key}={}", value.kind()));
        }
    }

    impl GroupObserver for Recorder {
        fn group_created(&self, group: &str) {
            self.seen.lock().unwrap().push(alloc::format!("+{group}"));
        }
    }

    #[test]
    fn values_round_trip_within_a_group() {
        let registry = MemoryRegistry::new();
        {
            let mut store = registry.open("imu0");
            store.set("rate_hz", Value::Double(200.0)).unwrap();
            store.set("label", Value::Str("nose".to_string())).unwrap();
        }

        let store = registry.open("imu0");
        assert_eq!(store.get("rate_hz"), Some(Value::Double(200.0)));
        assert_eq!(
            store.keys(),
            vec!["label".to_string(), "rate_hz".to_string()]
        );
        assert!(store.has_key("label"));
        assert!(!store.has_key("absent"));
    }

    #[test]
    fn groups_are_independent() {
        let registry = MemoryRegistry::new();
        registry.open("a").set("k", Value::Int(1)).unwrap();
        registry.open("b").set("k", Value::Int(2)).unwrap();

        assert_eq!(registry.open("a").get("k"), Some(Value::Int(1)));
        assert_eq!(registry.open("b").get("k"), Some(Value::Int(2)));
        assert_eq!(registry.groups(), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn the_lock_is_released_when_the_guard_drops() {
        let registry = MemoryRegistry::new();
        for i in 0..10 {
            let mut store = registry.open("counter");
            store.set("n", Value::Int(i)).unwrap();
        }
        assert_eq!(registry.open("counter").get("n"), Some(Value::Int(9)));
    }

    #[test]
    fn an_observer_may_reopen_the_registry() {
        struct Reentrant {
            registry: Mutex<Option<Arc<MemoryRegistry>>>,
        }

        impl ValueObserver for Reentrant {
            fn value_changed(&self, _key: &str, _value: &Value) {
                let registry = self.registry.lock().unwrap().clone();
                if let Some(r) = registry {
                    // Hangs if the notification fires inside the batch.
                    let mut store = r.open("echo");
                    store.set("seen", Value::Bool(true)).unwrap();
                }
            }
        }

        let registry = Arc::new(MemoryRegistry::new());
        let observer = Arc::new(Reentrant {
            registry: Mutex::new(Some(registry.clone())),
        });

        {
            let mut store = registry.open("source");
            let _ = store.observe("trigger", observer.clone());
            store.set("trigger", Value::Int(1)).unwrap();
        }

        assert_eq!(registry.open("echo").get("seen"), Some(Value::Bool(true)));
        // Break the cycle so the test doesn't leak.
        *observer.registry.lock().unwrap() = None;
    }

    #[test]
    fn observers_see_the_finished_batch() {
        let registry = MemoryRegistry::new();
        let recorder = Arc::new(Recorder::default());

        {
            let mut store = registry.open("g");
            let _ = store.observe("a", recorder.clone());
            let _ = store.observe("b", recorder.clone());
            store.set("a", Value::Int(1)).unwrap();
            store.set("b", Value::Double(2.0)).unwrap();
            // No notification yet: the batch is still open.
            assert!(recorder.seen.lock().unwrap().is_empty());
        }

        assert_eq!(
            *recorder.seen.lock().unwrap(),
            vec!["a=int".to_string(), "b=double".to_string()]
        );
    }

    #[test]
    fn new_groups_are_announced() {
        let registry = MemoryRegistry::new();
        let recorder = Arc::new(Recorder::default());
        assert!(registry.on_new_group(recorder.clone()).is_ok());

        registry.open("first").set("k", Value::Int(0)).unwrap();
        registry.open("first").set("k", Value::Int(1)).unwrap();
        registry.open("second").set("k", Value::Int(0)).unwrap();

        assert_eq!(
            *recorder.seen.lock().unwrap(),
            vec!["+first".to_string(), "+second".to_string()],
            "announced once each, on creation"
        );
    }

    #[test]
    fn removing_a_key_reports_whether_it_was_there() {
        let registry = MemoryRegistry::new();
        let mut store = registry.open("g");
        store.set("k", Value::Int(1)).unwrap();
        assert!(store.remove("k"));
        assert!(!store.remove("k"));
        assert_eq!(store.get("k"), None);
    }

    #[test]
    fn permanence_is_recorded_per_group() {
        let registry = MemoryRegistry::new();
        assert!(!registry.is_permanent("g"));
        let _ = registry.open("g").set_permanent(true);
        assert!(registry.is_permanent("g"));
    }

    #[test]
    fn dropping_an_observer_unsubscribes_it() {
        let registry = MemoryRegistry::new();
        let kept = Arc::new(Recorder::default());
        let departing = Arc::new(Recorder::default());

        {
            let mut store = registry.open("g");
            let _ = store.observe("a", kept.clone() as Arc<dyn ValueObserver>);
            let _ = store.observe("a", departing.clone() as Arc<dyn ValueObserver>);
        }

        registry.open("g").set("a", Value::Int(1)).unwrap();
        assert_eq!(kept.seen.lock().unwrap().len(), 1);
        assert_eq!(departing.seen.lock().unwrap().len(), 1);

        // `remove_observer` can't do this: it removes every observer on the
        // key.
        drop(departing);
        registry.open("g").set("a", Value::Int(2)).unwrap();
        assert_eq!(kept.seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn an_observer_nobody_keeps_is_not_notified() {
        let registry = MemoryRegistry::new();
        let _ = registry
            .open("g")
            .observe("a", Arc::new(Recorder::default()) as Arc<dyn ValueObserver>);

        // The recorder is gone, and a write to the key mustn't revive it.
        registry.open("g").set("a", Value::Int(1)).unwrap();
        assert_eq!(registry.open("g").get("a"), Some(Value::Int(1)));
    }

    #[test]
    fn dead_observers_are_swept_when_a_new_one_arrives() {
        let registry = MemoryRegistry::new();

        for _ in 0..50 {
            let transient = Arc::new(Recorder::default());
            let _ = registry
                .open("g")
                .observe("a", transient.clone() as Arc<dyn ValueObserver>);
        }

        let kept = Arc::new(Recorder::default());
        let _ = registry
            .open("g")
            .observe("a", kept.clone() as Arc<dyn ValueObserver>);
        registry.open("g").set("a", Value::Int(1)).unwrap();

        assert_eq!(kept.seen.lock().unwrap().len(), 1);
    }

    /// `registry.h` requires batches on different groups, here "foo" and
    /// "bar", to run at the same time.
    #[test]
    fn two_groups_are_open_at_once() {
        let registry = MemoryRegistry::new();

        let mut foo = registry.open("foo");
        let mut bar = registry.open("bar");

        foo.set("a", Value::Int(1)).unwrap();
        bar.set("b", Value::Int(2)).unwrap();

        assert_eq!(foo.get("a"), Some(Value::Int(1)));
        assert_eq!(bar.get("b"), Some(Value::Int(2)));
        assert_eq!(foo.get("b"), None, "groups do not see each other");

        drop(foo);
        drop(bar);

        assert_eq!(registry.open("foo").get("a"), Some(Value::Int(1)));
        assert_eq!(registry.open("bar").get("b"), Some(Value::Int(2)));
    }

    #[test]
    fn the_registry_can_be_enumerated_while_a_batch_is_open() {
        let registry = MemoryRegistry::new();
        registry.open("first").set("a", Value::Int(1)).unwrap();

        let _held = registry.open("second");

        assert!(registry.has_group("first"));
        assert!(registry.groups().contains(&String::from("first")));
        assert!(!registry.is_permanent("first"));
    }

    #[test]
    fn a_batch_is_not_visible_until_it_finishes() {
        let registry = MemoryRegistry::new();

        let mut batch = registry.open("g");
        batch.set("a", Value::Int(1)).unwrap();
        batch.set("b", Value::Int(2)).unwrap();

        assert_eq!(registry.open("g").get("a"), None);
        assert_eq!(registry.open("g").get("b"), None);

        assert_eq!(batch.get("a"), Some(Value::Int(1)));

        drop(batch);
        assert_eq!(registry.open("g").get("a"), Some(Value::Int(1)));
        assert_eq!(registry.open("g").get("b"), Some(Value::Int(2)));
    }

    #[test]
    fn a_removal_is_visible_to_the_store_that_made_it() {
        let registry = MemoryRegistry::new();
        registry.open("g").set("a", Value::Int(1)).unwrap();

        let mut batch = registry.open("g");
        assert!(batch.remove("a"));
        assert_eq!(batch.get("a"), None);
        assert!(!batch.has_key("a"));
        assert!(!batch.keys().contains(&String::from("a")));
        assert!(
            !batch.remove("a"),
            "already gone as far as this store knows"
        );

        drop(batch);
        assert_eq!(registry.open("g").get("a"), None);
    }

    #[test]
    fn two_threads_write_two_groups_concurrently() {
        use std::sync::Barrier;

        let registry = Arc::new(MemoryRegistry::new());
        let barrier = Arc::new(Barrier::new(2));

        let handles: Vec<_> = ["foo", "bar"]
            .into_iter()
            .map(|name| {
                let registry = Arc::clone(&registry);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let mut store = registry.open(name);
                    // Both threads hold their group open. A single lock for
                    // all groups would deadlock here.
                    barrier.wait();
                    for i in 0..100 {
                        store.set(&alloc::format!("k{i}"), Value::Int(i)).unwrap();
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().expect("neither thread should deadlock");
        }

        assert_eq!(registry.open("foo").keys().len(), 100);
        assert_eq!(registry.open("bar").keys().len(), 100);
    }

    #[test]
    fn a_group_exists_only_after_it_is_opened() {
        let registry = MemoryRegistry::new();
        assert!(!registry.has_group("imu0"));
        drop(registry.open("imu0"));
        assert!(registry.has_group("imu0"));
        assert!(!registry.has_group("imu1"));
    }

    #[test]
    fn keys_include_the_open_batch_one_time_each() {
        let registry = MemoryRegistry::new();
        registry.open("g").set("a", Value::Int(1)).unwrap();

        let mut store = registry.open("g");
        store.set("a", Value::Int(2)).unwrap();
        store.set("b", Value::Int(3)).unwrap();
        assert_eq!(store.keys(), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn a_second_observer_does_not_displace_the_first() {
        let registry = MemoryRegistry::new();
        let first = Arc::new(Recorder::default());
        let second = Arc::new(Recorder::default());
        {
            let mut store = registry.open("g");
            store.observe("a", first.clone()).unwrap();
            store.observe("a", second.clone()).unwrap();
            store.observe_group(first.clone()).unwrap();
            store.observe_group(second.clone()).unwrap();
        }
        registry.open("g").set("a", Value::Int(1)).unwrap();

        // Each observer logs one line for the key and one for the group.
        assert_eq!(first.seen.lock().unwrap().len(), 2);
        assert_eq!(second.seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn removing_an_observer_reports_whether_there_was_one() {
        let registry = MemoryRegistry::new();
        let observer = Arc::new(Recorder::default());
        let mut store = registry.open("g");

        assert!(!store.remove_observer("a"));
        assert!(!store.remove_group_observer());

        store.observe("a", observer.clone()).unwrap();
        store.observe_group(observer.clone()).unwrap();
        assert!(store.remove_observer("a"));
        assert!(store.remove_group_observer());
        assert!(!store.remove_group_observer());

        store.set("a", Value::Int(1)).unwrap();
        drop(store);
        assert!(observer.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn ini_text_fills_the_registry_with_typed_values() {
        let registry = MemoryRegistry::new();
        seed_from_ini(
            &registry,
            "top = 1\n[imu0] ; a comment\nrate_hz = 200.0\nenabled = true\nlabel = nose\n[empty]\n",
        )
        .unwrap();

        assert_eq!(registry.open("default").get("top"), Some(Value::Int(1)));
        let imu = registry.open("imu0");
        assert_eq!(imu.get("rate_hz"), Some(Value::Double(200.0)));
        assert_eq!(imu.get("enabled"), Some(Value::Bool(true)));
        assert_eq!(imu.get("label"), Some(Value::Str("nose".to_string())));
        assert!(registry.has_group("empty"));

        assert!(seed_from_ini(&registry, "not a key").is_err());
    }
}
