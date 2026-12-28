//! Turns Claude Code hook input into store actions.
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use crate::agent;
use crate::config;
use crate::store::{Action, Level, NewEvent, Source, Store};
use crate::terminal::own_block;

pub struct HookContext {
    pub rex_block: Option<String>,
    /// The session works for an orchestrator, which passes its questions on.
    pub is_worker: bool,
    /// hanabotti started the session and lists its prompts by itself.
    pub is_agent: bool,
}

/// Prompts that the user did not write: reports from workers, finished background tasks, and messages from agents.
const AUTOMATIC_PROMPTS: [&str; 4] = ["[報告 ", "<task-notification>", "<agent-message", "<system-reminder"];
const QUESTION_AT_STOP: &str = "question:stop";
const FINISHED: &str = "finished";
const ELICITATION: &str = "elicitation";
const FAILURE: &str = "failure";
/// Followed by the agent and the tool. The main conversation has no agent name.
const PERMISSION_PREFIX: &str = "permission:";
const MAIN_PERMISSION_PREFIX: &str = "permission::";
const ASK_TOOL: &str = "AskUserQuestion";

/// The kind of a wait for one tool. The closing colon keeps "Bash" from matching "BashOutput".
fn tool_wait(agent: &str, tool: &str) -> String {
    if tool == ASK_TOOL { format!("question:{tool}:") } else { format!("{PERMISSION_PREFIX}{agent}:{tool}:") }
}

pub fn actions(input: &Value, context: &HookContext, now: i64) -> Vec<Action> {
    let text = |key: &str| input[key].as_str().unwrap_or_default();
    let (Some(block), Some(session)) = (&context.rex_block, input["session_id"].as_str()) else { return vec![] };
    let agent = text("agent_id");
    let event = text("hook_event_name");
    // The user answers permission prompts of subagents too. Their other events are part of the main turn.
    if !agent.is_empty() && !["PermissionRequest", "PostToolUse", "PostToolUseFailure"].contains(&event) {
        return vec![];
    }
    let item_key = format!("claude:{session}");
    let record = |level: Level, kind: &str, summary: String| {
        Action::Record(NewEvent {
            source_id: format!("{item_key}:{kind}:{now}"),
            item_key: item_key.clone(),
            source: Source::Claude,
            level,
            kind: kind.to_string(),
            actor: String::new(),
            title: text("cwd").rsplit('/').next().unwrap_or_default().to_string(),
            text: String::new(),
            summary,
            target: block.clone(),
            occurred_at: now,
            unclassified: false,
            standing: None,
            title_standing: None,
        })
    };
    let resolve = |kind: Option<&str>| Action::ResolveItem {
        item_key: item_key.clone(),
        kind_prefix: kind.map(str::to_string),
        until: now,
    };
    let question_level = if context.is_worker { Level::Info } else { Level::Attention };
    let tool = text("tool_name");

    match event {
        "PermissionRequest" | "PreToolUse" if context.is_agent => vec![],
        // Claude Code also asks for permission to use this tool, which would count the question twice.
        "PermissionRequest" if tool == ASK_TOOL => vec![],
        "PreToolUse" if tool == ASK_TOOL => {
            let question = input["tool_input"]["questions"][0]["question"].as_str().unwrap_or_default();
            vec![record(question_level, &tool_wait(agent, tool), format!("質問: {question}"))]
        }
        "PermissionRequest" => {
            let details = &input["tool_input"];
            let what = details["description"].as_str().or(details["command"].as_str()).unwrap_or(tool);
            vec![record(Level::Attention, &tool_wait(agent, tool), format!("許可待ち: {what}"))]
        }
        "PostToolUse" | "PostToolUseFailure" => vec![resolve(Some(&tool_wait(agent, tool)))],
        "Notification" if text("notification_type") == "elicitation_dialog" => {
            vec![record(question_level, ELICITATION, format!("入力待ち: {}", text("message")))]
        }
        "Stop" => {
            // No tool can still be waiting once the turn is over.
            let mut actions: Vec<Action> = [MAIN_PERMISSION_PREFIX, &tool_wait(agent, ASK_TOOL), ELICITATION, FINISHED]
                .map(|kind| resolve(Some(kind)))
                .into();
            if input["stop_hook_active"] == true {
                actions.push(resolve(Some(QUESTION_AT_STOP)));
            }
            let message = text("last_assistant_message").trim();
            let last = message.rsplit("\n\n").next().unwrap_or_default().trim();
            let is_running = input["background_tasks"].as_array().is_some_and(|tasks| !tasks.is_empty());
            if last.contains(['?', '？']) {
                actions.push(record(question_level, QUESTION_AT_STOP, format!("質問: {last}")));
            } else if !is_running {
                let first = message.split("\n\n").next().unwrap_or_default().trim();
                actions.push(record(Level::Info, FINISHED, format!("完了: {first}")));
            }
            actions
        }
        "StopFailure" => vec![record(Level::Attention, FAILURE, format!("エラーで停止: {}", text("error")))],
        "UserPromptSubmit" if AUTOMATIC_PROMPTS.iter().any(|start| text("prompt").starts_with(start)) => vec![],
        "UserPromptSubmit" | "SessionEnd" => vec![resolve(None)],
        _ => vec![],
    }
}

