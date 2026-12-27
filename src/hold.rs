//! Lets the app answer the prompts of Claude Code: permissions and its own questions.
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::guard;
use crate::ledger::Ledger;
use crate::questions::{
    ASK_TOOL, Answer, Choice, NewQuestion, Prompt, PromptAnswer, QuestionKind, QuestionState, Settled, ToolCall,
};
use crate::serve::now_ms;

const PLAN_TOOL: &str = "ExitPlanMode";
const CHECK_INTERVAL: Duration = Duration::from_millis(500);
const DEFAULT_REASON: &str = "オーナーが許可しませんでした。別の方法で同じことをせず、必要なら理由を聞いてください。";

#[derive(Deserialize)]
struct AskInput {
    questions: Vec<AskedQuestion>,
}

#[derive(Deserialize)]
struct AskedQuestion {
    question: String,
    options: Vec<AskedOption>,
    #[serde(default, rename = "multiSelect")]
    is_multiple: bool,
}

#[derive(Deserialize)]
struct AskedOption {
    label: String,
    #[serde(default)]
    description: String,
}

/// The tool call of a hook input.
fn tool_call(input: &Value) -> Result<ToolCall> {
    let name = input["tool_name"].as_str().context("the input names no tool")?;
    let tool_input = input.get("tool_input").context("the input has no tool input")?;
    Ok(ToolCall {
        name: name.to_string(),
        input: tool_input.clone(),
        cwd: input["cwd"].as_str().unwrap_or_default().to_string(),
        agent: input["agent_id"].as_str().unwrap_or_default().to_string(),
        can_answer: name != PLAN_TOOL,
    })
}

/// Reads the input of a `PermissionRequest` hook.
pub fn question(input: &Value) -> Result<NewQuestion> {
    let tool = tool_call(input)?;
    let mut question = NewQuestion {
        kind: QuestionKind::Permission,
        pull: None,
        title: format!("{} を実行してよいですか", tool.name),
        effect: "答えるまで、エージェントは止まっている".into(),
        background: String::new(),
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
    if tool.name == PLAN_TOOL {
        question.title = "この計画で進めてよいですか".into();
        question.background = tool.input["plan"].as_str().unwrap_or_default().to_string();
    }
    if tool.name == ASK_TOOL {
        let asked = AskInput::deserialize(&tool.input)?.questions;
        let first = asked.first().context("the tool asks nothing")?;
        question.kind = QuestionKind::Question;
        question.title = match asked.len() {
            1 => first.question.clone(),
            count => format!("{}（ほか {} 問）", first.question, count - 1),
        };
        question.prompts = asked.into_iter().map(prompt).collect();
    }
    question.tool = Some(tool);
    Ok(question)
}

fn prompt(asked: AskedQuestion) -> Prompt {
    let choice = |option: AskedOption| Choice { label: option.label, detail: option.description };
    Prompt {
        text: asked.question,
        choices: asked.options.into_iter().map(choice).collect(),
        is_multiple: asked.is_multiple,
    }
}

/// What the hook prints. An allowed input stays as it is, because Claude Code checks a changed one again.
/// Only its own questions need the input back, with the answers.
pub fn decision(input: &Value, answer: &Answer) -> Value {
    let decision = match answer {
        Answer::Allow => json!({ "behavior": "allow" }),
        Answer::Deny { reason } => {
            let reason = if reason.trim().is_empty() { DEFAULT_REASON } else { reason };
            json!({ "behavior": "deny", "message": reason })
        }
        // These belong to drafts, which no hook waits for.
        Answer::Send { .. } | Answer::Arrived => unreachable!("a held prompt refuses the answers to drafts"),
        Answer::Prompts(answers) => {
            let questions = &input["tool_input"]["questions"];
            let asked = questions.as_array().into_iter().flatten().filter_map(|asked| asked["question"].as_str());
            let answers: Map<String, Value> =
                asked.zip(answers).map(|(asked, answer)| (asked.to_string(), json!(joined(answer)))).collect();
            json!({ "behavior": "allow", "updatedInput": { "questions": questions, "answers": answers } })
        }
    };
    json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } })
}

fn joined(answer: &PromptAnswer) -> String {
    let parts = answer.choices.iter().map(String::as_str).chain([answer.text.trim()]);
    parts.filter(|part| !part.is_empty()).collect::<Vec<_>>().join(", ")
}

/// Lists the prompt and waits for the answer. None when the prompt ended in another way.
/// Claude Code stops the hook when the user cancels the tool, which ends `stopped`.
pub async fn hold(
    ledger: &Mutex<Ledger>,
    session: i64,
    input: &Value,
    stopped: impl Future<Output = ()>,
) -> Result<Option<Value>> {
    let question = question(input)?;
    let id = ledger.lock().expect("no panics while locked").hold(session, &question, now_ms())?;
    tokio::select! {
        answer = wait_for_answer(ledger, id) => Ok(answer.map(|answer| {
            // The tool passed the guard before the stop, so nothing else would keep it from running now.
            let is_allowed = matches!(answer, Answer::Allow);
            let mut ledger = ledger.lock().expect("no panics while locked");
            let answer = if is_allowed && ledger.cut_off(session).unwrap_or(true) {
                Answer::Deny { reason: guard::STOPPED.to_string() }
            } else {
                answer
            };
            decision(input, &answer)
        })),
        () = stopped => {
            ledger.lock().expect("no panics while locked").release(id, now_ms())?;
            Ok(None)
        }
    }
}

