//! Lending a borrow to C for one call. C could keep the `PntosGenXandP*`. A
//! revoked loan returns NULL, where a dangling one would be UB under Miri.

use pntos_abi::{ForeignSource, import_estimate, lend};
use pntos_api::state_modeling::{EstimateWithCovariance, Matrix, StateEstimateSource, Vector};

/// A source with one state per label, whose value is the label's position.
struct Everything;

impl StateEstimateSource for Everything {
    fn generate(&self, block_labels: &[&str]) -> pntos_api::Result<EstimateWithCovariance> {
        let n = block_labels.len();
        let estimate = Vector::from_iterator(n, (0..n).map(|i| i as f64 + 1.0));
        EstimateWithCovariance::generic(estimate, Matrix::identity(n, n))
    }
}

#[test]
fn a_lent_source_answers_while_it_is_lent() {
    let ewc = lend(&Everything, |x| {
        x.generate(Some(&[Some("a"), Some("b"), Some("c")]))
            .unwrap()
            .expect("a live loan answers")
    });
    let ewc = import_estimate(&ewc).unwrap();
    assert_eq!(ewc.estimate().len(), 3);
    assert_eq!(ewc.estimate()[2], 3.0);
}

/// A C block that keeps the pointer gets NULL once the loan ends.
#[test]
fn a_pointer_kept_past_the_loan_gets_null() {
    let kept = {
        let source = Everything;
        lend(&source, |x| x.clone())
    };
    assert!(kept.generate(Some(&[Some("a")])).unwrap().is_none());
}

/// No labels returns NULL. A result is only promised for at least one.
#[test]
fn a_call_with_no_labels_gets_null() {
    lend(&Everything, |x| {
        assert!(x.generate(None).unwrap().is_none());
    });
}

#[test]
fn a_foreign_source_reads_as_a_rust_one() {
    lend(&Everything, |x| {
        let ewc = ForeignSource::new(x.clone()).generate(&["x", "y"]).unwrap();
        assert_eq!(ewc.estimate().len(), 2);
        assert_eq!(ewc.covariance().nrows(), 2);
    });
}

#[test]
fn a_revoked_foreign_source_gives_an_error() {
    let foreign = lend(&Everything, |x| ForeignSource::new(x.clone()));
    assert!(foreign.generate(&["x"]).is_err());
}

/// A source `lend` made comes back as itself, so labels don't cross C and a
/// NUL in one is no problem.
#[test]
fn a_lent_source_is_called_directly_by_its_foreign_wrapper() {
    let ewc = lend(&Everything, |x| {
        ForeignSource::new(x.clone())
            .generate(&["fine", "also\0fine"])
            .unwrap()
    });
    assert_eq!(ewc.estimate().len(), 2);
}

/// A source that calls the loan it was lent through once more, as C code
/// holding the `PntosGenXandP*` can.
#[derive(Default)]
struct Reentrant {
    loan: std::sync::Mutex<Option<pntos_abi::ForeignRef<pntos_abi::sys::PntosGenXandP>>>,
}

impl StateEstimateSource for Reentrant {
    fn generate(&self, block_labels: &[&str]) -> pntos_api::Result<EstimateWithCovariance> {
        let loan = self.loan.lock().unwrap().take();
        if let Some(loan) = loan {
            let inner = loan.generate(Some(&[Some("inner")])).unwrap();
            assert!(inner.is_some(), "a nested call must see the live loan");
        }
        Everything.generate(block_labels)
    }
}

#[test]
fn a_source_can_call_back_into_its_own_loan() {
    let source = Reentrant::default();
    let ewc = lend(&source, |x| {
        *source.loan.lock().unwrap() = Some(x.clone());
        x.generate(Some(&[Some("outer")])).unwrap()
    });
    assert!(ewc.is_some());
}
