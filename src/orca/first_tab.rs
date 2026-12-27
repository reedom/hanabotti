//! The tab with a shell that Orca opens together with a new worktree. The agent gets a tab of its own, so nobody needs
//! this one, but only a tab that nobody has used may go.
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;

use super::{LIST_LIMIT, Orca, leaf_of, selector, text};

const INTERVAL: Duration = Duration::from_millis(100);
const PROGRAM_LIMIT: Duration = Duration::from_secs(5);

/// The tab as it was when its shell got to the first prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FirstTab {
    /// The number that Orca gave to the shell. Another shell in the same tab gets another one.
    incarnation: String,
    shell: Shell,
}

/// A shell that waits at its prompt. Whoever types changes `read_at`, and what runs in it changes `written_at`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Shell {
    pid: u32,
    started: String,
    device: String,
    read_at: (i64, i64),
    written_at: (i64, i64),
}

/// Where the system tells about shells, because Orca does not.
#[derive(Debug, Clone)]
pub(super) struct System {
    lsof: PathBuf,
    ps: PathBuf,
    stty: PathBuf,
    devices: PathBuf,
    /// How long a new shell may take to get to its prompt. The agent waits for it.
    prompt_limit: Duration,
}

impl Default for System {
    fn default() -> System {
        System {
            lsof: "/usr/sbin/lsof".into(),
            ps: "/bin/ps".into(),
            stty: "/bin/stty".into(),
            devices: "/dev".into(),
            prompt_limit: Duration::from_secs(5),
        }
    }
}

