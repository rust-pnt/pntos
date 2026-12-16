use alloc::format;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

use aspn::TypeTimestamp;

use crate::error::{Error, Result};
use crate::message::PntosMessage;
use crate::plugin::Plugin;

use super::*;

/// A labelled set of states and how to propagate them
/// (`PntosStandardStateBlock`).
pub trait StateBlock: core::any::Any + Send + Sync {
    /// The block's label, from config via [`StateModelProvider::new_block`].
    fn label(&self) -> &str;

    /// How many states the block has. Fixed for its lifetime.
    fn num_states(&self) -> usize;

    /// Auxiliary data from the engine's `give_state_block_aux_data`. May be
    /// empty. Null entries from C are already removed.
    fn receive_aux_data(&self, aux: &[Arc<PntosMessage>]);

    /// The model for propagating from `time_from` to `time_to`, linearised
    /// about the estimate at `time_from` in `states`.
    ///
    /// Fails if `states` has no estimate for this block, or if `time_from` is
    /// after `time_to`.
    fn generate_dynamics(
        &self,
        states: &dyn StateEstimateSource,
        time_from: TypeTimestamp,
        time_to: TypeTimestamp,
    ) -> Result<DynamicsModel>;

    /// An independent deep copy, for cloning an engine.
    fn clone_block(&self) -> Arc<dyn StateBlock>;
}

/// Turns a measurement into a filter update
/// (`PntosStandardMeasurementProcessor`). The engine picks the processor by
/// [`MeasurementProcessor::label`].
pub trait MeasurementProcessor: core::any::Any + Send + Sync {
    /// The processor's label.
    fn label(&self) -> &str;

    /// The blocks `H`'s columns cover, in order. The C ABI doesn't check that
    /// `H` matches.
    fn state_block_labels(&self) -> Vec<&str>;

    /// Auxiliary data from the engine. May be empty.
    fn receive_aux_data(&self, aux: &[Arc<PntosMessage>]);

    /// The measurement model for `message`, linearised about `states`: the
    /// estimate propagated to the message time, before the update, ordered as
    /// [`MeasurementProcessor::state_block_labels`].
    ///
    /// `Ok(None)` declines the measurement. `Err` means something went wrong.
    /// Both are `NULL` in C.
    fn generate_model(
        &self,
        message: &PntosMessage,
        states: &dyn StateEstimateSource,
    ) -> Result<Option<MeasurementModel>>;

    /// An independent deep copy, like [`StateBlock::clone_block`].
    fn clone_processor(&self) -> Arc<dyn MeasurementProcessor>;
}

/// Presents a block's states in another form (`PntosVirtualStateBlock`),
/// registered under [`VirtualStateBlock::target`].
///
/// The estimate maps through `f` and the covariance through its Jacobian `J`,
/// with the same terms and units in both.
pub trait VirtualStateBlock: core::any::Any + Send + Sync {
    /// The source block's label.
    fn source(&self) -> &str;

    /// The label this representation is registered under, which also
    /// identifies it.
    fn target(&self) -> &str;

    /// `(target_states, source_states)` if fixed, or `None` if they depend on
    /// aux data. Not in the C struct.
    fn dimensions(&self) -> Option<(usize, usize)> {
        None
    }

    /// Auxiliary data from the engine. May be empty.
    fn receive_aux_data(&self, aux: &[Arc<PntosMessage>]);

    /// Convert an `N`-element source estimate to the `M`-element target.
    fn convert_estimate(&self, estimate: &Vector, time: TypeTimestamp) -> Result<Vector>;

    /// The MxN Jacobian at `estimate`.
    fn jacobian(&self, estimate: &Vector, time: TypeTimestamp) -> Result<Matrix>;

    /// Convert the estimate with `convert_estimate` and the covariance with
    /// `J P J'`. Only works for [`EwcKind::Generic`]: a quaternion has four
    /// estimate rows but three covariance rows, so blocks involving attitude
    /// must override this.
    fn convert(
        &self,
        ewc: &EstimateWithCovariance,
        time: TypeTimestamp,
    ) -> Result<EstimateWithCovariance> {
        let Some((x, p)) = ewc.as_generic() else {
            return Err(Error::Unsupported(format!(
                "virtual state block `{}` was given a {:?} estimate; \
                 override `convert` to handle one",
                self.target(),
                ewc.kind()
            )));
        };
        let converted = self.convert_estimate(x, time)?;
        let j = self.jacobian(x, time)?;
        if j.ncols() != p.nrows() || j.nrows() != converted.len() {
            return Err(Error::Dimension(format!(
                "virtual state block `{}` produced a {}x{} Jacobian for a \
                 {}-state source and a {}-state target",
                self.target(),
                j.nrows(),
                j.ncols(),
                p.nrows(),
                converted.len()
            )));
        }
        EstimateWithCovariance::generic(converted, &j * p * j.transpose())
    }

    /// An independent deep copy, like [`StateBlock::clone_block`].
    fn clone_virtual_block(&self) -> Arc<dyn VirtualStateBlock>;
}

/// Creates state blocks, measurement processors and virtual state blocks
/// (`PntosStandardStateModelProvider`).
///
/// Each `new_*` method takes `kind`, an index into the matching `*_kinds`
/// list. Out of range is [`Error::NotFound`]. Instance labels come from
/// config.
pub trait StateModelProvider: core::any::Any + Send + Sync {
    /// The kinds of state block available, for
    /// [`StateModelProvider::new_block`].
    fn block_kinds(&self) -> Vec<&str>;

    /// The kinds of measurement processor available.
    fn processor_kinds(&self) -> Vec<&str>;

    /// The kinds of virtual state block available.
    fn virtual_block_kinds(&self) -> Vec<&str>;

    /// Create a state block.
    ///
    /// The block can use `engine` to add or remove states while running. It's
    /// [`Weak`] because the engine owns the block. If it won't upgrade, the
    /// block should decline. `config_group` is the registry group with the
    /// block's settings.
    fn new_block(
        &self,
        kind: usize,
        engine: Option<Weak<dyn crate::fusion::StandardFusionEngine>>,
        label: &str,
        config_group: Option<&str>,
    ) -> Result<Arc<dyn StateBlock>>;

    /// Create a measurement processor whose Jacobian covers
    /// `state_block_labels`, in order.
    fn new_processor(
        &self,
        kind: usize,
        engine: Option<Weak<dyn crate::fusion::StandardFusionEngine>>,
        label: &str,
        state_block_labels: &[&str],
        config_group: Option<&str>,
    ) -> Result<Arc<dyn MeasurementProcessor>>;

    /// Create a virtual state block. Unlike blocks it gets no engine, since it
    /// never writes to the filter.
    fn new_virtual_block(
        &self,
        kind: usize,
        source_label: &str,
        target_label: &str,
        config_group: Option<&str>,
    ) -> Result<Arc<dyn VirtualStateBlock>>;
}

/// Creates state model providers (`PntosStateModelingPlugin`). Only
/// [`FusionType::Standard`] exists in the headers.
pub trait StateModelingPlugin: Plugin {
    /// Whether this plugin supports `fusion_type`.
    fn supports(&self, fusion_type: FusionType) -> bool;

    /// A provider for `fusion_type`. Must succeed whenever
    /// [`StateModelingPlugin::supports`] is `true`, and return
    /// [`Error::Unsupported`] otherwise.
    fn new_state_model_provider(
        &self,
        fusion_type: FusionType,
    ) -> Result<Arc<dyn StateModelProvider>>;
}
