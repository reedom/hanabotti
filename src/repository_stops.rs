//! The repositories whose settings let new pull requests go less far than the user may have chosen for a work. Without
//! a word about them, the user would not expect anything to stop there.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use anyhow::Result;
use serde::Serialize;

use crate::delivery::{Policy, Step};
use crate::ledger::{Ledger, WorkCard};
use crate::projects::WorkKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    pub repo: String,
    pub reach: Step,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct RepositoryStop {
    /// The project, or the work of its own.
    #[cfg_attr(test, ts(type = "number"))]
    pub work: i64,
    pub repo: String,
    pub reach: Step,
}

#[derive(Default)]
pub struct RepositoryStops {
    stops: Vec<Stop>,
    /// Of the folders in which Git has answered. A folder keeps its repository.
    known: Mutex<HashMap<PathBuf, Option<Stop>>>,
}

impl RepositoryStops {
    pub fn new(policies: &HashMap<String, Policy>) -> RepositoryStops {
        let stops =
            policies.iter().map(|(repo, policy)| Stop { repo: repo.clone(), reach: policy.reach.min(policy.last) });
        RepositoryStops { stops: stops.filter(|stop| stop.reach < Step::Qa).collect(), known: Mutex::default() }
    }

    fn of(&self, repo: &str) -> Option<&Stop> {
        self.stops.iter().find(|stop| stop.repo.eq_ignore_ascii_case(repo))
    }

    /// Of the repository in the folder. Asks Git only when the settings name such a repository.
    pub fn in_folder(&self, folder: &Path) -> Option<Stop> {
        if self.stops.is_empty() {
            return None;
        }
        let mut known = self.known.lock().expect("no panics while locked");
        if let Some(stop) = known.get(folder) {
            return stop.clone();
        }
        // The folder may not be there yet, so a failure is asked about again.
        let url = remote_of(folder)?;
        let stop = self.stops.iter().find(|stop| is_at(&url, &stop.repo)).cloned();
        known.insert(folder.to_path_buf(), stop.clone());
        stop
    }

    /// For each work, where its build runs and where it has pull requests already.
    pub fn of_works(&self, works: &[WorkCard], folders: &[(i64, PathBuf)]) -> Vec<RepositoryStop> {
        let in_folders = folders.iter().filter_map(|(work, folder)| Some((*work, self.in_folder(folder)?)));
        let builds = works.iter().filter(|card| card.about.kind == WorkKind::Build);
        let of_pulls = builds.flat_map(|card| {
            let owner = card.about.project.unwrap_or(card.id);
            card.pulls.iter().filter_map(move |pull| Some((owner, self.of(&pull.repo)?.clone())))
        });
        let mut found: Vec<RepositoryStop> = vec![];
        for (work, Stop { repo, reach }) in in_folders.chain(of_pulls) {
            let stop = RepositoryStop { work, repo, reach };
            if !found.contains(&stop) {
                found.push(stop);
            }
        }
        found
    }
}

fn is_at(url: &str, repo: &str) -> bool {
    let url = url.trim_end_matches('/').trim_end_matches(".git").to_lowercase();
    url.strip_suffix(&repo.to_lowercase()).is_some_and(|rest| rest.ends_with(['/', ':']))
}

fn remote_of(folder: &Path) -> Option<String> {
    let mut command = Command::new("git");
    // In a hook of Git, these would aim at another repository.
    command.env_remove("GIT_DIR").env_remove("GIT_WORK_TREE");
    let output =
        command.arg("-C").arg(folder).args(["remote", "get-url", "origin"]).stdin(Stdio::null()).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

impl Ledger {
    /// Where the pull requests of each project, or of a work of its own, are made.
    pub fn build_folders(&self) -> Result<Vec<(i64, PathBuf)>> {
        let sql = "SELECT coalesce(project, works.id), cwd FROM works JOIN sessions ON sessions.id =
                       (SELECT max(id) FROM sessions WHERE work = works.id)
                   WHERE kind = ?1 AND removed_at IS NULL AND closed_at IS NULL ORDER BY works.id";
        let mut statement = self.connection.prepare_cached(sql)?;
        let folders =
            statement.query_map([WorkKind::Build], |row| Ok((row.get(0)?, PathBuf::from(row.get::<_, String>(1)?))))?;
        Ok(folders.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::build::tests::building;

    pub(crate) fn stops(repo: &str, reach: Step) -> RepositoryStops {
        RepositoryStops::new(&HashMap::from([(repo.to_string(), Policy { reach, ..Policy::default() })]))
    }

    /// A repository with this address, which Git does not contact.
    pub(crate) fn folder_of(url: &str) -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        for arguments in [&["init", "-q"][..], &["remote", "add", "origin", url]] {
            let mut command = Command::new("git");
            command.env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").arg("-C").arg(folder.path());
            assert!(command.args(arguments).status().unwrap().success());
        }
        folder
    }

    #[test]
    fn folder_tells_the_repository() {
        let stops = stops("acme/infra", Step::Merge);
        for url in
            ["git@github.com:acme/infra.git", "https://github.com/Acme/Infra", "ssh://git@github.com/acme/infra/"]
        {
            let folder = folder_of(url);
            assert_eq!(stops.in_folder(folder.path()).map(|stop| stop.reach), Some(Step::Merge), "{url}");
        }
        for url in ["git@github.com:acme/app.git", "https://github.com/big-acme/infra"] {
            assert_eq!(stops.in_folder(folder_of(url).path()), None, "{url}");
        }
    }

    #[test]
    fn folder_that_comes_later_is_found() {
        let stops = stops("acme/infra", Step::Merge);
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(stops.in_folder(folder.path()), None);
        let made = folder_of("https://github.com/acme/infra");
        std::fs::rename(made.path().join(".git"), folder.path().join(".git")).unwrap();
        assert!(stops.in_folder(folder.path()).is_some());
    }

    #[test]
    fn only_what_stops_before_qa_counts() {
        let policies = HashMap::from([
            ("acme/app".to_string(), Policy::default()),
            ("acme/old".to_string(), Policy { last: Step::Pull, ..Policy::default() }),
        ]);
        let stops = RepositoryStops::new(&policies);
        assert_eq!(stops.stops, [Stop { repo: "acme/old".into(), reach: Step::Pull }]);
    }

    #[test]
    fn project_has_those_of_its_build() {
        let (_directory, ledger, ..) = building();
        assert_eq!(ledger.build_folders().unwrap(), [(1, PathBuf::from("/w/app"))]);
        let folder = folder_of("https://github.com/acme/infra");
        let found = stops("acme/infra", Step::Merge).of_works(&ledger.board().unwrap(), &[(1, folder.path().into())]);
        assert_eq!(found, [RepositoryStop { work: 1, repo: "acme/infra".into(), reach: Step::Merge }]);
    }
}
