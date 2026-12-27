//! Starts a program in a new tab of a terminal that only takes a line for the shell of the user.
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// How long the shell of a new tab may take to read its startup files.
const CHECKS: u32 = if cfg!(test) { 50 } else { 200 };
const INTERVAL: Duration = Duration::from_millis(100);

/// The name of the file with the program of a tab, and of the one in which that program tells its tab.
const RUN: &str = "run";
const TAB: &str = "tab";

/// In single quotes, a shell changes nothing.
pub(crate) fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

pub(crate) struct Program<'a> {
    pub cwd: &'a Path,
    pub environment: &'a [(&'a str, String)],
    pub command: &'a [String],
}

/// The program of a tab. Only the one who removes its file may go on, so it starts once or, after hanabotti has given
/// up, never. Its shell ends with it.
fn script(folder: &Path, key: &str, program: &Program<'_>) -> Result<String> {
    let tab = quoted(folder.join(TAB).to_str().context("the path is not UTF-8")?);
    let cwd = quoted(program.cwd.to_str().context("the path is not UTF-8")?);
    let variables = program.environment.iter().map(|(name, value)| quoted(&format!("{name}={value}")));
    let words: Vec<String> = variables.chain(program.command.iter().map(|word| quoted(word))).collect();
    let claim = format!("[ -n \"{key}\" ] && rm -- \"$0\" || exit 1\nprintf %s \"{key}\" > {tab}\n");
    Ok(format!("{claim}cd -- {cwd} || exit 1\nexec env {}\n", words.join(" ")))
}

/// Runs the program in the tab that `open` opens with a line for its shell. Returns what `key` is there, a word of the
/// shell that names the tab and is empty outside of the terminal, and the answer to `open` if there was one.
///
/// The shell of the user only gets the name of a file, because it may be one with other quotes, and a long text that is
/// typed into it may be cut. The terminal may fail to answer although the tab opened, so what counts is the word of the
/// program in it.
pub(crate) async fn start(
    key: &str,
    program: &Program<'_>,
    open: impl AsyncFnOnce(&str) -> Result<Value>,
) -> Result<(String, Option<Value>)> {
    // Only the user can read what is in it.
    let folder = tempfile::Builder::new().prefix("hanabotti-").tempdir().context("write the command")?;
    let run = folder.path().join(RUN);
    std::fs::write(&run, script(folder.path(), key, program)?)?;
    let line = format!("exec /bin/sh {}", quoted(run.to_str().context("the path is not UTF-8")?));
    let answer = match open(&line).await {
        Err(error) if std::fs::remove_file(&run).is_ok() => {
            return Err(error.context("nothing runs in the new tab, if there is one"));
        }
        opened => opened.ok(),
    };
    for _ in 0..CHECKS {
        // It is empty for a moment.
        if let Some(key) = std::fs::read_to_string(folder.path().join(TAB)).ok().filter(|key| !key.is_empty()) {
            return Ok((key, answer));
        }
        tokio::time::sleep(INTERVAL).await;
    }
    if std::fs::remove_file(&run).is_ok() {
        bail!("the shell of the new tab did not run the command");
    }
    bail!("the command runs in a new tab, but did not tell in which")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_can_claim_the_command() {
        let directory = tempfile::tempdir().unwrap();
        let (run, out) = (directory.path().join(RUN), directory.path().join("out"));
        let command = ["touch".to_string(), out.to_str().unwrap().to_string()];
        let start = |key: &str| {
            let program = Program { cwd: directory.path(), environment: &[], command: &command };
            std::fs::write(&run, script(directory.path(), "$KEY", &program).unwrap()).unwrap();
            let mut shell = std::process::Command::new("/bin/sh");
            // It has opened its file when hanabotti removes that.
            shell.args(["-c", "file=$(cat \"$0\"); [ -n \"$1\" ] && rm \"$0\"; eval \"$file\""]);
            shell.arg(&run).arg(if key.is_empty() { "late" } else { "" }).env("KEY", "tab:leaf");
            shell.output().unwrap().status.success()
        };
        assert!(!start(""));
        assert!(!out.exists() && !directory.path().join(TAB).exists());
        assert!(start("tab:leaf"));
        assert!(out.exists());
        assert_eq!(std::fs::read_to_string(directory.path().join(TAB)).unwrap(), "tab:leaf");
    }
}
