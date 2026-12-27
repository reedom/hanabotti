//! Finds out by itself whether the user has done what an agent asked for, so that they need not say so.

use crate::ledger::Ledger;
use crate::questions::{Question, UserAction, UserActionKind};
use crate::serve::now_ms;
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::MissedTickBehavior;

const POLL_INTERVAL: Duration = Duration::from_secs(15);
const TIMEOUT: Duration = Duration::from_secs(20);

/// With one of these, gcloud answers for another account than the one that it is asked about.
const OTHER_CREDENTIALS: [&str; 4] = [
    "CLOUDSDK_AUTH_ACCESS_TOKEN",
    "CLOUDSDK_AUTH_ACCESS_TOKEN_FILE",
    "CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE",
    "CLOUDSDK_AUTH_IMPERSONATE_SERVICE_ACCOUNT",
];

#[allow(async_fn_in_trait, reason = "only used inside this crate, on one task")]
pub trait Logins {
    /// False as well when nobody can tell.
    async fn is_valid(&self, account: &str) -> bool;
}

/// Runs only the command below. What an agent wrote reaches it as the name of an account, and nothing else.
pub struct Gcloud {
    pub path: PathBuf,
}

impl Logins for Gcloud {
    async fn is_valid(&self, account: &str) -> bool {
        is_valid(&self.path, account).await
    }
}

async fn is_valid(path: &Path, account: &str) -> bool {
    let mut command = Command::new(path);
    command
        .args(["auth", "print-access-token", account])
        // It must neither ask nor open a browser.
        .env("CLOUDSDK_CORE_DISABLE_PROMPTS", "1")
        .env("CLOUDSDK_CORE_DISABLE_FILE_LOGGING", "1")
        .env("CLOUDSDK_COMPONENT_MANAGER_DISABLE_UPDATE_CHECK", "1")
        .stdin(Stdio::null())
        // The output is a token. Only the exit status counts.
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for name in OTHER_CREDENTIALS {
        command.env_remove(name);
    }
    matches!(tokio::time::timeout(TIMEOUT, command.status()).await, Ok(Ok(status)) if status.success())
}

/// The account whose login the user is asked for. None when hanabotti cannot check exactly that.
pub fn account_of(action: &UserAction) -> Option<&str> {
    let is_gcloud = action.kind == UserActionKind::Login && action.service.trim().eq_ignore_ascii_case("gcloud");
    // Programs have a login of their own, which says nothing about this one.
    let is_for_programs = ["application-default", "update-adc"].iter().any(|word| action.steps.contains(word));
    let account = action.target.trim();
    let is_word = |word: &str| {
        word.starts_with(|first: char| first.is_ascii_alphanumeric())
            && word.chars().all(|one| one.is_ascii_alphanumeric() || "._%+-".contains(one))
    };
    let is_address = account.split_once('@').is_some_and(|(name, domain)| is_word(name) && is_word(domain));
    (is_gcloud && !is_for_programs && is_address).then_some(account)
}

fn accounts(questions: &[Question]) -> HashMap<String, Vec<i64>> {
    let mut accounts: HashMap<String, Vec<i64>> = HashMap::new();
    for question in questions {
        if let Some(account) = question.content.action.as_ref().and_then(account_of) {
            accounts.entry(account.to_ascii_lowercase()).or_default().push(question.id);
        }
    }
    accounts
}

/// `missing` has the questions whose login was seen to be missing. Only those can end here. If the login works for the
/// service from the start, the agent has another problem, and closing its question would hide that from the user.
async fn check<L: Logins>(logins: &L, ledger: &Mutex<Ledger>, missing: &mut HashSet<i64>) -> Result<()> {
    let open = ledger.lock().expect("no panics while locked").open_actions()?;
    missing.retain(|id| open.iter().any(|question| question.id == *id));
    for (account, questions) in accounts(&open) {
        if !logins.is_valid(&account).await {
            missing.extend(questions);
            continue;
        }
        let mut ledger = ledger.lock().expect("no panics while locked");
        for question in questions.into_iter().filter(|question| missing.contains(question)) {
            ledger.confirm_done(question, now_ms())?;
        }
    }
    Ok(())
}

