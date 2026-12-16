//! Loading plugins from shared libraries.
//!
//! `dlopen` the library, find its plugins description, check the API
//! versions, and wrap each plugin's vtable in the [`pntos_api`] traits.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use libloading::{Library, Symbol};
use pntos_api::fusion::{FusionEngineBuilder, NewFusionEngine};
use pntos_api::fusion_strategy::StandardFusionStrategy;
use pntos_api::inertial::{InertialKind, InertialType};
use pntos_api::initialization::{InitializationStrategyKind, InitializationType};
use pntos_api::orchestration::MessageStreams;
use pntos_api::state_modeling::{FusionType, StateModelProvider};
use pntos_api::{
    AnyPlugin, CommonPluginType, ControllerPlugin, Delivery, Error, LogLevel, LoggingPlugin,
    Mediator, OrchestrationPlugin, PlatformIntegrationPlugin, Plugin, PluginContext, PluginId,
    PluginKind, PluginSet, PluginType, PntosMessage, Preprocessor, PreprocessorPlugin, Registry,
    RegistryPlugin, TransportPlugin, UiPlugin,
};

use crate::boundary::lossy;
use crate::export::{ExportedMediator, export_mediator, from_plugin_type, plugin_type};
use crate::export_plugins::export_plugin_array;
use crate::export_strategy::fusion_type;
use crate::import::{read_string_array, unknown_filter};
use crate::import_initialization::{initialization_type, kind_of};
use crate::memory::{ForeignRef, Managed};
use crate::message::{export_message, import_message};
use crate::report::Reporter;
use crate::{
    BridgeError, ForeignEwcInitialization, ForeignInertial, ForeignInertialInitialization,
    ForeignMechanization, ForeignStateModelProvider, ForeignStrategy, sys,
};

/// The symbol every pntOS loader looks for. Override with
/// [`Loader::with_symbol`].
pub const DEFAULT_SYMBOL: &str = "PNTOS_PLUGIN_MAGIC_SYMBOL";

/// Why a library couldn't be loaded.
#[derive(Debug)]
pub enum LoadError {
    /// `dlopen` failed, or it isn't a shared library.
    Open {
        /// The library.
        path: PathBuf,
        /// The error from `dlopen`.
        source: libloading::Error,
    },

    /// No plugins description under that symbol.
    NoDescription {
        /// The library.
        path: PathBuf,
        /// The symbol looked for.
        symbol: String,
    },

    /// Built against a different loader or plugin API version, so the struct
    /// layouts may differ.
    VersionMismatch {
        /// The library.
        path: PathBuf,
        /// Which version: the loader API or the plugin API.
        what: &'static str,
        /// The version in the library.
        found: u32,
        /// The version of this build.
        expected: u32,
    },

    /// No loader function, or it returned no plugins.
    NoPlugins {
        /// The library.
        path: PathBuf,
    },
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open { path, source } => {
                write!(f, "could not open {}: {source}", path.display())
            }
            Self::NoDescription { path, symbol } => write!(
                f,
                "{} has no `{symbol}` symbol; it may have been built for a \
                 distribution that names it differently",
                path.display()
            ),
            Self::VersionMismatch {
                path,
                what,
                found,
                expected,
            } => write!(
                f,
                "{} reports {what} version {found}, but this build speaks \
                 {expected}; struct layouts cannot be assumed to agree",
                path.display()
            ),
            Self::NoPlugins { path } => {
                write!(f, "{} returned no plugins", path.display())
            }
        }
    }
}

impl core::error::Error for LoadError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Open { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Loads pntOS plugins from shared libraries.
pub struct Loader {
    symbol: String,
}

impl Default for Loader {
    fn default() -> Self {
        Self::new()
    }
}

impl Loader {
    /// A loader that looks for [`DEFAULT_SYMBOL`].
    pub fn new() -> Self {
        Self {
            symbol: String::from(DEFAULT_SYMBOL),
        }
    }

    /// Look for a different symbol.
    pub fn with_symbol(symbol: impl Into<String>) -> Self {
        Self {
            symbol: symbol.into(),
        }
    }

