//! Orca, as the terminal that holds the agents.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use tokio::process::Command;

use crate::github::Gh;
use crate::rex::{find_prompt, read_mode, without_spaces};
use crate::startup::{self, Program, quoted};
use crate::terminal::{Opened, Presence, Screen, Shown, Spot, Tab, Terminal};

mod first_tab;

pub(crate) use first_tab::FirstTab;
#[cfg(test)]
pub(crate) use first_tab::tests as first_tab_tests;

const TIMEOUT: Duration = Duration::from_secs(10);
/// Orca answers only when the tab is there.
const OPEN_TIMEOUT: Duration = Duration::from_secs(40);
/// Checking out a large repository takes long.
const CREATE_TIMEOUT: Duration = Duration::from_secs(600);
/// How often to look whether the typed text has appeared.
const ECHO_CHECKS: u32 = 10;
const ECHO_INTERVAL: Duration = Duration::from_millis(100);
/// Orca cuts a longer list, and then a tab that is missing in it may still be open.
const LIST_LIMIT: &str = "1000";

const PREFIX: &str = "orca:";
/// The workspace of a tab comes from its work, so there is nothing to group.
const PLACE: &str = "orca";

/// Whether a tab is one of Orca. Those of Rex begin with "block:".
pub fn is_block(block: &str) -> bool {
    block.starts_with(PREFIX)
}

pub fn is_place(place: &str) -> bool {
    place == PLACE
}

/// From the key that Orca gives to the programs in a tab. Unlike a handle, it survives a restart of Orca.
pub fn block_of(pane_key: &str) -> String {
    format!("{PREFIX}{pane_key}")
}

/// The last part of the key names the half of the tab, and no two halves share it.
fn leaf_of(block: &str) -> Result<&str> {
    let key = block.strip_prefix(PREFIX).and_then(|key| key.split_once(':'));
    key.map(|(_, leaf)| leaf).filter(|leaf| !leaf.is_empty()).with_context(|| format!("{block} is no tab of Orca"))
}

#[derive(Debug, Clone)]
pub struct Orca {
    path: PathBuf,
    /// Where the tabs without a workspace of their own open. The user has registered it, and the command goes from there
    /// to its own folder.
    folder: PathBuf,
    /// Tells the branch of a pull request, which Orca does not check out by its number.
    pub(crate) github: Gh,
    /// The run of Orca in which each tab was last seen open. Only that run knows whether the tab was closed: after a
    /// restart, a tab that Orca has not found again looks the same.
    seen: Arc<Mutex<HashMap<String, Seen>>>,
    system: first_tab::System,
}

#[derive(Debug, Clone)]
struct Seen {
    run: String,
    /// Stays the same within a run when the user moves the half to another tab, which may give it another key.
    pty: Option<String>,
}

struct Pane {
    handle: String,
    tab: String,
    is_connected: bool,
    /// Orca also calls one not connected whose state it does not know yet.
    has_exited: bool,
}

/// What Orca says about one half of a tab.
struct Look {
    run: String,
    pane: Option<Pane>,
    /// Whether a half that is not in the list cannot be anywhere else.
    is_complete: bool,
}

/// A command that Orca answered with an error.
#[derive(Debug)]
struct Refused {
    what: String,
    code: String,
    message: String,
    /// Asks Orca later what became of the same command.
    request: Option<String>,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "orca {} failed: {} {}", self.what, self.code, self.message)
    }
}

impl std::error::Error for Refused {}

/// A worktree that Orca shall make.
pub(crate) struct NewWorktree<'a> {
    /// The number that Orca gave to the repository.
    pub repo: &'a str,
    /// Of its folder and of its branch.
    pub name: &'a str,
    /// Where the branch begins. None leaves that to Orca.
    pub base: Option<&'a str>,
    /// Its files come from somebody who cannot write to the repository, so no setup script runs with them.
    pub is_from_fork: bool,
}

/// What became of the order to make one.
pub(crate) enum Creation {
    Made {
        path: PathBuf,
        /// Orca has opened a tab with a shell in it just now, and none that the user asked for in the repository.
        has_first_tab: bool,
    },
    /// It may still appear. The request asks Orca again, unless even that got lost.
    Unclear {
        request: Option<String>,
        reason: anyhow::Error,
    },
    NotMade(anyhow::Error),
}

/// Resolves links, because the user may have registered the same folder by another name.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn selector(path: &Path) -> Result<String> {
    Ok(format!("path:{}", path.to_str().context("the path is not UTF-8")?))
}

fn text(value: &Value, what: &str) -> Result<String> {
    value.as_str().map(str::to_string).with_context(|| format!("orca did not tell the {what}"))
}

impl Orca {
    pub fn new(path: PathBuf, folder: PathBuf, gh_path: PathBuf) -> Orca {
        let github = Gh { path: gh_path, can_write: false };
        Orca { path, folder, github, seen: Arc::default(), system: first_tab::System::default() }
    }

