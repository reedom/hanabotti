//! Each scene of `docs/guide/video-scenarios.md`, from its start to what the video shows last.
use tempfile::TempDir;

use super::*;
use crate::build::Instruction;
use crate::config;
use crate::delivery::Step;
use crate::ledger::{CheckState, PullCard, PullState, WorkCard};
use crate::outbox::SendState;
use crate::projects::TaskState;
use crate::questions::{Answer, Prompt, PromptAnswer, Question, QuestionKind, QuestionState};
use crate::quotes::{Quote, tests::quote};
use crate::replies::{Said, Window};
use play::SECOND;
use story::Cue;

const START: i64 = 1_797_926_400_000;
const MAIN: &str = "見積書の一覧を速くする";
const BUILD: &str = "実装: 見積書の一覧を速くする";
const COPIES: &str = "請求書の控えを自動で送る";

struct Film {
    play: Play,
    now: i64,
    _directory: TempDir,
}

impl Film {
    async fn start(scene: Scene) -> Film {
        Film::start_at(scene, START).await
    }

    async fn start_at(scene: Scene, now: i64) -> Film {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("stage.db");
        let store = Arc::new(Mutex::new(Store::open(&path).unwrap()));
        let ledger = Arc::new(Mutex::new(Ledger::open(&path).unwrap()));
        let mut play = Play::new(ledger, store);
        story::prepare(&mut play, scene, now).await.unwrap();
        assert_eq!(play.failures, Vec::<String>::new());
        Film { play, now, _directory: directory }
    }

    async fn wait(&mut self, seconds: i64) {
        self.play.step(self.now).await.unwrap();
        self.now += seconds * SECOND;
        self.play.advance(self.now).await.unwrap();
        assert_eq!(self.play.failures, Vec::<String>::new());
    }

    async fn cue(&mut self) -> Option<Cue> {
        let cue = story::next(&mut self.play, self.now).await.unwrap();
        self.play.advance(self.now).await.unwrap();
        cue
    }

    fn work(&self, name: &str) -> WorkCard {
        self.play.board().unwrap().into_iter().find(|work| work.name == name).expect(name)
    }

    fn pull(&self, number: u32) -> PullCard {
        self.work(BUILD).pulls.into_iter().find(|pull| pull.number == number).unwrap()
    }

    fn open_questions(&self) -> Vec<Question> {
        let questions = self.play.ledger().questions().unwrap();
        questions.into_iter().filter(|question| question.state == QuestionState::Open).collect()
    }

    fn choose(&self, question: &Question, choice: &str) {
        let answer = PromptAnswer { choices: vec![choice.into()], text: String::new() };
        self.play.ledger().answer(question.id, &Answer::Prompts(vec![answer]), self.now).unwrap().unwrap();
    }

    fn instruct(&self, name: &str, text: &str) {
        let work = self.work(name).id;
        let id = format!("test:{}", self.now);
        self.play.ledger().instruct(work, text, &[], &id, self.now).unwrap().unwrap();
    }

    /// What the agent said last in the conversation.
    fn last_words(&self, name: &str) -> String {
        let work = self.work(name).id;
        let ledger = self.play.ledger();
        let Some(topic) = ledger.topics(work).unwrap().first().map(|topic| topic.id) else { return String::new() };
        let conversation = ledger.conversation(Window { topic, from: None, older: false }).unwrap();
        let mut replies = conversation.said.into_iter().filter_map(|said| match said {
            Said::Reply(reply) => Some(reply.text),
            _ => None,
        });
        replies.next_back().unwrap_or_default()
    }

    fn widen(&self) {
        let build = self.work(BUILD);
        let pull = crate::ledger::PullKey { repo: "acme/quotes".into(), number: 41 };
        let mut ledger = self.play.ledger();
        ledger.set_reach(&[pull], Step::Qa, self.now).unwrap().unwrap();
        ledger.set_build_reach(build.id, Step::Qa).unwrap();
    }

