//! Marks a conversation of a review as resolved. The guard refuses every write with GraphQL, because one could also merge
//! or approve, so agents have only this one.
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use reqwest::Url;
use serde_json::Value;

use crate::feedback::{list, page, parse_time, text};
use crate::github::Gh;
use crate::ledger::PullKey;

/// What the agent did about the remark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    Fixed,
    Declined,
}

/// A comment on a line of the changes, which may stand anywhere in its conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentLink {
    pub pull: PullKey,
    pub id: u64,
}

impl FromStr for CommentLink {
    type Err = anyhow::Error;

    fn from_str(link: &str) -> Result<CommentLink> {
        parse_link(link).with_context(|| {
            format!(
                "not a comment on a line of the changes: {link}. Pass its link, like \
                 https://github.com/OWNER/NAME/pull/1#discussion_r123. Other comments and whole reviews have no \
                 conversation to resolve"
            )
        })
    }
}

fn parse_link(link: &str) -> Option<CommentLink> {
    let url = Url::parse(link).ok().filter(|url| url.scheme() == "https" && url.host_str() == Some("github.com"))?;
    let parts: Vec<&str> = url.path_segments()?.collect();
    let ([owner, name, "pull", number] | [owner, name, "pull", number, "files" | "changes"]) = parts[..] else {
        return None;
    };
    let mark = url.fragment()?;
    let id = mark.strip_prefix("discussion_r").or_else(|| mark.strip_prefix('r'))?;
    let id = id.bytes().all(|digit| digit.is_ascii_digit()).then(|| id.parse().ok())??;
    Some(CommentLink { pull: format!("{owner}/{name}#{number}").parse().ok()?, id })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Writer {
    /// The user, or an agent under the same name.
    Own,
    Bot,
    Person,
}

struct Comment {
    id: u64,
    writer: Writer,
    /// None in a review that is not submitted yet.
    published_at: Option<i64>,
}

struct Conversation {
    id: String,
    is_resolved: bool,
    comments: Vec<Comment>,
}

/// Where the pull request comes from.
struct Head {
    /// None when the fork is gone.
    repo: Option<String>,
    branch: String,
    commit: String,
}

/// Tells a missing part from null, which has a meaning of its own.
fn given<'a>(node: &'a Value, key: &str) -> Result<&'a Value> {
    node.get(key).with_context(|| format!("GitHub left out {key}"))
}

fn writer(node: &Value) -> Result<Writer> {
    if given(node, "viewerDidAuthor")?.as_bool().context("GitHub did not say who wrote")? {
        return Ok(Writer::Own);
    }
    let author = given(node, "author")?;
    // A deleted account may have been anybody.
    if author.is_null() {
        return Ok(Writer::Person);
    }
    Ok(if text(author, "__typename")? == "Bot" { Writer::Bot } else { Writer::Person })
}

fn comment(node: &Value) -> Result<Comment> {
    let published_at = match given(node, "publishedAt")? {
        Value::Null => None,
        _ => Some(parse_time(text(node, "publishedAt")?)?),
    };
    let id = node["databaseId"].as_u64().context("GitHub left out databaseId")?;
    Ok(Comment { id, writer: writer(node)?, published_at })
}

fn comments(connection: &Value) -> Result<Vec<Comment>> {
    list(connection)?.iter().map(comment).collect()
}

fn head(node: &Value) -> Result<Head> {
    let repository = given(node, "headRepository")?;
    let repo = if repository.is_null() { None } else { Some(text(repository, "nameWithOwner")?.to_string()) };
    Ok(Head { repo, branch: text(node, "headRefName")?.to_string(), commit: text(node, "headRefOid")?.to_string() })
}

