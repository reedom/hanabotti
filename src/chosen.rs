//! The terminal that the settings name. All agents run there.
use std::path::Path;

use anyhow::{Result, bail};

use crate::cmux::{self, Cmux};
use crate::orca::{self, Orca};
use crate::rex::Rex;
use crate::terminal::{Opened, Presence, Screen, Spot, Tab, Terminal};

#[derive(Debug, Clone)]
pub enum Chosen {
    Rex(Rex),
    Orca(Orca),
    Cmux(Cmux),
}

impl Chosen {
    /// As the page writes it.
    pub fn name(&self) -> &'static str {
        match self {
            Chosen::Rex(_) => "Rex",
            Chosen::Orca(_) => "Orca",
            Chosen::Cmux(_) => "cmux",
        }
    }

    pub fn own_block(&self) -> Option<String> {
        // An empty value would make every session look like the same place.
        let read = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        match self {
            Chosen::Rex(_) => read("REX_BLOCK"),
            Chosen::Orca(_) => read("ORCA_PANE_KEY").map(|key| orca::block_of(&key)),
            Chosen::Cmux(_) => read("CMUX_SURFACE_ID").map(|surface| cmux::block_of(&surface)),
        }
    }

    fn check(&self, block: &str) -> Result<()> {
        if !self.owns(block) {
            bail!("the tab {block} is not in {}, which the settings name", self.name());
        }
        Ok(())
    }
}

/// Runs the same call on the terminal that is chosen.
macro_rules! on {
    ($chosen:expr, $terminal:ident => $call:expr) => {
        match $chosen {
            Chosen::Rex($terminal) => $call,
            Chosen::Orca($terminal) => $call,
            Chosen::Cmux($terminal) => $call,
        }
    };
}

impl Terminal for Chosen {
    async fn open(&self, tab: &Tab<'_>) -> Result<Opened> {
        on!(self, terminal => terminal.open(tab).await)
    }

    /// Unknown for a tab of another terminal, because that one is not asked, and an agent may still run there.
    async fn presence(&self, block: &str) -> Result<Presence> {
        if !self.owns(block) {
            return Ok(Presence::Unknown);
        }
        on!(self, terminal => terminal.presence(block).await)
    }

    async fn find(&self, block: &str) -> Result<Option<Spot>> {
        if !self.owns(block) {
            return Ok(None);
        }
        on!(self, terminal => terminal.find(block).await)
    }

    async fn has_place(&self, place: &str) -> Result<bool> {
        let is_own = match self {
            Chosen::Rex(_) => !orca::is_place(place) && !cmux::is_id(place),
            Chosen::Orca(_) => orca::is_place(place),
            Chosen::Cmux(_) => cmux::is_id(place),
        };
        if !is_own {
            return Ok(false);
        }
        on!(self, terminal => terminal.has_place(place).await)
    }

    async fn screen(&self, block: &str) -> Result<Screen> {
        self.check(block)?;
        on!(self, terminal => terminal.screen(block).await)
    }

    async fn mode(&self, block: &str) -> Result<Option<String>> {
        self.check(block)?;
        on!(self, terminal => terminal.mode(block).await)
    }

    async fn split(&self, block: &str, cwd: &Path, environment: &[(&str, String)], command: &[String]) -> Result<()> {
        self.check(block)?;
        on!(self, terminal => terminal.split(block, cwd, environment, command).await)
    }

    async fn close(&self, block: &str) -> Result<()> {
        self.check(block)?;
        on!(self, terminal => terminal.close(block).await)
    }

    async fn submit(&self, block: &str, text: &str) -> Result<()> {
        self.check(block)?;
        on!(self, terminal => terminal.submit(block, text).await)
    }

    async fn show(&self, block: &str) -> Result<Option<String>> {
        self.check(block)?;
        on!(self, terminal => terminal.show(block).await)
    }

    async fn rename(&self, place: &str, earlier: &str, name: &str) -> Result<()> {
        on!(self, terminal => terminal.rename(place, earlier, name).await)
    }

    fn workspaces(&self) -> Option<&Orca> {
        match self {
            Chosen::Orca(orca) => Some(orca),
            Chosen::Rex(_) | Chosen::Cmux(_) => None,
        }
    }

    fn owns(&self, block: &str) -> bool {
        match self {
            Chosen::Rex(_) => !orca::is_block(block) && !cmux::is_id(block),
            Chosen::Orca(_) => orca::is_block(block),
            Chosen::Cmux(_) => cmux::is_id(block),
        }
    }

    async fn trouble(&self) -> Option<String> {
        on!(self, terminal => terminal.trouble().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmux::tests::{BLOCK as CMUX_BLOCK, fake_cmux};
    use crate::orca::tests::{BLOCK, fake_orca};
    use crate::rex::tests::{calls, fake_rex};

    #[tokio::test]
    async fn tab_of_another_terminal_is_unknown_and_not_touched() {
        let (rex_directory, rex) = fake_rex("exit 3");
        let (orca_directory, orca) = fake_orca("exit 1");
        let (cmux_directory, cmux) = fake_cmux("exit 1");
        let (rex, orca, cmux) = (Chosen::Rex(rex), Chosen::Orca(orca), Chosen::Cmux(cmux));
        for (chosen, foreign) in [
            (&rex, BLOCK),
            (&rex, CMUX_BLOCK),
            (&orca, "block:1"),
            (&orca, CMUX_BLOCK),
            (&cmux, "block:1"),
            (&cmux, BLOCK),
        ] {
            assert_eq!(chosen.presence(foreign).await.unwrap(), Presence::Unknown);
            assert_eq!(chosen.find(foreign).await.unwrap(), None);
            assert!(chosen.screen(foreign).await.is_err());
            assert!(chosen.submit(foreign, "hello").await.is_err());
            assert!(chosen.close(foreign).await.is_err());
        }
        assert_eq!(calls(&rex_directory) + &calls(&orca_directory) + &calls(&cmux_directory), "");
    }

    #[tokio::test]
    async fn place_of_another_terminal_does_not_exist() {
        let (rex_directory, rex) = fake_rex("echo '{}'");
        let (_orca_directory, orca) = fake_orca("exit 1");
        let (rex, orca) = (Chosen::Rex(rex), Chosen::Orca(orca));
        assert!(!rex.has_place("orca").await.unwrap() && !rex.has_place("cmux:1").await.unwrap());
        assert_eq!(calls(&rex_directory), "");
        assert!(rex.has_place("session:1").await.unwrap());
        assert!(!orca.has_place("session:1").await.unwrap());
        assert!(orca.has_place("orca").await.unwrap());
        let (_cmux_directory, cmux) = fake_cmux("echo '{\"surfaces\":[]}'");
        let cmux = Chosen::Cmux(cmux);
        assert!(cmux.has_place("cmux:00000000-0000-0000-0000-000000000001").await.unwrap());
        assert!(!cmux.has_place("orca").await.unwrap() && !cmux.has_place("session:1").await.unwrap());
    }
}
