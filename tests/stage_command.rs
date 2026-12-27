//! Runs the real program in a home with data of its own, which has to stay as it is.
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use tempfile::TempDir;

struct Home {
    directory: TempDir,
    usual: [PathBuf; 2],
    port: u16,
}

/// Ends the program when a test fails in the middle.
struct Filming(Child);

impl Drop for Filming {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Home {
    fn new() -> Home {
        let directory = tempfile::tempdir().unwrap();
        let usual = ["Library/Application Support/hanabotti/hanabotti.db", ".config/hanabotti/config.toml"]
            .map(|path| directory.path().join(path));
        for path in &usual {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            // Whoever opens one of them fails, because it is neither a database nor a list of settings.
            std::fs::write(path, "= nobody reads this").unwrap();
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        Home { directory, usual, port }
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hanabotti"));
        command.arg("stage").args(arguments).env("HOME", self.directory.path());
        command.env_remove("HANABOTTI_DB").env_remove("HANABOTTI_PORT");
        command
    }

    fn run(&self, arguments: &[&str]) -> Output {
        self.command(arguments).output().unwrap()
    }

    /// Returns once the page can be opened.
    fn start(&self, scene: &str) -> Filming {
        let port = self.port.to_string();
        let mut command = self.command(&["start", scene, "--port", &port]);
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
        let filming = Filming(child);
        assert_eq!(line.trim(), format!("http://127.0.0.1:{port}/"));
        filming
    }

    fn folder(&self) -> PathBuf {
        self.directory.path().join("Library/Caches/hanabotti-stage")
    }

    fn assert_untouched(&self) {
        for path in &self.usual {
            assert_eq!(std::fs::read_to_string(path).unwrap(), "= nobody reads this");
            assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        }
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn is_listening(port: u16) -> bool {
    TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok()
}

#[test]
fn it_starts_goes_on_starts_again_and_ends() {
    let home = Home::new();
    let mut first = home.start("S1");
    let next = home.run(&["next"]);
    assert!(next.status.success() && text(&next.stdout).contains("質問が届く"), "{next:?}");
    let next = home.run(&["next"]);
    assert!(!next.status.success() && text(&next.stderr).contains("アプリで質問に答える"), "{next:?}");

    let mut second = home.start("S7");
    assert!(first.0.wait().unwrap().success());
    assert!(home.folder().join("stage.db").exists());

    let stop = home.run(&["stop"]);
    assert!(stop.status.success(), "{stop:?}");
    assert!(second.0.wait().unwrap().success());
    assert!(!home.folder().exists() && !is_listening(home.port));
    let again = home.run(&["stop"]);
    assert!(again.status.success(), "{again:?}");
    assert!(!home.run(&["next"]).status.success());
    home.assert_untouched();
}

#[test]
fn what_a_crash_left_does_not_matter() {
    let home = Home::new();
    drop(home.start("S1"));
    assert!(home.folder().join("stage.db").exists());
    let _second = home.start("S1");
    assert!(home.run(&["stop"]).status.success());
    home.assert_untouched();
}

#[test]
fn it_refuses_what_belongs_to_others() {
    let home = Home::new();
    let usual: &Path = home.usual[0].parent().unwrap();
    let refused = |arguments: &[&str], reason: &str| {
        let output = home.run(arguments);
        assert!(!output.status.success() && text(&output.stderr).contains(reason), "{output:?}");
    };
    refused(&["start", "--folder", usual.to_str().unwrap()], "belongs to the usual hanabotti");
    refused(&["start", "--port", "47822"], "port of the usual hanabotti");
    // A marker there does not make it a place for filming.
    let marker = usual.join("hanabotti-stage.json");
    std::fs::write(&marker, format!("{{\"port\":{},\"token\":\"x\"}}", home.port)).unwrap();
    std::fs::write(usual.join("app-key"), "key").unwrap();
    for action in ["start", "next", "stop"] {
        refused(&[action, "--folder", usual.to_str().unwrap()], "belongs to the usual hanabotti");
        refused(&[action, "--folder", usual.join("film").to_str().unwrap()], "belongs to the usual hanabotti");
    }
    if cfg!(target_os = "macos") {
        let other_case = usual.to_str().unwrap().replace("hanabotti", "HANABOTTI");
        refused(&["stop", "--folder", &other_case], "belongs to the usual hanabotti");
    }
    assert_eq!(std::fs::read_to_string(usual.join("app-key")).unwrap(), "key");
    std::fs::remove_file(&marker).unwrap();
    std::fs::remove_file(usual.join("app-key")).unwrap();
    let settings = home.usual[1].parent().unwrap();
    refused(&["start", "--folder", settings.to_str().unwrap()], "files that are not for filming");
    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    refused(&["start", "--port", &port], "is in use");
    assert!(!home.folder().exists());
    home.assert_untouched();
}
