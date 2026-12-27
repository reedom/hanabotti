use serde_json::{Value, json};

use super::*;
use crate::ledger::tests::pull;
use crate::rex::tests::write_program;
use crate::store::Level;

/// The time of the reading in these tests, in the form of GitHub.
pub(crate) const NOW: &str = "2026-12-22T12:00:00Z";

pub(crate) fn now() -> i64 {
    parse_time(NOW).unwrap()
}

/// A `gh` that logs its arguments to "$D/calls" and then runs `script`, with the answers as files in "$D".
pub(crate) fn fake_gh(script: &str, answers: &[(&str, Value)]) -> (tempfile::TempDir, Gh) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gh");
    for (name, answer) in answers {
        std::fs::write(directory.path().join(name), answer.to_string()).unwrap();
    }
    let text = format!("#!/bin/sh\nD='{}'\necho \"$*\" >> $D/calls\n{script}\n", directory.path().display());
    write_program(&path, &text);
    (directory, Gh { path, can_write: false })
}

pub(crate) fn calls(directory: &tempfile::TempDir) -> Vec<String> {
    let calls = std::fs::read_to_string(directory.path().join("calls")).unwrap_or_default();
    calls.lines().map(str::to_string).collect()
}

const BY_QUERY: &str = r#"case "$*" in
*'on PullRequestReview{'*) cat $D/more_lines ;;
*'reviews(last:50,before'*) cat $D/older_reviews ;;
*'reviews(last:50'*) cat $D/reviews ;;
*'comments(last:50,before'*) cat $D/older_comments ;;
*) cat $D/comments ;;
esac"#;

fn author(login: &str, kind: &str) -> Value {
    json!({ "login": login, "__typename": kind })
}

fn comment(id: u64, login: &str, body: &str, at: &str) -> Value {
    json!({ "databaseId": id, "body": body, "url": format!("https://github.com/acme/app/pull/1#c{id}"),
        "viewerDidAuthor": login == "owner", "createdAt": at, "publishedAt": at, "author": author(login, "User") })
}

fn connection(nodes: Vec<Value>, older: Option<&str>) -> Value {
    json!({ "pageInfo": { "hasPreviousPage": older.is_some(), "startCursor": older }, "nodes": nodes })
}

fn lines(nodes: Vec<Value>, more: Option<&str>) -> Value {
    json!({ "pageInfo": { "hasNextPage": more.is_some(), "endCursor": more }, "nodes": nodes })
}

fn review(id: u64, login: &str, state: &str, body: &str, at: &str, comments: Value) -> Value {
    let mut review = comment(id, login, body, at);
    review["id"] = json!(format!("R{id}"));
    review["state"] = json!(state);
    review["submittedAt"] = json!(at);
    review["comments"] = comments;
    review
}

fn answer(kind: &str, fields: Value) -> Value {
    let mut node = json!({ "__typename": kind, "title": "Add cart" });
    node.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    json!({ "data": { "viewer": { "login": "owner" },
        "repository": { "nameWithOwner": "Acme/App", "issueOrPullRequest": node } } })
}

fn comments_answer(nodes: Vec<Value>, older: Option<&str>) -> Value {
    answer("PullRequest", json!({ "comments": connection(nodes, older) }))
}

fn reviews_answer(nodes: Vec<Value>, older: Option<&str>) -> Value {
    answer("PullRequest", json!({ "reviews": connection(nodes, older) }))
}

async fn read(answers: &[(&str, Value)]) -> (Result<Conversation>, Vec<String>) {
    let (directory, gh) = fake_gh(BY_QUERY, answers);
    let since = parse_time("2026-12-22T00:00:00Z").unwrap();
    (gh.conversation(&pull(1), since).await, calls(&directory))
}

fn ids(conversation: &Conversation) -> Vec<u64> {
    conversation.remarks.iter().map(|remark| remark.id).collect()
}

#[test]
fn nothing_is_read_directly_when_the_app_in_slack_writes() {
    let directory = tempfile::tempdir().unwrap();
    let store = Mutex::new(Store::open(&directory.path().join("data/test.db")).unwrap());
    let with_app = crate::config::tests::config();
    let without_slack = Config { slack: None, ..crate::config::tests::config() };
    assert!(Direct::when_needed(&store, &with_app).is_none());
    assert!(Direct::when_needed(&store, &without_slack).is_some());
}

#[test]
fn times_of_github_read_and_write_back() {
    for text in ["1970-01-01T00:00:00Z", "2024-02-29T23:59:59Z", "2025-12-31T00:00:01Z", NOW] {
        assert_eq!(format_time(parse_time(text).unwrap()), text);
    }
    assert_eq!(parse_time("1970-01-02T00:00:01Z").unwrap(), 86_401_000);
    for text in ["", "2026-12-22", "yesterday at noon today"] {
        assert!(parse_time(text).is_err(), "{text}");
    }
}