/// Fails while the conversation has to stay open. Returns when a person wrote the last remark that a push has to follow.
fn last_remark_of_a_person(comments: &[Comment], response: Response) -> Result<Option<i64>> {
    let published: Vec<(Writer, i64)> =
        comments.iter().filter_map(|comment| comment.published_at.map(|at| (comment.writer, at))).collect();
    let Some(&(starter, started_at)) = published.first() else {
        bail!("this conversation is not published yet, so there is nothing to resolve");
    };
    // Whoever starts it makes a remark, also the user, whose account the agents write with.
    let last_remark = published.iter().rposition(|(writer, _)| *writer != Writer::Own).unwrap_or(0);
    if last_remark + 1 == published.len() {
        if published.iter().skip(1).any(|(writer, _)| *writer == Writer::Own) {
            bail!("somebody has written after your last reply. Read it, answer it, and then resolve the conversation");
        }
        bail!(
            "nobody has answered the remark yet. Reply with what you changed, or why you did not, and then resolve the \
             conversation"
        );
    }
    let person = published.iter().rfind(|(writer, _)| *writer == Writer::Person).map(|(_, at)| *at);
    let remark = person.or((starter == Writer::Own).then_some(started_at));
    if remark.is_some() && response == Response::Declined {
        bail!(
            "a person takes part in this conversation, and you did not do what they asked for. Leave it to the one who \
             wrote it, or to the user"
        );
    }
    Ok(remark)
}

impl Gh {
    /// GitHub has no way from a comment to its conversation, so this looks through all of them.
    async fn find_conversation(&self, link: &CommentLink) -> Result<(Conversation, Head)> {
        const COMMENTS: &str =
            "pageInfo{hasNextPage endCursor} nodes{databaseId publishedAt viewerDidAuthor author{__typename}}";
        let CommentLink { pull, id } = link;
        let (owner, name) = pull.repo.split_once('/').context("a repository without an owner")?;
        let number = pull.number.to_string();
        let query = format!(
            "query($owner:String!,$name:String!,$number:Int!,$after:String){{repository(owner:$owner,name:$name)\
             {{pullRequest(number:$number){{state headRefOid headRefName headRepository{{nameWithOwner}} \
             reviewThreads(first:50,after:$after){{pageInfo{{hasNextPage endCursor}} \
             nodes{{id isResolved comments(first:100){{{COMMENTS}}}}}}}}}}}}}"
        );
        let rest = format!(
            "query($id:ID!,$after:String){{node(id:$id){{... on PullRequestReviewThread\
             {{comments(first:100,after:$after){{{COMMENTS}}}}}}}}}"
        );
        let mut after: Option<String> = None;
        loop {
            let mut variables = vec![("owner", owner), ("name", name), ("number", number.as_str())];
            variables.extend(after.as_deref().map(|after| ("after", after)));
            let data = self.graphql(&query, &variables).await?;
            let node = &data["repository"]["pullRequest"];
            if node.is_null() {
                bail!("GitHub did not return {pull}");
            }
            if text(node, "state")? != "OPEN" {
                bail!("{pull} is not open any more, so its conversations stay as they are");
            }
            after = page(&node["reviewThreads"], "hasNextPage", "endCursor")?;
            for thread in list(&node["reviewThreads"])? {
                let thread_id = text(thread, "id")?;
                let mut all = comments(&thread["comments"])?;
                let mut more = page(&thread["comments"], "hasNextPage", "endCursor")?;
                while let Some(cursor) = more {
                    let data = self.graphql(&rest, &[("id", thread_id), ("after", &cursor)]).await?;
                    all.extend(comments(&data["node"]["comments"])?);
                    more = page(&data["node"]["comments"], "hasNextPage", "endCursor")?;
                }
                if all.iter().any(|comment| comment.id == *id) {
                    let is_resolved =
                        thread["isResolved"].as_bool().context("GitHub did not say whether it is resolved")?;
                    let conversation = Conversation { id: thread_id.to_string(), is_resolved, comments: all };
                    return Ok((conversation, head(node)?));
                }
            }
            if after.is_none() {
                bail!(
                    "{pull} has no conversation with the comment {id}. Take the link of a comment on a line of its changes"
                );
            }
        }
    }

