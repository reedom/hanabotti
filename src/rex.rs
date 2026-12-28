//! Rex, as the terminal that holds the agents.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tokio::process::Command;

use crate::build::name_for;
use crate::terminal::{Opened, Place, Presence, Screen, Shown, Spot, Tab, Terminal};

const TIMEOUT: Duration = Duration::from_secs(10);
/// `rex` exits with this code when the block or session does not exist. Other failures say nothing about it.
const GONE: i32 = 3;
/// How often to look whether the typed text has appeared.
const ECHO_CHECKS: u32 = 10;
const ECHO_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub struct Rex {
    pub path: PathBuf,
}

const RESET: &str = "\x1b[0m";

/// The line of the prompt after its sign, or what the screen shows when Claude Code does not wait for a message.
/// Checked with Claude Code 2.1.358. Everything that is not known is `Other`.
pub(crate) fn find_prompt<'a>(lines: &[&'a str]) -> Result<&'a str, Screen> {
    let is_rule = |line: &str| line.matches('─').count() >= 20;
    let bottom = lines.iter().rposition(|line| is_rule(line)).ok_or_else(|| without_prompt(lines))?;
    // The status line of the user may hold the word "interrupt" as well, for example in the name of a branch.
    if lines[bottom + 1..].iter().any(|line| plain(line).contains("esc to interrupt")) {
        return Err(Screen::Busy);
    }
    // The name of the session may take up almost all of the upper rule.
    let is_upper_rule = |line: &str| line.strip_suffix(RESET).unwrap_or(line).ends_with('─');
    if bottom < 2 || !is_upper_rule(lines[bottom - 2]) {
        return Err(without_prompt(&lines[bottom + 1..]));
    }
    // The space after the prompt is a no-break space.
    lines[bottom - 1].strip_prefix('❯').map(str::trim_start).ok_or(Screen::Other)
}

/// A conversation has rules around its prompt, so what it says about trust never comes here. The question about that has
/// one rule, above it.
fn without_prompt(lines: &[&str]) -> Screen {
    let lines: Vec<String> = lines.iter().map(|line| plain(line)).collect();
    // In a worktree, Claude Code asks about the repository that it belongs to.
    let is_asking = ["folder", "repository"].iter().any(|what| {
        let choice = format!("Yes, I trust this {what}");
        let is_choice = |line: &String| line.trim_start_matches(['❯', ' ']).starts_with(&choice);
        let title = lines.iter().position(|line| line.trim() == format!("Trust this {what}?"));
        title.is_some_and(|title| lines[title..].iter().any(is_choice))
    });
    if is_asking { Screen::Trust } else { Screen::Other }
}

/// Reads a capture in the `vt` format. Only the styles tell a suggested message from a typed one.
fn read_screen(text: &str) -> Screen {
    const DIM: &str = "\x1b[0m\x1b[2m";
    const ESCAPE: &str = "\x1b[";
    let lines: Vec<&str> = text.lines().map(|line| line.trim_end_matches('\r')).collect();
    let message = match find_prompt(&lines) {
        Ok(message) => message,
        Err(screen) => return screen,
    };
    let is_blank = |text: &str| plain(text).trim().is_empty();
    // Any other style in it may belong to typed letters.
    let has_one_style = |text: &str| {
        let is_move = |part: &str| part.trim_start_matches(|letter: char| letter.is_ascii_digit()).starts_with('C');
        text.split(ESCAPE).skip(1).all(is_move)
    };
    let is_suggestion = message
        .strip_prefix(DIM)
        .and_then(|message| message.split_once(RESET))
        // The terminal may fill the line with spaces.
        .is_some_and(|(suggested, rest)| has_one_style(suggested) && is_blank(rest));
    if is_blank(message) || is_suggestion { Screen::Ready } else { Screen::Other }
}

