//! Exporting logging, preprocessor, registry, controller, orchestration,
//! platform integration and UI plugins.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use pntos_api::{
    ControllerPlugin, Delivery, LoggingPlugin, OrchestrationPlugin, PlatformIntegrationPlugin,
    PluginEntry, PluginId, PluginSet, PluginType, Preprocessor, PreprocessorPlugin, RegistryPlugin,
    UiPlugin,
};

use crate::boundary::{CStrings, Failure, Report};
use crate::containers;
use crate::export::{ExportedPlugin, Shared, from_plugin_type};
use crate::export_registry::export_registry;
use crate::memory::{Bound, ForeignRef, ForeignTable};
use crate::message::{export_message_array, import_message};
use crate::streams::CStreams;
use crate::sys;
use crate::vtables::{
    ControllerPluginFields, ExportControllerPlugin, ExportLoggingPlugin, ExportOrchestrationPlugin,
    ExportPlatformIntegrationPlugin, ExportPreprocessor, ExportPreprocessorPlugin,
    ExportRegistryPlugin, ExportUiPlugin, LoggingPluginFields, OrchestrationPluginFields,
    PlatformIntegrationPluginFields, PreprocessorFields, PreprocessorPluginFields,
    RegistryPluginFields, UiPluginFields, export_controller_plugin, export_logging_plugin,
    export_orchestration_plugin, export_platform_integration_plugin,
    export_preprocessor as export_c_preprocessor,
    export_preprocessor_plugin as export_c_preprocessor_plugin,
    export_registry_plugin as export_c_registry_plugin, export_ui_plugin,
};

/// Export a logging plugin to C, returning one reference.
pub fn export_logging(
    plugin: Arc<dyn LoggingPlugin>,
) -> Result<ForeignRef<sys::PntosLoggingPlugin>, crate::BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosLoggingPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::Logging)?;
    Ok(export_logging_plugin(
        shared,
        LoggingPluginFields { common },
    ))
}

impl ExportLoggingPlugin for Shared<dyn LoggingPlugin> {
    fn log(
        &self,
        source_plugin_type: sys::PntosPluginTypes::Type,
        source_plugin_identifier: &str,
        level: sys::PntosLoggingLevel::Type,
        message: &str,
    ) -> pntos_api::Result<()> {
        let source = PluginId {
            plugin_type: from_plugin_type(source_plugin_type),
            identifier: source_plugin_identifier.into(),
        };
        self.plugin
            .log(&source, crate::from_log_level(level), message);
        Ok(())
    }
}

/// Export a registry plugin to C, returning one reference.
pub fn export_registry_plugin(
    plugin: Arc<dyn RegistryPlugin>,
) -> Result<ForeignRef<sys::PntosRegistryPlugin>, crate::BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosRegistryPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::Registry)?;
    Ok(export_c_registry_plugin(
        shared,
        RegistryPluginFields { common },
    ))
}

impl ExportRegistryPlugin for Shared<dyn RegistryPlugin> {
    /// NULL is C's only way to signal failure.
    fn new_registry(
        &self,
        initial_config: Option<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosRegistry>>> {
        Ok(Some(export_registry(
            self.plugin.new_registry(initial_config)?,
        )))
    }
}

/// Export a preprocessor plugin to C, returning one reference. The index
/// passed to `new_preprocessor` refers to the [`PreprocessorPlugin::kinds`]
/// list read here.
pub fn export_preprocessor_plugin(
    plugin: Arc<dyn PreprocessorPlugin>,
) -> Result<ForeignRef<sys::PntosPreprocessorPlugin>, crate::BridgeError> {
    if let Some(wrapped) = crate::memory::unwrap::<
        crate::loader::Foreign<sys::PntosPreprocessorPlugin, Vec<String>>,
        _,
    >(&*plugin)
    {
        return Ok(wrapped);
    }
    let preprocessor_identifiers =
        CStrings::new(plugin.kinds().into_iter().map(Some), "preprocessor kind")?;
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::Preprocessor)?;
    let fields = PreprocessorPluginFields {
        common,
        preprocessor_identifiers,
    };
    Ok(export_c_preprocessor_plugin(shared, fields)?)
}