    /// Load every plugin in a library. The library is never unloaded. See
    /// `MAPPED`.
    #[allow(unsafe_code)]
    pub fn load(&self, path: impl AsRef<Path>) -> Result<Vec<Arc<dyn AnyPlugin>>, LoadError> {
        let path = path.as_ref().to_path_buf();
        let no_plugins = || LoadError::NoPlugins { path: path.clone() };

        // SAFETY: this runs the library's initialisers. Loading a plugin means
        // trusting it.
        let library = unsafe { Library::new(&path) }.map_err(|source| LoadError::Open {
            path: path.clone(),
            source,
        })?;
        crate::probe::loaded();

        // SAFETY: the header declares this symbol with this type.
        let description: Symbol<'_, *const sys::PntosPluginsDescription> = unsafe {
            library.get(self.symbol.as_bytes())
        }
        .map_err(|_| LoadError::NoDescription {
            path: path.clone(),
            symbol: self.symbol.clone(),
        })?;
        let description: *const sys::PntosPluginsDescription = *description;
        // SAFETY: the description is a static in `library`, which is open here
        // and never closed once the versions match.
        let description = unsafe { description.as_ref() }.ok_or_else(no_plugins)?;

        // With mismatched versions, nothing else can be trusted.
        check(
            &path,
            "loader API",
            description.loader_api_version,
            crate::LOADER_API_VERSION,
        )?;
        check(
            &path,
            "plugin API",
            description.plugin_api_version,
            crate::PLUGIN_API_VERSION,
        )?;

        // The loader function can leave pointers into the library behind, even
        // when it fails, so the library stays loaded from here on.
        keep_mapped(library);

        let loader = description.plugins_loader.ok_or_else(no_plugins)?;
        // SAFETY: the versions match, so the loader follows the header.
        let array = core::ptr::NonNull::new(unsafe { loader() }).ok_or_else(no_plugins)?;
        // SAFETY: the loader returns a live plugin array and hands us one
        // reference.
        let array = unsafe { ForeignRef::from_owned(array) };
        Ok(array
            .plugins()
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .filter_map(wrap)
            .collect())
    }
}

fn check(path: &Path, what: &'static str, found: u32, expected: u32) -> Result<(), LoadError> {
    if found == expected {
        return Ok(());
    }
    Err(LoadError::VersionMismatch {
        path: path.to_path_buf(),
        what,
        found,
        expected,
    })
}

/// Every loaded library. They're never unloaded: plugins hand out objects
/// with function pointers into them, so `dlclose` would be unsound.
static MAPPED: Mutex<Vec<Library>> = Mutex::new(Vec::new());

/// Keep a library loaded forever. See `MAPPED`.
fn keep_mapped(library: Library) {
    // Poisoning just means an earlier push panicked, which is harmless.
    match MAPPED.lock() {
        Ok(mut mapped) => mapped.push(library),
        Err(_) => core::mem::forget(library),
    }
}