/// Whether an orchestrator started this session. Boards that cannot be read are skipped.
pub fn is_worker(block: &str, boards_dir: &Path) -> bool {
    let boards = std::fs::read_dir(boards_dir).into_iter().flatten().flatten();
    boards.filter_map(|board| std::fs::read(board.path().join("board.json")).ok()).any(|content| {
        let board: Value = serde_json::from_slice(&content).unwrap_or_default();
        board["tasks"].as_object().is_some_and(|tasks| tasks.values().any(|task| task["workspace"] == block))
    })
}

/// Reads one hook call from standard input. Failures go to a log, because Claude Code must not be held up.
pub fn run(now: i64) {
    if let Err(error) = store_input(now)
        && let Err(log_error) = write_log(now, &error)
    {
        eprintln!("hanabotti hook: {error:#} (and could not log it: {log_error:#})");
    }
}

fn store_input(now: i64) -> Result<()> {
    let input: Value = serde_json::from_reader(std::io::stdin().lock())?;
    store(&input, agent::current_session()?.is_some(), now)
}

/// Lists a prompt that the app cannot answer, so that the user still learns about it.
pub fn list_prompt(input: &Value, now: i64) -> Result<()> {
    let mut input = input.clone();
    if input["tool_name"] == ASK_TOOL {
        input["hook_event_name"] = "PreToolUse".into();
    }
    store(&input, false, now)
}

fn store(input: &Value, is_agent: bool, now: i64) -> Result<()> {
    let rex_block = own_block()?;
    let is_worker = rex_block.as_deref().is_some_and(|block| {
        config::home().is_ok_and(|home| is_worker(block, &home.join(".claude/progress-board/boards")))
    });
    let actions = actions(input, &HookContext { rex_block, is_worker, is_agent }, now);
    if actions.is_empty() {
        return Ok(());
    }
    let mut store = Store::open(&config::database_path()?)?;
    actions.iter().try_for_each(|action| store.apply(action, now))
}

