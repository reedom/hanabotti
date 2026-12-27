//! The workspace of each work in Orca, so that the user finds its agent by the name of the work.
//!
//! It is on record before a tab opens in it, and every later tab of the work opens in the same one. Nothing here removes
//! a worktree, because the changes in it may exist nowhere else.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde_json::Value;
use tokio::process::Command;
use tokio::time::MissedTickBehavior;

use crate::claude::is_running;
use crate::closing;
use crate::ledger::{Ledger, PullKey};
use crate::orca::{Creation, FirstTab, NewWorktree, Orca};
use crate::projects::WorkKind;
use crate::serve::now_ms;
use crate::terminal::Terminal;

const LOOK_INTERVAL: Duration = Duration::from_secs(5);
/// The user may repair in the meantime what kept hanabotti from it.
const RETRY_INTERVAL_MS: i64 = 300_000;
const GIT_TIMEOUT: Duration = Duration::from_secs(120);

/// A work without a row has its tabs where all others are, like every one that had an agent before.
///
/// `name` is chosen before Orca hears of it, so that a worktree whose making got no answer can be found again. `run` is
/// the run of Orca that was last told to make it, until its answer is clear, and `request` asks Orca about that.
/// `holder` is the process that prepares it.
pub(crate) const CHANGES: &str = "
CREATE TABLE workspaces (
    work INTEGER PRIMARY KEY REFERENCES works (id),
    asked TEXT NOT NULL,
    name TEXT NOT NULL,
    main TEXT,
    root TEXT,
    folder TEXT,
    title TEXT,
    run TEXT,
    request TEXT,
    trouble TEXT,
    tried_at INTEGER,
    holder INTEGER,
    held_at INTEGER
);
";

/// The tab that Orca opened with the worktree, until hanabotti has tried to close it. See `FirstTab`.
pub(crate) const FIRST_TAB_CHANGES: &str = "ALTER TABLE workspaces ADD COLUMN first_tab TEXT;";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    /// The folder that somebody named for the work.
    asked: PathBuf,
    name: String,
    /// The main checkout of the repository. None in a folder without one, and until somebody has looked.
    main: Option<PathBuf>,
    ready: Option<Ready>,
    run: Option<String>,
    request: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Ready {
    root: PathBuf,
    /// Where the agent runs. In or below `root`.
    folder: PathBuf,
}

fn record(row: &Row<'_>) -> rusqlite::Result<Record> {
    let path = |at: usize| Ok::<_, rusqlite::Error>(row.get::<_, Option<String>>(at)?.map(PathBuf::from));
    Ok(Record {
        asked: PathBuf::from(row.get::<_, String>(0)?),
        name: row.get(1)?,
        main: path(2)?,
        ready: path(3)?.zip(path(4)?).map(|(root, folder)| Ready { root, folder }),
        run: row.get(5)?,
        request: row.get(6)?,
    })
}

/// Notes that the next agent of the work gets a workspace of its own. This process is the first that may prepare it.
/// The end of the name differs between two databases, whose works have the same numbers.
pub(crate) fn wish(connection: &Connection, work: i64, asked: &str, now: i64) -> Result<()> {
    connection.execute(
        "INSERT INTO workspaces (work, asked, name, holder, held_at)
         VALUES (?1, ?2, 'hanabotti-' || ?1 || '-' || lower(hex(randomblob(3))), ?3, ?4)",
        params![work, asked, std::process::id(), now],
    )?;
    Ok(())
}

/// Whether the agent of the work runs in its own worktree. After a change of the terminal, it may run elsewhere.
pub(crate) fn has_worktree(connection: &Connection, work: i64) -> Result<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM workspaces JOIN sessions ON sessions.work = workspaces.work
                   WHERE workspaces.work = ?1 AND ended_at IS NULL AND main IS NOT NULL
                       AND substr(cwd || '/', 1, length(root) + 1) = root || '/')";
    Ok(connection.query_row(sql, [work], |row| row.get(0))?)
}

