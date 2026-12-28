use super::*;
use crate::rex::tests::{calls, write_program};

pub(crate) const BLOCK: &str = "tmux:12-34:p5";
pub(crate) const PLACE: &str = "tmux:12-34:s1";
const RULE: &str = "────────────────────────";
const NO_SERVER: &str = "echo 'no server running on /tmp/x' >&2; exit 1";

/// A `tmux` that notes how it was called and runs the script.
pub(crate) fn fake_tmux(script: &str) -> (tempfile::TempDir, Tmux) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("tmux");
    let place = directory.path().display();
    write_program(&path, &format!("#!/bin/sh\nD='{place}'\nshift\necho \"$*\" >> \"$D/calls\"\n{script}\n"));
    (directory, Tmux::new(path))
}

/// Lists these panes, and shows an empty prompt in each.
pub(crate) fn listing(panes: &str) -> (tempfile::TempDir, Tmux) {
    let screen = format!("Done.\n{RULE}\n❯ \n{RULE}\n  ⏸ manual mode on");
    fake_tmux(&format!(
        "case \"$1\" in\nlist-panes) echo '{panes}' ;;\ncapture-pane) echo '{screen}\n{DIVIDER}\n{screen}' ;;\nesac"
    ))
}

#[test]
fn only_the_ids_of_tmux_are_taken() {
    assert_eq!(read_id(BLOCK, 'p'), Some(Id { server: "12-34", number: "5" }));
    assert_eq!(read_id(PLACE, 's'), Some(Id { server: "12-34", number: "1" }));
    for bad in ["tmux:12-34:s5", "tmux:12-34:p", "tmux:12-34:p5 -a", "tmux:12:p5", "tmux:-3:p5", "%5", "block:5"] {
        assert!(!is_block(bad), "{bad}");
    }
}

#[test]
fn names_hold_nothing_that_tmux_would_run() {
    assert_eq!(literal("a#(rm) #{pid} #"), "a##(rm) ##{pid} ##");
    assert_eq!(literal("one; two;"), "one; two\\;");
    assert_eq!(session_name("v1.2: a\\b\n", false), "hanabotti-v1_2_ a_b ");
    assert_eq!(session_name("Exports", true), "hanabotti-trial-Exports");
}

#[test]
fn name_that_is_taken_gets_a_number() {
    let taken = |names: &[&str]| names.iter().map(|name| ("$1".into(), name.to_string())).collect::<Vec<_>>();
    assert_eq!(free_name("a", &taken(&["b"])), "a");
    assert_eq!(free_name("a", &taken(&["a", "a-2"])), "a-3");
    assert!(is_named("a", "a") && is_named("a-3", "a"));
    assert!(!is_named("a-b", "a") && !is_named("ab", "a") && !is_named("a-", "a"));
}

#[test]
fn version_is_read_from_every_form() {
    assert_eq!(read_version("tmux 3.8\n"), Some((3, 8)));
    assert_eq!(read_version("tmux 3.2a"), Some((3, 2)));
    assert_eq!(read_version("tmux next-3.9"), Some((3, 9)));
    assert_eq!(read_version("tmux master"), None);
}

fn screen_of(prompt: &str, below: &str) -> Screen {
    let styled = format!("\x1b[38;5;2mDone.\n\x1b[39m{RULE}\n{prompt}\n{RULE}\n{below}");
    let mut plain = String::new();
    let mut rest = styled.as_str();
    while let Some((before, style)) = rest.split_once("\x1b[") {
        plain.push_str(before);
        rest = style.split_once('m').unwrap().1;
    }
    read_screen(&(plain + rest), &styled)
}

