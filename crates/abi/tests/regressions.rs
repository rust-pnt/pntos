//! Regression tests for bugs found in review. Some only fail under Miri,
//! since a use-after-free or leak can go unnoticed natively.

use std::ptr::NonNull;

use pntos_abi::layout::{Memory, Str};
use std::sync::Arc;

use aspn::*;
use pntos_abi::{
    AbiError, CStrRef, ForeignEngine, ForeignRef, Receiver, export_matrix, export_message, sys,
};
use pntos_api::fusion::StandardFusionEngine;
use pntos_api::state_modeling::Matrix;
use pntos_api::{PluginContext, PluginEntry, PluginKind, PluginSet, PntosMessage};
use pntos_test_support::{NoStreams, Recorder};

fn header() -> TypeHeader {
    TypeHeader {
        vendor_id: 1,
        device_id: 2,
        context_id: 3,
        sequence_id: 4,
    }
}

/// `num_meas` counts both `K` and `b` in C. Mismatched lengths used to be
/// exported, and the reader then ran off the end of the shorter one.
#[test]
fn a_count_that_disagrees_with_its_arrays_does_not_export() {
    let calibration = MetadataMagneticField {
        info: TypeMetadataheader {
            header: header(),
            sensor_description: String::from("mag0"),
            delta_t_nom: None,
            timestamp_clock_id: 0,
            digits_of_precision: 9,
        },
        time_of_validity: TypeTimestamp { elapsed_nsec: 0 },
        mounting: TypeMounting {
            lever_arm: [0.0; 3],
            lever_arm_sigma: [0.0; 3],
            orientation_quaternion: None,
            orientation_tilt_error_covariance: None,
        },
        num_meas: 3,
        K: Some(SquareMatrix::zeros(1)),
        b: Some(Box::new([1.0])),
    };
    let message = PntosMessage::new(Message::from(calibration), "test");
    assert!(export_message(&message).is_err());
}

/// One count is both the number of observations and the covariance size.
#[test]
fn rows_and_a_covariance_of_another_order_do_not_export() {
    let row = MeasurementTimeObs {
        clock_id: 0,
        elapsed_nsec: 0,
        elapsed_attosec: 0,
    };
    let time = MeasurementTime {
        header: header(),
        time_of_validity: TypeTimestamp { elapsed_nsec: 0 },
        time_of_validity_attosec: 0,
        obs: vec![row; 100].into_boxed_slice(),
        digits_of_precision: 0,
        covariance: SquareMatrix::zeros(1),
        error_model: MeasurementTimeErrorModel::None,
        error_model_params: Box::new([]),
        integrity: Box::new([]),
    };

    let arena = pntos_abi::Arena::new();
    assert!(matches!(
        pntos_abi::CAbi::to_c(&time, &arena),
        Err(AbiError::Invalid(ValidationError::ExtentMismatch { .. }))
    ));
}

unsafe extern "C" fn noop(_: *mut core::ffi::c_void) {}

unsafe extern "C" fn zero(_: *mut core::ffi::c_void) -> usize {
    0
}

/// Static memory for things that last for the whole test, so reference
/// counting does nothing.
static mut STATIC_MEMORY: sys::PntosManagedMemory = sys::PntosManagedMemory {
    inc_ref: Some(noop),
    dec_ref: Some(noop),
    num_refs: Some(zero),
};

/// A plugin that releases its mediator in `init_plugin`, which it's allowed
/// to do.
extern "C" fn init_and_release(
    _plugin: Receiver<'_, sys::PntosCommonPlugin>,
    _resources: Option<CStrRef<'_>>,
    mediator: Option<ForeignRef<sys::PntosMediator>>,
) {
    drop(mediator);
}

extern "C" fn init_orchestration(
    _plugin: Receiver<'_, sys::PntosOrchestrationPlugin>,
    _plugins: Option<ForeignRef<sys::PntosPluginArray>>,
    _streams: sys::PntosMessageStreamConfig,
) {
}

