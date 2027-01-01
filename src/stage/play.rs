//! Plays the agents. It reads the inbox of each one and answers through the same functions as the commands of a real
//! agent, so the pages show nothing that could not happen.
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use serde_json::json;
use tokio::sync::watch;

use super::outside::{self, Github, Slack};
use super::story;
use crate::build::StartedBuild;
use crate::config::Config;
use crate::delivery::{NewPull, Policy, Step, StepResult};
use crate::feedback::{Direct, format_time};
use crate::follow;
use crate::ledger::{Delivery, DeliveryKind, Ledger, PullCard, PullKey, PullState, WorkCard};
use crate::monitor;
use crate::outbox;
use crate::projects::{TaskState, WorkKind};
use crate::replies::NewReply;
use crate::store::Store;

/// Long enough to see that somebody works on it, and short enough to film. Always the same.
pub(super) const SECOND: i64 = 1_000;
const TURN: i64 = 3 * SECOND;
const THINKING: i64 = 6 * SECOND;
const CI: i64 = 6 * SECOND;
const MERGE: i64 = 3 * SECOND;
const CHECK: i64 = 6 * SECOND;
/// Long enough to read the review before the agent has answered it.
const REPAIR: i64 = 10 * SECOND;
/// From the request for another review to the approval.
const REVIEW: i64 = 12 * SECOND;
/// The limit of a real service would stop the tasks of the works beside the main one.
pub(super) const PARALLEL_TASKS: usize = 8;
/// The state settles after a few looks. A story that never does is broken.
const LOOKS: usize = 50;

type Act = Box<dyn FnOnce(&mut Play, i64) -> Result<()> + Send>;

struct Later {
    at: i64,
    /// Nothing happens any more once the user has ended it. None for what GitHub does.
    work: Option<i64>,
    act: Act,
}

pub(super) struct Play {
    ledger: Arc<Mutex<Ledger>>,
    pub(super) store: Arc<Mutex<Store>>,
    config: Config,
    pub(super) github: Github,
    pub(super) slack: Slack,
    /// What the pull requests change. Nothing reads it from GitHub.
    later: Vec<Later>,
    /// The sessions whose turn has not ended.
    busy: HashSet<i64>,
    /// The sessions whose tab was closed.
    pub(super) closed_tabs: HashSet<i64>,
    pub(super) cast: story::Cast,
    /// The pull requests as of the last look.
    seen: Vec<PullCard>,
    /// The agents that look something up in the background, so their turn goes on when they have answered other things.
    looking_up: HashSet<i64>,
    is_moving: bool,
    pub(super) failures: Vec<String>,
}

impl Play {
    pub(super) fn new(ledger: Arc<Mutex<Ledger>>, store: Arc<Mutex<Store>>) -> Play {
        Play {
            ledger,
            store,
            config: outside::config(),
            github: Github::default(),
            slack: Slack::default(),
            later: vec![],
            busy: HashSet::new(),
            closed_tabs: HashSet::new(),
            cast: story::Cast::default(),
            seen: vec![],
            looking_up: HashSet::new(),
            is_moving: true,
            failures: vec![],
        }
    }

    /// After a change that only GitHub knows of.
    pub(super) fn look_again(&mut self) {
        self.is_moving = true;
    }