    /// How many notices the app would show now.
    fn notices(&self) -> usize {
        let ledger = self.play.ledger();
        let store = self.play.store.lock().unwrap();
        let handled = ledger.handled_items(self.now, false).unwrap();
        let items = store.items(false).unwrap();
        let news = items.iter().filter(|item| item.notified_at.is_none() && !handled.contains(&item.key)).count();
        news + ledger.quiet_questions().unwrap().len()
            + ledger.quiet_replies().unwrap().len()
            + ledger.started_builds().unwrap().len()
            + ledger.finished_works().unwrap().len()
            + ledger.silent_works().unwrap().len()
    }
}

const ALL: [Scene; 12] = [
    Scene::Whole,
    Scene::S1,
    Scene::S2,
    Scene::S3,
    Scene::S4,
    Scene::S5,
    Scene::S6,
    Scene::S7,
    Scene::S8,
    Scene::S9,
    Scene::S10,
    Scene::S11,
];

#[tokio::test]
async fn each_scene_starts_the_same_every_time_and_without_a_notice() {
    for scene in ALL {
        let (first, second) = (Film::start(scene).await, Film::start(scene).await);
        let shown = |film: &Film| {
            let ledger = film.play.ledger();
            let shown = serde_json::json!({
                "board": ledger.board().unwrap(),
                "questions": ledger.questions().unwrap(),
                "lessons": ledger.lessons().unwrap(),
                "told": ledger.told().unwrap(),
                "items": film.play.store.lock().unwrap().items(true).unwrap(),
            });
            serde_json::to_string_pretty(&shown).unwrap()
        };
        assert_eq!(shown(&first), shown(&second), "{scene:?}");
        assert_eq!(first.notices(), 0, "{scene:?}");
        assert!(first.play.ledger().unseen_replies().unwrap().is_empty(), "{scene:?}");
        let mut idle = first;
        idle.wait(600).await;
        assert_eq!(idle.notices(), 0, "{scene:?}, after a while in which nobody did anything");
    }
}

#[tokio::test]
async fn times_follow_the_start() {
    let day = 86_400_000;
    let (today, tomorrow) = (Film::start(Scene::S4).await, Film::start_at(Scene::S4, START + day).await);
    let doing_at = |film: &Film| film.pull(41).doing_at.unwrap();
    assert_eq!(doing_at(&today) + day, doing_at(&tomorrow));
    assert!(START - doing_at(&today) < 60 * 60 * SECOND);
}

#[tokio::test]
async fn s1_an_answer_starts_the_work() {
    let mut film = Film::start(Scene::S1).await;
    assert!(film.open_questions().is_empty());
    assert_eq!(film.cue().await, Some(Cue::Ask));
    assert_eq!(film.notices(), 1);
    let question = film.open_questions().remove(0);
    assert_eq!(question.documents.len(), 1);
    film.choose(&question, "100 件");
    film.wait(15).await;
    let build = film.work(BUILD);
    let running = build.about.tasks.iter().filter(|task| task.state == TaskState::Running).count();
    assert_eq!(running, 4);
    assert_eq!(build.session.unwrap().subagents.unwrap().len(), 4);
}

#[tokio::test]
async fn agents_come_to_a_stop_and_go_on() {
    let mut film = Film::start(Scene::S2).await;
    film.play.ledger().stop_all(film.now).unwrap();
    assert!(!film.play.ledger().stopped().unwrap().unwrap().agents.is_empty());
    film.wait(15).await;
    let stopped = film.play.ledger().stopped().unwrap().unwrap();
    assert_eq!(stopped.agents, [0; 0]);
    assert!(!stopped.next.agents.is_empty());
    film.play.ledger().go_on(stopped.round, film.now).unwrap().unwrap();
    film.wait(15).await;
    assert_eq!(film.play.ledger().unread(stopped.next.agents[0]).unwrap(), None);
}

