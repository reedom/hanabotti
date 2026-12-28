use serde_json::json;

use super::*;
use crate::config::Config;
use crate::feedback::tests::{NOW, calls, fake_gh, now};
use crate::ledger::tests::{ledger, pull};
use crate::store::{Item, Level, Store};

const AT: &str = "2026-12-22T11:59:00Z";
const EARLIER: &str = "2026-12-22T11:00:00Z";

/// Answers the search, the notifications by their page, and the comments of any number. A file "broken_N" makes
/// number N fail, and "down_X" makes X fail.
const SCRIPT: &str = r#"for number in 1 2 3; do
  case "$*" in *"number=$number "*|*"number=$number") [ -f $D/broken_$number ] && exit 1 ;; esac
done
case "$*" in
*user-review-requested*) [ -f $D/down_search ] && exit 1; cat $D/search ;;
*'notifications?'*'page=1') [ -f $D/down_list ] && exit 1; cat $D/page1 ;;
*'notifications?'*) cat $D/page2 ;;
*'reviews(last:50'*) cat $D/reviews ;;
*) cat $D/comments ;;
esac"#;

fn notification(reason: &str, repo: &str, number: u32) -> Value {
    json!({ "reason": reason, "subject": { "type": "PullRequest",
        "url": format!("https://api.github.com/repos/{repo}/pulls/{number}") } })
}

fn subject_answer(fields: Value) -> Value {
    let mut node = json!({ "__typename": "PullRequest", "title": "Add cart",
        "author": { "login": "owner", "__typename": "User" } });
    node.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    json!({ "data": { "viewer": { "login": "owner" },
        "repository": { "nameWithOwner": "acme/app", "isPrivate": true, "viewerPermission": "WRITE",
            "issueOrPullRequest": node } } })
}

fn said(body: &str) -> Value {
    let comment = json!({ "databaseId": 5, "body": body, "url": "https://github.com/acme/app/pull/2#c5",
        "viewerDidAuthor": false, "createdAt": AT, "author": { "login": "hanako", "__typename": "User" } });
    subject_answer(json!({ "comments": { "pageInfo": { "hasPreviousPage": false }, "nodes": [comment] } }))
}

fn search(requests: &[(u32, &str)], count: u64) -> Value {
    let nodes: Vec<Value> = requests
        .iter()
        .map(|(number, at)| {
            let asked = |login: &str, at: &str| {
                json!({ "createdAt": at, "actor": { "login": "taro", "__typename": "User" },
                    "requestedReviewer": { "login": login } })
            };
            json!({ "number": number, "title": "Sort", "url": format!("https://github.com/acme/app/pull/{number}"),
                "createdAt": EARLIER, "repository": { "nameWithOwner": "acme/app" },
                "timelineItems": { "nodes": [asked("owner", EARLIER), asked("owner", at), asked("jiro", AT)] } })
        })
        .collect();
    json!({ "data": { "viewer": { "login": "owner" },
        "search": { "issueCount": count, "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": nodes } } })
}

struct Machine {
    directory: tempfile::TempDir,
    github: Gh,
    store: Mutex<Store>,
    config: Config,
    ledger: Mutex<Ledger>,
    attempts: HashMap<PullKey, u32>,
    _database: tempfile::TempDir,
}

impl Machine {
    /// Nothing is asked of the user, and nothing has happened.
    fn new() -> Machine {
        let reviews = subject_answer(json!({ "reviews": { "pageInfo": { "hasPreviousPage": false }, "nodes": [] } }));
        let answers = [
            ("search", search(&[], 0)),
            ("page1", json!([])),
            ("page2", json!([])),
            ("reviews", reviews),
            ("comments", said("Please look")),
        ];
        let (directory, mut github) = fake_gh(SCRIPT, &answers);
        github.can_write = true;
        let (database, ledger) = ledger();
        let store = Mutex::new(Store::open(&database.path().join("data/test.db")).unwrap());
        let config = Config { slack: None, ..crate::config::tests::config() };
        let (ledger, attempts) = (Mutex::new(ledger), HashMap::new());
        Machine { directory, github, store, config, ledger, attempts, _database: database }
    }

    fn answer(&self, name: &str, answer: Value) {
        std::fs::write(self.directory.path().join(name), answer.to_string()).unwrap();
    }

