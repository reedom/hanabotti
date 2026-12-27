//! Merging in a repository without CI. A document of the repository has to allow it.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The documents that may allow it, at the top of the default branch.
pub const DOCUMENTS: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
/// Each of these at the top of a repository starts checks outside of GitHub Actions.
const OTHER_CI: [&str; 11] = [
    ".appveyor.yml",
    ".buildkite",
    ".circleci",
    ".cirrus.yml",
    ".drone.yml",
    ".gitlab-ci.yml",
    ".semaphore",
    ".travis.yml",
    "Jenkinsfile",
    "appveyor.yml",
    "azure-pipelines.yml",
];

/// An unfinished answer is an error, because a missing part looks like a repository without CI.
pub(crate) const QUERY: &str = "query($owner:String!,$name:String!,$head:GitObjectID!,$place:String!){\
    repository(owner:$owner,name:$name){\
    agents:object(expression:\"HEAD:AGENTS.md\"){...document} claude:object(expression:\"HEAD:CLAUDE.md\"){...document} \
    top:object(expression:\"HEAD:\"){...folder} workflows:object(expression:\"HEAD:.github/workflows\"){__typename} \
    head:object(oid:$head){... on Commit{oid statusCheckRollup{state} checkSuites(first:1){totalCount} \
    tree{...folder}}} added:object(expression:$place){__typename} \
    defaultBranchRef{target{... on Commit{history(first:20){nodes{oid statusCheckRollup{state}}}}}} \
    pullRequests(first:20,orderBy:{field:CREATED_AT,direction:DESC}){nodes{number commits(last:1){nodes{commit{\
    oid statusCheckRollup{state}}}}}}}}\
    fragment document on GitObject{... on Blob{oid text isTruncated}} \
    fragment folder on GitObject{... on Tree{entries{name}}}";

/// What the agent read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permission {
    pub file: String,
    pub text: String,
    /// The blobs in Git, in the order of `DOCUMENTS`. None is a document that does not exist.
    pub versions: [Option<String>; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub version: String,
    pub text: String,
}

/// What GitHub says about a repository and one commit of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grounds {
    /// The first sign of CI. None only when nothing points to it.
    pub ci: Option<String>,
    /// In the order of `DOCUMENTS`.
    pub documents: [Option<Document>; 2],
}

impl Grounds {
    pub fn versions(&self) -> [Option<String>; 2] {
        self.documents.each_ref().map(|document| document.as_ref().map(|document| document.version.clone()))
    }
}

/// A part of the answer. GitHub sends null for what does not exist, and leaves nothing out.
fn part<'a>(value: &'a Value, name: &str) -> Result<&'a Value> {
    value.get(name).with_context(|| format!("GitHub did not say anything about \"{name}\""))
}

fn list<'a>(value: &'a Value, name: &str) -> Result<&'a Vec<Value>> {
    part(value, name)?.as_array().with_context(|| format!("GitHub did not list \"{name}\""))
}

fn has_checks(commit: &Value) -> Result<bool> {
    part(commit, "oid")?.as_str().context("a commit is missing")?;
    Ok(!part(commit, "statusCheckRollup")?.is_null())
}

fn document(node: &Value) -> Option<Document> {
    let is_whole = node["isTruncated"] == false;
    let text = node["text"].as_str().filter(|_| is_whole).unwrap_or_default();
    Some(Document { version: node["oid"].as_str()?.to_string(), text: text.to_string() })
}

