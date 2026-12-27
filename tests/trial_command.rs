//! Runs the real program in a home where the usual hanabotti has data of its own, which has to stay as it is.
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};

use hanabotti::ledger::Ledger;
use tempfile::TempDir;

const REX: &str =
    "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS";
const UNREADABLE: &str = "= nobody reads this";
/// The tabs are the lines of a file. They neither open nor close while they are stuck.
const FAKE_REX: &str = r#"case "$1 $2" in
"block close")
    [ -e "$T.stuck" ] && exit 1
    grep -qx "$3" "$T" || exit 3
    grep -vx "$3" "$T" > "$T.new"
    mv "$T.new" "$T"
    ;;
"new "*)
    [ -e "$T.stuck" ] && exit 1
    printf '%s\n' "$@" > "$T.opened"
    echo block:new >> "$T"
    echo '{"session_id":"session:1","initial_windows":[{"block_ids":["block:new"]}]}'
    ;;
"block inspect") grep -qx "$3" "$T" || exit 3 ;;
"session inspect") exit 3 ;;
*) exit 1 ;;
esac
"#;

struct Home {
    directory: TempDir,
    usual: [PathBuf; 2],
    port: u16,
}

/// Ends the program when a test fails in the middle.
struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The system gives ports from 49152 to any connection, so one of those may be taken before the program starts.
/// This opens no listener to try a port, because a program that another test starts just then could inherit it.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let first = 20_000 + (std::process::id() % 20_000) as u16;
    std::iter::repeat_with(|| first + NEXT.fetch_add(1, Ordering::Relaxed))
        .find(|port| TcpStream::connect((Ipv4Addr::LOCALHOST, *port)).is_err())
        .unwrap()
}

impl Home {
    fn new() -> Home {
        let directory = tempfile::tempdir().unwrap();
        let usual = ["Library/Application Support/hanabotti/hanabotti.db", ".config/hanabotti/config.toml"]
            .map(|path| directory.path().join(path));
        for path in &usual {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            // Whoever opens one of them fails, because it is neither a database nor a list of settings.
            std::fs::write(path, UNREADABLE).unwrap();
        }
        let rex = directory.path().join(REX);
        std::fs::create_dir_all(&rex).unwrap();
        let tabs = directory.path().join("tabs");
        std::fs::write(&tabs, "").unwrap();
        std::fs::write(rex.join("rex"), format!("#!/bin/sh\nT='{}'\n{FAKE_REX}", tabs.display())).unwrap();
        std::fs::set_permissions(rex.join("rex"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir(directory.path().join("work")).unwrap();
        Home { directory, usual, port: free_port() }
    }

    fn root(&self) -> PathBuf {
        self.directory.path().join(".local/share/hanabotti-trial")
    }

    fn copy(&self) -> PathBuf {
        self.root().join("bin/hanabotti")
    }

    /// The variables are those of the usual hanabotti, which must not matter.
    fn command(&self, program: &Path, arguments: &[&str]) -> Command {
        let mut command = Command::new(program);
        command.args(arguments).env("HOME", self.directory.path()).stdin(Stdio::null());
        command.env("HANABOTTI_DB", &self.usual[0]).env("HANABOTTI_PORT", "47822");
        command.env("HANABOTTI_LINEAR_URL", "http://127.0.0.1:9").env_remove("HANABOTTI_SESSION");
        command
    }

    fn usual_program(&self, arguments: &[&str]) -> Command {
        self.command(Path::new(env!("CARGO_BIN_EXE_hanabotti")), arguments)
    }

    fn trial(&self, arguments: &[&str]) -> Output {
        self.usual_program(&[&["trial"], arguments].concat()).output().unwrap()
    }

    /// Returns once it has tried to open the tab of the concierge.
    fn start(&self, more: &[&str]) -> Service {
        let mut command = self.usual_program(&[&["trial", "start"], more].concat());
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines().map(Result::unwrap);
        let service = Service(child);
        let page = format!("http://127.0.0.1:{}/", self.port);
        assert!(output.any(|line| line == page));
        assert!(output.any(|line| line.ends_with("hanabotti trial stop")));
        // Whoever closes the pipe would end the service with its next line.
        std::thread::spawn(move || output.for_each(drop));
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).is_ok());
        service
    }

    fn first_start(&self) -> Service {
        let folder = self.directory.path().join("work");
        self.start(&["--terminal", "rex", "--folder", folder.to_str().unwrap(), "--port", &self.port.to_string()])
    }

    fn ledger(&self) -> Ledger {
        Ledger::open(&self.root().join("data/trial.db")).unwrap()
    }

    fn open_tab(&self, block: &str) {
        let path = self.directory.path().join("tabs");
        let mut tabs = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        tabs.write_all(format!("{block}\n").as_bytes()).unwrap();
    }

