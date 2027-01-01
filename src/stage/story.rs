//! What happens while filming, after `docs/guide/video-scenarios.md`. Every name and text is made up.
use std::collections::VecDeque;

use anyhow::{Context, Result, bail};

use super::outside::{self, CHANNEL, CHANNEL_NAME};
use super::play::{Play, SECOND};
use crate::away::News;
use crate::build::{Message, Told};
use crate::changes::{NewExplanation, Point};
use crate::delivery::{NewPull, Step};
use crate::feedback::format_time;
use crate::ledger::{CheckState, Ledger, PullKey, PullState};
use crate::linear::Ticket;
use crate::outbox::{Draft, Service};
use crate::projects::{NewTask, NoteKind, Phase, Spot, Talk, TaskState, Turn, WorkKind};
use crate::questions::{
    ACTION_DONE, ACTION_REFUSED, Answer, Author, Blocks, BuildPlan, Choice, Depth, NewQuestion, Prompt, PromptAnswer,
    QuestionKind, UserAction, UserActionKind, about_lesson,
};
use crate::reach::{ReachBy, ReachChange};
use crate::store::{Action, Level, NewEvent, Source};
use crate::waits::WaitsFor;

const MINUTE: i64 = 60 * SECOND;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

const NAME: &str = "見積書の一覧を速くする";
const GOAL: &str = "1 万件でも、待たずに開けるようにする";
const PAGE_SIZE: &str = "1 ページに何件ずつ出しますか";
const EMPTY: &str = "1 件も無いときに、何を出しますか";
/// What two answers are for.
const BOTH: &str = "2 件に答えると、実装を始める";
const PAGES: &str = include_str!("pages.html");
/// Longer than what fits beside the question. The user opens it in a tab.
const AHEAD: &str = include_str!("ahead.html");
const COUNT: &str = include_str!("count.html");
const FOLDER: &str = "/acme/quotes";
const TASKS: [(&str, &str, &str); 4] = [
    ("一覧をページに分ける", "DEMO-12", "src/list"),
    ("担当者で絞り込む", "DEMO-13", "src/filter"),
    ("1 件も無いときの文を出す", "DEMO-14", "src/empty"),
    ("キーボードでページを移る", "DEMO-15", "src/keys"),
];
const CSV: (&str, &str, &str) = ("CSV に担当者の列を足す", "DEMO-16", "src/csv");
const SEND_TIME: &str = "控えを送る時刻は、毎朝 9 時でよいですか。経理の締めに間に合うかも教えてください。";

fn list() -> PullKey {
    PullKey { repo: "acme/quotes".into(), number: 41 }
}

fn csv() -> PullKey {
    PullKey { number: 42, ..list() }
}

fn mail() -> PullKey {
    PullKey { repo: "acme/notices".into(), number: 18 }
}

/// Where the story of `docs/guide/video-scenarios.md` starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    /// Before the user gives the goal. For the video that shows all of it.
    Whole,
    /// A question comes.
    S1,
    /// The tasks run.
    S2,
    /// A question with a picture waits.
    S3,
    /// The first pull request is at the end of its reach.
    S4,
    /// Something to understand waits.
    S5,
    /// An answer comes after the tab was closed.
    S6,
    /// A text waits for its approval.
    S7,
    /// Three works ask for the same login.
    S8,
    /// Two questions of one project wait.
    S9,
    /// The tasks run, while another project waits for the user. For the picture at the top of the README.
    S10,
    /// Each task has its own pull request, and each is somewhere else. For the picture of the lines in the README.
    S11,
}

impl Scene {
    pub fn parse(name: &str) -> Result<Scene> {
        Ok(match name.to_ascii_uppercase().as_str() {
            "S1" => Scene::S1,
            "S2" => Scene::S2,
            "S3" => Scene::S3,
            "S4" => Scene::S4,
            "S5" => Scene::S5,
            "S6" => Scene::S6,
            "S7" => Scene::S7,
            "S8" => Scene::S8,
            "S9" => Scene::S9,
            "S10" => Scene::S10,
            "S11" => Scene::S11,
            _ => bail!("no scene {name}. The scenes are S1 to S11"),
        })
    }
}

/// What the user of the story has done before the filming starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Beat {
    GiveGoal,
    Answer,
    Gather,
    FailCheck,
    Widen,
}

/// With the minutes since the first one.
const BEATS: [(Beat, i64); 5] =
    [(Beat::GiveGoal, 0), (Beat::Answer, 30), (Beat::Gather, 180), (Beat::FailCheck, 200), (Beat::Widen, 230)];
/// The last one is this long over, so everything that it started has settled.
const SETTLED: i64 = 8 * MINUTE;
/// So long that the user can go on with another thread meanwhile.
const LOOK_UP: i64 = 45 * SECOND;

/// What nobody does in the app. The one who films has it happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cue {
    Ask,
    Gather,
    FailCheck,
    SecondPull,
    PassCheck,
    Review,
    Draft,
    AnswerInSlack,
}

/// Whether a cue fits to what the user has done in the app so far.
enum Moment {
    Now,
    /// What has to happen first.
    Early(&'static str),
    Over,
}

impl Cue {
    pub(super) fn text(self) -> &'static str {
        match self {
            Cue::Ask => "エージェントから質問が届く（通知は 10 秒後）",
            Cue::Gather => "作業が終わり、1 つの PR にまとまる",
            Cue::FailCheck => "CI が失敗し、エージェントが直す",
            Cue::SecondPull => "次の PR ができる",
            Cue::PassCheck => "次の PR の CI が通る",
            Cue::Review => "レビューの指摘が届き、エージェントが直して返信する",
            Cue::Draft => "Slack に送る下書きが届く",
            Cue::AnswerInSlack => "Slack に返信が届く",
        }
    }

