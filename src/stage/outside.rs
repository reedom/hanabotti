//! Stands in for GitHub and Slack. Nothing here connects to anything.
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::changes::{Changes, FileChange, FileState};
use crate::config::{Config, SlackSettings};
use crate::feedback::{Comments, Conversation, Remark, Verdict, Written, format_time};
use crate::github::{Merging, PullSource};
use crate::ledger::{Check, CheckState, PullKey, PullState, PullStatus};
use crate::outbox::{Approved, PostError, Posting, Sent};
use crate::slack::Message;
use crate::slack::api::{SlackError, User};
use crate::slack::catchup::History;
use crate::without_ci::Grounds;

const CHECKS: [&str; 2] = ["画面のテスト", "API のテスト"];
/// Whoever answers in Slack. Everybody in the story is made up.
pub(super) const COLLEAGUE: &str = "U0DEMO2";
const COLLEAGUE_NAME: &str = "青木";
/// Whoever reviews on GitHub.
const REVIEWER: &str = "demo-mori";
pub(super) const CHANNEL: &str = "C0DEMO";
pub(super) const CHANNEL_NAME: &str = "請求";

#[derive(Default)]
pub(super) struct Github {
    pulls: Mutex<Vec<(PullKey, PullStatus)>>,
    /// Those that hanabotti has asked to merge.
    merging: Mutex<Vec<PullKey>>,
    remarks: Mutex<Vec<(PullKey, Remark)>>,
}

/// A commit that looks like one.
fn commit(pull: &PullKey, round: u32) -> String {
    let hash = Sha256::digest(format!("{pull} {round}"));
    hash.iter().take(20).map(|byte| format!("{byte:02x}")).collect()
}

fn checks(state: CheckState) -> Vec<Check> {
    CHECKS.iter().map(|name| Check { name: (*name).into(), state, url: String::new(), run: "1".into() }).collect()
}

/// Splits a list of quotes into pages. `has_limit` is after the review.
pub(super) fn paged_list(head: &str, has_limit: bool) -> Changes {
    let file = |path: &str, state, added, removed, patch: Option<&str>| FileChange {
        path: path.into(),
        previous: None,
        state,
        added,
        removed,
        patch: patch.map(str::to_string),
    };
    let page = "@@ -12,7 +12,8 @@ export function QuoteList({ page }) {\n   const [quotes, setQuotes] = useState([]);\n   \
        useEffect(() => {\n-    fetchQuotes().then(setQuotes);\n-  }, []);\n+    \
        fetchQuotes({ page, size: PAGE_SIZE }).then(setQuotes);\n+  }, [page]);\n \n   \
        return <Table rows={quotes} />;\n+  // Pages follow below.\n }";
    let api = "@@ -30,4 +30,5 @@ def list_quotes(request):\n     quotes = Quote.objects.order_by(\"-id\")\n-    \
        return render(quotes)\n+    page = Paginator(quotes, request.size)\n+    return render(page.get_page(request.page))";
    let limited = "@@ -30,4 +30,6 @@ def list_quotes(request):\n     quotes = Quote.objects.order_by(\"-id\")\n-    \
        return render(quotes)\n+    size = min(request.size, 200)\n+    page = Paginator(quotes, size)\n+    \
        return render(page.get_page(request.page))";
    let (api, added) = if has_limit { (limited, 3) } else { (api, 2) };
    let test = "@@ -0,0 +1,3 @@\n+def test_second_page_starts_after_the_first(client):\n+    \
        rows = client.get(\"/quotes?page=2&size=100\").json()\n+    assert rows[0][\"id\"] == 900";
    Changes {
        head: head.into(),
        files: vec![
            file("web/src/QuoteList.tsx", FileState::Modified, 3, 2, Some(page)),
            file("api/quotes.py", FileState::Modified, added, 1, Some(api)),
            file("api/tests/test_quotes.py", FileState::Added, 3, 0, Some(test)),
            file("web/public/empty.png", FileState::Added, 0, 0, None),
            file("web/pnpm-lock.yaml", FileState::Modified, 40, 12, None),
        ],
        is_cut: false,
    }
}

