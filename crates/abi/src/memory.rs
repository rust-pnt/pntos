//! Reference counting across the ABI.
//!
//! Every managed pntOS type starts with a `PntosManagedMemory*`, a vtable of
//! `inc_ref`, `dec_ref` and `num_refs` from whoever allocated it.
//! [`Exported`] lets C keep Rust values this way, and [`ForeignRef`] lets
//! Rust keep C ones.

use alloc::sync::Arc;
use core::any::TypeId;
use core::marker::PhantomData;
use core::mem::{ManuallyDrop, MaybeUninit};
use core::ptr::NonNull;

use crate::layout::{Built, Memory, Starts};
use crate::sys::PntosManagedMemory;

/// A managed struct: its first field (possibly nested) is a
/// `PntosManagedMemory*`, which pntOS reads by casting the struct pointer.
///
/// `pntos-gen` writes the [`Starts`] impls, and the compiler checks the
/// offsets.
pub trait Managed: Starts<Memory> {}

impl<T: Starts<Memory>> Managed for T {}

/// A managed struct that starts with a `B`, like `PntosTransportPlugin` starts
/// with `PntosCommonPlugin`.
pub trait Extends<B: Managed>: Managed + Starts<B> {}

impl<T: Managed + Starts<B>, B: Managed> Extends<B> for T {}

/// A Rust value exported to C, reference counted by its `Arc`.
///
/// `header` comes first, so the pointer from [`Arc::into_raw`] is a valid
/// `*mut C`, and the vtable is in the same allocation.
#[repr(C)]
struct Exported<C, T> {
    /// What C sees. Must stay first.
    header: MaybeUninit<C>,
    /// What `header.memory` points to.
    vtable: PntosManagedMemory,
    /// The Rust value that `header` points into.
    payload: T,
}

/// Removes the allocation from [`live`] before it's freed, so the table never
/// lists a freed address.
impl<C, T> Drop for Exported<C, T> {
    fn drop(&mut self) {
        live::remove(core::ptr::from_mut(self).addr());
    }
}

/// The addresses of live [`Exported`] values, with the `(C, T)` each was made
/// with. Sharded by address, since every exported message goes through it.
#[cfg(not(kani))]
mod live {
    use core::any::TypeId;
    use std::collections::HashMap;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    const SHARDS: usize = 64;

    static TABLE: [Mutex<Option<HashMap<usize, TypeId>>>; SHARDS] =
        [const { Mutex::new(None) }; SHARDS];

    fn shard(addr: usize) -> MutexGuard<'static, Option<HashMap<usize, TypeId>>> {
        // Allocations are at least 8-aligned, so the low bits carry nothing.
        TABLE[(addr >> 4) % SHARDS]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn insert(addr: usize, kind: TypeId) {
        shard(addr).get_or_insert_default().insert(addr, kind);
    }

    pub(super) fn remove(addr: usize) {
        if let Some(table) = shard(addr).as_mut() {
            table.remove(&addr);
        }
    }

    pub(super) fn is(addr: usize, kind: TypeId) -> bool {
        shard(addr)
            .as_ref()
            .and_then(|table| table.get(&addr))
            .is_some_and(|found| *found == kind)
    }
}

/// Kani can't explore the locked table, and its proofs are about reference
/// counts. Miri covers the table.
#[cfg(kani)]
mod live {
    use core::any::TypeId;

    pub(super) fn insert(_: usize, _: TypeId) {}

    pub(super) fn remove(_: usize) {}

    pub(super) fn is(_: usize, _: TypeId) -> bool {
        false
    }
}

