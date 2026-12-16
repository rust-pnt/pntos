//! The system config: one INI file for the whole system.
//!
//! ```ini
//! [pntos]
//! plugins = /usr/lib/pntos
//! enabled = my-controller, my-registry
//! enabled = my-transport             ; repeatable, so a set reads as a list
//! shutdown_timeout_ms = 10000
//!
//! [my-transport]
//! port = "/dev/ttyUSB0"
//! ```
//!
//! `enabled` lists the plugins that make up the system. Without it, every
//! plugin in the directory is used. It sets which plugins the controller
//! is given, and the controller picks which to use.
//!
//! `shutdown_timeout_ms` is how long the controller has to stop after the
//! first SIGINT or SIGTERM. After it, pntosd exits with status 1. The default
//! is 10000. A second signal exits at once with status 130.
//!
//! `;` and `#` start a comment, except inside a value in quotes.
//!
//! Every other section configures the plugin with that identifier and becomes
//! a registry group of the same name. Its values reach the registry as
//! written, quotes included, so `"0001"` and `"true"` stay strings.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

/// A parsed config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub settings: Settings,
    /// Every section outside `[pntos]`, to seed the registry.
    pub registry_ini: String,
    /// The plugins that have sections, sorted and deduplicated.
    /// `[navigator/state]` counts as `navigator`.
    pub configured: Vec<String>,
}

/// The runtime's own settings, from `[pntos]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The directory to load plugins from.
    pub plugins: PathBuf,
    /// The `enabled` plugins, or [`None`] for all of them. An empty list is
    /// rejected at startup.
    pub enabled: Option<Vec<String>>,
    /// How long the controller has to stop after the first signal.
    pub shutdown_timeout: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            // Relative, so it works both in a build tree and once installed.
            plugins: PathBuf::from("plugins"),
            enabled: None,
            shutdown_timeout: Duration::from_millis(10_000),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// A line that's neither a section header nor `key = value`.
    Malformed { line: usize, text: String },
    /// A `[pntos]` setting with a value it can't take.
    Invalid { key: String, value: String },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { line, text } => write!(
                f,
                "line {line}: `{text}` is neither a [section] nor a key = value"
            ),
            Self::Invalid { key, value } => write!(
                f,
                "`[pntos] {key} = {value}` is not a whole number of milliseconds. \
                 Set it to a number such as 10000, or remove it for the default."
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut sections: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        let mut current = String::from("pntos");

        for (n, raw) in text.lines().enumerate() {
            let line = strip_comment(raw).trim();
            if line.is_empty() {
                continue;
            }

            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                current = name.trim().to_owned();
                sections.entry(current.clone()).or_default();
                continue;
            }

            let Some((key, value)) = line.split_once('=') else {
                return Err(ConfigError::Malformed {
                    line: n + 1,
                    text: line.to_owned(),
                });
            };
            sections
                .entry(current.clone())
                .or_default()
                .push((key.trim().to_owned(), value.trim().to_owned()));
        }

        let settings = read_settings(sections.get("pntos").map(Vec::as_slice).unwrap_or(&[]))?;

        let registry_ini = sections
            .iter()
            .filter(|(name, _)| *name != "pntos")
            .map(|(name, entries)| {
                let mut out = format!("[{name}]\n");
                for (k, v) in entries {
                    out.push_str(&format!("{k} = {v}\n"));
                }
                out
            })
            .collect();

        // Recorded so `main` can catch sections for plugins that aren't in the
        // system. Nothing else would notice.
        let configured: Vec<String> = sections
            .keys()
            .filter(|name| *name != "pntos")
            .map(|name| name.split('/').next().unwrap_or(name).to_owned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();

        Ok(Self {
            settings,
            registry_ini,
            configured,
        })
    }
}

/// Parse `[pntos]`. Unknown keys are ignored so older builds can read newer
/// configs.
fn read_settings(entries: &[(String, String)]) -> Result<Settings, ConfigError> {
    let mut settings = Settings::default();
    for (key, value) in entries {
        let value = unquote(value);
        match key.as_str() {
            "plugins" => settings.plugins = PathBuf::from(value),
            // Repeatable, so each line can have its own comment.
            "enabled" => settings
                .enabled
                .get_or_insert_with(Vec::new)
                .extend(names(value)),
            "shutdown_timeout_ms" => {
                let ms = value.parse::<u64>().map_err(|_| ConfigError::Invalid {
                    key: key.clone(),
                    value: value.to_owned(),
                })?;
                settings.shutdown_timeout = Duration::from_millis(ms);
            }
            _ => {}
        }
    }
    Ok(settings)
}

