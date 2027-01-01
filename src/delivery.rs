//! How far a pull request goes without the user, and how far it has come.
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::build;
use crate::history;
use crate::last_step::{LastReason, LastStep};
use crate::ledger::{
    CheckState, DeliveryKind, Ledger, NewDelivery, PullKey, PullState, PullStatus, insert_pull, save_status,
};
use crate::look_again;
use crate::pause;
use crate::production;
use crate::projects::WorkKind;
#[cfg(test)]
use crate::questions::Refused;
use crate::questions::{self, Choice, LOOK_MYSELF, MERGE_AGAIN, NewQuestion, Prompt, QuestionKind, from_word, word};
use crate::range;
#[cfg(test)]
use crate::reach::ReachChange;
use crate::reach::{self, ReachBy};
use crate::routing;
use crate::waits;
use crate::without_ci::Permission;

/// GitHub may show a merge a moment after it said so.
const MERGE_LIMIT_MS: i64 = 75_000;
const ERROR_LENGTH: usize = 500;
/// An agent that waits for a deployment without a time would wait forever.
const QUIET_LIMIT_MS: i64 = 60 * 60_000;

/// In the order in which a pull request takes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Pull,
    Merge,
    Dev,
    Qa,
}

impl Step {
    /// As the buttons of the page call it.
    pub fn short_name(self) -> &'static str {
        match self {
            Step::Pull => "PR 作成",
            Step::Merge => "マージ",
            Step::Dev => "dev 確認",
            Step::Qa => "QA 確認",
        }
    }

    pub fn next(self) -> Option<Step> {
        match self {
            Step::Pull => Some(Step::Merge),
            Step::Merge => Some(Step::Dev),
            Step::Dev => Some(Step::Qa),
            Step::Qa => None,
        }
    }

    fn before(self) -> Option<Step> {
        [Step::Pull, Step::Merge, Step::Dev].into_iter().find(|step| step.next() == Some(self))
    }
}

fn qa() -> Step {
    Step::Qa
}

/// The rules of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// How far new pull requests go without the user.
    #[serde(default = "qa")]
    pub reach: Step,
    /// The last step that exists. Nobody can go further.
    #[serde(default = "qa")]
    pub last: Step,
    /// Folders, where "*" stands for one name. A pull request that changes anything else ends with its
    /// creation, for example because it reaches production.
    #[serde(default)]
    pub safe_paths: Option<Vec<String>>,
    /// Settings still have it, and refusing it would keep the whole file from loading.
    #[serde(default, rename = "guide")]
    pub(crate) _guide: Option<String>,
}

impl Default for Policy {
    fn default() -> Policy {
        Policy { reach: Step::Qa, last: Step::Qa, safe_paths: None, _guide: None }
    }
}

fn is_inside(path: &str, folder: &str) -> bool {
    let mut names = path.split('/');
    let is_match = folder.split('/').all(|part| names.next().is_some_and(|name| part == "*" || part == name));
    is_match && names.next().is_some()
}

impl Policy {
    /// `allowed` are the files outside of `safe_paths` that the user has seen and allowed for this pull request.
    pub fn last_for(&self, status: &PullStatus, allowed: &[String]) -> LastStep {
        let of_repository = LastStep::of_repository(self.last);
        // Where the repository ends with the pull request, other files would not let it go further.
        let Some(safe) = self.safe_paths.as_ref().filter(|_| self.last != Step::Pull) else {
            return of_repository;
        };
        let Some(paths) = status.paths.as_ref().filter(|paths| !paths.is_empty()) else {
            return LastStep::at_the_pull(status.unlisted.map_or(LastReason::Unread, LastReason::from));
        };
        let is_safe = |path: &str| safe.iter().any(|folder| is_inside(path, folder));
        let outside: Vec<String> = paths.iter().filter(|path| !is_safe(path)).cloned().collect();
        let mut added: Vec<String> = outside.iter().filter(|path| !allowed.contains(path)).cloned().collect();
        if added.is_empty() {
            return of_repository;
        }
        if allowed.is_empty() {
            added.clear();
        }
        LastStep::at_the_pull(LastReason::Outside { paths: outside, added, beyond: self.last })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPull {
    pub pull: PullKey,
    pub ticket: Option<String>,
    pub reach: Step,
    pub by: ReachBy,
    pub last: LastStep,
}

impl NewPull {
    /// Goes no further than its creation until somebody says so.
    pub fn new(pull: PullKey, ticket: Option<String>) -> NewPull {
        NewPull { pull, ticket, reach: Step::Pull, by: ReachBy::Work, last: LastStep::of_repository(Step::Qa) }
    }
}

/// What decides about a merge apart from GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub reach: Step,
    pub last: Step,
    /// The commit that the agent called ready.
    pub ready_head: Option<String>,
    /// The agent found that a document allows to merge it without checks.
    pub is_without_ci: bool,
    /// The commit that hanabotti tried to merge.
    pub tried_head: Option<String>,
    pub needs_user: bool,
    pub has_open_question: bool,
    /// For another pull request.
    pub is_waiting: bool,
    pub is_project_unsettled: bool,
    /// Its agent has not finished with what another one told it.
    pub is_told: bool,
    pub is_stopped: bool,
}

/// Why a pull request does not merge now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Block {
    NotOpen,
    NotOwn,
    OtherBase,
    /// `gh stack merge` also merges the ones below, and cannot be tied to a commit.
    Stacked,
    Draft,
    Checks,
    Review,
    Question,
    NotReady,
    GitHub,
    Tried,
    /// Another pull request has to merge first.
    After,
    /// Somebody wrote to the project, or it waits for the user, and that may change what is built.
    Project,
    /// Another agent told its agent something, and the turn in which it reads that has not ended.
    Told,
    OutOfReach,
    /// The user has stopped everything, and nothing else is missing.
    Stopped,
}

pub(crate) fn is_green(status: &PullStatus) -> bool {
    !status.checks.is_empty() && status.checks.iter().all(|check| check.state == CheckState::Passed)
}

/// Whether nothing is missing but the time that `is_checked` waits.
fn is_passed(status: &PullStatus, is_without_ci: bool) -> bool {
    is_green(status) || (is_without_ci && status.checks.is_empty())
}

/// CI may list one finished job before the others, so passing has to last. A commit without checks may still get some.
fn is_checked(before: Option<&PullStatus>, now: &PullStatus, is_without_ci: bool) -> bool {
    is_passed(now, is_without_ci)
        && before.is_some_and(|before| before.head == now.head && is_passed(before, is_without_ci))
}

/// `before` is the last poll. The reach comes after what the pull request lacks, so that `OutOfReach`
/// means that it lacks nothing.
pub fn merge_block(before: Option<&PullStatus>, now: &PullStatus, plan: &Plan) -> Option<Block> {
    let is_unreviewed = matches!(now.review.as_deref(), Some("CHANGES_REQUESTED" | "REVIEW_REQUIRED"));
    let is_this = |head: &Option<String>| head.as_ref() == Some(&now.head);
    [
        (now.state != PullState::Open, Block::NotOpen),
        (!now.is_own, Block::NotOwn),
        (!now.is_default_base, Block::OtherBase),
        (now.is_stacked, Block::Stacked),
        (now.is_draft, Block::Draft),
        (!is_checked(before, now, plan.is_without_ci), Block::Checks),
        (is_unreviewed, Block::Review),
        (plan.needs_user || plan.has_open_question, Block::Question),
        (plan.is_project_unsettled, Block::Project),
        (plan.is_told, Block::Told),
        (!is_this(&plan.ready_head), Block::NotReady),
        (now.merge_state != "CLEAN" || now.merge_method.is_none(), Block::GitHub),
        (is_this(&plan.tried_head), Block::Tried),
        (plan.is_waiting, Block::After),
        (plan.reach.min(plan.last) < Step::Merge, Block::OutOfReach),
        (plan.is_stopped, Block::Stopped),
    ]
    .into_iter()
    .find_map(|(is_missing, block)| is_missing.then_some(block))
}

/// What nobody has done yet for a pull request that went as far as its reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Left {
    Review,
    Merge,
    Dev,
    Qa,
}

/// None until the pull request is at the end of its reach. Nothing stores that it was, so a new commit or a
/// failure takes it back, and the agent still hears about them.
fn left_at_end(progress: &Progress, status: &PullStatus, is_ready: bool, is_without_ci: bool) -> Option<Vec<Left>> {
    let is_merged = progress.done >= Step::Merge;
    let review = status.review.as_deref();
    let is_at_end = if is_merged {
        progress.done >= progress.reach
    } else {
        progress.reach == Step::Pull
            && status.state == PullState::Open
            && is_ready
            && is_passed(status, is_without_ci)
            && status.is_conflicting != Some(true)
            && review != Some("CHANGES_REQUESTED")
    };
    let is_left = |step: Step| progress.done < step && step <= progress.last;
    let left = [
        (!is_merged && review == Some("REVIEW_REQUIRED"), Left::Review),
        // Somebody has to merge it, although the settings keep hanabotti from doing so.
        (!is_merged, Left::Merge),
        (is_left(Step::Dev), Left::Dev),
        (is_left(Step::Qa), Left::Qa),
    ];
    is_at_end.then(|| left.into_iter().filter_map(|(is_left, step)| is_left.then_some(step)).collect())
}