    fn moment(self, play: &Play) -> Result<Moment> {
        let is_running = |pull: PullKey| {
            let card = play.card(&pull)?;
            Ok::<_, anyhow::Error>(card.map(|card| card.checks.iter().any(|one| one.state == CheckState::Running)))
        };
        Ok(match self {
            Cue::Ask | Cue::Draft => Moment::Now,
            Cue::Gather if play.cast.tasks.len() < TASKS.len() => Moment::Early("先に、アプリで質問に答える"),
            Cue::Gather => Moment::Now,
            Cue::FailCheck => match is_running(list())? {
                None => Moment::Early("PR ができるまで待つ"),
                Some(true) => Moment::Now,
                Some(false) => Moment::Over,
            },
            Cue::Review => match play.card(&list())?.map(|card| card.state) {
                None => Moment::Early("PR ができるまで待つ"),
                Some(PullState::Open) => Moment::Now,
                Some(_) => Moment::Over,
            },
            Cue::SecondPull => match play.card(&list())? {
                Some(card) if card.state != PullState::Open => Moment::Now,
                _ => Moment::Early("先に、アプリで最初の PR の範囲を広げ、マージされるまで待つ"),
            },
            Cue::PassCheck => match is_running(csv())? {
                None => Moment::Early("PR ができるまで待つ"),
                Some(true) if !play.cast.is_changed => Moment::Now,
                Some(_) => Moment::Over,
            },
            Cue::AnswerInSlack => match *play.slack.thread.lock().expect("no panics while locked") {
                Some(_) => Moment::Now,
                None => Moment::Early("先に、アプリで文面を承認する"),
            },
        })
    }
}

/// Takes the next cue. None when none is left.
pub(super) async fn next(play: &mut Play, now: i64) -> Result<Option<Cue>> {
    while let Some(&cue) = play.cast.cues.front() {
        match cue.moment(play)? {
            Moment::Early(first) => bail!("{first}"),
            Moment::Over => {
                play.cast.cues.pop_front();
            }
            Moment::Now => {
                play.cast.cues.pop_front();
                let main = play.cast.main;
                match cue {
                    Cue::Ask => ask(play, main.context("no project yet")?, now)?,
                    Cue::Gather => gather(play, now)?,
                    Cue::FailCheck => play.github.fail(&list()),
                    Cue::SecondPull => second_pull(play, now)?,
                    Cue::PassCheck => play.github.pass(&csv()),
                    Cue::Review => {
                        play.github.request_changes(&list(), "1 回に返す件数に、上限を決めてください。", now);
                    }
                    Cue::Draft => draft(play, now)?,
                    Cue::AnswerInSlack => {
                        play.write_in_slack("9 時で間に合います。土日は送らないでください。", now).await?;
                    }
                }
                play.look_again();
                return Ok(Some(cue));
            }
        }
    }
    Ok(None)
}

/// Who and what the story is about.
#[derive(Default)]
pub(super) struct Cast {
    concierge: i64,
    main: Option<i64>,
    /// Those of the main project whose answers its agent has not read. The build starts after the last one.
    questions: Vec<i64>,
    build: Option<i64>,
    pub(super) tasks: Vec<i64>,
    /// The project that talks to a colleague, and what it does.
    copies: i64,
    copies_task: i64,
    slow: i64,
    slow_task: i64,
    mail: i64,
    /// The question waits for its cue.
    is_question_held: bool,
    /// Its agent asks two questions at once.
    has_two_questions: bool,
    /// The story shows the other services and a longer document too.
    is_whole: bool,
    /// The first pull request has what the review asked for.
    pub(super) is_reviewed: bool,
    /// The user has changed what the second pull request does.
    is_changed: bool,
    /// Every commit differs from the last one.
    pub(super) round: u32,
    pub(super) cues: VecDeque<Cue>,
}

/// Brings a new database to the point where the scene starts.
pub(super) async fn prepare(play: &mut Play, scene: Scene, now: i64) -> Result<()> {
    add_others(play, scene, now)?;
    let count = match scene {
        Scene::Whole => 0,
        Scene::S1 | Scene::S3 | Scene::S9 => 1,
        Scene::S2 | Scene::S10 | Scene::S11 => 2,
        Scene::S4 => 4,
        Scene::S5 | Scene::S6 | Scene::S7 | Scene::S8 => 5,
    };
    play.cast.is_whole = scene == Scene::Whole;
    play.cast.is_question_held = scene == Scene::S1;
    play.cast.has_two_questions = scene == Scene::S9;
    if let Some((_, last)) = BEATS[..count].last() {
        for (beat, minutes) in &BEATS[..count] {
            let at = now - SETTLED - (last - minutes) * MINUTE;
            play.advance(at).await?;
            take(play, *beat, at)?;
            // Those who hear of it do so at once.
            play.step(at).await?;
        }
    }
    if scene == Scene::S11 {
        spread(play, now).await?;
    }
    play.advance(now - MINUTE).await?;
    let first = [Cue::Gather, Cue::FailCheck, Cue::SecondPull, Cue::PassCheck];
    let later = |count: usize| first[count..].iter().copied();
    play.cast.cues = match scene {
        Scene::Whole => {
            [Cue::Gather, Cue::Review, Cue::Draft, Cue::AnswerInSlack, Cue::SecondPull, Cue::PassCheck].into()
        }
        Scene::S2 | Scene::S3 | Scene::S9 | Scene::S10 => later(0).collect(),
        Scene::S1 => std::iter::once(Cue::Ask).chain(later(0)).collect(),
        Scene::S4 | Scene::S5 => later(2).collect(),
        Scene::S6 | Scene::S7 => [Cue::AnswerInSlack].into(),
        Scene::S8 | Scene::S11 => [].into(),
    };
    match scene {
        Scene::S6 => await_answer(play, now)?,
        Scene::S7 | Scene::S10 => draft(play, now - 4 * MINUTE)?,
        Scene::S8 => ask_for_login(play, now)?,
        _ => {}
    }
    play.advance(now).await?;
    play.hush(now)
}