impl ExportPreprocessorPlugin for Shared<dyn PreprocessorPlugin> {
    fn new_preprocessor(
        &self,
        preprocessor_index: usize,
        config_group: Option<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosPreprocessor>>> {
        let count = self.plugin.kinds().len();
        if preprocessor_index >= count {
            return Err(pntos_api::Error::Config(alloc::format!(
                "preprocessor index {preprocessor_index} is not below the {count} kinds"
            )));
        }
        let preprocessor = self
            .plugin
            .new_preprocessor(preprocessor_index, config_group)?;
        Ok(Some(export_preprocessor(preprocessor)))
    }
}

struct PreprocessorPayload(Box<dyn Preprocessor>);

/// Failures can only be reported as NULL, with no reason.
impl Report for PreprocessorPayload {
    fn report(&self, _method: &'static str, _failure: Failure) {}
}

impl ExportPreprocessor for PreprocessorPayload {
    /// An empty array means the message was dropped. NULL means failure.
    fn process_pntos_message(
        &self,
        message: ForeignRef<sys::PntosMessage>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMessageArray>>> {
        let out = self.0.process(Arc::new(import_message(&message)?));
        Ok(Some(export_message_array(out.iter().map(|m| Some(&**m)))?))
    }
}

/// Export a preprocessor to C, returning one reference.
pub fn export_preprocessor(
    preprocessor: Box<dyn Preprocessor>,
) -> ForeignRef<sys::PntosPreprocessor> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::ForeignPreprocessor, _>(&*preprocessor)
    {
        return wrapped;
    }
    export_c_preprocessor(PreprocessorPayload(preprocessor), PreprocessorFields {})
}

/// Export a controller plugin to C, returning one reference.
pub fn export_controller(
    plugin: Arc<dyn ControllerPlugin>,
) -> Result<ForeignRef<sys::PntosControllerPlugin>, crate::BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosControllerPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::Controller)?;
    Ok(export_controller_plugin(
        shared,
        ControllerPluginFields { common },
    ))
}

/// `take_control` blocks for the life of the system.
impl ExportControllerPlugin for Shared<dyn ControllerPlugin> {
    fn take_control(
        &self,
        plugins: ForeignRef<sys::PntosPluginArray>,
        plugin_resources_locations: Option<Vec<Option<&str>>>,
        initial_config: Option<&str>,
    ) -> pntos_api::Result<()> {
        let set = import_plugin_array(&plugins, plugin_resources_locations);
        self.plugin
            .take_control(set, initial_config.map(String::from))
    }
}

/// Export a platform integration plugin to C, returning one reference.
/// **UNSTABLE** in the header.
pub fn export_platform_integration(
    plugin: Arc<dyn PlatformIntegrationPlugin>,
) -> Result<ForeignRef<sys::PntosPlatformIntegrationPlugin>, crate::BridgeError> {
    if let Some(wrapped) = crate::memory::unwrap::<
        crate::loader::Foreign<sys::PntosPlatformIntegrationPlugin>,
        _,
    >(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::PlatformIntegration)?;
    Ok(export_platform_integration_plugin(
        shared,
        PlatformIntegrationPluginFields { common },
    ))
}

/// These plugins initialise themselves, so `init` isn't called here.
impl ExportPlatformIntegrationPlugin for Shared<dyn PlatformIntegrationPlugin> {
    fn take_control(
        &self,
        plugins: ForeignRef<sys::PntosPluginArray>,
        plugin_resources_locations: Option<Vec<Option<&str>>>,
        initial_config: Option<&str>,
    ) -> pntos_api::Result<()> {
        let set = import_plugin_array(&plugins, plugin_resources_locations);
        self.plugin
            .take_control(set, initial_config.map(String::from))
    }
}

/// Import a `PntosPluginArray` and its matching resource locations. The
/// caller keeps the libraries loaded.
fn import_plugin_array(
    array: &ForeignRef<sys::PntosPluginArray>,
    resources: Option<Vec<Option<&str>>>,
) -> PluginSet {
    let resources = resources.unwrap_or_default();
    let entries = array
        .plugins()
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .filter_map(|(i, common)| {
            let plugin = crate::loader::wrap(common?)?;
            Some(PluginEntry {
                plugin,
                resources: resources.get(i).copied().flatten().map(String::from),
            })
        })
        .collect();
    PluginSet::new(entries)
}

/// Export an orchestration plugin to C, returning one reference.
pub fn export_orchestration(
    plugin: Arc<dyn OrchestrationPlugin>,
) -> Result<ForeignRef<sys::PntosOrchestrationPlugin>, crate::BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosOrchestrationPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::Orchestration)?;
    Ok(export_orchestration_plugin(
        shared,
        OrchestrationPluginFields { common },
    ))
}

impl ExportOrchestrationPlugin for Shared<dyn OrchestrationPlugin> {
    #[allow(unsafe_code)]
    fn init_orchestration_plugin(
        &self,
        plugins: Option<ForeignRef<sys::PntosPluginArray>>,
        stream_config: ForeignTable<sys::PntosMessageStreamConfig>,
    ) -> pntos_api::Result<()> {
        let set = plugins.map_or_else(
            || PluginSet::new(Vec::new()),
            |p| import_plugin_array(&p, None),
        );
        let mediator = self
            .mediator_c
            .lock()
            .ok()
            .and_then(|m| m.clone())
            .ok_or_else(|| {
                pntos_api::Error::Config(
                    "`init_plugin` must come before `init_orchestration_plugin`".into(),
                )
            })?;
        // SAFETY: the header pairs the stream config table with the
        // mediator from `init_plugin`.
        let streams = CStreams(unsafe { Bound::new(stream_config, mediator) });
        self.plugin.init_orchestration(set, Arc::new(streams))
    }

