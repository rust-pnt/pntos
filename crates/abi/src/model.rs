//! Converting dynamics models (`Phi`, `Qd`, `g`) and measurement models
//! (`z`, `H`, `R`, `h`).
//!
//! A strategy can keep a model after the call, so an imported model's
//! closure keeps a reference to the C struct.

use alloc::boxed::Box;
use alloc::sync::Arc;

use pntos_api::state_modeling::{DynamicsModel, Matrix, MeasurementModel, Vector};
use pntos_api::{Error, Result};

use crate::boundary::{Failure, Report};
use crate::matrix::{export_matrix, export_vector, import_matrix, import_vector};
use crate::memory::ForeignRef;
use crate::sys;
use crate::vtables::{
    ExportStandardDynamicsModel, ExportStandardMeasurementModel, StandardDynamicsModelFields,
    StandardMeasurementModelFields, export_standard_dynamics_model,
    export_standard_measurement_model,
};

/// Read a dynamics model from C.
pub fn import_dynamics(
    model: &ForeignRef<sys::PntosStandardDynamicsModel>,
) -> Result<DynamicsModel> {
    let phi = matrix(model.Phi(), "Phi")?;
    let qd = matrix(model.Qd(), "Qd")?;
    // Without `g`, the transition is just `Phi`.
    if model.get().g.is_none() {
        return Ok(DynamicsModel::linear(phi, qd)?);
    }
    let model = model.clone();
    Ok(DynamicsModel::new(
        phi,
        qd,
        Box::new(move |x: &Vector| {
            // The closure can't fail, so return the input on error. The
            // strategy's shape check catches a wrong length.
            call_back(|x| model.g(x), x).unwrap_or_else(|| x.clone())
        }),
    )?)
}

/// Read a measurement model from C.
pub fn import_measurement(
    model: &ForeignRef<sys::PntosStandardMeasurementModel>,
) -> Result<MeasurementModel> {
    let z = model
        .z()
        .ok_or_else(|| absent("z"))
        .and_then(|z| import_vector(&z))?;
    let jacobian = matrix(model.H(), "H")?;
    let r = matrix(model.R(), "R")?;
    if model.get().h.is_none() {
        return Ok(MeasurementModel::linear(z, jacobian, r)?);
    }
    let model = model.clone();
    Ok(MeasurementModel::new(
        z,
        jacobian,
        r,
        Box::new(move |x: &Vector| call_back(|x| model.h(x), x).unwrap_or_else(|| x.clone())),
    )?)
}

/// Call `g` or `h` on a state vector. `None` if that fails.
fn call_back(
    f: impl FnOnce(
        ForeignRef<sys::PntosMatrix>,
    )
        -> core::result::Result<Option<ForeignRef<sys::PntosMatrix>>, crate::BridgeError>,
    x: &Vector,
) -> Option<Vector> {
    import_vector(&f(export_vector(x)).ok()??).ok()
}

fn matrix(field: Option<ForeignRef<sys::PntosMatrix>>, name: &str) -> Result<Matrix> {
    import_matrix(&field.ok_or_else(|| absent(name))?)
}

fn absent(name: &str) -> Error {
    Error::Other(alloc::format!("the model has no `{name}`"))
}

/// The Rust closure behind an exported model.
struct Call(Arc<dyn Fn(&Vector) -> Vector + Send + Sync>);

impl Call {
    fn apply(
        &self,
        x: ForeignRef<sys::PntosMatrix>,
    ) -> Result<Option<ForeignRef<sys::PntosMatrix>>> {
        Ok(Some(export_vector(&(self.0)(&import_vector(&x)?))))
    }
}

/// No logger, so failures only show as NULL.
impl Report for Call {
    fn report(&self, _: &'static str, _: Failure) {}
}

impl ExportStandardDynamicsModel for Call {
    fn g(&self, x: ForeignRef<sys::PntosMatrix>) -> Result<Option<ForeignRef<sys::PntosMatrix>>> {
        self.apply(x)
    }
}

impl ExportStandardMeasurementModel for Call {
    fn h(&self, x: ForeignRef<sys::PntosMatrix>) -> Result<Option<ForeignRef<sys::PntosMatrix>>> {
        self.apply(x)
    }
}

/// Export a dynamics model to C.
pub fn export_dynamics(model: &DynamicsModel) -> ForeignRef<sys::PntosStandardDynamicsModel> {
    export_standard_dynamics_model(
        Call(model.transition()),
        StandardDynamicsModelFields {
            Phi: export_matrix(model.phi()),
            Qd: export_matrix(model.qd()),
        },
    )
}

/// Export a measurement model to C.
pub fn export_measurement(
    model: &MeasurementModel,
) -> ForeignRef<sys::PntosStandardMeasurementModel> {
    export_standard_measurement_model(
        Call(model.prediction()),
        StandardMeasurementModelFields {
            z: export_vector(model.z()),
            H: export_matrix(model.jacobian()),
            R: export_matrix(model.r()),
        },
    )
}