#[tokio::test]
async fn s2_four_tasks_end_in_one_pull_request() {
    let mut film = Film::start(Scene::S2).await;
    assert!(film.work(BUILD).about.tasks.iter().all(|task| task.state == TaskState::Running));
    assert_eq!(film.cue().await, Some(Cue::Gather));
    film.wait(15).await;
    let build = film.work(BUILD);
    assert!(build.about.tasks.iter().all(|task| task.state == TaskState::Done));
    assert_eq!(build.pulls.len(), 1);
    // The agent repairs what broke, and nobody has to do anything.
    assert_eq!(film.cue().await, Some(Cue::FailCheck));
    film.wait(1).await;
    assert!(film.pull(41).checks.iter().any(|check| check.state == CheckState::Failed));
    film.wait(30).await;
    let pull = film.pull(41);
    assert!(pull.checks.iter().all(|check| check.state == CheckState::Passed));
    assert_eq!((pull.reach, pull.state, pull.doing.as_str()), (Step::Pull, PullState::Open, "確かめ終えました"));
}

#[tokio::test]
async fn s3_a_question_about_the_picture_gets_a_reply() {
    let mut film = Film::start(Scene::S3).await;
    let question = film.open_questions().remove(0);
    film.play.ledger().comment(question.id, "これなに？", None, film.now).unwrap().unwrap();
    film.wait(10).await;
    let question = film.open_questions().remove(0);
    assert_eq!(question.messages.len(), 2);
    assert!(question.messages[1].text.starts_with("ページを移るためのボタンです"));
    film.choose(&question, "50 件");
    film.wait(15).await;
    assert!(film.work(MAIN).about.notes.iter().any(|note| note.text.contains("50 件")));
}

#[tokio::test]
async fn s4_a_wider_reach_merges_and_checks() {
    let mut film = Film::start(Scene::S4).await;
    let pull = film.pull(41);
    assert_eq!((pull.reach, pull.done, pull.state), (Step::Pull, Step::Pull, PullState::Open));
    film.widen();
    film.wait(40).await;
    let pull = film.pull(41);
    assert_eq!((pull.state, pull.done), (PullState::Merged, Step::Qa));
    assert_eq!(pull.results.len(), 2);
}

#[tokio::test]
async fn s5_a_lesson_with_a_picture_waits() {
    let mut film = Film::start(Scene::S5).await;
    let unread = |film: &Film| {
        let lessons = film.play.ledger().lessons().unwrap();
        lessons.into_iter().filter(|lesson| lesson.state == QuestionState::Unread).collect::<Vec<_>>()
    };
    let lesson = unread(&film).remove(0);
    assert_eq!(lesson.documents.len(), 1);
    film.play.ledger().comment(lesson.id, "自分が足したときは？", None, film.now).unwrap().unwrap();
    film.wait(10).await;
    assert_eq!(unread(&film)[0].messages.len(), 2);
    film.play.ledger().mark_lesson_read(lesson.id, film.now).unwrap();
    assert!(unread(&film).is_empty());
}

#[tokio::test]
async fn s6_an_answer_brings_a_closed_agent_back() {
    let mut film = Film::start(Scene::S6).await;
    assert_eq!(film.play.closed_tabs.len(), 1);
    assert_eq!(film.cue().await, Some(Cue::AnswerInSlack));
    film.wait(20).await;
    assert!(film.play.closed_tabs.is_empty());
    let work = film.work(COPIES);
    assert!(work.about.notes.iter().any(|note| note.text.contains("平日の朝 9 時")));
    assert!(work.session.unwrap().block.is_some());
}

#[tokio::test]
async fn s7_an_approved_text_goes_out_and_is_answered() {
    let mut film = Film::start(Scene::S7).await;
    let question = film.open_questions().remove(0);
    assert_eq!(question.content.kind, QuestionKind::Send);
    assert!(story::next(&mut film.play, film.now).await.is_err(), "nothing was sent that could be answered");
    let text = "控えは、毎朝 9 時に送ってよいですか。".to_string();
    film.play.ledger().answer(question.id, &Answer::Send { text, seen: None }, film.now).unwrap().unwrap();
    film.wait(5).await;
    let sent = film.play.ledger().question(question.id).unwrap().unwrap().sending.unwrap();
    assert_eq!(sent.state, SendState::Sent);
    assert_eq!(film.cue().await, Some(Cue::AnswerInSlack));
    film.wait(20).await;
    assert!(film.work(COPIES).about.notes.iter().any(|note| note.text.contains("平日の朝 9 時")));
}

