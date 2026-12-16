//! Exporting a Rust inertial to C.
//!
//! Everything crosses as ASPN messages, timestamps or `double[3]`s. A
//! mechanization starts with `PntosCommonInertial`, so both share one
//! implementation of the common calls.

use alloc::sync::Arc;

use aspn::TypeTimestamp;
use pntos_api::inertial::{
    Inertial, InertialKind, InertialMechanization, InertialType, SolutionRange,
};
use pntos_api::{InertialPlugin, Mediator, PluginType};

use crate::bound::Bound;
use crate::boundary::{Failure, Report};
use crate::containers;
use crate::export::Shared;
use crate::inertial_types::{export_errors, export_forces_and_rates, import_errors};
use crate::memory::ForeignRef;
use crate::message::{export_message, export_message_array, import_message};
use crate::sys;
use crate::vtables::{
    CommonInertialFields, ExportCommonInertial, ExportInertialPlugin,
    ExportStandardInertialMechanization, InertialPluginFields, StandardInertialMechanizationFields,
    export_common_inertial, export_inertial_plugin as export_c_plugin,
    export_standard_inertial_mechanization,
};

/// Something exported as an inertial: a plain inertial or a mechanisation.
trait HasInertial: Report + Send + Sync + 'static {
    fn inertial(&self) -> &Arc<dyn Inertial>;
}

struct InertialPayload(Bound<dyn Inertial>);

impl HasInertial for InertialPayload {
    fn inertial(&self) -> &Arc<dyn Inertial> {
        &self.0.value
    }
}

impl Report for InertialPayload {
    fn report(&self, method: &'static str, failure: Failure) {
        self.0.report(method, failure);
    }
}

/// A mechanisation: an inertial with four extra calls.
struct MechanizationPayload {
    bound: Bound<dyn InertialMechanization>,
    /// The same object as an inertial.
    inertial: Arc<dyn Inertial>,
}

impl HasInertial for MechanizationPayload {
    fn inertial(&self) -> &Arc<dyn Inertial> {
        &self.inertial
    }
}

impl Report for MechanizationPayload {
    fn report(&self, method: &'static str, failure: Failure) {
        self.bound.report(method, failure);
    }
}

/// Export an inertial to C, returning one reference.
pub fn export_inertial(
    inertial: Arc<dyn Inertial>,
    mediator: Option<Arc<dyn Mediator>>,
) -> ForeignRef<sys::PntosCommonInertial> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::import_inertial::ForeignInertial, _>(&*inertial)
    {
        return wrapped;
    }
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::import_inertial::ForeignMechanization, _>(&*inertial)
    {
        return wrapped;
    }
    export_common_inertial(
        InertialPayload(Bound::new(inertial, "inertial", mediator)),
        CommonInertialFields {
            inertial_type: inertial_type_of(InertialType::External),
        },
    )
}

/// Export an inertial mechanisation to C, returning one reference.
pub fn export_mechanization(
    mechanization: Arc<dyn InertialMechanization>,
    mediator: Option<Arc<dyn Mediator>>,
) -> ForeignRef<sys::PntosStandardInertialMechanization> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::import_inertial::ForeignMechanization, _>(&*mechanization)
    {
        return wrapped;
    }
    let payload = MechanizationPayload {
        inertial: Arc::clone(&mechanization) as Arc<dyn Inertial>,
        bound: Bound::new(mechanization, "inertial mechanization", mediator),
    };
    export_standard_inertial_mechanization(
        payload,
        StandardInertialMechanizationFields {
            common: CommonInertialFields {
                // The only field saying whether the extra calls exist.
                inertial_type: inertial_type_of(InertialType::StandardMechanization),
            },
        },
    )
}

impl<B: HasInertial> ExportCommonInertial for B {
    fn request_solution_message_type(&self) -> pntos_api::Result<sys::PntosMessageType::Type> {
        Ok(u32::from(self.inertial().solution_message_type().ordinal()))
    }

    /// Non-nullable per the header, but NULL is all we can return on error.
    fn request_current_solution(&self) -> pntos_api::Result<Option<ForeignRef<sys::PntosMessage>>> {
        Ok(Some(export_message(&*self.inertial().current_solution()?)?))
    }

