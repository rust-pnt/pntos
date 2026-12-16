//! pntOS runtime.
//!
//! ```text
//! pntosd /etc/pntos/system.ini
//! pntosd --check /etc/pntos/system.ini    # parse and load, then exit
//! ```
//!
//! No plugins are built in. Every plugin, including our own, is loaded from a
//! directory over the C ABI.
//!
//! `[pntos] enabled` picks which of the loaded plugins make up the system. A
//! directory staged for one system doesn't need it. One holding the whole
//! catalogue does.

mod config;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use pntos_api::{AnyPlugin, PluginEntry, PluginSet};

use crate::config::Config;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pntosd: {e}");
            ExitCode::FAILURE
        }
    }
}

struct Args {
    config: PathBuf,
    /// Load the plugins, then exit without starting.
    check_only: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut config = None;
    let mut check_only = false;

    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--check" => check_only = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}`\n\n{USAGE}"));
            }
            other => config = Some(PathBuf::from(other)),
        }
    }

    Ok(Args {
        config: config.ok_or_else(|| format!("no config file given\n\n{USAGE}"))?,
        check_only,
    })
}

const USAGE: &str = "\
usage: pntosd [--check] <config.ini>

  --check   parse the config and load every plugin, then exit without running

Plugins are shared libraries in the directory named by `[pntos] plugins`
(default `plugins`, relative to the config file). Every one found is loaded;
`[pntos] enabled` names those handed to the controller, and without it that is
all of them. A plugin's settings go in a section named after it.";

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args()?;

    let text = std::fs::read_to_string(&args.config)
        .map_err(|e| format!("{}: {e}", args.config.display()))?;
    let config = Config::parse(&text).map_err(|e| format!("{}: {e}", args.config.display()))?;

    // Relative to the config file, so a deployment can be moved as a whole.
    let directory = if config.settings.plugins.is_absolute() {
        config.settings.plugins.clone()
    } else {
        args.config
            .parent()
            .unwrap_or(Path::new("."))
            .join(&config.settings.plugins)
    };

    let found = discover(&directory)?;
    // Everything found, before `enable` filters it.
    let detected: Vec<String> = identifiers(&found).into_iter().map(String::from).collect();
    eprintln!(
        "pntosd: {} plugin(s) found in {}: {}",
        detected.len(),
        directory.display(),
        detected.join(", ")
    );

    let found = enable(found, config.settings.enabled.as_deref())?;
    match &config.settings.enabled {
        Some(_) => eprintln!(
            "pntosd: {} enabled: {}",
            found.len(),
            identifiers(&found).join(", ")
        ),
        None => eprintln!(
            "pntosd: {} enabled: `[pntos] enabled` names none, so every plugin \
             found is the system",
            found.len()
        ),
    }

    // A section for a plugin that isn't in the system would be silently
    // ignored, and this is the only place that can catch it. Check against
    // the enabled set: with the whole catalogue installed, every name would
    // match the directory.
    let running: Vec<&str> = identifiers(&found);
    let unclaimed: Vec<&String> = config
        .configured
        .iter()
        .filter(|name| !running.contains(&name.as_str()))
        .collect();
    if !unclaimed.is_empty() {
        for name in &unclaimed {
            eprintln!("pntosd: [{name}] configures a plugin that is not in the system");
        }
        if args.check_only {
            return Err(format!(
                "{} section(s) configure a plugin that is not in the system",
                unclaimed.len()
            )
            .into());
        }
    }

    let idle: Vec<&str> = detected
        .iter()
        .map(String::as_str)
        .filter(|identifier| !running.contains(identifier))
        .collect();
    if !idle.is_empty() {
        eprintln!("pntosd: found and not enabled: {}", idle.join(", "));
    }

    let (controller, rest) = split_controller(found)?;

    if args.check_only {
        eprintln!("pntosd: --check, so not running");
        return Ok(());
    }

    // Controllers get no mediator.
    controller.init(pntos_api::PluginContext {
        mediator: None,
        resources: Some(controller.id().identifier.clone()),
    })?;

    // `take_control` blocks for the whole run, so `shutdown_plugin` is the
    // only way to stop a controller.
    let stopper = Arc::new(Stopper::default());
    let timeout = config.settings.shutdown_timeout;
    {
        let controller = controller.clone();
        let stopper = Arc::clone(&stopper);
        ctrlc::set_handler(move || {
            let controller = controller.clone();
            let started = stopper.start(timeout, move || controller.shutdown());
            if !started {
                eprintln!("pntosd: second signal, exiting now");
                std::process::exit(130);
            }
            eprintln!("pntosd: stopping");
        })?;
    }

    // The controller gets the config text in `take_control`.
    let pntos_api::PluginKind::Controller(driving) = controller.kind() else {
        return Err(format!(
            "`{}` reports itself a controller and is not one",
            controller.id().identifier
        )
        .into());
    };
    let outcome = driving.take_control(rest, Some(config.registry_ini));
    {
        let controller = controller.clone();
        stopper.start(timeout, move || controller.shutdown());
    }
    stopper.wait();
    outcome?;
    eprintln!("pntosd: stopped");
    Ok(())
}

