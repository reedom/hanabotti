//! The last step that the settings allow for a pull request, and why there is none after it.
use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::delivery::Step;
use crate::ledger::Unlisted;

/// None when the reason is not known yet, until the next look at GitHub.
pub(crate) const CHANGES: &str = "ALTER TABLE pulls ADD COLUMN last_reason TEXT;";

#[cfg(test)]
pub(crate) const UNDO: &str = "ALTER TABLE pulls DROP COLUMN last_reason;";

/// A pull request can change thousands of files, and each of them would be in every answer about the board.
const NAMED_PATHS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LastReason {
    /// The settings name the last step of the repository.
    Settings,
    /// It changes `count` files outside of `safe_paths`. `paths` are the first ones.
    Outside { paths: Vec<String>, count: usize },
    /// GitHub does not say where a renamed file was before.
    Renamed,
    /// GitHub lists only some of the changed files.
    TooMany,
    /// GitHub has not said yet which files change.
    Unread,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastStep {
    pub last: Step,
    /// None when every step exists.
    #[serde(rename = "last_reason")]
    pub reason: Option<LastReason>,
}

impl LastStep {
    pub fn of_repository(last: Step) -> LastStep {
        LastStep { last, reason: (last != Step::Qa).then_some(LastReason::Settings) }
    }

    pub(crate) fn at_the_pull(reason: LastReason) -> LastStep {
        LastStep { last: Step::Pull, reason: Some(reason) }
    }

    /// As the database has it.
    pub(crate) fn reason_text(&self) -> Result<Option<String>> {
        Ok(self.reason.as_ref().map(serde_json::to_string).transpose()?)
    }
}

impl LastReason {
    pub(crate) fn outside(paths: &[&String]) -> LastReason {
        let named = paths.iter().take(NAMED_PATHS).map(|path| path.to_string()).collect();
        LastReason::Outside { paths: named, count: paths.len() }
    }
}

impl From<Unlisted> for LastReason {
    fn from(unlisted: Unlisted) -> LastReason {
        match unlisted {
            Unlisted::Renamed => LastReason::Renamed,
            Unlisted::TooMany => LastReason::TooMany,
        }
    }
}