/// Wrap a C plugin as its declared type. `None` if its `plugin_type` and
/// struct disagree.
pub fn wrap(common: ForeignRef<sys::PntosCommonPlugin>) -> Option<Arc<dyn AnyPlugin>> {
    let kind = from_plugin_type(common.plugin_type());
    // One of our own exports comes back as the Rust plugin it was.
    if let Some(original) = exported_plugin(&common, kind) {
        return Some(original);
    }
    let identifier = common.identifier().map(lossy).unwrap_or_default();
    let id = PluginId::new(kind, identifier);

    fn plugin<C: Managed + 'static, E: Send + Sync + 'static>(
        common: &ForeignRef<sys::PntosCommonPlugin>,
        plugin: Option<ForeignRef<C>>,
        id: PluginId,
        extra: E,
    ) -> Option<Arc<dyn AnyPlugin>>
    where
        Foreign<C, E>: AnyPlugin,
    {
        Some(Arc::new(Foreign::new(common.clone(), plugin?, id, extra)))
    }

    let c = &common;
    match kind {
        PluginType::Transport => plugin(c, c.transport_plugin(), id, ()),
        PluginType::Logging => plugin(c, c.logging_plugin(), id, ()),
        PluginType::Registry => plugin(c, c.registry_plugin(), id, ()),
        PluginType::Controller => plugin(c, c.controller_plugin(), id, ()),
        PluginType::Orchestration => plugin(c, c.orchestration_plugin(), id, ()),
        PluginType::PlatformIntegration => plugin(c, c.platform_integration_plugin(), id, ()),
        PluginType::Ui => plugin(c, c.ui_plugin(), id, ()),
        PluginType::FusionStrategy => plugin(c, c.fusion_strategy_plugin(), id, ()),
        PluginType::Initialization => plugin(c, c.initialization_plugin(), id, ()),
        PluginType::Fusion => plugin(c, c.fusion_plugin(), id, ()),
        PluginType::Inertial => plugin(c, c.inertial_plugin(), id, ()),
        PluginType::StateModeling => plugin(c, c.state_modeling_plugin(), id, ()),
        PluginType::Preprocessor => {
            // Read once at load: the trait returns borrows, and the table never
            // changes.
            let p = c.preprocessor_plugin()?;
            let kinds: Vec<String> = p
                .preprocessor_identifiers()
                .unwrap_or_default()
                .into_iter()
                .map(|k| k.map(lossy).unwrap_or_default())
                .collect();
            plugin(c, Some(p), id, kinds)
        }
        // Unknown types still load and can be initialised and shut down. For
        // Database, OrchestrationStrategy and Utility that's all there is.
        _ => {
            let common_type = CommonPluginType::from_plugin_type(kind)
                .unwrap_or(CommonPluginType::Unrecognized(c.plugin_type()));
            plugin(c, Some(c.clone()), id, common_type)
        }
    }
}

/// The Rust plugin behind `common`, if [`crate::export_any`] exported it.
fn exported_plugin(
    common: &ForeignRef<sys::PntosCommonPlugin>,
    kind: PluginType,
) -> Option<Arc<dyn AnyPlugin>> {
    use crate::vtables as v;
    use pntos_api::StateModelingPlugin;
    use pntos_api::{FusionPlugin, FusionStrategyPlugin, InertialPlugin, InitializationPlugin};

    fn origin<C: Managed + 'static, P: ?Sized + 'static, F: 'static>(
        plugin: Option<ForeignRef<C>>,
    ) -> Option<Arc<dyn AnyPlugin>> {
        let plugin = plugin?;
        plugin
            .exported::<(crate::export::Shared<P>, F)>()?
            .0
            .origin
            .clone()
    }

    let c = common;
    match kind {
        PluginType::Transport => {
            origin::<_, dyn TransportPlugin, v::TransportPluginFields>(c.transport_plugin())
        }
        PluginType::Logging => {
            origin::<_, dyn LoggingPlugin, v::LoggingPluginFields>(c.logging_plugin())
        }
        PluginType::Registry => {
            origin::<_, dyn RegistryPlugin, v::RegistryPluginFields>(c.registry_plugin())
        }
        PluginType::Controller => {
            origin::<_, dyn ControllerPlugin, v::ControllerPluginFields>(c.controller_plugin())
        }
        PluginType::Orchestration => {
            origin::<_, dyn OrchestrationPlugin, v::OrchestrationPluginFields>(
                c.orchestration_plugin(),
            )
        }
        PluginType::PlatformIntegration => {
            origin::<_, dyn PlatformIntegrationPlugin, v::PlatformIntegrationPluginFields>(
                c.platform_integration_plugin(),
            )
        }
        PluginType::Ui => origin::<_, dyn UiPlugin, v::UiPluginFields>(c.ui_plugin()),
        PluginType::FusionStrategy => {
            origin::<_, dyn FusionStrategyPlugin, v::FusionStrategyPluginFields>(
                c.fusion_strategy_plugin(),
            )
        }
        PluginType::Initialization => {
            origin::<_, dyn InitializationPlugin, v::InitializationPluginFields>(
                c.initialization_plugin(),
            )
        }
        PluginType::Fusion => {
            origin::<_, dyn FusionPlugin, v::FusionPluginFields>(c.fusion_plugin())
        }
        PluginType::Inertial => {
            origin::<_, dyn InertialPlugin, v::InertialPluginFields>(c.inertial_plugin())
        }
        PluginType::StateModeling => {
            origin::<_, dyn StateModelingPlugin, v::StateModelingPluginFields>(
                c.state_modeling_plugin(),
            )
        }
        PluginType::Preprocessor => {
            origin::<_, dyn PreprocessorPlugin, v::PreprocessorPluginFields>(
                c.preprocessor_plugin(),
            )
        }
        _ => origin::<_, dyn Plugin, v::CommonPluginFields>(Some(c.clone())),
    }
}

