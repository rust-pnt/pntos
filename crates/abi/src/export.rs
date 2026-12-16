//! Exporting Rust plugins to C.
//!
//! Each exported plugin is a single reference-counted allocation holding the
//! `Arc<dyn ...>`, its identifier as a C string, and the C function table. The
//! generated thunks wrap every call in `catch_unwind`, since unwinding through
//! `extern "C"` aborts.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::sync::Mutex;

use pntos_api::orchestration::MessageStreams;
use pntos_api::{
    AnyPlugin, LogLevel, Mediator, Plugin, PluginContext, PluginType, Selection, Stream,
    TransportPlugin,
};

use crate::boundary::{Failure, Report, c_string};
use crate::containers;
use crate::export_registry::export_registry;
use crate::memory::{Extends, ForeignRef, ForeignTable};
use crate::message::{export_message_array, import_message};
use crate::sys;
use crate::vtables::{
    CommonPluginFields, ExportCommonPlugin, ExportMediator, ExportMessageStreamConfig,
    ExportTransportPlugin, MediatorFields, TransportPluginFields, export_common_plugin,
    export_mediator as export_c_mediator, export_transport_plugin, message_stream_config,
};
use crate::{BridgeError, sys::AspnTypeTimestamp};

/// The C value for a plugin type. Not stable across pntOS revisions.
pub fn plugin_type(kind: PluginType) -> sys::PntosPluginTypes::Type {
    use sys::PntosPluginTypes as C;
    match kind {
        PluginType::Controller => C::PNTOS_CONTROLLER_PLUGIN,
        PluginType::Fusion => C::PNTOS_FUSION_PLUGIN,
        PluginType::FusionStrategy => C::PNTOS_FUSION_STRATEGY_PLUGIN,
        PluginType::PlatformIntegration => C::PNTOS_PLATFORM_INTEGRATION_PLUGIN,
        PluginType::Initialization => C::PNTOS_INITIALIZATION_PLUGIN,
        PluginType::Database => C::PNTOS_DATABASE_PLUGIN,
        PluginType::Transport => C::PNTOS_TRANSPORT_PLUGIN,
        PluginType::Ui => C::PNTOS_UI_PLUGIN,
        PluginType::Orchestration => C::PNTOS_ORCHESTRATION_PLUGIN,
        PluginType::OrchestrationStrategy => C::PNTOS_ORCHESTRATION_STRATEGY_PLUGIN,
        PluginType::Registry => C::PNTOS_REGISTRY_PLUGIN,
        PluginType::Inertial => C::PNTOS_INERTIAL_PLUGIN,
        PluginType::StateModeling => C::PNTOS_STATE_MODELING_PLUGIN,
        PluginType::Logging => C::PNTOS_LOGGING_PLUGIN,
        PluginType::Utility => C::PNTOS_UTILITY_PLUGIN,
        PluginType::Preprocessor => C::PNTOS_PREPROCESSOR_PLUGIN,
        // A known value would make C read this plugin as that type's struct.
        PluginType::Unrecognized(v) if is_known(v) => C::PNTOS_UNDEFINED_PLUGIN,
        PluginType::Unrecognized(v) => v,
        // Every known type is handled above, so this would be a bug here.
        _ => C::PNTOS_UNDEFINED_PLUGIN,
    }
}

/// Whether `value` is a plugin type this build has a struct for.
fn is_known(value: sys::PntosPluginTypes::Type) -> bool {
    !matches!(from_plugin_type(value), PluginType::Unrecognized(_))
}