impl Ledger {
    fn workspace(&self, work: i64) -> Result<Option<Record>> {
        let sql = "SELECT asked, name, main, root, folder, run, request FROM workspaces WHERE work = ?1";
        Ok(self.connection.query_row(sql, [work], record).optional()?)
    }

    fn is_work_of_concierge(&self, work: i64) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM works WHERE id = ?1 AND kind = ?2)";
        Ok(self.connection.query_row(sql, params![work, WorkKind::Concierge], |row| row.get(0))?)
    }

    fn name_of(&self, work: i64) -> Result<String> {
        Ok(self.connection.query_row("SELECT name FROM works WHERE id = ?1", [work], |row| row.get(0))?)
    }

    /// Whether the agent of the work has to wait for its workspace.
    pub(crate) fn lacks_workspace(&self, work: i64) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM workspaces WHERE work = ?1 AND root IS NULL)";
        Ok(self.connection.query_row(sql, [work], |row| row.get(0))?)
    }

    /// The agent has begun in a terminal without workspaces, and is not to move after a change of the terminal.
    pub(crate) fn forget_wish(&mut self, work: i64) -> Result<()> {
        self.connection.execute("DELETE FROM workspaces WHERE work = ?1 AND root IS NULL", [work])?;
        Ok(())
    }

    /// The root of the workspace for the next tab of the work. None for a work without one.
    pub(crate) fn workspace_root(&self, work: i64) -> Result<Option<PathBuf>> {
        let Some(record) = self.workspace(work)? else { return Ok(None) };
        let ready = record.ready.context("ワークスペースの用意がまだ終わっていません")?;
        if !ready.root.is_dir() {
            bail!(
                "この仕事のワークスペースのフォルダ {} がありません。変更が残っているかもしれないので、作り直しません。\
                 消したのなら「git worktree add」で同じ場所に戻してください",
                ready.root.display()
            );
        }
        Ok(Some(ready.root))
    }

    /// Prepares for `spawn`. A work keeps the workspace that it has in this repository.
    fn wish_again(&mut self, work: i64, asked: &Path, ground: &Ground, now: i64) -> Result<()> {
        let asked_text = asked.to_str().context("the path is not UTF-8")?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = "SELECT EXISTS (SELECT 1 FROM works WHERE id = ?1 AND removed_at IS NULL)";
        if !transaction.query_row(sql, [work], |row| row.get(0))? {
            bail!("no work {work}");
        }
        if closing::is_closed(&transaction, work)? {
            bail!("the user has ended work {work}. Only they can let it go on, in the app");
        }
        let sql = "SELECT asked, name, main, root, folder, run, request FROM workspaces WHERE work = ?1";
        let Some(known) = transaction.query_row(sql, [work], record).optional()? else {
            wish(&transaction, work, asked_text, now)?;
            transaction.commit()?;
            return Ok(());
        };
        let is_same = match (&known.main, ground) {
            (Some(main), Ground::Repository { main: asked, .. }) => main == asked,
            _ => known.asked == asked,
        };
        if !is_same {
            transaction.execute("DELETE FROM workspaces WHERE work = ?1", [work])?;
            wish(&transaction, work, asked_text, now)?;
        } else if let (Some(ready), Ground::Repository { below, .. }) = (known.ready, ground) {
            let folder = join(&ready.root, below);
            if folder.is_dir() {
                let sql = "UPDATE workspaces SET folder = ?2 WHERE work = ?1";
                transaction.execute(sql, params![work, folder.to_str()])?;
            }
        } else {
            transaction.execute("UPDATE workspaces SET asked = ?2 WHERE work = ?1", params![work, asked_text])?;
        }
        transaction.commit()?;
        Ok(())
    }

    fn holder_of_workspace(&self, work: i64) -> Result<Option<(i64, i64)>> {
        let sql = "SELECT holder, held_at FROM workspaces WHERE work = ?1";
        let (holder, held_at): (Option<i64>, Option<i64>) =
            self.connection.query_row(sql, [work], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(holder.zip(held_at))
    }

    /// False when somebody else was faster.
    fn hold_workspace(&mut self, work: i64, last: Option<i64>, now: i64) -> Result<bool> {
        let sql = "UPDATE workspaces SET holder = ?2, held_at = ?3 WHERE work = ?1 AND holder IS ?4";
        Ok(self.connection.execute(sql, params![work, std::process::id(), now, last])? > 0)
    }

    fn release_workspace(&mut self, work: i64, trouble: Option<&str>, now: i64) -> Result<()> {
        let sql = "UPDATE workspaces SET holder = NULL, held_at = NULL, trouble = ?2, tried_at = ?3 WHERE work = ?1";
        self.connection.execute(sql, params![work, trouble, now])?;
        Ok(())
    }

    fn note_repository(&mut self, work: i64, main: &Path) -> Result<()> {
        let sql = "UPDATE workspaces SET main = ?2 WHERE work = ?1";
        self.connection.execute(sql, params![work, main.to_str().context("the path is not UTF-8")?])?;
        Ok(())
    }

    /// `run` is None once nothing is open with Orca.
    fn note_order(&mut self, work: i64, run: Option<&str>, request: Option<&str>) -> Result<()> {
        let sql = "UPDATE workspaces SET run = ?2, request = ?3 WHERE work = ?1";
        self.connection.execute(sql, params![work, run, request])?;
        Ok(())
    }

    fn note_first_tab(&mut self, work: i64, first: &FirstTab) -> Result<()> {
        let sql = "UPDATE workspaces SET first_tab = ?2 WHERE work = ?1";
        self.connection.execute(sql, params![work, serde_json::to_string(first)?])?;
        Ok(())
    }

    /// Forgets the tab as well, so that nobody tries twice.
    fn take_first_tab(&mut self, work: i64) -> Result<Option<FirstTab>> {
        let sql = "SELECT first_tab FROM workspaces WHERE work = ?1";
        let first: Option<String> = self.connection.query_row(sql, [work], |row| row.get(0)).optional()?.flatten();
        let Some(first) = first else { return Ok(None) };
        self.connection.execute("UPDATE workspaces SET first_tab = NULL WHERE work = ?1", [work])?;
        Ok(Some(serde_json::from_str(&first)?))
    }

    /// An agent that waits for its first tab moves with it.
    fn note_workspace(&mut self, work: i64, ready: &Ready, title: &str) -> Result<()> {
        let folder = ready.folder.to_str().context("the path is not UTF-8")?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "UPDATE workspaces SET root = ?2, folder = ?3, title = ?4, run = NULL, request = NULL WHERE work = ?1",
            params![work, ready.root.to_str().context("the path is not UTF-8")?, folder, title],
        )?;
        let sql = "UPDATE sessions SET cwd = ?2 WHERE work = ?1 AND ended_at IS NULL AND block IS NULL";
        transaction.execute(sql, params![work, folder])?;
        transaction.commit()?;
        Ok(())
    }

    /// Whether another work that has not ended has its agent in this worktree.
    fn is_used_by_another(&self, work: i64, root: &Path) -> Result<bool> {
        let mut statement = self.connection.prepare(
            "SELECT root, (SELECT cwd FROM sessions WHERE work = works.id ORDER BY id DESC LIMIT 1)
             FROM works LEFT JOIN workspaces ON workspaces.work = works.id
             WHERE works.id <> ?1 AND removed_at IS NULL AND closed_at IS NULL",
        )?;
        let mut rows = statement.query([work])?;
        while let Some(row) = rows.next()? {
            let folders: [Option<String>; 2] = [row.get(0)?, row.get(1)?];
            if folders.iter().flatten().any(|folder| real(Path::new(folder)).starts_with(root)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The agents that wait for their first tab because their workspace is missing.
    fn workspaces_to_prepare(&self, now: i64) -> Result<Vec<(i64, i64)>> {
        let mut statement = self.connection.prepare(
            "SELECT workspaces.work, sessions.id FROM workspaces
             JOIN sessions ON sessions.work = workspaces.work AND ended_at IS NULL
             WHERE root IS NULL AND ifnull(tried_at, 0) <= ?1 ORDER BY workspaces.work",
        )?;
        let works = statement.query_map([now - RETRY_INTERVAL_MS], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(works.collect::<rusqlite::Result<_>>()?)
    }

    /// Why the agent of the work could not begin, in the words of the page.
    pub(crate) fn workspace_trouble(&self, work: i64) -> Result<Option<String>> {
        let sql = "SELECT trouble FROM workspaces WHERE work = ?1";
        Ok(self.connection.query_row(sql, [work], |row| row.get(0)).optional()?.flatten())
    }

    /// The pull requests of the work that are open, the first one first.
    fn open_pulls_of(&self, work: i64) -> Result<Vec<PullKey>> {
        let sql = "SELECT repo, number FROM pulls WHERE work = ?1 AND is_open ORDER BY rowid";
        let mut statement = self.connection.prepare(sql)?;
        let pulls = statement.query_map([work], |row| Ok(PullKey { repo: row.get(0)?, number: row.get(1)? }))?;
        Ok(pulls.collect::<rusqlite::Result<_>>()?)
    }
}

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Without the slash at the end that an empty way would leave.
fn join(root: &Path, below: &Path) -> PathBuf {
    root.join(below).components().collect()
}

/// What a folder belongs to.
#[derive(Debug)]
enum Ground {
    /// `below` is the way from the root of the worktree to the folder.
    Repository {
        main: PathBuf,
        root: PathBuf,
        below: PathBuf,
    },
    Folder,
}

/// The answer of `git`, or its error.
async fn git_answer(folder: &Path, arguments: &[&str]) -> Result<std::result::Result<String, String>> {
    let mut command = Command::new("git");
    // In a hook of Git, these would aim at another repository.
    command.env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env("LC_ALL", "C").env("GIT_TERMINAL_PROMPT", "0");
    let output = command.arg("-C").arg(folder).args(arguments).stdin(Stdio::null()).kill_on_drop(true).output();
    let output = tokio::time::timeout(GIT_TIMEOUT, output).await.context("git took too long")?.context("run git")?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
    Ok(if output.status.success() { Ok(text(&output.stdout)) } else { Err(text(&output.stderr)) })
}

async fn git(folder: &Path, arguments: &[&str]) -> Result<String> {
    let answer = git_answer(folder, arguments).await?;
    answer.map_err(|error| anyhow::anyhow!("git {} failed: {error}", arguments[0]))
}

async fn look_at(folder: &Path) -> Result<Ground> {
    let root = match git_answer(folder, &["rev-parse", "--show-toplevel"]).await? {
        Ok(root) => real(Path::new(&root)),
        Err(error) if error.contains("not a git repository") => return Ok(Ground::Folder),
        Err(error) => bail!("git rev-parse failed: {error}"),
    };
    let main = worktrees(folder).await?.into_iter().next().context("git listed no worktree")?.path;
    let below = real(folder).strip_prefix(&root).context("the folder is outside of its worktree")?.to_path_buf();
    Ok(Ground::Repository { main, root, below })
}

struct Worktree {
    path: PathBuf,
    /// None while no branch is checked out.
    branch: Option<String>,
    /// Git still copies the files.
    is_unfinished: bool,
}

/// The main checkout comes first.
async fn worktrees(folder: &Path) -> Result<Vec<Worktree>> {
    let mut found: Vec<Worktree> = vec![];
    for line in git(folder, &["worktree", "list", "--porcelain"]).await?.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            found.push(Worktree { path: real(Path::new(path)), branch: None, is_unfinished: false });
        } else if let (Some(branch), Some(last)) = (line.strip_prefix("branch refs/heads/"), found.last_mut()) {
            last.branch = Some(branch.to_string());
        } else if let ("locked initializing", Some(last)) = (line, found.last_mut()) {
            last.is_unfinished = true;
        }
    }
    Ok(found)
}

/// Where new work begins. Orca would begin at whatever the main checkout has open. None when no name tells.
async fn default_branch(main: &Path) -> Result<Option<String>> {
    let head = ["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"];
    if let Ok(branch) = git_answer(main, &head).await? {
        return Ok(Some(branch));
    }
    for (branch, reference) in [
        ("origin/main", "refs/remotes/origin/main"),
        ("origin/master", "refs/remotes/origin/master"),
        ("main", "refs/heads/main"),
        ("master", "refs/heads/master"),
    ] {
        if git_answer(main, &["rev-parse", "--verify", "--quiet", reference]).await?.is_ok() {
            return Ok(Some(branch.to_string()));
        }
    }
    Ok(None)
}

/// The first of the pull requests that belongs to this repository, with the name of the remote.
async fn pull_here(main: &Path, pulls: Vec<PullKey>) -> Result<Option<(PullKey, String)>> {
    if pulls.is_empty() {
        return Ok(None);
    }
    let remotes = git(main, &["remote", "-v"]).await?;
    let remotes: Vec<(&str, String)> = remotes
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(name, rest)| Some((name, rest.split_whitespace().next()?)))
        .map(|(name, url)| (name, url.trim_end_matches('/').trim_end_matches(".git").to_lowercase()))
        .collect();
    let remote_of = |pull: &PullKey| {
        let repo = pull.repo.to_lowercase();
        let is_it = |url: &str| url.strip_suffix(&repo).is_some_and(|rest| rest.ends_with(['/', ':']));
        remotes.iter().find(|(_, url)| is_it(url)).map(|(name, _)| name.to_string())
    };
    Ok(pulls.into_iter().find_map(|pull| remote_of(&pull).map(|remote| (pull, remote))))
}