/// A C plugin, wrapped as a Rust plugin.
pub(crate) struct Foreign<C: Managed, E = ()> {
    id: PluginId,
    common: ForeignRef<sys::PntosCommonPlugin>,
    plugin: ForeignRef<C>,
    /// Type-specific data after the common part, read at load.
    extra: E,
    /// The mediator passed to `init_plugin`, kept until `shutdown` in case
    /// the plugin releases its own reference.
    mediator: Mutex<Option<ExportedMediator>>,
    /// Where to report failures from calls that return nothing.
    log: Mutex<Option<Arc<dyn Mediator>>>,
}

impl<C: Managed, E> Foreign<C, E> {
    fn new(
        common: ForeignRef<sys::PntosCommonPlugin>,
        plugin: ForeignRef<C>,
        id: PluginId,
        extra: E,
    ) -> Self {
        Self {
            id,
            common,
            plugin,
            extra,
            mediator: Mutex::new(None),
            log: Mutex::new(None),
        }
    }

    /// The mediator from `init`, for objects this plugin creates.
    fn logger(&self) -> Option<Arc<dyn Mediator>> {
        self.log.lock().ok().and_then(|l| l.clone())
    }

    /// Log a failure from a call that returns nothing.
    fn report(&self, problem: &dyn fmt::Display) {
        if let Some(log) = self.logger() {
            log.log(
                LogLevel::Error,
                &alloc::format!("{}: {problem}", self.id.identifier),
            );
        }
    }

    /// The error when a factory returns NULL.
    fn declined(&self, what: fmt::Arguments<'_>) -> Error {
        Error::Unsupported(alloc::format!(
            "`{}` declined to build {what}",
            self.id.identifier
        ))
    }
}

impl<C: Managed + 'static, E: Send + Sync + 'static> Plugin for Foreign<C, E> {
    fn id(&self) -> &PluginId {
        &self.id
    }

    /// The plugin gets one reference to a new mediator and we keep another,
    /// so it survives the plugin releasing its own.
    fn init(&self, context: PluginContext) -> pntos_api::Result<()> {
        if let Ok(mut log) = self.log.lock() {
            log.clone_from(&context.mediator);
        }
        let mediator = context.mediator.map(export_mediator);
        let given = mediator.as_ref().map(|m| m.as_foreign().clone());
        if let Ok(mut slot) = self.mediator.lock() {
            *slot = mediator;
        }
        optional(self.common.init_plugin(context.resources.as_deref(), given))
    }

    fn shutdown(&self) {
        let _ = self.common.shutdown_plugin();
        if let Ok(mut slot) = self.mediator.lock() {
            slot.take();
        }
        if let Ok(mut log) = self.log.lock() {
            log.take();
        }
    }
}

/// Treat a missing `void` function as a no-op.
fn optional(result: Result<(), BridgeError>) -> pntos_api::Result<()> {
    match result {
        Err(BridgeError::Absent(_)) => Ok(()),
        other => other.map_err(Error::from),
    }
}

/// Give `object` its plugin's logger, if it has one.
fn logging<T>(
    object: T,
    mediator: Option<Arc<dyn Mediator>>,
    attach: fn(T, Arc<dyn Mediator>) -> T,
) -> T {
    match mediator {
        Some(mediator) => attach(object, mediator),
        None => object,
    }
}

