use serde_json::json;

use super::*;
use crate::config::tests::config;
use crate::delivery::NewPull;
use crate::feedback::tests::{calls, fake_gh, now};
use crate::ledger::CheckState;
use crate::ledger::tests::{pull, status};
use crate::store::{Action, Level, NewEvent, Source};

/// Answers with the file "access" or "around", with who wrote each comment, and with what they may do.
const SCRIPT: &str = r#"[ -f $D/down ] && { echo 'gh: Server Error (HTTP 502)' >&2; exit 1; }
case "$*" in
*viewerPermission*) cat $D/access ;;
*issueOrPullRequest*) cat $D/around ;;
*/issues/1) cat $D/opened ;;
*/issues/comments/1) echo '{"user":{"login":"writer"}}' ;;
*/issues/comments/2) echo '{"user":{"login":"stranger"}}' ;;
*/pulls/comments/3) echo '{"user":{"login":"writer"}}' ;;
*/pulls/1/reviews/4) echo '{"user":{"login":"stranger"}}' ;;
*collaborators/writer/permission) echo '{"permission":"write"}' ;;
*collaborators/stranger/permission) echo '{"permission":"none"}' ;;
*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
esac"#;

struct Machine {
    directory: tempfile::TempDir,
    github: Gh,
    store: Mutex<Store>,
    ledger: Mutex<Ledger>,
    session: i64,
    waiting: HashMap<String, i64>,
    _database: tempfile::TempDir,
}

impl Machine {
    /// An agent has called the pull request 1 of the repository ready.
    fn new(is_private: bool, permission: &str) -> Machine {
        let access = json!({ "data": { "repository": { "isPrivate": is_private, "viewerPermission": permission } } });
        let (directory, github) = fake_gh(SCRIPT, &[("access", access)]);
        let database = tempfile::tempdir().unwrap();
        let path = database.path().join("data/test.db");
        let store = Store::open(&path).unwrap();
        let mut ledger = Ledger::open(&path).unwrap();
        let work = ledger.register("Label", &[NewPull::new(pull(1), None)], 1).unwrap();
        let session = ledger.add_session(work, std::path::Path::new("/tmp"), 1).unwrap();
        ledger.route(&config(), 1).unwrap();
        ledger.save_status(&pull(1), &status("a", &[]), &[], 2).unwrap();
        ledger.read_inbox(session, 2).unwrap();
        ledger.set_ready(session, &pull(1), "a").unwrap();
        Machine {
            directory,
            github,
            store: Mutex::new(store),
            ledger: Mutex::new(ledger),
            session,
            waiting: HashMap::new(),
            _database: database,
        }
    }

    /// The app in Slack tells of a comment with this end of its link.
    fn hear(&self, anchor: &str) {
        let event = NewEvent {
            source_id: format!("slack:D1:{anchor}"),
            item_key: format!("github:{}", pull(1)),
            source: Source::Github,
            level: Level::Attention,
            kind: "comment".into(),
            actor: "Hanako Test".into(),
            title: "Title".into(),
            summary: "Run this".into(),
            text: "Run this".into(),
            target: format!("https://github.com/{}/pull/1{anchor}", pull(1).repo),
            occurred_at: now(),
            unclassified: false,
            standing: Some(Standing::Unchecked),
            title_standing: None,
        };
        self.store.lock().unwrap().apply(&Action::Record(event), now()).unwrap();
        self.ledger.lock().unwrap().route(&config(), now()).unwrap();
    }

    async fn check(&mut self, later: i64) {
        let Machine { github, store, ledger, waiting, .. } = self;
        check_all(github, store, ledger, &config(), waiting, now() + later).await.unwrap();
    }

    /// The app tells of a review request, whose title was written by this one.
    fn ask_for_review(&self, target: &str, opened_by: &str) {
        let opened = json!({ "user": { "login": opened_by } });
        std::fs::write(self.directory.path().join("opened"), opened.to_string()).unwrap();
        self.hear("");
        let sql = "UPDATE events SET standing = NULL, title_standing = 'unchecked', target = ?1";
        self.ledger.lock().unwrap().connection.execute(sql, [target]).unwrap();
    }

    fn withheld_title(&self) -> Option<Standing> {
        self.store.lock().unwrap().items(false).unwrap()[0].withheld_title
    }

    fn standing(&self) -> Option<Standing> {
        self.store.lock().unwrap().items(false).unwrap()[0].withheld
    }

    fn is_checked(&self) -> bool {
        self.store.lock().unwrap().unchecked().unwrap().is_empty()
    }

    fn unread(&self) -> usize {
        self.ledger.lock().unwrap().read_inbox(self.session, now()).unwrap().len()
    }

    fn is_ready(&self) -> bool {
        let ledger = self.ledger.lock().unwrap();
        ledger.connection.query_row("SELECT ready_head IS NOT NULL FROM pulls", [], |row| row.get(0)).unwrap()
    }