/// The local branch of a pull request, and where it comes from.
struct Source {
    branch: String,
    reference: String,
    /// The branch that a push goes to. None for a fork, which the remote is not.
    upstream: Option<String>,
    remote: String,
}

async fn source_of(orca: &Orca, pull: &PullKey, remote: &str) -> Result<Source> {
    let number = pull.number.to_string();
    let fields = "headRefName,isCrossRepository";
    let answer = orca.github.run(&["pr", "view", &number, "-R", &pull.repo, "--json", fields]).await;
    let answer: Value = serde_json::from_slice(&answer.with_context(|| format!("{pull} のブランチが分からない"))?)?;
    let branch = answer["headRefName"].as_str().context("gh did not tell the branch")?;
    let remote = remote.to_string();
    Ok(if answer["isCrossRepository"] == true {
        // Its branch may have the name of another one here.
        let reference = format!("refs/pull/{number}/head");
        Source { branch: format!("pr-{number}"), reference, upstream: None, remote }
    } else {
        let upstream = Some(format!("{remote}/{branch}"));
        Source { branch: branch.to_string(), reference: format!("refs/heads/{branch}"), upstream, remote }
    })
}

impl Source {
    /// Fails when another worktree has it open.
    async fn is_open_in(&self, main: &Path, root: Option<&Path>) -> Result<bool> {
        let mut all = worktrees(main).await?.into_iter();
        let Some(open) = all.find(|one| one.branch.as_ref() == Some(&self.branch)) else {
            return Ok(false);
        };
        if root != Some(open.path.as_path()) {
            let path = open.path.display();
            bail!("PR のブランチ {} は、ほかの worktree {path} で開かれています", self.branch);
        }
        Ok(true)
    }

