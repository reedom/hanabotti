use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use hanabotti::delivery::Step;
use hanabotti::last_step::LastStep;
use hanabotti::ledger::{DeliveryKind, Ledger, NewDelivery, PullKey, PullState, PullStatus};
use hanabotti::moving::Look;
use hanabotti::questions::{Answer, BuildPlan, NewQuestion, PromptAnswer, QuestionKind, ToolCall};
use hanabotti::reach::{ReachBy, ReachChange};
use serde_json::Value;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

fn run(database: &Path, session: Option<i64>, arguments: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hanabotti"));
    command.args(arguments).env("HANABOTTI_DB", database).env_remove("HANABOTTI_SESSION");
    command.env("HOME", database.parent().unwrap());
    if let Some(session) = session {
        command.env("HANABOTTI_SESSION", session.to_string());
    }
    command.output().unwrap()
}

fn run_with_input(database: &Path, session: Option<i64>, arguments: &[&str], input: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hanabotti"));
    command.args(arguments).env("HANABOTTI_DB", database).env_remove("HANABOTTI_SESSION");
    command.env("HOME", database.parent().unwrap());
    if let Some(session) = session {
        command.env("HANABOTTI_SESSION", session.to_string());
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // The command may fail before it reads.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    child.wait_with_output().unwrap()
}

fn json(output: &Output) -> Value {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Writes a program that can run at once. Were this process to write it, a child that another test starts at that
/// moment would hold it open as well, and Linux runs no program that is open for writing.
fn write_program(path: &Path, text: &str) {
    let mut shell = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    shell.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    assert!(shell.wait().unwrap().success());
}

fn database() -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("test.db");
    let gh = directory.path().join("gh");
    write_program(&gh, GH);
    let folder = directory.path().join(".config/hanabotti");
    std::fs::create_dir_all(&folder).unwrap();
    let config = format!(
        "self_user_id = 'U0'\ngithub_dm = 'D0'\nlinear_dm = 'D1'\nworkspace_url = 'https://acme.slack.com'
ignored_actors = []\nai_reviewers = []\ngh_path = '{}'
gcloud_path = '{}'
[repositories.'acme/infra']\nreach = 'pull'\nsafe_paths = ['apps/*/dev']
[repositories.'acme/careful']\nreach = 'pull'\n",
        gh.display(),
        directory.path().join("gcloud").display()
    );
    std::fs::write(folder.join("config.toml"), config).unwrap();
    (directory, path)
}

/// Knows every pull request but 8. Somebody else opened 9, and 6 is old.
const GH: &str = r#"#!/bin/sh
printf '{"data":{'
for argument in "$@"; do
  case "$argument" in
    n[0-9]=*) name=${argument#*=} ;;
    i[0-9]=*)
      index=${argument%%=*}; index=${index#i}; number=${argument#*=}; own=true
      [ "$number" = 9 ] && own=false
      year=2999; [ "$number" = 6 ] && year=2001
      printf '%s"p%s":' "$comma" "$index"; comma=,
      if [ "$number" = 8 ]; then printf '{"pullRequest":null}'; continue; fi
      name=$(echo "$name" | tr '[:upper:]' '[:lower:]')
      printf '{"pullRequest":{"title":"Fix","state":"OPEN","mergeable":"MERGEABLE","headRefOid":"a","viewerDidAuthor":%s,"createdAt":"%s-01-01T00:00:00Z","baseRefName":"main","baseRepository":{"nameWithOwner":"acme/%s","defaultBranchRef":{"name":"main"}},"files":{"pageInfo":{"hasNextPage":false},"nodes":[{"path":"src/a.rs","changeType":"MODIFIED"}]},"commits":{"nodes":[]}}}' "$own" "$year" "$name" ;;
  esac
done
printf '}}'
"#;

#[test]
fn registered_work_appears_in_status() {
    let (_directory, database) = database();
    let added = run(&database, None, &["work", "add", "Label", "--pull", "acme/app#1", "--ticket", "DEMO-1"]);
    assert_eq!(json(&added)["work"], 1);
    json(&run(&database, None, &["pr", "set", "acme/app#1", "--doing", "直しています"]));
    let status = json(&run(&database, None, &["status"]));
    let pull = &status["works"][0]["pulls"][0];
    assert_eq!((&pull["ticket"], &pull["doing"]), (&"DEMO-1".into(), &"直しています".into()));
}

#[test]
fn search_returns_records_as_outside_text() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "Label", "--project", "--goal", "Everyone"]));
    let mut ledger = Ledger::open(&database).unwrap();
    let session = ledger.add_session(1, Path::new("/tmp"), 1).unwrap();
    let note = r#"{"kind":"decision","text":"夜間は止める","reason":"Quiet"}"#;
    json(&run_with_input(&database, Some(session), &["note", "add"], note));
    let found = json(&run_with_input(&database, Some(session), &["search"], r#"{"words":"夜間 quiet"}"#));
    assert_eq!((&found["count"], &found["found"][0]["kind"]), (&1.into(), &"decision".into()));
    assert_eq!(found["found"][0]["external_text"], "Label\n夜間は止める\nQuiet");
    assert_eq!(json(&run_with_input(&database, None, &["search"], r#"{"words":"夜間","kind":"task"}"#))["count"], 0);
}

#[test]
fn conversation_is_open_to_its_agent_alone() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "Label", "--project", "--goal", "Everyone"]));
    json(&run(&database, None, &["work", "add", "Other", "--project", "--goal", "Everyone"]));
    let mut ledger = Ledger::open(&database).unwrap();
    let session = ledger.add_session(1, Path::new("/tmp"), 1).unwrap();
    let other = ledger.add_session(2, Path::new("/tmp"), 1).unwrap();
    ledger.instruct(1, "Sort it", &[], "a", 2).unwrap().unwrap();
    let news = json(&run(&database, Some(session), &["inbox"]));
    let (delivery, thread) = (&news["deliveries"][0]["delivery"], &news["deliveries"][0]["thread"]["id"]);
    let reply = r#"{"text":"By date","thread_title":"Order of the list"}"#;
    json(&run_with_input(&database, Some(session), &["say", &delivery.to_string()], reply));
    let all = json(&run(&database, Some(session), &["conversation", &thread.to_string()]));
    assert_eq!(all["title"], "Order of the list");
    assert_eq!((&all["said"][0]["text"], &all["said"][1]["text"]), (&"Sort it".into(), &"By date".into()));
    assert!(!run(&database, Some(other), &["conversation", &thread.to_string()]).status.success());
}

#[test]
fn work_with_a_registered_pull_is_not_added() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "First", "--pull", "acme/app#1"]));
    let again = run(&database, None, &["work", "add", "Second", "--pull", "acme/app#2", "--pull", "acme/app#1"]);
    assert!(!again.status.success());
    assert_eq!(json(&run(&database, None, &["status"]))["works"].as_array().unwrap().len(), 1);
}

#[test]
fn inbox_marks_outside_text() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "Label", "--pull", "acme/app#1"]));
    let mut ledger = Ledger::open(&database).unwrap();
    let session = ledger.add_session(1, Path::new("/tmp"), 1).unwrap();
    let pull: PullKey = "acme/app#1".parse().unwrap();
    let status = PullStatus {
        title: "Fix".into(),
        state: PullState::Open,
        head: "a".into(),
        is_conflicting: Some(false),
        review: None,
        checks: vec![],
        ..PullStatus::default()
    };
    let failed = NewDelivery {
        source_id: "ci:1".into(),
        pull: pull.clone(),
        kind: DeliveryKind::CiFailed,
        detail: "unit https://example.com".into(),
    };
    ledger.save_status(&pull, &status, &[failed], 2).unwrap();
    let inbox = json(&run(&database, Some(session), &["inbox"]));
    let expected = serde_json::json!({"deliveries": [
        {"pull": "acme/app#1", "kind": "ci_failed", "external_text": "unit https://example.com", "at": 2}
    ]});
    assert_eq!(inbox, expected);
}

#[test]
fn inbox_outside_a_session_fails_with_a_reason() {
    let (_directory, database) = database();
    let output = run(&database, None, &["inbox"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("HANABOTTI_SESSION"));
}

const QUESTION: &str = r#"{"title": "Which order?", "background": "It's not in the ticket.\nBoth work.",
    "advice": "Updated", "choices": [{"label": "Updated", "detail": "Like the others"}, {"label": "Created"}],
    "panels": [{"title": "Others", "rows": [["Deals", "Updated"]]}], "blocks": null}"#;

/// A database with one work, one pull request, and one agent.
fn managed() -> (tempfile::TempDir, std::path::PathBuf, Ledger, i64) {
    let (directory, database) = database();
    json(&run(&database, None, &["work", "add", "Label", "--pull", "acme/app#1"]));
    let mut ledger = Ledger::open(&database).unwrap();
    let session = ledger.add_session(1, Path::new("/tmp"), 1).unwrap();
    (directory, database, ledger, session)
}

fn pick(label: &str) -> Answer {
    Answer::Prompts(vec![PromptAnswer { choices: vec![label.into()], text: "Thanks".into() }])
}

#[test]
fn ask_prints_the_number_and_is_listed() {
    let (_directory, database, ledger, session) = managed();
    let asked = run_with_input(&database, Some(session), &["ask", "--stops", "acme/app#1"], QUESTION);
    assert_eq!(json(&asked), serde_json::json!({"question": 1}));
    let question = ledger.questions().unwrap().remove(0);
    assert_eq!(question.content.background, "It's not in the ticket.\nBoth work.");
    assert_eq!(question.content.pull.unwrap().number, 1);
    assert_eq!(question.content.prompts[0].choices.len(), 2);
}