/// The `PluginType` for a C value.
pub fn from_plugin_type(value: sys::PntosPluginTypes::Type) -> PluginType {
    use sys::PntosPluginTypes as C;
    match value {
        C::PNTOS_CONTROLLER_PLUGIN => PluginType::Controller,
        C::PNTOS_FUSION_PLUGIN => PluginType::Fusion,
        C::PNTOS_FUSION_STRATEGY_PLUGIN => PluginType::FusionStrategy,
        C::PNTOS_PLATFORM_INTEGRATION_PLUGIN => PluginType::PlatformIntegration,
        C::PNTOS_INITIALIZATION_PLUGIN => PluginType::Initialization,
        C::PNTOS_DATABASE_PLUGIN => PluginType::Database,
        C::PNTOS_TRANSPORT_PLUGIN => PluginType::Transport,
        C::PNTOS_UI_PLUGIN => PluginType::Ui,
        C::PNTOS_ORCHESTRATION_PLUGIN => PluginType::Orchestration,
        C::PNTOS_ORCHESTRATION_STRATEGY_PLUGIN => PluginType::OrchestrationStrategy,
        C::PNTOS_REGISTRY_PLUGIN => PluginType::Registry,
        C::PNTOS_INERTIAL_PLUGIN => PluginType::Inertial,
        C::PNTOS_STATE_MODELING_PLUGIN => PluginType::StateModeling,
        C::PNTOS_LOGGING_PLUGIN => PluginType::Logging,
        C::PNTOS_UTILITY_PLUGIN => PluginType::Utility,
        C::PNTOS_PREPROCESSOR_PLUGIN => PluginType::Preprocessor,
        other => PluginType::Unrecognized(other),
    }
}

/// The payload of every exported plugin.
pub(crate) struct Shared<P: ?Sized> {
    pub(crate) plugin: Arc<P>,
    /// The same plugin as an [`AnyPlugin`], when [`crate::export_any`]
    /// exported it, so importing it again returns it.
    pub(crate) origin: Option<Arc<dyn AnyPlugin>>,
    /// The mediator from `init_plugin`, for reporting errors. `None` before
    /// `init_plugin` and after `shutdown_plugin`.
    mediator: Mutex<Option<Arc<dyn Mediator>>>,
    /// The same mediator as a C struct, which the stream config functions take
    /// as their receiver.
    pub(crate) mediator_c: Mutex<Option<ForeignRef<sys::PntosMediator>>>,
}

impl<P: ?Sized + Plugin> Shared<P> {
    pub(crate) fn new(plugin: Arc<P>) -> Self {
        let origin = EXPORTING
            .with_borrow(Clone::clone)
            .filter(|any| core::ptr::addr_eq(Arc::as_ptr(any), Arc::as_ptr(&plugin)));
        Self {
            plugin,
            origin,
            mediator: Mutex::new(None),
            mediator_c: Mutex::new(None),
        }
    }

    /// This plugin's `PntosCommonPlugin` fields, as `kind`.
    pub(crate) fn common(&self, kind: PluginType) -> Result<CommonPluginFields, BridgeError> {
        Ok(CommonPluginFields {
            plugin_type: plugin_type(kind),
            identifier: c_string(&self.plugin.id().identifier, "identifier")?,
        })
    }

    /// The mediator, for objects this plugin creates. The C constructors for
    /// strategies, state blocks and inertials don't take one.
    pub(crate) fn mediator(&self) -> Option<Arc<dyn Mediator>> {
        self.mediator.lock().ok().and_then(|m| m.clone())
    }
}

std::thread_local! {
    /// The plugin [`crate::export_any`] is exporting, for [`Shared::new`].
    static EXPORTING: core::cell::RefCell<Option<Arc<dyn AnyPlugin>>> =
        const { core::cell::RefCell::new(None) };
}

/// Run `export` with `plugin` recorded as the plugin being exported.
pub(crate) fn exporting<R>(plugin: &Arc<dyn AnyPlugin>, export: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<dyn AnyPlugin>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            EXPORTING.set(self.0.take());
        }
    }
    let _restore = Restore(EXPORTING.replace(Some(Arc::clone(plugin))));
    export()
}

/// Plugins log errors through their mediator. `Unsupported` isn't logged,
/// since it's a normal answer.
impl<P: ?Sized + Plugin + 'static> Report for Shared<P> {
    fn report(&self, method: &'static str, failure: Failure) {
        if let Failure::Error(pntos_api::Error::Unsupported(_)) = failure {
            return;
        }
        // Release the lock first, since the system may call back in.
        if let Some(m) = self.mediator() {
            m.log(LogLevel::Error, &alloc::format!("{method} {failure}"));
        }
    }
}

