//! Pull requests that go to the work of the agent that asks for them, once the user has said so.
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::build;
use crate::closing;
use crate::config::Config;
use crate::delivery::{self, Block, NewPull, Step};
use crate::github::{Gh, PullSource};
use crate::last_step::LastStep;
use crate::ledger::{CheckState, DeliveryKind, Ledger, PullKey, PullState, PullStatus, insert_pull, save_status};
use crate::projects::{TaskState, WorkKind};
use crate::questions::{self, Answer, Choice, NewQuestion, Panel, Prompt, Question, QuestionKind, QuestionState, word};
use crate::routing;

/// From another work.
pub const MOVE: &str = "移す";
/// One that no work has.
pub const ADD: &str = "加える";
pub const KEEP: &str = "今のままにする";
pub(crate) const UNSURE: &str =
    "いまは GitHub で PR の状態を確かめられないので、受け付けられません。少し待ってから、もう一度答えてください";
/// Titles of pull requests and names of works stand in the title of the card.
const NAME_LENGTH: usize = 60;
const REASON_LENGTH: usize = 1_000;

/// The pull request is the one of the question, and it goes to the work that asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct MovePlan {
    /// The work that had it when the agent asked. None when no work did.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub from: Option<i64>,
    /// How far the card says that it goes.
    pub reach: Step,
    /// What the answer brought about. None before the answer, and when the user did not choose to move it.
    #[serde(default)]
    pub outcome: Option<MoveOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct MoveOutcome {
    pub is_moved: bool,
    /// For the user and for the agent.
    pub text: String,
}

/// What GitHub just said about a pull request, and what the settings allow for it.
#[derive(Debug, Clone)]
pub struct Look {
    pub pull: PullKey,
    pub status: PullStatus,
    pub reach: Step,
    pub last: LastStep,
}

impl Look {
    pub fn new(pull: PullKey, status: PullStatus, config: &Config) -> Look {
        let policy = config.policy(&pull.repo);
        let last = policy.last_for(&status, &[]);
        Look { pull, status, reach: policy.reach, last }
    }
}

/// Looks at a pull request before an answer moves it. The default never sees anything.
#[derive(Default)]
pub struct Lookout(Option<Config>);

impl Lookout {
    pub fn new(config: Config) -> Lookout {
        Lookout(Some(config))
    }

    pub(crate) async fn look(&self, pull: &PullKey) -> Result<Look> {
        let config = self.0.as_ref().context("nothing is read while filming")?;
        let github = Gh { path: config.gh_path.clone(), can_write: false };
        let found = github.status(std::slice::from_ref(pull)).await?;
        let (_, status) =
            found.into_iter().find(|(found, _)| found == pull).with_context(|| format!("GitHub has no {pull}"))?;
        Ok(Look::new(pull.clone(), status, config))
    }
}

/// How hanabotti knows the pull request.
struct Registered {
    pull: PullKey,
    work: i64,
    name: String,
    reach: Step,
    /// Null until GitHub was read once.
    status: Option<PullStatus>,
}

fn registered(connection: &Connection, pull: &PullKey) -> Result<Option<Registered>> {
    let sql = "SELECT pulls.repo, pulls.number, works.id, works.name, pulls.reach, pulls.last, pulls.status
               FROM pulls JOIN works ON works.id = work WHERE repo = ?1 COLLATE NOCASE AND number = ?2";
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query(params![pull.repo, pull.number])?;
    let Some(row) = rows.next()? else { return Ok(None) };
    let (reach, last): (Step, Step) = (row.get(4)?, row.get(5)?);
    let status: Option<String> = row.get(6)?;
    Ok(Some(Registered {
        pull: PullKey { repo: row.get(0)?, number: row.get(1)? },
        work: row.get(2)?,
        name: row.get(3)?,
        reach: reach.min(last),
        status: status.map(|status| serde_json::from_str(&status)).transpose()?,
    }))
}

/// Why a pull request does not go to the work.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Obstacle {
    /// The work holds no pull requests.
    NoPulls,
    NotOpen,
    Own,
    HasAgent {
        work: i64,
        name: String,
    },
    /// The last agent may still run, because its tab has not closed.
    TabLeft {
        work: i64,
        name: String,
    },
    /// No work has it, and it is no older than the work.
    New,
    Asked {
        question: i64,
    },
    /// It went to another work after the question.
    Elsewhere {
        name: String,
    },
    /// Its work was removed after the question.
    Gone,
}

impl Obstacle {
    fn for_agent(&self, pull: &PullKey) -> String {
        match self {
            Obstacle::NoPulls => "only a build, or a work without a project, can have pull requests".into(),
            Obstacle::NotOpen => format!("{pull} is not open"),
            Obstacle::Own => format!("{pull} belongs to your work already"),
            Obstacle::HasAgent { work, name } => format!(
                "{pull} belongs to work {work} \"{}\", which has an agent. Talk to that agent with \"hanabotti tell --to {work}\"",
                plain(name)
            ),
            Obstacle::TabLeft { work, name } => format!(
                "the tab of the last agent of work {work} \"{}\" has not closed yet, so that agent may still change {pull}. Try again later",
                plain(name)
            ),
            Obstacle::New => format!("{pull} is no older than your work. Add it with \"hanabotti pr add {pull}\""),
            Obstacle::Asked { question } => {
                format!("the question {question} about {pull} waits for the user. Try again after the answer")
            }
            Obstacle::Elsewhere { name } => format!("{pull} belongs to \"{}\" now", plain(name)),
            Obstacle::Gone => format!("the work that had {pull} is gone"),
        }
    }

    fn for_user(&self) -> String {
        match self {
            Obstacle::NoPulls => "この仕事は PR を持てない".into(),
            Obstacle::NotOpen => "PR が、もう開いていない".into(),
            Obstacle::Own => "PR は、もうこの仕事にある".into(),
            Obstacle::HasAgent { name, .. } => format!("いまの仕事「{}」に、エージェントが付いた", plain(name)),
            Obstacle::TabLeft { name, .. } => {
                format!("いまの仕事「{}」の前のエージェントのタブが、まだ閉じていない", plain(name))
            }
            Obstacle::New => "PR が、この仕事より新しい。エージェントが自分で足せる".into(),
            Obstacle::Asked { question } => format!("同じ PR についての質問 {question} が、答えを待っている"),
            Obstacle::Elsewhere { name } => format!("PR が、別の仕事「{}」に移っている", plain(name)),
            Obstacle::Gone => "PR のあった仕事が、片付けられた".into(),
        }
    }
}

/// One line without what nobody can see. The words come from GitHub, or from an agent.
fn plain(text: &str) -> String {
    let visible: String = text
        .chars()
        .map(|letter| if letter.is_whitespace() { ' ' } else { letter })
        .filter(|letter| !questions::is_invisible(*letter))
        .collect();
    let line = visible.split(' ').filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ");
    if line.chars().count() <= NAME_LENGTH {
        return line;
    }
    line.chars().take(NAME_LENGTH - 1).chain(['…']).collect()
}

/// An open question about this pull request alone or among others. Those about its checks and its merge end with the move,
/// and a draft waits for something else.
fn open_question(connection: &Connection, pull: &PullKey, except: Option<i64>) -> Result<Option<i64>> {
    let sql = "SELECT id FROM questions WHERE state = 'open' AND id IS NOT ?3 AND kind IN ('question', 'move')
               AND ((json_extract(content, '$.pull.repo') = ?1 COLLATE NOCASE AND json_extract(content, '$.pull.number') = ?2)
                    OR EXISTS (SELECT 1 FROM json_each(questions.stops) WHERE value = ?1 || '#' || ?2 COLLATE NOCASE))
               ORDER BY id LIMIT 1";
    Ok(connection.query_row(sql, params![pull.repo, pull.number, except], |row| row.get(0)).optional()?)
}