pub(crate) fn left(connection: &Connection, pull: &PullKey) -> Result<Option<Vec<Left>>> {
    let Some(progress) = progress(connection, pull)? else { return Ok(None) };
    let (status, is_ready, is_without_ci): (Option<String>, bool, bool) = connection.query_row(
        "SELECT status, ready_head IS NOT NULL AND ready_head IS status ->> '$.head', without_ci IS NOT NULL
         FROM pulls WHERE repo = ?1 AND number = ?2",
        params![pull.repo, pull.number],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let Some(status) = status else { return Ok(None) };
    Ok(left_at_end(&progress, &serde_json::from_str(&status)?, is_ready, is_without_ci))
}

/// `notified_reach` is the reach that the last notice about the end was for. Nobody asks about the next step any more.
pub(crate) const FINISH_CHANGES: &str = "
ALTER TABLE pulls ADD COLUMN notified_reach TEXT;
UPDATE questions SET state = 'closed', ended_at = unixepoch() * 1000 WHERE kind = 'advance' AND state = 'open';
";

/// Nobody hears again about the works that were at their end before there were notices about it.
pub(crate) fn skip_finished(connection: &Connection) -> Result<()> {
    let works: Vec<i64> = connection
        .prepare("SELECT id FROM works WHERE removed_at IS NULL")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for work in works {
        if ends(connection, work)?.is_some() {
            mark_finish_notified(connection, work)?;
        }
    }
    Ok(())
}

/// A work whose pull requests all went as far as their reach, with no other task left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finish {
    pub count: usize,
    /// How many of them have steps left.
    pub stopped: usize,
    /// Where those stopped. None when they went differently far.
    pub stopped_at: Option<Step>,
    pub left: Vec<Left>,
    /// The environments that nobody looked at for some of them.
    pub unseen: Vec<Step>,
}

/// A pull request at the end of its reach.
struct End {
    pull: PullKey,
    done: Step,
    left: Vec<Left>,
}

/// How far each pull request of a work went, once all of them are at their end. The update of old databases needs it
/// before they have the later columns.
fn ends(connection: &Connection, work: i64) -> Result<Option<Vec<End>>> {
    if build::is_unfinished(connection, work)? {
        return Ok(None);
    }
    let mut ends = vec![];
    for pull in going_pulls(connection, work)? {
        let Some(left) = left(connection, &pull)? else { return Ok(None) };
        let Some(progress) = progress(connection, &pull)? else { return Ok(None) };
        ends.push(End { pull, done: progress.done, left });
    }
    Ok((!ends.is_empty()).then_some(ends))
}

fn finish(connection: &Connection, work: i64) -> Result<Option<Finish>> {
    let Some(ends) = ends(connection, work)? else { return Ok(None) };
    let stops: Vec<Step> = ends.iter().filter(|end| !end.left.is_empty()).map(|end| end.done).collect();
    let stopped_at = stops.first().copied().filter(|first| stops.iter().all(|stop| stop == first));
    let mut unseen = vec![];
    for End { pull, .. } in &ends {
        unseen.extend(results(connection, pull)?.into_iter().filter(|one| !one.is_checked).map(|one| one.step));
    }
    unseen.sort();
    unseen.dedup();
    let count = ends.len();
    let mut left: Vec<Left> = ends.into_iter().flat_map(|end| end.left).collect();
    left.sort();
    left.dedup();
    Ok(Some(Finish { count, stopped: stops.len(), stopped_at, left, unseen }))
}

/// The works whose pull requests all came to the end of their reach in this time, and how many each has.
pub(crate) fn finished_between(connection: &Connection, since: i64, until: i64) -> Result<Vec<(i64, usize)>> {
    // The last thing that happened to a pull request of the work says when.
    let works: Vec<i64> = connection
        .prepare(
            "SELECT work FROM (
                 SELECT work, at FROM pulls JOIN pull_changes USING (repo, number)
                 UNION ALL SELECT work, at FROM pulls JOIN step_results USING (repo, number)
             ) JOIN works ON works.id = work WHERE removed_at IS NULL
             GROUP BY work HAVING max(at) > ?1 AND max(at) <= ?2 ORDER BY work",
        )?
        .query_map([since, until], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut finished = vec![];
    for work in works {
        if let Some(finish) = finish(connection, work)? {
            finished.push((work, finish.count));
        }
    }
    Ok(finished)
}

/// Without those that were closed.
fn going_pulls(connection: &Connection, work: i64) -> Result<Vec<PullKey>> {
    let sql = "SELECT repo, number FROM pulls WHERE work = ?1 AND (is_open OR done <> 'pull') ORDER BY rowid";
    let pulls = connection
        .prepare(sql)?
        .query_map([work], |row| Ok(PullKey { repo: row.get(0)?, number: row.get(1)? }))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(pulls)
}

