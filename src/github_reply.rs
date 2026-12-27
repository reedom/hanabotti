//! Answers to people on GitHub that the user has approved. No new ones come, but some may still wait.
use reqwest::Url;
use serde_json::Value;

use crate::github::Gh;
use crate::outbox::{Approved, PostError, Sent};

/// Agents write on GitHub themselves, so that nobody has to approve it.
pub const WRITE_YOURSELF: &str = "GitHub needs no approval, so do not ask for it. Write there with gh, and pass the text in a quoted heredoc. \
    A comment on a pull request: gh pr comment NUMBER -R OWNER/NAME --body-file - \
    (on an issue: gh issue comment NUMBER -R OWNER/NAME --body-file -). \
    A reply to a comment on a line: gh api repos/OWNER/NAME/pulls/NUMBER/comments/ID/replies -F body=@- \
    (ID is the first comment of the thread. Take the number after discussion_r, and if \
    gh api repos/OWNER/NAME/pulls/comments/ID --jq .in_reply_to_id prints another, take that one)";

pub fn is_github(to: &str) -> bool {
    let address = if to.contains("://") { to.to_string() } else { format!("https://{to}") };
    let url = Url::parse(&address).ok();
    url.as_ref().and_then(Url::host_str).is_some_and(|host| host == "github.com" || host.ends_with(".github.com"))
}

/// Posts as the user, and never tries again.
pub async fn post(github: &Gh, approved: &Approved) -> Result<Sent, PostError> {
    if !github.can_write {
        return Err(PostError::NotSent("a trial run does not write to GitHub".to_string()));
    }
    let Some((repo, number)) = approved.channel.split_once('#') else {
        return Err(PostError::NotSent("the draft names no pull request".to_string()));
    };
    let path = match &approved.thread_ts {
        Some(comment) => format!("repos/{repo}/pulls/{number}/comments/{comment}/replies"),
        None => format!("repos/{repo}/issues/{number}/comments"),
    };
    let body = format!("body={}", approved.text);
    let answer = github.run(&["api", "-X", "POST", &path, "-f", &body]).await.map_err(|error| {
        let reason = format!("{error:#}");
        // `gh` ends its message with the status, as in "Not Found (HTTP 404)".
        let is_unsent = ["(HTTP 4", "gh auth login", "error connecting to"].iter().any(|part| reason.contains(part))
            || reason.starts_with("run gh:");
        if is_unsent { PostError::NotSent(reason) } else { PostError::Unknown(reason) }
    })?;
    let answer: Value = serde_json::from_slice(&answer).map_err(|error| PostError::Unknown(error.to_string()))?;
    match (answer["id"].as_u64(), answer["html_url"].as_str()) {
        (Some(id), Some(link)) => Ok(Sent { ts: id.to_string(), link: link.to_string() }),
        _ => Err(PostError::Unknown("unexpected answer".to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbox::Service;
    use crate::rex::tests::write_program;

    /// Runs `script` as `gh`, which finds its arguments in "$*". Returns what it was called with.
    async fn with_gh<T>(script: &str, can_write: bool, run: impl AsyncFnOnce(&Gh) -> T) -> (T, String) {
        let directory = tempfile::tempdir().unwrap();
        let (path, calls) = (directory.path().join("gh"), directory.path().join("calls"));
        write_program(&path, &format!("#!/bin/sh\necho \"$*\" >> '{}'\n{script}\n", calls.display()));
        let result = run(&Gh { path, can_write }).await;
        (result, std::fs::read_to_string(calls).unwrap_or_default())
    }

    #[tokio::test]
    async fn reply_that_never_left_is_not_sent() {
        for answer in [
            "echo 'error connecting to api.github.com' >&2; exit 1",
            "echo 'To get started, please run:  gh auth login' >&2; exit 4",
        ] {
            let (sent, _) = with_gh(answer, true, async |github| post(github, &approved(None)).await).await;
            assert!(matches!(sent, Err(PostError::NotSent(_))), "{sent:?}");
        }
        let nowhere = Gh { path: "/nowhere/gh".into(), can_write: true };
        assert!(matches!(post(&nowhere, &approved(None)).await, Err(PostError::NotSent(_))));
    }

    fn approved(thread: Option<&str>) -> Approved {
        Approved {
            is_unapproved: false,
            question: 1,
            service: Service::Github,
            channel: "acme/app#7".into(),
            thread_ts: thread.map(str::to_string),
            text: "@hanako because".into(),
            ticket: None,
        }
    }

    #[tokio::test]
    async fn reply_goes_to_the_thread_or_below_the_pull_request() {
        const DONE: &str = r#"echo '{"id":12,"html_url":"https://github.com/acme/app/pull/7#issuecomment-12"}'"#;
        for (thread, path) in
            [(Some("4"), "repos/acme/app/pulls/7/comments/4/replies"), (None, "repos/acme/app/issues/7/comments")]
        {
            let (sent, calls) = with_gh(DONE, true, async |github| post(github, &approved(thread)).await).await;
            assert_eq!(sent.unwrap().ts, "12");
            assert_eq!(calls, format!("api -X POST {path} -f body=@hanako because\n"));
        }
    }

    #[tokio::test]
    async fn failure_tells_whether_the_reply_may_have_arrived() {
        let fail = async |script: &str| {
            with_gh(script, true, async |github| post(github, &approved(None)).await).await.0.unwrap_err()
        };
        assert!(matches!(fail("echo 'gh: Not Found (HTTP 404)' >&2; exit 1").await, PostError::NotSent(_)));
        assert!(matches!(fail("echo 'gh: Bad Gateway (HTTP 502)' >&2; exit 1").await, PostError::Unknown(_)));
        assert!(matches!(fail("echo 'timed out' >&2; exit 1").await, PostError::Unknown(_)));
        assert!(matches!(fail("echo '{}'").await, PostError::Unknown(_)));
    }

    #[tokio::test]
    async fn trial_does_not_write() {
        let (sent, calls) = with_gh("exit 0", false, async |github| post(github, &approved(None)).await).await;
        assert!(matches!(sent, Err(PostError::NotSent(_))) && calls.is_empty());
    }
}