#[test]
fn login_that_works_already_is_not_asked_for() {
    let (directory, database, ledger, session) = managed();
    let login = r#"{"title": "Log in", "background": "It expired.", "blocks": {"text": "The check of dev"}, "action":
        {"kind": "login", "service": "gcloud", "target": "me@example.com", "steps": "`gcloud auth login`"}}"#;
    let ask = || run_with_input(&database, Some(session), &["ask"], login);
    let gcloud = directory.path().join("gcloud");
    write_program(&gcloud, "#!/bin/sh\necho SECRET\nexit 1\n");
    assert_eq!(json(&ask()), serde_json::json!({"question": 1}));
    assert_eq!(json(&ask()), serde_json::json!({"question": 2, "shown_with": 1}));
    write_program(&gcloud, "#!/bin/sh\necho SECRET\necho SECRET >&2\n");
    let done = ask();
    assert_eq!(json(&done), serde_json::json!({"question": null, "is_done": true}));
    assert!(done.stderr.is_empty());
    assert_eq!(ledger.questions().unwrap().len(), 2);
}

#[test]
fn ask_names_the_question_that_it_follows() {
    let (_directory, database, ledger, session) = managed();
    json(&run_with_input(&database, Some(session), &["ask"], QUESTION));
    let next = r#"{"title": "x", "background": "x", "follows": 1, "blocks": null}"#;
    json(&run_with_input(&database, Some(session), &["ask"], next));
    assert_eq!(ledger.question(2).unwrap().unwrap().content.follows, Some(1));
    let unknown = run_with_input(&database, Some(session), &["ask"], &next.replace('1', "9"));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("no question 9"));
}

#[test]
fn unknown_or_missing_fields_are_rejected() {
    let (_directory, database, ledger, session) = managed();
    for input in [
        r#"{"title": "x"}"#,
        r#"{"background": "x"}"#,
        r#"{"title": " ", "background": "x"}"#,
        r#"{"title": "x", "background": "x", "blocks": null, "recommended": "y"}"#,
        r#"{"title": "x", "background": "x", "blocks": null, "choices": [{"label": "a"}, {"label": "a"}]}"#,
        "x",
    ] {
        assert!(!run_with_input(&database, Some(session), &["ask"], input).status.success(), "{input}");
    }
    let other = run_with_input(&database, Some(session), &["ask", "--stops", "acme/app#2"], QUESTION);
    assert!(!other.status.success());
    assert_eq!(ledger.questions().unwrap(), []);
}