fn take(play: &mut Play, beat: Beat, now: i64) -> Result<()> {
    match beat {
        Beat::GiveGoal => {
            let text = "見積書の一覧が、件数が増えると遅いです。1 万件でも待たずに開けるようにしてください。";
            let sent = play.ledger().instruct(play.cast.concierge, text, &[], "goal", now)?;
            sent.map_err(|_| anyhow::anyhow!("the goal was refused"))?;
        }
        Beat::Answer => {
            let answer = PromptAnswer { choices: vec!["100 件".into()], text: String::new() };
            let question = *play.cast.questions.first().context("nobody has asked")?;
            let answered = play.ledger().answer(question, &Answer::Prompts(vec![answer]), now)?;
            answered.map_err(|_| anyhow::anyhow!("the answer was refused"))?;
        }
        Beat::Gather => gather(play, now)?,
        Beat::FailCheck => play.github.fail(&list()),
        Beat::Widen => {
            let build = play.cast.build.context("no build yet")?;
            let mut ledger = play.ledger();
            ledger
                .set_reaches(
                    &[ReachChange { pull: list(), reach: Some(Step::Qa), by: ReachBy::Work, is_shared: false }],
                    now,
                )?
                .map_err(|_| anyhow::anyhow!("the reach was refused"))?;
            ledger.set_build_reach(build, Step::Qa)?;
        }
    }
    play.look_again();
    Ok(())
}

fn ticket(play: &mut Play, work: i64, key: &str, title: &str, state: (&str, &str), now: i64) -> Result<()> {
    move_ticket(play, key, title, state, now)?;
    play.ledger().link_ticket(work, key)
}

fn move_ticket(play: &mut Play, key: &str, title: &str, state: (&str, &str), now: i64) -> Result<()> {
    let ticket = Ticket {
        key: key.into(),
        title: title.into(),
        state: state.0.into(),
        state_type: state.1.into(),
        assignee: Some("見本 太郎".into()),
        parent: None,
        url: format!("https://linear.app/{}/issue/{key}", super::WORKSPACE),
        state_progress: 500,
        parent_title: None,
        updated_at: format_time(now),
    };
    play.ledger().save_ticket(&ticket)
}

const DONE: (&str, &str) = ("Done", "completed");
const IN_PROGRESS: (&str, &str) = ("In Progress", "started");
const IN_REVIEW: (&str, &str) = ("In Review", "started");
const TODO: (&str, &str) = ("Todo", "unstarted");

fn task(title: &str, state: TaskState, ticket: Option<&str>, path: Option<&str>) -> NewTask {
    NewTask {
        title: title.into(),
        state,
        tickets: ticket.into_iter().map(str::to_string).collect(),
        paths: Some(path.into_iter().map(str::to_string).collect()),
        ..NewTask::default()
    }
}

/// The works around the main one, so that no page is empty.
fn add_others(play: &mut Play, scene: Scene, now: i64) -> Result<()> {
    let concierge = play.ledger().start_concierge(now - 9 * DAY)?;
    play.cast.concierge = concierge;
    play.add_agent(concierge, "/acme", now - 9 * DAY)?;

    let start = now - 6 * DAY;
    let history = play.ledger().add_project(
        "操作の履歴を残す",
        "だれが、いつ、何を変えたかを、後から見られるようにする",
        &[],
        Author::User,
        start,
    )?;
    play.add_agent(history, FOLDER, start)?;
    // When each begins and is over, in minutes before now. The time chart has room for about eight hours, and it
    // leaves out the days before. So all of it is recent, whatever the time of the filming.
    let titles = [
        ("変更を記録する", "DEMO-3", 420, 270),
        ("履歴の画面を作る", "DEMO-4", 390, 210),
        ("履歴を探せるようにする", "DEMO-5", 240, 150),
    ];
    for (title, key, ..) in titles {
        ticket(play, history, key, title, DONE, start)?;
    }
    let plan = BuildPlan { cwd: FOLDER.into() };
    let build = play.ledger().start_unasked_build(history, &plan, "記録は 1 年残す", start + HOUR)?;
    play.ledger().set_build_reach(build, Step::Pull)?;
    let session = play.session(build)?;
    {
        let mut ledger = play.ledger();
        ledger.set_block(session, "block:stage-history", "session:stage")?;
        ledger.read_inbox(session, start + HOUR)?;
        ledger.finish_told(session, start + HOUR)?;
        ledger.start_waiting(session, start + HOUR)?;
        ledger.set_build_reach(build, Step::Qa)?;
    }
    for (number, (title, key, begun, over)) in (31..).zip(titles) {
        let (begun, over) = (now - begun * MINUTE, now - over * MINUTE);
        let id = play.ledger().add_task(build, &task(title, TaskState::Stopped, Some(key), Some(key)), begun)?;
        play.start_task(build, WorkKind::Build, id, begun)?;
        if key == "DEMO-4" {
            wait_for_user(play, build, id, begun + 45 * MINUTE, over - 45 * MINUTE)?;
        }
        play.finish_task(build, id, "動きを確かめ、PR に入れた", over)?;
        let pull = PullKey { number, ..list() };
        play.open_pull(build, &pull, title, &[id], over)?;
        play.finish_old_pull(build, &pull, Step::Qa, over + HOUR)?;
    }
    play.ledger().set_phase(history, Phase::Qa)?;
    let changed = "だれが、いつ、何を変えたかを、履歴の画面で見て、探せるようになった";
    tell_news(play, history, changed, "", false, now - 90 * MINUTE)?;
    note(
        play,
        history,
        "履歴は 1 年残し、過ぎたものは夜の間に消す",
        "一覧が重くならず、監査の決まりにも足りる",
        start,
    )?;
    let lesson = about_lesson(
        Depth::Skim,
        "履歴は、変えた人の名前をその時のまま残す".into(),
        "名前を後から変えても、履歴には変えた時点の名前が出ます。だれが変えたかは、番号で見分けています。".into(),
        "名前を変えた人の履歴を探すときに、知らないと見つけられない".into(),
    );
    let lesson = play.ledger().ask_with(build, &lesson, &[], now - 2 * DAY)?;
    play.ledger().mark_lesson_read(lesson, now - DAY)?;

    let start = now - 2 * DAY;
    let copies = play.ledger().add_project(
        "請求書の控えを自動で送る",
        "月末に手で送っている控えを、自動で届くようにする",
        &[],
        Author::User,
        start,
    )?;
    play.cast.copies = copies;
    play.add_agent(copies, "/acme/invoices", start)?;
    ticket(play, copies, "DEMO-21", "控えを送る時刻を決める", IN_PROGRESS, start)?;
    ticket(play, copies, "DEMO-22", "控えを自動で送る", TODO, start)?;
    note(play, copies, "控えは PDF で送る", "受け取った人が、そのまま保管できる", start + HOUR)?;
    play.ledger().add_task(copies, &task("いまの送り方を調べる", TaskState::Done, None, None), start + HOUR)?;
    let wait = NewTask {
        note: "請求の担当に確かめる".into(),
        waits_for: vec![WaitsFor::Other("請求の担当への確認".into())],
        ..task("控えを送る時刻を決める", TaskState::Stopped, Some("DEMO-21"), None)
    };
    let waiting = play.ledger().add_task(copies, &wait, start + 2 * HOUR)?;
    play.cast.copies_task = waiting;
    let changed = "控えの送り方が PDF に決まり、残りは送る時刻だけになった";
    tell_news(play, copies, changed, "送る時刻を、請求の担当に確かめる", false, start + 2 * HOUR)?;

    let start = now - 7 * HOUR;
    let new = NewPull { reach: Step::Qa, ..NewPull::new(mail(), None) };
    let status = outside::new_pull(&mail(), "通知メールの文言を直す", start);
    play.github.add(&mail(), status);
    let mail_work = play.ledger().register("通知メールの文言を直す", &[new], start)?;
    play.cast.mail = mail_work;
    play.add_agent(mail_work, "/acme/notices", start)?;
    let until = if scene == Scene::S8 { Step::Merge } else { Step::Qa };
    play.finish_old_pull(mail_work, &mail(), until, start + HOUR)?;
    tell_news(play, mail_work, "通知メールの書き方が、ほかのお知らせとそろった", "", false, start + HOUR)?;

    let start = now - 3 * HOUR;
    let slow = play.ledger().add_build(
        "読み込みの遅い画面を調べる",
        "どの画面が、なぜ遅いかを表にする",
        &[],
        Step::Pull,
        Author::User,
        start,
    )?;
    play.cast.slow = slow;
    play.add_agent(slow, "/acme/measure", start)?;
    let measure = NewTask {
        note: "5 つの画面のうち 3 つを測り終えた".into(),
        ..task("画面ごとの待ち時間を測る", TaskState::Stopped, None, None)
    };
    let measuring = play.ledger().add_task(slow, &measure, start)?;
    play.cast.slow_task = measuring;
    play.start_task(slow, WorkKind::Build, play.cast.slow_task, start + MINUTE)?;
    add_usage(play, now)?;
    add_items(play, now)
}

