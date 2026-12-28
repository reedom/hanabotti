//! cmux, as the terminal that holds the agents.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::rex::{find_prompt, read_mode, renamed, typed, without_spaces};
use crate::startup::{self, Program};
use crate::terminal::{Opened, Place, Presence, Screen, Shown, Spot, Tab, Terminal};

const TIMEOUT: Duration = Duration::from_secs(10);
/// How often to look whether the typed text has appeared.
const ECHO_CHECKS: u32 = 10;
const ECHO_INTERVAL: Duration = Duration::from_millis(100);

/// Tabs and workspaces have an ID of the same form, so both get the same beginning.
const PREFIX: &str = "cmux:";
/// Tells the workspace as well, and is empty outside of cmux.
const KEY: &str = "${CMUX_SURFACE_ID:+$CMUX_WORKSPACE_ID $CMUX_SURFACE_ID}";
/// Otherwise cmux would start the agent again by itself when it opens, put it to sleep, and tell it to go on after an
/// error. hanabotti does that, and two of them would run at the same time.
const UNKNOWN_TO_CMUX: (&str, &str) = ("CMUX_CLAUDE_HOOKS_DISABLED", "1");

/// Whether the ID of a tab or of a workspace is one of cmux.
pub fn is_id(id: &str) -> bool {
    id.starts_with(PREFIX)
}

pub fn block_of(surface: &str) -> String {
    format!("{PREFIX}{surface}")
}

/// The ID as cmux knows it. For one of another form, cmux takes what the user has open instead of failing.
fn id_of(id: &str) -> Result<&str> {
    let is_uuid = |id: &&str| {
        let lengths = id.split('-').map(str::len);
        lengths.eq([8, 4, 4, 4, 12]) && id.chars().all(|one| one.is_ascii_hexdigit() || one == '-')
    };
    id.strip_prefix(PREFIX).filter(is_uuid).with_context(|| format!("{id} is not of cmux"))
}

#[derive(Debug, Clone)]
pub struct Cmux {
    path: PathBuf,
    /// The run of cmux in which each tab was last seen open. Only that run knows whether the tab was closed: nobody
    /// has checked how the tabs come back after a restart.
    seen: Arc<Mutex<HashMap<String, String>>>,
}

/// What cmux knows about a tab.
struct Surface {
    id: String,
    workspace: String,
    /// Whether the prompt is empty. cmux tells a suggestion of Claude Code from a typed text.
    is_empty: bool,
}

fn text(value: &Value, what: &str) -> Result<String> {
    value.as_str().map(str::to_string).with_context(|| format!("cmux did not tell the {what}"))
}

fn is_missing(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains("not_found:")
}

impl Cmux {
    pub fn new(path: PathBuf) -> Cmux {
        Cmux { path, seen: Arc::default() }
    }