#[test]
fn ask_without_blocks_explains_how_to_add_it() {
    let (_directory, database, ledger, session) = managed();
    let draft = r#"{"to": "C1", "text": "x", "title": "x", "background": "x"}"#;
    for (command, input) in [("ask", r#"{"title": "x", "background": "x"}"#), ("draft", draft)] {
        let output = run_with_input(&database, Some(session), &[command], input);
        let error = String::from_utf8_lossy(&output.stderr);
        for part in ["\"blocks\" is missing", "\"blocks\": null", "\"tasks\": [12]", "hanabotti task add"] {
            assert!(error.contains(part), "{command}: {error}");
        }
    }
    let wrong = r#"{"title": "x", "background": "x", "blocks": "everything"}"#;
    let output = run_with_input(&database, Some(session), &["ask"], wrong);
    assert!(String::from_utf8_lossy(&output.stderr).contains("\"tasks\": [12]"));
    assert_eq!(ledger.questions().unwrap(), []);
}

#[test]
fn action_has_fixed_choices() {
    let (_directory, database, ledger, session) = managed();
    let ask = |more: &str| {
        let action = r#""action": {"kind": "login", "service": "gcloud", "steps": "Run `gcloud auth login`"}"#;
        let input =
            format!(r#"{{"title": "x", "background": "x", "blocks": {{"text": "The check"}}, {action}{more}}}"#);
        run_with_input(&database, Some(session), &["ask"], &input)
    };
    let error = ask(r#", "choices": [{"label": "a"}]"#);
    assert!(String::from_utf8_lossy(&error.stderr).contains("brings its own choices"));
    json(&ask(""));
    let question = ledger.question(1).unwrap().unwrap();
    let labels: Vec<_> = question.content.prompts[0].choices.iter().map(|choice| choice.label.as_str()).collect();
    assert_eq!(labels, ["済ませた", "今はできない"]);
    assert!(question.comes_first());
}

#[test]
fn action_has_to_say_what_stands_still() {
    let (_directory, database, ledger, session) = managed();
    let ask = |blocks: &str| {
        let input = format!(
            r#"{{"title": "x", "background": "x", "blocks": {blocks}, "action": {{"kind": "grant", "service": "x", "steps": "x"}}}}"#
        );
        run_with_input(&database, Some(session), &["ask"], &input)
    };
    let refused = ask("null");
    let error = String::from_utf8_lossy(&refused.stderr);
    for part in ["cannot be null", "\"tasks\": []", "ask when you need it"] {
        assert!(error.contains(part), "{error}");
    }
    assert_eq!(ledger.questions().unwrap(), []);
    json(&ask(r#"{"text": "The check of dev", "tasks": []}"#));
    assert!(ledger.question(1).unwrap().unwrap().comes_first());
}

#[test]
fn ask_outside_an_agent_fails() {
    let (_directory, database, _, _) = managed();
    let output = run_with_input(&database, None, &["ask"], QUESTION);
    assert!(String::from_utf8_lossy(&output.stderr).contains("HANABOTTI_SESSION"));
    assert!(!output.status.success());
}

#[test]
fn spoken_answer_is_recorded_without_waking_the_agent() {
    let (_directory, database, mut ledger, session) = managed();
    json(&run_with_input(&database, Some(session), &["ask"], QUESTION));
    let answer = r#"{"choices": ["Updated"]}"#;
    json(&run_with_input(&database, Some(session), &["answer", "1"], answer));
    assert!(ledger.question(1).unwrap().unwrap().answer.is_some());
    assert_eq!(ledger.read_inbox(session, 5).unwrap(), []);
}

#[test]
fn spoken_answer_is_refused_for_permissions_and_stuck_checks() {
    let (_directory, database, mut ledger, session) = managed();
    json(&run_with_input(&database, Some(session), &["ask"], QUESTION));
    let question = ledger.question(1).unwrap().unwrap().content;
    let tool = ToolCall {
        name: "Bash".into(),
        input: Value::Null,
        cwd: String::new(),
        agent: String::new(),
        can_answer: true,
    };
    let permission =
        NewQuestion { kind: QuestionKind::Permission, prompts: vec![], tool: Some(tool.clone()), ..question.clone() };
    let held = ledger.hold(session, &permission, i64::MAX / 2).unwrap();
    let stuck = NewQuestion { kind: QuestionKind::Stuck, ..question };
    let stuck = ledger.ask(1, &stuck, None, 2).unwrap().unwrap();
    for id in [held, stuck] {
        for input in [r#"{"choices": ["Updated"]}"#, r#""allow""#, "{}"] {
            let output = run_with_input(&database, Some(session), &["answer", &id.to_string()], input);
            assert!(!output.status.success(), "{id} {input}");
        }
        assert_eq!(ledger.question(id).unwrap().unwrap().answer, None);
    }
}

#[test]
fn inbox_separates_user_text_from_external_text() {
    let (_directory, database, mut ledger, session) = managed();
    json(&run_with_input(&database, Some(session), &["ask"], QUESTION));
    ledger.comment(1, "Why?", None, 2).unwrap().unwrap();
    let inbox = json(&run(&database, Some(session), &["inbox"]));
    let asked =
        serde_json::json!({"kind": "asked", "question": 1, "title": "Which order?", "user_text": "Why?", "at": 2});
    assert_eq!(inbox["deliveries"][0], asked);
    json(&run_with_input(&database, Some(session), &["reply", "1"], r#"{"text": "Because"}"#));
    assert_eq!(ledger.question(1).unwrap().unwrap().messages.len(), 2);
    ledger.answer(1, &pick("Updated"), 3).unwrap().unwrap();
    let inbox = json(&run(&database, Some(session), &["inbox"]));
    let answered = serde_json::json!({"kind": "answered", "question": 1, "title": "Which order?",
        "choices": ["Updated"], "user_text": "Thanks", "at": 3});
    assert_eq!(inbox["deliveries"][0], answered);
}

fn pulls(database: &Path) -> Vec<(String, String, String)> {
    let status = json(&run(database, None, &["status"]));
    let text = |value: &Value| value.as_str().unwrap().to_string();
    let pulls = status["works"][0]["pulls"].as_array().unwrap().iter();
    pulls.map(|pull| (text(&pull["repo"]), text(&pull["reach"]), text(&pull["last"]))).collect()
}

fn owned(texts: (&str, &str, &str)) -> (String, String, String) {
    (texts.0.into(), texts.1.into(), texts.2.into())
}

#[test]
fn new_pulls_follow_the_rules_of_their_repository() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "Label", "--pull", "Acme/App#1", "--pull", "ACME/infra#2"]));
    // GitHub finds any spelling, and the rules must apply to all of them.
    assert_eq!(pulls(&database), [owned(("acme/app", "qa", "qa")), owned(("acme/infra", "pull", "pull"))]);
}

#[test]
fn reach_can_be_chosen_when_a_work_is_added() {
    let (_directory, database) = database();
    let add = |step: &str| {
        let pulls = ["--pull", "acme/app#1", "--pull", "acme/infra#2"];
        run(&database, None, &[&["work", "add", "Label"], &pulls[..], &["--reach", step]].concat())
    };
    assert!(!add("live").status.success());
    json(&add("merge"));
    // The rules of a repository still limit it.
    assert_eq!(pulls(&database), [owned(("acme/app", "merge", "qa")), owned(("acme/infra", "pull", "pull"))]);
}

#[test]
fn agents_cannot_change_works() {
    let (_directory, database, _, session) = managed();
    assert!(!run(&database, Some(session), &["work", "remove", "1"]).status.success());
    let spawned = run(&database, Some(session), &["spawn", "1", "--cwd", "/tmp"]);
    assert!(String::from_utf8_lossy(&spawned.stderr).contains("agents cannot"));
    let output = run(&database, Some(session), &["work", "add", "Other", "--pull", "acme/app#2"]);
    assert!(!output.status.success());
    assert_eq!(json(&run(&database, None, &["status"]))["works"].as_array().unwrap().len(), 1);
}

#[test]
fn foreign_or_missing_pulls_are_rejected() {
    let (_directory, database) = database();
    for pull in ["acme/app#8", "acme/app#9"] {
        let output = run(&database, None, &["work", "add", "Label", "--pull", "acme/app#1", "--pull", pull]);
        assert!(!output.status.success(), "{pull}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(pull));
    }
    assert_eq!(json(&run(&database, None, &["status"]))["works"], serde_json::json!([]));
}

#[test]
fn added_pull_keeps_the_reach() {
    let (_directory, database, mut ledger, session) = managed();
    ledger
        .set_reaches(
            &[ReachChange {
                pull: "acme/app#1".parse().unwrap(),
                reach: Some(Step::Dev),
                by: ReachBy::User,
                is_shared: false,
            }],
            2,
        )
        .unwrap()
        .unwrap();
    let add = |pull: &str, like: &str, session| run(&database, session, &["pr", "add", pull, "--like", like]);
    json(&add("acme/app#2", "acme/app#1", Some(session)));
    assert_eq!(pulls(&database)[1], owned(("acme/app", "dev", "qa")));
    for (pull, like, session) in [
        ("acme/other#3", "acme/app#1", Some(session)),
        ("acme/app#9", "acme/app#1", Some(session)),
        ("acme/app#6", "acme/app#1", Some(session)),
        ("acme/app#3", "acme/app#7", Some(session)),
        ("acme/app#3", "acme/app#1", None),
    ] {
        assert!(!add(pull, like, session).status.success(), "{pull} {like}");
    }
    assert_eq!(pulls(&database).len(), 2);
}

#[test]
fn agent_asks_the_user_for_a_pull_of_another_work() {
    let (_directory, database, mut ledger, session) = managed();
    json(&run(&database, None, &["work", "add", "Old list", "--pull", "acme/app#2"]));
    let add = |pull: &str| {
        let output = run(&database, Some(session), &["pr", "add", pull, "--like", "acme/app#1"]);
        String::from_utf8(output.stderr).unwrap()
    };
    assert!(add("acme/app#2").contains("hanabotti pr move acme/app#2"));
    assert!(add("acme/app#6").contains("hanabotti pr move acme/app#6"));
    let ask = |session, pull: &str, input: &str| run_with_input(&database, session, &["pr", "move", pull], input);
    let reason = r#"{"reason": "The label is part of it"}"#;
    for (session, pull, input) in [
        (None, "acme/app#2", reason),
        (Some(session), "acme/app#8", reason),
        (Some(session), "acme/app#9", reason),
        (Some(session), "acme/app#1", reason),
        (Some(session), "acme/app#3", reason),
        (Some(session), "acme/app#2", r#"{"reason": " "}"#),
        (Some(session), "acme/app#2", r#"{"reason": "x", "choices": ["移す"]}"#),
        (Some(session), "acme/app#2", ""),
    ] {
        assert!(!ask(session, pull, input).status.success(), "{pull} {input}");
    }
    assert!(ledger.questions().unwrap().is_empty());

    // Any spelling of the repository means the same.
    assert_eq!(json(&ask(Some(session), "Acme/App#2", reason)), serde_json::json!({"question": 1}));
    let again = ask(Some(session), "acme/app#2", reason);
    assert!(String::from_utf8_lossy(&again.stderr).contains("question 1"));
    let question = ledger.question(1).unwrap().unwrap().content;
    assert_eq!((question.kind, question.moving.unwrap().from), (QuestionKind::Move, Some(2)));
    for input in [r#"{"choices": ["移す"]}"#, r#"{"text": "Yes"}"#] {
        assert!(!run_with_input(&database, Some(session), &["answer", "1"], input).status.success(), "{input}");
    }

    let status = PullStatus { title: "Fix".into(), head: "a".into(), ..PullStatus::default() };
    let look =
        Look { pull: "acme/app#2".parse().unwrap(), status, reach: Step::Qa, last: LastStep::of_repository(Step::Qa) };
    ledger.answer_after_look(1, &[1], &pick("移す"), &[], Some(&look), 3).unwrap().unwrap();
    let news = json(&run(&database, Some(session), &["inbox"]))["deliveries"][0].take();
    assert_eq!((&news["kind"], &news["choices"][0]), (&"answered".into(), &"移す".into()));
    assert_eq!((&news["user_text"], &news["result"]["is_moved"]), (&"Thanks".into(), &true.into()));
    assert!(news["result"]["text"].as_str().unwrap().contains("元の仕事「Old list」は"));
    assert!(news["rule"].as_str().unwrap().contains("pr ready"));
    // The work that is left without anything has ended.
    let status = json(&run(&database, None, &["status"]));
    assert_eq!(status["works"].as_array().unwrap().len(), 1);
    assert_eq!(status["works"][0]["pulls"].as_array().unwrap().len(), 2);

    let old = json(&ask(Some(session), "acme/app#6", reason));
    ledger.answer(old["question"].as_i64().unwrap(), &pick("今のままにする"), 4).unwrap().unwrap();
    let news = json(&run(&database, Some(session), &["inbox"]))["deliveries"][0].take();
    assert_eq!((&news["choices"][0], &news["result"]), (&"今のままにする".into(), &Value::Null));
    assert_eq!(pulls(&database).len(), 2);
}

#[test]
fn agents_report_what_is_ready_and_what_they_saw() {
    let (_directory, database, mut ledger, session) = managed();
    let pull: PullKey = "acme/app#1".parse().unwrap();
    let open = PullStatus { head: "a".into(), ..PullStatus::default() };
    ledger.save_status(&pull, &open, &[], 2).unwrap();
    let report = |arguments: &[&str]| run(&database, Some(session), arguments);
    json(&report(&["pr", "ready", "acme/app#1", "--head", "a"]));
    assert!(!report(&["pr", "ready", "acme/app#1", "--head", "b"]).status.success());
    ledger.save_status(&pull, &PullStatus { state: PullState::Merged, ..open }, &[], 3).unwrap();
    json(&report(&["pr", "done", "acme/app#1", "--step", "dev", "--result", "一覧が開かない", "--failed"]));
    json(&report(&["pr", "done", "acme/app#1", "--step", "dev", "--result", "一覧が開いた"]));
    for wrong in [["--step", "merge"], ["--step", "pull"], ["--step", "live"]] {
        let arguments = [&["pr", "done", "acme/app#1"], &wrong[..], &["--result", "x"]].concat();
        assert!(!report(&arguments).status.success(), "{wrong:?}");
    }
    let card = ledger.board().unwrap().remove(0).pulls.remove(0);
    assert_eq!((card.done, card.results.len(), card.results[0].text.as_str()), (Step::Dev, 1, "一覧が開いた"));
}

#[test]
fn later_has_limits() {
    let (_directory, database, mut ledger, session) = managed();
    let later = |minutes: &str| run(&database, Some(session), &["pr", "later", "acme/app#1", "--minutes", minutes]);
    let closed = PullStatus { state: PullState::Closed, ..PullStatus::default() };
    ledger.save_status(&"acme/app#1".parse().unwrap(), &closed, &[], 2).unwrap();
    assert!(!later("20").status.success());
    let merged = PullStatus { state: PullState::Merged, ..PullStatus::default() };
    ledger.save_status(&"acme/app#1".parse().unwrap(), &merged, &[], 2).unwrap();
    for minutes in ["4", "721", "x", "-5"] {
        assert!(!later(minutes).status.success(), "{minutes}");
    }
    json(&later("5"));
    json(&later("720"));
}

/// Answers like Slack for as long as the test runs. The first line of a request names the method.
fn slack() -> String {
    use std::io::Read;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut buffer = vec![0; 8192];
            let length = stream.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..length]).into_owned();
            let body = if request.contains("conversations.replies") && request.contains("ts=100.000001") {
                r#"{"ok":true,"messages":[{"ts":"100.000001","thread_ts":"99.000001","user":"U1","text":"When, <@U2>?"}]}"#
            } else if request.contains("conversations.replies") {
                r#"{"ok":false,"error":"thread_not_found"}"#
            } else if request.contains("search.messages") {
                r#"{"ok":true,"messages":{"matches":[{"channel":{"id":"C1","name":"support"}}]}}"#
            } else if request.contains("users.info") && request.contains("user=U9") {
                r#"{"ok":false,"error":"user_not_found"}"#
            } else if request.contains("users.info") {
                r#"{"ok":true,"user":{"name":"hana","profile":{"display_name":"Hana"}}}"#
            } else {
                r#"{"ok":false,"error":"unexpected"}"#
            };
            write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{body}")
                .unwrap();
        }
    });
    url
}

fn draft(database: &Path, url: Option<&str>, to: &str, text: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hanabotti"));
    command.arg("draft").env("HANABOTTI_DB", database).env("HOME", database.parent().unwrap());
    command.env("HANABOTTI_SESSION", "1").env_remove("HANABOTTI_SLACK_URL");
    if let Some(url) = url {
        command.env("HANABOTTI_SLACK_URL", url);
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let input = serde_json::json!({ "to": to, "text": text, "title": "Send this?", "background": "They asked.", "blocks": null, "expects_reply": false });
    let _ = child.stdin.take().unwrap().write_all(input.to_string().as_bytes());
    child.wait_with_output().unwrap()
}

#[test]
fn draft_for_github_says_how_to_write_there() {
    let (_directory, database, ledger, _) = managed();
    for to in [
        "https://github.com/acme/app/pull/7",
        "https://github.com/acme/app/issues/7#issuecomment-5",
        "https://github.com/acme/app/pull/7#pullrequestreview-8",
        "https://github.com/acme/app/pull/7#discussion_r6",
        "https://github.com/acme/app/pull/7/files#r6",
        "https://github.com/acme/app/commit/7",
        "http://www.GitHub.com/acme/app/pull/7",
        "github.com/acme/app/pull/7",
    ] {
        let output = draft(&database, None, to, "Fixed");
        assert!(!output.status.success(), "{to}");
        let error = String::from_utf8_lossy(&output.stderr);
        for part in ["needs no approval", "gh pr comment", "gh issue comment", "/comments/ID/replies", "in_reply_to_id"]
        {
            assert!(error.contains(part), "{to}: {error}");
        }
    }
    assert_eq!(ledger.questions().unwrap(), []);
}

#[test]
fn draft_names_the_place_as_slack_knows_it() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "Label", "--pull", "acme/app#1"]));
    Ledger::open(&database).unwrap().add_session(1, Path::new("/tmp"), 1).unwrap();
    let url = slack();
    let link = "https://acme.slack.com/archives/C1/p100000001";
    json(&draft(&database, Some(&url), link, "<@U1> 72 hours"));
    let question = Ledger::open(&database).unwrap().questions().unwrap().remove(0);
    let stored = question.content.draft.unwrap();
    assert_eq!((stored.channel.as_str(), stored.thread_ts.as_deref()), ("C1", Some("99.000001")));
    assert_eq!((stored.place.as_str(), stored.link.as_str()), ("#support", link));
    assert_eq!(stored.names, [("U1".to_string(), "Hana".to_string())]);
    assert!(!stored.expects_reply);
    let parent = stored.parent.unwrap();
    assert_eq!((parent.author.as_str(), parent.text.as_str()), ("Hana", "When, @Hana?"));
}