#[tokio::test]
async fn s8_one_login_lets_three_works_go_on() {
    let mut film = Film::start(Scene::S8).await;
    let questions = film.open_questions();
    assert_eq!(questions.len(), 3);
    let cards: Vec<&Question> = questions.iter().filter(|question| question.shown_with.is_none()).collect();
    assert_eq!(cards.len(), 1);
    let answer = PromptAnswer { choices: vec![crate::questions::ACTION_DONE.into()], text: String::new() };
    let ids: Vec<i64> = questions.iter().map(|question| question.id).collect();
    let answer = Answer::Prompts(vec![answer]);
    film.play.ledger().answer_all(cards[0].id, &ids, &answer, &[], film.now).unwrap().unwrap();
    film.wait(20).await;
    assert!(film.open_questions().is_empty());
    let is_running = |name: &str| film.work(name).about.tasks.iter().any(|task| task.state == TaskState::Running);
    assert!(is_running(COPIES) && is_running("読み込みの遅い画面を調べる"));
    assert_eq!(film.work("通知メールの文言を直す").pulls[0].done, Step::Qa);
}

/// The two questions of S9, with what the user chooses.
const PAIR: [(&str, &str); 2] =
    [("1 ページに何件ずつ出しますか", "100 件"), ("1 件も無いときに、何を出しますか", "文と、見積書を作るボタン")];

fn answer_to(film: &Film, (title, choice): (&str, &str)) {
    let question = film.open_questions().into_iter().find(|question| question.content.title == title).expect(title);
    film.choose(&question, choice);
}

#[tokio::test]
async fn s9_two_answers_start_the_work_in_any_order() {
    for order in [PAIR, [PAIR[1], PAIR[0]]] {
        let mut film = Film::start(Scene::S9).await;
        let asked = film.open_questions();
        let titles: Vec<&str> = asked.iter().map(|question| question.content.title.as_str()).collect();
        assert_eq!(titles, PAIR.map(|(title, _)| title));
        assert!(asked.iter().all(|question| question.is_blocking && question.shown_with.is_none()));

        answer_to(&film, order[0]);
        film.wait(15).await;
        assert_eq!(film.open_questions().len(), 1);
        assert!(film.play.board().unwrap().iter().all(|work| work.name != BUILD), "one answer is still missing");
        let done = film.work(MAIN).about.tasks.into_iter().filter(|task| task.state == TaskState::Done).count();
        assert_eq!(done, 1);

        answer_to(&film, order[1]);
        film.wait(15).await;
        starts_all_tasks_once(&film);
        assert_eq!(film.cue().await, Some(Cue::Gather));
    }
}

#[tokio::test]
async fn s9_two_answers_at_once_start_the_work_once() {
    let mut film = Film::start(Scene::S9).await;
    for one in PAIR {
        answer_to(&film, one);
    }
    film.wait(15).await;
    starts_all_tasks_once(&film);
}

fn starts_all_tasks_once(film: &Film) {
    let builds = film.play.board().unwrap().into_iter().filter(|work| work.name == BUILD).count();
    assert_eq!(builds, 1);
    let running = film.work(BUILD).about.tasks.iter().filter(|task| task.state == TaskState::Running).count();
    assert_eq!(running, 4);
    let main = film.work(MAIN);
    assert!(main.about.tasks.iter().all(|task| task.state == TaskState::Done));
    for (_, choice) in PAIR {
        assert_eq!(main.about.notes.iter().filter(|note| note.text.contains(choice)).count(), 1, "{choice}");
    }
}

