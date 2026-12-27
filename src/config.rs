//! Settings, file locations and Keychain access.
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::chosen::Chosen;
use crate::cmux::Cmux;
use crate::delivery::Policy;
use crate::logins::Gcloud;
use crate::orca::Orca;
use crate::place;
use crate::rex::Rex;
use crate::tmux::Tmux;

pub const APP_TOKEN: &str = "hanabotti-app-token";
pub const USER_TOKEN: &str = "hanabotti-user-token";

/// What hanabotti needs to use Slack. Without it, nothing reaches Slack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackSettings {
    pub self_user_id: String,
    /// The Slack workspace URL without a trailing slash.
    pub workspace_url: String,
    /// The DM channel with the GitHub app.
    pub github_dm: Option<String>,
    /// The DM channel with the Linear app.
    pub linear_dm: Option<String>,
}

impl SlackSettings {
    /// Whether the channel is the direct message with one of the apps.
    pub fn is_app_dm(&self, channel: &str) -> bool {
        [&self.github_dm, &self.linear_dm].into_iter().flatten().any(|dm| dm == channel)
    }
}

/// The app that holds the tabs of the agents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum TerminalName {
    #[default]
    Rex,
    Orca,
    Cmux,
    Tmux,
}

/// The file as it is written. It stays flat, and `flatten` of serde does not work with `deny_unknown_fields`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    self_user_id: Option<String>,
    github_dm: Option<String>,
    linear_dm: Option<String>,
    workspace_url: Option<String>,
    #[serde(default)]
    ignored_actors: Vec<String>,
    #[serde(default)]
    ai_reviewers: Vec<String>,
    #[serde(default)]
    terminal: TerminalName,
    #[serde(default = "default_rex_path")]
    rex_path: PathBuf,
    #[serde(default = "default_orca_path")]
    orca_path: PathBuf,
    orca_folder: Option<PathBuf>,
    #[serde(default = "default_cmux_path")]
    cmux_path: PathBuf,
    #[serde(default = "default_tmux_path")]
    tmux_path: PathBuf,
    #[serde(default)]
    linear_workspace: Option<String>,
    #[serde(default = "default_gh_path")]
    gh_path: PathBuf,
    #[serde(default = "default_gcloud_path")]
    gcloud_path: PathBuf,
    #[serde(default)]
    repositories: HashMap<String, Policy>,
    #[serde(default = "default_parallel_tasks")]
    parallel_tasks: usize,
}

impl TryFrom<ConfigFile> for Config {
    type Error = String;