    fn process_pntos_message(
        &self,
        message: ForeignRef<sys::PntosMessage>,
        sequenced: bool,
    ) -> pntos_api::Result<()> {
        self.plugin.process_message(
            Arc::new(import_message(&message)?),
            Delivery::from_sequenced(sequenced),
        );
        Ok(())
    }

    fn get_filter_description_list(
        &self,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosStringArray>>> {
        Ok(Some(containers::string_array(
            self.plugin.filter_descriptions(),
        )?))
    }

    /// NULL means the filter is unknown. An array of nulls means no
    /// solutions.
    fn request_solutions(
        &self,
        solution_times: &[sys::AspnTypeTimestamp],
        filter_description: Option<&str>,
    ) -> pntos_api::Result<Option<ForeignRef<sys::PntosMessageArray>>> {
        let times: Vec<aspn::TypeTimestamp> = solution_times
            .iter()
            .map(|t| aspn::TypeTimestamp {
                elapsed_nsec: t.elapsed_nsec,
            })
            .collect();
        let Ok(solutions) = self.plugin.request_solutions(&times, filter_description) else {
            return Ok(None);
        };
        Ok(Some(export_message_array(
            solutions.iter().map(Option::as_deref),
        )?))
    }
}

/// Export a UI plugin to C, returning one reference.
pub fn export_ui(
    plugin: Arc<dyn UiPlugin>,
) -> Result<ForeignRef<sys::PntosUiPlugin>, crate::BridgeError> {
    if let Some(wrapped) =
        crate::memory::unwrap::<crate::loader::Foreign<sys::PntosUiPlugin>, _>(&*plugin)
    {
        return Ok(wrapped);
    }
    let shared = Shared::new(plugin);
    let common = shared.common(PluginType::Ui)?;
    Ok(export_ui_plugin(shared, UiPluginFields { common }))
}

impl ExportUiPlugin for Shared<dyn UiPlugin> {
    /// `false` on failure, since a wrong "yes" would take the main thread
    /// forever.
    fn requires_main_thread(&self) -> pntos_api::Result<bool> {
        Ok(self.plugin.requires_main_thread())
    }

    /// Blocks for the life of the system.
    fn run_main_thread(&self) -> pntos_api::Result<()> {
        self.plugin.run_main_thread();
        Ok(())
    }
}

/// Export a plugin of any type to C.
pub fn export_any(
    plugin: Arc<dyn pntos_api::AnyPlugin>,
) -> Result<ExportedPlugin, crate::BridgeError> {
    crate::export::exporting(&plugin, || export_kind(&plugin))
}

fn export_kind(
    plugin: &Arc<dyn pntos_api::AnyPlugin>,
) -> Result<ExportedPlugin, crate::BridgeError> {
    // Match on `kind()`, since the declared `PluginType` could be wrong.
    use pntos_api::PluginKind;
    let plugin = Arc::clone(plugin);
    Ok(match plugin.kind() {
        PluginKind::Transport(p) => crate::export::export_transport(p)?.into(),
        PluginKind::Logging(p) => export_logging(p)?.into(),
        PluginKind::Registry(p) => export_registry_plugin(p)?.into(),
        PluginKind::Preprocessor(p) => export_preprocessor_plugin(p)?.into(),
        PluginKind::Controller(p) => export_controller(p)?.into(),
        PluginKind::Orchestration(p) => export_orchestration(p)?.into(),
        PluginKind::PlatformIntegration(p) => export_platform_integration(p)?.into(),
        PluginKind::Ui(p) => export_ui(p)?.into(),
        PluginKind::FusionStrategy(p) => {
            crate::export_strategy::export_fusion_strategy_plugin(p)?.into()
        }
        PluginKind::Inertial(p) => crate::export_inertial::export_inertial_plugin(p)?.into(),
        PluginKind::Fusion(p) => crate::export_engine::export_fusion_plugin(p)?.into(),
        PluginKind::Initialization(p) => {
            crate::export_initialization::export_initialization_plugin(p)?.into()
        }
        PluginKind::StateModeling(p) => {
            crate::export_statemodel::export_state_modeling_plugin(p)?.into()
        }
        // Database, OrchestrationStrategy and Utility: just the common base.
        PluginKind::Common(declared) => ExportedPlugin::other(plugin, declared)?,
        // Unreachable with matching `pntos-api` and `pntos-abi`, but
        // `#[non_exhaustive]` requires it. `PNTOS_UNDEFINED_PLUGIN` means
        // "never set".
        _ => ExportedPlugin::other(
            plugin,
            pntos_api::CommonPluginType::Unrecognized(
                sys::PntosPluginTypes::PNTOS_UNDEFINED_PLUGIN,
            ),
        )?,
    })
}

/// Export a set of plugins to C as an array holding a reference to each.
pub fn export_plugin_array(
    plugins: pntos_api::PluginSet,
) -> Result<ForeignRef<sys::PntosPluginArray>, crate::BridgeError> {
    let exported: Vec<ExportedPlugin> = plugins
        .iter()
        .map(|e| export_any(e.plugin.clone()))
        .collect::<Result<_, _>>()?;
    Ok(crate::export::plugin_array(exported))
}