/// The same when the agent asks and when the user answers. `asking` is the question that is answered.
fn obstacle(
    connection: &Connection,
    work: i64,
    registered: Option<&Registered>,
    look: &Look,
    asking: Option<i64>,
) -> Result<Option<Obstacle>> {
    let kind: WorkKind = connection.query_row("SELECT kind FROM works WHERE id = ?1", [work], |row| row.get(0))?;
    if !matches!(kind, WorkKind::Build | WorkKind::Single) {
        return Ok(Some(Obstacle::NoPulls));
    }
    if look.status.state != PullState::Open {
        return Ok(Some(Obstacle::NotOpen));
    }
    match registered {
        Some(registered) if registered.work == work => return Ok(Some(Obstacle::Own)),
        Some(Registered { work, name, .. }) => {
            let has = |condition: &str| -> Result<bool> {
                let sql = format!("SELECT EXISTS (SELECT 1 FROM sessions WHERE work = ?1 AND {condition})");
                Ok(connection.query_row(&sql, [work], |row| row.get(0))?)
            };
            // One that restarts has not ended.
            if has("ended_at IS NULL")? {
                return Ok(Some(Obstacle::HasAgent { work: *work, name: name.clone() }));
            }
            if has("closing IS NOT NULL")? {
                return Ok(Some(Obstacle::TabLeft { work: *work, name: name.clone() }));
            }
        }
        None if delivery::is_newer(connection, work, &look.status.created_at)? => return Ok(Some(Obstacle::New)),
        None => {}
    }
    Ok(open_question(connection, &look.pull, asking)?.map(|question| Obstacle::Asked { question }))
}

/// How far the pull request goes in the work: as far as a new one that its agent adds, within the settings.
fn reach_in(connection: &Connection, work: i64, look: &Look) -> Result<Step> {
    // Where the user chose nothing for the work, a new one follows one of the same repository. Nobody named which, so
    // the most careful one counts.
    let least = || -> Result<Option<Step>> {
        let reaches: Vec<(Step, Step)> = connection
            .prepare("SELECT reach, last FROM pulls WHERE work = ?1 AND repo = ?2 COLLATE NOCASE")?
            .query_map(params![work, look.pull.repo], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(reaches.into_iter().map(|(reach, last)| reach.min(last)).min())
    };
    let chosen = match delivery::chosen_reach(connection, work)? {
        Some(reach) => reach,
        None => least()?.unwrap_or(Step::Pull),
    };
    Ok(chosen.min(look.reach).min(look.last.last))
}

fn step_name(step: Step) -> &'static str {
    match step {
        Step::Pull => "PR の作成",
        Step::Merge => "マージ",
        Step::Dev => "dev 環境での確認",
        Step::Qa => "QA 環境での確認",
    }
}

/// After a Japanese word, Latin letters stand apart.
fn up_to(before: &str, reach: Step) -> String {
    let name = step_name(reach);
    let space = if name.starts_with(|letter: char| letter.is_ascii()) { " " } else { "" };
    format!("{before}{space}{name}まで")
}

fn range(reach: Step) -> String {
    match reach {
        Step::Pull => "PR の作成まで。マージはしない".into(),
        reach => format!("{}まで自動で進む", step_name(reach)),
    }
}

/// Whether nothing but its records is left in the work without this pull request.
fn is_empty_without(connection: &Connection, work: i64, pull: &PullKey) -> Result<bool> {
    let sql = "SELECT project IS NULL AND closed_at IS NULL
                   AND NOT EXISTS (SELECT 1 FROM pulls WHERE work = works.id AND NOT (repo = ?2 AND number = ?3))
                   AND NOT EXISTS (SELECT 1 FROM tasks WHERE work = works.id AND state <> ?4)
                   AND NOT EXISTS (SELECT 1 FROM sessions WHERE work = works.id AND ended_at IS NULL)
               FROM works WHERE id = ?1";
    Ok(connection.query_row(sql, params![work, pull.repo, pull.number, TaskState::Done], |row| row.get(0))?)
}

struct Card<'a> {
    work: &'a str,
    look: &'a Look,
    /// The work that has it.
    from: Option<&'a Registered>,
    /// What becomes of that work.
    rest: &'a str,
    reach: Step,
    reason: &'a str,
}

/// The words are fixed, because one of the choices moves the pull request.
fn about_move(card: &Card<'_>) -> NewQuestion {
    let Card { work, look, from, rest, reach, reason } = *card;
    let (label, asking, after) = match from {
        Some(_) => (MOVE, "移しますか", "移した後"),
        None => (ADD, "加えますか", "加えた後"),
    };
    let name = look.pull.repo.split_once('/').map_or(look.pull.repo.as_str(), |(_, name)| name);
    let title = Some(plain(&look.status.title)).filter(|title| !title.is_empty());
    let title = title.map(|title| format!("（{title}）")).unwrap_or_default();
    let title = format!("PR {name}#{}{title}を、仕事「{}」へ{asking}", look.pull.number, plain(work));
    let background = match from {
        Some(from) => format!(
            "この PR は、いま仕事「{}」にある。その仕事には、動いているエージェントがいない。",
            plain(&from.name)
        ),
        None => {
            "この PR は、どの仕事にも登録されていない。この仕事より前に作られたので、エージェントは自分で足せない。"
                .into()
        }
    };
    let now = from.map_or(Step::Pull, |from| from.reach);
    let widened = if reach > now { format!("（{}）", up_to("いまは", now)) } else { String::new() };
    let detail = match reach {
        Step::Pull => format!("自動で進むのは、PR の作成まで{widened}。マージはしない"),
        reach => format!("{}{widened}。ただし、この仕事のエージェントが確かめ直すまで、マージはしない", range(reach)),
    };
    let row = |name: &str, text: &str| (name.to_string(), text.to_string());
    let mut rows = vec![row("自動で進む範囲", &range(reach))];
    if from.is_some() {
        rows.push(row("元の仕事", rest));
    }
    NewQuestion {
        kind: QuestionKind::Move,
        pull: Some(look.pull.clone()),
        title: title.clone(),
        effect: format!("{label}と、この仕事のエージェントが引き受ける。{}", up_to("範囲は", reach)),
        background,
        advice: String::new(),
        prompts: vec![Prompt {
            text: title,
            choices: vec![
                Choice { label: label.into(), detail },
                Choice {
                    label: KEEP.into(), detail: "何も変えない。文を添えるとエージェントに届く".into()
                },
            ],
            is_multiple: false,
        }],
        panels: vec![
            Panel { title: after.into(), rows },
            // Apart from the words of hanabotti, because nobody has checked it.
            Panel { title: "頼んだエージェントの言葉".into(), rows: vec![row("理由", reason)] },
        ],
        draft: None,
        build: None,
        moving: Some(MovePlan { from: from.map(|from| from.work), reach, outcome: None }),
        depth: None,
        follows: None,
        tool: None,
        blocks: None,
        action: None,
        same_as: None,
    }
    .blocking("この PR の引き受け")
}

/// The pull request that the answer moves, if it does.
pub(crate) fn pull_to_move<'a>(question: &'a Question, answer: &Answer) -> Option<&'a PullKey> {
    let Answer::Prompts(answers) = answer else { return None };
    let is_yes = answers.iter().flat_map(|answer| &answer.choices).any(|choice| choice == MOVE || choice == ADD);
    question.content.pull.as_ref().filter(|_| is_yes && question.content.kind == QuestionKind::Move)
}