/// A plugin of a type this build doesn't know, as a bare `PntosCommonPlugin`.
impl AnyPlugin for Foreign<sys::PntosCommonPlugin, CommonPluginType> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Common(self.extra)
    }
}

impl AnyPlugin for Foreign<sys::PntosInitializationPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Initialization(self)
    }
}

impl pntos_api::InitializationPlugin for Foreign<sys::PntosInitializationPlugin> {
    fn supports(&self, kind: InitializationType) -> bool {
        self.plugin
            .is_initialization_type_supported(initialization_type(kind))
            .unwrap_or(false)
    }

    /// The kind comes from what the C factory returned.
    fn new_strategy(
        &self,
        kind: InitializationType,
        config_group: Option<&str>,
    ) -> pntos_api::Result<InitializationStrategyKind> {
        let strategy = self
            .plugin
            .new_initialization_strategy(initialization_type(kind), config_group)?
            .ok_or_else(|| self.declined(format_args!("a {kind} strategy")))?;
        let family = kind_of(&strategy)?;
        if let Some(s) = strategy.inertial() {
            return Ok(InitializationStrategyKind::Inertial(Arc::new(logging(
                ForeignInertialInitialization::new(s),
                self.logger(),
                ForeignInertialInitialization::logging_to,
            ))));
        }
        let s = strategy
            .ewc()
            .ok_or_else(|| Error::Other(alloc::format!("{family} strategy has no struct")))?;
        Ok(InitializationStrategyKind::EstimateWithCovariance(
            Arc::new(logging(
                ForeignEwcInitialization::new(s),
                self.logger(),
                ForeignEwcInitialization::logging_to,
            )),
        ))
    }
}

impl AnyPlugin for Foreign<sys::PntosFusionPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Fusion(self)
    }
}

impl pntos_api::FusionPlugin for Foreign<sys::PntosFusionPlugin> {
    fn supports(&self, fusion: FusionType) -> bool {
        self.plugin
            .is_fusion_type_supported(fusion_type(fusion))
            .unwrap_or(false)
    }

    /// A NULL `get_strategy` is the only sign the engine needs a strategy.
    fn new_fusion_engine(&self, fusion: FusionType) -> pntos_api::Result<NewFusionEngine> {
        let engine = self
            .plugin
            .new_fusion_engine(fusion_type(fusion))?
            .ok_or_else(|| self.declined(format_args!("a {fusion} engine")))?;
        let engine = engine.standard().ok_or_else(|| {
            Error::Unsupported(alloc::format!(
                "this build can only use a standard-model engine, not {fusion}"
            ))
        })?;
        let engine = crate::import_engine::import_engine(engine);
        Ok(match engine.strategy() {
            Some(_) => NewFusionEngine::Ready(engine),
            None => NewFusionEngine::NeedsStrategy(FusionEngineBuilder::new(engine)),
        })
    }
}

impl AnyPlugin for Foreign<sys::PntosStateModelingPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::StateModeling(self)
    }
}

impl pntos_api::StateModelingPlugin for Foreign<sys::PntosStateModelingPlugin> {
    fn supports(&self, fusion: FusionType) -> bool {
        self.plugin
            .is_fusion_type_supported(fusion_type(fusion))
            .unwrap_or(false)
    }

    fn new_state_model_provider(
        &self,
        fusion: FusionType,
    ) -> pntos_api::Result<Arc<dyn StateModelProvider>> {
        let provider = self
            .plugin
            .new_state_model_provider(fusion_type(fusion))?
            .ok_or_else(|| {
                Error::Unavailable(alloc::format!(
                    "`{}` declined to build a {fusion} state model provider",
                    self.id.identifier
                ))
            })?;
        let provider = provider.standard().ok_or_else(|| {
            Error::Unsupported(alloc::format!(
                "this build can only use a standard-model provider, not {fusion}"
            ))
        })?;
        Ok(Arc::new(logging(
            ForeignStateModelProvider::new(provider)?,
            self.logger(),
            ForeignStateModelProvider::logging_to,
        )))
    }
}

