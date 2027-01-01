use serde_json::{Value, json};

use super::*;
use crate::agent::tend;
use crate::agent::tests::{
    MINUTE, NOW, at_work, fail, hear as hear_hook, is_unresponsive, managed, rex_with, silent, stopped,
};
use crate::ledger::tests::{failure, ledger, pull, status};
use crate::rex::Rex;
use crate::rex::tests::{calls, fake_rex};

const RULE: &str = "────────────────────────────────────────";
/// The agents of these tests stop at `NOW`.
const RESET: i64 = NOW + 60 * MINUTE;
const DUE: i64 = RESET + PATIENCE_MS;

/// Nobody has a copy of these screens from a real limit. They follow the words in the documentation of Claude Code.
fn prompt(above: &str, below: &str) -> String {
    format!("❯ Go on with the filter\n{above}\n{RULE}\n❯ \n{RULE}\n  {below}\n")
}

fn waiting() -> String {
    prompt(
        "  ⎿  You've hit your session limit",
        "Usage limit reached · limit resets 3:45pm\n  Continuing automatically at 3:45pm · esc to cancel",
    )
}

fn cancelled() -> String {
    prompt(
        "  ⎿  You've hit your session limit\n\n  Automatic continue cancelled. Send a message to go on.",
        "? for shortcuts",
    )
}

fn dialog(title: &str, choices: &[&str]) -> String {
    let choices: String =
        choices.iter().enumerate().map(|(place, choice)| format!(" {} {choice}\n", ["❯", " "][place.min(1)])).collect();
    format!("❯ Go on with the filter\n\n{RULE}\n {title}\n\n{choices}\n enter to confirm · esc to cancel\n")
}

fn menu() -> String {
    dialog(
        MENU_TITLE,
        &["1. Upgrade your plan", "2. Wait here, then continue automatically at 3:45pm", "3. Stop and wait"],
    )
}

/// A tab that shows `shown`, and `after` once Escape was pressed.
fn tab(shown: &str, after: &str) -> (tempfile::TempDir, Rex) {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/screens");
    let (directory, rex) = fake_rex(&format!(
        r#"case "$*" in
        *escape) cp $D/after $D/shown ;;
        send-key*) rm $D/typed ;;
        send*) echo "$4" > $D/typed ;;
        capture*) if [ -f $D/typed ]; then sed "s/^❯.*/❯ $(sed 's,/,\\/,g' $D/typed)/" {fixtures}/idle.vt
            else cat $D/shown; fi ;;
        esac"#
    ));
    for (name, text) in [("shown", shown), ("after", after)] {
        std::fs::write(directory.path().join(name), text).unwrap();
    }
    (directory, rex)
}

/// Somebody looks at the moment when the window ends.
fn window_ends(ledger: &Mutex<Ledger>, resets_at: i64) {
    ledger.lock().unwrap().note_limits(resets_at).unwrap();
}

/// What went to the tab, one line for each call.
async fn sent(shown: &str, after: &str, ledger: &Mutex<Ledger>, now: i64) -> Vec<String> {
    let (directory, rex) = tab(shown, after);
    tend(&rex, ledger, now).await.unwrap();
    calls(&directory).lines().filter(|call| call.starts_with("send")).map(str::to_string).collect()
}

async fn sent_to_idle(ledger: &Mutex<Ledger>, now: i64) -> Vec<String> {
    sent(&waiting(), "", ledger, now).await
}

fn hear_window(ledger: &Mutex<Ledger>, session: i64, resets_at: Option<i64>) {
    hear(&ledger.lock().unwrap().connection, session, resets_at).unwrap();
}

/// Like another agent that has just had a reply.
fn hear_shared(ledger: &Mutex<Ledger>, name: &str, used: f64, resets_at: i64, at: i64) {
    let sql = "INSERT INTO limits (name, used, resets_at, at) VALUES (?1, ?2, ?3, ?4)
               ON CONFLICT (name) DO UPDATE SET used = ?2, resets_at = ?3, at = ?4";
    ledger.lock().unwrap().connection.execute(sql, params![name, used, resets_at, at]).unwrap();
}

/// An agent with work left that the limit stopped at `NOW`.
fn limited(resets_at: Option<i64>) -> (tempfile::TempDir, Mutex<Ledger>, i64) {
    let (directory, ledger, session) = at_work();
    hear_window(&ledger, session, resets_at);
    fail(&ledger, session, ERROR);
    (directory, ledger, session)
}

