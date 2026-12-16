//! The plain-data pntOS structs: strings, arrays, matrices, estimates and
//! initial solutions.
//!
//! Constructors use [`Build`] and readers use [`layout::array`]. Readers
//! return `None` for a null array with a non-zero count.

use crate::field_of;
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::CStr;

use crate::boundary::{CStrings, c_string};
use crate::error::BridgeError;
use crate::layout::{self, Arena, Build, LayoutError, Str};
use crate::memory::{ForeignRef, Managed, export, export_plain};
use crate::{CAbi, sys};

/// For `expect` on [`Build::filled`] with a `usize` count, which can't fail:
/// a slice length always fits, and each count has one array.
const USIZE_COUNT: &str = "a `usize` count holds the length of any slice";

/// A `PntosString` copying `text`.
pub fn string(text: &str) -> Result<ForeignRef<sys::PntosString>, BridgeError> {
    let text = c_string(text, "data")?;
    Ok(export_plain(text, |t| {
        Build::<sys::PntosString>::default()
            .str::<field_of!(sys::PntosString, data)>(Some(t))
            .finish()
    }))
}

/// A `PntosStringArray` copying each string.
pub fn string_array<S: AsRef<str>>(
    items: impl IntoIterator<Item = S>,
) -> Result<ForeignRef<sys::PntosStringArray>, BridgeError> {
    let strings = CStrings::new(items.into_iter().map(Some), "data")?;
    Ok(export(strings, |s| {
        Build::<sys::PntosStringArray>::default()
            .filled::<field_of!(sys::PntosStringArray, data), _, _>(s.fields())?
            .finish()
    })?)
}

pub fn double_array(values: Vec<f64>) -> ForeignRef<sys::PntosDoubleArray> {
    export(values, |v| {
        Build::<sys::PntosDoubleArray>::default()
            .filled::<field_of!(sys::PntosDoubleArray, data), _, _>(v)?
            .finish()
    })
    .expect(USIZE_COUNT)
}

pub fn byte_array(bytes: Vec<u8>) -> ForeignRef<sys::PntosByteArray> {
    export(bytes, |b| {
        Build::<sys::PntosByteArray>::default()
            .filled::<field_of!(sys::PntosByteArray, data), _, _>(b)?
            .finish()
    })
    .expect(USIZE_COUNT)
}

pub fn message_type_array(
    types: Vec<sys::PntosMessageType::Type>,
) -> ForeignRef<sys::PntosMessageTypeArray> {
    export(types, |t| {
        Build::<sys::PntosMessageTypeArray>::default()
            .filled::<field_of!(sys::PntosMessageTypeArray, data), _, _>(t)?
            .finish()
    })
    .expect(USIZE_COUNT)
}

/// A `PntosMessageArray` holding a reference to each message, with `None`
/// as null.
pub fn message_array(
    messages: Vec<Option<ForeignRef<sys::PntosMessage>>>,
) -> ForeignRef<sys::PntosMessageArray> {
    export(messages, |m| {
        Build::<sys::PntosMessageArray>::default()
            .filled::<field_of!(sys::PntosMessageArray, data), _, _>(layout::Ref::of_refs(m))?
            .finish()
    })
    .expect(USIZE_COUNT)
}

/// A `PntosPluginArray` holding a reference to each plugin.
pub fn plugin_array(
    plugins: Vec<Option<ForeignRef<sys::PntosCommonPlugin>>>,
) -> ForeignRef<sys::PntosPluginArray> {
    export(plugins, |p| {
        Build::<sys::PntosPluginArray>::default()
            .filled::<field_of!(sys::PntosPluginArray, plugins), _, _>(layout::Ref::of_refs(p))?
            .finish()
    })
    .expect(USIZE_COUNT)
}

