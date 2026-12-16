//! Typed pointer fields for the C structs. This is the only code that reads or
//! writes them through raw pointers.
//!
//! `pntos-gen` assigns every pointer field in [`crate::sys`] one of these types:
//!
//! | C | field type |
//! |---|---|
//! | `T*` with a count | [`Array<T, E>`], where the [`Extent`] `E` reads the count |
//! | `char*` | [`Str`] |
//! | `T*` to a single value | [`Ref<T>`] |
//! | a count read by an extent | [`Shape<N>`] |
//! | a managed struct's `PntosManagedMemory*` | [`Memory`] |
//!
//! The only safe constructor for each is `Default` (null, or zero), and the
//! structs holding them aren't `Copy` or `Clone`. So a struct owned by safe
//! code only has null pointers. Anything else came from C, or from a
//! [`Build`], which only hands out `&B` after [`Build::finish`] has checked
//! every array against its extent.
//!
//! The invariant: every `&B` in safe code points to a struct whose pointers
//! are null or valid for the reference's lifetime, and whose non-null arrays
//! are as long as their extents specify.
//!
//! # Parameters
//!
//! Function pointers in the C tables use these for pointer arguments:
//!
//! | C | parameter type |
//! |---|---|
//! | `T*` with a count argument | [`Ptr<'id, T>`] |
//! | the count | [`Len<'id>`], or [`Counted<'id, C>`] when another argument provides it |
//! | `void* receiver` | [`Context<'id>`] |
//!
//! An array and its count share a lifetime `'id`, made unique by a `for<..>`
//! binder on the function type. Thunks read arrays only through [`slice()`],
//! which needs the count with the same `'id`. Rust callers can only make the
//! pair from a slice, with [`lend`], [`lend_opt`] or [`lend_counted`].
//!
//! # Proofs
//!
//! The `proofs` module at the end has Kani proofs of the length checks: the
//! extents, [`Build::finish`] and [`lend_counted`]'s counts.

use alloc::boxed::Box;
use alloc::ffi::CString;
use alloc::vec::Vec;
use core::any::Any;
use core::ffi::{CStr, c_char, c_void};
use core::fmt;
use core::marker::PhantomData;
use core::ops::Deref;
use core::ptr::NonNull;
use std::sync::Mutex;

use crate::boundary::{CStrRef, c_string};
use crate::error::BridgeError;
use crate::memory::{ForeignRef, Managed};
use crate::sys::PntosManagedMemory;

/// A pointer to `E::len` `T`s, or null.
#[repr(transparent)]
pub struct Array<T, E> {
    ptr: Shared<T>,
    extent: PhantomData<E>,
}

/// A pointer to a NUL-terminated string, or null.
#[repr(transparent)]
pub struct Str(Shared<c_char>);

/// A pointer to one `T`, or null.
#[repr(transparent)]
pub struct Ref<T>(Shared<T>);

/// A count read by an [`Extent`].
#[repr(transparent)]
pub struct Shape<N>(N);

/// A managed struct's `PntosManagedMemory*`, its first field.
#[repr(transparent)]
pub struct Memory(Shared<PntosManagedMemory>);

/// A pointer only ever used to read a `T`.
#[repr(transparent)]
struct Shared<T>(*mut T);

impl<T> Shared<T> {
    const NULL: Self = Self(core::ptr::null_mut());
}

// SAFETY: a `Shared<T>` is effectively a `&T`. Nothing writes through it,
// and the pointee outlives the struct containing it.
unsafe impl<T: Sync> Send for Shared<T> {}
// SAFETY: as above.
unsafe impl<T: Sync> Sync for Shared<T> {}

impl<T, E> Array<T, E> {
    /// Whether the pointer is null, meaning the array is missing.
    pub fn is_null(&self) -> bool {
        self.ptr.0.is_null()
    }
}

impl<T, E> Default for Array<T, E> {
    fn default() -> Self {
        Self {
            ptr: Shared::NULL,
            extent: PhantomData,
        }
    }
}

impl Default for Str {
    fn default() -> Self {
        Self(Shared::NULL)
    }
}

impl<T> Default for Ref<T> {
    fn default() -> Self {
        Self(Shared::NULL)
    }
}

impl<N: Default> Default for Shape<N> {
    fn default() -> Self {
        Self(N::default())
    }
}

impl Default for Memory {
    fn default() -> Self {
        Self(Shared::NULL)
    }
}

impl<T, E> fmt::Debug for Array<T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Array({:p})", self.ptr.0)
    }
}

impl fmt::Debug for Str {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.get(), f)
    }
}

impl<T> fmt::Debug for Ref<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ref({:p})", self.0.0)
    }
}

impl<N: fmt::Debug> fmt::Debug for Shape<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Debug for Memory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Memory({:p})", self.0.0)
    }
}

impl<T, E> Array<T, E> {
    /// Wrap a pointer from C.
    ///
    /// # Safety
    ///
    /// `ptr` must be null, or point to as many values as the containing
    /// struct's extent specifies, valid for as long as that struct.
    pub const unsafe fn from_raw(ptr: *mut T) -> Self {
        Self {
            ptr: Shared(ptr),
            extent: PhantomData,
        }
    }

    /// The C pointer.
    pub const fn as_ptr(&self) -> *mut T {
        self.ptr.0
    }
}

impl Str {
    /// Wrap a pointer from C.
    ///
    /// # Safety
    ///
    /// `ptr` must be null, or point to a NUL-terminated string valid for as
    /// long as the containing struct.
    pub const unsafe fn from_raw(ptr: *mut c_char) -> Self {
        Self(Shared(ptr))
    }

    /// The C pointer.
    pub const fn as_ptr(&self) -> *mut c_char {
        self.0.0
    }

    /// The string, or `None` if null.
    pub fn get(&self) -> Option<&CStr> {
        let ptr = NonNull::new(self.0.0)?;
        // SAFETY: by the module invariant, a non-null pointer is a
        // NUL-terminated string that outlives `self`.
        Some(unsafe { CStr::from_ptr(ptr.as_ptr()) })
    }
}

