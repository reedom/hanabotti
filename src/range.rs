//! How far a whole project or a work of its own goes without the user, before its build starts as well as after. The
//! card in the conversation shows it. An agent can only make it shorter, and the user can take that back.
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::build::build_of;
use crate::closing;
use crate::delivery::{Step, progress};
use crate::ledger::{Ledger, PullKey};
use crate::projects::WorkKind;
use crate::questions::Refused;
use crate::reach::{ReachBy, change, first_reach, within};

/// `later_reach` is what the user chose for the build of a project before it started, `thread` is that in which they
/// asked for the work, and `range_card` is the work whose range a reply offers to change.
pub(crate) const CHANGES: &str = "
ALTER TABLE works ADD COLUMN later_reach TEXT;
ALTER TABLE works ADD COLUMN thread INTEGER;
ALTER TABLE works ADD COLUMN narrowing TEXT;
ALTER TABLE replies ADD COLUMN range_card INTEGER;
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Range {
    pub reach: Step,
    pub has_started: bool,
    /// The card stands in the thread in which the user asked for the work. Otherwise it is with the agent of the work.
    pub is_in_thread: bool,
    /// An agent made it shorter, and the user has not chosen since.
    pub narrowed: Option<Narrowed>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Narrowed {
    pub from: Step,
    pub to: Step,
    /// How far what has a range of its own goes at most.
    pub wish: Step,
    /// What the user said, as the agent quotes it.
    pub words: String,
}

/// Where in a thread the card of a work stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Card {
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
}

/// What an agent made shorter, so that the user can have it back.
#[derive(Debug, Serialize, Deserialize)]
struct Narrowing {
    from: Step,
    to: Step,
    wish: Step,
    words: String,
    pulls: Vec<Shortened<PullKey>>,
    tasks: Vec<Shortened<i64>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Shortened<T> {
    of: T,
    from: Step,
    /// Another reach than this one is a choice that the user made since.
    to: Step,
}

/// Keeps what the user had chosen, and not what an agent had left of it.
fn note<T: PartialEq>(noted: &mut Vec<Shortened<T>>, of: T, from: Step, to: Step) {
    match noted.iter_mut().find(|one| one.of == of) {
        Some(one) if one.to == from => one.to = to,
        Some(one) => (one.from, one.to) = (from, to),
        None => noted.push(Shortened { of, from, to }),
    }
}

/// A project or a work of its own.
struct Whole {
    work: i64,
    is_project: bool,
    /// Where its pull requests are.
    build: Option<i64>,
    reach: Step,
    narrowing: Option<Narrowing>,
}

fn whole(connection: &Connection, work: i64) -> Result<Option<Whole>> {
    let sql = "SELECT kind, project, reach, later_reach, narrowing FROM works WHERE id = ?1 AND removed_at IS NULL";
    type Row = (WorkKind, Option<i64>, Option<Step>, Option<Step>, Option<String>);
    let found: Option<Row> = connection
        .query_row(sql, [work], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))
        .optional()?;
    let Some((kind, project, own, later, narrowing)) = found else { return Ok(None) };
    let (build, reach) = match (kind, project) {
        (WorkKind::Build, None) => (Some(work), own),
        (WorkKind::Project, _) => match build_of(connection, work)? {
            Some(build) => {
                let sql = "SELECT reach FROM works WHERE id = ?1";
                (Some(build), connection.query_row(sql, [build], |row| row.get(0))?)
            }
            None => (None, later),
        },
        _ => return Ok(None),
    };
    let reach = match reach {
        Some(reach) => reach,
        None => first_reach(connection)?,
    };
    let narrowing: Option<Narrowing> = narrowing.map(|text| serde_json::from_str(&text)).transpose()?;
    // The user may have chosen in the answer that started the build.
    let narrowing = narrowing.filter(|one| one.to == reach);
    Ok(Some(Whole { work, is_project: kind == WorkKind::Project, build, reach, narrowing }))
}

