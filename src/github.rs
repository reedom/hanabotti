//! Reads the state of pull requests through the `gh` command, which holds the credentials.
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tokio::process::Command;

use crate::ledger::{Check, CheckState, PullKey, PullState, PullStatus, Unlisted};
use crate::without_ci::{self, Grounds};

const TIMEOUT: Duration = Duration::from_secs(20);
const CONTEXTS: &str = "pageInfo{hasNextPage endCursor} nodes{__typename \
    ... on CheckRun{databaseId name status conclusion detailsUrl checkSuite{workflowRun{event workflow{name}}}} \
    ... on StatusContext{context state targetUrl createdAt}}";

pub trait PullSource {
    /// Pull requests that cannot be read are left out.
    fn status(&self, pulls: &[PullKey]) -> impl Future<Output = Result<Vec<(PullKey, PullStatus)>>> + Send;
}

pub trait Merging {
    /// Merges this commit and no other.
    fn merge(&self, pull: &PullKey, head: &str, method: &str) -> impl Future<Output = Result<()>> + Send;
    /// What decides about a merge without checks.
    fn grounds(&self, repo: &str, head: &str) -> impl Future<Output = Result<Grounds>> + Send;
}

#[derive(Debug, Clone)]
pub struct Gh {
    pub path: PathBuf,
    /// False in a trial run, which must not change anything on GitHub.
    pub can_write: bool,
}

impl Merging for Gh {
    /// The request names the commit, never waits for checks, and never uses the rights of an administrator.
    async fn merge(&self, pull: &PullKey, head: &str, method: &str) -> Result<()> {
        if !self.can_write {
            bail!("a trial run does not merge");
        }
        let path = format!("repos/{}/pulls/{}/merge", pull.repo, pull.number);
        let (head, method) = (format!("sha={head}"), format!("merge_method={method}"));
        self.run(&["api", "-X", "PUT", &path, "-f", &head, "-f", &method]).await?;
        Ok(())
    }

    async fn grounds(&self, repo: &str, head: &str) -> Result<Grounds> {
        let (owner, name) = repo.split_once('/').context("a repository without an owner")?;
        let query = format!("query={}", without_ci::QUERY);
        let place = format!("place={head}:.github/workflows");
        let (owner, name, head) = (format!("owner={owner}"), format!("name={name}"), format!("head={head}"));
        // `gh` fails when a part of the answer has errors.
        let variables =
            [&query, &owner, &name, &head, &place].into_iter().flat_map(|variable| ["-f", variable.as_str()]);
        let arguments: Vec<&str> = ["api", "graphql"].into_iter().chain(variables).collect();
        let answer = self.run(&arguments).await?;
        let answer: Value = serde_json::from_slice(&answer)?;
        without_ci::read(&answer["data"]["repository"])
    }
}

impl PullSource for Gh {
    async fn status(&self, pulls: &[PullKey]) -> Result<Vec<(PullKey, PullStatus)>> {
        let targets: Vec<(&PullKey, Option<String>)> = pulls.iter().map(|pull| (pull, None)).collect();
        let data = self.query(&targets).await?;
        let mut read = vec![];
        for (index, pull) in pulls.iter().enumerate() {
            match self.read_pull(pull, &data[format!("p{index}")]["pullRequest"]).await {
                Ok(status) => read.push((pull.clone(), status)),
                Err(error) => eprintln!("github: could not read {pull}: {error:#}"),
            }
        }
        Ok(read)
    }
}

impl Gh {
    pub(crate) async fn run(&self, arguments: &[&str]) -> Result<Vec<u8>> {
        self.run_for(TIMEOUT, arguments).await
    }

    /// The name that the repository has now.
    pub(crate) async fn name_of(&self, repo: &str) -> Result<String> {
        let answer: Value = serde_json::from_slice(&self.run(&["api", &format!("repos/{repo}")]).await?)?;
        answer["full_name"].as_str().map(str::to_string).context("GitHub did not tell the name of the repository")
    }

