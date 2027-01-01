//! Who chose how far a pull request goes, and how far each task lets its pull requests go.
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::closing;
use crate::delivery::{Progress, Step, chosen_reach, open_steps, progress, resume};
use crate::history;
use crate::ledger::{Ledger, PullKey};
use crate::projects::{TaskState, WorkKind};
use crate::questions::Refused;
use crate::range;

/// A task without a reach goes as far as its work.
const CHANGES: &str = "
ALTER TABLE tasks ADD COLUMN reach TEXT;
ALTER TABLE pulls ADD COLUMN reach_by TEXT NOT NULL DEFAULT 'work';
";

#[cfg(test)]
pub(crate) const UNDO: &str = "ALTER TABLE tasks DROP COLUMN reach; ALTER TABLE pulls DROP COLUMN reach_by;";

/// How far a work goes that begins while nobody asks the user how far. Most of them want all of it.
pub(crate) const FIRST_CHANGES: &str = "
CREATE TABLE first_reach (
    -- There is only one row.
    id INTEGER PRIMARY KEY CHECK (id = 1),
    reach TEXT NOT NULL
);
INSERT INTO first_reach (id, reach) VALUES (1, 'qa');
";

pub(crate) fn first_reach(connection: &Connection) -> Result<Step> {
    Ok(connection.query_row("SELECT reach FROM first_reach", [], |row| row.get(0))?)
}

/// Where the reach of a pull request comes from. A change of many leaves alone all but the first kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ReachBy {
    #[default]
    Work,
    /// From a task or another pull request with a reach of its own. A later task can still make it shorter.
    Task,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachChange {
    pub pull: PullKey,
    /// None stands for the reach of the work.
    pub reach: Option<Step>,
    pub by: ReachBy,
    /// Part of a change of many.
    pub is_shared: bool,
}

/// A step that is done cannot be taken back.
pub(crate) fn within(progress: &Progress, wish: Step) -> Step {
    wish.min(progress.last).max(progress.done)
}

/// How far new pull requests go. The agent of a project follows its build.
fn reach_of_all(connection: &Connection, work: i64) -> Result<Option<Step>> {
    let sql = "SELECT coalesce(reach, (SELECT reach FROM works AS build
                   WHERE build.project = works.id AND kind = ?2 AND removed_at IS NULL ORDER BY id DESC LIMIT 1))
               FROM works WHERE id = ?1";
    Ok(connection.query_row(sql, params![work, WorkKind::Build], |row| row.get(0))?)
}