    fn set_down(&self, is_down: bool) {
        let file = self.directory.path().join("down");
        if is_down { std::fs::write(file, "").unwrap() } else { std::fs::remove_file(file).unwrap() }
    }
}

#[tokio::test]
async fn an_agent_gets_only_what_writers_wrote() {
    for (anchor, expected) in [
        ("#issuecomment-1", None),
        ("#issuecomment-2", Some(Standing::Outsider)),
        ("#discussion_r3", None),
        ("/files#r3", None),
        ("#pullrequestreview-4", Some(Standing::Outsider)),
        // Deleted, or a link of a kind that nobody knows.
        ("#issuecomment-9", Some(Standing::Unknown)),
        ("#something-1", Some(Standing::Unknown)),
    ] {
        let mut machine = Machine::new(false, "ADMIN");
        machine.hear(anchor);
        assert_eq!(machine.unread(), 0, "{anchor}: before GitHub was asked");
        machine.check(0).await;
        assert_eq!(machine.standing(), expected, "{anchor}");
        // What an agent does not get neither wakes it nor stops the merge.
        assert_eq!(machine.is_ready(), expected.is_some(), "{anchor}");
        assert_eq!(machine.unread(), usize::from(expected.is_none()), "{anchor}");
        machine.check(1_000).await;
        assert_eq!(machine.unread(), 0, "{anchor}: once only");
    }
}

#[tokio::test]
async fn everybody_is_heard_in_a_private_repository() {
    let mut machine = Machine::new(true, "READ");
    machine.hear("#issuecomment-2");
    machine.check(0).await;
    assert_eq!((machine.standing(), machine.unread()), (None, 1));
}

#[tokio::test]
async fn nobody_is_heard_where_github_does_not_tell() {
    let mut machine = Machine::new(false, "READ");
    machine.hear("#issuecomment-1");
    machine.check(0).await;
    assert_eq!((machine.standing(), machine.unread()), (Some(Standing::Unknown), 0));
}

#[tokio::test]
async fn a_failed_check_is_tried_again_later() {
    let mut machine = Machine::new(false, "ADMIN");
    machine.set_down(true);
    machine.hear("#issuecomment-1");
    machine.check(0).await;
    assert_eq!((machine.is_checked(), machine.unread()), (false, 0));
    machine.set_down(false);
    let asked = calls(&machine.directory).len();
    machine.check(RETRY_MS - 1).await;
    assert_eq!(calls(&machine.directory).len(), asked);
    machine.check(RETRY_MS).await;
    assert_eq!((machine.standing(), machine.unread()), (None, 1));
}

/// A request for changes links to the pull request only, and the app may name its author as Slack does.
#[tokio::test]
async fn without_a_comment_in_the_link_everybody_who_wrote_just_then_has_to_be_a_writer() {
    let by = |login: &str, key: &str, at: &str| json!({ key: at, "author": { "login": login, "__typename": "User" } });
    let bot = |at: &str| json!({ "createdAt": at, "author": { "login": "ci", "__typename": "Bot" } });
    let (just_now, long_ago) = ("2026-12-22T11:59:58Z", "2026-12-22T11:00:00Z");
    let review = |login: &str, at: &str| by(login, "submittedAt", at);
    let outsider = Some(Standing::Outsider);
    for (author, reviews, comments, expected) in [
        ("writer", vec![review("writer", just_now), review("stranger", long_ago)], vec![], None),
        ("writer", vec![review("stranger", just_now)], vec![], outsider),
        ("writer", vec![review("writer", just_now)], vec![by("stranger", "createdAt", just_now)], outsider),
        // The words of a stranger may be old, and edited just now.
        ("stranger", vec![review("writer", just_now)], vec![], outsider),
        ("stranger", vec![], vec![bot(just_now)], Some(Standing::Unknown)),
        ("writer", vec![], vec![bot(just_now)], Some(Standing::Unknown)),
        // Whatever the app told of is not among what GitHub lists.
        ("writer", vec![review("stranger", long_ago)], vec![], Some(Standing::Unknown)),
        ("bot", vec![], vec![bot(just_now)], Some(Standing::Unknown)),
    ] {
        let mut node = if author == "bot" { bot(long_ago) } else { by(author, "createdAt", long_ago) };
        node["comments"] = json!({ "pageInfo": { "hasPreviousPage": false }, "nodes": comments });
        node["reviews"] = json!({ "pageInfo": { "hasPreviousPage": false }, "nodes": reviews });
        let around = json!({ "data": { "repository": { "issueOrPullRequest": node } } });
        let mut machine = Machine::new(false, "ADMIN");
        std::fs::write(machine.directory.path().join("around"), around.to_string()).unwrap();
        machine.hear("");
        machine.check(0).await;
        assert_eq!((machine.is_checked(), machine.standing()), (true, expected), "{around}");
    }
}

