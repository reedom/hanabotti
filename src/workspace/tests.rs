use super::*;
use crate::agent;
use crate::ledger::tests::{ledger, pull, status};
use crate::orca::first_tab_tests::FakeShell;
use crate::orca::tests::fake_orca;
use crate::projects::NewTask;
use crate::questions::{Author, BuildPlan};
use crate::rex::tests::{calls, fake_rex, write_program};
use crate::terminal::{Place, Tab};

/// Like the real one, it begins at what the main checkout has open unless it is told a base. It answers as told in
/// `behavior`.
const ORCA: &str = r#"
refuse() { printf '{"ok":false,"error":{"code":"%s","message":"%s","data":%s}}' "$1" "$2" "${3:-null}"; exit 1; }
value() { name=$1; shift; while [ $# -gt 0 ]; do [ "$1" = "$name" ] && printf %s "$2" && return; shift; done; }
tab_row() { printf '{"handle":"term-%s","incarnationId":"shell-%s","leafId":"leaf-%s","connected":true}\n' "$1" "$1" "$1"; }
touch "$D/repos"
case "$1 $2" in
"repo list")
  rows=$(while IFS='|' read -r id path; do printf '%s{"id":"%s","path":"%s","hiddenAt":null}' "$sep" "$id" "$path"; sep=,; done < "$D/repos")
  ok "{\"repos\":[$rows]}" ;;
"repo add")
  id=repo-$(($(wc -l < "$D/repos") + 1)); echo "$id|$4" >> "$D/repos"
  ok "{\"repo\":{\"id\":\"$id\"}}" ;;
"repo set") touch "$D/revealed"; ok '{}' ;;
"worktree list") ok "{\"worktrees\":[]}" ;;
"worktree show") ok "{\"worktree\":{\"displayName\":\"theirs\",\"displayNameMode\":\"$(cat "$D/mode" 2>/dev/null || echo automatic)\"}}" ;;
"worktree set") ok '{}' ;;
"worktree create")
  behavior=$(cat "$D/behavior" 2>/dev/null); rm -f "$D/behavior"
  retry=$(value --retry-request "$@")
  [ -n "$retry" ] && [ ! -e "$D/making" ] && refuse retry_not_replayable "nothing to replay"
  [ "$behavior" = refuse ] && refuse invalid "the disk is full"
  [ "$behavior" = lost ] && refuse runtime_timeout "no answer" '{"requestId":"request-1"}'
  [ "$behavior" = killed ] && exit 1
  repo=$(value --repo "$@"); path=$(command grep "^${repo#id:}|" "$D/repos" | cut -d'|' -f2)
  name=$(value --name "$@"); branch=$(value --branch "$@"); base=$(value --base-branch "$@")
  root=$D/made/$name
  git -C "$path" worktree add -q -b "$branch" "$root" ${base:-HEAD} >&2
  rm -f "$D/making"
  [ -e "$D/first" ] && tab_row first > "$D/rows"
  [ "$behavior" = late ] && exit 1
  ok "{\"worktree\":{\"path\":\"$root\"}$(cat "$D/default_tabs" 2>/dev/null)}" ;;
"terminal list") list "$(paste -s -d , "$D/rows" 2>/dev/null)" ;;
"terminal close") ok '{}' ;;
"terminal create")
  [ -e "$D/closed" ] && refuse runtime_unavailable "Orca is not running"
  n=$(($(cat "$D/tabs" 2>/dev/null || echo 0) + 1)); echo $n > "$D/tabs"
  [ -e "$D/dies" ] || tab_row $n >> "$D/rows"
  claim "tab-$n:leaf-$n"; ok '{}' ;;
esac"#;

struct Scene {
    directory: tempfile::TempDir,
    orca: Orca,
    _data: tempfile::TempDir,
    ledger: Mutex<Ledger>,
    repository: PathBuf,
}