/// A `rows × cols` `PntosMatrix` from row-major `data`, which must have
/// exactly that many values.
pub fn matrix(
    rows: usize,
    cols: usize,
    data: Vec<f64>,
) -> Result<ForeignRef<sys::PntosMatrix>, LayoutError> {
    export(data, |d| {
        Build::<sys::PntosMatrix>::default()
            .shape::<field_of!(sys::PntosMatrix, rows), _>(rows)?
            .shape::<field_of!(sys::PntosMatrix, cols), _>(cols)?
            .array::<field_of!(sys::PntosMatrix, data), _, _>(d)
            .finish()
    })
}

/// The estimate and covariance array lengths, or `None` for an unknown type
/// or an overflow.
pub(crate) const fn ewc_lengths(
    kind: sys::PntosEstimateWithCovarianceType::Type,
    length: usize,
) -> Option<(usize, usize)> {
    match kind {
        // `length` means nothing for a quaternion.
        sys::PntosEstimateWithCovarianceType::PNTOS_EWC_ATTITUDE_QUAT => Some((4, 9)),
        sys::PntosEstimateWithCovarianceType::PNTOS_EWC_GENERIC => match length.checked_mul(length)
        {
            Some(n) => Some((length, n)),
            None => None,
        },
        _ => None,
    }
}

/// The estimate's length.
pub struct EstimateExtent;

/// The covariance's length.
pub struct CovarianceExtent;

impl layout::private::Sealed for EstimateExtent {}

impl layout::Extent for EstimateExtent {
    type Base = sys::PntosEstimateWithCovariance;

    fn len(base: &Self::Base) -> Option<usize> {
        ewc_lengths(base.type_.get(), base.length.get()).map(|(n, _)| n)
    }
}

impl layout::private::Sealed for CovarianceExtent {}

impl layout::Extent for CovarianceExtent {
    type Base = sys::PntosEstimateWithCovariance;

    fn len(base: &Self::Base) -> Option<usize> {
        ewc_lengths(base.type_.get(), base.length.get()).map(|(_, n)| n)
    }
}

/// A `PntosEstimateWithCovariance`, with a row-major covariance. The array
/// lengths must match `kind` and `length`.
pub fn estimate_with_covariance(
    kind: sys::PntosEstimateWithCovarianceType::Type,
    length: usize,
    estimate: Vec<f64>,
    covariance: Vec<f64>,
) -> Result<ForeignRef<sys::PntosEstimateWithCovariance>, LayoutError> {
    type Ewc = sys::PntosEstimateWithCovariance;
    export((estimate, covariance), |(e, c)| {
        Build::<Ewc>::default()
            .shape::<field_of!(sys::PntosEstimateWithCovariance, type_), _>(kind)?
            .shape::<field_of!(sys::PntosEstimateWithCovariance, length), _>(length)?
            .array::<field_of!(sys::PntosEstimateWithCovariance, estimate), _, _>(e)
            .array::<field_of!(sys::PntosEstimateWithCovariance, covariance), _, _>(c)
            .finish()
    })
}

/// A `PntosCrossCovariances`, one label per matrix.
pub fn cross_covariances<S: AsRef<str>>(
    entries: impl IntoIterator<Item = (S, ForeignRef<sys::PntosMatrix>)>,
) -> Result<ForeignRef<sys::PntosCrossCovariances>, BridgeError> {
    type Cross = sys::PntosCrossCovariances;
    let (labels, matrices): (Vec<S>, Vec<Option<ForeignRef<sys::PntosMatrix>>>) =
        entries.into_iter().map(|(l, m)| (l, Some(m))).unzip();
    let labels = CStrings::new(labels.into_iter().map(Some), "block_labels")?;
    Ok(export((labels, matrices), |(l, m)| {
        Build::<Cross>::default()
            .filled::<field_of!(sys::PntosCrossCovariances, block_labels), _, _>(l.fields())?
            .filled::<field_of!(sys::PntosCrossCovariances, cross_covariances), _, _>(
                layout::Ref::of_refs(m),
            )?
            .finish()
    })?)
}

