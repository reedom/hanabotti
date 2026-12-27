//! What a pull request changes: the facts from GitHub, and what its agent says about them. Neither decides a merge.
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::delivery::check_owner;
use crate::documents::{self, DocumentRef, Media};
use crate::github::Gh;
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

/// GitHub lists no more files of one pull request.
const MAX_FILES: usize = 3000;
/// A longer text of one file would hold up the page.
const MAX_PATCH: usize = 512 * 1024;
const MAX_PATCHES: usize = 4 * 1024 * 1024;
/// Pull requests whose changes stay in memory.
const MAX_KEPT: usize = 12;
/// The largest list has 30 pages.
const FILES_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_POINTS: usize = 12;
const MAX_WHAT: usize = 2_000;
const MAX_WHY: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum FileState {
    Added,
    Removed,
    Renamed,
    Modified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct FileChange {
    pub path: String,
    /// Where a renamed file was before.
    pub previous: Option<String>,
    pub state: FileState,
    pub added: u32,
    pub removed: u32,
    /// None for a picture, and for a text that is too long to show.
    pub patch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Changes {
    pub head: String,
    pub files: Vec<FileChange>,
    /// There may be more files than GitHub lists.
    pub is_cut: bool,
}

/// A place that the agent wants the user to look at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub path: String,
    /// A line of the file as it is after the change.
    pub line: Option<u32>,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Explanation {
    pub head: String,
    pub what: String,
    pub points: Vec<Point>,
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

fn file_change(file: &Value) -> Result<FileChange> {
    let text = |name: &str| file[name].as_str().map(str::to_string);
    let count = |name: &str| file[name].as_u64().and_then(|count| u32::try_from(count).ok()).unwrap_or(0);
    Ok(FileChange {
        path: text("filename").context("a file without a name")?,
        previous: text("previous_filename"),
        state: match file["status"].as_str() {
            Some("added" | "copied") => FileState::Added,
            Some("removed") => FileState::Removed,
            Some("renamed") => FileState::Renamed,
            _ => FileState::Modified,
        },
        added: count("additions"),
        removed: count("deletions"),
        patch: text("patch").filter(|patch| patch.len() <= MAX_PATCH),
    })
}

/// Takes the pages that `gh api --paginate --slurp` returns.
fn read(pages: &Value, head: &str) -> Result<Changes> {
    let pages = pages.as_array().context("GitHub returned no list of files")?;
    let files: Vec<&Value> = pages
        .iter()
        .map(|page| page.as_array().context("a page is no list of files"))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    let mut left = MAX_PATCHES;
    let mut changes = files.iter().map(|file| file_change(file)).collect::<Result<Vec<_>>>()?;
    for change in &mut changes {
        match change.patch.as_ref().map(String::len) {
            Some(length) if length > left => change.patch = None,
            Some(length) => left -= length,
            None => {}
        }
    }
    Ok(Changes { head: head.to_string(), is_cut: changes.len() >= MAX_FILES, files: changes })
}

async fn head_now(gh: &Gh, path: &str) -> Result<String> {
    let head = String::from_utf8(gh.run(&["api", path, "--jq", ".head.sha"]).await?)?.trim().to_string();
    if head.len() != 40 {
        bail!("GitHub does not name the commit");
    }
    Ok(head)
}

/// Reads from GitHub only when the page asks, and not again for the same commit.
#[derive(Default)]
pub struct Reader {
    /// None while filming.
    pub gh: Option<Gh>,
    kept: Mutex<VecDeque<(PullKey, Changes)>>,
}

impl Reader {
    pub fn new(gh: Option<Gh>) -> Reader {
        Reader { gh, kept: Mutex::default() }
    }

    pub fn keep(&self, pull: &PullKey, changes: Changes) {
        let mut kept = self.kept.lock().expect("no panics while locked");
        kept.retain(|(known, _)| known != pull);
        kept.push_front((pull.clone(), changes));
        kept.truncate(MAX_KEPT);
    }

    /// `head` is the commit that the last look at GitHub found.
    pub async fn changes(&self, pull: &PullKey, head: &str) -> Result<Changes> {
        let kept = self.kept.lock().expect("no panics while locked").iter().find(|(known, _)| known == pull).cloned();
        if let Some((_, changes)) = kept.filter(|(_, changes)| changes.head == head) {
            return Ok(changes);
        }
        let gh = self.gh.as_ref().context("nothing is read while filming")?;
        let path = format!("repos/{}/pulls/{}", pull.repo, pull.number);
        // The files do not say it: GitHub names the base for one that is gone.
        let before = head_now(gh, &path).await?;
        let files = format!("{path}/files?per_page=100");
        let pages = gh.run_for(FILES_TIMEOUT, &["api", &files, "--paginate", "--slurp"]).await?;
        if head_now(gh, &path).await? != before {
            bail!("somebody has pushed in between");
        }
        let changes = read(&serde_json::from_slice(&pages)?, &before)?;
        self.keep(pull, changes.clone());
        Ok(changes)
    }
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
        let sql =
            "SELECT head, what, points, before_ids, after_ids, at FROM explanations WHERE repo = ?1 AND number = ?2";
        let row = self.connection.query_row(sql, params![pull.repo, pull.number], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get(5)?,
            ))
        });
        let Some((head, what, points, before, after, at)) = row.optional()? else { return Ok(None) };
        let pictures =
            |ids: String| documents::among(&self.connection, "id IN (SELECT value FROM json_each(?1))", [ids]);
        Ok(Some(Explanation {
            head,
            what,
            points: serde_json::from_str(&points)?,
            before: pictures(before)?,
            after: pictures(after)?,
            at,
        }))
    }

    /// The commit of a registered pull request at the last look. The outer None is for any other pull request.
    pub fn known_head(&self, pull: &PullKey) -> Result<Option<Option<String>>> {
        let sql = "SELECT status ->> '$.head' FROM pulls WHERE repo = ?1 AND number = ?2";
        Ok(self.connection.query_row(sql, params![pull.repo, pull.number], |row| row.get(0)).optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::{add, building};
    use crate::quotes::{self, Home, Place, Quote, tests::quote};
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    fn file(name: &str, status: &str, more: Value) -> Value {
        let mut file = json!({ "filename": name, "status": status, "additions": 1, "deletions": 0,
        });
        file.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        file
    }

    fn pull() -> PullKey {
        "acme/app#1".parse().unwrap()
    }

    #[test]
    fn every_kind_of_change_is_read() {
        let pages = json!([
            [file("a.rs", "modified", json!({ "patch": "@@ -1 +1 @@\n-a\n+b" })), file("b.png", "added", json!({}))],
            [file("new.rs", "renamed", json!({ "previous_filename": "old.rs" })), file("c.rs", "removed", json!({}))]
        ]);
        let changes = read(&pages, HEAD).unwrap();
        assert_eq!((changes.head.as_str(), changes.is_cut), (HEAD, false));
        let states: Vec<FileState> = changes.files.iter().map(|file| file.state).collect();
        assert_eq!(states, [FileState::Modified, FileState::Added, FileState::Renamed, FileState::Removed]);
        assert_eq!(changes.files[0].patch.as_deref(), Some("@@ -1 +1 @@\n-a\n+b"));
        assert_eq!(changes.files[2].previous.as_deref(), Some("old.rs"));
        assert_eq!(read(&json!([[]]), HEAD).unwrap(), Changes { head: HEAD.into(), files: vec![], is_cut: false });
    }

    #[test]
    fn answers_that_do_not_fit_together_are_no_empty_change() {
        for pages in [json!({ "message": "Not Found" }), json!([{}]), json!([[{ "status": "added" }]])] {
            assert!(read(&pages, HEAD).is_err(), "{pages}");
        }
    }

    #[test]
    fn long_texts_are_left_out_and_their_files_stay() {
        let long = |length: usize| file("a.rs", "modified", json!({ "patch": "x".repeat(length) }));
        let changes = read(&json!([[long(MAX_PATCH + 1), long(MAX_PATCH)]]), HEAD).unwrap();
        assert_eq!(changes.files.iter().map(|file| file.patch.is_some()).collect::<Vec<_>>(), [false, true]);
        let many: Vec<Value> = (0..=MAX_PATCHES / MAX_PATCH).map(|_| long(MAX_PATCH)).collect();
        let changes = read(&json!([many]), HEAD).unwrap();
        assert_eq!(changes.files.iter().filter(|file| file.patch.is_none()).count(), 1);
    }

    /// Runs `head` to name the commit, and writes down what was asked. `$N` counts the calls.
    fn reader(directory: &std::path::Path, head: &str) -> Reader {
        let gh = directory.join("gh");
        let answer = json!([[file("a.rs", "removed", json!({}))]]);
        let calls = directory.join("calls");
        let calls = calls.display();
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> '{calls}'\nN=$(wc -l < '{calls}' | tr -d ' ')\n\
             case \"$*\" in *--jq*) {head} ;; *) echo '{answer}' ;; esac\n"
        );
        std::fs::write(&gh, script).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        Reader::new(Some(Gh { path: gh, can_write: false }))
    }

    #[tokio::test]
    async fn push_while_reading_is_no_mix_of_two_commits() {
        let directory = tempfile::tempdir().unwrap();
        let reader = reader(directory.path(), "printf '%040d' $N");
        let refused = reader.changes(&pull(), HEAD).await.unwrap_err();
        assert_eq!(refused.to_string(), "somebody has pushed in between");
    }

    /// HANABOTTI_TEST_PULL=owner/name#1 cargo test reads_real_changes -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "reads GitHub"]
    async fn reads_real_changes() {
        let pull: PullKey = std::env::var("HANABOTTI_TEST_PULL").unwrap().parse().unwrap();
        let reader = Reader::new(Some(Gh { path: "/opt/homebrew/bin/gh".into(), can_write: false }));
        let begun = std::time::Instant::now();
        let changes = reader.changes(&pull, "").await.unwrap();
        let count = |state| changes.files.iter().filter(|file| file.state == state).count();
        println!(
            "{pull} {} in {:?}: added {} removed {} renamed {} modified {}, without text {}",
            changes.head,
            begun.elapsed(),
            count(FileState::Added),
            count(FileState::Removed),
            count(FileState::Renamed),
            count(FileState::Modified),
            changes.files.iter().filter(|file| file.patch.is_none()).count()
        );
    }

    #[tokio::test]
    async fn same_commit_is_read_once() {
        let directory = tempfile::tempdir().unwrap();
        let calls = directory.path().join("calls");
        let reader = reader(directory.path(), &format!("echo {HEAD}"));
        for _ in 0..2 {
            assert_eq!(reader.changes(&pull(), HEAD).await.unwrap().files.len(), 1);
        }
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap(),
            "api repos/acme/app/pulls/1 --jq .head.sha\n\
             api repos/acme/app/pulls/1/files?per_page=100 --paginate --slurp\n\
             api repos/acme/app/pulls/1 --jq .head.sha\n"
        );
        reader.changes(&pull(), "newer").await.unwrap();
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 6);
    }

    #[test]
    fn explanation_belongs_to_a_commit_and_its_pictures_stay_free_for_nothing_else() {
        let (_directory, mut ledger, project, session) = building();
        add(&mut ledger, session, 1, &[]).unwrap();
        let work = ledger.work_of(session).unwrap();
        let picture = ledger.add_document(work, "Before", PNG, 1).unwrap();
        let page = ledger.add_document(work, "Page", b"<!doctype html><p>", 1).unwrap();
        let point = Point { path: "a.rs".into(), line: Some(3), why: "It decides".into() };
        let new = NewExplanation {
            what: " It is faster ".into(),
            points: vec![point.clone()],
            before: vec![picture],
            after: vec![],
        };
        assert_eq!(ledger.explanation(&pull()).unwrap(), None);
        ledger.explain_pull(session, &pull(), HEAD, &new, 5).unwrap();
        let told = ledger.explanation(&pull()).unwrap().unwrap();
        assert_eq!((told.head.as_str(), told.what.as_str(), told.points), (HEAD, "It is faster", vec![point]));
        assert_eq!((told.before[0].id, told.after.len()), (picture, 0));
        let next = HEAD.replace('0', "f");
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