fn run_git(folder: &Path, arguments: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    command.args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-C"]).arg(folder).args(arguments);
    let output = command.output().unwrap();
    assert!(output.status.success(), "{arguments:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A repository with `src/app` on its branch main, while its checkout has another branch open.
fn scene() -> Scene {
    let (directory, orca) = fake_orca(ORCA);
    let repository = real(directory.path()).join("app");
    std::fs::create_dir_all(repository.join("src/app")).unwrap();
    run_git(&repository, &["init", "-q", "-b", "main"]);
    std::fs::write(repository.join("src/app/label.ts"), "a").unwrap();
    commit(&repository, "first");
    run_git(&repository, &["checkout", "-q", "-b", "side"]);
    std::fs::write(repository.join("side.ts"), "b").unwrap();
    commit(&repository, "side");
    let (data, ledger) = ledger();
    Scene { directory, orca, _data: data, ledger: Mutex::new(ledger), repository }
}

fn commit(folder: &Path, message: &str) {
    run_git(folder, &["add", "."]);
    run_git(folder, &["commit", "-q", "-m", message]);
}

impl Scene {
    fn work(&self, name: &str) -> i64 {
        self.ledger.lock().unwrap().add_work(name, 1).unwrap()
    }

    async fn spawn(&self, work: i64, cwd: &Path) -> Result<i64> {
        agent::spawn(&self.orca, &self.ledger, work, cwd).await
    }

    /// The folder of the agent.
    async fn begin(&self, work: i64, cwd: &Path) -> PathBuf {
        self.spawn(work, cwd).await.unwrap();
        self.folder(work)
    }

    fn folder(&self, work: i64) -> PathBuf {
        let sessions = self.ledger.lock().unwrap().sessions().unwrap();
        sessions.into_iter().find(|session| session.work == work).unwrap().cwd
    }

    fn end(&self, work: i64) {
        let mut ledger = self.ledger.lock().unwrap();
        let session = ledger.sessions().unwrap().into_iter().find(|session| session.work == work).unwrap();
        ledger.end_session(session.id, now_ms()).unwrap();
    }

    fn calls(&self, command: &str) -> Vec<String> {
        calls(&self.directory).lines().filter(|line| line.starts_with(command)).map(str::to_string).collect()
    }

    fn behaves(&self, how: &str) {
        std::fs::write(self.directory.path().join("behavior"), how).unwrap();
    }

    fn orca_restarts(&self) {
        std::fs::write(self.directory.path().join("run"), "run-2").unwrap();
    }

    fn trouble(&self, work: i64) -> Option<String> {
        self.ledger.lock().unwrap().workspace_trouble(work).unwrap()
    }

    fn extra_worktree(&self, name: &str) -> PathBuf {
        let folder = real(self.directory.path()).join(name);
        run_git(&self.repository, &["worktree", "add", "-q", "-b", name, folder.to_str().unwrap(), "main"]);
        folder
    }

    /// A project with an agent of its own, and its build that the service has to start.
    fn build(&self, cwd: &Path) -> i64 {
        let mut ledger = self.ledger.lock().unwrap();
        let project = ledger.add_project("Exports", "Everyone", &[], Author::User, 1).unwrap();
        let plan = BuildPlan { cwd: cwd.to_str().unwrap().into() };
        ledger.start_unasked_build(project, &plan, "All is decided", 1).unwrap()
    }
}

#[tokio::test]
async fn each_work_in_a_repository_gets_a_worktree_by_its_name() {
    let scene = scene();
    let (first, second) = (scene.work("Fix the label"), scene.work("-Second"));
    let folder = scene.begin(first, &scene.repository.join("src/app")).await;
    let other = scene.begin(second, &scene.repository).await;

    let root = folder.ancestors().nth(2).unwrap();
    assert!(folder.ends_with("src/app") && root != other && root != scene.repository);
    let name = root.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with(&format!("hanabotti-{first}-")), "{name}");
    assert_eq!(run_git(root, &["branch", "--show-current"]), name);
    assert!(!root.join("side.ts").exists(), "it begins at the default branch");

    assert_eq!(scene.calls("repo add").len(), 1);
    let created = scene.calls("worktree create");
    assert!(created.iter().all(|call| call.contains("--no-parent") && !call.contains("--agent")), "{created:?}");
    let named = scene.calls("worktree set");
    assert!(named[0].contains("--display-name=Fix the label") && named[1].contains("--display-name=-Second"));
    let tabs = scene.calls("terminal create");
    assert!(tabs[0].contains(&format!("--worktree path:{} ", root.display())), "{tabs:?}");
    assert!(tabs[1].contains(&format!("--worktree path:{} ", other.display())), "{tabs:?}");
    let board = scene.ledger.lock().unwrap().board().unwrap();
    assert_eq!(board[0].session.as_ref().unwrap().workspace.as_deref(), Some("Fix the label"));
    assert!(board[0].about.has_worktree);
}

#[tokio::test]
async fn folder_without_a_repository_is_registered_as_it_is() {
    let scene = scene();
    let folder = real(self::real(scene.directory.path()).as_path()).join("plain");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(scene.directory.path().join("mode"), "").unwrap();
    let (first, second) = (scene.work("Label"), scene.work("Second"));
    assert_eq!(scene.begin(first, &folder).await, folder);
    assert_eq!(scene.begin(second, &folder).await, folder);
    assert_eq!(scene.calls("repo add").len(), 1);
    assert!(scene.calls("repo add")[0].contains("--kind folder"));
    assert!(scene.calls("worktree create").is_empty() && scene.calls("worktree set").is_empty());
    assert!(!scene.ledger.lock().unwrap().board().unwrap()[0].about.has_worktree);
}

#[tokio::test]
async fn repository_that_is_known_by_another_path_is_not_registered_again() {
    let scene = scene();
    let link = scene.directory.path().join("link");
    std::os::unix::fs::symlink(&scene.repository, &link).unwrap();
    std::fs::write(scene.directory.path().join("repos"), format!("repo-1|{}\n", link.display())).unwrap();
    scene.begin(scene.work("Label"), &scene.repository).await;
    assert!(scene.calls("repo add").is_empty());
}

#[tokio::test]
async fn worktree_that_nobody_uses_is_taken_as_it_is() {
    let scene = scene();
    let extra = scene.extra_worktree("extra");
    let (first, second) = (scene.work("Label"), scene.work("Second"));
    assert_eq!(scene.begin(first, &extra).await, extra);
    assert!(scene.calls("worktree create").is_empty());
    assert_eq!(scene.calls("repo set").len(), 1, "the user sees it");

    let other = scene.begin(second, &extra).await;
    assert_ne!(other, extra, "another work is in it");
    assert_eq!(scene.calls("worktree create").len(), 1);
    // Also an agent from before the workspaces keeps its folder for itself.
    let old = scene.extra_worktree("old");
    let third = scene.work("Third");
    scene.ledger.lock().unwrap().add_session(third, &old, 1).unwrap();
    assert_ne!(scene.begin(scene.work("Fourth"), &old).await, old);
}

#[tokio::test]
async fn name_from_the_user_stays() {
    let scene = scene();
    let extra = scene.extra_worktree("extra");
    std::fs::write(scene.directory.path().join("mode"), "fixed").unwrap();
    let work = scene.work("Label");
    scene.begin(work, &extra).await;
    assert!(scene.calls("worktree set").is_empty());
    let board = scene.ledger.lock().unwrap().board().unwrap();
    assert_eq!(board[0].session.as_ref().unwrap().workspace.as_deref(), Some("theirs"));
}

#[tokio::test]
async fn pull_request_that_could_not_be_fetched_is_fetched_later() {
    let scene = scene();
    let work = with_pull(&scene, "feature/label");
    let remote = real(scene.directory.path()).join("acme/app");
    let away = remote.with_file_name("away");
    std::fs::rename(&remote, &away).unwrap();
    let error = scene.spawn(work, &scene.repository).await.unwrap_err().to_string();
    assert!(error.contains("git fetch failed") && !error.contains("を作った"), "{error}");
    assert_eq!(scene.calls("worktree create").len(), 0);
    std::fs::rename(&away, &remote).unwrap();
    let folder = scene.begin(work, &scene.repository).await;
    assert_eq!(run_git(&folder, &["branch", "--show-current"]), "feature/label");
    assert_eq!(scene.calls("worktree create").len(), 1);
}

/// The repository has a remote with this branch, which the pull request 1 of the work wants to merge.
fn with_pull(scene: &Scene, branch: &str) -> i64 {
    let remote = real(scene.directory.path()).join("acme/app");
    run_git(&scene.repository, &["branch", branch, "side"]);
    std::fs::create_dir(remote.parent().unwrap()).unwrap();
    run_git(&scene.repository, &["clone", "-q", "--bare", ".", remote.to_str().unwrap()]);
    run_git(&scene.repository, &["branch", "-q", "-D", branch]);
    run_git(&scene.repository, &["remote", "add", "github", remote.to_str().unwrap()]);
    let answer = format!("#!/bin/sh\necho '{{\"headRefName\":\"{branch}\",\"isCrossRepository\":false}}'\n");
    write_program(&scene.directory.path().join("gh"), &answer);
    let work = scene.work("Label");
    let mut ledger = scene.ledger.lock().unwrap();
    ledger.add_pull(work, &pull(1), None).unwrap();
    ledger.save_status(&pull(1), &status("a", &[]), &[], 2).unwrap();
    work
}

#[tokio::test]
async fn work_with_a_pull_request_gets_its_branch() {
    let scene = scene();
    let work = with_pull(&scene, "feature/label");
    let folder = scene.begin(work, &scene.repository).await;
    assert_eq!(run_git(&folder, &["branch", "--show-current"]), "feature/label");
    assert_eq!(run_git(&folder, &["rev-parse", "--abbrev-ref", "@{u}"]), "github/feature/label");
    assert!(folder.join("side.ts").exists());
    assert_eq!(run_git(&folder, &["branch", "--list", "hanabotti-*"]), "", "the first branch is gone");
}

#[tokio::test]
async fn setup_scripts_do_not_run_with_the_files_of_a_fork() {
    let scene = scene();
    let work = with_pull(&scene, "feature/label");
    let remote = real(scene.directory.path()).join("acme/app");
    run_git(&remote, &["update-ref", "refs/pull/1/head", "refs/heads/feature/label"]);
    let answer = "#!/bin/sh\necho '{\"headRefName\":\"main\",\"isCrossRepository\":true}'\n";
    write_program(&scene.directory.path().join("gh"), answer);
    let folder = scene.begin(work, &scene.repository).await;
    assert_eq!(run_git(&folder, &["branch", "--show-current"]), "pr-1");
    assert!(scene.calls("worktree create")[0].contains("--setup skip"));

    scene.begin(scene.work("Second"), &scene.repository).await;
    assert!(!scene.calls("worktree create")[1].contains("--setup"), "the setting of the user holds");
}

#[tokio::test]
async fn branch_that_is_open_elsewhere_is_named_and_nothing_is_made() {
    let scene = scene();
    let work = with_pull(&scene, "feature/label");
    run_git(&scene.repository, &["fetch", "-q", "github"]);
    run_git(&scene.repository, &["checkout", "-q", "-b", "feature/label", "github/feature/label"]);
    let error = scene.spawn(work, &scene.repository).await.unwrap_err().to_string();
    assert!(error.contains("feature/label") && error.contains(scene.repository.to_str().unwrap()), "{error}");
    assert!(error.contains("登録した"), "it tells what it has done: {error}");
    assert!(scene.calls("worktree create").is_empty() && scene.calls("terminal create").is_empty());
    assert_eq!(scene.ledger.lock().unwrap().sessions().unwrap(), []);
}

#[tokio::test]
async fn later_tabs_of_a_work_open_in_the_same_workspace() {
    let scene = scene();
    let work = scene.work("Label");
    std::fs::write(scene.directory.path().join("closed"), "").unwrap();
    assert!(scene.spawn(work, &scene.repository).await.is_err(), "the tab does not open");
    std::fs::remove_file(scene.directory.path().join("closed")).unwrap();
    let folder = scene.begin(work, &scene.repository).await;

    let session = scene.ledger.lock().unwrap().sessions().unwrap()[0].id;
    agent::start_over(&scene.orca, &scene.ledger, session, "auto").await.unwrap();
    assert_eq!(scene.folder(work), folder);
    scene.end(work);
    let below = scene.repository.join("src/app");
    assert_eq!(scene.begin(work, &below).await, folder.join("src/app"));
    assert_eq!(scene.calls("worktree create").len(), 1);
    let tabs = scene.calls("terminal create");
    assert_eq!(tabs.len(), 4);
    assert!(tabs.iter().all(|call| call.contains(&format!("--worktree path:{} ", folder.display()))), "{tabs:?}");
}

#[tokio::test]
async fn second_agent_is_refused_before_anything_is_made() {
    let scene = scene();
    let work = scene.work("Label");
    let session = scene.ledger.lock().unwrap().add_session(work, &scene.repository, 1).unwrap();
    scene.ledger.lock().unwrap().set_block(session, "orca:tab-9:leaf-9", "orca").unwrap();
    assert!(scene.spawn(work, &scene.repository).await.is_err());
    assert!(scene.spawn(99, &scene.repository).await.is_err());
    assert!(scene.calls("worktree create").is_empty() && scene.calls("repo add").is_empty());
}

#[tokio::test]
async fn worktree_that_is_gone_is_not_made_again() {
    let scene = scene();
    let work = scene.work("Label");
    let folder = scene.begin(work, &scene.repository).await;
    scene.end(work);
    run_git(&scene.repository, &["worktree", "remove", folder.to_str().unwrap()]);
    let error = scene.spawn(work, &scene.repository).await.unwrap_err().to_string();
    assert!(error.contains(folder.to_str().unwrap()), "{error}");
    assert_eq!(scene.calls("worktree create").len(), 1);
}

#[tokio::test]
async fn refusal_of_orca_is_told_and_can_be_tried_again() {
    let scene = scene();
    let work = scene.work("Label");
    scene.behaves("refuse");
    let error = scene.spawn(work, &scene.repository).await.unwrap_err().to_string();
    assert!(error.contains("the disk is full"), "{error}");
    assert_eq!(scene.trouble(work).as_deref(), Some(error.as_str()));
    scene.begin(work, &scene.repository).await;
    assert_eq!(scene.trouble(work), None);
}

#[tokio::test]
async fn answer_that_comes_too_late_is_asked_for_again() {
    let scene = scene();
    std::fs::write(scene.directory.path().join("making"), "").unwrap();
    scene.behaves("lost");
    scene.begin(scene.work("Label"), &scene.repository).await;
    let orders = scene.calls("worktree create");
    assert_eq!(orders.len(), 2);
    assert!(orders[1].contains("--retry-request request-1"), "{orders:?}");
    assert_eq!(run_git(&scene.repository, &["worktree", "list"]).lines().count(), 2);
}

#[tokio::test]
async fn worktree_that_came_without_an_answer_is_found() {
    let scene = scene();
    let work = scene.work("Label");
    scene.behaves("late");
    assert!(scene.spawn(work, &scene.repository).await.is_err());
    scene.begin(work, &scene.repository).await;
    assert_eq!(scene.calls("worktree create").len(), 1);
}

#[tokio::test]
async fn nothing_is_ordered_while_the_last_order_may_still_come() {
    let scene = scene();
    let work = scene.work("Label");
    scene.behaves("killed");
    assert!(scene.spawn(work, &scene.repository).await.is_err());
    let error = scene.spawn(work, &scene.repository).await.unwrap_err().to_string();
    assert!(error.contains("Orca を起動し直してください"), "{error}");
    assert_eq!(scene.calls("worktree create").len(), 1);
    scene.orca_restarts();
    scene.begin(work, &scene.repository).await;
    assert_eq!(scene.calls("worktree create").len(), 2);
}

#[tokio::test]
async fn build_waits_for_its_workspace_and_says_why() {
    let scene = scene();
    let build = scene.build(&scene.repository);
    let now = now_ms();
    agent::tend(&scene.orca, &scene.ledger, now).await.unwrap();
    assert!(scene.calls("terminal create").is_empty(), "it would open in the wrong workspace");

    scene.behaves("refuse");
    prepare_missing(&scene.orca, &scene.ledger, now).await.unwrap();
    let board = scene.ledger.lock().unwrap().board().unwrap();
    let session = board.iter().find(|card| card.id == build).unwrap().session.clone().unwrap();
    assert!(session.is_unresponsive && session.start_trouble.unwrap().contains("the disk is full"));
    prepare_missing(&scene.orca, &scene.ledger, now_ms()).await.unwrap();
    assert_eq!(scene.calls("worktree create").len(), 1, "not again at once");

    prepare_missing(&scene.orca, &scene.ledger, now_ms() + RETRY_INTERVAL_MS).await.unwrap();
    agent::tend(&scene.orca, &scene.ledger, now_ms()).await.unwrap();
    let folder = scene.folder(build);
    assert_ne!(folder, scene.repository);
    let tabs = scene.calls("terminal create");
    assert!(tabs.len() == 1 && tabs[0].contains(folder.to_str().unwrap()), "{tabs:?}");
}

#[tokio::test]
async fn build_in_the_worktree_of_its_project_gets_another_one() {
    let scene = scene();
    let project = scene.ledger.lock().unwrap().add_project("Labels", "Everyone", &[], Author::User, 1).unwrap();
    let folder = scene.begin(project, &scene.repository).await;
    let plan = BuildPlan { cwd: folder.to_str().unwrap().into() };
    let build = scene.ledger.lock().unwrap().start_unasked_build(project, &plan, "All is decided", 1).unwrap();
    prepare(&scene.orca, &scene.ledger, build).await.unwrap();
    assert_ne!(scene.folder(build), folder);
}

#[tokio::test]
async fn tasks_that_change_the_same_file_in_two_worktrees_do_not_run_together() {
    let scene = scene();
    let builds = [scene.build(&scene.repository), scene.build(&scene.repository.join("src"))];
    prepare_missing(&scene.orca, &scene.ledger, now_ms()).await.unwrap();
    let absolute = scene.folder(builds[1]).join("app/label.ts");
    let mut ledger = scene.ledger.lock().unwrap();
    let sessions = ledger.sessions().unwrap();
    let session_of = |build: i64| sessions.iter().find(|session| session.work == build).unwrap().id;
    let mut add = |build: usize, path: &str| {
        let new = NewTask { title: "Task".into(), paths: Some(vec![path.into()]), ..NewTask::default() };
        ledger.add_task(builds[build], &new, 2).unwrap()
    };
    let first = add(0, "SRC/app");
    let same = [add(1, "app/label.ts"), add(1, absolute.to_str().unwrap())];
    let other = add(1, "other.ts");
    ledger.start_task(session_of(builds[0]), first, 9, 3).unwrap();
    for task in same {
        let error = ledger.start_task(session_of(builds[1]), task, 9, 4).unwrap_err().to_string();
        assert!(error.contains("changes the same files"), "{error}");
    }
    ledger.start_task(session_of(builds[1]), other, 9, 5).unwrap();
}

#[tokio::test]
async fn concierge_and_agents_from_before_stay_where_they_are() {
    let scene = scene();
    agent::start_concierge(&scene.orca, &scene.ledger, &scene.repository).await.unwrap();
    let work = scene.work("Label");
    let session = scene.ledger.lock().unwrap().add_session(work, &scene.repository, 1).unwrap();
    agent::start_over(&scene.orca, &scene.ledger, session, "auto").await.unwrap();
    let folder = scene.directory.path().join("folder");
    let tabs = scene.calls("terminal create");
    assert!(tabs.iter().all(|call| call.contains(&format!("--worktree path:{} ", folder.display()))), "{tabs:?}");
    assert_eq!((tabs.len(), scene.calls("worktree create").len()), (2, 0));
    assert_eq!(scene.folder(work), scene.repository);
}

#[tokio::test]
async fn other_terminals_open_the_build_in_the_folder_itself() {
    let scene = scene();
    let build = scene.build(&scene.repository);
    let (directory, rex) =
        fake_rex(r#"[ "$1 $2" = "new-session -d" ] && echo '{"block":"block:1","session":"session:1"}'"#);
    // Whatever the fake answers, the call tells where the tab begins.
    let _ = agent::tend(&rex, &scene.ledger, now_ms()).await;
    assert!(calls(&directory).contains(scene.repository.to_str().unwrap()), "{}", calls(&directory));
    assert_eq!(scene.folder(build), scene.repository);
    assert!(!scene.ledger.lock().unwrap().lacks_workspace(build).unwrap(), "a later change to Orca does not move it");
    assert!(!scene.ledger.lock().unwrap().board().unwrap().iter().any(|card| card.about.has_worktree));
}

/// A build whose worktree has a first tab, as the service finds it before it opens the agent.
struct Started {
    scene: Scene,
    shell: FakeShell,
    build: i64,
}

/// Long enough for a computer that is busy with other tests.
const PATIENCE: Duration = Duration::from_secs(60);

async fn started(set_up: impl Fn(&Scene, &FakeShell)) -> Started {
    started_within(PATIENCE, set_up).await
}

/// `set_up` changes what Orca and the shell do. The shell gets this long to its prompt.
async fn started_within(limit: Duration, set_up: impl Fn(&Scene, &FakeShell)) -> Started {
    let mut scene = scene();
    let folder = scene.directory.path().to_path_buf();
    let shell = FakeShell::new(&folder, &mut scene.orca, limit);
    std::fs::write(folder.join("first"), "").unwrap();
    set_up(&scene, &shell);
    let build = scene.build(&scene.repository);
    prepare_missing(&scene.orca, &scene.ledger, now_ms()).await.unwrap();
    assert!(!scene.ledger.lock().unwrap().lacks_workspace(build).unwrap());
    assert!(scene.calls("terminal close").is_empty(), "it is the only tab");
    Started { scene, shell, build }
}

impl Started {
    fn has_noted_the_tab(&self) -> bool {
        let sql = "SELECT first_tab IS NOT NULL FROM workspaces WHERE work = ?1";
        self.scene.ledger.lock().unwrap().connection.query_row(sql, [self.build], |row| row.get(0)).unwrap()
    }

    /// What was closed once the agent has started, which it does in any case.
    async fn closed(&self) -> Vec<String> {
        agent::tend(&self.scene.orca, &self.scene.ledger, now_ms()).await.unwrap();
        let sessions = self.scene.ledger.lock().unwrap().sessions().unwrap();
        assert!(sessions.iter().find(|session| session.work == self.build).unwrap().block.is_some());
        self.scene.calls("terminal close")
    }
}

#[tokio::test]
async fn first_tab_that_nobody_used_goes_after_the_agent_has_started() {
    let started = started(|_, _| {}).await;
    assert_eq!(started.closed().await, ["terminal close --terminal term-first --json"]);
    assert!(!started.has_noted_the_tab());
}

#[tokio::test]
async fn first_tab_stays_when_it_was_used_and_is_not_tried_again() {
    for (program, text) in [
        ("key", ""),
        ("ps", "   77    99 ttys001  Sun Dec 27 13:31:21 2026"),
        ("ps", "   77    77 ttys001  Sun Dec 27 14:00:00 2026"),
        ("ps", ""),
        ("stty", "lflags: icanon"),
    ] {
        let started = started(|_, _| {}).await;
        assert!(started.has_noted_the_tab());
        match program {
            "key" => started.shell.gets_a_key(),
            _ => started.shell.tells(program, text),
        }
        assert!(started.closed().await.is_empty(), "{program}: {text}");
        assert!(!started.has_noted_the_tab(), "{program}: {text}");
    }
}

#[tokio::test]
async fn first_tab_stays_when_nothing_tells_that_it_is_an_empty_one_of_orca() {
    type SetUp = fn(&Scene, &FakeShell);
    let short = Duration::from_millis(500);
    let cases: [(&str, Duration, SetUp); 5] = [
        ("the repository names its tabs", PATIENCE, |scene, _| {
            let tabs = r#","defaultTabs":{"tabs":[{"title":"mine"}]}"#;
            std::fs::write(scene.directory.path().join("default_tabs"), tabs).unwrap();
        }),
        ("a setup script has another tab", PATIENCE, |scene, _| {
            let path = scene.directory.path().join("orca");
            let text = std::fs::read_to_string(&path).unwrap();
            let both = "{ tab_row first; tab_row setup; } > \"$D/rows\"";
            write_program(&path, &text.replace("tab_row first > \"$D/rows\"", both));
        }),
        ("Orca does not tell the number", PATIENCE, |scene, _| {
            let path = scene.directory.path().join("orca");
            let text = std::fs::read_to_string(&path).unwrap();
            write_program(&path, &text.replace("incarnationId", "unknown"));
        }),
        ("two programs run in the folder", short, |_, shell| shell.tells("lsof", "77\n78\n")),
        ("the shell never gets to its prompt", short, |_, shell| shell.tells("stty", "lflags: icanon")),
    ];
    for (why, limit, set_up) in cases {
        let started = started_within(limit, set_up).await;
        assert!(!started.has_noted_the_tab(), "{why}");
        assert!(started.closed().await.is_empty(), "{why}");
    }
}

#[tokio::test]
async fn first_tab_of_a_worktree_that_was_found_later_stays() {
    let mut scene = scene();
    let folder = scene.directory.path().to_path_buf();
    let shell = FakeShell::new(&folder, &mut scene.orca, PATIENCE);
    std::fs::write(folder.join("first"), "").unwrap();
    scene.behaves("late");
    let build = scene.build(&scene.repository);
    prepare_missing(&scene.orca, &scene.ledger, now_ms()).await.unwrap();
    prepare_missing(&scene.orca, &scene.ledger, now_ms() + RETRY_INTERVAL_MS).await.unwrap();
    assert_eq!(scene.calls("worktree create").len(), 1);
    let started = Started { scene, shell, build };
    assert!(!started.has_noted_the_tab() && started.closed().await.is_empty());
}

#[tokio::test]
async fn first_tab_stays_until_an_agent_starts() {
    let started = started(|_, _| {}).await;
    let folder = started.scene.directory.path();
    std::fs::write(folder.join("closed"), "").unwrap();
    assert!(agent::tend(&started.scene.orca, &started.scene.ledger, now_ms()).await.is_ok());
    assert!(started.scene.calls("terminal close").is_empty() && started.has_noted_the_tab());

    std::fs::remove_file(folder.join("closed")).unwrap();
    let session = started.scene.ledger.lock().unwrap().sessions().unwrap().remove(0).id;
    agent::start_over(&started.scene.orca, &started.scene.ledger, session, "auto").await.unwrap();
    assert_eq!(started.scene.calls("terminal close").len(), 1);
}

#[tokio::test]
async fn first_tab_stays_when_the_tab_of_the_agent_is_gone_at_once() {
    let started = started(|scene, _| std::fs::write(scene.directory.path().join("dies"), "").unwrap()).await;
    assert!(started.has_noted_the_tab() && started.closed().await.is_empty());
}

/// `HANABOTTI_TEST_ORCA` is a registered folder, and `HANABOTTI_TEST_REPOSITORY` an empty repository that Claude Code
/// does not trust, so that no agent gets beyond the question about that. The worktrees stay.
#[tokio::test]
#[ignore = "needs Orca and Claude Code"]
async fn works_get_their_workspaces_in_a_real_orca() {
    let variable = |name: &str| PathBuf::from(std::env::var(name).unwrap());
    let (folder, repository) = (variable("HANABOTTI_TEST_ORCA"), variable("HANABOTTI_TEST_REPOSITORY"));
    let orca = Orca::new("/usr/local/bin/orca".into(), folder.clone(), "gh".into());
    let (_data, ledger) = ledger();
    let ledger = Mutex::new(ledger);
    let names = ["hanabotti-try 一つ目", "hanabotti-try 二つ目", "hanabotti-try フォルダ"];
    let works = names.map(|name| ledger.lock().unwrap().add_work(name, 1).unwrap());
    for (work, cwd) in works.iter().zip([&repository, &repository, &folder]) {
        agent::spawn(&orca, &ledger, *work, cwd).await.unwrap();
    }
    let sessions = || ledger.lock().unwrap().sessions().unwrap();
    for session in sessions() {
        eprintln!("work {} runs in {}", session.work, session.cwd.display());
    }
    let before = worktrees(&repository).await.unwrap().len();
    for session in &sessions()[..2] {
        let tabs = orca.leaves_in(&session.cwd).await.unwrap();
        assert!(tabs.len() == 1 && session.block.as_ref().unwrap().ends_with(&tabs[0]), "{tabs:?}");
    }
    eprintln!("only the agents have tabs");

    let trusts = async || {
        for _ in 0..60 {
            agent::tend(&orca, &ledger, now_ms()).await.unwrap();
            let board = ledger.lock().unwrap().board().unwrap();
            if board.iter().all(|card| card.session.as_ref().unwrap().trust_folder.is_some()) {
                return board;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("no question about the folder");
    };
    for card in trusts().await {
        let session = card.session.unwrap();
        eprintln!("{} asks for {:?} in the workspace {:?}", card.name, session.trust_folder, session.workspace);
    }

    let first = sessions().remove(0);
    let block = first.block.unwrap();
    orca.close(&block).await.unwrap();
    agent::start_over(&orca, &ledger, first.id, "auto").await.unwrap();
    trusts().await;
    assert_ne!(sessions()[0].block.as_ref(), Some(&block));
    assert_eq!((&sessions()[0].cwd, worktrees(&repository).await.unwrap().len()), (&first.cwd, before));
    eprintln!("started again in the same workspace");

    if std::env::var_os("HANABOTTI_TEST_SHOW").is_some() {
        for session in sessions() {
            orca.show(session.block.as_ref().unwrap()).await.unwrap();
            eprintln!("showed the tab of work {}", session.work);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    if std::env::var_os("HANABOTTI_TEST_HOLD").is_some() {
        tokio::time::sleep(Duration::from_secs(12)).await;
    }
    for session in sessions() {
        orca.close(session.block.as_ref().unwrap()).await.unwrap();
        assert!(session.cwd.is_dir());
    }
    eprintln!("closed the tabs");
}

/// Like above, with programs that end at once in place of an agent.
#[tokio::test]
#[ignore = "needs Orca"]
async fn first_tab_stays_after_a_failed_start_in_a_real_orca() {
    let variable = |name: &str| PathBuf::from(std::env::var(name).unwrap());
    let (folder, repository) = (variable("HANABOTTI_TEST_ORCA"), variable("HANABOTTI_TEST_REPOSITORY"));
    let orca = Orca::new("/usr/local/bin/orca".into(), folder, "gh".into());
    let (_data, ledger) = ledger();
    let ledger = Mutex::new(ledger);
    for program in ["/nothing/here", "/usr/bin/false"] {
        let work = ledger.lock().unwrap().add_work("hanabotti-try 失敗", 1).unwrap();
        let cwd = for_spawn(&orca, &ledger, work, &repository).await.unwrap();
        let first = orca.leaves_in(&cwd).await.unwrap();
        let command = [program.to_string()];
        let place = Place::New("x");
        let tab = Tab { label: "failed", cwd: &cwd, place, workspace: Some(&cwd), environment: &[], command: &command };
        let opened = orca.open(&tab).await.unwrap();
        let has_noted = ledger.lock().unwrap().take_first_tab(work).unwrap();
        ledger.lock().unwrap().note_first_tab(work, &has_noted.expect("the first tab is known")).unwrap();
        close_first_tab(&orca, &ledger, work, &opened.block).await;
        let left = orca.leaves_in(&cwd).await.unwrap();
        eprintln!("{program}: {first:?} {left:?} in {}", cwd.display());
        assert!(left.contains(&first[0]), "{program}");
    }
}