    pub(crate) async fn run_for(&self, limit: Duration, arguments: &[&str]) -> Result<Vec<u8>> {
        let output = Command::new(&self.path).args(arguments).stdin(Stdio::null()).kill_on_drop(true).output();
        let output = tokio::time::timeout(limit, output).await.context("gh took too long")?.context("run gh")?;
        if !output.status.success() {
            bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(output.stdout)
    }

    async fn read_pull(&self, pull: &PullKey, node: &Value) -> Result<PullStatus> {
        if node.is_null() {
            bail!("GitHub did not return it");
        }
        let mut status = pull_status(node)?;
        let mut cursor = next_cursor(node);
        while let Some(after) = cursor {
            let page = self.query(&[(pull, Some(after))]).await?;
            let node = &page["p0"]["pullRequest"];
            // A push between two pages mixes the checks of two commits. The next poll reads them again.
            if node["headRefOid"].as_str() != Some(&status.head) || contexts(node).is_null() {
                bail!("a page of its checks is missing, or belongs to another commit");
            }
            status.checks.extend(checks(node));
            cursor = next_cursor(node);
        }
        status.checks = latest(status.checks);
        Ok(status)
    }

    /// A pull request whose answer has an error is null, because the missing part looks like "no checks".
    async fn query(&self, targets: &[(&PullKey, Option<String>)]) -> Result<Value> {
        let mut declarations = vec![];
        let mut fields = String::new();
        let mut command = Command::new(&self.path);
        command.args(["api", "graphql"]);
        for (index, (pull, after)) in targets.iter().enumerate() {
            let (owner, name) = pull.repo.split_once('/').context("a repository without an owner")?;
            declarations.push(format!("$o{index}:String! $n{index}:String! $i{index}:Int! $a{index}:String"));
            fields.push_str(&format!(
                "p{index}:repository(owner:$o{index},name:$n{index}){{pullRequest(number:$i{index}){{\
                 title state updatedAt mergeable headRefOid reviewDecision isDraft mergeStateStatus viewerDidAuthor createdAt baseRefName \
                 baseRepository{{nameWithOwner mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed \
                 defaultBranchRef{{name}}}} stack{{__typename}} mergeCommit{{oid}} \
                 files(first:100){{pageInfo{{hasNextPage}} nodes{{path changeType}}}} commits(last:1){{nodes{{commit{{\
                 statusCheckRollup{{contexts(first:100,after:$a{index}){{{CONTEXTS}}}}}}}}}}}}}}}\n"
            ));
            command.args(["-f", &format!("o{index}={owner}"), "-f", &format!("n{index}={name}")]);
            command.args(["-F", &format!("i{index}={}", pull.number)]);
            if let Some(after) = after {
                command.args(["-f", &format!("a{index}={after}")]);
            }
        }
        command.args(["-f", &format!("query=query({}){{{fields}}}", declarations.join(" "))]);
        let output = command.stdin(Stdio::null()).kill_on_drop(true).output();
        let output = tokio::time::timeout(TIMEOUT, output).await.context("gh took too long")?.context("run gh")?;
        // `gh` fails when a part of the answer has errors, and still prints the rest.
        let mut answer: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
        let errors = answer["errors"].take();
        if !answer["data"].is_object() {
            bail!("gh failed: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        for error in errors.as_array().into_iter().flatten() {
            let Some(alias) = error["path"][0].as_str() else {
                bail!("GitHub answered with an error: {}", error["message"]);
            };
            answer["data"][alias] = Value::Null;
        }
        Ok(answer["data"].take())
    }
}

fn contexts(node: &Value) -> &Value {
    &node["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]
}

fn next_cursor(node: &Value) -> Option<String> {
    let page = &contexts(node)["pageInfo"];
    if page["hasNextPage"] == true { page["endCursor"].as_str().map(str::to_string) } else { None }
}

fn pull_status(node: &Value) -> Result<PullStatus> {
    let state = match node["state"].as_str() {
        Some("OPEN") => PullState::Open,
        Some("MERGED") => PullState::Merged,
        Some("CLOSED") => PullState::Closed,
        other => bail!("unknown pull request state {other:?}"),
    };
    let paths = paths(&node["files"]);
    Ok(PullStatus {
        title: node["title"].as_str().unwrap_or_default().to_string(),
        state,
        updated_at: node["updatedAt"].as_str().unwrap_or_default().to_string(),
        head: node["headRefOid"].as_str().context("no head commit")?.to_string(),
        is_conflicting: match node["mergeable"].as_str() {
            Some("CONFLICTING") => Some(true),
            Some("MERGEABLE") => Some(false),
            _ => None,
        },
        review: node["reviewDecision"].as_str().map(str::to_string),
        checks: checks(node),
        is_draft: node["isDraft"] == true,
        merge_state: node["mergeStateStatus"].as_str().unwrap_or_default().to_string(),
        is_default_base: node["baseRefName"].is_string()
            && node["baseRefName"] == node["baseRepository"]["defaultBranchRef"]["name"],
        is_stacked: !node["stack"].is_null(),
        is_own: node["viewerDidAuthor"] == true,
        created_at: node["createdAt"].as_str().unwrap_or_default().to_string(),
        repo: node["baseRepository"]["nameWithOwner"].as_str().unwrap_or_default().to_string(),
        merge_method: merge_method(&node["baseRepository"]),
        merge_commit: node["mergeCommit"]["oid"].as_str().map(str::to_string),
        unlisted: paths.as_ref().err().copied().flatten(),
        paths: paths.ok(),
    })
}

fn merge_method(repository: &Value) -> Option<String> {
    let methods = [("merge", "mergeCommitAllowed"), ("squash", "squashMergeAllowed"), ("rebase", "rebaseMergeAllowed")];
    methods.into_iter().find(|(_, allowed)| repository[allowed] == true).map(|(method, _)| method.to_string())
}

/// Fails when they are not all known, with the reason if GitHub said anything. It does not say where a renamed file was
/// before.
fn paths(files: &Value) -> Result<Vec<String>, Option<Unlisted>> {
    match files["pageInfo"]["hasNextPage"].as_bool() {
        Some(true) => return Err(Some(Unlisted::TooMany)),
        Some(false) => {}
        None => return Err(None),
    }
    let path = |file: &Value| {
        if file["changeType"] == "RENAMED" {
            return Err(Some(Unlisted::Renamed));
        }
        file["path"].as_str().map(str::to_string).ok_or(None)
    };
    files["nodes"].as_array().ok_or(None)?.iter().map(path).collect()
}

fn checks(node: &Value) -> Vec<Check> {
    contexts(node)["nodes"].as_array().into_iter().flatten().filter_map(check).collect()
}

/// A job that ran again, or that a newer run replaced, is listed once per run. The later one has the larger number.
/// Statuses have no number, and GitHub lists only the latest one.
fn latest(checks: Vec<Check>) -> Vec<Check> {
    let number = |check: &Check| check.run.parse::<u64>().ok();
    let mut latest: Vec<Check> = vec![];
    for check in checks {
        let known = number(&check)
            .and_then(|_| latest.iter_mut().find(|known| known.name == check.name && number(known).is_some()));
        match known {
            Some(known) if number(&check) > number(known) => *known = check,
            Some(_) => {}
            None => latest.push(check),
        }
    }
    latest
}

/// The name of a job as GitHub shows it. Jobs of different workflows may have the same name.
fn run_name(node: &Value) -> String {
    let name = node["name"].as_str().unwrap_or_default();
    let run = &node["checkSuite"]["workflowRun"];
    let Some(workflow) = run["workflow"]["name"].as_str() else {
        return name.to_string();
    };
    match run["event"].as_str() {
        None | Some("pull_request") => format!("{workflow} / {name}"),
        Some(event) => format!("{workflow} / {name} ({event})"),
    }
}

/// Skipped and neutral checks say nothing about the commit.
fn check(node: &Value) -> Option<Check> {
    let text = |key: &str| node[key].as_str().unwrap_or_default();
    let is_run = node["__typename"] == "CheckRun";
    let (name, url, run) = if is_run {
        (run_name(node), "detailsUrl", node["databaseId"].as_u64().map(|id| id.to_string()).unwrap_or_default())
    } else {
        (text("context").to_string(), "targetUrl", text("createdAt").to_string())
    };
    let result = if !is_run {
        text("state")
    } else if text("status") == "COMPLETED" {
        text("conclusion")
    } else {
        "PENDING"
    };
    let state = match result {
        "SKIPPED" | "NEUTRAL" => return None,
        "PENDING" | "EXPECTED" => CheckState::Running,
        "SUCCESS" => CheckState::Passed,
        _ => CheckState::Failed,
    };
    Some(Check { name, state, url: text(url).to_string(), run })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::ledger::tests::pull;
    use crate::rex::tests::write_program;

    /// A `gh` that runs `script`, in a directory that holds the fixtures as "$F".
    async fn status_with(script: &str, pulls: &[PullKey]) -> Result<Vec<(PullKey, PullStatus)>> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gh");
        let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/github");
        write_program(&path, &format!("#!/bin/sh\nF='{fixtures}'\n{script}\n"));
        Gh { path, can_write: false }.status(pulls).await
    }

    fn states(status: &PullStatus) -> Vec<(&str, CheckState)> {
        status.checks.iter().map(|check| (check.name.as_str(), check.state)).collect()
    }

    #[tokio::test]
    async fn one_failure_shows_while_others_run() {
        let read = status_with("cat $F/mixed.json", &[pull(1)]).await.unwrap();
        let (key, status) = &read[0];
        assert_eq!((key, status.head.as_str(), status.review.as_deref()), (&pull(1), "aaa", Some("REVIEW_REQUIRED")));
        assert_eq!(
            states(status),
            [
                ("unit", CheckState::Passed),
                ("screen", CheckState::Failed),
                ("build", CheckState::Running),
                // Cancelled checks count as failed, and skipped ones are left out.
                ("lint", CheckState::Failed),
                ("deploy", CheckState::Running),
                ("scan", CheckState::Failed),
            ]
        );
        assert_eq!(status.checks[1].url, "https://github.com/acme/app/actions/runs/1/job/2");
    }

    #[tokio::test]
    async fn conflicting_pull_has_no_checks() {
        let read = status_with("cat $F/conflict.json", &[pull(1), pull(2)]).await.unwrap();
        assert!(read[0].1.is_conflicting == Some(true) && read[0].1.checks.is_empty());
        assert_eq!((read[1].1.state, read[1].1.is_conflicting), (PullState::Merged, None));
    }

    #[tokio::test]
    async fn fields_for_merging_are_read() {
        let read = status_with("cat $F/ready.json", &[pull(1), pull(2)]).await.unwrap();
        let ready = &read[0].1;
        assert!(ready.is_own && ready.is_default_base && !ready.is_draft && !ready.is_stacked);
        assert_eq!(
            (ready.merge_state.as_str(), ready.paths.as_deref()),
            ("CLEAN", Some(&["src/a.rs".to_string()][..]))
        );
        let other = &read[1].1;
        assert!(!other.is_own && !other.is_default_base && other.is_draft && other.is_stacked);
        // A renamed file may come from anywhere.
        assert_eq!((other.merge_commit.as_deref(), &other.paths), (Some("abc"), &None));
        assert_eq!((ready.unlisted, other.unlisted), (None, Some(Unlisted::Renamed)));
    }

    #[test]
    fn files_that_github_does_not_list_have_a_reason() {
        let files = |has_more: bool| json!({ "pageInfo": { "hasNextPage": has_more }, "nodes": [{ "path": "a" }] });
        assert_eq!(paths(&files(false)), Ok(vec!["a".to_string()]));
        assert_eq!(paths(&files(true)), Err(Some(Unlisted::TooMany)));
        assert_eq!(paths(&Value::Null), Err(None));
    }

    #[tokio::test]
    async fn checks_after_the_first_100_are_read() {
        let script = r#"case "$*" in *CURSOR*) cat $F/page2.json ;; *) cat $F/page1.json ;; esac"#;
        let read = status_with(script, &[pull(1)]).await.unwrap();
        assert_eq!(states(&read[0].1), [("first", CheckState::Passed), ("last", CheckState::Failed)]);
    }

    /// GitHub answers with the readable parts and lists the others under "errors".
    #[tokio::test]
    async fn partly_failed_answers_leave_the_pull_out() {
        for errors in [
            r#"[{"path":["p0","pullRequest","commits","nodes",0,"commit","statusCheckRollup"],"message":"timeout"}]"#,
            r#"[{"message":"timeout"}]"#,
        ] {
            let body = |rollup: &str| {
                let node = format!(
                    r#"{{"pullRequest":{{"title":"T","state":"OPEN","mergeable":"MERGEABLE","headRefOid":"eee","commits":{{"nodes":[{{"commit":{{"statusCheckRollup":{rollup}}}}}]}}}}}}"#
                );
                format!(r#"{{"data":{{"p0":{node}}},"errors":{errors}}}"#)
            };
            let first = format!("echo '{}'; exit 1", body("null"));
            assert!(status_with(&first, &[pull(1)]).await.map_or(true, |read| read.is_empty()), "{errors}");
            let second =
                format!(r#"case "$*" in *CURSOR*) echo '{}'; exit 1 ;; *) cat $F/page1.json ;; esac"#, body("null"));
            assert!(status_with(&second, &[pull(1)]).await.map_or(true, |read| read.is_empty()), "{errors}");
        }
    }

    #[tokio::test]
    async fn an_error_in_one_pull_keeps_the_others() {
        let script =
            r#"sed 's/^{"data"/{"errors":[{"path":["p0","pullRequest","reviewDecision"]}],"data"/' $F/conflict.json"#;
        let read = status_with(script, &[pull(1), pull(2)]).await.unwrap();
        assert_eq!(read.iter().map(|(pull, _)| pull.number).collect::<Vec<_>>(), [2]);
    }

    /// The jobs of two workflows may have the same name, and a job may have run more than once.
    #[tokio::test]
    async fn only_the_latest_run_of_a_job_counts() {
        let read = status_with("cat $F/runs.json", &[pull(1)]).await.unwrap();
        let checks: Vec<_> =
            read[0].1.checks.iter().map(|check| (check.name.as_str(), check.state, check.run.as_str())).collect();
        assert_eq!(
            checks,
            [
                ("CI / unit", CheckState::Passed, "12"),
                ("Nightly / unit", CheckState::Failed, "11"),
                ("CI / unit (push)", CheckState::Failed, "13"),
                ("deploy", CheckState::Failed, "2026-12-22T01:00:00Z"),
            ]
        );
    }

    #[tokio::test]
    async fn failing_gh_is_an_error() {
        let error = status_with("echo 'not logged in' >&2; exit 1", &[pull(1)]).await.unwrap_err();
        assert!(error.to_string().contains("not logged in"), "{error}");
    }

    /// `gh` exits with 1 when the answer has errors, even when it also has data.
    #[tokio::test]
    async fn missing_pull_does_not_hide_the_others() {
        let read =
            status_with("cat $F/missing.json; echo gh: not found >&2; exit 1", &[pull(1), pull(2)]).await.unwrap();
        assert_eq!(read.iter().map(|(key, _)| key.number).collect::<Vec<_>>(), [2]);
    }

    #[tokio::test]
    async fn names_are_sent_as_variables() {
        let script = r#"case "$*" in *'o0=acme'*'n0=app'*'i0=1'*'owner:$o0'*) cat $F/mixed.json ;; *) echo "$*" >&2; exit 1 ;; esac"#;
        status_with(script, &[pull(1)]).await.unwrap();
    }

    /// HANABOTTI_TEST_PULL=owner/name#1 cargo test reads_a_real_pull -- --ignored --nocapture
    /// The variables hold "OWNER/NAME" and a commit.
    #[tokio::test]
    #[ignore = "reads GitHub"]
    async fn reads_real_grounds() {
        let variable = |name: &str| std::env::var(name).unwrap();
        let (repo, head) = (variable("HANABOTTI_TEST_REPO"), variable("HANABOTTI_TEST_HEAD"));
        let grounds = Gh { path: "/opt/homebrew/bin/gh".into(), can_write: false }.grounds(&repo, &head).await;
        let grounds = grounds.unwrap();
        println!("{repo}: ci {:?}, documents {:?}", grounds.ci, grounds.versions());
    }

    #[tokio::test]
    #[ignore = "reads GitHub"]
    async fn reads_a_real_pull() {
        let key: PullKey = std::env::var("HANABOTTI_TEST_PULL").unwrap().parse().unwrap();
        let read = Gh { path: "/opt/homebrew/bin/gh".into(), can_write: false }.status(&[key]).await.unwrap();
        let count = |state| read[0].1.checks.iter().filter(|check| check.state == state).count();
        println!(
            "{:?} passed {} failed {} running {}",
            read[0].1.state,
            count(CheckState::Passed),
            count(CheckState::Failed),
            count(CheckState::Running)
        );
    }

    /// Merges with a `gh` that writes its arguments down.
    async fn merge_with(can_write: bool, answer: &str) -> (Result<()>, String) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("gh");
        let calls = directory.path().join("calls");
        write_program(&path, &format!("#!/bin/sh\necho \"$*\" >> '{}'\n{answer}\n", calls.display()));
        let merged = Gh { path, can_write }.merge(&pull(1), "aaa", "squash").await;
        (merged, std::fs::read_to_string(calls).unwrap_or_default())
    }

    #[test]
    fn method_follows_the_repository() {
        let method = |merge: bool, squash: bool| {
            let allowed = serde_json::json!({ "mergeCommitAllowed": merge, "squashMergeAllowed": squash });
            merge_method(&allowed)
        };
        assert_eq!((method(true, true).as_deref(), method(false, true).as_deref()), (Some("merge"), Some("squash")));
        assert_eq!(method(false, false), None);
    }

    #[tokio::test]
    async fn merge_names_the_commit() {
        let (merged, calls) = merge_with(true, "exit 0").await;
        merged.unwrap();
        assert_eq!(calls, "api -X PUT repos/acme/app/pulls/1/merge -f sha=aaa -f merge_method=squash\n");
    }

    #[tokio::test]
    async fn repository_tells_its_name_of_today() {
        let answer = serde_json::json!({ "full_name": "acme/app-archive" });
        let script = r#"[ "$*" = "api repos/acme/app" ] && cat $D/answer"#;
        let (_directory, gh) = crate::feedback::tests::fake_gh(script, &[("answer", answer)]);
        assert_eq!(gh.name_of("acme/app").await.unwrap(), "acme/app-archive");
        assert!(gh.name_of("acme/other").await.is_err());
    }

    #[tokio::test]
    async fn refused_merge_is_an_error() {
        let (merged, _) = merge_with(true, "echo 'Head branch was modified' >&2; exit 1").await;
        assert!(merged.unwrap_err().to_string().contains("Head branch was modified"));
    }

    #[tokio::test]
    async fn trial_does_not_merge_with_the_real_gh() {
        let (merged, calls) = merge_with(false, "exit 0").await;
        assert!(merged.is_err() && calls.is_empty());
    }
}