/// None for a work whose pull requests each have a reach and nothing else, and for a build, which follows its project.
pub(crate) fn of(connection: &Connection, work: i64) -> Result<Option<Range>> {
    let Some(whole) = whole(connection, work)? else { return Ok(None) };
    let sql = "SELECT EXISTS (SELECT 1 FROM works JOIN topics ON topics.id = thread WHERE works.id = ?1)";
    Ok(Some(Range {
        reach: whole.reach,
        has_started: whole.build.is_some(),
        is_in_thread: connection.query_row(sql, [work], |row| row.get(0))?,
        narrowed: whole.narrowing.map(|Narrowing { from, to, wish, words, .. }| Narrowed { from, to, wish, words }),
    }))
}

/// How far the build of a project goes that starts while nobody asks the user.
pub(crate) fn of_new_build(connection: &Connection, project: i64) -> Result<Step> {
    let sql = "SELECT later_reach FROM works WHERE id = ?1";
    let chosen: Option<Step> = connection.query_row(sql, [project], |row| row.get(0))?;
    chosen.map_or_else(|| first_reach(connection), Ok)
}

fn narrowing_of(connection: &Connection, work: i64) -> Result<Option<(i64, Narrowing)>> {
    let sql = "SELECT coalesce(project, id) FROM works WHERE id = ?1";
    let owner = connection.query_row(sql, [work], |row| row.get(0))?;
    Ok(whole(connection, owner)?.and_then(|whole| whole.narrowing).map(|narrowing| (owner, narrowing)))
}

fn keep_narrowing(connection: &Connection, owner: i64, narrowing: &Narrowing) -> Result<()> {
    let sql = "UPDATE works SET narrowing = ?2 WHERE id = ?1";
    connection.execute(sql, params![owner, serde_json::to_string(narrowing)?])?;
    Ok(())
}

/// How far a new pull request goes at most because an agent made the work shorter, whatever it is like.
pub(crate) fn limit_of_new(connection: &Connection, work: i64) -> Result<Option<Step>> {
    Ok(narrowing_of(connection, work)?.map(|(_, narrowing)| narrowing.wish))
}

/// How far it goes when the user takes back what an agent made shorter.
pub(crate) fn reach_before(connection: &Connection, work: i64, pull: &PullKey, reach: Step) -> Result<Step> {
    let narrowing = narrowing_of(connection, work)?;
    let noted = narrowing.and_then(|(_, narrowing)| narrowing.pulls.into_iter().find(|one| one.of == *pull));
    Ok(noted.filter(|one| one.to == reach).map_or(reach, |one| one.from))
}

/// A new pull request that follows the work. `most` is how far it would go if nothing else ended earlier, so that it
/// does not pass the settings of its repository when the user has the rest back.
pub(crate) fn note_new(connection: &Connection, work: i64, pull: &PullKey, reach: Step, most: Step) -> Result<()> {
    let Some((owner, mut narrowing)) = narrowing_of(connection, work)? else { return Ok(()) };
    note(&mut narrowing.pulls, pull.clone(), most.min(narrowing.from).max(reach), reach);
    keep_narrowing(connection, owner, &narrowing)
}

/// Tasks that join a pull request make it stop where the user said, also after they have left it again and the user has
/// the rest back.
pub(crate) fn note_joined(connection: &Connection, work: i64, pull: &PullKey, joined: &[i64]) -> Result<()> {
    let Some((owner, mut narrowing)) = narrowing_of(connection, work)? else { return Ok(()) };
    let Some(noted) = narrowing.pulls.iter_mut().find(|one| one.of == *pull) else { return Ok(()) };
    for task in joined {
        let sql = "SELECT reach FROM tasks WHERE id = ?1";
        let own: Option<Step> = connection.query_row(sql, [task], |row| row.get(0))?;
        let before = narrowing.tasks.iter().find(|one| one.of == *task && Some(one.to) == own).map(|one| one.from);
        noted.from = before.or(own).map_or(noted.from, |end| noted.from.min(end));
    }
    keep_narrowing(connection, owner, &narrowing)
}

/// The user has chosen for this one since, even if that is where it stopped already.
pub(crate) fn forget_pull(connection: &Connection, work: i64, pull: &PullKey) -> Result<()> {
    let Some((owner, mut narrowing)) = narrowing_of(connection, work)? else { return Ok(()) };
    narrowing.pulls.retain(|one| one.of != *pull);
    keep_narrowing(connection, owner, &narrowing)
}