fn add_usage(play: &mut Play, now: i64) -> Result<()> {
    let ledger = play.ledger();
    for one in ledger.sessions()? {
        ledger.make_up_usage(one.id, "claude-opus-5-6", 1 + one.work * 5 % 7, now)?;
    }
    ledger.make_up_limits(now, 41)
}

/// The list of news. Nothing in it needs the user.
fn add_items(play: &mut Play, now: i64) -> Result<()> {
    let items = [
        (Source::Slack, "請求", "青木", "先月の控えは、すべて届いていました", 50 * MINUTE),
        (Source::Github, "acme/quotes#33", "森", "履歴の画面、見やすくなりました", 5 * HOUR),
        (Source::Linear, "DEMO-22", "青木", "優先度を上げました", 26 * HOUR),
    ];
    let mut store = play.store.lock().expect("no panics while locked");
    for (source, title, actor, summary, age) in items {
        let event = NewEvent {
            source_id: format!("stage:{title}"),
            item_key: format!("stage:{title}"),
            source,
            level: Level::Info,
            kind: "comment".into(),
            actor: actor.into(),
            title: title.into(),
            summary: summary.into(),
            text: summary.into(),
            target: "https://example.com/".into(),
            occurred_at: now - age,
            unclassified: false,
            standing: None,
            title_standing: None,
        };
        store.apply(&Action::Record(event), now)?;
    }
    Ok(())
}

/// The task stood still until the user had answered.
fn wait_for_user(play: &mut Play, build: i64, task: i64, from: i64, to: i64) -> Result<()> {
    const ORDER: &str = "履歴を、どの順で並べますか";
    let choice = |label: &str, detail: &str| Choice { label: label.into(), detail: detail.into() };
    let question = NewQuestion {
        background: "1 日に何百件も増えるので、探しているものが先に見える順にします。".into(),
        effect: "答えると、履歴の画面の実装を続ける".into(),
        advice: "新しい順をおすすめします。直前の変更を確かめる人が多いためです。".into(),
        prompts: vec![Prompt {
            text: ORDER.into(),
            choices: vec![
                choice("新しい順", "おすすめ。直前の変更がいちばん上に出る"),
                choice("変えた人ごと", "だれが何を変えたかを追いやすい"),
            ],
            is_multiple: false,
        }],
        blocks: Some(Blocks { text: "履歴の画面".into(), tasks: vec![task] }),
        ..question(ORDER)
    };
    let session = play.session(build)?;
    {
        let mut ledger = play.ledger();
        let asked = ledger.ask_with(build, &question, &[], from)?;
        let answer = Answer::Prompts(vec![PromptAnswer { choices: vec!["新しい順".into()], text: String::new() }]);
        if ledger.answer(asked, &answer, to)?.is_err() {
            bail!("the older question could not be answered");
        }
        ledger.read_inbox(session, to)?;
    }
    play.start_task(build, WorkKind::Build, task, to)
}

fn note(play: &mut Play, work: i64, text: &str, reason: &str, now: i64) -> Result<()> {
    play.ledger().add_note(work, NoteKind::Decision, text, reason, now).map(|_| ())
}

/// What the user reads after some time away.
fn tell_news(play: &mut Play, work: i64, changed: &str, next: &str, is_owner_turn: bool, now: i64) -> Result<()> {
    let news = News { changed: changed.into(), next: next.into(), is_owner_turn };
    let mut ledger = play.ledger();
    if let Some(unread) = ledger.tell_news(work, &news, None, now)? {
        ledger.tell_news(work, &news, Some(unread.id), now)?;
    }
    Ok(())
}