fn hook(name: &str) -> Value {
    json!({ "hook_event_name": name })
}

fn stand(ledger: &Mutex<Ledger>, session: i64, now: i64) -> Option<Stand> {
    ledger.lock().unwrap().stopped_by_limit(session).unwrap().map(|stopped| stopped.stand(now))
}

fn resets_at(ledger: &Mutex<Ledger>, session: i64) -> Option<i64> {
    ledger.lock().unwrap().stopped_by_limit(session).unwrap().unwrap().resets_at
}

fn is_go_on(sent: &[String]) -> bool {
    matches!(sent, [text, enter] if text.contains("上限は戻りました。止まったところから続けてください") && enter.ends_with("enter"))
}

#[tokio::test]
async fn agent_goes_on_only_a_while_after_the_window_has_ended() {
    let (_directory, ledger, session) = limited(Some(RESET));
    for now in [NOW, NOW + 30 * MINUTE, RESET, RESET + MINUTE, DUE - 1] {
        assert_eq!(sent_to_idle(&ledger, now).await, [""; 0], "{now}");
        assert!(!is_unresponsive(&ledger), "{now}");
    }
    assert!(is_go_on(&sent_to_idle(&ledger, DUE).await));
    hear_hook(&ledger, session, hook("UserPromptSubmit"));
    assert_eq!(stand(&ledger, session, DUE), None);
}

#[tokio::test]
async fn news_waits_for_the_end_of_the_window_and_does_not_count() {
    let (_directory, ledger, session) = silent(0);
    hear_window(&ledger, session, Some(RESET));
    fail(&ledger, session, ERROR);
    for minutes in 0..60 {
        assert_eq!(sent_to_idle(&ledger, NOW + minutes * MINUTE).await, [""; 0]);
    }
    let wakes: i64 = ledger
        .lock()
        .unwrap()
        .connection
        .query_row("SELECT max(wake_count) FROM deliveries", [], |row| row.get(0))
        .unwrap();
    assert_eq!(wakes, 0);
    assert!(!is_unresponsive(&ledger));
    window_ends(&ledger, RESET);
    let sent = sent_to_idle(&ledger, DUE).await;
    assert!(is_go_on(&sent) && sent[0].contains("未読があります"), "{sent:?}");
}

/// Even when no hook tells of it.
#[tokio::test]
async fn agent_that_moves_by_itself_gets_nothing() {
    let went_on = json!({ "hook_event_name": "Notification", "notification_type": "quota_auto_resume_fired" });
    for input in [hook("UserPromptSubmit"), hook("Stop"), went_on] {
        let (_directory, ledger, session) = limited(Some(RESET));
        hear_hook(&ledger, session, input.clone());
        assert_eq!(stand(&ledger, session, NOW), None, "{input}");
        assert!(!ledger.lock().unwrap().is_cut_by_error(session).unwrap());
    }
    let (_directory, ledger, session) = limited(Some(RESET));
    let (_calls, busy) = rex_with("busy", "true");
    tend(&busy, &ledger, NOW + SETTLED_MS - 1).await.unwrap();
    assert!(stand(&ledger, session, NOW).is_some(), "the screen may still show the turn that failed");
    tend(&busy, &ledger, RESET + MINUTE).await.unwrap();
    assert_eq!(stand(&ledger, session, RESET + MINUTE), None);
    assert!(!is_unresponsive(&ledger));
}

#[test]
fn late_hook_of_a_tool_does_not_end_the_wait_but_a_new_one_does() {
    let (_directory, ledger, session) = limited(Some(RESET));
    let hear = |now| ledger.lock().unwrap().hear_of_turn(session, &hook("PostToolUse"), now).unwrap();
    hear(NOW + SETTLED_MS - 1);
    assert!(stand(&ledger, session, NOW).is_some());
    hear(NOW + SETTLED_MS);
    assert_eq!(stand(&ledger, session, NOW), None);
}