#[tokio::test]
async fn s10_one_project_works_while_another_waits() {
    let mut film = Film::start(Scene::S10).await;
    let is_all_running = |film: &Film| {
        let build = film.work(BUILD);
        build.session.and_then(|session| session.subagents).map(|running| running.len()) == Some(4)
    };
    assert!(is_all_running(&film));
    let open = film.open_questions();
    assert_eq!(
        open.iter().map(|question| question.work).collect::<Vec<_>>(),
        [film.work("請求書の控えを自動で送る").id]
    );

    film.wait(60).await;
    assert!(is_all_running(&film), "the picture needs both for as long as it takes");
    assert_eq!(film.open_questions().len(), 1);
}

#[tokio::test]
async fn s11_each_task_is_somewhere_else() {
    let mut film = Film::start(Scene::S11).await;
    let places = |film: &Film| {
        let build = film.work(BUILD);
        let place = |pulls: &[String]| {
            let pull = build.pulls.iter().find(|pull| pulls.contains(&format!("{}#{}", pull.repo, pull.number)))?;
            Some((pull.state, pull.done, pull.reach))
        };
        build.about.tasks.iter().map(|task| (task.state, place(&task.pulls))).collect::<Vec<_>>()
    };
    let shown = [
        (TaskState::Done, Some((PullState::Merged, Step::Dev, Step::Qa))),
        (TaskState::Done, Some((PullState::Merged, Step::Merge, Step::Qa))),
        (TaskState::Done, Some((PullState::Open, Step::Pull, Step::Qa))),
        (TaskState::Running, None),
    ];
    assert_eq!(places(&film), shown);

    film.wait(60).await;
    assert_eq!(places(&film), shown, "the picture needs all of it for as long as it takes");
    assert_eq!(film.cue().await, None);
}

#[tokio::test]
async fn the_whole_story_goes_from_the_goal_to_the_end() {
    let mut film = Film::start(Scene::Whole).await;
    let concierge =
        film.play.board().unwrap().into_iter().find(|work| work.about.kind == crate::projects::WorkKind::Concierge);
    film.instruct(&concierge.unwrap().name, "見積書の一覧を、1 万件でも待たずに開けるようにして");
    assert!(story::next(&mut film.play, film.now).await.is_err(), "the user has to answer first");
    film.wait(20).await;
    let question = film.open_questions().remove(0);
    let sheet = &question.documents[1];
    assert_eq!(sheet.title, "ページに分ける仕組み");
    let marked = Quote { document: Some(sheet.id), ..quote("先読み 101〜200 件目を、裏で読んでおく") };
    film.play.ledger().comment(question.id, "これなに？", Some(&marked), film.now).unwrap().unwrap();
    film.wait(10).await;
    let question = film.open_questions().remove(0);
    assert!(question.messages[1].text.starts_with("次に開きそうなページを"));
    film.choose(&question, "100 件");
    film.wait(20).await;
    assert_eq!(film.cue().await, Some(Cue::Gather));
    film.wait(20).await;
    let first = film.pull(41);
    let states = |film: &Film| -> Vec<String> {
        film.work(MAIN).about.ticket_copies.into_iter().map(|ticket| ticket.state).collect()
    };
    assert_eq!(states(&film).iter().filter(|state| *state == "In Review").count(), 4);

    assert_eq!(film.cue().await, Some(Cue::Review));
    film.wait(1).await;
    let pull = film.pull(41);
    assert_eq!(pull.review.as_deref(), Some("CHANGES_REQUESTED"));
    assert!(pull.doing.contains("指摘を受けて"));
    film.wait(11).await;
    let pull = film.pull(41);
    assert_ne!(pull.head, first.head);
    assert!(pull.doing.contains("再レビューを頼みました"));
    film.wait(30).await;
    let pull = film.pull(41);
    assert_eq!((pull.review.as_deref(), pull.doing.as_str()), (Some("APPROVED"), "確かめ終えました"));

    assert_eq!(film.cue().await, Some(Cue::Draft));
    assert!(story::next(&mut film.play, film.now).await.is_err(), "nothing was sent that could be answered");
    let draft = film.open_questions().remove(0);
    let text = "控えは、毎朝 9 時に送ってよいですか。".to_string();
    film.play.ledger().answer(draft.id, &Answer::Send { text, seen: None }, film.now).unwrap().unwrap();
    film.wait(5).await;
    assert_eq!(film.cue().await, Some(Cue::AnswerInSlack));
    film.wait(4).await;
    assert!(film.work(COPIES).about.tasks.iter().any(|task| task.state == TaskState::Running));
    film.wait(20).await;

    film.widen();
    film.wait(40).await;
    assert_eq!(film.pull(41).done, Step::Qa);
    assert_eq!(film.cue().await, Some(Cue::SecondPull));
    film.wait(12).await;
    film.instruct(MAIN, "CSV の列は、画面と同じ順番にして");
    film.wait(8).await;
    assert!(film.last_words(MAIN).contains("マージは止めます"));
    assert_eq!(film.pull(42).state, PullState::Open);
    film.wait(60).await;
    let pull = film.pull(42);
    assert_eq!((pull.state, pull.done), (PullState::Merged, Step::Qa));
    assert!(film.work(MAIN).about.ticket_copies.iter().all(|ticket| ticket.state == "Done"));
    assert_eq!(film.cue().await, None);
    let build = film.work(BUILD).id;
    let main = film.work(MAIN).id;
    film.play.ledger().close_work(main, film.now).unwrap().unwrap();
    film.wait(5).await;
    assert!(film.play.board().unwrap().iter().all(|work| work.name != MAIN && work.id != build));
    assert!(film.play.is_quiet());
}