    async fn run_for(&self, limit: Duration, arguments: &[&str]) -> Result<Value> {
        let mut command = Command::new(&self.path);
        // In a tab of Orca, these would aim at another server or tie a new tab to this one.
        for (name, _) in std::env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("ORCA_")) {
            command.env_remove(name);
        }
        let output = command.args(arguments).arg("--json").stdin(Stdio::null()).kill_on_drop(true).output();
        let output = tokio::time::timeout(limit, output).await.context("orca took too long")?.context("run orca")?;
        let what = arguments[..2].join(" ");
        let answer: Value = serde_json::from_slice(&output.stdout)
            .with_context(|| format!("orca {what} failed: {}", String::from_utf8_lossy(&output.stderr).trim()))?;
        if answer["ok"] != true {
            let error = &answer["error"];
            let told = |key: &str| error[key].as_str().unwrap_or_default().to_string();
            let request = error["data"]["requestId"].as_str().map(str::to_string);
            bail!(Refused { what, code: told("code"), message: told("message"), request });
        }
        Ok(answer)
    }

    async fn run(&self, arguments: &[&str]) -> Result<Value> {
        self.run_for(TIMEOUT, arguments).await
    }

    /// The number of the repository or folder, and whether Orca did not know it before.
    pub(crate) async fn register(&self, folder: &Path, kind: &str) -> Result<(String, bool)> {
        let known = self.run(&["repo", "list"]).await?;
        let mut repos = known["result"]["repos"].as_array().context("orca listed no repositories")?.iter();
        let repo = repos.find(|repo| repo["path"].as_str().is_some_and(|path| real(Path::new(path)) == real(folder)));
        if let Some(repo) = repo {
            let id = text(&repo["id"], "number of the repository")?;
            if !repo["hiddenAt"].is_null() {
                self.run(&["repo", "unhide", "--repo", &format!("id:{id}")]).await?;
            }
            return Ok((id, false));
        }
        let path = folder.to_str().context("the path is not UTF-8")?;
        let added = self.run(&["repo", "add", "--path", path, "--kind", kind]).await?;
        Ok((text(&added["result"]["repo"]["id"], "number of the repository")?, true))
    }

    /// Changes whenever Orca starts.
    pub(crate) async fn run_id(&self) -> Result<String> {
        text(&self.run(&["repo", "list"]).await?["_meta"]["runtimeId"], "run")
    }

    /// `request` asks what became of an earlier order for the same one, and makes none.
    pub(crate) async fn create_worktree(&self, new: &NewWorktree<'_>, request: Option<&str>) -> Creation {
        let repo = format!("id:{}", new.repo);
        let mut arguments = vec!["worktree", "create", "--repo", &repo, "--name", new.name, "--branch", new.name];
        if let Some(base) = new.base {
            arguments.extend(["--base-branch", base]);
        }
        arguments.push("--no-parent");
        let mut request = request.map(str::to_string);
        let mut skips_setup = new.is_from_fork;
        let started = Instant::now();
        loop {
            let setup: &[&str] = if skips_setup { &["--setup", "skip"] } else { &[] };
            let earlier: Vec<&str> = request.iter().flat_map(|request| ["--retry-request", request.as_str()]).collect();
            let answer = self.run_for(CREATE_TIMEOUT, &[&arguments, setup, &earlier].concat()).await;
            let error = match answer {
                Ok(answer) => {
                    // An answer to an earlier order tells nothing about what happened in the tab since then.
                    let has_first_tab = request.is_none() && answer["result"]["defaultTabs"].is_null();
                    return match answer["result"]["worktree"]["path"].as_str() {
                        Some(path) => Creation::Made { path: PathBuf::from(path), has_first_tab },
                        None => {
                            Creation::Unclear { request, reason: anyhow!("orca did not tell where the worktree is") }
                        }
                    };
                }
                Err(error) => error,
            };
            let Some(refused) = error.downcast_ref::<Refused>() else {
                return Creation::Unclear { request, reason: error };
            };
            // The repository asks the user whether to run its setup, and nobody is there to answer. The agent sets up.
            if !skips_setup && refused.message.contains("Setup decision required") {
                skips_setup = true;
                continue;
            }
            match (&refused.request, refused.code.as_str()) {
                (Some(asked), "runtime_timeout") if started.elapsed() < CREATE_TIMEOUT => request = Some(asked.clone()),
                (Some(asked), _) => return Creation::Unclear { request: Some(asked.clone()), reason: error },
                (None, "runtime_timeout" | "runtime_unavailable") if request.is_some() => {
                    return Creation::Unclear { request, reason: error };
                }
                (None, _) => return Creation::NotMade(error),
            }
        }
    }

    /// Shows a worktree that Orca did not make. The others of the same repository appear with it, because Orca hides or
    /// shows them together.
    pub(crate) async fn reveal(&self, repo: &str, root: &Path) -> Result<()> {
        let repo = format!("id:{repo}");
        let listed = self.run(&["worktree", "list", "--repo", &repo, "--limit", LIST_LIMIT]).await?;
        let mut worktrees = listed["result"]["worktrees"].as_array().context("orca listed no worktrees")?.iter();
        if worktrees.any(|one| one["path"].as_str().is_some_and(|path| real(Path::new(path)) == real(root))) {
            return Ok(());
        }
        self.run(&["repo", "set", "--repo", &repo, "--external-worktree-visibility", "show"]).await.map(|_| ())
    }

    /// Gives the workspace this title, and returns the one that it has then. A name from the user stays, unless
    /// hanabotti has just made the workspace.
    pub(crate) async fn name_worktree(&self, root: &Path, title: &str, is_own: bool) -> Result<String> {
        let selector = selector(root)?;
        let shown = self.run(&["worktree", "show", "--worktree", &selector]).await?;
        let worktree = &shown["result"]["worktree"];
        if !is_own && worktree["displayNameMode"] != "automatic" {
            return text(&worktree["displayName"], "name of the workspace");
        }
        // In one word, because a title may begin like an option.
        let name = format!("--display-name={title}");
        self.run(&["worktree", "set", "--worktree", &selector, &name]).await?;
        Ok(title.to_string())
    }

    fn seen_in(&self, block: &str, run: &str) -> Option<Seen> {
        self.seen.lock().expect("no panics while locked").get(block).filter(|seen| seen.run == run).cloned()
    }

    fn note_seen(&self, block: &str, run: &str, pty: Option<&str>) {
        let seen = Seen { run: run.to_string(), pty: pty.map(str::to_string) };
        self.seen.lock().expect("no panics while locked").insert(block.to_string(), seen);
    }

    /// Handles change with each run of Orca, so every call looks the tab up again.
    async fn look(&self, block: &str) -> Result<Look> {
        let leaf = leaf_of(block)?;
        let answer = self.run(&["terminal", "list", "--limit", LIST_LIMIT]).await?;
        let list = &answer["result"];
        let rows = list["terminals"].as_array().context("orca listed no terminals")?;
        let run = text(&answer["_meta"]["runtimeId"], "run")?;
        let seen = self.seen_in(block, &run);
        let pty = seen.and_then(|seen| seen.pty);
        let is_seen = |row: &&Value| pty.as_ref().is_some_and(|pty| row["ptyId"] == *pty);
        let row = rows.iter().find(|row| row["leafId"] == leaf).or_else(|| rows.iter().find(is_seen));
        let pane = row.map(|row| {
            anyhow::Ok(Pane {
                handle: text(&row["handle"], "handle")?,
                tab: text(&row["tabId"], "tab")?,
                is_connected: row["connected"] == true,
                has_exited: row["verdict"] == "exited",
            })
        });
        let pane = pane.transpose()?;
        if pane.as_ref().is_some_and(|pane| pane.is_connected) {
            self.note_seen(block, &run, row.and_then(|row| row["ptyId"].as_str()));
        }
        let omitted = list["hostScope"]["omittedHostIds"].as_array();
        let is_complete = list["truncated"] == false && omitted.is_some_and(Vec::is_empty);
        Ok(Look { run, pane, is_complete })
    }

    async fn open_pane(&self, block: &str) -> Result<Pane> {
        let pane = self.look(block).await?.pane.filter(|pane| pane.is_connected);
        pane.context("Orca のタブが見つからない")
    }

    async fn read(&self, handle: &str) -> Result<Value> {
        let mut answer = self.run(&["terminal", "read", "--terminal", handle, "--screen"]).await?;
        let shown = answer["result"]["terminal"].take();
        // Without the screen, Orca returns old output, which may hold a prompt that is long gone.
        if shown["source"] != "screen" {
            bail!("orca could not read the screen");
        }
        Ok(shown)
    }

    async fn screen_of(&self, handle: &str) -> Result<Screen> {
        let shown = self.read(handle).await?;
        let screen = read_screen(&shown);
        if screen != Screen::Ready {
            return Ok(screen);
        }
        // Orca knows some prompts that look like nothing from here.
        let pane = self.run(&["terminal", "show", "--terminal", handle]).await?;
        let is_waiting_for_the_user = !pane["result"]["terminal"]["agentWait"].is_null();
        Ok(if is_waiting_for_the_user { Screen::Other } else { Screen::Ready })
    }

    /// Runs the command in a new tab or a half of one, and returns its block.
    async fn start(&self, arguments: &[&str], program: &Program<'_>) -> Result<String> {
        let open = async |line: &str| self.run_for(OPEN_TIMEOUT, &[arguments, &["--command", line]].concat()).await;
        let (key, answer) = startup::start("$ORCA_PANE_KEY", program, open).await?;
        let block = block_of(&key);
        if let Some(run) = answer.as_ref().and_then(|answer| answer["_meta"]["runtimeId"].as_str()) {
            self.note_seen(&block, run, None);
        }
        Ok(block)
    }
}