    /// Changes the new worktree from its first branch `name` to this one. Told to begin with it, Orca makes another
    /// branch when the remote has one of the same name.
    async fn open_in(&self, main: &Path, root: &Path, name: &str) -> Result<()> {
        let open = worktrees(main).await?.into_iter().find(|one| one.path == root).and_then(|one| one.branch);
        git(root, &["switch", &self.branch]).await?;
        if open.as_deref() == Some(name) {
            git(main, &["branch", "-D", name]).await?;
        }
        Ok(())
    }

    /// Makes the local branch unless it is there. One that is there may hold commits that nobody has pushed.
    async fn fetch(&self, main: &Path) -> Result<()> {
        let local = format!("refs/heads/{}", self.branch);
        let is_there = git_answer(main, &["rev-parse", "--verify", "--quiet", &local]).await?.is_ok();
        let Some(upstream) = &self.upstream else {
            if !is_there {
                git(main, &["fetch", &self.remote, &format!("{}:{local}", self.reference)]).await?;
            }
            return Ok(());
        };
        git(main, &["fetch", &self.remote, &format!("+{}:refs/remotes/{upstream}", self.reference)]).await?;
        if !is_there {
            git(main, &["branch", "--track", &self.branch, &format!("refs/remotes/{upstream}")]).await?;
        }
        Ok(())
    }
}