/// Everything that is not known is None, so that no agent gets more rights than the user gave it.
pub(crate) fn read_mode(text: &str) -> Option<&'static str> {
    let lines: Vec<String> = text.lines().map(plain).collect();
    let bottom = lines.iter().rposition(|line| line.matches('─').count() >= 20)?;
    let modes = [
        ("manual mode on", "default"),
        ("auto mode on", "auto"),
        ("accept edits on", "acceptEdits"),
        ("plan mode on", "plan"),
        ("bypass permissions on", "bypassPermissions"),
    ];
    // The status line of the user stands above it and may hold any text. A note about an update may stand below it.
    let is_mark = |letter: char| matches!(letter, '⏵' | '⏸' | ' ');
    let shown = lines[bottom + 1..].iter().rfind(|line| line.trim_start().starts_with(['⏵', '⏸']))?;
    modes.iter().find(|(name, _)| shown.trim_start_matches(is_mark).starts_with(name)).map(|(_, mode)| *mode)
}

/// The text without styles. The terminal may write a space as a move of the cursor.
fn plain(text: &str) -> String {
    let mut parts = text.split("\x1b[");
    let mut plain = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let Some(end) = part.find(|letter: char| letter.is_ascii_alphabetic()) else {
            continue;
        };
        if part[end..].starts_with('C') {
            plain.push(' ');
        }
        plain.push_str(&part[end + 1..]);
    }
    plain.replace('\u{a0}', " ")
}

pub(crate) fn without_spaces(text: &str) -> String {
    text.split_whitespace().collect()
}

/// Everything in the prompt, without spaces, because a narrow tab wraps the text. None when there is no prompt.
pub(crate) fn typed(screen: &str) -> Option<String> {
    let lines: Vec<String> = screen.lines().map(plain).collect();
    let bottom = lines.iter().rposition(|line| line.matches('─').count() >= 20)?;
    let start = lines[..bottom].iter().rposition(|line| line.starts_with('❯'))?;
    Some(without_spaces(lines[start..bottom].concat().trim_start_matches('❯')))
}

/// The new name of a tab when its project gets one. None when the user has named the tab.
pub(crate) fn renamed(label: &str, earlier: &str, name: &str) -> Option<String> {
    if label == earlier {
        return Some(name.to_string());
    }
    // A tab that has been open for long may still have the older form.
    let is_build = label == name_for(earlier) || label == format!("{earlier} の実装");
    is_build.then(|| name_for(name))
}

/// A call of `rex` that finds the blocks of every session. In a tab, these variables limit it to the session of the tab.
fn command(rex: &Path) -> Command {
    let mut command = Command::new(rex);
    for name in ["REX_BLOCK", "REX_SESSION", "REX_CLIENT"] {
        command.env_remove(name);
    }
    command
}

async fn focus(rex: &Rex, block: &str) -> Result<Spot> {
    let spot = rex.find(block).await?.context("Rex のタブが閉じている")?;
    rex.run(&["focus", block]).await?;
    Ok(spot)
}

/// Shows the tab in the app. False when it is unclear which app the user looks at.
/// Fails while Remote Control is off in the settings of Rex, which only the user turns on.
async fn select(rex: &Rex, spot: &Spot) -> Result<bool> {
    let clients: Value = serde_json::from_str(&rex.run(&["client", "ls", "--json"]).await?)?;
    let clients = clients["clients"].as_array().context("rex listed no clients")?;
    let apps: Vec<&str> = clients
        .iter()
        .filter(|client| client["info"]["kind"] == "app" && client["connection_state"] == "connected")
        .filter_map(|client| client["client_id"].as_str())
        .collect();
    let [app] = apps[..] else { return Ok(false) };
    let session = format!("session_id={}", spot.place);
    let window = format!("window_id={}", spot.window);
    rex.run(&["-C", app, "do", "session.select", &session, &window]).await?;
    Ok(true)
}

async fn name_of(rex: &Rex, place: &str) -> Result<String> {
    let session: Value = serde_json::from_str(&rex.run(&["session", "inspect", place, "--json"]).await?)?;
    Ok(session["label"].as_str().context("rex did not name the session")?.to_string())
}

impl Rex {
    async fn capture(&self, block: &str) -> Result<String> {
        self.run(&["capture", "-b", block, "--trim", "--format=vt"]).await
    }