impl<T> Ref<T> {
    /// Wrap a pointer from C.
    ///
    /// # Safety
    ///
    /// `ptr` must be null, or point to a `T` that's valid for as long as the
    /// containing struct.
    pub const unsafe fn from_raw(ptr: *mut T) -> Self {
        Self(Shared(ptr))
    }

    /// The C pointer.
    pub const fn as_ptr(&self) -> *mut T {
        self.0.0
    }

    /// The value, or `None` if null.
    pub fn get(&self) -> Option<&T> {
        // SAFETY: by the module invariant, a non-null pointer is a `T` that
        // outlives `self`.
        unsafe { self.0.0.as_ref() }
    }

    /// Fields pointing at `refs`, null for each `None`.
    pub fn of_refs(refs: &[Option<ForeignRef<T>>]) -> &[Self]
    where
        T: Managed,
    {
        // SAFETY: `Option<ForeignRef<T>>` and `Self` both have the layout of
        // `*mut T` (`repr(transparent)` over `NonNull<T>` and `*mut T`). Each
        // pointer is null or a reference that `refs` keeps alive.
        unsafe { core::slice::from_raw_parts(refs.as_ptr().cast::<Self>(), refs.len()) }
    }
}

impl<T> Ref<T> {
    /// The value as `D`, a struct that starts with a `T`.
    ///
    /// # Safety
    ///
    /// The pointee must actually be a `D`, e.g. according to a type tag in
    /// the `T`.
    pub unsafe fn downcast<D: Starts<T>>(&self) -> Option<&D> {
        const { D::AT_START };
        // SAFETY: the caller guarantees it's a `D`, and by the module
        // invariant it outlives `self`.
        unsafe { self.0.0.cast::<D>().as_ref() }
    }
}

impl<T: Managed> Ref<T> {
    /// The reference, or `None` if null.
    pub fn handle(&self) -> Option<&ForeignRef<T>> {
        // SAFETY: `Self` and `Option<ForeignRef<T>>` both have the layout of
        // `*mut T`, with null as `None`. By the module invariant, a non-null
        // pointer is a live managed `T`, which a borrowed `ForeignRef` can
        // refer to.
        unsafe { &*core::ptr::from_ref(self).cast::<Option<ForeignRef<T>>>() }.as_ref()
    }
}

impl<N: Copy> Shape<N> {
    /// Wrap a count from C.
    ///
    /// # Safety
    ///
    /// The containing struct's arrays must be as long as its extents compute
    /// from this count.
    pub const unsafe fn from_raw(n: N) -> Self {
        Self(n)
    }

    /// The count.
    pub const fn get(&self) -> N {
        self.0
    }
}

impl Memory {
    /// Wrap a pointer from C.
    ///
    /// # Safety
    ///
    /// `ptr` must point to the containing managed struct's vtable.
    pub const unsafe fn from_raw(ptr: *mut PntosManagedMemory) -> Self {
        Self(Shared(ptr))
    }

    /// The vtable pointer.
    pub const fn as_ptr(&self) -> *mut PntosManagedMemory {
        self.0.0
    }
}

/// A struct field as a type: the struct, the field's type and its offset.
///
/// Name one with [`field_of!`](crate::field_of). Sealed. Only this module's
/// `fields!` macro implements it, using plain field access and
/// [`core::mem::offset_of!`], so the compiler checks every impl.
pub trait Field: private::Sealed {
    /// The struct.
    type Base;
    /// The type of the field.
    type Type;
    /// The field's offset in bytes.
    const OFFSET: usize;

    /// The field in `base`.
    fn project(base: &Self::Base) -> &Self::Type;

    /// Mutable access to the field, for this module only: code outside it
    /// mustn't get `&mut` to a typed field, and can't make a
    /// [`private::Token`].
    #[doc(hidden)]
    fn project_mut(base: &mut Self::Base, token: private::Token) -> &mut Self::Type;
}

pub(crate) mod private {
    pub trait Sealed {}

    /// Proof of being in this crate, for
    /// [`Field::project_mut`](super::Field::project_mut).
    pub struct Token(pub(crate) ());
}

/// The `F` field of `base`.
pub fn project<F: Field>(base: &F::Base) -> &F::Type {
    F::project(base)
}

fn project_mut<F: Field>(base: &mut F::Base) -> &mut F::Type {
    F::project_mut(base, private::Token(()))
}

