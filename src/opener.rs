//! Opens the thing an item is about.
use anyhow::{Result, bail};
use tokio::process::Command;

use crate::terminal::{Shown, Terminal};
use crate::tmux;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenCommand {
    Url(String),
    Tab(String),
}

/// Accepts https URLs and the ids of tabs only, because the target comes from received messages.
pub fn parse_target(target: &str) -> Option<OpenCommand> {
    if let Some(id) = target.strip_prefix("block:").or_else(|| target.strip_prefix("cmux:")) {
        let is_id = !id.is_empty() && id.chars().all(|character| character.is_ascii_alphanumeric() || character == '-');
        return is_id.then(|| OpenCommand::Tab(target.to_string()));
    }
    if let Some(key) = target.strip_prefix("orca:") {
        let is_id = |part: &str| !part.is_empty() && part.chars().all(|one| one.is_ascii_alphanumeric() || one == '-');
        let is_key = key.split_once(':').is_some_and(|(tab, leaf)| is_id(tab) && is_id(leaf));
        return is_key.then(|| OpenCommand::Tab(target.to_string()));
    }
    if tmux::is_id(target) {
        return tmux::is_block(target).then(|| OpenCommand::Tab(target.to_string()));
    }
    let is_url = target.starts_with("https://") && !target.contains(|c: char| c.is_whitespace() || c.is_control());
    is_url.then(|| OpenCommand::Url(target.to_string()))
}

pub async fn open<T: Terminal>(command: &OpenCommand, terminal: &T) -> Result<Shown> {
    match command {
        OpenCommand::Url(url) => run(Command::new("/usr/bin/open").arg(url)).await.map(|()| Shown::Front),
        OpenCommand::Tab(block) => terminal.show(block).await,
    }
}

async fn run(command: &mut Command) -> Result<()> {
    let output = command.output().await?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_and_blocks_can_be_opened() {
        for bad in [
            "http://x",
            "file:///etc/passwd",
            "javascript:1",
            "block:a;rm",
            "block:",
            "cmux:",
            "cmux:a;rm",
            "orca:a",
            "orca:a:",
            "orca:a:b:c",
            "orca:a:b;rm",
            "tmux:",
            "tmux:5",
            "tmux:12-34:s5",
            "tmux:12-34:p",
            "tmux:12:p5",
            "tmux:12-34:p5;rm",
            "-a Calculator",
            "https://x y",
            "",
        ] {
            assert_eq!(parse_target(bad), None, "{bad}");
        }
        assert_eq!(parse_target("https://x.test/a?b=1#c"), Some(OpenCommand::Url("https://x.test/a?b=1#c".into())));
        assert_eq!(parse_target("block:01a-f"), Some(OpenCommand::Tab("block:01a-f".into())));
        assert_eq!(parse_target("cmux:01A-f"), Some(OpenCommand::Tab("cmux:01A-f".into())));
        assert_eq!(parse_target("tmux:12-34:p5"), Some(OpenCommand::Tab("tmux:12-34:p5".into())));
        assert_eq!(parse_target("orca:01a-f:2b"), Some(OpenCommand::Tab("orca:01a-f:2b".into())));
    }
}