/// Export a Rust value to C, returning one reference.
///
/// `build` makes the C struct from the payload in its final place, so the
/// struct can point into it. `'a` is higher-ranked, so every pointer goes into
/// the payload or to something `'static`. The `memory` field is filled in
/// here.
pub(crate) fn export<C, T, E>(
    payload: T,
    build: impl for<'a> FnOnce(&'a T) -> Result<Built<'a, C>, E>,
) -> Result<ForeignRef<C>, E>
where
    C: Managed + 'static,
    T: Send + Sync + 'static,
{
    const { <C as Starts<Memory>>::AT_START };
    let mut exported = Arc::new(Exported::<C, T> {
        header: MaybeUninit::uninit(),
        vtable: PntosManagedMemory {
            inc_ref: Some(inc_ref::<C, T>),
            dec_ref: Some(dec_ref::<C, T>),
            num_refs: Some(num_refs::<C, T>),
        },
        payload,
    });
    let header = build(&exported.payload)?.into_inner();
    let this = Arc::get_mut(&mut exported).expect("no clone of the new `Arc` exists");
    let vtable = &raw const this.vtable;
    let header = this.header.write(header);
    // SAFETY: `C: Managed` puts `memory` at offset 0, and `vtable` is in the
    // same allocation, so it lasts as long as the struct.
    unsafe {
        core::ptr::from_mut(header)
            .cast::<*const PntosManagedMemory>()
            .write(vtable)
    };

    let raw = Arc::into_raw(exported).cast_mut().cast::<C>();
    live::insert(raw.addr(), TypeId::of::<(C, T)>());
    // SAFETY: `raw` is a live `C`, and we own the `Arc`'s only reference.
    Ok(unsafe { ForeignRef::from_owned(NonNull::new_unchecked(raw)) })
}

/// [`export`] for a struct with no arrays to check.
pub(crate) fn export_plain<C, T>(
    payload: T,
    build: impl for<'a> FnOnce(&'a T) -> Built<'a, C>,
) -> ForeignRef<C>
where
    C: Managed + 'static,
    T: Send + Sync + 'static,
{
    match export(payload, |p| Ok::<_, core::convert::Infallible>(build(p))) {
        Ok(r) => r,
        Err(never) => match never {},
    }
}

/// The Rust value behind a pointer from [`export`]. The pointer has the whole
/// allocation's provenance, so it can reach past the header.
///
/// # Safety
///
/// `ptr` must come from [`export`] with the same `C` and `T`.
pub unsafe fn payload<'a, C, T>(ptr: *mut C) -> &'a T {
    let this = ptr as *const Exported<C, T>;
    // SAFETY: the caller guarantees `ptr` is an `Exported<C, T>`.
    unsafe { &(*this).payload }
}

unsafe extern "C" fn inc_ref<C, T>(ptr: *mut core::ffi::c_void) {
    // SAFETY: only `export` puts this in a table, for a pointer from
    // `Arc::into_raw` that's live while any reference is.
    unsafe { Arc::increment_strong_count(ptr.cast::<Exported<C, T>>()) };
}

unsafe extern "C" fn dec_ref<C, T>(ptr: *mut core::ffi::c_void) {
    // SAFETY: as for `inc_ref`. The caller gives up its reference.
    unsafe { Arc::decrement_strong_count(ptr.cast::<Exported<C, T>>()) };
}

unsafe extern "C" fn num_refs<C, T>(ptr: *mut core::ffi::c_void) -> usize {
    // SAFETY: as for `inc_ref`. `ManuallyDrop` stops `from_raw` from
    // releasing a reference.
    let exported = ManuallyDrop::new(unsafe { Arc::from_raw(ptr.cast::<Exported<C, T>>()) });
    Arc::strong_count(&exported)
}

/// A reference to a managed C value.
///
/// Passing a managed pointer hands over one reference, which
/// [`ForeignRef::from_owned`] takes without calling `inc_ref`. `Clone` calls
/// `inc_ref` and `Drop` calls `dec_ref`.
///
/// `Option<ForeignRef<T>>` has the same ABI as a nullable `*mut T`, so thunks
/// can take managed arguments as this type directly and they're released on
/// return or unwind.
#[repr(transparent)]
pub struct ForeignRef<T: Managed> {
    ptr: NonNull<T>,
    _owned: PhantomData<T>,
}

impl<T: Managed> ForeignRef<T> {
    /// Take over a reference that was handed to us, as with a managed argument
    /// or return value.
    ///
    /// # Safety
    ///
    /// `ptr` must be a live managed value with a valid `memory` vtable, and
    /// the caller must own the reference and not use it again.
    pub unsafe fn from_owned(ptr: NonNull<T>) -> Self {
        const { <T as Starts<Memory>>::AT_START };
        Self {
            ptr,
            _owned: PhantomData,
        }
    }

    /// Take a new reference to a borrowed value. To keep a nested managed
    /// field, take a reference to it like this, since the outer value owns it.
    ///
    /// # Safety
    ///
    /// `ptr` must be a live managed value with a valid `memory` vtable.
    pub unsafe fn from_borrowed(ptr: NonNull<T>) -> Self {
        const { <T as Starts<Memory>>::AT_START };
        let this = Self {
            ptr,
            _owned: PhantomData,
        };
        this.inc_ref();
        this
    }

