//! ABI conventions that bindgen's size and offset assertions don't cover:
//! managed memory comes first, base structs come first, and the version
//! constants agree.

use std::mem::offset_of;

use pntos_abi::sys;

/// Every managed type starts with `PntosManagedMemory*`, which pntOS and
/// `ForeignRef` both find by casting the struct pointer.
#[test]
fn managed_memory_is_always_the_first_field() {
    assert_eq!(offset_of!(sys::PntosCommonPlugin, memory), 0);
    assert_eq!(offset_of!(sys::PntosMessage, memory), 0);
    assert_eq!(offset_of!(sys::PntosMessageArray, memory), 0);
    assert_eq!(offset_of!(sys::PntosPluginArray, memory), 0);
    assert_eq!(offset_of!(sys::PntosString, memory), 0);
    assert_eq!(offset_of!(sys::PntosStringArray, memory), 0);
    assert_eq!(offset_of!(sys::PntosByteArray, memory), 0);
    assert_eq!(offset_of!(sys::PntosDoubleArray, memory), 0);
    assert_eq!(offset_of!(sys::PntosMediator, memory), 0);
    assert_eq!(offset_of!(sys::PntosRegistry, memory), 0);
    assert_eq!(offset_of!(sys::PntosKeyValueStore, memory), 0);
    assert_eq!(offset_of!(sys::PntosPreprocessor, memory), 0);
    assert_eq!(offset_of!(sys::PntosMatrix, memory), 0);
    assert_eq!(offset_of!(sys::PntosEstimateWithCovariance, memory), 0);

    // The estimation types. Their `Managed` impls just assert that `memory`
    // is at offset zero. This is the only check.
    assert_eq!(offset_of!(sys::PntosIntArray, memory), 0);
    assert_eq!(offset_of!(sys::PntosMessageTypeArray, memory), 0);
    assert_eq!(offset_of!(sys::PntosCrossCovariances, memory), 0);
    assert_eq!(offset_of!(sys::PntosGenXandP, memory), 0);
    assert_eq!(offset_of!(sys::PntosStandardDynamicsModel, memory), 0);
    assert_eq!(offset_of!(sys::PntosStandardMeasurementModel, memory), 0);
    assert_eq!(offset_of!(sys::PntosCommonFusionEngine, memory), 0);
    assert_eq!(offset_of!(sys::PntosCommonFusionStrategy, memory), 0);
    assert_eq!(offset_of!(sys::PntosStandardStateBlock, memory), 0);
    assert_eq!(offset_of!(sys::PntosVirtualStateBlock, memory), 0);
    assert_eq!(
        offset_of!(sys::PntosStandardMeasurementProcessor, memory),
        0
    );
    assert_eq!(offset_of!(sys::PntosCommonStateModelProvider, memory), 0);
    assert_eq!(offset_of!(sys::PntosCommonInertial, memory), 0);
    assert_eq!(offset_of!(sys::PntosInertialForcesRates, memory), 0);
    assert_eq!(offset_of!(sys::PntosStandardInertialErrors, memory), 0);
    assert_eq!(
        offset_of!(sys::PntosCommonInitializationStrategy, memory),
        0
    );
    assert_eq!(offset_of!(sys::PntosInitialInertialSolution, memory), 0);
    assert_eq!(
        offset_of!(sys::PntosInitialEstimateWithCovariance, memory),
        0
    );
}

/// Inheritance puts the base struct first, so a `PntosTransportPlugin*` is a
/// valid `PntosCommonPlugin*`. The loader reads `plugin_type` and downcasts.
#[test]
fn plugin_structs_begin_with_their_base() {
    assert_eq!(offset_of!(sys::PntosTransportPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosPreprocessorPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosLoggingPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosRegistryPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosControllerPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosUiPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosFusionPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosInertialPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosFusionStrategyPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosStateModelingPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosInitializationPlugin, common), 0);
    assert_eq!(offset_of!(sys::PntosPlatformIntegrationPlugin, common), 0);
}