    /// The command finds the password that the user has saved in cmux by itself, so hanabotti never has it.
    async fn run(&self, arguments: &[&str]) -> Result<String> {
        let mut command = Command::new(&self.path);
        // In a tab of cmux, these would aim at that tab whenever an ID is missing.
        for (name, _) in std::env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("CMUX_")) {
            command.env_remove(name);
        }
        let output = command.args(arguments).stdin(Stdio::null()).kill_on_drop(true).output();
        let output = tokio::time::timeout(TIMEOUT, output).await.context("cmux took too long")?.context("run cmux")?;
        if !output.status.success() {
            let what = arguments[..arguments.len().min(2)].join(" ");
            bail!("cmux {what} failed: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    async fn call(&self, method: &str, parameters: Value) -> Result<Value> {
        let answer = self.run(&["rpc", method, &parameters.to_string()]).await?;
        serde_json::from_str(&answer).with_context(|| format!("read what cmux {method} answered"))
    }

    /// Another one after each restart of cmux.
    async fn current_run(&self) -> Result<String> {
        let answer = self.run(&["events", "--snapshot", "--timeout", "3"]).await?;
        let first = answer.lines().next().context("cmux did not tell its run")?;
        text(&serde_json::from_str::<Value>(first)?["boot_id"], "run")
    }

    fn note_seen(&self, block: &str, run: &str) {
        self.seen.lock().expect("no panics while locked").insert(block.to_string(), run.to_string());
    }

    /// None when cmux knows no such tab.
    async fn look(&self, block: &str) -> Result<Option<Surface>> {
        let id = id_of(block)?;
        match self.call("surface.input_state", json!({"surface_id": id})).await {
            Ok(found) if found["surface_id"] != id => bail!("cmux answered for another tab"),
            Ok(found) => Ok(Some(Surface {
                id: id.to_string(),
                workspace: text(&found["workspace_id"], "workspace")?,
                is_empty: found["state"] == "empty",
            })),
            Err(error) if is_missing(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn open_surface(&self, block: &str) -> Result<Surface> {
        self.look(block).await?.context("cmux のタブが見つからない")
    }

    async fn read(&self, surface: &Surface) -> Result<String> {
        let answer = self.call("surface.read_text", json!({"surface_id": surface.id})).await?;
        text(&answer["text"], "text of the tab")
    }

    /// All workspaces, of every window.
    async fn workspaces(&self) -> Result<Vec<Value>> {
        let tree = self.call("system.tree", json!({"all": true})).await?;
        let windows = tree["windows"].as_array().context("cmux listed no windows")?;
        Ok(windows.iter().filter_map(|window| window["workspaces"].as_array()).flatten().cloned().collect())
    }

    /// Asks for the prompt last, because the user may start to type at any time.
    async fn ready_surface(&self, block: &str) -> Result<(Screen, Surface)> {
        let shown = self.read(&self.open_surface(block).await?).await?;
        let surface = self.open_surface(block).await?;
        Ok((read_screen(&shown, surface.is_empty), surface))
    }

    async fn tabs_in(&self, workspace: &str) -> Result<Vec<Value>> {
        let answer = self.call("surface.list", json!({"workspace_id": workspace})).await?;
        answer["surfaces"].as_array().cloned().context("cmux listed no tabs")
    }

    /// Runs the command in a new tab or a half of one, and returns its workspace and itself.
    async fn start(&self, arguments: &[&str], program: &Program<'_>) -> Result<(String, String)> {
        let run = self.current_run().await?;
        let (name, value) = UNKNOWN_TO_CMUX;
        let environment = [program.environment, &[(name, value.to_string())]].concat();
        let program = Program { environment: &environment, ..*program };
        let open = async |line: &str| {
            let rest = ["--focus", "false", "--command", line];
            self.run(&[arguments, &rest].concat()).await.map(|_| Value::Null)
        };
        let (key, _) = startup::start(KEY, &program, open).await?;
        let (workspace, surface) = key.split_once(' ').context("the new tab did not tell its workspace")?;
        let block = block_of(surface);
        self.note_seen(&block, &run);
        Ok((workspace.to_string(), block))
    }

    async fn select(&self, Surface { id, workspace, .. }: &Surface) -> Result<()> {
        self.run(&["workspace", "select", workspace]).await?;
        self.run(&["focus-panel", "--workspace", workspace, "--panel", id]).await.map(|_| ())
    }

    async fn name_tab(&self, workspace: &str, surface: &str, title: &str) -> Result<()> {
        let parameters = json!({"workspace_id": workspace, "surface_id": surface, "action": "rename", "title": title});
        self.call("surface.action", parameters).await.map(|_| ())
    }
}

fn tabs_of(workspace: &Value) -> impl Iterator<Item = &Value> {
    let panes = workspace["panes"].as_array().into_iter().flatten();
    panes.filter_map(|pane| pane["surfaces"].as_array()).flatten()
}

/// Ready only when both cmux and the screen say so. cmux does not know every state of Claude Code, and the screen has
/// no styles that tell a suggestion from a typed text.
fn read_screen(shown: &str, is_empty: bool) -> Screen {
    let lines: Vec<&str> = shown.lines().map(str::trim_end).collect();
    match find_prompt(&lines) {
        Ok(_) if is_empty => Screen::Ready,
        Ok(_) => Screen::Other,
        Err(screen) => screen,
    }
}

impl Terminal for Cmux {
    async fn open(&self, tab: &Tab<'_>) -> Result<Opened> {
        let arguments = match tab.place {
            Place::Existing(place) => vec!["new-surface", "--workspace", id_of(place)?],
            Place::New(name) => vec!["workspace", "create", "--name", name],
        };
        let program = Program { cwd: tab.cwd, environment: tab.environment, command: tab.command };
        let (workspace, block) = self.start(&arguments, &program).await?;
        // The agent runs already, so a tab without its name is no reason to lose it.
        if let Err(error) = self.name_tab(&workspace, id_of(&block)?, tab.label).await {
            eprintln!("the new tab {block} has no name: {error:#}");
        }
        Ok(Opened { block, place: format!("{PREFIX}{workspace}") })
    }

    async fn presence(&self, block: &str) -> Result<Presence> {
        // A restart between the two calls must not look like a closed tab, so an open one belongs to the run before.
        let run = self.current_run().await?;
        if self.look(block).await?.is_some() {
            self.note_seen(block, &run);
            return Ok(Presence::Open);
        }
        // The user can move a tab to another window, and a second agent must not start when one call overlooks that.
        if self
            .workspaces()
            .await?
            .iter()
            .flat_map(tabs_of)
            .any(|tab| block_of(tab["id"].as_str().unwrap_or("")) == block)
        {
            return Ok(Presence::Unknown);
        }
        let run = self.current_run().await?;
        let was_open = self.seen.lock().expect("no panics while locked").get(block) == Some(&run);
        Ok(if was_open { Presence::Gone } else { Presence::Unknown })
    }

    async fn find(&self, block: &str) -> Result<Option<Spot>> {
        let surface = self.look(block).await?;
        Ok(surface.map(|surface| Spot { place: format!("{PREFIX}{}", surface.workspace), window: surface.id }))
    }

    async fn has_place(&self, place: &str) -> Result<bool> {
        match self.tabs_in(id_of(place)?).await {
            Ok(_) => Ok(true),
            Err(error) if is_missing(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn screen(&self, block: &str) -> Result<Screen> {
        self.ready_surface(block).await.map(|(screen, _)| screen)
    }

    async fn text(&self, block: &str) -> Result<String> {
        self.read(&self.open_surface(block).await?).await
    }

    async fn press_escape(&self, block: &str) -> Result<()> {
        let surface = self.open_surface(block).await?;
        // Without force, cmux sends nothing to a dialog, and this key is only for one.
        self.run(&["send-key", "--surface", &surface.id, "--force", "escape"]).await.map(|_| ())
    }

    async fn mode(&self, block: &str) -> Result<Option<String>> {
        let surface = self.open_surface(block).await?;
        Ok(read_mode(&self.read(&surface).await?).map(str::to_string))
    }

    async fn split(&self, block: &str, cwd: &Path, environment: &[(&str, String)], command: &[String]) -> Result<()> {
        let Surface { id, workspace, .. } = self.open_surface(block).await?;
        // Below, because the agent above would wrap its lines in half the width.
        let arguments = ["new-split", "down", "--workspace", &workspace, "--surface", &id];
        self.start(&arguments, &Program { cwd, environment, command }).await.map(|_| ())
    }

    async fn close(&self, block: &str) -> Result<()> {
        let Some(Surface { id, workspace, .. }) = self.look(block).await? else {
            return match self.presence(block).await? {
                Presence::Gone => Ok(()),
                _ => bail!("cmux does not know whether the tab is closed"),
            };
        };
        // Without force, cmux asks the user whether to end the program.
        let closed = self.run(&["close-surface", "--workspace", &workspace, "--surface", &id, "--force"]).await;
        let Err(error) = closed else { return Ok(()) };
        // cmux keeps the last tab of a workspace. Then the workspace goes, unless the user has opened another tab.
        let tabs = self.tabs_in(&workspace).await?;
        if tabs.len() != 1 || tabs[0]["id"] != *id {
            return Err(error);
        }
        self.run(&["workspace", "close", &workspace, "--force"]).await.map(|_| ())
    }

    async fn submit(&self, block: &str, text: &str) -> Result<()> {
        // cmux refuses to type over the user only for agents that it knows, so nothing else protects the prompt.
        let (screen, surface) = self.ready_surface(block).await?;
        if screen != Screen::Ready {
            bail!("the prompt is not empty, so nothing was typed");
        }
        // A pasted text stays as it is. In a typed one, cmux would turn a backslash and an n into Enter.
        self.run(&["send", "--surface", &surface.id, "--paste", "--", text]).await?;
        for _ in 0..ECHO_CHECKS {
            if typed(&self.read(&surface).await?).is_some_and(|typed| typed == without_spaces(text)) {
                return self.run(&["send-key", "--surface", &surface.id, "enter"]).await.map(|_| ());
            }
            tokio::time::sleep(ECHO_INTERVAL).await;
        }
        bail!("the prompt holds other text as well, so nothing was submitted")
    }

    async fn show(&self, block: &str) -> Result<Shown> {
        let surface = self.open_surface(block).await?;
        let output = Command::new("/usr/bin/open").args(["-a", "cmux"]).output().await?;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        self.select(&surface).await.map(|()| Shown::Front)
    }

    async fn rename(&self, place: &str, earlier: &str, name: &str) -> Result<()> {
        let workspace = id_of(place)?;
        let workspaces = self.workspaces().await?;
        let found = workspaces.iter().find(|one| one["id"] == workspace).context("cmux has no such workspace")?;
        if found["title"] == earlier {
            self.run(&["workspace", "rename", workspace, "--title", name]).await?;
        }
        for tab in tabs_of(found) {
            let (Some(id), Some(title)) = (tab["id"].as_str(), tab["title"].as_str()) else { continue };
            if let Some(title) = renamed(title, earlier, name) {
                self.name_tab(workspace, id, &title).await?;
            }
        }
        Ok(())
    }

    fn owns(&self, block: &str) -> bool {
        is_id(block)
    }

    async fn trouble(&self) -> Option<String> {
        let error = format!("{:#}", self.run(&["ping"]).await.err()?);
        if error.contains("denied") || error.to_lowercase().contains("password") {
            return Some(format!(
                "cmux が外からの操作を断った。cmux の設定で automation.socketControlMode を password にし、パスワードを保存してください（{error}）"
            ));
        }
        Some(format!("cmux から返事が無い。cmux を開いているか確かめてください（{error}）"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::rex::tests::{calls, write_program};

    pub(crate) const BLOCK: &str = "cmux:00000000-0000-0000-0000-000000000001";
    const IDLE: &str =
        "Done.\n────────────────────────\n❯ \n────────────────────────\n  ⏸ manual mode on · ← 1 agent\n";

    /// A `cmux` that notes how it was called and runs the script.
    pub(crate) fn fake_cmux(script: &str) -> (tempfile::TempDir, Cmux) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cmux");
        let text = format!(
            r#"#!/bin/sh
D='{}'
echo "$*" >> "$D/calls"
[ -n "$CMUX_SURFACE_ID$CMUX_WORKSPACE_ID" ] && echo leaked >> "$D/calls"
[ "$1" = events ] && {{ printf '{{"boot_id":"%s"}}\n' "$(cat "$D/run" 2>/dev/null || echo run-1)"; exit; }}
ID=$3
missing() {{ echo "Error: not_found: Surface not found" >&2; exit 1; }}
state() {{ printf '{{"surface_id":"%s","workspace_id":"00000000-0000-0000-0000-0000000000a1","state":"%s"}}' "$(printf %s "$ID" | sed 's/.*surface_id":"\([^"]*\).*/\1/')" "$1"; }}
for last; do [ "$before" = --command ] && command=$last; before=$last; done
# Stands for a shell in the new tab that runs the command.
run_in() {{ CMUX_WORKSPACE_ID=$1 CMUX_SURFACE_ID=$2 sh -c "$command" >&2; }}
{script}
"#,
            directory.path().display()
        );
        write_program(&path, &text);
        (directory, Cmux::new(path))
    }

    /// The tab is open and shows this. What is pasted goes to its prompt.
    fn showing(shown: &str, state: &str) -> (tempfile::TempDir, Cmux) {
        let script = format!(
            r#"case "$1 $2" in
"rpc surface.input_state") state {state} ;;
"rpc surface.read_text") cat "$D/answer" ;;
"send --surface") printf %s "$6" >> "$D/typed"; python3 -I "$D/type.py" "$D" "$6" ;;
esac"#
        );
        let (directory, cmux) = fake_cmux(&script);
        std::fs::write(directory.path().join("answer"), json!({"text": shown}).to_string()).unwrap();
        let program = "import json,sys\npath=sys.argv[1]+'/answer'\nshown=json.load(open(path))['text']\njson.dump({'text':shown.replace('❯ ','❯ '+sys.argv[2],1)},open(path,'w'))\n";
        std::fs::write(directory.path().join("type.py"), program).unwrap();
        (directory, cmux)
    }

    #[tokio::test]
    async fn screen_is_ready_only_when_cmux_and_the_screen_say_so() {
        let suggested = IDLE.replace("❯ ", "❯ Run the tests");
        let busy = IDLE.replace("← 1 agent", "esc to interrupt");
        let shell = IDLE.replace("❯ ", "! ls");
        let menu = "Do you want to proceed?\n❯ 1. Yes\n  2. No\n";
        for (shown, state, expected) in [
            (IDLE, "empty", Screen::Ready),
            (&suggested, "empty", Screen::Ready),
            (&suggested, "draft", Screen::Other),
            (IDLE, "unknown", Screen::Other),
            (IDLE, "dialog", Screen::Other),
            (&shell, "empty", Screen::Other),
            (&busy, "empty", Screen::Busy),
            (menu, "empty", Screen::Other),
            ("", "empty", Screen::Other),
        ] {
            let (_directory, cmux) = showing(shown, state);
            assert_eq!(cmux.screen(BLOCK).await.unwrap(), expected, "{shown} {state}");
        }
        assert_eq!(showing(IDLE, "empty").1.mode(BLOCK).await.unwrap().as_deref(), Some("default"));
    }

    #[tokio::test]
    async fn submit_pastes_reads_back_and_then_presses_enter() {
        let (directory, cmux) = showing(IDLE, "empty");
        cmux.submit(BLOCK, "read \\n the news").await.unwrap();
        let calls = calls(&directory);
        assert!(calls.contains("send --surface 00000000-0000-0000-0000-000000000001 --paste -- "));
        assert_eq!(std::fs::read_to_string(directory.path().join("typed")).unwrap(), "read \\n the news");
        assert!(calls.trim_end().ends_with("send-key --surface 00000000-0000-0000-0000-000000000001 enter"));
        // It would type into a dialog as well.
        assert!(!calls.contains("--force"));
    }

    #[tokio::test]
    async fn submit_types_nothing_while_the_user_writes_or_a_prompt_is_open() {
        for state in ["draft", "dialog", "unknown"] {
            let (directory, cmux) = showing(IDLE, state);
            assert!(cmux.submit(BLOCK, "hello").await.is_err());
            assert!(!calls(&directory).contains("send"), "{state}");
        }
    }

    /// cmux sends keys to a dialog only when it is told to.
    #[tokio::test]
    async fn escape_goes_to_an_open_dialog() {
        let (directory, cmux) = showing("Do you want to proceed?\n❯ 1. Yes\n", "dialog");
        assert!(cmux.text(BLOCK).await.unwrap().contains("❯ 1. Yes"));
        cmux.press_escape(BLOCK).await.unwrap();
        let calls = calls(&directory);
        let sent: Vec<&str> = calls.lines().filter(|call| call.starts_with("send")).collect();
        assert_eq!(sent, ["send-key --surface 00000000-0000-0000-0000-000000000001 --force escape"]);
    }

    #[tokio::test]
    async fn submit_does_not_press_enter_when_the_user_typed_meanwhile() {
        let (directory, cmux) = showing(IDLE, "empty");
        let path = directory.path().join("type.py");
        let program = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, program.replace("'❯ '+", "'❯ x'+")).unwrap();
        assert!(cmux.submit(BLOCK, "hello").await.is_err());
        assert!(!calls(&directory).contains("send-key"));
    }

    #[tokio::test]
    async fn tab_is_gone_only_when_the_same_run_of_cmux_had_it_open() {
        let (directory, cmux) = fake_cmux(
            r#"[ "$2" = system.tree ] && { cat "$D/tree"; exit; }; [ -e "$D/closed" ] && missing; state empty"#,
        );
        let set = |name: &str, text: &str| std::fs::write(directory.path().join(name), text).unwrap();
        assert_eq!(cmux.presence(BLOCK).await.unwrap(), Presence::Open);
        set("closed", "");
        // For example in another window.
        let tree = |tab: &str| {
            format!(
                r#"{{"windows":[{{"workspaces":[]}},{{"workspaces":[{{"panes":[{{"surfaces":[{{"id":"{tab}"}}]}}]}}]}}]}}"#
            )
        };
        set("tree", &tree("00000000-0000-0000-0000-000000000001"));
        assert_eq!(cmux.presence(BLOCK).await.unwrap(), Presence::Unknown, "cmux still lists it");
        assert!(cmux.close(BLOCK).await.is_err());
        set("tree", "{}");
        assert!(cmux.presence(BLOCK).await.is_err());
        set("tree", &tree("another"));
        assert_eq!(cmux.presence(BLOCK).await.unwrap(), Presence::Gone);
        assert_eq!(cmux.find(BLOCK).await.unwrap(), None);
        assert_eq!(
            cmux.presence("cmux:00000000-0000-0000-0000-000000000002").await.unwrap(),
            Presence::Unknown,
            "never seen"
        );
        assert!(cmux.close("cmux:00000000-0000-0000-0000-000000000002").await.is_err());
        set("run", "run-2");
        assert_eq!(cmux.presence(BLOCK).await.unwrap(), Presence::Unknown, "cmux has restarted");
    }

    #[tokio::test]
    async fn no_call_can_end_up_in_the_tab_that_the_user_has_open() {
        let (directory, cmux) =
            fake_cmux(r#"echo '{"surface_id":"another","workspace_id":"another","state":"empty"}'"#);
        for bad in ["cmux:", "cmux:none", "cmux:1", "cmux:surface:1", "cmux:00000000-0000-0000-0000-00000000000g"] {
            assert!(cmux.submit(bad, "hello").await.is_err() && cmux.close(bad).await.is_err(), "{bad}");
            assert!(cmux.find(bad).await.is_err() && cmux.has_place(bad).await.is_err(), "{bad}");
        }
        assert_eq!(calls(&directory), "");
        assert!(cmux.submit(BLOCK, "hello").await.is_err() && cmux.close(BLOCK).await.is_err());
        assert!(!calls(&directory).contains("send") && !calls(&directory).contains("close"));
    }

    #[tokio::test]
    async fn cmux_that_does_not_answer_says_nothing_about_a_tab() {
        for (failure, expected) in [
            ("Error: Socket not found at /tmp/x", "返事が無い"),
            ("Error: Access denied", "socketControlMode"),
            ("Error: Password required", "socketControlMode"),
        ] {
            let (directory, cmux) = fake_cmux("");
            let text = format!("#!/bin/sh\necho '{failure}' >&2\nexit 1\n");
            write_program(&directory.path().join("cmux"), &text);
            assert!(cmux.presence(BLOCK).await.is_err());
            assert!(cmux.find(BLOCK).await.is_err() && cmux.close(BLOCK).await.is_err());
            assert!(cmux.trouble().await.unwrap().contains(expected), "{failure}");
        }
        assert_eq!(fake_cmux("echo PONG").1.trouble().await, None);
    }

    const RUNNING: &str = r#"case "$1 $2" in
"workspace create" | "new-surface --workspace" | "new-split down") run_in 00000000-0000-0000-0000-0000000000a1 00000000-0000-0000-0000-000000000009 ;;
"rpc surface.input_state") state empty ;;
"rpc surface.action") exit 1 ;;
esac"#;

    #[tokio::test]
    async fn open_never_takes_the_focus_and_keeps_the_agent_from_cmux() {
        let (directory, cmux) = fake_cmux(RUNNING);
        let out = directory.path().join("out");
        let command =
            ["sh", "-c", "echo $A $CMUX_CLAUDE_HOOKS_DISABLED $CMUX_SURFACE_ID > \"$0\"", out.to_str().unwrap()];
        let command = command.map(str::to_string);
        let environment = [("A", "1".to_string())];
        for (place, expected) in [
            (Place::New("Project"), "workspace create --name Project --focus false --command exec /bin/sh '"),
            (
                Place::Existing("cmux:00000000-0000-0000-0000-0000000000a1"),
                "new-surface --workspace 00000000-0000-0000-0000-0000000000a1 --focus false --command exec /bin/sh '",
            ),
        ] {
            let tab = Tab {
                label: "名前",
                cwd: directory.path(),
                place,
                workspace: None,
                environment: &environment,
                command: &command,
            };
            let opened = cmux.open(&tab).await.unwrap();
            assert_eq!(
                opened,
                Opened {
                    block: "cmux:00000000-0000-0000-0000-000000000009".into(),
                    place: "cmux:00000000-0000-0000-0000-0000000000a1".into()
                }
            );
            assert_eq!(std::fs::read_to_string(&out).unwrap(), "1 1 00000000-0000-0000-0000-000000000009\n");
            assert!(calls(&directory).contains(expected), "{}", calls(&directory));
        }
        cmux.split(BLOCK, directory.path(), &[], &command).await.unwrap();
        let calls = calls(&directory);
        assert!(calls.contains("new-split down --workspace 00000000-0000-0000-0000-0000000000a1 --surface 00000000-0000-0000-0000-000000000001 --focus false --command"));
        assert!(!calls.contains("focus-panel") && !calls.contains("select") && !calls.contains("leaked"));
    }

    #[tokio::test]
    async fn last_tab_goes_with_its_workspace_but_not_with_a_tab_of_the_user() {
        let script = r#"case "$1 $2" in
"rpc surface.input_state") state empty ;;
"rpc surface.list") cat "$D/tabs" ;;
"close-surface --workspace") echo "Error: invalid_state: Cannot close the last surface" >&2; exit 1 ;;
esac"#;
        let (directory, cmux) = fake_cmux(script);
        let tabs = directory.path().join("tabs");
        std::fs::write(&tabs, r#"{"surfaces":[{"id":"00000000-0000-0000-0000-000000000001"},{"id":"00000000-0000-0000-0000-000000000002"}]}"#).unwrap();
        assert!(cmux.close(BLOCK).await.is_err());
        assert!(!calls(&directory).contains("workspace close"));
        std::fs::write(&tabs, r#"{"surfaces":[{"id":"00000000-0000-0000-0000-000000000001"}]}"#).unwrap();
        cmux.close(BLOCK).await.unwrap();
        assert!(calls(&directory).ends_with("workspace close 00000000-0000-0000-0000-0000000000a1 --force\n"));
    }

    /// The user may start to type while hanabotti reads the screen.
    #[tokio::test]
    async fn what_cmux_says_after_the_screen_was_read_counts() {
        let script = r#"case "$1 $2" in
"rpc surface.input_state") [ -e "$D/read" ] && state draft || state empty ;;
"rpc surface.read_text") touch "$D/read"; cat "$D/answer" ;;
esac"#;
        let (directory, cmux) = fake_cmux(script);
        std::fs::write(directory.path().join("answer"), json!({"text": IDLE}).to_string()).unwrap();
        assert!(cmux.submit(BLOCK, "hello").await.is_err());
        assert!(!calls(&directory).contains("send"));
    }