    fn try_from(file: ConfigFile) -> Result<Config, String> {
        let needs = |missing: &str| format!("Slack needs both self_user_id and workspace_url: add {missing}");
        let slack = match (file.self_user_id, file.workspace_url) {
            (Some(self_user_id), Some(workspace_url)) => Some(SlackSettings {
                self_user_id,
                workspace_url,
                github_dm: file.github_dm,
                linear_dm: file.linear_dm,
            }),
            (Some(_), None) => return Err(needs("workspace_url")),
            (None, Some(_)) => return Err(needs("self_user_id")),
            (None, None) if file.github_dm.is_some() || file.linear_dm.is_some() => {
                return Err(needs("self_user_id and workspace_url"));
            }
            (None, None) => None,
        };
        let terminal = match (file.terminal, file.orca_folder) {
            (TerminalName::Rex, _) => Chosen::Rex(Rex { path: file.rex_path }),
            (TerminalName::Cmux, _) => Chosen::Cmux(Cmux::new(file.cmux_path)),
            (TerminalName::Tmux, _) => Chosen::Tmux(Tmux::new(file.tmux_path)),
            (TerminalName::Orca, Some(folder)) if folder.is_absolute() => {
                Chosen::Orca(Orca::new(file.orca_path, folder, file.gh_path.clone()))
            }
            (TerminalName::Orca, _) => {
                return Err(
                    "terminal = \"orca\" needs orca_folder: the full path of a folder that is registered in Orca"
                        .into(),
                );
            }
        };
        Ok(Config {
            slack,
            ignored_actors: file.ignored_actors,
            ai_reviewers: file.ai_reviewers,
            terminal,
            linear_workspace: file.linear_workspace,
            gh_path: file.gh_path,
            gcloud_path: file.gcloud_path,
            repositories: file.repositories,
            parallel_tasks: file.parallel_tasks,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "ConfigFile")]
pub struct Config {
    /// None on a machine that does not use Slack.
    pub slack: Option<SlackSettings>,
    /// GitHub accounts whose activity is never shown.
    pub ignored_actors: Vec<String>,
    /// GitHub accounts that review with AI but have no "[bot]" suffix.
    pub ai_reviewers: Vec<String>,
    pub terminal: Chosen,
    /// The name in "https://linear.app/NAME". Without it, tickets are not links.
    pub linear_workspace: Option<String>,
    /// The `gh` command. launchd does not pass the shell's PATH.
    pub gh_path: PathBuf,
    /// The `gcloud` command, for the same reason.
    pub gcloud_path: PathBuf,
    /// By "owner/name". The others go to QA.
    pub repositories: HashMap<String, Policy>,
    /// How many tasks of all builds may run at the same time.
    pub parallel_tasks: usize,
}

fn default_parallel_tasks() -> usize {
    4
}

fn default_gh_path() -> PathBuf {
    PathBuf::from("/opt/homebrew/bin/gh")
}

fn default_gcloud_path() -> PathBuf {
    PathBuf::from("/opt/homebrew/bin/gcloud")
}

fn default_rex_path() -> PathBuf {
    std::env::home_dir().unwrap_or_default().join(
        "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex",
    )
}

fn default_orca_path() -> PathBuf {
    PathBuf::from("/usr/local/bin/orca")
}

fn default_cmux_path() -> PathBuf {
    PathBuf::from("/Applications/cmux.app/Contents/Resources/bin/cmux")
}

fn default_tmux_path() -> PathBuf {
    PathBuf::from("/opt/homebrew/bin/tmux")
}

pub fn home() -> Result<PathBuf> {
    std::env::home_dir().context("no home directory")
}

/// Points tests and trial runs at a database of their own.
pub const DATABASE_VARIABLE: &str = "HANABOTTI_DB";

/// A trial run has its own database. It must not receive from Slack, which hands each message to one receiver only.
pub fn is_trial() -> bool {
    place::trial().is_some() || std::env::var_os(DATABASE_VARIABLE).is_some()
}

/// The address of a stand-in for an outside service, which only tests and trial runs from the source have.
pub fn stand_in(variable: &str) -> Option<String> {
    std::env::var(variable).ok().filter(|url| place::trial().is_none() && is_local(url))
}

pub fn database_path() -> Result<PathBuf> {
    // Before the variables, which may come from the shell of an agent of the usual hanabotti.
    if let Some(trial) = place::trial() {
        return trial.file(place::DATABASE);
    }
    if let Some(path) = std::env::var_os(DATABASE_VARIABLE) {
        return Ok(PathBuf::from(path));
    }
    usual_database_path()
}

/// Where the service of the user keeps its data, whatever a trial run says.
pub fn usual_database_path() -> Result<PathBuf> {
    Ok(home()?.join("Library/Application Support/hanabotti/hanabotti.db"))
}

/// The only place that a trial run may connect to.
pub fn is_local(url: &str) -> bool {
    reqwest::Url::parse(url)
        .is_ok_and(|url| url.scheme() == "http" && url.host_str() == Some("127.0.0.1") && url.username().is_empty())
}

impl Config {
    /// A trial run changes nothing on GitHub, unless it has its own `gh`.
    pub fn can_write(&self) -> bool {
        place::trial().is_none() && (!is_trial() || self.gh_path != default_gh_path())
    }

    /// Whether hanabotti reads comments and review requests on GitHub itself, because no direct message of the GitHub
    /// app in Slack brings them.
    pub fn reads_github(&self) -> bool {
        self.slack.as_ref().is_none_or(|slack| slack.github_dm.is_none())
    }

    /// None in a trial run without its own `gcloud`, which must not look at the logins of the user.
    pub fn gcloud(&self) -> Option<Gcloud> {
        let can_check = place::trial().is_none() && (!is_trial() || self.gcloud_path != default_gcloud_path());
        can_check.then(|| Gcloud { path: self.gcloud_path.clone() })
    }

    pub fn policy(&self, repo: &str) -> Policy {
        let known = self.repositories.iter().find(|(name, _)| name.eq_ignore_ascii_case(repo));
        known.map(|(_, policy)| policy.clone()).unwrap_or_default()
    }

    /// The Slack settings, or why there is nothing to do with Slack.
    pub fn require_slack(&self) -> Result<&SlackSettings> {
        self.slack.as_ref().context("Slack is not configured: add self_user_id and workspace_url to config.toml")
    }

    pub(crate) fn parse(text: &str) -> Result<Config> {
        Ok(toml::from_str(text)?)
    }

    pub fn load() -> Result<Config> {
        if let Some(trial) = place::trial() {
            // Without the file, the agents would open in another terminal than the chosen one.
            return Config::parse(&std::fs::read_to_string(trial.file(place::SETTINGS)?)?);
        }
        Config::load_from(&home()?.join(".config/hanabotti/config.toml"))
    }

    /// A machine without the file uses the defaults, and no Slack.
    fn load_from(path: &Path) -> Result<Config> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        Config::parse(&text).with_context(|| format!("parse {}", path.display()))
    }
}

/// What `security` returns when there is no such item.
const NO_ITEM: i32 = 44;

/// None when the Keychain has no such item. An error when it does not tell.
pub fn find_token(service: &str) -> Result<Option<String>> {
    let output = Command::new("/usr/bin/security").args(["find-generic-password", "-s", service, "-w"]).output()?;
    if !output.status.success() {
        if output.status.code() == Some(NO_ITEM) {
            return Ok(None);
        }
        bail!("the Keychain did not give {service}");
    }
    Ok(Some(String::from_utf8(output.stdout)?.trim().to_string()))
}

pub fn keychain_token(service: &str) -> Result<String> {
    find_token(service)?.with_context(|| format!("the Keychain has no item named {service}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::delivery::Step;

    pub(crate) fn slack() -> SlackSettings {
        SlackSettings {
            self_user_id: "U_SELF".into(),
            workspace_url: "https://acme.slack.com".into(),
            github_dm: Some("D_GITHUB".into()),
            linear_dm: Some("D_LINEAR".into()),
        }
    }

    fn config_without_slack() -> Config {
        Config { slack: None, ..config() }
    }

    pub(crate) fn config() -> Config {
        Config {
            slack: Some(slack()),
            ignored_actors: vec![],
            ai_reviewers: vec![],
            terminal: Chosen::Rex(Rex { path: "/usr/bin/false".into() }),
            gh_path: Default::default(),
            gcloud_path: Default::default(),
            linear_workspace: None,
            repositories: Default::default(),
            parallel_tasks: 4,
        }
    }

    const OLD: &str = "self_user_id = 'U1'\ngithub_dm = 'D1'\nlinear_dm = 'D2'\nworkspace_url = 'https://acme.slack.com'\nignored_actors = []\nai_reviewers = []\n";

    #[test]
    fn old_config_keeps_its_slack_settings() {
        let config: Config = toml::from_str(OLD).unwrap();
        let expected = SlackSettings {
            self_user_id: "U1".into(),
            workspace_url: "https://acme.slack.com".into(),
            github_dm: Some("D1".into()),
            linear_dm: Some("D2".into()),
        };
        assert_eq!(config.slack, Some(expected));
        assert_eq!(config.policy("acme/app"), Policy::default());
    }

    #[test]
    fn empty_config_uses_no_slack_and_the_defaults() {
        let config: Config = toml::from_str("").unwrap();
        assert_eq!(config.slack, None);
        assert!(config.ignored_actors.is_empty() && config.ai_reviewers.is_empty());
        assert_eq!((config.parallel_tasks, config.gh_path), (4, default_gh_path()));
        let error = config_without_slack().require_slack().unwrap_err().to_string();
        assert!(error.contains("Slack is not configured") && error.contains("self_user_id"), "{error}");
    }

    #[test]
    fn terminal_is_rex_unless_the_settings_name_another() {
        let name = |text: &str| toml::from_str::<Config>(text).map(|config| config.terminal.name());
        assert_eq!(name("").unwrap(), "Rex");
        assert_eq!(name("rex_path = '/opt/rex'\norca_folder = '/work'").unwrap(), "Rex");
        assert_eq!(name("terminal = 'orca'\norca_folder = '/work'").unwrap(), "Orca");
        for bad in ["terminal = 'orca'", "terminal = 'orca'\norca_folder = 'work'"] {
            assert!(name(bad).unwrap_err().to_string().contains("orca_folder"), "{bad}");
        }
        assert_eq!(name("terminal = 'cmux'").unwrap(), "cmux");
        assert_eq!(name("terminal = 'tmux'\ntmux_path = '/usr/local/bin/tmux'").unwrap(), "tmux");
        assert!(name("terminal = 'screen'").is_err());
    }

    #[test]
    fn missing_file_is_an_empty_config_but_other_failures_are_not() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(Config::load_from(&directory.path().join("config.toml")).unwrap().slack, None);
        // A directory cannot be read as a file.
        assert!(Config::load_from(directory.path()).is_err());
    }

    #[test]
    fn half_of_the_slack_settings_names_what_is_missing() {
        for (text, missing) in [
            ("self_user_id = 'U1'", "workspace_url"),
            ("workspace_url = 'https://acme.slack.com'", "self_user_id"),
            ("github_dm = 'D1'", "self_user_id"),
            ("linear_dm = 'D2'", "self_user_id"),
        ] {
            let error = toml::from_str::<Config>(text).unwrap_err().to_string();
            assert!(error.contains(&format!("add {missing}")), "{text}: {error}");
        }
    }

    #[test]
    fn each_direct_message_of_an_app_can_be_left_out() {
        let text = "self_user_id = 'U1'\nworkspace_url = 'https://acme.slack.com'\n";
        let slack = toml::from_str::<Config>(text).unwrap().slack.unwrap();
        assert_eq!((slack.github_dm.as_deref(), slack.linear_dm.as_deref()), (None, None));
        assert!(!slack.is_app_dm("D1"));
    }

    #[test]
    fn github_is_read_directly_unless_the_app_in_slack_writes() {
        assert!(!config().reads_github());
        assert!(config_without_slack().reads_github());
        let without_dm = Config { slack: Some(SlackSettings { github_dm: None, ..slack() }), ..config() };
        assert!(without_dm.reads_github());
    }

    #[test]
    fn repositories_have_their_own_rules() {
        let text = format!(
            "{OLD}[repositories.\"acme/infra\"]\nreach = \"pull\"\nsafe_paths = [\"/dev/\"]\nguide = \"\"\"\n- One test at a time.\n- Then the ticket.\n\"\"\"\n"
        );
        let config: Config = toml::from_str(&text).unwrap();
        let policy = config.policy("acme/infra");
        assert_eq!((policy.reach, policy.last), (Step::Pull, Step::Qa));
        assert_eq!(config.policy("acme/app").reach, Step::Qa);
        // GitHub finds the repository with any spelling.
        assert_eq!(config.policy("Acme/Infra").reach, Step::Pull);
        assert!(toml::from_str::<Config>(&text.replace("reach", "reaches")).is_err());
    }
}
