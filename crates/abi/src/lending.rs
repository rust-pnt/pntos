//! Lending a Rust borrow to C for one call.
//!
//! `generate_dynamics` gets a `&dyn StateEstimateSource` for the call, but C
//! could keep the `PntosGenXandP*` and call it later. [`lend`] revokes it when
//! the call returns, after which it returns NULL.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use pntos_api::state_modeling::{EstimateWithCovariance, StateEstimateSource};
use pntos_api::{Error, Result};

use crate::boundary::{Failure, Report};
use crate::matrix::{export_estimate, import_estimate};
use crate::memory::ForeignRef;
use crate::sys;
use crate::vtables::{ExportGenXandP, GenXandPFields, export_gen_x_and_p};

/// The borrow, or `None` once revoked, and the number of calls using it. The
/// `'static` is a lie made safe by revocation, which waits for those calls.
struct Loan {
    state: Mutex<LoanState>,
    idle: Condvar,
}

struct LoanState {
    source: Option<&'static dyn StateEstimateSource>,
    calls: usize,
}

impl Loan {
    fn lock(&self) -> MutexGuard<'_, LoanState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A borrow C can use until [`lend`] returns. The lock is not held during a
/// call, so the source can call back into the same loan.
struct Lent(Arc<Loan>);

/// No logger, so failures only show as NULL.
impl Report for Lent {
    fn report(&self, _: &'static str, _: Failure) {}
}

/// Ends one call on drop, even on unwind.
struct Call<'a>(&'a Loan);

impl Drop for Call<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.calls -= 1;
        if state.calls == 0 {
            self.0.idle.notify_all();
        }
    }
}

impl Lent {
    /// `f` on the lent source, or `None` once revoked.
    fn with<R>(&self, f: impl FnOnce(&dyn StateEstimateSource) -> R) -> Option<R> {
        let source = {
            let mut state = self.0.lock();
            let source = state.source?;
            state.calls += 1;
            source
        };
        let _call = Call(&self.0);
        Some(f(source))
    }
}

impl ExportGenXandP for Lent {
    fn generate(
        &self,
        block_labels: Vec<&str>,
    ) -> Result<Option<ForeignRef<sys::PntosEstimateWithCovariance>>> {
        // NULL for no labels, since the header only promises a result for at
        // least one. NULL once revoked.
        if block_labels.is_empty() {
            return Ok(None);
        }
        self.with(|source| source.generate(&block_labels))
            .transpose()
            .map(|ewc| ewc.map(|ewc| export_estimate(&ewc)))
    }
}

/// Revokes the borrow when [`lend`] returns or panics, and waits for calls on
/// other threads to finish.
struct Revoke(Arc<Loan>);

impl Drop for Revoke {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.source = None;
        while state.calls > 0 {
            state = self
                .0
                .idle
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Run `call` with `source` as a C `PntosGenXandP`. Any reference kept past
/// the call gets NULL.
#[allow(unsafe_code)]
pub fn lend<R>(
    source: &dyn StateEstimateSource,
    call: impl FnOnce(&ForeignRef<sys::PntosGenXandP>) -> R,
) -> R {
    // SAFETY: only the lifetime changes. `Revoke` clears it and waits for
    // every call that read it before `lend` returns or unwinds.
    let erased = unsafe {
        core::mem::transmute::<&dyn StateEstimateSource, &'static dyn StateEstimateSource>(source)
    };
    let loan = Arc::new(Loan {
        state: Mutex::new(LoanState {
            source: Some(erased),
            calls: 0,
        }),
        idle: Condvar::new(),
    });
    let _revoke = Revoke(Arc::clone(&loan));
    call(&export_gen_x_and_p(Lent(loan), GenXandPFields {}))
}

/// A C `PntosGenXandP` as a [`StateEstimateSource`].
pub struct ForeignSource(ForeignRef<sys::PntosGenXandP>);

impl ForeignSource {
    /// Wrap a C `PntosGenXandP`.
    pub fn new(source: ForeignRef<sys::PntosGenXandP>) -> Self {
        Self(source)
    }
}

impl StateEstimateSource for ForeignSource {
    /// A source [`lend`] made is called directly, with no copy through C.
    fn generate(&self, block_labels: &[&str]) -> Result<EstimateWithCovariance> {
        if let Some((lent, _)) = self.0.exported::<(Lent, GenXandPFields)>() {
            return lent
                .with(|source| source.generate(block_labels))
                .unwrap_or_else(|| Err(revoked()));
        }
        let labels: Vec<Option<&str>> = block_labels.iter().copied().map(Some).collect();
        let ewc = self.0.generate(Some(&labels))?.ok_or_else(revoked)?;
        import_estimate(&ewc)
    }
}

/// The error for a NULL estimate.
fn revoked() -> Error {
    Error::NotFound(String::from(
        "the estimate source does not have the blocks, or its loan has ended",
    ))
}