/// A `PntosStandardInertialErrors`.
pub fn inertial_errors(
    accel_biases: [f64; 3],
    gyro_biases: [f64; 3],
    accel_scale_factors: [f64; 3],
    gyro_scale_factors: [f64; 3],
) -> ForeignRef<sys::PntosStandardInertialErrors> {
    let errors = sys::PntosStandardInertialErrors {
        accel_biases,
        gyro_biases,
        accel_scale_factors,
        gyro_scale_factors,
        ..Default::default()
    };
    export_plain((), move |()| Build::new(errors).finish())
}

/// A `PntosInitialInertialSolution`, owning what it points to.
pub fn initial_inertial_solution(
    solution: Option<ForeignRef<sys::PntosMessage>>,
    inertial_errors: Option<ForeignRef<sys::PntosStandardInertialErrors>>,
    inertial_error_covariance: Option<ForeignRef<sys::PntosMatrix>>,
    status: sys::PntosInitializationStatus::Type,
) -> ForeignRef<sys::PntosInitialInertialSolution> {
    type Initial = sys::PntosInitialInertialSolution;
    export_plain(
        (solution, inertial_errors, inertial_error_covariance),
        |(s, e, c)| {
            Build::new(Initial {
                status,
                ..Default::default()
            })
            .handle::<field_of!(sys::PntosInitialInertialSolution, solution), _>(s.as_ref())
            .handle::<field_of!(sys::PntosInitialInertialSolution, inertial_errors), _>(e.as_ref())
            .handle::<field_of!(sys::PntosInitialInertialSolution, inertial_error_covariance), _>(
                c.as_ref(),
            )
            .finish()
        },
    )
}

/// A `PntosInitialEstimateWithCovariance`, owning its estimate.
pub fn initial_estimate_with_covariance(
    time: sys::AspnTypeTimestamp,
    estimate_with_covariance: Option<ForeignRef<sys::PntosEstimateWithCovariance>>,
    status: sys::PntosInitializationStatus::Type,
) -> ForeignRef<sys::PntosInitialEstimateWithCovariance> {
    type Initial = sys::PntosInitialEstimateWithCovariance;
    export_plain(estimate_with_covariance, |e| {
        Build::new(Initial {
            time,
            status,
            ..Default::default()
        })
        .handle::<field_of!(
            sys::PntosInitialEstimateWithCovariance,
            estimate_with_covariance
        ), _>(e.as_ref())
        .finish()
    })
}

/// A `PntosInertialForcesRates` copying `imu`.
pub fn forces_rates(
    imu: &aspn::MeasurementImu,
    frame: sys::PntosInertialFrame::Type,
) -> Result<ForeignRef<sys::PntosInertialForcesRates>, BridgeError> {
    type Rates = sys::PntosInertialForcesRates;
    export(Arena::new(), |arena| {
        let built = imu.to_c(arena)?;
        let imu = &arena.alloc_built(vec![built])[0];
        Ok(Build::new(Rates {
            frame,
            ..Default::default()
        })
        .reference::<field_of!(sys::PntosInertialForcesRates, forces_and_rates), _>(Some(imu))
        .finish())
    })
}

/// Take a reference to each entry of a managed pointer array.
fn handles<M: Managed>(refs: &[layout::Ref<M>]) -> Vec<Option<ForeignRef<M>>> {
    refs.iter().map(|r| r.handle().cloned()).collect()
}

/// A string array's entries, `None` for null.
fn strings(strs: &[Str]) -> Vec<Option<&CStr>> {
    strs.iter().map(Str::get).collect()
}

impl ForeignRef<sys::PntosString> {
    /// The text, or `None` if null.
    pub fn text(&self) -> Option<&CStr> {
        self.get().data.get()
    }
}

impl ForeignRef<sys::PntosStringArray> {
    /// The strings, `None` for null entries.
    pub fn strings(&self) -> Option<Vec<Option<&CStr>>> {
        layout::array::<field_of!(sys::PntosStringArray, data), _, _>(self.get())
            .ok()
            .map(strings)
    }
}