/// Claude Code says these when it gives up, and not when the user cancels.
#[test]
fn other_notifications_change_nothing() {
    for kind in ["quota_auto_resume_disabled", "quota_auto_resume_stale", "permission_prompt", "idle_prompt"] {
        let (_directory, ledger, session) = limited(Some(RESET));
        hear_hook(&ledger, session, json!({ "hook_event_name": "Notification", "notification_type": kind }));
        assert_eq!(stand(&ledger, session, NOW), Some(Stand::Until(DUE)), "{kind}");
    }
}

#[tokio::test]
async fn after_a_sleep_claude_code_gets_the_first_try() {
    let (_directory, ledger, _) = limited(Some(RESET));
    let woke = RESET + 300 * MINUTE;
    let woken = prompt("  ⎿  You've hit your session limit", "Your usage limit has reset · enter to continue");
    assert_eq!(sent(&woken, "", &ledger, woke).await, [""; 0]);
    assert_eq!(sent(&woken, "", &ledger, woke + PATIENCE_MS - 1).await, [""; 0]);
    assert!(is_go_on(&sent(&woken, "", &ledger, woke + PATIENCE_MS).await));
}

#[tokio::test]
async fn unknown_time_is_told_and_never_guessed() {
    // Almost used up, or over before the stop.
    for (used, resets_at) in [(99.9, RESET), (100.0, NOW - 1)] {
        let (_directory, ledger, session) = at_work();
        hear_shared(&ledger, "five_hour", used, resets_at, NOW - 1);
        fail(&ledger, session, ERROR);
        assert_eq!(sent_to_idle(&ledger, NOW + HEARD_WITHIN_MS - 1).await, [""; 0]);
        assert!(!is_unresponsive(&ledger), "the time may still come");
        for now in [NOW + HEARD_WITHIN_MS, DUE, DUE + 600 * MINUTE] {
            assert_eq!(sent_to_idle(&ledger, now).await, [""; 0]);
            assert!(is_unresponsive(&ledger));
        }
        let ledger = ledger.lock().unwrap();
        let [(work, _, error)] = &ledger.silent_works().unwrap()[..] else { panic!("one work") };
        assert_eq!((ledger.limit_trouble(*work, DUE).unwrap(), error.as_deref()), (None, Some(ERROR)));
        assert_eq!(
            ledger.limit_wait_of(session, true).unwrap(),
            Some(LimitWait { goes_on_at: None, is_cancelled: false })
        );
    }
}

/// The user is asked to write to the agent, also from the page.
#[tokio::test]
async fn what_comes_after_a_stop_without_a_time_still_arrives() {
    let (_directory, ledger, _) = limited(None);
    let later = NOW + 10 * MINUTE;
    assert_eq!(sent_to_idle(&ledger, later).await, [""; 0]);
    let news = crate::ledger::NewDelivery { source_id: "ci:again".into(), ..failure(1) };
    ledger.lock().unwrap().save_status(&pull(1), &status("b", &[]), &[news], later).unwrap();
    let sent = sent_to_idle(&ledger, later + MINUTE).await;
    assert!(sent[0].contains("未読があります") && !is_go_on(&sent), "{sent:?}");
}

#[test]
fn latest_of_the_used_up_windows_counts() {
    let (_directory, ledger, session) = at_work();
    hear_shared(&ledger, "five_hour", 100.0, RESET, NOW - 1);
    hear_shared(&ledger, "seven_day", 100.0, RESET + 600 * MINUTE, NOW - 1);
    hear_shared(&ledger, "spend_limit", 40.0, RESET + 6000 * MINUTE, NOW - 1);
    fail(&ledger, session, ERROR);
    assert_eq!(resets_at(&ledger, session), Some(RESET + 600 * MINUTE));
}

#[test]
fn values_of_other_agents_neither_hide_nor_move_the_end() {
    let (_directory, ledger, session) = at_work();
    // The other one had its last reply later, but before the window was used up.
    hear_shared(&ledger, "five_hour", 99.0, RESET, NOW - 1);
    hear_window(&ledger, session, Some(RESET));
    fail(&ledger, session, ERROR);
    assert_eq!(resets_at(&ledger, session), Some(RESET));
    // The next window, which others have used up since.
    let look = |now| ledger.lock().unwrap().note_limits(now).unwrap();
    hear_shared(&ledger, "five_hour", 100.0, RESET + 300 * MINUTE, RESET + 200 * MINUTE);
    look(NOW + MINUTE);
    look(RESET + 201 * MINUTE);
    assert_eq!(resets_at(&ledger, session), Some(RESET));
}