    /// None when the target does not exist.
    async fn try_run(&self, arguments: &[&str]) -> Result<Option<String>> {
        let output = command(&self.path).args(arguments).stdin(Stdio::null()).kill_on_drop(true).output();
        let output = tokio::time::timeout(TIMEOUT, output).await.context("rex took too long")?.context("run rex")?;
        match output.status.code() {
            Some(0) => Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned())),
            Some(GONE) => Ok(None),
            _ => bail!("rex {} failed: {}", arguments[0], String::from_utf8_lossy(&output.stderr).trim()),
        }
    }

    pub(crate) async fn run(&self, arguments: &[&str]) -> Result<String> {
        self.try_run(arguments).await?.with_context(|| format!("rex {}: no such block or session", arguments[0]))
    }
}

impl Terminal for Rex {
    async fn open(&self, tab: &Tab<'_>) -> Result<Opened> {
        let cwd = tab.cwd.to_str().context("the path is not UTF-8")?;
        let environment: Vec<String> = tab.environment.iter().map(|(name, value)| format!("{name}={value}")).collect();
        let mut arguments = match tab.place {
            Place::Existing(place) => {
                vec!["window", "new", tab.label, "-c", cwd, "--focus=false", "--json", "-s", place]
            }
            Place::New(name) => vec!["new", name, "--window", tab.label, "-c", cwd, "--json"],
        };
        // The service has the minimal PATH of launchd, so only the interactive startup files find claude.
        arguments.push("--interactive");
        for variable in &environment {
            arguments.extend(["--env", variable]);
        }
        arguments.push("--");
        arguments.extend(tab.command.iter().map(String::as_str));
        let created: Value = serde_json::from_str(&self.run(&arguments).await?)?;
        let (window, place) = match tab.place {
            Place::Existing(place) => (&created, Some(place)),
            Place::New(_) => (&created["initial_windows"][0], created["session_id"].as_str()),
        };
        let block = window["block_ids"][0].as_str().context("rex returned no block")?.to_string();
        Ok(Opened { block, place: place.context("rex returned no session")?.to_string() })
    }

    async fn presence(&self, block: &str) -> Result<Presence> {
        let found = self.try_run(&["block", "inspect", block]).await?;
        Ok(if found.is_some() { Presence::Open } else { Presence::Gone })
    }

    async fn find(&self, block: &str) -> Result<Option<Spot>> {
        let Some(found) = self.try_run(&["block", "inspect", block, "--json"]).await? else { return Ok(None) };
        let found: Value = serde_json::from_str(&found)?;
        let text = |value: &Value| value.as_str().map(str::to_string).context("rex did not say where the block is");
        Ok(Some(Spot { place: text(&found["session_id"])?, window: text(&found["block"]["window_id"])? }))
    }

    async fn has_place(&self, place: &str) -> Result<bool> {
        Ok(self.try_run(&["session", "inspect", place, "--json"]).await?.is_some())
    }

    async fn screen(&self, block: &str) -> Result<Screen> {
        Ok(read_screen(&self.capture(block).await?))
    }

    async fn text(&self, block: &str) -> Result<String> {
        Ok(self.capture(block).await?.lines().map(plain).collect::<Vec<_>>().join("\n"))
    }

    async fn press_escape(&self, block: &str) -> Result<()> {
        self.run(&["send-key", "-b", block, "escape"]).await.map(|_| ())
    }

    async fn mode(&self, block: &str) -> Result<Option<String>> {
        Ok(read_mode(&self.capture(block).await?).map(str::to_string))
    }

    async fn split(&self, block: &str, cwd: &Path, environment: &[(&str, String)], command: &[String]) -> Result<()> {
        let cwd = cwd.to_str().context("the path is not UTF-8")?;
        let environment: Vec<String> = environment.iter().map(|(name, value)| format!("{name}={value}")).collect();
        // Below, because the agent above would wrap its lines in half the width.
        let mut arguments = vec!["split", "-b", block, "--split=below", "-c", cwd, "--focus=false", "--interactive"];
        for variable in &environment {
            arguments.extend(["--env", variable]);
        }
        arguments.push("--");
        arguments.extend(command.iter().map(String::as_str));
        self.run(&arguments).await.map(|_| ())
    }