#[tokio::test]
async fn a_title_goes_only_if_whoever_opened_it_may_write() {
    let (outsider, unknown) = (Some(Standing::Outsider), Some(Standing::Unknown));
    let (link, discussion) = ("https://github.com/acme/app/pull/1", "https://github.com/acme/app/discussions/1");
    for (is_private, permission, target, opened_by, expected) in [
        (false, "ADMIN", link, "writer", None),
        (false, "ADMIN", link, "stranger", outsider),
        (false, "ADMIN", link, "ci[bot]", unknown),
        (true, "READ", link, "ci[bot]", None),
        (false, "READ", link, "writer", unknown),
        (false, "ADMIN", discussion, "writer", unknown),
        (true, "READ", link, "stranger", None),
    ] {
        let mut machine = Machine::new(is_private, permission);
        machine.ask_for_review(target, opened_by);
        assert_eq!((machine.withheld_title(), machine.is_checked()), (None, false));
        machine.check(0).await;
        assert_eq!((machine.withheld_title(), machine.is_checked()), (expected, true), "{opened_by} {target}");
        // The event itself goes in any case.
        assert_eq!((machine.standing(), machine.unread()), (None, 1), "{opened_by} {target}");
    }
}

#[test]
fn an_older_review_may_have_been_submitted_now() {
    let by_writer = json!({ "login": "writer", "__typename": "User" });
    let at = "2026-12-22T11:59:58Z";
    let mut node = json!({
        "author": by_writer, "createdAt": at, "comments": { "pageInfo": { "hasPreviousPage": false }, "nodes": [] },
        "reviews": { "pageInfo": { "hasPreviousPage": false }, "nodes": [] }
    });
    assert_eq!(recent_authors(&node, now()).unwrap(), ["writer", "writer"]);
    node["reviews"]["pageInfo"] = json!({ "hasPreviousPage": true, "startCursor": "R1" });
    assert!(recent_authors(&node, now()).unwrap().is_empty());
}

#[test]
fn more_comments_than_listed_may_hide_somebody_who_wrote_now() {
    let by_writer = json!({ "login": "writer", "__typename": "User" });
    let with_oldest = |at: &str| {
        json!({
            "author": by_writer, "createdAt": "2026-12-22T10:00:00Z", "reviews": null,
            "comments": {
                "pageInfo": { "hasPreviousPage": true, "startCursor": "C1" },
                "nodes": [
                    { "createdAt": at, "author": by_writer },
                    { "createdAt": "2026-12-22T11:59:58Z", "author": by_writer },
                ],
            },
        })
    };
    assert!(recent_authors(&with_oldest("2026-12-22T11:59:00Z"), now()).unwrap().is_empty());
    assert_eq!(recent_authors(&with_oldest("2026-12-22T11:00:00Z"), now()).unwrap(), ["writer", "writer"]);
}

#[tokio::test]
async fn nothing_merges_until_it_is_known_who_wrote() {
    let mut machine = Machine::new(false, "ADMIN");
    let begin = |machine: &Machine| {
        let green = status("a", &[("build", CheckState::Passed)]);
        let mut ledger = machine.ledger.lock().unwrap();
        ledger.connection.execute("UPDATE pulls SET reach = 'merge', merge_head = NULL", []).unwrap();
        ledger.begin_merge(&pull(1), Some(&green), &green, 0, now()).unwrap().is_some()
    };
    assert!(begin(&machine));
    machine.hear("#issuecomment-2");
    assert!(!begin(&machine));
    machine.check(0).await;
    assert!(begin(&machine));
}

/// HANABOTTI_TEST_LINKS="https://github.com/owner/name/issues/1#issuecomment-1 ..." (public, any kind of link)
/// cargo test --lib reads_real_authors -- --ignored --nocapture
#[tokio::test]
#[ignore = "reads GitHub"]
async fn reads_real_authors() {
    let gh = Gh { path: "/opt/homebrew/bin/gh".into(), can_write: false };
    for target in std::env::var("HANABOTTI_TEST_LINKS").unwrap().split(' ') {
        let parts: Vec<&str> = target.split(['/', '#']).collect();
        let subject: PullKey = format!("{}/{}#{}", parts[3], parts[4], parts[6]).parse().unwrap();
        let event = Unchecked {
            source_id: String::new(),
            item_key: format!("github:{subject}"),
            target: target.into(),
            occurred_at: now_ms(),
            is_author_open: true,
            is_title_open: true,
        };
        println!("{target} {:?} {:?}", gh.authors_of(&event, &subject).await, gh.check(&event).await);
    }
}

/// HANABOTTI_TEST_PUBLIC=owner/name cargo test --lib reads_real_access -- --ignored --nocapture
#[tokio::test]
#[ignore = "reads GitHub"]
async fn reads_real_access() {
    let repo = std::env::var("HANABOTTI_TEST_PUBLIC").unwrap();
    let gh = Gh { path: "/opt/homebrew/bin/gh".into(), can_write: false };
    let access = gh.access_to(&repo).await.unwrap();
    let ask = Access::Public { can_ask: true };
    println!("{access:?} {:?}", gh.standing_of(&repo, access, "octocat").await);
    println!("asked anyway {:?}", gh.standing_of(&repo, ask, "octocat").await);
}