#[test]
fn time_may_come_shortly_after_the_stop() {
    let (_directory, ledger, session) = limited(None);
    assert_eq!(stand(&ledger, session, NOW), Some(Stand::Unheard));
    hear_shared(&ledger, "five_hour", 100.0, RESET, NOW + 2_000);
    ledger.lock().unwrap().note_limits(NOW + 30_000).unwrap();
    assert_eq!(stand(&ledger, session, NOW + 30_000), Some(Stand::Until(DUE)));
    // What Claude Code says about itself stays, also when the shared value is of the past.
    let (_directory, ledger, session) = limited(None);
    hear_window(&ledger, session, Some(RESET));
    ledger.lock().unwrap().note_limits(NOW + 30_000).unwrap();
    hear_window(&ledger, session, None);
    ledger.lock().unwrap().note_limits(NOW + 60_000).unwrap();
    assert_eq!(stand(&ledger, session, NOW + 60_000), Some(Stand::Until(DUE)));
}

#[tokio::test]
async fn cancelled_agent_does_not_go_on() {
    // By the hook, and by the line in the conversation.
    let (_directory, by_hook, session) = limited(Some(RESET));
    hear_hook(&by_hook, session, hook("Interrupt"));
    let (_other, by_screen, _) = limited(Some(RESET));
    for ledger in [by_hook, by_screen] {
        for now in [NOW + MINUTE, RESET, DUE - 1] {
            assert_eq!(sent(&cancelled(), "", &ledger, now).await, [""; 0]);
            assert_eq!(stand(&ledger, session, now), Some(Stand::Cancelled));
        }
        for now in [DUE, DUE + MINUTE, DUE + 60 * MINUTE] {
            assert_eq!(sent(&cancelled(), "", &ledger, now).await, [""; 0]);
        }
        // Like any other agent that the user has stopped.
        assert!(is_unresponsive(&ledger));
        assert_eq!(stand(&ledger, session, DUE), None);
    }
}

#[tokio::test]
async fn cancelled_window_stays_cancelled_and_the_next_one_does_not() {
    let (_directory, ledger, session) = limited(Some(RESET));
    hear_hook(&ledger, session, hook("Interrupt"));
    hear_hook(&ledger, session, hook("UserPromptSubmit"));
    fail(&ledger, session, ERROR);
    assert_eq!(stand(&ledger, session, NOW), Some(Stand::Cancelled));
    hear_window(&ledger, session, Some(RESET + 300 * MINUTE));
    fail(&ledger, session, ERROR);
    assert_eq!(stand(&ledger, session, NOW), Some(Stand::Until(DUE + 300 * MINUTE)));
}

#[test]
fn cancel_without_a_time_is_like_any_interrupt() {
    let (_directory, ledger, session) = limited(None);
    hear_hook(&ledger, session, hook("Interrupt"));
    assert_eq!(stand(&ledger, session, NOW), None);
    assert!(!ledger.lock().unwrap().is_cut_by_error(session).unwrap());
}

#[test]
fn only_the_last_line_of_the_conversation_says_that_it_was_cancelled() {
    assert!(shows_cancelled(&cancelled()));
    for text in [
        waiting(),
        // The user went on since.
        prompt("  Automatic continue cancelled.\n❯ Go on\n⏺ Done.", ""),
        prompt("❯ Automatic continue cancelled, what is that?", ""),
        prompt("⏺ It says: Automatic continue cancelled", ""),
        "Automatic continue cancelled".to_string(),
        // Nobody asked for these.
        prompt("  Automatic continue cancelled · Claude Code exited during the wait, so the task will not resume", ""),
        prompt(
            "  Automatic continue cancelled · Claude Code relaunched during the wait, so the task will not resume",
            "",
        ),
    ] {
        assert!(!shows_cancelled(&text), "{text}");
    }
}

#[tokio::test]
async fn stop_of_everything_holds_the_agent_until_it_ends() {
    let (_directory, ledger, _) = limited(Some(RESET));
    ledger.lock().unwrap().stop_all(NOW + MINUTE).unwrap();
    for now in [RESET, DUE, DUE + 30 * MINUTE] {
        assert_eq!(sent_to_idle(&ledger, now).await, [""; 0]);
    }
    let now = DUE + 31 * MINUTE;
    {
        let mut ledger = ledger.lock().unwrap();
        let round = ledger.round().unwrap();
        ledger.go_on(round, now).unwrap().unwrap();
    }
    assert!(is_go_on(&sent_to_idle(&ledger, now).await));
}