/// What the agent does after the answer.
pub(crate) fn rule(plan: &MovePlan) -> &'static str {
    match &plan.outcome {
        Some(MoveOutcome { is_moved: true, .. }) => {
            "result は、hanabotti がしたこと。PR は、いまこの仕事にある。準備完了は取り消してあるので、ブランチ、CI、コメントを確かめ、\
             マージ前の手順を済ませてから pr explain と pr ready を実行する。それまでマージされない。実装なら、入っている作業を pr tasks で付ける。\
             前の仕事の記録は hanabotti search で探せる"
        }
        Some(MoveOutcome { is_moved: false, .. }) => {
            "result は、オーナーが選んだのに移さなかった理由。PR はこの仕事のものではないので、手を付けない。まだ要るなら、理由が無くなってから pr move で聞き直す"
        }
        None => {
            "オーナーは、移すことを選ばなかった。PR はこの仕事のものではないので、手を付けない。user_text があれば、それに従って次にすることを決める。\
             移してよいという文でも PR は移っていないので、要るなら pr move で聞き直す"
        }
    }
}

/// Moves the pull request if the user chose that and nothing speaks against it any more. Keeps what came of it.
pub(crate) fn settle(
    connection: &Connection,
    question: &Question,
    answer: &Answer,
    look: Option<&Look>,
    now: i64,
) -> Result<()> {
    let Some(pull) = pull_to_move(question, answer) else { return Ok(()) };
    let look = look.filter(|look| look.pull == *pull).context("nobody has looked at the pull request")?;
    let plan = question.content.moving.as_ref().context("the question names no plan")?;
    let found = registered(connection, pull)?;
    let is_as_before = found.as_ref().map(|found| found.work) == plan.from;
    let obstacle = match &found {
        Some(found) if !is_as_before && found.work != question.work => {
            Some(Obstacle::Elsewhere { name: found.name.clone() })
        }
        None if !is_as_before => Some(Obstacle::Gone),
        found => obstacle(connection, question.work, found.as_ref(), look, Some(question.id))?,
    };
    let outcome = match obstacle {
        Some(obstacle) => {
            let label = if plan.from.is_some() { "移さなかった" } else { "加えなかった" };
            MoveOutcome { is_moved: false, text: format!("{label}。{}", obstacle.for_user()) }
        }
        None => MoveOutcome { is_moved: true, text: carry_out(connection, question, plan, found.as_ref(), look, now)? },
    };
    let moving = Some(MovePlan { outcome: Some(outcome), ..plan.clone() });
    let content = NewQuestion { moving, ..question.content.clone() };
    let sql = "UPDATE questions SET content = ?2 WHERE id = ?1";
    connection.execute(sql, params![question.id, serde_json::to_string(&content)?])?;
    Ok(())
}

/// Returns what the user and the agent hear about it.
fn carry_out(
    connection: &Connection,
    question: &Question,
    plan: &MovePlan,
    from: Option<&Registered>,
    look: &Look,
    now: i64,
) -> Result<String> {
    let Look { pull, status, last, .. } = look;
    let reach = plan.reach.min(reach_in(connection, question.work, look)?);
    let mut texts = vec![];
    let Some(from) = from else {
        let new = NewPull { reach, last: last.clone(), ..NewPull::new(pull.clone(), None) };
        insert_pull(connection, question.work, &new)?;
        save_status(connection, pull, status, &[], now)?;
        texts.push(format!("加えた。{}", up_to("範囲は", reach)));
        texts.extend(failing(status));
        return Ok(texts.join("。"));
    };
    let earlier = build::waits_for(connection, pull)?;
    take_over(connection, question.work, from, reach, last, now)?;
    let mut status = status.clone();
    status.fill_conflict(from.status.as_ref());
    save_status(connection, pull, &status, &[], now)?;
    texts.push(format!("移した。{}", up_to("範囲は", reach)));
    let is_closed = closing::is_closed(connection, from.work)?;
    if !is_closed && is_empty_without(connection, from.work, pull)? {
        closing::close(connection, from.work, now)?;
        texts.push(format!(
            "元の仕事「{}」は、することが無くなったので終えた。記録は残り、再開できる",
            plain(&from.name)
        ));
    } else if !is_closed {
        leave_word(connection, question, from, now)?;
    }
    texts.extend(failing(&status));
    if !earlier.is_empty() {
        let names: Vec<String> = earlier.iter().map(PullKey::to_string).collect();
        texts.push(format!("先にマージする決まりだった {} を待つことは、やめた", names.join("、")));
    }
    Ok(texts.join("。"))
}

/// The agent hears of a check that failed too often only from here, because the user is asked about that one.
fn failing(status: &PullStatus) -> Option<String> {
    let names = status.checks.iter().filter(|check| check.state == CheckState::Failed);
    let names: Vec<String> = names.map(|check| plain(&check.name)).collect();
    (!names.is_empty()).then(|| format!("いま失敗している CI: {}", names.join("、")))
}

/// Gives the pull request to the work. What it is and what was seen of it stays. What the last agent said about it, and
/// what tied it to the last work, goes.
fn take_over(
    connection: &Connection,
    work: i64,
    from: &Registered,
    reach: Step,
    last: &LastStep,
    now: i64,
) -> Result<()> {
    let pull = &from.pull;
    let key = params![pull.repo, pull.number];
    // Before the move, because the answers of the user are told from the rest by their questions. The next look at GitHub
    // asks again in the new work, if it still has to.
    connection.execute(
        "UPDATE questions SET state = 'closed', ended_at = ?3 WHERE state = 'open' AND kind IN ('stuck', 'merge_failed')
         AND json_extract(content, '$.pull.repo') = ?1 AND json_extract(content, '$.pull.number') = ?2",
        params![pull.repo, pull.number, now],
    )?;
    connection.execute("DELETE FROM task_pulls WHERE repo = ?1 AND number = ?2", key)?;
    // Its new agent did not choose the order, and may not know that something else has to merge first.
    connection.execute("DELETE FROM pull_needs WHERE repo = ?1 AND number = ?2", key)?;
    hand_over_news(connection, work, from, now)?;
    // The commit that hanabotti tried to merge stays, so that nothing tries it again without the user.
    connection.execute(
        "UPDATE pulls SET work = ?3, reach = ?4, reach_by = 'work', last = ?5, last_reason = ?7, allowed_paths = NULL, is_ended = 0, ready_head = NULL, without_ci = NULL,
             merge_block = ?6, wake_at = NULL, notified_reach = NULL, doing = '', doing_at = NULL
         WHERE repo = ?1 AND number = ?2",
        params![pull.repo, pull.number, work, word(&reach)?, word(&last.last)?, word(&Block::NotReady)?, last.reason_text()?],
    )?;
    build::go_on(connection, work)?;
    Ok(())
}

/// What the last work got about the pull request.
fn hand_over_news(connection: &Connection, work: i64, from: &Registered, now: i64) -> Result<()> {
    let pull = &from.pull;
    routing::move_comments(connection, pull, from.work, work, now)?;
    // The words of the user that nobody has read or finished with.
    connection.execute(
        "UPDATE deliveries SET work = ?4, created_at = ?5, read_at = NULL, handled_at = NULL, wake_count = 0
         WHERE work = ?3 AND repo = ?1 AND number = ?2 AND handled_at IS NULL AND kind = ?6
         AND question IN (SELECT id FROM questions WHERE kind IN ('question', 'stuck', 'merge_failed'))",
        params![pull.repo, pull.number, from.work, work, now, serde_json::to_string(&DeliveryKind::Answered)?],
    )?;
    // The next look at GitHub tells the new work what is still true, which works only with a free source_id.
    let kinds = [
        DeliveryKind::CiFailed,
        DeliveryKind::CiPassed,
        DeliveryKind::Conflict,
        DeliveryKind::Merged,
        DeliveryKind::Closed,
        DeliveryKind::Resume,
    ];
    for kind in kinds {
        connection.execute(
            "UPDATE deliveries SET source_id = 'moved:' || id || ':' || source_id, read_at = ifnull(read_at, ?4),
                 handled_at = ifnull(handled_at, ?4)
             WHERE work = ?3 AND repo = ?1 AND number = ?2 AND kind = ?5 AND source_id NOT LIKE 'moved:%'",
            params![pull.repo, pull.number, from.work, now, serde_json::to_string(&kind)?],
        )?;
    }
    Ok(())
}