/// Estimation objects inherit the same way: `PntosStandardFusionEngine`
/// starts with `PntosCommonFusionEngine`, which starts with `memory`.
#[test]
fn estimation_objects_begin_with_their_base() {
    assert_eq!(offset_of!(sys::PntosStandardFusionEngine, common), 0);
    assert_eq!(offset_of!(sys::PntosStandardFusionStrategy, common), 0);
    assert_eq!(offset_of!(sys::PntosStandardStateModelProvider, common), 0);
    assert_eq!(
        offset_of!(sys::PntosStandardInertialMechanization, common),
        0
    );
    assert_eq!(
        offset_of!(sys::PntosInertialInitializationStrategy, common),
        0
    );
    assert_eq!(offset_of!(sys::PntosEwcInitializationStrategy, common), 0);

    // Check the concrete types too: a header change could break either
    // separately.
    assert_eq!(
        offset_of!(sys::PntosStandardFusionEngine, common)
            + offset_of!(sys::PntosCommonFusionEngine, memory),
        0
    );
}

/// `AspnBase` starts with the message type, which the bridge uses to downcast
/// `wrapped_message`, so `aspn::MessageType` must number them like the C
/// enum.
#[test]
fn aspn_base_is_the_type_header() {
    assert_eq!(
        std::mem::size_of::<sys::AspnBase>(),
        std::mem::size_of::<sys::Aspn23TypeHeader>()
    );
    assert_eq!(offset_of!(sys::Aspn23TypeHeader, message_type), 0);
}

/// A few ASPN message types, checked against the C enum.
#[test]
fn aspn_ordinals_agree_with_the_canonical_crate() {
    use sys::Aspn23MessageType as C;

    assert_eq!(C::ASPN_UNDEFINED, 0);
    assert_eq!(
        C::ASPN_MEASUREMENT_POSITION as u16,
        pntos_api::PntosMessageType::Aspn(aspn::MessageType::MeasurementPosition).ordinal()
    );
    assert_eq!(
        C::ASPN_MEASUREMENT_IMU as u16,
        pntos_api::PntosMessageType::Aspn(aspn::MessageType::MeasurementImu).ordinal()
    );
    assert_eq!(
        C::ASPN_METADATA_BEIDOU_EPHEMERIS as u16,
        pntos_api::PntosMessageType::Aspn(aspn::MessageType::MetadataBeiDouEphemeris).ordinal()
    );
    assert_eq!(
        C::ASPN_MEASUREMENT_VELOCITY as u16,
        pntos_api::PntosMessageType::Aspn(aspn::MessageType::MeasurementVelocity).ordinal()
    );
}

/// pntOS's own message types match `PntosMessageType`.
#[test]
fn extension_ranges_agree() {
    use pntos_api::PntosMessageType as T;

    assert_eq!(
        sys::PntosMessageType::ASPN_EXTENDED_MARKER_MESSAGE as u16,
        T::Marker.ordinal()
    );
    assert_eq!(
        sys::PntosMessageType::ASPN_EXTENDED_SERIALIZED_MESSAGE as u16,
        T::Serialized.ordinal()
    );
    assert_eq!(
        sys::PntosMessageType::PNTOS_EXTENDED_BEGIN as u16,
        T::USER_EXTENDED_BEGIN
    );
}

/// `pntos-abi` and `pntos-api` declare the versions separately. This keeps
/// them in sync.
#[test]
fn version_constants_agree_with_the_api_crate() {
    assert_eq!(pntos_abi::PLUGIN_API_VERSION, pntos_api::PLUGIN_API_VERSION);
    assert_eq!(pntos_abi::LOADER_API_VERSION, pntos_api::LOADER_API_VERSION);
}

/// `PntosPluginsDescription` is plain data, read straight from the symbol
/// table before any plugin exists.
#[test]
fn the_plugins_description_is_not_reference_counted() {
    assert_eq!(
        offset_of!(sys::PntosPluginsDescription, loader_api_version),
        0
    );
    assert_eq!(
        std::mem::size_of::<sys::PntosPluginsDescription>(),
        2 * std::mem::size_of::<u32>() + std::mem::size_of::<*const ()>()
    );
}