    fn tabs(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("tabs")).unwrap()
    }

    /// An agent of a new work, in a tab that is open.
    fn staff(&self, block: &str) -> i64 {
        let mut ledger = self.ledger();
        let work = ledger.add_work("Label", 1).unwrap();
        let session = ledger.add_session(work, &self.directory.path().join("work"), 1).unwrap();
        ledger.set_block(session, block, "session:1").unwrap();
        self.open_tab(block);
        session
    }

    fn assert_untouched(&self) {
        for path in &self.usual {
            assert_eq!(std::fs::read_to_string(path).unwrap(), UNREADABLE);
            assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        }
        assert!(!self.directory.path().join("Library/Logs").exists());
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[test]
fn it_goes_on_after_a_crash_and_closes_only_its_own_tabs() {
    let home = Home::new();
    home.open_tab("block:of-the-user");
    let service = home.first_start();
    let second = home.trial(&["start"]);
    assert!(!second.status.success() && text(&second.stderr).contains("runs already"), "{second:?}");
    home.staff("block:1");
    let before = home.ledger().sessions().unwrap();
    assert_eq!(home.tabs(), "block:of-the-user\nblock:new\nblock:1\n");
    drop(service);

    // The concierge of the last time still has its tab, so no second one opens.
    let mut service = home.start(&[]);
    assert_eq!(home.tabs(), "block:of-the-user\nblock:new\nblock:1\n");
    assert_eq!(home.ledger().sessions().unwrap().len(), before.len());
    let stop = home.trial(&["stop"]);
    assert!(stop.status.success() && text(&stop.stdout).contains("タブ: 2 つ"), "{stop:?}");
    assert!(service.0.wait().unwrap().success());
    assert_eq!(home.tabs(), "block:of-the-user\n");
    // New agents take over with the next news.
    let sessions = home.ledger().sessions().unwrap();
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().all(|session| session.block.is_none() && session.started_at == 0));

    let again = home.trial(&["stop"]);
    assert!(again.status.success() && text(&again.stdout).contains("タブ: 0 つ"), "{again:?}");
    drop(home.start(&[]));
    assert_eq!(home.tabs(), "block:of-the-user\nblock:new\n");
    assert!(home.trial(&["stop"]).status.success());
    home.assert_untouched();
}

