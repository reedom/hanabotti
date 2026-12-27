//! Follows a repository that got another name on GitHub. hanabotti knows a pull request by the name of its repository
//! and its number, and another repository may take the old name and count from 1 again.
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, TransactionBehavior, params};
use serde::Serialize;

use crate::github::Gh;
use crate::ledger::PullKey;

/// What changed, without a word of the records.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Renamed {
    pub pulls: i64,
    /// How many rows, by table and column.
    pub rows: BTreeMap<String, usize>,
}

/// Like "acme/app".
pub(crate) fn is_repository(name: &str) -> bool {
    format!("{name}#1").parse::<PullKey>().is_ok()
}

struct Names<'a> {
    old: &'a str,
    new: &'a str,
    /// The last parts of the names. None when another repository has the same one, and nobody can tell which is meant.
    short: Option<(&'a str, &'a str)>,
}

fn short(name: &str) -> &str {
    name.split_once('/').map_or(name, |(_, short)| short)
}

/// Letters that make a name longer.
fn is_in_name(letter: char) -> bool {
    letter.is_ascii_alphanumeric() || matches!(letter, '-' | '_')
}

fn is_number(after: &str) -> bool {
    let after = after.strip_prefix(' ').unwrap_or(after);
    after.strip_prefix('#').is_some_and(|number| number.starts_with(|digit: char| digit.is_ascii_digit()))
}

/// Whether the name ends here. A dot may belong to it, or end a sentence.
fn ends(after: &str) -> bool {
    let after = after.strip_prefix(".git").unwrap_or(after);
    let after = after.strip_prefix('.').unwrap_or(after);
    !after.starts_with(is_in_name)
}

const ADDRESSES: [&str; 6] = [
    "https://github.com/",
    "http://github.com/",
    "https://api.github.com/repos/",
    "https://www.github.com/",
    "git@github.com:",
    "ssh://git@github.com/",
];

/// Whether the name stands for the repository on GitHub. The path of a checkout may hold the same words, and it stays.
fn means_repository(before: &str, after: &str) -> bool {
    if !ends(after) {
        return false;
    }
    let is_alone = before.is_empty() && after.is_empty();
    let is_quoted = before.ends_with('"') && (after.starts_with('"') || after.starts_with("\\\""));
    let begins = !before.ends_with(|letter| is_in_name(letter) || matches!(letter, '.' | '/'));
    let is_call = before
        .strip_suffix("repos/")
        .is_some_and(|before| !before.trim_end_matches('/').ends_with(|letter| is_in_name(letter) || letter == '.'));
    // The page of a pull request in hanabotti.
    let is_page = before.ends_with("/pulls/")
        && after.strip_prefix('/').is_some_and(|number| number.starts_with(|digit: char| digit.is_ascii_digit()));
    is_alone
        || is_quoted
        || is_page
        || (begins && is_number(after))
        || is_call
        || ADDRESSES.iter().any(|address| before.ends_with(address))
}

fn means_short(before: &str, after: &str) -> bool {
    !before.ends_with(|letter| is_in_name(letter) || matches!(letter, '.' | '/' | '#' | '@' | '&')) && is_number(after)
}