impl ForeignRef<sys::PntosDoubleArray> {
    /// The values, or `None` if the array is not valid.
    pub fn values(&self) -> Option<&[f64]> {
        layout::array::<field_of!(sys::PntosDoubleArray, data), _, _>(self.get()).ok()
    }
}

impl ForeignRef<sys::PntosIntArray> {
    /// The values, or `None` if the array is not valid.
    pub fn values(&self) -> Option<&[i64]> {
        layout::array::<field_of!(sys::PntosIntArray, data), _, _>(self.get()).ok()
    }
}

impl ForeignRef<sys::PntosByteArray> {
    /// The bytes, or `None` if the array is not valid.
    pub fn bytes(&self) -> Option<&[u8]> {
        layout::array::<field_of!(sys::PntosByteArray, data), _, _>(self.get()).ok()
    }
}

impl ForeignRef<sys::PntosMessageTypeArray> {
    /// The message types, or `None` if the array is not valid.
    pub fn types(&self) -> Option<&[sys::PntosMessageType::Type]> {
        layout::array::<field_of!(sys::PntosMessageTypeArray, data), _, _>(self.get()).ok()
    }
}

impl ForeignRef<sys::PntosMessageArray> {
    /// The messages, `None` for null entries.
    pub fn messages(&self) -> Option<Vec<Option<ForeignRef<sys::PntosMessage>>>> {
        layout::array::<field_of!(sys::PntosMessageArray, data), _, _>(self.get())
            .ok()
            .map(handles)
    }
}

impl ForeignRef<sys::PntosPluginArray> {
    /// The plugins, `None` for null entries.
    pub fn plugins(&self) -> Option<Vec<Option<ForeignRef<sys::PntosCommonPlugin>>>> {
        layout::array::<field_of!(sys::PntosPluginArray, plugins), _, _>(self.get())
            .ok()
            .map(handles)
    }
}

impl ForeignRef<sys::PntosMatrix> {
    /// The number of rows.
    pub fn rows(&self) -> usize {
        self.get().rows.get()
    }

    /// The number of columns.
    pub fn cols(&self) -> usize {
        self.get().cols.get()
    }

    /// The values, row-major, or `None` if `rows × cols` overflows.
    pub fn values(&self) -> Option<&[f64]> {
        layout::array::<field_of!(sys::PntosMatrix, data), _, _>(self.get()).ok()
    }
}

impl ForeignRef<sys::PntosEstimateWithCovariance> {
    /// Whether the estimate is generic or an attitude quaternion.
    pub fn kind(&self) -> sys::PntosEstimateWithCovarianceType::Type {
        self.get().type_.get()
    }

    /// The number of states.
    pub fn length(&self) -> usize {
        self.get().length.get()
    }

    /// The estimate: 4 values for a quaternion, `length` otherwise. `None` for
    /// an unknown type.
    pub fn estimate(&self) -> Option<&[f64]> {
        layout::array::<field_of!(sys::PntosEstimateWithCovariance, estimate), _, _>(self.get())
            .ok()
    }

    /// The covariance, row-major: 3 × 3 for a quaternion, `length × length`
    /// otherwise. `None` for an unknown type or an overflow.
    pub fn covariance(&self) -> Option<&[f64]> {
        layout::array::<field_of!(sys::PntosEstimateWithCovariance, covariance), _, _>(self.get())
            .ok()
    }
}

impl ForeignRef<sys::PntosCrossCovariances> {
    /// The other blocks' labels, one per matrix.
    pub fn block_labels(&self) -> Option<Vec<Option<&CStr>>> {
        layout::array::<field_of!(sys::PntosCrossCovariances, block_labels), _, _>(self.get())
            .ok()
            .map(strings)
    }