    fn request_solution(
        &self,
        time: sys::AspnTypeTimestamp,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMessage>>> {
        Ok(self
            .inertial()
            .solution(from_time(time))
            .map(|s| export_message(&s))
            .transpose()?)
    }

    /// NULL if there are no times.
    fn request_solutions(
        &self,
        times: &[sys::AspnTypeTimestamp],
        type_: sys::PntosInertialSolutionRangeType::Type,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMessageArray>>> {
        if times.is_empty() {
            return Ok(None);
        }
        let times: alloc::vec::Vec<TypeTimestamp> = times.iter().copied().map(from_time).collect();
        let solutions = self.inertial().solutions(&times, solution_range(type_))?;
        Ok(Some(export_message_array(
            solutions.iter().map(Option::as_deref),
        )?))
    }

    /// No range if there are no solutions.
    fn is_time_in_range(&self, time: sys::AspnTypeTimestamp) -> pntos_api::Result<bool> {
        let at = time.elapsed_nsec;
        Ok(self
            .inertial()
            .time_range()
            .is_some_and(|(first, last)| at >= first.elapsed_nsec && at <= last.elapsed_nsec))
    }

    /// Zero when there are no solutions yet.
    fn request_earliest_time(&self) -> pntos_api::Result<sys::AspnTypeTimestamp> {
        Ok(to_time(self.inertial().time_range().map_or(
            TypeTimestamp { elapsed_nsec: 0 },
            |(first, _)| first,
        )))
    }

    fn request_latest_time(&self) -> pntos_api::Result<sys::AspnTypeTimestamp> {
        Ok(to_time(
            self.inertial()
                .time_range()
                .map_or(TypeTimestamp { elapsed_nsec: 0 }, |(_, last)| last),
        ))
    }

    fn request_process_pntos_message_types(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMessageTypeArray>>> {
        Ok(Some(message_types(
            &self.inertial().accepted_message_types(),
        )))
    }

    fn process_pntos_message(
        &self,
        message: ForeignRef<sys::PntosMessage>,
    ) -> pntos_api::Result<()> {
        self.inertial()
            .process_message(Arc::new(import_message(&message)?));
        Ok(())
    }

    fn request_forces_and_rates(
        &self,
        time: sys::AspnTypeTimestamp,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosInertialForcesRates>>> {
        self.inertial()
            .forces_and_rates(from_time(time))
            .map(|f| export_forces_and_rates(&f))
            .transpose()
    }

    fn request_average_forces_and_rates(
        &self,
        time1: sys::AspnTypeTimestamp,
        time2: sys::AspnTypeTimestamp,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosInertialForcesRates>>> {
        self.inertial()
            .average_forces_and_rates(from_time(time1), from_time(time2))
            .map(|f| export_forces_and_rates(&f))
            .transpose()
    }
}

impl ExportStandardInertialMechanization for MechanizationPayload {
    /// NULL means it can't be reset, which isn't the same as an empty list.
    fn request_reset_message_types(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMessageTypeArray>>> {
        Ok(self
            .bound
            .value
            .reset_message_types()
            .map(|types| message_types(&types)))
    }

    fn reset_solution(&self, message: ForeignRef<sys::PntosMessage>) -> pntos_api::Result<()> {
        self.bound
            .value
            .reset_solution(Arc::new(import_message(&message)?))
    }

    /// The time is passed separately. Put it back with the errors.
    fn correct_sensor_errors(
        &self,
        time: sys::AspnTypeTimestamp,
        errors: ForeignRef<sys::PntosStandardInertialErrors>,
    ) -> pntos_api::Result<()> {
        self.bound
            .value
            .set_sensor_errors(import_errors(from_time(time), errors.get()))
    }

    fn request_sensor_errors(
        &self,
        time: sys::AspnTypeTimestamp,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStandardInertialErrors>>> {
        Ok(self
            .bound
            .value
            .sensor_errors(from_time(time))
            .map(|e| export_errors(&e)))
    }
}

/// Export an inertial plugin to C, returning one reference.
pub fn export_inertial_plugin(
    plugin: Arc<dyn InertialPlugin>,
) -> Result<ForeignRef<sys::PntosInertialPlugin>, crate::BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosInertialPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::Inertial)?;
    Ok(export_c_plugin(shared, InertialPluginFields { common }))
}

impl ExportInertialPlugin for Shared<dyn InertialPlugin> {
    fn is_inertial_type_supported(
        &self,
        type_: sys::PntosInertialType::Type,
    ) -> pntos_api::Result<bool> {
        Ok(self.plugin.supports(inertial_type_from(type_)))
    }

    /// Returns the common base.
    fn new_inertial(
        &self,
        type_: sys::PntosInertialType::Type,
        solution: ForeignRef<sys::PntosMessage>,
        config_group: Option<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosCommonInertial>>> {
        let alignment = Arc::new(import_message(&solution)?);
        let built = self
            .plugin
            .new_inertial(inertial_type_from(type_), alignment, config_group)?;
        Ok(Some(match built {
            InertialKind::Mechanization(m) => {
                export_mechanization(m, self.mediator()).common().clone()
            }
            InertialKind::External(i) => export_inertial(i, self.mediator()),
        }))
    }
}

/// Export a list of message types.
fn message_types(types: &[pntos_api::PntosMessageType]) -> ForeignRef<sys::PntosMessageTypeArray> {
    containers::message_type_array(types.iter().map(|t| u32::from(t.ordinal())).collect())
}

fn inertial_type_of(kind: InertialType) -> sys::PntosInertialType::Type {
    match kind {
        InertialType::StandardMechanization => {
            sys::PntosInertialType::PNTOS_STANDARD_INERTIAL_MECHANIZATION
        }
        InertialType::External => sys::PntosInertialType::PNTOS_EXTERNAL_INERTIAL,
        // Pass unknown values through. Anything else falls back to external,
        // which promises the least.
        InertialType::Unrecognized(v) => v,
        _ => sys::PntosInertialType::PNTOS_EXTERNAL_INERTIAL,
    }
}

fn inertial_type_from(value: sys::PntosInertialType::Type) -> InertialType {
    match value {
        sys::PntosInertialType::PNTOS_STANDARD_INERTIAL_MECHANIZATION => {
            InertialType::StandardMechanization
        }
        sys::PntosInertialType::PNTOS_EXTERNAL_INERTIAL => InertialType::External,
        other => InertialType::Unrecognized(other),
    }
}

fn solution_range(value: sys::PntosInertialSolutionRangeType::Type) -> SolutionRange {
    match value {
        sys::PntosInertialSolutionRangeType::PNTOS_INERTIAL_BEST_KNOWN_SOLUTION => {
            SolutionRange::BestKnown
        }
        // Pass unknown values through. `solutions` rejects them.
        other => SolutionRange::Unrecognized(other),
    }
}

fn from_time(t: sys::AspnTypeTimestamp) -> TypeTimestamp {
    TypeTimestamp {
        elapsed_nsec: t.elapsed_nsec,
    }
}

fn to_time(t: TypeTimestamp) -> sys::AspnTypeTimestamp {
    sys::AspnTypeTimestamp {
        elapsed_nsec: t.elapsed_nsec,
    }
}
