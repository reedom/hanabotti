//! tmux, as the terminal that holds the agents.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::place;
use crate::rex::{find_prompt, read_mode, renamed, typed, without_spaces};
use crate::startup::{self, Program};
use crate::terminal::{Opened, Place, Presence, Screen, Shown, Spot, Tab, Terminal};

const TIMEOUT: Duration = Duration::from_secs(10);
/// How often to look whether the typed text has appeared.
const ECHO_CHECKS: u32 = 10;
const ECHO_INTERVAL: Duration = Duration::from_millis(100);

const PREFIX: &str = "tmux:";
/// The oldest version that has all that is used here.
const OLDEST: (u32, u32) = (3, 2);
/// Both tell the server and the pane, and are empty outside of tmux.
const KEY: &str = "${TMUX_PANE:+$TMUX $TMUX_PANE}";
/// The option that marks the sessions of hanabotti. The user may show the same windows in a session of their own.
const MARK: &str = "@hanabotti";
/// A session that nobody looks at would be too small to read a prompt in its lower half.
const SIZE: [&str; 4] = ["-x", "200", "-y", "50"];
/// tmux only runs the program of a tab in a shell that skips the startup files, but those find `claude`.
const IN_SHELL_OF_USER: &str = "exec \"${SHELL:-/bin/zsh}\" -l -i -c \"$0\"";
/// A server hands what it was started with to every window that the user opens later. So it gets nothing that belongs
/// to hanabotti or to the agent that called it.
const PASSED_ON: [&str; 12] = [
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "PATH",
    "TMPDIR",
    "TMUX_TMPDIR",
    "XDG_CONFIG_HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "SSH_AUTH_SOCK",
];
/// Stands between two answers, and for an action that did not happen.
const DIVIDER: &str = "hanabotti-divider";
const REFUSED: &str = "hanabotti-refused";

/// Whether the ID of a tab or of a group is one of tmux.
pub fn is_id(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// The server and the number in it. tmux gives the same numbers again after a restart, so only both name something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Id<'a> {
    server: &'a str,
    number: &'a str,
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|one| one.is_ascii_digit())
}

fn read_id<'a>(id: &'a str, kind: char) -> Option<Id<'a>> {
    let (server, rest) = id.strip_prefix(PREFIX)?.split_once(':')?;
    let (pid, start) = server.split_once('-')?;
    let number = rest.strip_prefix(kind)?;
    (is_number(pid) && is_number(start) && is_number(number)).then_some(Id { server, number })
}

pub fn is_block(id: &str) -> bool {
    read_id(id, 'p').is_some()
}

/// For any other target, tmux may take what the user has open.
fn block_id(id: &str) -> Result<Id<'_>> {
    read_id(id, 'p').with_context(|| format!("{id} is not a tab of tmux"))
}

fn place_id(id: &str) -> Result<Id<'_>> {
    read_id(id, 's').with_context(|| format!("{id} is not a session of tmux"))
}

/// tmux replaces formats in names and folders, and even runs commands that stand there. A semicolon at the end of an
/// argument would begin the next command.
fn literal(text: &str) -> String {
    let text = text.replace('#', "##");
    match text.strip_suffix(';') {
        Some(rest) => format!("{rest}\\;"),
        None => text,
    }
}

/// The name of the session of a project. A colon and a dot separate the parts of a target, and tmux writes a backslash
/// twice.
fn session_name(name: &str, is_trial: bool) -> String {
    let beginning = if is_trial { "hanabotti-trial" } else { "hanabotti" };
    let name: String = name
        .chars()
        .map(|one| match one {
            ':' | '.' | '\\' => '_',
            one if one.is_control() => ' ',
            one => one,
        })
        .collect();
    format!("{beginning}-{name}")
}

/// Whether hanabotti gave this name, perhaps with a number because the name was taken.
fn is_named(found: &str, wanted: &str) -> bool {
    found.strip_prefix(wanted).is_some_and(|rest| rest.is_empty() || rest.strip_prefix('-').is_some_and(is_number))
}