/// Another CI may leave no file in the repository, so the checks of earlier commits count as well.
fn sign_of_ci(repository: &Value) -> Result<Option<String>> {
    let head = part(repository, "head")?;
    if has_checks(head)? {
        return Ok(Some("the commit has checks".into()));
    }
    let suites = part(part(head, "checkSuites")?, "totalCount")?.as_u64().context("GitHub did not count the suites")?;
    if suites > 0 {
        return Ok(Some("an app has announced checks for the commit".into()));
    }
    if !part(repository, "workflows")?.is_null() || !part(repository, "added")?.is_null() {
        return Ok(Some("the repository has .github/workflows".into()));
    }
    for folder in [part(repository, "top")?, part(head, "tree")?] {
        for entry in list(folder, "entries")? {
            let name = part(entry, "name")?.as_str().context("a file without a name")?;
            if OTHER_CI.contains(&name) {
                return Ok(Some(format!("the repository has {name}")));
            }
        }
    }
    let history = part(part(part(repository, "defaultBranchRef")?, "target")?, "history")?;
    for commit in list(history, "nodes")? {
        if has_checks(commit)? {
            return Ok(Some("a recent commit of the default branch has checks".into()));
        }
    }
    for pull in list(part(repository, "pullRequests")?, "nodes")? {
        for node in list(part(pull, "commits")?, "nodes")? {
            if has_checks(part(node, "commit")?)? {
                return Ok(Some(format!("the pull request #{} has checks", pull["number"])));
            }
        }
    }
    Ok(None)
}

pub(crate) fn read(repository: &Value) -> Result<Grounds> {
    let documents = [document(part(repository, "agents")?), document(part(repository, "claude")?)];
    Ok(Grounds { ci: sign_of_ci(repository)?, documents })
}

/// The lines without the marks of a list, so that the agent may leave them out.
fn lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .map(|line| ["- ", "* ", "+ "].iter().find_map(|mark| line.strip_prefix(mark)).unwrap_or(line).trim())
        .filter(|line| !line.is_empty())
        .collect()
}