#[tokio::test]
async fn nothing_goes_out_while_the_user_writes_or_decides() {
    for screen in ["typed", "two-lines", "slash", "question", "permission"] {
        let (_directory, ledger, session) = limited(Some(RESET));
        window_ends(&ledger, RESET);
        let (calls_in, rex) = rex_with(screen, "true");
        tend(&rex, &ledger, DUE).await.unwrap();
        assert!(!is_unresponsive(&ledger), "{screen}");
        tend(&rex, &ledger, DUE + PATIENCE_MS).await.unwrap();
        assert!(!calls(&calls_in).contains("send"), "{screen}");
        assert!(is_unresponsive(&ledger), "{screen}");
        let trouble = ledger.lock().unwrap().limit_trouble(1, DUE + PATIENCE_MS).unwrap().unwrap();
        assert!(trouble.contains("入力の途中"));
        // It goes on once the prompt is free.
        assert!(is_go_on(&sent_to_idle(&ledger, DUE + 6 * MINUTE).await), "{screen} {session}");
    }
}

#[tokio::test]
async fn menu_closes_with_one_escape_after_the_window() {
    let (_directory, ledger, _) = limited(Some(RESET));
    let idle = cancelled();
    for now in [NOW + 2 * MINUTE, RESET, DUE - 1] {
        assert_eq!(sent(&menu(), &idle, &ledger, now).await, [""; 0], "{now}");
    }
    let sent = sent(&menu(), &idle, &ledger, DUE).await;
    assert_eq!(sent[0], "send-key -b block:1 escape");
    assert!(is_go_on(&sent[1..]), "{sent:?}");
}

#[tokio::test]
async fn menu_that_stays_open_gets_no_second_key() {
    let (_directory, ledger, _) = limited(Some(RESET));
    window_ends(&ledger, RESET);
    assert_eq!(sent(&menu(), &menu(), &ledger, DUE).await, ["send-key -b block:1 escape"]);
    for minutes in 1..=10 {
        assert_eq!(sent(&menu(), &menu(), &ledger, DUE + minutes * MINUTE).await, [""; 0]);
    }
    assert!(is_unresponsive(&ledger));
}

/// Claude Code may take the key for an interrupt.
#[test]
fn own_escape_cancels_nothing() {
    let (_directory, ledger, session) = limited(Some(RESET));
    window_ends(&ledger, RESET);
    ledger.lock().unwrap().note_closed_menu(session).unwrap();
    hear_hook(&ledger, session, hook("Interrupt"));
    assert_eq!(stand(&ledger, session, DUE), Some(Stand::Due(DUE)));
}

#[tokio::test]
async fn other_dialogs_get_no_key() {
    let choice = "1. Wait here, then continue automatically at 3:45pm";
    let quoted = format!(" {MENU_TITLE}\n ❯ {choice}\n{}", dialog("Do you want to proceed?", &["1. Yes", "2. No"]));
    for shown in [
        dialog(MENU_TITLE, &["1. Upgrade your plan", "2. Keep the free plan"]),
        dialog("Your trial has ended", &[choice]),
        dialog(MENU_TITLE, &["1. Upgrade", "2. Do not Wait here, then continue automatically"]),
        quoted,
        // Without a rule above it, it may be part of the conversation.
        format!("{MENU_TITLE}\n❯ {choice}\n"),
    ] {
        assert!(!is_menu(&shown), "{shown}");
        let (_directory, ledger, _) = limited(Some(RESET));
        window_ends(&ledger, RESET);
        for now in [DUE, DUE + PATIENCE_MS] {
            assert_eq!(sent(&shown, "", &ledger, now).await, [""; 0], "{shown}");
        }
        assert!(is_unresponsive(&ledger), "{shown}");
    }
    let in_conversation = prompt(&format!("⏺ {MENU_TITLE}\n❯ {choice}"), "? for shortcuts");
    assert!(is_menu(&menu()) && !is_menu(&in_conversation));
}