/// `init_plugin` returns `void`, so a failure to start is logged, like any
/// other `void` function.
impl<P: ?Sized + Plugin + 'static> ExportCommonPlugin for Shared<P> {
    fn init_plugin(
        &self,
        resources: Option<&str>,
        mediator: Option<ForeignRef<sys::PntosMediator>>,
    ) -> pntos_api::Result<()> {
        let rust: Option<Arc<dyn Mediator>> = mediator.clone().map(crate::import::import_mediator);
        if let Ok(mut slot) = self.mediator.lock() {
            slot.clone_from(&rust);
        }
        if let Ok(mut slot) = self.mediator_c.lock() {
            *slot = mediator;
        }
        self.plugin.init(PluginContext {
            resources: resources.map(String::from),
            mediator: rust,
        })
    }

    /// Drop the mediator, since the plugin mustn't call the system after
    /// shutdown.
    fn shutdown_plugin(&self) -> pntos_api::Result<()> {
        self.plugin.shutdown();
        if let Ok(mut slot) = self.mediator.lock() {
            *slot = None;
        }
        if let Ok(mut slot) = self.mediator_c.lock() {
            *slot = None;
        }
        Ok(())
    }
}

/// Export a plugin as just the common base: identifier, type, `init_plugin`
/// and `shutdown_plugin`. That's everything for Database,
/// OrchestrationStrategy and Utility. The type has to be given, since C casts
/// based on it.
pub fn export_other(
    plugin: Arc<dyn Plugin>,
    declared: pntos_api::CommonPluginType,
) -> Result<ForeignRef<sys::PntosCommonPlugin>, BridgeError> {
    if let Some(wrapped) = crate::memory::unwrap::<
        crate::loader::Foreign<sys::PntosCommonPlugin, pntos_api::CommonPluginType>,
        _,
    >(&*plugin)
    {
        return Ok(wrapped);
    }
    // C would cast a bare `PntosCommonPlugin` to that type's struct.
    if let pntos_api::CommonPluginType::Unrecognized(v) = declared
        && is_known(v)
    {
        return Err(BridgeError::UnsupportedPluginKind);
    }
    let shared = Shared::new(plugin);
    let fields = shared.common(declared.plugin_type())?;
    Ok(export_common_plugin(shared, fields))
}

impl ExportTransportPlugin for Shared<dyn TransportPlugin> {
    fn start_listening(&self) -> pntos_api::Result<()> {
        self.plugin.start_listening()
    }

    fn stop_listening(&self) -> pntos_api::Result<()> {
        self.plugin.stop_listening();
        Ok(())
    }

    fn broadcast_message(
        &self,
        message: ForeignRef<sys::PntosMessage>,
        channel: Option<&str>,
    ) -> pntos_api::Result<()> {
        self.plugin
            .broadcast(Arc::new(import_message(&message)?), channel)
    }
}

/// Export a transport plugin.
pub fn export_transport(
    plugin: Arc<dyn TransportPlugin>,
) -> Result<ForeignRef<sys::PntosTransportPlugin>, BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosTransportPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::Transport)?;
    Ok(export_transport_plugin(
        shared,
        TransportPluginFields { common },
    ))
}

/// An exported plugin, as its `PntosCommonPlugin`.
pub struct ExportedPlugin(ForeignRef<sys::PntosCommonPlugin>);

impl<C: Extends<sys::PntosCommonPlugin>> From<ForeignRef<C>> for ExportedPlugin {
    fn from(plugin: ForeignRef<C>) -> Self {
        Self(plugin.base().clone())
    }
}

impl ExportedPlugin {
    /// Export as just the common base. Taking a
    /// [`pntos_api::CommonPluginType`] means types with their own vtable can't
    /// end up here.
    pub(crate) fn other(
        plugin: Arc<dyn Plugin>,
        declared: pntos_api::CommonPluginType,
    ) -> Result<Self, BridgeError> {
        Ok(Self(export_other(plugin, declared)?))
    }