    /// The matrices, one per label.
    pub fn matrices(&self) -> Option<Vec<Option<ForeignRef<sys::PntosMatrix>>>> {
        layout::array::<field_of!(sys::PntosCrossCovariances, cross_covariances), _, _>(self.get())
            .ok()
            .map(handles)
    }
}

impl ForeignRef<sys::PntosInertialForcesRates> {
    /// The IMU message, or `None` if null.
    pub fn forces_and_rates(&self) -> Option<&sys::AspnMeasurementImu> {
        self.get().forces_and_rates.get()
    }
}

impl ForeignRef<sys::PntosInitialInertialSolution> {
    /// The solution message, if there is one.
    pub fn solution(&self) -> Option<ForeignRef<sys::PntosMessage>> {
        self.get().solution.handle().cloned()
    }

    /// The inertial errors, if there are any.
    pub fn inertial_errors(&self) -> Option<ForeignRef<sys::PntosStandardInertialErrors>> {
        self.get().inertial_errors.handle().cloned()
    }

    /// The covariance of the inertial errors, if there is one.
    pub fn inertial_error_covariance(&self) -> Option<ForeignRef<sys::PntosMatrix>> {
        self.get().inertial_error_covariance.handle().cloned()
    }
}

impl ForeignRef<sys::PntosInitialEstimateWithCovariance> {
    /// The estimate and its covariance, if there is one.
    pub fn estimate_with_covariance(&self) -> Option<ForeignRef<sys::PntosEstimateWithCovariance>> {
        self.get().estimate_with_covariance.handle().cloned()
    }
}

impl crate::layout::counts::Sealed for Option<ForeignRef<sys::PntosPluginArray>> {}

/// An array argument alongside a plugin array has one entry per plugin, or
/// none if null.
impl crate::layout::Counts for Option<ForeignRef<sys::PntosPluginArray>> {
    fn count(&self) -> usize {
        self.as_ref().map_or(0, |p| p.get().num_plugins.get())
    }
}