/// Makes the workspace of the work, or goes on where the last attempt ended. Returns the folder for its agent.
pub(crate) async fn prepare(orca: &Orca, ledger: &Mutex<Ledger>, work: i64) -> Result<PathBuf> {
    let lock = || ledger.lock().expect("no panics while locked");
    let holder = lock().holder_of_workspace(work)?;
    let is_other = holder.is_some_and(|(holder, _)| holder != i64::from(std::process::id()));
    if let Some((holder, held_at)) = holder.filter(|_| is_other)
        && is_running(holder, held_at, now_ms()).await?
    {
        bail!("ほかの hanabotti が、この仕事のワークスペースを用意しています。終わるまで待ってください");
    }
    if !lock().hold_workspace(work, holder.map(|(holder, _)| holder), now_ms())? {
        bail!("ほかの hanabotti が、この仕事のワークスペースを用意しています。終わるまで待ってください");
    }
    let mut done = vec![];
    let made = make(orca, ledger, work, &mut done).await.map_err(|error| {
        let done = if done.is_empty() {
            String::new()
        } else {
            format!("。ここまでにしたこと: {}", done.join("、"))
        };
        anyhow::anyhow!("ワークスペースを用意できませんでした: {error:#}{done}")
    });
    let trouble = made.as_ref().err().map(ToString::to_string);
    lock().release_workspace(work, trouble.as_deref(), now_ms())?;
    made
}