/// Runs the controller's shutdown once, on its own thread, under a watchdog.
#[derive(Default)]
struct Stopper {
    worker: Mutex<Option<Option<JoinHandle<()>>>>,
}

impl Stopper {
    /// Start `shutdown` and the watchdog. Returns `false` if a shutdown has
    /// already started, and then does nothing.
    fn start(&self, timeout: Duration, shutdown: impl FnOnce() + Send + 'static) -> bool {
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if worker.is_some() {
            return false;
        }
        std::thread::spawn(move || {
            std::thread::sleep(timeout);
            eprintln!(
                "pntosd: the controller did not stop within {} ms. Exiting without a clean shutdown.",
                timeout.as_millis()
            );
            std::process::exit(1);
        });
        *worker = Some(Some(std::thread::spawn(shutdown)));
        true
    }

    /// Wait for a started shutdown to finish.
    fn wait(&self) {
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(Option::take);
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

/// Load every plugin in `directory`.
///
/// Files without a `PntosPluginsDescription` are skipped. If `dlopen` fails,
/// the path is printed to stderr and loading continues, since a stray text
/// file and a plugin with a missing dependency fail the same way. Any other
/// failure is fatal.
fn discover(directory: &Path) -> Result<PluginSet, Box<dyn std::error::Error>> {
    let loader = pntos_abi::Loader::new();
    let mut entries: Vec<PluginEntry> = Vec::new();

    let listing =
        std::fs::read_dir(directory).map_err(|e| format!("{}: {e}", directory.display()))?;

    // Sorted, so the load order is stable.
    let mut paths: Vec<PathBuf> = listing
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "so"))
        .collect();
    paths.sort();

    let mut sources: Vec<(String, PathBuf)> = Vec::new();
    for path in paths {
        match loader.load(&path) {
            Ok(plugins) => {
                for plugin in plugins {
                    let id = plugin.id().identifier.clone();
                    if let Some((_, first)) = sources.iter().find(|(seen, _)| *seen == id) {
                        return Err(duplicate(&id, first, &path).into());
                    }
                    sources.push((id.clone(), path.clone()));
                    entries.push(PluginEntry {
                        plugin: plugin as Arc<dyn AnyPlugin>,
                        // The plugin's identifier is also its config section.
                        resources: Some(id),
                    });
                }
            }
            // Not a pntOS plugin.
            Err(pntos_abi::LoadError::NoDescription { .. }) => continue,
            Err(e @ pntos_abi::LoadError::Open { .. }) => {
                eprintln!("pntosd: skipping {}: {e}", path.display());
            }
            Err(e) => return Err(format!("{}: {e}", path.display()).into()),
        }
    }

    if entries.is_empty() {
        return Err(format!(
            "{}: no pntOS plugins found, so there is nothing to run",
            directory.display()
        )
        .into());
    }

    Ok(PluginSet::new(entries))
}

/// The error for two plugins with one identifier.
fn duplicate(identifier: &str, first: &Path, second: &Path) -> String {
    let place = if first == second {
        format!("{} twice", first.display())
    } else {
        format!("both {} and {}", first.display(), second.display())
    };
    format!(
        "the plugin identifier `{identifier}` comes from {place}, and identifiers must be unique. \
         Remove one of the libraries from the plugin directory or rebuild one with another identifier."
    )
}

/// Plugin identifiers, in load order.
fn identifiers(plugins: &PluginSet) -> Vec<&str> {
    plugins
        .iter()
        .map(|e| e.plugin.id().identifier.as_str())
        .collect()
}

