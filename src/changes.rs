//! What the agent of a pull request says about it. It decides no merge. GitHub shows the changes themselves.
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::delivery::check_owner;
use crate::documents::{self, DocumentRef, Media};
use crate::ledger::{Ledger, PullKey};
use crate::questions::word;

/// One explanation for a pull request, and `head` is the commit that it is about. `explains` keeps a picture for it.
pub(crate) const CHANGES: &str = "
CREATE TABLE explanations (
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    head TEXT NOT NULL,
    what TEXT NOT NULL,
    points TEXT NOT NULL,
    before_ids TEXT NOT NULL,
    after_ids TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (repo, number)
);
ALTER TABLE documents ADD COLUMN explains TEXT;
";

/// Brings a new database back to the version before this one, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str = "DROP TABLE explanations; ALTER TABLE documents DROP COLUMN explains;";

const MAX_POINTS: usize = 12;
const MAX_WHAT: usize = 2_000;
const MAX_WHY: usize = 500;

/// A place that the agent wants the user to look at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub path: String,
    /// A line of the file as it is after the change.
    pub line: Option<u32>,
    pub why: String,
}

/// A point with the way to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ShownPoint {
    pub path: String,
    pub line: Option<u32>,
    pub why: String,
    pub link: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Explanation {
    pub head: String,
    /// Whether the last look at GitHub found another commit than `head`.
    pub is_old: bool,
    pub what: String,
    pub points: Vec<ShownPoint>,
    pub before: Vec<DocumentRef>,
    pub after: Vec<DocumentRef>,
    #[cfg_attr(test, ts(type = "number"))]
    pub at: i64,
}

/// What the agent writes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewExplanation {
    pub what: String,
    #[serde(default)]
    pub points: Vec<Point>,
    #[serde(default)]
    pub before: Vec<i64>,
    #[serde(default)]
    pub after: Vec<i64>,
}

/// GitHub names a file on the page of the changes by the hash of its path, and a line after the change with R.
fn link(pull: &PullKey, point: &Point) -> String {
    let file: String = Sha256::digest(&point.path).iter().map(|byte| format!("{byte:02x}")).collect();
    let line = point.line.map(|line| format!("R{line}")).unwrap_or_default();
    format!("https://github.com/{}/pull/{}/files#diff-{file}{line}", pull.repo, pull.number)
}

fn check(new: &NewExplanation, head: &str) -> Result<()> {
    if head.len() != 40 || !head.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("--head takes the full SHA of the commit");
    }
    if new.what.trim().is_empty() || new.what.chars().count() > MAX_WHAT {
        bail!("what says in up to {MAX_WHAT} letters what changes for the one who uses it");
    }
    if new.points.len() > MAX_POINTS {
        bail!("name up to {MAX_POINTS} points, the most important first");
    }
    let is_bad = |point: &Point| {
        point.path.trim().is_empty()
            || point.line == Some(0)
            || point.why.trim().is_empty()
            || point.why.chars().count() > MAX_WHY
    };
    if new.points.iter().any(is_bad) {
        bail!("every point has a path, a line that starts at 1 or null, and why in up to {MAX_WHY} letters");
    }
    Ok(())
}

/// Keeps the pictures for this pull request. Those that explain it already may do so again after a push.
fn take_pictures(connection: &Connection, session: i64, pull: &PullKey, pictures: &[i64]) -> Result<()> {
    let sql = format!(
        "UPDATE documents SET explains = ?3 WHERE id = ?1 AND media IN (?4, ?5)
         AND work = (SELECT work FROM sessions WHERE id = ?2) AND (explains = ?3 OR {})",
        documents::IS_FREE
    );
    for picture in pictures {
        let values = params![picture, session, pull.to_string(), word(&Media::Png)?, word(&Media::Jpeg)?];
        if connection.execute(&sql, values)? == 0 {
            bail!("this work has no picture {picture} that is still free. Only PNG and JPEG show a screen");
        }
    }
    Ok(())
}

pub(crate) fn is_explained(connection: &Connection, pull: &PullKey) -> Result<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM explanations WHERE repo = ?1 AND number = ?2)";
    Ok(connection.query_row(sql, params![pull.repo, pull.number], |row| row.get(0))?)
}

