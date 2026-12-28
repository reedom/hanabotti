//! What hanabotti needs from the program that holds the tabs of the agents.
use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::config::Config;
use crate::orca::Orca;

pub struct Tab<'a> {
    pub label: &'a str,
    pub cwd: &'a Path,
    pub place: Place<'a>,
    /// The folder of the workspace that Orca made for the work. None opens the tab where all others are.
    pub workspace: Option<&'a Path>,
    pub environment: &'a [(&'a str, String)],
    pub command: &'a [String],
}

/// The group of tabs to open one in. In Rex, that is a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place<'a> {
    /// The ID, because names may repeat.
    Existing(&'a str),
    /// The name. The tab becomes the only one.
    New(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub block: String,
    /// The ID of the group.
    pub place: String,
}

/// Where a block is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spot {
    pub place: String,
    pub window: String,
}

/// Whether a tab still exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Open,
    Gone,
    /// The terminal has lost track of it, and asking again will not help. The agent may still run.
    Unknown,
}

/// What the user sees after the page opened something, and so what is left for them to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Shown {
    Front,
    /// The app did not switch to the group of tabs, so the user has to select it by its name.
    Select {
        group: String,
    },
    /// The tab is selected, but the app that shows it stays where it was.
    Behind,
    /// No app shows the terminal. This command does, in any of them.
    Attach {
        command: String,
    },
}

pub trait Terminal {
    fn open(&self, tab: &Tab<'_>) -> impl Future<Output = Result<Opened>> + Send;
    /// An error is a failure that may pass, for example because the app is closed.
    fn presence(&self, block: &str) -> impl Future<Output = Result<Presence>> + Send;
    /// None when the block is closed.
    fn find(&self, block: &str) -> impl Future<Output = Result<Option<Spot>>> + Send;
    /// Whether the group of tabs exists. It may have no tab.
    fn has_place(&self, place: &str) -> impl Future<Output = Result<bool>> + Send;
    fn screen(&self, block: &str) -> impl Future<Output = Result<Screen>> + Send;
    /// What the tab shows now, line by line and without styles.
    fn text(&self, block: &str) -> impl Future<Output = Result<String>> + Send;
    /// Presses Escape once. Whoever calls this has just read what it closes.
    fn press_escape(&self, block: &str) -> impl Future<Output = Result<()>> + Send;
    /// The permission mode that Claude Code shows, as its hooks and options name it. None when it shows none.
    fn mode(&self, block: &str) -> impl Future<Output = Result<Option<String>>> + Send;
    /// Opens a second half below the block, in the same tab. The user keeps seeing what they see.
    fn split(
        &self,
        block: &str,
        cwd: &Path,
        environment: &[(&str, String)],
        command: &[String],
    ) -> impl Future<Output = Result<()>> + Send;
    /// Closes this block and no other. One that is closed already is fine.
    fn close(&self, block: &str) -> impl Future<Output = Result<()>> + Send;
    /// Types the text and submits it, unless the user types at the same time.
    fn submit(&self, block: &str, text: &str) -> impl Future<Output = Result<()>> + Send;
    /// Shows the tab to the user.
    fn show(&self, block: &str) -> impl Future<Output = Result<Shown>> + Send;
    /// Gives a group and its tabs the new name of their project. One that the user has named stays.
    fn rename(&self, place: &str, earlier: &str, name: &str) -> impl Future<Output = Result<()>> + Send;
    /// Whether the ID of a tab comes from this terminal. The user may have changed to another one since.
    fn owns(&self, _block: &str) -> bool {
        true
    }
    /// None in a terminal where the works share their groups of tabs as before.
    fn workspaces(&self) -> Option<&Orca> {
        None
    }
    /// What the user has to do before agents can open here, in the words of the page.
    fn trouble(&self) -> impl Future<Output = Option<String>> + Send {
        std::future::ready(None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// Claude Code waits for a message, and nothing is typed.
    Ready,
    Busy,
    /// Claude Code asks whether to trust the folder. It has not begun yet.
    Trust,
    /// Typed text, a question, a permission prompt, or another program.
    Other,
}

/// The tab that this process runs in. None in a terminal that the user has not chosen, even when its app was started
/// from the chosen one and still has the variables of that one.
pub(crate) fn own_block() -> Result<Option<String>> {
    Ok(Config::load()?.terminal.own_block())
}