/// Those that already go less or more far than the rest were chosen by the user.
pub(crate) fn migrate(connection: &Connection) -> Result<()> {
    connection.execute_batch(CHANGES)?;
    let pulls: Vec<(PullKey, i64, bool)> = connection
        .prepare("SELECT repo, number, work, is_open FROM pulls")?
        .query_map([], |row| Ok((PullKey { repo: row.get(0)?, number: row.get(1)? }, row.get(2)?, row.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (pull, work, is_open) in pulls {
        let (Some(all), Some(progress)) = (reach_of_all(connection, work)?, progress(connection, &pull)?) else {
            continue;
        };
        // Those that have ended were as far as the rest at their time.
        let is_going = is_open || progress.done < progress.reach;
        if is_going && within(&progress, progress.reach) != within(&progress, all) {
            set_by(connection, &pull, ReachBy::User)?;
        }
    }
    Ok(())
}

fn set_by(connection: &Connection, pull: &PullKey, by: ReachBy) -> Result<()> {
    connection.execute(
        "UPDATE pulls SET reach_by = ?3 WHERE repo = ?1 AND number = ?2",
        params![pull.repo, pull.number, by],
    )?;
    Ok(())
}

pub(crate) fn chosen_by(connection: &Connection, pull: &PullKey) -> Result<ReachBy> {
    let sql = "SELECT reach_by FROM pulls WHERE repo = ?1 AND number = ?2";
    Ok(connection.query_row(sql, params![pull.repo, pull.number], |row| row.get(0))?)
}

/// The nearest end among the tasks. `all` counts for those without one of their own. None without tasks.
fn reach_of_tasks(connection: &Connection, work: i64, tasks: &[i64], all: Step) -> Result<Option<(Step, ReachBy)>> {
    let mut found: Option<(Step, ReachBy)> = None;
    for task in tasks {
        let own: Option<Option<Step>> = connection
            .query_row("SELECT reach FROM tasks WHERE id = ?1 AND work = ?2", [*task, work], |row| row.get(0))
            .optional()?;
        let Some(own) = own else { bail!("this work has no task {task}") };
        let (reach, by) = found.unwrap_or((Step::Qa, ReachBy::Work));
        let by = if own.is_some() { ReachBy::Task } else { by };
        found = Some((reach.min(own.unwrap_or(all)), by));
    }
    Ok(found)
}

/// Without its tasks, a pull request could go further than the user lets one of them go. A task that is done counts
/// until it has a pull request, because that often comes after it.
fn require_tasks(connection: &Connection, work: i64, pull: &PullKey, tasks: &[i64]) -> Result<()> {
    if !tasks.is_empty() {
        return Ok(());
    }
    let sql = "SELECT id, title FROM tasks WHERE work = ?1 AND reach IS NOT NULL
                   AND (state <> ?2 OR NOT EXISTS (SELECT 1 FROM task_pulls JOIN pulls USING (repo, number)
                       WHERE task = id AND status ->> '$.state' IS NOT 'closed')) ORDER BY id";
    let own: Vec<(i64, String)> = connection
        .prepare(sql)?
        .query_map(params![work, TaskState::Done], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if own.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = own.iter().map(|(id, title)| format!("{id} ({title})")).collect();
    bail!(
        "the user chose for these tasks how far their pull requests go: {}. Say which tasks went into {pull}, whether these or others: add \"--task TASK\" to this command, once for each",
        names.join(", ")
    );
}

/// How far a new pull request with these tasks goes. `all` is what the work, or the pull request that it is like, says.
pub(crate) fn reach_of_new(
    connection: &Connection,
    work: i64,
    pull: &PullKey,
    tasks: &[i64],
    all: Step,
) -> Result<(Step, ReachBy)> {
    require_tasks(connection, work, pull, tasks)?;
    Ok(reach_of_tasks(connection, work, tasks, all)?.unwrap_or((all, ReachBy::Work)))
}

pub(crate) fn change(
    connection: &Connection,
    pull: &PullKey,
    reach: Step,
    by: ReachBy,
    now: i64,
) -> Result<Result<(), Refused>> {
    let Some(progress) = progress(connection, pull)? else {
        return Ok(Err(Refused::Invalid("登録されていない PR です")));
    };
    if reach > progress.last {
        return Ok(Err(Refused::Invalid("この PR は、そこまで進められません")));
    }
    let work = work_of(connection, pull)?;
    if closing::is_closed(connection, work)? {
        return Ok(Err(Refused::Invalid("終えた案件の PR の範囲は変えられません")));
    }
    let was_open = open_steps(connection, work, false)?.contains(pull);
    connection.execute(
        "UPDATE pulls SET reach = ?3, reach_by = ?4, is_ended = 0 WHERE repo = ?1 AND number = ?2",
        params![pull.repo, pull.number, reach, by],
    )?;
    if progress.done >= Step::Merge && reach <= progress.done {
        connection.execute(
            "UPDATE pulls SET wake_at = NULL WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number],
        )?;
    }
    if !was_open && open_steps(connection, work, false)?.contains(pull) {
        resume(connection, pull, now)?;
    }
    Ok(Ok(()))
}

fn work_of(connection: &Connection, pull: &PullKey) -> Result<i64> {
    let sql = "SELECT work FROM pulls WHERE repo = ?1 AND number = ?2";
    Ok(connection.query_row(sql, params![pull.repo, pull.number], |row| row.get(0))?)
}

/// Tasks that join a pull request make it stop where they do. They never let it go further.
fn shorten(connection: &Connection, work: i64, pull: &PullKey, joined: &[i64], now: i64) -> Result<()> {
    let by = chosen_by(connection, pull)?;
    let (Some(all), Some(progress)) = (chosen_reach(connection, work)?, progress(connection, pull)?) else {
        return Ok(());
    };
    let Some((wish, from)) = reach_of_tasks(connection, work, joined, all)? else { return Ok(()) };
    if by == ReachBy::User {
        return Ok(());
    }
    range::note_joined(connection, work, pull, joined)?;
    let reach = within(&progress, wish);
    let by = if from == ReachBy::Task { from } else { by };
    if reach >= progress.reach {
        return set_by(connection, pull, by);
    }
    change(connection, pull, reach, by, now)?.map_err(|_| anyhow::anyhow!("the range of {pull} cannot change"))
}

impl Ledger {
    /// Changes all of them, or nothing.
    pub fn set_reaches(&mut self, changes: &[ReachChange], now: i64) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for ReachChange { pull, reach, by, is_shared } in changes {
            let Some(progress) = progress(&transaction, pull)? else {
                return Ok(Err(Refused::Invalid("登録されていない PR です")));
            };
            // The page may not know yet that the user or a task has chosen for it.
            if *is_shared && chosen_by(&transaction, pull)? != ReachBy::Work {
                continue;
            }
            let reach = match reach {
                Some(reach) => *reach,
                None => match reach_of_all(&transaction, work_of(&transaction, pull)?)? {
                    Some(all) => within(&progress, all),
                    None => return Ok(Err(Refused::Invalid("この仕事には、全体の範囲がありません"))),
                },
            };
            if let Err(refused) = change(&transaction, pull, reach, *by, now)? {
                return Ok(Err(refused));
            }
            range::forget_pull(&transaction, work_of(&transaction, pull)?, pull)?;
        }
        transaction.commit()?;
        Ok(Ok(()))
    }

    /// How far the work goes that begins while nobody asks the user how far.
    pub fn first_reach(&self) -> Result<Step> {
        first_reach(&self.connection)
    }

    /// Leaves alone what has begun.
    pub fn set_first_reach(&mut self, reach: Step) -> Result<()> {
        self.connection.execute("UPDATE first_reach SET reach = ?1", [reach])?;
        Ok(())
    }

    /// How far the pull request goes that the task will go into. None stands for the reach of the work.
    pub fn set_task_reach(&mut self, task: i64, reach: Option<Step>) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found: Option<(i64, TaskState, bool)> = transaction
            .query_row(
                "SELECT work, state, EXISTS (SELECT 1 FROM task_pulls JOIN pulls USING (repo, number)
                     WHERE task = tasks.id AND status ->> '$.state' IS NOT 'closed')
                 FROM tasks JOIN works ON works.id = work WHERE tasks.id = ?1 AND kind = ?2 AND removed_at IS NULL",
                params![task, WorkKind::Build],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((work, state, has_pull)) = found else {
            return Ok(Err(Refused::Invalid("範囲を選べる作業ではありません")));
        };
        if closing::is_closed(&transaction, work)? {
            return Ok(Err(Refused::Invalid("終えた案件の作業の範囲は変えられません")));
        }
        if state == TaskState::Done {
            return Ok(Err(Refused::Invalid("済んだ作業の範囲は変えられません")));
        }
        // It would look as if that one stopped there.
        if has_pull {
            return Ok(Err(Refused::Invalid("この作業には PR ができています。範囲は PR で選んでください")));
        }
        transaction.execute("UPDATE tasks SET reach = ?2 WHERE id = ?1", params![task, reach])?;
        range::forget_task(&transaction, work, task)?;
        transaction.commit()?;
        Ok(Ok(()))
    }

    /// Works for tasks that are done as well, because the pull request often comes after them.
    pub fn set_pull_tasks(&mut self, session: i64, pull: &PullKey, tasks: &[i64], now: i64) -> Result<()> {
        let work = self.work_of(session)?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The agent names the earlier ones again. The user may have chosen for the pull request since.
        let joined = history::set_tasks(&transaction, work, pull, tasks)?;
        shorten(&transaction, work, pull, &joined, now)?;
        transaction.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::building;
    use crate::delivery::NewPull;
    use crate::last_step::LastStep;
    use crate::ledger::tests::{pull, status};
    use crate::ledger::{PullState, PullStatus};
    use crate::projects::NewTask;

    const BUILD: i64 = 2;
    const DATES: &str = "2999-01-01T00:00:00Z";
    const NOW: i64 = 5;

    fn task(ledger: &mut Ledger, reach: Option<Step>) -> i64 {
        let new = NewTask { title: "Compare".into(), paths: Some(vec![]), ..NewTask::default() };
        let task = ledger.add_task(BUILD, &new, 1).unwrap();
        ledger.set_task_reach(task, reach).unwrap().unwrap();
        task
    }

    fn add(ledger: &mut Ledger, session: i64, number: u32, tasks: &[i64]) -> Result<()> {
        let new = NewPull { reach: Step::Qa, ..NewPull::new(pull(number), None) };
        ledger.add_build_pull(session, &new, DATES, &[], tasks)
    }

    fn reach(ledger: &Ledger, number: u32) -> (Step, ReachBy) {
        let board = ledger.board().unwrap();
        let card = board.iter().flat_map(|work| &work.pulls).find(|card| card.number == number).unwrap();
        (card.reach, card.reach_by)
    }

    fn pick(number: u32, reach: Option<Step>, by: ReachBy) -> ReachChange {
        ReachChange { pull: pull(number), reach, by, is_shared: false }
    }

    fn for_all(number: u32, reach: Step) -> ReachChange {
        ReachChange { is_shared: true, ..pick(number, Some(reach), ReachBy::Work) }
    }

    #[test]
    fn nearest_end_among_the_tasks_counts() {
        let (_directory, mut ledger, _, session) = building();
        let (short, long, same) =
            (task(&mut ledger, Some(Step::Pull)), task(&mut ledger, Some(Step::Qa)), task(&mut ledger, None));
        ledger.set_build_reach(BUILD, Step::Dev).unwrap();
        for (number, tasks, expected) in [
            (1, vec![short, long, same], (Step::Pull, ReachBy::Task)),
            (2, vec![long, same], (Step::Dev, ReachBy::Task)),
            (3, vec![long], (Step::Qa, ReachBy::Task)),
            (4, vec![same], (Step::Dev, ReachBy::Work)),
        ] {
            add(&mut ledger, session, number, &tasks).unwrap();
            assert_eq!(reach(&ledger, number), expected, "{number}");
        }
        let limited = NewPull { reach: Step::Merge, ..NewPull::new(pull(5), None) };
        ledger.add_build_pull(session, &limited, DATES, &[], &[long]).unwrap();
        assert_eq!(reach(&ledger, 5).0, Step::Merge, "the settings of the repository still count");
    }

    #[test]
    fn pull_names_its_tasks_while_one_has_its_own_end() {
        let (_directory, mut ledger, _, session) = building();
        let same = task(&mut ledger, None);
        add(&mut ledger, session, 1, &[]).unwrap();
        let short = task(&mut ledger, Some(Step::Pull));
        for state in [TaskState::Stopped, TaskState::Done] {
            ledger.set_task(BUILD, short, state, None, 2).unwrap();
            let refused = add(&mut ledger, session, 2, &[]).unwrap_err().to_string();
            assert!(refused.contains(&format!("{short} (Compare)")) && refused.contains("--task"), "{refused}");
            let refused = ledger
                .add_pull_like(session, &pull(2), LastStep::of_repository(Step::Qa), DATES, &pull(1), &[])
                .unwrap_err();
            assert!(refused.to_string().contains("--task"), "{refused}");
        }
        add(&mut ledger, session, 2, &[same]).unwrap();
        add(&mut ledger, session, 3, &[short]).unwrap();
        add(&mut ledger, session, 4, &[]).unwrap();
        assert_eq!(reach(&ledger, 3), (Step::Pull, ReachBy::Task));
        assert_eq!(reach(&ledger, 4), (Step::Qa, ReachBy::Work));
        let closed = PullStatus { state: PullState::Closed, ..status("a", &[]) };
        ledger.save_status(&pull(3), &closed, &[], NOW).unwrap();
        assert!(add(&mut ledger, session, 5, &[]).is_err(), "another one will take its place");
    }

    #[test]
    fn task_that_joins_only_shortens() {
        let (_directory, mut ledger, _, session) = building();
        let (short, long, same) =
            (task(&mut ledger, Some(Step::Merge)), task(&mut ledger, Some(Step::Qa)), task(&mut ledger, None));
        add(&mut ledger, session, 1, &[same]).unwrap();
        ledger.set_build_reach(BUILD, Step::Pull).unwrap();
        ledger.set_pull_tasks(session, &pull(1), &[same], NOW).unwrap();
        assert_eq!(reach(&ledger, 1), (Step::Qa, ReachBy::Work), "no task has joined");
        ledger.set_pull_tasks(session, &pull(1), &[same, short], NOW).unwrap();
        assert_eq!(reach(&ledger, 1), (Step::Merge, ReachBy::Task));
        ledger.set_pull_tasks(session, &pull(1), &[same, short, long], NOW).unwrap();
        ledger.set_pull_tasks(session, &pull(1), &[long], NOW).unwrap();
        assert_eq!(reach(&ledger, 1), (Step::Merge, ReachBy::Task));
    }

    #[test]
    fn choice_of_the_user_for_a_pull_comes_first() {
        let (_directory, mut ledger, _, session) = building();
        let (short, same) = (task(&mut ledger, Some(Step::Pull)), task(&mut ledger, None));
        add(&mut ledger, session, 1, &[same]).unwrap();
        ledger.set_reaches(&[pick(1, Some(Step::Dev), ReachBy::User)], NOW).unwrap().unwrap();
        ledger.set_pull_tasks(session, &pull(1), &[same, short], NOW).unwrap();
        assert_eq!(reach(&ledger, 1), (Step::Dev, ReachBy::User));
        // As the rest again, and the agent names the same tasks again.
        ledger.set_reaches(&[pick(1, None, ReachBy::Work)], NOW).unwrap().unwrap();
        ledger.set_pull_tasks(session, &pull(1), &[same, short], NOW).unwrap();
        assert_eq!(reach(&ledger, 1), (Step::Qa, ReachBy::Work));
    }

    #[test]
    fn like_takes_over_the_end_and_that_it_is_its_own() {
        let (_directory, mut ledger, _, session) = building();
        add(&mut ledger, session, 1, &[]).unwrap();
        add(&mut ledger, session, 2, &[]).unwrap();
        ledger.set_reaches(&[pick(1, Some(Step::Dev), ReachBy::User)], NOW).unwrap().unwrap();
        ledger.set_build_reach(BUILD, Step::Pull).unwrap();
        ledger.add_pull_like(session, &pull(3), LastStep::of_repository(Step::Qa), DATES, &pull(1), &[]).unwrap();
        assert_eq!(reach(&ledger, 3), (Step::Dev, ReachBy::Task));
        ledger.add_pull_like(session, &pull(4), LastStep::of_repository(Step::Qa), DATES, &pull(2), &[]).unwrap();
        assert_eq!(reach(&ledger, 4), (Step::Pull, ReachBy::Work), "new ones follow the rest");
        let short = task(&mut ledger, Some(Step::Pull));
        ledger.add_pull_like(session, &pull(5), LastStep::of_repository(Step::Qa), DATES, &pull(1), &[short]).unwrap();
        ledger.set_pull_tasks(session, &pull(3), &[short], NOW).unwrap();
        for number in [3, 5] {
            assert_eq!(reach(&ledger, number), (Step::Pull, ReachBy::Task), "{number}");
        }
    }

    #[test]
    fn change_of_many_leaves_the_chosen_ones_alone_and_can_be_taken_back() {
        let (_directory, mut ledger, _, session) = building();
        let short = task(&mut ledger, Some(Step::Pull));
        add(&mut ledger, session, 1, &[short]).unwrap();
        for number in [2, 3] {
            add(&mut ledger, session, number, &[short]).unwrap();
        }
        ledger
            .set_reaches(&[pick(2, Some(Step::Merge), ReachBy::User), pick(3, None, ReachBy::Work)], NOW)
            .unwrap()
            .unwrap();
        let all = |ledger: &Ledger| [1, 2, 3].map(|number| reach(ledger, number));
        let own = [(Step::Pull, ReachBy::Task), (Step::Merge, ReachBy::User)];
        let before = all(&ledger);
        assert_eq!(before, [own[0], own[1], (Step::Qa, ReachBy::Work)]);
        ledger.set_reaches(&[1, 2, 3].map(|number| for_all(number, Step::Dev)), NOW).unwrap().unwrap();
        assert_eq!(all(&ledger), [own[0], own[1], (Step::Dev, ReachBy::Work)]);
        ledger.set_reaches(&[pick(1, Some(Step::Qa), ReachBy::User)], NOW).unwrap().unwrap();
        let back = [1, 2, 3].map(|number| {
            let (reach, by) = before[number as usize - 1];
            pick(number, Some(reach), by)
        });
        ledger.set_reaches(&back, NOW).unwrap().unwrap();
        assert_eq!(all(&ledger), before);
    }

    #[test]
    fn same_as_the_rest_stays_within_what_the_pull_can_do() {
        let (_directory, mut ledger, _, session) = building();
        for number in [1, 2] {
            add(&mut ledger, session, number, &[]).unwrap();
            ledger.set_reaches(&[pick(number, Some(Step::Dev), ReachBy::User)], NOW).unwrap().unwrap();
        }
        ledger.set_last(&pull(1), &LastStep::of_repository(Step::Merge)).unwrap();
        ledger.set_done(&pull(2), Step::Merge).unwrap();
        ledger.set_reaches(&[pick(1, None, ReachBy::Work)], NOW).unwrap().unwrap();
        ledger.set_build_reach(BUILD, Step::Pull).unwrap();
        ledger.set_reaches(&[pick(2, None, ReachBy::Work)], NOW).unwrap().unwrap();
        assert_eq!([1, 2].map(|number| reach(&ledger, number)), [(Step::Merge, ReachBy::Work); 2]);
    }

    #[test]
    fn end_of_a_task_is_chosen_before_its_pull() {
        let (_directory, mut ledger, _, session) = building();
        let (first, done) = (task(&mut ledger, None), task(&mut ledger, Some(Step::Merge)));
        add(&mut ledger, session, 1, &[first]).unwrap();
        ledger.set_task(BUILD, done, TaskState::Done, None, 2).unwrap();
        for one in [first, done, 99] {
            assert!(ledger.set_task_reach(one, Some(Step::Pull)).unwrap().is_err(), "{one}");
        }
        let tasks = ledger.board().unwrap().remove(1).about.tasks;
        assert_eq!(tasks.iter().map(|task| task.reach).collect::<Vec<_>>(), [None, Some(Step::Merge)]);
    }

    #[test]
    fn earlier_version_tells_the_chosen_ones_by_their_end() {
        let (directory, mut ledger, _, session) = building();
        for number in [1, 2, 3, 4, 5, 7] {
            add(&mut ledger, session, number, &[]).unwrap();
        }
        // It ended before the rest went further.
        ledger.set_reaches(&[pick(7, Some(Step::Merge), ReachBy::Work)], NOW).unwrap().unwrap();
        ledger.set_done(&pull(7), Step::Merge).unwrap();
        let merged = PullStatus { state: PullState::Merged, ..status("a", &[]) };
        ledger.save_status(&pull(7), &merged, &[], NOW).unwrap();
        ledger.set_build_reach(BUILD, Step::Dev).unwrap();
        ledger.set_reaches(&[pick(2, Some(Step::Dev), ReachBy::Work)], NOW).unwrap().unwrap();
        ledger.set_last(&pull(3), &LastStep::of_repository(Step::Merge)).unwrap();
        ledger.set_reaches(&[pick(4, Some(Step::Qa), ReachBy::Work)], NOW).unwrap().unwrap();
        ledger.set_done(&pull(4), Step::Qa).unwrap();
        ledger.set_reaches(&[pick(5, Some(Step::Pull), ReachBy::Work)], NOW).unwrap().unwrap();
        let single = ledger.add_work("Label", 1).unwrap();
        ledger.add_pull(single, &pull(6), None).unwrap();
        let path = directory.path().join("data/test.db");
        ledger
            .connection
            .execute_batch(&format!("{}{}{UNDO} PRAGMA user_version = 51;", crate::last_step::UNDO, crate::waits::UNDO))
            .unwrap();
        drop(ledger);
        let ledger = Ledger::open(&path).unwrap();
        let by = [1, 2, 3, 4, 5, 6, 7].map(|number| reach(&ledger, number).1);
        let (work, user) = (ReachBy::Work, ReachBy::User);
        assert_eq!(by, [user, work, work, work, user, work, work]);
    }
}