/// It knows no limit, so the menu is not its business either.
#[tokio::test]
async fn menu_without_a_known_stop_stays_open() {
    let (_directory, ledger, _) = at_work();
    assert_eq!(sent(&menu(), "", &ledger, DUE).await, [""; 0]);
    let (_directory, ledger, _) = limited(None);
    assert_eq!(sent(&menu(), "", &ledger, DUE).await, [""; 0]);
}

#[tokio::test]
async fn agent_that_gets_nowhere_is_given_up_after_three_times() {
    let (_directory, ledger, session) = limited(Some(RESET));
    let mut resets_at = RESET;
    for _ in 0..3 {
        window_ends(&ledger, resets_at);
        assert_eq!(sent_to_idle(&ledger, resets_at + PATIENCE_MS - 1).await, [""; 0]);
        assert!(is_go_on(&sent_to_idle(&ledger, resets_at + PATIENCE_MS).await));
        hear_hook(&ledger, session, hook("UserPromptSubmit"));
        // The limit is there again, with a new end.
        resets_at += 300 * MINUTE;
        hear_window(&ledger, session, Some(resets_at));
        ledger
            .lock()
            .unwrap()
            .hear_of_turn(
                session,
                &json!({ "hook_event_name": "StopFailure", "error": ERROR }),
                resets_at - 200 * MINUTE,
            )
            .unwrap();
    }
    window_ends(&ledger, resets_at);
    assert_eq!(sent_to_idle(&ledger, resets_at + PATIENCE_MS).await, [""; 0]);
    assert!(is_unresponsive(&ledger));
    assert!(ledger.lock().unwrap().limit_trouble(1, resets_at).unwrap().unwrap().contains("3 回"));
    // What the user writes arrives, but only when the window has ended.
    let news = crate::ledger::NewDelivery { source_id: "ci:again".into(), ..failure(1) };
    ledger.lock().unwrap().save_status(&pull(1), &status("b", &[]), &[news], resets_at - MINUTE).unwrap();
    assert_eq!(sent_to_idle(&ledger, resets_at + PATIENCE_MS - 1).await, [""; 0]);
    let sent = sent_to_idle(&ledger, resets_at + PATIENCE_MS).await;
    assert!(sent[0].contains("未読があります") && !is_go_on(&sent), "{sent:?}");
    // Real work starts the count again.
    hear_hook(&ledger, session, hook("UserPromptSubmit"));
    hear_hook(&ledger, session, hook("PostToolUse"));
    hear_window(&ledger, session, Some(RESET));
    fail(&ledger, session, ERROR);
    assert_eq!(stand(&ledger, session, NOW), Some(Stand::Until(DUE)));
}

#[test]
fn passing_errors_and_limits_count_apart() {
    let (_directory, ledger, session) = at_work();
    fail(&ledger, session, "server_error");
    for expected in [true, true, true, false] {
        assert_eq!(ledger.lock().unwrap().count_go_on(session).unwrap(), expected);
    }
    hear_window(&ledger, session, Some(RESET));
    fail(&ledger, session, ERROR);
    assert_eq!(stand(&ledger, session, NOW), Some(Stand::Until(DUE)));
    fail(&ledger, session, "server_error");
    assert_eq!(stand(&ledger, session, NOW), None, "the limit is over");
}

/// Nobody knows what it did, so the user hears that it stands still.
#[tokio::test]
async fn agent_without_anything_left_is_told_when_the_window_has_ended() {
    let (_directory, ledger, session) = managed();
    ledger.lock().unwrap().set_block(session, "block:1", "session:1").unwrap();
    hear_window(&ledger, session, Some(RESET));
    fail(&ledger, session, ERROR);
    window_ends(&ledger, RESET);
    assert_eq!(sent_to_idle(&ledger, DUE - 1).await, [""; 0]);
    assert!(!is_unresponsive(&ledger));
    assert_eq!(sent_to_idle(&ledger, DUE).await, [""; 0]);
    assert!(is_unresponsive(&ledger));
}

/// The agent of a project has no tasks, only something that it has read.
#[tokio::test]
async fn read_news_is_reason_enough_to_go_on() {
    let (_directory, ledger, session) = stopped(&[]);
    deliver_and_read(&ledger, session);
    hear_window(&ledger, session, Some(RESET));
    fail(&ledger, session, ERROR);
    window_ends(&ledger, RESET);
    assert!(is_go_on(&sent_to_idle(&ledger, DUE).await));
}