/// The same for a task.
pub(crate) fn forget_task(connection: &Connection, work: i64, task: i64) -> Result<()> {
    let Some((owner, mut narrowing)) = narrowing_of(connection, work)? else { return Ok(()) };
    narrowing.tasks.retain(|one| one.of != task);
    keep_narrowing(connection, owner, &narrowing)
}

/// The cards of a thread, the earliest first.
pub(crate) fn cards_in(connection: &Connection, topic: i64, since: i64) -> Result<Vec<Card>> {
    let sql = "SELECT id, created_at FROM works WHERE thread = ?1 AND created_at >= ?2 AND removed_at IS NULL
               ORDER BY created_at, id";
    let mut statement = connection.prepare_cached(sql)?;
    let cards = statement.query_map([topic, since], |row| Ok(Card { work: row.get(0)?, at: row.get(1)? }))?;
    Ok(cards.collect::<rusqlite::Result<_>>()?)
}

/// The user has chosen in another way.
pub(crate) fn forget_narrowing(connection: &Connection, build: i64) -> Result<()> {
    let sql = "UPDATE works SET narrowing = NULL WHERE id = (SELECT coalesce(project, id) FROM works WHERE id = ?1)";
    connection.execute(sql, [build])?;
    Ok(())
}

/// Those that have not merged, with their reach and who chose it. A closed one may open again.
fn unmerged_pulls(connection: &Connection, whole: &Whole) -> Result<Vec<(PullKey, Step, ReachBy)>> {
    let sql =
        "SELECT repo, number, reach, reach_by FROM pulls WHERE work = ?1 AND (is_open OR done = 'pull') ORDER BY rowid";
    let mut statement = connection.prepare(sql)?;
    let pulls = statement.query_map([whole.build], |row| {
        Ok((PullKey { repo: row.get(0)?, number: row.get(1)? }, row.get(2)?, row.get(3)?))
    })?;
    Ok(pulls.collect::<rusqlite::Result<_>>()?)
}

/// As far as the steps of the pull request allow.
fn bring(connection: &Connection, pull: &PullKey, wish: Step, by: ReachBy, now: i64) -> Result<Result<(), Refused>> {
    let progress = progress(connection, pull)?.with_context(|| format!("{pull} is not registered"))?;
    let reach = within(&progress, wish);
    if reach == progress.reach && crate::reach::chosen_by(connection, pull)? == by {
        return Ok(Ok(()));
    }
    change(connection, pull, reach, by, now)
}

/// Leaves the pull requests that are there alone.
fn set_whole(connection: &Connection, whole: &Whole, reach: Step) -> Result<()> {
    if whole.is_project {
        connection.execute("UPDATE works SET later_reach = ?2 WHERE id = ?1", params![whole.work, reach])?;
    }
    if let Some(build) = whole.build {
        connection.execute("UPDATE works SET reach = ?2 WHERE id = ?1", params![build, reach])?;
    }
    connection.execute("UPDATE works SET narrowing = NULL WHERE id = ?1", [whole.work])?;
    Ok(())
}

impl Ledger {
    pub fn range(&self, work: i64) -> Result<Option<Range>> {
        of(&self.connection, work)
    }