#[tokio::test]
async fn what_others_published_since_then_is_read() {
    let old = "2026-12-20T00:00:00Z";
    let new = "2026-12-22T10:00:00Z";
    let mut bot = comment(3, "coderabbitai", "Looks odd", new);
    bot["author"] = author("coderabbitai", "Bot");
    let mut gone = comment(4, "someone", "Hello", new);
    gone["author"] = Value::Null;
    let comments = vec![comment(1, "hanako", "old", old), comment(2, "owner", "mine", new), bot, gone];
    // Drafted two days ago, and published with the review now.
    let mut drafted = comment(21, "taro", "Rename this", new);
    drafted["createdAt"] = json!(old);
    let mut unpublished = comment(22, "owner", "not yet", new);
    unpublished["publishedAt"] = Value::Null;
    let reviews = vec![
        review(20, "taro", "COMMENTED", "", new, lines(vec![drafted, unpublished], None)),
        review(30, "hanako", "PENDING", "draft", new, lines(vec![], None)),
        review(40, "hanako", "APPROVED", "old", old, lines(vec![comment(41, "hanako", "old line", old)], None)),
        review(50, "hanako", "CHANGES_REQUESTED", "", new, lines(vec![], None)),
        review(60, "owner", "COMMENTED", "mine", new, lines(vec![comment(61, "owner", "my reply", new)], None)),
    ];
    let answers = [("comments", comments_answer(comments, None)), ("reviews", reviews_answer(reviews, None))];
    let conversation = read(&answers).await.0.unwrap();
    assert_eq!(ids(&conversation), [3, 4, 21, 50]);
    let authors: Vec<&str> = conversation.remarks.iter().map(|remark| remark.author.as_str()).collect();
    assert_eq!(authors, ["coderabbitai[bot]", "ghost", "taro", "hanako"]);
    assert_eq!((conversation.subject.to_string().as_str(), conversation.viewer.as_str()), ("Acme/App#1", "owner"));
    assert_eq!(conversation.remarks[2].written, Written::LineComment);
}

#[tokio::test]
async fn an_issue_has_no_reviews() {
    let new = "2026-12-22T10:00:00Z";
    let issue = answer("Issue", json!({ "comments": connection(vec![comment(1, "hanako", "Hi", new)], None) }));
    let answers = [("comments", issue), ("reviews", answer("Issue", json!({})))];
    assert_eq!(ids(&read(&answers).await.0.unwrap()), [1]);
}

#[tokio::test]
async fn pages_are_read_back_to_the_time() {
    let new = "2026-12-22T10:00:00Z";
    let old = "2026-12-21T10:00:00Z";
    let line = |id| comment(id, "taro", "line", new);
    let answers = [
        ("comments", comments_answer(vec![comment(3, "hanako", "c", new)], Some("C1"))),
        ("older_comments", comments_answer(vec![comment(1, "a", "a", old), comment(2, "b", "b", new)], Some("C2"))),
        // A review that was started long ago stands before newer ones, whenever it was published.
        ("reviews", reviews_answer(vec![review(10, "taro", "COMMENTED", "", old, lines(vec![], None))], Some("R1"))),
        (
            "older_reviews",
            reviews_answer(vec![review(20, "taro", "COMMENTED", "", new, lines(vec![line(21)], Some("L1")))], None),
        ),
        ("more_lines", json!({ "data": { "node": { "comments": lines(vec![line(22)], None) } } })),
    ];
    let (conversation, calls) = read(&answers).await;
    assert_eq!(ids(&conversation.unwrap()), [2, 3, 21, 22]);
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert!(calls[1].contains("before=C1") && !calls[1].contains("before=C2"), "{}", calls[1]);
}

#[tokio::test]
async fn a_missing_part_fails_the_whole_reading() {
    let new = "2026-12-22T10:00:00Z";
    let good_comments = comments_answer(vec![comment(1, "hanako", "Hi", new)], None);
    let good_reviews = reviews_answer(vec![], None);
    let mut partly = good_comments.clone();
    partly["errors"] = json!([{ "message": "timeout" }]);
    let mut without_page = good_comments.clone();
    without_page["data"]["repository"]["issueOrPullRequest"]["comments"]["pageInfo"] = Value::Null;
    let mut without_subject = good_comments.clone();
    without_subject["data"]["repository"]["issueOrPullRequest"] = Value::Null;
    let bad_comments = [partly, without_page, without_subject, comments_answer(vec![Value::Null], None)];
    for comments in bad_comments {
        let answers = [("comments", comments), ("reviews", good_reviews.clone())];
        assert!(read(&answers).await.0.is_err(), "{}", answers[0].1);
    }
    let mut no_lines = review(2, "taro", "COMMENTED", "x", new, Value::Null);
    let answers = [("comments", good_comments.clone()), ("reviews", reviews_answer(vec![no_lines.take()], None))];
    assert!(read(&answers).await.0.is_err());
    // A page that cannot be read.
    let more = review(2, "taro", "COMMENTED", "x", new, lines(vec![], Some("L1")));
    let answers = [("comments", good_comments), ("reviews", reviews_answer(vec![more], None))];
    assert!(read(&answers).await.0.is_err());

    let (_directory, gh) = fake_gh("echo 'not logged in' >&2; exit 1", &[]);
    let error = gh.conversation(&pull(1), 0).await.unwrap_err();
    assert!(error.to_string().contains("not logged in"), "{error}");
}