#[test]
fn draft_that_cannot_go_out_is_not_listed() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "Label", "--pull", "acme/app#1"]));
    Ledger::open(&database).unwrap().add_session(1, Path::new("/tmp"), 1).unwrap();
    let url = slack();
    for (url, to, text) in [
        (Some(url.as_str()), "https://acme.slack.com/archives/C1/p200000001", "72 hours"),
        (Some(url.as_str()), "https://other.slack.com/archives/C1/p100000001", "72 hours"),
        (Some(url.as_str()), "C1", " "),
        (Some(url.as_str()), "C1", "<@U9> 72 hours"),
        // The real Slack is out of reach of a trial run.
        (None, "C1", "72 hours"),
        (Some("https://slack.com"), "C1", "72 hours"),
    ] {
        assert!(!draft(&database, url, to, text).status.success(), "{to} {text}");
    }
    assert_eq!(Ledger::open(&database).unwrap().questions().unwrap(), []);
}

#[test]
fn concierge_keeps_its_own_conversations_up_to_date() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "Exports", "--project", "--goal", "Everyone"]));
    let mut ledger = Ledger::open(&database).unwrap();
    let concierge = ledger.start_concierge(1).unwrap();
    let session = ledger.add_session(concierge, Path::new("/tmp"), 1).unwrap();
    let url = slack();
    let set = |input: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hanabotti"));
        command.args(["thread", "set", "https://acme.slack.com/archives/C1/p100000001"]);
        command.env("HANABOTTI_DB", &database).env("HOME", database.parent().unwrap());
        command.env("HANABOTTI_SESSION", session.to_string()).env("HANABOTTI_SLACK_URL", &url);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        json(&child.wait_with_output().unwrap());
        let status = json(&run(&database, Some(session), &["status"]));
        let works = status["works"].as_array().unwrap();
        let threads = |work: i64| works.iter().find(|one| one["id"] == work).unwrap()["about"]["threads"].clone();
        assert_eq!(threads(1), serde_json::json!([]), "the other work has none");
        threads(concierge)[0].clone()
    };
    let waiting = set(r#"{"title": "Limit", "turn": "them", "due": "2999-01-06"}"#);
    assert_eq!((&waiting["turn"], &waiting["due"]), (&"them".into(), &"2999-01-06".into()));
    assert!(waiting["id"].is_i64() && waiting["link"].is_string());
    let of_another = ["thread", "set", "https://acme.slack.com/archives/C1/p100000001", "--work", "1"];
    let refused = run_with_input(&database, Some(session), &of_another, r#"{"title": "Limit", "turn": "me"}"#);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("only their own work"));
    assert_eq!(set(r#"{"title": "Limit", "turn": "done"}"#)["turn"], "done");
}

#[test]
fn agent_keeps_the_project_up_to_date() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "Exports", "--project", "--goal", "Everyone", "--ticket", "DEMO-1"]));
    json(&run(&database, None, &["work", "add", "Single", "--pull", "acme/app#1"]));
    let session = Ledger::open(&database).unwrap().add_session(1, Path::new("/tmp"), 1).unwrap();
    json(&run_with_input(&database, Some(session), &["task", "add"], r#"{"title": "It's here", "state": "running"}"#));
    let note = r#"{"kind": "decision", "text": "72 hours", "reason": "Support asked"}"#;
    json(&run_with_input(&database, Some(session), &["note", "add"], note));
    let unexplained = r#"{"kind": "decision", "text": "72 hours"}"#;
    assert!(!run_with_input(&database, Some(session), &["note", "add"], unexplained).status.success());
    json(&run(&database, None, &["project", "goal", "Admins", "--work", "1"]));
    // The next agent takes the goal for the word of the user.
    assert!(!run(&database, Some(session), &["project", "goal", "Everything"]).status.success());
    json(&run(&database, None, &["project", "phase", "build", "--work", "1"]));
    let url = slack();
    let mut command = Command::new(env!("CARGO_BIN_EXE_hanabotti"));
    command.args(["thread", "set", "https://acme.slack.com/archives/C1/p100000001"]);
    command.env("HANABOTTI_DB", &database).env("HOME", database.parent().unwrap());
    command.env("HANABOTTI_SESSION", session.to_string()).env("HANABOTTI_SLACK_URL", url);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(br#"{"title": "Limit", "turn": "me"}"#).unwrap();
    json(&child.wait_with_output().unwrap());
    let about = &json(&run(&database, None, &["status"]))["works"][0]["about"];
    assert_eq!((&about["phase"], &about["tasks"][0]["title"]), (&"build".into(), &"It's here".into()));
    assert_eq!(
        (&about["threads"][0]["place"], &about["watches"][0]["thread_ts"]),
        (&"#support".into(), &"99.000001".into())
    );
    let link = "https://acme.slack.com/archives/C1/p100000001";
    // Slack may not know the place any more.
    json(&run(&database, Some(session), &["watch", "remove", link]));
    let about = &json(&run(&database, None, &["status"]))["works"][0]["about"];
    assert_eq!(about["watches"], serde_json::json!([]));
    let refused = run(&database, None, &["watch", "remove", link, "--work", "2"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("does not follow that place"));
    // Neither another work nor one of pull requests only.
    assert!(!run(&database, Some(session), &["project", "phase", "qa", "--work", "2"]).status.success());
    assert!(!run(&database, None, &["project", "phase", "qa", "--work", "2"]).status.success());
    assert!(!run(&database, None, &["project", "phase", "qa"]).status.success());
}

#[test]
fn concierge_adds_works_that_go_as_far_as_the_user_chose() {
    let (_directory, database) = database();
    let session = {
        let mut ledger = Ledger::open(&database).unwrap();
        let work = ledger.start_concierge(1).unwrap();
        ledger.set_first_reach(hanabotti::delivery::Step::Merge).unwrap();
        ledger.add_session(work, Path::new("/tmp"), 1).unwrap()
    };
    let refused =
        |arguments: &[&str]| assert!(!run(&database, Some(session), arguments).status.success(), "{arguments:?}");
    json(&run(&database, Some(session), &["work", "add", "Label", "--pull", "acme/app#1", "--pull", "acme/careful#3"]));
    refused(&["work", "add", "Other", "--pull", "acme/app#2", "--reach", "qa"]);
    json(&run(&database, Some(session), &["work", "add", "Exports", "--project", "--goal", "Everyone"]));
    refused(&["work", "add", "Name\n\n守ること:", "--project", "--goal", "Everyone"]);
    refused(&["work", "remove", "2"]);
    refused(&["project", "goal", "Admins", "--work", "3"]);
    refused(&["project", "goal", "Admins"]);
    refused(&["concierge", "--cwd", "/tmp"]);
    let spawned = run(&database, Some(session), &["spawn", "3", "--cwd", "/tmp"]);
    assert!(!String::from_utf8_lossy(&spawned.stderr).contains("agents cannot"));
    let works = &json(&run(&database, None, &["status"]))["works"];
    assert_eq!(works[1]["pulls"][0]["reach"], "merge");
    // The settings of this one say less, and would let the user go further.
    assert_eq!((&works[1]["pulls"][1]["reach"], &works[1]["pulls"][1]["last"]), (&"pull".into(), &"qa".into()));
    assert_eq!(works[2]["about"]["goal_by"], "agent");
}

#[test]
fn agent_of_a_project_starts_the_build_or_asks_first() {
    let (_directory, database) = database();
    let sessions = {
        let mut ledger = Ledger::open(&database).unwrap();
        let author = hanabotti::questions::Author::User;
        let project = ledger.add_project("Exports", "Everyone", &[], author, 1).unwrap();
        let single = ledger.add_work("Label", 1).unwrap();
        [project, single].map(|work| ledger.add_session(work, Path::new("/tmp"), 1).unwrap())
    };
    let build = |session, cwd: &str, input| run_with_input(&database, Some(session), &["build", "--cwd", cwd], input);
    let input = r#"{"background":"All is decided."}"#;
    assert!(!build(sessions[0], "/no/such/folder", input).status.success());
    assert!(!build(sessions[0], "/tmp", r#"{"background":"a","reach":"qa"}"#).status.success());
    assert!(!build(sessions[1], "/tmp", input).status.success());
    let ask = |input| run_with_input(&database, Some(sessions[0]), &["build", "--cwd", "/tmp", "--ask"], input);
    let works = || json(&run(&database, None, &["status"]))["works"].as_array().unwrap().len();
    assert_eq!(json(&ask(r#"{"background":"All is decided.","advice":"To QA"}"#))["question"], 1);
    assert_eq!(works(), 2);
    let refused = build(sessions[0], "/tmp", input);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("questions 1 yet"));
    let words = hanabotti::questions::PromptAnswer { choices: vec![], text: "Yes".into() };
    let words = hanabotti::questions::Answer::Prompts(vec![words]);
    Ledger::open(&database).unwrap().answer(1, &words, 2).unwrap().unwrap();
    assert!(!build(sessions[0], "/tmp", r#"{"background":"a","advice":"b"}"#).status.success());
    assert_eq!(json(&build(sessions[0], "/tmp", input)), serde_json::json!({ "build": 3, "reach": "qa" }));
    assert_eq!(works(), 3);
}

#[test]
fn build_runs_its_tasks_and_orders_its_pulls() {
    let (_directory, database) = database();
    let (project, builder) = {
        let mut ledger = Ledger::open(&database).unwrap();
        let author = hanabotti::questions::Author::User;
        let work = ledger.add_project("Exports", "Everyone", &["DEMO-1".into()], author, 1).unwrap();
        let project = ledger.add_session(work, Path::new("/tmp"), 1).unwrap();
        let plan = hanabotti::questions::BuildPlan { cwd: "/tmp".into() };
        let question = hanabotti::questions::about_build(plan, "Decided".into(), String::new());
        let question = ledger.ask_to_build(work, &question, 1).unwrap();
        ledger.answer(question, &pick(hanabotti::questions::BUILD_TO_QA), 1).unwrap().unwrap();
        (project, ledger.sessions().unwrap()[1].id)
    };
    let does = |session, arguments: &[&str], input: &str| {
        run_with_input(&database, Some(session), arguments, input).status.success()
    };
    let add =
        |paths: &str| does(builder, &["task", "add"], &format!(r#"{{"title":"T","state":"stopped","paths":{paths}}}"#));
    assert!(add(r#"["src"]"#) && add(r#"["src/api"]"#));
    assert!(!add(r#"["src/*"]"#), "a wildcard");
    assert!(!does(builder, &["task", "add"], r#"{"title":"T","state":"stopped"}"#), "no paths");
    assert!(!does(project, &["task", "start", "1"], ""));
    assert!(does(builder, &["task", "start", "1"], ""));
    assert!(!does(builder, &["task", "start", "2"], ""));
    assert!(does(builder, &["pr", "add", "acme/app#1", "--ticket", "DEMO-1"], ""));
    assert!(does(builder, &["pr", "add", "acme/infra#2", "--after", "acme/app#1"], ""));
    assert!(!does(builder, &["pr", "order", "acme/app#1", "--after", "acme/infra#2"], ""), "a circle");
    assert!(!does(project, &["pr", "add", "acme/app#3"], ""));
    assert!(does(builder, &["project", "phase", "dev"], ""));
    assert!(does(builder, &["note", "add"], r#"{"kind":"decision","text":"CSV","reason":"Small"}"#));
    assert!(!does(project, &["tell"], r#"{"text":"72 hours"}"#), "it does not say whether that changes the build");
    assert!(does(project, &["tell"], r#"{"text":"72 hours","is_spec_change":true}"#));
    assert!(!does(builder, &["tell"], r#"{"text":"24 hours","is_spec_change":true}"#));
    assert!(does(builder, &["pr", "unready", "acme/app#1"], ""));
    let inbox = json(&run(&database, Some(builder), &["inbox"]));
    assert_eq!(inbox["deliveries"][0]["kind"], "answered");
    assert_eq!(inbox["deliveries"][1]["agent_text"], "72 hours");
    assert_eq!(inbox["deliveries"][1]["is_spec_change"], true);
    assert_eq!(inbox["deliveries"][1]["from"], serde_json::json!({ "work": 1, "name": "Exports", "role": "project" }));
    assert_eq!(inbox["deliveries"][1]["rule"], serde_json::Value::Null, "its own project may change what it builds");
    assert_eq!(inbox["deliveries"][1]["stopped_pulls"], "all");
    let news = r#"{"text":"Beta is out","is_spec_change":false}"#;
    assert!(!does(project, &["tell", "--stops", "acme"], news), "no pull request");
    assert!(!does(project, &["tell", "--stops", "acme/app#9"], news), "not a pull request of the build");
    assert!(does(project, &["tell", "--stops", "acme/app#1"], news));
    assert!(does(project, &["tell", "--to", "2", "--stops", "none"], news));
    let inbox = json(&run(&database, Some(builder), &["inbox"]));
    let stopped: Vec<_> = inbox["deliveries"].as_array().unwrap().iter().map(|one| &one["stopped_pulls"]).collect();
    assert_eq!(stopped, [&serde_json::json!(["acme/app#1"]), &serde_json::json!([])]);
    let single = {
        let mut ledger = Ledger::open(&database).unwrap();
        let work = ledger.add_work("Label", 1).unwrap();
        ledger.add_session(work, Path::new("/tmp"), 1).unwrap()
    };
    let to_builder = ["tell", "--to", "2"];
    assert!(!does(single, &to_builder, r#"{"text":"Sort","user_request":" "}"#), "no words of the user");
    assert!(!does(single, &to_builder, r#"{"text":"Sort","from":{"work":1}}"#), "nobody chooses who they are");
    assert!(!does(single, &["tell", "--to", "x"], r#"{"text":"Sort"}"#));
    assert!(does(single, &to_builder, r#"{"text":"Sort","user_request":"Sort by date"}"#));
    let told = &json(&run(&database, Some(builder), &["inbox"]))["deliveries"][0];
    assert_eq!((&told["user_request"], &told["from"]["role"]), (&"Sort by date".into(), &"single".into()));
    assert!(told["rule"].as_str().unwrap().contains("pr unready"));
    assert!(!run(&database, None, &["status"]).stdout.windows(12).any(|part| part == b"Sort by date"));
    Ledger::open(&database).unwrap().instruct(1, "Sort by `date`\n", &[PNG.to_vec()], "a", 1).unwrap().unwrap();
    let inbox = json(&run(&database, Some(project), &["inbox"]));
    let told = inbox["deliveries"].as_array().unwrap().iter().find(|one| one["from"]["role"] == "user").unwrap();
    assert_eq!((&told["user_request"], &told["agent_text"]), (&"Sort by `date`\n".into(), &"".into()));
    assert_eq!(told["is_spec_change"], serde_json::Value::Null, "nobody has judged that");
    assert!(told["rule"].as_str().unwrap().contains("pr unready"));
    assert!(told["rule"].as_str().unwrap().contains("doc save"), "it says how to see the picture");
    let instruction = told["delivery"].to_string();
    assert!(told["rule"].as_str().unwrap().contains("hanabotti say"), "older briefs do not know it");
    assert!(does(project, &["say", &instruction], r#"{"text":"I sort it","question":null}"#));
    assert!(does(
        project,
        &["say", &instruction],
        r#"{"text":"Done","panels":[{"title":"Rows","rows":[["All","3"]]}]}"#
    ));
    assert!(!does(project, &["say", &instruction], r#"{"text":" "}"#));
    assert!(!does(project, &["say", &instruction], r#"{"text":"Done","work":2}"#), "nobody chooses who they are");
    assert!(!does(project, &["say", "x"], r#"{"text":"Done"}"#));
    assert!(!does(builder, &["say", &instruction], r#"{"text":"Done"}"#), "another agent was told");
    let picture = told["pictures"][0]["id"].to_string();
    let file = database.with_file_name("pasted.png");
    let save = ["doc", "save", &picture, file.to_str().unwrap()];
    assert!(!does(builder, &save, ""), "another agent was told");
    assert!(does(project, &save, "") && std::fs::read(&file).unwrap() == PNG);
    let question = r#"{"title":"Which order?","background":"Two are possible.","blocks":null,"effect":"The list is built.","advice":"Newest first","choices":[{"label":"Newest","detail":""}]}"#;
    assert!(!does(project, &["ask", "--stops", "acme/app#9"], question), "not a pull request of the build");
    assert!(!does(builder, &["ask", "--pull", "acme/app#1"], question), "only one way to say it");
    let asked =
        json(&run_with_input(&database, Some(project), &["ask", "--stops", "acme/app#1,acme/infra#2"], question));
    let asked = asked["question"].to_string();
    assert_eq!(asked, "2", "a refused question is not stored");
    for stops in ["none", "all", "acme/app#1"] {
        assert!(does(project, &["stops", &asked, stops], ""), "{stops}");
    }
    assert!(!does(project, &["stops", &asked, "acme"], ""));
    let works = &json(&run(&database, None, &["status"]))["works"];
    assert_eq!((&works[0]["about"]["phase"], &works[0]["about"]["notes"][0]["text"]), (&"dev".into(), &"CSV".into()));
    let pulls = &works[1]["pulls"];
    assert_eq!((&pulls[0]["reach"], &pulls[1]["reach"]), (&"qa".into(), &"pull".into()));
    assert_eq!(pulls[1]["after"], serde_json::json!(["acme/app#1"]));
}

#[test]
fn build_ends_without_a_pull() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "Filter", "--goal", "Merge on the local main"]));
    let session = Ledger::open(&database).unwrap().add_session(1, Path::new("/tmp"), 1).unwrap();
    let does = |arguments: &[&str], input: &str| run_with_input(&database, Some(session), arguments, input);
    let is_unfinished =
        || json(&run(&database, None, &["status"]))["works"][0]["about"]["is_unfinished"].as_bool().unwrap();
    json(&does(&["task", "add"], r#"{"title":"Filter","state":"stopped","paths":["web"]}"#));
    let refused = does(&["finish"], "");
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("1 (Filter)"));
    for minutes in ["3", "4", "721", "x", "-5"] {
        assert!(!does(&["later", "--minutes", minutes], "").status.success(), "{minutes}");
    }
    json(&does(&["later", "--minutes", "5"], ""));
    json(&does(&["later", "--minutes", "720"], ""));
    let waiting = does(&["task", "set", "1"], r#"{"state":"waiting"}"#);
    assert!(String::from_utf8(waiting.stderr).unwrap().contains("use \"stopped\""));
    json(&does(&["task", "set", "1"], r#"{"state":"done"}"#));
    assert!(is_unfinished());
    let outside = run(&database, None, &["finish"]);
    assert!(String::from_utf8_lossy(&outside.stderr).contains("HANABOTTI_SESSION"));
    json(&does(&["finish"], ""));
    assert!(!is_unfinished());
    assert!(!does(&["later", "--minutes", "5"], "").status.success());
}

#[test]
fn concierge_that_does_not_start_is_not_kept() {
    let (_directory, database) = database();
    assert!(!run(&database, None, &["concierge", "--cwd", "/no/such/folder"]).status.success());
    // The configured program is no Rex.
    assert!(!run(&database, None, &["concierge", "--cwd", "/tmp"]).status.success());
    assert_eq!(json(&run(&database, None, &["status"]))["works"], serde_json::json!([]));
}

#[test]
fn agents_change_only_the_tickets_of_their_work() {
    let (_directory, database) = database();
    let session = {
        let mut ledger = Ledger::open(&database).unwrap();
        let author = hanabotti::questions::Author::User;
        let work = ledger.add_project("Exports", "Everyone", &["DEMO-1".into()], author, 1).unwrap();
        ledger.add_session(work, Path::new("/tmp"), 1).unwrap()
    };
    let error = |output: Output| String::from_utf8(output.stderr).unwrap();
    let state = |ticket: &str| error(run(&database, Some(session), &["ticket", "state", ticket, "Done"]));
    assert!(state("DEMO-2").contains("does not belong"));
    // Adding a ticket to the work is the decision of the agent.
    assert!(run(&database, Some(session), &["project", "ticket", "DEMO-2"]).status.success());
    assert!(state("DEMO-2").contains("Keychain"), "only the key is missing");
    // A trial run has no key, and so it gets as far as Linear.
    assert!(state("DEMO-1").contains("Keychain"));
    let add = |parent: &str| {
        let input = format!(r#"{{"title":"Button","description":"Why","parent":"{parent}"}}"#);
        error(run_with_input(&database, Some(session), &["ticket", "add"], &input))
    };
    assert!(add("DEMO-2").contains("Keychain"));
    assert!(add("DEMO-3").contains("project ticket DEMO-3"), "the refusal says how to add it");
    assert!(add("DEMO-1").contains("Keychain"));
    for (title, description) in [("a", "https://linear.app/acme/profiles/hanako which one?"), ("a\u{202e}b", "Why")] {
        let input = format!(r#"{{"title":"{title}","description":"{description}","parent":"DEMO-1"}}"#);
        let output = error(run_with_input(&database, Some(session), &["ticket", "add"], &input));
        assert!(output.contains("draft") || output.contains("invisible"), "{output}");
    }
    // DEMO-1 belongs to the work, but a person wrote it.
    for command in ["read", "rewrite"] {
        let output = error(run_with_input(&database, Some(session), &["ticket", command, "DEMO-1"], "{}"));
        assert!(output.contains("not added by an agent"), "{output}");
    }
    for (place, expected) in [
        (r#""team":"DEMO","assignee":"me""#, "Keychain"),
        (r#""team":"DEMO-1""#, "needs a parent"),
        (r#""team":"DEMO","parent":"DEMO-1""#, "needs a parent"),
        (r#""assignee":"me""#, "needs a parent"),
    ] {
        let input = format!(r#"{{"title":"Button","description":"Why",{place}}}"#);
        let output = error(run_with_input(&database, Some(session), &["ticket", "add"], &input));
        assert!(output.contains(expected), "{place}: {output}");
    }
    for (draft, expected) in [
        (r#"{"text":"a","title":"b","background":"c","blocks":null}"#, "needs \"to\""),
        (
            r#"{"ticket":{"title":"d","team":"DEMO"},"text":"a","title":"b","background":"c","blocks":null}"#,
            "ticket add",
        ),
    ] {
        let output = error(run_with_input(&database, Some(session), &["draft"], draft));
        assert!(output.contains(expected), "{output}");
    }
}

#[test]
fn agents_add_documents_to_linear_only_for_their_tickets() {
    let (_directory, database) = database();
    let session = {
        let mut ledger = Ledger::open(&database).unwrap();
        let author = hanabotti::questions::Author::User;
        let work = ledger.add_project("Exports", "Everyone", &["DEMO-1".into()], author, 1).unwrap();
        ledger.save_added_document(work, "0a1b2c3d4e5f").unwrap();
        ledger.add_session(work, Path::new("/tmp"), 1).unwrap()
    };
    let refusal = |arguments: &[&str], input: &str| {
        String::from_utf8(run_with_input(&database, Some(session), arguments, input).stderr).unwrap()
    };
    let words = r#""title":"How it works","content":"Why""#;
    for (input, expected) in [
        // A trial run has no key, and so it gets as far as Linear.
        (format!(r#"{{{words},"ticket":"DEMO-1","place":"ticket"}}"#), "Keychain"),
        (format!(r#"{{{words},"ticket":"DEMO-1","place":"project"}}"#), "Keychain"),
        (format!(r#"{{{words},"ticket":"DEMO-2","place":"ticket"}}"#), "does not belong"),
        (format!(r#"{{{words},"ticket":"DEMO-1","place":"personal"}}"#), "personal"),
        (format!(r#"{{{words},"place":"ticket"}}"#), "ticket"),
        (format!(r#"{{{words},"ticket":"DEMO-1","place":"ticket","owner":"me"}}"#), "owner"),
        (r#"{"title":"a","content":" ","ticket":"DEMO-1","place":"ticket"}"#.into(), "content"),
        (
            r#"{"title":"a","content":"https://linear.app/acme/profiles/someone","ticket":"DEMO-1","place":"ticket"}"#
                .into(),
            "may call a person",
        ),
    ] {
        let output = refusal(&["linear-doc", "add"], &input);
        assert!(output.contains(expected), "{input}: {output}");
    }
    let link = |slug: &str| format!("https://linear.app/acme/document/how-it-works-{slug}");
    let rewrite = r#"{"version":"1","content":"Because"}"#;
    for command in ["read", "rewrite"] {
        assert!(refusal(&["linear-doc", command, &link("0a1b2c3d4e5f")], rewrite).contains("Keychain"));
        assert!(refusal(&["linear-doc", command, &link("5e4d3c2b1a0f")], rewrite).contains("not added by an agent"));
    }
}

#[test]
fn agent_reads_what_a_rewrite_in_linear_drops() {
    let (_directory, database) = database();
    let session = {
        let mut ledger = Ledger::open(&database).unwrap();
        let author = hanabotti::questions::Author::User;
        let work = ledger.add_project("Exports", "Everyone", &[], author, 1).unwrap();
        ledger.save_added_document(work, "0a1b2c3d4e5f").unwrap();
        ledger.save_added_ticket(work, &added_ticket("DEMO-1")).unwrap();
        ledger.add_session(work, Path::new("/tmp"), 1).unwrap()
    };
    let document = r#"{"data":{"document":{"title":"How","content":"Why","trashed":false,"archivedAt":null}}}"#;
    let ticket = r#"{"data":{"issue":{"identifier":"DEMO-1","title":"How","description":"Why"}}}"#;
    for (arguments, words, answer) in [
        (["linear-doc", "read", "https://linear.app/acme/document/how-0a1b2c3d4e5f"], "content", document),
        (["ticket", "read", "DEMO-1"], "description", ticket),
    ] {
        let (url, server) = answer_once(answer);
        let output = Command::new(env!("CARGO_BIN_EXE_hanabotti"))
            .args(arguments)
            .env("HANABOTTI_DB", &database)
            .env("HANABOTTI_SESSION", session.to_string())
            .env("HANABOTTI_LINEAR_URL", url)
            .env("HOME", database.parent().unwrap())
            .output()
            .unwrap();
        let read = json(&output);
        server.join().unwrap();
        assert_eq!((&read["title"], &read[words]), (&"How".into(), &"Why".into()));
        assert!(read["version"].is_string());
        let lost = read["lost_by_rewrite"].as_str().unwrap();
        for part in ["linear:table-colwidths", "<u>", "width of an image"] {
            assert!(lost.contains(part), "{part}: {lost}");
        }
    }
}

#[test]
fn comment_on_an_own_ticket_needs_no_approval() {
    let (_directory, database) = database();
    let (work, session) = {
        let mut ledger = Ledger::open(&database).unwrap();
        let author = hanabotti::questions::Author::User;
        let work = ledger.add_project("Exports", "Everyone", &["DEMO-1".into()], author, 1).unwrap();
        (work, ledger.add_session(work, Path::new("/tmp"), 1).unwrap())
    };
    let draft = |assignee: &'static str, text: &str, calls_person: bool| {
        let (url, server) = answer_linear(assignee);
        let mut child = Command::new(env!("CARGO_BIN_EXE_hanabotti"))
            .arg("draft")
            .env("HANABOTTI_DB", &database)
            .env("HANABOTTI_SESSION", session.to_string())
            .env("HANABOTTI_LINEAR_URL", url)
            .env("HOME", database.parent().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let to = "https://linear.app/acme/issue/DEMO-1/how";
        let input = serde_json::json!({ "to": to, "text": text, "title": "Send?", "background": "Checked.", "blocks": null, "calls_person": calls_person });
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        let answer = json(&child.wait_with_output().unwrap());
        drop(server);
        answer
    };
    let own = draft(r#"{"id":"u1"}"#, "Works on dev", false);
    assert_eq!(own["needs_approval"], false, "{own}");
    let ledger = Ledger::open(&database).unwrap();
    let question = ledger.question(own["question"].as_i64().unwrap()).unwrap().unwrap();
    assert_eq!((question.work, question.answered_by), (work, Some(hanabotti::questions::AnsweredBy::Rule)));
    let with_address = draft(r#"{"id":"u1"}"#, "Signed in as sales@example.com", false);
    assert_eq!(with_address["needs_approval"], false, "{with_address}");
    let before = ledger.questions().unwrap().len();
    let returned = draft(r#"{"id":"u1"}"#, "sales@example.com and @hana work", false);
    assert_eq!((&returned["needs_rewrite"], &returned["question"]), (&true.into(), &serde_json::Value::Null));
    assert_eq!(returned["found"], serde_json::json!(["@hana"]));
    assert_eq!(ledger.questions().unwrap().len(), before, "the user sees nothing of it");
    for (assignee, text, calls_person, reason) in [
        (r#"{"id":"u2"}"#, "Works on qa", false, "担当"),
        (r#"{"id":"u2"}"#, "@hana works on qa", false, "担当"),
        ("null", "Works on qa too", false, "担当"),
        (r#"{"id":"u1"}"#, "@hana works", true, "メンション"),
        (r#"{"id":"u1"}"#, "Works on dev", false, "同じ文"),
    ] {
        let answer = draft(assignee, text, calls_person);
        assert_eq!(answer["needs_approval"], true, "{text}: {answer}");
        assert!(answer["reason"].as_str().unwrap().contains(reason), "{text}: {answer}");
        let question = ledger.question(answer["question"].as_i64().unwrap()).unwrap().unwrap();
        assert_eq!(question.state, hanabotti::questions::QuestionState::Open);
        assert_eq!(question.content.draft.unwrap().reason.as_deref(), answer["reason"].as_str());
    }
}

/// Stands for Linear, where the ticket has this assignee and the user is "u1". Answers until the test ends.
fn answer_linear(assignee: &'static str) -> (String, std::thread::JoinHandle<()>) {
    let linear = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/graphql", linear.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for stream in linear.incoming() {
            let mut stream = stream.unwrap();
            // One read is enough for the head, and nothing depends on the rest.
            let _ = std::io::Read::read(&mut stream, &mut [0; 4096]);
            let issue = format!(
                r#"{{"identifier":"DEMO-1","title":"How","url":"https://linear.app/acme/issue/DEMO-1/how","assignee":{assignee}}}"#
            );
            let body = format!(r#"{{"data":{{"viewer":{{"id":"u1"}},"users":{{"nodes":[]}},"issue":{issue}}}}}"#);
            let length = body.len();
            let _ = write!(stream, "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}");
        }
    });
    (url, server)
}

fn added_ticket(key: &str) -> hanabotti::linear::Ticket {
    hanabotti::linear::Ticket {
        key: key.into(),
        title: "How".into(),
        state: "Todo".into(),
        state_type: "unstarted".into(),
        assignee: None,
        parent: None,
        url: format!("https://linear.app/acme/issue/{key}"),
        state_progress: 0,
        parent_title: None,
        updated_at: "2026-12-25T01:02:03.000Z".into(),
    }
}

/// Stands for Linear, and gives this answer to the first request.
fn answer_once(body: &'static str) -> (String, std::thread::JoinHandle<()>) {
    let linear = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/graphql", linear.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = linear.accept().unwrap();
        // One read is enough for the head, and nothing depends on the rest.
        std::io::Read::read(&mut stream, &mut [0; 4096]).unwrap();
        let length = body.len();
        write!(stream, "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}").unwrap();
    });
    (url, server)
}

/// GitHub has a repository without CI, whose AGENTS.md allows merging.
const WITHOUT_CI: &str = r#"#!/bin/sh
cat <<'EOF'
{"data":{"repository":{
  "agents":{"oid":"1","text":"Rules:\n- Pull requests may merge without CI.\n","isTruncated":false},"claude":null,
  "top":{"entries":[{"name":"AGENTS.md"}]},"workflows":null,
  "head":{"oid":"a","statusCheckRollup":null,"checkSuites":{"totalCount":0},"tree":{"entries":[]}},"added":null,
  "defaultBranchRef":{"target":{"history":{"nodes":[]}}},"pullRequests":{"nodes":[]}}}}
EOF
"#;

#[test]
fn ready_without_ci_needs_the_words_of_the_repository() {
    let (directory, path) = database();
    write_program(&directory.path().join("gh"), WITHOUT_CI);
    let pull: PullKey = "acme/app#1".parse().unwrap();
    let mut ledger = Ledger::open(&path).unwrap();
    let work = ledger.add_work("Label", 1).unwrap();
    ledger.add_pull(work, &pull, None).unwrap();
    let session = ledger.add_session(work, directory.path(), 1).unwrap();
    let ready = |text: &str, agents: &str| {
        let arguments = ["pr", "ready", "acme/app#1", "--head", "a", "--without-ci"];
        let input = serde_json::json!({ "file": "AGENTS.md", "text": text, "agents_id": agents, "claude_id": null });
        let output = run_with_input(&path, Some(session), &arguments, &input.to_string());
        (output.status.success(), String::from_utf8_lossy(&output.stderr).into_owned())
    };
    let sentence = "Pull requests may merge without CI.";
    // Nothing wakes the agent later, so it has to know that this is no refusal by the repository.
    let (is_ok, error) = ready(sentence, "1");
    assert!(!is_ok && error.contains("not read from GitHub yet") && error.contains("pr later"), "{error}");
    let status = PullStatus { state: PullState::Open, head: "a".into(), ..PullStatus::default() };
    ledger.move_on(&pull, None, &status, &[], 2).unwrap();
    let (is_ok, error) = ready("Pull requests may merge", "1");
    assert!(!is_ok && error.contains("does not have these whole lines"), "{error}");
    // The agent read an old copy, and the new one may forbid it.
    let (is_ok, error) = ready(sentence, "0");
    assert!(!is_ok && error.contains("the agent read another version"), "{error}");
    assert_eq!(ledger.permission(&pull).unwrap(), None);
    let (is_ok, error) = ready(sentence, "1");
    assert!(is_ok, "{error}");
    let permission = ledger.permission(&pull).unwrap().unwrap();
    assert_eq!((permission.file.as_str(), permission.versions), ("AGENTS.md", [Some("1".to_string()), None]));
}

/// One conversation, in which the user answered a bot. Logs what it is called with.
const ANSWERED: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls"
case "$*" in
*mutation*) echo '{"data":{"resolveReviewThread":{"thread":{"isResolved":true}}}}' ;;
*) echo '{"data":{"repository":{"pullRequest":{"state":"OPEN","headRefOid":"a","headRefName":"fix","headRepository":{"nameWithOwner":"acme/app"},"reviewThreads":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{"id":"T","isResolved":false,"comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{"databaseId":5,"publishedAt":"2026-12-22T10:00:00Z","viewerDidAuthor":false,"author":{"__typename":"Bot"}},{"databaseId":6,"publishedAt":"2026-12-22T11:00:00Z","viewerDidAuthor":true,"author":{"__typename":"User"}}]}}]}}}}}' ;;
esac
"#;

#[test]
fn agent_resolves_a_conversation_of_its_own_pull() {
    let (directory, database, _ledger, session) = managed();
    write_program(&directory.path().join("gh"), ANSWERED);
    let calls = || std::fs::read_to_string(directory.path().join("calls")).unwrap_or_default();
    let resolve = |session: Option<i64>, link: &str, options: &[&str]| {
        run(&database, session, &[&["pr", "resolve", link], options].concat())
    };
    let link = "https://github.com/acme/app/pull/1#discussion_r5";
    for (session, link, options, reason) in [
        (None, link, &["--fixed"][..], "only agents"),
        (Some(session), link, &[], "--declined"),
        (Some(session), "https://github.com/acme/app/pull/1#issuecomment-5", &["--fixed"], "#discussion_r123"),
        (Some(session), "https://github.com/acme/app/pull/2#discussion_r5", &["--fixed"], "does not belong"),
    ] {
        let refused = resolve(session, link, options);
        let error = String::from_utf8_lossy(&refused.stderr).into_owned();
        assert!(!refused.status.success() && error.contains(reason), "{link} {options:?}: {error}");
    }
    assert_eq!(calls(), "", "nothing is read for a refused command");
    assert_eq!(json(&resolve(Some(session), link, &["--declined"]))["was_resolved"], false);
    assert!(calls().contains("mutation") && calls().contains("thread=T"), "{}", calls());
}

/// Removes the config, which leaves a machine that does not use Slack.
fn without_config(directory: &tempfile::TempDir) -> std::path::PathBuf {
    let path = directory.path().join(".config/hanabotti/config.toml");
    std::fs::remove_file(&path).unwrap();
    path
}

const DRAFT: &str = r#"{"to": "TO", "text": "x", "title": "x", "background": "x", "blocks": null}"#;

#[test]
fn commands_for_slack_say_that_it_is_not_configured() {
    let (directory, database, mut ledger, session) = managed();
    json(&run(&database, None, &["work", "add", "Exports", "--project", "--goal", "Everyone can export"]));
    let project = ledger.add_session(2, Path::new("/tmp"), 1).unwrap();
    without_config(&directory);
    let thread = r#"{"title": "x", "turn": "them", "next": "x"}"#;
    for (session, arguments, input) in [
        (session, &["watch", "add", "C0123456789"][..], ""),
        (session, &["watch", "remove", "C0123456789"], ""),
        (project, &["thread", "set", "C0123456789"], thread),
        (session, &["draft"], &DRAFT.replace("TO", "C0123456789")),
    ] {
        let output = run_with_input(&database, Some(session), arguments, input);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && error.contains("Slack is not configured"), "{arguments:?}: {error}");
    }
}

#[test]
fn draft_for_linear_needs_no_slack_settings() {
    let (directory, database, _ledger, session) = managed();
    without_config(&directory);
    let draft = DRAFT.replace("TO", "https://linear.app/acme/issue/DEMO-1/x");
    let output = run_with_input(&database, Some(session), &["draft"], &draft);
    let error = String::from_utf8_lossy(&output.stderr);
    // A trial run has no API key, so it gets as far as Linear.
    assert!(!output.status.success() && error.contains("the Keychain has no item named"), "{error}");
    assert!(!error.contains("Slack"), "{error}");
}

#[test]
fn half_of_the_slack_settings_stops_with_the_missing_name() {
    let (directory, database, _ledger, session) = managed();
    std::fs::write(without_config(&directory), "self_user_id = 'U0'\n").unwrap();
    let output = run_with_input(&database, Some(session), &["watch", "add", "C0123456789"], "");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && error.contains("add workspace_url"), "{error}");
}

#[test]
fn agent_renames_its_own_project_and_the_build_follows() {
    let (_directory, database) = database();
    json(&run(&database, None, &["work", "add", "Exports", "--project", "--goal", "Everyone"]));
    json(&run(&database, None, &["work", "add", "Single", "--pull", "acme/app#1"]));
    let (project, build, single, concierge) = {
        let mut ledger = Ledger::open(&database).unwrap();
        let project = ledger.add_session(1, Path::new("/tmp"), 1).unwrap();
        // Rex cannot be reached here.
        ledger.set_block(project, "block:1", "session:1").unwrap();
        let single = ledger.add_session(2, Path::new("/tmp"), 1).unwrap();
        let plan = BuildPlan { cwd: "/tmp".into() };
        let work = ledger.start_unasked_build(1, &plan, "All is decided", 1).unwrap();
        let build = ledger.sessions().unwrap().into_iter().find(|session| session.work == work).unwrap().id;
        let work = ledger.start_concierge(1).unwrap();
        (project, build, single, ledger.add_session(work, Path::new("/tmp"), 1).unwrap())
    };
    let rename = |session, name: &str| {
        run_with_input(&database, Some(session), &["project", "name"], &serde_json::json!({ "name": name }).to_string())
    };
    assert!(json(&rename(project, " CSV の書き出し "))["warning"].as_str().unwrap().contains("Rex"));
    assert_eq!(json(&rename(single, &"字".repeat(40))), serde_json::json!({ "ok": true }));
    for (session, name) in
        [(project, " "), (project, ""), (project, "a\nb"), (project, "--x"), (project, &*"字".repeat(41))]
    {
        assert!(!rename(session, name).status.success(), "{name:?}");
    }
    assert!(!rename(build, "Other").status.success());
    assert!(!rename(concierge, "Other").status.success());
    let other = run_with_input(&database, Some(project), &["project", "name", "--work", "2"], r#"{"name": "Other"}"#);
    assert!(!other.status.success());
    let works = &json(&run(&database, None, &["status"]))["works"];
    let names: Vec<&str> = works.as_array().unwrap().iter().map(|work| work["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"CSV の書き出し") && names.contains(&"実装: CSV の書き出し"), "{names:?}");
    assert!(names.contains(&&*"字".repeat(40)) && !names.contains(&"Other"), "{names:?}");
}

#[test]
fn stopped_task_of_a_project_is_saved_only_with_what_it_waits_for() {
    let (_directory, database) = database();
    let session = {
        let mut ledger = Ledger::open(&database).unwrap();
        let author = hanabotti::questions::Author::User;
        let keys = ["DEMO-1".into(), "DEMO-2".into()];
        let work = ledger.add_project("Exports", "Everyone", &keys, author, 1).unwrap();
        ledger.add_session(work, Path::new("/tmp"), 1).unwrap()
    };
    let does = |arguments: &[&str], input: &str| run_with_input(&database, Some(session), arguments, input);
    let refused = |output: Output| {
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    let task = || json(&run(&database, None, &["status"]))["works"][0]["about"]["tasks"][0].clone();
    assert!(refused(does(&["task", "add"], r#"{"title":"Ask","state":"stopped"}"#)).contains("waits_for"));
    json(&does(&["task", "add"], r#"{"title":"Ask","state":"running","tickets":["DEMO-1"]}"#));
    let before = task();
    for input in [
        r#"{"state":"stopped","note":"New","tickets":["DEMO-2"]}"#,
        r#"{"state":"stopped","note":"New","tickets":["DEMO-2"],"waits_for":[{"date":"2020-01-01"}]}"#,
        r#"{"state":"stopped","note":"New","tickets":["DEMO-2"],"waits_for":[{"weather":"sunny"}]}"#,
        r#"{"state":"stopped","note":"New","tickets":["DEMO-9"],"waits_for":[{"other":"legal"}]}"#,
    ] {
        refused(does(&["task", "set", "1"], input));
        assert_eq!(task(), before, "{input}");
    }
    let input = r#"{"state":"stopped","tickets":["DEMO-2"],"waits_for":[{"date":"2999-01-07"},{"other":"legal"}]}"#;
    json(&does(&["task", "set", "1"], input));
    assert_eq!((&task()["tickets"][0], &task()["waits"][1]["awaited"]["text"]), (&"DEMO-2".into(), &"legal".into()));
}

#[test]
fn agent_makes_the_range_shorter_but_never_longer() {
    let (_directory, database) = database();
    let added = json(&run(&database, None, &["work", "add", "Exports", "--project", "--goal", "Everyone exports"]));
    assert_eq!(added["work"], 1);
    let mut ledger = Ledger::open(&database).unwrap();
    let session = ledger.add_session(1, Path::new("/tmp"), 1).unwrap();
    let reach = |step: &str, input: &str| run_with_input(&database, Some(session), &["reach", step], input);
    let said = r#"{"user_request": "Only the pull request"}"#;
    assert!(!reach("pull", r#"{"user_request": " "}"#).status.success());
    assert!(!run_with_input(&database, None, &["reach", "pull"], said).status.success());
    assert!(!run_with_input(&database, Some(session), &["reach", "pull", "--work", "2"], said).status.success());
    assert_eq!(ledger.range(1).unwrap().unwrap().reach, Step::Qa);
    assert_eq!(json(&reach("pull", said))["reach"], "pull");
    let refused = reach("qa", said);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("range_card"));
    assert_eq!(ledger.range(1).unwrap().unwrap().reach, Step::Pull);
}

#[test]
fn work_that_the_concierge_adds_belongs_to_the_thread_that_asked() {
    let (_directory, database) = database();
    let mut ledger = Ledger::open(&database).unwrap();
    let concierge = ledger.start_concierge(1).unwrap();
    let session = ledger.add_session(concierge, Path::new("/tmp"), 1).unwrap();
    ledger.instruct(concierge, "Speed up the list", &[], "a", 2).unwrap().unwrap();
    json(&run(&database, Some(session), &["inbox"]));
    let add = ["work", "add", "List", "--project", "--goal", "Fast"];
    let work = json(&run(&database, Some(session), &add))["work"].as_i64().unwrap();
    assert!(ledger.range(work).unwrap().unwrap().is_in_thread);
    ledger.instruct(concierge, "And the export", &[], "b", 3).unwrap().unwrap();
    json(&run(&database, Some(session), &["inbox"]));
    let refused = run(&database, Some(session), &["work", "add", "Export", "--goal", "Fast"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--thread"));
    let chosen = run(&database, Some(session), &["work", "add", "Export", "--goal", "Fast", "--thread", "2"]);
    let work = json(&chosen)["work"].as_i64().unwrap();
    assert!(ledger.range(work).unwrap().unwrap().is_in_thread);
}
