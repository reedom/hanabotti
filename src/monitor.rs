//! Watches open pull requests and decides what their agents have to be told.
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::delivery::{Policy, is_green};
use crate::feedback::{Comments, Direct};
use crate::github::{Merging, PullSource};
use crate::ledger::{
    CheckState, DeliveryKind, Ledger, NewDelivery, PullKey, PullState, PullStatus, conflict_id, failure_id,
};
use crate::production;
use crate::serve::now_ms;
use crate::without_ci;

const POLL_INTERVAL: Duration = Duration::from_secs(25);
/// An agent gets two attempts. The same check failing once more needs the user.
const FAILURES_LIMIT: u32 = 3;

/// The same change always has the same `source_id`, so that it is delivered once.
pub fn changes(pull: &PullKey, before: Option<&PullStatus>, after: &PullStatus) -> Vec<NewDelivery> {
    let head = &after.head;
    let new = |source_id: String, kind: DeliveryKind, detail: String| NewDelivery {
        source_id,
        pull: pull.clone(),
        kind,
        detail,
    };
    match after.state {
        PullState::Merged => {
            let commit = after.merge_commit.clone().unwrap_or_default();
            return vec![new(format!("merged:{pull}"), DeliveryKind::Merged, commit)];
        }
        PullState::Closed => return vec![new(format!("closed:{pull}"), DeliveryKind::Closed, String::new())],
        PullState::Open => {}
    }
    let mut deliveries: Vec<NewDelivery> = after
        .checks
        .iter()
        .filter(|check| check.state == CheckState::Failed)
        .map(|check| {
            let detail = format!("{} {}", check.name, check.url).trim().to_string();
            new(failure_id(pull, head, check), DeliveryKind::CiFailed, detail)
        })
        .collect();
    if after.is_conflicting == Some(true) {
        deliveries.push(new(conflict_id(pull, head), DeliveryKind::Conflict, String::new()));
    }
    // CI may list one finished job before the others, so passing has to last.
    if is_green(after) && before.is_some_and(|before| before.head == *head && is_green(before)) {
        deliveries.push(new(format!("ci-passed:{pull}:{head}"), DeliveryKind::CiPassed, String::new()));
    }
    deliveries
}

type Rules<'a> = &'a (dyn Fn(&str) -> Policy + Send + Sync);

/// `direct` is None when the GitHub app in Slack brings the comments.
pub(crate) async fn poll<S: PullSource + Merging + Comments>(
    source: &S,
    ledger: &Mutex<Ledger>,
    direct: Option<&Direct<'_>>,
    policy: Rules<'_>,
    failing: &watch::Sender<bool>,
    now: i64,
) -> Result<()> {
    let (known, round) = {
        let ledger = ledger.lock().expect("no panics while locked");
        (ledger.open_pulls()?, ledger.round()?)
    };
    if known.is_empty() {
        failing.send_if_modified(std::mem::take);
        return Ok(());
    }
    let pulls: Vec<PullKey> = known.iter().map(|(pull, _)| pull.clone()).collect();
    let read = source.status(&pulls).await;
    let is_partial = read.as_ref().map_or(true, |read| read.len() < pulls.len());
    let set_failing = |value: bool| failing.send_if_modified(|failing| std::mem::replace(failing, value) != value);
    let read = match read {
        Ok(read) => read,
        Err(error) => {
            set_failing(true);
            eprintln!("github: could not read pull requests, trying again: {error:#}");
            return Ok(());
        }
    };
    // Before anything is decided, because a comment takes the word of the agent back.
    let mut unread = HashSet::new();
    if let Some(direct) = direct {
        for (pull, after) in &read {
            if let Err(error) = direct.catch_up(source, ledger, pull, &after.updated_at, now).await {
                eprintln!("github: could not read the comments of {pull}, trying again: {error:#}");
                unread.insert(pull.clone());
            }
        }
    }
    // Once, so that a failure that lasts never looks like it ended in between.
    set_failing(is_partial || !unread.is_empty());
    let mut merges = vec![];
    let lock = || ledger.lock().expect("no panics while locked");
    for (pull, mut after) in read {
        let mut ledger = lock();
        // The user may have ended the work while GitHub answered.
        if !ledger.open_pulls()?.iter().any(|(open, _)| *open == pull) {
            continue;
        }
        let before = known.iter().find(|(known, _)| *known == pull).and_then(|(_, status)| status.as_ref());
        after.fill_conflict(before);
        let mut stuck = ledger.record_checks(&pull, &after, FAILURES_LIMIT)?;
        if after.state != PullState::Open {
            stuck.clear();
        }
        ledger.ask_about_stuck(&pull, &after.head, &stuck, now)?;
        let exhausted: Vec<String> = stuck.iter().map(|check| failure_id(&pull, &after.head, check)).collect();
        let mut deliveries = changes(&pull, before, &after);
        deliveries.retain(|delivery| !exhausted.contains(&delivery.source_id));
        let allowed = ledger.allowed_paths(&pull)?;
        ledger.set_last(&pull, &policy(&pull.repo).last_for(&after, &allowed))?;
        // A stop makes the last look too old for a merge, so passing has to last again.
        let before = before.filter(|_| ledger.note_round(&pull, round).unwrap_or(false));
        let is_free = ledger.move_on(&pull, before, &after, &deliveries, now)?;
        // Nobody knows what its comments say, so it waits for the next poll.
        if is_free && !unread.contains(&pull) {
            merges.push((pull, before, after));
        }
    }
    // One at a time, because the state of the others gets old while one merges.
    for (pull, before, after) in &merges {
        if !is_green(after) && !is_allowed_without_ci(source, ledger, pull, &after.head, now).await? {
            continue;
        }
        let Some(method) = lock().begin_merge(pull, *before, after, round, now)? else { return Ok(()) };
        // Only the next poll tells what happened. A merge may work although the answer was lost.
        if let Err(error) = source.merge(pull, &after.head, &method).await {
            eprintln!("github: could not merge {pull}: {error:#}");
            lock().set_merge_error(pull, &format!("{error:#}"))?;
        }
        break;
    }
    Ok(())
}

/// Looks at the repository right before the merge. When GitHub does not answer, the next poll tries again.
async fn is_allowed_without_ci<S: Merging>(
    source: &S,
    ledger: &Mutex<Ledger>,
    pull: &PullKey,
    head: &str,
    now: i64,
) -> Result<bool> {
    let lock = || ledger.lock().expect("no panics while locked");
    let Some(permission) = lock().permission(pull)? else { return Ok(false) };
    match source.grounds(&pull.repo, head).await.map(|grounds| without_ci::objection(&grounds, &permission)) {
        Ok(None) => Ok(true),
        Ok(Some(reason)) => {
            eprintln!("github: {pull} does not merge without checks: {reason}");
            lock().take_permission_back(pull, now)?;
            Ok(false)
        }
        Err(error) => {
            eprintln!("github: could not read what allows {pull} to merge without checks: {error:#}");
            Ok(false)
        }
    }
}

