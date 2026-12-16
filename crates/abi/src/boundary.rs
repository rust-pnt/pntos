//! Helpers the generated thunks use to convert arguments and results.
//!
//! Array readers take the branded [`crate::layout`] types, so they're safe.
//! The only `unsafe fn` is [`receiver`].

pub(crate) use crate::layout::CStrings;
use alloc::ffi::CString;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char};
use core::fmt;
use core::marker::PhantomData;
use core::ptr::NonNull;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::BridgeError;
use crate::layout::{self, Counted, Counts, Ptr};
use crate::memory::{ForeignRef, Managed};

/// Why a call from C failed.
pub(crate) enum Failure {
    /// The Rust code returned an error.
    Error(pntos_api::Error),
    Panic,
    /// C passed null where the header requires non-null.
    Null(&'static str),
    /// C passed a string that isn't UTF-8.
    Utf8(&'static str),
}

impl From<pntos_api::Error> for Failure {
    fn from(e: pntos_api::Error) -> Self {
        Self::Error(e)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error(e) => write!(f, "failed: {e}"),
            Self::Panic => f.write_str("panicked"),
            Self::Null(name) => write!(f, "got null for `{name}`"),
            Self::Utf8(name) => write!(f, "got a `{name}` that is not UTF-8"),
        }
    }
}

/// Where an exported object reports failures, since C return values can't
/// include them.
pub(crate) trait Report {
    fn report(&self, method: &'static str, failure: Failure);
}

/// Run the body of a call from C, catching panics, since unwinding out of
/// `extern "C"` aborts. `id` and `receiver` go to the `serve_*` probes.
pub(crate) fn run<T: Report + ?Sized, R>(
    this: &T,
    method: &'static str,
    id: u32,
    receiver: *const (),
    body: impl FnOnce() -> Result<R, Failure>,
) -> Option<R> {
    crate::probe::serve_enter(id, receiver);
    let out = contain_failure(this, method, body);
    crate::probe::serve_exit(id, out.is_some());
    out
}

fn contain_failure<T: Report + ?Sized, R>(
    this: &T,
    method: &'static str,
    body: impl FnOnce() -> Result<R, Failure>,
) -> Option<R> {
    let failure = match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Ok(value)) => return Some(value),
        Ok(Err(failure)) => failure,
        Err(_) => Failure::Panic,
    };
    // `report` can call a mediator, which may panic too.
    contain((), || this.report(method, failure));
    None
}

/// What a call from C returns when it fails.
pub(crate) trait Fallback {
    fn fallback() -> Self;
}

macro_rules! fallback {
    ($($ty:ty => $value:expr),* $(,)?) => {
        $(impl Fallback for $ty {
            fn fallback() -> Self {
                $value
            }
        })*
    };
}

fallback! {
    bool => false,
    usize => 0,
    i64 => 0,
    u32 => 0,
    f64 => f64::NAN,
    crate::sys::AspnTypeTimestamp => crate::sys::AspnTypeTimestamp { elapsed_nsec: 0 },
}

/// The Rust value behind a call's receiver.
///
/// # Safety
///
/// `this` must come from [`crate::memory::export`] with C struct `O` and
/// payload `(T, F)`, and stay alive for `'a`.
pub(crate) unsafe fn receiver<'a, O, F: 'a, T: 'a>(this: *mut O) -> &'a T {
    // SAFETY: the caller guarantees the allocation and payload type.
    unsafe { &crate::memory::payload::<O, (T, F)>(this).0 }
}

/// A C string valid for `'a`, as a `char*`.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct CStrRef<'a> {
    ptr: NonNull<c_char>,
    _str: PhantomData<&'a CStr>,
}

impl<'a> CStrRef<'a> {
    /// The string, as a C `char*`.
    pub fn new(text: &'a CStr) -> Self {
        Self {
            ptr: NonNull::from(text).cast(),
            _str: PhantomData,
        }
    }

    /// The `char*`.
    pub(crate) fn as_ptr(self) -> *const c_char {
        self.ptr.as_ptr()
    }

    /// The string.
    pub fn as_c_str(self) -> &'a CStr {
        // SAFETY: `new` takes a `CStr` valid for `'a`. From C it's only ever
        // an argument, which the header requires to be a valid C string for
        // the call.
        unsafe { CStr::from_ptr(self.ptr.as_ptr()) }
    }
}

impl fmt::Debug for CStrRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_c_str().fmt(f)
    }
}

/// A nullable string argument.
pub(crate) fn opt_text<'a>(
    text: Option<CStrRef<'a>>,
    name: &'static str,
) -> Result<Option<&'a str>, Failure> {
    text.map(|t| t.as_c_str().to_str().map_err(|_| Failure::Utf8(name)))
        .transpose()
}

/// A non-null string argument.
pub(crate) fn text<'a>(text: Option<CStrRef<'a>>, name: &'static str) -> Result<&'a str, Failure> {
    opt_text(text, name)?.ok_or(Failure::Null(name))
}

/// A non-null managed argument, taking its reference.
pub(crate) fn required<M: Managed>(
    value: Option<ForeignRef<M>>,
    name: &'static str,
) -> Result<ForeignRef<M>, Failure> {
    value.ok_or(Failure::Null(name))
}

/// An array argument.
pub(crate) fn slice_param<'id, T, C: Counts>(
    values: Ptr<'id, T>,
    count: &Counted<'id, C>,
    name: &'static str,
) -> Result<&'id [T], Failure> {
    layout::slice(values, count).map_err(|_| Failure::Null(name))
}

/// A string array argument with no null entries.
pub(crate) fn str_list_param<'id, 's, C: Counts>(
    values: Ptr<'id, Option<CStrRef<'s>>>,
    count: &Counted<'id, C>,
    name: &'static str,
) -> Result<Vec<&'s str>, Failure> {
    slice_param(values, count, name)?
        .iter()
        .map(|&s| text(s, name))
        .collect()
}

/// A string array argument that may have null entries.
pub(crate) fn opt_str_list_param<'id, 's, C: Counts>(
    values: Ptr<'id, Option<CStrRef<'s>>>,
    count: &Counted<'id, C>,
    name: &'static str,
) -> Result<Vec<Option<&'s str>>, Failure> {
    slice_param(values, count, name)?
        .iter()
        .map(|&s| opt_text(s, name))
        .collect()
}

/// A C string for calling into C.
pub(crate) fn c_string(s: &str, name: &'static str) -> Result<CString, BridgeError> {
    CString::new(s).map_err(|_| BridgeError::InteriorNul(name))
}

/// Run `body`, returning `fallback` if it panics, so nothing unwinds into C.
pub(crate) fn contain<R>(fallback: R, body: impl FnOnce() -> R) -> R {
    std::panic::catch_unwind(core::panic::AssertUnwindSafe(body)).unwrap_or(fallback)
}

/// A lossy UTF-8 copy of a C string, for error messages.
pub(crate) fn lossy(s: &CStr) -> String {
    s.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct PanickingReport;

    impl Report for PanickingReport {
        fn report(&self, _method: &'static str, _failure: Failure) {
            panic!("the mediator's log panicked");
        }
    }

    #[test]
    fn a_panicking_report_does_not_unwind_into_c() {
        let failed = contain_failure(&PanickingReport, "m", || Err::<(), _>(Failure::Null("x")));
        assert!(failed.is_none());
        let panicked = contain_failure(&PanickingReport, "m", || -> Result<(), Failure> {
            panic!("the body panicked")
        });
        assert!(panicked.is_none());
    }
}