async fn make(orca: &Orca, ledger: &Mutex<Ledger>, work: i64, done: &mut Vec<String>) -> Result<PathBuf> {
    let lock = || ledger.lock().expect("no panics while locked");
    let record = lock().workspace(work)?.context("the work asks for no workspace")?;
    if let Some(ready) = record.ready {
        lock().workspace_root(work)?;
        return Ok(ready.folder);
    }
    if !record.asked.is_dir() {
        bail!("フォルダ {} がありません", record.asked.display());
    }
    let title = lock().name_of(work)?;
    let (ready, title) = match look_at(&record.asked).await? {
        Ground::Folder => {
            register(orca, &record.asked, "folder", done).await?;
            let title = orca.name_worktree(&record.asked, &title, false).await?;
            (Ready { root: record.asked.clone(), folder: record.asked }, title)
        }
        Ground::Repository { main, root, below } => {
            lock().note_repository(work, &main)?;
            let is_free = root != main && record.run.is_none() && !lock().is_used_by_another(work, &root)?;
            let repo = register(orca, &main, "git", done).await?;
            let root = if is_free {
                orca.reveal(&repo, &root).await?;
                root
            } else {
                worktree(orca, ledger, work, &record, &main, &repo, done).await?
            };
            let title = orca.name_worktree(&root, &title, !is_free).await?;
            let folder = join(&root, &below);
            if !folder.is_dir() {
                bail!("新しい worktree に、フォルダ {} がありません", below.display());
            }
            (Ready { root, folder }, title)
        }
    };
    lock().note_workspace(work, &ready, &title)?;
    Ok(ready.folder)
}

async fn register(orca: &Orca, folder: &Path, kind: &str, done: &mut Vec<String>) -> Result<String> {
    let (id, is_new) = orca.register(folder, kind).await?;
    if is_new {
        done.push(format!("Orca に {} を登録した", folder.display()));
    }
    Ok(id)
}