#[tokio::test]
async fn threads_go_on_side_by_side() {
    let mut film = Film::start(Scene::S4).await;
    let main = film.work(MAIN).id;
    let threads = |film: &Film| -> Vec<(String, bool)> {
        let topics = film.play.ledger().topics(main).unwrap();
        topics.into_iter().map(|topic| (topic.title, topic.unanswered.is_some())).collect()
    };
    let is_idle = |film: &Film| film.work(MAIN).session.unwrap().is_idle;
    film.instruct(MAIN, "CSV にも担当者の列を足せますか");
    film.wait(5).await;
    film.instruct(MAIN, "並び順は、日付の新しい順にしたい");
    film.wait(8).await;
    let [(sorting, false), (columns, true)] = &threads(&film)[..] else { panic!("{:?}", threads(&film)) };
    assert_eq!(sorting, "一覧の並び順");
    assert!(columns.starts_with("CSV にも"));
    assert!(!is_idle(&film), "it still looks up the columns");
    film.wait(45).await;
    assert!(threads(&film).contains(&("CSV の担当者の列".into(), false)));
    assert!(is_idle(&film));
}

#[tokio::test]
async fn words_that_no_script_knows_get_an_answer() {
    let mut film = Film::start(Scene::S7).await;
    film.instruct(COPIES, "ところで、明日の天気は？");
    film.wait(8).await;
    assert!(!film.last_words(COPIES).is_empty());
    let marked = Quote { source: Some("PR 12".into()), ..quote("見積書の控え") };
    let about = Instruction { text: "これなに？", quote: Some(&marked), ..Instruction::default() };
    let copies = film.work(COPIES).id;
    film.play.ledger().instruct_with(copies, &about, "marked", film.now).unwrap().unwrap();
    film.wait(8).await;
    assert!(film.last_words(COPIES).contains("続けて聞いて"));
    film.instruct(COPIES, "もう 1 つ");
    film.wait(8).await;
    let draft = film.open_questions().remove(0);
    film.play.ledger().comment(draft.id, "短くして", None, film.now).unwrap().unwrap();
    film.wait(10).await;
    assert_eq!(film.open_questions()[0].messages.len(), 2);
    let other = Answer::Prompts(vec![PromptAnswer { choices: vec![], text: "30 件".into() }]);
    let mut film = Film::start(Scene::S3).await;
    let question = film.open_questions().remove(0);
    let prompts: &Vec<Prompt> = &question.content.prompts;
    assert_eq!(prompts.len(), 1);
    film.play.ledger().answer(question.id, &other, film.now).unwrap().unwrap();
    film.wait(15).await;
    assert!(film.work(MAIN).about.notes.iter().any(|note| note.text.contains("30 件")));
}