/// The text of the user is apart from the lines, and what Claude Code suggests is in them.
fn read_screen(shown: &Value) -> Screen {
    let lines = lines_of(shown);
    let lines: Vec<&str> = lines.lines().map(str::trim_end).collect();
    match find_prompt(&lines) {
        Ok(_) if draft_of(shown).is_empty() => Screen::Ready,
        Ok(_) => Screen::Other,
        Err(screen) => screen,
    }
}

fn lines_of(shown: &Value) -> String {
    let lines = shown["tail"].as_array().into_iter().flatten().filter_map(Value::as_str);
    lines.collect::<Vec<_>>().join("\n")
}

/// Without spaces, because a narrow tab wraps the text.
fn draft_of(shown: &Value) -> String {
    without_spaces(shown["draft"].as_str().unwrap_or_default())
}

impl Terminal for Orca {
    async fn open(&self, tab: &Tab<'_>) -> Result<Opened> {
        let workspace = selector(tab.workspace.unwrap_or(&self.folder))?;
        let arguments = ["terminal", "create", "--worktree", &workspace, "--title", tab.label];
        let program = Program { cwd: tab.cwd, environment: tab.environment, command: tab.command };
        let block = self.start(&arguments, &program).await?;
        Ok(Opened { block, place: PLACE.to_string() })
    }