/// Never returns.
pub async fn watch<S: PullSource + Merging + Comments>(
    source: &S,
    ledger: &Mutex<Ledger>,
    direct: Option<&Direct<'_>>,
    policy: Rules<'_>,
    failing: &watch::Sender<bool>,
) -> Result<()> {
    let mut ticks = tokio::time::interval(POLL_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        // The rest of the service does not depend on this.
        if let Err(error) = poll(source, ledger, direct, policy, failing, now_ms()).await {
            eprintln!("github: could not update the ledger: {error:#}");
            failing.send_replace(true);
        }
        if let Err(error) = production::look_at_pulls(source, ledger, now_ms()).await {
            eprintln!("github: could not read what production waits for, trying again: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::alone;
    use crate::config::Config;
    use crate::delivery::{Left, NewPull, Step};
    use crate::feedback::events;
    use crate::feedback::tests::{NOW, now, remark};
    use crate::feedback::{Conversation, FIRST_LOOK_MS, Remark, Written, format_time, parse_time};
    use crate::ledger::Check;
    use crate::ledger::CheckState::{Failed, Passed, Running};
    use crate::ledger::tests::{ledger, pull, status};
    use crate::projects::NewTask;
    use crate::questions::{
        Answer, Depth, LOOK_MYSELF, MERGE_AGAIN, NewQuestion, PromptAnswer, QuestionKind, QuestionState, TRY_AGAIN,
        about_lesson,
    };
    use crate::standing::Standing;
    use crate::store::{Action, Level, Store};
    use crate::without_ci::Grounds;
    use crate::without_ci::tests::{grounds, permission};
    use anyhow::{Context, bail};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn kinds(before: Option<&PullStatus>, after: &PullStatus) -> Vec<(DeliveryKind, String)> {
        changes(&pull(1), before, after).into_iter().map(|new| (new.kind, new.source_id)).collect()
    }

    #[test]
    fn first_failure_is_delivered_while_others_run() {
        let after = status("a", &[("unit", Failed), ("build", Running)]);
        assert_eq!(kinds(None, &after), [(DeliveryKind::CiFailed, "ci:acme/app#1:a:unit".to_string())]);
    }

    #[test]
    fn every_failing_check_and_commit_has_its_own_id() {
        let both = status("a", &[("unit", Failed), ("lint", Failed)]);
        let next = status("b", &[("unit", Failed)]);
        let ids: Vec<String> =
            [kinds(None, &both), kinds(Some(&both), &next)].concat().into_iter().map(|(_, id)| id).collect();
        assert_eq!(ids, ["ci:acme/app#1:a:unit", "ci:acme/app#1:a:lint", "ci:acme/app#1:b:unit"]);
    }

    /// CI starts with one short job. It passes before the others are listed.
    #[test]
    fn passing_is_delivered_when_it_lasts_for_two_polls() {
        let green = status("a", &[("unit", Passed)]);
        let running = status("a", &[("unit", Passed), ("build", Running)]);
        assert_eq!(kinds(None, &green), []);
        assert_eq!(kinds(Some(&green), &running), []);
        assert_eq!(kinds(Some(&running), &green), []);
        assert_eq!(kinds(Some(&green), &green), [(DeliveryKind::CiPassed, "ci-passed:acme/app#1:a".to_string())]);
        assert_eq!(kinds(Some(&green), &status("b", &[("unit", Passed)])), []);
        assert_eq!(kinds(Some(&status("a", &[])), &status("a", &[])), []);
    }

    #[test]
    fn conflict_merge_and_close_are_delivered() {
        let open = status("a", &[]);
        let conflict = PullStatus { is_conflicting: Some(true), ..open.clone() };
        let merged = PullStatus { state: PullState::Merged, ..status("a", &[("unit", Failed)]) };
        let closed = PullStatus { state: PullState::Closed, ..open };
        assert_eq!(kinds(None, &conflict), [(DeliveryKind::Conflict, "conflict:acme/app#1:a".to_string())]);
        assert_eq!(kinds(None, &merged), [(DeliveryKind::Merged, "merged:acme/app#1".to_string())]);
        assert_eq!(kinds(None, &closed), [(DeliveryKind::Closed, "closed:acme/app#1".to_string())]);
    }

    /// Answers with the next status each time, and fails for `None`.
    struct Script(Vec<Option<PullStatus>>, AtomicUsize);

    impl Comments for Script {
        async fn conversation(&self, subject: &PullKey, _: i64) -> Result<Conversation> {
            bail!("nothing reads the comments of {subject}")
        }
    }

    impl PullSource for Script {
        async fn status(&self, pulls: &[PullKey]) -> Result<Vec<(PullKey, PullStatus)>> {
            match self.0.get(self.1.fetch_add(1, Ordering::SeqCst)) {
                Some(Some(status)) => Ok(vec![(pulls[0].clone(), status.clone())]),
                _ => bail!("offline"),
            }
        }
    }

    impl Merging for Script {
        async fn merge(&self, pull: &PullKey, _: &str, _: &str) -> Result<()> {
            panic!("{pull} must not merge")
        }

        async fn grounds(&self, repo: &str, _: &str) -> Result<Grounds> {
            panic!("{repo} has checks")
        }
    }

    /// Runs one poll per answer. Returns the inbox after each poll, whether the user is needed, and the failure flag.
    async fn run(answers: Vec<Option<PullStatus>>) -> (Vec<usize>, bool, bool, Vec<Check>, bool) {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        ledger.add_pull(work, &pull(1), None).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        let ledger = Mutex::new(ledger);
        let (failing, is_failing) = watch::channel(false);
        let polls = answers.len();
        let source = Script(answers, AtomicUsize::new(0));
        let mut inboxes = vec![];
        for now in 0..polls {
            poll(&source, &ledger, None, &|_| Policy::default(), &failing, now as i64).await.unwrap();
            inboxes.push(ledger.lock().unwrap().read_inbox(session, now as i64).unwrap().len());
        }
        let card = ledger.lock().unwrap().board().unwrap().remove(0).pulls.remove(0);
        (inboxes, card.needs_user, *is_failing.borrow(), card.checks, card.is_conflicting)
    }

    fn failed(head: &str) -> Option<PullStatus> {
        Some(status(head, &[("unit", Failed)]))
    }

    #[tokio::test]
    async fn same_failure_on_the_same_commit_wakes_once() {
        assert_eq!(run(vec![failed("a"), failed("a"), failed("a"), failed("a")]).await.0, [1, 0, 0, 0]);
    }

    #[tokio::test]
    async fn third_failing_commit_asks_the_user_instead_of_the_agent() {
        let running = Some(status("c", &[("unit", Running)]));
        let (inboxes, needs_user, ..) = run(vec![failed("a"), failed("b"), running.clone(), failed("c")]).await;
        assert_eq!((inboxes, needs_user), (vec![1, 1, 0, 0], true));
        assert!(!run(vec![failed("a"), failed("b"), running]).await.1);
    }

    fn attempt(run: &str, state: CheckState) -> Option<PullStatus> {
        let mut status = status("a", &[("unit", state)]);
        status.checks[0].run = run.into();
        Some(status)
    }

    /// An agent may run a job again and end its turn.
    #[tokio::test]
    async fn failing_again_on_the_same_commit_wakes_again() {
        let answers = vec![attempt("1", Failed), attempt("2", Running), attempt("2", Failed), attempt("2", Failed)];
        let (inboxes, needs_user, ..) = run(answers).await;
        assert_eq!((inboxes, needs_user), (vec![1, 0, 1, 0], false));
        let (inboxes, needs_user, ..) = run(["1", "2", "3"].map(|run| attempt(run, Failed)).to_vec()).await;
        assert_eq!((inboxes, needs_user), (vec![1, 1, 0], true));
    }

    /// GitHub works it out again after every change of the target branch.
    #[tokio::test]
    async fn conflict_stays_known_while_github_works_it_out() {
        let with = |head: &str, is_conflicting| Some(PullStatus { is_conflicting, ..status(head, &[]) });
        assert!(run(vec![with("a", Some(true)), with("a", None)]).await.4);
        assert!(!run(vec![with("a", Some(true)), with("a", Some(false))]).await.4);
        assert!(!run(vec![with("a", Some(true)), with("b", None)]).await.4);
    }

    #[tokio::test]
    async fn success_resets_the_count() {
        let passed = Some(status("c", &[("unit", Passed)]));
        let (inboxes, needs_user, ..) = run(vec![failed("a"), failed("b"), passed, failed("d")]).await;
        assert_eq!((inboxes, needs_user), (vec![1, 1, 0, 1], false));
    }

    #[tokio::test]
    async fn failed_poll_keeps_the_last_status_and_raises_the_flag() {
        let (_, _, is_failing, checks, _) = run(vec![failed("a"), None]).await;
        assert!(is_failing);
        assert_eq!(checks[0].state, Failed);
        assert!(!run(vec![None, failed("a")]).await.2);
    }

    #[tokio::test(start_paused = true)]
    async fn watching_repeats_and_skips_requests_without_open_pulls() {
        let (_directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        let ledger = Mutex::new(ledger);
        let (failing, _keep) = watch::channel(false);
        let source = Script(vec![], AtomicUsize::new(0));
        let _ = tokio::time::timeout(
            Duration::from_secs(60),
            watch(&source, &ledger, None, &|_| Policy::default(), &failing),
        )
        .await;
        assert_eq!(source.1.load(Ordering::SeqCst), 0);
        ledger.lock().unwrap().add_pull(work, &pull(1), None).unwrap();
        let _ = tokio::time::timeout(
            Duration::from_secs(60),
            watch(&source, &ledger, None, &|_| Policy::default(), &failing),
        )
        .await;
        assert_eq!(source.1.load(Ordering::SeqCst), 3);
    }

    /// A ledger whose check has failed on three commits, which were polled one after another.
    async fn stuck() -> (tempfile::TempDir, Mutex<Ledger>, i64) {
        let (directory, mut ledger) = ledger();
        let work = ledger.register("Label", &[NewPull::new(pull(1), None)], 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        let ledger = Mutex::new(ledger);
        for head in ["a", "b", "c", "c"] {
            see(&ledger, failed(head)).await;
        }
        ledger.lock().unwrap().read_inbox(session, 5).unwrap();
        (directory, ledger, session)
    }

    async fn see(ledger: &Mutex<Ledger>, status: Option<PullStatus>) {
        let (failing, _keep) = watch::channel(false);
        poll(&Script(vec![status], AtomicUsize::new(0)), ledger, None, &|_| Policy::default(), &failing, 5)
            .await
            .unwrap();
    }

    fn choose(ledger: &Mutex<Ledger>, label: &str, text: &str) {
        let answer = Answer::Prompts(vec![PromptAnswer { choices: vec![label.into()], text: text.into() }]);
        ledger.lock().unwrap().answer(1, &answer, 6).unwrap().unwrap();
    }

    fn received(ledger: &Mutex<Ledger>, session: i64) -> Vec<DeliveryKind> {
        ledger.lock().unwrap().read_inbox(session, 7).unwrap().iter().map(|one| one.kind).collect()
    }

    #[tokio::test]
    async fn third_failure_asks_once() {
        let (_directory, ledger, _) = stuck().await;
        let questions = ledger.lock().unwrap().questions().unwrap();
        assert_eq!(questions.len(), 1);
        assert_eq!(
            (questions[0].content.kind, questions[0].content.pull.clone()),
            (QuestionKind::Stuck, Some(pull(1)))
        );
        assert!(questions[0].content.background.contains("unit"));
    }

    #[tokio::test]
    async fn trying_again_wakes_the_agent() {
        let (_directory, ledger, session) = stuck().await;
        choose(&ledger, TRY_AGAIN, "");
        assert_eq!(received(&ledger, session), []);
        see(&ledger, failed("c")).await;
        assert_eq!(received(&ledger, session), [DeliveryKind::CiFailed]);
        assert!(!ledger.lock().unwrap().board().unwrap()[0].pulls[0].needs_user);
    }

    #[tokio::test]
    async fn advice_for_another_try_reaches_the_agent() {
        let (_directory, ledger, session) = stuck().await;
        choose(&ledger, TRY_AGAIN, "Look at the clock");
        assert_eq!(received(&ledger, session), [DeliveryKind::Answered]);
    }

    #[tokio::test]
    async fn looking_myself_keeps_the_agent_asleep() {
        let (_directory, ledger, session) = stuck().await;
        choose(&ledger, LOOK_MYSELF, "");
        see(&ledger, failed("c")).await;
        assert_eq!(received(&ledger, session), []);
        assert!(ledger.lock().unwrap().board().unwrap()[0].pulls[0].needs_user);
        assert_eq!(ledger.lock().unwrap().questions().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn passing_or_closed_pulls_close_the_question() {
        let passed = status("d", &[("unit", Passed)]);
        let merged = PullStatus { state: PullState::Merged, ..status("c", &[("unit", Failed)]) };
        for after in [passed, merged] {
            let (_directory, ledger, _) = stuck().await;
            see(&ledger, Some(after)).await;
            assert_eq!(ledger.lock().unwrap().questions().unwrap()[0].state, QuestionState::Closed);
        }
    }

    #[tokio::test]
    async fn words_to_the_agent_arrive_even_when_the_user_takes_over() {
        let (_directory, ledger, session) = stuck().await;
        choose(&ledger, LOOK_MYSELF, "Do not touch the clock");
        see(&ledger, failed("c")).await;
        assert_eq!(received(&ledger, session), [DeliveryKind::Answered]);
        assert!(ledger.lock().unwrap().board().unwrap()[0].pulls[0].needs_user);
    }

    /// A commit status has no run of its own, so it fails with the same id again.
    #[tokio::test]
    async fn status_that_fails_again_on_the_commit_asks_again() {
        let (_directory, ledger, _) = stuck().await;
        see(&ledger, Some(status("c", &[("unit", Running)]))).await;
        assert_eq!(ledger.lock().unwrap().questions().unwrap()[0].state, QuestionState::Closed);
        see(&ledger, failed("c")).await;
        assert_eq!(ledger.lock().unwrap().questions().unwrap()[0].state, QuestionState::Open);
    }

    /// GitHub with one pull request. Merging works, fails, or takes too long and works.
    struct Server {
        now: Mutex<PullStatus>,
        merges: Mutex<Vec<String>>,
        is_merging: bool,
        is_answering: bool,
        /// None when GitHub does not answer.
        grounds: Mutex<Option<Grounds>>,
        /// What others wrote. None when GitHub does not tell.
        said: Mutex<Option<Vec<Remark>>>,
        /// The time that each reading of the comments went back to.
        asked: Mutex<Vec<i64>>,
    }

    impl Comments for Server {
        async fn conversation(&self, subject: &PullKey, since_ms: i64) -> Result<Conversation> {
            self.asked.lock().unwrap().push(since_ms);
            let remarks = self.said.lock().unwrap().clone().context("offline")?;
            let (title, viewer) = ("Fix the label".to_string(), "owner".to_string());
            let (subject, author) = (subject.clone(), viewer.clone());
            Ok(Conversation { subject, title, title_standing: None, author, viewer, remarks })
        }
    }

    impl PullSource for Server {
        async fn status(&self, pulls: &[PullKey]) -> Result<Vec<(PullKey, PullStatus)>> {
            Ok(vec![(pulls[0].clone(), self.now.lock().unwrap().clone())])
        }
    }

    impl Merging for Server {
        async fn merge(&self, _: &PullKey, head: &str, _: &str) -> Result<()> {
            self.merges.lock().unwrap().push(head.to_string());
            if self.is_merging {
                let mut now = self.now.lock().unwrap();
                now.state = PullState::Merged;
                now.merge_commit = Some("abc".into());
            }
            if self.is_answering { Ok(()) } else { bail!("not mergeable") }
        }

        async fn grounds(&self, _: &str, _: &str) -> Result<Grounds> {
            self.grounds.lock().unwrap().clone().context("offline")
        }
    }

    fn server(is_merging: bool, is_answering: bool) -> Server {
        let now = Mutex::new(status("a", &[("unit", Passed)]));
        Server {
            now,
            merges: Mutex::default(),
            is_merging,
            is_answering,
            grounds: Mutex::default(),
            said: Mutex::new(Some(vec![])),
            asked: Mutex::default(),
        }
    }

    /// A pull request that its agent called ready.
    async fn ready(server: &Server, reach: Step) -> (tempfile::TempDir, Mutex<Ledger>, i64) {
        let (directory, mut ledger) = ledger();
        let new = NewPull { reach, ..NewPull::new(pull(1), None) };
        let work = ledger.register("Label", &[new], 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        let ledger = Mutex::new(ledger);
        look(server, &ledger, 1).await;
        ledger.lock().unwrap().set_ready(session, &pull(1), "a").unwrap();
        (directory, ledger, session)
    }

    async fn look(server: &Server, ledger: &Mutex<Ledger>, seconds: i64) {
        let (failing, _keep) = watch::channel(false);
        poll(server, ledger, None, &|_| Policy::default(), &failing, seconds * 1_000).await.unwrap();
    }

    fn merges(server: &Server) -> usize {
        server.merges.lock().unwrap().len()
    }

    fn open_questions(ledger: &Mutex<Ledger>) -> Vec<(i64, QuestionKind)> {
        let questions = ledger.lock().unwrap().questions().unwrap();
        let open = questions.iter().filter(|question| question.state == QuestionState::Open);
        open.map(|question| (question.id, question.content.kind)).collect()
    }

    fn done(ledger: &Mutex<Ledger>) -> (Step, Step) {
        let card = ledger.lock().unwrap().board().unwrap().remove(0).pulls.remove(0);
        (card.reach, card.done)
    }

    fn answer_with(ledger: &Mutex<Ledger>, question: i64, label: &str) {
        let answer = Answer::Prompts(vec![PromptAnswer { choices: vec![label.into()], text: String::new() }]);
        ledger.lock().unwrap().answer(question, &answer, 6).unwrap().unwrap();
    }

    fn answer_in_words(ledger: &Mutex<Ledger>, question: i64) {
        let answer = Answer::Prompts(vec![PromptAnswer { choices: vec![], text: "Not today".into() }]);
        ledger.lock().unwrap().answer(question, &answer, 6).unwrap().unwrap();
        assert_eq!(ledger.lock().unwrap().question(question).unwrap().unwrap().answer, Some(answer));
    }

    /// A pull request without checks, whose agent named the document that allows it.
    async fn without_ci(reach: Step) -> (Server, tempfile::TempDir, Mutex<Ledger>, i64) {
        let mut server = server(true, true);
        *server.now.get_mut().unwrap() = status("a", &[]);
        *server.grounds.get_mut().unwrap() = Some(grounds());
        let (directory, ledger, session) = ready(&server, reach).await;
        ledger.lock().unwrap().set_ready_without_ci(session, &pull(1), "a", &permission()).unwrap();
        (server, directory, ledger, session)
    }

    #[tokio::test]
    async fn repository_without_ci_merges_when_its_document_allows_it() {
        let (server, _directory, ledger, _) = without_ci(Step::Qa).await;
        look(&server, &ledger, 2).await;
        assert_eq!(*server.merges.lock().unwrap(), ["a"]);
    }

    #[tokio::test]
    async fn no_checks_without_a_permission_never_merge() {
        let (server, _directory, ledger, session) = without_ci(Step::Qa).await;
        ledger.lock().unwrap().set_ready(session, &pull(1), "a").unwrap();
        look(&server, &ledger, 2).await;
        look(&server, &ledger, 3).await;
        assert_eq!(merges(&server), 0);
    }

    #[tokio::test]
    async fn permission_is_checked_right_before_the_merge() {
        let gone = Grounds { documents: [None, None], ..grounds() };
        let late = Grounds { ci: Some("workflows".into()), ..grounds() };
        for changed in [gone, late] {
            let (server, _directory, ledger, session) = without_ci(Step::Qa).await;
            *server.grounds.lock().unwrap() = Some(changed);
            look(&server, &ledger, 2).await;
            look(&server, &ledger, 3).await;
            assert_eq!(merges(&server), 0);
            assert_eq!(received(&ledger, session), [DeliveryKind::Resume], "the agent looks again, once");
            assert_eq!(ledger.lock().unwrap().permission(&pull(1)).unwrap(), None);
        }
    }

    #[tokio::test]
    async fn merge_without_checks_waits_until_github_answers() {
        let (server, _directory, ledger, session) = without_ci(Step::Qa).await;
        *server.grounds.lock().unwrap() = None;
        look(&server, &ledger, 2).await;
        assert_eq!((merges(&server), received(&ledger, session)), (0, vec![]));
        *server.grounds.lock().unwrap() = Some(grounds());
        look(&server, &ledger, 3).await;
        assert_eq!(merges(&server), 1);
    }

    /// The permission stands for missing checks, and for nothing else.
    #[tokio::test]
    async fn permission_does_not_replace_checks_that_exist() {
        for state in [Running, Failed] {
            let (server, _directory, ledger, _) = without_ci(Step::Qa).await;
            *server.now.lock().unwrap() = status("a", &[("unit", state)]);
            look(&server, &ledger, 2).await;
            look(&server, &ledger, 3).await;
            assert_eq!(merges(&server), 0, "{state:?}");
        }
        let (server, _directory, ledger, _) = without_ci(Step::Qa).await;
        *server.now.lock().unwrap() = status("b", &[]);
        look(&server, &ledger, 2).await;
        look(&server, &ledger, 3).await;
        assert_eq!(merges(&server), 0, "another commit");
    }

    #[tokio::test]
    async fn merges_once_with_the_head() {
        let server = server(true, true);
        let (_directory, ledger, session) = ready(&server, Step::Qa).await;
        ledger.lock().unwrap().read_inbox(session, 2).unwrap();
        look(&server, &ledger, 26).await;
        assert_eq!(*server.merges.lock().unwrap(), ["a"]);
        look(&server, &ledger, 51).await;
        look(&server, &ledger, 76).await;
        assert_eq!((merges(&server), done(&ledger)), (1, (Step::Qa, Step::Merge)));
        let inbox = ledger.lock().unwrap().read_inbox(session, 80).unwrap();
        let merged = inbox.iter().find(|delivery| delivery.kind == DeliveryKind::Merged).unwrap();
        assert_eq!(merged.detail, "abc");
        assert_eq!(open_questions(&ledger), []);
    }

    #[tokio::test]
    async fn everything_is_checked_again_after_a_stop() {
        let server = server(true, true);
        let (_directory, ledger, _) = ready(&server, Step::Qa).await;
        ledger.lock().unwrap().stop_all(2).unwrap();
        for seconds in [26, 51, 76] {
            look(&server, &ledger, seconds).await;
        }
        assert_eq!(merges(&server), 0, "all is in order, and it stays");
        let round = ledger.lock().unwrap().round().unwrap();
        ledger.lock().unwrap().go_on(round, 77_000).unwrap().unwrap();
        look(&server, &ledger, 101).await;
        assert_eq!(merges(&server), 0, "only one look since then");
        look(&server, &ledger, 126).await;
        assert_eq!(merges(&server), 1);
    }

    #[tokio::test]
    async fn timeout_that_merged_counts_as_merged() {
        let server = server(true, false);
        let (_directory, ledger, _) = ready(&server, Step::Qa).await;
        for seconds in [26, 51, 200] {
            look(&server, &ledger, seconds).await;
        }
        assert_eq!((merges(&server), done(&ledger).1, open_questions(&ledger).len()), (1, Step::Merge, 0));
    }

    #[tokio::test]
    async fn failure_asks_and_never_repeats() {
        let server = server(false, false);
        let (_directory, ledger, _) = ready(&server, Step::Qa).await;
        for seconds in [26, 51] {
            look(&server, &ledger, seconds).await;
        }
        assert_eq!((merges(&server), open_questions(&ledger).len()), (1, 0));
        for seconds in [126, 151, 176] {
            look(&server, &ledger, seconds).await;
        }
        let open = open_questions(&ledger);
        assert_eq!((merges(&server), open.len(), open[0].1), (1, 1, QuestionKind::MergeFailed));
        let question = ledger.lock().unwrap().question(open[0].0).unwrap().unwrap();
        assert!(question.content.background.contains("not mergeable"), "{question:?}");
        answer_with(&ledger, open[0].0, MERGE_AGAIN);
        look(&server, &ledger, 201).await;
        assert_eq!(merges(&server), 2);
        for seconds in [301, 326] {
            look(&server, &ledger, seconds).await;
        }
        let open = open_questions(&ledger);
        assert_eq!(open.len(), 1);
        answer_with(&ledger, open[0].0, LOOK_MYSELF);
        for seconds in [401, 501] {
            look(&server, &ledger, seconds).await;
        }
        assert_eq!((merges(&server), open_questions(&ledger).len()), (2, 0));
    }

    #[tokio::test]
    async fn failed_merge_is_forgotten_with_a_new_commit() {
        let server = server(false, false);
        let (_directory, ledger, _) = ready(&server, Step::Qa).await;
        for seconds in [26, 126] {
            look(&server, &ledger, seconds).await;
        }
        assert_eq!(open_questions(&ledger).len(), 1);
        server.now.lock().unwrap().head = "b".into();
        look(&server, &ledger, 151).await;
        assert_eq!((merges(&server), open_questions(&ledger).len()), (1, 0));
    }

    #[tokio::test]
    async fn task_that_ends_with_its_pull_keeps_it_from_merging() {
        for (reach, expected) in [(Some(Step::Pull), 0), (None, 1)] {
            let server = server(true, true);
            let (_directory, mut ledger, build, session) = alone(Step::Qa);
            let new = NewTask { title: "Compare".into(), paths: Some(vec![]), ..NewTask::default() };
            let task = ledger.add_task(build, &new, 1).unwrap();
            ledger.set_task_reach(task, reach).unwrap().unwrap();
            let new = NewPull { reach: Step::Qa, ..NewPull::new(pull(1), None) };
            ledger.add_build_pull(session, &new, "2999-01-01T00:00:00Z", &[], &[task]).unwrap();
            ledger.read_inbox(session, 1).unwrap();
            ledger.finish_told(session, 1).unwrap();
            let ledger = Mutex::new(ledger);
            look(&server, &ledger, 1).await;
            ledger.lock().unwrap().set_ready(session, &pull(1), "a").unwrap();
            look(&server, &ledger, 2).await;
            look(&server, &ledger, 3).await;
            assert_eq!(merges(&server), expected, "{reach:?}");
        }
    }

    #[tokio::test]
    async fn narrowed_reach_stops_a_merge() {
        let server = server(true, true);
        let (_directory, ledger, _) = ready(&server, Step::Qa).await;
        ledger.lock().unwrap().set_reach(&[pull(1)], Step::Pull, 2).unwrap().unwrap();
        look(&server, &ledger, 26).await;
        assert_eq!(merges(&server), 0);
    }

    #[tokio::test]
    async fn open_question_about_the_work_stops_a_merge() {
        let server = server(true, true);
        let (_directory, ledger, session) = ready(&server, Step::Qa).await;
        let question = NewQuestion {
            kind: QuestionKind::Question,
            pull: None,
            title: "Which order?".into(),
            effect: String::new(),
            background: "The ticket does not say.".into(),
            advice: String::new(),
            prompts: vec![],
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
        };
        let id = ledger.lock().unwrap().ask(1, &question, None, 2).unwrap().unwrap();
        look(&server, &ledger, 26).await;
        assert_eq!(merges(&server), 0);
        ledger.lock().unwrap().withdraw(session, id, 30).unwrap();
        look(&server, &ledger, 51).await;
        assert_eq!(merges(&server), 1);
    }

    #[tokio::test]
    async fn words_of_the_user_about_a_lesson_stop_a_merge() {
        let server = server(true, true);
        let (_directory, ledger, session) = ready(&server, Step::Qa).await;
        let lesson = about_lesson(Depth::Must, "72 hours".into(), "Text".into(), "Users see it".into());
        let lesson = ledger.lock().unwrap().ask_with(1, &lesson, &[], 2).unwrap();
        ledger.lock().unwrap().comment(lesson, "Wrong, make it 24", None, 3).unwrap().unwrap();
        look(&server, &ledger, 26).await;
        assert_eq!(merges(&server), 0);
        ledger.lock().unwrap().read_inbox(session, 30).unwrap();
        ledger.lock().unwrap().set_ready(session, &pull(1), "a").unwrap();
        look(&server, &ledger, 51).await;
        assert_eq!(merges(&server), 1, "the lesson itself holds nothing");
    }

    #[tokio::test]
    async fn merge_by_the_user_moves_on() {
        let server = server(true, true);
        let (_directory, ledger, _) = ready(&server, Step::Pull).await;
        server.now.lock().unwrap().state = PullState::Merged;
        look(&server, &ledger, 26).await;
        assert_eq!((merges(&server), done(&ledger)), (0, (Step::Pull, Step::Merge)));
        assert_eq!(open_questions(&ledger), []);
    }

    #[tokio::test]
    async fn words_about_a_failed_merge_do_not_try_it_again() {
        let server = server(false, false);
        let (_directory, ledger, session) = ready(&server, Step::Qa).await;
        for seconds in [26, 126] {
            look(&server, &ledger, seconds).await;
        }
        received(&ledger, session);
        answer_in_words(&ledger, open_questions(&ledger)[0].0);
        assert_eq!(received(&ledger, session), [DeliveryKind::Answered]);
        ledger.lock().unwrap().set_ready(session, &pull(1), "a").unwrap();
        for seconds in [201, 301] {
            look(&server, &ledger, seconds).await;
        }
        assert_eq!((merges(&server), open_questions(&ledger)), (1, vec![]));
    }

    fn left(ledger: &Mutex<Ledger>) -> Option<Vec<Left>> {
        ledger.lock().unwrap().board().unwrap().remove(0).pulls.remove(0).left
    }

    #[tokio::test]
    async fn end_of_the_reach_asks_nothing_and_shows_what_is_left() {
        let server = server(true, true);
        let (_directory, ledger, _) = ready(&server, Step::Pull).await;
        for seconds in [26, 51] {
            look(&server, &ledger, seconds).await;
        }
        assert_eq!((merges(&server), open_questions(&ledger)), (0, vec![]));
        assert_eq!(left(&ledger), Some(vec![Left::Merge, Left::Dev, Left::Qa]));
        // The user goes on, without a question.
        ledger.lock().unwrap().set_reach(&[pull(1)], Step::Merge, 60).unwrap().unwrap();
        assert_eq!(left(&ledger), None);
        for seconds in [76, 101] {
            look(&server, &ledger, seconds).await;
        }
        assert_eq!((merges(&server), done(&ledger)), (1, (Step::Merge, Step::Merge)));
        assert_eq!((left(&ledger), open_questions(&ledger)), (Some(vec![Left::Dev, Left::Qa]), vec![]));
    }

    #[tokio::test]
    async fn end_goes_away_with_a_failure_that_still_wakes_the_agent() {
        let server = server(true, true);
        let (_directory, ledger, session) = ready(&server, Step::Pull).await;
        look(&server, &ledger, 26).await;
        received(&ledger, session);
        *server.now.lock().unwrap() = status("a", &[("unit", Failed)]);
        look(&server, &ledger, 51).await;
        assert_eq!((left(&ledger), received(&ledger, session)), (None, vec![DeliveryKind::CiFailed]));
        *server.now.lock().unwrap() = status("a", &[("unit", Passed)]);
        look(&server, &ledger, 76).await;
        assert!(left(&ledger).is_some(), "it passed again");
        server.now.lock().unwrap().head = "b".into();
        look(&server, &ledger, 101).await;
        assert_eq!(left(&ledger), None, "nobody called the new commit ready");
    }

    #[tokio::test]
    async fn pulls_that_the_settings_stop_end_as_well() {
        let server = server(true, true);
        let (_directory, ledger, _) = ready(&server, Step::Qa).await;
        let policy = |_: &str| Policy { last: Step::Pull, ..Policy::default() };
        let (failing, _keep) = watch::channel(false);
        for now in [26_000, 51_000] {
            poll(&server, &ledger, None, &policy, &failing, now).await.unwrap();
        }
        assert_eq!((merges(&server), open_questions(&ledger), done(&ledger).0), (0, vec![], Step::Pull));
        assert_eq!(left(&ledger), Some(vec![Left::Merge]));
    }

    /// A pull request that changes a file outside of the folders, which the user allowed, and that may merge.
    async fn allowed() -> (Server, tempfile::TempDir, Mutex<Ledger>, i64) {
        let server = server(true, true);
        server.now.lock().unwrap().paths = Some(vec!["src/a.rs".into(), "deploy/a.yaml".into()]);
        let (directory, ledger, session) = ready(&server, Step::Qa).await;
        look_within(&server, &ledger, 26).await;
        ledger.lock().unwrap().allow_outside(&pull(1), &["deploy/a.yaml".into()], 9).unwrap().unwrap();
        (server, directory, ledger, session)
    }

    /// With settings that let only changes in one folder merge.
    async fn look_within(server: &Server, ledger: &Mutex<Ledger>, seconds: i64) {
        let policy = |_: &str| Policy { safe_paths: Some(vec!["src".into()]), ..Policy::default() };
        let (failing, _keep) = watch::channel(false);
        poll(server, ledger, None, &policy, &failing, seconds * 1_000).await.unwrap();
    }

    fn range(ledger: &Mutex<Ledger>) -> (Step, Step) {
        let card = ledger.lock().unwrap().board().unwrap().remove(0).pulls.remove(0);
        (card.reach, card.last)
    }

    #[tokio::test]
    async fn allowed_pull_merges_once_the_user_chooses_the_range() {
        let (server, _directory, ledger, _) = allowed().await;
        for seconds in [51, 76] {
            look_within(&server, &ledger, seconds).await;
        }
        assert_eq!((merges(&server), range(&ledger)), (0, (Step::Pull, Step::Qa)));
        ledger.lock().unwrap().set_reach(&[pull(1)], Step::Merge, 9).unwrap().unwrap();
        look_within(&server, &ledger, 101).await;
        assert_eq!(merges(&server), 1);
    }

    #[tokio::test]
    async fn file_that_comes_after_the_user_allowed_the_others_stops_the_merge() {
        let (server, _directory, ledger, session) = allowed().await;
        look_within(&server, &ledger, 51).await;
        ledger.lock().unwrap().set_reach(&[pull(1)], Step::Qa, 9).unwrap().unwrap();
        // The agent pushed right before the merge, and has called the new commit ready.
        {
            let mut now = server.now.lock().unwrap();
            (now.head, now.paths) = ("b".into(), Some(vec!["deploy/a.yaml".into(), "deploy/b.yaml".into()]));
        }
        ledger.lock().unwrap().set_ready(session, &pull(1), "a").unwrap();
        for seconds in [76, 101, 126] {
            look_within(&server, &ledger, seconds).await;
            received(&ledger, session);
            ledger.lock().unwrap().set_ready(session, &pull(1), "b").unwrap();
        }
        assert_eq!((merges(&server), range(&ledger)), (0, (Step::Pull, Step::Pull)));
        // What the user saw before does not count for the new file.
        let refused = ledger.lock().unwrap().allow_outside(&pull(1), &["deploy/a.yaml".into()], 9).unwrap();
        assert!(refused.is_err());
        // Allowing the new one does not bring the range back.
        let seen = ["deploy/a.yaml".to_string(), "deploy/b.yaml".to_string()];
        ledger.lock().unwrap().allow_outside(&pull(1), &seen, 9).unwrap().unwrap();
        for seconds in [151, 176] {
            look_within(&server, &ledger, seconds).await;
        }
        assert_eq!((merges(&server), range(&ledger)), (0, (Step::Pull, Step::Qa)));
    }

    #[tokio::test]
    async fn same_files_with_another_content_stay_allowed() {
        let (server, _directory, ledger, session) = allowed().await;
        ledger.lock().unwrap().set_reach(&[pull(1)], Step::Merge, 9).unwrap().unwrap();
        server.now.lock().unwrap().head = "b".into();
        look_within(&server, &ledger, 51).await;
        received(&ledger, session);
        ledger.lock().unwrap().set_ready(session, &pull(1), "b").unwrap();
        for seconds in [76, 101] {
            look_within(&server, &ledger, seconds).await;
        }
        assert_eq!(merges(&server), 1);
    }

    /// Two pull requests are ready. While the first one merges, the user narrows the reach of the other.
    struct Slow<'a> {
        ledger: &'a Mutex<Ledger>,
        merges: Mutex<Vec<u32>>,
    }

    impl Comments for Slow<'_> {
        async fn conversation(&self, subject: &PullKey, _: i64) -> Result<Conversation> {
            bail!("nothing reads the comments of {subject}")
        }
    }

    impl PullSource for Slow<'_> {
        async fn status(&self, pulls: &[PullKey]) -> Result<Vec<(PullKey, PullStatus)>> {
            Ok(pulls.iter().map(|pull| (pull.clone(), status("a", &[("unit", Passed)]))).collect())
        }
    }

    impl Merging for Slow<'_> {
        async fn merge(&self, pull: &PullKey, _: &str, _: &str) -> Result<()> {
            self.merges.lock().unwrap().push(pull.number);
            self.ledger.lock().unwrap().set_reach(&[super::tests::pull(2)], Step::Pull, 9).unwrap().unwrap();
            Ok(())
        }

        async fn grounds(&self, repo: &str, _: &str) -> Result<Grounds> {
            panic!("{repo} has checks")
        }
    }

    #[tokio::test]
    async fn reach_is_read_again_right_before_each_merge() {
        let (_directory, mut ledger) = ledger();
        let new = |number| NewPull { reach: Step::Qa, ..NewPull::new(pull(number), None) };
        let work = ledger.register("Label", &[new(1), new(2)], 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        let ledger = Mutex::new(ledger);
        let source = Slow { ledger: &ledger, merges: Mutex::default() };
        let (failing, _keep) = watch::channel(false);
        for now in [1, 2, 3] {
            poll(&source, &ledger, None, &|_| Policy::default(), &failing, now).await.unwrap();
            for number in [1, 2] {
                ledger.lock().unwrap().set_ready(session, &pull(number), "a").unwrap();
            }
        }
        assert_eq!(*source.merges.lock().unwrap(), [1]);
    }

    /// A question of the agent without choices.
    fn plain(pull_key: Option<PullKey>) -> NewQuestion {
        NewQuestion {
            kind: QuestionKind::Question,
            pull: pull_key,
            title: "Order?".into(),
            effect: String::new(),
            background: "b".into(),
            advice: String::new(),
            prompts: vec![crate::questions::Prompt { text: "Order?".into(), choices: vec![], is_multiple: false }],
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

    fn text(ledger: &Mutex<Ledger>, id: i64, choices: Vec<String>, text: &str) {
        let answer = Answer::Prompts(vec![PromptAnswer { choices, text: text.into() }]);
        ledger.lock().unwrap().answer(id, &answer, 6).unwrap().unwrap();
    }

    /// The agent reads first and changes the code afterwards.
    #[tokio::test]
    async fn answer_takes_the_ready_commit_back() {
        for about in [Some(pull(1)), None] {
            let server = server(true, true);
            let (_directory, ledger, session) = ready(&server, Step::Qa).await;
            let id = ledger.lock().unwrap().ask(1, &plain(about), None, 2).unwrap().unwrap();
            text(&ledger, id, vec![], "Fix the order first");
            // It does not know the answer yet.
            assert!(ledger.lock().unwrap().set_ready(session, &pull(1), "a").is_err());
            received(&ledger, session);
            for seconds in [26, 51] {
                look(&server, &ledger, seconds).await;
            }
            assert_eq!(merges(&server), 0);
            ledger.lock().unwrap().set_ready(session, &pull(1), "a").unwrap();
            look(&server, &ledger, 76).await;
            assert_eq!(merges(&server), 1);
        }
    }

    #[tokio::test]
    async fn green_pull_is_up_to_the_agent_at_every_reach() {
        let server = server(true, true);
        let (_directory, mut ledger) = ledger();
        let work = ledger.register("Label", &[NewPull::new(pull(1), None)], 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        let ledger = Mutex::new(ledger);
        for seconds in [1, 26] {
            look(&server, &ledger, seconds).await;
        }
        assert_eq!(received(&ledger, session), [DeliveryKind::CiPassed]);
        let hour = 3_700_000;
        ledger.lock().unwrap().wake_due(hour).unwrap();
        assert_eq!(received(&ledger, session), [DeliveryKind::Resume]);
        ledger.lock().unwrap().set_wake(session, &pull(1), 9 * hour).unwrap();
        ledger.lock().unwrap().wake_due(5 * hour).unwrap();
        assert_eq!(received(&ledger, session), []);
    }

    #[tokio::test]
    async fn blocked_merge_goes_back_to_the_agent_after_an_hour() {
        type Edit = fn(&mut PullStatus);
        let edits: [(&str, Edit); 4] = [
            ("behind", |status| status.merge_state = "BEHIND".into()),
            ("no checks", |status| status.checks.clear()),
            ("changes requested", |status| status.review = Some("CHANGES_REQUESTED".into())),
            ("waiting for a review", |status| status.review = Some("REVIEW_REQUIRED".into())),
        ];
        for (name, edit) in edits {
            let server = server(true, true);
            let (_directory, ledger, session) = ready(&server, Step::Qa).await;
            edit(&mut server.now.lock().unwrap());
            look(&server, &ledger, 26).await;
            received(&ledger, session);
            ledger.lock().unwrap().wake_due(100_000).unwrap();
            assert_eq!(received(&ledger, session), [], "{name}");
            ledger.lock().unwrap().wake_due(4_000_000).unwrap();
            let is_told = received(&ledger, session) == [DeliveryKind::Resume];
            assert_eq!(is_told, name != "waiting for a review", "{name}");
        }
    }

    /// It cannot end before its agent called it ready.
    #[tokio::test]
    async fn unready_pull_that_the_settings_stop_goes_back_to_the_agent() {
        let server = server(true, true);
        let (_directory, ledger, session) = ready(&server, Step::Pull).await;
        ledger.lock().unwrap().set_last(&pull(1), &crate::last_step::LastStep::of_repository(Step::Pull)).unwrap();
        ledger.lock().unwrap().take_ready(session, &pull(1)).unwrap();
        received(&ledger, session);
        ledger.lock().unwrap().wake_due(4_000_000).unwrap();
        assert_eq!((left(&ledger), received(&ledger, session)), (None, vec![DeliveryKind::Resume]));
        ledger.lock().unwrap().set_ready(session, &pull(1), "a").unwrap();
        ledger.lock().unwrap().wake_due(9_000_000).unwrap();
        assert_eq!((left(&ledger), received(&ledger, session)), (Some(vec![Left::Merge]), vec![]));
    }

    /// Ends the work while GitHub answers.
    struct Late<'a>(Server, &'a Mutex<Ledger>);

    impl Comments for Late<'_> {
        async fn conversation(&self, subject: &PullKey, _: i64) -> Result<Conversation> {
            bail!("nothing reads the comments of {subject}")
        }
    }

    impl PullSource for Late<'_> {
        async fn status(&self, pulls: &[PullKey]) -> Result<Vec<(PullKey, PullStatus)>> {
            self.1.lock().unwrap().close_work(1, 5).unwrap().unwrap();
            self.0.status(pulls).await
        }
    }

    impl Merging for Late<'_> {
        async fn merge(&self, pull: &PullKey, head: &str, method: &str) -> Result<()> {
            self.0.merge(pull, head, method).await
        }

        async fn grounds(&self, repo: &str, head: &str) -> Result<Grounds> {
            self.0.grounds(repo, head).await
        }
    }

    #[tokio::test]
    async fn end_during_a_poll_leaves_no_merge_and_no_question() {
        let server = server(true, true);
        let (_directory, ledger, _) = ready(&server, Step::Qa).await;
        let late = Late(server, &ledger);
        let (failing, _keep) = watch::channel(false);
        poll(&late, &ledger, None, &|_| Policy::default(), &failing, 2_000).await.unwrap();
        assert_eq!(merges(&late.0), 0);
        look(&late.0, &ledger, 3).await;
        assert_eq!((merges(&late.0), open_questions(&ledger)), (0, vec![]));
    }

    /// A machine without Slack, on which hanabotti reads the comments itself.
    struct Machine {
        server: Server,
        store: Mutex<Store>,
        config: Config,
        ledger: Mutex<Ledger>,
        session: i64,
        failing: watch::Sender<bool>,
        _directory: tempfile::TempDir,
    }

    impl Machine {
        /// With one registered pull request that is not read yet. It last changed an hour ago.
        fn new() -> Machine {
            let (directory, mut ledger) = ledger();
            let new = NewPull { reach: Step::Qa, ..NewPull::new(pull(1), None) };
            let work = ledger.register("Label", &[new], 1).unwrap();
            let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
            let store = Store::open(&directory.path().join("data/test.db")).unwrap();
            let config = Config { slack: None, ..crate::config::tests::config() };
            let server = server(true, true);
            server.now.lock().unwrap().updated_at = format_time(now() - 3_600_000);
            let (failing, _) = watch::channel(false);
            let (store, ledger) = (Mutex::new(store), Mutex::new(ledger));
            Machine { server, store, config, ledger, session, failing, _directory: directory }
        }

        /// Polls this many milliseconds after `NOW`.
        async fn poll(&self, later: i64) {
            let direct = Direct { store: &self.store, config: &self.config };
            let policy = |_: &str| Policy::default();
            poll(&self.server, &self.ledger, Some(&direct), &policy, &self.failing, now() + later).await.unwrap();
        }

        /// The agent has seen the checks pass, so that only its word is missing before the next poll merges.
        async fn ready() -> Machine {
            let machine = Machine::new();
            machine.poll(0).await;
            machine.call_ready();
            machine
        }

        fn call_ready(&self) {
            self.ledger.lock().unwrap().set_ready(self.session, &pull(1), "a").unwrap();
        }

        /// Somebody else writes, which changes the pull request at that time.
        fn write(&self, id: u64, author: &str, at: i64) {
            let mut said = self.server.said.lock().unwrap();
            let new = Remark { at_ms: at, ..remark(Written::Comment, id, author, "Please look") };
            said.get_or_insert_default().push(new);
            self.server.now.lock().unwrap().updated_at = format_time(at);
        }

        /// What the agent gets now, apart from the news that the checks passed.
        fn inbox(&self) -> Vec<DeliveryKind> {
            let inbox = self.ledger.lock().unwrap().read_inbox(self.session, now()).unwrap();
            inbox.iter().map(|one| one.kind).filter(|kind| *kind != DeliveryKind::CiPassed).collect()
        }

        fn readings(&self) -> usize {
            self.server.asked.lock().unwrap().len()
        }

        fn items(&self) -> Vec<(String, Level)> {
            let items = self.store.lock().unwrap().items(false).unwrap();
            items.into_iter().map(|item| (item.key, item.level)).collect()
        }
    }

    #[tokio::test]
    async fn a_comment_stops_the_merge_of_the_poll_that_would_have_merged() {
        let quiet = Machine::ready().await;
        quiet.poll(25_000).await;
        assert_eq!(merges(&quiet.server), 1);

        let machine = Machine::ready().await;
        machine.inbox();
        machine.write(1, "hanako", now() + 10_000);
        machine.poll(25_000).await;
        assert_eq!(merges(&machine.server), 0);
        assert_eq!(machine.inbox(), [DeliveryKind::Event]);
        assert_eq!(machine.items(), [("github:acme/app#1".to_string(), Level::Attention)]);
        // It waits until the agent says again that it is ready.
        machine.poll(50_000).await;
        assert_eq!((merges(&machine.server), machine.inbox()), (0, vec![]));
        machine.call_ready();
        machine.poll(75_000).await;
        assert_eq!(merges(&machine.server), 1);
    }

    #[tokio::test]
    async fn a_comment_of_a_stranger_stops_no_merge_and_wakes_nobody() {
        let machine = Machine::ready().await;
        machine.inbox();
        machine.write(1, "stranger", now() + 10_000);
        machine.server.said.lock().unwrap().as_mut().unwrap()[0].standing = Some(Standing::Outsider);
        machine.poll(25_000).await;
        assert_eq!((merges(&machine.server), machine.inbox()), (1, vec![]));
        assert_eq!(machine.items(), [("github:acme/app#1".to_string(), Level::Attention)]);
    }

    #[tokio::test]
    async fn comments_that_cannot_be_read_stop_the_merge_but_not_the_news_of_ci() {
        let machine = Machine::ready().await;
        machine.inbox();
        *machine.server.said.lock().unwrap() = None;
        machine.server.now.lock().unwrap().updated_at = format_time(now() + 10_000);
        machine.poll(25_000).await;
        assert_eq!((merges(&machine.server), *machine.failing.borrow()), (0, true));
        *machine.server.said.lock().unwrap() = Some(vec![]);
        machine.poll(50_000).await;
        assert_eq!((merges(&machine.server), *machine.failing.borrow()), (1, false));

        let failed = Machine::new();
        *failed.server.said.lock().unwrap() = None;
        failed.server.now.lock().unwrap().checks = status("a", &[("unit", Failed)]).checks;
        failed.poll(0).await;
        assert_eq!(failed.inbox(), [DeliveryKind::CiFailed]);
    }

    #[tokio::test]
    async fn only_a_pull_that_changed_is_read_and_nothing_arrives_twice() {
        let machine = Machine::new();
        machine.write(1, "hanako", now() - 60_000);
        machine.poll(0).await;
        assert_eq!((machine.readings(), machine.inbox()), (1, vec![DeliveryKind::Event]));
        machine.poll(25_000).await;
        assert_eq!((machine.readings(), machine.inbox()), (1, vec![]));
        // The newest comment is read again with the next one.
        machine.write(2, "taro", now() + 30_000);
        machine.poll(50_000).await;
        assert_eq!((machine.readings(), machine.inbox()), (2, vec![DeliveryKind::Event]));
        let asked = machine.server.asked.lock().unwrap().clone();
        assert_eq!(asked, [now() - FIRST_LOOK_MS, now() - 60_000]);
    }

    /// The time of the last change counts whole seconds.
    #[tokio::test]
    async fn a_second_comment_of_the_same_second_arrives() {
        let machine = Machine::new();
        let second = parse_time(NOW).unwrap();
        machine.write(1, "hanako", second);
        machine.poll(1_000).await;
        assert_eq!(machine.inbox(), [DeliveryKind::Event]);
        machine.write(2, "taro", second);
        machine.poll(26_000).await;
        assert_eq!(machine.inbox(), [DeliveryKind::Event]);
        machine.poll(51_000).await;
        assert_eq!((machine.readings(), machine.inbox()), (2, vec![]));
    }

    #[tokio::test]
    async fn a_comment_recorded_before_the_registration_still_reaches_the_agent() {
        let machine = Machine::new();
        machine.write(1, "hanako", now() - 60_000);
        let conversation = machine.server.conversation(&pull(1), 0).await.unwrap();
        let event = events(&conversation, &machine.config).remove(0);
        machine.store.lock().unwrap().apply(&Action::Record(event), 1).unwrap();
        // The router has been there, and had nobody to give it to.
        machine.ledger.lock().unwrap().route(&machine.config, 1).unwrap();
        machine.poll(0).await;
        assert_eq!(machine.inbox(), [DeliveryKind::Event]);
    }

    #[tokio::test]
    async fn bots_stay_in_the_inbox_unless_they_review() {
        let mut machine = Machine::ready().await;
        machine.config.ai_reviewers = vec!["coderabbitai[bot]".into()];
        machine.inbox();
        machine.write(1, "deploy[bot]", now() + 10_000);
        machine.poll(25_000).await;
        assert_eq!((merges(&machine.server), machine.inbox()), (1, vec![]));
        assert_eq!(machine.items(), [("github:acme/app#1".to_string(), Level::Info)]);

        let mut reviewed = Machine::ready().await;
        reviewed.config.ai_reviewers = vec!["coderabbitai[bot]".into()];
        reviewed.inbox();
        reviewed.write(1, "coderabbitai[bot]", now() + 10_000);
        reviewed.poll(25_000).await;
        assert_eq!((merges(&reviewed.server), reviewed.inbox()), (0, vec![DeliveryKind::Event]));
    }

    #[tokio::test]
    async fn an_unknown_time_of_the_last_change_stops_the_merge() {
        let machine = Machine::ready().await;
        machine.server.now.lock().unwrap().updated_at = String::new();
        machine.poll(25_000).await;
        assert_eq!((merges(&machine.server), *machine.failing.borrow()), (0, true));
    }
}