fn question(title: &str) -> NewQuestion {
    // A lesson has every field, and nothing but these differs.
    NewQuestion {
        kind: QuestionKind::Question,
        depth: None,
        ..about_lesson(Depth::Skim, title.into(), String::new(), String::new())
    }
}

/// The agent of the main project starts to look at the goal.
fn start_project(play: &mut Play, now: i64) -> Result<()> {
    let main = play.ledger().add_project(NAME, GOAL, &[], Author::User, now)?;
    play.cast.main = Some(main);
    {
        let mut ledger = play.ledger();
        // The scenes show how the user lets it go further.
        ledger.set_range(main, Some(Step::Pull), now)?.map_err(|_| anyhow::anyhow!("the range was refused"))?;
        if let Some(thread) = ledger.topics(play.cast.concierge)?.iter().map(|topic| topic.id).max() {
            ledger.put_in_thread(main, thread)?;
        }
    }
    play.add_agent(main, FOLDER, now)?;
    for (title, key, _) in TASKS.into_iter().chain([CSV]) {
        ticket(play, main, key, title, TODO, now)?;
    }
    let session = play.session(main)?;
    play.ledger().stop_waiting(session)?;
    if play.cast.is_question_held {
        return Ok(());
    }
    play.later(main, now + 10 * SECOND, move |play, at| ask(play, main, at));
    Ok(())
}

fn ask(play: &mut Play, main: i64, now: i64) -> Result<()> {
    let decide = NewTask {
        note: "オーナーの答えを待っている".into(),
        ..task("1 ページの件数を決める", TaskState::Running, Some("DEMO-12"), None)
    };
    let choice = |label: &str, detail: &str| Choice { label: label.into(), detail: detail.into() };
    let mut ledger = play.ledger();
    let decide = ledger.add_task(main, &decide, now)?;
    let picture = ledger.add_document(main, "ページに分ける前と後", PAGES.as_bytes(), now)?;
    let question = NewQuestion {
        background: "いまの一覧は、すべての見積書を一度に読みます。1 万件あると、開くまで待たされます。ページに分けると、見えている分だけを読むので、すぐに開きます。".into(),
        effect: if play.cast.has_two_questions { BOTH } else { "答えると、実装を始める" }.into(),
        advice: "100 件をおすすめします。よく使う画面では、2 ページ目までに探しているものが見つかります。".into(),
        prompts: vec![Prompt {
            text: PAGE_SIZE.into(),
            choices: vec![
                choice("50 件", "最も速く開く。ページを移る回数は増える"),
                choice("100 件", "おすすめ。速さと、見渡しやすさの両方が取れる"),
                choice("画面の高さに合わせる", "スクロールが要らない。画面の大きさで件数が変わる"),
            ],
            is_multiple: false,
        }],
        blocks: Some(Blocks { text: "一覧の実装".into(), tasks: vec![decide] }),
        ..question(PAGE_SIZE)
    };
    let mut documents = vec![picture];
    if play.cast.is_whole {
        documents.push(ledger.add_document(main, "ページに分ける仕組み", AHEAD.as_bytes(), now)?);
    }
    let mut asked = vec![ledger.ask_with(main, &question, &documents, now)?];
    if play.cast.has_two_questions {
        asked.push(ask_about_empty(&mut ledger, main, now)?);
    }
    let session = ledger.sessions()?.into_iter().find(|session| session.work == main).context("no agent")?.id;
    ledger.start_waiting(session, now)?;
    drop(ledger);
    play.cast.questions = asked;
    let changed = "一覧が遅い理由が分かり、ページに分ける進め方が決まった";
    tell_news(play, main, changed, "1 ページに出す件数を、あなたが選ぶ", true, now)
}

fn ask_about_empty(ledger: &mut Ledger, main: i64, now: i64) -> Result<i64> {
    let decide = NewTask {
        note: "オーナーの答えを待っている".into(),
        ..task("1 件も無いときの表示を決める", TaskState::Running, Some("DEMO-14"), None)
    };
    let decide = ledger.add_task(main, &decide, now)?;
    let choice = |label: &str, detail: &str| Choice { label: label.into(), detail: detail.into() };
    let question = NewQuestion {
        background: "見積書が 1 件も無いと、いまの一覧は何も出しません。読み込んでいる途中なのか、本当に無いのかが分かりません。".into(),
        effect: BOTH.into(),
        advice: "文と、見積書を作るボタンをおすすめします。初めて使う人が、次に何をすればよいかが分かります。".into(),
        prompts: vec![Prompt {
            text: EMPTY.into(),
            choices: vec![
                choice("短い文だけ", "「見積書はまだありません」とだけ出す"),
                choice("文と、見積書を作るボタン", "おすすめ。その場で 1 件目を作れる"),
            ],
            is_multiple: false,
        }],
        blocks: Some(Blocks { text: "1 件も無いときの画面の実装".into(), tasks: vec![decide] }),
        ..question(EMPTY)
    };
    ledger.ask_with(main, &question, &[], now)
}

/// The agent has read an answer.
pub(super) fn answered(play: &mut Play, work: i64, question: i64, now: i64) -> Result<()> {
    let asked = play.ledger().question(question)?.context("the question is gone")?;
    let answer = asked.answer;
    let Some(at) = play.cast.questions.iter().position(|one| *one == question) else {
        let is_refused = match &answer {
            Some(Answer::Prompts(answers)) => {
                answers.iter().any(|one| one.choices.iter().any(|choice| choice == ACTION_REFUSED))
            }
            Some(Answer::Deny { .. }) => true,
            _ => false,
        };
        if is_refused {
            return Ok(());
        }
        if work == play.cast.mail {
            let session = play.session(work)?;
            play.check_environment(work, session, &mail(), now)?;
        }
        return play.start_tasks(work, now);
    };
    play.cast.questions.remove(at);
    let words = match answer {
        Some(Answer::Prompts(answers)) => {
            answers.into_iter().next().map(|one| one.choices.into_iter().next().unwrap_or(one.text)).unwrap_or_default()
        }
        _ => String::new(),
    };
    let decided = if asked.content.title == EMPTY {
        format!("1 件も無いときは「{words}」を出す")
    } else {
        format!("1 ページの件数は「{words}」にする")
    };
    note(play, work, &decided, "オーナーの答え", now)?;
    for task in asked.content.blocks.into_iter().flat_map(|blocks| blocks.tasks) {
        play.ledger().set_task(work, task, TaskState::Done, Some("決まったので、実装に渡した"), now)?;
    }
    if !play.cast.questions.is_empty() {
        return Ok(());
    }
    let next = "動くものができたら、1 万件で速さを確かめる";
    tell_news(play, work, "1 ページの件数が決まり、一覧の実装が始まった", next, false, now)?;
    play.later(work, now + 2 * SECOND, move |play, at| {
        let plan = BuildPlan { cwd: FOLDER.into() };
        let build = play.ledger().start_unasked_build(work, &plan, "一覧をページに分け、絞り込みを足す", at)?;
        play.cast.build = Some(build);
        Ok(())
    });
    Ok(())
}