    /// The user chooses for a project or a work of its own. None takes back what an agent made shorter.
    pub fn set_range(&mut self, work: i64, reach: Option<Step>, now: i64) -> Result<Result<(), Refused>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if closing::is_closed(&transaction, work)? {
            return Ok(Err(Refused::Invalid("終えた案件の範囲は変えられません")));
        }
        let Some(mut whole) = whole(&transaction, work)? else {
            return Ok(Err(Refused::Invalid("範囲を選べる仕事ではありません")));
        };
        let narrowing = whole.narrowing.take();
        let wishes: Vec<(PullKey, Step, ReachBy)> = match (reach, narrowing) {
            (Some(reach), _) => {
                set_whole(&transaction, &whole, reach)?;
                let open = unmerged_pulls(&transaction, &whole)?.into_iter();
                open.filter(|(.., by)| *by == ReachBy::Work).map(|(pull, _, by)| (pull, reach, by)).collect()
            }
            (None, Some(narrowing)) => {
                set_whole(&transaction, &whole, narrowing.from)?;
                for task in &narrowing.tasks {
                    let sql = "UPDATE tasks SET reach = ?2 WHERE id = ?1 AND reach = ?3";
                    transaction.execute(sql, params![task.of, task.from, task.to])?;
                }
                let wish_for = |(pull, reach, by): (PullKey, Step, ReachBy)| {
                    let noted = narrowing.pulls.iter().find(|one| one.of == pull && one.to == reach);
                    noted.map(|one| (pull, one.from, by))
                };
                unmerged_pulls(&transaction, &whole)?.into_iter().filter_map(wish_for).collect()
            }
            (None, None) => return Ok(Err(Refused::Invalid("範囲は、もう別に選ばれています"))),
        };
        for (pull, wish, by) in wishes {
            if let Err(refused) = bring(&transaction, &pull, wish, by, now)? {
                return Ok(Err(refused));
            }
        }
        transaction.commit()?;
        Ok(Ok(()))
    }

    /// An agent makes it shorter because the user said so. That also holds for what has a reach of its own, because the
    /// user would not expect any of it to merge.
    pub fn narrow(&mut self, work: i64, wish: Step, words: &str, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if closing::is_closed(&transaction, work)? {
            bail!("the user has ended work {work}");
        }
        let whole = whole(&transaction, work)?.with_context(|| {
            format!("work {work} has no range of its own. The user changes that of each pull request in the app")
        })?;
        let pulls = unmerged_pulls(&transaction, &whole)?;
        // Also those that are done, because their pull request often comes later.
        let tasks: Vec<(i64, Step)> = transaction
            .prepare("SELECT id, reach FROM tasks WHERE work = ?1 AND reach IS NOT NULL ORDER BY id")?
            .query_map([whole.build], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if [whole.reach]
            .into_iter()
            .chain(pulls.iter().map(|one| one.1))
            .chain(tasks.iter().map(|one| one.1))
            .all(|reach| reach <= wish)
        {
            bail!(
                "it goes no further than {} already. An agent cannot make it go further. If the user wants that, answer them with \"range_card\": {work} in say, and they choose on the card",
                wish.short_name()
            );
        }
        let to = whole.reach.min(wish);
        set_whole(&transaction, &whole, to)?;
        let mut narrowing = whole.narrowing.unwrap_or_else(|| Narrowing {
            from: whole.reach,
            to,
            wish,
            words: String::new(),
            pulls: vec![],
            tasks: vec![],
        });
        for (pull, reach, by) in pulls {
            let lower = reach.min(wish);
            if lower < reach {
                bring(&transaction, &pull, lower, by, now)?
                    .map_err(|_| anyhow::anyhow!("the range of {pull} cannot change"))?;
            }
            if lower < reach {
                note(&mut narrowing.pulls, pull, reach, lower);
            }
        }
        for (task, reach) in tasks.into_iter().filter(|(_, reach)| *reach > wish) {
            transaction.execute("UPDATE tasks SET reach = ?2 WHERE id = ?1", params![task, wish])?;
            note(&mut narrowing.tasks, task, reach, wish);
        }
        // A second time may only be about what the user let go further since.
        let wish = narrowing.wish.min(wish);
        narrowing = Narrowing { to, wish, words: words.to_string(), ..narrowing };
        keep_narrowing(&transaction, whole.work, &narrowing)?;
        transaction.commit()?;
        Ok(())
    }

    /// The thread in which the user asked for what the agent does in this turn, or asked what it answers now. None when
    /// that was not in the app. `wanted` tells which, when there are several.
    pub fn thread_of_turn(&self, session: i64, wanted: Option<i64>) -> Result<Option<i64>> {
        if let Some(thread) = wanted {
            self.topic_of(session, thread)?;
            return Ok(Some(thread));
        }
        let sql = "WITH news AS (
                       SELECT * FROM deliveries WHERE read_at IS NOT NULL AND handled_at IS NULL
                           AND work = (SELECT work FROM sessions WHERE id = ?1 AND ended_at IS NULL)
                   )
                   SELECT topic FROM news WHERE is_from_user AND topic IS NOT NULL
                   UNION
                   SELECT asked.topic FROM news JOIN replies ON replies.question = news.question
                       JOIN deliveries AS asked ON asked.source_id = instruction WHERE asked.topic IS NOT NULL
                   ORDER BY 1";
        let threads: Vec<i64> =
            self.connection.prepare(sql)?.query_map([session], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        match threads[..] {
            [] => Ok(None),
            [thread] => Ok(Some(thread)),
            _ => {
                let names = threads.iter().map(|thread| Ok(format!("{thread} ({})", self.topic_of(session, *thread)?)));
                let names = names.collect::<Result<Vec<_>>>()?.join(", ");
                bail!(
                    "the user wrote in several threads: {names}. Add --thread THREAD for the one that asks for this work"
                )
            }
        }
    }

    /// The card of the work then stands in this thread.
    pub fn put_in_thread(&mut self, work: i64, thread: i64) -> Result<()> {
        self.connection.execute("UPDATE works SET thread = ?2 WHERE id = ?1", [work, thread])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::Instruction;
    use crate::build::tests::building;
    use crate::delivery::NewPull;
    use crate::last_step::LastStep;
    use crate::ledger::tests::{ledger, pull};
    use crate::projects::{NewTask, TaskState};
    use crate::questions::{Author, BuildPlan};
    use crate::replies::{NewReply, Window};

    const PROJECT: i64 = 1;
    const BUILD: i64 = 2;

    fn reaches(ledger: &Ledger) -> Vec<Step> {
        ledger.board().unwrap()[1].pulls.iter().map(|pull| pull.reach).collect()
    }

    /// Two pull requests that follow the work, and one for which the user chose.
    fn with_pulls() -> (tempfile::TempDir, Ledger, i64) {
        let (directory, mut ledger, _, builder) = building();
        for number in [1, 2, 3] {
            let new = NewPull {
                reach: Step::Qa,
                last: LastStep::of_repository(Step::Qa),
                ..NewPull::new(pull(number), None)
            };
            ledger.add_build_pull(builder, &new, "2026-01-01T00:00:00Z", &[], &[]).unwrap();
        }
        ledger.set_reaches(&[own(3, Step::Dev)], 2).unwrap().unwrap();
        (directory, ledger, builder)
    }

    fn own(number: u32, reach: Step) -> crate::reach::ReachChange {
        crate::reach::ReachChange { pull: pull(number), reach: Some(reach), by: ReachBy::User, is_shared: false }
    }

    #[test]
    fn choice_before_the_start_holds_for_the_build() {
        let (_directory, mut ledger) = ledger();
        let project = ledger.add_project("Exports", "Everyone", &[], Author::User, 1).unwrap();
        let range = ledger.range(project).unwrap().unwrap();
        assert_eq!((range.reach, range.has_started, range.is_in_thread), (Step::Qa, false, false));
        ledger.set_first_reach(Step::Dev).unwrap();
        assert_eq!(ledger.range(project).unwrap().unwrap().reach, Step::Dev, "nobody has chosen for it");
        ledger.set_range(project, Some(Step::Pull), 2).unwrap().unwrap();
        ledger.set_first_reach(Step::Qa).unwrap();
        let plan = BuildPlan { cwd: "/w/app".into() };
        let build = ledger.start_unasked_build(project, &plan, "Decided", 3).unwrap();
        let range = ledger.range(project).unwrap().unwrap();
        assert_eq!((range.reach, range.has_started), (Step::Pull, true));
        assert_eq!(ledger.range(build).unwrap(), None, "its project has the card");
        assert!(ledger.set_range(build, Some(Step::Qa), 4).unwrap().is_err());
    }

    #[test]
    fn choice_for_the_work_leaves_alone_what_has_its_own() {
        let (_directory, mut ledger, _) = with_pulls();
        ledger.set_range(PROJECT, Some(Step::Merge), 3).unwrap().unwrap();
        assert_eq!(reaches(&ledger), [Step::Merge, Step::Merge, Step::Dev]);
        assert_eq!(ledger.board().unwrap()[1].about.reach, Some(Step::Merge));
    }

    #[test]
    fn agent_makes_all_of_it_shorter_and_the_user_has_it_back() {
        let (_directory, mut ledger, builder) = with_pulls();
        let task = NewTask { title: "Sort".into(), paths: Some(vec![]), ..NewTask::default() };
        let task = ledger.add_task(ledger.work_of(builder).unwrap(), &task, 2).unwrap();
        ledger.set_task_reach(task, Some(Step::Merge)).unwrap().unwrap();
        ledger.narrow(PROJECT, Step::Merge, "merge only", 3).unwrap();
        assert_eq!(reaches(&ledger), [Step::Merge; 3]);
        ledger.narrow(PROJECT, Step::Pull, "only the pull request", 4).unwrap();
        assert_eq!(reaches(&ledger), [Step::Pull; 3]);
        assert_eq!(ledger.board().unwrap()[1].about.tasks[0].reach, Some(Step::Pull));
        let narrowed = ledger.range(PROJECT).unwrap().unwrap().narrowed.unwrap();
        assert_eq!(
            (narrowed.from, narrowed.to, narrowed.words.as_str()),
            (Step::Qa, Step::Pull, "only the pull request")
        );
        for wish in [Step::Pull, Step::Merge, Step::Qa] {
            let refused = ledger.narrow(PROJECT, wish, "go on", 5).unwrap_err().to_string();
            assert!(refused.contains("range_card"), "{refused}");
        }
        assert_eq!(reaches(&ledger), [Step::Pull; 3]);
        ledger.set_range(PROJECT, None, 6).unwrap().unwrap();
        assert_eq!(reaches(&ledger), [Step::Qa, Step::Qa, Step::Dev]);
        assert_eq!(ledger.board().unwrap()[1].about.tasks[0].reach, Some(Step::Merge));
        assert_eq!(ledger.range(PROJECT).unwrap().unwrap().narrowed, None);
        assert!(ledger.set_range(PROJECT, None, 7).unwrap().is_err());
    }

    #[test]
    fn what_stops_earlier_stays_where_it_is() {
        let (_directory, mut ledger, _) = with_pulls();
        let at = |number, reach, by| crate::reach::ReachChange { by, ..own(number, reach) };
        ledger.set_reaches(&[at(1, Step::Pull, ReachBy::Work)], 2).unwrap().unwrap();
        ledger.narrow(PROJECT, Step::Merge, "merge only", 3).unwrap();
        assert_eq!(reaches(&ledger), [Step::Pull, Step::Merge, Step::Merge]);
        ledger.set_range(PROJECT, None, 4).unwrap().unwrap();
        assert_eq!(reaches(&ledger), [Step::Pull, Step::Qa, Step::Dev]);
    }

    #[test]
    fn what_has_its_own_range_goes_as_far_as_the_user_said() {
        let (_directory, mut ledger, _) = with_pulls();
        ledger.set_range(PROJECT, Some(Step::Pull), 3).unwrap().unwrap();
        ledger.narrow(PROJECT, Step::Merge, "merge only", 4).unwrap();
        assert_eq!(reaches(&ledger), [Step::Pull, Step::Pull, Step::Merge]);
        let range = ledger.range(PROJECT).unwrap().unwrap();
        assert_eq!((range.reach, range.narrowed.unwrap().wish), (Step::Pull, Step::Merge));
        ledger.set_range(PROJECT, None, 5).unwrap().unwrap();
        assert_eq!(reaches(&ledger), [Step::Pull, Step::Pull, Step::Dev]);
        assert_eq!(ledger.board().unwrap()[1].pulls[2].reach_by, ReachBy::User);
    }

    #[test]
    fn nothing_new_goes_further_than_the_agent_was_told() {
        let (_directory, mut ledger, builder) = with_pulls();
        let task = NewTask { title: "Sort".into(), paths: Some(vec![]), ..NewTask::default() };
        let task = ledger.add_task(BUILD, &task, 2).unwrap();
        ledger.set_task_reach(task, Some(Step::Qa)).unwrap().unwrap();
        ledger.connection.execute("UPDATE tasks SET state = ?2 WHERE id = ?1", params![task, TaskState::Done]).unwrap();
        ledger.connection.execute("UPDATE pulls SET is_open = 0, done = 'merge' WHERE number = 3", []).unwrap();
        ledger.connection.execute("UPDATE pulls SET is_open = 0 WHERE number = 2", []).unwrap();
        ledger.narrow(PROJECT, Step::Pull, "stop", 3).unwrap();
        assert_eq!(reaches(&ledger), [Step::Pull, Step::Pull, Step::Dev], "only what has merged is past it");
        assert_eq!(ledger.board().unwrap()[1].about.tasks[0].reach, Some(Step::Pull));
        let last = LastStep::of_repository(Step::Qa);
        ledger.add_pull_like(builder, &pull(4), last, "2026-01-01T00:00:00Z", &pull(3), &[task]).unwrap();
        assert_eq!(reaches(&ledger)[3], Step::Pull);
    }

    #[test]
    fn taking_it_back_leaves_alone_what_the_user_chose_since() {
        let (_directory, mut ledger, builder) = with_pulls();
        ledger.narrow(PROJECT, Step::Pull, "stop", 3).unwrap();
        ledger.set_reaches(&[own(1, Step::Merge), own(3, Step::Merge)], 4).unwrap().unwrap();
        let new = NewPull { reach: Step::Qa, last: LastStep::of_repository(Step::Qa), ..NewPull::new(pull(4), None) };
        ledger.add_build_pull(builder, &new, "2026-01-01T00:00:00Z", &[], &[]).unwrap();
        ledger.set_range(PROJECT, None, 5).unwrap().unwrap();
        assert_eq!(reaches(&ledger), [Step::Merge, Step::Qa, Step::Merge, Step::Qa]);
    }

    #[test]
    fn taking_it_back_keeps_to_the_settings_and_to_the_same_choice() {
        let (_directory, mut ledger, builder) = with_pulls();
        ledger.narrow(PROJECT, Step::Pull, "stop", 3).unwrap();
        let last = LastStep::of_repository(Step::Qa);
        let careful = NewPull { reach: Step::Pull, last: last.clone(), ..NewPull::new(pull(4), None) };
        ledger.add_build_pull(builder, &careful, "2026-01-01T00:00:00Z", &[], &[]).unwrap();
        ledger.add_pull_like(builder, &pull(5), last.clone(), "2026-01-01T00:00:00Z", &pull(1), &[]).unwrap();
        ledger.add_pull_like(builder, &pull(6), last, "2026-01-01T00:00:00Z", &pull(4), &[]).unwrap();
        ledger.set_reaches(&[own(3, Step::Pull)], 4).unwrap().unwrap();
        ledger.set_range(PROJECT, None, 5).unwrap().unwrap();
        assert_eq!(reaches(&ledger), [Step::Qa, Step::Qa, Step::Pull, Step::Pull, Step::Qa, Step::Pull]);
    }

    #[test]
    fn taking_it_back_stops_where_a_task_that_joined_does() {
        let (_directory, mut ledger, builder) = with_pulls();
        let mut task = |reach| {
            let new = NewTask { title: "Sort".into(), paths: Some(vec![]), ..NewTask::default() };
            let task = ledger.add_task(BUILD, &new, 2).unwrap();
            ledger.set_task_reach(task, Some(reach)).unwrap().unwrap();
            task
        };
        let (ends, narrowed) = (task(Step::Pull), task(Step::Merge));
        ledger.narrow(PROJECT, Step::Pull, "stop", 3).unwrap();
        ledger.set_pull_tasks(builder, &pull(1), &[ends], 4).unwrap();
        ledger.set_pull_tasks(builder, &pull(2), &[narrowed], 4).unwrap();
        // One that has left does not let it go further either.
        ledger.set_pull_tasks(builder, &pull(1), &[], 4).unwrap();
        ledger.set_range(PROJECT, None, 5).unwrap().unwrap();
        assert_eq!(reaches(&ledger), [Step::Pull, Step::Merge, Step::Dev]);
    }

    #[test]
    fn second_time_does_not_let_new_ones_go_further() {
        let (_directory, mut ledger, builder) = with_pulls();
        ledger.narrow(PROJECT, Step::Pull, "stop", 3).unwrap();
        ledger.set_reaches(&[own(3, Step::Qa)], 4).unwrap().unwrap();
        ledger.narrow(PROJECT, Step::Merge, "merge only", 5).unwrap();
        let last = LastStep::of_repository(Step::Qa);
        ledger.add_pull_like(builder, &pull(4), last, "2026-01-01T00:00:00Z", &pull(3), &[]).unwrap();
        assert_eq!(reaches(&ledger), [Step::Pull, Step::Pull, Step::Merge, Step::Pull]);
    }

    #[test]
    fn later_choice_of_the_user_ends_what_the_agent_did() {
        let (_directory, mut ledger, _) = with_pulls();
        ledger.narrow(PROJECT, Step::Pull, "stop", 3).unwrap();
        ledger.set_build_reach(BUILD, Step::Merge).unwrap();
        ledger.set_build_reach(BUILD, Step::Pull).unwrap();
        assert_eq!(ledger.range(PROJECT).unwrap().unwrap().narrowed, None);
        ledger.narrow(PROJECT, Step::Pull, "stop", 4).unwrap_err();
    }

    fn write(ledger: &mut Ledger, id: &str, now: i64) -> i64 {
        let instruction = Instruction { text: "Begin it", ..Instruction::default() };
        ledger.instruct_with(PROJECT, &instruction, id, now).unwrap().unwrap();
        ledger.topics(PROJECT).unwrap().iter().map(|topic| topic.id).max().unwrap()
    }

    #[test]
    fn card_stands_in_the_thread_that_asked_for_the_work() {
        let (_directory, mut ledger, session, _) = building();
        assert_eq!(ledger.thread_of_turn(session, None).unwrap(), None);
        let first = write(&mut ledger, "a", 10);
        assert_eq!(ledger.thread_of_turn(session, None).unwrap(), None, "it has not read that");
        ledger.read_inbox(session, 11).unwrap();
        assert_eq!(ledger.thread_of_turn(session, None).unwrap(), Some(first));
        let second = write(&mut ledger, "b", 12);
        ledger.read_inbox(session, 13).unwrap();
        assert!(ledger.thread_of_turn(session, None).unwrap_err().to_string().contains("--thread"));
        assert_eq!(ledger.thread_of_turn(session, Some(second)).unwrap(), Some(second));
        assert!(ledger.thread_of_turn(session, Some(99)).is_err());
        ledger.finish_news(session, 14).unwrap();
        assert_eq!(ledger.thread_of_turn(session, None).unwrap(), None, "that turn has ended");

        let work = ledger.add_project("Imports", "Everyone", &[], Author::Agent, 15).unwrap();
        ledger.put_in_thread(work, first).unwrap();
        assert!(ledger.range(work).unwrap().unwrap().is_in_thread);
        let shown =
            |ledger: &Ledger, topic| ledger.conversation(Window { topic, from: None, older: false }).unwrap().cards;
        assert_eq!(shown(&ledger, first), [Card { work, at: 15 }]);
        assert_eq!(shown(&ledger, second), []);
        ledger.remove_work(work, 16).unwrap();
        assert_eq!(shown(&ledger, first), []);
    }

    #[test]
    fn answer_to_a_question_belongs_to_the_thread_that_named_it() {
        let (_directory, mut ledger, session, _) = building();
        let thread = write(&mut ledger, "a", 10);
        ledger.read_inbox(session, 11).unwrap();
        let instruction = ledger.told().unwrap()[0].id;
        let question = ledger.ask(PROJECT, &crate::questions::tests::sorting(), None, 12).unwrap().unwrap();
        let reply = NewReply { question: Some(question), ..NewReply::of("Shall I?") };
        ledger.say(session, instruction, &reply, 12).unwrap();
        ledger.finish_news(session, 13).unwrap();
        let yes = crate::questions::PromptAnswer { choices: vec![], text: "Yes".into() };
        ledger.answer(question, &crate::questions::Answer::Prompts(vec![yes]), 14).unwrap().unwrap();
        ledger.read_inbox(session, 15).unwrap();
        assert_eq!(ledger.thread_of_turn(session, None).unwrap(), Some(thread));
    }

    #[test]
    fn reply_offers_only_a_range_that_there_is() {
        let (_directory, mut ledger, session, _) = building();
        write(&mut ledger, "a", 10);
        ledger.read_inbox(session, 11).unwrap();
        let instruction = ledger.told().unwrap()[0].id;
        let with = |work| NewReply { range_card: Some(work), ..NewReply::of("Choose here") };
        assert!(ledger.say(session, instruction, &with(BUILD), 12).is_err());
        assert!(ledger.say(session, instruction, &with(99), 12).is_err());
        ledger.say(session, instruction, &with(PROJECT), 12).unwrap();
    }
}