#[test]
fn its_agents_know_only_their_own_hanabotti() {
    let home = Home::new();
    drop(home.first_start());
    let opened = std::fs::read_to_string(home.directory.path().join("tabs.opened")).unwrap();
    // As the program calls itself, because the guard compares the two.
    let copy = home.copy().display().to_string();
    assert!(opened.contains("\nHANABOTTI_SESSION=trial:1\n"), "{opened}");
    // The shell of the tab may lose the variable, and the hooks of the user need it as well.
    assert!(opened.contains(r#""env":{"HANABOTTI_SESSION":"trial:1"}"#), "{opened}");
    assert!(opened.contains("\nこれは、お試し用の hanabotti。"), "{opened}");
    assert!(opened.contains(&format!("'{copy}' agent guard")), "{opened}");
    let others = opened.matches("hanabotti inbox").count();
    assert!(others > 0 && others == opened.matches(&format!("{copy} inbox")).count(), "{opened}");
    for absent in ["HANABOTTI_DB", "HANABOTTI_LINEAR_URL"] {
        assert!(!opened.contains(absent), "{absent}\n{opened}");
    }
    assert!(home.trial(&["stop"]).status.success());
    assert_eq!(home.tabs(), "");
    home.assert_untouched();
}

#[test]
fn it_runs_without_a_concierge_that_cannot_start() {
    let home = Home::new();
    let stuck = home.directory.path().join("tabs.stuck");
    std::fs::write(&stuck, "").unwrap();
    let _service = home.first_start();
    assert!(!home.ledger().has_concierge().unwrap());
    std::fs::remove_file(&stuck).unwrap();
    let folder = home.directory.path().join("work");
    let started = home.command(&home.copy(), &["concierge", "--cwd", folder.to_str().unwrap()]).output().unwrap();
    assert!(started.status.success(), "{started:?}");
    assert_eq!(home.tabs(), "block:new\n");
    assert!(home.trial(&["stop"]).status.success());
    home.assert_untouched();
}

#[test]
fn starting_afresh_keeps_the_records_of_an_agent_that_may_still_run() {
    let home = Home::new();
    drop(home.first_start());
    home.staff("block:1");
    let stuck = home.directory.path().join("tabs.stuck");
    std::fs::write(&stuck, "").unwrap();
    for arguments in [&["stop"][..], &["start", "--fresh"]] {
        let failed = home.trial(arguments);
        assert!(!failed.status.success() && text(&failed.stderr).contains("確かめられない"), "{failed:?}");
        let sessions = home.ledger().sessions().unwrap();
        assert!(sessions.iter().any(|session| session.block.as_deref() == Some("block:1")), "{sessions:?}");
    }
    std::fs::remove_file(&stuck).unwrap();
    std::fs::write(home.root().join("data/notes.txt"), "mine").unwrap();
    let _service = home.start(&["--fresh"]);
    assert_eq!(home.tabs(), "block:new\n");
    assert_eq!(home.ledger().sessions().unwrap().len(), 1);
    assert_eq!(std::fs::read_to_string(home.root().join("data/notes.txt")).unwrap(), "mine");
    assert!(home.trial(&["stop"]).status.success());
    home.assert_untouched();
}

#[test]
fn agent_does_not_start_or_end_it() {
    let home = Home::new();
    drop(home.first_start());
    home.staff("block:1");
    let folder = home.directory.path().join("work");
    for arguments in [&["stop"][..], &["start", "--fresh", "--folder", folder.to_str().unwrap()]] {
        let mut command = home.usual_program(&[&["trial"], arguments].concat());
        let refused = command.env("HANABOTTI_SESSION", "1").output().unwrap();
        assert!(!refused.status.success() && text(&refused.stderr).contains("only the user"), "{refused:?}");
    }
    assert_eq!(home.tabs(), "block:new\nblock:1\n");
}

#[test]
fn another_terminal_waits_until_the_tabs_are_closed() {
    let home = Home::new();
    drop(home.first_start());
    home.staff("block:1");
    let refused = home.trial(&["start", "--terminal", "cmux"]);
    assert!(!refused.status.success() && text(&refused.stderr).contains("先に「hanabotti trial stop」"), "{refused:?}");
    assert!(home.trial(&["stop"]).status.success());
    assert_eq!(home.tabs(), "");
    home.assert_untouched();
}

#[test]
fn no_variable_leads_its_program_to_the_usual_records() {
    let home = Home::new();
    drop(home.first_start());
    let session = home.staff("block:1").to_string();
    let copy = home.copy();
    let status = home.command(&copy, &["status"]).output().unwrap();
    assert!(status.status.success() && text(&status.stdout).contains("Label"), "{status:?}");
    let none = home.command(&copy, &["status"]).env_clear().env("HOME", home.directory.path()).output().unwrap();
    assert!(none.status.success() && text(&none.stdout).contains("Label"), "{none:?}");
    let own = home.command(&copy, &["inbox"]).env("HANABOTTI_SESSION", format!("trial:{session}")).output().unwrap();
    assert!(own.status.success(), "{own:?}");
    let foreign = home.command(&copy, &["inbox"]).env("HANABOTTI_SESSION", &session).output().unwrap();
    assert!(!foreign.status.success(), "{foreign:?}");
    let serve = home.command(&copy, &["serve"]).output().unwrap();
    assert!(!serve.status.success() && text(&serve.stderr).contains("trial start"), "{serve:?}");
    // Nobody knows whose call this is, and silence would let it pass.
    let guard = home.command(&copy, &["agent", "guard"]).output().unwrap();
    assert!(text(&guard.stdout).contains("deny"), "{guard:?}");

    // Without its data, it is still not the usual one.
    std::fs::remove_file(home.root().join("data/hanabotti-trial.json")).unwrap();
    let lost = home.command(&copy, &["status"]).output().unwrap();
    assert!(!lost.status.success(), "{lost:?}");
    home.assert_untouched();
}

#[test]
fn usual_program_does_nothing_for_its_agents() {
    let home = Home::new();
    let run = |arguments: &[&str]| {
        let mut command = home.usual_program(arguments);
        command.env("HANABOTTI_SESSION", "trial:1").env_remove("HANABOTTI_DB").output().unwrap()
    };
    let hook = run(&["hook"]);
    assert!(hook.status.success() && hook.stdout.is_empty() && hook.stderr.is_empty(), "{hook:?}");
    for arguments in [&["inbox"][..], &["status"], &["trial", "stop"], &["serve"]] {
        let refused = run(arguments);
        assert!(!refused.status.success() && text(&refused.stderr).contains("trying things out"), "{refused:?}");
    }
    home.assert_untouched();
}

#[test]
fn what_belongs_to_others_is_refused() {
    let home = Home::new();
    let work = home.directory.path().join("work");
    let named = ["start", "--terminal", "rex", "--folder", work.to_str().unwrap()];
    let refused = |arguments: &[&str], reason: &str| {
        let output = home.trial(arguments);
        assert!(!output.status.success() && text(&output.stderr).contains(reason), "{output:?}");
    };
    refused(&[&named[..], &["--port", "47822"]].concat(), "port of the usual hanabotti");
    refused(&[&named[..], &["--port", "47823"]].concat(), "port of the hanabotti for filming");
    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    refused(&[&named[..], &["--port", &port]].concat(), "is in use");
    refused(&["start", "--port", &home.port.to_string()], "needs --terminal and --folder");
    assert!(home.trial(&["stop"]).status.success());

    // A link to the folder of the usual one is that folder.
    std::fs::remove_dir_all(home.root()).unwrap();
    std::os::unix::fs::symlink(home.usual[0].parent().unwrap(), home.root()).unwrap();
    refused(&named, "belongs to the usual hanabotti");
    home.assert_untouched();
}