    /// The plugin's `PntosCommonPlugin`.
    pub fn as_common(&self) -> &ForeignRef<sys::PntosCommonPlugin> {
        &self.0
    }
}

/// The `PntosPluginArray` returned by `plugins_loader`, holding one reference
/// to each plugin.
pub fn plugin_array(plugins: Vec<ExportedPlugin>) -> ForeignRef<sys::PntosPluginArray> {
    containers::plugin_array(plugins.into_iter().map(|p| Some(p.0)).collect())
}

/// Export this library's plugins under the symbol loaders look for.
///
/// List the plugins:
///
/// ```
/// # use pntos_abi::pntos_plugins;
/// # use pntos_api::*;
/// # use std::sync::Arc;
/// # struct MyTransport(PluginId);
/// # impl MyTransport { fn new() -> Self { Self(PluginId::new(PluginType::Transport, "mine")) } }
/// # impl Plugin for MyTransport {
/// #     fn id(&self) -> &PluginId { &self.0 }
/// #     fn init(&self, _: PluginContext) -> Result<()> { Ok(()) }
/// #     fn shutdown(&self) {}
/// # }
/// # impl TransportPlugin for MyTransport {
/// #     fn start_listening(&self) -> Result<()> { Ok(()) }
/// #     fn stop_listening(&self) {}
/// #     fn broadcast(&self, _: Arc<PntosMessage>, _: Option<&str>) -> Result<()> { Ok(()) }
/// # }
/// # impl AnyPlugin for MyTransport {
/// #     fn into_kind(self: Arc<Self>) -> PluginKind { PluginKind::Transport(self) }
/// # }
/// pntos_plugins![MyTransport::new()];
/// ```
///
/// Each is exported as the type from [`AnyPlugin::into_kind`]. If building a
/// plugin can fail, pass `plugins:` a closure returning
/// `Result<Vec<ExportedPlugin>, BridgeError>` instead.
///
/// [`AnyPlugin::into_kind`]: pntos_api::AnyPlugin::into_kind
///
/// If the factory returns `Err` or panics, the loader gets an empty array and
/// the error is printed to stderr. The host continues.
///
/// The symbol defaults to [`crate::DEFAULT_SYMBOL`]
/// (`PNTOS_PLUGIN_MAGIC_SYMBOL`).
#[macro_export]
macro_rules! pntos_plugins {
    (symbol: $symbol:ident, plugins: $factory:expr $(,)?) => {
        #[unsafe(no_mangle)]
        pub static $symbol: $crate::sys::PntosPluginsDescription =
            $crate::sys::PntosPluginsDescription {
                loader_api_version: $crate::LOADER_API_VERSION,
                plugin_api_version: $crate::PLUGIN_API_VERSION,
                plugins_loader: Some({
                    unsafe extern "C" fn load() -> *mut $crate::sys::PntosPluginArray {
                        $crate::__load_plugins(::core::module_path!(), $factory)
                    }
                    load
                }),
            };
    };
    (plugins: $factory:expr $(,)?) => {
        $crate::pntos_plugins! {
            symbol: PNTOS_PLUGIN_MAGIC_SYMBOL,
            plugins: $factory,
        }
    };
    ($($plugin:expr),+ $(,)?) => {
        $crate::pntos_plugins! {
            plugins: || {
                ::core::result::Result::Ok(::std::vec![
                    $($crate::export_any(::std::sync::Arc::new($plugin))?),+
                ])
            },
        }
    };
}

/// The body of the loader function [`pntos_plugins!`] defines. `loader.h`
/// does not allow NULL, so a failed or panicking `factory` returns an
/// empty array.
#[doc(hidden)]
pub fn __load_plugins(
    library: &str,
    factory: fn() -> Result<Vec<ExportedPlugin>, BridgeError>,
) -> *mut sys::PntosPluginArray {
    let plugins = match std::panic::catch_unwind(factory) {
        Ok(Ok(plugins)) => plugins,
        Ok(Err(error)) => {
            crate::boundary::contain((), || std::eprintln!("{library}: {error}"));
            Vec::new()
        }
        Err(_) => {
            crate::boundary::contain((), || {
                std::eprintln!("{library}: building the plugins panicked");
            });
            Vec::new()
        }
    };
    plugin_array(plugins).into_ptr()
}

