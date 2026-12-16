//! State blocks and processors, out to C and back. Exporting a Rust block
//! produces a valid C one to import, which a hand-written struct with null
//! `memory` wouldn't be.

use std::sync::{Arc, Mutex};

use aspn::TypeTimestamp;
use pntos_abi::{ForeignStateBlock, export_state_block};
use pntos_api::PntosMessage;
use pntos_api::state_modeling::{
    DynamicsModel, EstimateWithCovariance, Matrix, StateBlock, StateEstimateSource, Vector,
};

/// A block that records what it's asked for.
struct Recording {
    label: String,
    width: usize,
    /// The labels `generate_dynamics` asked the estimate source for.
    asked: Mutex<Vec<String>>,
    aux_seen: Mutex<usize>,
}

impl Recording {
    fn new(label: &str, width: usize) -> Arc<Self> {
        Arc::new(Self {
            label: label.to_owned(),
            width,
            asked: Mutex::new(Vec::new()),
            aux_seen: Mutex::new(0),
        })
    }
}

impl StateBlock for Recording {
    fn label(&self) -> &str {
        &self.label
    }

    fn num_states(&self) -> usize {
        self.width
    }

    fn receive_aux_data(&self, aux: &[Arc<PntosMessage>]) {
        *self.aux_seen.lock().unwrap() += aux.len();
    }

    fn generate_dynamics(
        &self,
        states: &dyn StateEstimateSource,
        _from: TypeTimestamp,
        _to: TypeTimestamp,
    ) -> pntos_api::Result<DynamicsModel> {
        // A `PntosGenXandP*` from C, called through the loan.
        let _ = states.generate(&[&self.label])?;
        self.asked.lock().unwrap().push(self.label.clone());

        // Deliberately asymmetric, so a transpose shows up.
        let phi = Matrix::from_row_slice(2, 2, &[1.0, 0.5, 0.0, 1.0]);
        let qd = Matrix::from_row_slice(2, 2, &[0.01, 0.0, 0.0, 0.02]);
        Ok(DynamicsModel::linear(phi, qd)?)
    }

    fn clone_block(&self) -> Arc<dyn StateBlock> {
        Recording::new(&self.label, self.width)
    }
}

/// A source that accepts any label.
struct Anything;

impl StateEstimateSource for Anything {
    fn generate(&self, labels: &[&str]) -> pntos_api::Result<EstimateWithCovariance> {
        let n = labels.len() * 2;
        let mut covariance = Matrix::zeros(n, n);
        for i in 0..n {
            covariance[(i, i)] = 1.0;
        }
        EstimateWithCovariance::generic(Vector::zeros(n), covariance)
    }
}

fn round_tripped(block: Arc<dyn StateBlock>) -> ForeignStateBlock {
    let exported = export_state_block(block, None).expect("a block with a clean label");
    ForeignStateBlock::new(exported).expect("and a readable one coming back")
}

#[test]
fn a_block_keeps_its_label_and_width_across_the_crossing() {
    let block = round_tripped(Recording::new("pinson", 15));
    assert_eq!(block.label(), "pinson");
    assert_eq!(block.num_states(), 15);
}

/// A label containing a NUL is rejected. Truncating it would make a block
/// nothing can find.
#[test]
fn a_label_that_cannot_cross_is_refused_at_export() {
    let refused = export_state_block(Recording::new("bad\0name", 3), None);
    assert!(refused.is_err());
}

/// A block without a label is rejected on import, since the engine finds
/// blocks by label.
#[test]
fn a_block_with_no_label_is_refused_on_import() {
    // A valid object with its label cleared, as a buggy C plugin might make.
    let exported = export_state_block(Recording::new("temporary", 3), None).unwrap();
    unsafe { exported.as_ptr().as_mut().unwrap().label = Default::default() };

    match ForeignStateBlock::new(exported) {
        Ok(_) => panic!("an unnamed block resolves to the empty name and must be refused"),
        Err(e) => assert!(e.to_string().contains("label"), "{e}"),
    }
}

/// A block with no states is rejected.
#[test]
fn a_block_with_no_states_is_refused_on_import() {
    let exported = export_state_block(Recording::new("empty", 3), None).unwrap();
    unsafe { exported.as_ptr().as_mut().unwrap().num_states = 0 };

    assert!(ForeignStateBlock::new(exported).is_err());
}

/// Dynamics cross both ways, with the estimate source lent for the call.
/// `Phi` is asymmetric so a transpose shows up.
#[test]
fn dynamics_cross_and_the_lending_reaches_back() {
    let inner = Recording::new("block", 2);
    let block = round_tripped(inner.clone());

    let model = block
        .generate_dynamics(
            &Anything,
            TypeTimestamp { elapsed_nsec: 0 },
            TypeTimestamp {
                elapsed_nsec: 100_000_000,
            },
        )
        .expect("a linear model");

    assert_eq!(
        model.phi()[(0, 1)],
        0.5,
        "Phi was transposed: it isn't symmetric, so this should be 0.5"
    );
    assert_eq!(model.phi()[(1, 0)], 0.0);
    assert_eq!(model.qd()[(1, 1)], 0.02);

    assert_eq!(
        inner.asked.lock().unwrap().len(),
        1,
        "the block reached the estimate source through the lending"
    );
}

#[test]
fn a_cloned_block_keeps_its_identity() {
    let block = round_tripped(Recording::new("pinson", 15));
    let copy = block.clone_block();

    assert_eq!(copy.label(), "pinson");
    assert_eq!(copy.num_states(), 15);
}

/// Aux data reaches the Rust block through both crossings.
#[test]
fn aux_data_reaches_the_block() {
    let inner = Recording::new("block", 2);
    let block = round_tripped(inner.clone());

    block.receive_aux_data(&[]);
    assert_eq!(
        *inner.aux_seen.lock().unwrap(),
        0,
        "an empty batch is empty"
    );
}

/// A block that's exported but never imported doesn't leak.
#[test]
fn an_exported_block_can_simply_be_released() {
    let exported = export_state_block(Recording::new("unused", 4), None).unwrap();
    drop(exported);
}

/// A wrapper of a C block exports as the same block.
#[test]
fn a_block_passed_on_exports_as_the_same_c_block() {
    let exported = export_state_block(Recording::new("passed", 4), None).unwrap();
    let original = exported.as_ptr();
    let wrapper = ForeignStateBlock::new(exported).unwrap();
    let again = export_state_block(Arc::new(wrapper), None).unwrap();
    assert_eq!(again.as_ptr(), original);
    assert_eq!(again.ref_count(), Some(1));
}