#[test]
fn only_a_dim_prompt_is_a_suggestion() {
    let idle = "  ⏸ manual mode on";
    for (prompt, expected) in [
        ("❯", Screen::Ready),
        ("❯\u{a0}\x1b[2mRun the tests\x1b[0m", Screen::Ready),
        ("❯\u{a0}\x1b[2mRun \x1b[1mthe tests\x1b[0m", Screen::Ready),
        ("❯\u{a0}Run the tests", Screen::Other),
        ("❯\u{a0}\x1b[2mRun\x1b[0m the tests", Screen::Other),
        ("❯\u{a0}\x1b[2mRun\x1b[22m the tests", Screen::Other),
        // The number belongs to a color.
        ("❯\u{a0}\x1b[38;5;2mRun the tests", Screen::Other),
        ("❯\u{a0}\x1b[38;2;2;2;2mRun the tests", Screen::Other),
        ("! ls", Screen::Other),
    ] {
        assert_eq!(screen_of(prompt, idle), expected, "{prompt:?}");
    }
    assert_eq!(screen_of("❯", "  ⏵⏵ auto mode on · esc to interrupt"), Screen::Busy);
    assert_eq!(read_screen("Do you want to proceed?\n❯ 1. Yes", ""), Screen::Other);
}

#[tokio::test]
async fn only_the_same_server_knows_whether_a_tab_is_closed() {
    for (panes, expected) in [
        ("12-34 %5 $1 @1 0 000 1", Presence::Open),
        ("12-34 %5 $1 @1 0 100 1", Presence::Open),
        ("12-34 %5 $1 @1 1 000 1", Presence::Gone),
        ("12-34 %6 $1 @1 0 000 1", Presence::Gone),
        ("12-35 %5 $1 @1 0 000 1", Presence::Unknown),
        ("13-34 %6 $1 @1 0 000 1", Presence::Unknown),
    ] {
        let (_directory, tmux) = listing(panes);
        assert_eq!(tmux.presence(BLOCK).await.unwrap(), expected, "{panes}");
    }
    let (_directory, tmux) = fake_tmux(NO_SERVER);
    assert_eq!(tmux.presence(BLOCK).await.unwrap(), Presence::Unknown);
    assert_eq!(tmux.find(BLOCK).await.unwrap(), None);
    assert!(!tmux.has_place(PLACE).await.unwrap());
    assert!(tmux.close(BLOCK).await.is_err());
    // This one may pass.
    let (_directory, tmux) = fake_tmux("echo 'server exited unexpectedly' >&2; exit 1");
    assert!(tmux.presence(BLOCK).await.is_err());
}

#[tokio::test]
async fn place_is_never_a_session_of_the_user() {
    let ours = "12-34 %5 $1 @1 0 000 1";
    let (_directory, tmux) = listing(&format!("{ours}\n12-34 %5 $9 @1 0 000 "));
    assert_eq!(tmux.find(BLOCK).await.unwrap().unwrap().place, PLACE);
    let (_directory, tmux) = listing("12-34 %5 $9 @1 0 000 ");
    assert_eq!(tmux.find(BLOCK).await.unwrap(), None);
    assert_eq!(tmux.presence(BLOCK).await.unwrap(), Presence::Open);
}

#[tokio::test]
async fn nothing_is_typed_while_the_user_reads_back_or_types_into_several_panes() {
    for state in ["100", "010", "001"] {
        let (directory, tmux) = listing(&format!("12-34 %5 $1 @1 0 {state} 1"));
        assert_eq!(tmux.screen(BLOCK).await.unwrap(), Screen::Other, "{state}");
        assert!(tmux.submit(BLOCK, "hello").await.is_err());
        let calls = calls(&directory);
        assert!(!calls.contains("buffer") && !calls.contains("send-keys"), "{calls}");
    }
    let (_directory, tmux) = listing("12-34 %5 $1 @1 0 000 1");
    assert_eq!(tmux.screen(BLOCK).await.unwrap(), Screen::Ready);
    assert_eq!(tmux.mode(BLOCK).await.unwrap().as_deref(), Some("default"));
}

#[tokio::test]
async fn trouble_names_a_missing_and_an_old_tmux_but_no_missing_server() {
    let (_directory, tmux) = fake_tmux(&format!("[ \"$1\" = -V ] && {{ echo 'tmux 3.8'; exit; }}\n{NO_SERVER}"));
    assert_eq!(tmux.trouble().await, None);
    let (_directory, tmux) = fake_tmux("echo 'tmux 3.1c'");
    assert!(tmux.trouble().await.unwrap().contains("3.2"));
    let missing = Tmux::new("/nonexistent/tmux".into()).trouble().await.unwrap();
    assert!(missing.contains("tmux_path"), "{missing}");
}