/// The loader used to keep a raw pointer to a mediator it didn't own, which
/// `init_orchestration` then used after the plugin freed it.
#[test]
fn a_c_orchestrator_that_releases_its_mediator_can_still_be_initialised() {
    let identifier = std::ffi::CString::new("c-orchestrator").unwrap();
    let plugin = Box::into_raw(Box::new(sys::PntosOrchestrationPlugin {
        common: sys::PntosCommonPlugin {
            memory: unsafe { Memory::from_raw(&raw mut STATIC_MEMORY) },
            init_plugin: Some(init_and_release),
            shutdown_plugin: None,
            plugin_type: sys::PntosPluginTypes::PNTOS_ORCHESTRATION_PLUGIN,
            identifier: unsafe { Str::from_raw(identifier.as_ptr().cast_mut()) },
        },
        init_orchestration_plugin: Some(init_orchestration),
        process_pntos_message: None,
        get_filter_description_list: None,
        request_solutions: None,
    }));
    let wrapped = unsafe {
        pntos_abi::wrap(ForeignRef::from_borrowed(
            NonNull::new(plugin).unwrap().cast(),
        ))
    }
    .unwrap();

    wrapped
        .init(PluginContext {
            resources: None,
            mediator: Some(Arc::new(Recorder::new())),
        })
        .unwrap();

    let PluginKind::Orchestration(orchestrator) = wrapped.kind() else {
        panic!("an orchestration plugin");
    };
    orchestrator
        .init_orchestration(
            PluginSet::new(Vec::<PluginEntry>::new()),
            Arc::new(NoStreams),
        )
        .unwrap();

    // The loader releases its reference at shutdown.
    wrapped.shutdown();
    assert!(
        orchestrator
            .init_orchestration(
                PluginSet::new(Vec::<PluginEntry>::new()),
                Arc::new(NoStreams),
            )
            .is_err()
    );

    drop(orchestrator);
    drop(wrapped);
    unsafe { drop(Box::from_raw(plugin)) };
}

extern "C" fn retained_transition(
    _engine: Receiver<'_, sys::PntosStandardFusionEngine>,
    _time: sys::AspnTypeTimestamp,
) -> Option<ForeignRef<sys::PntosMatrix>> {
    Some(export_matrix(&Matrix::identity(2, 2)))
}

/// The engine hands over a reference to the matrix it returns. The import
/// used to treat it as borrowed and leak one per call.
#[test]
fn a_retained_transition_is_released_after_the_copy() {
    let engine = sys::PntosStandardFusionEngine {
        common: sys::PntosCommonFusionEngine {
            memory: unsafe { Memory::from_raw(&raw mut STATIC_MEMORY) },
            engine_type: sys::PntosFusionType::PNTOS_FUSION_STANDARD_MODEL,
        },
        get_retained_transition: Some(retained_transition),
        ..Default::default()
    };
    let engine_ptr = Box::into_raw(Box::new(engine));

    let imported =
        unsafe { ForeignEngine::new(ForeignRef::from_owned(NonNull::new(engine_ptr).unwrap())) };
    let transition = imported
        .retained_transition(TypeTimestamp { elapsed_nsec: 0 })
        .unwrap();
    assert_eq!(transition.nrows(), 2);

    drop(imported);
    unsafe { drop(Box::from_raw(engine_ptr)) };
}

extern "C" fn init_only(
    _plugin: Receiver<'_, sys::PntosCommonPlugin>,
    _resources: Option<CStrRef<'_>>,
    _mediator: Option<ForeignRef<sys::PntosMediator>>,
) {
}

extern "C" fn must_not_run(
    _plugin: Receiver<'_, sys::PntosOrchestrationPlugin>,
    _message: Option<ForeignRef<sys::PntosMessage>>,
    _sequenced: bool,
) {
    panic!("a message that does not convert reached the plugin");
}