impl AnyPlugin for Foreign<sys::PntosInertialPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Inertial(self)
    }
}

impl pntos_api::InertialPlugin for Foreign<sys::PntosInertialPlugin> {
    fn supports(&self, inertial_type: InertialType) -> bool {
        self.plugin
            .is_inertial_type_supported(inertial_kind(inertial_type))
            .unwrap_or(false)
    }

    /// Only the base's type field shows which it is.
    fn new_inertial(
        &self,
        inertial_type: InertialType,
        alignment: Arc<PntosMessage>,
        config_group: Option<&str>,
    ) -> pntos_api::Result<InertialKind> {
        let inertial = self
            .plugin
            .new_inertial(
                inertial_kind(inertial_type),
                export_message(&alignment)?,
                config_group,
            )?
            .ok_or_else(|| self.declined(format_args!("a {inertial_type} inertial")))?;
        Ok(match ForeignMechanization::new(inertial) {
            Ok(m) => InertialKind::Mechanization(Arc::new(logging(
                m,
                self.logger(),
                ForeignMechanization::logging_to,
            ))),
            Err(plain) => InertialKind::External(Arc::new(logging(
                plain,
                self.logger(),
                ForeignInertial::logging_to,
            ))),
        })
    }
}

fn inertial_kind(kind: InertialType) -> sys::PntosInertialType::Type {
    match kind {
        InertialType::StandardMechanization => {
            sys::PntosInertialType::PNTOS_STANDARD_INERTIAL_MECHANIZATION
        }
        InertialType::External => sys::PntosInertialType::PNTOS_EXTERNAL_INERTIAL,
        InertialType::Unrecognized(v) => v,
        _ => sys::PntosInertialType::PNTOS_EXTERNAL_INERTIAL,
    }
}

impl AnyPlugin for Foreign<sys::PntosFusionStrategyPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::FusionStrategy(self)
    }
}

impl pntos_api::FusionStrategyPlugin for Foreign<sys::PntosFusionStrategyPlugin> {
    fn supports(&self, fusion: FusionType) -> bool {
        self.plugin
            .is_fusion_type_supported(fusion_type(fusion))
            .unwrap_or(false)
    }

    fn new_fusion_strategy(
        &self,
        fusion: FusionType,
    ) -> pntos_api::Result<Arc<dyn StandardFusionStrategy>> {
        let strategy = self
            .plugin
            .new_fusion_strategy(fusion_type(fusion))?
            .ok_or_else(|| self.declined(format_args!("a {fusion} strategy")))?;
        let strategy = strategy.standard().ok_or_else(|| {
            Error::Unsupported(alloc::format!(
                "this build can only use a standard-model strategy, not {fusion}"
            ))
        })?;
        Ok(Arc::new(ForeignStrategy::new(strategy)))
    }
}

impl TransportPlugin for Foreign<sys::PntosTransportPlugin> {
    fn start_listening(&self) -> pntos_api::Result<()> {
        optional(self.plugin.start_listening())
    }

    fn stop_listening(&self) {
        let _ = self.plugin.stop_listening();
    }

    fn broadcast(
        &self,
        message: Arc<PntosMessage>,
        channel: Option<&str>,
    ) -> pntos_api::Result<()> {
        optional(
            self.plugin
                .broadcast_message(export_message(&message)?, channel),
        )
    }
}

impl AnyPlugin for Foreign<sys::PntosTransportPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Transport(self)
    }
}

impl LoggingPlugin for Foreign<sys::PntosLoggingPlugin> {
    /// NULs become spaces so C gets the whole line.
    fn log(&self, source: &PluginId, level: LogLevel, message: &str) {
        let _ = self.plugin.log(
            plugin_type(source.plugin_type),
            &source.identifier,
            crate::log_level(level),
            &message.replace('\0', " "),
        );
    }
}

impl AnyPlugin for Foreign<sys::PntosLoggingPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Logging(self)
    }
}