/// Generate a [`Field`] for every field, in a `fields` module next to the
/// structs.
///
/// `fields! { pub S { a: A, b: B } }` creates `fields::S::a` and
/// `fields::S::b` with `S`'s visibility (`pub` or `pub(crate)`).
/// `fields! { pub struct S { a: A, b: B } }` also defines the structs.
macro_rules! fields {
    ($(
        $(#[$attr:meta])*
        $vis:vis struct $base:ident {
            $($(#[$field_attr:meta])* $field_vis:vis $field:ident: $ty:ty),* $(,)?
        }
    )*) => {
        $(
            $(#[$attr])*
            $vis struct $base {
                $($(#[$field_attr])* $field_vis $field: $ty),*
            }
        )*
        $crate::layout::fields! { $($vis $base { $($field: $ty),* })* }
    };
    ($($vis:vis $base:ident { $($field:ident: $ty:ty),* $(,)? })*) => {
        /// Field types for [`field_of!`](crate::field_of).
        #[allow(non_snake_case, non_camel_case_types, dead_code)]
        pub mod fields {
            $(
                $vis mod $base {
                    #[allow(unused_imports)]
                    use super::super::*;

                    $(
                        $vis enum $field {}

                        impl $crate::layout::private::Sealed for $field {}

                        impl $crate::layout::Field for $field {
                            type Base = super::super::$base;
                            type Type = $ty;
                            const OFFSET: usize =
                                ::core::mem::offset_of!(super::super::$base, $field);

                            fn project(base: &Self::Base) -> &Self::Type {
                                &base.$field
                            }

                            fn project_mut(
                                base: &mut Self::Base,
                                _: $crate::layout::private::Token,
                            ) -> &mut Self::Type {
                                &mut base.$field
                            }
                        }
                    )*
                }
            )*
        }
    };
}
pub(crate) use fields;

/// The [`Field`] type for a struct field, e.g. `field_of!(sys::PntosMatrix, rows)`.
#[macro_export]
macro_rules! field_of {
    (@path [$($module:ident)*] $base:ident, $field:ident) => {
        $($module::)* fields::$base::$field
    };
    (@path [$($module:ident)*] $next:ident :: $($rest:tt)*) => {
        $crate::field_of!(@path [$($module)* $next] $($rest)*)
    };
    ($($path:tt)*) => {
        $crate::field_of!(@path [] $($path)*)
    };
}

/// A field, or a field of a field, and so on.
pub trait Path {
    /// The struct at the start of the path.
    type Base;
    /// The type of the field at the end of the path.
    type Type;
    /// The offset of that field from the start of `Base`.
    const OFFSET: usize;
}

impl<F: Field> Path for F {
    type Base = F::Base;
    type Type = F::Type;
    const OFFSET: usize = F::OFFSET;
}

/// Field `B` of the struct at `A`.
pub struct Then<A, B>(PhantomData<(A, B)>);

impl<A: Path, B: Path<Base = A::Type>> Path for Then<A, B> {
    type Base = A::Base;
    type Type = B::Type;
    const OFFSET: usize = A::OFFSET + B::OFFSET;
}

/// A struct that starts with a `T`, like every pntOS struct starts with the
/// one it extends. A pointer to it is also a pointer to the `T`.
///
/// [`Starts::AT_START`] fails the build if `Path` isn't at offset 0.
pub trait Starts<T> {
    /// The field, or chain of fields, that is the `T`.
    type Path: Path<Base = Self, Type = T>;

    /// Evaluate in a `const` block before casting `*Self` to `*T`.
    const AT_START: () = assert!(
        <Self::Path as Path>::OFFSET == 0,
        "a `Starts` path must be at offset 0"
    );
}

/// An integer type used as an element count.
pub trait Count: Copy + private::Sealed {
    /// This count as a `usize`, or `None` if it does not fit.
    fn to_usize(self) -> Option<usize>;
    /// The count for `n` elements, or `None` if it does not fit.
    fn from_usize(n: usize) -> Option<Self>;
}

macro_rules! count {
    ($($t:ty),*) => {$(
        impl private::Sealed for $t {}

        impl Count for $t {
            fn to_usize(self) -> Option<usize> {
                if (self as u128) <= usize::MAX as u128 {
                    Some(self as usize)
                } else {
                    None
                }
            }

            fn from_usize(n: usize) -> Option<Self> {
                if (n as u128) <= <$t>::MAX as u128 {
                    Some(n as $t)
                } else {
                    None
                }
            }
        }
    )*};
}
count!(u8, u16, u32, u64, usize);

/// How long an [`Array`] field is, computed from its struct's count fields.
///
/// [`Build::finish`] checks against `len` and [`array()`] reads `len`
/// elements, so it must return the same length both times. Sealed, and every
/// impl only reads count fields.
pub trait Extent: private::Sealed {
    /// The struct with the count fields.
    type Base;

    /// The length, or `None` if it overflows or isn't defined.
    fn len(base: &Self::Base) -> Option<usize>;
}

/// An extent whose count fields a [`Build`] can set from the array length.
pub trait Fill: Extent {
    /// Write the count fields for an array of `len` elements.
    fn fill<'a, C: Checks<Self::Base>>(
        build: Build<'a, Self::Base, C>,
        len: usize,
    ) -> Result<Build<'a, Self::Base, C>, LayoutError>;
}

/// The count in `F`.
pub struct Of<F>(PhantomData<F>);

/// The count in `F`, squared.
pub struct Square<F>(PhantomData<F>);

/// The counts in `A` and `B`, multiplied.
pub struct Product<A, B>(PhantomData<(A, B)>);

/// A fixed length.
pub struct Fixed<B, const N: usize>(PhantomData<B>);

impl<F> private::Sealed for Of<F> {}

impl<F, N> Extent for Of<F>
where
    F: Field<Type = Shape<N>>,
    N: Count,
{
    type Base = F::Base;

    fn len(base: &F::Base) -> Option<usize> {
        project::<F>(base).get().to_usize()
    }
}

impl<F, N> Fill for Of<F>
where
    F: Field<Type = Shape<N>>,
    N: Count + PartialEq,
{
    fn fill<'a, C: Checks<F::Base>>(
        build: Build<'a, F::Base, C>,
        len: usize,
    ) -> Result<Build<'a, F::Base, C>, LayoutError> {
        let n = N::from_usize(len).ok_or(LayoutError::Overflow { len })?;
        build.shape::<F, N>(n)
    }
}

impl<F> private::Sealed for Square<F> {}

impl<F, N> Extent for Square<F>
where
    F: Field<Type = Shape<N>>,
    N: Count,
{
    type Base = F::Base;

    fn len(base: &F::Base) -> Option<usize> {
        let n = project::<F>(base).get().to_usize()?;
        n.checked_mul(n)
    }
}

impl<A, B> private::Sealed for Product<A, B> {}

impl<A, B, N, M> Extent for Product<A, B>
where
    A: Field<Type = Shape<N>>,
    B: Field<Base = A::Base, Type = Shape<M>>,
    N: Count,
    M: Count,
{
    type Base = A::Base;

    fn len(base: &A::Base) -> Option<usize> {
        let a = project::<A>(base).get().to_usize()?;
        let b = project::<B>(base).get().to_usize()?;
        a.checked_mul(b)
    }
}

impl<B, const N: usize> private::Sealed for Fixed<B, N> {}

impl<B, const N: usize> Extent for Fixed<B, N> {
    type Base = B;

    fn len(_: &B) -> Option<usize> {
        Some(N)
    }
}

/// A struct's array, string or reference is invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LayoutError {
    /// Null, with a non-zero extent.
    Null {
        /// The extent.
        len: usize,
    },
    /// The extent overflows `usize`, or a length doesn't fit its count field.
    Overflow {
        /// The length.
        len: usize,
    },
    /// An array's length doesn't match its extent.
    Length {
        /// The C struct.
        base: &'static str,
        /// The extent, or `None` if it overflows.
        extent: Option<usize>,
        /// The length of the array.
        len: usize,
    },
    /// Two arrays set the same count to different values.
    Conflict {
        /// The C struct.
        base: &'static str,
        /// The offset of the count field.
        offset: usize,
    },
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null { len } => write!(f, "a null array with {len} elements"),
            Self::Overflow { len } => write!(f, "{len} elements overflow the count field"),
            Self::Length { base, extent, len } => match extent {
                Some(n) => write!(
                    f,
                    "`{base}` has an array of {len} elements for a count of {n}"
                ),
                None => write!(
                    f,
                    "`{base}` has an array of {len} elements and its count overflows"
                ),
            },
            Self::Conflict { base, offset } => write!(
                f,
                "`{base}` has two arrays with different counts for the field at byte {offset}"
            ),
        }
    }
}