fn deliver_and_read(ledger: &Mutex<Ledger>, session: i64) {
    let mut ledger = ledger.lock().unwrap();
    ledger.save_status(&pull(1), &status("a", &[]), &[failure(1)], NOW).unwrap();
    ledger.read_inbox(session, NOW).unwrap();
}

#[tokio::test]
async fn closed_tab_opens_again_when_the_window_has_ended() {
    let (_directory, ledger, session) = limited(Some(RESET));
    ledger.lock().unwrap().connection.execute("UPDATE sessions SET started_at = 1", []).unwrap();
    window_ends(&ledger, RESET);
    let (calls_in, gone) = rex_with("idle", "exit 3");
    tend(&gone, &ledger, DUE - 1).await.unwrap();
    assert!(!calls(&calls_in).contains("new"));
    tend(&gone, &ledger, DUE).await.unwrap();
    assert!(calls(&calls_in).contains("new"), "{}", calls(&calls_in));
    assert_eq!(stand(&ledger, session, DUE), None, "a new Claude Code knows nothing of the wait");
}

#[test]
fn restart_and_reopening_the_database() {
    let (directory, ledger, session) = limited(Some(RESET));
    drop(ledger);
    let path = directory.path().join("data/test.db");
    let ledger = Mutex::new(Ledger::open(&path).unwrap());
    assert_eq!(stand(&ledger, session, NOW), Some(Stand::Until(DUE)), "the service started again");
    ledger.lock().unwrap().restart_session(session, NOW).unwrap();
    assert_eq!(stand(&ledger, session, NOW), None);
}

#[test]
fn version_55_gets_the_waits() {
    let (directory, ledger) = ledger();
    ledger
        .connection
        .execute_batch("DROP TABLE first_reach; DROP TABLE limit_waits; ALTER TABLE works DROP COLUMN later_reach; ALTER TABLE works DROP COLUMN thread; ALTER TABLE works DROP COLUMN narrowing; ALTER TABLE replies DROP COLUMN range_card; ALTER TABLE threads DROP COLUMN waiting_since; ALTER TABLE threads DROP COLUMN is_looked_at; ALTER TABLE threads DROP COLUMN heard_by; ALTER TABLE threads DROP COLUMN looked_on; DROP TABLE production_pulls; DROP TABLE production_items; DROP TABLE releases; PRAGMA user_version = 55;")
        .unwrap();
    drop(ledger);
    let ledger = Ledger::open(&directory.path().join("data/test.db")).unwrap();
    let count: i64 = ledger.connection.query_row("SELECT count(*) FROM limit_waits", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 0);
}

#[test]
fn times_have_a_date_only_on_another_day() {
    let (_directory, ledger) = ledger();
    let text = |at| time_text(&ledger.connection, at, NOW).unwrap();
    assert!(text(NOW).len() == 5 && text(NOW).contains(':'), "{}", text(NOW));
    let later = text(NOW + 2 * 24 * 60 * MINUTE);
    assert!(later.starts_with("1/3 ") && later.ends_with(&text(NOW)), "{later}");
}

#[test]
fn user_hears_once_about_each_wait() {
    let (_directory, ledger, session) = limited(Some(RESET));
    let told = |now| {
        let mut ledger = ledger.lock().unwrap();
        let waits = ledger.limit_waits_to_tell(now).unwrap();
        for (work, _) in waits.iter().flat_map(|waiting| &waiting.works) {
            ledger.mark_limit_wait_notified(*work).unwrap();
        }
        waits.len()
    };
    assert_eq!([told(NOW), told(NOW + MINUTE), told(NOW + 2 * MINUTE)], [0, 1, 0]);
    // The same window again, for example after the end of a command in the background.
    hear_hook(&ledger, session, hook("UserPromptSubmit"));
    fail(&ledger, session, ERROR);
    assert_eq!(told(NOW + 3 * MINUTE), 0);
    hear_window(&ledger, session, Some(RESET + 300 * MINUTE));
    hear_hook(&ledger, session, hook("UserPromptSubmit"));
    fail(&ledger, session, ERROR);
    assert_eq!(told(NOW + 4 * MINUTE), 1);
}