/// Tells the next agent of the last work, which goes on. A build of a project whose tasks are all done has nothing left
/// to do, although no pull request of its own shows that any more.
fn leave_word(connection: &Connection, question: &Question, from: &Registered, now: i64) -> Result<()> {
    connection.execute(
        "UPDATE works SET finished_at = ?2 WHERE id = ?1 AND kind = ?3 AND finished_at IS NULL
         AND NOT EXISTS (SELECT 1 FROM pulls WHERE work = works.id)
         AND EXISTS (SELECT 1 FROM tasks WHERE work = works.id)
         AND NOT EXISTS (SELECT 1 FROM tasks WHERE work = works.id AND state <> ?4)",
        params![from.work, now, WorkKind::Build, TaskState::Done],
    )?;
    let reason = format!(
        "{} は、オーナーの答えで仕事 {} に移った。この仕事では扱わない。残っている作業と PR があれば続ける",
        from.pull, question.work
    );
    build::nudge(connection, from.work, &format!("moved-away:{}", question.id), &reason, now)
}

impl Ledger {
    /// Asks the user whether the pull request goes to the work of the agent.
    pub fn ask_to_move(&mut self, session: i64, look: &Look, reason: &str, now: i64) -> Result<i64> {
        let reason = reason.trim();
        if reason.is_empty() {
            bail!("reason must not be empty");
        }
        if reason.chars().count() > REASON_LENGTH {
            bail!("say the reason in up to {REASON_LENGTH} letters");
        }
        if reason.contains(|letter: char| letter != '\n' && questions::is_invisible(letter)) {
            bail!("the reason has invisible characters");
        }
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let own = "SELECT works.id, name FROM sessions JOIN works ON works.id = work
                   WHERE sessions.id = ?1 AND ended_at IS NULL";
        let own: Option<(i64, String)> =
            transaction.query_row(own, [session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        let (work, name) = own.context("the agent has ended")?;
        let from = registered(&transaction, &look.pull)?;
        // The spelling that the records have.
        let pull = from.as_ref().map_or(&look.pull, |from| &from.pull).clone();
        let look = &Look { pull, ..look.clone() };
        if let Some(obstacle) = obstacle(&transaction, work, from.as_ref(), look, None)? {
            bail!("{}", obstacle.for_agent(&look.pull));
        }
        let rest = match &from {
            None => "",
            Some(from) if closing::is_closed(&transaction, from.work)? => "もう終えてある",
            Some(from) if is_empty_without(&transaction, from.work, &look.pull)? => {
                "PR も、終わっていない作業も無くなるので、終える。記録は残り、再開できる"
            }
            Some(from) if build::project_of(&transaction, from.work)?.is_some() => "案件の実装なので、終えずに残す",
            Some(_) => "ほかの PR か、終わっていない作業があるので、終えずに残す",
        };
        let reach = reach_in(&transaction, work, look)?;
        let card = Card { work: &name, look, from: from.as_ref(), rest, reach, reason };
        let id = questions::insert(&transaction, work, None, &about_move(&card), None, now)?;
        transaction.commit()?;
        Ok(id.expect("a question without a source is always new"))
    }

    /// The pull request that GitHub has to be asked about before this answer.
    pub fn pull_to_look_at(&self, question: i64, answer: &Answer) -> Result<Option<PullKey>> {
        let question = self.question(question)?.filter(|question| question.state == QuestionState::Open);
        Ok(question.and_then(|question| pull_to_move(&question, answer).cloned()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::build::Message;
    use crate::build::tests::{building, handle};
    use crate::config::tests::config;
    use crate::ledger::tests::{ledger, pull, status};
    use crate::ledger::{Delivery, NewDelivery};
    use crate::projects::{NewTask, Phase};
    use crate::questions::{Author, LOOK_MYSELF, PromptAnswer, Refused, TRY_AGAIN, tests::sorting};

    /// Works in tests begin in 1970.
    const OLD: &str = "1960-01-01T00:00:00Z";
    const NEW: &str = "2999-01-01T00:00:00Z";
    const LATER: i64 = 10_000_000;

    fn open(checks: &[(&str, CheckState)]) -> PullStatus {
        PullStatus { created_at: OLD.into(), ..status("a", checks) }
    }

    fn green() -> PullStatus {
        open(&[("unit", CheckState::Passed)])
    }

    fn look(status: PullStatus) -> Look {
        Look { pull: pull(1), status, reach: Step::Qa, last: LastStep::of_repository(Step::Qa) }
    }

    fn chosen(label: &str) -> Answer {
        Answer::Prompts(vec![PromptAnswer { choices: vec![label.into()], text: String::new() }])
    }

    fn words(text: &str) -> Answer {
        Answer::Prompts(vec![PromptAnswer { choices: vec![], text: text.into() }])
    }

    /// The agent of a work that has only merged to its name.
    struct Scene {
        ledger: Ledger,
        /// Has the pull request 1, and no agent.
        from: i64,
        /// A build without a project, whose agent asks.
        to: i64,
        session: i64,
        _directory: tempfile::TempDir,
    }

    impl Scene {
        fn new(reach: Step) -> Scene {
            let (directory, mut ledger) = ledger();
            let new = NewPull { reach: Step::Merge, ..NewPull::new(pull(1), Some("DEMO-1".into())) };
            let from = ledger.register("Old list", &[new], 1).unwrap();
            let to = ledger.add_build("Filter", "Users can filter", &[], reach, Author::User, 1).unwrap();
            let session = ledger.add_session(to, Path::new("/w/app"), 1).unwrap();
            handle(&mut ledger, session);
            Scene { ledger, from, to, session, _directory: directory }
        }

        fn ask(&mut self) -> i64 {
            self.ledger.ask_to_move(self.session, &look(green()), "The rest of the filter is there", 5).unwrap()
        }

        fn refusal(&mut self, look: &Look) -> String {
            self.ledger.ask_to_move(self.session, look, "Because", 5).unwrap_err().to_string()
        }

        fn answer(&mut self, question: i64, answer: &Answer, look: &Look) -> Option<MoveOutcome> {
            self.ledger.answer_after_look(question, &[question], answer, &[], Some(look), 6).unwrap().unwrap();
            self.outcome(question)
        }

        fn outcome(&self, question: i64) -> Option<MoveOutcome> {
            self.ledger.question(question).unwrap().unwrap().content.moving.unwrap().outcome
        }

        fn moved(&mut self) -> String {
            let question = self.ask();
            let outcome = self.answer(question, &chosen(MOVE), &look(green())).unwrap();
            assert!(outcome.is_moved, "{}", outcome.text);
            outcome.text
        }

        fn owner(&self, number: u32) -> Option<i64> {
            registered(&self.ledger.connection, &pull(number)).unwrap().map(|found| found.work)
        }

        fn inbox(&mut self) -> Vec<Delivery> {
            self.ledger.read_inbox(self.session, 8).unwrap()
        }

        fn reach(&self) -> Step {
            registered(&self.ledger.connection, &pull(1)).unwrap().unwrap().reach
        }

        fn count(&self, sql: &str) -> i64 {
            self.ledger.connection.query_row(sql, [], |row| row.get(0)).unwrap()
        }

        fn is_closed(&self, work: i64) -> bool {
            closing::is_closed(&self.ledger.connection, work).unwrap()
        }

        /// Whether the last two looks at GitHub let it merge.
        fn can_merge(&mut self) -> bool {
            self.ledger.move_on(&pull(1), Some(&green()), &green(), &[], LATER).unwrap()
        }
    }

    #[test]
    fn pull_of_a_work_without_an_agent_moves_and_that_work_ends() {
        let mut scene = Scene::new(Step::Qa);
        scene.ledger.record_checks(&pull(1), &open(&[("unit", CheckState::Failed)]), 3).unwrap();
        let text = scene.moved();
        assert!(
            text.contains("移した。範囲は QA 環境での確認まで") && text.contains("元の仕事「Old list」は"),
            "{text}"
        );
        assert_eq!(
            (scene.owner(1), scene.is_closed(scene.from), scene.is_closed(scene.to)),
            (Some(scene.to), true, false)
        );
        assert_eq!(scene.count("SELECT count(*) FROM pulls WHERE ticket = 'DEMO-1'"), 1);
        assert_eq!(scene.count("SELECT count(*) FROM failures"), 1, "the failures still count");
        let news = scene.inbox();
        assert_eq!(news.iter().map(|one| one.kind).collect::<Vec<_>>(), [DeliveryKind::Answered]);
        scene.ledger.reopen_work(scene.from, 9).unwrap().unwrap();
        assert!(!scene.is_closed(scene.from));
        assert_eq!(scene.owner(1), Some(scene.to));
    }

    #[test]
    fn work_with_something_left_does_not_end() {
        let mut other_pull = Scene::new(Step::Qa);
        other_pull.ledger.add_pull(other_pull.from, &pull(2), None).unwrap();
        let mut open_task = Scene::new(Step::Qa);
        let task = NewTask { title: "Sort".into(), ..NewTask::default() };
        open_task.ledger.add_task(open_task.from, &task, 2).unwrap();
        for mut scene in [other_pull, open_task] {
            let text = scene.moved();
            assert!(!text.contains("終えた"), "{text}");
            assert!(!scene.is_closed(scene.from));
            // Its next agent hears where the pull request went.
            let next = scene.ledger.add_session(scene.from, Path::new("/w/app"), 9).unwrap();
            let news = scene.ledger.read_inbox(next, 9).unwrap();
            assert!(news.iter().any(|one| one.detail.contains("acme/app#1")), "{news:?}");
        }
    }

    #[test]
    fn pull_of_a_work_that_has_ended_moves() {
        let mut scene = Scene::new(Step::Qa);
        scene.ledger.close_work(scene.from, 4).unwrap().unwrap();
        let question = scene.ask();
        let card = scene.ledger.question(question).unwrap().unwrap().content;
        assert!(card.panels[0].rows.contains(&("元の仕事".into(), "もう終えてある".into())));
        assert!(scene.answer(question, &chosen(MOVE), &look(green())).unwrap().is_moved);
        assert_eq!((scene.owner(1), scene.is_closed(scene.from)), (Some(scene.to), true));
    }

    #[test]
    fn older_pull_that_no_work_has_is_added() {
        let mut scene = Scene::new(Step::Dev);
        let old = Look { pull: pull(6), ..look(green()) };
        let question = scene.ledger.ask_to_move(scene.session, &old, "It is half done", 5).unwrap();
        let card = scene.ledger.question(question).unwrap().unwrap().content;
        assert_eq!(card.title, "PR app#6（Fix the label）を、仕事「Filter」へ加えますか");
        assert_eq!(card.prompts[0].choices.iter().map(|one| one.label.as_str()).collect::<Vec<_>>(), [ADD, KEEP]);
        assert!(
            card.prompts[0].choices[0].detail.starts_with("dev 環境での確認まで自動で進む（いまは PR の作成まで）")
        );
        let outcome = scene.answer(question, &chosen(ADD), &old).unwrap();
        assert!(outcome.is_moved && outcome.text.starts_with("加えた。"), "{}", outcome.text);
        assert_eq!((scene.owner(6), scene.owner(1)), (Some(scene.to), Some(scene.from)));
        assert!(!scene.is_closed(scene.from));
    }

    #[test]
    fn card_tells_what_moves_and_whose_words_are_whose() {
        let mut scene = Scene::new(Step::Qa);
        let title = format!("Fix\n\u{202e}the {}", "long ".repeat(30));
        let odd = look(PullStatus { title, ..green() });
        let question = scene.ledger.ask_to_move(scene.session, &odd, " The rest\nis there ", 5).unwrap();
        let card = scene.ledger.question(question).unwrap().unwrap();
        let content = card.content;
        assert!(content.title.starts_with("PR app#1（Fix the long long"), "{}", content.title);
        assert!(content.title.ends_with("…）を、仕事「Filter」へ移しますか") && content.title.chars().count() < 100);
        assert!(content.background.contains("Old list") && !content.background.contains("The rest"));
        assert_eq!(content.panels[1].rows, [("理由".to_string(), "The rest\nis there".to_string())]);
        assert!(content.panels[0].rows[0].1.contains("QA 環境での確認まで自動で進む"));
        assert!(content.panels[0].rows[1].1.contains("終える"));
        assert!(content.prompts[0].choices[0].detail.contains("（いまはマージまで）"));
        assert!(card.is_blocking);
        for reason in [" ".to_string(), "a\u{200b}b".into(), "a".repeat(REASON_LENGTH + 1)] {
            assert!(scene.ledger.ask_to_move(scene.session, &look(green()), &reason, 5).is_err());
        }
    }

    #[test]
    fn card_promises_no_more_when_the_range_stays() {
        let mut scene = Scene::new(Step::Pull);
        let question = scene.ask();
        let card = scene.ledger.question(question).unwrap().unwrap().content;
        assert_eq!(card.prompts[0].choices[0].detail, "自動で進むのは、PR の作成まで。マージはしない");
        // The settings of the repository are narrower than the work.
        let mut scene = Scene::new(Step::Qa);
        let narrow = Look { last: LastStep::of_repository(Step::Merge), ..look(green()) };
        let question = scene.ledger.ask_to_move(scene.session, &narrow, "Because", 5).unwrap();
        assert_eq!(scene.ledger.question(question).unwrap().unwrap().content.moving.unwrap().reach, Step::Merge);
    }

    #[test]
    fn asking_is_refused_with_the_reason() {
        let mut scene = Scene::new(Step::Qa);
        for state in [PullState::Closed, PullState::Merged] {
            assert!(scene.refusal(&look(PullStatus { state, ..green() })).contains("not open"));
        }
        let new = Look { pull: pull(7), ..look(PullStatus { created_at: NEW.into(), ..green() }) };
        assert!(scene.refusal(&new).contains("hanabotti pr add acme/app#7"));
        scene.ledger.add_pull(scene.to, &pull(2), None).unwrap();
        assert!(scene.refusal(&Look { pull: pull(2), ..look(green()) }).contains("your work already"));
        let question = scene.ask();
        assert!(scene.refusal(&look(green())).contains(&format!("the question {question}")));
        scene.ledger.withdraw(scene.session, question, 6).unwrap();
        let plain = NewQuestion { pull: None, ..sorting() };
        let theirs = scene.ledger.ask(scene.from, &plain, None, 6).unwrap().unwrap();
        scene.ask();
        assert_eq!(scene.ledger.question(theirs).unwrap().unwrap().state, QuestionState::Open);
    }

    #[test]
    fn question_ends_with_the_work_that_asks_and_outlives_its_agent() {
        let mut scene = Scene::new(Step::Qa);
        let question = scene.ask();
        scene.ledger.end_session(scene.session, 6).unwrap();
        assert!(scene.answer(question, &chosen(MOVE), &look(green())).unwrap().is_moved);
        let next = scene.ledger.add_session(scene.to, Path::new("/w/app"), 7).unwrap();
        let news = scene.ledger.read_inbox(next, 8).unwrap();
        assert!(news.iter().any(|one| one.question == Some(question)), "the next agent hears of it");
        let mut scene = Scene::new(Step::Qa);
        let question = scene.ask();
        scene.ledger.close_work(scene.to, 7).unwrap().unwrap();
        assert_eq!(scene.ledger.question(question).unwrap().unwrap().state, QuestionState::Closed);
        let answer = scene.ledger.answer_after_look(question, &[], &chosen(MOVE), &[], Some(&look(green())), 8);
        assert_eq!(answer.unwrap(), Err(Refused::NotOpen));
        assert_eq!(scene.owner(1), Some(scene.from));
    }

    #[test]
    fn open_question_about_the_pull_comes_first() {
        let mut scene = Scene::new(Step::Qa);
        let theirs = scene.ledger.ask(scene.from, &sorting(), None, 3).unwrap().unwrap();
        assert!(scene.refusal(&look(green())).contains(&format!("the question {theirs}")));
        scene.ledger.answer(theirs, &words("By date"), 4).unwrap().unwrap();
        scene.moved();
        // Nobody had read the words of the user about it.
        let questions: Vec<Option<i64>> = scene.inbox().iter().map(|one| one.question).collect();
        assert!(questions.contains(&Some(theirs)) && questions.len() == 2, "{questions:?}");
    }

    #[test]
    fn pull_of_a_work_with_an_agent_stays_there() {
        let mut scene = Scene::new(Step::Qa);
        let theirs = scene.ledger.add_session(scene.from, Path::new("/w/old"), 2).unwrap();
        let refusal = scene.refusal(&look(green()));
        assert!(refusal.contains(&format!("hanabotti tell --to {}", scene.from)), "{refusal}");
        scene.ledger.set_block(theirs, "block:1", "session:1").unwrap();
        scene.ledger.close_work(scene.from, 3).unwrap().unwrap();
        assert!(scene.refusal(&look(green())).contains("has not closed yet"));
        scene.ledger.note_closed_tab(theirs, true).unwrap();
        scene.ask();
    }

    #[test]
    fn only_works_with_pulls_ask() {
        let (_directory, mut ledger, project, build) = building();
        ledger.register("Old list", &[NewPull::new(pull(1), None)], 1).unwrap();
        let work = ledger.start_concierge(1).unwrap();
        let concierge = ledger.add_session(work, Path::new("/w"), 1).unwrap();
        for session in [project, concierge] {
            let refusal = ledger.ask_to_move(session, &look(green()), "Because", 5).unwrap_err().to_string();
            assert!(refusal.contains("only a build"), "{refusal}");
        }
        ledger.ask_to_move(build, &look(green()), "Because", 5).unwrap();
        ledger.end_session(build, 6).unwrap();
        assert!(ledger.ask_to_move(build, &look(green()), "Because", 6).is_err());
    }

    #[test]
    fn work_that_was_added_with_pulls_takes_over_as_far_as_they_go() {
        let (_directory, mut ledger) = ledger();
        ledger.register("Old list", &[NewPull::new(pull(1), None)], 1).unwrap();
        let far = |number, reach| NewPull { reach, ..NewPull::new(pull(number), None) };
        let own = ledger.register("List", &[far(2, Step::Dev), far(3, Step::Merge)], 1).unwrap();
        let session = ledger.add_session(own, Path::new("/w/app"), 1).unwrap();
        let other: PullKey = "acme/web#4".parse().unwrap();
        for (pull, reach) in [(pull(1), Step::Merge), (other, Step::Pull)] {
            let question = ledger.ask_to_move(session, &Look { pull, ..look(green()) }, "Because", 5).unwrap();
            assert_eq!(ledger.question(question).unwrap().unwrap().content.moving.unwrap().reach, reach);
        }
    }

    #[test]
    fn answer_moves_nothing_once_the_conditions_have_changed() {
        type Change = fn(&mut Scene) -> Look;
        let changes: [(Change, &str); 5] = [
            (
                |scene| {
                    scene.ledger.add_session(scene.from, Path::new("/w/old"), 5).unwrap();
                    look(green())
                },
                "エージェントが付いた",
            ),
            (|_| look(PullStatus { state: PullState::Closed, ..green() }), "もう開いていない"),
            (
                |scene| {
                    let other = scene.ledger.add_work("Elsewhere", 5).unwrap();
                    scene.ledger.connection.execute("UPDATE pulls SET work = ?1", [other]).unwrap();
                    look(green())
                },
                "別の仕事「Elsewhere」",
            ),
            (
                |scene| {
                    scene.ledger.connection.execute("UPDATE pulls SET work = ?1", [scene.to]).unwrap();
                    look(green())
                },
                "もうこの仕事にある",
            ),
            (
                |scene| {
                    scene.ledger.remove_work(scene.from, 5).unwrap();
                    look(green())
                },
                "片付けられた",
            ),
        ];
        for (change, reason) in changes {
            let mut scene = Scene::new(Step::Qa);
            let question = scene.ask();
            let look = change(&mut scene);
            let owner = scene.owner(1);
            let outcome = scene.answer(question, &chosen(MOVE), &look).unwrap();
            assert!(!outcome.is_moved && outcome.text.contains(reason), "{}", outcome.text);
            assert_eq!((scene.owner(1), scene.is_closed(scene.from)), (owner, false));
            let news = scene.inbox();
            assert_eq!(news.iter().map(|one| one.question).collect::<Vec<_>>(), [Some(question)]);
        }
    }

    #[test]
    fn words_alone_and_a_no_move_nothing() {
        for answer in [words("移していいよ"), chosen(KEEP)] {
            let mut scene = Scene::new(Step::Qa);
            scene.ledger.save_status(&pull(1), &green(), &[], 2).unwrap();
            scene.ledger.connection.execute("UPDATE pulls SET ready_head = 'a'", []).unwrap();
            let question = scene.ask();
            // GitHub is not needed for it.
            scene.ledger.answer(question, &answer, 6).unwrap().unwrap();
            assert_eq!((scene.owner(1), scene.outcome(question)), (Some(scene.from), None));
            assert_eq!(scene.count("SELECT count(*) FROM pulls WHERE ready_head = 'a'"), 1);
            assert_eq!(scene.inbox().iter().map(|one| one.kind).collect::<Vec<_>>(), [DeliveryKind::Answered]);
        }
    }

    #[test]
    fn question_stays_open_while_nobody_can_look_at_github() {
        let mut scene = Scene::new(Step::Qa);
        let question = scene.ask();
        assert_eq!(scene.ledger.pull_to_look_at(question, &chosen(MOVE)).unwrap(), Some(pull(1)));
        assert_eq!(scene.ledger.pull_to_look_at(question, &chosen(KEEP)).unwrap(), None);
        assert_eq!(scene.ledger.answer(question, &chosen(MOVE), 6).unwrap(), Err(Refused::Invalid(UNSURE)));
        assert_eq!(scene.ledger.question(question).unwrap().unwrap().state, QuestionState::Open);
        assert_eq!((scene.owner(1), scene.inbox().len()), (Some(scene.from), 0));
    }

    #[test]
    fn agent_never_answers_it_itself() {
        let mut scene = Scene::new(Step::Qa);
        let question = scene.ask();
        for answer in [chosen(MOVE), chosen(KEEP), words("Yes")] {
            assert!(scene.ledger.record_spoken(scene.session, question, &answer, 6).is_err());
        }
        assert_eq!(scene.ledger.question(question).unwrap().unwrap().state, QuestionState::Open);
        // A question of its own with the same words is none of these.
        let choices = vec![Choice { label: MOVE.into(), detail: String::new() }];
        let prompts = vec![Prompt { text: "May I?".into(), choices, is_multiple: false }];
        scene.ledger.withdraw(scene.session, question, 6).unwrap();
        let own = scene.ledger.ask(scene.to, &NewQuestion { prompts, ..sorting() }, None, 6).unwrap().unwrap();
        scene.ledger.answer_after_look(own, &[own], &chosen(MOVE), &[], Some(&look(green())), 7).unwrap().unwrap();
        assert_eq!(scene.owner(1), Some(scene.from));
    }

    #[test]
    fn failure_on_the_way_changes_nothing() {
        let mut scene = Scene::new(Step::Qa);
        comment(&scene, "github:c1", scene.from, None);
        let question = scene.ask();
        let stop = "CREATE TRIGGER stop BEFORE UPDATE OF closed_at ON works BEGIN SELECT RAISE(ABORT, 'full'); END";
        scene.ledger.connection.execute(stop, []).unwrap();
        let dump = |scene: &Scene| -> String {
            let sql =
                "SELECT (SELECT json_group_array(json_array(repo, number, work, reach, ready_head, status)) FROM pulls)
                || (SELECT json_group_array(json_array(id, source_id, work, read_at, handled_at)) FROM deliveries)
                || (SELECT json_group_array(json_array(id, state, content, answer)) FROM questions)";
            scene.ledger.connection.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        let before = dump(&scene);
        let answer = chosen(MOVE);
        assert!(scene.ledger.answer_after_look(question, &[], &answer, &[], Some(&look(green())), 6).is_err());
        assert_eq!(dump(&scene), before);
        scene.ledger.connection.execute("DROP TRIGGER stop", []).unwrap();
        assert!(scene.answer(question, &answer, &look(green())).unwrap().is_moved);
    }

    #[test]
    fn nothing_merges_before_the_new_agent_says_so() {
        let mut scene = Scene::new(Step::Qa);
        scene.ledger.save_status(&pull(1), &green(), &[], 2).unwrap();
        let sql =
            "UPDATE pulls SET ready_head = 'a', without_ci = '{}', wake_at = 9, notified_reach = 'merge', is_ended = 1";
        scene.ledger.connection.execute(sql, []).unwrap();
        scene.moved();
        let left = "SELECT count(*) FROM pulls WHERE ready_head IS NULL AND without_ci IS NULL AND wake_at IS NULL
                    AND notified_reach IS NULL AND NOT is_ended";
        assert_eq!(scene.count(left), 1);
        assert!(!scene.can_merge());
        assert!(scene.ledger.set_ready(scene.session, &pull(1), "a").is_err(), "it has not read the answer");
        handle(&mut scene.ledger, scene.session);
        assert!(!scene.can_merge());
        scene.ledger.set_ready(scene.session, &pull(1), "a").unwrap();
        assert!(scene.can_merge());
    }

    #[test]
    fn range_is_never_wider_than_the_card() {
        for (asked, now, expected) in
            [(Step::Merge, Step::Qa, Step::Merge), (Step::Qa, Step::Pull, Step::Pull), (Step::Qa, Step::Qa, Step::Qa)]
        {
            let mut scene = Scene::new(asked);
            let question = scene.ask();
            scene.ledger.set_build_reach(scene.to, now).unwrap();
            assert!(scene.answer(question, &chosen(MOVE), &look(green())).unwrap().is_moved);
            assert_eq!(scene.reach(), expected);
        }
        let mut scene = Scene::new(Step::Qa);
        let question = scene.ask();
        let narrow = Look { reach: Step::Dev, last: LastStep::of_repository(Step::Merge), ..look(green()) };
        scene.answer(question, &chosen(MOVE), &narrow).unwrap();
        // The next look allows more again.
        scene.ledger.set_last(&pull(1), &LastStep::of_repository(Step::Qa)).unwrap();
        assert_eq!(scene.reach(), Step::Merge);
    }

    /// Something that a person wrote. `done` is when it was read and when it was dealt with.
    fn comment(scene: &Scene, event: &str, work: i64, done: Option<(i64, Option<i64>)>) {
        let sql =
            "INSERT INTO deliveries (source_id, work, repo, number, kind, detail, created_at, read_at, handled_at)
                   VALUES ('event:' || ?1 || ':' || ?2, ?2, 'acme/app', 1, '\"event\"', ?1, 2, ?3, ?4)";
        let (read, handled) = done.map_or((None, None), |(read, handled)| (Some(read), handled));
        scene.ledger.connection.execute(sql, params![event, work, read, handled]).unwrap();
    }

    #[test]
    fn comments_that_wait_arrive_once_and_the_others_do_not() {
        let mut scene = Scene::new(Step::Qa);
        comment(&scene, "github:unread", scene.from, None);
        comment(&scene, "github:read", scene.from, Some((3, None)));
        comment(&scene, "github:done", scene.from, Some((3, Some(4))));
        scene.ledger.connection.execute("INSERT INTO handled (event, at) VALUES ('github:read', 3)", []).unwrap();
        let old = NewDelivery {
            source_id: "ci:acme/app#1:z:unit".into(),
            pull: pull(1),
            kind: DeliveryKind::CiFailed,
            detail: "unit".into(),
        };
        scene.ledger.save_status(&pull(1), &green(), &[old], 3).unwrap();
        delivery::resume(&scene.ledger.connection, &pull(1), 4).unwrap();
        scene.moved();
        let comments = |news: Vec<Delivery>| -> Vec<String> {
            news.into_iter().filter(|one| one.kind == DeliveryKind::Event).map(|one| one.detail).collect()
        };
        let news = scene.inbox();
        assert_eq!(news.len(), 3, "the answer and two comments: {news:?}");
        assert_eq!(comments(news), ["github:unread", "github:read"]);
        assert_eq!(scene.count("SELECT count(*) FROM handled WHERE event = 'github:read'"), 0);
        // What was dealt with is known to the new work, so that it does not come again from GitHub.
        for event in ["github:unread", "github:read", "github:done"] {
            let sql = format!("SELECT count(*) FROM deliveries WHERE source_id = 'event:{event}:{}'", scene.to);
            assert_eq!(scene.count(&sql), 1, "{event}");
        }
        let left = format!("SELECT count(*) FROM deliveries WHERE work = {} AND handled_at IS NULL", scene.from);
        assert_eq!(scene.count(&left), 0);
    }

    #[test]
    fn comment_comes_back_with_the_pull() {
        let mut scene = Scene::new(Step::Qa);
        comment(&scene, "github:c1", scene.from, None);
        scene.moved();
        scene.ledger.end_session(scene.session, 7).unwrap();
        scene.ledger.reopen_work(scene.from, 8).unwrap().unwrap();
        let session = scene.ledger.add_session(scene.from, Path::new("/w/old"), 8).unwrap();
        scene.ledger.read_inbox(session, 8).unwrap();
        let question = scene.ledger.ask_to_move(session, &look(green()), "It belongs here", 9).unwrap();
        assert!(scene.answer(question, &chosen(MOVE), &look(green())).unwrap().is_moved);
        let news = scene.ledger.read_inbox(session, 10).unwrap();
        assert_eq!(news.iter().filter(|one| one.kind == DeliveryKind::Event).count(), 1);
    }

    #[test]
    fn failing_checks_are_told_and_asked_about_again() {
        let failing = open(&[("unit", CheckState::Failed)]);
        for (answer, asks_again) in [(None, true), (Some(LOOK_MYSELF), false)] {
            let mut scene = Scene::new(Step::Qa);
            for run in ["1", "2", "3"] {
                let mut again = failing.clone();
                again.checks[0].run = run.into();
                scene.ledger.record_checks(&pull(1), &again, 3).unwrap();
            }
            scene.ledger.ask_about_stuck(&pull(1), "a", &failing.checks, 3).unwrap();
            let stuck = scene.ledger.questions().unwrap()[0].id;
            if let Some(label) = answer {
                scene.ledger.answer(stuck, &chosen(label), 4).unwrap().unwrap();
            }
            let question = scene.ask();
            let outcome = scene.answer(question, &chosen(MOVE), &look(failing.clone())).unwrap();
            assert!(outcome.text.contains("いま失敗している CI: unit"), "{}", outcome.text);
            let stopped = scene.ledger.record_checks(&pull(1), &failing, 3).unwrap();
            assert_eq!(stopped.len(), 1, "the count goes on");
            scene.ledger.ask_about_stuck(&pull(1), "a", &stopped, 9).unwrap();
            let stuck = scene.ledger.question(stuck).unwrap().unwrap();
            assert_eq!((stuck.state == QuestionState::Open, stuck.work == scene.to), (asks_again, asks_again));
            if asks_again {
                scene.ledger.answer(stuck.id, &chosen(TRY_AGAIN), 10).unwrap().unwrap();
                assert_eq!(scene.count("SELECT count(*) FROM failures"), 0);
            }
        }
    }

    #[test]
    fn failure_that_the_last_agent_heard_of_is_told_again() {
        let mut scene = Scene::new(Step::Qa);
        let failing = open(&[("unit", CheckState::Failed)]);
        let news = crate::monitor::changes(&pull(1), None, &failing);
        scene.ledger.save_status(&pull(1), &failing, &news, 3).unwrap();
        let question = scene.ask();
        scene.answer(question, &chosen(MOVE), &look(failing.clone())).unwrap();
        for _ in 0..2 {
            scene.ledger.move_on(&pull(1), Some(&failing), &failing, &news, LATER).unwrap();
        }
        let kinds: Vec<DeliveryKind> = scene.inbox().iter().map(|one| one.kind).collect();
        assert_eq!(kinds, [DeliveryKind::Answered, DeliveryKind::CiFailed]);
    }

    #[test]
    fn failed_merge_is_asked_about_in_the_new_work_and_not_repeated() {
        let mut scene = Scene::new(Step::Qa);
        let tried = "UPDATE pulls SET merge_head = 'a', merge_tried_at = 3, merge_error = 'no'";
        scene.ledger.connection.execute(tried, []).unwrap();
        assert!(!scene.can_merge());
        let failed = scene.ledger.questions().unwrap()[0].id;
        scene.moved();
        assert_eq!(scene.ledger.question(failed).unwrap().unwrap().state, QuestionState::Closed);
        handle(&mut scene.ledger, scene.session);
        scene.ledger.set_ready(scene.session, &pull(1), "a").unwrap();
        assert!(!scene.can_merge());
        let failed = scene.ledger.question(failed).unwrap().unwrap();
        assert_eq!((failed.state, failed.work), (QuestionState::Open, scene.to));
    }

    #[test]
    fn ties_to_the_last_work_are_gone() {
        let mut scene = Scene::new(Step::Qa);
        for number in [2, 3] {
            scene.ledger.add_pull(scene.from, &pull(number), None).unwrap();
        }
        let task =
            scene.ledger.add_task(scene.from, &NewTask { title: "Sort".into(), ..NewTask::default() }, 2).unwrap();
        scene.ledger.connection.execute("INSERT INTO task_pulls VALUES (?1, 'acme/app', 1)", [task]).unwrap();
        let needs = "INSERT INTO pull_needs VALUES ('acme/app', 1, 'acme/app', 2), ('acme/app', 3, 'acme/app', 1)";
        scene.ledger.connection.execute(needs, []).unwrap();
        // About all pull requests of the last work.
        scene.ledger.ask(scene.from, &NewQuestion { pull: None, ..sorting() }, None, 3).unwrap();
        let text = scene.moved();
        assert!(text.contains("acme/app#2"), "{text}");
        assert_eq!(scene.count("SELECT count(*) FROM task_pulls"), 0);
        assert_eq!(build::waits_for(&scene.ledger.connection, &pull(1)).unwrap(), []);
        assert_eq!(build::waits_for(&scene.ledger.connection, &pull(3)).unwrap(), [pull(1)]);
        handle(&mut scene.ledger, scene.session);
        scene.ledger.set_ready(scene.session, &pull(1), "a").unwrap();
        assert!(scene.can_merge(), "the question of the last work is not about it any more");
        // What stops all pull requests of the new work stops this one as well.
        let other = scene.ledger.add_session(scene.from, Path::new("/w/old"), 9).unwrap();
        let message = Message { to: Some(scene.to), text: "Wait".into(), ..Message::default() };
        scene.ledger.tell(other, &message, 9).unwrap();
        assert!(!scene.can_merge());
    }

    #[test]
    fn build_of_a_project_stays_and_is_done() {
        let (_directory, mut ledger, _, builder) = building();
        let build = ledger.work_of(builder).unwrap();
        crate::build::tests::add(&mut ledger, builder, 1, &[]).unwrap();
        let task = NewTask { title: "Sort".into(), state: TaskState::Done, paths: Some(vec![]), ..NewTask::default() };
        ledger.add_task(build, &task, 2).unwrap();
        ledger.end_session(builder, 3).unwrap();
        let to = ledger.add_build("Filter", "Users can filter", &[], Step::Qa, Author::User, 1).unwrap();
        let session = ledger.add_session(to, Path::new("/w/app"), 1).unwrap();
        let question = ledger.ask_to_move(session, &look(green()), "Because", 5).unwrap();
        let answer = chosen(MOVE);
        ledger.answer_after_look(question, &[], &answer, &[], Some(&look(green())), 6).unwrap().unwrap();
        assert!(!closing::is_closed(&ledger.connection, build).unwrap());
        assert!(!ledger.is_unfinished(build).unwrap());
        assert_eq!(ledger.board().unwrap()[0].about.phase, Phase::Build);
    }

    #[test]
    fn records_from_before_can_be_read() {
        let mut scene = Scene::new(Step::Qa);
        let old = scene.ledger.ask(scene.to, &sorting(), None, 2).unwrap().unwrap();
        let remove = "UPDATE questions SET content = json_remove(content, '$.moving')";
        scene.ledger.connection.execute(remove, []).unwrap();
        assert_eq!(scene.ledger.question(old).unwrap().unwrap().content, sorting());
    }

    #[test]
    fn conflict_stays_known_while_github_works_it_out() {
        let mut scene = Scene::new(Step::Qa);
        let conflict = PullStatus { is_conflicting: Some(true), ..green() };
        scene.ledger.save_status(&pull(1), &conflict, &[], 3).unwrap();
        let question = scene.ask();
        scene.answer(question, &chosen(MOVE), &look(PullStatus { is_conflicting: None, ..green() })).unwrap();
        let card = scene.ledger.board().unwrap().into_iter().find(|card| card.id == scene.to).unwrap();
        assert!(card.pulls[0].is_conflicting);
    }

    #[test]
    fn records_show_what_became_of_it() {
        let mut scene = Scene::new(Step::Qa);
        scene.moved();
        let words = crate::search::Search { words: "Old list 終えた".into(), ..Default::default() };
        assert_eq!(scene.ledger.searchable().unwrap().find(&words, 9).hits.len(), 1);
        let card = scene.ledger.board().unwrap().into_iter().find(|card| card.id == scene.to).unwrap();
        assert_eq!((card.pulls[0].number, card.pulls[0].reach, card.pulls[0].needs_user), (1, Step::Qa, false));
        assert_eq!(card.pulls[0].merge_block, Some(Block::NotReady));
    }

    #[tokio::test]
    async fn lookout_reads_one_pull_with_the_rules_of_its_repository() {
        assert!(Lookout::default().look(&pull(1)).await.is_err());
        let gone = Config { gh_path: "/usr/bin/false".into(), ..config() };
        assert!(Lookout::new(gone).look(&pull(1)).await.is_err());
    }
}