#[tokio::test]
async fn what_the_user_refuses_stays_where_it_is() {
    let is_running =
        |film: &Film, name: &str| film.work(name).about.tasks.iter().any(|task| task.state == TaskState::Running);
    let mut film = Film::start(Scene::S7).await;
    let draft = film.open_questions().remove(0);
    film.play.ledger().answer(draft.id, &Answer::Deny { reason: "まだ聞かない".into() }, film.now).unwrap().unwrap();
    film.wait(20).await;
    assert!(!is_running(&film, COPIES));
    film.instruct(COPIES, "あとで聞く");
    film.wait(8).await;
    assert!(!film.last_words(COPIES).is_empty());

    let mut film = Film::start(Scene::S8).await;
    let questions = film.open_questions();
    let answer = PromptAnswer { choices: vec![crate::questions::ACTION_REFUSED.into()], text: String::new() };
    let ids: Vec<i64> = questions.iter().map(|question| question.id).collect();
    let answer = Answer::Prompts(vec![answer]);
    film.play.ledger().answer_all(ids[0], &ids, &answer, &[], film.now).unwrap().unwrap();
    film.wait(20).await;
    assert!(!is_running(&film, COPIES));
    assert_eq!(film.work("通知メールの文言を直す").pulls[0].done, Step::Merge);
}

#[tokio::test]
async fn a_narrower_reach_stops_there_and_a_wider_one_goes_on() {
    let mut film = Film::start(Scene::S4).await;
    film.widen();
    film.wait(5).await;
    assert_eq!(film.pull(41).state, PullState::Merged);
    let pull = crate::ledger::PullKey { repo: "acme/quotes".into(), number: 41 };
    film.play.ledger().set_reach(&[pull], Step::Merge, film.now).unwrap().unwrap();
    film.wait(30).await;
    assert_eq!((film.pull(41).done, film.pull(41).doing.as_str()), (Step::Merge, "終わりました"));
    film.widen();
    film.wait(30).await;
    assert_eq!(film.pull(41).done, Step::Qa);
}

#[tokio::test]
async fn a_project_that_ends_comes_back() {
    for seconds in [0, 5] {
        let mut film = Film::start(Scene::S4).await;
        film.widen();
        film.wait(seconds).await;
        let main = film.work(MAIN).id;
        film.play.ledger().close_work(main, film.now).unwrap().unwrap();
        film.wait(5).await;
        film.play.ledger().reopen_work(main, film.now).unwrap().unwrap();
        film.wait(60).await;
        film.instruct(MAIN, "続けて");
        film.wait(8).await;
        assert!(!film.last_words(MAIN).is_empty());
        assert_eq!(film.pull(41).done, Step::Qa, "closed after {seconds} seconds");
    }
}

#[tokio::test]
async fn a_question_while_the_agent_checks_does_not_stop_the_pull_request() {
    for seconds in 0..14 {
        let mut film = Film::start(Scene::S2).await;
        film.cue().await;
        film.wait(12).await;
        film.widen();
        film.cue().await;
        film.wait(seconds).await;
        let lesson = film.play.ledger().lessons().unwrap().remove(0);
        film.play.ledger().comment(lesson.id, "自分が足したときは？", None, film.now).unwrap().unwrap();
        film.wait(60).await;
        assert_eq!(film.pull(41).done, Step::Qa, "asked after {seconds} seconds");
    }
}