    async fn close(&self, block: &str) -> Result<()> {
        self.try_run(&["block", "close", block]).await.map(|_| ())
    }

    async fn submit(&self, block: &str, text: &str) -> Result<()> {
        self.run(&["send", "-b", block, text]).await?;
        for _ in 0..ECHO_CHECKS {
            if typed(&self.capture(block).await?).is_some_and(|typed| typed == without_spaces(text)) {
                self.run(&["send-key", "-b", block, "enter"]).await?;
                return Ok(());
            }
            tokio::time::sleep(ECHO_INTERVAL).await;
        }
        bail!("the prompt holds other text as well, so nothing was submitted")
    }

    async fn show(&self, block: &str) -> Result<Shown> {
        let spot = focus(self, block).await?;
        // An app in the background may ignore the selection of a session.
        let output = Command::new("/usr/bin/open").args(["-a", "Rex"]).output().await?;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        if select(self, &spot).await.unwrap_or(false) {
            return Ok(Shown::Front);
        }
        Ok(Shown::Select { group: name_of(self, &spot.place).await? })
    }

    async fn rename(&self, place: &str, earlier: &str, name: &str) -> Result<()> {
        let found: Value = serde_json::from_str(&self.run(&["session", "inspect", place, "--json"]).await?)?;
        if found["label"] == earlier {
            self.run(&["session", "rename", place, name]).await?;
        }
        for window in found["windows"].as_array().into_iter().flatten() {
            let Some(id) = window["window_id"].as_str() else { continue };
            if let Some(label) = window["label"].as_str().and_then(|label| renamed(label, earlier, name)) {
                self.run(&["window", "rename", id, &label]).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// Writes a program that can run at once. Were this process to write it, a child that another test starts at that
    /// moment would hold it open as well, and Linux runs no program that is open for writing.
    pub(crate) fn write_program(path: &Path, text: &str) {
        let mut shell = std::process::Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        shell.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        assert!(shell.wait().unwrap().success());
    }

    /// A `rex` that appends its arguments to "$D/calls" and then runs `script`.
    pub(crate) fn fake_rex(script: &str) -> (tempfile::TempDir, Rex) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rex");
        let text = format!("#!/bin/sh\nD='{}'\necho \"$*\" >> $D/calls\n{script}\n", directory.path().display());
        write_program(&path, &text);
        (directory, Rex { path })
    }

    pub(crate) fn calls(directory: &tempfile::TempDir) -> String {
        std::fs::read_to_string(directory.path().join("calls")).unwrap_or_default()
    }

    async fn open(rex: &Rex, place: Place<'_>) -> Result<Opened> {
        let environment = [("A", "1".to_string())];
        let command = ["claude".to_string(), "go".to_string()];
        let tab = Tab {
            label: "Label",
            cwd: Path::new("/tmp"),
            place,
            workspace: None,
            environment: &environment,
            command: &command,
        };
        rex.open(&tab).await
    }

    #[test]
    fn only_an_empty_prompt_is_ready() {
        const TRUST: &str = include_str!("../tests/fixtures/screens/trust.vt");
        let screens = [
            (include_str!("../tests/fixtures/screens/idle.vt"), Screen::Ready),
            // Claude Code suggests a message in dim text.
            (include_str!("../tests/fixtures/screens/placeholder.vt"), Screen::Ready),
            (include_str!("../tests/fixtures/screens/interrupted.vt"), Screen::Ready),
            // The line above the prompt holds the name of the session.
            (include_str!("../tests/fixtures/screens/named-idle.vt"), Screen::Ready),
            (include_str!("../tests/fixtures/screens/update-installed.vt"), Screen::Ready),
            (include_str!("../tests/fixtures/screens/padded-suggestion.vt"), Screen::Ready),
            // After an API error, the prompt says that a message tries again.
            (include_str!("../tests/fixtures/screens/failed.vt"), Screen::Ready),
            (include_str!("../tests/fixtures/screens/named-busy.vt"), Screen::Busy),
            (include_str!("../tests/fixtures/screens/busy.vt"), Screen::Busy),
            (include_str!("../tests/fixtures/screens/typed.vt"), Screen::Other),
            (include_str!("../tests/fixtures/screens/two-lines.vt"), Screen::Other),
            (include_str!("../tests/fixtures/screens/slash.vt"), Screen::Other),
            (include_str!("../tests/fixtures/screens/question.vt"), Screen::Other),
            (include_str!("../tests/fixtures/screens/permission.vt"), Screen::Other),
            (include_str!("../tests/fixtures/screens/trust.vt"), Screen::Trust),
            (
                concat!(
                    include_str!("../tests/fixtures/screens/trust.vt"),
                    "\n",
                    include_str!("../tests/fixtures/screens/idle.vt")
                ),
                Screen::Ready,
            ),
            // A real terminal shows a rule above it.
            (&format!("$ claude\n{}\n{TRUST}", "─".repeat(80)), Screen::Trust),
            (&format!("{TRUST}\n{}\nWelcome\n", "─".repeat(80)), Screen::Other),
            // In a worktree, the question is about the repository that it belongs to.
            (&TRUST.replace("folder", "repository"), Screen::Trust),
            ("Trust this folder?\nHow would I know?\n", Screen::Other),
            ("Trust this repository?\nHow would I know?\n", Screen::Other),
            ("$ ls\n", Screen::Other),
            ("", Screen::Other),
        ];
        for (text, expected) in screens {
            assert_eq!(read_screen(text), expected, "{text}");
        }
    }

    #[tokio::test]
    async fn escape_is_the_only_key_that_closes_a_dialog() {
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/screens/permission.vt");
        let (directory, rex) = fake_rex(&format!("[ \"$1\" = capture ] && cat {fixture}; true"));
        rex.press_escape("block:1").await.unwrap();
        assert_eq!(calls(&directory), "send-key -b block:1 escape\n");
        let text = rex.text("block:1").await.unwrap();
        assert!(text.contains("❯ 1. Yes") && !text.contains('\x1b'), "{text}");
    }

    /// The user may take a suggestion over and write on.
    #[test]
    fn typed_letters_after_dim_ones_are_a_message() {
        let suggested = include_str!("../tests/fixtures/screens/padded-suggestion.vt");
        let end = "\x1b[26C\x1b[0m";
        assert!(suggested.contains(end));
        for typed in ["\x1b[0m and more", "\x1b[22m and more\x1b[0m", "\x1b[0m   \x1b[1mx\x1b[0m   "] {
            assert_eq!(read_screen(&suggested.replace(end, typed)), Screen::Other, "{typed:?}");
        }
    }

    #[test]
    fn mode_is_read_only_below_the_prompt() {
        let screens = [
            (include_str!("../tests/fixtures/screens/idle.vt"), Some("default")),
            (include_str!("../tests/fixtures/screens/interrupted.vt"), Some("default")),
            (include_str!("../tests/fixtures/screens/named-idle.vt"), Some("auto")),
            (include_str!("../tests/fixtures/screens/update-installed.vt"), Some("auto")),
            (include_str!("../tests/fixtures/screens/trust.vt"), None),
            ("auto mode on\n", None),
        ];
        for (text, expected) in screens {
            assert_eq!(read_mode(text), expected, "{text}");
        }
        let below = |line: &str| format!("{}\n  branch: auto mode on\n  {line}\n", "─".repeat(40));
        assert_eq!(read_mode(&below("⏵⏵ accept edits on (shift+tab to cycle)")), Some("acceptEdits"));
        assert_eq!(read_mode(&below("? for shortcuts")), None);
        assert_eq!(read_mode(&below("⏵⏵ some new mode on")), None);
    }

    #[tokio::test]
    async fn opening_in_a_session_keeps_the_focus() {
        let (directory, rex) = fake_rex(r#"echo '{"window_id":"window:1","block_ids":["block:7"]}'"#);
        let opened = open(&rex, Place::Existing("session:1")).await.unwrap();
        assert_eq!(opened, Opened { block: "block:7".into(), place: "session:1".into() });
        assert_eq!(
            calls(&directory),
            "window new Label -c /tmp --focus=false --json -s session:1 --interactive --env A=1 -- claude go\n"
        );
    }

    #[tokio::test]
    async fn new_session_has_the_agent_as_its_only_tab() {
        let (directory, rex) =
            fake_rex(r#"echo '{"session_id":"session:2","initial_windows":[{"block_ids":["block:7"]}]}'"#);
        let opened = open(&rex, Place::New("Exports")).await.unwrap();
        assert_eq!(opened, Opened { block: "block:7".into(), place: "session:2".into() });
        assert_eq!(
            calls(&directory),
            "new Exports --window Label -c /tmp --json --interactive --env A=1 -- claude go\n"
        );
    }

    #[tokio::test]
    async fn failure_to_open_never_tries_another_session() {
        for script in ["exit 3", "exit 1"] {
            for place in [Place::Existing("session:1"), Place::New("Exports")] {
                let (directory, rex) = fake_rex(script);
                assert!(open(&rex, place).await.is_err());
                assert_eq!(calls(&directory).lines().count(), 1, "{script}");
            }
        }
    }

    #[tokio::test]
    async fn only_what_still_has_the_earlier_name_is_renamed() {
        const TABS: &str = r#""windows":[{"window_id":"window:1","label":"Old"},{"window_id":"window:2","label":"実装: Old"},{"window_id":"window:3","label":"Mine"},{"window_id":"window:4","label":"Old の実装"}]"#;
        for (label, renames) in [
            (
                "Old",
                vec![
                    "session rename session:1 New",
                    "window rename window:1 New",
                    "window rename window:2 実装: New",
                    "window rename window:4 実装: New",
                ],
            ),
            (
                "Mine",
                vec![
                    "window rename window:1 New",
                    "window rename window:2 実装: New",
                    "window rename window:4 実装: New",
                ],
            ),
        ] {
            let (directory, rex) = fake_rex(&format!(r#"echo '{{"label":"{label}",{TABS}}}'"#));
            rex.rename("session:1", "Old", "New").await.unwrap();
            assert_eq!(calls(&directory).lines().skip(1).collect::<Vec<_>>(), renames);
        }
        assert!(fake_rex("exit 3").1.rename("session:1", "Old", "New").await.is_err());
    }

    #[tokio::test]
    async fn block_is_found_in_the_session_that_holds_it_now() {
        let (_directory, rex) =
            fake_rex(r#"echo '{"session_id":"session:2","block":{"block_id":"block:1","window_id":"window:3"}}'"#);
        let spot = Spot { place: "session:2".into(), window: "window:3".into() };
        assert_eq!(rex.find("block:1").await.unwrap(), Some(spot));
        assert_eq!(fake_rex("exit 3").1.find("block:1").await.unwrap(), None);
        assert!(fake_rex("exit 1").1.find("block:1").await.is_err());
    }

    const APP: &str = r#"{"client_id":"client:1","info":{"kind":"app"},"connection_state":"connected"}"#;
    /// The app connects twice, and the call itself is a client as well.
    const OTHERS: &str = r#"{"client_id":"client:2","connection_state":"connected"},
        {"client_id":"client:3","info":{"kind":"cli"},"connection_state":"connected"}"#;

    fn spot() -> Spot {
        Spot { place: "session:2".into(), window: "window:3".into() }
    }

    #[tokio::test]
    async fn session_is_selected_only_in_the_one_app() {
        let second = APP.replace("client:1", "client:4");
        let left = second.replace("\"connected\"", "\"disconnected\"");
        for (clients, answer, expected) in [
            (format!("{APP},{OTHERS}"), "exit 0", Some(true)),
            (format!("{APP},{left}"), "exit 0", Some(true)),
            (format!("{APP},{second}"), "exit 0", Some(false)),
            (OTHERS.to_string(), "exit 0", Some(false)),
            // Remote Control is off.
            (format!("{APP},{OTHERS}"), "exit 1", None),
        ] {
            let script = format!("case \"$1\" in client) echo '{{\"clients\":[{clients}]}}' ;; -C) {answer} ;; esac");
            let (directory, rex) = fake_rex(&script);
            assert_eq!(select(&rex, &spot()).await.ok(), expected, "{clients}");
            let call = "-C client:1 do session.select session_id=session:2 window_id=window:3\n";
            assert_eq!(calls(&directory).contains(call), expected != Some(false), "{clients}");
        }
    }

    #[tokio::test]
    async fn focus_says_where_the_tab_is() {
        let (directory, rex) = fake_rex(
            r#"[ $1 = focus ] || echo '{"session_id":"session:2","block":{"window_id":"window:3"},"label":"Exports"}'"#,
        );
        assert_eq!(focus(&rex, "block:1").await.unwrap(), spot());
        assert!(calls(&directory).ends_with("focus block:1\n"));
        assert_eq!(name_of(&rex, "session:2").await.unwrap(), "Exports");
        assert!(focus(&fake_rex("exit 3").1, "block:1").await.is_err());
    }

    /// In a tab, `rex` finds only the blocks of its own session.
    #[test]
    fn calls_do_not_depend_on_the_tab_they_come_from() {
        let command = command(Path::new("rex"));
        let removed: Vec<_> = command.as_std().get_envs().filter(|(_, value)| value.is_none()).collect();
        assert_eq!(removed.len(), 3, "{removed:?}");
    }

    #[tokio::test]
    async fn only_exit_code_3_means_gone() {
        for (script, expected) in [("exit 3", Some(Presence::Gone)), ("exit 0", Some(Presence::Open)), ("exit 1", None)]
        {
            assert_eq!(fake_rex(script).1.presence("block:1").await.ok(), expected, "{script}");
            let exists = fake_rex(script).1.has_place("session:1").await.ok();
            assert_eq!(exists, expected.map(|presence| presence == Presence::Open), "{script}");
        }
    }

    #[tokio::test]
    async fn enter_is_pressed_only_when_the_prompt_holds_exactly_the_text() {
        let rule = "─".repeat(40);
        let screen = |typed: &str| format!("{rule}\r\n❯\u{a0}{typed}\r\n{rule}\r\n  auto mode on\r\n");
        for (typed, is_sent) in [
            ("読んで ください", true),
            // A narrow tab wraps the text.
            ("読んで\r\n\x1b[2Cください", true),
            ("途中の文読んで ください", false),
            ("読んで くださいま", false),
            ("", false),
        ] {
            let (directory, rex) = fake_rex("[ $1 != capture ] || cat $D/screen");
            std::fs::write(directory.path().join("screen"), screen(typed)).unwrap();
            assert_eq!(rex.submit("block:1", "読んで ください").await.is_ok(), is_sent, "{typed}");
            let calls = calls(&directory);
            assert!(calls.starts_with("send -b block:1 読んで ください\n"), "{calls}");
            assert_eq!(calls.ends_with("send-key -b block:1 enter\n"), is_sent, "{typed}: {calls}");
        }
    }

    #[test]
    fn only_the_hint_of_claude_code_means_busy() {
        let idle = include_str!("../tests/fixtures/screens/named-idle.vt");
        assert_eq!(read_screen(&idle.replace("main", "fix-interrupt-x")), Screen::Ready);
    }

    #[tokio::test]
    async fn closing_names_only_the_block_and_a_closed_one_is_fine() {
        for (script, is_ok) in [("true", true), ("exit 3", true), ("exit 1", false)] {
            let (directory, rex) = fake_rex(script);
            assert_eq!(rex.close("block:7").await.is_ok(), is_ok);
            assert_eq!(calls(&directory), "block close block:7\n");
        }
    }
}