pub(crate) fn remark(written: Written, id: u64, author: &str, body: &str) -> Remark {
    let url = format!("https://github.com/acme/app/pull/1#c{id}");
    Remark { written, id, author: author.into(), body: body.into(), url, at_ms: now() - 60_000 }
}

fn event_of(written: Written, author: &str, body: &str) -> Option<NewEvent> {
    let config = Config {
        ignored_actors: vec!["github-actions[bot]".into()],
        ai_reviewers: vec!["coderabbitai[bot]".into(), "ai-reviewer".into()],
        ..crate::config::tests::config()
    };
    let conversation = Conversation {
        subject: pull(1),
        title: "Add cart".into(),
        viewer: "Owner".into(),
        remarks: vec![remark(written, 7, author, body)],
    };
    events(&conversation, &config).pop()
}

#[test]
fn events_follow_the_rules_of_the_github_app() {
    use Level::{Attention, Info};
    use Written::{Comment, LineComment, Review};
    for (written, author, body, level, kind) in [
        (Comment, "hanako", "Is this meant?", Attention, "comment"),
        (LineComment, "hanako", "Rename", Attention, "comment"),
        (Review(Verdict::Commented), "hanako", "Some notes", Attention, "comment"),
        (Comment, "hanako", "cc @owner, please", Attention, "mention"),
        (Review(Verdict::ChangesRequested), "hanako", "@owner no", Attention, "changes_requested"),
        (Review(Verdict::Approved), "hanako", "", Info, "approved"),
        (Review(Verdict::Approved), "hanako", "But fix the label", Attention, "comment"),
        (Comment, "coderabbitai[bot]", "Nit", Info, "comment"),
        (Comment, "other[bot]", "Deployed", Info, "comment"),
        (Comment, "ai-reviewer", "Nit", Info, "comment"),
    ] {
        let event = event_of(written, author, body).unwrap();
        assert_eq!((event.level, event.kind.as_str()), (level, kind), "{written:?} {author} {body}");
    }
    assert_eq!(event_of(Comment, "github-actions[bot]", "CI"), None);
}

#[test]
fn a_mention_names_the_whole_login() {
    let kind = |body: &str| event_of(Written::Comment, "hanako", body).unwrap().kind;
    for body in ["@owner", "Thanks @OWNER.", "(@Owner) see", "a\n@owner: b"] {
        assert_eq!(kind(body), "mention", "{body}");
    }
    for body in ["@owners", "@owner-bot", "@owner_x", "@owner/team", "mail@owner.test", "owner"] {
        assert_eq!(kind(body), "comment", "{body}");
    }
}

#[test]
fn an_event_shows_who_what_and_where() {
    let event = event_of(Written::LineComment, "hanako", "Rename this").unwrap();
    let expected = NewEvent {
        source_id: "github:review_comment:7".into(),
        item_key: "github:acme/app#1".into(),
        source: Source::Github,
        level: Level::Attention,
        kind: "comment".into(),
        actor: "hanako".into(),
        title: "app#1 Add cart".into(),
        summary: "コメント: Rename this".into(),
        text: "コメント: Rename this".into(),
        target: "https://github.com/acme/app/pull/1#c7".into(),
        occurred_at: now() - 60_000,
        unclassified: false,
    };
    assert_eq!(event, expected);
    let ids = [Written::Comment, Written::Review(Verdict::Commented)]
        .map(|written| event_of(written, "hanako", "x").unwrap().source_id);
    assert_eq!(ids, ["github:issue_comment:7", "github:review:7"]);
    assert_eq!(event_of(Written::Review(Verdict::ChangesRequested), "hanako", "").unwrap().text, "変更の依頼");
}

/// HANABOTTI_TEST_PULL=owner/name#1 cargo test --lib reads_real_comments -- --ignored --nocapture
#[tokio::test]
#[ignore = "reads GitHub"]
async fn reads_real_comments() {
    let key: PullKey = std::env::var("HANABOTTI_TEST_PULL").unwrap().parse().unwrap();
    let gh = Gh { path: "/opt/homebrew/bin/gh".into(), can_write: false };
    let conversation = gh.conversation(&key, 0).await.unwrap();
    let count = |wanted: fn(Written) -> bool| conversation.remarks.iter().filter(|one| wanted(one.written)).count();
    let bots = conversation.remarks.iter().filter(|one| one.author.ends_with("[bot]")).count();
    println!(
        "comments {} line comments {} reviews {} by bots {bots}, events {}",
        count(|written| written == Written::Comment),
        count(|written| written == Written::LineComment),
        count(|written| matches!(written, Written::Review(_))),
        events(&conversation, &crate::config::tests::config()).len()
    );
}