/// The user may have a session of the same name, which is not ours to use.
fn free_name(wanted: &str, taken: &[(String, String)]) -> String {
    let is_free = |name: &String| taken.iter().all(|(_, other)| other != name);
    let numbered = (2..).map(|number| format!("{wanted}-{number}"));
    std::iter::once(wanted.to_string()).chain(numbered).find(is_free).expect("there is always a next number")
}

/// None for a version that is not numbered, such as "master".
fn read_version(answer: &str) -> Option<(u32, u32)> {
    let version = answer.trim().strip_prefix("tmux ")?;
    let (major, rest) = version.strip_prefix("next-").unwrap_or(version).split_once('.')?;
    let minor: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Nobody answers at the socket.
fn has_no_server(error: &anyhow::Error) -> bool {
    let error = format!("{error:#}");
    let is_unanswered = error.contains("No such file or directory") || error.contains("Connection refused");
    error.contains("no server running on") || (error.contains("error connecting to") && is_unanswered)
}

/// Whether every letter of the prompt in this line is dim, as Claude Code writes only what it suggests. The styles go
/// on from line to line.
fn is_suggested(styled: &[&str], line: usize) -> bool {
    let mut is_dim = false;
    for (index, text) in styled.iter().enumerate().take(line + 1) {
        let mut is_after_sign = false;
        let mut rest = *text;
        while let Some(one) = rest.chars().next() {
            if let Some(style) = rest.strip_prefix("\x1b[") {
                let Some((codes, after)) = style.split_once('m') else { return false };
                is_dim = is_dim_after(codes, is_dim);
                rest = after;
                continue;
            }
            rest = &rest[one.len_utf8()..];
            if index == line && is_after_sign && !one.is_whitespace() && !is_dim {
                return false;
            }
            is_after_sign |= one == '❯';
        }
    }
    true
}

fn is_dim_after(codes: &str, mut is_dim: bool) -> bool {
    let mut codes = codes.split(';');
    while let Some(code) = codes.next() {
        match code {
            "2" => is_dim = true,
            "" | "0" | "22" => is_dim = false,
            // A color follows, whose numbers mean something else.
            "38" | "48" | "58" => {
                let count = if codes.next() == Some("5") { 1 } else { 3 };
                codes.by_ref().take(count).for_each(drop);
            }
            _ => {}
        }
    }
    is_dim
}

/// `plain` and `styled` are the same lines.
fn read_screen(plain: &str, styled: &str) -> Screen {
    let lines: Vec<&str> = plain.lines().map(str::trim_end).collect();
    let message = match find_prompt(&lines) {
        Ok(message) => message,
        Err(screen) => return screen,
    };
    if message.trim().is_empty() {
        return Screen::Ready;
    }
    let styled: Vec<&str> = styled.lines().collect();
    // The message is the end of its line.
    let end = message.as_bytes().as_ptr_range().end;
    let line = lines.iter().position(|line| line.as_bytes().as_ptr_range().end == end);
    let is_ready = line.is_some_and(|line| line < styled.len() && is_suggested(&styled, line));
    if is_ready { Screen::Ready } else { Screen::Other }
}

/// What tmux knows about a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pane {
    server: String,
    /// With their signs, as tmux takes them.
    pane: String,
    session: String,
    window: String,
    /// The program has ended, and the user keeps the pane to read it.
    is_dead: bool,
    /// What is typed goes to the program of this pane, and to no other.
    takes_input: bool,
    /// The session is one of hanabotti.
    is_ours: bool,
}

const PANES: &str = "#{pid}-#{start_time} #{pane_id} #{session_id} #{window_id} #{pane_dead} #{pane_in_mode}#{pane_synchronized}#{pane_input_off} #{@hanabotti}";
/// The value of the last field but one when the user neither reads back nor types into several panes at once.
const TAKES_INPUT: &str = "000";

fn read_pane(line: &str) -> Option<Pane> {
    let mut fields = line.split(' ');
    let mut next = || fields.next().map(str::to_string);
    let (server, pane, session, window) = (next()?, next()?, next()?, next()?);
    let (is_dead, takes_input, is_ours) = (next()? != "0", next()? == TAKES_INPUT, next()? == "1");
    Some(Pane { server, pane, session, window, is_dead, takes_input, is_ours })
}