impl core::error::Error for LayoutError {}

/// The values in `base`'s array field `F`.
pub fn array<F, T, E>(base: &F::Base) -> Result<&[T], LayoutError>
where
    F: Field<Type = Array<T, E>>,
    E: Extent<Base = F::Base>,
{
    let field = project::<F>(base);
    let len = E::len(base).ok_or(LayoutError::Overflow { len: usize::MAX })?;
    match NonNull::new(field.ptr.0) {
        // SAFETY: by the module invariant, a non-null pointer has
        // `E::len(base)` values that outlive `base`.
        Some(ptr) => Ok(unsafe { core::slice::from_raw_parts(ptr.as_ptr(), len) }),
        None if len == 0 => Ok(&[]),
        None => Err(LayoutError::Null { len }),
    }
}

/// A [`Build`] with no arrays, so nothing to check.
pub struct NoArrays;

/// A [`Build`] with arrays for [`Build::finish`] to check.
pub struct Arrays<B>(Vec<state::Check<B>>);

/// Whether a [`Build`] has arrays: [`NoArrays`] or [`Arrays`].
pub trait Checks<B>: state::Sealed<B> {}

impl<B> Checks<B> for NoArrays {}

impl<B> Checks<B> for Arrays<B> {}

mod state {
    /// A check for `Build::finish` to run on one array.
    pub struct Check<B> {
        pub(super) len: usize,
        pub(super) null: bool,
        pub(super) extent: fn(&B) -> Option<usize>,
    }

    pub trait Sealed<B> {
        fn into_checks(self) -> alloc::vec::Vec<Check<B>>;
    }

    impl<B> Sealed<B> for super::NoArrays {
        fn into_checks(self) -> alloc::vec::Vec<Check<B>> {
            alloc::vec::Vec::new()
        }
    }

    impl<B> Sealed<B> for super::Arrays<B> {
        fn into_checks(self) -> alloc::vec::Vec<Check<B>> {
            self.0
        }
    }
}

/// Builds a `B` whose pointers are valid for `'a`.
///
/// Start from an owned struct, set fields, then call [`Build::finish`].
/// `finish` becomes fallible after the first [`Build::array`], when `C` goes
/// from [`NoArrays`] to [`Arrays`].
pub struct Build<'a, B, C = NoArrays> {
    value: B,
    checks: C,
    shapes: Vec<usize>,
    borrows: PhantomData<&'a ()>,
}

impl<'a, B: Default> Default for Build<'a, B> {
    fn default() -> Self {
        Self::new(B::default())
    }
}

impl<'a, B> Build<'a, B> {
    /// Start from `value`. An owned struct only has null pointers, so it's
    /// valid for any `'a`.
    pub fn new(value: B) -> Self {
        Self {
            value,
            checks: NoArrays,
            shapes: Vec::new(),
            borrows: PhantomData,
        }
    }

    /// The finished struct. Nothing to check without arrays.
    pub fn finish(self) -> Built<'a, B> {
        Built(self.value, PhantomData)
    }
}

impl<'a, B> Build<'a, B, Arrays<B>> {
    /// Check every array against its extent.
    pub fn finish(self) -> Result<Built<'a, B>, LayoutError> {
        for check in &self.checks.0 {
            let extent = (check.extent)(&self.value);
            // A null array passes. Reading it fails instead.
            if !check.null && extent != Some(check.len) {
                return Err(LayoutError::Length {
                    base: core::any::type_name::<B>(),
                    extent,
                    len: check.len,
                });
            }
        }
        Ok(Built(self.value, PhantomData))
    }
}

impl<'a, B, C: Checks<B>> Build<'a, B, C> {
    /// Set a plain field. Typed fields have their own setters.
    pub fn set<F: Field<Base = B>>(mut self, value: F::Type) -> Self {
        *project_mut::<F>(&mut self.value) = value;
        self
    }

    /// Set a struct field from a finished build.
    pub fn nest<F: Field<Base = B>>(mut self, value: Built<'a, F::Type>) -> Self {
        *project_mut::<F>(&mut self.value) = value.0;
        self
    }

    /// Set a count. Setting it again to a different value fails.
    pub fn shape<F, N>(mut self, n: N) -> Result<Self, LayoutError>
    where
        F: Field<Base = B, Type = Shape<N>>,
        N: PartialEq + Copy,
    {
        if self.shapes.contains(&F::OFFSET) {
            if project::<F>(&self.value).0 != n {
                return Err(LayoutError::Conflict {
                    base: core::any::type_name::<B>(),
                    offset: F::OFFSET,
                });
            }
        } else {
            self.shapes.push(F::OFFSET);
            project_mut::<F>(&mut self.value).0 = n;
        }
        Ok(self)
    }