    fn mend(&self, name: &str) {
        std::fs::remove_file(self.directory.path().join(name)).unwrap();
    }

    async fn look(&mut self, later: i64) -> bool {
        let direct = Direct { store: &self.store, config: &self.config };
        look(&direct, &self.github, &self.ledger, &mut self.attempts, now() + later).await
    }

    fn open(&self) -> Vec<Item> {
        self.store.lock().unwrap().items(false).unwrap()
    }

    fn mark(&self) -> Option<String> {
        self.store.lock().unwrap().cursor(MARK).unwrap()
    }

    fn readings_of(&self, number: u32) -> usize {
        let wanted = format!("number={number}");
        calls(&self.directory).iter().filter(|call| call.split(' ').any(|word| word == wanted)).count()
    }
}

#[tokio::test]
async fn a_comment_that_a_notification_tells_of_is_recorded() {
    let mut machine = Machine::new();
    machine.answer("page1", json!([notification("mention", "acme/app", 2)]));
    assert!(machine.look(0).await);
    let items = machine.open();
    assert_eq!((items[0].key.as_str(), items[0].level, items.len()), ("github:acme/app#2", Level::Attention, 1));
    assert_eq!(machine.mark().as_deref(), Some(NOW));
    let listed = calls(&machine.directory).into_iter().find(|call| call.contains("notifications?")).unwrap();
    assert!(listed.contains("since=2026-12-21T12:00:00Z") && listed.contains("all=true"), "{listed}");
    // The next look goes back a little further than the last one.
    assert!(machine.look(60_000).await);
    let calls = calls(&machine.directory);
    assert!(calls.iter().any(|call| call.contains("since=2026-12-22T11:55:00Z")), "{calls:?}");
}

#[tokio::test]
async fn registered_pull_requests_and_other_reasons_are_left_alone() {
    let mut machine = Machine::new();
    let work = machine.ledger.lock().unwrap().add_work("Label", 1).unwrap();
    machine.ledger.lock().unwrap().add_pull(work, &pull(1), None).unwrap();
    let mut listed = vec![
        notification("mention", "Acme/App", 1),
        notification("subscribed", "acme/app", 2),
        notification("ci_activity", "acme/app", 2),
        notification("state_change", "acme/app", 2),
    ];
    listed.resize(PER_PAGE, notification("subscribed", "acme/app", 2));
    machine.answer("page1", json!(listed));
    machine.answer("page2", json!([notification("comment", "acme/app", 3)]));
    assert!(machine.look(0).await);
    assert_eq!((machine.readings_of(1), machine.readings_of(2), machine.readings_of(3) > 0), (0, 0, true));
}

#[tokio::test]
async fn a_list_that_fails_keeps_the_mark() {
    let mut machine = Machine::new();
    std::fs::write(machine.directory.path().join("down_list"), "").unwrap();
    assert!(!machine.look(0).await);
    assert_eq!(machine.mark(), None);
    machine.mend("down_list");
    assert!(machine.look(60_000).await);
    assert!(machine.mark().is_some());
}

#[tokio::test]
async fn something_broken_holds_back_the_mark_only_for_a_while() {
    let mut machine = Machine::new();
    let listed = [notification("mention", "acme/app", 3), notification("mention", "acme/app", 2)];
    machine.answer("page1", json!(listed));
    std::fs::write(machine.directory.path().join("broken_3"), "").unwrap();
    assert!(!machine.look(0).await);
    assert_eq!((machine.open().len(), machine.mark()), (1, None));
    for later in 1..4 {
        assert!(!machine.look(later * 60_000).await, "{later}");
    }
    assert!(machine.look(240_000).await);
    assert!(machine.mark().is_some());
}

/// Nobody can tell whether it is broken while GitHub does not answer anything.
#[tokio::test]
async fn nothing_is_given_up_while_github_is_down() {
    let mut machine = Machine::new();
    machine.answer("page1", json!([notification("mention", "acme/app", 3)]));
    std::fs::write(machine.directory.path().join("broken_3"), "").unwrap();
    std::fs::write(machine.directory.path().join("down_search"), "").unwrap();
    for later in 0..8 {
        assert!(!machine.look(later * 60_000).await);
    }
    assert_eq!(machine.mark(), None);
}

