//! When the tasks and pull requests of a work changed, for the chart of its page.
use anyhow::Result;
use rusqlite::{Params, Row};
use serde::Serialize;

use crate::ledger::{Ledger, PullState};
use crate::projects::TaskState;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct TaskChange {
    #[cfg_attr(test, ts(type = "number"))]
    pub task: i64,
    pub state: TaskState,
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
    /// False if the task had this state already when the record began.
    pub is_start_known: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct PullChange {
    pub repo: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub number: u32,
    pub state: PullState,
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct PullStart {
    pub repo: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub number: u32,
    /// As GitHub writes it. Empty if nobody has read it.
    pub created_at: String,
}

/// The time in which the user was asked about one pull request.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct PullAsk {
    pub repo: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub number: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub from: i64,
    /// None while the question is open.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub to: Option<i64>,
}

/// The oldest comes first in each list. What happened before the record began is missing.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Times {
    pub tasks: Vec<TaskChange>,
    pub pulls: Vec<PullChange>,
    pub starts: Vec<PullStart>,
    pub asks: Vec<PullAsk>,
}

impl Ledger {
    pub fn times(&self, work: i64) -> Result<Times> {
        Ok(Times {
            tasks: self.listed(
                "SELECT task, task_changes.state, at, is_start_known FROM task_changes JOIN tasks ON tasks.id = task
                 WHERE work = ?1 ORDER BY task_changes.id",
                [work],
                |row| {
                    Ok(TaskChange {
                        task: row.get(0)?,
                        state: row.get(1)?,
                        at: row.get(2)?,
                        is_start_known: row.get(3)?,
                    })
                },
            )?,
            pulls: self
                .listed(
                    "SELECT repo, number, pull_changes.state, at FROM pull_changes JOIN pulls USING (repo, number)
                     WHERE work = ?1 ORDER BY pull_changes.id",
                    [work],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?, row.get(3)?)),
                )?
                .into_iter()
                .map(|(repo, number, state, at)| {
                    Ok(PullChange { repo, number, state: serde_json::from_value(state.into())?, at })
                })
                .collect::<Result<_>>()?,
            starts: self.listed(
                "SELECT repo, number, ifnull(status ->> '$.created_at', '') FROM pulls WHERE work = ?1 ORDER BY rowid",
                [work],
                |row| Ok(PullStart { repo: row.get(0)?, number: row.get(1)?, created_at: row.get(2)? }),
            )?,
            asks: self.listed(
                "SELECT pulls.repo, pulls.number, questions.created_at, questions.ended_at FROM questions
                     JOIN pulls ON pulls.repo = content ->> '$.pull.repo' AND pulls.number = content ->> '$.pull.number'
                 WHERE pulls.work = ?1 AND questions.state IN ('open', 'answered', 'closed')
                     AND questions.answered_by IS NOT 'rule'
                 ORDER BY questions.id",
                [work],
                |row| Ok(PullAsk { repo: row.get(0)?, number: row.get(1)?, from: row.get(2)?, to: row.get(3)? }),
            )?,
        })
    }

    fn listed<T>(
        &self,
        sql: &str,
        params: impl Params,
        read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        let mut statement = self.connection.prepare(sql)?;
        Ok(statement.query_map(params, read)?.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::building;
    use crate::delivery::{NewPull, Step};
    use crate::ledger::PullStatus;
    use crate::ledger::tests::{pull, status};
    use crate::projects::NewTask;
    use crate::questions::NewQuestion;
    use crate::questions::tests::sorting;

    #[test]
    fn times_tell_only_what_was_recorded_for_the_work() {
        let (_directory, mut ledger, _, session) = building();
        let new = NewTask { title: "Sort".into(), paths: Some(vec![]), ..NewTask::default() };
        let task = ledger.add_task(2, &new, 10).unwrap();
        ledger
            .add_task(1, &NewTask { title: "Decide".into(), state: TaskState::Running, ..NewTask::default() }, 11)
            .unwrap();
        ledger.start_task(session, task, 4, 20).unwrap();
        let new = NewPull { reach: Step::Qa, ..NewPull::new(pull(1), None) };
        ledger.add_build_pull(session, &new, "2999-01-01T00:00:00Z", &[], &[task]).unwrap();
        let open = PullStatus { created_at: "2026-12-25T01:00:00Z".into(), ..status("a", &[]) };
        ledger.save_status(&pull(1), &open, &[], 30).unwrap();
        ledger.save_status(&pull(1), &PullStatus { state: PullState::Merged, ..open }, &[], 40).unwrap();
        let about = NewQuestion { pull: Some(pull(1)), ..sorting() };
        let question = ledger.ask(2, &about, None, 50).unwrap().unwrap();
        ledger.ask(2, &NewQuestion { pull: None, ..sorting() }, None, 51).unwrap().unwrap();
        let ask = |to| PullAsk { repo: pull(1).repo, number: 1, from: 50, to };
        let times = ledger.times(2).unwrap();
        let change = |state, at| TaskChange { task, state, at, is_start_known: true };
        assert_eq!(times.tasks, [change(TaskState::Stopped, 10), change(TaskState::Running, 20)]);
        let change = |state, at| PullChange { repo: pull(1).repo, number: 1, state, at };
        assert_eq!(times.pulls, [change(PullState::Open, 30), change(PullState::Merged, 40)]);
        assert_eq!((times.starts.len(), times.starts[0].created_at.as_str()), (1, "2026-12-25T01:00:00Z"));
        assert_eq!(times.asks, [ask(None)]);
        ledger.withdraw(session, question, 60).unwrap();
        assert_eq!(ledger.times(2).unwrap().asks, [ask(Some(60))]);
        ledger.connection.execute("UPDATE questions SET answered_by = 'rule' WHERE id = ?1", [question]).unwrap();
        assert_eq!(ledger.times(2).unwrap().asks, [], "nobody asked the user");
    }
}