#[test]
fn the_command_reads_its_words() {
    let words = |text: &str| text.split_whitespace().map(str::to_string).collect::<Vec<_>>();
    let parsed = |text: &str| parse(&words(text)).ok();
    assert_eq!(parsed("start"), Some((Action::Start { scene: Scene::Whole, port: PORT, opens_app: true }, None)));
    let action = Action::Start { scene: Scene::S4, port: 50_000, opens_app: false };
    assert_eq!(parsed("start s4 --no-app --port 50000 --folder /x"), Some((action, Some("/x".into()))));
    assert_eq!(parsed("next"), Some((Action::Next, None)));
    assert_eq!(parsed("stop --folder /x"), Some((Action::Stop, Some("/x".into()))));
    for wrong in ["", "start S12", "start --port", "start S1 S2", "next --port 1", "stop --no-app", "begin"] {
        assert_eq!(parsed(wrong), None, "{wrong}");
    }
}

fn names(path: &std::path::Path) -> Vec<String> {
    let entries = std::fs::read_dir(path).unwrap();
    let mut names: Vec<String> = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn a_folder_with_other_files_is_refused_and_kept() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("folder");
    let folder = folder_at(&path).unwrap();
    folder.check().unwrap();
    std::fs::create_dir(&path).unwrap();
    folder.check().unwrap();
    std::fs::write(path.join("stage.db"), "mine").unwrap();
    assert!(folder.check().is_err());
    folder.clear().unwrap();
    assert_eq!(names(&path), ["stage.db"]);
}

#[test]
fn clearing_deletes_only_what_the_filming_made() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("folder");
    let folder = folder_at(&path).unwrap();
    folder.mark(&Marker::new(50_000).unwrap()).unwrap();
    for name in ["stage.db", "stage.db-wal", "stage.db-shm", "app-key", "notes.txt"] {
        std::fs::write(path.join(name), "x").unwrap();
    }
    folder.check().unwrap();
    folder.clear().unwrap();
    assert_eq!(names(&path), ["notes.txt"]);
    std::fs::remove_file(path.join("notes.txt")).unwrap();
    folder.mark(&Marker::new(50_000).unwrap()).unwrap();
    folder.clear().unwrap();
    assert!(!path.exists());
}

#[test]
fn the_folder_of_the_usual_service_is_refused_behind_a_link_too() {
    let usual = config::usual_database_path().unwrap();
    let usual = usual.parent().unwrap();
    assert!(folder_at(usual).is_err());
    assert!(folder_at(&usual.join("film")).is_err());
    if usual.exists() {
        let directory = tempfile::tempdir().unwrap();
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(usual, &link).unwrap();
        assert!(folder_at(&link).is_err());
    }
}

#[tokio::test]
async fn an_older_project_shows_where_its_time_went() {
    let film = Film::start(Scene::Whole).await;
    let build = film.work("実装: 操作の履歴を残す");
    let states = |changes: &[crate::timeline::TaskChange]| {
        let mut tasks = Vec::<(i64, Vec<TaskState>)>::new();
        for change in changes {
            match tasks.last_mut().filter(|(task, _)| *task == change.task) {
                Some((_, states)) => states.push(change.state),
                None => tasks.push((change.task, vec![change.state])),
            }
        }
        tasks.into_iter().map(|(_, states)| states).collect::<Vec<_>>()
    };
    let times = film.play.ledger().times(build.id).unwrap();
    use TaskState::{Done, Running, Waiting};
    let running_from =
        |mut states: Vec<TaskState>| states.split_off(states.iter().position(|state| *state == Running).unwrap());
    let states: Vec<Vec<TaskState>> = states(&times.tasks).into_iter().map(running_from).collect();
    assert_eq!(states[0], [Running, Done]);
    assert_eq!([states[1].first(), states[1].last()], [Some(&Running), Some(&Done)]);
    assert!(states[1].contains(&Waiting), "nobody waited for the user: {:?}", states[1]);
    assert_eq!(states[2], [Running, Done]);
    assert_eq!(film.open_questions().len(), 0);
}
