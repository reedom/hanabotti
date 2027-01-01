//! The last step that the settings allow for a pull request, why there is none after it, and what the user allows for one
//! pull request in spite of them.
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::delivery::Step;
use crate::ledger::{Ledger, PullKey, Unlisted};
use crate::questions::{Refused, word};
use crate::reach::{self, ReachBy};

/// None when the reason is not known yet, until the next look at GitHub.
pub(crate) const CHANGES: &str = "ALTER TABLE pulls ADD COLUMN last_reason TEXT;";

/// `allowed_paths` are the files outside of `safe_paths` that the user saw and allowed. The reasons from before name only
/// some of the files, so the next look at GitHub writes them again.
pub(crate) const ALLOWED_CHANGES: &str = "
ALTER TABLE pulls ADD COLUMN allowed_paths TEXT;
UPDATE pulls SET last_reason = NULL;
";

/// The later versions are so small that they go with this one.
#[cfg(test)]
pub(crate) const UNDO: &str = "
DROP TABLE production_pulls;
DROP TABLE production_items;
DROP TABLE releases;
ALTER TABLE threads DROP COLUMN waiting_since;
ALTER TABLE threads DROP COLUMN is_looked_at;
ALTER TABLE threads DROP COLUMN heard_by;
ALTER TABLE threads DROP COLUMN looked_on;
ALTER TABLE works DROP COLUMN later_reach;
ALTER TABLE works DROP COLUMN thread;
ALTER TABLE works DROP COLUMN narrowing;
ALTER TABLE replies DROP COLUMN range_card;
DROP TABLE first_reach;
DROP TABLE limit_waits;
ALTER TABLE pulls DROP COLUMN last_reason;
ALTER TABLE pulls DROP COLUMN allowed_paths;
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LastReason {
    /// The settings name the last step of the repository.
    Settings,
    /// It changes these files outside of `safe_paths`. `added` are those that came after the user had allowed the others.
    /// `beyond` is the last step of the repository, which the user can let it go to.
    Outside { paths: Vec<String>, added: Vec<String>, beyond: Step },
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

impl From<Unlisted> for LastReason {
    fn from(unlisted: Unlisted) -> LastReason {
        match unlisted {
            Unlisted::Renamed => LastReason::Renamed,
            Unlisted::TooMany => LastReason::TooMany,
        }
    }
}

/// The files that the user allowed for the pull request, and nothing for one that is not registered.
pub(crate) fn allowed_paths(connection: &Connection, pull: &PullKey) -> Result<Vec<String>> {
    let sql = "SELECT allowed_paths FROM pulls WHERE repo = ?1 AND number = ?2";
    let paths: Option<Option<String>> =
        connection.query_row(sql, params![pull.repo, pull.number], |row| row.get(0)).optional()?;
    Ok(paths.flatten().map(|paths| serde_json::from_str(&paths)).transpose()?.unwrap_or_default())
}

pub(crate) fn save(connection: &Connection, pull: &PullKey, end: &LastStep) -> Result<()> {
    connection.execute(
        "UPDATE pulls SET last = ?3, last_reason = ?4
         WHERE repo = ?1 AND number = ?2 AND (last <> ?3 OR last_reason IS NOT ?4)",
        params![pull.repo, pull.number, word(&end.last)?, end.reason_text()?],
    )?;
    Ok(())
}

/// The last step and its reason, for one that is open.
fn open_end(connection: &Connection, pull: &PullKey) -> Result<Option<LastStep>> {
    let sql = "SELECT last, last_reason FROM pulls WHERE repo = ?1 AND number = ?2 AND is_open";
    let found: Option<(Step, Option<String>)> =
        connection.query_row(sql, params![pull.repo, pull.number], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
    let Some((last, reason)) = found else { return Ok(None) };
    Ok(Some(LastStep { last, reason: reason.map(|reason| serde_json::from_str(&reason)).transpose()? }))
}

fn save_allowed(connection: &Connection, pull: &PullKey, paths: Option<&[String]>) -> Result<()> {
    connection.execute(
        "UPDATE pulls SET allowed_paths = ?3 WHERE repo = ?1 AND number = ?2",
        params![pull.repo, pull.number, paths.map(serde_json::to_string).transpose()?],
    )?;
    Ok(())
}

impl Ledger {
    /// Writes what the settings say after a look at GitHub. When files came that the user has not seen, the pull request
    /// must not go on by itself once they are allowed as well, so its range goes back.
    pub fn set_last(&mut self, pull: &PullKey, end: &LastStep) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        save(&transaction, pull, end)?;
        if matches!(&end.reason, Some(LastReason::Outside { added, .. }) if !added.is_empty()) {
            transaction.execute(
                "UPDATE pulls SET reach = ?3, reach_by = ?4 WHERE repo = ?1 AND number = ?2 AND reach <> ?3",
                params![pull.repo, pull.number, Step::Pull, ReachBy::User],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn allowed_paths(&self, pull: &PullKey) -> Result<Vec<String>> {
        allowed_paths(&self.connection, pull)
    }

    /// Lets the user choose a range for a pull request that changes files outside of `safe_paths`. `seen` are the files that
    /// the page showed. Nothing goes on until the user chooses the range.
    pub fn allow_outside(&mut self, pull: &PullKey, seen: &[String], now: i64) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let end = open_end(&transaction, pull)?;
        let Some(LastStep { reason: Some(LastReason::Outside { paths, beyond, .. }), .. }) = end else {
            return Ok(Err(Refused::Invalid(
                "フォルダの外のどのファイルを変えるかが分かっている、開いている PR だけを認められます",
            )));
        };
        if paths.iter().any(|path| !seen.contains(path)) {
            return Ok(Err(Refused::Invalid(
                "確かめている間に、フォルダの外のファイルが増えました。増えたファイルを確かめてください",
            )));
        }
        save_allowed(&transaction, pull, Some(&paths))?;
        save(&transaction, pull, &LastStep::of_repository(beyond))?;
        if let Err(refused) = reach::change(&transaction, pull, Step::Pull, ReachBy::User, now)? {
            return Ok(Err(refused));
        }
        transaction.commit()?;
        Ok(Ok(()))
    }

    /// Takes back what the user allowed. The next look at GitHub says which files it changes now.
    pub fn forbid_outside(&mut self, pull: &PullKey, now: i64) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let paths = allowed_paths(&transaction, pull)?;
        let Some(end) = open_end(&transaction, pull)?.filter(|_| !paths.is_empty()) else {
            return Ok(Err(Refused::Invalid("認めてある、開いている PR だけを元に戻せます")));
        };
        save_allowed(&transaction, pull, None)?;
        let outside = |paths, beyond| LastReason::Outside { paths, added: vec![], beyond };
        let reason = match end.reason {
            Some(LastReason::Outside { paths, beyond, .. }) => outside(paths, beyond),
            None | Some(LastReason::Settings) => outside(paths, end.last),
            // Nobody knows its files now, so there is nothing that the user could allow again.
            Some(unknown) => unknown,
        };
        save(&transaction, pull, &LastStep::at_the_pull(reason))?;
        if let Err(refused) = reach::change(&transaction, pull, Step::Pull, ReachBy::User, now)? {
            return Ok(Err(refused));
        }
        transaction.commit()?;
        Ok(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::NewPull;

    #[test]
    fn taking_it_back_offers_nothing_while_the_files_are_unknown() {
        let directory = tempfile::tempdir().unwrap();
        let mut ledger = Ledger::open(&directory.path().join("test.db")).unwrap();
        let pull = PullKey { repo: "acme/app".into(), number: 1 };
        ledger.register("Label", &[NewPull::new(pull.clone(), None)], 1).unwrap();
        let paths = vec!["deploy/a.yaml".to_string()];
        let outside = LastReason::Outside { paths: paths.clone(), added: vec![], beyond: Step::Merge };
        let last_reason = |ledger: &Ledger| ledger.board().unwrap().remove(0).pulls.remove(0).last_reason;
        ledger.set_last(&pull, &LastStep::at_the_pull(outside.clone())).unwrap();
        ledger.allow_outside(&pull, &paths, 2).unwrap().unwrap();
        assert_eq!(last_reason(&ledger), Some(LastReason::Settings));
        ledger.forbid_outside(&pull, 3).unwrap().unwrap();
        assert_eq!(last_reason(&ledger), Some(outside));

        ledger.allow_outside(&pull, &paths, 4).unwrap().unwrap();
        ledger.set_last(&pull, &LastStep::at_the_pull(LastReason::Unread)).unwrap();
        ledger.forbid_outside(&pull, 5).unwrap().unwrap();
        assert_eq!(last_reason(&ledger), Some(LastReason::Unread));
        assert!(ledger.allowed_paths(&pull).unwrap().is_empty());
        assert!(ledger.allow_outside(&pull, &paths, 6).unwrap().is_err());
    }
}