/// None when nothing in the text names the repository.
fn rewritten(text: &str, names: &Names<'_>) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let mut found: Vec<(Range<usize>, &str)> = vec![];
    let mut find = |old: &str, new, means: fn(&str, &str) -> bool| {
        for (at, _) in lower.match_indices(&old.to_ascii_lowercase()) {
            let place = at..at + old.len();
            if means(&text[..at], &text[place.end..]) {
                found.push((place, new));
            }
        }
    };
    find(names.old, names.new, means_repository);
    if let Some((old, new)) = names.short {
        find(old, new, means_short);
    }
    if found.is_empty() {
        return None;
    }
    found.sort_by_key(|(place, _)| place.start);
    let mut result = String::new();
    let mut end = 0;
    for (place, new) in found {
        result.push_str(&text[end..place.start]);
        result.push_str(new);
        end = place.end;
    }
    result.push_str(&text[end..]);
    Some(result)
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Every column that holds words, so that one that is added later is not forgotten.
fn columns(connection: &Connection) -> Result<Vec<(String, String)>> {
    let sql = "SELECT tables.name, columns.name FROM sqlite_schema AS tables, pragma_table_info(tables.name) AS columns
               WHERE tables.type = 'table' AND tables.name NOT LIKE 'sqlite_%' AND columns.type IN ('TEXT', 'BLOB')
               ORDER BY 1, 2";
    let mut statement = connection.prepare(sql)?;
    let columns = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(columns.collect::<rusqlite::Result<_>>()?)
}

fn rename_in(connection: &Connection, table: &str, column: &str, names: &Names<'_>) -> Result<usize> {
    let (table, column) = (quoted(table), quoted(column));
    let sql = format!("SELECT rowid, {column} FROM {table} WHERE instr(lower(CAST({column} AS TEXT)), lower(?1)) > 0");
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query([short(names.old)])?;
    let mut changes: Vec<(i64, String, bool)> = vec![];
    while let Some(row) = rows.next()? {
        let (bytes, is_page) = match row.get_ref(1)? {
            ValueRef::Text(bytes) => (bytes, false),
            ValueRef::Blob(bytes) => (bytes, true),
            _ => continue,
        };
        // A picture is no text.
        let Ok(text) = std::str::from_utf8(bytes) else { continue };
        if let Some(text) = rewritten(text, names) {
            changes.push((row.get(0)?, text, is_page));
        }
    }
    let mut update = connection.prepare(&format!("UPDATE {table} SET {column} = ?2 WHERE rowid = ?1"))?;
    for (row, text, is_page) in &changes {
        match is_page {
            true => update.execute(params![row, text.as_bytes()])?,
            false => update.execute(params![row, text])?,
        };
    }
    Ok(changes.len())
}

/// Changes everything or nothing. The new name must be new here, too, or two pull requests would become one.
fn rename(connection: &mut Connection, old: &str, new: &str) -> Result<Renamed> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // A pull request and the rows that point to it change one after the other.
    transaction.pragma_update(None, "defer_foreign_keys", true)?;
    let count = |repo: &str| {
        let sql = "SELECT count(*) FROM pulls WHERE repo = ?1 COLLATE NOCASE";
        transaction.query_row(sql, [repo], |row| row.get::<_, i64>(0))
    };
    if count(new)? > 0 {
        bail!("there are pull requests of {new} already, and nobody could tell them from those of {old}");
    }
    let pulls = count(old)?;
    if pulls == 0 {
        bail!("there is no pull request of {old}");
    }
    let sql = "SELECT EXISTS (SELECT 1 FROM pulls WHERE repo <> ?1 COLLATE NOCASE AND repo LIKE '%/' || ?2)";
    let is_shared: bool = transaction.query_row(sql, [old, short(old)], |row| row.get(0))?;
    let names = Names { old, new, short: (!is_shared).then(|| (short(old), short(new))) };
    let mut rows = BTreeMap::new();
    for (table, column) in columns(&transaction)? {
        let changed = rename_in(&transaction, &table, &column, &names)
            .with_context(|| format!("change the name in {table}.{column}"))?;
        if changed > 0 {
            rows.insert(format!("{table}.{column}"), changed);
        }
    }
    if count(new)? != pulls || count(old)? > 0 {
        bail!("some pull requests kept the old name, so nothing was changed");
    }
    transaction.commit()?;
    Ok(Renamed { pulls, rows })
}

/// Writes a copy that only the user can read.
fn copy(connection: &Connection, to: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    // SQLite writes to a file that is there if it is empty.
    let file = std::fs::File::options().write(true).create_new(true).mode(0o600).open(to);
    file.with_context(|| format!("write {}", to.display()))?;
    connection.execute("VACUUM INTO ?1", [to.to_str().context("the path is not UTF-8")?])?;
    Ok(())
}

/// Shows what `rename` would do, on a copy that is gone afterwards.
pub(crate) fn try_out(connection: &Connection, old: &str, new: &str) -> Result<Renamed> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("copy.db");
    copy(connection, &path)?;
    let mut copied = Connection::open(&path)?;
    copied.pragma_update(None, "foreign_keys", true)?;
    let renamed = rename(&mut copied, old, new)?;
    let broken = copied.prepare("PRAGMA foreign_key_check")?.exists([])?;
    let state: String = copied.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if broken || state != "ok" {
        bail!("the copy is damaged afterwards: {state}");
    }
    Ok(renamed)
}