    /// The pointer.
    pub fn as_non_null(&self) -> NonNull<T> {
        self.ptr
    }

    /// The pointer, as `*mut T`.
    pub fn as_ptr(&self) -> *mut T {
        self.ptr.as_ptr()
    }

    /// The value.
    pub fn get(&self) -> &T {
        // SAFETY: a `ForeignRef` always owns a reference to a live `T`.
        unsafe { self.ptr.as_ref() }
    }

    /// As a reference to the struct `T` starts with.
    pub fn base<U: Managed>(&self) -> &ForeignRef<U>
    where
        T: Extends<U>,
    {
        const { <T as Starts<U>>::AT_START };
        // SAFETY: `ForeignRef` is `repr(transparent)` over a pointer, and
        // `AT_START` checks that a `T` starts with a `U`, so it's a live `U`
        // too.
        unsafe { &*core::ptr::from_ref(self).cast::<ForeignRef<U>>() }
    }

    /// A new reference to the same value as `D`, a struct that starts with
    /// `T`.
    ///
    /// # Safety
    ///
    /// The value must actually be a `D`.
    pub(crate) unsafe fn downcast<D: Extends<T>>(&self) -> ForeignRef<D> {
        // SAFETY: the caller guarantees it's a live `D`.
        unsafe { ForeignRef::from_borrowed(self.ptr.cast()) }
    }

    /// Give up the reference as a raw pointer, without releasing it.
    pub fn into_ptr(self) -> *mut T {
        self.into_raw().as_ptr()
    }

    /// Give up the reference without releasing it.
    pub fn into_raw(self) -> NonNull<T> {
        let ptr = self.ptr;
        core::mem::forget(self);
        ptr
    }

    /// The total reference count, or `None` if the allocator doesn't track it
    /// (it returns 0).
    pub fn ref_count(&self) -> Option<usize> {
        let f = self.memory().num_refs?;
        // SAFETY: a value's table functions take that value.
        match unsafe { f(self.ptr.as_ptr().cast()) } {
            0 => None,
            n => Some(n),
        }
    }

    /// The payload, if this value is one [`export`] made with a `P` payload.
    /// Lets an import return the Rust value it came from.
    pub(crate) fn exported<P: 'static>(&self) -> Option<&P>
    where
        T: 'static,
    {
        let ptr = self.ptr.as_ptr();
        if !live::is(ptr.addr(), TypeId::of::<(T, P)>()) {
            return None;
        }
        // SAFETY: `live` lists only allocations from `export` that aren't
        // freed yet, each with its `(C, T)`. A live C object can't share the
        // address of a live allocation of ours unless it is that allocation,
        // and `self` keeps it alive while the borrow lasts.
        Some(unsafe { payload::<T, P>(ptr) })
    }

    /// The `memory` vtable.
    fn memory(&self) -> &PntosManagedMemory {
        // SAFETY: `Managed` puts `memory` first, and `memory.h` requires the
        // table to last as long as the value.
        unsafe { &*(self.ptr.as_ptr() as *mut *mut PntosManagedMemory).read() }
    }

    fn inc_ref(&self) {
        if let Some(f) = self.memory().inc_ref {
            // SAFETY: as in `ref_count`.
            unsafe { f(self.ptr.as_ptr().cast()) };
        }
    }
}

impl<T: Managed> core::fmt::Debug for ForeignRef<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("ForeignRef").field(&self.ptr).finish()
    }
}

impl<T: Managed> Clone for ForeignRef<T> {
    fn clone(&self) -> Self {
        self.inc_ref();
        Self {
            ptr: self.ptr,
            _owned: PhantomData,
        }
    }
}

impl<T: Managed> Drop for ForeignRef<T> {
    fn drop(&mut self) {
        if let Some(f) = self.memory().dec_ref {
            // SAFETY: as in `ref_count`. Releases `self`'s reference.
            unsafe { f(self.ptr.as_ptr().cast()) };
        }
    }
}