fn write_log(now: i64, error: &anyhow::Error) -> Result<()> {
    let directory = config::home()?.join("Library/Logs/hanabotti");
    std::fs::create_dir_all(&directory)?;
    let mut file = OpenOptions::new().create(true).append(true).open(directory.join("hook.log"))?;
    writeln!(file, "{now} {error:#}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Item;
    use serde_json::json;

    /// A session whose hooks run one after another, a second apart.
    struct Session {
        store: Store,
        context: HookContext,
        now: i64,
        _directory: tempfile::TempDir,
    }

    impl Session {
        fn new() -> Session {
            let directory = tempfile::tempdir().unwrap();
            let store = Store::open(&directory.path().join("data/test.db")).unwrap();
            let context = HookContext { rex_block: Some("block:1".into()), is_worker: false, is_agent: false };
            Session { store, context, now: 1_000, _directory: directory }
        }

        fn worker() -> Session {
            let mut session = Session::new();
            session.context.is_worker = true;
            session
        }

        fn run(&mut self, name: &str, fields: Value) -> &mut Session {
            let mut input = json!({"hook_event_name": name, "session_id": "s1", "cwd": "/work/demo-1-cart"});
            input.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
            self.now += 1_000;
            for action in actions(&input, &self.context, self.now) {
                self.store.apply(&action, self.now).unwrap();
            }
            self
        }

        fn permission(&mut self) -> &mut Session {
            self.run("PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "git push"}}))
        }

        fn stop(&mut self, message: &str) -> &mut Session {
            self.run("Stop", json!({"last_assistant_message": message, "background_tasks": []}))
        }

        fn item(&self) -> Option<Item> {
            self.store.items(false).unwrap().pop()
        }

        fn level(&self) -> Option<Level> {
            self.item().map(|item| item.level)
        }
    }

    const ASK: &str = "済みました。\n\nマージしてよいですか？";

    #[test]
    fn waits_need_attention() {
        let question = json!({"tool_name": "AskUserQuestion", "tool_input": {"questions": [{"question": "どちら？"}]}});
        for (name, fields, summary) in [
            (
                "PermissionRequest",
                json!({"tool_name": "Bash", "tool_input": {"command": "git push"}}),
                "許可待ち: git push",
            ),
            (
                "PermissionRequest",
                json!({"tool_name": "Bash", "tool_input": {"command": "x", "description": "Push it"}}),
                "許可待ち: Push it",
            ),
            ("PermissionRequest", json!({"tool_name": "mcp__a__b", "tool_input": {}}), "許可待ち: mcp__a__b"),
            ("PreToolUse", question, "質問: どちら？"),
            ("Notification", json!({"notification_type": "elicitation_dialog", "message": "入力"}), "入力待ち: 入力"),
            ("StopFailure", json!({"error": "rate_limit"}), "エラーで停止: rate_limit"),
            ("Stop", json!({"last_assistant_message": ASK, "background_tasks": []}), "質問: マージしてよいですか？"),
        ] {
            let mut session = Session::new();
            let item = session.run(name, fields).item().unwrap_or_else(|| panic!("{name}"));
            assert_eq!((item.level, item.summary.as_str()), (Level::Attention, summary), "{name}");
            assert_eq!(
                (item.key.as_str(), item.title.as_str(), item.target.as_str()),
                ("claude:s1", "demo-1-cart", "block:1")
            );
        }
    }

    #[test]
    fn agents_are_not_listed_twice() {
        let mut session = Session::new();
        session.context.is_agent = true;
        session.permission().run("PreToolUse", json!({"tool_name": "AskUserQuestion", "tool_input": {}}));
        assert_eq!(session.level(), None);
        assert_eq!(session.run("StopFailure", json!({"error": "rate_limit"})).level(), Some(Level::Attention));
    }

    #[test]
    fn question_is_counted_once() {
        let question = json!({"tool_name": "AskUserQuestion", "tool_input": {}});
        let mut session = Session::new();
        session.run("PreToolUse", question.clone()).run("PermissionRequest", question);
        assert_eq!(session.item().unwrap().open_events, 1);
    }

    #[test]
    fn finished_turn_is_info() {
        let mut session = Session::new();
        let item = session.stop("直しました。\n\nテストも通っています。").item().unwrap();
        assert_eq!((item.level, item.summary.as_str()), (Level::Info, "完了: 直しました。"));
        assert_eq!(session.stop("次も終わりました。").item().unwrap().open_events, 1);
    }

    #[test]
    fn question_mark_only_in_an_earlier_paragraph_is_info() {
        assert_eq!(Session::new().stop("よいですか？\n\nやめておきました。").level(), Some(Level::Info));
    }

    #[test]
    fn stop_with_background_tasks_records_nothing() {
        let fields = json!({"last_assistant_message": "待っています。", "background_tasks": [{"id": "1"}]});
        assert_eq!(Session::new().run("Stop", fields).level(), None);
    }

    #[test]
    fn unrelated_hooks_and_sessions_are_ignored() {
        assert_eq!(Session::new().run("PreToolUse", json!({"tool_name": "Bash"})).level(), None);
        assert_eq!(Session::new().run("Notification", json!({"notification_type": "idle_prompt"})).level(), None);
        let subagent = json!({"last_assistant_message": ASK, "background_tasks": [], "agent_id": "a1"});
        assert_eq!(Session::new().run("Stop", subagent).level(), None);
        let mut elsewhere = Session::new();
        elsewhere.context.rex_block = None;
        assert_eq!(elsewhere.permission().level(), None);
    }

    #[test]
    fn permission_for_a_subagent_waits_until_that_agent_goes_on() {
        let bash = |agent: &str| json!({"tool_name": "Bash", "tool_input": {}, "agent_id": agent});
        let mut session = Session::new();
        session.run("PermissionRequest", bash("a1")).run("PostToolUse", bash("a2")).run("PostToolUse", bash(""));
        assert_eq!(session.stop("待っています。").level(), Some(Level::Attention));
        assert_eq!(session.run("PostToolUse", bash("a1")).level(), Some(Level::Info));
    }

    #[test]
    fn worker_question_is_info_and_worker_permission_is_attention() {
        assert_eq!(Session::worker().stop(ASK).level(), Some(Level::Info));
        assert_eq!(
            Session::worker().run("PreToolUse", json!({"tool_name": "AskUserQuestion"})).level(),
            Some(Level::Info)
        );
        let elicitation = json!({"notification_type": "elicitation_dialog"});
        assert_eq!(Session::worker().run("Notification", elicitation).level(), Some(Level::Info));
        assert_eq!(Session::worker().permission().level(), Some(Level::Attention));
    }

    #[test]
    fn finishing_the_same_tool_ends_the_wait() {
        for name in ["PostToolUse", "PostToolUseFailure"] {
            let mut session = Session::new();
            session.permission().run(name, json!({"tool_name": "Read"}));
            assert_eq!(session.level(), Some(Level::Attention), "{name}");
            assert_eq!(session.run(name, json!({"tool_name": "Bash"})).level(), None, "{name}");
            session.run("PreToolUse", json!({"tool_name": "AskUserQuestion"}));
            assert_eq!(session.run(name, json!({"tool_name": "AskUserQuestion"})).level(), None, "{name}");
        }
    }

    #[test]
    fn tool_with_a_longer_name_does_not_end_the_wait() {
        let mut session = Session::new();
        session.run("PermissionRequest", json!({"tool_name": "BashOutput", "tool_input": {}}));
        assert_eq!(session.run("PostToolUse", json!({"tool_name": "Bash"})).level(), Some(Level::Attention));
    }

    #[test]
    fn stop_ends_waits_inside_the_turn_but_keeps_an_earlier_question() {
        assert_eq!(Session::new().permission().stop("やめました。").level(), Some(Level::Info));
        // A background task can start another turn before the question is answered.
        assert_eq!(Session::new().stop(ASK).stop("裏の処理が終わりました。").level(), Some(Level::Attention));
    }

    #[test]
    fn stop_repeated_by_a_stop_hook_replaces_the_first_one() {
        let again = json!({"last_assistant_message": "済みました。", "background_tasks": [], "stop_hook_active": true});
        assert_eq!(Session::new().stop(ASK).run("Stop", again).level(), Some(Level::Info));
    }

    #[test]
    fn prompt_and_session_end_clear_everything() {
        for (name, fields) in [("UserPromptSubmit", json!({"prompt": "はい"})), ("SessionEnd", json!({}))] {
            assert_eq!(Session::new().stop(ASK).run(name, fields).level(), None, "{name}");
        }
    }

    #[test]
    fn prompt_that_the_user_did_not_write_does_not_clear_waits() {
        for prompt in ["[報告 DEMO-1] 完了", "<task-notification>\n<task-id>1</task-id>", "<agent-message from=\"a\">"]
        {
            let level = Session::new().stop(ASK).run("UserPromptSubmit", json!({"prompt": prompt})).level();
            assert_eq!(level, Some(Level::Attention), "{prompt}");
        }
    }

    #[test]
    fn worker_is_found_on_any_board() {
        let directory = tempfile::tempdir().unwrap();
        for (name, content) in
            [("a", "broken"), ("b", r#"{"tasks":{"DEMO-1":{"workspace":"block:1"},"DEMO-2":{"workspace":null}}}"#)]
        {
            std::fs::create_dir(directory.path().join(name)).unwrap();
            std::fs::write(directory.path().join(name).join("board.json"), content).unwrap();
        }
        assert!(is_worker("block:1", directory.path()));
        assert!(!is_worker("block:2", directory.path()));
        assert!(!is_worker("block:1", &directory.path().join("missing")));
    }
}
