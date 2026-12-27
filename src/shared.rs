//! What the user has set for every agent: the output style, the common CLAUDE.md and the plugins. Claude Code reads them
//! only when it starts. This only reads them, and tells no more than a digest, because the settings may hold secrets.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::agent::digest;
use crate::config;

/// The folder where Claude Code keeps what is common to all projects.
pub(crate) fn claude_folder() -> Result<PathBuf> {
    Ok(match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(folder) => PathBuf::from(folder),
        None => config::home()?.join(".claude"),
    })
}

/// Remembers what it could not read, so that the log does not grow with each look.
#[derive(Debug, Default)]
pub(crate) struct Settings {
    troubles: BTreeSet<String>,
}

impl Settings {
    /// The digest for each folder. One that cannot be read, or not now, is missing.
    pub(crate) fn look(&mut self, folders: impl IntoIterator<Item = PathBuf>) -> HashMap<PathBuf, String> {
        let mut troubles = BTreeSet::new();
        let mut found = HashMap::new();
        for folder in folders {
            if found.contains_key(&folder) {
                continue;
            }
            match digest_for(&folder) {
                Ok(digest) => drop(found.insert(folder, digest)),
                Err(error) => drop(troubles.insert(format!("{error:#}"))),
            }
        }
        for trouble in troubles.difference(&self.troubles) {
            eprintln!("agents: cannot tell whether the settings of Claude Code have changed: {trouble}");
        }
        self.troubles = troubles;
        found
    }
}

/// For an agent that works in the folder.
pub(crate) fn digest_for(folder: &Path) -> Result<String> {
    digest_of(&claude_folder()?, &config::home()?, folder)
}

fn digest_of(claude: &Path, home: &Path, folder: &Path) -> Result<String> {
    let common = json_in(&claude.join("settings.json"))?.unwrap_or_default();
    let mut memory = Memory { home, seen: BTreeMap::new() };
    memory.add(&claude.join("CLAUDE.md"))?;
    for rule in files_in(&claude.join("rules"), true)? {
        memory.add(&rule)?;
    }
    let mut styles = BTreeMap::new();
    for style in files_in(&claude.join("output-styles"), false)? {
        styles.insert(style.clone(), content(&style)?.map(|text| digest(&text)));
    }
    let own = ["settings.json", "settings.local.json"].map(|name| json_in(&folder.join(".claude").join(name)));
    let [shared, local] = own;
    // Those behind win, as in Claude Code.
    let all = [common, shared?.unwrap_or_default(), local?.unwrap_or_default()];
    // The one that counts, because a change of one that it hides changes nothing.
    let style = all.iter().rev().map(|settings| &settings["outputStyle"]).find(|style| !style.is_null());
    let whole = json!({
        "style": style,
        "styles": styles,
        "memory": memory.seen,
        "plugins": plugins(claude, folder, &all)?,
    });
    Ok(digest(&whole.to_string()))
}

/// Where each enabled plugin lies, and in which version. Claude Code notes a plugin again for each folder in which it
/// starts, so this is a set: a note that says the same as the others is no change.
fn plugins(claude: &Path, folder: &Path, settings: &[Value]) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut enabled = BTreeMap::new();
    for one in settings {
        for (name, value) in one["enabledPlugins"].as_object().into_iter().flatten() {
            enabled.insert(name.clone(), *value != Value::Bool(false));
        }
    }
    let path = claude.join("plugins").join("installed_plugins.json");
    let installed = json_in(&path)?.unwrap_or_else(|| json!({ "plugins": {} }));
    let Some(installed) = installed["plugins"].as_object() else { bail!("{} lists no plugins", path.display()) };
    let mut found = BTreeMap::new();
    for (name, _) in enabled.into_iter().filter(|(_, is_enabled)| *is_enabled) {
        let notes = installed.get(&name).and_then(Value::as_array).into_iter().flatten();
        let places = notes
            .filter(|note| note["projectPath"].as_str().is_none_or(|project| folder.starts_with(project)))
            .map(|note| format!("{} {}", note["version"], note["installPath"]))
            .collect();
        found.insert(name, places);
    }
    Ok(found)
}

/// The files that Claude Code puts into every conversation, with those that they import.
struct Memory<'a> {
    home: &'a Path,
    /// None for an import that leads to no file.
    seen: BTreeMap<PathBuf, Option<String>>,
}