enum Seen {
    Pane(Pane),
    /// The server that had it runs, and has it no more.
    Closed,
    /// That server is not there. Its programs may still be.
    Unknown,
}

#[derive(Debug, Clone)]
pub struct Tmux {
    path: PathBuf,
    /// Tests have a server of their own.
    socket: Vec<String>,
}

impl Tmux {
    pub fn new(path: PathBuf) -> Tmux {
        Tmux { path, socket: Vec::new() }
    }

    fn command(&self, socket: &[String]) -> std::process::Command {
        let mut command = std::process::Command::new(&self.path);
        command.env_clear();
        command.envs(PASSED_ON.iter().filter_map(|name| Some((name, std::env::var_os(name)?))));
        // launchd sets none of them. The windows that the user opens on this server later would not know how to show
        // Japanese.
        if ["LC_ALL", "LC_CTYPE", "LANG"].iter().all(|name| std::env::var_os(name).is_none()) {
            command.env("LC_CTYPE", "UTF-8");
        }
        // Without this, tmux writes every letter that is not ASCII as "_" when no language is set, as under launchd.
        command.arg("-u").args(socket);
        command
    }

    async fn run(&self, arguments: &[&str]) -> Result<String> {
        self.run_with(arguments, "").await
    }

    async fn run_with(&self, arguments: &[&str], input: &str) -> Result<String> {
        let mut command = Command::from(self.command(&self.socket));
        command.args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = command.spawn().context("run tmux")?;
        let mut stdin = child.stdin.take().expect("it is piped");
        let output = async {
            // One that fails early does not read it, and says itself why.
            let _ = stdin.write_all(input.as_bytes()).await;
            drop(stdin);
            child.wait_with_output().await
        };
        let output = tokio::time::timeout(TIMEOUT, output).await.context("tmux took too long")??;
        if !output.status.success() {
            bail!("tmux {} failed: {}", arguments[0], String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Those of all sessions. A pane comes once for each session that shows it. None when no server runs.
    async fn panes(&self) -> Result<Option<Vec<Pane>>> {
        match self.run(&["list-panes", "-a", "-F", PANES]).await {
            Ok(list) => {
                let panes = list.lines().map(|line| read_pane(line).with_context(|| format!("tmux listed {line:?}")));
                panes.collect::<Result<_>>().map(Some)
            }
            Err(error) if has_no_server(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn look(&self, block: &str) -> Result<Seen> {
        let id = block_id(block)?;
        let mut panes = self.panes().await?.unwrap_or_default();
        panes.retain(|pane| pane.server == id.server);
        if panes.is_empty() {
            return Ok(Seen::Unknown);
        }
        panes.retain(|pane| pane.pane.strip_prefix('%') == Some(id.number));
        // Of several sessions with it, ours is where the next tab belongs.
        Ok(panes.into_iter().max_by_key(|pane| pane.is_ours).map_or(Seen::Closed, Seen::Pane))
    }

    async fn open_pane(&self, block: &str) -> Result<Pane> {
        match self.look(block).await? {
            Seen::Pane(pane) if !pane.is_dead => Ok(pane),
            _ => bail!("tmux のタブが見つからない"),
        }
    }

    /// What makes the tab visible in an app for terminals.
    pub(crate) async fn attach_command(&self, block: &str) -> Result<String> {
        Ok(attach_to(&self.open_pane(block).await?.session))
    }

    /// Without and with styles, both of the same moment.
    async fn read(&self, pane: &Pane) -> Result<(String, String)> {
        let plain = ["capture-pane", "-p", "-t", &pane.pane, ";", "display-message", "-p", DIVIDER, ";"];
        let answer = self.run(&[&plain[..], &["capture-pane", "-p", "-e", "-t", &pane.pane]].concat()).await?;
        let (plain, styled) = answer.split_once(&format!("{DIVIDER}\n")).context("tmux did not show the tab twice")?;
        Ok((plain.to_string(), styled.to_string()))
    }

    /// Asks for the state last, because the user may begin to read back at any time.
    async fn ready_pane(&self, block: &str) -> Result<(Screen, Pane)> {
        let (plain, styled) = self.read(&self.open_pane(block).await?).await?;
        let pane = self.open_pane(block).await?;
        let screen = match read_screen(&plain, &styled) {
            Screen::Ready if !pane.takes_input => Screen::Other,
            screen => screen,
        };
        Ok((screen, pane))
    }

    /// Does it only if the pane is still the same one and `needs` says what its state has to be. tmux does both at
    /// once, so nothing changes in between.
    async fn act(&self, pane: &Pane, (state, needs): (&str, &str), action: &str) -> Result<()> {
        let Pane { server, pane, .. } = pane;
        let condition = format!("#{{==:#{{pid}}-#{{start_time}} #{{pane_id}} {state},{server} {pane} {needs}}}");
        let otherwise = format!("display-message -p {REFUSED}");
        let answer = self.run(&["if-shell", "-F", "-t", pane, &condition, action, &otherwise]).await?;
        if answer.contains(REFUSED) {
            bail!("the tab of tmux has changed, so nothing was done");
        }
        Ok(())
    }

    /// Only while the user does not read back in the pane.
    async fn send(&self, pane: &Pane, action: &str) -> Result<()> {
        let state = "#{pane_dead} #{pane_in_mode}#{pane_synchronized}#{pane_input_off}";
        self.act(pane, (state, &format!("0 {TAKES_INPUT}")), action).await
    }

    /// Pastes the text through a buffer with a name, so the last one that the user copied stays the first.
    async fn paste(&self, pane: &Pane, text: &str) -> Result<()> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let buffer = format!("hanabotti-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        self.run_with(&["load-buffer", "-b", &buffer, "-"], text).await?;
        let pasted = self.send(pane, &format!("paste-buffer -d -p -b {buffer} -t {}", pane.pane)).await;
        if pasted.is_err() {
            let _ = self.run(&["delete-buffer", "-b", &buffer]).await;
        }
        pasted
    }

    /// Runs the command in a new window or a half of one.
    /// `then` are further commands, which tmux runs before anything else.
    async fn start(&self, arguments: &[&str], then: &[&str], program: &Program<'_>) -> Result<Pane> {
        let cwd = literal(program.cwd.to_str().context("the path is not UTF-8")?);
        let open = async |line: &str| {
            let rest = ["-d", "-c", &cwd, "/bin/sh", "-c", IN_SHELL_OF_USER, line];
            self.run(&[arguments, &rest, then].concat()).await.map(|_| Value::Null)
        };
        let (key, _) = startup::start(KEY, program, open).await?;
        let (server, pane) = key.rsplit_once(' ').context("the new tab did not tell its place")?;
        let pid = server.rsplit(',').nth(1).context("the new tab did not tell its server")?;
        let is_new = |one: &Pane| one.pane == pane && one.server.split('-').next() == Some(pid);
        let panes = self.panes().await?.unwrap_or_default();
        let found = panes.into_iter().filter(is_new).max_by_key(|pane| pane.is_ours);
        found.context("the program in the new tab has ended")
    }

    /// The IDs and names of all sessions. Empty when no server runs.
    async fn sessions(&self) -> Result<Vec<(String, String)>> {
        let list = match self.run(&["list-sessions", "-F", "#{session_id} #{session_name}"]).await {
            Err(error) if has_no_server(&error) => return Ok(Vec::new()),
            list => list?,
        };
        Ok(list.lines().filter_map(|line| line.split_once(' ')).map(|(id, name)| (id.into(), name.into())).collect())
    }

    /// The one that was used last, or None when nobody looks at tmux.
    async fn client(&self) -> Result<Option<String>> {
        let list = self.run(&["list-clients", "-F", "#{client_activity} #{client_name}"]).await?;
        let clients = list.lines().filter_map(|line| line.split_once(' '));
        let last = clients.max_by_key(|(used_at, _)| used_at.parse::<u64>().unwrap_or(0));
        Ok(last.map(|(_, name)| name.to_string()))
    }

    /// The tab that a program runs in, from the variables that tmux gives it. They do not tell when the server started.
    pub(crate) fn own_block(&self, server: &str, pane: &str) -> Option<String> {
        let socket = server.rsplitn(3, ',').nth(2)?;
        let mut command = self.command(&["-S".to_string(), socket.to_string()]);
        command.args(["display-message", "-p", "-t", pane, "#{pid}-#{start_time} #{pane_id}"]);
        let output = command.stdin(Stdio::null()).output().ok().filter(|output| output.status.success())?;
        let answer = String::from_utf8(output.stdout).ok()?;
        // For a pane that is gone, tmux answers for another one.
        let (server, found) = answer.trim_end().split_once(' ')?;
        let block = format!("{PREFIX}{server}:p{}", pane.strip_prefix('%')?);
        (found == pane && is_block(&block)).then_some(block)
    }
}

fn block_of(pane: &Pane) -> String {
    format!("{PREFIX}{}:p{}", pane.server, &pane.pane[1..])
}

fn place_of(pane: &Pane) -> String {
    format!("{PREFIX}{}:s{}", pane.server, &pane.session[1..])
}

/// In quotes, because a shell would read `$3` as a value of its own.
fn attach_to(session: &str) -> String {
    format!("tmux attach -t '{session}'")
}

impl Terminal for Tmux {
    async fn open(&self, tab: &Tab<'_>) -> Result<Opened> {
        let program = Program { cwd: tab.cwd, environment: tab.environment, command: tab.command };
        let label = literal(tab.label);
        let pane = match tab.place {
            Place::Existing(place) => {
                if !self.has_place(place).await? {
                    bail!("tmux has no such session any more");
                }
                let session = format!("${}:", place_id(place)?.number);
                self.start(&["new-window", "-t", &session, "-n", &label], &[], &program).await?
            }
            Place::New(name) => {
                let wanted = session_name(name, place::trial().is_some());
                let name = free_name(&wanted, &self.sessions().await?);
                let target = format!("={name}:");
                let name = literal(&name);
                let arguments = [&["new-session"], &SIZE[..], &["-s", &name, "-n", &label]].concat();
                // The settings of the user may end every session that nobody looks at.
                let keep = [";", "set-option", "-t", &target, "destroy-unattached", "off"];
                let mark = [";", "set-option", "-t", &target, MARK, "1"];
                self.start(&arguments, &[keep, mark].concat(), &program).await?
            }
        };
        Ok(Opened { block: block_of(&pane), place: place_of(&pane) })
    }

    async fn presence(&self, block: &str) -> Result<Presence> {
        Ok(match self.look(block).await? {
            Seen::Pane(pane) if !pane.is_dead => Presence::Open,
            Seen::Pane(_) | Seen::Closed => Presence::Gone,
            Seen::Unknown => Presence::Unknown,
        })
    }

    /// None as well when the user has moved it to a session of their own, because no other tab belongs there.
    async fn find(&self, block: &str) -> Result<Option<Spot>> {
        Ok(match self.look(block).await? {
            Seen::Pane(pane) if !pane.is_dead && pane.is_ours => {
                Some(Spot { place: place_of(&pane), window: pane.window })
            }
            _ => None,
        })
    }

    async fn has_place(&self, place: &str) -> Result<bool> {
        let id = place_id(place)?;
        let panes = self.panes().await?.unwrap_or_default();
        Ok(panes.iter().any(|pane| pane.server == id.server && pane.session.strip_prefix('$') == Some(id.number)))
    }

    async fn screen(&self, block: &str) -> Result<Screen> {
        self.ready_pane(block).await.map(|(screen, _)| screen)
    }

    async fn text(&self, block: &str) -> Result<String> {
        let pane = self.open_pane(block).await?;
        Ok(self.read(&pane).await?.0)
    }

    async fn press_escape(&self, block: &str) -> Result<()> {
        let pane = self.open_pane(block).await?;
        self.send(&pane, &format!("send-keys -t {} Escape", pane.pane)).await
    }

    async fn mode(&self, block: &str) -> Result<Option<String>> {
        let pane = self.open_pane(block).await?;
        Ok(read_mode(&self.read(&pane).await?.0).map(str::to_string))
    }

    async fn split(&self, block: &str, cwd: &Path, environment: &[(&str, String)], command: &[String]) -> Result<()> {
        let pane = self.open_pane(block).await?;
        // Below, because the agent above would wrap its lines in half the width.
        let arguments = ["split-window", "-v", "-t", &pane.pane];
        self.start(&arguments, &[], &Program { cwd, environment, command }).await.map(|_| ())
    }

    async fn close(&self, block: &str) -> Result<()> {
        match self.look(block).await? {
            Seen::Pane(pane) => self.act(&pane, ("", ""), &format!("kill-pane -t {}", pane.pane)).await,
            Seen::Closed => Ok(()),
            Seen::Unknown => bail!("tmux has started again since, so it does not know whether the tab is closed"),
        }
    }

    async fn submit(&self, block: &str, text: &str) -> Result<()> {
        let (screen, pane) = self.ready_pane(block).await?;
        if screen != Screen::Ready {
            bail!("the prompt is not empty, or the user reads back, so nothing was typed");
        }
        self.paste(&pane, text).await?;
        for _ in 0..ECHO_CHECKS {
            if typed(&self.read(&pane).await?.0).is_some_and(|typed| typed == without_spaces(text)) {
                return self.send(&pane, &format!("send-keys -t {} Enter", pane.pane)).await;
            }
            tokio::time::sleep(ECHO_INTERVAL).await;
        }
        bail!("the prompt holds other text as well, so nothing was submitted")
    }

    async fn show(&self, block: &str) -> Result<Shown> {
        let Pane { pane, session, window, .. } = self.open_pane(block).await?;
        self.run(&["select-window", "-t", &format!("{session}:{window}")]).await?;
        self.run(&["select-pane", "-t", &pane]).await?;
        let Some(client) = self.client().await? else {
            return Ok(Shown::Attach { command: attach_to(&session) });
        };
        self.run(&["switch-client", "-c", &client, "-t", &session]).await?;
        Ok(Shown::Behind)
    }

    async fn rename(&self, place: &str, earlier: &str, name: &str) -> Result<()> {
        if !self.has_place(place).await? {
            bail!("tmux has no such session");
        }
        let session = format!("${}", place_id(place)?.number);
        let sessions = self.sessions().await?;
        let is_trial = place::trial().is_some();
        let is_own =
            |(id, found): &(String, String)| *id == session && is_named(found, &session_name(earlier, is_trial));
        if sessions.iter().any(is_own) {
            let name = literal(&free_name(&session_name(name, is_trial), &sessions));
            self.run(&["rename-session", "-t", &session, &name]).await?;
        }
        let windows = self.run(&["list-windows", "-t", &session, "-F", "#{window_id} #{window_name}"]).await?;
        for (window, label) in windows.lines().filter_map(|line| line.split_once(' ')) {
            if let Some(label) = renamed(label, earlier, name) {
                self.run(&["rename-window", "-t", window, &literal(&label)]).await?;
            }
        }
        Ok(())
    }

    fn owns(&self, block: &str) -> bool {
        is_id(block)
    }

    async fn trouble(&self) -> Option<String> {
        let answer = match self.run(&["-V"]).await {
            Ok(answer) => answer,
            Err(error) => {
                let path = self.path.display();
                return Some(format!(
                    "tmux を動かせない。入れるか、設定の tmux_path に場所を書いてください（{path}: {error:#}）"
                ));
            }
        };
        let (major, minor) = OLDEST;
        if read_version(&answer).is_some_and(|version| version < OLDEST) {
            let found = answer.trim();
            return Some(format!("{found} は古くて使えない。{major}.{minor} 以降の tmux を入れてください"));
        }
        // No server is no trouble, because the first tab starts one.
        let error = self.panes().await.err()?;
        Some(format!("tmux から返事が無い（{error:#}）"))
    }
}

#[cfg(test)]
pub(crate) mod tests;