async fn wait_for_answer(ledger: &Mutex<Ledger>, question: i64) -> Option<Answer> {
    loop {
        let held = ledger.lock().expect("no panics while locked").held_answer(question, now_ms());
        match held {
            Ok((QuestionState::Open, _)) => {}
            Ok((_, answer)) => return answer,
            // The app would still take an answer, so somebody has to be here for it.
            Err(error) => eprintln!("hanabotti: could not look for the answer, trying again: {error:#}"),
        }
        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

/// Closes the prompts that ended in the terminal, as told by the input of a hook.
pub fn settle(ledger: &mut Ledger, session: i64, input: &Value, now: i64) -> Result<()> {
    match input["hook_event_name"].as_str() {
        Some("PostToolUse" | "PostToolUseFailure") => {
            ledger.close_held(session, Settled::Tool(&tool_call(input)?), now)
        }
        Some("Interrupt") => ledger.close_held(session, Settled::Main, now),
        Some("SessionEnd") => ledger.close_held(session, Settled::All, now),
        _ => bail!("no event that ends a prompt"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ledger::tests::ledger;
    use std::path::Path;

    fn permission() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/hooks/permission.json")).unwrap()
    }

    fn asked() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/hooks/question.json")).unwrap()
    }

    fn agent() -> (tempfile::TempDir, Mutex<Ledger>, i64) {
        let (directory, mut ledger) = ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        let session = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        (directory, Mutex::new(ledger), session)
    }

    #[tokio::test(start_paused = true)]
    async fn answer_in_the_app_ends_the_hold() {
        let (_directory, ledger, session) = agent();
        let input = permission();
        let later = async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let mut ledger = ledger.lock().unwrap();
            let question = ledger.questions().unwrap().remove(0);
            assert_eq!(question.content.title, "Bash を実行してよいですか");
            ledger.answer(question.id, &Answer::Allow, now_ms()).unwrap().unwrap();
        };
        let (held, ()) = tokio::join!(hold(&ledger, session, &input, std::future::pending()), later);
        assert_eq!(held.unwrap().unwrap()["hookSpecificOutput"]["decision"]["behavior"], "allow");
    }

    #[tokio::test(start_paused = true)]
    async fn permission_after_a_stop_lets_nothing_run() {
        let (_directory, ledger, session) = agent();
        let input = permission();
        let answer = async {
            tokio::time::sleep(CHECK_INTERVAL).await;
            let mut ledger = ledger.lock().unwrap();
            ledger.stop_all(now_ms()).unwrap();
            let id = ledger.questions().unwrap()[0].id;
            ledger.answer(id, &Answer::Allow, now_ms()).unwrap().unwrap();
        };
        let (held, ()) = tokio::join!(hold(&ledger, session, &input, std::future::pending()), answer);
        let held = held.unwrap().unwrap();
        assert_eq!(held["hookSpecificOutput"]["decision"]["behavior"], "deny");
        assert!(ledger.lock().unwrap().is_cut(session).unwrap());
    }

    #[test]
    fn agent_moves_until_nothing_of_its_turn_runs() {
        let (_directory, ledger, session) = agent();
        let mut ledger = ledger.into_inner().unwrap();
        ledger.set_block(session, "block:1", "session:1").unwrap();
        ledger.stop_all(2).unwrap();
        let count = |ledger: &Ledger| ledger.stopped().unwrap().unwrap().agents.len();
        assert_eq!(count(&ledger), 1);
        let id = ledger.hold(session, &question(&permission()).unwrap(), 3).unwrap();
        assert_eq!(count(&ledger), 0, "it waits for the user, and what the user allows does not run");
        ledger.answer(id, &Answer::Allow, 4).unwrap().unwrap();
        ledger.start_waiting(session, 5).unwrap();
        let mut hear = |is_free| {
            let nothing = crate::claude::Surroundings::default();
            ledger.hear_of_claude(session, &json!({}), &nothing, is_free, 5).unwrap();
            count(&ledger)
        };
        assert_eq!((hear(false), hear(true)), (1, 0), "a command in the background outlives the turn");
        let mut hear = |event: &str| {
            ledger.hear_of_subagents(session, &json!({ "hook_event_name": event, "agent_id": "a1" }), 6).unwrap();
            count(&ledger)
        };
        assert_eq!((hear("SubagentStart"), hear("SubagentStop")), (1, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn answer_in_the_terminal_ends_the_hold_silently() {
        for event in ["PostToolUse", "PostToolUseFailure", "Interrupt", "SessionEnd"] {
            let (_directory, ledger, session) = agent();
            let input = permission();
            let mut ended = input.clone();
            ended["hook_event_name"] = json!(event);
            let later = async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                settle(&mut ledger.lock().unwrap(), session, &ended, now_ms()).unwrap();
            };
            let (held, ()) = tokio::join!(hold(&ledger, session, &input, std::future::pending()), later);
            assert_eq!(held.unwrap(), None, "{event}");
        }
    }

    #[test]
    fn interrupt_keeps_the_prompts_of_subagents() {
        let (_directory, ledger, session) = agent();
        let mut ledger = ledger.into_inner().unwrap();
        let mut input = permission();
        input["agent_id"] = json!("a1");
        ledger.hold(session, &question(&input).unwrap(), 1).unwrap();
        settle(&mut ledger, session, &json!({"hook_event_name": "Interrupt"}), 2).unwrap();
        assert_eq!(ledger.questions().unwrap()[0].state, QuestionState::Open);
        input["hook_event_name"] = json!("PostToolUse");
        settle(&mut ledger, session, &input, 3).unwrap();
        assert_eq!(ledger.questions().unwrap()[0].state, QuestionState::Closed);
    }

    #[test]
    fn allow_never_changes_the_input() {
        let decided = decision(&permission(), &Answer::Allow);
        assert_eq!(
            decided,
            json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {"behavior": "allow"}}})
        );
    }

    #[test]
    fn denial_always_has_a_reason() {
        for (reason, expected) in [("Too early", "Too early"), (" ", DEFAULT_REASON)] {
            let decided = decision(&permission(), &Answer::Deny { reason: reason.into() });
            let expected = json!({"behavior": "deny", "message": expected});
            assert_eq!(decided["hookSpecificOutput"]["decision"], expected);
        }
    }

    #[test]
    fn answers_are_keyed_by_the_question() {
        use crate::questions::NONE_CHOSEN;
        let answer = |choices: &[&str], text: &str| PromptAnswer {
            choices: choices.iter().map(|choice| (*choice).to_string()).collect(),
            text: text.into(),
        };
        let input = asked();
        let content = question(&input).unwrap();
        assert_eq!((content.kind, content.title.as_str()), (QuestionKind::Question, "Which order?（ほか 1 問）"));
        assert_eq!(content.prompts[0].choices[0].detail, "The newest change first");
        assert!(content.prompts[1].is_multiple);
        let answers = Answer::Prompts(vec![answer(&[], " By size "), answer(&["Name", "Owner"], "")]);
        let decided = &decision(&input, &answers)["hookSpecificOutput"]["decision"];
        assert_eq!(decided["updatedInput"]["questions"], input["tool_input"]["questions"]);
        let expected = json!({"Which order?": "By size", "Which columns?": "Name, Owner"});
        assert_eq!((&decided["behavior"], &decided["updatedInput"]["answers"]), (&json!("allow"), &expected));

        let answers = Answer::Prompts(vec![answer(&["Updated"], ""), answer(&[NONE_CHOSEN], " Ask me later ")]);
        let decided = &decision(&input, &answers)["hookSpecificOutput"]["decision"];
        assert_eq!(decided["updatedInput"]["answers"]["Which columns?"], "どれも選ばない, Ask me later");
    }

    #[test]
    fn plan_cannot_be_answered_in_the_app() {
        let (_directory, ledger, session) = agent();
        let mut ledger = ledger.into_inner().unwrap();
        let input: Value = serde_json::from_str(include_str!("../tests/fixtures/hooks/plan.json")).unwrap();
        let content = question(&input).unwrap();
        assert!(content.background.starts_with("# Plan"));
        let id = ledger.hold(session, &content, 1).unwrap();
        assert!(ledger.answer(id, &Answer::Allow, 2).unwrap().is_err());
    }

    #[tokio::test]
    async fn unreadable_input_decides_nothing() {
        let (_directory, ledger, session) = agent();
        let no_questions = json!({"tool_name": "AskUserQuestion", "tool_input": {"questions": []}});
        for input in [json!(null), json!({"tool_name": "Bash"}), json!({"tool_input": {}}), no_questions] {
            assert!(hold(&ledger, session, &input, std::future::pending()).await.is_err(), "{input}");
        }
        assert_eq!(ledger.lock().unwrap().questions().unwrap(), []);
    }

    #[tokio::test(start_paused = true)]
    async fn stopped_hook_closes_its_prompt() {
        let (_directory, ledger, session) = agent();
        let stopped = tokio::time::sleep(Duration::from_secs(5));
        assert_eq!(hold(&ledger, session, &permission(), stopped).await.unwrap(), None);
        assert_eq!(ledger.lock().unwrap().questions().unwrap()[0].state, QuestionState::Closed);
    }
}