impl Memory<'_> {
    fn add(&mut self, path: &Path) -> Result<()> {
        if self.seen.contains_key(path) {
            return Ok(());
        }
        let text = content(path)?;
        self.seen.insert(path.to_path_buf(), text.as_deref().map(digest));
        for import in text.as_deref().map(imports).unwrap_or_default() {
            let path = match import.strip_prefix("~/") {
                Some(rest) => self.home.join(rest),
                None => path.parent().unwrap_or(Path::new("/")).join(import),
            };
            self.add(&path)?;
        }
        Ok(())
    }
}

/// The paths behind an `@`. In code, it means something else.
fn imports(text: &str) -> Vec<&str> {
    let mut found = vec![];
    let mut fence: Option<&str> = None;
    for line in text.lines() {
        let start = line.trim_start();
        if let Some(mark) = fence {
            if start.starts_with(mark) {
                fence = None;
            }
            continue;
        }
        fence = ["```", "~~~"].into_iter().find(|mark| start.starts_with(mark));
        if fence.is_some() {
            continue;
        }
        let outside_code = line.split('`').step_by(2);
        let words = outside_code.flat_map(str::split_whitespace);
        found.extend(words.filter_map(|word| word.strip_prefix('@')).filter(|path| !path.is_empty()));
    }
    found
}