/// Messages that couldn't be converted to C used to vanish. Now they're
/// logged.
#[test]
fn a_message_that_does_not_convert_is_logged() {
    let identifier = std::ffi::CString::new("c-orchestrator").unwrap();
    let plugin = Box::into_raw(Box::new(sys::PntosOrchestrationPlugin {
        common: sys::PntosCommonPlugin {
            memory: unsafe { Memory::from_raw(&raw mut STATIC_MEMORY) },
            init_plugin: Some(init_only),
            shutdown_plugin: None,
            plugin_type: sys::PntosPluginTypes::PNTOS_ORCHESTRATION_PLUGIN,
            identifier: unsafe { Str::from_raw(identifier.as_ptr().cast_mut()) },
        },
        init_orchestration_plugin: None,
        process_pntos_message: Some(must_not_run),
        get_filter_description_list: None,
        request_solutions: None,
    }));
    let wrapped = unsafe {
        pntos_abi::wrap(ForeignRef::from_borrowed(
            NonNull::new(plugin).unwrap().cast(),
        ))
    }
    .unwrap();

    let logged = Arc::new(Recorder::new());
    wrapped
        .init(PluginContext {
            resources: None,
            mediator: Some(logged.clone()),
        })
        .unwrap();

    // Three components and a 1x1 covariance.
    let position = MeasurementPosition {
        header: header(),
        time_of_validity: TypeTimestamp { elapsed_nsec: 0 },
        reference_frame: MeasurementPositionReferenceFrame::Geodetic,
        term1: Some(0.1),
        term2: Some(0.2),
        term3: Some(3.0),
        covariance: SquareMatrix::zeros(1),
        error_model: MeasurementPositionErrorModel::None,
        error_model_params: Box::new([]),
        integrity: Box::new([]),
    };
    let PluginKind::Orchestration(orchestrator) = wrapped.kind() else {
        panic!("an orchestration plugin");
    };
    orchestrator.process_message(
        Arc::new(PntosMessage::new(Message::from(position), "gnss")),
        pntos_api::Delivery::Sequenced,
    );

    let lines: Vec<String> = logged.lines().into_iter().map(|(_, line)| line).collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("c-orchestrator"), "{lines:?}");
    assert!(lines[0].contains("gnss"), "{lines:?}");
    assert!(lines[0].contains("num_meas"), "{lines:?}");

    wrapped.shutdown();
    drop(orchestrator);
    drop(wrapped);
    unsafe { drop(Box::from_raw(plugin)) };
}

extern "C" fn aux_must_not_run(
    _block: Receiver<'_, sys::PntosStandardStateBlock>,
    _aux: Option<ForeignRef<sys::PntosMessageArray>>,
) {
    panic!("a message that does not convert reached the block");
}

/// A state block can't return an error, so it logs through its plugin's
/// mediator.
#[test]
fn a_c_state_block_logs_aux_data_that_does_not_convert() {
    use pntos_api::state_modeling::StateBlock;

    let label = std::ffi::CString::new("clock").unwrap();
    let block = sys::PntosStandardStateBlock {
        memory: unsafe { Memory::from_raw(&raw mut STATIC_MEMORY) },
        label: unsafe { Str::from_raw(label.as_ptr().cast_mut()) },
        num_states: 1,
        receive_aux_data: Some(aux_must_not_run),
        ..Default::default()
    };
    let block_ptr = Box::into_raw(Box::new(block));

    let logged = Arc::new(Recorder::new());
    let imported = unsafe {
        pntos_abi::ForeignStateBlock::new(ForeignRef::from_owned(NonNull::new(block_ptr).unwrap()))
    }
    .unwrap()
    .logging_to(logged.clone());

    // Three components and a 1x1 covariance.
    let position = MeasurementPosition {
        header: header(),
        time_of_validity: TypeTimestamp { elapsed_nsec: 0 },
        reference_frame: MeasurementPositionReferenceFrame::Geodetic,
        term1: Some(0.1),
        term2: Some(0.2),
        term3: Some(3.0),
        covariance: SquareMatrix::zeros(1),
        error_model: MeasurementPositionErrorModel::None,
        error_model_params: Box::new([]),
        integrity: Box::new([]),
    };
    imported.receive_aux_data(&[Arc::new(PntosMessage::new(Message::from(position), "gnss"))]);

    let lines: Vec<String> = logged.lines().into_iter().map(|(_, line)| line).collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("clock"), "{lines:?}");

    drop(imported);
    unsafe { drop(Box::from_raw(block_ptr)) };
}

/// Strings containing a NUL used to be silently truncated.
#[test]
fn a_string_with_a_nul_does_not_convert() {
    let info = TypeMetadataheader {
        header: header(),
        sensor_description: String::from("an\0imu"),
        delta_t_nom: None,
        timestamp_clock_id: 0,
        digits_of_precision: 9,
    };
    let arena = pntos_abi::Arena::new();
    assert!(matches!(
        pntos_abi::CAbi::to_c(&info, &arena),
        Err(AbiError::InteriorNul {
            def: "type_metadataheader",
            field: "sensor_description",
        })
    ));
}

/// The arena used to store slices as `Box<[T]>`, and moving the box
/// invalidated the returned slice under stacked borrows.
#[test]
fn a_slice_from_the_arena_stays_valid_after_more_allocations() {
    let arena = pntos_abi::Arena::new();
    let first = arena.alloc(vec![1u32, 2, 3]);
    let second = arena.alloc(vec![4u32]);
    assert_eq!(first, [1, 2, 3]);
    assert_eq!(second, [4]);
}