// SAFETY: a `ForeignRef` calls the value's `inc_ref` and `dec_ref`, and its
// functions, from whichever thread owns it. That needs them to be callable
// from any thread. `common.h` promises this for the mediator and the values
// its functions return. No header promises this for other C values, and pntos-abi
// requires it of every C plugin it loads. Values from `export` meet it, since
// their count is an `Arc`.
unsafe impl<T: Managed> Send for ForeignRef<T> {}
// SAFETY: as above.
unsafe impl<T: Managed> Sync for ForeignRef<T> {}

/// A Rust wrapper of a C object. It exports as that object, and adds no layer.
pub(crate) trait Wraps<C: Managed>: core::any::Any {
    /// The C object.
    fn wrapped(&self) -> &ForeignRef<C>;
}

/// The C object behind `value`, if `value` is a `W`.
pub(crate) fn unwrap<W: Wraps<C>, C: Managed>(value: &dyn core::any::Any) -> Option<ForeignRef<C>> {
    value.downcast_ref::<W>().map(|w| w.wrapped().clone())
}

/// A function table passed by value, like `PntosMessageStreamConfig`.
#[derive(Clone, Copy)]
pub struct ForeignTable<S>(S);

impl<S> ForeignTable<S> {
    pub(crate) fn new(table: S) -> Self {
        Self(table)
    }

    /// The raw table.
    pub fn get(&self) -> &S {
        &self.0
    }
}

/// A function table and the receiver its functions take.
pub struct Bound<S, R: Managed> {
    table: ForeignTable<S>,
    receiver: ForeignRef<R>,
}

impl<S, R: Managed> Bound<S, R> {
    /// # Safety
    ///
    /// `table`'s functions must accept `receiver`, as the header pairs them
    /// (e.g. the mediator of the plugin given the table).
    pub unsafe fn new(table: ForeignTable<S>, receiver: ForeignRef<R>) -> Self {
        Self { table, receiver }
    }

    pub fn table(&self) -> &ForeignTable<S> {
        &self.table
    }

    pub fn receiver(&self) -> &ForeignRef<R> {
        &self.receiver
    }
}