    /// Point an array field at `values` and set its counts. An empty slice
    /// becomes null.
    pub fn array<F, T, E>(mut self, values: &'a [T]) -> Build<'a, B, Arrays<B>>
    where
        F: Field<Base = B, Type = Array<T, E>>,
        E: Extent<Base = B>,
    {
        let null = values.is_empty();
        project_mut::<F>(&mut self.value).ptr = Shared(if null {
            core::ptr::null_mut()
        } else {
            values.as_ptr().cast_mut()
        });
        let mut checks = self.checks.into_checks();
        checks.push(state::Check {
            len: values.len(),
            null,
            extent: E::len,
        });
        Build {
            value: self.value,
            checks: Arrays(checks),
            shapes: self.shapes,
            borrows: PhantomData,
        }
    }

    /// Point an array field at `values` and set its count.
    pub fn filled<F, T, E>(self, values: &'a [T]) -> Result<Build<'a, B, Arrays<B>>, LayoutError>
    where
        F: Field<Base = B, Type = Array<T, E>>,
        E: Extent<Base = B> + Fill,
    {
        E::fill(self, values.len()).map(|b| b.array::<F, T, E>(values))
    }

    /// Point a string field at `value`, or null.
    pub fn str<F: Field<Base = B, Type = Str>>(mut self, value: Option<&'a CStr>) -> Self {
        project_mut::<F>(&mut self.value).0 =
            Shared(value.map_or(core::ptr::null_mut(), |s| s.as_ptr().cast_mut()));
        self
    }

    /// Point a reference field at `value`, or null.
    pub fn reference<F, T>(mut self, value: Option<&'a T>) -> Self
    where
        F: Field<Base = B, Type = Ref<T>>,
    {
        project_mut::<F>(&mut self.value).0 =
            Shared(value.map_or(core::ptr::null_mut(), |v| core::ptr::from_ref(v).cast_mut()));
        self
    }

    /// Point a reference field at a `D` that starts with its `T`, or null.
    /// The pointer keeps the whole `D`'s provenance, so it can be cast back.
    pub fn prefix<F, T, D>(mut self, value: Option<&'a D>) -> Self
    where
        F: Field<Base = B, Type = Ref<T>>,
        D: Starts<T>,
    {
        const { D::AT_START };
        project_mut::<F>(&mut self.value).0 = Shared(value.map_or(core::ptr::null_mut(), |v| {
            core::ptr::from_ref(v).cast::<T>().cast_mut()
        }));
        self
    }

    /// Point a reference field at a managed value, or null. Uses `value`'s own
    /// pointer, since `inc_ref` writes through it.
    pub fn handle<F, T>(mut self, value: Option<&'a ForeignRef<T>>) -> Self
    where
        F: Field<Base = B, Type = Ref<T>>,
        T: Managed,
    {
        project_mut::<F>(&mut self.value).0 =
            Shared(value.map_or(core::ptr::null_mut(), ForeignRef::as_ptr));
        self
    }
}

/// A struct from a [`Build`], with pointers valid for `'a`.
#[repr(transparent)]
pub struct Built<'a, B>(B, PhantomData<&'a ()>);

impl<B> Deref for Built<'_, B> {
    type Target = B;

    fn deref(&self) -> &B {
        &self.0
    }
}

impl<B: fmt::Debug> fmt::Debug for Built<'_, B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<'a, B> Built<'a, B> {
    /// Wrap a struct from C.
    ///
    /// # Safety
    ///
    /// Every pointer must be null or valid for `'a`, and every non-null array
    /// as long as its extent specifies.
    pub const unsafe fn from_c(value: B) -> Self {
        Self(value, PhantomData)
    }

    /// Unwrap a slice of built structs.
    pub fn structs(built: &'a [Self]) -> &'a [B] {
        // SAFETY: `Self` is `repr(transparent)` over `B`.
        unsafe { core::slice::from_raw_parts(built.as_ptr().cast::<B>(), built.len()) }
    }

    /// The struct, for the export code, which keeps the borrows alive.
    pub(crate) fn into_inner(self) -> B {
        self.0
    }
}

/// An invariant lifetime tying an array argument to its count.
type Brand<'id> = PhantomData<fn(&'id ()) -> &'id ()>;

/// An array argument: a pointer to `T`s valid for `'id`, or null.
///
/// Its count is the [`Counted`] argument with the same `'id`. Each array gets
/// its own `'id`, so it can't be read with another array's count. Rust
/// callers get one from [`lend`] or [`lend_counted`].
#[repr(transparent)]
pub struct Ptr<'id, T> {
    ptr: *mut T,
    _brand: Brand<'id>,
    _values: PhantomData<&'id [T]>,
}

impl<T> Ptr<'_, T> {
    /// Whether the pointer is null, meaning the array is missing.
    pub fn is_null(&self) -> bool {
        self.ptr.is_null()
    }
}

impl<T> fmt::Debug for Ptr<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ptr({:p})", self.ptr)
    }
}

/// The count for the [`Ptr`] arguments with the same `'id`.
///
/// `C` is the count itself, or the argument that provides it, like a plugin
/// array with one resource location per plugin.
#[repr(transparent)]
#[derive(Debug)]
pub struct Counted<'id, C> {
    count: C,
    _brand: Brand<'id>,
}

/// A `size_t` array count.
pub type Len<'id> = Counted<'id, usize>;

impl<C> Counted<'_, C> {
    /// The count.
    pub fn get(&self) -> &C {
        &self.count
    }

    /// The count, by value.
    pub fn into_inner(self) -> C {
        self.count
    }
}

/// An argument that provides an array's length.
pub trait Counts: counts::Sealed {
    /// The number of elements.
    fn count(&self) -> usize;
}

pub(crate) mod counts {
    /// Sealed, since [`super::slice`] trusts the count.
    pub trait Sealed {}
}

impl counts::Sealed for usize {}

impl Counts for usize {
    fn count(&self) -> usize {
        *self
    }
}

/// A callback's `void* receiver`, passed back as its first argument.
///
/// The receiver and callback share an `'id`, so a callback can only be given
/// the receiver it came with.
#[repr(transparent)]
pub struct Context<'id> {
    ptr: *mut c_void,
    _brand: Brand<'id>,
}

impl<'id> Context<'id> {
    /// The receiver's address, which `remove_notify` compares.
    pub fn addr(&self) -> usize {
        self.ptr.addr()
    }

    /// The receiver pointer.
    pub fn as_ptr(&self) -> *mut c_void {
        self.ptr
    }