impl Ledger {
    /// Takes the place of what the agent said before.
    pub fn explain_pull(
        &mut self,
        session: i64,
        pull: &PullKey,
        head: &str,
        new: &NewExplanation,
        now: i64,
    ) -> Result<()> {
        check(new, head)?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_owner(&transaction, session, pull)?;
        take_pictures(&transaction, session, pull, &new.before)?;
        take_pictures(&transaction, session, pull, &new.after)?;
        transaction.execute(
            "INSERT OR REPLACE INTO explanations (repo, number, head, what, points, before_ids, after_ids, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                pull.repo,
                pull.number,
                head.to_lowercase(),
                new.what.trim(),
                serde_json::to_string(&new.points)?,
                serde_json::to_string(&new.before)?,
                serde_json::to_string(&new.after)?,
                now
            ],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn explanation(&self, pull: &PullKey) -> Result<Option<Explanation>> {
        let sql = "SELECT head, what, points, before_ids, after_ids, at,
                          ifnull(head <> (SELECT status ->> '$.head' FROM pulls
                              WHERE pulls.repo = explanations.repo AND pulls.number = explanations.number), 0)
                   FROM explanations WHERE repo = ?1 AND number = ?2";
        let row = self.connection.query_row(sql, params![pull.repo, pull.number], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        });
        let Some((head, what, points, before, after, at, is_old)) = row.optional()? else { return Ok(None) };
        let pictures =
            |ids: String| documents::among(&self.connection, "id IN (SELECT value FROM json_each(?1))", [ids]);
        Ok(Some(Explanation {
            head,
            is_old,
            what,
            points: serde_json::from_str::<Vec<Point>>(&points)?
                .into_iter()
                .map(|point| ShownPoint {
                    link: link(pull, &point),
                    path: point.path,
                    line: point.line,
                    why: point.why,
                })
                .collect(),
            before: pictures(before)?,
            after: pictures(after)?,
            at,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::{add, building};
    use crate::quotes::{self, Home, Place, Quote, tests::quote};

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    fn pull() -> PullKey {
        "acme/app#1".parse().unwrap()
    }

    /// The hashes are those that GitHub has on its own pages. The second file is from golang/go.
    #[test]
    fn points_lead_to_the_line_on_github() {
        let link = |path: &str, line| link(&pull(), &Point { path: path.into(), line, why: "x".into() });
        let page = "https://github.com/acme/app/pull/1/files#diff-";
        let known = "0ac7b1b9aa929ac1830133281bc76ffe1a861b40fa0e9b15f75bfce3d980d27a";
        assert_eq!(link("pkg/cmd/pr/create/regexp_writer.go", Some(28)), format!("{page}{known}R28"));
        let known = "7c37fdf181ecbb330b13c89d80b3a6b383158e2603ad698155bb10b0c1498357";
        assert_eq!(link("test/fixedbugs/issue27836.dir/Äfoo.go", None), format!("{page}{known}"));
        let odd = link("docs/使い方 の 説明#1.md", Some(3));
        assert!(odd.strip_prefix(page).unwrap().bytes().all(|byte| byte.is_ascii_alphanumeric()), "{odd}");
    }

    #[test]
    fn explanation_belongs_to_a_commit_and_its_pictures_stay_free_for_nothing_else() {
        let (_directory, mut ledger, project, session) = building();
        add(&mut ledger, session, 1, &[]).unwrap();
        let work = ledger.work_of(session).unwrap();
        let picture = ledger.add_document(work, "Before", PNG, 1).unwrap();
        let page = ledger.add_document(work, "Page", b"<!doctype html><p>", 1).unwrap();
        let point = Point { path: "a.rs".into(), line: Some(3), why: "It decides".into() };
        let new =
            NewExplanation { what: " It is faster ".into(), points: vec![point], before: vec![picture], after: vec![] };
        assert_eq!(ledger.explanation(&pull()).unwrap(), None);
        ledger.explain_pull(session, &pull(), HEAD, &new, 5).unwrap();
        let told = ledger.explanation(&pull()).unwrap().unwrap();
        assert_eq!((told.head.as_str(), told.what.as_str()), (HEAD, "It is faster"));
        assert_eq!((told.points[0].path.as_str(), told.points[0].line), ("a.rs", Some(3)));
        assert_eq!((told.before[0].id, told.after.len()), (picture, 0));
        assert!(!told.is_old, "nobody has looked at GitHub yet");
        let next = HEAD.replace('0', "f");
        let look = |ledger: &mut Ledger, head: &str| {
            ledger.save_status(&pull(), &crate::ledger::tests::status(head, &[]), &[], 5).unwrap();
            ledger.explanation(&pull()).unwrap().unwrap().is_old
        };
        assert_eq!((look(&mut ledger, HEAD), look(&mut ledger, &next)), (false, true));
        ledger.explain_pull(session, &pull(), &next, &new, 6).unwrap();
        assert_eq!(ledger.explanation(&pull()).unwrap().unwrap().head, next);

        let refused = [
            (project, HEAD, new.clone()),
            (session, "0123456", new.clone()),
            (session, HEAD, NewExplanation { what: " ".into(), ..new.clone() }),
            (session, HEAD, NewExplanation { after: vec![page], ..new.clone() }),
            (session, HEAD, NewExplanation { after: vec![99], ..new.clone() }),
            (
                session,
                HEAD,
                NewExplanation { points: vec![Point { path: "a".into(), line: Some(0), why: "b".into() }], ..new },
            ),
        ];
        for (who, head, new) in refused {
            assert!(ledger.explain_pull(who, &pull(), head, &new, 7).is_err(), "{who} {head} {new:?}");
        }
        assert_eq!(ledger.explanation(&pull()).unwrap().unwrap().head, next);

        // The page is about the project, whose agent did not make the picture.
        let place = Some(Place { left: 0, top: 0, width: 1, height: 1 });
        let about = |document| Quote { document: Some(document), place: place.clone(), ..quote("") };
        let home = Home::Work(ledger.work_of(project).unwrap());
        let loose = ledger.add_document(work, "Loose", PNG, 1).unwrap();
        let refusal = |document| quotes::mismatch(&ledger.connection, home, Some(&about(document)), Some(PNG)).unwrap();
        assert_eq!((refusal(picture), refusal(loose).is_some()), (None, true));

        // Another work may register the same pull request.
        ledger.remove_work(work, 8).unwrap();
        assert_eq!(ledger.explanation(&pull()).unwrap(), None);
    }
}