/// The worktree of this work. Orca never refuses a name that is taken but makes a second one, so nothing is ordered while
/// the last order may still bring one.
async fn worktree(
    orca: &Orca,
    ledger: &Mutex<Ledger>,
    work: i64,
    record: &Record,
    main: &Path,
    repo: &str,
    done: &mut Vec<String>,
) -> Result<PathBuf> {
    let lock = || ledger.lock().expect("no panics while locked");
    let pulls = lock().open_pulls_of(work)?;
    let source = match pull_here(main, pulls).await? {
        Some((pull, remote)) => Some(source_of(orca, &pull, &remote).await?),
        None => None,
    };
    let made = find(main, &record.name).await?;
    // Fetched before the order, so that a setup script of the repository runs with the files of the pull request.
    let closed = match &source {
        Some(source) if !source.is_open_in(main, made.as_deref()).await? => Some(source),
        _ => None,
    };
    if let Some(source) = closed {
        source.fetch(main).await?;
    }
    let path = match made {
        Some(path) => path,
        None => {
            let base = match &source {
                Some(source) => Some(source.branch.clone()),
                None => default_branch(main).await?,
            };
            let is_from_fork = source.as_ref().is_some_and(|source| source.upstream.is_none());
            let new = NewWorktree { repo, name: &record.name, base: base.as_deref(), is_from_fork };
            order(orca, ledger, work, record, main, &new, done).await?
        }
    };
    done.push(format!("worktree {} を作った", path.display()));
    if let Some(source) = closed {
        source.open_in(main, &path, &record.name).await?;
    }
    Ok(path)
}

async fn order(
    orca: &Orca,
    ledger: &Mutex<Ledger>,
    work: i64,
    record: &Record,
    main: &Path,
    new: &NewWorktree<'_>,
    done: &mut Vec<String>,
) -> Result<PathBuf> {
    let run = orca.run_id().await?;
    if record.run.is_some() {
        if let Some(request) = &record.request {
            // Says what became of the last order, and gives no new one.
            if let Some(path) = settle(orca.create_worktree(new, Some(request)).await, ledger, work, &run)? {
                return checked(main, &record.name, &path, done).await;
            }
        } else if record.run.as_deref() == Some(run.as_str()) {
            bail!(
                "worktree {} を Orca に頼みましたが、できたかどうかの返事がありません。2 つ目ができるのを防ぐため、\
                 もう一度は頼みません。現れれば自動で続けます。現れなければ、Orca を起動し直してください",
                record.name
            );
        }
        // It may have come while Orca answered.
        if let Some(path) = find(main, &record.name).await? {
            return Ok(path);
        }
    }
    let note = |run| ledger.lock().expect("no panics while locked").note_order(work, run, None);
    note(Some(&run))?;
    match orca.create_worktree(new, None).await {
        Creation::NotMade(error) => {
            note(None)?;
            Err(error)
        }
        other => {
            let has_first_tab = matches!(other, Creation::Made { has_first_tab: true, .. });
            let path = settle(other, ledger, work, &run)?.context("orca made no worktree")?;
            let path = checked(main, &record.name, &path, done).await?;
            if has_first_tab {
                note_first_tab(orca, ledger, work, &path).await;
            }
            Ok(path)
        }
    }
}

/// The worktree is as good without it, and then only an empty tab stays.
async fn note_first_tab(orca: &Orca, ledger: &Mutex<Ledger>, work: i64, root: &Path) {
    let first = orca.first_tab(root).await;
    let noted = first.and_then(|first| ledger.lock().expect("no panics while locked").note_first_tab(work, &first));
    if let Err(error) = noted {
        eprintln!("work {work}: the first tab of the workspace stays: {error:#}");
    }
}

/// Closes the empty tab that Orca opened with the worktree, now that the agent has its own one. Tries it only once.
pub(crate) async fn close_first_tab(orca: &Orca, ledger: &Mutex<Ledger>, work: i64, agent: &str) {
    let first = ledger.lock().expect("no panics while locked").take_first_tab(work);
    let closed = match first {
        Ok(Some(first)) => orca.close_first_tab(&first, agent).await,
        Ok(None) => return,
        Err(error) => Err(error),
    };
    if let Err(error) = closed {
        eprintln!("work {work}: the first tab of the workspace stays: {error:#}");
    }
}

/// None when Orca knows of no order that may still bring a worktree.
fn settle(creation: Creation, ledger: &Mutex<Ledger>, work: i64, run: &str) -> Result<Option<PathBuf>> {
    match creation {
        Creation::Made { path, .. } => Ok(Some(path)),
        Creation::NotMade(_) => Ok(None),
        Creation::Unclear { request, reason } => {
            ledger.lock().expect("no panics while locked").note_order(work, Some(run), request.as_deref())?;
            Err(reason.context("worktree ができたかどうか、Orca からはっきりした返事がありません"))
        }
    }
}