/// The payload of an exported mediator.
pub(crate) struct MediatorPayload {
    pub(crate) mediator: Arc<dyn Mediator>,
    /// The plugin's subscriptions, set up by `init_orchestration_plugin`
    /// after `init_plugin`.
    streams: Arc<Mutex<Option<Arc<dyn MessageStreams>>>>,
}

/// A mediator exported to a C plugin, plus the subscriptions the stream
/// config functions change.
pub struct ExportedMediator {
    mediator: ForeignRef<sys::PntosMediator>,
    streams: Arc<Mutex<Option<Arc<dyn MessageStreams>>>>,
}

impl ExportedMediator {
    /// The C mediator.
    pub fn as_foreign(&self) -> &ForeignRef<sys::PntosMediator> {
        &self.mediator
    }

    /// Attach the plugin's subscriptions. Call after `init_plugin`, since the
    /// `PntosMessageStreamConfig` functions take the mediator as `self`.
    pub fn attach_streams(&self, streams: Arc<dyn MessageStreams>) {
        if let Ok(mut slot) = self.streams.lock() {
            *slot = Some(streams);
        }
    }
}

/// Export a Rust mediator to a C plugin, with its registry exported
/// alongside.
pub fn export_mediator(mediator: Arc<dyn Mediator>) -> ExportedMediator {
    // `Mediator::registry` returns a borrow, so the exported registry keeps
    // the mediator. A C registry exports as itself.
    let registry = crate::import::ForeignRegistry::unwrap(mediator.registry())
        .unwrap_or_else(|| export_registry(Arc::new(MediatorRegistry(Arc::clone(&mediator)))));
    let streams = Arc::default();
    let payload = MediatorPayload {
        mediator,
        streams: Arc::clone(&streams),
    };
    ExportedMediator {
        mediator: export_c_mediator(payload, MediatorFields { registry }),
        streams,
    }
}

/// The stream config functions a controller passes to an orchestration plugin.
/// They're stateless. Everything is in the mediator each call gets, which
/// must come from [`export_mediator`].
#[allow(unsafe_code)]
pub fn stream_config() -> ForeignTable<sys::PntosMessageStreamConfig> {
    // SAFETY: these expect a receiver from `export_mediator`, and the header
    // only ever passes the plugin's own mediator, which a Rust controller
    // makes with `export_mediator`.
    unsafe { message_stream_config::<sys::PntosMediator, MediatorFields, MediatorPayload>() }
}

/// Mediator functions log their own failures through the mediator.
impl Report for MediatorPayload {
    fn report(&self, method: &'static str, failure: Failure) {
        self.mediator
            .log(LogLevel::Error, &alloc::format!("{method} {failure}"));
    }
}