/// What the program says. It fails when there is nothing to tell, so that is an empty answer.
async fn ask(program: &Path, arguments: &[&str]) -> Result<String> {
    let mut command = Command::new(program);
    // The time of the start is compared as text.
    command.args(arguments).env("LC_ALL", "C").stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(PROGRAM_LIMIT, command.output()).await;
    let output = output.with_context(|| format!("{} took too long", program.display()))?;
    let output = output.with_context(|| format!("run {}", program.display()))?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

impl System {
    /// The only program that runs in the folder.
    async fn only_program_in(&self, folder: &Path) -> Result<Option<u32>> {
        let folder = folder.to_str().context("the path is not UTF-8")?;
        let found = ask(&self.lsof, &["-t", "-a", "-d", "cwd", folder]).await?;
        let mut pids = found.lines();
        let (Some(pid), None) = (pids.next(), pids.next()) else { return Ok(None) };
        Ok(Some(pid.trim().parse().context("lsof named no process")?))
    }

    /// None unless the shell waits for the user to write a command.
    async fn waiting_shell(&self, pid: u32) -> Result<Option<Shell>> {
        let told = ask(&self.ps, &["-o", "pgid=,tpgid=,tty=,lstart=", "-p", &pid.to_string()]).await?;
        let words: Vec<&str> = told.split_whitespace().collect();
        let [group, foreground, device, started @ ..] = words.as_slice() else { return Ok(None) };
        let is_device = device.starts_with("tty") && device.chars().all(|letter| letter.is_ascii_alphanumeric());
        if group != foreground || !is_device || started.is_empty() {
            return Ok(None);
        }
        let path = self.devices.join(device);
        let modes = ask(&self.stty, &["-a", "-f", path.to_str().context("the path is not UTF-8")?]).await?;
        // A shell takes every key by itself while it edits a command, and gives that up before it runs one.
        if !modes.split_whitespace().any(|mode| mode == "-icanon") {
            return Ok(None);
        }
        let times = std::fs::metadata(&path).with_context(|| format!("look at {}", path.display()))?;
        Ok(Some(Shell {
            pid,
            started: started.join(" "),
            device: device.to_string(),
            read_at: (times.atime(), times.atime_nsec()),
            written_at: (times.mtime(), times.mtime_nsec()),
        }))
    }
}

impl Orca {
    /// The number of the only terminal in the worktree.
    async fn only_terminal_in(&self, root: &Path) -> Result<String> {
        let answer = self.run(&["terminal", "list", "--worktree", &selector(root)?, "--limit", LIST_LIMIT]).await?;
        match answer["result"]["terminals"].as_array().context("orca listed no terminals")?.as_slice() {
            [only] => text(&only["incarnationId"], "number of the shell"),
            all => bail!("orca opened {} tabs with the worktree", all.len()),
        }
    }

    /// The first tab of a worktree that Orca has just made, once its shell waits at the prompt. Fails when anything
    /// about it is unclear.
    pub(crate) async fn first_tab(&self, root: &Path) -> Result<FirstTab> {
        // Nobody else can have opened one yet.
        let incarnation = self.only_terminal_in(root).await?;
        let mut last = None;
        let begun = Instant::now();
        while begun.elapsed() < self.system.prompt_limit {
            let shell = match self.system.only_program_in(root).await? {
                Some(pid) => self.system.waiting_shell(pid).await?,
                None => None,
            };
            // The prompt may still be on its way when the shell begins to wait.
            if let Some(shell) = shell.clone().filter(|_| shell == last) {
                if self.only_terminal_in(root).await? != incarnation {
                    bail!("another shell runs in it");
                }
                return Ok(FirstTab { incarnation, shell });
            }
            last = shell;
            tokio::time::sleep(INTERVAL).await;
        }
        bail!("its shell did not get to a prompt")
    }

    /// Closes the first tab if nobody has used it and the tab `agent` is open, so that the workspace never loses its
    /// last one. Fails with the reason why it stays.
    pub(crate) async fn close_first_tab(&self, first: &FirstTab, agent: &str) -> Result<()> {
        let answer = self.run(&["terminal", "list", "--limit", LIST_LIMIT]).await?;
        let rows = answer["result"]["terminals"].as_array().context("orca listed no terminals")?;
        let open = |key: &str, value: &str| rows.iter().find(|row| row[key] == value && row["connected"] == true);
        if open("leafId", leaf_of(agent)?).is_none() {
            bail!("the tab of the agent is not open");
        }
        let row: &Value = open("incarnationId", &first.incarnation).context("it is not open any more")?;
        let handle = text(&row["handle"], "handle")?;
        if self.system.waiting_shell(first.shell.pid).await?.as_ref() != Some(&first.shell) {
            bail!("somebody may have used it");
        }
        self.run(&["terminal", "close", "--terminal", &handle]).await.map(|_| ())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::rex::tests::write_program;

    /// A shell in the folder of the fake Orca. Each file there holds what one program tells about it.
    pub(crate) struct FakeShell {
        folder: PathBuf,
    }

    impl FakeShell {
        /// It waits at its first prompt.
        pub(crate) fn new(folder: &Path, orca: &mut Orca, prompt_limit: Duration) -> FakeShell {
            let program = |name: &str| {
                let path = folder.join(name);
                write_program(&path, &format!("#!/bin/sh\nshift $(($# - 1))\ncat '{}'.txt\n", path.display()));
                path
            };
            orca.system = System {
                lsof: program("lsof"),
                ps: program("ps"),
                stty: program("stty"),
                devices: folder.into(),
                prompt_limit,
            };
            let shell = FakeShell { folder: folder.into() };
            shell.tells("lsof", "77\n");
            shell.tells("ps", "   77    77 ttys001  Sun Dec 27 13:31:21 2026\n");
            shell.tells("stty", "speed 9600 baud;\nlflags: -icanon isig iexten -echo\n");
            std::fs::write(folder.join("ttys001"), "").unwrap();
            shell
        }

        pub(crate) fn tells(&self, program: &str, text: &str) {
            std::fs::write(self.folder.join(format!("{program}.txt")), text).unwrap();
        }

        /// The shell reads the key and shows it.
        pub(crate) fn gets_a_key(&self) {
            let times = std::fs::FileTimes::new().set_accessed(SystemTime::now() + Duration::from_secs(5));
            std::fs::File::options().write(true).open(self.folder.join("ttys001")).unwrap().set_times(times).unwrap();
        }
    }

    #[tokio::test]
    async fn only_a_shell_that_edits_a_command_waits() {
        let (directory, mut orca) = crate::orca::tests::fake_orca("");
        let shell = FakeShell::new(directory.path(), &mut orca, Duration::ZERO);
        let known = orca.system.waiting_shell(77).await.unwrap().unwrap();
        assert_eq!((known.pid, known.device.as_str()), (77, "ttys001"));
        assert_eq!(orca.system.waiting_shell(77).await.unwrap().unwrap(), known);

        shell.gets_a_key();
        assert_ne!(orca.system.waiting_shell(77).await.unwrap().unwrap(), known);
        for (program, text) in [
            ("ps", ""),
            ("ps", "   77    99 ttys001  Sun Dec 27 13:31:21 2026"),
            ("ps", "   77    77 ??  Sun Dec 27 13:31:21 2026"),
            ("ps", "   77    77 tty/../x  Sun Dec 27 13:31:21 2026"),
            ("stty", "lflags: icanon isig iexten echo"),
        ] {
            let shell = FakeShell::new(directory.path(), &mut orca, Duration::ZERO);
            shell.tells(program, text);
            assert_eq!(orca.system.waiting_shell(77).await.unwrap(), None, "{program}: {text}");
        }
    }
}