/// The agent has read what another one told it. In the story, only the build of the main project hears something.
pub(super) fn told(play: &mut Play, work: i64, now: i64) -> Result<()> {
    if play.cast.build != Some(work) {
        return Ok(());
    }
    if !play.cast.tasks.is_empty() {
        play.doing(&csv(), "列の順番を画面に合わせています", now)?;
        play.push(work, &csv(), "列の順番を合わせたので、テストの結果を待っています", now + 8 * SECOND);
        return Ok(());
    }
    for (title, key, path) in TASKS {
        let new = task(title, TaskState::Stopped, Some(key), Some(path));
        let id = play.ledger().add_task(work, &new, now)?;
        play.cast.tasks.push(id);
    }
    // One after the other, so that each line is seen to start.
    for ((at, id), (title, key, _)) in (1..).zip(play.cast.tasks.clone()).zip(TASKS) {
        play.later(work, now + at * SECOND, move |play, at| {
            move_ticket(play, key, title, IN_PROGRESS, at)?;
            play.start_task(work, WorkKind::Build, id, at)
        });
    }
    Ok(())
}

/// All tasks end, and their changes go into one pull request.
fn gather(play: &mut Play, now: i64) -> Result<()> {
    let build = play.cast.build.context("no build yet")?;
    let tasks = play.cast.tasks.clone();
    for (at, id) in (0..).zip(tasks.clone()) {
        play.later(build, now + 2 * at * SECOND, move |play, at| {
            play.finish_task(build, id, "動きを確かめ、PR に入れた", at)
        });
    }
    play.later(build, now + 9 * SECOND, move |play, at| {
        play.open_pull(build, &list(), "見積書の一覧をページに分け、担当者で絞り込む", &tasks, at)?;
        if play.cast.is_whole {
            // After the lines have met, so that the video can show both.
            for (count, (title, key, _)) in (4..).zip(TASKS) {
                play.later(build, at + count * SECOND, move |play, at| move_ticket(play, key, title, IN_REVIEW, at));
            }
        }
        let lesson = about_lesson(
            Depth::Must,
            "一覧の件数は、開いたときに数えたものになった".into(),
            "ページを移るたびに数え直すと遅くなるので、件数は一覧を開いたときに 1 回だけ数えます。開いている間にほかの人が見積書を足しても、件数は変わりません。開き直すと、新しい件数になります。".into(),
            "使う人から「件数が合わない」と聞かれることがある".into(),
        );
        let picture = play.ledger().add_document(build, "件数を数えるとき", COUNT.as_bytes(), at)?;
        play.ledger().ask_with(build, &lesson, &[picture], at)?;
        Ok(())
    });
    Ok(())
}

/// All tasks but the last one end, each with a pull request of its own that has come further than the next one.
async fn spread(play: &mut Play, now: i64) -> Result<()> {
    // The build starts a little after the answer.
    play.advance(now - SETTLED + MINUTE).await?;
    let build = play.cast.build.context("no build yet")?;
    play.ledger().set_build_reach(build, Step::Qa)?;
    let ends = [
        (6, Some((Step::Dev, "QA 環境で確かめています"))),
        (4, Some((Step::Merge, "dev 環境で確かめています"))),
        (2, None),
    ];
    for (((minutes, merged), id), (number, (title, key, _))) in
        ends.into_iter().zip(play.cast.tasks.clone()).zip((43..).zip(TASKS))
    {
        let at = now - minutes * MINUTE;
        play.advance(at).await?;
        let pull = PullKey { number, ..list() };
        play.finish_task(build, id, "動きを確かめ、PR に入れた", at)?;
        play.open_pull(build, &pull, title, &[id], at)?;
        move_ticket(play, key, title, IN_REVIEW, at)?;
        if let Some((until, doing)) = merged {
            play.finish_old_pull(build, &pull, until, at + MINUTE)?;
            play.doing(&pull, doing, at + MINUTE)?;
        }
    }
    Ok(())
}

fn second_pull(play: &mut Play, now: i64) -> Result<()> {
    let build = play.cast.build.context("no build yet")?;
    let (title, key, path) = CSV;
    let id = play.ledger().add_task(build, &task(title, TaskState::Stopped, Some(key), Some(path)), now)?;
    move_ticket(play, key, title, IN_PROGRESS, now)?;
    play.start_task(build, WorkKind::Build, id, now)?;
    play.later(build, now + 6 * SECOND, move |play, at| {
        play.finish_task(build, id, "動きを確かめ、PR に入れた", at)?;
        play.open_pull(build, &csv(), title, &[id], at)
    });
    Ok(())
}