    pub(super) fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().expect("no panics while locked")
    }

    pub(super) fn later(
        &mut self,
        work: i64,
        at: i64,
        act: impl FnOnce(&mut Play, i64) -> Result<()> + Send + 'static,
    ) {
        self.later.push(Later { at, work: Some(work), act: Box::new(act) });
    }

    fn later_outside(&mut self, at: i64, act: impl FnOnce(&Github) + Send + 'static) {
        let act = Box::new(move |play: &mut Play, _| {
            act(&play.github);
            Ok(())
        });
        self.later.push(Later { at, work: None, act });
    }

    /// Goes through everything that happens until then, each at its time.
    pub(super) async fn advance(&mut self, until: i64) -> Result<()> {
        while let Some(at) = self.due().map(|at| self.later[at].at).filter(|at| *at < until).min() {
            self.step(at).await?;
        }
        self.step(until).await
    }

    pub(super) async fn step(&mut self, now: i64) -> Result<()> {
        self.slack.now.store(now, Ordering::SeqCst);
        for _ in 0..LOOKS {
            self.close_tabs()?;
            self.act(now)?;
            self.hear(now)?;
            outbox::send_all(&self.slack, &self.ledger).await?;
            let pulls = self.pulls()?;
            if !std::mem::take(&mut self.is_moving) && pulls == self.seen {
                return Ok(());
            }
            self.seen = pulls;
            // Only then, because each look writes, and each write makes the page load again.
            let failing = watch::Sender::new(false);
            let direct = Direct { store: &self.store, config: &self.config };
            monitor::poll(&self.github, &self.ledger, Some(&direct), &|_| Policy::default(), &failing, now).await?;
            for pull in self.github.take_merging() {
                self.later_outside(now + MERGE, move |github| github.finish_merge(&pull));
            }
        }
        anyhow::bail!("the story does not settle")
    }

    /// `checked_at` changes with every look.
    fn pulls(&self) -> Result<Vec<PullCard>> {
        let pulls = self.board()?.into_iter().flat_map(|work| work.pulls);
        Ok(pulls.map(|pull| PullCard { checked_at: None, ..pull }).collect())
    }

    pub(super) fn board(&self) -> Result<Vec<WorkCard>> {
        self.ledger().board()
    }

    pub(super) fn card(&self, pull: &PullKey) -> Result<Option<PullCard>> {
        let mut pulls = self.board()?.into_iter().flat_map(|work| work.pulls);
        Ok(pulls.find(|card| card.repo == pull.repo && card.number == pull.number))
    }

    pub(super) fn session(&self, work: i64) -> Result<i64> {
        let sessions = self.ledger().sessions()?;
        sessions.iter().find(|one| one.work == work).map(|one| one.id).with_context(|| format!("no agent on {work}"))
    }

    fn close_tabs(&mut self) -> Result<()> {
        let mut ledger = self.ledger();
        for (session, _) in ledger.tabs_to_close()? {
            ledger.note_closed_tab(session, true)?;
        }
        Ok(())
    }

    /// The same thing may go wrong at every look.
    pub(super) fn note_failure(&mut self, error: &anyhow::Error) {
        let failure = format!("{error:#}");
        if self.failures.last() != Some(&failure) {
            eprintln!("stage: {failure}");
            self.failures.push(failure);
        }
    }

    fn act(&mut self, now: i64) -> Result<()> {
        // The agents of a work that the user has ended are gone, and it may come back with new ones.
        if !self.later.is_empty() {
            let works: Vec<i64> = self.board()?.iter().map(|card| card.id).collect();
            self.later.retain(|later| later.work.is_none_or(|work| works.contains(&work)));
        }
        loop {
            let next = self.due().filter(|&at| self.later[at].at <= now).min_by_key(|&at| self.later[at].at);
            let Some(next) = next else { break };
            let Later { act, .. } = self.later.remove(next);
            self.is_moving = true;
            if let Err(error) = act(self, now) {
                self.note_failure(&error);
            }
        }
        Ok(())
    }

    /// What may happen now. No agent does anything while the user has stopped everything, and the world outside does.
    fn due(&self) -> impl Iterator<Item = usize> + '_ {
        let is_stopped = self.ledger().is_stopped();
        (0..self.later.len()).filter(move |&at| !is_stopped || self.later[at].work.is_none())
    }

    fn hear(&mut self, now: i64) -> Result<()> {
        if self.ledger().is_stopped() {
            return self.stop_agents(now);
        }
        let sessions = self.ledger().sessions()?;
        self.busy.retain(|id| sessions.iter().any(|session| session.id == *id));
        for session in sessions {
            if self.busy.contains(&session.id) || self.ledger().unread(session.id)?.is_none() {
                continue;
            }
            self.is_moving = true;
            self.busy.insert(session.id);
            if self.closed_tabs.remove(&session.id) {
                self.ledger().restart_session(session.id, now)?;
                self.later(session.work, now + TURN, move |play, _| {
                    play.busy.remove(&session.id);
                    play.open_tab(session.id)
                });
                continue;
            }
            if session.block.is_none() {
                self.open_tab(session.id)?;
            }
            let news = {
                let mut ledger = self.ledger();
                ledger.stop_waiting(session.id)?;
                ledger.read_inbox(session.id, now)?
            };
            let mut end = now + TURN;
            for one in &news {
                match self.react(session.work, session.id, one, now) {
                    Ok(until) => end = end.max(until),
                    Err(error) => self.note_failure(&error),
                }
            }
            self.later(session.work, end, move |play, at| {
                if play.looking_up.contains(&session.id) {
                    play.busy.remove(&session.id);
                    return Ok(());
                }
                play.end_turn(session.id, at)?;
                play.call_ready(session.work, session.id, at)
            });
        }
        Ok(())
    }

    /// The guard refuses the next command of each, and then its turn ends.
    fn stop_agents(&mut self, now: i64) -> Result<()> {
        let mut ledger = self.ledger();
        for (session, _) in ledger.moving_agents()? {
            ledger.cut_off(session)?;
            ledger.hear_of_subagents(session, &json!({ "hook_event_name": "Stop", "background_tasks": [] }), now)?;
            ledger.start_waiting(session, now)?;
        }
        Ok(())
    }

    fn open_tab(&mut self, session: i64) -> Result<()> {
        self.ledger().set_block(session, &format!("block:stage-{session}"), "session:stage")
    }

    fn end_turn(&mut self, session: i64, now: i64) -> Result<()> {
        self.busy.remove(&session);
        let mut ledger = self.ledger();
        ledger.finish_told(session, now)?;
        ledger.finish_news(session, now)?;
        ledger.start_waiting(session, now)?;
        Ok(())
    }

    /// Puts an agent on the work that has nothing to do yet.
    pub(super) fn add_agent(&mut self, work: i64, cwd: &str, now: i64) -> Result<i64> {
        let session = self.ledger().add_session(work, cwd.as_ref(), now)?;
        self.open_tab(session)?;
        self.ledger().read_inbox(session, now)?;
        self.end_turn(session, now)?;
        Ok(session)
    }

    /// Returns when the turn ends.
    fn react(&mut self, work: i64, session: i64, news: &Delivery, now: i64) -> Result<i64> {
        match (news.kind, news.pull.clone(), news.question) {
            (DeliveryKind::Asked, _, Some(question)) => {
                let asked = self.ledger().question(question)?.context("the question is gone")?;
                let marked = asked.messages.last().and_then(|message| message.quote.as_ref());
                let text = story::reply(&asked.content.title, &news.detail, marked.map_or("", |quote| &quote.text));
                self.later(work, now + THINKING, move |play, at| {
                    play.ledger().reply(session, question, text, &[], &[], at)
                });
                return Ok(now + THINKING);
            }
            (DeliveryKind::Answered, _, Some(question)) => story::answered(self, work, question, now)?,
            (DeliveryKind::Told, ..) => {
                let told = self.ledger().told()?.into_iter().find(|told| told.id == news.id);
                if let Some(told) = told.filter(|told| told.is_from_user) {
                    return story::instructed(self, &told, now);
                }
                story::told(self, work, now)?;
            }
            (DeliveryKind::Reply | DeliveryKind::Post, ..) => story::heard(self, work, now)?,
            (DeliveryKind::CiFailed, Some(pull), _) => {
                self.doing(&pull, "失敗したテストの原因を調べています", now)?;
                self.push(work, &pull, "原因を直したので、テストの結果を待っています", now + THINKING);
            }
            // Its turn ends after the push, so that it does not call the old commit ready.
            (DeliveryKind::Event, Some(pull), _) => {
                story::reviewed(self, work, &pull, now + REPAIR, now)?;
                self.later_outside(now + REPAIR + REVIEW, move |github| github.approve(&pull, now + REPAIR + REVIEW));
                return Ok(now + REPAIR);
            }
            (DeliveryKind::Merged, Some(pull), _) => self.check_environment(work, session, &pull, now)?,
            (DeliveryKind::CiPassed | DeliveryKind::Resume, Some(pull), _) => match self.card(&pull)? {
                Some(card) if card.state == PullState::Merged => {
                    self.check_environment(work, session, &pull, now)?;
                }
                // The end of the turn calls it ready.
                _ => {}
            },
            (DeliveryKind::Resume, None, _) => self.start_tasks(work, now)?,
            _ => {}
        }
        Ok(now + TURN)
    }

    /// What nobody foresaw in the script.
    pub(super) fn say(&mut self, work: i64, instruction: i64, text: &'static str, at: i64) {
        self.say_in(work, instruction, None, text, at);
    }

    /// Gives the thread a title too, unless it has one.
    pub(super) fn say_in(
        &mut self,
        work: i64,
        instruction: i64,
        thread_title: Option<&'static str>,
        text: &'static str,
        at: i64,
    ) {
        self.later(work, at, move |play, at| {
            let session = play.session(work)?;
            play.ledger().say(
                session,
                instruction,
                &NewReply { text, panels: &[], documents: &[], question: None, thread_title, range_card: None },
                at,
            )
        });
    }

    /// The agent hears of other things until then, and its turn goes on.
    pub(super) fn look_up(&mut self, work: i64, until: i64) -> Result<()> {
        let session = self.session(work)?;
        self.looking_up.insert(session);
        self.later(work, until, move |play, at| {
            play.looking_up.remove(&session);
            // What it does besides ends the turn otherwise.
            if play.busy.contains(&session) { Ok(()) } else { play.end_turn(session, at) }
        });
        Ok(())
    }

    pub(super) fn doing(&mut self, pull: &PullKey, text: &str, now: i64) -> Result<()> {
        self.ledger().set_doing(pull, text, now)
    }

    /// Says what the newest commit changes.
    fn explain(&mut self, work: i64, pull: &PullKey, now: i64) -> Result<()> {
        let session = self.session(work)?;
        let status = self.github.status_of(pull).context("the pull request is gone")?;
        let is_reviewed = self.cast.is_reviewed;
        let mut ledger = self.ledger();
        let explanation = story::explanation(&mut ledger, work, pull, &status.title, is_reviewed, now)?;
        ledger.explain_pull(session, pull, &status.head, &explanation, now)
    }

    /// Pushes a new commit then, whose checks pass a little later.
    pub(super) fn push(&mut self, work: i64, pull: &PullKey, doing: &'static str, at: i64) {
        let key = pull.clone();
        self.later(work, at, move |play, at| {
            play.cast.round += 1;
            play.github.push(&key, 1 + play.cast.round);
            play.explain(work, &key, at)?;
            play.doing(&key, doing, at)
        });
        let key = pull.clone();
        self.later_outside(at + CI, move |github| github.pass(&key));
    }

    /// The agent looks at all of its pull requests, because a question of the user takes back what it said before.
    fn call_ready(&mut self, work: i64, session: i64, now: i64) -> Result<()> {
        // It has to read the news first, and comes here again after that.
        if self.ledger().unread(session)?.is_some() {
            return Ok(());
        }
        let cards = self.board()?.into_iter().filter(|card| card.id == work).flat_map(|card| card.pulls);
        for card in cards.filter(|card| card.state == PullState::Open) {
            self.call_pull_ready(session, &card, now)?;
        }
        Ok(())
    }

    fn call_pull_ready(&mut self, session: i64, card: &PullCard, now: i64) -> Result<()> {
        let pull = PullKey { repo: card.repo.clone(), number: card.number };
        let status = self.github.status_of(&pull).context("the pull request is gone")?;
        // GitHub may know of a newer commit than the board, whose checks say more.
        if status.state != PullState::Open
            || !status.checks.iter().all(|check| check.state == crate::ledger::CheckState::Passed)
        {
            return Ok(());
        }
        self.ledger().set_ready(session, &pull, &status.head)?;
        let doing =
            if card.reach == Step::Pull { "確かめ終えました" } else { "マージを待っています" };
        if card.doing == doing { Ok(()) } else { self.doing(&pull, doing, now) }
    }

    /// Looks at the next environment if the user lets it go there, and then at the one after it.
    pub(super) fn check_environment(&mut self, work: i64, session: i64, pull: &PullKey, now: i64) -> Result<()> {
        let card = self.card(pull)?.context("the pull request is gone")?;
        let next = card.done.next().filter(|next| *next <= card.reach);
        let Some(step) = next else { return self.doing(pull, "終わりました", now) };
        let place = if step == Step::Qa { "QA" } else { "dev" };
        self.doing(pull, &format!("{place} 環境で確かめています"), now)?;
        let pull = pull.clone();
        self.later(work, now + CHECK, move |play, at| {
            let card = play.card(&pull)?.context("the pull request is gone")?;
            // The user may have taken the reach back, or this ran already.
            if card.done.next() != Some(step) {
                return Ok(());
            }
            if step > card.reach {
                return play.doing(&pull, "終わりました", at);
            }
            let (text, unchecked) = story::result(&pull, step);
            let unchecked = unchecked.map(str::to_string);
            let result = StepResult { step, is_ok: true, is_checked: true, text: text.into(), unchecked, at };
            play.ledger().finish_step(session, &pull, &result)?;
            if step == Step::Qa {
                story::finished(play, &pull, at)?;
            }
            play.check_environment(work, session, &pull, at)
        });
        Ok(())
    }

    /// Starts what the user has just let go on, or what the last agent left.
    pub(super) fn start_tasks(&mut self, work: i64, now: i64) -> Result<()> {
        let Some(card) = self.board()?.into_iter().find(|card| card.id == work) else { return Ok(()) };
        for task in card.about.tasks.iter().filter(|task| {
            let is_ready = !task.is_called && task.waits.is_empty();
            task.state == TaskState::Stopped && is_ready
        }) {
            self.start_task(work, card.about.kind, task.id, now)?;
        }
        Ok(())
    }

    pub(super) fn start_task(&mut self, work: i64, kind: WorkKind, task: i64, now: i64) -> Result<()> {
        if kind != WorkKind::Build {
            return self.ledger().set_task(work, task, TaskState::Running, None, now);
        }
        let session = self.session(work)?;
        let mut ledger = self.ledger();
        ledger.start_task(session, task, PARALLEL_TASKS, now)?;
        let launch = json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "Agent",
            "tool_input": { "description": format!("作業 {task}: 実装") },
            "tool_response": { "agentId": format!("task-{task}"), "isAsync": true },
        });
        ledger.hear_of_subagents(session, &launch, now)
    }

    pub(super) fn finish_task(&mut self, work: i64, task: i64, note: &str, now: i64) -> Result<()> {
        let session = self.session(work)?;
        let mut ledger = self.ledger();
        ledger.set_task(work, task, TaskState::Done, Some(note), now)?;
        let end = json!({ "hook_event_name": "SubagentStop", "agent_id": format!("task-{task}") });
        ledger.hear_of_subagents(session, &end, now)
    }

    /// Opens a pull request of a build.
    pub(super) fn open_pull(&mut self, work: i64, pull: &PullKey, title: &str, tasks: &[i64], now: i64) -> Result<()> {
        let session = self.session(work)?;
        let status = outside::new_pull(pull, title, now);
        self.github.add(pull, status);
        // The build decides how far it goes.
        let new = NewPull { reach: Step::Qa, ..NewPull::new(pull.clone(), None) };
        self.ledger().add_build_pull(session, &new, &format_time(now), &[], tasks)?;
        self.explain(work, pull, now)?;
        self.doing(pull, "テストの結果を待っています", now)
    }

    /// A pull request that went all the way long ago.
    pub(super) fn finish_old_pull(&mut self, work: i64, pull: &PullKey, until: Step, now: i64) -> Result<()> {
        let session = self.session(work)?;
        let open = self.github.status_of(pull).context("the pull request is gone")?;
        self.github.finish_merge(pull);
        let merged = outside::merged(pull, &open);
        let mut ledger = self.ledger();
        ledger.save_status(pull, &open, &[], now)?;
        ledger.save_status(pull, &merged, &[], now)?;
        for step in [Step::Dev, Step::Qa].into_iter().filter(|step| *step <= until) {
            let (text, unchecked) = story::result(pull, step);
            let unchecked = unchecked.map(str::to_string);
            let result = StepResult { step, is_ok: true, is_checked: true, text: text.into(), unchecked, at: now };
            ledger.finish_step(session, pull, &result)?;
        }
        ledger.set_doing(pull, "終わりました", now)
    }

    /// A colleague writes in the thread that the story follows.
    pub(super) async fn write_in_slack(&mut self, text: &str, now: i64) -> Result<()> {
        let sent = self.slack.thread.lock().expect("no panics while locked").clone();
        let thread = sent.context("no thread to answer in")?;
        let message = outside::answer_in(&thread, text, now);
        follow::receive(&self.slack, &self.ledger, &outside::settings(), &message, now).await
    }

    /// The user knows all of it, so that the filming starts without a notice.
    pub(super) fn hush(&mut self, now: i64) -> Result<()> {
        let keys: Vec<String> =
            self.store.lock().expect("no panics while locked").items(false)?.into_iter().map(|item| item.key).collect();
        self.store.lock().expect("no panics while locked").mark_notified(&keys, now)?;
        let mut ledger = self.ledger();
        for (question, _) in ledger.quiet_questions()? {
            ledger.mark_question_notified(question.id, now)?;
        }
        let replies: Vec<i64> = ledger.quiet_replies()?.into_iter().flat_map(|replies| replies.ids).collect();
        ledger.mark_replies_notified(&replies, now)?;
        for unseen in ledger.unseen_replies()? {
            for topic in ledger.topics(unseen.work)? {
                ledger.mark_replies_seen(topic.id, i64::MAX, now)?;
            }
        }
        for StartedBuild { build, .. } in ledger.started_builds()? {
            ledger.mark_start_notified(build)?;
        }
        for (work, _, _) in ledger.finished_works()? {
            ledger.mark_finish_notified(work)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn is_quiet(&self) -> bool {
        self.later.is_empty()
    }
}