/// Orca adds a number to a name that somebody has taken in the meantime.
async fn checked(main: &Path, name: &str, path: &Path, done: &mut Vec<String>) -> Result<PathBuf> {
    if let Some(path) = find(main, name).await? {
        return Ok(path);
    }
    done.push(format!("worktree {} を作った", path.display()));
    bail!("Orca が、頼んだものと違う名前で worktree を作りました")
}

/// The worktree that Orca made by this name, whoever heard of it.
async fn find(main: &Path, name: &str) -> Result<Option<PathBuf>> {
    let mut all = worktrees(main).await?.into_iter();
    let Some(found) = all.find(|one| one.path.file_name().is_some_and(|last| last == name)) else {
        return Ok(None);
    };
    if found.is_unfinished {
        bail!("worktree {} は、まだファイルの取り出しが終わっていません", found.path.display());
    }
    Ok(Some(found.path))
}

/// The folder for a new agent that somebody wants to begin in `cwd`.
pub(crate) async fn for_spawn<T: Terminal>(
    terminal: &T,
    ledger: &Mutex<Ledger>,
    work: i64,
    cwd: &Path,
) -> Result<PathBuf> {
    let Some(orca) = terminal.workspaces() else { return Ok(cwd.to_path_buf()) };
    // It belongs to no repository, and the user finds it where they started it.
    if ledger.lock().expect("no panics while locked").is_work_of_concierge(work)? {
        return Ok(cwd.to_path_buf());
    }
    let ground = look_at(cwd).await?;
    ledger.lock().expect("no panics while locked").wish_again(work, cwd, &ground, now_ms())?;
    prepare(orca, ledger, work).await
}

/// Prepares the workspaces of the builds that start. Apart from the agents, because Orca may take minutes for one.
pub(crate) async fn keep_preparing<T: Terminal>(terminal: &T, ledger: &Mutex<Ledger>) -> Result<()> {
    let Some(orca) = terminal.workspaces() else { return Ok(()) };
    let mut ticks = tokio::time::interval(LOOK_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = prepare_missing(orca, ledger, now_ms()).await {
            eprintln!("workspaces: could not read the ledger: {error:#}");
        }
    }
}

async fn prepare_missing(orca: &Orca, ledger: &Mutex<Ledger>, now: i64) -> Result<()> {
    let lock = || ledger.lock().expect("no panics while locked");
    let waiting = lock().workspaces_to_prepare(now)?;
    for (work, session) in waiting {
        if lock().is_stopped() {
            break;
        }
        let holder = lock().holder_of_workspace(work)?;
        if let Some((holder, held_at)) = holder
            && holder != i64::from(std::process::id())
            && is_running(holder, held_at, now_ms()).await?
        {
            // The command that began the build.
            continue;
        }
        if let Err(error) = prepare(orca, ledger, work).await {
            eprintln!("agent {session}: {error:#}");
            lock().mark_unresponsive(session)?;
        }
    }
    Ok(())
}

/// Where the files of a work are, to tell which tasks change the same ones.
pub(crate) struct Site {
    pub cwd: String,
    /// A worktree and the main checkout that it stands for.
    pub worktree: Option<(String, String)>,
}

/// The columns that `site` reads. They need a LEFT JOIN with `workspaces`.
pub(crate) const SITE: &str = "sessions.cwd, workspaces.root, workspaces.main";

/// Reads `SITE` from the column `at` on. None for a work without an agent.
pub(crate) fn site(row: &Row<'_>, at: usize) -> rusqlite::Result<Option<Site>> {
    let (cwd, root, main): (Option<String>, Option<String>, Option<String>) =
        (row.get(at)?, row.get(at + 1)?, row.get(at + 2)?);
    Ok(cwd.map(|cwd| Site { cwd, worktree: root.zip(main) }))
}

#[cfg(test)]
mod tests;