/// Ends the server of a test, also when that fails.
struct Server(Tmux);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.command(&self.0.socket).arg("kill-server").output();
    }
}

fn real_tmux(folder: &Path) -> Tmux {
    let socket = folder.join("socket").to_str().unwrap().to_string();
    let path = std::env::var_os("HANABOTTI_TEST_TMUX").map_or("/opt/homebrew/bin/tmux".into(), PathBuf::from);
    Tmux { path, socket: ["-f", "/dev/null", "-S", &socket].map(str::to_string).to_vec() }
}

/// With the real tmux, but never on the server of the user. Run it with `cargo test -- --ignored tab_works_in_a_real_tmux`.
#[tokio::test]
#[ignore = "needs tmux"]
async fn tab_works_in_a_real_tmux() {
    let directory = tempfile::tempdir().unwrap();
    let tmux = real_tmux(directory.path());
    let server = Server(tmux.clone());
    let cwd = directory.path().canonicalize().unwrap();
    let out = |name: &str| std::fs::read_to_string(directory.path().join(name)).unwrap_or_default();
    // Draws a prompt like Claude Code, puts what is pasted into it, and notes what Enter submits.
    let agent = cwd.join("agent.py");
    std::fs::write(&agent, AGENT).unwrap();
    let command = ["python3", "-I", agent.to_str().unwrap()].map(str::to_string);
    let environment = [("GREETING", "it's; \"$HOME\" #{pid}".to_string())];
    let tab =
        |place, label| Tab { label, cwd: &cwd, place, workspace: None, environment: &environment, command: &command };
    let wait = async |block: &str, wanted: Screen| {
        for _ in 0..100 {
            if tmux.screen(block).await.unwrap() == wanted {
                return;
            }
            tokio::time::sleep(ECHO_INTERVAL).await;
        }
        panic!("{:?}", tmux.read(&tmux.open_pane(block).await.unwrap()).await.unwrap());
    };

    assert_eq!(tmux.trouble().await, None);
    let name = "見本: a.b #(touch ran) #{pid};";
    let first = tmux.open(&tab(Place::New(name), name)).await.unwrap();
    wait(&first.block, Screen::Ready).await;
    let started = out("started");
    let mut started = started.lines();
    assert_eq!(started.next().unwrap(), environment[0].1);
    assert_eq!(started.next().unwrap(), cwd.to_str().unwrap());
    // What the hook of an agent finds is what `open` returned.
    let (variable, pane) = (started.next().unwrap(), started.next().unwrap());
    assert_eq!(tmux.own_block(variable, pane).as_ref(), Some(&first.block));
    assert_eq!(tmux.own_block(variable, "%99"), None);
    let sessions = tmux.sessions().await.unwrap();
    assert_eq!(sessions[0].1, session_name(name, false));
    assert_eq!(tmux.run(&["list-windows", "-a", "-F", "#{window_name}"]).await.unwrap().trim_end(), name);
    assert!(!cwd.join("ran").exists());

    // What the user opens on this server can show Japanese, also when launchd has started it.
    tmux.run(&["new-window", "-d", "-c", cwd.to_str().unwrap(), "locale charmap > new; mv new charmap"]).await.unwrap();
    while !cwd.join("charmap").exists() {
        tokio::time::sleep(ECHO_INTERVAL).await;
    }
    assert_eq!(out("charmap"), "UTF-8\n");

    // The same name again is a session of its own, and a place is used again.
    let other = tmux.open(&tab(Place::New(name), "other")).await.unwrap();
    assert_ne!(other.place, first.place);
    let second = tmux.open(&tab(Place::Existing(&first.place), "second")).await.unwrap();
    assert_eq!(second.place, first.place);
    assert!(tmux.has_place(&first.place).await.unwrap());

    // The buffer of the user stays, and nothing of ours does.
    tmux.run(&["set-buffer", "of the user"]).await.unwrap();
    tmux.submit(&first.block, "未読が; あります 'a' \"$HOME\" #{pid}").await.unwrap();
    wait(&first.block, Screen::Ready).await;
    assert_eq!(out("submitted"), "未読が; あります 'a' \"$HOME\" #{pid}\n");
    assert_eq!(tmux.run(&["list-buffers", "-F", "#{buffer_sample}"]).await.unwrap(), "of the user\n");

    // Nothing reaches a pane that the user reads back in, not even when they begin just before.
    let pane = tmux.open_pane(&first.block).await.unwrap();
    tmux.run(&["copy-mode", "-t", &pane.pane]).await.unwrap();
    assert_eq!(tmux.screen(&first.block).await.unwrap(), Screen::Other);
    assert!(tmux.submit(&first.block, "no").await.is_err() && tmux.paste(&pane, "no").await.is_err());
    assert_eq!(tmux.run(&["list-buffers", "-F", "#{buffer_sample}"]).await.unwrap(), "of the user\n");
    tmux.run(&["send-keys", "-t", &pane.pane, "-X", "cancel"]).await.unwrap();
    tmux.run(&["set-option", "-w", "-t", &pane.pane, "synchronize-panes", "on"]).await.unwrap();
    assert_eq!(tmux.screen(&first.block).await.unwrap(), Screen::Other);
    tmux.run(&["set-option", "-w", "-t", &pane.pane, "synchronize-panes", "off"]).await.unwrap();
    assert_eq!(tmux.screen(&first.block).await.unwrap(), Screen::Ready);

    // Typed text is not a suggestion.
    tmux.run(&["send-keys", "-t", &pane.pane, "-l", "draft"]).await.unwrap();
    wait(&first.block, Screen::Other).await;
    tmux.run(&["send-keys", "-t", &pane.pane, "C-u"]).await.unwrap();
    wait(&first.block, Screen::Ready).await;

    // The user shows the same windows in a session of their own.
    tmux.run(&["new-session", "-d", "-s", "user", "-t", &pane.session]).await.unwrap();
    assert_eq!(tmux.find(&first.block).await.unwrap().unwrap().place, first.place);
    tmux.run(&["kill-session", "-t", "=user"]).await.unwrap();

    // The lower half has enough room to be read, and stays when the upper one closes.
    std::fs::remove_file(cwd.join("started")).unwrap();
    tmux.split(&first.block, &cwd, &environment, &command).await.unwrap();
    while !cwd.join("started").exists() {
        tokio::time::sleep(ECHO_INTERVAL).await;
    }
    let half = {
        let started = out("started");
        let lines: Vec<&str> = started.lines().collect();
        tmux.own_block(lines[2], lines[3]).unwrap()
    };
    wait(&half, Screen::Ready).await;
    tmux.close(&first.block).await.unwrap();
    assert_eq!(tmux.presence(&first.block).await.unwrap(), Presence::Gone);
    assert_eq!(tmux.presence(&half).await.unwrap(), Presence::Open);
    tmux.close(&first.block).await.unwrap();

    let Shown::Attach { command: attach } = tmux.show(&half).await.unwrap() else { panic!("nobody looks at it") };
    assert_eq!(attach, format!("tmux attach -t '{}'", pane.session));
    assert_eq!(tmux.attach_command(&half).await.unwrap(), attach);

    // An app that shows another session changes to the one of the tab.
    let mut attach = tmux.command(&tmux.socket);
    attach.args(["attach", "-t", &format!("${}", place_id(&other.place).unwrap().number)]);
    let mut app = std::process::Command::new("/usr/bin/script");
    app.args(["-q", "/dev/null"]).arg(attach.get_program()).args(attach.get_args()).env("TERM", "xterm-256color");
    let mut app = app.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    while tmux.client().await.unwrap().is_none() {
        tokio::time::sleep(ECHO_INTERVAL).await;
    }
    assert_eq!(tmux.show(&half).await.unwrap(), Shown::Behind);
    let client = tmux.run(&["list-clients", "-F", "#{session_id} #{pane_id}"]).await.unwrap();
    assert_eq!(client.trim_end(), format!("{} {}", pane.session, tmux.open_pane(&half).await.unwrap().pane));
    // Opening a tab does not change what the user looks at.
    let quiet = tmux.open(&tab(Place::Existing(&first.place), "quiet")).await.unwrap();
    assert_eq!(tmux.run(&["list-clients", "-F", "#{session_id} #{pane_id}"]).await.unwrap(), client);
    tmux.close(&quiet.block).await.unwrap();
    app.kill().unwrap();
    app.wait().unwrap();

    tmux.rename(&first.place, name, "New").await.unwrap();
    assert!(tmux.sessions().await.unwrap().iter().any(|(_, name)| name == "hanabotti-New"));
    let windows = tmux.run(&["list-windows", "-t", &pane.session, "-F", "#{window_name}"]).await.unwrap();
    assert_eq!(windows, "New\nsecond\n");

    // A pane that only shows what a program left behind is closed.
    let left = tmux.open_pane(&second.block).await.unwrap();
    tmux.run(&["set-option", "-w", "-t", &left.pane, "remain-on-exit", "on"]).await.unwrap();
    tmux.run(&["send-keys", "-t", &left.pane, "C-d"]).await.unwrap();
    for _ in 0..50 {
        if tmux.presence(&second.block).await.unwrap() == Presence::Gone {
            break;
        }
        tokio::time::sleep(ECHO_INTERVAL).await;
    }
    assert_eq!(tmux.presence(&second.block).await.unwrap(), Presence::Gone);
    tmux.close(&second.block).await.unwrap();

    // A new server gives the same numbers again. It is not asked about the tabs of the old one.
    drop(server);
    let _server = Server(tmux.clone());
    assert_eq!(tmux.presence(&half).await.unwrap(), Presence::Unknown);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let again = tmux.open(&tab(Place::New(name), name)).await.unwrap();
    assert_eq!(again.block.rsplit(':').next(), first.block.rsplit(':').next());
    assert_eq!(tmux.presence(&first.block).await.unwrap(), Presence::Unknown);
    assert!(!tmux.has_place(&first.place).await.unwrap() && tmux.close(&first.block).await.is_err());
    assert_eq!(tmux.presence(&again.block).await.unwrap(), Presence::Open);
}