    /// Wrap a callback receiver.
    ///
    /// # Safety
    ///
    /// Only pass it to the callback it came with, or to one that doesn't
    /// dereference it.
    pub unsafe fn from_raw(ptr: *mut c_void) -> Self {
        Self {
            ptr,
            _brand: PhantomData,
        }
    }
}

impl fmt::Debug for Context<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Context({:p})", self.ptr)
    }
}

/// Read an array argument. Null with a count of 0 is an empty array.
pub fn slice<'id, T, C: Counts>(
    ptr: Ptr<'id, T>,
    count: &Counted<'id, C>,
) -> Result<&'id [T], LayoutError> {
    let len = count.count.count();
    match NonNull::new(ptr.ptr) {
        // SAFETY: the shared brand means both come from the same call. From C,
        // the header requires `len` values valid for the call. From Rust,
        // `lend` made both from one slice.
        Some(p) => Ok(unsafe { core::slice::from_raw_parts(p.as_ptr(), len) }),
        None if len == 0 => Ok(&[]),
        None => Err(LayoutError::Null { len }),
    }
}

/// Call `f` with `values` as an array argument and count. An empty slice
/// becomes null.
pub fn lend<T, R>(values: &[T], f: impl for<'id> FnOnce(Ptr<'id, T>, Len<'id>) -> R) -> R {
    lend_opt(Some(values), f)
}

/// Like [`lend`], with `None` as null.
pub fn lend_opt<T, R>(
    values: Option<&[T]>,
    f: impl for<'id> FnOnce(Ptr<'id, T>, Len<'id>) -> R,
) -> R {
    let values = values.unwrap_or_default();
    f(param(values), brand(values.len()))
}

/// Call `f` with `values` as an array argument counted by another argument,
/// `count`. `None` becomes null. Fails if the lengths don't match.
pub fn lend_counted<C: Counts, T, R>(
    count: C,
    values: Option<&[T]>,
    f: impl for<'id> FnOnce(Counted<'id, C>, Ptr<'id, T>) -> R,
) -> Result<R, LayoutError> {
    let len = values.map_or(0, <[T]>::len);
    if values.is_some() && len != count.count() {
        return Err(LayoutError::Length {
            base: "a counted parameter",
            extent: Some(count.count()),
            len,
        });
    }
    Ok(f(brand(count), param(values.unwrap_or_default())))
}

fn param<'id, T>(values: &'id [T]) -> Ptr<'id, T> {
    Ptr {
        ptr: if values.is_empty() {
            core::ptr::null_mut()
        } else {
            values.as_ptr().cast_mut()
        },
        _brand: PhantomData,
        _values: PhantomData,
    }
}

fn brand<'id, C>(count: C) -> Counted<'id, C> {
    Counted {
        count,
        _brand: PhantomData,
    }
}

/// An owned array of C strings. Entries can be null.
pub struct CStrings {
    strings: Vec<Option<CString>>,
    fields: Vec<Str>,
}

impl CStrings {
    /// Build the array. Fails if a string contains a NUL.
    pub fn new<S: AsRef<str>>(
        items: impl IntoIterator<Item = Option<S>>,
        name: &'static str,
    ) -> Result<Self, BridgeError> {
        let strings = items
            .into_iter()
            .map(|s| s.map(|s| c_string(s.as_ref(), name)).transpose())
            .collect::<Result<Vec<_>, _>>()?;
        let fields = strings
            .iter()
            .map(|s: &Option<CString>| {
                Str(Shared(
                    s.as_ref()
                        .map_or(core::ptr::null_mut(), |s| s.as_ptr().cast_mut()),
                ))
            })
            .collect();
        Ok(Self { strings, fields })
    }

    /// The array for passing to C, valid as long as `self`. Null if empty.
    pub fn as_ptr(&self) -> *mut *mut c_char {
        if self.fields.is_empty() {
            return core::ptr::null_mut();
        }
        self.fields.as_ptr().cast::<*mut c_char>().cast_mut()
    }

    /// The array, for an [`Array<Str, E>`] field.
    pub fn fields(&self) -> &[Str] {
        &self.fields
    }

    /// The array, for a [`Ptr`] argument.
    pub fn params(&self) -> &[Option<CStrRef<'_>>] {
        // SAFETY: `Str` and `Option<CStrRef>` are both `repr(transparent)`
        // over a nullable C string pointer, and every non-null pointer is
        // into `self.strings`.
        unsafe { core::slice::from_raw_parts(self.fields.as_ptr().cast(), self.fields.len()) }
    }

    /// The number of strings.
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// Whether there are no strings.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// The strings, `None` for null entries.
    pub fn iter(&self) -> impl Iterator<Item = Option<&CStr>> {
        self.strings.iter().map(Option::as_deref)
    }
}

impl fmt::Debug for CStrings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// Owns the data that built structs point into. Allocations are only freed
/// when the arena is, so a slice from [`Arena::alloc`] lasts as long as the
/// arena.
#[derive(Default)]
pub struct Arena {
    blocks: Mutex<Vec<Box<dyn Any + Send + Sync>>>,
}

impl Arena {
    /// An empty arena.
    pub fn new() -> Self {
        Self::default()
    }

    /// Move `values` into the arena.
    pub fn alloc<T: Any + Send + Sync>(&self, values: Vec<T>) -> &[T] {
        if values.is_empty() {
            return &[];
        }
        // Kept as a `Vec`: moving a `Box<[T]>` would assert unique access and
        // invalidate `ptr` under stacked borrows.
        let ptr = NonNull::from(values.as_slice());
        self.blocks().push(Box::new(values));
        // SAFETY: the buffer doesn't move with the `Vec`, is only freed with
        // the arena, and nothing takes `&mut` to it after this.
        unsafe { ptr.as_ref() }
    }

    /// Move finished builds into the arena.
    pub fn alloc_built<'a, B: Any + Send + Sync>(&'a self, values: Vec<Built<'a, B>>) -> &'a [B] {
        let values: Vec<B> = values.into_iter().map(|b| b.0).collect();
        self.alloc(values)
    }

    /// Copy `s` into the arena, or `None` if it contains a NUL.
    pub fn alloc_str(&self, s: &str) -> Option<&CStr> {
        let s = CString::new(s).ok()?;
        let bytes = self.alloc(s.into_bytes_with_nul());
        CStr::from_bytes_with_nul(bytes).ok()
    }

