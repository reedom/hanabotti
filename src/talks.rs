//! What the page of a project shows under its talks. It only grows, so the board has the latest and the page asks for the
//! rest.
use anyhow::Result;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::build::{self, Told};
use crate::ledger::Ledger;
use crate::unapproved::{self, Posted};

/// How many of each kind a project has on the board.
const LATEST: i64 = 10;
/// How many older ones come at once.
const OLDER: i64 = 50;

/// A project shows its build along with it. `works` is the one that a talk belongs to.
const OWNER: &str = "ifnull(works.project, works.id)";
const IS_TOLD: &str = "deliveries.kind = '\"told\"'";
const IS_POSTED: &str = "is_unapproved AND outbox.state = 'sent'";

/// How many talks a work has, along with its build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct TalkCount {
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub told: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub posted: i64,
}

/// All talks of a work from the one that the page shows last, and some older ones if `older` is true. One answer has no
/// gap and nothing twice, whatever arrived since the page asked before.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Span {
    pub work: i64,
    pub from: i64,
    #[serde(default)]
    pub older: bool,
}

impl Span {
    fn extra(self) -> i64 {
        if self.older { OLDER } else { 0 }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Talks {
    pub told: Vec<Told>,
    pub posted: Vec<Posted>,
    pub counts: Vec<TalkCount>,
}

impl Ledger {
    /// The latest of each project, and how many there are.
    pub fn talks(&self) -> Result<Talks> {
        self.talks_among("works.closed_at IS NULL")
    }

    /// The same for one project.
    pub(crate) fn talks_of(&self, project: i64) -> Result<Talks> {
        self.talks_among(&format!("{OWNER} = {project}"))
    }

    /// `among` is SQL about `works`.
    fn talks_among(&self, among: &str) -> Result<Talks> {
        let latest = |ids: &str, count: i64| build::told_among(&self.connection, ids, [count]);
        let told = latest(
            &format!(
                "SELECT id FROM (SELECT deliveries.id, row_number() OVER (PARTITION BY {OWNER} ORDER BY deliveries.id DESC) AS place
                     FROM deliveries JOIN works ON works.id = deliveries.work WHERE {IS_TOLD} AND {among}) WHERE place <= ?1"
            ),
            LATEST,
        )?;
        let posted = unapproved::posted_among(
            &self.connection,
            &format!(
                "SELECT question FROM (SELECT question,
                         row_number() OVER (PARTITION BY {OWNER} ORDER BY outbox.ended_at DESC, question DESC) AS place
                     FROM outbox JOIN questions ON questions.id = question JOIN works ON works.id = questions.work
                     WHERE {IS_POSTED} AND {among}) WHERE place <= ?1"
            ),
            [LATEST],
        )?;
        let mut statement = self.connection.prepare(&format!(
            "SELECT owner, sum(told), sum(posted) FROM (
                 SELECT {OWNER} AS owner, count(*) AS told, 0 AS posted
                     FROM deliveries JOIN works ON works.id = deliveries.work WHERE {IS_TOLD} AND {among} GROUP BY owner
                 UNION ALL
                 SELECT {OWNER} AS owner, 0, count(*)
                     FROM outbox JOIN questions ON questions.id = question JOIN works ON works.id = questions.work
                     WHERE {IS_POSTED} AND {among} GROUP BY owner
             ) GROUP BY owner ORDER BY owner"
        ))?;
        let counts = statement
            .query_map([], |row| Ok(TalkCount { work: row.get(0)?, told: row.get(1)?, posted: row.get(2)? }))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Talks { told, posted, counts })
    }

    pub fn told_in(&self, span: Span) -> Result<Vec<Told>> {
        let own = format!(
            "SELECT deliveries.id FROM deliveries JOIN works ON works.id = deliveries.work WHERE {IS_TOLD} AND {OWNER} = ?1"
        );
        let ids = format!(
            "{own} AND deliveries.id >= ?2 UNION
             SELECT id FROM ({own} AND deliveries.id < ?2 ORDER BY deliveries.id DESC LIMIT ?3)"
        );
        build::told_among(&self.connection, &ids, params![span.work, span.from, span.extra()])
    }

    /// `from` is the question of a comment.
    pub fn posted_in(&self, span: Span) -> Result<Vec<Posted>> {
        let own = format!(
            "SELECT question FROM outbox JOIN questions ON questions.id = question JOIN works ON works.id = questions.work
                 WHERE {IS_POSTED} AND {OWNER} = ?1"
        );
        let start = "(SELECT ended_at, question FROM outbox WHERE question = ?2)";
        let ids = format!(
            "{own} AND (outbox.ended_at, question) >= {start} UNION
             SELECT question FROM ({own} AND (outbox.ended_at, question) < {start}
                 ORDER BY outbox.ended_at DESC, question DESC LIMIT ?3)"
        );
        unapproved::posted_among(&self.connection, &ids, params![span.work, span.from, span.extra()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::tests::ledger;

    fn add_told(ledger: &Ledger, work: i64, count: i64, is_from_user: bool) {
        for _ in 0..count {
            ledger
                .connection
                .execute(
                    "INSERT INTO deliveries (source_id, work, kind, detail, created_at, is_from_user)
                     SELECT 'told:' || (ifnull(max(id), 0) + 1), ?1, '\"told\"', 'text', 1, ?2 FROM deliveries",
                    params![work, is_from_user],
                )
                .unwrap();
        }
    }

    /// A project with its build, and another work.
    fn works(ledger: &mut Ledger) -> [i64; 3] {
        let [project, build, other] = ["Project", "Build", "Other"].map(|name| ledger.add_work(name, 1).unwrap());
        ledger.connection.execute("UPDATE works SET project = ?1 WHERE id = ?2", [project, build]).unwrap();
        [project, build, other]
    }

    fn ids(told: &[Told]) -> Vec<i64> {
        told.iter().map(|one| one.id).collect()
    }

    #[test]
    fn busy_project_leaves_the_latest_talks_of_a_quiet_one_on_the_board() {
        let (_directory, mut ledger) = ledger();
        let [project, build, quiet] = works(&mut ledger);
        add_told(&ledger, quiet, 2, false);
        add_told(&ledger, project, 1, true);
        for work in [project, build].repeat(20) {
            add_told(&ledger, work, 1, false);
        }
        let talks = ledger.talks().unwrap();
        assert_eq!(ids(&talks.told), [(34..=43).rev().collect::<Vec<i64>>(), vec![2, 1]].concat(), "the latest first");
        let counts = [(project, 41), (quiet, 2)].map(|(work, told)| TalkCount { work, told, posted: 0 });
        assert_eq!(talks.counts, counts);
        add_told(&ledger, build, 200, false);
        assert_eq!(ledger.talks().unwrap().told.len(), 12, "the board does not grow");
    }

    #[test]
    fn older_talks_come_once_and_without_a_gap_while_new_ones_arrive() {
        let (_directory, mut ledger) = ledger();
        let [project, build, other] = works(&mut ledger);
        for work in [project, other, build].repeat(50) {
            add_told(&ledger, work, 1, false);
        }
        let own = |ledger: &Ledger| -> Vec<i64> {
            ledger.told().unwrap().iter().filter(|one| one.work != other).map(|one| one.id).collect()
        };
        let mut shown =
            ids(&ledger.talks().unwrap().told.into_iter().filter(|one| one.work != other).collect::<Vec<_>>());
        for wanted in [62, 114, 116] {
            add_told(&ledger, build, 2, false);
            let span = Span { work: project, from: *shown.last().unwrap(), older: true };
            shown = ids(&ledger.told_in(span).unwrap());
            assert_eq!(shown, own(&ledger)[..wanted.min(own(&ledger).len())]);
        }
        assert_eq!(shown, own(&ledger), "all of them");
        let again = Span { work: project, from: shown[4], older: false };
        assert_eq!(ids(&ledger.told_in(again).unwrap()), shown[..5]);
    }

    #[test]
    fn comments_of_a_project_come_in_the_same_way() {
        let (_directory, mut ledger) = ledger();
        let [project, build, other] = works(&mut ledger);
        // The order in which they went out is not the one in which they were written.
        for (question, work) in [project, other, build].repeat(25).into_iter().enumerate() {
            let question = question as i64 + 1;
            let content = r#"{"draft":{"place":"Linear DEMO-1"}}"#;
            ledger
                .connection
                .execute(
                    "INSERT INTO questions (id, work, kind, state, content, created_at) VALUES (?1, ?2, 'send', 'answered', ?3, 1)",
                    params![question, work, content],
                )
                .unwrap();
            ledger
                .connection
                .execute(
                    "INSERT INTO outbox (question, text, state, link, approved_at, ended_at, is_unapproved)
                     VALUES (?1, 'text', 'sent', '', 1, ?2, 1)",
                    params![question, 100 - question / 2],
                )
                .unwrap();
        }
        let questions = |posted: Vec<Posted>| posted.iter().map(|one| one.question).collect::<Vec<_>>();
        let all = questions(ledger.posted_in(Span { work: project, from: 75, older: true }).unwrap());
        assert_eq!(all.len(), 50);
        let talks = ledger.talks().unwrap();
        assert_eq!(
            talks.counts,
            [(project, 50), (other, 25)].map(|(work, posted)| TalkCount { work, told: 0, posted })
        );
        let mut latest = questions(talks.posted);
        latest.retain(|question| question % 3 != 2);
        assert_eq!(latest, all[..10]);
        let more = Span { work: project, from: latest[9], older: true };
        assert_eq!(questions(ledger.posted_in(more).unwrap()), all);
        assert_eq!(questions(ledger.posted_in(Span { older: false, ..more }).unwrap()), latest);
    }
}