#[cfg(test)]
#[allow(unsafe_code, clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;
    use crate::field_of;
    use crate::layout::{Build, Str};
    use alloc::string::String;
    use core::sync::atomic::{AtomicUsize, Ordering};

    crate::layout::fields! {
        /// A stand-in managed struct: `memory`, then a string owned by Rust.
        #[repr(C)]
        #[derive(Debug, Default)]
        pub(crate) struct FakeString {
            memory: Memory,
            data: Str,
        }

        #[repr(C)]
        pub(crate) struct Untracked {
            memory: Memory,
        }
    }

    impl Starts<Memory> for FakeString {
        type Path = field_of!(FakeString, memory);
    }

    impl Starts<Memory> for Untracked {
        type Path = field_of!(Untracked, memory);
    }

    /// Export a `String` as a C struct pointing into it.
    fn export_string(s: &str) -> NonNull<FakeString> {
        let owned = alloc::ffi::CString::new(s).unwrap();
        export_plain(owned, |payload| {
            Build::<FakeString>::default()
                .str::<field_of!(FakeString, data)>(Some(payload))
                .finish()
        })
        .into_raw()
    }

    fn vtable_of(ptr: NonNull<FakeString>) -> *mut PntosManagedMemory {
        unsafe { (*ptr.as_ptr()).memory.as_ptr() }
    }

    fn text_of(ptr: NonNull<FakeString>) -> &'static core::ffi::CStr {
        unsafe { (*ptr.as_ptr()).data.get().unwrap() }
    }

    #[test]
    fn an_exported_value_starts_with_one_reference() {
        let ptr = export_string("hello");
        let vt = vtable_of(ptr);
        assert!(!vt.is_null(), "memory must point at the vtable");

        let count = unsafe { (*vt).num_refs.unwrap()(ptr.as_ptr().cast()) };
        assert_eq!(count, 1, "the receiver owns exactly one reference");

        unsafe { (*vt).dec_ref.unwrap()(ptr.as_ptr().cast()) };
    }

    #[test]
    fn the_payload_outlives_the_struct_that_points_into_it() {
        let ptr = export_string("hello");
        let vt = vtable_of(ptr);

        // Only valid because the CString is in the same allocation.
        assert_eq!(text_of(ptr).to_str().unwrap(), "hello");

        unsafe { (*vt).dec_ref.unwrap()(ptr.as_ptr().cast()) };
    }

    #[test]
    fn references_are_counted_and_the_last_one_frees() {
        let dropped = Arc::new(AtomicUsize::new(0));

        struct Tracker(Arc<AtomicUsize>);
        impl Drop for Tracker {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let ptr = export_plain(Tracker(dropped.clone()), |_| {
            Build::<FakeString>::default().finish()
        })
        .into_raw();
        let vt = vtable_of(ptr);
        let raw = ptr.as_ptr().cast();

        unsafe { (*vt).inc_ref.unwrap()(raw) };
        unsafe { (*vt).inc_ref.unwrap()(raw) };
        assert_eq!(unsafe { (*vt).num_refs.unwrap()(raw) }, 3);

        unsafe { (*vt).dec_ref.unwrap()(raw) };
        unsafe { (*vt).dec_ref.unwrap()(raw) };
        assert_eq!(dropped.load(Ordering::SeqCst), 0, "still referenced");

        unsafe { (*vt).dec_ref.unwrap()(raw) };
        assert_eq!(dropped.load(Ordering::SeqCst), 1, "the last release frees");
    }

    #[test]
    fn a_foreign_ref_releases_on_drop() {
        let ptr = export_string("held");
        let vt = vtable_of(ptr);

        {
            // Passed as an argument, handing over one reference.
            let held = unsafe { ForeignRef::from_owned(ptr) };
            assert_eq!(held.ref_count(), Some(1));

            let second = held.clone();
            assert_eq!(held.ref_count(), Some(2));
            drop(second);
            assert_eq!(held.ref_count(), Some(1));
        }

        // Reading the vtable again would be a use after free, so export
        // another one.
        let again = export_string("held");
        assert_ne!(again.as_ptr(), core::ptr::null_mut());
        unsafe { (*vtable_of(again)).dec_ref.unwrap()(again.as_ptr().cast()) };

        let _ = vt;
    }

    #[test]
    fn borrowing_takes_its_own_reference() {
        let ptr = export_string("shared");
        let owned = unsafe { ForeignRef::from_owned(ptr) };
        assert_eq!(owned.ref_count(), Some(1));

        // Needs a value nested in another managed value, with its own
        // reference.
        let borrowed = unsafe { ForeignRef::from_borrowed(ptr) };
        assert_eq!(owned.ref_count(), Some(2));

        drop(borrowed);
        assert_eq!(owned.ref_count(), Some(1));
    }

    #[test]
    fn into_raw_hands_the_reference_back_without_releasing() {
        let ptr = export_string("passed on");
        let held = unsafe { ForeignRef::from_owned(ptr) };

        let raw = held.into_raw();
        // Still alive: `into_raw` gave up the reference without dropping it.
        let count = unsafe { (*vtable_of(raw)).num_refs.unwrap()(raw.as_ptr().cast()) };
        assert_eq!(count, 1);

        unsafe { (*vtable_of(raw)).dec_ref.unwrap()(raw.as_ptr().cast()) };
    }

    /// A count of 0 means "not tracked", not "dead".
    #[test]
    fn unsupported_ref_counting_reads_as_unknown() {
        unsafe extern "C" fn noop(_: *mut core::ffi::c_void) {}
        unsafe extern "C" fn zero(_: *mut core::ffi::c_void) -> usize {
            0
        }

        static mut VTABLE: PntosManagedMemory = PntosManagedMemory {
            inc_ref: Some(noop),
            dec_ref: Some(noop),
            num_refs: Some(zero),
        };

        let mut value = Untracked {
            memory: unsafe { Memory::from_raw(&raw mut VTABLE) },
        };
        let held = unsafe { ForeignRef::from_owned(NonNull::from(&mut value)) };
        assert_eq!(held.ref_count(), None);
        core::mem::forget(held);
    }

    /// Sends a pointer to another thread with its provenance intact (going
    /// through `usize` would hide it from Miri).
    #[derive(Clone, Copy)]
    struct Shared(NonNull<FakeString>);
    unsafe impl Send for Shared {}

    #[test]
    fn exported_values_survive_being_shared_across_threads() {
        let ptr = export_string("threaded");
        let shared = Shared(ptr);

        let handles: alloc::vec::Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(move || {
                    // Bind the whole wrapper, or the closure captures the
                    // inner `NonNull`, which isn't `Send`.
                    let shared = shared;
                    let p = shared.0.as_ptr();
                    let vt = unsafe { (*p).memory.as_ptr() };
                    for _ in 0..1000 {
                        unsafe { (*vt).inc_ref.unwrap()(p.cast()) };
                        unsafe { (*vt).dec_ref.unwrap()(p.cast()) };
                    }
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }

        let vt = vtable_of(ptr);
        assert_eq!(
            unsafe { (*vt).num_refs.unwrap()(ptr.as_ptr().cast()) },
            1,
            "balanced increments and decrements leave the original reference"
        );
        unsafe { (*vt).dec_ref.unwrap()(ptr.as_ptr().cast()) };
    }

    /// Only a value `export` made, with that payload type, is recognised.
    #[test]
    fn only_our_own_exports_are_recognised() {
        let ptr = export_string("ours");
        let ours = unsafe { ForeignRef::from_owned(ptr) };
        assert!(ours.exported::<alloc::ffi::CString>().is_some());
        assert!(ours.exported::<u64>().is_none(), "another payload type");

        unsafe extern "C" fn noop(_: *mut core::ffi::c_void) {}
        static VTABLE: PntosManagedMemory = PntosManagedMemory {
            inc_ref: Some(noop),
            dec_ref: Some(noop),
            num_refs: None,
        };
        #[repr(C)]
        struct Inline {
            value: Untracked,
            vtable: PntosManagedMemory,
        }
        // C's own allocation, with its vtable where ours would be.
        let mut inline = Inline {
            value: Untracked {
                memory: unsafe { Memory::from_raw(core::ptr::null_mut()) },
            },
            vtable: VTABLE,
        };
        let vtable = &raw mut inline.vtable;
        inline.value.memory = unsafe { Memory::from_raw(vtable) };
        let theirs = unsafe { ForeignRef::from_owned(NonNull::from(&mut inline.value)) };
        assert!(theirs.exported::<()>().is_none());
    }

    #[test]
    fn strings_round_trip_through_the_boundary() {
        let original = String::from("ASPN test sensor π µ");
        let ptr = export_string(&original);
        assert_eq!(text_of(ptr).to_str().unwrap(), original);
        unsafe { (*vtable_of(ptr)).dec_ref.unwrap()(ptr.as_ptr().cast()) };
    }
}

/// Kani proofs of [`export`]'s reference counting. Run with
/// `mise run kani`.
#[cfg(kani)]
mod proofs {
    use crate::field_of;

    use super::*;
    use crate::layout::{Build, LayoutError};
    use core::sync::atomic::{AtomicUsize, Ordering};

    crate::layout::fields! {
        #[repr(C)]
        #[derive(Default)]
        pub(crate) struct Obj {
            memory: Memory,
        }
    }

    impl Starts<Memory> for Obj {
        type Path = field_of!(Obj, memory);
    }

    static DROPS: AtomicUsize = AtomicUsize::new(0);

    struct Tracker;

    impl Drop for Tracker {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn drops() -> usize {
        DROPS.load(Ordering::Relaxed)
    }

    /// For any sequence of clones and drops, the count matches the live
    /// references, the payload survives while any are left, and it's freed
    /// exactly once.
    #[kani::proof]
    #[kani::unwind(5)]
    fn the_last_reference_frees_the_payload_once() {
        let first = export_plain(Tracker, |_| Build::<Obj>::default().finish());
        let mut refs: [Option<ForeignRef<Obj>>; 3] = [Some(first), None, None];

        for _ in 0..4 {
            let i: usize = kani::any();
            let j: usize = kani::any();
            kani::assume(i < 3 && j < 3);
            if refs[i].is_some() && kani::any() {
                refs[i] = None;
            } else if refs[i].is_none() {
                refs[i] = refs[j].clone();
            }

            let live = refs.iter().filter(|r| r.is_some()).count();
            match refs.iter().flatten().next() {
                Some(r) => {
                    assert!(drops() == 0);
                    assert!(r.ref_count() == Some(live));
                }
                None => assert!(drops() == 1),
            }
        }

        refs = [None, None, None];
        assert!(drops() == 1);
    }

    /// If building the C struct fails, the payload is freed exactly once.
    #[kani::proof]
    fn a_failed_export_frees_the_payload_once() {
        let exported = export(Tracker, |_| {
            Err::<Built<'_, Obj>, LayoutError>(LayoutError::Null { len: 1 })
        });
        assert!(exported.is_err());
        assert!(drops() == 1);
    }
}