/// Whether some pull request is new since the last notice, or may go further than then.
fn is_finish_news(connection: &Connection, work: i64) -> Result<bool> {
    for pull in going_pulls(connection, work)? {
        let notified: Option<String> = connection.query_row(
            "SELECT notified_reach FROM pulls WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number],
            |row| row.get(0),
        )?;
        let notified: Option<Step> = notified.map(from_word).transpose()?;
        let Some(progress) = progress(connection, &pull)? else { continue };
        if notified.is_none_or(|notified| notified < progress.reach) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether nobody has to say anything more that may change the pull requests. A draft does not.
fn is_settled(connection: &Connection, work: i64) -> Result<bool> {
    let sql = "SELECT count(*) > 0 FROM questions WHERE work = ?1 AND state = 'open' AND kind <> 'send'";
    if connection.query_row(sql, [work], |row| row.get(0))? {
        return Ok(false);
    }
    for pull in going_pulls(connection, work)? {
        if build::is_project_unsettled(connection, &pull)? || build::is_told(connection, &pull)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn mark_finish_notified(connection: &Connection, work: i64) -> Result<()> {
    for pull in going_pulls(connection, work)? {
        let Some(progress) = progress(connection, &pull)? else { continue };
        connection.execute(
            "UPDATE pulls SET notified_reach = ?3 WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number, word(&progress.reach)?],
        )?;
    }
    Ok(())
}

/// What the agent saw in an environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct StepResult {
    pub step: Step,
    /// Without this, something was broken.
    pub is_ok: bool,
    /// Without this, nobody looked at the environment, and the text says why.
    pub is_checked: bool,
    pub text: String,
    /// What the agent did not get to see.
    pub unchecked: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
}

/// `reach` is what the user chose. The last step limits it, and may change with the changed files.
pub(crate) const CHANGES: &str = "
ALTER TABLE pulls ADD COLUMN reach TEXT NOT NULL DEFAULT 'pull';
ALTER TABLE pulls ADD COLUMN last TEXT NOT NULL DEFAULT 'qa';
ALTER TABLE pulls ADD COLUMN done TEXT NOT NULL DEFAULT 'pull';
ALTER TABLE pulls ADD COLUMN is_ended INTEGER NOT NULL DEFAULT 0;
ALTER TABLE pulls ADD COLUMN ready_head TEXT;
ALTER TABLE pulls ADD COLUMN merge_head TEXT;
ALTER TABLE pulls ADD COLUMN merge_tried_at INTEGER;
ALTER TABLE pulls ADD COLUMN merge_error TEXT NOT NULL DEFAULT '';
ALTER TABLE pulls ADD COLUMN merge_block TEXT;
ALTER TABLE pulls ADD COLUMN wake_at INTEGER;
UPDATE pulls SET done = 'merge' WHERE status ->> '$.state' = 'merged';
CREATE TABLE step_results (
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    step TEXT NOT NULL,
    is_ok INTEGER NOT NULL,
    text TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (repo, number, step)
);
";

/// What was written before counts as checked, because nobody can tell from the text.
pub(crate) const RESULT_CHANGES: &str = "
ALTER TABLE step_results ADD COLUMN is_checked INTEGER NOT NULL DEFAULT 1;
ALTER TABLE step_results ADD COLUMN unchecked TEXT;
";

#[cfg(test)]
pub(crate) const UNDO: &str =
    "ALTER TABLE step_results DROP COLUMN unchecked; ALTER TABLE step_results DROP COLUMN is_checked;";

/// What allows the ready commit to merge without checks.
pub(crate) const WITHOUT_CI_CHANGES: &str = "ALTER TABLE pulls ADD COLUMN without_ci TEXT;";

pub(crate) struct Progress {
    pub(crate) reach: Step,
    pub(crate) last: Step,
    pub(crate) done: Step,
    /// The user does not want to go further.
    is_ended: bool,
}

pub(crate) fn progress(connection: &Connection, pull: &PullKey) -> Result<Option<Progress>> {
    let row = connection
        .query_row(
            "SELECT reach, last, done, is_ended FROM pulls WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    row.map(|(reach, last, done, is_ended)| {
        let (reach, last): (Step, Step) = (from_word(reach)?, from_word(last)?);
        Ok(Progress { reach: reach.min(last), last, done: from_word(done)?, is_ended })
    })
    .transpose()
}

pub(crate) fn results(connection: &Connection, pull: &PullKey) -> Result<Vec<StepResult>> {
    let mut statement = connection.prepare(
        "SELECT step, is_ok, is_checked, text, unchecked, at FROM step_results WHERE repo = ?1 AND number = ?2 ORDER BY step",
    )?;
    let rows = statement.query_map(params![pull.repo, pull.number], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
    })?;
    rows.map(|row| {
        let (step, is_ok, is_checked, text, unchecked, at) = row?;
        Ok(StepResult { step: from_word(step)?, is_ok, is_checked, text, unchecked, at })
    })
    .collect()
}

pub(crate) fn check_owner(connection: &Connection, session: i64, pull: &PullKey) -> Result<()> {
    let is_own: bool = connection.query_row(
        "SELECT count(*) > 0 FROM pulls JOIN sessions USING (work)
         WHERE repo = ?1 AND number = ?2 AND sessions.id = ?3 AND ended_at IS NULL",
        params![pull.repo, pull.number, session],
        |row| row.get(0),
    )?;
    if !is_own {
        bail!("{pull} does not belong to this work");
    }
    Ok(())
}

/// How far the user lets new pull requests of the work go. None for a work that was added with its pull requests.
pub(crate) fn chosen_reach(connection: &Connection, work: i64) -> Result<Option<Step>> {
    Ok(connection.query_row("SELECT reach FROM works WHERE id = ?1", [work], |row| row.get(0))?)
}

/// Whether the pull request was opened after the work began.
pub(crate) fn is_newer(connection: &Connection, work: i64, created_at: &str) -> Result<bool> {
    let is_newer: Option<bool> = connection.query_row(
        "SELECT unixepoch(?2) * 1000 >= created_at / 1000 * 1000 FROM works WHERE id = ?1",
        params![work, created_at],
        |row| row.get(0),
    )?;
    Ok(is_newer == Some(true))
}

/// An older one is not the work of this agent, and the user did not allow it to merge.
pub(crate) fn require_newer(connection: &Connection, work: i64, pull: &PullKey, created_at: &str) -> Result<()> {
    if !is_newer(connection, work, created_at)? {
        bail!("{pull} is older than the work. Only the user can add it. Ask them with \"hanabotti pr move {pull}\"");
    }
    Ok(())
}

/// The open question of this kind about the pull request, and its source.
fn open_question(connection: &Connection, pull: &PullKey, kind: QuestionKind) -> Result<Option<(i64, String)>> {
    let sql = "SELECT id, source_id FROM questions WHERE state = 'open' AND kind = ?1
               AND json_extract(content, '$.pull.repo') = ?2 AND json_extract(content, '$.pull.number') = ?3";
    let row = connection
        .query_row(sql, params![word(&kind)?, pull.repo, pull.number], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    Ok(row)
}

/// Keeps `wanted` as the only open question of its kind. None closes what is open.
fn keep_question(
    connection: &Connection,
    pull: &PullKey,
    kind: QuestionKind,
    wanted: Option<(String, NewQuestion)>,
    now: i64,
) -> Result<()> {
    let open = open_question(connection, pull, kind)?;
    if let Some((id, source)) = &open {
        if wanted.as_ref().is_some_and(|(wanted, _)| source == wanted) {
            return Ok(());
        }
        questions::close(connection, *id, now)?;
    }
    let Some((source, question)) = wanted else { return Ok(()) };
    let work = connection.query_row(
        "SELECT work FROM pulls WHERE repo = ?1 AND number = ?2",
        params![pull.repo, pull.number],
        |row| row.get(0),
    )?;
    questions::insert(connection, work, None, &question, Some(&source), now)?;
    Ok(())
}

fn simple_question(
    kind: QuestionKind,
    pull: &PullKey,
    [title, effect, background]: [String; 3],
    choices: [(&str, &str); 2],
) -> NewQuestion {
    let choices = choices.map(|(label, detail)| Choice { label: label.into(), detail: detail.into() }).to_vec();
    NewQuestion {
        kind,
        pull: Some(pull.clone()),
        title: title.clone(),
        effect,
        background,
        advice: String::new(),
        prompts: vec![Prompt { text: title, choices, is_multiple: false }],
        panels: vec![],
        draft: None,
        build: None,
        moving: None,
        depth: None,
        follows: None,
        tool: None,
        blocks: None,
        action: None,
        same_as: None,
    }
}

/// Asks about a merge that did not happen. Nothing tries it again on its own.
fn settle_failure(connection: &Connection, pull: &PullKey, status: &PullStatus, now: i64) -> Result<()> {
    let (head, tried_at, error): (Option<String>, Option<i64>, String) = connection.query_row(
        "SELECT merge_head, merge_tried_at, merge_error FROM pulls WHERE repo = ?1 AND number = ?2",
        params![pull.repo, pull.number],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let is_tried = status.state == PullState::Open && head.as_ref() == Some(&status.head);
    let tried_at = tried_at.filter(|tried_at| is_tried && now - tried_at >= MERGE_LIMIT_MS);
    let wanted = tried_at.map(|tried_at| {
        let reason = if error.is_empty() { "GitHub からの返事はありません。" } else { error.as_str() };
        let texts = [
            "マージできませんでした。どうしますか".to_string(),
            "答えるまで、この PR はマージしない".to_string(),
            format!("条件はそろっていましたが、マージされませんでした。\n{reason}"),
        ];
        let choices = [
            (MERGE_AGAIN, "条件がそろっていれば、もう 1 回だけ試す"),
            (LOOK_MYSELF, "このコミットは自動でマージしない"),
        ];
        let question = simple_question(QuestionKind::MergeFailed, pull, texts, choices);
        let question = question.blocking("この PR のマージ");
        (format!("merge-failed:{pull}:{}:{tried_at}", status.head), question)
    });
    keep_question(connection, pull, QuestionKind::MergeFailed, wanted, now)
}

fn plan(connection: &Connection, pull: &PullKey) -> Result<Option<Plan>> {
    let Some(Progress { reach, last, .. }) = progress(connection, pull)? else { return Ok(None) };
    let (ready_head, tried_head, needs_user, is_without_ci) = connection.query_row(
        "SELECT ready_head, merge_head, needs_user, without_ci IS NOT NULL FROM pulls WHERE repo = ?1 AND number = ?2",
        params![pull.repo, pull.number],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let has_open_question = has_open_question(connection, pull)?;
    let is_project_unsettled = build::is_project_unsettled(connection, pull)?;
    let is_told = build::is_told(connection, pull)?;
    let is_waiting = !build::waits_for(connection, pull)?.is_empty();
    Ok(Some(Plan {
        reach,
        last,
        ready_head,
        is_without_ci,
        tried_head,
        needs_user,
        has_open_question,
        is_waiting,
        is_project_unsettled,
        is_told,
        is_stopped: pause::is_stopped(connection),
    }))
}

/// The pull requests that would merge now, by the last look at them, if the user had not stopped everything.
pub(crate) fn only_stopped(connection: &Connection) -> Result<Vec<PullKey>> {
    let looked: Vec<(PullKey, String)> = connection
        .prepare(
            "SELECT repo, number, status FROM pulls JOIN works ON works.id = work
             WHERE is_open AND closed_at IS NULL AND status IS NOT NULL ORDER BY pulls.rowid",
        )?
        .query_map([], |row| Ok((PullKey { repo: row.get(0)?, number: row.get(1)? }, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut ready = vec![];
    for (pull, status) in looked {
        let status: PullStatus = serde_json::from_str(&status)?;
        let Some(plan) = plan(connection, &pull)? else { continue };
        if merge_block(Some(&status), &status, &plan) == Some(Block::Stopped) {
            ready.push(pull);
        }
    }
    Ok(ready)
}

/// Whether the user still has to say something about the pull request or its work.
fn has_open_question(connection: &Connection, pull: &PullKey) -> Result<bool> {
    let sql = format!(
        "SELECT count(*) > 0 FROM questions JOIN pulls USING (work)
         WHERE questions.state = 'open' AND kind <> 'send' AND repo = ?1 AND number = ?2
         AND {}",
        questions::IS_ABOUT
    );
    Ok(connection.query_row(&sql, params![pull.repo, pull.number], |row| row.get(0))?)
}

/// Whether an open pull request that is ready stops for a reason that the agent can look into.
/// It may pass on its own, so this counts only after a while.
fn is_stalled(status: &PullStatus, is_without_ci: bool) -> bool {
    let is_running = status.checks.iter().any(|check| check.state == CheckState::Running);
    let is_failing = status.checks.iter().any(|check| check.state == CheckState::Failed);
    if !is_passed(status, is_without_ci) {
        return !is_running && !is_failing && status.is_conflicting != Some(true);
    }
    match status.review.as_deref() {
        Some("CHANGES_REQUESTED") => true,
        Some("REVIEW_REQUIRED") => false,
        _ => !matches!(status.merge_state.as_str(), "CLEAN" | "UNKNOWN" | ""),
    }
}

/// The pull requests of the work whose next step is up to the agent now. `is_quiet` adds those that are stalled.
pub(crate) fn open_steps(connection: &Connection, work: i64, is_quiet: bool) -> Result<Vec<PullKey>> {
    let mut statement = connection.prepare(
        "SELECT repo, number, status, ready_head, merge_head, without_ci IS NOT NULL FROM pulls
         WHERE work = ?1 AND wake_at IS NULL AND status IS NOT NULL AND NOT (is_open AND needs_user)",
    )?;
    let mut rows = statement.query([work])?;
    let mut pulls = vec![];
    while let Some(row) = rows.next()? {
        let pull = PullKey { repo: row.get(0)?, number: row.get(1)? };
        let status: PullStatus = serde_json::from_str(&row.get::<_, String>(2)?)?;
        let ready_head: Option<String> = row.get(3)?;
        let Some(progress) = progress(connection, &pull)? else { continue };
        let tried_head: Option<String> = row.get(4)?;
        let is_without_ci: bool = row.get(5)?;
        let is_up_to_agent = if progress.done >= Step::Merge {
            progress.done < progress.reach
        } else {
            // Within any reach, because a pull request that is not ready is not at the end of its reach either.
            let is_ready = ready_head.as_ref() == Some(&status.head);
            let is_unready = is_green(&status) && !is_ready;
            let is_tried = tried_head.as_ref() == Some(&status.head);
            let is_without_checks = is_ready && is_without_ci;
            // What only keeps GitHub from merging matters where hanabotti may merge.
            let is_in_the_way = progress.last >= Step::Merge || !is_passed(&status, is_without_checks);
            status.state == PullState::Open
                && !status.is_draft
                && !progress.is_ended
                && (is_unready || (is_quiet && !is_tried && is_in_the_way && is_stalled(&status, is_without_checks)))
        };
        if is_up_to_agent && !has_open_question(connection, &pull)? {
            pulls.push(pull);
        }
    }
    Ok(pulls)
}

/// The first pull request of the work that is open, or has a step to take after its merge.
pub(crate) fn unsettled_pull(connection: &Connection, work: i64) -> Result<Option<PullKey>> {
    let pulls: Vec<(PullKey, bool)> = connection
        .prepare("SELECT repo, number, is_open FROM pulls WHERE work = ?1 ORDER BY rowid")?
        .query_map([work], |row| Ok((PullKey { repo: row.get(0)?, number: row.get(1)? }, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (pull, is_open) in pulls {
        let has_steps = progress(connection, &pull)?
            .is_some_and(|progress| progress.done >= Step::Merge && progress.done < progress.reach);
        if is_open || has_steps {
            return Ok(Some(pull));
        }
    }
    Ok(None)
}

/// Whether every pull request of the work was closed or is at the end of its reach. One that hanabotti does not merge
/// is there when its agent says that it is ready.
pub(crate) fn have_all_ended(connection: &Connection, work: i64) -> Result<bool> {
    let pulls: Vec<PullKey> = connection
        .prepare("SELECT repo, number FROM pulls WHERE work = ?1")?
        .query_map([work], |row| Ok(PullKey { repo: row.get(0)?, number: row.get(1)? }))?
        .collect::<rusqlite::Result<_>>()?;
    for pull in pulls {
        if !has_ended(connection, &pull)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The same for one of them.
pub(crate) fn has_ended(connection: &Connection, pull: &PullKey) -> Result<bool> {
    let Some(progress) = progress(connection, pull)? else { return Ok(true) };
    let sql = "SELECT is_open, ready_head IS NOT NULL AND ready_head = status ->> '$.head' FROM pulls
               WHERE repo = ?1 AND number = ?2";
    let (is_open, is_ready): (bool, bool) =
        connection.query_row(sql, params![pull.repo, pull.number], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let is_at_end = progress.done >= progress.reach;
    Ok(if is_open { progress.is_ended || (is_at_end && is_ready) } else { progress.done == Step::Pull || is_at_end })
}

/// Tells the agent to go on with the next step.
pub(crate) fn resume(connection: &Connection, pull: &PullKey, now: i64) -> Result<()> {
    connection.execute(
        "INSERT INTO deliveries (source_id, work, repo, number, kind, detail, created_at)
         SELECT ?1, work, repo, number, ?4, '', ?5 FROM pulls WHERE repo = ?2 AND number = ?3
         ON CONFLICT (source_id) DO UPDATE SET read_at = NULL, wake_count = 0",
        params![
            format!("resume:{pull}:{now}"),
            pull.repo,
            pull.number,
            serde_json::to_string(&DeliveryKind::Resume)?,
            now
        ],
    )?;
    Ok(())
}

/// The agent has something to read first. It says again when the pull request may merge.
pub(crate) fn take_ready_back(connection: &Connection, work: i64, pull: Option<&PullKey>) -> Result<()> {
    connection.execute(
        "UPDATE pulls SET ready_head = NULL WHERE work = ?1 AND (?2 IS NULL OR (repo = ?2 AND number = ?3))",
        params![work, pull.map(|pull| &pull.repo), pull.map(|pull| pull.number)],
    )?;
    Ok(())
}

/// The user said something about the question, so what it is about has to be looked at again.
pub(crate) fn take_ready_back_for(connection: &Connection, question: i64) -> Result<()> {
    let sql = format!(
        "UPDATE pulls SET ready_head = NULL
         WHERE EXISTS (SELECT 1 FROM questions WHERE id = ?1 AND work = pulls.work AND {})",
        questions::IS_ABOUT
    );
    connection.execute(&sql, [question])?;
    Ok(())
}

pub(crate) fn merge_again(connection: &Connection, pull: &PullKey) -> Result<()> {
    connection.execute(
        "UPDATE pulls SET merge_head = NULL WHERE repo = ?1 AND number = ?2",
        params![pull.repo, pull.number],
    )?;
    Ok(())
}

impl Ledger {
    /// The works at their end that the user has not heard about, with their names.
    pub fn finished_works(&self) -> Result<Vec<(i64, String, Finish)>> {
        let works: Vec<(i64, String)> = self
            .connection
            .prepare("SELECT id, name FROM works WHERE removed_at IS NULL AND closed_at IS NULL ORDER BY id")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut finished = vec![];
        for (work, name) in works {
            if is_finish_news(&self.connection, work)?
                && let Some(finish) = finish(&self.connection, work)?
                && is_settled(&self.connection, work)?
            {
                finished.push((work, name, finish));
            }
        }
        Ok(finished)
    }

    /// Where the user lets the pull requests of a work go further. Those of a single work are in the list of works.
    pub fn page_of_pulls(&self, work: i64) -> Result<Option<String>> {
        let home: Option<i64> = self
            .connection
            .query_row(
                "SELECT ifnull(project, id) FROM works WHERE id = ?1 AND (project IS NOT NULL OR kind IN (?2, ?3))",
                params![work, WorkKind::Project, WorkKind::Build],
                |row| row.get(0),
            )
            .optional()?;
        Ok(home.map(|home| format!("/projects/{home}?page=pulls")))
    }

    pub fn mark_finish_notified(&mut self, work: i64) -> Result<()> {
        mark_finish_notified(&self.connection, work)
    }

    /// Stores the new status and asks what has to be asked. Returns whether the pull request can merge now.
    pub fn move_on(
        &mut self,
        pull: &PullKey,
        before: Option<&PullStatus>,
        status: &PullStatus,
        deliveries: &[NewDelivery],
        now: i64,
    ) -> Result<bool> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Together, because nobody looks at a pull request again after it merged.
        save_status(&transaction, pull, status, deliveries, now)?;
        if status.state == PullState::Closed {
            build::tell_dependents(&transaction, pull, now)?;
        }
        // The work may have been removed while GitHub answered.
        if progress(&transaction, pull)?.is_none() {
            return Ok(false);
        }
        settle_failure(&transaction, pull, status, now)?;
        let Some(plan) = plan(&transaction, pull)? else { return Ok(false) };
        let block = merge_block(before, status, &plan);
        transaction.execute(
            "UPDATE pulls SET merge_block = ?3 WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number, block.map(|block| word(&block)).transpose()?],
        )?;
        transaction.commit()?;
        Ok(block.is_none())
    }

    /// Decides again and notes the attempt. Returns the method, and never twice for the same commit. `round` is the one in
    /// which GitHub was asked. A stop in between makes what it said too old, also when everything goes on again.
    pub fn begin_merge(
        &mut self,
        pull: &PullKey,
        before: Option<&PullStatus>,
        status: &PullStatus,
        round: i64,
        now: i64,
    ) -> Result<Option<String>> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !pause::allows(&transaction, round)? {
            return Ok(None);
        }
        // Who wrote a comment is known in a moment, and it may be somebody who has a say.
        if routing::has_unchecked(&transaction, pull)? {
            return Ok(None);
        }
        let Some(plan) = plan(&transaction, pull)? else { return Ok(None) };
        let method = status.merge_method.clone().filter(|_| merge_block(before, status, &plan).is_none());
        if method.is_some() {
            transaction.execute(
                "UPDATE pulls SET merge_head = ?3, merge_tried_at = ?4, merge_error = '' WHERE repo = ?1 AND number = ?2",
                params![pull.repo, pull.number, status.head, now],
            )?;
        }
        transaction.commit()?;
        Ok(method)
    }

    pub fn set_merge_error(&mut self, pull: &PullKey, error: &str) -> Result<()> {
        self.connection.execute(
            "UPDATE pulls SET merge_error = ?3 WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number, error.chars().take(ERROR_LENGTH).collect::<String>()],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_reach(&mut self, pulls: &[PullKey], reach: Step, now: i64) -> Result<Result<(), Refused>> {
        let change = |pull: &PullKey| ReachChange {
            pull: pull.clone(),
            reach: Some(reach),
            by: ReachBy::User,
            is_shared: false,
        };
        self.set_reaches(&pulls.iter().map(change).collect::<Vec<_>>(), now)
    }

    pub fn set_done(&mut self, pull: &PullKey, done: Step) -> Result<()> {
        self.connection.execute(
            "UPDATE pulls SET done = ?3 WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number, word(&done)?],
        )?;
        Ok(())
    }

    /// Adds a pull request of the agent. It goes as far as `like`, which belongs to the same work and repository, unless
    /// one of its tasks ends earlier.
    pub fn add_pull_like(
        &mut self,
        session: i64,
        pull: &PullKey,
        last: LastStep,
        created_at: &str,
        like: &PullKey,
        tasks: &[i64],
    ) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_owner(&transaction, session, like)?;
        if !pull.repo.eq_ignore_ascii_case(&like.repo) {
            bail!("{pull} and {like} are in different repositories");
        }
        let Some(Progress { reach, .. }) = progress(&transaction, like)? else {
            bail!("{like} is not registered");
        };
        let work: i64 =
            transaction.query_row("SELECT work FROM sessions WHERE id = ?1", [session], |row| row.get(0))?;
        require_newer(&transaction, work, pull, created_at)?;
        let is_own = reach::chosen_by(&transaction, like)? != ReachBy::Work;
        let most = range::reach_before(&transaction, work, like, reach)?;
        // What the user chose for the rest since then counts, but not against what they chose for that one.
        let limit = chosen_reach(&transaction, work)?.filter(|_| !is_own);
        let reach = limit.map_or(reach, |limit| reach.min(limit));
        // The other one may have merged before the user wanted the rest to stop earlier.
        let reach = range::limit_of_new(&transaction, work)?.map_or(reach, |limit| reach.min(limit));
        let (end, by) = reach::reach_of_new(&transaction, work, pull, tasks, reach)?;
        // Nobody has chosen for this one itself, so a task that joins later can still make it shorter.
        let by = if is_own { ReachBy::Task } else { by };
        let new = NewPull { reach: end.min(reach), by, last, ..NewPull::new(pull.clone(), None) };
        insert_pull(&transaction, work, &new)?;
        if by == ReachBy::Work {
            range::note_new(&transaction, work, pull, new.reach, most.min(new.last.last))?;
        }
        history::set_tasks(&transaction, work, pull, tasks)?;
        transaction.commit()?;
        Ok(())
    }

    /// Wakes the agent at that time, to look again at a deployment or at something before the merge.
    pub fn set_wake(&mut self, session: i64, pull: &PullKey, at: i64) -> Result<()> {
        check_owner(&self.connection, session, pull)?;
        let changed = self.connection.execute(
            "UPDATE pulls SET wake_at = ?3 WHERE repo = ?1 AND number = ?2 AND (is_open OR done != 'pull')",
            params![pull.repo, pull.number, at],
        )?;
        if changed == 0 {
            bail!("{pull} is closed");
        }
        Ok(())
    }

    /// Resumes the pull requests and builds whose time has come, and those that nobody has touched for an hour.
    pub fn wake_due(&mut self, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key = |row: &rusqlite::Row<'_>| Ok(PullKey { repo: row.get(0)?, number: row.get(1)? });
        let due: Vec<PullKey> = transaction
            .prepare("UPDATE pulls SET wake_at = NULL WHERE wake_at <= ?1 RETURNING repo, number")?
            .query_map([now], key)?
            .collect::<rusqlite::Result<_>>()?;
        let quiet: Vec<(i64, PullKey)> = transaction
            .prepare(
                "SELECT pulls.repo, pulls.number, work FROM pulls JOIN sessions USING (work)
                 WHERE ended_at IS NULL AND wake_at IS NULL AND coalesce(doing_at, 0) <= ?1
                 AND NOT EXISTS (SELECT 1 FROM deliveries WHERE deliveries.repo = pulls.repo
                     AND deliveries.number = pulls.number AND (read_at IS NULL OR created_at > ?1))",
            )?
            .query_map([now - QUIET_LIMIT_MS], |row| Ok((row.get(2)?, key(row)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for pull in &due {
            resume(&transaction, pull, now)?;
        }
        build::ask_about_long_tasks(&transaction, now)?;
        build::wake_at_chosen_time(&transaction, now)?;
        build::wake_quiet(&transaction, QUIET_LIMIT_MS, now)?;
        build::tell_projects_of_ends(&transaction, now)?;
        waits::tell(&transaction, now)?;
        production::tell(&transaction, now)?;
        look_again::tell(&transaction, now)?;
        for (work, pull) in &quiet {
            if !due.contains(pull) && open_steps(&transaction, *work, true)?.contains(pull) {
                resume(&transaction, pull, now)?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// The agent says that this commit may merge. A later commit needs its word again.
    pub fn set_ready(&mut self, session: i64, pull: &PullKey, head: &str) -> Result<()> {
        self.note_ready(session, pull, head, None)
    }

    /// The agent found that the pull request has to change, or that this is not clear yet.
    pub fn take_ready(&mut self, session: i64, pull: &PullKey) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_owner(&transaction, session, pull)?;
        let sql = "UPDATE pulls SET ready_head = NULL WHERE repo = ?1 AND number = ?2 AND is_open";
        if transaction.execute(sql, params![pull.repo, pull.number])? == 0 {
            bail!("{pull} is not open any more, so nothing was stopped");
        }
        transaction.commit()?;
        Ok(())
    }

    /// The same for a repository without CI. The permission is looked at again right before the merge.
    pub fn set_ready_without_ci(
        &mut self,
        session: i64,
        pull: &PullKey,
        head: &str,
        permission: &Permission,
    ) -> Result<()> {
        self.note_ready(session, pull, head, Some(permission))
    }

    /// What allows the ready commit to merge without checks.
    pub fn permission(&self, pull: &PullKey) -> Result<Option<Permission>> {
        let sql = "SELECT without_ci FROM pulls WHERE repo = ?1 AND number = ?2 AND ready_head IS NOT NULL";
        let text: Option<Option<String>> =
            self.connection.query_row(sql, params![pull.repo, pull.number], |row| row.get(0)).optional()?;
        Ok(text.flatten().map(|text| serde_json::from_str(&text)).transpose()?)
    }

    /// The document or the repository has changed, so the agent has to look again.
    pub fn take_permission_back(&mut self, pull: &PullKey, now: i64) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "UPDATE pulls SET ready_head = NULL, without_ci = NULL, merge_block = ?3 WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number, word(&Block::Checks)?],
        )?;
        resume(&transaction, pull, now)?;
        transaction.commit()?;
        Ok(())
    }

    fn note_ready(&mut self, session: i64, pull: &PullKey, head: &str, permission: Option<&Permission>) -> Result<()> {
        // Another process may deliver a comment between the look and the write.
        let transaction = Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        check_owner(&self.connection, session, pull)?;
        // A draft holds no merge, but what people wrote may.
        let has_unread_words: bool = self.connection.query_row(
            "SELECT count(*) > 0 FROM deliveries JOIN sessions USING (work)
             WHERE sessions.id = ?1 AND read_at IS NULL AND kind IN (?2, ?3, ?4, ?5, ?6)",
            params![
                session,
                serde_json::to_string(&DeliveryKind::Answered)?,
                serde_json::to_string(&DeliveryKind::Asked)?,
                serde_json::to_string(&DeliveryKind::Reply)?,
                serde_json::to_string(&DeliveryKind::Event)?,
                serde_json::to_string(&DeliveryKind::Told)?
            ],
            |row| row.get(0),
        )?;
        if has_unread_words {
            bail!("somebody has written something. Read the inbox first");
        }
        let known = self.open_pulls()?.into_iter().find(|(known, _)| known == pull).and_then(|(_, status)| status);
        match known {
            Some(status) if status.state == PullState::Open && status.head == head => {}
            Some(status) => bail!(
                "the head of {pull} was {} at the last look at GitHub, not {head}. After a push, end the turn with \"pr later\" and try again",
                status.head
            ),
            None => bail!(
                "{pull} is not open, or was not read from GitHub yet. If it is new, end the turn with \"pr later\" and try again"
            ),
        }
        self.connection.execute(
            "UPDATE pulls SET ready_head = ?3, without_ci = ?4 WHERE repo = ?1 AND number = ?2",
            params![pull.repo, pull.number, head, permission.map(serde_json::to_string).transpose()?],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn finish_step(&mut self, session: i64, pull: &PullKey, result: &StepResult) -> Result<()> {
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_owner(&transaction, session, pull)?;
        let Some(progress) = progress(&transaction, pull)? else {
            bail!("{pull} is not registered");
        };
        if result.step < Step::Dev || result.step.before() != Some(progress.done) {
            bail!("{pull} is at the step {}, so {} cannot end now", word(&progress.done)?, word(&result.step)?);
        }
        if result.step > progress.reach {
            bail!("{pull} goes to the step {} only. The user decides about the rest", word(&progress.reach)?);
        }
        transaction.execute(
            "INSERT OR REPLACE INTO step_results (repo, number, step, is_ok, is_checked, text, unchecked, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                pull.repo,
                pull.number,
                word(&result.step)?,
                result.is_ok,
                result.is_checked,
                result.text,
                result.unchecked,
                result.at
            ],
        )?;
        if result.is_ok {
            transaction.execute(
                "UPDATE pulls SET done = ?3, wake_at = NULL WHERE repo = ?1 AND number = ?2",
                params![pull.repo, pull.number, word(&result.step)?],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::Unlisted;
    use crate::ledger::tests::{ledger, pull, status};
    use crate::questions::QuestionState;

    /// A work with one pull request that may go to QA, and its agent.
    fn started() -> (tempfile::TempDir, Ledger, i64) {
        let (directory, mut ledger) = ledger();
        let new = NewPull { reach: Step::Qa, ..NewPull::new(pull(1), None) };
        let work = ledger.register("Label", &[new], 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        ledger.save_status(&pull(1), &status("a", &[]), &[], 2).unwrap();
        (directory, ledger, session)
    }

    fn card(ledger: &Ledger) -> crate::ledger::PullCard {
        ledger.board().unwrap().remove(0).pulls.remove(0)
    }

    fn result(step: Step, is_ok: bool) -> StepResult {
        StepResult { step, is_ok, is_checked: true, text: "The list opens".into(), unchecked: None, at: 5 }
    }

    #[test]
    fn result_keeps_what_nobody_saw_and_goes_on() {
        let (_directory, mut ledger, session) = started();
        ledger.set_done(&pull(1), Step::Merge).unwrap();
        let partly = StepResult { unchecked: Some("The export".into()), ..result(Step::Dev, true) };
        ledger.finish_step(session, &pull(1), &partly).unwrap();
        let unseen = StepResult { is_checked: false, text: "There is none".into(), ..result(Step::Qa, true) };
        ledger.finish_step(session, &pull(1), &unseen).unwrap();
        assert_eq!((card(&ledger).done, card(&ledger).results), (Step::Qa, vec![partly, unseen]));
        let work = ledger.board().unwrap()[0].id;
        assert_eq!(finish(&ledger.connection, work).unwrap().unwrap().unseen, [Step::Qa]);
    }

    #[test]
    fn update_keeps_old_results_as_they_were() {
        let (directory, mut ledger, session) = started();
        ledger.set_done(&pull(1), Step::Merge).unwrap();
        ledger.finish_step(session, &pull(1), &result(Step::Dev, true)).unwrap();
        ledger
            .connection
            .execute_batch(&format!(
                "{}{}{}{}{}{}{}{}{}{}{UNDO} PRAGMA user_version = 37;",
                crate::last_step::UNDO,
                crate::waits::UNDO,
                crate::failures::UNDO,
                crate::topics::UNDO,
                crate::away::UNDO,
                crate::limits::UNDO,
                crate::usage::UNDO,
                crate::changes::UNDO,
                crate::pause::UNDO,
                crate::quotes::INSTRUCTION_UNDO
            ))
            .unwrap();
        let path = ledger.connection.path().unwrap().to_string();
        drop(ledger);
        let ledger = Ledger::open(std::path::Path::new(&path)).unwrap();
        assert_eq!(card(&ledger).results, [result(Step::Dev, true)]);
        drop(directory);
    }

    #[test]
    fn reach_cannot_pass_the_last_step() {
        let (_directory, mut ledger, _) = started();
        ledger.set_last(&pull(1), &LastStep::of_repository(Step::Merge)).unwrap();
        assert_eq!((card(&ledger).reach, card(&ledger).last), (Step::Merge, Step::Merge));
        assert!(matches!(ledger.set_reach(&[pull(1)], Step::Dev, 3).unwrap(), Err(Refused::Invalid(_))));
        ledger.set_reach(&[pull(1)], Step::Pull, 3).unwrap().unwrap();
        assert_eq!(card(&ledger).reach, Step::Pull);
    }

    #[test]
    fn reach_changes_all_or_nothing() {
        let (_directory, mut ledger, _) = started();
        assert!(ledger.set_reach(&[pull(1), pull(9)], Step::Pull, 3).unwrap().is_err());
        assert_eq!(card(&ledger).reach, Step::Qa);
    }

    fn names(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| path.to_string()).collect()
    }

    fn outside(paths: &[&str], added: &[&str]) -> LastReason {
        LastReason::Outside { paths: names(paths), added: names(added), beyond: Step::Qa }
    }

    #[test]
    fn unsafe_or_unknown_paths_stop_at_the_pull() {
        let policy = Policy {
            safe_paths: Some(vec!["apps/*/overlays/dev".into(), "apps/*/overlays/qa".into(), "".into()]),
            ..Policy::default()
        };
        let look = |paths: Option<&[&str]>, unlisted| {
            let paths = paths.map(|paths| paths.iter().map(|path| path.to_string()).collect());
            PullStatus { paths, unlisted, ..status("a", &[]) }
        };
        let last = |paths: &[&str]| policy.last_for(&look(Some(paths), None), &[]);
        let safe = "apps/a/overlays/dev/x.yaml";
        assert_eq!(last(&[safe, "apps/b/overlays/qa/x/y.yaml"]), LastStep { last: Step::Qa, reason: None });
        for other in [
            "apps/a/base/x.yaml",
            "apps/a/overlays/dev",
            "apps/a/overlays/dev2/x.yaml",
            "apps/a/overlays/prd/apps/a/overlays/dev/x.yaml",
            "live/apps/a/overlays/dev/x.yaml",
        ] {
            let reason = outside(&[other], &[]);
            assert_eq!(last(&[safe, other]), LastStep { last: Step::Pull, reason: Some(reason) });
        }
        assert_eq!(last(&["1", safe, "2"]).reason, Some(outside(&["1", "2"], &[])));
        let after = |paths: &[&str]| policy.last_for(&look(Some(paths), None), &names(&["1", "2"])).reason;
        assert_eq!((after(&["1", safe, "2"]), after(&["2"])), (None, None));
        assert_eq!(after(&["1", "3", safe]), Some(outside(&["1", "3"], &["3"])));
        // What is allowed says nothing about files that nobody knows.
        assert_eq!(policy.last_for(&look(None, None), &names(&["1"])), LastStep::at_the_pull(LastReason::Unread));
        assert_eq!(last(&[]), LastStep::at_the_pull(LastReason::Unread));
        for (unlisted, reason) in [
            (None, LastReason::Unread),
            (Some(Unlisted::Renamed), LastReason::Renamed),
            (Some(Unlisted::TooMany), LastReason::TooMany),
        ] {
            assert_eq!(policy.last_for(&look(None, unlisted), &[]), LastStep::at_the_pull(reason));
        }
    }

    #[test]
    fn repository_can_end_earlier_than_its_files_allow() {
        let status = PullStatus { paths: Some(vec!["docs/a.md".into()]), ..status("a", &[]) };
        let last = |last, safe: Option<&str>| {
            let safe_paths = safe.map(|folder| vec![folder.to_string()]);
            let LastStep { last, reason } = Policy { last, safe_paths, ..Policy::default() }.last_for(&status, &[]);
            (last, reason)
        };
        let beyond = Step::Merge;
        let outside = LastReason::Outside { paths: names(&["docs/a.md"]), added: vec![], beyond };
        assert_eq!(last(Step::Qa, None), (Step::Qa, None));
        assert_eq!(last(Step::Merge, None), (Step::Merge, Some(LastReason::Settings)));
        assert_eq!(last(Step::Merge, Some("docs")), (Step::Merge, Some(LastReason::Settings)));
        assert_eq!(last(Step::Merge, Some("src")), (Step::Pull, Some(outside)));
        // Another folder in `safe_paths` would not help.
        assert_eq!(last(Step::Pull, Some("src")), (Step::Pull, Some(LastReason::Settings)));
    }

    #[test]
    fn reason_goes_when_the_settings_let_the_pull_go_on() {
        let (_directory, mut ledger, _) = started();
        let end = |ledger: &Ledger| (card(ledger).last, card(ledger).last_reason);
        assert_eq!(end(&ledger), (Step::Qa, None));
        ledger.set_last(&pull(1), &LastStep::at_the_pull(LastReason::Unread)).unwrap();
        assert_eq!(end(&ledger), (Step::Pull, Some(LastReason::Unread)));
        // The same step for another reason.
        ledger.set_last(&pull(1), &LastStep::at_the_pull(LastReason::Renamed)).unwrap();
        assert_eq!(end(&ledger), (Step::Pull, Some(LastReason::Renamed)));
        ledger.set_last(&pull(1), &LastStep::of_repository(Step::Qa)).unwrap();
        assert_eq!(end(&ledger), (Step::Qa, None));
    }

    #[test]
    fn ready_needs_the_current_head() {
        let (_directory, mut ledger, session) = started();
        assert!(ledger.set_ready(session, &pull(1), "b").is_err());
        ledger.set_ready(session, &pull(1), "a").unwrap();
        let other = ledger.add_work("Other", 1).unwrap();
        let stranger = ledger.add_session(other, std::path::Path::new("/tmp"), 1).unwrap();
        assert!(ledger.set_ready(stranger, &pull(1), "a").is_err());
    }

    #[test]
    fn steps_finish_in_order() {
        let (_directory, mut ledger, session) = started();
        assert!(ledger.finish_step(session, &pull(1), &result(Step::Dev, true)).is_err());
        ledger.set_done(&pull(1), Step::Merge).unwrap();
        assert!(ledger.finish_step(session, &pull(1), &result(Step::Qa, true)).is_err());
        ledger.finish_step(session, &pull(1), &result(Step::Dev, false)).unwrap();
        assert_eq!((card(&ledger).done, card(&ledger).results.len()), (Step::Merge, 1));
        ledger.finish_step(session, &pull(1), &result(Step::Dev, true)).unwrap();
        ledger.finish_step(session, &pull(1), &result(Step::Qa, true)).unwrap();
        assert_eq!((card(&ledger).done, card(&ledger).results.len()), (Step::Qa, 2));
    }

    #[test]
    fn wider_reach_reaches_the_agent_of_an_open_pull() {
        let (_directory, mut ledger, session) = started();
        ledger.set_reach(&[pull(1)], Step::Pull, 3).unwrap().unwrap();
        let green = status("a", &[("unit", CheckState::Passed)]);
        ledger.save_status(&pull(1), &PullStatus { is_draft: true, ..green.clone() }, &[], 4).unwrap();
        ledger.set_reach(&[pull(1)], Step::Qa, 5).unwrap().unwrap();
        assert_eq!(ledger.read_inbox(session, 6).unwrap(), []);
        ledger.save_status(&pull(1), &PullStatus { state: PullState::Merged, ..green }, &[], 7).unwrap();
        ledger.set_reach(&[pull(1)], Step::Merge, 8).unwrap().unwrap();
        ledger.set_reach(&[pull(1)], Step::Qa, 9).unwrap().unwrap();
        assert_eq!(ledger.read_inbox(session, 10).unwrap().len(), 1);
    }

    #[test]
    fn narrowed_reach_forgets_the_time_to_look_again() {
        let (_directory, mut ledger, session) = started();
        ledger.set_done(&pull(1), Step::Merge).unwrap();
        ledger.set_wake(session, &pull(1), 100).unwrap();
        ledger.set_reach(&[pull(1)], Step::Merge, 6).unwrap().unwrap();
        assert_eq!(card(&ledger).wake_at, None);
    }

    #[test]
    fn steps_stay_within_the_reach() {
        let (_directory, mut ledger, session) = started();
        ledger.set_done(&pull(1), Step::Merge).unwrap();
        ledger.set_reach(&[pull(1)], Step::Merge, 3).unwrap().unwrap();
        assert!(ledger.finish_step(session, &pull(1), &result(Step::Dev, true)).is_err());
    }

    /// A pull request with everything that a merge needs.
    fn plan() -> Plan {
        Plan {
            reach: Step::Merge,
            last: Step::Qa,
            ready_head: Some("a".into()),
            is_without_ci: false,
            tried_head: None,
            needs_user: false,
            has_open_question: false,
            is_waiting: false,
            is_project_unsettled: false,
            is_told: false,
            is_stopped: false,
        }
    }

    fn green() -> PullStatus {
        status("a", &[("unit", CheckState::Passed)])
    }

    #[test]
    fn everything_in_order_merges() {
        assert_eq!(merge_block(Some(&green()), &green(), &plan()), None);
        assert_eq!(merge_block(Some(&green()), &green(), &Plan { reach: Step::Qa, ..plan() }), None);
        let approved = PullStatus { review: Some("APPROVED".into()), ..green() };
        assert_eq!(merge_block(Some(&approved), &approved, &plan()), None);
    }

    #[test]
    fn end_depends_on_the_reach_and_the_state() {
        let progress = |reach, last, done| Progress { reach, last, done, is_ended: false };
        let review = |review: &str| PullStatus { review: Some(review.into()), ..green() };
        let made = progress(Step::Pull, Step::Qa, Step::Pull);
        let left = |progress: &Progress, status: &PullStatus| left_at_end(progress, status, true, false);
        let rest = vec![Left::Merge, Left::Dev, Left::Qa];
        assert_eq!(left(&made, &green()), Some(rest.clone()));
        let waiting = left(&made, &review("REVIEW_REQUIRED")).unwrap();
        assert_eq!((waiting[0], &waiting[1..]), (Left::Review, &rest[..]));
        assert_eq!(left_at_end(&made, &green(), false, false), None, "nobody called it ready");
        assert_eq!(left_at_end(&made, &status("a", &[]), true, true), Some(rest), "a repository without CI");
        for unready in [
            status("a", &[]),
            status("a", &[("unit", CheckState::Failed)]),
            status("a", &[("unit", CheckState::Passed), ("build", CheckState::Running)]),
            PullStatus { state: PullState::Closed, ..green() },
            PullStatus { is_conflicting: Some(true), ..green() },
            review("CHANGES_REQUESTED"),
        ] {
            assert_eq!(left(&made, &unready), None, "{unready:?}");
        }
        let merged = PullStatus { state: PullState::Merged, ..green() };
        for (reach, done, expected) in [
            (Step::Merge, Step::Pull, None),
            (Step::Pull, Step::Merge, Some(vec![Left::Dev, Left::Qa])),
            (Step::Merge, Step::Merge, Some(vec![Left::Dev, Left::Qa])),
            (Step::Dev, Step::Merge, None),
            (Step::Dev, Step::Dev, Some(vec![Left::Qa])),
            (Step::Qa, Step::Dev, None),
            (Step::Qa, Step::Qa, Some(vec![])),
        ] {
            assert_eq!(left(&progress(reach, Step::Qa, done), &merged), expected, "{reach:?} {done:?}");
        }
        assert_eq!(left(&progress(Step::Merge, Step::Merge, Step::Merge), &merged), Some(vec![]));
    }

    /// The names of the works that the user hears about now. They count as heard afterwards.
    fn heard(ledger: &mut Ledger) -> Vec<Finish> {
        let finished = ledger.finished_works().unwrap();
        for (work, ..) in &finished {
            ledger.mark_finish_notified(*work).unwrap();
        }
        finished.into_iter().map(|(.., finish)| finish).collect()
    }

    #[test]
    fn end_of_a_work_is_news_once_until_it_goes_further() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.register("Label", &[1, 2].map(|number| NewPull::new(pull(number), None)), 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        let finish_one = |ledger: &mut Ledger, number| {
            ledger.save_status(&pull(number), &green(), &[], 2).unwrap();
            ledger.set_ready(session, &pull(number), "a").unwrap();
        };
        finish_one(&mut ledger, 1);
        assert_eq!(heard(&mut ledger), [], "the other one goes on");
        finish_one(&mut ledger, 2);
        let made = Finish {
            count: 2,
            stopped: 2,
            stopped_at: Some(Step::Pull),
            left: vec![Left::Merge, Left::Dev, Left::Qa],
            unseen: vec![],
        };
        assert_eq!(heard(&mut ledger), [made]);
        // A failure that passes again is nothing new.
        ledger.save_status(&pull(1), &status("a", &[("unit", CheckState::Failed)]), &[], 3).unwrap();
        assert_eq!(heard(&mut ledger), []);
        ledger.save_status(&pull(1), &green(), &[], 4).unwrap();
        assert_eq!(heard(&mut ledger), []);
        // A wider reach is.
        ledger.set_reach(&[pull(1)], Step::Merge, 5).unwrap().unwrap();
        assert_eq!(heard(&mut ledger), []);
        ledger.set_done(&pull(1), Step::Merge).unwrap();
        assert_eq!(heard(&mut ledger)[0].stopped_at, None, "they went differently far");
        // So is another pull request.
        ledger.add_pull(work, &pull(3), None).unwrap();
        assert_eq!(heard(&mut ledger), []);
        finish_one(&mut ledger, 3);
        assert_eq!(heard(&mut ledger)[0].count, 3);
    }

    #[test]
    fn pulls_of_a_build_are_on_the_page_of_its_project() {
        let (_directory, ledger, project, _) = crate::build::tests::building();
        let build: i64 = ledger
            .connection
            .query_row("SELECT id FROM works WHERE project = ?1", [project], |row| row.get(0))
            .unwrap();
        let page = Some(format!("/projects/{project}?page=pulls"));
        assert_eq!(ledger.page_of_pulls(build).unwrap(), page);
        assert_eq!(ledger.page_of_pulls(project).unwrap(), page);
        ledger.connection.execute("UPDATE works SET project = NULL WHERE id = ?1", [build]).unwrap();
        assert_eq!(ledger.page_of_pulls(build).unwrap(), Some(format!("/projects/{build}?page=pulls")));
        let (_directory, ledger, _) = started();
        assert_eq!(ledger.page_of_pulls(1).unwrap(), None);
    }

    #[test]
    fn end_of_a_work_waits_for_an_open_question() {
        let (_directory, mut ledger, _) = started();
        ledger.set_done(&pull(1), Step::Qa).unwrap();
        let question = ledger.ask(1, &crate::questions::tests::sorting(), None, 2).unwrap().unwrap();
        assert_eq!(heard(&mut ledger), []);
        questions::close(&ledger.connection, question, 3).unwrap();
        let draft = NewQuestion { kind: QuestionKind::Send, ..crate::questions::tests::sorting() };
        ledger.ask(1, &draft, None, 4).unwrap().unwrap();
        let lesson = questions::about_lesson(questions::Depth::Must, "Order".into(), "By date".into(), String::new());
        ledger.ask(1, &lesson, None, 4).unwrap().unwrap();
        assert_eq!(
            heard(&mut ledger),
            [Finish { count: 1, stopped: 0, stopped_at: None, left: vec![], unseen: vec![] }]
        );
    }

    #[test]
    fn update_closes_the_old_question_and_keeps_quiet_about_what_had_ended() {
        let (directory, mut ledger) = ledger();
        let ended = ledger.register("Ended", &[NewPull::new(pull(1), None)], 1).unwrap();
        ledger.register("Going", &[NewPull::new(pull(2), None)], 1).unwrap();
        ledger.set_done(&pull(1), Step::Merge).unwrap();
        for number in [1, 2] {
            ledger.save_status(&pull(number), &green(), &[], 2).unwrap();
        }
        let old = NewQuestion { kind: QuestionKind::Advance, ..crate::questions::tests::sorting() };
        let open = ledger.ask(ended, &old, None, 2).unwrap().unwrap();
        ledger
            .connection
            .execute_batch(
                &[
                    crate::last_step::UNDO,
                    crate::waits::UNDO,
                    crate::failures::UNDO,
                    crate::topics::UNDO,
                    crate::away::UNDO,
                    crate::limits::UNDO,
                    crate::usage::UNDO,
                    crate::changes::UNDO,
                    crate::pause::UNDO,
                    UNDO,
                    crate::resume::UNDO,
                    crate::claude::UNDO,
                    crate::replies::UNDO,
                    crate::pictures::UNDO,
                    crate::quotes::UNDO,
                    crate::subagents::UNDO,
                    crate::history::UNDO,
                ]
                .concat(),
            )
            .unwrap();
        ledger
            .connection
            .execute_batch(
                "ALTER TABLE pulls DROP COLUMN notified_reach; ALTER TABLE works DROP COLUMN is_start_notified;
                 ALTER TABLE deliveries DROP COLUMN is_from_user;
                 ALTER TABLE tasks ADD COLUMN is_refused INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE tasks DROP COLUMN place;
                 ALTER TABLE tasks DROP COLUMN kept_by;
                 ALTER TABLE tasks DROP COLUMN has_passed;
                 ALTER TABLE deliveries DROP COLUMN is_purged;
                 ALTER TABLE documents DROP COLUMN is_purged;
                 ALTER TABLE works DROP COLUMN closed_at;
                 ALTER TABLE sessions DROP COLUMN closing;
                 PRAGMA user_version = 21;",
            )
            .unwrap();
        drop(ledger);
        let mut ledger = Ledger::open(&directory.path().join("data/test.db")).unwrap();
        let question = ledger.question(open).unwrap().unwrap();
        assert_eq!((question.state, question.answer), (QuestionState::Closed, None));
        assert_eq!(heard(&mut ledger), []);
        ledger.set_done(&pull(2), Step::Merge).unwrap();
        assert_eq!(heard(&mut ledger).len(), 1, "what ends later is still news");
    }

    #[test]
    fn each_missing_condition_blocks() {
        let review = |review: &str| PullStatus { review: Some(review.into()), ..green() };
        let state = |state: &str| PullStatus { merge_state: state.into(), ..green() };
        for (now, expected) in [
            (PullStatus { state: PullState::Closed, ..green() }, Block::NotOpen),
            (PullStatus { is_own: false, ..green() }, Block::NotOwn),
            (PullStatus { is_draft: true, ..green() }, Block::Draft),
            (PullStatus { is_default_base: false, ..green() }, Block::OtherBase),
            (PullStatus { is_stacked: true, ..green() }, Block::Stacked),
            (status("a", &[]), Block::Checks),
            (status("a", &[("unit", CheckState::Passed), ("build", CheckState::Running)]), Block::Checks),
            (status("a", &[("unit", CheckState::Failed)]), Block::Checks),
            (review("CHANGES_REQUESTED"), Block::Review),
            (review("REVIEW_REQUIRED"), Block::Review),
            (state("BLOCKED"), Block::GitHub),
            (state("UNKNOWN"), Block::GitHub),
            (state("UNSTABLE"), Block::GitHub),
            (state(""), Block::GitHub),
            (PullStatus { merge_method: None, ..green() }, Block::GitHub),
        ] {
            assert_eq!(merge_block(Some(&now), &now, &plan()), Some(expected), "{now:?}");
        }
        for (plan, expected) in [
            (Plan { reach: Step::Pull, ..plan() }, Block::OutOfReach),
            (Plan { last: Step::Pull, reach: Step::Pull, ..plan() }, Block::OutOfReach),
            (Plan { needs_user: true, ..plan() }, Block::Question),
            (Plan { has_open_question: true, ..plan() }, Block::Question),
            (Plan { ready_head: None, ..plan() }, Block::NotReady),
            (Plan { tried_head: Some("a".into()), ..plan() }, Block::Tried),
            (Plan { is_project_unsettled: true, ..plan() }, Block::Project),
            (Plan { is_told: true, ..plan() }, Block::Told),
            (Plan { is_waiting: true, reach: Step::Pull, ..plan() }, Block::After),
        ] {
            assert_eq!(merge_block(Some(&green()), &green(), &plan), Some(expected), "{plan:?}");
        }
    }

    /// CI may list one finished job before the others.
    #[test]
    fn checks_have_to_pass_twice_on_the_same_commit() {
        let running = status("a", &[("unit", CheckState::Running)]);
        let older = status("b", &[("unit", CheckState::Passed)]);
        for before in [None, Some(&running), Some(&older)] {
            assert_eq!(merge_block(before, &green(), &plan()), Some(Block::Checks));
        }
    }

    #[test]
    fn permission_replaces_only_the_checks() {
        let plan = Plan { is_without_ci: true, ..plan() };
        let none = status("a", &[]);
        let block = |now: PullStatus, plan: &Plan| merge_block(Some(&now), &now, plan);
        assert_eq!(block(none.clone(), &plan), None);
        assert_eq!(merge_block(None, &none, &plan), Some(Block::Checks), "checks may still start");
        assert_eq!(merge_block(Some(&status("b", &[])), &none, &plan), Some(Block::Checks));
        for (now, expected) in [
            (status("a", &[("unit", CheckState::Running)]), Block::Checks),
            (status("a", &[("unit", CheckState::Failed)]), Block::Checks),
            (PullStatus { is_draft: true, ..none.clone() }, Block::Draft),
            (PullStatus { review: Some("REVIEW_REQUIRED".into()), ..none.clone() }, Block::Review),
            (PullStatus { merge_state: "BLOCKED".into(), ..none.clone() }, Block::GitHub),
            (PullStatus { head: "b".into(), ..none.clone() }, Block::NotReady),
        ] {
            assert_eq!(block(now, &plan), Some(expected));
        }
        for (plan, expected) in [
            (Plan { reach: Step::Pull, ..plan.clone() }, Block::OutOfReach),
            (Plan { has_open_question: true, ..plan.clone() }, Block::Question),
            (Plan { is_waiting: true, ..plan.clone() }, Block::After),
        ] {
            assert_eq!(block(none.clone(), &plan), Some(expected));
        }
    }

    #[test]
    fn new_push_needs_a_new_word_of_the_agent() {
        let pushed = status("b", &[("unit", CheckState::Passed)]);
        assert_eq!(merge_block(Some(&pushed), &pushed, &plan()), Some(Block::NotReady));
        // A merge that failed on the last commit may be tried on this one.
        let plan = Plan { ready_head: Some("b".into()), tried_head: Some("a".into()), ..plan() };
        assert_eq!(merge_block(Some(&pushed), &pushed, &plan), None);
    }

    #[test]
    fn missing_fields_never_merge() {
        let old = r#"{"title":"Fix","state":"open","head":"a","is_conflicting":false,"review":null,
            "checks":[{"name":"unit","state":"passed","url":"","run":"1"}]}"#;
        let old: PullStatus = serde_json::from_str(old).unwrap();
        assert!(merge_block(Some(&old), &old, &plan()).is_some());
    }
}