    /// The number of allocations.
    pub fn len(&self) -> usize {
        self.blocks().len()
    }

    /// Whether the arena has no allocations.
    pub fn is_empty(&self) -> bool {
        self.blocks().is_empty()
    }

    /// The allocations. Poisoning is ignored: a panic elsewhere can't leave
    /// the list inconsistent.
    fn blocks(&self) -> std::sync::MutexGuard<'_, Vec<Box<dyn Any + Send + Sync>>> {
        self.blocks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fields! {
        #[repr(C)]
        #[derive(Debug, Default)]
        pub(crate) struct Matrix {
            rows: Shape<usize>,
            cols: Shape<usize>,
            data: Array<f64, Product<field_of!(Matrix, rows), field_of!(Matrix, cols)>>,
        }

        #[repr(C)]
        #[derive(Debug, Default)]
        pub(crate) struct Obs {
            num_obs: Shape<u8>,
            values: Array<f64, Of<field_of!(Obs, num_obs)>>,
            covariance: Array<f64, Square<field_of!(Obs, num_obs)>>,
            label: Str,
            names: Array<Str, Of<field_of!(Obs, num_obs)>>,
        }
    }

    #[test]
    fn a_built_array_reads_back() {
        let data = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let m = Build::<Matrix>::default()
            .shape::<field_of!(Matrix, rows), _>(2)
            .and_then(|b| b.shape::<field_of!(Matrix, cols), _>(3))
            .map(|b| b.array::<field_of!(Matrix, data), _, _>(&data))
            .and_then(|b| b.finish())
            .expect("a 2x3 matrix with 6 values");
        assert_eq!(array::<field_of!(Matrix, data), _, _>(&m), Ok(&data[..]));
    }

    #[test]
    fn a_length_other_than_the_extent_fails() {
        let data = [1.0, 2.0];
        let out = Build::<Matrix>::default()
            .shape::<field_of!(Matrix, rows), _>(2)
            .and_then(|b| b.shape::<field_of!(Matrix, cols), _>(3))
            .map(|b| b.array::<field_of!(Matrix, data), _, _>(&data))
            .and_then(|b| b.finish());
        assert!(matches!(
            out,
            Err(LayoutError::Length {
                extent: Some(6),
                len: 2,
                ..
            })
        ));
    }

    #[test]
    fn arrays_that_share_a_count_must_agree() {
        let values = [1.0, 2.0];
        let covariance = [1.0, 0.0, 0.0, 1.0];
        let arena = Arena::new();
        let label = arena.alloc_str("obs");
        let names = CStrings::new([Some("x"), None], "names").expect("no NUL");
        let obs = Build::<Obs>::default()
            .filled::<field_of!(Obs, values), _, _>(&values)
            .map(|b| b.array::<field_of!(Obs, covariance), _, _>(&covariance))
            .and_then(|b| b.filled::<field_of!(Obs, names), _, _>(names.fields()))
            .map(|b| b.str::<field_of!(Obs, label)>(label))
            .and_then(|b| b.finish())
            .expect("two values, a 2x2 covariance and two names");
        assert_eq!(obs.num_obs.get(), 2);
        assert_eq!(
            array::<field_of!(Obs, covariance), _, _>(&obs),
            Ok(&covariance[..])
        );
        assert_eq!(obs.label.get(), Some(c"obs"));
        let names = array::<field_of!(Obs, names), _, _>(&obs).expect("two names");
        assert_eq!(names[0].get(), Some(c"x"));
        assert_eq!(names[1].get(), None);

        let three = [1.0, 2.0, 3.0];
        let out = Build::<Obs>::default()
            .filled::<field_of!(Obs, values), _, _>(&values)
            .and_then(|b| b.filled::<field_of!(Obs, names), _, _>(&[]))
            .map(|b| b.array::<field_of!(Obs, covariance), _, _>(&three));
        let out = out.and_then(|b| b.finish());
        assert!(matches!(
            out,
            Err(LayoutError::Conflict { .. }) | Err(LayoutError::Length { .. })
        ));
    }

    #[test]
    fn a_count_that_overflows_its_field_fails() {
        let values = vec![0.0; 256];
        let out = Build::<Obs>::default().filled::<field_of!(Obs, values), _, _>(&values);
        assert!(matches!(out, Err(LayoutError::Overflow { len: 256 })));
    }

    #[test]
    fn a_null_array_with_a_count_does_not_read() {
        let built = Build::<Obs>::default()
            .shape::<field_of!(Obs, num_obs), _>(3)
            .expect("one write of the count")
            .finish();
        assert_eq!(
            array::<field_of!(Obs, values), _, _>(&built),
            Err(LayoutError::Null { len: 3 })
        );
    }

    #[test]
    fn nested_builds_go_into_an_arena() {
        let arena = Arena::new();
        let values = arena.alloc(vec![7.0]);
        let inner = Build::<Obs>::default()
            .filled::<field_of!(Obs, values), _, _>(values)
            .map(|b| b.array::<field_of!(Obs, covariance), _, _>(&[1.0]))
            .and_then(|b| b.finish())
            .expect("one value");
        let list = arena.alloc_built(vec![inner]);
        assert_eq!(
            array::<field_of!(Obs, values), _, _>(&list[0]),
            Ok(&[7.0][..])
        );
    }
}