    #[tokio::test]
    async fn select_shows_the_tab_in_its_workspace() {
        let (directory, cmux) = fake_cmux("state empty");
        let surface = cmux.open_surface(BLOCK).await.unwrap();
        cmux.select(&surface).await.unwrap();
        let (tab, space) = ("00000000-0000-0000-0000-000000000001", "00000000-0000-0000-0000-0000000000a1");
        let expected = format!("workspace select {space}\nfocus-panel --workspace {space} --panel {tab}\n");
        assert!(calls(&directory).ends_with(&expected));
    }

    #[tokio::test]
    async fn only_names_from_hanabotti_change() {
        let script = r#"case "$1 $2" in
"rpc system.tree") echo '{"windows":[{"workspaces":[{"id":"00000000-0000-0000-0000-0000000000a2","title":"Old","panes":[]}]},{"workspaces":[{"id":"00000000-0000-0000-0000-0000000000a1","title":"Old","panes":[{"surfaces":[{"id":"a","title":"Old"}]},{"surfaces":[{"id":"b","title":"実装: Old"},{"id":"c","title":"mine"}]}]}]}]}' ;;
"rpc surface.action") echo '{}' ;;
esac"#;
        let (directory, cmux) = fake_cmux(script);
        cmux.rename("cmux:00000000-0000-0000-0000-0000000000a1", "Old", "New").await.unwrap();
        let calls = calls(&directory);
        assert!(
            calls.contains("workspace rename 00000000-0000-0000-0000-0000000000a1 --title New\n")
                && !calls.contains("00000000-0000-0000-0000-0000000000a2")
        );
        assert_eq!(calls.matches("surface.action").count(), 2);
        assert!(calls.contains(r#""surface_id":"b","title":"実装: New""#));
    }

    async fn until(what: &str, cmux: &Cmux, block: &str, expected: Screen) {
        let mut last = None;
        for _ in 0..160 {
            last = cmux.screen(block).await.ok();
            if last == Some(expected) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let surface = cmux.open_surface(block).await.unwrap();
        panic!("{what}: {last:?}\n{}", cmux.read(&surface).await.unwrap());
    }

    /// Goes through what the service does with an agent, in a workspace of its own that never comes to the front.
    /// `HANABOTTI_TEST_CWD` is a folder that Claude Code trusts.
    #[tokio::test]
    #[ignore = "needs cmux and Claude Code"]
    async fn agent_works_in_a_real_cmux() {
        let cwd = PathBuf::from(std::env::var("HANABOTTI_TEST_CWD").unwrap());
        let conversation = std::env::var("HANABOTTI_TEST_CONVERSATION").unwrap();
        let cmux = Cmux::new("/Applications/cmux.app/Contents/Resources/bin/cmux".into());
        assert_eq!(cmux.trouble().await, None);
        let directory = tempfile::tempdir().unwrap();
        let (made, pid) = (directory.path().join("made"), directory.path().join("pid"));
        // The hooks of the user must not write to the usual database.
        let environment = [("HANABOTTI_DB", directory.path().join("t.db").display().to_string())];
        let claude = "exec claude --model haiku --permission-mode default";
        let shell = |line: String| ["sh".to_string(), "-c".to_string(), line];

        let first = shell(format!("echo $$ > {}; {claude} --session-id {conversation}", pid.display()));
        let place = Place::New("hanabotti trial");
        let tab = Tab {
            label: "hanabotti trial",
            cwd: &cwd,
            place,
            workspace: None,
            environment: &environment,
            command: &first,
        };
        let Opened { block: old, place } = cmux.open(&tab).await.unwrap();
        eprintln!("opened {old} in {place}");
        until("start", &cmux, &old, Screen::Ready).await;
        assert_eq!(cmux.mode(&old).await.unwrap().as_deref(), Some("default"));
        assert!(
            cmux.has_place(&place).await.unwrap()
                && !cmux.has_place("cmux:00000000-0000-0000-0000-000000000000").await.unwrap()
        );
        let surface = cmux.open_surface(&old).await.unwrap();
        let is_known_to_cmux = async |surface: &Surface| {
            let resume = cmux.call("surface.resume.get", json!({"surface_id": surface.id})).await.unwrap();
            assert!(resume.get("restore_record").is_some());
            !resume["restore_record"].is_null()
        };
        assert!(!is_known_to_cmux(&surface).await, "cmux would start it again");
        cmux.rename(&place, "hanabotti trial", "hanabotti trial 2").await.unwrap();
        assert_eq!(cmux.tabs_in(&surface.workspace).await.unwrap()[0]["title"], "hanabotti trial 2");

        // The user is writing.
        let key = async |key: &str| cmux.run(&["send-key", "--surface", &surface.id, key]).await.unwrap();
        for draft in ["half a sentence", "書きかけの文", "/he", "!ls"] {
            cmux.run(&["send", "--surface", &surface.id, "--", draft]).await.unwrap();
            until(draft, &cmux, &old, Screen::Other).await;
            // The screen may need a moment to settle.
            tokio::time::sleep(Duration::from_millis(500)).await;
            let before = typed(&cmux.read(&surface).await.unwrap());
            assert_eq!(cmux.screen(&old).await.unwrap(), Screen::Other, "{draft}");
            assert!(cmux.submit(&old, "hanabotti: news").await.is_err());
            assert_eq!(typed(&cmux.read(&surface).await.unwrap()), before);
            for name in ["ctrl+u", "backspace", "ctrl+u"] {
                key(name).await;
            }
            until("cleared", &cmux, &old, Screen::Ready).await;
        }
        eprintln!("left drafts alone");

        // Claude Code asks for permission.
        let request =
            format!("Run exactly this Bash command and nothing else: python3 -c 'print(173)' > {}", made.display());
        cmux.submit(&old, &request).await.unwrap();
        until("permission", &cmux, &old, Screen::Other).await;
        // A sign above the question blinks.
        let question = async || {
            let shown = cmux.read(&surface).await.unwrap();
            shown.split_once("Do you want").map(|(_, question)| question.to_string()).expect("a question")
        };
        let before = question().await;
        assert!(cmux.submit(&old, "hanabotti: news").await.is_err());
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(question().await, before);
        assert!(!made.exists());
        eprintln!("left a permission prompt alone");
        cmux.run(&["send-key", "--surface", &surface.id, "--force", "escape"]).await.unwrap();
        until("refused", &cmux, &old, Screen::Ready).await;
        assert!(!is_known_to_cmux(&surface).await, "cmux would start it again");

        // A restart: the new half waits for the old process, and goes on with the conversation.
        let pid = std::fs::read_to_string(&pid).unwrap().trim().to_string();
        let second =
            shell(format!("while kill -0 {pid}; do sleep 0.2; done 2>/dev/null; {claude} --resume {conversation}"));
        let known = cmux.seen.lock().unwrap().clone();
        cmux.split(&old, &cwd, &environment, &second).await.unwrap();
        let new = cmux.seen.lock().unwrap().keys().find(|block| !known.contains_key(*block)).unwrap().clone();
        assert_eq!(cmux.presence(&new).await.unwrap(), Presence::Open);
        assert_eq!(cmux.screen(&old).await.unwrap(), Screen::Ready);
        cmux.close(&old).await.unwrap();
        assert_eq!(cmux.presence(&old).await.unwrap(), Presence::Gone);
        until("resumed", &cmux, &new, Screen::Ready).await;
        let shown = cmux.read(&cmux.open_surface(&new).await.unwrap()).await.unwrap();
        assert!(shown.contains("173"), "the conversation shows again");
        cmux.submit(&new, "Reply with the one word: pineapple").await.unwrap();
        eprintln!("went on in {new}");
        until("answered", &cmux, &new, Screen::Ready).await;
        assert!(!is_known_to_cmux(&cmux.open_surface(&new).await.unwrap()).await, "cmux would start it again");

        // A second tab joins, and the last one takes the workspace with it.
        let sleep = ["sleep".to_string(), "1000".to_string()];
        let tab = Tab {
            label: "b",
            cwd: &cwd,
            place: Place::Existing(&place),
            workspace: None,
            environment: &[],
            command: &sleep,
        };
        let other = cmux.open(&tab).await.unwrap();
        assert_eq!(other.place, place);
        for block in [&new, &other.block] {
            cmux.close(block).await.unwrap();
            cmux.close(block).await.unwrap();
            assert_eq!(cmux.presence(block).await.unwrap(), Presence::Gone);
        }
        assert!(!cmux.has_place(&place).await.unwrap());
    }
}
