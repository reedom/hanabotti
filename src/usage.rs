//! What the agents use, as counted from the records that Claude Code keeps of its conversations. Only numbers, models,
//! times and the agent stay. No word of a conversation is stored or logged.
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::MissedTickBehavior;

use crate::feedback::parse_time;
use crate::ledger::Ledger;
use crate::serve::now_ms;

/// `read_to` is a place in the file. `id` names a reply, which stands in the record several times.
pub(crate) const CHANGES: &str = "
CREATE TABLE transcripts (
    path TEXT PRIMARY KEY,
    session INTEGER NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    is_subagent INTEGER NOT NULL,
    read_to INTEGER NOT NULL DEFAULT 0,
    heard_at INTEGER NOT NULL
);
CREATE TABLE usage (
    id TEXT PRIMARY KEY,
    session INTEGER NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    is_subagent INTEGER NOT NULL,
    model TEXT NOT NULL,
    at INTEGER NOT NULL,
    output INTEGER NOT NULL,
    input INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    cache_read INTEGER NOT NULL
);
CREATE INDEX usage_at ON usage (at);
";

/// Brings a new database back to the version before this one, except for its number.
#[cfg(test)]
pub(crate) const UNDO: &str = "DROP TABLE usage; DROP TABLE transcripts;";

/// A long record is read in several looks, so that none of them takes long.
const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Enough for the last reply, also when long results follow it.
const MAX_END: u64 = 1024 * 1024;
const LOOK_INTERVAL: Duration = Duration::from_secs(25);
const DAY: i64 = 24 * 60 * 60 * 1000;
pub(crate) const WEEK: i64 = 7 * DAY;
/// The page shows seven days. One more covers the one that has begun.
const KEPT: i64 = 8 * DAY;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Tokens {
    #[serde(default, rename(deserialize = "output_tokens"))]
    #[cfg_attr(test, ts(type = "number"))]
    output: i64,
    #[serde(default, rename(deserialize = "input_tokens"))]
    #[cfg_attr(test, ts(type = "number"))]
    input: i64,
    #[serde(default, rename(deserialize = "cache_creation_input_tokens"))]
    #[cfg_attr(test, ts(type = "number"))]
    cache_write: i64,
    #[serde(default, rename(deserialize = "cache_read_input_tokens"))]
    #[cfg_attr(test, ts(type = "number"))]
    cache_read: i64,
}

#[derive(Debug, PartialEq, Eq)]
struct Reply {
    id: String,
    model: String,
    at: i64,
    tokens: Tokens,
}

/// Names only what is counted, so the words never leave the line.
#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<String>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    model: Option<String>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    #[serde(flatten)]
    tokens: Tokens,
    iterations: Option<Vec<Iteration>>,
}

#[derive(Deserialize)]
struct Iteration {
    #[serde(rename = "type")]
    kind: Option<String>,
    model: Option<String>,
    #[serde(flatten)]
    tokens: Tokens,
}

/// The reply of a line, and those of an advisor within it, whose tokens the reply leaves out.
fn replies(line: &[u8]) -> Vec<Reply> {
    // Most lines are long and count nothing.
    if !line.windows(7).any(|part| part == b"\"usage\"") {
        return vec![];
    }
    let read = || {
        let line: Line = serde_json::from_slice(line).ok().filter(|line: &Line| line.kind == "assistant")?;
        let at = parse_time(&line.timestamp?).ok()?;
        let Message { id: Some(id), model: Some(model), usage: Some(usage) } = line.message? else { return None };
        let advice = usage.iterations.unwrap_or_default().into_iter().enumerate();
        let advice = advice.filter(|(_, part)| part.kind.as_deref().is_some_and(|kind| kind != "message"));
        let mut found: Vec<Reply> = advice
            .filter_map(|(place, part)| {
                Some(Reply { id: format!("{id}#{place}"), model: part.model?, at, tokens: part.tokens })
            })
            .collect();
        // Claude Code writes some lines itself, for example about an error.
        if model != "<synthetic>" {
            found.push(Reply { id, model, at, tokens: usage.tokens });
        }
        Some(found)
    };
    read().unwrap_or_default()
}