    /// When the head reached GitHub. The times of the commit itself say only when it was made.
    async fn pushed_at(&self, head: &Head) -> Result<i64> {
        let repo = head.repo.as_deref().context("the repository of its branch is gone")?;
        let reference = format!("refs/heads/{}", head.branch);
        let url =
            Url::parse_with_params("https://api.github.com/", [("ref", reference.as_str()), ("per_page", "100")])?;
        let path = format!("repos/{repo}/activity?{}", url.query().unwrap_or_default());
        let answer: Value = serde_json::from_slice(&self.run(&["api", &path]).await?)?;
        let is_push = |entry: &&Value| {
            entry["after"] == head.commit.as_str()
                && matches!(entry["activity_type"].as_str(), Some("push" | "force_push" | "branch_creation"))
        };
        // The newest comes first.
        let push = answer.as_array().context("GitHub left out the list of pushes")?.iter().find(is_push);
        parse_time(text(push.with_context(|| format!("GitHub lists no push of {}", head.commit))?, "timestamp")?)
    }
}

/// Returns whether it was resolved already. Whether a remark is really fixed is up to the agent, because nothing here
/// can tell.
pub async fn resolve(github: &Gh, link: &CommentLink, response: Response) -> Result<bool> {
    let pull = &link.pull;
    let (conversation, head) = github.find_conversation(link).await?;
    if conversation.is_resolved {
        return Ok(true);
    }
    if let Some(remark) = last_remark_of_a_person(&conversation.comments, response)? {
        let pushed = github.pushed_at(&head).await.with_context(|| {
            format!(
                "could not tell when the head of {pull} was pushed, so the conversation stays open. Try again in a \
                 minute. If that does not help, leave it to the one who wrote it, or to the user"
            )
        })?;
        // GitHub counts whole seconds, so the same one does not tell what came first.
        if pushed <= remark {
            bail!(
                "{pull} has no push after the last remark of a person in this conversation. Push the change, say so in \
                 a reply, and then resolve it. If nothing has to change, leave it to the one who wrote it"
            );
        }
    }
    if !github.can_write {
        bail!("a trial run does not write to GitHub");
    }
    const RESOLVE: &str = "mutation($thread:ID!){resolveReviewThread(input:{threadId:$thread}){thread{isResolved}}}";
    let answer = github.graphql(RESOLVE, &[("thread", &conversation.id)]).await;
    let is_resolved = answer.map(|data| data["resolveReviewThread"]["thread"]["isResolved"] == true);
    let unclear = "GitHub did not confirm that the conversation is resolved. Run the same command again. It does no harm \
        if the conversation is resolved by now";
    if !is_resolved.context(unclear)? {
        bail!("{unclear}");
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::feedback::tests::{calls, fake_gh};

    const LINK: &str = "https://github.com/acme/app/pull/1#discussion_r5000000001";
    const TARGET: u64 = 5_000_000_001;
    /// Before the remarks, between them and the push, and the push.
    const EARLY: &str = "2026-12-22T09:00:00Z";
    const REMARK: &str = "2026-12-22T10:00:00Z";
    const PUSH: &str = "2026-12-22T11:00:00Z";
    const REPLY: &str = "2026-12-22T12:00:00Z";

    const BY_QUERY: &str = r#"case "$*" in
*resolveReviewThread*) cat $D/resolved ;;
*'on PullRequestReviewThread{'*) cat $D/more_comments ;;
*/activity*) cat $D/activity ;;
*after=T1*) cat $D/second ;;
*) cat $D/first ;;
esac"#;

    fn comment(id: u64, writer: &str, at: &str) -> Value {
        let author = match writer {
            "ghost" => Value::Null,
            "bot" => json!({ "__typename": "Bot" }),
            "new kind" => json!({ "__typename": "Robot" }),
            _ => json!({ "__typename": "User" }),
        };
        json!({ "databaseId": id, "publishedAt": at, "viewerDidAuthor": writer == "owner", "author": author })
    }

    fn connection(nodes: Vec<Value>, more: Option<&str>) -> Value {
        json!({ "pageInfo": { "hasNextPage": more.is_some(), "endCursor": more }, "nodes": nodes })
    }

    fn thread(comments: Value) -> Value {
        json!({ "id": "THREAD", "isResolved": false, "comments": comments })
    }

    fn threads(nodes: Vec<Value>, more: Option<&str>) -> Value {
        json!({ "data": { "repository": { "pullRequest": {
            "state": "OPEN", "headRefOid": "new", "headRefName": "feature/a#b&c",
            "headRepository": { "nameWithOwner": "fork/app" }, "reviewThreads": connection(nodes, more),
        } } } })
    }

    fn activity(kind: &str, after: &str, at: &str) -> Value {
        json!({ "activity_type": kind, "after": after, "timestamp": at })
    }

    fn pushed(at: &str) -> Value {
        json!([activity("push", "new", at)])
    }

    fn done() -> Value {
        json!({ "data": { "resolveReviewThread": { "thread": { "isResolved": true } } } })
    }

    /// The first comment is the one that the link names.
    fn talk(writers: &[&str]) -> Value {
        let at = |index: usize| if index + 1 == writers.len() { REPLY } else { REMARK };
        let nodes = writers.iter().enumerate().map(|(index, writer)| comment(TARGET + index as u64, writer, at(index)));
        threads(vec![thread(connection(nodes.collect(), None))], None)
    }

    async fn run_with(can_write: bool, response: Response, answers: &[(&str, Value)]) -> (Result<bool>, Vec<String>) {
        let (directory, mut gh) = fake_gh(BY_QUERY, answers);
        gh.can_write = can_write;
        (resolve(&gh, &LINK.parse().unwrap(), response).await, calls(&directory))
    }

    fn has_written(calls: &[String]) -> bool {
        calls.iter().any(|call| call.contains("mutation"))
    }

    /// Resolves it with a push at that time. Checks that a refusal writes nothing.
    async fn outcome(first: Value, response: Response, activity: Value) -> Result<bool, String> {
        let answers = [("first", first), ("activity", activity), ("resolved", done())];
        let (result, calls) = run_with(true, response, &answers).await;
        assert_eq!(has_written(&calls), matches!(result, Ok(false)), "{calls:?}");
        result.map_err(|error| format!("{error:#}"))
    }

    async fn refusal(first: Value, response: Response, activity: Value) -> String {
        outcome(first, response, activity).await.unwrap_err()
    }

    #[test]
    fn links_name_a_comment_on_a_line() {
        for link in [
            LINK,
            "https://github.com/acme/app/pull/1/files#r5000000001",
            "https://github.com/acme/app/pull/1/changes#r5000000001",
            "https://github.com/acme/app/pull/1/files?w=1#r5000000001",
        ] {
            let expected = CommentLink { pull: "acme/app#1".parse().unwrap(), id: TARGET };
            assert_eq!(link.parse::<CommentLink>().unwrap(), expected, "{link}");
        }
        for link in [
            "https://github.com/acme/app/pull/1",
            "https://github.com/acme/app/pull/1#issuecomment-5",
            "https://github.com/acme/app/pull/1#pullrequestreview-5",
            "https://github.com/acme/app/pull/1#discussion_r",
            "https://github.com/acme/app/pull/1#discussion_r+5",
            "https://github.com/acme/app/pull/x#discussion_r5",
            "https://github.com/acme/app/issues/1#discussion_r5",
            "https://github.com/acme/app/pull/1/commits#r5",
            "https://github.example.com/acme/app/pull/1#discussion_r5",
            "https://github.com.example.com/acme/app/pull/1#discussion_r5",
            "http://github.com/acme/app/pull/1#discussion_r5",
            "acme/app#1",
        ] {
            let error = link.parse::<CommentLink>().unwrap_err().to_string();
            assert!(error.contains("#discussion_r123"), "{link}: {error}");
        }
    }

    #[tokio::test]
    async fn answered_bot_is_resolved_whether_fixed_or_declined() {
        for response in [Response::Fixed, Response::Declined] {
            let answers = [("first", talk(&["bot", "owner"])), ("resolved", done())];
            let (result, calls) = run_with(true, response, &answers).await;
            assert!(!result.unwrap());
            // Nobody asks when the last push was.
            assert_eq!(calls.len(), 2, "{calls:?}");
            assert!(calls[1].contains("mutation") && calls[1].contains("thread=THREAD"), "{}", calls[1]);
        }
    }

    #[tokio::test]
    async fn person_is_resolved_only_when_fixed() {
        for writers in [&["person", "owner"][..], &["bot", "person", "owner"], &["person", "bot", "owner"]] {
            assert_eq!(outcome(talk(writers), Response::Fixed, pushed(PUSH)).await, Ok(false), "{writers:?}");
            let error = refusal(talk(writers), Response::Declined, pushed(PUSH)).await;
            assert!(error.contains("Leave it to the one who wrote it"), "{writers:?}: {error}");
        }
    }

    #[tokio::test]
    async fn unknown_writers_count_as_people() {
        for writer in ["ghost", "new kind"] {
            assert!(refusal(talk(&[writer, "owner"]), Response::Declined, pushed(PUSH)).await.contains("a person"));
            assert_eq!(outcome(talk(&[writer, "owner"]), Response::Fixed, pushed(PUSH)).await, Ok(false));
        }
    }

    #[tokio::test]
    async fn last_word_of_the_others_needs_a_reply() {
        for writers in [&["bot"][..], &["person"], &["person", "bot"], &["owner"], &["owner", "bot"]] {
            let error = refusal(talk(writers), Response::Fixed, pushed(PUSH)).await;
            assert!(error.contains("nobody has answered"), "{writers:?}: {error}");
        }
        for writers in [&["bot", "owner", "bot"][..], &["person", "owner", "person"], &["owner", "owner", "person"]] {
            let error = refusal(talk(writers), Response::Fixed, pushed(PUSH)).await;
            assert!(error.contains("after your last reply") && error.contains("Read"), "{writers:?}: {error}");
        }
    }

    #[tokio::test]
    async fn conversation_that_the_user_started_is_one_of_a_person() {
        let error = refusal(talk(&["owner", "owner"]), Response::Declined, pushed(PUSH)).await;
        assert!(error.contains("a person"), "{error}");
        assert_eq!(outcome(talk(&["owner", "owner"]), Response::Fixed, pushed(PUSH)).await, Ok(false));
        assert_eq!(outcome(talk(&["owner", "bot", "owner"]), Response::Fixed, pushed(PUSH)).await, Ok(false));
        let error = refusal(talk(&["owner", "owner"]), Response::Fixed, pushed(EARLY)).await;
        assert!(error.contains("no push after"), "{error}");
    }

    #[tokio::test]
    async fn push_has_to_come_after_the_last_remark_of_a_person() {
        // Whole seconds do not tell what came first.
        for at in [EARLY, REMARK] {
            let error = refusal(talk(&["person", "owner"]), Response::Fixed, pushed(at)).await;
            assert!(error.contains("no push after") && error.contains("Push"), "{at}: {error}");
        }
        let two_people = |second: &str| {
            let comments = vec![
                comment(TARGET, "person", EARLY),
                comment(2, "person", second),
                comment(3, "bot", REPLY),
                comment(4, "owner", REPLY),
            ];
            threads(vec![thread(connection(comments, None))], None)
        };
        assert_eq!(outcome(two_people(REMARK), Response::Fixed, pushed(PUSH)).await, Ok(false));
        assert!(refusal(two_people(REPLY), Response::Fixed, pushed(PUSH)).await.contains("no push after"));
    }

    #[tokio::test]
    async fn only_what_brought_the_head_counts_as_its_push() {
        for kind in ["push", "force_push", "branch_creation"] {
            let list = json!([activity(kind, "new", PUSH), activity("push", "old", EARLY)]);
            assert_eq!(outcome(talk(&["person", "owner"]), Response::Fixed, list).await, Ok(false), "{kind}");
        }
        for list in [
            json!([]),
            json!([activity("push", "old", PUSH)]),
            json!([activity("pr_merge", "new", PUSH)]),
            json!([activity("branch_deletion", "new", PUSH)]),
            json!([{ "activity_type": "push", "after": "new" }]),
            json!({ "message": "Not Found" }),
        ] {
            let error = refusal(talk(&["person", "owner"]), Response::Fixed, list.clone()).await;
            assert!(error.contains("when the head of acme/app#1 was pushed"), "{list}: {error}");
        }
    }

    #[tokio::test]
    async fn pushes_are_read_where_the_branch_is() {
        let answers = [("first", talk(&["person", "owner"])), ("activity", pushed(PUSH)), ("resolved", done())];
        let (result, calls) = run_with(true, Response::Fixed, &answers).await;
        assert!(!result.unwrap());
        assert_eq!(calls[1], "api repos/fork/app/activity?ref=refs%2Fheads%2Ffeature%2Fa%23b%26c&per_page=100");
        let mut without_fork = talk(&["person", "owner"]);
        without_fork["data"]["repository"]["pullRequest"]["headRepository"] = Value::Null;
        let error = refusal(without_fork, Response::Fixed, pushed(PUSH)).await;
        assert!(error.contains("is gone"), "{error}");
        // The list of pushes cannot be read.
        let (result, calls) = run_with(true, Response::Fixed, &[("first", talk(&["person", "owner"]))]).await;
        assert!(result.is_err() && !has_written(&calls));
    }

    #[tokio::test]
    async fn resolved_conversation_is_left_alone() {
        let mut resolved = talk(&["person"]);
        resolved["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"][0]["isResolved"] = json!(true);
        for can_write in [true, false] {
            let (result, calls) = run_with(can_write, Response::Declined, &[("first", resolved.clone())]).await;
            assert!(result.unwrap());
            assert_eq!(calls.len(), 1, "{calls:?}");
        }
    }

    #[tokio::test]
    async fn closed_pull_is_refused() {
        for state in ["CLOSED", "MERGED"] {
            let mut closed = talk(&["bot", "owner"]);
            closed["data"]["repository"]["pullRequest"]["state"] = json!(state);
            assert!(refusal(closed, Response::Fixed, pushed(PUSH)).await.contains("not open"));
        }
    }

    #[tokio::test]
    async fn unpublished_comments_say_nothing() {
        let draft = |id: u64, writer: &str| {
            let mut draft = comment(id, writer, REPLY);
            draft["publishedAt"] = Value::Null;
            draft
        };
        let with =
            |second: Value| threads(vec![thread(connection(vec![comment(TARGET, "bot", REMARK), second], None))], None);
        let error = refusal(with(draft(2, "owner")), Response::Fixed, pushed(PUSH)).await;
        assert!(error.contains("nobody has answered"), "{error}");
        let mut answered = talk(&["bot", "owner"]);
        let nodes =
            &mut answered["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"][0]["comments"]["nodes"];
        nodes.as_array_mut().unwrap().push(draft(3, "person"));
        assert_eq!(outcome(answered, Response::Declined, pushed(PUSH)).await, Ok(false));
        let only_draft = threads(vec![thread(connection(vec![draft(TARGET, "owner")], None))], None);
        assert!(refusal(only_draft, Response::Fixed, pushed(PUSH)).await.contains("published"));
    }

    #[tokio::test]
    async fn comment_in_the_middle_leads_to_its_conversation() {
        let other = json!({ "id": "OTHER", "isResolved": false,
            "comments": connection(vec![comment(7, "bot", REMARK), comment(8, "owner", REPLY)], None) });
        let comments = vec![comment(1, "bot", EARLY), comment(TARGET, "bot", REMARK), comment(3, "owner", REPLY)];
        let first = threads(vec![other, thread(connection(comments, None))], None);
        let (result, calls) = run_with(true, Response::Fixed, &[("first", first), ("resolved", done())]).await;
        assert!(!result.unwrap());
        assert!(calls[1].contains("thread=THREAD"), "{}", calls[1]);
    }

    #[tokio::test]
    async fn conversation_on_a_later_page_is_found() {
        let other = thread(connection(vec![comment(7, "bot", REMARK)], None));
        let answers = |second: Value| {
            [("first", threads(vec![other.clone()], Some("T1"))), ("second", second), ("resolved", done())]
        };
        let (result, calls) = run_with(true, Response::Fixed, &answers(talk(&["bot", "owner"]))).await;
        assert!(!result.unwrap());
        assert!(!calls[0].contains("after=") && calls[1].contains("after=T1"), "{calls:?}");
        let missing = threads(vec![other.clone()], None);
        let (result, calls) = run_with(true, Response::Fixed, &answers(missing)).await;
        assert!(result.unwrap_err().to_string().contains("no conversation") && !has_written(&calls));
    }

    /// The first page of a long conversation neither has its last comment nor every number.
    #[tokio::test]
    async fn long_conversation_is_read_to_its_end() {
        let more = |nodes: Vec<Value>| json!({ "data": { "node": { "comments": connection(nodes, None) } } });
        let run = async |start: Vec<Value>, rest: Vec<Value>| {
            let first = threads(vec![thread(connection(start, Some("C1")))], None);
            let answers = [("first", first), ("more_comments", more(rest)), ("resolved", done())];
            run_with(true, Response::Declined, &answers).await
        };
        let start = || vec![comment(TARGET, "bot", REMARK), comment(2, "owner", REMARK)];
        let (result, calls) = run(start(), vec![comment(3, "bot", REPLY)]).await;
        assert!(result.unwrap_err().to_string().contains("after your last reply") && !has_written(&calls));
        assert!(calls[1].contains("id=THREAD") && calls[1].contains("after=C1"), "{}", calls[1]);
        let (result, _) = run(start(), vec![comment(3, "person", REMARK), comment(4, "owner", REPLY)]).await;
        assert!(result.unwrap_err().to_string().contains("a person"));
        let (result, _) =
            run(vec![comment(1, "bot", REMARK)], vec![comment(TARGET, "bot", REMARK), comment(3, "owner", REPLY)])
                .await;
        assert!(!result.unwrap());
    }

    #[tokio::test]
    async fn missing_part_is_no_answer() {
        const PULL: &str = "/data/repository/pullRequest";
        for (place, key) in [
            ("", "state"),
            ("", "headRefOid"),
            ("", "headRefName"),
            ("", "headRepository"),
            ("", "reviewThreads"),
            ("/reviewThreads", "pageInfo"),
            ("/reviewThreads", "nodes"),
            ("/reviewThreads/nodes/0", "id"),
            ("/reviewThreads/nodes/0", "isResolved"),
            ("/reviewThreads/nodes/0", "comments"),
            ("/reviewThreads/nodes/0/comments", "pageInfo"),
            ("/reviewThreads/nodes/0/comments/nodes/0", "databaseId"),
            ("/reviewThreads/nodes/0/comments/nodes/0", "publishedAt"),
            ("/reviewThreads/nodes/0/comments/nodes/0", "viewerDidAuthor"),
            ("/reviewThreads/nodes/0/comments/nodes/0", "author"),
            ("/reviewThreads/nodes/0/comments/nodes/0/author", "__typename"),
        ] {
            let mut first = talk(&["person", "owner"]);
            let node = first.pointer_mut(&format!("{PULL}{place}")).unwrap();
            node.as_object_mut().unwrap().remove(key).unwrap();
            let error = refusal(first, Response::Fixed, pushed(PUSH)).await;
            assert!(error.contains("GitHub"), "{place} {key}: {error}");
        }
        let mut partly = talk(&["bot", "owner"]);
        partly["errors"] = json!([{ "message": "timeout" }]);
        refusal(partly, Response::Fixed, pushed(PUSH)).await;
        let mut hole = talk(&["bot", "owner"]);
        *hole.pointer_mut(&format!("{PULL}/reviewThreads/nodes/0/comments/nodes/0")).unwrap() = Value::Null;
        refusal(hole, Response::Fixed, pushed(PUSH)).await;
        refusal(json!({ "data": { "repository": null } }), Response::Fixed, pushed(PUSH)).await;
        // The rest of a long conversation cannot be read.
        let long = threads(vec![thread(connection(vec![comment(TARGET, "bot", REMARK)], Some("C1")))], None);
        refusal(long, Response::Fixed, pushed(PUSH)).await;
    }

    #[tokio::test]
    async fn trial_does_not_write() {
        let answers = [("first", talk(&["bot", "owner"])), ("resolved", done())];
        let (result, calls) = run_with(false, Response::Fixed, &answers).await;
        assert!(result.unwrap_err().to_string().contains("trial run") && !has_written(&calls));
    }

    #[tokio::test]
    async fn unclear_write_may_be_repeated() {
        let mut still_open = done();
        still_open["data"]["resolveReviewThread"]["thread"]["isResolved"] = json!(false);
        for resolved in [Some(still_open), Some(json!({ "data": {} })), None] {
            let mut answers = vec![("first", talk(&["bot", "owner"]))];
            answers.extend(resolved.map(|resolved| ("resolved", resolved)));
            let (result, _) = run_with(true, Response::Fixed, &answers).await;
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains("Run the same command again"), "{error}");
        }
    }
}