impl ExportMediator for MediatorPayload {
    fn get_filter_description_list(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStringArray>>> {
        Ok(Some(containers::string_array(
            self.mediator.filter_descriptions(),
        )?))
    }

    /// NULL means the filter is unknown.
    fn request_solutions(
        &self,
        solution_times: &[AspnTypeTimestamp],
        filter_description: Option<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMessageArray>>> {
        let times: Vec<aspn::TypeTimestamp> = solution_times
            .iter()
            .map(|t| aspn::TypeTimestamp {
                elapsed_nsec: t.elapsed_nsec,
            })
            .collect();
        let Ok(solutions) = self.mediator.request_solutions(&times, filter_description) else {
            return Ok(None);
        };
        Ok(Some(export_message_array(
            solutions.iter().map(Option::as_deref),
        )?))
    }

    fn process_pntos_message(
        &self,
        message: ForeignRef<sys::PntosMessage>,
    ) -> pntos_api::Result<()> {
        self.mediator
            .process_message(Arc::new(import_message(&message)?));
        Ok(())
    }

    fn broadcast_aspn_message(
        &self,
        message: ForeignRef<sys::PntosMessage>,
        transport: Option<&str>,
        destination_identifier: Option<&str>,
    ) -> pntos_api::Result<()> {
        self.mediator.broadcast(
            Arc::new(import_message(&message)?),
            transport,
            destination_identifier,
        );
        Ok(())
    }

    fn log_message(
        &self,
        level: sys::PntosLoggingLevel::Type,
        message: &str,
    ) -> pntos_api::Result<()> {
        self.mediator.log(crate::from_log_level(level), message);
        Ok(())
    }
}

/// A mediator's subscriptions. Without any (the plugin isn't an
/// orchestrator), calls are ignored.
impl MediatorPayload {
    fn streams(&self, change: impl FnOnce(&dyn MessageStreams)) -> pntos_api::Result<()> {
        let streams = self.streams.lock().ok().and_then(|s| s.clone());
        if let Some(streams) = streams {
            change(streams.as_ref());
        }
        Ok(())
    }
}

/// `None` for a type outside the 16-bit range message types use.
fn selection(kind: sys::PntosMessageType::Type, source: Option<&str>) -> Option<Selection<'_>> {
    let kind = pntos_api::PntosMessageType::from_ordinal(u16::try_from(kind).ok()?);
    Some(Selection::of(kind, source))
}

fn out_of_range(kind: sys::PntosMessageType::Type) -> pntos_api::Error {
    pntos_api::Error::Config(alloc::format!(
        "message type {kind} is out of range. Message types fit in 16 bits."
    ))
}

fn all(enable: bool, stream: Stream, s: &dyn MessageStreams) {
    if enable {
        s.subscribe(stream, Selection::All);
    } else {
        s.unsubscribe(stream, Selection::All);
    }
}

impl ExportMessageStreamConfig for MediatorPayload {
    fn sequenced_stream_add(
        &self,
        kind: sys::PntosMessageType::Type,
        source: Option<&str>,
    ) -> pntos_api::Result<()> {
        let selection = selection(kind, source).ok_or_else(|| out_of_range(kind))?;
        self.streams(|s| s.subscribe(Stream::Sequenced, selection))
    }

    fn sequenced_stream_remove(
        &self,
        kind: sys::PntosMessageType::Type,
        source: Option<&str>,
    ) -> pntos_api::Result<()> {
        let selection = selection(kind, source).ok_or_else(|| out_of_range(kind))?;
        self.streams(|s| s.unsubscribe(Stream::Sequenced, selection))
    }

    fn sequenced_stream_all(&self, enable: bool) -> pntos_api::Result<()> {
        self.streams(|s| all(enable, Stream::Sequenced, s))
    }

    fn immediate_stream_add(
        &self,
        kind: sys::PntosMessageType::Type,
        source: Option<&str>,
    ) -> pntos_api::Result<()> {
        let selection = selection(kind, source).ok_or_else(|| out_of_range(kind))?;
        self.streams(|s| s.subscribe(Stream::Immediate, selection))
    }

    fn immediate_stream_remove(
        &self,
        kind: sys::PntosMessageType::Type,
        source: Option<&str>,
    ) -> pntos_api::Result<()> {
        let selection = selection(kind, source).ok_or_else(|| out_of_range(kind))?;
        self.streams(|s| s.unsubscribe(Stream::Immediate, selection))
    }

    fn immediate_stream_all(&self, enable: bool) -> pntos_api::Result<()> {
        self.streams(|s| all(enable, Stream::Immediate, s))
    }
}

/// A mediator's registry, owned.
struct MediatorRegistry(Arc<dyn Mediator>);

impl pntos_api::Registry for MediatorRegistry {
    fn open(&self, group: &str) -> alloc::boxed::Box<dyn pntos_api::KeyValueStore + '_> {
        self.0.registry().open(group)
    }
    fn groups(&self) -> Vec<String> {
        self.0.registry().groups()
    }
    fn has_group(&self, group: &str) -> bool {
        self.0.registry().has_group(group)
    }
    fn on_new_group(&self, observer: Arc<dyn pntos_api::GroupObserver>) -> pntos_api::Result<()> {
        self.0.registry().on_new_group(observer)
    }
}