/// Reads on from a place, and returns the next one. A line that is still being written stays for the next time.
fn read_on(path: &Path, from: u64) -> Result<(Vec<Reply>, u64)> {
    let file = File::open(path)?;
    // A shorter file is a new one. What was counted before does not count again.
    let mut place = if file.metadata()?.len() < from { 0 } else { from };
    let end = place + MAX_BYTES;
    let mut file = BufReader::new(file);
    file.seek(SeekFrom::Start(place))?;
    let (mut found, mut line) = (vec![], vec![]);
    while place < end {
        line.clear();
        let length = file.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            break;
        }
        place += length as u64;
        found.append(&mut replies(&line));
    }
    Ok((found, place))
}

/// When the last reply of this conversation came. None when the end of the record holds none.
pub(crate) fn last_reply(path: &Path) -> Option<i64> {
    let mut file = File::open(path).ok()?;
    let from = file.metadata().ok()?.len().saturating_sub(MAX_END);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut end = vec![];
    file.read_to_end(&mut end).ok()?;
    end.rsplit(|byte| *byte == b'\n').find_map(|line| replies(line).last().map(|reply| reply.at))
}

/// The records of the subagents lie in a folder that has the name of the conversation.
fn records_of_subagents(conversation: &Path) -> Vec<PathBuf> {
    let mut folders = vec![conversation.with_extension("").join("subagents")];
    let mut found = vec![];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let (path, name) = (entry.path(), entry.file_name());
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(path);
            } else if name.to_string_lossy().starts_with("agent-") && path.extension().is_some_and(|end| end == "jsonl")
            {
                found.push(path);
            }
        }
    }
    found
}

/// What one kind of agent of a work used with one model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct Used {
    /// The project for its build.
    #[cfg_attr(test, ts(type = "number"))]
    pub home: i64,
    pub name: String,
    pub is_build: bool,
    pub is_subagent: bool,
    pub model: String,
    pub tokens: Tokens,
}

struct Record {
    path: PathBuf,
    session: i64,
    is_subagent: bool,
    read_to: u64,
}

impl Ledger {
    /// Notes where the record of a conversation lies, as told by any hook.
    pub(crate) fn hear_of_record(&self, session: i64, input: &Value, now: i64) -> Result<()> {
        let Some(path) = input["transcript_path"].as_str().filter(|path| path.ends_with(".jsonl")) else {
            return Ok(());
        };
        self.connection.execute(
            "INSERT INTO transcripts (path, session, is_subagent, heard_at) VALUES (?1, ?2, 0, ?3)
             ON CONFLICT (path) DO UPDATE SET session = excluded.session, heard_at = excluded.heard_at",
            params![path, session, now],
        )?;
        Ok(())
    }