/// Changes one line of one file.
pub(super) fn small_change(head: &str, path: &str, patch: &str) -> Changes {
    let file = FileChange {
        path: path.into(),
        previous: None,
        state: FileState::Modified,
        added: 1,
        removed: 1,
        patch: Some(patch.into()),
    };
    Changes { head: head.into(), files: vec![file], is_cut: false }
}

/// An open pull request that GitHub would merge once its checks pass.
pub(super) fn new_pull(pull: &PullKey, title: &str, now: i64) -> PullStatus {
    PullStatus {
        title: title.into(),
        head: commit(pull, 1),
        is_conflicting: Some(false),
        checks: checks(CheckState::Running),
        merge_state: "CLEAN".into(),
        is_default_base: true,
        is_own: true,
        repo: pull.repo.clone(),
        created_at: format_time(now),
        merge_method: Some("merge".into()),
        paths: Some(vec![]),
        updated_at: format_time(now),
        ..PullStatus::default()
    }
}

/// The same pull request after its merge.
pub(super) fn merged(pull: &PullKey, status: &PullStatus) -> PullStatus {
    PullStatus {
        state: PullState::Merged,
        merge_commit: Some(commit(pull, 1000)),
        checks: checks(CheckState::Passed),
        ..status.clone()
    }
}

impl Github {
    pub(super) fn add(&self, pull: &PullKey, status: PullStatus) {
        self.pulls.lock().expect("no panics while locked").push((pull.clone(), status));
    }

    pub(super) fn status_of(&self, pull: &PullKey) -> Option<PullStatus> {
        let pulls = self.pulls.lock().expect("no panics while locked");
        pulls.iter().find(|(known, _)| known == pull).map(|(_, status)| status.clone())
    }

    fn change(&self, pull: &PullKey, change: impl FnOnce(&mut PullStatus)) {
        let mut pulls = self.pulls.lock().expect("no panics while locked");
        if let Some((_, status)) = pulls.iter_mut().find(|(known, _)| known == pull) {
            change(status);
        }
    }

    /// A new commit, whose checks run.
    pub(super) fn push(&self, pull: &PullKey, round: u32) {
        self.change(pull, |status| {
            status.head = commit(pull, round);
            status.checks = checks(CheckState::Running);
        });
    }

    pub(super) fn pass(&self, pull: &PullKey) {
        self.change(pull, |status| status.checks = checks(CheckState::Passed));
    }

    pub(super) fn fail(&self, pull: &PullKey) {
        self.change(pull, |status| {
            status.checks = checks(CheckState::Passed);
            status.checks[0].state = CheckState::Failed;
        });
    }

    /// A colleague asks for changes with these words.
    pub(super) fn request_changes(&self, pull: &PullKey, body: &str, now: i64) {
        self.review(pull, Verdict::ChangesRequested, body, now);
    }

    fn review(&self, pull: &PullKey, verdict: Verdict, body: &str, now: i64) {
        let mut remarks = self.remarks.lock().expect("no panics while locked");
        let id = remarks.len() as u64 + 1;
        let remark = Remark {
            written: Written::Review(verdict),
            id,
            author: REVIEWER.into(),
            body: body.into(),
            url: format!("https://github.com/{}/pull/{}#pullrequestreview-{id}", pull.repo, pull.number),
            at_ms: now,
            standing: None,
        };
        remarks.push((pull.clone(), remark));
        let decision = if verdict == Verdict::Approved { "APPROVED" } else { "CHANGES_REQUESTED" };
        self.change(pull, |status| {
            status.review = Some(decision.into());
            status.updated_at = format_time(now);
        });
    }

    pub(super) fn approve(&self, pull: &PullKey, now: i64) {
        self.review(pull, Verdict::Approved, "", now);
    }