/// Copies the database to a file beside it, and returns its path.
fn back_up(connection: &Connection, now: i64) -> Result<PathBuf> {
    let database = PathBuf::from(connection.path().context("the database has no file")?);
    let path = database.with_extension(format!("before-rename-{now}.db"));
    copy(connection, &path)?;
    Ok(path)
}

#[derive(Debug, Serialize)]
pub(crate) struct Followed {
    renamed: Renamed,
    /// The records as they were before.
    backup: PathBuf,
}

/// Renames only what GitHub renamed. It sends the old name on to the new one until another repository takes it.
pub(crate) async fn follow(
    connection: &mut Connection,
    github: &Gh,
    old: &str,
    new: &str,
    now: i64,
) -> Result<Followed> {
    let name = github.name_of(old).await.with_context(|| format!("ask GitHub for {old}"))?;
    if name != new {
        bail!("on GitHub, {old} leads to {name} and not to {new}, so nothing was changed");
    }
    let backup = back_up(connection, now)?;
    let renamed = rename(connection, old, new)
        .with_context(|| format!("nothing was changed. The copy {} is not needed", backup.display()))?;
    Ok(Followed { renamed, backup })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::feedback::tests::fake_gh;
    use crate::ledger::Ledger;
    use crate::ledger::tests::{failure, ledger, pull, status};
    use crate::ledger::{CheckState, PullKey};
    use crate::store::Store;

    const OLD: &str = "acme/app";
    const NEW: &str = "acme/app-archive";

    fn text_after(text: &str) -> String {
        let names = Names { old: OLD, new: NEW, short: Some(("app", "app-archive")) };
        rewritten(text, &names).unwrap_or_else(|| text.to_string())
    }

    #[test]
    fn text_names_the_repository_in_many_ways() {
        for (before, after) in [
            ("acme/app", "acme/app-archive"),
            ("Acme/App#12 and acme/app#3.", "acme/app-archive#12 and acme/app-archive#3."),
            ("ci:acme/app#12:abc:test", "ci:acme/app-archive#12:abc:test"),
            ("PR は acme/app #12。", "PR は acme/app-archive #12。"),
            ("見る: https://github.com/acme/app/pull/12#c5", "見る: https://github.com/acme/app-archive/pull/12#c5"),
            ("https://github.com/acme/app/issues/9。", "https://github.com/acme/app-archive/issues/9。"),
            ("https://github.com/acme/app.", "https://github.com/acme/app-archive."),
            ("git@github.com:acme/app.git", "git@github.com:acme/app-archive.git"),
            ("gh api repos/acme/app/pulls/1", "gh api repos/acme/app-archive/pulls/1"),
            (r#"{"page":"/pulls/acme/app/12"}"#, r#"{"page":"/pulls/acme/app-archive/12"}"#),
            (r#"{"repo":"acme/app","number":1}"#, r#"{"repo":"acme/app-archive","number":1}"#),
            (r#"{"text":"{\"repo\":\"acme/app\"}"}"#, r#"{"text":"{\"repo\":\"acme/app-archive\"}"}"#),
            ("app#12 と app #9、（app#1）", "app-archive#12 と app-archive #9、（app-archive#1）"),
        ] {
            assert_eq!(text_after(before), after);
        }
    }

    #[test]
    fn text_about_something_else_stays() {
        for text in [
            "/Users/me/src/github.com/acme/app/src/label.ts",
            "cd ~/src/github.com/acme/app && ls",
            "acme/app-infra#1 acme/app_2#1 acme/app.js#1 my-acme/app#1 x/acme/app#1",
            "https://github.com/acme/app-infra/pull/1",
            "https://github.com/acme/app2",
            "/pulls/acme/app-infra/1 docs/pulls/acme/app/notes.md",
            "the app, app 12, #12, my-app#12, other/app#12, app.js#1, web.app#1",
            "acme/app を公開する",
        ] {
            assert_eq!(text_after(text), text);
        }
    }

    /// Everything in the tables that names a repository, with the row it is in.
    fn cells(connection: &Connection) -> Vec<String> {
        let mut cells = vec![];
        for (table, column) in columns(connection).unwrap() {
            let sql = format!("SELECT rowid, CAST({column} AS BLOB) FROM {table} WHERE {column} LIKE '%acme/%'");
            let mut statement = connection.prepare(&sql).unwrap();
            let rows = statement.query_map([], |row| {
                let bytes: Vec<u8> = row.get(1)?;
                Ok(format!("{table}.{column} {} {}", row.get::<_, i64>(0)?, String::from_utf8_lossy(&bytes)))
            });
            cells.extend(rows.unwrap().map(Result::unwrap));
        }
        cells
    }

    /// A work with two pull requests, one of which waits for the other, and with texts about them.
    fn scene() -> (tempfile::TempDir, Ledger) {
        let (directory, mut ledger) = ledger();
        let work = ledger.add_work("Labels", 1).unwrap();
        Store::open(Path::new(ledger.connection.path().unwrap())).unwrap();
        ledger
            .connection
            .execute_batch(&format!(
                r#"INSERT INTO pulls (repo, number, work) VALUES ('acme/app', 1, {work}), ('acme/app', 2, {work}),
                       ('acme/infra', 1, {work});
                   INSERT INTO pull_needs VALUES ('acme/app', 2, 'acme/app', 1), ('acme/app', 2, 'acme/infra', 1);
                   INSERT INTO tasks (work, title, note, state, updated_at) VALUES ({work}, 'a', 'acme/app#1', 'done', 1);
                   INSERT INTO task_pulls VALUES (1, 'acme/app', 1);
                   INSERT INTO pull_changes (repo, number, state, at) VALUES ('acme/app', 1, 'open', 1);
                   INSERT INTO deliveries (source_id, work, repo, number, kind, detail, created_at, stops)
                       VALUES ('merged:acme/app#1', {work}, 'acme/app', 1, '"merged"', '', 1, '["acme/app#2"]');
                   INSERT INTO documents (work, title, media, body, created_at) VALUES
                       ({work}, 'Page', 'html', CAST('<a href="https://github.com/acme/app/pull/1">' AS BLOB), 1),
                       ({work}, 'Picture', 'png', x'89504e47ff61636d652f61707023', 1);
                   INSERT INTO events (source_id, item_key, source, level, kind, actor, title, summary, target,
                           occurred_at, unclassified)
                       VALUES ('github:acme/app#1:5', 'github:acme/app#1', 'github', 'info', 'comment', 'a', 'app#1 Sort',
                           '', 'https://github.com/acme/app/pull/1#c5', 1, 0);"#
            ))
            .unwrap();
        (directory, ledger)
    }

    #[test]
    fn all_records_follow_the_new_name_and_nothing_else_changes() {
        let (_directory, mut ledger) = scene();
        let picture = "SELECT body FROM documents WHERE media = 'png'";
        let before: Vec<u8> = ledger.connection.query_row(picture, [], |row| row.get(0)).unwrap();
        let expected: Vec<String> = cells(&ledger.connection)
            .into_iter()
            .map(|cell| if cell.contains("acme/infra") { cell } else { cell.replace("acme/app", NEW) })
            .collect();
        let tried = try_out(&ledger.connection, OLD, NEW).unwrap();
        assert!(cells(&ledger.connection).iter().any(|cell| cell.contains("acme/app#1")), "only the copy changed");

        let renamed = rename(&mut ledger.connection, OLD, NEW).unwrap();
        assert_eq!((renamed.pulls, &renamed), (2, &tried));
        let after = cells(&ledger.connection);
        // The picture is no text, and the cast of it only looks like one.
        let texts = |cells: Vec<String>| -> Vec<String> {
            cells.into_iter().filter(|cell| !cell.starts_with("documents.body 2")).collect()
        };
        assert_eq!(texts(after), texts(expected));
        let title: String = ledger.connection.query_row("SELECT title FROM events", [], |row| row.get(0)).unwrap();
        assert_eq!(title, "app-archive#1 Sort");
        assert_eq!(ledger.connection.query_row(picture, [], |row| row.get::<_, Vec<u8>>(0)).unwrap(), before);
        let is_page: bool = ledger
            .connection
            .query_row("SELECT typeof(body) = 'blob' FROM documents WHERE id = 1", [], |row| row.get(0))
            .unwrap();
        assert!(is_page);
        assert!(!ledger.connection.prepare("PRAGMA foreign_key_check").unwrap().exists([]).unwrap());
    }

    #[tokio::test]
    async fn only_a_name_that_github_changed_is_followed() {
        let (directory, mut ledger) = scene();
        let before = cells(&ledger.connection);
        let files = || std::fs::read_dir(directory.path().join("data")).unwrap().count();
        let count = files();
        let gh = |name: &str| fake_gh("cat $D/answer", &[("answer", json!({ "full_name": name }))]);

        // The old name still belongs to the repository, or already to another one.
        let (_answers, unchanged) = gh(OLD);
        assert!(follow(&mut ledger.connection, &unchanged, OLD, NEW, 7).await.is_err());
        let (_answers, offline) = fake_gh("exit 1", &[]);
        assert!(follow(&mut ledger.connection, &offline, OLD, NEW, 7).await.is_err());
        assert_eq!((cells(&ledger.connection), files()), (before.clone(), count));

        let (_answers, renamed) = gh(NEW);
        let followed = follow(&mut ledger.connection, &renamed, OLD, NEW, 7).await.unwrap();
        assert_eq!(followed.renamed.pulls, 2);
        assert_eq!(cells(&Connection::open(&followed.backup).unwrap()), before);

        // The way back: GitHub has the old name again.
        let (_answers, back) = gh(OLD);
        follow(&mut ledger.connection, &back, NEW, OLD, 8).await.unwrap();
        assert_eq!(cells(&ledger.connection), before);
    }

    #[test]
    fn repository_that_takes_the_old_name_counts_from_one_again() {
        let (_directory, mut ledger) = scene();
        rename(&mut ledger.connection, OLD, NEW).unwrap();
        ledger.add_pull(1, &pull(1), None).unwrap();
        ledger.save_status(&pull(1), &status("abc", &[("test", CheckState::Passed)]), &[failure(1)], 5).unwrap();
        let numbers = |repo: &str| -> i64 {
            let sql = "SELECT count(*) FROM pulls WHERE repo = ?1 AND number = 1";
            ledger.connection.query_row(sql, [repo], |row| row.get(0)).unwrap()
        };
        assert_eq!((numbers(OLD), numbers(NEW)), (1, 1));
    }

    #[test]
    fn name_that_is_in_use_or_unknown_changes_nothing() {
        let (_directory, mut ledger) = scene();
        let before = cells(&ledger.connection);
        for (old, new) in [(OLD, "acme/infra"), (OLD, "Acme/App"), ("acme/other", NEW)] {
            assert!(rename(&mut ledger.connection, old, new).is_err(), "{old} {new}");
        }
        assert_eq!(cells(&ledger.connection), before);
    }

    #[test]
    fn short_name_that_two_repositories_share_stays() {
        let (_directory, mut ledger) = scene();
        let other = PullKey { repo: "other/app".into(), number: 1 };
        ledger.add_pull(1, &other, None).unwrap();
        rename(&mut ledger.connection, OLD, NEW).unwrap();
        let title: String = ledger.connection.query_row("SELECT title FROM events", [], |row| row.get(0)).unwrap();
        assert_eq!(title, "app#1 Sort");
    }

    #[test]
    fn backup_is_a_whole_copy_for_the_user_alone() {
        use std::os::unix::fs::PermissionsExt;
        let (_directory, mut ledger) = scene();
        let before = cells(&ledger.connection);
        let path = back_up(&ledger.connection, 7).unwrap();
        rename(&mut ledger.connection, OLD, NEW).unwrap();
        assert_eq!(cells(&Connection::open(&path).unwrap()), before);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(back_up(&ledger.connection, 7).is_err(), "it would replace the first one");
    }
}