    /// Keeps the last days of an agent without a record. For filming.
    pub(crate) fn make_up_usage(&self, session: i64, model: &str, thousands: i64, now: i64) -> Result<()> {
        // Three replies a day, and every fourth one is of a subagent.
        for place in 0..16 {
            let output = thousands * (6_000 + 100 * (place % 5));
            self.connection.execute(
                "INSERT INTO usage (id, session, is_subagent, model, at, output, input, cache_write, cache_read)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    format!("{session} {model} {place}"),
                    session,
                    place % 4 == 3,
                    model,
                    now - place * DAY / 3,
                    output,
                    output / 9,
                    output * 7,
                    output * 210
                ],
            )?;
        }
        Ok(())
    }

    /// What every agent used since then, those of ended works too.
    pub fn used(&self, since: i64) -> Result<Vec<Used>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT coalesce(works.project, works.id), home.name, works.project IS NOT NULL, is_subagent, model,
                    sum(output), sum(input), sum(cache_write), sum(cache_read)
             FROM usage JOIN sessions ON sessions.id = usage.session JOIN works ON works.id = sessions.work
             JOIN works AS home ON home.id = coalesce(works.project, works.id)
             WHERE at >= ?1 GROUP BY 1, 3, 4, 5 ORDER BY 1, 3, 4, 5",
        )?;
        let used = statement.query_map([since], |row| {
            let tokens =
                Tokens { output: row.get(5)?, input: row.get(6)?, cache_write: row.get(7)?, cache_read: row.get(8)? };
            Ok(Used {
                home: row.get(0)?,
                name: row.get(1)?,
                is_build: row.get(2)?,
                is_subagent: row.get(3)?,
                model: row.get(4)?,
                tokens,
            })
        })?;
        Ok(used.collect::<rusqlite::Result<_>>()?)
    }

    /// Those of the agents that run, and of those that ended a short time ago, whose last lines may come late.
    fn transcripts(&self, now: i64) -> Result<Vec<Record>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT path, session, is_subagent, read_to FROM transcripts
             WHERE heard_at > ?1 OR session IN (SELECT id FROM sessions WHERE ended_at IS NULL) ORDER BY path",
        )?;
        let records = statement.query_map([now - DAY], |row| {
            Ok(Record {
                path: row.get::<_, String>(0)?.into(),
                session: row.get(1)?,
                is_subagent: row.get(2)?,
                read_to: row.get::<_, i64>(3)?.try_into().unwrap_or_default(),
            })
        })?;
        Ok(records.collect::<rusqlite::Result<_>>()?)
    }

    fn count(&mut self, record: &Record, replies: &[Reply], read_to: u64, now: i64) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for reply in replies.iter().filter(|reply| reply.at > now - KEPT) {
            transaction.prepare_cached(
                "INSERT INTO usage (id, session, is_subagent, model, at, output, input, cache_write, cache_read)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (id) DO UPDATE SET output = max(output, excluded.output), input = max(input, excluded.input),
                     cache_write = max(cache_write, excluded.cache_write), cache_read = max(cache_read, excluded.cache_read)",
            )?
            .execute(params![
                reply.id,
                record.session,
                record.is_subagent,
                reply.model,
                reply.at,
                reply.tokens.output,
                reply.tokens.input,
                reply.tokens.cache_write,
                reply.tokens.cache_read
            ])?;
        }
        transaction.execute(
            "INSERT INTO transcripts (path, session, is_subagent, read_to, heard_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (path) DO UPDATE SET read_to = excluded.read_to",
            params![
                record.path.to_str().context("the path is not UTF-8")?,
                record.session,
                record.is_subagent,
                i64::try_from(read_to)?,
                now
            ],
        )?;
        transaction.execute("DELETE FROM usage WHERE at <= ?1", [now - KEPT])?;
        transaction.commit()?;
        Ok(())
    }
}

/// Counts what has come since the last look. Reads the files while nobody waits for the ledger.
pub(crate) fn look(ledger: &Mutex<Ledger>, now: i64) -> Result<bool> {
    let lock = || ledger.lock().expect("no panics while locked");
    let mut records = lock().transcripts(now)?;
    let known: Vec<PathBuf> = records.iter().map(|record| record.path.clone()).collect();
    let new: Vec<Record> = records
        .iter()
        .filter(|record| !record.is_subagent)
        .flat_map(|record| {
            let session = record.session;
            let paths = records_of_subagents(&record.path).into_iter().filter(|path| !known.contains(path));
            paths.map(move |path| Record { path, session, is_subagent: true, read_to: 0 })
        })
        .collect();
    records.extend(new);
    let mut has_grown = false;
    for record in &records {
        let length = std::fs::metadata(&record.path).map_or(0, |file| file.len());
        if length == record.read_to || length == 0 {
            continue;
        }
        // Another record is no worse because this one cannot be read.
        match read_on(&record.path, record.read_to) {
            Ok((_, read_to)) if read_to == record.read_to => {}
            Ok((replies, read_to)) => {
                lock().count(record, &replies, read_to, now)?;
                has_grown |= !replies.is_empty();
            }
            Err(error) => eprintln!("usage: could not read a record of session {}: {error}", record.session),
        }
    }
    Ok(has_grown)
}