#[tokio::test]
async fn a_review_request_shows_until_it_is_over_and_again_when_asked_again() {
    let mut machine = Machine::new();
    machine.answer("search", search(&[(4, "2026-12-22T11:30:00Z")], 1));
    assert!(machine.look(0).await);
    let items = machine.open();
    assert_eq!((items[0].key.as_str(), items[0].level), ("github:acme/app#4", Level::Attention));
    assert_eq!((items[0].actor.as_str(), items[0].summary.as_str()), ("taro", "レビュー依頼"));
    assert_eq!(items[0].occurred_at, parse_time("2026-12-22T11:30:00Z").unwrap());

    machine.store.lock().unwrap().mark_done("github:acme/app#4", now()).unwrap();
    assert!(machine.look(60_000).await);
    assert!(machine.open().is_empty());
    machine.answer("search", search(&[(4, "2026-12-22T11:45:00Z")], 1));
    assert!(machine.look(120_000).await);
    assert_eq!(machine.open().len(), 1);

    machine.answer("search", search(&[], 0));
    assert!(machine.look(180_000).await);
    assert!(machine.open().is_empty());
}

#[tokio::test]
async fn only_a_whole_answer_ends_a_review_request() {
    let mut machine = Machine::new();
    machine.answer("search", search(&[(4, AT)], 1));
    assert!(machine.look(0).await);
    let from_slack = NewEvent {
        source_id: "slack:D1:1.1".into(),
        item_key: "github:acme/app#9".into(),
        source: Source::Github,
        level: Level::Attention,
        kind: "review_request".into(),
        actor: String::new(),
        title: String::new(),
        summary: String::new(),
        text: String::new(),
        target: String::new(),
        occurred_at: now(),
        unclassified: false,
        standing: None,
        title_standing: None,
    };
    machine.store.lock().unwrap().apply(&Action::Record(from_slack), now()).unwrap();

    let mut partly = search(&[], 0);
    partly["errors"] = json!([{ "message": "timeout" }]);
    let mut hidden = search(&[], 0);
    hidden["data"]["search"]["nodes"] = json!([null]);
    for answer in [partly, hidden, search(&[], SEARCH_LIMIT + 1), json!({ "data": {} })] {
        machine.answer("search", answer.clone());
        assert!(!machine.look(60_000).await, "{answer}");
        assert_eq!(machine.open().len(), 2, "{answer}");
    }
    std::fs::write(machine.directory.path().join("down_search"), "").unwrap();
    assert!(!machine.look(120_000).await);
    assert_eq!(machine.open().len(), 2);

    machine.mend("down_search");
    machine.answer("search", search(&[], 0));
    assert!(machine.look(180_000).await);
    assert_eq!(machine.open().iter().map(|item| item.key.as_str()).collect::<Vec<_>>(), ["github:acme/app#9"]);
}

/// Runs the loop for a moment and returns how often it asked GitHub.
async fn loop_with(can_write: bool, is_direct: bool) -> usize {
    let mut machine = Machine::new();
    machine.github.can_write = can_write;
    let direct = Direct { store: &machine.store, config: &machine.config };
    let (failing, _) = watch::channel(false);
    let run = keep_looking(is_direct.then_some(&direct), &machine.github, &machine.ledger, &failing);
    let _ = tokio::time::timeout(Duration::from_secs(2), run).await;
    calls(&machine.directory).len()
}

#[tokio::test]
async fn a_trial_run_and_the_app_in_slack_read_no_notifications() {
    assert!(loop_with(true, true).await > 0);
    assert_eq!((loop_with(false, true).await, loop_with(true, false).await), (0, 0));
}

/// cargo test --lib looks_at_real_notifications -- --ignored --nocapture
#[tokio::test]
#[ignore = "reads GitHub"]
async fn looks_at_real_notifications() {
    let gh = Gh { path: "/opt/homebrew/bin/gh".into(), can_write: false };
    let now = now_ms();
    for days in [1, 7] {
        println!("notified subjects of {days} days: {}", gh.notified(now - days * FIRST_LOOK_MS).await.unwrap().len());
    }
    let requests = gh.review_requests().await.unwrap();
    println!("review requests {} complete {}", requests.found.len(), requests.is_complete);
}