    pub(super) fn finish_merge(&self, pull: &PullKey) {
        self.change(pull, |status| *status = merged(pull, status));
    }

    pub(super) fn take_merging(&self) -> Vec<PullKey> {
        std::mem::take(&mut self.merging.lock().expect("no panics while locked"))
    }
}

impl PullSource for Github {
    async fn status(&self, pulls: &[PullKey]) -> Result<Vec<(PullKey, PullStatus)>> {
        Ok(pulls.iter().filter_map(|pull| Some((pull.clone(), self.status_of(pull)?))).collect())
    }
}

impl Merging for Github {
    async fn merge(&self, pull: &PullKey, _: &str, _: &str) -> Result<()> {
        self.merging.lock().expect("no panics while locked").push(pull.clone());
        Ok(())
    }

    async fn grounds(&self, _: &str, _: &str) -> Result<Grounds> {
        bail!("every pull request of the story has checks")
    }
}

impl Comments for Github {
    async fn conversation(&self, subject: &PullKey, since_ms: i64) -> Result<Conversation> {
        let status = self.status_of(subject).context("the pull request is gone")?;
        let remarks = self.remarks.lock().expect("no panics while locked");
        let new = remarks.iter().filter(|(pull, remark)| pull == subject && remark.at_ms >= since_ms);
        Ok(Conversation {
            subject: subject.clone(),
            title: status.title,
            title_standing: None,
            author: "demo".into(),
            viewer: "demo".into(),
            remarks: new.map(|(_, remark)| remark.clone()).collect(),
        })
    }
}

/// Takes the texts that the user approves.
#[derive(Default)]
pub(super) struct Slack {
    pub(super) now: AtomicI64,
    /// The thread that the last text started.
    pub(super) thread: Mutex<Option<String>>,
}

/// What a machine without a settings file has. Nothing starts the programs that it names.
pub(super) fn config() -> Config {
    toml::from_str("").expect("every setting has a default")
}

pub(super) fn settings() -> SlackSettings {
    SlackSettings {
        self_user_id: "U0DEMO1".into(),
        workspace_url: "https://example.slack.com".into(),
        github_dm: None,
        linear_dm: None,
    }
}

pub(super) fn timestamp(at: i64) -> String {
    format!("{}.{:06}", at / 1_000, at % 1_000 * 1_000)
}

pub(super) fn link(ts: &str) -> String {
    format!("{}/archives/{CHANNEL}/p{}", settings().workspace_url, ts.replace('.', ""))
}

/// What a colleague writes in the thread.
pub(super) fn answer_in(thread: &str, text: &str, now: i64) -> Message {
    Message {
        channel: CHANNEL.into(),
        channel_type: "channel".into(),
        ts: timestamp(now),
        thread_ts: Some(thread.into()),
        user: Some(COLLEAGUE.into()),
        bot_id: None,
        headline: text.into(),
        text: text.into(),
        body: String::new(),
        struck: false,
    }
}

impl Posting for Slack {
    async fn post(&self, _: &Approved) -> Result<Sent, PostError> {
        let ts = timestamp(self.now.load(Ordering::SeqCst));
        *self.thread.lock().expect("no panics while locked") = Some(ts.clone());
        Ok(Sent { link: link(&ts), ts })
    }
}

impl History for Slack {
    async fn history(&self, _: &str, _: &str) -> Result<Vec<Message>, SlackError> {
        Ok(vec![])
    }
    async fn message(&self, _: &str, _: &str) -> Result<Option<Message>, SlackError> {
        Ok(None)
    }
    async fn search(&self, _: &str) -> Result<Vec<Message>, SlackError> {
        Ok(vec![])
    }
    async fn replies(&self, _: &str, _: &str, _: &str) -> Result<Vec<Message>, SlackError> {
        Ok(vec![])
    }
    async fn user(&self, _: &str) -> Result<User, SlackError> {
        Ok(User { name: COLLEAGUE_NAME.into(), is_bot: false })
    }
}