/// The Markdown files of a folder, without those that an editor keeps while somebody writes.
fn files_in(folder: &Path, is_deep: bool) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if is_absent(error.kind()) => return Ok(vec![]),
        Err(error) => return Err(error).with_context(|| format!("read {}", folder.display())),
    };
    let mut files = vec![];
    for entry in entries {
        let entry = entry.with_context(|| format!("read {}", folder.display()))?;
        let (path, name) = (entry.path(), entry.file_name());
        // A link may lead back to a folder above, so only real folders count.
        if is_deep && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            files.extend(files_in(&path, is_deep)?);
        } else if path.extension().is_some_and(|it| it == "md") && !name.to_string_lossy().starts_with(['.', '#']) {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn is_absent(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// None without such a file.
fn content(path: &Path) -> Result<Option<String>> {
    match std::fs::metadata(path) {
        // Anything else, like a pipe, might never end.
        Ok(it) if !it.is_file() => return Ok(None),
        Ok(_) => {}
        Err(error) if is_absent(error.kind()) || error.kind() == ErrorKind::InvalidFilename => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    }
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if is_absent(error.kind()) => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

fn json_in(path: &Path) -> Result<Option<Value>> {
    let Some(text) = content(path)? else { return Ok(None) };
    // The error of the parser may quote a secret.
    match serde_json::from_str::<Value>(&text) {
        Ok(value) if value.is_object() => Ok(Some(value)),
        _ => bail!("{} is no JSON object", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Place {
        root: tempfile::TempDir,
    }

    impl Place {
        fn new() -> Place {
            let place = Place { root: tempfile::tempdir().unwrap() };
            place.write(
                "home/.claude/settings.json",
                r#"{ "enabledPlugins": { "a@m": true, "off@m": false }, "env": {} }"#,
            );
            place.write("home/.claude/CLAUDE.md", "Be kind.\n@more.md and `@code.md`\n```\n@fenced.md\n```\n");
            place.write("home/.claude/more.md", "@~/far.md @more.md @missing.md");
            place.write("home/far.md", "far");
            place.write("home/.claude/output-styles/plain.md", "plain");
            place.note(&[("a@m", "user", "1", 1), ("off@m", "user", "1", 1)]);
            place
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        /// The plugins with their scope, or the folder that they are for, and the time of the last update.
        fn note(&self, plugins: &[(&str, &str, &str, i64)]) {
            let mut all: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
            for (name, scope, version, at) in plugins {
                let mut note =
                    json!({ "version": version, "installPath": format!("/cache/{name}/{version}"), "lastUpdated": at });
                if *scope != "user" {
                    note["projectPath"] = json!(self.root.path().join(scope));
                }
                all.entry(name).or_default().push(note);
            }
            self.write("home/.claude/plugins/installed_plugins.json", &json!({ "plugins": all }).to_string());
        }

        fn digest_in(&self, folder: &str) -> Result<String> {
            let home = self.root.path().join("home");
            digest_of(&home.join(".claude"), &home, &self.root.path().join(folder))
        }

        fn digest(&self) -> String {
            self.digest_in("work").unwrap()
        }
    }

    #[test]
    fn what_claude_code_reads_at_its_start_changes_the_digest() {
        let changes: [(&str, &str, &str); 9] = [
            ("the common CLAUDE.md", "home/.claude/CLAUDE.md", "Be brief."),
            ("an import", "home/.claude/more.md", "more"),
            ("an import of an import", "home/far.md", "farther"),
            ("an import that was missing", "home/.claude/missing.md", "here"),
            ("a rule", "home/.claude/rules/deep/one.md", "rule"),
            ("an output style", "home/.claude/output-styles/plain.md", "plainer"),
            ("a new output style", "home/.claude/output-styles/new.md", "new"),
            (
                "the chosen style",
                "home/.claude/settings.json",
                r#"{ "enabledPlugins": { "a@m": true }, "outputStyle": "x" }"#,
            ),
            ("a plugin less", "home/.claude/settings.json", r#"{ "enabledPlugins": {} }"#),
        ];
        for (what, path, text) in changes {
            let place = Place::new();
            let before = place.digest();
            place.write(path, text);
            assert_ne!(place.digest(), before, "{what}");
        }
        let place = Place::new();
        let before = place.digest();
        place.note(&[("a@m", "user", "2", 1)]);
        assert_ne!(place.digest(), before, "a new version of a plugin");
    }

    #[test]
    fn everything_else_leaves_the_digest_as_it_is() {
        let place = Place::new();
        let before = place.digest();
        for (path, text) in [
            (
                "home/.claude/settings.json",
                r#"{ "env": { "KEY": "x" }, "enabledPlugins": { "off@m": false, "a@m": true } }"#,
            ),
            ("home/.claude/skills/one/SKILL.md", "skill"),
            ("home/.claude/code.md", "only named in code"),
            ("home/.claude/fenced.md", "only named in code"),
            ("home/.claude/output-styles/#plain.md#", "an editor"),
            ("home/.claude/output-styles/.#plain.md", "an editor"),
            ("home/.claude/output-styles/plain.md~", "an editor"),
            ("work/CLAUDE.md", "of the repository"),
        ] {
            place.write(path, text);
            assert_eq!(place.digest(), before, "{path}");
        }
        // A start of Claude Code adds the note for its folder.
        place.note(&[
            ("a@m", "user", "1", 2),
            ("a@m", "work", "1", 3),
            ("off@m", "user", "2", 2),
            ("new@m", "user", "1", 2),
        ]);
        assert_eq!(place.digest(), before);
    }

    #[test]
    fn plugin_of_one_folder_counts_only_there() {
        let place = Place::new();
        let before = place.digest_in("other").unwrap();
        assert_eq!(place.digest(), before);
        place.write("work/.claude/settings.json", r#"{ "enabledPlugins": { "own@m": true } }"#);
        place.note(&[("a@m", "user", "1", 1), ("own@m", "work", "1", 1)]);
        let first = place.digest();
        place.note(&[("a@m", "user", "1", 1), ("own@m", "work", "2", 1)]);
        assert!(first != before && place.digest() != first);
        assert_eq!(place.digest_in("other").unwrap(), before);
        place.write("work/.claude/settings.local.json", r#"{ "enabledPlugins": { "own@m": false } }"#);
        assert_eq!(place.digest(), before);
    }

    #[test]
    fn style_counts_only_where_it_is_in_force() {
        let place = Place::new();
        let styled = |path: &str, style: &str| {
            place.write(path, &json!({ "enabledPlugins": { "a@m": true }, "outputStyle": style }).to_string());
            (place.digest(), place.digest_in("other").unwrap())
        };
        let common = styled("home/.claude/settings.json", "one");
        let shared = styled("work/.claude/settings.json", "two");
        let local = styled("work/.claude/settings.local.json", "three");
        assert!(shared.0 != common.0 && local.0 != shared.0);
        assert!(shared.1 == common.1 && local.1 == common.1, "another folder has the common one");
        assert_eq!(styled("work/.claude/settings.json", "four").0, local.0, "the local one hides it");
        let hidden = styled("home/.claude/settings.json", "five");
        assert!(hidden.0 == local.0 && hidden.1 != local.1);
    }

    #[test]
    fn half_written_settings_are_unknown_and_their_text_stays_secret() {
        for path in
            ["home/.claude/settings.json", "home/.claude/plugins/installed_plugins.json", "work/.claude/settings.json"]
        {
            let place = Place::new();
            place.write(path, r#"{ "env": { "KEY": "hidden" "#);
            let error = format!("{:#}", place.digest_in("work").unwrap_err());
            assert!(error.contains("json") && !error.contains("hidden"), "{error}");
        }
        let place = Place::new();
        place.write("home/.claude/plugins/installed_plugins.json", "{}");
        assert!(place.digest_in("work").is_err());
    }

    #[test]
    fn nothing_set_is_known_too() {
        let place = Place { root: tempfile::tempdir().unwrap() };
        assert_eq!(place.digest(), place.digest());
    }
}