async fn until(what: &str, tmux: &Tmux, block: &str, expected: Screen) {
    let mut last = None;
    for _ in 0..160 {
        last = tmux.screen(block).await.ok();
        if last == Some(expected) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("{what}: {last:?}\n{:?}", tmux.read(&tmux.open_pane(block).await.unwrap()).await.unwrap());
}

/// Goes through what the service does with an agent. `HANABOTTI_TEST_CWD` is a folder that Claude Code trusts.
#[tokio::test]
#[ignore = "needs tmux and Claude Code"]
async fn agent_works_in_a_real_tmux() {
    let cwd = PathBuf::from(std::env::var("HANABOTTI_TEST_CWD").unwrap());
    let conversation = std::env::var("HANABOTTI_TEST_CONVERSATION").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let tmux = real_tmux(directory.path());
    let _server = Server(tmux.clone());
    let (made, pid) = (directory.path().join("made"), directory.path().join("pid"));
    // The hooks of the user must not write to the usual database.
    let environment = [("HANABOTTI_DB", directory.path().join("t.db").display().to_string())];
    let claude = "exec claude --model haiku --permission-mode default";
    let shell = |line: String| ["sh".to_string(), "-c".to_string(), line];
    let read = async |block: &str| tmux.read(&tmux.open_pane(block).await.unwrap()).await.unwrap();

    let first = shell(format!("echo $$ > {}; {claude} --session-id {conversation}", pid.display()));
    let (label, place) = ("Label", Place::New("Label"));
    let tab = Tab { label, cwd: &cwd, place, workspace: None, environment: &environment, command: &first };
    let old = tmux.open(&tab).await.unwrap().block;
    until("start", &tmux, &old, Screen::Ready).await;
    eprintln!("{:?}", read(&old).await.1);
    assert_eq!(tmux.mode(&old).await.unwrap().as_deref(), Some("default"));

    // The user is writing.
    let pane = tmux.open_pane(&old).await.unwrap().pane;
    for draft in ["half a sentence", "書きかけの文", "/he", "!ls"] {
        tmux.run(&["send-keys", "-t", &pane, "-l", draft]).await.unwrap();
        until(draft, &tmux, &old, Screen::Other).await;
        // The screen may need a moment to settle.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = typed(&read(&old).await.0);
        assert_eq!(tmux.screen(&old).await.unwrap(), Screen::Other, "{draft}");
        assert!(tmux.submit(&old, "hanabotti: news").await.is_err());
        assert_eq!(typed(&read(&old).await.0), before);
        for key in ["C-u", "BSpace", "C-u"] {
            tmux.run(&["send-keys", "-t", &pane, key]).await.unwrap();
        }
        until("cleared", &tmux, &old, Screen::Ready).await;
    }

    // Claude Code asks for permission.
    let request =
        format!("Run exactly this Bash command and nothing else: python3 -c 'print(173)' > {}", made.display());
    tmux.submit(&old, &request).await.unwrap();
    until("busy", &tmux, &old, Screen::Busy).await;
    until("permission", &tmux, &old, Screen::Other).await;
    assert!(read(&old).await.0.contains("Do you want"));
    assert!(tmux.submit(&old, "hanabotti: news").await.is_err());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(read(&old).await.0.contains("Do you want") && !made.exists());
    tmux.run(&["send-keys", "-t", &pane, "Escape"]).await.unwrap();
    until("refused", &tmux, &old, Screen::Ready).await;

    // A restart: the new half waits for the old process, and goes on with the conversation.
    let pid = std::fs::read_to_string(&pid).unwrap().trim().to_string();
    let second =
        shell(format!("while kill -0 {pid}; do sleep 0.2; done 2>/dev/null; {claude} --resume {conversation}"));
    tmux.split(&old, &cwd, &environment, &second).await.unwrap();
    let panes = tmux.panes().await.unwrap().unwrap();
    let new = panes.iter().map(block_of).find(|block| *block != old).unwrap();
    assert_eq!(tmux.screen(&old).await.unwrap(), Screen::Ready);
    tmux.close(&old).await.unwrap();
    until("resumed", &tmux, &new, Screen::Ready).await;
    assert!(read(&new).await.0.contains("173"), "the conversation shows again");
    tmux.submit(&new, "Reply with the one word: pineapple").await.unwrap();
    until("answering", &tmux, &new, Screen::Busy).await;
    until("answered", &tmux, &new, Screen::Ready).await;
    eprintln!("{:?}", read(&new).await.1);
    tmux.close(&new).await.unwrap();
    assert_eq!(tmux.presence(&new).await.unwrap(), Presence::Unknown);
}

const AGENT: &str = r#"
import os, sys, termios, tty
with open("started.new", "w") as file:
    file.write("\n".join([os.environ["GREETING"], os.getcwd(), os.environ["TMUX"], os.environ["TMUX_PANE"]]) + "\n")
os.rename("started.new", "started")
text = ""
def draw():
    rule = "─" * 30
    shown = text or "\x1b[2mRun the tests\x1b[0m"
    sys.stdout.write(f"\x1b[2J\x1b[H{rule}\r\n❯\u00a0{shown}\r\n{rule}\r\n  ⏸ manual mode on")
    sys.stdout.flush()
tty.setraw(0)
sys.stdout.write("\x1b[?2004h")
draw()
while True:
    data = os.read(0, 4096).decode()
    data = data.replace("\x1b[200~", "").replace("\x1b[201~", "")
    for one in data:
        if one == "\x04":
            sys.exit()
        elif one == "\x15":
            text = ""
        elif one == "\r":
            with open("submitted", "a") as file:
                file.write(text + "\n")
            text = ""
        else:
            text += one
    draw()
"#;

#[tokio::test]
async fn escape_goes_only_to_a_pane_that_takes_input() {
    let (directory, tmux) = listing("12-34 %5 $1 @1 0 000 1");
    assert!(tmux.text(BLOCK).await.unwrap().contains(RULE));
    // This server runs no command, so the answer that it was sent never comes.
    let _ = tmux.press_escape(BLOCK).await;
    let calls = calls(&directory);
    assert!(calls.contains("send-keys -t %5 Escape") && calls.contains(TAKES_INPUT), "{calls}");
}