/// The agent has read what the user wrote in the app. Returns when its turn ends.
pub(super) fn instructed(play: &mut Play, told: &Told, now: i64) -> Result<i64> {
    let (work, instruction) = (told.work, told.id);
    if let Some(quote) = &told.quote {
        let is_about_pull = quote.source.as_ref().is_some_and(|source| source.contains("PR "));
        let text = if is_about_pull && Some(work) == play.cast.main {
            "見積書の一覧を速くするための PR です。画面に出す分だけを読むので、1 万件でもすぐに開きます。CI が通ってから、任された範囲まで進めます。"
        } else {
            "いまの仕事の様子を表しています。くわしく知りたい所があれば、続けて聞いてください。"
        };
        play.say(work, instruction, text, now + 5 * SECOND);
        return Ok(now + 5 * SECOND);
    }
    if work == play.cast.concierge && play.cast.main.is_none() {
        let end = now + 4 * SECOND;
        play.later(work, end, start_project);
        play.say_in(
            work,
            instruction,
            Some("見積書の一覧を速くする"),
            "案件「見積書の一覧を速くする」を始めました。決めてほしいことがあれば、質問が届きます。",
            end,
        );
        return Ok(end);
    }
    let is_open = play.card(&csv())?.is_some_and(|card| card.state == PullState::Open);
    if Some(work) == play.cast.main && is_open && !play.cast.is_changed {
        play.cast.is_changed = true;
        let end = now + 4 * SECOND;
        play.say_in(
            work,
            instruction,
            Some("CSV の列の順番"),
            "分かりました。CSV の PR に入れます。直して確かめ終えるまで、この PR のマージは止めます。",
            end,
        );
        play.later(work, end, move |play, at| {
            note(play, work, "CSV の列は、画面と同じ順番にする", "オーナーの指示", at)?;
            let session = play.session(work)?;
            let text = "CSV の列を、画面と同じ順番にしてください。".to_string();
            play.ledger().tell(session, &Message { text, is_spec_change: Some(true), ..Message::default() }, at)
        });
        return Ok(end);
    }
    if Some(work) == play.cast.main {
        let words = told.user_request.as_deref().unwrap_or_default();
        if words.contains("担当者の列") {
            let answer = "足せます。CSV を書き出す所を確かめました。担当者の列も、画面と同じ名前で入れます。";
            let end = now + LOOK_UP;
            play.say_in(work, instruction, Some("CSV の担当者の列"), answer, end);
            play.look_up(work, end)?;
            return Ok(now + SECOND);
        }
        let sorted = [
            ("新しい順", "分かりました。日付の新しい順に並べます。いまの PR とは分けて出します。"),
            ("同じ日", "分かりました。同じ日のものは、金額の大きい順に並べます。"),
        ];
        if let Some((_, answer)) = sorted.into_iter().find(|(part, _)| words.contains(part)) {
            let end = now + 4 * SECOND;
            play.say_in(work, instruction, Some("一覧の並び順"), answer, end);
            return Ok(end);
        }
    }
    let end = now + 5 * SECOND;
    play.say(work, instruction, "分かりました。いまの作業に入れて、終わったら知らせます。", end);
    Ok(end)
}

/// The agent has read a review. It answers there after the push.
pub(super) fn reviewed(play: &mut Play, work: i64, pull: &PullKey, end: i64, now: i64) -> Result<()> {
    play.cast.is_reviewed = true;
    play.doing(pull, "レビューの指摘を受けて、1 回に返す件数に上限を付けています", now)?;
    play.push(work, pull, "上限を 200 件にして返信し、再レビューを頼みました", end);
    Ok(())
}

/// What an agent answers when the user asks about something. `words` is what they wrote, and `marked` what it is about.
pub(super) fn reply(title: &str, words: &str, marked: &str) -> &'static str {
    match title {
        PAGE_SIZE if marked.contains("先読み") => {
            "次に開きそうなページを、先に読んでおくことです。番号を押したときには読み終えているので、待たずに切り替わります。"
        }
        PAGE_SIZE if words.contains("おすすめ") || words.contains("どれ") => {
            "100 件をおすすめします。50 件より見渡しやすく、開く速さはほとんど変わりません。"
        }
        PAGE_SIZE => {
            "ページを移るためのボタンです。いまの一覧には無く、ページに分けると画面の下に出ます。キーボードの左右でも移れるようにします。"
        }
        EMPTY => "ボタンを押すと、見積書を作る画面が開きます。作り終えると、一覧に 1 件目が出ます。",
        _ if title.starts_with("一覧の件数") => {
            "開き直したときだけ数え直します。足した本人の画面では、足した直後に一覧が開き直されるので、件数も合います。"
        }
        _ => "確かめました。いまの進め方のままで問題ありません。気になる所があれば、続けて聞いてください。",
    }
}

/// The pull request is through, and so are its tickets.
pub(super) fn finished(play: &mut Play, pull: &PullKey, now: i64) -> Result<()> {
    let tickets = if *pull == list() { &TASKS[..] } else { &[CSV] };
    for (title, key, _) in tickets.iter().filter(|_| *pull == list() || *pull == csv()) {
        move_ticket(play, key, title, DONE, now)?;
    }
    if let Some(main) = play.cast.main.filter(|_| *pull == list()) {
        let changed = "見積書の一覧がページに分かれ、担当者で絞り込めるようになった";
        tell_news(play, main, changed, "一覧を CSV で書き出せるようにする", false, now)?;
    }
    Ok(())
}

/// What the agent of the build says about a pull request.
pub(super) fn explanation(
    ledger: &mut Ledger,
    work: i64,
    pull: &PullKey,
    title: &str,
    is_reviewed: bool,
    now: i64,
) -> Result<NewExplanation> {
    if *pull != list() {
        return Ok(NewExplanation {
            what: format!("{title}。ほかの画面は変わらない。"), ..NewExplanation::default()
        });
    }
    let point = |path: &str, line, why: &str| Point { path: path.into(), line: Some(line), why: why.into() };
    let limit = if is_reviewed {
        "1 回に返す件数を、画面から渡された数で決めている。レビューの指摘を受けて、上限を 200 件にした"
    } else {
        "1 回に返す件数を、画面から渡された数で決めている。上限は無い"
    };
    Ok(NewExplanation {
        what: "一覧は 100 件ずつ出て、開くとすぐに見える。残りは、ページを移ったときに読む。並び順と列は変わらない。"
            .into(),
        points: vec![
            point("api/quotes.py", 32, limit),
            point("web/src/QuoteList.tsx", 14, "ページを移るたびに読み直すので、通信が遅いときの見え方が変わる"),
        ],
        before: vec![ledger.add_document(work, "いまの一覧", include_bytes!("before.png"), now)?],
        after: vec![ledger.add_document(work, "ページに分けた一覧", include_bytes!("after.png"), now)?],
    })
}