/// Kani proofs of what this module's `unsafe` code relies on. Run with
/// `mise run kani`.
#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::field_of;

    fields! {
        /// A struct with one array of each extent kind.
        #[repr(C)]
        #[derive(Default)]
        pub(crate) struct Obs {
            n: Shape<u8>,
            m: Shape<usize>,
            of: Array<u16, Of<field_of!(Obs, n)>>,
            square: Array<u16, Square<field_of!(Obs, n)>>,
            product: Array<u8, Product<field_of!(Obs, m), field_of!(Obs, n)>>,
        }
    }

    type N = field_of!(Obs, n);
    type M = field_of!(Obs, m);
    type OfF = field_of!(Obs, of);
    type SquareF = field_of!(Obs, square);
    type ProductF = field_of!(Obs, product);

    /// Any prefix of `buf` up to `max` long.
    fn prefix<T>(buf: &[T], max: usize) -> &[T] {
        let len: usize = kani::any();
        kani::assume(len <= max && len <= buf.len());
        &buf[..len]
    }

    /// `array` reads back what the build wrote. Empty arrays are null, so
    /// reading one may also fail.
    fn reads_back<T>(read: Result<&[T], LayoutError>, values: &[T]) {
        match read {
            Ok(got) => {
                assert!(got.len() == values.len());
                assert!(values.is_empty() || got.as_ptr() == values.as_ptr());
            }
            Err(LayoutError::Null { .. } | LayoutError::Overflow { .. }) => {
                assert!(values.is_empty());
            }
            Err(_) => panic!("a built struct has no other error"),
        }
    }

    /// Every count type round-trips lengths that fit and rejects ones that
    /// don't.
    #[kani::proof]
    fn counts_round_trip_or_refuse() {
        fn check<N: Count + Into<u128>>(max: N) {
            let n: usize = kani::any();
            match N::from_usize(n) {
                Some(c) => assert!(c.to_usize() == Some(n)),
                None => assert!(n as u128 > max.into()),
            }
        }
        check(u8::MAX);
        check(u16::MAX);
        check(u32::MAX);
        check(u64::MAX);
    }

    /// For any counts from C, the extent is the product of the counts or
    /// `Overflow`, never a wrapped product.
    #[kani::proof]
    fn an_extent_is_the_product_or_overflow() {
        let n: u8 = kani::any();
        let m: usize = kani::any();
        // SAFETY: the arrays are null, which is valid for any count.
        let obs = Obs {
            n: unsafe { Shape::from_raw(n) },
            m: unsafe { Shape::from_raw(m) },
            ..Default::default()
        };
        let n = usize::from(n);
        match array::<ProductF, _, _>(&obs) {
            Err(LayoutError::Overflow { .. }) => assert!(m.checked_mul(n).is_none()),
            Err(LayoutError::Null { len }) => assert!(Some(len) == m.checked_mul(n) && len > 0),
            Ok(values) => assert!(values.is_empty() && m.checked_mul(n) == Some(0)),
            Err(_) => panic!("a read gives no other error"),
        }
        match array::<SquareF, _, _>(&obs) {
            Err(LayoutError::Null { len }) => assert!(len == n * n && len > 0),
            Ok(values) => assert!(values.is_empty() && n == 0),
            Err(_) => panic!("a `u8` count does not overflow its square"),
        }
    }

    /// `finish` accepts an array exactly when it's empty or as long as its
    /// extent, and then it reads back unchanged.
    fn finish_reads_back<F, T, E>(
        values: &[T],
        counts: impl FnOnce(Build<'_, Obs, Arrays<Obs>>) -> Build<'_, Obs, Arrays<Obs>>,
        extent: Option<usize>,
    ) where
        F: Field<Base = Obs, Type = Array<T, E>>,
        E: Extent<Base = Obs>,
    {
        let build = counts(Build::<Obs>::default().array::<F, _, _>(values));
        let consistent = values.is_empty() || extent == Some(values.len());
        match build.finish() {
            Ok(built) => {
                assert!(consistent);
                reads_back(array::<F, _, _>(&built), values);
            }
            Err(_) => assert!(!consistent),
        }
    }

    #[kani::proof]
    fn a_finished_build_reads_back_an_array_of_count_length() {
        let buf = [7u16; 3];
        let n: u8 = kani::any();
        finish_reads_back::<OfF, _, _>(
            prefix(&buf, 3),
            |b| b.shape::<N, _>(n).unwrap(),
            Some(usize::from(n)),
        );
    }

    #[kani::proof]
    fn a_finished_build_reads_back_an_array_of_square_length() {
        let buf = [7u16; 4];
        let n: u8 = kani::any();
        let n2 = usize::from(n) * usize::from(n);
        finish_reads_back::<SquareF, _, _>(
            prefix(&buf, 4),
            |b| b.shape::<N, _>(n).unwrap(),
            Some(n2),
        );
    }

    #[kani::proof]
    fn a_finished_build_reads_back_an_array_of_product_length() {
        let buf = [9u8; 4];
        let n: u8 = kani::any();
        let m: usize = kani::any();
        finish_reads_back::<ProductF, _, _>(
            prefix(&buf, 4),
            |b| b.shape::<N, _>(n).and_then(|b| b.shape::<M, _>(m)).unwrap(),
            m.checked_mul(usize::from(n)),
        );
    }

    /// `finish` checks against the final counts, even ones set after the
    /// array.
    #[kani::proof]
    fn finish_checks_the_counts_after_the_last_write() {
        let buf = [7u16; 3];
        let values = prefix(&buf, 3);
        let n: u8 = kani::any();
        let build = Build::<Obs>::default()
            .array::<OfF, _, _>(values)
            .shape::<N, _>(n)
            .unwrap();
        let consistent = values.is_empty() || usize::from(n) == values.len();
        assert!(build.finish().is_ok() == consistent);
    }

    /// Setting a count twice must use the same value.
    #[kani::proof]
    fn a_count_written_twice_must_agree() {
        let (a, b): (u8, u8) = (kani::any(), kani::any());
        let built = Build::<Obs>::default()
            .shape::<N, _>(a)
            .and_then(|build| build.shape::<N, _>(b));
        assert!(built.is_ok() == (a == b));
    }

    /// `lend` round-trips a slice, and `lend_counted` rejects a length
    /// mismatch.
    #[kani::proof]
    fn a_lent_parameter_reads_back_and_a_wrong_count_is_refused() {
        let buf = [3u32; 4];
        let values = prefix(&buf, 4);
        lend(values, |ptr, len| reads_back(slice(ptr, &len), values));

        let count: usize = kani::any();
        let lent = lend_counted(count, Some(values), |count, ptr| {
            reads_back(slice(ptr, &count), values);
        });
        assert!(lent.is_ok() == (count == values.len()));
    }
}
