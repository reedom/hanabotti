//! Which hanabotti this program belongs to. The one for trying things out has a copy of the program in its own folder,
//! and what runs from there never reaches the records and settings of the usual one, whatever the variables say.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};

use crate::apart::{Folder, Kind, Marker};

pub const FOLDER_NAME: &str = "hanabotti-trial";
const PROGRAMS: &str = "bin";
const DATA: &str = "data";
pub(crate) const PROGRAM: &str = "hanabotti";
pub(crate) const DATABASE: &str = "trial.db";
pub(crate) const SETTINGS: &str = "config.toml";

/// Stands before the number of a session, so that neither hanabotti takes an agent of the other for its own.
const SESSION_PREFIX: &str = "trial:";

pub(crate) const TRIAL: Kind = Kind {
    name: "trial",
    purpose: "trying things out",
    marker: "hanabotti-trial.json",
    files: &["trial.db", "trial.db-wal", "trial.db-shm", crate::app_key::FILE_NAME, SETTINGS],
    app: "Applications/Hanabotti お試し用.app",
};

/// The hanabotti for trying things out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trial {
    root: PathBuf,
}

impl Trial {
    pub(crate) fn at(root: PathBuf) -> Trial {
        Trial { root }
    }

    /// The one that the program at this path belongs to. The name decides even when the data is gone, because the
    /// program must not turn into the usual one then.
    fn of(program: &Path) -> Option<Trial> {
        let is =
            |path: &Path, name: &str| path.file_name().is_some_and(|one| one.eq_ignore_ascii_case(OsStr::new(name)));
        let programs = program.parent().filter(|folder| is(folder, PROGRAMS))?;
        let root = programs.parent().filter(|folder| is(folder, FOLDER_NAME))?;
        Some(Trial { root: root.to_path_buf() })
    }

    pub(crate) fn program(&self) -> PathBuf {
        self.root.join(PROGRAMS).join(PROGRAM)
    }

    pub(crate) fn data(&self) -> PathBuf {
        self.root.join(DATA)
    }

    pub(crate) fn lock_file(&self) -> PathBuf {
        self.root.join("lock")
    }

    pub(crate) fn marker(&self) -> Result<Marker> {
        Folder::at(TRIAL, &self.data())?.marker()?.context("the hanabotti for trying things out has not been started")
    }

    /// Fails without the marker, because an empty database would hide that the data is gone.
    pub(crate) fn file(&self, name: &str) -> Result<PathBuf> {
        self.marker()?;
        Ok(self.data().join(name))
    }
}

/// None in the usual hanabotti.
pub fn trial() -> Option<&'static Trial> {
    static TRIAL: OnceLock<Option<Trial>> = OnceLock::new();
    TRIAL
        .get_or_init(|| {
            let program = std::env::current_exe().ok()?;
            Trial::of(&program).or_else(|| Trial::of(&program.canonicalize().ok()?))
        })
        .as_ref()
}

/// What the variable of an agent says in this hanabotti.
pub(crate) fn session_name(session: i64) -> String {
    if trial().is_some() { format!("{SESSION_PREFIX}{session}") } else { session.to_string() }
}

pub(crate) fn session_number(name: &str) -> Result<i64> {
    let number = match (name.strip_prefix(SESSION_PREFIX), trial()) {
        (Some(number), Some(_)) => number,
        (None, None) => name,
        (Some(_), None) => {
            bail!("this agent belongs to the hanabotti for trying things out, and uses only its command")
        }
        (None, Some(_)) => bail!("this agent does not belong to the hanabotti for trying things out"),
    };
    number.parse().context("the number of the agent is not a number")
}

/// Whether an agent of the hanabotti for trying things out runs this program, although it is the usual one.
pub fn is_foreign_agent() -> bool {
    trial().is_none()
        && std::env::var(crate::agent::SESSION_VARIABLE).is_ok_and(|session| session.starts_with(SESSION_PREFIX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_of_the_program_decides() {
        let of = |path: &str| Trial::of(Path::new(path)).map(|trial| trial.root);
        assert_eq!(of("/x/hanabotti-trial/bin/hanabotti"), Some("/x/hanabotti-trial".into()));
        assert_eq!(of("/x/Hanabotti-Trial/BIN/hanabotti"), Some("/x/Hanabotti-Trial".into()));
        for usual in ["/Users/a/.local/bin/hanabotti", "/x/hanabotti-trial/hanabotti", "/x/target/debug/hanabotti"] {
            assert_eq!(of(usual), None, "{usual}");
        }
    }

    #[test]
    fn data_that_is_gone_is_an_error() {
        let directory = tempfile::tempdir().unwrap();
        let trial = Trial::at(directory.path().join(FOLDER_NAME));
        assert!(trial.file(DATABASE).is_err());
    }

    #[test]
    fn usual_program_refuses_an_agent_of_the_other() {
        assert_eq!(session_number("5").unwrap(), 5);
        assert_eq!(session_name(5), "5");
        assert!(session_number("trial:5").is_err());
    }
}