    async fn presence(&self, block: &str) -> Result<Presence> {
        let look = self.look(block).await?;
        if look.pane.as_ref().is_some_and(|pane| pane.is_connected) {
            return Ok(Presence::Open);
        }
        let was_open = self.seen_in(block, &look.run).is_some();
        let is_gone = was_open && look.pane.map_or(look.is_complete, |pane| pane.has_exited);
        Ok(if is_gone { Presence::Gone } else { Presence::Unknown })
    }

    async fn find(&self, block: &str) -> Result<Option<Spot>> {
        let pane = self.look(block).await?.pane.filter(|pane| pane.is_connected);
        Ok(pane.map(|pane| Spot { place: PLACE.to_string(), window: pane.tab }))
    }

    async fn has_place(&self, place: &str) -> Result<bool> {
        Ok(is_place(place))
    }

    async fn screen(&self, block: &str) -> Result<Screen> {
        let pane = self.open_pane(block).await?;
        self.screen_of(&pane.handle).await
    }

    async fn text(&self, block: &str) -> Result<String> {
        let pane = self.open_pane(block).await?;
        Ok(lines_of(&self.read(&pane.handle).await?))
    }

    async fn press_escape(&self, block: &str) -> Result<()> {
        let pane = self.open_pane(block).await?;
        self.run(&["terminal", "send", "--terminal", &pane.handle, "--text", "\x1b"]).await.map(|_| ())
    }

    async fn mode(&self, block: &str) -> Result<Option<String>> {
        let pane = self.open_pane(block).await?;
        Ok(read_mode(&lines_of(&self.read(&pane.handle).await?)).map(str::to_string))
    }

    async fn split(&self, block: &str, cwd: &Path, environment: &[(&str, String)], command: &[String]) -> Result<()> {
        let pane = self.open_pane(block).await?;
        // Below, because the agent above would wrap its lines in half the width.
        let arguments = ["terminal", "split", "--terminal", &pane.handle, "--direction", "horizontal"];
        self.start(&arguments, &Program { cwd, environment, command }).await.map(|_| ())
    }

    async fn close(&self, block: &str) -> Result<()> {
        let look = self.look(block).await?;
        if let Some(pane) = look.pane.filter(|pane| pane.is_connected) {
            return self.run(&["terminal", "close", "--terminal", &pane.handle]).await.map(|_| ());
        }
        match self.presence(block).await? {
            Presence::Gone => Ok(()),
            _ => bail!("orca does not know whether the tab is closed"),
        }
    }

    /// Never lets Orca submit the text by itself, because it adds it to what the user has typed.
    async fn submit(&self, block: &str, text: &str) -> Result<()> {
        let Pane { handle, .. } = self.open_pane(block).await?;
        if self.screen_of(&handle).await? != Screen::Ready {
            bail!("the prompt is not empty, so nothing was typed");
        }
        self.run(&["terminal", "send", "--terminal", &handle, "--text", text]).await?;
        for _ in 0..ECHO_CHECKS {
            if draft_of(&self.read(&handle).await?) == without_spaces(text) {
                return self.run(&["terminal", "send", "--terminal", &handle, "--text", "\r"]).await.map(|_| ());
            }
            tokio::time::sleep(ECHO_INTERVAL).await;
        }
        bail!("the prompt holds other text as well, so nothing was submitted")
    }

    async fn show(&self, block: &str) -> Result<Shown> {
        let pane = self.open_pane(block).await?;
        let output = Command::new("/usr/bin/open").args(["-a", "Orca"]).output().await?;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        let answer = self.run(&["terminal", "switch", "--terminal", &pane.handle]).await?;
        if answer["result"]["focus"]["navigated"] != true {
            bail!("Orca がタブを切り替えたと答えなかった。Orca の画面で確かめてください");
        }
        Ok(Shown::Front)
    }

    async fn rename(&self, _place: &str, _earlier: &str, _name: &str) -> Result<()> {
        // Claude Code changes the title as well, so nobody can tell whether the one that shows is from the user.
        bail!("an open tab keeps its title, because Orca does not tell who gave it")
    }

    fn workspaces(&self) -> Option<&Orca> {
        Some(self)
    }