/// Never returns.
pub async fn keep_checking<L: Logins>(logins: Option<&L>, ledger: &Mutex<Ledger>) -> Result<()> {
    let Some(logins) = logins else { return std::future::pending().await };
    let mut missing = HashSet::new();
    let mut ticks = tokio::time::interval(POLL_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = check(logins, ledger, &mut missing).await {
            eprintln!("logins: could not update the ledger: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::DeliveryKind;
    use crate::questions::tests::{login, two_works};
    use crate::questions::{Answer, AnsweredBy, QuestionState};
    use crate::rex::tests::write_program;
    use std::cell::RefCell;

    struct Known(RefCell<Vec<&'static str>>);

    impl Logins for Known {
        async fn is_valid(&self, account: &str) -> bool {
            self.0.borrow().contains(&account)
        }
    }

    fn action(service: &str, target: &str, steps: &str) -> UserAction {
        UserAction { kind: UserActionKind::Login, service: service.into(), target: target.into(), steps: steps.into() }
    }

    #[test]
    fn only_a_login_of_one_named_account_can_be_checked() {
        let steps = "`gcloud auth login`";
        assert_eq!(account_of(&action("gcloud", " me@example.com ", steps)), Some("me@example.com"));
        assert_eq!(
            account_of(&UserAction { kind: UserActionKind::Grant, ..action("gcloud", "me@example.com", steps) }),
            None
        );
        for (service, target, steps) in [
            ("aws", "me@example.com", steps),
            ("gcloud", "", steps),
            ("gcloud", "dev", steps),
            ("gcloud", "--account=me@example.com", steps),
            ("gcloud", "me@example.com you@example.com", steps),
            ("gcloud", "me@example.com", "`gcloud auth application-default login`"),
            ("gcloud", "me@example.com", "`gcloud auth login --update-adc`"),
        ] {
            assert_eq!(account_of(&action(service, target, steps)), None, "{service} {target} {steps}");
        }
    }

    #[tokio::test]
    async fn login_that_comes_back_ends_the_questions_of_all_works() {
        let (_directory, ledger, works, sessions) = two_works();
        let ledger = Mutex::new(ledger);
        let ask = |work, target| ledger.lock().unwrap().ask_with(work, &login(target), &[], 2).unwrap();
        let same = works.map(|work| ask(work, "me@example.com"));
        let other = ask(works[0], "you@example.com");
        let (logins, mut missing) = (Known(RefCell::new(vec!["you@example.com"])), HashSet::new());
        let states = |ids: &[i64]| -> Vec<QuestionState> {
            ids.iter().map(|id| ledger.lock().unwrap().question(*id).unwrap().unwrap().state).collect()
        };
        check(&logins, &ledger, &mut missing).await.unwrap();
        assert_eq!(states(&[same[0], same[1], other]), [QuestionState::Open; 3]);
        logins.0.borrow_mut().push("me@example.com");
        check(&logins, &ledger, &mut missing).await.unwrap();
        assert_eq!(states(&same), [QuestionState::Answered; 2]);
        // The service had this login all the time, so its agent needs something else.
        assert_eq!(states(&[other]), [QuestionState::Open]);
        for (id, session) in same.into_iter().zip(sessions) {
            let question = ledger.lock().unwrap().question(id).unwrap().unwrap();
            assert_eq!(question.answered_by, Some(AnsweredBy::Service));
            assert!(matches!(question.answer, Some(Answer::Prompts(answers)) if answers[0].choices == ["済ませた"]));
            let news = ledger.lock().unwrap().read_inbox(session, 9).unwrap();
            assert_eq!(news.iter().map(|one| one.kind).collect::<Vec<_>>(), [DeliveryKind::Answered]);
        }
    }

    #[tokio::test]
    async fn gcloud_gets_the_account_and_nothing_of_its_output_is_kept() {
        let directory = tempfile::tempdir().unwrap();
        let (path, calls) = (directory.path().join("gcloud"), directory.path().join("calls"));
        let run = async |script: &str| {
            write_program(
                &path,
                &format!("#!/bin/sh\necho \"$CLOUDSDK_CORE_DISABLE_PROMPTS $*\" > '{}'\n{script}\n", calls.display()),
            );
            Gcloud { path: path.clone() }.is_valid("me@example.com").await
        };
        assert!(run("echo SECRET; echo SECRET >&2").await);
        assert_eq!(std::fs::read_to_string(&calls).unwrap(), "1 auth print-access-token me@example.com\n");
        assert!(!run("exit 1").await);
        assert!(!Gcloud { path: directory.path().join("missing") }.is_valid("me@example.com").await);
    }
}