/// What the agent saw in the environment, and what it did not get to see.
pub(super) fn result(pull: &PullKey, step: Step) -> (&'static str, Option<&'static str>) {
    match (pull.number, step) {
        (41, Step::Dev) => ("1 万件の見積書がある一覧を開き、すぐに出ることと、担当者で絞り込めることを確かめた", None),
        (41, _) => (
            "ページを最後まで移り、件数と中身が合うことを確かめた。1 件も無いときの文も出た",
            Some("古いブラウザでの表示"),
        ),
        (42, _) => ("CSV を書き出し、担当者の列が画面と同じ順番で入ることを確かめた", None),
        _ => ("変えた画面を開き、利用者と同じ操作をして、問題が無いことを確かめた", None),
    }
}

fn spot(thread: &str) -> Spot {
    Spot {
        channel: CHANNEL.into(),
        thread_ts: Some(thread.into()),
        place: CHANNEL_NAME.into(),
        link: outside::link(thread),
        is_direct: false,
    }
}

fn talk(turn: Turn, next: &str) -> Talk {
    Talk { title: "控えを送る時刻".into(), turn, next: next.into(), due: None }
}

/// The text has gone out, the agent waits, and somebody closed its tab.
fn await_answer(play: &mut Play, now: i64) -> Result<()> {
    let asked = now - 40 * MINUTE;
    let thread = outside::timestamp(asked);
    let copies = play.cast.copies;
    let due = Some(play.ledger().usual_day(now)?);
    let talk = Talk { due, ..talk(Turn::Them, "返事が来たら、時刻を決める") };
    play.ledger().set_thread(copies, &spot(&thread), &talk, asked, asked)?;
    *play.slack.thread.lock().expect("no panics while locked") = Some(thread);
    let session = play.session(copies)?;
    play.closed_tabs.insert(session);
    Ok(())
}

fn draft(play: &mut Play, now: i64) -> Result<()> {
    let draft = Draft {
        service: Service::Slack,
        channel: CHANNEL.into(),
        thread_ts: None,
        place: CHANNEL_NAME.into(),
        link: format!("{}/archives/{CHANNEL}", outside::settings().workspace_url),
        parent: None,
        names: vec![],
        text: SEND_TIME.into(),
        is_direct: false,
        ticket: None,
        reason: Some("Slack への投稿".into()),
        expects_reply: true,
    };
    let title = "請求の担当に、この文面で聞いてよいですか";
    let question = NewQuestion {
        kind: QuestionKind::Send,
        background: "控えを送る時刻を決めるために、請求の担当に聞きます。いまは、毎月の最後の日に手で送っています。"
            .into(),
        effect: "承認すると、Slack の「請求」に送る".into(),
        blocks: Some(Blocks {
            text: "控えを送る時刻を決める作業".into(), tasks: vec![play.cast.copies_task]
        }),
        draft: Some(draft),
        ..question(title)
    };
    play.ledger().ask_with(play.cast.copies, &question, &[], now).map(|_| ())
}

/// The agent has read what a colleague wrote.
pub(super) fn heard(play: &mut Play, work: i64, now: i64) -> Result<()> {
    if work != play.cast.copies {
        return Ok(());
    }
    let task = play.cast.copies_task;
    play.ledger().set_task(work, task, TaskState::Running, Some("返事を読んで、時刻を決めている"), now)?;
    play.later(work, now + 6 * SECOND, move |play, at| {
        let thread = play.slack.thread.lock().expect("no panics while locked").clone().context("no thread")?;
        move_ticket(play, "DEMO-21", "控えを送る時刻を決める", DONE, at)?;
        move_ticket(play, "DEMO-22", "控えを自動で送る", IN_PROGRESS, at)?;
        note(play, work, "控えは平日の朝 9 時に送る", "請求の担当の返事。土日は送らない", at)?;
        let mut ledger = play.ledger();
        ledger.set_thread(work, &spot(&thread), &talk(Turn::Done, "平日の朝 9 時に決まった"), at, at)?;
        ledger.set_task(work, task, TaskState::Done, Some("平日の朝 9 時に決まった"), at)?;
        let new = NewTask { note: "平日の朝 9 時に動く形で作っている".into(), ..task_of_copies() };
        ledger.add_task(work, &new, at)?;
        Ok(())
    });
    Ok(())
}

fn task_of_copies() -> NewTask {
    task("控えを自動で送る仕組みを決める", TaskState::Running, Some("DEMO-22"), None)
}

fn ask_for_login(play: &mut Play, now: i64) -> Result<()> {
    let action = UserAction {
        kind: UserActionKind::Login,
        service: "gcloud".into(),
        target: "demo@example.com".into(),
        steps: "ターミナルで `gcloud auth login demo@example.com` を実行し、開いた画面で許可する".into(),
    };
    let cast = &play.cast;
    let asking = [
        (cast.copies, "送り先の一覧を読めない", vec![cast.copies_task], 9),
        (cast.slow, "待ち時間の記録を読めない", vec![cast.slow_task], 7),
        (cast.mail, "dev 環境での確認", vec![], 4),
    ];
    for (work, text, tasks, minutes) in asking {
        let question = NewQuestion {
            background: "gcloud のログインが切れていて、環境の記録を読めません。".into(),
            effect: "済むと、止まっている作業を続ける".into(),
            blocks: Some(Blocks { text: text.into(), tasks }),
            action: Some(action.clone()),
            prompts: vec![Prompt {
                text: "gcloud にログインしてください".into(),
                choices: [ACTION_DONE, ACTION_REFUSED]
                    .map(|label| Choice { label: label.into(), detail: String::new() })
                    .into(),
                is_multiple: false,
            }],
            ..question("gcloud にログインしてください")
        };
        play.ledger().ask_with(work, &question, &[], now - minutes * MINUTE)?;
    }
    Ok(())
}