    async fn trouble(&self) -> Option<String> {
        let folder = self.folder.display();
        let answer = match self.run(&["repo", "list"]).await {
            Ok(answer) => answer,
            Err(error) => {
                return Some(format!("Orca から返事が無い。Orca を開いているか確かめてください（{error:#}）"));
            }
        };
        let repos = answer["result"]["repos"].as_array().into_iter().flatten();
        let is_registered =
            repos.filter_map(|repo| repo["path"].as_str()).any(|path| real(Path::new(path)) == real(&self.folder));
        (!is_registered).then(|| {
            let command = format!("orca repo add --path {} --kind folder", quoted(&folder.to_string()));
            format!("Orca にフォルダが登録されていないので、エージェントを開けない。ターミナルで「{command}」を実行してください")
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::rex::tests::{calls, write_program};
    use crate::terminal::Place;

    impl Orca {
        /// The tabs of a worktree.
        pub(crate) async fn leaves_in(&self, root: &Path) -> Result<Vec<String>> {
            let answer = self.run(&["terminal", "list", "--worktree", &selector(root)?]).await?;
            let rows = answer["result"]["terminals"].as_array().context("orca listed no terminals")?;
            rows.iter().map(|row| text(&row["leafId"], "tab")).collect()
        }
    }

    pub(crate) const BLOCK: &str = "orca:tab-1:leaf-1";
    const IDLE: &str = r#"["Done.","────────────────────────","❯ ","────────────────────────","  ? for shortcuts"]"#;

    /// An `orca` that notes how it was called and runs the script. `ROW` is a list with the tab, `NO_ROW` one without.
    pub(crate) fn fake_orca(script: &str) -> (tempfile::TempDir, Orca) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("orca");
        let text = format!(
            r#"#!/bin/sh
D='{}'
echo "$*" >> "$D/calls"
[ -n "$ORCA_PANE_KEY$ORCA_ENVIRONMENT" ] && echo leaked >> "$D/calls"
RUN=$(cat "$D/run" 2>/dev/null || echo run-1)
ok() {{ printf '{{"ok":true,"result":%s,"_meta":{{"runtimeId":"%s"}}}}' "$1" "$RUN"; }}
row() {{ printf '{{"handle":"term-1","ptyId":"pty-1","tabId":"%s","leafId":"%s","connected":%s,"verdict":"%s"}}' "$1" "$2" "$3" "${{4:-live}}"; }}
for last; do [ "$before" = --command ] && command=$last; before=$last; done
# Stands for a shell in the new tab that runs the command.
run_in() {{ ORCA_PANE_KEY=$1 sh -c "$command" >&2; }}
# Like that, but without the agent.
claim() {{ file=${{command#*\'}}; file=${{file%\'}}; rm "$file" && printf %s "$1" > "${{file%run}}tab"; }}
list() {{ ok "{{\"terminals\":[$1],\"truncated\":${{2:-false}},\"hostScope\":{{\"omittedHostIds\":[]}}}}"; }}
{script}
"#,
            directory.path().display()
        );
        write_program(&path, &text);
        let folder = directory.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let gh = directory.path().join("gh");
        (directory, Orca::new(path, folder, gh))
    }

    /// The tab is open and shows these lines. What is typed goes to its draft.
    fn showing(lines: &str, draft: &str, wait: &str) -> (tempfile::TempDir, Orca) {
        let script = format!(
            r#"case "$2" in
list) list "$(row tab-1 leaf-1 true)" ;;
show) ok '{{"terminal":{{"agentWait":{wait}}}}}' ;;
send) [ "$6" = "$(printf '\r')" ] && echo entered >> "$D/calls" || printf %s "$6" >> "$D/typed"; ok '{{}}' ;;
read) ok "{{\"terminal\":{{\"source\":\"screen\",\"draft\":\"{draft}$(cat "$D/typed" 2>/dev/null)\",\"tail\":$(cat "$D/lines")}}}}" ;;
esac"#
        );
        let (directory, orca) = fake_orca(&script);
        std::fs::write(directory.path().join("lines"), lines).unwrap();
        (directory, orca)
    }

    fn typed(directory: &tempfile::TempDir) -> Option<String> {
        std::fs::read_to_string(directory.path().join("typed")).ok()
    }

    #[tokio::test]
    async fn screen_is_ready_only_when_nothing_is_typed_or_asked() {
        let suggested = IDLE.replace("❯ ", "❯ Run the tests");
        let busy = IDLE.replace("? for shortcuts", "esc to interrupt");
        let menu = r#"["Do you want to proceed?","❯ 1. Yes","  2. No"]"#;
        for (lines, draft, wait, expected) in [
            (IDLE, "", "null", Screen::Ready),
            (&suggested, "", "null", Screen::Ready),
            (IDLE, "half a sentence", "null", Screen::Other),
            (IDLE, "", r#"{"kind":"permission"}"#, Screen::Other),
            (&busy, "", "null", Screen::Busy),
            (menu, "", "null", Screen::Other),
            ("[]", "", "null", Screen::Other),
        ] {
            let (_directory, orca) = showing(lines, draft, wait);
            assert_eq!(orca.screen(BLOCK).await.unwrap(), expected, "{lines} {draft} {wait}");
        }
    }

    #[tokio::test]
    async fn output_that_is_not_the_screen_says_nothing() {
        let script = format!(
            r#"case "$2" in
list) list "$(row tab-1 leaf-1 true)" ;;
read) ok '{{"terminal":{{"source":"screen-unavailable","tail":{IDLE}}}}}' ;;
esac"#
        );
        let (directory, orca) = fake_orca(&script);
        assert!(orca.screen(BLOCK).await.is_err());
        assert!(orca.mode(BLOCK).await.is_err());
        assert!(orca.submit(BLOCK, "hello").await.is_err());
        assert!(!calls(&directory).contains("send"));
    }

    #[tokio::test]
    async fn mode_comes_from_the_screen() {
        let auto = IDLE.replace("? for shortcuts", "⏵⏵ auto mode on (shift+tab to cycle)");
        assert_eq!(showing(&auto, "", "null").1.mode(BLOCK).await.unwrap().as_deref(), Some("auto"));
        assert_eq!(showing(IDLE, "", "null").1.mode(BLOCK).await.unwrap(), None);
    }

    #[tokio::test]
    async fn submit_types_reads_back_and_then_presses_enter() {
        let (directory, orca) = showing(IDLE, "", "null");
        orca.submit(BLOCK, "read the news").await.unwrap();
        assert_eq!(typed(&directory).as_deref(), Some("read the news"));
        let calls = calls(&directory);
        assert!(calls.contains("entered"));
        assert!(!calls.contains("--enter") && !calls.contains("orchestration"));
    }

    #[tokio::test]
    async fn submit_types_nothing_while_the_user_writes_or_a_prompt_is_open() {
        for (draft, wait) in [("half", "null"), ("", r#"{"kind":"permission"}"#)] {
            let (directory, orca) = showing(IDLE, draft, wait);
            assert!(orca.submit(BLOCK, "hello").await.is_err());
            assert!(!calls(&directory).contains("send"));
        }
    }

    #[tokio::test]
    async fn escape_is_sent_alone() {
        let (directory, orca) = showing(r#"["Do you want to proceed?","❯ 1. Yes"]"#, "", "null");
        assert!(orca.text(BLOCK).await.unwrap().contains("❯ 1. Yes"));
        orca.press_escape(BLOCK).await.unwrap();
        assert_eq!(typed(&directory).as_deref(), Some("\x1b"));
        assert!(!calls(&directory).contains("enter"));
    }

    #[tokio::test]
    async fn submit_does_not_press_enter_when_the_user_typed_meanwhile() {
        let (directory, orca) = showing(IDLE, "", "null");
        let path = directory.path().join("orca");
        let text = std::fs::read_to_string(&path).unwrap();
        // The letters of the user arrive together with the text.
        write_program(&path, &text.replace("printf %s \"$6\"", "printf 'x%s' \"$6\""));
        assert!(orca.submit(BLOCK, "hello").await.is_err());
        assert!(!calls(&directory).contains("entered"));
    }

    /// The service that asks first, and the list that Orca gives then and later.
    async fn presence_after(first: &str, then: &str, run: &str) -> Presence {
        let script = r#"[ -e "$D/later" ] && . "$D/later" || . "$D/first""#;
        let (directory, orca) = fake_orca(script);
        std::fs::write(directory.path().join("first"), first).unwrap();
        orca.presence(BLOCK).await.unwrap();
        std::fs::write(directory.path().join("run"), run).unwrap();
        std::fs::write(directory.path().join("later"), then).unwrap();
        orca.presence(BLOCK).await.unwrap()
    }

    #[tokio::test]
    async fn tab_is_gone_only_when_the_same_run_of_orca_had_it_open() {
        let open = "list \"$(row tab-1 leaf-1 true)\"";
        let ended = "list \"$(row tab-1 leaf-1 false exited)\"";
        let unsure = "list \"$(row tab-1 leaf-1 false unverifiable)\"";
        assert_eq!(presence_after(open, unsure, "run-1").await, Presence::Unknown, "Orca looks for it");
        assert_eq!(presence_after(open, open, "run-1").await, Presence::Open);
        assert_eq!(presence_after(open, "list ''", "run-1").await, Presence::Gone);
        assert_eq!(presence_after(open, ended, "run-1").await, Presence::Gone);
        assert_eq!(presence_after(open, "list '' true", "run-1").await, Presence::Unknown, "a list that was cut");
        assert_eq!(presence_after(open, "list ''", "run-2").await, Presence::Unknown, "Orca has restarted");
        assert_eq!(presence_after(open, ended, "run-2").await, Presence::Unknown, "Orca has restarted");
        assert_eq!(presence_after("list ''", "list ''", "run-1").await, Presence::Unknown, "never seen");
    }

    #[tokio::test]
    async fn half_that_moved_to_another_tab_is_still_open() {
        let moved = "list \"$(row tab-2 leaf-2 true)\"";
        assert_eq!(presence_after("list \"$(row tab-1 leaf-1 true)\"", moved, "run-1").await, Presence::Open);
    }

    #[tokio::test]
    async fn orca_that_is_closed_says_nothing_about_a_tab() {
        let failure =
            r#"echo '{"ok":false,"error":{"code":"runtime_unavailable","message":"Orca is not running"}}'; exit 1"#;
        let (_directory, orca) = fake_orca(failure);
        let error = orca.presence(BLOCK).await.unwrap_err();
        assert!(format!("{error:#}").contains("runtime_unavailable"));
        assert!(orca.find(BLOCK).await.is_err() && orca.close(BLOCK).await.is_err());
        assert!(orca.trouble().await.unwrap().contains("返事が無い"));
    }

    #[tokio::test]
    async fn close_ends_the_open_half_only() {
        let (directory, orca) = fake_orca(
            r#"case "$2" in list) [ -e "$D/closed" ] && list '' || list "$(row tab-1 leaf-1 true)" ;; close) touch "$D/closed"; ok '{}' ;; esac"#,
        );
        orca.close(BLOCK).await.unwrap();
        orca.close(BLOCK).await.unwrap();
        let calls = calls(&directory);
        assert_eq!(calls.matches("terminal close --terminal term-1 --json").count(), 1);
        assert!(!calls.contains("--tab") && !calls.contains("--all"));
    }

    const RUNNING: &str = r#"case "$2" in
create | split) run_in tab-9:leaf-9; ok '{}' ;;
list) list "$(row tab-1 leaf-1 true)" ;;
esac"#;

    /// The file that the shell of the new tab was to run.
    fn file_in(calls: &str) -> &Path {
        Path::new(calls.split("exec /bin/sh '").nth(1).unwrap().split('\'').next().unwrap())
    }

    #[tokio::test]
    async fn open_runs_the_command_in_its_folder_with_all_letters_kept() {
        let (directory, orca) = fake_orca(RUNNING);
        let cwd = directory.path().join("it's a folder");
        std::fs::create_dir(&cwd).unwrap();
        let program = directory.path().join("claude");
        write_program(&program, "#!/bin/sh\npwd > \"$OUT\"\nprintf '[%s]' \"$A\" \"$@\" >> \"$OUT\"\n");
        let out = directory.path().join("out");
        let environment = [("A", "it's $HOME".to_string()), ("OUT", out.to_str().unwrap().to_string())];
        let brief = "line 1\n\tline 2 'quoted' \"double\" `date` $(date) !! \\ 日本語";
        let command = [program.to_str().unwrap().to_string(), "-n".into(), "名前".into(), brief.to_string()];
        let tab = Tab {
            label: "名前",
            cwd: &cwd,
            place: Place::New("x"),
            workspace: None,
            environment: &environment,
            command: &command,
        };
        let opened = orca.open(&tab).await.unwrap();
        assert_eq!(opened, Opened { block: "orca:tab-9:leaf-9".into(), place: "orca".into() });
        let got = std::fs::read_to_string(&out).unwrap();
        let (folder, words) = got.split_once('\n').unwrap();
        assert!(folder.ends_with("it's a folder"));
        assert_eq!(words, format!("[it's $HOME][-n][名前][{brief}]"));
        let calls = calls(&directory);
        assert!(calls.contains(&format!("--worktree path:{}", orca.folder.display())));
        // Neither what the agent gets nor the environment shows in the tab.
        assert!(!calls.contains("line 1") && !calls.contains("$HOME") && !calls.contains("--focus"));
        assert!(!file_in(&calls).parent().unwrap().exists());
    }

    #[tokio::test]
    async fn split_opens_below_the_half_of_the_agent() {
        let (directory, orca) = fake_orca(RUNNING);
        let out = directory.path().join("out");
        let command = ["touch".to_string(), out.to_str().unwrap().to_string()];
        orca.split(BLOCK, directory.path(), &[], &command).await.unwrap();
        assert!(out.exists());
        assert!(calls(&directory).contains("terminal split --terminal term-1 --direction horizontal --command"));
        // The new half has ended already. As it was open, that is no riddle.
        assert_eq!(orca.presence("orca:tab-9:leaf-9").await.unwrap(), Presence::Gone);
        orca.close("orca:tab-9:leaf-9").await.unwrap();
    }

    fn tab<'a>(cwd: &'a Path, command: &'a [String]) -> Tab<'a> {
        Tab { label: "a", cwd, place: Place::New("x"), workspace: None, environment: &[], command }
    }

    /// For example because Orca was too slow to answer.
    #[tokio::test]
    async fn agent_that_runs_is_found_although_orca_reported_a_failure() {
        let (directory, orca) = fake_orca(r#"run_in tab-9:leaf-9; echo '{"ok":false,"error":{"code":"timeout"}}'"#);
        let opened = orca.open(&tab(directory.path(), &["true".to_string()])).await.unwrap();
        assert_eq!(opened.block, "orca:tab-9:leaf-9");
    }

    #[tokio::test]
    async fn tab_whose_shell_never_gets_to_the_command_is_a_failure() {
        let (directory, orca) = fake_orca("ok '{}'");
        let error = orca.open(&tab(directory.path(), &["true".to_string()])).await.unwrap_err();
        assert!(format!("{error:#}").contains("did not run"), "{error:#}");
        assert!(!file_in(&calls(&directory)).exists());
    }

    #[tokio::test]
    async fn tab_that_failed_to_open_cannot_start_the_agent_later() {
        let (directory, orca) = fake_orca(
            r#"echo '{"ok":false,"error":{"code":"selector_not_found","message":"no such folder"}}'; exit 1"#,
        );
        let error = orca.open(&tab(directory.path(), &["true".to_string()])).await.unwrap_err();
        assert!(format!("{error:#}").contains("selector_not_found"));
        assert!(!file_in(&calls(&directory)).exists());
    }

    #[tokio::test]
    async fn trouble_tells_how_to_register_the_folder() {
        let (directory, orca) = fake_orca(r#"ok "{\"repos\":[{\"path\":\"$(cat "$D/repo")\"}]}""#);
        std::fs::write(directory.path().join("repo"), "/elsewhere").unwrap();
        let trouble = orca.trouble().await.unwrap();
        assert!(trouble.contains("orca repo add --path '") && trouble.contains("--kind folder"));
        std::fs::write(directory.path().join("repo"), orca.folder.to_str().unwrap()).unwrap();
        assert_eq!(orca.trouble().await, None);
    }

    async fn until(what: &str, orca: &Orca, block: &str, expected: Screen) {
        let mut last = None;
        for _ in 0..240 {
            last = orca.screen(block).await.ok();
            if last == Some(expected) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let pane = orca.open_pane(block).await.unwrap();
        panic!("{what}: {last:?}\n{:#}", orca.read(&pane.handle).await.unwrap());
    }

    /// Goes through what the service does with an agent, in tabs of its own in a folder that is registered for this.
    /// `HANABOTTI_TEST_ORCA` is that folder, and `HANABOTTI_TEST_CWD` one that Claude Code trusts.
    #[tokio::test]
    #[ignore = "needs Orca and Claude Code"]
    async fn agent_works_in_a_real_orca() {
        let folder = PathBuf::from(std::env::var("HANABOTTI_TEST_ORCA").unwrap());
        let cwd = PathBuf::from(std::env::var("HANABOTTI_TEST_CWD").unwrap());
        let orca = Orca::new("/usr/local/bin/orca".into(), folder, "gh".into());
        assert_eq!(orca.trouble().await, None);
        let directory = tempfile::tempdir().unwrap();
        let made = directory.path().join("made");
        let pid = directory.path().join("pid");
        let conversation = std::env::var("HANABOTTI_TEST_CONVERSATION").unwrap();
        // The hooks of the user must not write to the usual database.
        let environment = [("HANABOTTI_DB", directory.path().join("t.db").display().to_string())];
        let claude = "exec claude --model haiku --permission-mode default";
        let shell = |line: String| ["sh".to_string(), "-c".to_string(), line];

        let first = shell(format!("echo $$ > {}; {claude} --session-id {conversation}", pid.display()));
        let tab = Tab {
            label: "hanabotti trial",
            cwd: &cwd,
            place: Place::New("x"),
            workspace: None,
            environment: &environment,
            command: &first,
        };
        let old = orca.open(&tab).await.unwrap().block;
        until("start", &orca, &old, Screen::Ready).await;
        assert_eq!(orca.mode(&old).await.unwrap().as_deref(), Some("default"));
        eprintln!("opened {old}");

        // The user is writing.
        let handle = orca.open_pane(&old).await.unwrap().handle;
        let send =
            async |text: &str| orca.run(&["terminal", "send", "--terminal", &handle, "--text", text]).await.unwrap();
        for draft in ["half a sentence", "書きかけの文", "/he", "!ls", "two\\\rlines"] {
            send(draft).await;
            until(draft, &orca, &old, Screen::Other).await;
            // The screen may need a moment to settle.
            tokio::time::sleep(Duration::from_millis(500)).await;
            let before = orca.read(&handle).await.unwrap();
            assert_eq!(read_screen(&before), Screen::Other, "{before:#}");
            assert!(orca.submit(&old, "hanabotti: news").await.is_err());
            let after = orca.read(&handle).await.unwrap();
            assert_eq!((draft_of(&after), lines_of(&after)), (draft_of(&before), lines_of(&before)));
            eprintln!("{draft:?}: draft {}", after["draft"]);
            // Control+U and Backspace take away one line each, and the sign of the shell mode.
            send("\u{15}\u{7f}\u{15}\u{7f}").await;
            until("cleared", &orca, &old, Screen::Ready).await;
        }
        eprintln!("left a draft alone");

        // Claude Code asks for permission.
        let request =
            format!("Run exactly this Bash command and nothing else: python3 -c 'print(173)' > {}", made.display());
        orca.submit(&old, &request).await.unwrap();
        until("permission", &orca, &old, Screen::Other).await;
        let wait =
            orca.run(&["terminal", "show", "--terminal", &handle]).await.unwrap()["result"]["terminal"]["agentWait"]
                .take();
        let before = lines_of(&orca.read(&handle).await.unwrap());
        assert!(before.contains("Do you want"), "{before}");
        assert!(orca.submit(&old, "hanabotti: news").await.is_err());
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(lines_of(&orca.read(&handle).await.unwrap()), before);
        assert!(!made.exists());
        eprintln!("left a permission prompt alone, agentWait {wait}");
        send("\u{1b}").await;
        until("refused", &orca, &old, Screen::Ready).await;

        // A restart: the new half waits for the old process, and goes on with the conversation.
        let pid = std::fs::read_to_string(&pid).unwrap().trim().to_string();
        let second =
            shell(format!("while kill -0 {pid}; do sleep 0.2; done 2>/dev/null; {claude} --resume {conversation}"));
        let known = orca.seen.lock().unwrap().clone();
        orca.split(&old, &cwd, &environment, &second).await.unwrap();
        let new = orca.seen.lock().unwrap().keys().find(|block| !known.contains_key(*block)).unwrap().clone();
        assert_eq!(orca.presence(&new).await.unwrap(), Presence::Open);
        assert_eq!(orca.screen(&old).await.unwrap(), Screen::Ready);
        orca.close(&old).await.unwrap();
        for _ in 0..40 {
            if orca.presence(&old).await.unwrap() == Presence::Gone {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert_eq!(orca.presence(&old).await.unwrap(), Presence::Gone);
        until("resumed", &orca, &new, Screen::Ready).await;
        assert_eq!(orca.mode(&new).await.unwrap().as_deref(), Some("default"));
        let handle = orca.open_pane(&new).await.unwrap().handle;
        assert!(lines_of(&orca.read(&handle).await.unwrap()).contains("173"), "the conversation shows again");
        orca.submit(&new, "Reply with the one word: pineapple").await.unwrap();
        eprintln!("went on in {new}");

        if std::env::var_os("HANABOTTI_TEST_SHOW").is_some() {
            assert_eq!(orca.show(&new).await.unwrap(), Shown::Front);
            eprintln!("showed the tab");
        }
        until("answered", &orca, &new, Screen::Ready).await;
        orca.close(&new).await.unwrap();
        orca.close(&new).await.unwrap();
        assert_ne!(orca.presence(&new).await.unwrap(), Presence::Open);
    }
}