/// The plugins listed in `[pntos] enabled`, or all of them without the key.
///
/// An enabled name with no matching plugin is an error: skipping it would
/// start a system that looks right but isn't (a lever arm nobody applies
/// looks just like one that is applied).
///
/// The result is in load order, which picks between two plugins of the same
/// type, such as two registries.
fn enable(
    found: PluginSet,
    enabled: Option<&[String]>,
) -> Result<PluginSet, Box<dyn std::error::Error>> {
    let Some(names) = enabled else {
        return Ok(found);
    };

    let unprovided = unprovided(&identifiers(&found), names);
    if !unprovided.is_empty() {
        for name in &unprovided {
            eprintln!("pntosd: `enabled` names {name}, and no plugin found is it");
        }
        return Err(format!(
            "{} enabled plugin(s) are not installed, so this is not the system \
             that was asked for",
            unprovided.len()
        )
        .into());
    }

    let entries: Vec<PluginEntry> = found
        .iter()
        .filter(|e| names.iter().any(|n| n == &e.plugin.id().identifier))
        .map(|e| PluginEntry {
            plugin: e.plugin.clone(),
            resources: e.resources.clone(),
        })
        .collect();

    if entries.is_empty() {
        return Err("`[pntos] enabled` names no plugin, so there is nothing to run".into());
    }

    Ok(PluginSet::new(entries))
}

/// Enabled names with no installed plugin, without duplicates.
fn unprovided(installed: &[&str], enabled: &[String]) -> Vec<String> {
    let mut missing: Vec<String> = Vec::new();
    for name in enabled {
        if !installed.contains(&name.as_str()) && !missing.contains(name) {
            missing.push(name.clone());
        }
    }
    missing
}

/// Split out the controller. There must be exactly one.
fn split_controller(
    plugins: PluginSet,
) -> Result<(Arc<dyn AnyPlugin>, PluginSet), Box<dyn std::error::Error>> {
    let (controllers, rest): (Vec<PluginEntry>, Vec<PluginEntry>) = plugins
        .iter()
        .map(|e| PluginEntry {
            plugin: e.plugin.clone(),
            resources: e.resources.clone(),
        })
        .partition(|e| e.plugin.id().plugin_type == pntos_api::PluginType::Controller);

    match controllers.len() {
        1 => Ok((
            controllers.into_iter().next().expect("one").plugin,
            PluginSet::new(rest),
        )),
        0 => Err("no controller plugin was found, so there is nothing to run the system".into()),
        n => {
            let names: Vec<&str> = controllers
                .iter()
                .map(|e| e.plugin.id().identifier.as_str())
                .collect();
            Err(format!(
                "{n} controller plugins were found ({}), and only one can run a system",
                names.join(", ")
            )
            .into())
        }
    }
}

#[cfg(test)]
mod tests {

    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::{Stopper, duplicate, unprovided};

    const NEVER: Duration = Duration::from_secs(3600);

    #[test]
    fn the_first_stop_runs_the_shutdown_and_a_second_does_not() {
        let stopper = Stopper::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let count = || {
            let runs = Arc::clone(&runs);
            move || {
                runs.fetch_add(1, Ordering::SeqCst);
            }
        };
        assert!(stopper.start(NEVER, count()));
        assert!(!stopper.start(NEVER, count()));
        stopper.wait();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn waiting_without_a_stop_returns() {
        Stopper::default().wait();
    }

    #[test]
    fn waiting_twice_returns() {
        let stopper = Stopper::default();
        assert!(stopper.start(NEVER, || {}));
        stopper.wait();
        stopper.wait();
    }

    #[test]
    fn a_duplicate_identifier_names_both_libraries() {
        let error = duplicate("lcm0", Path::new("a.so"), Path::new("b.so"));
        assert!(error.contains("`lcm0`"), "{error}");
        assert!(error.contains("both a.so and b.so"), "{error}");
        assert_eq!(error.matches(". ").count() + 1, 2, "{error}");
    }

    #[test]
    fn a_duplicate_inside_one_library_names_it_once() {
        let error = duplicate("lcm0", Path::new("a.so"), Path::new("a.so"));
        assert!(error.contains("a.so twice"), "{error}");
    }

    #[test]
    fn a_name_that_nothing_installed_answers_to_is_reported() {
        let installed = ["controller-generic", "registry-memory"];
        let enabled = [
            String::from("controller-generic"),
            String::from("transport-gnss"),
        ];
        assert_eq!(unprovided(&installed, &enabled), ["transport-gnss"]);
    }

    #[test]
    fn a_name_asked_for_twice_is_reported_once() {
        let enabled = [String::from("ui-web"), String::from("ui-web")];
        assert_eq!(unprovided(&[], &enabled), ["ui-web"]);
    }

    #[test]
    fn a_set_that_is_all_installed_is_provided() {
        let installed = ["controller-generic", "logging-console", "ui-web"];
        let enabled = [String::from("ui-web"), String::from("controller-generic")];
        assert!(unprovided(&installed, &enabled).is_empty());
    }

    #[test]
    fn installing_more_than_is_enabled_is_not_a_shortfall() {
        let installed = ["controller-generic", "registry-file", "registry-memory"];
        let enabled = [String::from("controller-generic")];
        assert!(unprovided(&installed, &enabled).is_empty());
    }
}