/// Why the commit must not merge without checks. Only whole lines count, because a part of a sentence may say the
/// opposite of the whole.
pub fn objection(grounds: &Grounds, permission: &Permission) -> Option<String> {
    if let Some(sign) = &grounds.ci {
        return Some(format!("it is not certain that the repository has no CI: {sign}"));
    }
    let Some(at) = DOCUMENTS.iter().position(|file| *file == permission.file) else {
        return Some(format!("the file is {}", DOCUMENTS.join(" or ")));
    };
    let Some(document) = &grounds.documents[at] else {
        return Some(format!("the default branch has no {}", permission.file));
    };
    let (wanted, known) = (lines(&permission.text), lines(&document.text));
    if !permission.text.contains(char::is_alphabetic) || !known.windows(wanted.len()).any(|known| known == wanted) {
        return Some(format!("{} on the default branch does not have these whole lines", permission.file));
    }
    if grounds.versions() != permission.versions {
        return Some(format!("the agent read another version of {}", DOCUMENTS.join(" or ")));
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    const ALLOWING: &str = "# Rules\n\n- Pull requests may merge without CI.\n- Do not push\n  to main.\n";

    /// A repository without any CI, whose AGENTS.md allows merging.
    pub(crate) fn grounds() -> Grounds {
        let document = Document { version: "1".into(), text: ALLOWING.into() };
        Grounds { ci: None, documents: [Some(document), None] }
    }

    pub(crate) fn permission() -> Permission {
        Permission {
            file: "AGENTS.md".into(),
            text: "Pull requests may merge without CI.".into(),
            versions: grounds().versions(),
        }
    }

    #[test]
    fn whole_sentence_of_the_document_allows_it() {
        assert_eq!(objection(&grounds(), &permission()), None);
        for text in ["- Pull requests may merge without CI.\n", "- Do not push\nto main."] {
            assert_eq!(objection(&grounds(), &Permission { text: text.into(), ..permission() }), None, "{text}");
        }
    }

    #[test]
    fn text_that_the_document_does_not_have_is_refused() {
        for text in
            ["", " \n", "-", "Pull requests may merge", "CI", "Pull requests may merge without CI", "to main.\nMore"]
        {
            assert!(objection(&grounds(), &Permission { text: text.into(), ..permission() }).is_some(), "{text}");
        }
        for file in ["CLAUDE.md", "README.md", "docs/AGENTS.md", ""] {
            assert!(objection(&grounds(), &Permission { file: file.into(), ..permission() }).is_some(), "{file}");
        }
    }

    /// The other document may forbid it now, and only the agent understands what it says.
    #[test]
    fn change_of_either_document_needs_the_agent_again() {
        let claude = Some(Document { version: "2".into(), text: "Never merge without CI.".into() });
        let mut changed = grounds();
        changed.documents[1] = claude;
        assert!(objection(&changed, &permission()).is_some());
        let mut changed = grounds();
        changed.documents[0].as_mut().unwrap().version = "3".into();
        assert!(objection(&changed, &permission()).is_some());
        let gone = Grounds { documents: [None, None], ..grounds() };
        assert!(objection(&gone, &Permission { versions: [None, None], ..permission() }).is_some());
    }

    #[test]
    fn sign_of_ci_is_refused() {
        let grounds = Grounds { ci: Some("workflows".into()), ..grounds() };
        assert!(objection(&grounds, &permission()).unwrap().contains("workflows"));
    }

    fn repository() -> Value {
        let quiet = json!({ "oid": "b", "statusCheckRollup": null });
        json!({
            "agents": { "oid": "1", "text": ALLOWING, "isTruncated": false },
            "claude": null,
            "top": { "entries": [{ "name": "AGENTS.md" }, { "name": "src" }] },
            "workflows": null,
            "added": null,
            "head": {
                "oid": "a", "statusCheckRollup": null, "checkSuites": { "totalCount": 0 },
                "tree": { "entries": [{ "name": "src" }] },
            },
            "defaultBranchRef": { "target": { "history": { "nodes": [quiet] } } },
            "pullRequests": { "nodes": [{ "number": 1, "commits": { "nodes": [{ "commit": quiet }] } }] },
        })
    }

    #[test]
    fn repository_without_any_sign_has_no_ci() {
        assert_eq!(read(&repository()).unwrap(), grounds());
        let mut first = repository();
        first["pullRequests"]["nodes"] = json!([]);
        assert_eq!(read(&first).unwrap().ci, None);
    }

    /// Checks that have not started look like no checks at all.
    #[test]
    fn ci_that_has_not_started_is_noticed() {
        for (place, value) in [
            ("/workflows", json!({ "__typename": "Tree" })),
            ("/added", json!({ "__typename": "Tree" })),
            ("/top/entries/1/name", json!(".circleci")),
            ("/head/tree/entries/0/name", json!("Jenkinsfile")),
            ("/head/statusCheckRollup", json!({ "state": "EXPECTED" })),
            ("/head/checkSuites/totalCount", json!(1)),
            ("/defaultBranchRef/target/history/nodes/0/statusCheckRollup", json!({ "state": "FAILURE" })),
            ("/pullRequests/nodes/0/commits/nodes/0/commit/statusCheckRollup", json!({ "state": "SUCCESS" })),
        ] {
            let mut answer = repository();
            *answer.pointer_mut(place).unwrap() = value;
            assert!(read(&answer).unwrap().ci.is_some(), "{place}");
        }
    }

    /// A part that GitHub leaves out says nothing about CI.
    #[test]
    fn missing_part_is_an_error() {
        for place in [
            "/top",
            "/top/entries",
            "/head",
            "/head/oid",
            "/head/checkSuites",
            "/head/tree",
            "/defaultBranchRef",
            "/defaultBranchRef/target/history",
            "/defaultBranchRef/target/history/nodes/0",
            "/pullRequests",
            "/pullRequests/nodes/0/commits/nodes/0",
        ] {
            let mut answer = repository();
            *answer.pointer_mut(place).unwrap() = Value::Null;
            assert!(read(&answer).is_err(), "{place}");
        }
        for (place, name) in [("", "workflows"), ("", "agents"), ("", "added"), ("/head", "statusCheckRollup")] {
            let mut answer = repository();
            answer.pointer_mut(place).unwrap().as_object_mut().unwrap().remove(name);
            assert!(read(&answer).is_err(), "{name}");
        }
        assert!(read(&Value::Null).is_err());
    }

    #[test]
    fn document_that_github_cuts_off_allows_nothing() {
        let mut answer = repository();
        answer["agents"]["isTruncated"] = json!(true);
        assert!(objection(&read(&answer).unwrap(), &permission()).is_some());
    }
}