/// The line up to its comment. A value that opens with a quote runs to the
/// matching quote, and a `;` or `#` inside it is text.
fn strip_comment(line: &str) -> &str {
    let is_comment = |c: char| c == ';' || c == '#';
    let Some(at) = line.find(|c: char| is_comment(c) || c == '=') else {
        return line;
    };
    if line[at..].starts_with(is_comment) {
        return &line[..at];
    }
    let value_at = at + 1;
    let value = &line[value_at..];
    let start = value_at + (value.len() - value.trim_start().len());
    let rest = &line[start..];
    let after = match rest.chars().next() {
        Some(q @ ('"' | '\'')) => rest[1..]
            .find(q)
            .map_or(start, |close| start + 1 + close + 1),
        _ => start,
    };
    match line[after..].find(is_comment) {
        Some(c) => &line[..after + c],
        None => line,
    }
}

/// Split an `enabled =` value on commas and spaces.
fn names(value: &str) -> impl Iterator<Item = String> + '_ {
    value
        .split([',', ' ', '\t'])
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// Strip surrounding quotes, which let a value contain spaces.
fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
        .unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
[pntos]
plugins = /usr/lib/pntos

[lcm-transport]
url = \"udpm://239.255.76.67:7667?ttl=0\"    # the default bus
subscribe = /pntos/.*
";

    #[test]
    fn a_whole_config_parses() {
        let config = Config::parse(SAMPLE).unwrap();

        assert_eq!(config.settings.plugins, PathBuf::from("/usr/lib/pntos"));
    }

    #[test]
    fn the_plugin_directory_has_a_default() {
        let config = Config::parse("[pntos]\n").unwrap();
        assert_eq!(config.settings.plugins, PathBuf::from("plugins"));
    }

    /// A plugin's identifier is its section name.
    #[test]
    fn a_section_becomes_the_registry_group_of_the_plugin_it_names() {
        let config = Config::parse(SAMPLE).unwrap();
        assert!(config.registry_ini.contains("[lcm-transport]"));
        assert!(config.registry_ini.contains("url ="));
    }

    #[test]
    fn a_comment_after_a_quoted_value_is_dropped_and_the_quotes_stay() {
        let config = Config::parse(SAMPLE).unwrap();
        assert!(
            config
                .registry_ini
                .contains("url = \"udpm://239.255.76.67:7667?ttl=0\"\n"),
            "{}",
            config.registry_ini
        );
        assert!(config.registry_ini.contains("subscribe = /pntos/.*\n"));
    }

    #[test]
    fn a_comment_character_inside_quotes_is_part_of_the_value() {
        let config = Config::parse(
            "[t]\nsubscribe = \"/pntos/#\"   # every topic\nsep = ';' ; a semicolon\n",
        )
        .unwrap();
        assert!(
            config.registry_ini.contains("subscribe = \"/pntos/#\"\n"),
            "{}",
            config.registry_ini
        );
        assert!(config.registry_ini.contains("sep = ';'\n"));
    }

    #[test]
    fn an_unquoted_comment_character_still_starts_a_comment() {
        let config = Config::parse("[t]\nrate = 10 # hertz\n; key = value\n").unwrap();
        assert!(config.registry_ini.contains("rate = 10\n"));
        assert!(!config.registry_ini.contains("key"));
    }

    /// The registry parses the value, so the quotes must reach it.
    #[test]
    fn quoted_values_reach_the_registry_as_strings() {
        use pntos_api::Value;
        let config = Config::parse("[t]\nid = \"0001\"\nflag = \"true\"\nn = 0001\n").unwrap();
        let value = |key: &str| {
            let line = config
                .registry_ini
                .lines()
                .find(|l| l.starts_with(&format!("{key} =")))
                .unwrap();
            Value::from_ini(line.split_once('=').unwrap().1)
        };
        assert_eq!(value("id"), Value::Str("0001".into()));
        assert_eq!(value("flag"), Value::Str("true".into()));
        assert_eq!(value("n"), Value::Int(1));
    }

    #[test]
    fn pntos_settings_are_unquoted() {
        let config = Config::parse("[pntos]\nplugins = \"/opt/pnt os\" # spaced\n").unwrap();
        assert_eq!(config.settings.plugins, PathBuf::from("/opt/pnt os"));
    }

    #[test]
    fn the_shutdown_timeout_defaults_to_ten_seconds() {
        let config = Config::parse("[pntos]\n").unwrap();
        assert_eq!(
            config.settings.shutdown_timeout,
            Duration::from_millis(10_000)
        );
    }

    #[test]
    fn the_shutdown_timeout_is_set_in_milliseconds() {
        let config = Config::parse("[pntos]\nshutdown_timeout_ms = 2500\n").unwrap();
        assert_eq!(
            config.settings.shutdown_timeout,
            Duration::from_millis(2500)
        );
        assert!(!config.registry_ini.contains("shutdown_timeout_ms"));
    }

    #[test]
    fn a_shutdown_timeout_that_is_not_a_number_is_refused() {
        assert_eq!(
            Config::parse("[pntos]\nshutdown_timeout_ms = soon\n"),
            Err(ConfigError::Invalid {
                key: "shutdown_timeout_ms".into(),
                value: "soon".into()
            })
        );
    }

    #[test]
    fn the_daemons_own_section_does_not_reach_the_registry() {
        let config = Config::parse(SAMPLE).unwrap();
        assert!(!config.registry_ini.contains("[pntos]"));
        assert!(!config.registry_ini.contains("plugins ="));
    }

    #[test]
    fn a_malformed_line_says_which_one() {
        let text = "[pntos]\nplugins = /usr/lib/pntos\nthis is not a setting\n";
        assert_eq!(
            Config::parse(text),
            Err(ConfigError::Malformed {
                line: 3,
                text: "this is not a setting".into()
            })
        );
    }

    /// `enabled` as `&str`s.
    fn enabled(config: &Config) -> Option<Vec<&str>> {
        config
            .settings
            .enabled
            .as_ref()
            .map(|names| names.iter().map(String::as_str).collect())
    }

    #[test]
    fn without_the_key_every_plugin_found_is_enabled() {
        let config = Config::parse(SAMPLE).unwrap();
        assert_eq!(enabled(&config), None);
    }

    #[test]
    fn enabled_is_a_list_by_comma_or_by_space() {
        let config =
            Config::parse("[pntos]\nenabled = controller-generic, registry-memory ui-web\n")
                .unwrap();
        assert_eq!(
            enabled(&config),
            Some(vec!["controller-generic", "registry-memory", "ui-web"])
        );
    }

    #[test]
    fn enabled_repeats_and_the_lists_join() {
        let config = Config::parse(
            "[pntos]\n\
             enabled = controller-generic   ; the main function\n\
             enabled = registry-memory      ; nothing survives a restart\n",
        )
        .unwrap();
        assert_eq!(
            enabled(&config),
            Some(vec!["controller-generic", "registry-memory"])
        );
    }

    /// The parser keeps an empty list as is. `main` rejects it.
    #[test]
    fn an_empty_enabled_is_a_list_of_none_and_not_an_absent_key() {
        let config = Config::parse("[pntos]\nenabled =\n").unwrap();
        assert_eq!(enabled(&config), Some(vec![]));
    }

    /// A name that merely starts with `pntos` is a plugin section.
    #[test]
    fn a_plugin_whose_name_begins_with_pntos_is_not_the_daemon() {
        let config = Config::parse("[pntos]\n\n[pntos-like-plugin]\nx = 1\n").unwrap();
        assert_eq!(config.configured, ["pntos-like-plugin"]);
        assert!(config.registry_ini.contains("[pntos-like-plugin]"));
    }

    #[test]
    fn enabled_does_not_reach_the_registry() {
        let config = Config::parse("[pntos]\nenabled = ui-web\n").unwrap();
        assert!(!config.registry_ini.contains("enabled"));
    }

    #[test]
    fn an_unknown_setting_is_ignored_rather_than_refused() {
        let text = "[pntos]\nsomething_from_2027 = yes\n";
        let config = Config::parse(text).unwrap();
        assert_eq!(config.settings.plugins, PathBuf::from("plugins"));
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        let text = "\
# a leading comment
[pntos]

plugins = /usr/lib/pntos   ; trailing
";
        let config = Config::parse(text).unwrap();
        assert_eq!(config.settings.plugins, PathBuf::from("/usr/lib/pntos"));
    }
}

#[cfg(test)]
mod configured_tests {
    use super::*;

    #[test]
    fn the_sections_name_the_plugins_they_configure() {
        let config = Config::parse(
            "[pntos]\nplugins = /usr/lib/pntos\n\n\
             [transport-gnss]\nbaud = 115200\n\n\
             [orchestration-navigator]\n\n\
             [orchestration-navigator/state]\nx = 1\n",
        )
        .expect("a readable config");
        assert_eq!(
            config.configured,
            ["orchestration-navigator", "transport-gnss"]
        );
    }

    /// `-` sorts before `/`, so `[a-b]` is between `[a]` and `[a/c]`.
    #[test]
    fn a_subsection_after_a_longer_name_is_one_plugin() {
        let config = Config::parse("[a]\n\n[a-b]\n\n[a/c]\nx = 1\n").expect("a readable config");
        assert_eq!(config.configured, ["a", "a-b"]);
    }

    #[test]
    fn the_daemon_section_is_not_a_plugin() {
        let config = Config::parse("[pntos]\nplugins = .\n").expect("a readable config");
        assert!(config.configured.is_empty());
    }
}