pub async fn keep_counting(ledger: &Arc<Mutex<Ledger>>) -> Result<()> {
    let mut ticks = tokio::time::interval(LOOK_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let ledger = ledger.clone();
        // The first look reads long files.
        match tokio::task::spawn_blocking(move || look(&ledger, now_ms())).await? {
            Ok(_) => {}
            Err(error) => eprintln!("usage: could not count: {error:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::building;
    use crate::ledger::tests::ledger;
    use serde_json::json;
    use std::io::Write;

    const NOW: i64 = 1_798_273_000_000;
    const TIME: &str = "2026-12-26T08:16:51.719Z";

    fn line(id: &str, output: i64, more: &Value) -> String {
        let mut usage = json!({ "input_tokens": 2, "cache_creation_input_tokens": 30, "cache_read_input_tokens": 400,
            "output_tokens": output, "service_tier": "standard" });
        usage.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let message = json!({ "id": id, "model": "claude-large", "content": "a secret word", "usage": usage });
        format!("{}\n", json!({ "type": "assistant", "timestamp": TIME, "message": message }))
    }

    struct Fixture {
        directory: tempfile::TempDir,
        ledger: Mutex<Ledger>,
        session: i64,
    }

    impl Fixture {
        fn new() -> Fixture {
            let (directory, mut ledger) = ledger();
            let work = ledger.add_work("Label", 1).unwrap();
            let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
            let fixture = Fixture { directory, ledger: Mutex::new(ledger), session };
            fixture.hear("talk.jsonl");
            fixture
        }

        fn hear(&self, name: &str) {
            let input = json!({ "transcript_path": self.path(name) });
            self.ledger.lock().unwrap().hear_of_record(self.session, &input, NOW).unwrap();
        }

        fn path(&self, name: &str) -> PathBuf {
            self.directory.path().join(name)
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.path(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            File::options().append(true).create(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
        }

        /// Replies, output, input, writes and reads of the cache.
        fn sum(&self, is_subagent: bool) -> [i64; 5] {
            let ledger = self.ledger.lock().unwrap();
            let sql = "SELECT count(*), total(output), total(input), total(cache_write), total(cache_read)
                       FROM usage WHERE is_subagent = ?1";
            let row = |row: &rusqlite::Row| {
                let sums = [1, 2, 3, 4].map(|at| row.get::<_, f64>(at).map(|sum| sum as i64));
                let [output, input, write, read] = sums;
                Ok([row.get(0)?, output?, input?, write?, read?])
            };
            ledger.connection.query_row(sql, [is_subagent], row).unwrap()
        }

        fn look(&self) -> bool {
            look(&self.ledger, NOW).unwrap()
        }
    }

    #[test]
    fn every_reply_counts_once() {
        let fixture = Fixture::new();
        assert!(!fixture.look(), "the file may not be there yet");
        let first = line("a", 5, &json!({}));
        fixture.write("talk.jsonl", &format!("{first}{first}{{\"type\":\"user\"}}\nno json \"usage\"\n"));
        assert!(fixture.look());
        assert_eq!(fixture.sum(false), [1, 5, 2, 30, 400]);
        // The last line is still being written.
        let second = first.replace("\"a\"", "\"b\"");
        let (begin, rest) = second.split_at(40);
        fixture.write("talk.jsonl", begin);
        assert!(!fixture.look());
        fixture.write("talk.jsonl", rest);
        assert!(fixture.look());
        assert_eq!(fixture.sum(false), [2, 10, 4, 60, 800]);
        assert!(!fixture.look());
        // Another conversation may begin with a copy of this one.
        fixture.hear("next.jsonl");
        fixture.write("next.jsonl", &format!("{first}{}", line("c", 1, &json!({}))));
        fixture.look();
        assert_eq!(fixture.sum(false), [3, 11, 6, 90, 1200]);
        // A shorter file is read from its beginning.
        std::fs::write(fixture.path("talk.jsonl"), line("d", 2, &json!({}))).unwrap();
        fixture.look();
        assert_eq!(fixture.sum(false)[..2], [4, 13]);
    }

    #[test]
    fn subagents_count_for_their_agent_while_they_run() {
        let fixture = Fixture::new();
        fixture.write("talk.jsonl", &line("a", 5, &json!({})));
        fixture.write("talk/subagents/agent-1.jsonl", &line("b", 7, &json!({})));
        fixture.write("talk/subagents/flow/agent-2.jsonl", &line("c", 8, &json!({})));
        fixture.write("talk/subagents/agent-1.meta.json", &line("d", 9, &json!({})));
        fixture.look();
        assert_eq!((fixture.sum(false)[..2].to_vec(), fixture.sum(true)[..2].to_vec()), (vec![1, 5], vec![2, 15]));
        fixture.write("talk/subagents/agent-1.jsonl", &line("e", 1, &json!({})));
        fixture.look();
        assert_eq!(fixture.sum(true)[..2], [3, 16]);
    }

    #[test]
    fn advisor_counts_with_its_own_model() {
        let part = |kind: &str, model: Value, output: i64| json!({ "type": kind, "model": model, "output_tokens": output, "input_tokens": 9 });
        let iterations = json!([
            part("message", Value::Null, 2),
            part("advisor_message", json!("claude-wise"), 70),
            part("message", Value::Null, 3)
        ]);
        let found = replies(line("a", 5, &json!({ "iterations": iterations })).as_bytes());
        let found: Vec<_> = found
            .iter()
            .map(|one| (one.id.as_str(), one.model.as_str(), one.tokens.output, one.tokens.input))
            .collect();
        assert_eq!(found, [("a#1", "claude-wise", 70, 9), ("a", "claude-large", 5, 2)]);
    }

    #[test]
    fn no_word_of_the_conversation_stays() {
        let fixture = Fixture::new();
        fixture.write("talk.jsonl", &line("a", 5, &json!({})));
        fixture.look();
        let ledger = fixture.ledger.lock().unwrap();
        ledger.connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        for entry in std::fs::read_dir(fixture.directory.path()).unwrap().flatten() {
            if entry.file_name() != "talk.jsonl" && entry.path().is_file() {
                let bytes = std::fs::read(entry.path()).unwrap();
                assert!(!bytes.windows(6).any(|part| part == b"secret"), "{:?}", entry.path());
            }
        }
    }

    #[test]
    fn build_and_its_subagents_count_for_the_project() {
        let (directory, ledger, project, build) = building();
        let ledger = Mutex::new(ledger);
        for (session, name, output) in
            [(project, "talk", 1), (build, "work", 10), (build, "work/subagents/agent-1", 100)]
        {
            let path = directory.path().join(name).with_extension("jsonl");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, line(name, output, &json!({}))).unwrap();
            if !name.contains('/') {
                ledger.lock().unwrap().hear_of_record(session, &json!({ "transcript_path": path }), NOW).unwrap();
            }
        }
        look(&ledger, NOW).unwrap();
        let ledger = ledger.into_inner().unwrap();
        let home = ledger.work_of(project).unwrap();
        let at = parse_time(TIME).unwrap();
        let used: Vec<_> = ledger
            .used(at)
            .unwrap()
            .iter()
            .map(|one| (one.home, one.is_build, one.is_subagent, one.tokens.output))
            .collect();
        assert_eq!(used, [(home, false, false, 1), (home, true, false, 10), (home, true, true, 100)]);
        assert_eq!(ledger.used(at + 1).unwrap(), []);
    }

    #[test]
    fn last_reply_is_found_behind_other_lines() {
        let fixture = Fixture::new();
        assert_eq!(last_reply(&fixture.path("talk.jsonl")), None);
        fixture.write("talk.jsonl", &format!("{}{{\"type\":\"user\"}}\n{{\"half", line("a", 5, &json!({}))));
        assert_eq!(last_reply(&fixture.path("talk.jsonl")), Some(parse_time(TIME).unwrap()));
    }

    /// HANABOTTI_TEST_RECORD=/path/of/a.jsonl HANABOTTI_TEST_NOW=ms cargo test counts_a_real_record -- --ignored --nocapture
    #[test]
    #[ignore = "reads a record of Claude Code"]
    fn counts_a_real_record() {
        let variable = |name: &str| std::env::var(name).unwrap();
        let now = variable("HANABOTTI_TEST_NOW").parse().unwrap();
        let fixture = Fixture::new();
        let input = json!({ "transcript_path": variable("HANABOTTI_TEST_RECORD") });
        fixture.ledger.lock().unwrap().hear_of_record(fixture.session, &input, now).unwrap();
        let begun = std::time::Instant::now();
        while look(&fixture.ledger, now).unwrap() {}
        println!("main {:?} subagents {:?} in {:?}", fixture.sum(false), fixture.sum(true), begun.elapsed());
        println!(
            "models {:?}",
            fixture
                .ledger
                .lock()
                .unwrap()
                .used(0)
                .unwrap()
                .iter()
                .map(|one| (&one.model, one.is_subagent, one.tokens.output))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn old_replies_go() {
        let fixture = Fixture::new();
        fixture.write("talk.jsonl", &line("a", 5, &json!({})));
        fixture.look();
        fixture.write("talk.jsonl", &line("b", 5, &json!({})));
        look(&fixture.ledger, NOW + 9 * DAY).unwrap();
        assert_eq!(fixture.sum(false)[0], 0);
    }
}