/// A safe downcast to a derived struct, checked against the base field the
/// header uses to tell them apart.
macro_rules! downcast {
    ($(#[$doc:meta])* $name:ident: $base:ident => $derived:ident if |$b:ident| $test:expr) => {
        impl ForeignRef<sys::$base> {
            $(#[$doc])*
            #[allow(unsafe_code)]
            pub fn $name(&self) -> Option<ForeignRef<sys::$derived>> {
                let $b = self;
                // SAFETY: `$derived` starts with `$base`, and the test is the
                // header's rule for when a `$base` is a `$derived`.
                $test.then(|| unsafe { self.downcast() })
            }
        }
    };
}

downcast! {
    /// The mechanization, if `inertial_type` is a standard mechanization.
    mechanization: PntosCommonInertial => PntosStandardInertialMechanization
        if |b| b.get().inertial_type
            == sys::PntosInertialType::PNTOS_STANDARD_INERTIAL_MECHANIZATION
}

downcast! {
    /// The standard engine, if `engine_type` is the standard model.
    standard: PntosCommonFusionEngine => PntosStandardFusionEngine
        if |b| b.get().engine_type == sys::PntosFusionType::PNTOS_FUSION_STANDARD_MODEL
}

downcast! {
    /// The standard strategy, if `engine_type` is the standard model.
    standard: PntosCommonFusionStrategy => PntosStandardFusionStrategy
        if |b| b.get().engine_type == sys::PntosFusionType::PNTOS_FUSION_STANDARD_MODEL
}

downcast! {
    /// The standard provider, if `engine_type` is the standard model.
    standard: PntosCommonStateModelProvider => PntosStandardStateModelProvider
        if |b| b.get().engine_type == sys::PntosFusionType::PNTOS_FUSION_STANDARD_MODEL
}

downcast! {
    /// The inertial strategy, if `type` is the inertial strategy.
    inertial: PntosCommonInitializationStrategy => PntosInertialInitializationStrategy
        if |b| b.get().type_
            == sys::PntosInitializationType::PNTOS_INERTIAL_INITIALIZATION_STRATEGY
}

downcast! {
    /// The estimate strategy, if `type` is the estimate strategy.
    ewc: PntosCommonInitializationStrategy => PntosEwcInitializationStrategy
        if |b| b.get().type_ == sys::PntosInitializationType::PNTOS_EWC_INITIALIZATION_STRATEGY
}

downcast! {
    /// The `PntosTransportPlugin`, if `plugin_type` is `PNTOS_TRANSPORT_PLUGIN`.
    transport_plugin: PntosCommonPlugin => PntosTransportPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_TRANSPORT_PLUGIN
}

downcast! {
    /// The `PntosLoggingPlugin`, if `plugin_type` is `PNTOS_LOGGING_PLUGIN`.
    logging_plugin: PntosCommonPlugin => PntosLoggingPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_LOGGING_PLUGIN
}

downcast! {
    /// The `PntosRegistryPlugin`, if `plugin_type` is `PNTOS_REGISTRY_PLUGIN`.
    registry_plugin: PntosCommonPlugin => PntosRegistryPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_REGISTRY_PLUGIN
}

downcast! {
    /// The `PntosPreprocessorPlugin`, if `plugin_type` is `PNTOS_PREPROCESSOR_PLUGIN`.
    preprocessor_plugin: PntosCommonPlugin => PntosPreprocessorPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_PREPROCESSOR_PLUGIN
}

downcast! {
    /// The `PntosControllerPlugin`, if `plugin_type` is `PNTOS_CONTROLLER_PLUGIN`.
    controller_plugin: PntosCommonPlugin => PntosControllerPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_CONTROLLER_PLUGIN
}

downcast! {
    /// The `PntosOrchestrationPlugin`, if `plugin_type` is `PNTOS_ORCHESTRATION_PLUGIN`.
    orchestration_plugin: PntosCommonPlugin => PntosOrchestrationPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_ORCHESTRATION_PLUGIN
}

downcast! {
    /// The `PntosPlatformIntegrationPlugin`, if `plugin_type` is `PNTOS_PLATFORM_INTEGRATION_PLUGIN`.
    platform_integration_plugin: PntosCommonPlugin => PntosPlatformIntegrationPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_PLATFORM_INTEGRATION_PLUGIN
}

downcast! {
    /// The `PntosUiPlugin`, if `plugin_type` is `PNTOS_UI_PLUGIN`.
    ui_plugin: PntosCommonPlugin => PntosUiPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_UI_PLUGIN
}

downcast! {
    /// The `PntosFusionStrategyPlugin`, if `plugin_type` is `PNTOS_FUSION_STRATEGY_PLUGIN`.
    fusion_strategy_plugin: PntosCommonPlugin => PntosFusionStrategyPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_FUSION_STRATEGY_PLUGIN
}

downcast! {
    /// The `PntosFusionPlugin`, if `plugin_type` is `PNTOS_FUSION_PLUGIN`.
    fusion_plugin: PntosCommonPlugin => PntosFusionPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_FUSION_PLUGIN
}

downcast! {
    /// The `PntosInertialPlugin`, if `plugin_type` is `PNTOS_INERTIAL_PLUGIN`.
    inertial_plugin: PntosCommonPlugin => PntosInertialPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_INERTIAL_PLUGIN
}

downcast! {
    /// The `PntosInitializationPlugin`, if `plugin_type` is `PNTOS_INITIALIZATION_PLUGIN`.
    initialization_plugin: PntosCommonPlugin => PntosInitializationPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_INITIALIZATION_PLUGIN
}

downcast! {
    /// The `PntosStateModelingPlugin`, if `plugin_type` is `PNTOS_STATE_MODELING_PLUGIN`.
    state_modeling_plugin: PntosCommonPlugin => PntosStateModelingPlugin
        if |b| b.plugin_type() == sys::PntosPluginTypes::PNTOS_STATE_MODELING_PLUGIN
}