impl RegistryPlugin for Foreign<sys::PntosRegistryPlugin> {
    /// NULL is the only way C can report failure.
    fn new_registry(&self, initial_config: Option<&str>) -> pntos_api::Result<Arc<dyn Registry>> {
        let registry = self
            .plugin
            .new_registry(initial_config)?
            .ok_or_else(|| self.declined(format_args!("a registry")))?;
        Ok(crate::import::import_registry(registry))
    }
}

impl AnyPlugin for Foreign<sys::PntosRegistryPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Registry(self)
    }
}

impl PreprocessorPlugin for Foreign<sys::PntosPreprocessorPlugin, Vec<String>> {
    fn kinds(&self) -> Vec<&str> {
        self.extra.iter().map(String::as_str).collect()
    }

    fn new_preprocessor(
        &self,
        index: usize,
        config_group: Option<&str>,
    ) -> pntos_api::Result<alloc::boxed::Box<dyn Preprocessor>> {
        let preprocessor = self
            .plugin
            .new_preprocessor(index, config_group)?
            .ok_or_else(|| self.declined(format_args!("preprocessor {index}")))?;
        Ok(alloc::boxed::Box::new(ForeignPreprocessor {
            preprocessor,
            report: Reporter::to(self.logger()),
        }))
    }
}

impl AnyPlugin for Foreign<sys::PntosPreprocessorPlugin, Vec<String>> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Preprocessor(self)
    }
}

pub(crate) struct ForeignPreprocessor {
    preprocessor: ForeignRef<sys::PntosPreprocessor>,
    report: Reporter,
}

impl<C: Managed + 'static, E: 'static> crate::memory::Wraps<C> for Foreign<C, E> {
    fn wrapped(&self) -> &ForeignRef<C> {
        &self.plugin
    }
}

impl crate::memory::Wraps<sys::PntosPreprocessor> for ForeignPreprocessor {
    fn wrapped(&self) -> &ForeignRef<sys::PntosPreprocessor> {
        &self.preprocessor
    }
}

impl Preprocessor for ForeignPreprocessor {
    /// On failure, the message is passed through unchanged. An empty array
    /// means it was dropped.
    fn process(&self, message: Arc<PntosMessage>) -> Vec<Arc<PntosMessage>> {
        let exported = match export_message(&message) {
            Ok(exported) => exported,
            Err(e) => {
                self.report.dropped("a preprocessor", &e);
                return alloc::vec![message];
            }
        };
        let Ok(Some(array)) = self.preprocessor.process_pntos_message(exported) else {
            return alloc::vec![message];
        };
        array
            .messages()
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .filter_map(|m| import_message(&m).ok().map(Arc::new))
            .collect()
    }
}

impl OrchestrationPlugin for Foreign<sys::PntosOrchestrationPlugin> {
    /// Must come after `init`, since the stream config functions take the
    /// plugin's mediator as their receiver.
    fn init_orchestration(
        &self,
        plugins: PluginSet,
        streams: Arc<dyn MessageStreams>,
    ) -> pntos_api::Result<()> {
        let attached = self
            .mediator
            .lock()
            .ok()
            .and_then(|m| m.as_ref().map(|m| m.attach_streams(streams)));
        if attached.is_none() {
            return Err(Error::Config(alloc::format!(
                "`{}` has no mediator: `init` must come first",
                self.id.identifier
            )));
        }
        let plugins = export_plugin_array(plugins)?;
        optional(
            self.plugin
                .init_orchestration_plugin(Some(plugins), &crate::export::stream_config()),
        )
    }

    fn process_message(&self, message: Arc<PntosMessage>, delivery: Delivery) {
        let exported = match export_message(&message) {
            Ok(exported) => exported,
            Err(e) => {
                self.report(&alloc::format!(
                    "dropped a {:?} message from `{}`: {e}",
                    message.message_type(),
                    message.source()
                ));
                return;
            }
        };
        let _ = self
            .plugin
            .process_pntos_message(exported, delivery.is_sequenced());
    }

    fn filter_descriptions(&self) -> Vec<String> {
        match self.plugin.get_filter_description_list() {
            Ok(Some(list)) => read_string_array(&list),
            _ => Vec::new(),
        }
    }

    /// NULL means the filter is unknown, as is any filter containing a NUL.
    /// `None` uses the plugin's best filter.
    fn request_solutions(
        &self,
        times: &[aspn::TypeTimestamp],
        filter: Option<&str>,
    ) -> pntos_api::Result<Vec<Option<Arc<PntosMessage>>>> {
        let stamps: Vec<sys::AspnTypeTimestamp> = times
            .iter()
            .map(|t| sys::AspnTypeTimestamp {
                elapsed_nsec: t.elapsed_nsec,
            })
            .collect();
        let array = match self.plugin.request_solutions(&stamps, filter) {
            Ok(Some(array)) => array,
            Ok(None) | Err(BridgeError::InteriorNul(_)) => return Err(unknown_filter(filter)),
            Err(e) => return Err(e.into()),
        };
        Ok(array
            .messages()
            .unwrap_or_default()
            .into_iter()
            .map(|m| m.and_then(|m| import_message(&m).ok()).map(Arc::new))
            .collect())
    }
}

impl AnyPlugin for Foreign<sys::PntosOrchestrationPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Orchestration(self)
    }
}

/// Arguments for `take_control`, shared by controllers and platform
/// integration plugins. In C the resource locations are a separate array
/// matching the plugins by index.
fn hand_over(
    plugins: PluginSet,
) -> pntos_api::Result<(ForeignRef<sys::PntosPluginArray>, Vec<Option<String>>)> {
    let locations = plugins.iter().map(|e| e.resources.clone()).collect();
    Ok((export_plugin_array(plugins)?, locations))
}

impl ControllerPlugin for Foreign<sys::PntosControllerPlugin> {
    /// Blocks until the plugin gives up control.
    fn take_control(
        &self,
        plugins: PluginSet,
        initial_config: Option<String>,
    ) -> pntos_api::Result<()> {
        let (plugins, locations) = hand_over(plugins)?;
        let locations: Vec<Option<&str>> = locations.iter().map(Option::as_deref).collect();
        Ok(self
            .plugin
            .take_control(plugins, Some(&locations), initial_config.as_deref())?)
    }
}

impl AnyPlugin for Foreign<sys::PntosControllerPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Controller(self)
    }
}

impl PlatformIntegrationPlugin for Foreign<sys::PntosPlatformIntegrationPlugin> {
    /// Blocks until the plugin gives up control.
    fn take_control(
        &self,
        plugins: PluginSet,
        initial_config: Option<String>,
    ) -> pntos_api::Result<()> {
        let (plugins, locations) = hand_over(plugins)?;
        let locations: Vec<Option<&str>> = locations.iter().map(Option::as_deref).collect();
        Ok(self
            .plugin
            .take_control(plugins, Some(&locations), initial_config.as_deref())?)
    }
}

impl AnyPlugin for Foreign<sys::PntosPlatformIntegrationPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::PlatformIntegration(self)
    }
}

impl UiPlugin for Foreign<sys::PntosUiPlugin> {
    /// A failed call doesn't claim the main thread.
    fn requires_main_thread(&self) -> bool {
        self.plugin.requires_main_thread().unwrap_or(false)
    }

    /// Blocks for the life of the system.
    fn run_main_thread(&self) {
        let _ = self.plugin.run_main_thread();
    }
}

impl AnyPlugin for Foreign<sys::PntosUiPlugin> {
    fn into_kind(self: Arc<Self>) -> PluginKind {
        PluginKind::Ui(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_library_built_for_another_version_is_refused() {
        let path = Path::new("plugin.so");
        assert!(check(path, "plugin API", 2, 2).is_ok());

        for found in [1, 3] {
            let Err(LoadError::VersionMismatch {
                what,
                found: reported,
                expected,
                ..
            }) = check(path, "plugin API", found, 2)
            else {
                panic!("version {found} was accepted");
            };
            assert_eq!((what, reported, expected), ("plugin API", found, 2));
        }
    }
}
