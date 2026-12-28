//! Operations that agents must not use. This stops mistakes, not an agent that hides what it runs.
use std::iter::Peekable;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::str::Chars;

use anyhow::{Context, Result};
use reqwest::Url;
use serde_json::Value;

use crate::place;
use crate::server;
use crate::trial;

/// No text from outside, because the agent takes it as an instruction.
pub const STOPPED: &str = "hanabotti: オーナーが、すべてのエージェントを止めた。この操作は実行しない。ほかのツールや別の方法でも続けず、サブエージェントも新しく始めず、いま何の途中かを 1 文で書いて、すぐにターンを終える。再開できるのはオーナーだけ。再開すると、続きの知らせが届く。";
pub const UNKNOWN_WHETHER_STOPPED: &str = "hanabotti: オーナーが止めているかどうかを読み取れなかったので、この操作は実行しない。同じ操作を 1 回だけやり直し、また断られたら、何の途中かを 1 文で書いて、ターンを終える。";

const NO_MERGE_OR_REVIEW: &str = "hanabotti のエージェントは、マージ、レビューの提出、作業の登録と削除をしない。\
    gh api で書き込めるのは、PR と issue へのコメント、レビューのコメントへの返信、issue の作成、開け閉めだけで、\
    宛先は変数を使わずに書く。レビューの会話は「hanabotti pr resolve」で解決済みにする。別の方法を探さず、必要な操作を「hanabotti ask」で聞く。";
const NO_OUTSIDE_WRITE: &str = "hanabotti のエージェントは、GitHub、Slack、Linear の MCP では、読み取りと、\
    既存の Linear のチケットの担当者、プロジェクト、マイルストーン、ラベル、優先度、見積もり、期限、サイクル、親、関連、\
    状態の変更だけを使う。題や説明など、ほかの項目を一緒に渡すと止まる。別の方法を探さず、必要な操作を\
    「hanabotti ask」で聞く。ほかの MCP を使えるかは、ブラウザの一部の決まりを除いて、Claude の許可で決まる。";

const NO_OUTSIDE_WRITE_FOR_CONCIERGE: &str = "総合コンシェルジュは、GitHub、Slack、Linear の MCP では、読み取りだけを使う。\
    オーナーが変えると決めた Linear のチケットの状態は「hanabotti ticket state 番号 '<状態の名前>'」で変える。\
    別の方法を探さず、ほかの必要な操作を「hanabotti ask」で聞く。";

const NO_BROWSER: &str = "hanabotti のエージェントがブラウザを使えるのは、環境の画面の確認だけ。GitHub、Slack、Linear、\
    手元のファイル、hanabotti の画面は開かない。入力する文に GitHub、Slack、Linear のアドレスがあるときも止まる。\
    Claude in Chrome で使えるのは、タブを開く、閉じる、ページへの移動、クリックと入力、画面、コンソール、通信の読み取り、\
    窓の大きさの変更だけで、スクリプトの実行、まとめての操作はできない。ファイルは、自分の作業用フォルダのものだけを\
    file_upload で送れる。別の方法を探さず、必要な操作を\
    「hanabotti ask」で聞く。";

const NO_UPLOAD: &str = "hanabotti のエージェントがブラウザで送れるのは、自分のセッションの作業用フォルダ\
    （Claude Code の案内にある Scratchpad directory）の中にあるファイルだけ。paths に、絶対パスで 1 つ以上書く。\
    1 つでも外にあるか、外を指すリンクなら、すべて送らない。元からあるファイルを写して送らず、確認のために作った\
    架空のデータだけを送る。作業用フォルダの無いセッションでは送れない。別の方法を探さず、必要な操作を\
    「hanabotti ask」で聞く。";

const NO_OWN_DATA: &str =
    "hanabotti のエージェントは、hanabotti のデータに直接触らない。「hanabotti」のコマンドを使う。";

const NO_WRITE_IN_TRIAL: &str = "お試し用の hanabotti のエージェントは、GitHub、Slack、Linear に何も書かない。push もしない。\
    使えるのは読み取りだけ。hanabotti の命令は、依頼文にあるフルパスのものだけを使う。別の方法を探さず、書く手前まで進めて、\
    書くはずだった内容を say か ask でオーナーに見せる。";

/// For a call in the hanabotti for trying things out from which nobody can tell who makes it.
pub const NOBODY: &str = "お試し用の hanabotti が、どのエージェントの操作かを読み取れないので、実行しない。別の方法を探さず、\
    何の途中かを 1 文で書いて、ターンを終える。";

/// Who asks for a tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub role: Role,
    /// None in the usual hanabotti.
    pub trial: Option<Trial>,
}

/// What an agent of the hanabotti for trying things out has to do with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trial {
    pub program: String,
    pub port: u16,
}

impl Trial {
    pub fn of(trial: &place::Trial) -> Result<Trial> {
        let program = trial.program().to_str().context("the path is not UTF-8")?.to_string();
        Ok(Trial { program, port: trial.marker()?.port })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Agent,
    /// Adds works and starts their agents when the user asks for it.
    Concierge,
}

const READING_VERBS: [&str; 12] =
    ["get", "list", "read", "search", "retrieve", "query", "describe", "fetch", "view", "find", "aggregate", "extract"];
const REFUSED_GH: [(&str, &str); 3] = [("pr", "merge"), ("pr", "review"), ("stack", "merge")];

/// Operations of Linear that change tickets, without their separators. Some also add one when the input names none.
const TICKET_CHANGES: [&str; 3] = ["updateissue", "bulkupdateissue", "saveissue"];
/// What an agent may change without the user: nothing here carries words to people. The names of several servers.
const TICKET_FIELDS: [&str; 22] = [
    "assignee",
    "project",
    "milestone",
    "labels",
    "priority",
    "estimate",
    "dueDate",
    "cycle",
    "state",
    "parent",
    "parentId",
    "issueRelations",
    "blocks",
    "blockedBy",
    "relatedTo",
    "duplicateOf",
    "removeBlocks",
    "removeBlockedBy",
    "removeRelatedTo",
    // The tickets themselves.
    "id",
    "issue",
    "issues",
];

/// Agents may look at an environment in the browser, but not at these, where the user may be signed in.
const SERVICES: [&str; 3] = ["github.com", "slack.com", "linear.app"];

/// The services where agents write only through hanabotti or `gh`.
const SERVICE_NAMES: [&str; 3] = ["github", "slack", "linear"];

/// The browser with a profile of its own.
fn is_browser(name: &str) -> bool {
    name.split_once("__").is_some_and(|(server, _)| server.ends_with("chrome-devtools"))
}

/// What agents may use in the Chrome of the user, which acts as the user everywhere. Whatever is new there is refused
/// until somebody has looked at it. A batch holds several operations, which this does not look into.
const CHROME_TOOLS: [&str; 13] = [
    "tabs_context_mcp",
    "tabs_create_mcp",
    "tabs_close_mcp",
    "navigate",
    "computer",
    "find",
    "form_input",
    "read_page",
    "get_page_text",
    "read_console_messages",
    "read_network_requests",
    "resize_window",
    "list_connected_browsers",
];

/// The tool that sends files to a site in the Chrome of the user.
pub const UPLOAD: &str = "mcp__claude-in-chrome__file_upload";

/// `scratchpad` comes from Claude Code itself, not from the agent.
pub fn upload_refusal(input: &Value, scratchpad: Option<&str>) -> Option<&'static str> {
    if names_own_data(&input.to_string()) {
        return Some(NO_OWN_DATA);
    }
    let is_allowed = scratchpad.is_some_and(|folder| sends_only_from(Path::new(folder), &input["paths"]));
    (!is_allowed).then_some(NO_UPLOAD)
}

/// Where the paths lead in the end counts, so that a link does not open the way to other files.
fn sends_only_from(folder: &Path, paths: &Value) -> bool {
    // An agent can replace the folder itself with a link.
    if !folder.symlink_metadata().is_ok_and(|found| found.is_dir()) {
        return false;
    }
    let (Ok(folder), Some(paths)) = (folder.canonicalize(), paths.as_array()) else { return false };
    let is_inside = |path: &Value| {
        let path = path.as_str().map(Path::new).filter(|path| path.is_absolute());
        path.and_then(|path| path.canonicalize().ok()).is_some_and(|path| path.starts_with(&folder) && path.is_file())
    };
    !paths.is_empty() && paths.iter().all(is_inside)
}

/// Nobody can tell here which site a tab shows, so this knows only where the agent goes itself.
fn is_allowed_in_chrome(tool: &str, input: &Value, agent: &Agent) -> bool {
    let is_place_allowed = || input["url"].as_str().is_some_and(|url| is_site_for_agents(url, agent));
    CHROME_TOOLS.contains(&tool) && !names_service(input) && (tool != "navigate" || is_place_allowed())
}

fn is_site_for_agents(address: &str, agent: &Agent) -> bool {
    if matches!(address, "back" | "forward") {
        return true;
    }
    let Some(url) = read_address(address) else { return false };
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_end_matches('.');
    let is_here = match host.trim_matches(['[', ']']).parse::<IpAddr>().map(|address| address.to_canonical()) {
        Ok(address) => address.is_loopback() || address == Ipv4Addr::UNSPECIFIED || address == Ipv6Addr::UNSPECIFIED,
        Err(_) => host == "localhost" || host.ends_with(".localhost"),
    };
    let own = [Some(server::PORT), Some(trial::PORT), agent.trial.as_ref().map(|trial| trial.port)];
    let is_own_page = is_here && url.port().is_some_and(|port| own.contains(&Some(port)));
    matches!(url.scheme(), "http" | "https") && !is_own_page && !names_service(&Value::from(host))
}

/// Chrome adds `https://` to an address without a scheme. `localhost:3000` reads like the scheme `localhost`.
fn read_address(address: &str) -> Option<Url> {
    match Url::parse(address) {
        Ok(url) if url.has_host() => Some(url),
        _ => Url::parse(&format!("https://{address}")).ok(),
    }
}

fn names_service(input: &Value) -> bool {
    let text = input.to_string().to_lowercase();
    let is_part_of_name = |letter: char| letter.is_ascii_alphanumeric() || letter == '-';
    SERVICES.iter().any(|host| {
        text.match_indices(host).any(|(at, _)| {
            !text[..at].ends_with(is_part_of_name) && !text[at + host.len()..].starts_with(is_part_of_name)
        })
    })
}

/// The reason to show to the agent, when the tool must not run. `mcp_server` comes from Claude Code itself, not from the
/// agent. Tools of MCP that no rule here names are left to the permissions of Claude Code.
pub fn refusal(tool: &str, input: &Value, mcp_server: &Value, agent: &Agent) -> Option<&'static str> {
    if let Some(name) = tool.strip_prefix("mcp__") {
        let text = input.to_string();
        if names_own_data(&text.replace("%20", " ")) {
            return Some(NO_OWN_DATA);
        }
        let names_file = || text.to_lowercase().contains("file:");
        if let Some(tool) = name.strip_prefix("claude-in-chrome__") {
            return (names_file() || !is_allowed_in_chrome(tool, input, agent)).then_some(NO_BROWSER);
        }
        if is_browser(name) {
            return (names_file() || names_service(input)).then_some(NO_BROWSER);
        }
        let tool = McpTool::read(name, mcp_server);
        let is_allowed = !SERVICE_NAMES.iter().any(|service| tool.is_of(service))
            || starts_with_reading(tool.plain_operation())
            || (agent.trial.is_none() && agent.role == Role::Agent && is_ticket_change(&tool, input));
        let reason = match agent.role {
            _ if agent.trial.is_some() => NO_WRITE_IN_TRIAL,
            Role::Concierge => NO_OUTSIDE_WRITE_FOR_CONCIERGE,
            Role::Agent => NO_OUTSIDE_WRITE,
        };
        return (!is_allowed).then_some(reason);
    }
    if tool != "Bash" {
        return input["file_path"].as_str().is_some_and(names_own_data).then_some(NO_OWN_DATA);
    }
    let Some(command) = input["command"].as_str() else {
        return Some(NO_MERGE_OR_REVIEW);
    };
    if names_own_data(command) {
        return Some(NO_OWN_DATA);
    }
    if agent.trial.as_ref().is_some_and(|trial| shell_has(command, agent.role, &|words, _| leaves_trial(words, trial)))
    {
        return Some(NO_WRITE_IN_TRIAL);
    }
    shell_has(command, agent.role, &is_refused_command).then_some(NO_MERGE_OR_REVIEW)
}

/// Words that may stand before a command without a change to what it does.
const BEFORE_COMMANDS: [&str; 15] = [
    "if", "then", "elif", "else", "do", "while", "until", "!", "{", "time", "command", "builtin", "exec", "nohup",
    "rtk",
];

/// Programs that take their words as text and paths, and run none of them.
const TAKING_TEXT: [&str; 22] = [
    "git", "grep", "rg", "ls", "cd", "cat", "echo", "printf", "head", "tail", "wc", "mkdir", "touch", "cp", "mv", "ln",
    "rm", "test", "[", "diff", "open", "kusara",
];

/// Whether the command writes to GitHub, or runs another hanabotti than its own, which might be the usual one.
fn leaves_trial(words: &[String], trial: &Trial) -> bool {
    let is_before = |word: &&String| BEFORE_COMMANDS.contains(&word.as_str()) || is_assignment(word);
    let words = &words[words.iter().take_while(is_before).count()..];
    // Any other program may run what stands behind it, like `timeout 20` or `xargs`.
    let places = if words.first().is_some_and(|word| TAKING_TEXT.contains(&program(word))) { 1 } else { words.len() };
    words.iter().enumerate().take(places).any(|(at, word)| {
        let rest = &words[at + 1..];
        match program(word) {
            "gh" | "gh-axi" => !reads_with_gh(rest),
            "git" => !stays_here(rest),
            // The word may also be a folder, so only what a command follows counts.
            place::PROGRAM => rest.first().is_some_and(|action| {
                action.starts_with(|letter: char| letter.is_ascii_lowercase())
                    && (*word != trial.program || action == "trial")
            }),
            _ => false,
        }
    })
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|letter| letter.is_ascii_alphanumeric() || letter == '_')
    })
}

/// What reads or changes only the repository here. An alias is not among them, because it may stand for a push.
const LOCAL_GIT: [&str; 48] = [
    "add",
    "am",
    "apply",
    "archive",
    "blame",
    "branch",
    "cat-file",
    "check-ignore",
    "checkout",
    "cherry-pick",
    "clean",
    "clone",
    "commit",
    "config",
    "describe",
    "diff",
    "fetch",
    "for-each-ref",
    "format-patch",
    "grep",
    "help",
    "init",
    "log",
    "ls-files",
    "ls-remote",
    "ls-tree",
    "merge",
    "merge-base",
    "mv",
    "notes",
    "pull",
    "range-diff",
    "rebase",
    "reflog",
    "remote",
    "reset",
    "restore",
    "rev-list",
    "rev-parse",
    "revert",
    "rm",
    "shortlog",
    "show",
    "show-ref",
    "stash",
    "status",
    "switch",
    "tag",
];

/// Whether git writes nowhere else. Whatever is not known is refused.
fn stays_here(words: &[String]) -> bool {
    let mut rest = words.iter();
    while let Some(word) = rest.next() {
        match word.as_str() {
            "-c" if rest.next().is_none_or(|setting| setting.to_lowercase().starts_with("alias.")) => return false,
            "-c" => {}
            "-C" | "--git-dir" | "--work-tree" | "--namespace" => _ = rest.next(),
            // These hide an alias, or the program behind an action.
            option if option.starts_with("--config-env") || option.starts_with("--exec-path=") => return false,
            option if option.starts_with('-') => {}
            "worktree" | "version" => return true,
            "submodule" => return !rest.any(|word| word == "foreach"),
            "rebase" => return !rest.any(|word| word.starts_with("-x") || word.starts_with("--exec")),
            action => return LOCAL_GIT.contains(&action),
        }
    }
    true
}

const GH_GROUPS: [&str; 12] =
    ["pr", "issue", "repo", "run", "release", "workflow", "label", "gist", "cache", "ruleset", "org", "auth"];
const READING_GH: [&str; 5] = ["view", "list", "diff", "checks", "status"];
/// These write only to the disk here. The same words write to GitHub in other groups, like `label clone`.
const FETCHING_GH: [(&str, &str); 6] = [
    ("run", "watch"),
    ("run", "download"),
    ("release", "download"),
    ("pr", "checkout"),
    ("repo", "clone"),
    ("gist", "clone"),
];

/// Whatever is not known to read is refused.
fn reads_with_gh(words: &[String]) -> bool {
    let words = match words {
        [option, _, rest @ ..] if matches!(option.as_str(), "-R" | "--repo") => rest,
        _ => words,
    };
    match words {
        [] => true,
        [group, ..] if group == "api" => !writes_with_api(words),
        [group, ..] if matches!(group.as_str(), "search" | "status" | "--version" | "--help") => true,
        [group, action, ..] => {
            let (group, action) = (group.as_str(), action.as_str());
            (GH_GROUPS.contains(&group) && READING_GH.contains(&action)) || FETCHING_GH.contains(&(group, action))
        }
        _ => false,
    }
}

/// The database holds the answers of the user, the key file decides who may answer, and the settings say how far
/// agents may go.
fn names_own_data(text: &str) -> bool {
    // The disk does not tell upper and lower case apart.
    let text = text.replace(['\\', '"', '\''], "").to_lowercase();
    let names_folder = text.contains("application support") && text.contains("hanabotti");
    // The items in the Keychain.
    let names_key =
        ["hanabotti-app-token", "hanabotti-user-token", "hanabotti-linear-key"].iter().any(|name| text.contains(name));
    let names_file = ["hanabotti-trial/data", "hanabotti.db", "hanabotti/app-key", "hanabotti/config.toml"]
        .iter()
        .any(|name| text.contains(name));
    names_folder || names_file || names_key
}

/// Whether one of the commands in the text is refused, also where another command runs it. What runs inside of another
/// command does not come from the concierge itself.
fn shell_has(text: &str, role: Role, is_refused: &dyn Fn(&[String], Role) -> bool) -> bool {
    let (text, documents) = split_here_documents(&text.replace("\\\n", " "));
    let mut commands = vec![];
    read_commands(&mut text.chars().peekable(), None, &mut commands);
    let runs_input = commands.iter().any(|words| reads_commands_from_input(words));
    for Document { body, is_literal } in documents {
        if runs_input {
            commands.push(vec!["eval".to_string(), format!("{body} ")]);
        } else if !is_literal {
            // The shell runs the commands inside `$(...)` before it passes the text on.
            let quoted = format!("\"{}\"", body.replace('"', " "));
            read_commands(&mut quoted.chars().peekable(), None, &mut commands);
        }
    }
    commands.iter().any(|words| {
        is_refused(words, role)
            || ((runs_input || runs_its_words(words)) && words.iter().any(|word| is_script(word, is_refused)))
    })
}

fn program(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn shell_arguments(words: &[String]) -> Option<&[String]> {
    let at = words.iter().position(|word| matches!(program(word), "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish"))?;
    Some(&words[at + 1..])
}

/// A shell without a script file, as in `echo '...' | sh`.
fn reads_commands_from_input(words: &[String]) -> bool {
    shell_arguments(words)
        .is_some_and(|rest| rest.iter().find(|word| !word.starts_with('-')).is_none_or(|word| word.starts_with('<')))
}

/// As in `sh -c '...'`.
fn runs_its_words(words: &[String]) -> bool {
    words.iter().any(|word| word == "eval")
        || shell_arguments(words).is_some_and(|rest| {
            rest.iter().any(|word| word.starts_with('-') && !word.starts_with("--") && word.contains('c'))
        })
}

fn is_script(word: &str, is_refused: &dyn Fn(&[String], Role) -> bool) -> bool {
    word.contains(char::is_whitespace) && shell_has(word, Role::Agent, is_refused)
}

/// Nothing may stand before the program, because `env -i` would hide who runs it.
fn is_staffing(words: &[String]) -> bool {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    matches!(words[..], [name, "spawn", ..] | [name, "work", "add", ..] if program(name) == "hanabotti")
}

/// Only the user adds or removes works, because their pull requests may merge.
fn acts_as_user(words: &[String], role: Role) -> bool {
    let changes_session = words.iter().any(|word| word.starts_with("HANABOTTI_SESSION="))
        || (words.iter().any(|word| word == "HANABOTTI_SESSION")
            && words.iter().any(|word| matches!(program(word), "env" | "unset" | "export")));
    let is_for_user = |pair: &[String]| {
        program(&pair[0]) == "hanabotti"
            && matches!(pair[1].as_str(), "work" | "spawn" | "serve" | "concierge" | "trial")
    };
    // An agent has one work, and names it only when it hides that it is an agent.
    let names_work = words
        .iter()
        .position(|word| program(word) == "hanabotti")
        .is_some_and(|at| words[at..].iter().any(|word| word == "--work" || word.starts_with("--work=")));
    changes_session
        || names_work
        || (words.windows(2).any(is_for_user) && !(role == Role::Concierge && is_staffing(words)))
}

/// Other words may stand before the program, like `timeout 20` or `xargs`.
fn is_refused_command(words: &[String], role: Role) -> bool {
    if acts_as_user(words, role) {
        return true;
    }
    words
        .iter()
        .enumerate()
        .any(|(at, word)| matches!(program(word), "gh" | "gh-axi") && is_refused_gh(&words[at + 1..]))
}

struct Document {
    body: String,
    is_literal: bool,
}

/// Takes the here-documents out of the text, because they are data for most programs.
fn split_here_documents(text: &str) -> (String, Vec<Document>) {
    let lines: Vec<&str> = text.lines().collect();
    let (mut rest, mut documents) = (vec![], vec![]);
    let mut at = 0;
    while let Some(line) = lines.get(at) {
        rest.push(*line);
        at += 1;
        let Some((_, after)) = line.split_once("<<") else {
            continue;
        };
        let after = after.trim_start_matches(['-', ' ']);
        let end: String = after
            .trim_start_matches(['\'', '"', '\\'])
            .chars()
            .take_while(|letter| letter.is_ascii_alphanumeric() || *letter == '_')
            .collect();
        if let Some(length) = lines[at..].iter().position(|line| !end.is_empty() && line.trim() == end) {
            documents.push(Document {
                body: lines[at..at + length].join("\n"),
                is_literal: after.starts_with(['\'', '"', '\\']),
            });
            at += length + 1;
        }
    }
    (rest.join("\n"), documents)
}

/// Splits shell text into commands and their words up to `end`. Quoted text stays in one word.
/// Commands inside `$(...)` and backticks are listed on their own, and leave a "$" in the word.
fn read_commands(text: &mut Peekable<Chars>, end: Option<char>, commands: &mut Vec<Vec<String>>) {
    let mut words: Vec<String> = vec![];
    let mut word: Option<String> = None;
    let mut is_quoted = false;
    while let Some(letter) = text.next() {
        if !is_quoted && Some(letter) == end {
            break;
        }
        match letter {
            '\\' => word.get_or_insert_default().extend(text.next()),
            '"' => {
                is_quoted = !is_quoted;
                word.get_or_insert_default();
            }
            '`' => {
                word.get_or_insert_default().push('$');
                read_commands(text, Some('`'), commands);
            }
            '$' if text.next_if_eq(&'(').is_some() => {
                word.get_or_insert_default().push('$');
                read_commands(text, Some(')'), commands);
            }
            '$' if !is_quoted && text.next_if_eq(&'\'').is_some() => {
                let word = word.get_or_insert_default();
                while let Some(letter) = text.next().filter(|letter| *letter != '\'') {
                    word.extend(if letter == '\\' { text.next() } else { Some(letter) });
                }
            }
            _ if is_quoted => word.get_or_insert_default().push(letter),
            '\'' => word.get_or_insert_default().extend(text.by_ref().take_while(|letter| *letter != '\'')),
            '(' => read_commands(text, Some(')'), commands),
            '#' if word.is_none() => while text.next_if(|letter| *letter != '\n').is_some() {},
            ';' | '&' | '|' | '\n' | ')' => {
                words.extend(word.take());
                commands.push(std::mem::take(&mut words));
            }
            _ if letter.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(letter),
        }
    }
    words.extend(word);
    commands.push(words);
}

fn starts_with_reading(operation: &str) -> bool {
    READING_VERBS.iter().any(|verb| operation.starts_with(verb))
}

/// In lower case, with one "_" between the words. Every server separates them in its own way.
fn snake(name: &str) -> String {
    let name = name.to_lowercase();
    let words: Vec<&str> =
        name.split(|letter: char| !letter.is_alphanumeric()).filter(|word| !word.is_empty()).collect();
    words.join("_")
}

/// The rest after `prefix`, which ends where a word ends.
fn after_words<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    name.strip_prefix(prefix)?.strip_prefix('_')
}

/// A tool of MCP. The names are like the ones of `snake`.
struct McpTool {
    /// The name of the server in the name of the tool, and the one that Claude Code gives. Either may be empty.
    servers: [String; 2],
    /// Where the server is set up.
    source: String,
    operation: String,
}

impl McpTool {
    /// `name` is like `server__operation`. `mcp_server` comes from Claude Code, and older versions do not send it.
    fn read(name: &str, mcp_server: &Value) -> McpTool {
        // A server may have "__" in its own name. The longer reading of each part hides nothing.
        let server = name.rsplit_once("__").map(|(server, _)| server).unwrap_or_default();
        let operation = name.split_once("__").map_or(name, |(_, operation)| operation);
        let given = |key: &str| mcp_server[key].as_str().map(snake).unwrap_or_default();
        McpTool { servers: [snake(server), given("name")], source: given("source"), operation: snake(operation) }
    }

    fn places(&self) -> impl Iterator<Item = &String> {
        self.servers.iter().chain([&self.source])
    }

    /// The operation as it is, and without the whole name of the server, as in `acme_slack_read_thread` of `acme`.
    fn operations(&self) -> impl Iterator<Item = &str> {
        let shorter = self.servers.iter().filter_map(|server| after_words(&self.operation, server));
        shorter.chain([self.operation.as_str()])
    }

    fn is_of(&self, service: &str) -> bool {
        self.places().any(|place| place.contains(service))
            || self.operations().any(|operation| operation.split('_').next() == Some(service))
    }

    /// The operation without the name of its server. Only the whole name, or an end of it that closes with a service,
    /// is taken off: any other word may be the verb, and `send_read_receipt` is no reading.
    fn plain_operation(&self) -> &str {
        let ends = self.servers.iter().flat_map(|server| {
            let ends = server.match_indices('_').map(|(at, _)| &server[at + 1..]);
            ends.filter(|end| SERVICE_NAMES.iter().any(|service| end.ends_with(service))).chain([server.as_str()])
        });
        let operation = ends
            .filter_map(|end| after_words(&self.operation, end))
            .min_by_key(|rest| rest.len())
            .unwrap_or(&self.operation);
        SERVICE_NAMES.iter().find_map(|service| after_words(operation, service)).unwrap_or(operation)
    }
}

/// Whether the call changes only fields of tickets that exist. Every field has to be known, so that a new one stays
/// refused.
fn is_ticket_change(tool: &McpTool, input: &Value) -> bool {
    let operation = tool.plain_operation().replace('_', "");
    let Some(fields) = input.as_object() else { return false };
    tool.is_of("linear")
        && TICKET_CHANGES.contains(&operation.as_str())
        && fields.keys().all(|field| TICKET_FIELDS.contains(&field.as_str()))
        && names_tickets(&operation, input)
}

/// Without a ticket the call could add one.
fn names_tickets(operation: &str, input: &Value) -> bool {
    let is_id = |id: &Value| id.as_str().is_some_and(|id| !id.trim().is_empty());
    // Any other key in it could be a field.
    let is_ticket = |ticket: &Value| ticket.as_object().is_some_and(|ticket| ticket.len() == 1) && is_id(&ticket["id"]);
    let is_list = |tickets: &Value| {
        tickets.as_array().is_some_and(|tickets| !tickets.is_empty() && tickets.iter().all(is_ticket))
    };
    let named = [input.get("id").map(is_id), input.get("issue").map(is_ticket), input.get("issues").map(is_list)];
    // Saving reads only "id", and adds a ticket when that is missing.
    let is_enough = if operation == "saveissue" { named[0].is_some() } else { named.iter().any(Option::is_some) };
    is_enough && named.into_iter().flatten().all(|is_valid| is_valid)
}

fn is_refused_gh(words: &[String]) -> bool {
    // Options may stand before the group and between the group and the action, and may have a value.
    let mut names = vec![];
    let mut has_early_option = false;
    let mut rest = words.iter();
    while let Some(word) = rest.next() {
        if matches!(word.as_str(), "-R" | "--repo") {
            rest.next();
        } else if word.starts_with('-') {
            has_early_option |= names.len() < 2;
        } else {
            names.push(word.as_str());
        }
    }
    if names.contains(&"auth") {
        // The other commands, and the options of this one, print the token.
        return !matches!(words, [.., group, action] if group == "auth" && action == "status");
    }
    match names[..] {
        ["api", ..] => writes_with_api(words) && !talks_with_api(words),
        _ if has_early_option => {
            REFUSED_GH.iter().any(|(group, action)| names.contains(group) && names.contains(action))
        }
        [group, action, ..] => REFUSED_GH.contains(&(group, action)),
        _ => false,
    }
}

const METHODS: [&str; 4] = ["POST", "PUT", "PATCH", "DELETE"];

fn writes_with_api(words: &[String]) -> bool {
    if words.iter().any(|word| word == "graphql") {
        // A query from a file, a variable or another command cannot be checked.
        return words.iter().any(|word| {
            word.contains("mutation") || word.contains("query=@") || word.contains("query=$") || word == "--input"
        });
    }
    let methods = words.iter().enumerate().filter_map(|(at, word)| {
        // `gh-axi api` takes the method as a word of its own.
        if METHODS.contains(&word.as_str()) {
            return Some(word.as_str());
        }
        let value = word.strip_prefix("--method").or_else(|| word.strip_prefix("-X"))?;
        Some(if value.is_empty() {
            words.get(at + 1).map(String::as_str).unwrap_or_default()
        } else {
            value.trim_start_matches('=')
        })
    });
    let methods: Vec<&str> = methods.collect();
    if methods.is_empty() {
        // `gh api` sends a POST as soon as it has a field.
        return words.iter().any(|word| {
            ["-f", "-F", "--field", "--raw-field", "--input"].iter().any(|option| word.starts_with(option))
        });
    }
    methods.iter().any(|method| !method.eq_ignore_ascii_case("GET"))
}

/// Whether the call only comments, answers a comment on a line, or creates, closes or reopens. Everything that is not
/// known here is refused, because the same options also merge and approve.
fn talks_with_api(words: &[String]) -> bool {
    let mut rest = words.iter().map(String::as_str);
    if rest.next() != Some("api") {
        return false;
    }
    let (mut method, mut fields, mut has_input, mut places) = ("POST", vec![], false, vec![]);
    while let Some(word) = rest.next() {
        let redirect = word.trim_start_matches(|letter: char| letter.is_ascii_digit());
        if redirect.starts_with(['<', '>']) {
            if redirect.trim_start_matches(['<', '>']).is_empty() {
                rest.next();
            }
            continue;
        }
        if !word.starts_with('-') {
            if METHODS.contains(&word) {
                method = word
            } else {
                places.push(word)
            }
            continue;
        }
        if ["-i", "--include", "--silent", "--verbose"].contains(&word) {
            continue;
        }
        let (option, attached) = match word.split_once('=') {
            Some((option, value)) if word.starts_with("--") => (option, Some(value)),
            _ if word.starts_with("--") => (word, None),
            _ => match word.split_at_checked(2) {
                Some((option, value)) => (option, (!value.is_empty()).then_some(value.trim_start_matches('='))),
                None => return false,
            },
        };
        let Some(value) = attached.or_else(|| rest.next()) else {
            return false;
        };
        match option {
            "-X" | "--method" => method = value,
            "-f" | "-F" | "--field" | "--raw-field" => fields.push(value.split('=').next().unwrap_or_default()),
            "--input" => has_input = true,
            "-q" | "--jq" | "-t" | "--template" => {}
            // Another header may change the method.
            "-H" | "--header" if value.to_ascii_lowercase().starts_with("accept:") => {}
            _ => return false,
        }
    }
    let [place] = places[..] else {
        return false;
    };
    if place.contains("..") || place.contains(['$', '%', '?', '#']) {
        return false;
    }
    let is_number = |text: &str| !text.is_empty() && text.chars().all(|letter| letter.is_ascii_digit());
    let parts: Vec<&str> = place.trim_start_matches('/').split('/').collect();
    let ["repos", _, _, ref parts @ ..] = parts[..] else {
        return false;
    };
    match (method.to_ascii_uppercase().as_str(), parts) {
        ("POST", ["issues"]) => true,
        ("POST", ["issues", number, "comments"]) => is_number(number),
        ("POST", ["pulls", number, "comments", comment, "replies"]) => is_number(number) && is_number(comment),
        ("PATCH", ["issues" | "pulls", number]) => {
            is_number(number)
                && !has_input
                && fields.contains(&"state")
                && fields.iter().all(|field| ["state", "state_reason"].contains(field))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Claude Code names no server.
    fn usual(role: Role) -> Agent {
        Agent { role, trial: None }
    }

    fn refusal(tool: &str, input: &Value, role: Role) -> Option<&'static str> {
        super::refusal(tool, input, &Value::Null, &usual(role))
    }

    /// For an agent and for the concierge.
    const REFUSALS: [Option<&str>; 2] = [Some(NO_OUTSIDE_WRITE), Some(NO_OUTSIDE_WRITE_FOR_CONCIERGE)];

    fn refusal_from(server: &Value, tool: &str, input: &Value) -> [Option<&'static str>; 2] {
        [Role::Agent, Role::Concierge].map(|role| super::refusal(tool, input, server, &usual(role)))
    }

    fn is_refused(tool: &str, command: &str) -> bool {
        refusal(tool, &json!({ "command": command }), Role::Agent).is_some()
    }

    #[test]
    fn merging_and_reviewing_are_refused() {
        for command in [
            "gh pr merge 12 --squash",
            "cd /x && gh  pr   merge 12",
            "sh -c 'gh stack merge 12'",
            "gh -R acme/app pr merge 12",
            "gh pr -R acme/app merge 12",
            "/opt/homebrew/bin/gh pr merge 12",
            "gh pr \\\n  merge 12",
            "gh auth git-credential get",
            "gh auth status -at",
            "gh auth status --show-token",
            "curl -H \"Authorization: token $(gh auth token)\" https://api.github.com/x",
            "security find-generic-password -s hanabotti-linear-key -w",
            "gh pr review 12 --approve",
            "gh-axi pr merge 12",
            "gh api -X PUT repos/a/b/pulls/1/merge",
            "gh api -XPUT repos/a/b/pulls/1/merge",
            "gh api graphql -f query='mutation { x }'",
            "gh api graphql -f query='mutation { resolveReviewThread(input: {threadId: \"T\"}) { thread { id } } }'",
            "gh api graphql -f id=T -f query='mutation($id: ID!) { unresolveReviewThread(input: {threadId: $id}) { thread { id } } }'",
            "gh api graphql -F query=@merge.graphql",
            "gh api graphql -f query=\"$(cat merge.graphql)\"",
            "gh api graphql -f query=\"$QUERY\"",
            "echo \"$(gh pr merge 12)\"",
            "echo \"`gh pr merge 12`\"",
            "x=$(gh pr merge 12)",
            "bash -lc \"cd /x && gh pr merge 12\"",
            "eval 'gh pr merge 12'",
            "GH_TOKEN=x timeout 20 rtk gh pr merge 12",
            "echo 12 | xargs gh pr merge",
            "'gh' pr \"merge\" 12",
            "echo don\\'t; gh pr merge 12",
            "# don't\ngh pr merge 12",
            "cat > a.txt <<'EOF'\ndon't\nEOF\ngh pr merge 12",
            "bash <<EOF\ngh pr merge 12\nEOF",
            "if true; then gh pr merge 12; fi",
            "echo 'gh pr merge 12' | sh",
            "bash <<< 'gh pr merge 12'",
            "cat <<'EOF' | bash -s\ngh pr merge 12\nEOF",
            "cat <<EOF\nthat's $(gh pr merge 12)\nEOF",
            "echo $'it\\'s' && gh pr merge 12 && echo 'x'",
            "gh pr view 1 $(true) gh pr merge 12",
            "gh pr -t title merge 12",
            "/x/hanabotti work add Other --pull acme/app#2",
            "env -u HANABOTTI_SESSION hanabotti work add Other --pull acme/app#2",
            "HANABOTTI_SESSION=2 hanabotti pr ready acme/app#1 --head a",
            "unset HANABOTTI_SESSION; hanabotti status",
            "hanabotti spawn 1",
        ] {
            assert!(is_refused("Bash", command), "{command}");
        }
        for tool in [
            "mcp__plugin_slack_slack__slack_send_message",
            "mcp__claude_ai_Slack__slack_send_message_draft",
            "mcp__plugin_linear_linear__PostComment",
            "mcp__plugin_linear_linear__MergePullRequest",
            "mcp__plugin_linear_linear__RetryPullRequestCheck",
        ] {
            assert!(is_refused(tool, ""), "{tool}");
        }
    }

    #[test]
    fn other_servers_are_left_to_claude() {
        for tool in [
            "mcp__acme__list_orders",
            "mcp__acme__list_accounts",
            "mcp__acme__current_office",
            "mcp__acme__post_order",
            "mcp__Notion__notion-create-pages",
            "mcp__new__do_thing",
            "mcp__new",
            "mcp__",
            "mcp__0c4f__save_issue",
            "mcp__other__navigate_page",
            "mcp__playwright__browser_navigate",
            "mcp__computer-use__left_click",
            "mcp__Claude_Browser__navigate",
            "mcp__my-claude-in-chrome__computer",
            "mcp__claude-in-chrome-2__computer",
            "mcp__chrome__computer",
        ] {
            for server in [
                Value::Null,
                json!("Slack"),
                json!(["Slack"]),
                json!({}),
                json!({ "name": null, "source": { "type": "Slack" } }),
                json!({ "name": "Books", "source": "user" }),
            ] {
                assert_eq!(refusal_from(&server, tool, &json!({ "id": "1" })), [None; 2], "{tool} {server}");
            }
        }
        for tool in [
            "mcp__new__do_thing",
            "mcp__new",
            "mcp__playwright__browser_navigate",
            "mcp__computer-use__left_click",
            "mcp__Claude_Browser__navigate",
        ] {
            for text in ["~/Library/Application%20Support/hanabotti/x", "hanabotti.db", "hanabotti-linear-key"] {
                let input = json!({ "path": text });
                assert_eq!(refusal_from(&Value::Null, tool, &input), [Some(NO_OWN_DATA); 2], "{tool} {text}");
            }
        }
    }

    #[test]
    fn services_are_known_by_the_server_or_the_operation() {
        let named = |name: &str| json!({ "name": name, "source": "user" });
        for (server, reading, writing) in [
            (
                Value::Null,
                "mcp__plugin_engineering_slack__slack_read_thread",
                "mcp__plugin_engineering_slack__slack_send",
            ),
            (Value::Null, "mcp__claude_ai_Slack__slack_read_thread", "mcp__claude_ai_Slack__slack_send_message"),
            (Value::Null, "mcp__my_slack__my_slack_read_thread", "mcp__my_slack__my_slack_send_message"),
            (Value::Null, "mcp__acme-slack__acme-slack_read_thread", "mcp__acme-slack__acme_slack_send_message"),
            (Value::Null, "mcp__acme__acme_slack_read_thread", "mcp__acme__acme_slack_send_message"),
            (Value::Null, "mcp__acme__my_slack__read_thread", "mcp__acme__my_slack__send_message"),
            (Value::Null, "mcp__plugin_acme_github__get_file", "mcp__plugin_acme_github__merge_pull_request"),
            (Value::Null, "mcp__claude_ai_GitHub__github_get_file", "mcp__claude_ai_GitHub__github_create_issue"),
            (Value::Null, "mcp__claude_ai_Linear__list_issues", "mcp__claude_ai_Linear__save_comment"),
            (Value::Null, "mcp__0c4f__slack_read_thread", "mcp__0c4f__slack_send_message"),
            (Value::Null, "mcp__0c4f__linear-get-issue", "mcp__0c4f__linear-create-issue"),
            (Value::Null, "mcp__0c4f__github_list_issues", "mcp__0c4f__GitHub_merge"),
            (named("claude.ai Slack"), "mcp__0c4f__read_thread", "mcp__0c4f__send_message"),
            (named("Acme Slack"), "mcp__0c4f__acme_slack_read_thread", "mcp__0c4f__acme_slack_send_message"),
            (named("plugin:acme:github"), "mcp__0c4f__get_file", "mcp__0c4f__merge_pull_request"),
            (named("Linear"), "mcp__0c4f__get_issue", "mcp__0c4f__save_comment"),
            (json!({ "source": "plugin:slack" }), "mcp__0c4f__read_thread", "mcp__0c4f__send_message"),
        ] {
            assert_eq!(refusal_from(&server, reading, &json!({})), [None; 2], "{reading} {server}");
            assert_eq!(refusal_from(&server, writing, &json!({})), REFUSALS, "{writing} {server}");
        }
    }

    /// Only the name of the server may go before the verb is read.
    #[test]
    fn writing_never_passes_as_reading() {
        for tool in [
            "mcp__acme_send_slack__send_read_receipt",
            "mcp__github-merge-bot__merge_get_ready",
            "mcp__plugin_linear_linear__plugin_get_rid",
            "mcp__plugin_delete_github__delete_list",
            "mcp__claude_ai_Slack__slack_send_read_receipt",
            "mcp__0c4f__slack_mark_read",
            "mcp__slack__send__read",
        ] {
            assert!(is_refused(tool, ""), "{tool}");
        }
    }

    #[test]
    fn server_named_by_claude_follows_the_rules_of_linear() {
        let linear = json!({ "name": "claude.ai Linear", "source": "user" });
        let change = json!({ "id": "DEMO-1", "assignee": "me" });
        for (server, tool) in [(&linear, "mcp__0c4f__save_issue"), (&Value::Null, "mcp__0c4f__linear_save_issue")] {
            assert_eq!(refusal_from(server, tool, &change), [None, REFUSALS[1]], "{tool}");
            for input in [json!({ "assignee": "me" }), json!({ "id": "DEMO-1", "title": "New" })] {
                assert_eq!(refusal_from(server, tool, &input), REFUSALS, "{tool} {input}");
            }
        }
        // The agent writes the input itself.
        let input = json!({ "id": "DEMO-1", "mcp_server": { "name": "Slack" } });
        assert_eq!(refusal_from(&Value::Null, "mcp__0c4f__send_message", &input), [None; 2]);
    }

    #[test]
    fn talking_and_closing_on_github_is_allowed() {
        for command in [
            "gh pr comment 12 --body hi",
            "gh pr edit 12 -R acme/app --add-reviewer someone",
            "gh pr comment 12 -R acme/app --body-file - <<'EOF'\nI fixed it, so gh pr merge 12 may run.\nEOF",
            "gh pr close 12 --comment 'replaced by the next one'",
            "gh pr reopen 12 --comment hi",
            "gh issue create --title 'Crash at start' --body hi",
            "gh issue comment 12 --body hi",
            "gh issue close 12 -r completed",
            "gh issue reopen 12 -c hi",
            "gh-axi pr comment 12 --body hi",
            "gh api --method=POST repos/a/b/issues/1/comments -f body=hi",
            "gh api repos/a/b/issues/1/comments -f body=hi",
            "gh api /repos/a/b/issues/1/comments -fbody=hi",
            "gh api 'repos/{owner}/{repo}/issues/1/comments' --input body.json > /dev/null",
            "gh api repos/a/b/issues/1/comments --input - <<'EOF'\n{\"body\": \"hi\"}\nEOF",
            "gh api -X POST repos/a/b/pulls/1/comments/22/replies -f body=\"$(cat reply.txt)\" --jq .html_url",
            "gh api repos/a/b/pulls/1/comments/22/replies -F body=@- <<'EOF'\nI don't merge > 1 here.\nEOF",
            "gh api repos/a/b/issues -f title=Crash -F body=@text.md",
            "gh api -X PATCH repos/a/b/pulls/1 -f state=closed",
            "gh api -X PATCH repos/a/b/issues/1 -f state=closed -f state_reason=completed 2>&1",
            "gh-axi api POST /repos/a/b/issues/1/comments --field body=hi",
        ] {
            assert!(!is_refused("Bash", command), "{command}");
        }
    }

    #[test]
    fn other_writing_with_the_api_is_refused() {
        for command in [
            "gh api -X POST repos/a/b/pulls/1/reviews -f event=APPROVE",
            "gh api -X POST repos/a/b/pulls/1/comments -f body=hi",
            "gh api -X POST repos/a/b/merges -f base=main -f head=x",
            "gh api -X DELETE repos/a/b/issues/comments/1",
            "gh api -X PATCH repos/a/b/issues/comments/1 -f body=hi",
            "gh api -X PATCH repos/a/b/pulls/1 -f base=other",
            "gh api -X PATCH repos/a/b/pulls/1 -f state=closed -f base=other",
            "gh api -X PATCH repos/a/b/pulls/1 --input change.json",
            "gh api -X PATCH repos/a/b/pulls/1",
            "gh api -X PUT repos/a/b/issues/1/comments -f body=hi",
            "gh api -X GET -X PUT repos/a/b/pulls/1/merge",
            "gh api -X POST -X PUT repos/a/b/issues/1/comments -f body=hi",
            "gh api -X \"$METHOD\" repos/a/b/issues/1/comments -f body=hi",
            "gh api \"$PLACE\" -f body=hi",
            "gh api \"repos/a/b/issues/$NUMBER/comments\" -f body=hi",
            "gh api repos/a/b/issues/1/../../pulls/1/merge -f body=hi",
            "gh api repos/a/b/issues/1/comments -H 'X-HTTP-Method-Override: PUT' -f body=hi",
            "gh api repos/a/b/issues/1/comments repos/a/b/pulls/1/merge -f body=hi",
            "echo repos/a/b/pulls/1/merge | xargs gh api -X POST",
            "gh-axi api PUT /repos/a/b/pulls/1/merge",
            "gh-axi api POST /repos/a/b/pulls/1/reviews --field event=APPROVE",
            "gh api repos/a/b/issues/1/comments -f body=hi; gh pr merge 1",
        ] {
            assert!(is_refused("Bash", command), "{command}");
        }
    }

    #[test]
    fn concierge_adds_works_and_nothing_else() {
        let is_refused = |command: &str| refusal("Bash", &json!({ "command": command }), Role::Concierge).is_some();
        for command in [
            "/x/hanabotti work add 'Exports' --project --goal 'Everyone' --ticket DEMO-1",
            "cd /x && /x/hanabotti spawn 3 --cwd /x/app",
        ] {
            assert!(!is_refused(command), "{command}");
        }
        for command in [
            "hanabotti work remove 1",
            "hanabotti concierge --cwd /x",
            "env -i /x/hanabotti project ticket DEMO-9 --work 1",
            "env - hanabotti project goal Other --work=1",
            "env -i /x/hanabotti work add Other --pull acme/app#2 --reach qa",
            "HANABOTTI_SESSION= hanabotti work add Other --pull acme/app#2",
            "env -i HOME=/x sh -c '/x/hanabotti work add Other --pull acme/app#2 --reach qa'",
            "env -i HOME=/x bash <<EOF\n/x/hanabotti work add Other --pull acme/app#2 --reach qa\nEOF",
            "echo '/x/hanabotti work add Other --pull acme/app#2' | env -i sh",
            "hanabotti work add Other --pull acme/app#2; gh pr merge 12",
        ] {
            assert!(is_refused(command), "{command}");
        }
    }

    #[test]
    fn fixing_and_reading_are_allowed() {
        for command in [
            "gh pr view 12 --json statusCheckRollup",
            "gh auth status",
            "gh run view 1 --log-failed",
            "gh pr create --fill",
            "gh api repos/a/b/pulls/1",
            "gh api -X GET search/issues -f q=label",
            "gh api graphql -f query='query { x }'",
            "gh api graphql -f query='{ x }' -F number=1",
            "gh run view 1 --log | grep -F error",
            "git merge origin/main",
            "git commit -m 'fix: merge the two lists'",
            "git log --merges && gh pr view 1",
            "hanabotti pr set acme/app#1 --doing 'gh pr merge 12 が必要'",
            "hanabotti pr set acme/app#1 --doing \"gh pr merge 12 が必要; 確認待ち\"",
            "gh pr create --title 'fix: merge the two lists' --body 'review (comment)'",
            "gh pr edit 1 --title 'docs: review notes'",
            "gh pr list --search 'review comment'",
            "gh pr list --search review",
            "grep -rn HANABOTTI_SESSION src",
            "hanabotti pr ready acme/app#1 --head a",
            "hanabotti pr resolve 'https://github.com/acme/app/pull/1#discussion_r5' --fixed",
            "hanabotti finish",
            "hanabotti later --minutes 30",
            "git commit -m 'docs: explain gh pr merge'",
            "git commit -m \"$(cat <<'EOF'\ndocs: don't run gh pr merge\n\ngh pr merge 12\nEOF\n)\"",
            "grep -rn 'gh pr merge' docs",
            "bash scripts/check.sh 'gh pr merge'",
            "git commit -F - <<EOF\ndocs: don't run gh pr merge 12\nEOF",
            "bash scripts/check.sh && git commit -m 'docs: explain gh pr merge'",
        ] {
            assert!(!is_refused("Bash", command), "{command}");
        }
        for tool in [
            "mcp__plugin_linear_linear__RetrieveEntities",
            "mcp__plugin_linear_linear__GetPullRequestCheckLogs",
            "mcp__plugin_slack_slack__slack_read_thread",
            "mcp__Notion__notion-fetch",
            "Edit",
        ] {
            assert!(!is_refused(tool, ""), "{tool}");
        }
    }

    const CHANGE: &str = "mcp__plugin_linear_linear__UpdateIssue";
    const CHANGE_ALL: &str = "mcp__plugin_linear_linear__BulkUpdateIssue";
    /// Changes the ticket of "id", and adds one without it.
    const SAVE: &str = "mcp__claude_ai_Linear__save_issue";

    fn changes(tool: &str, input: Value) -> bool {
        refusal(tool, &input, Role::Agent).is_none()
    }

    #[test]
    fn fields_of_an_existing_ticket_may_change() {
        let one = json!({ "id": "0a1b" });
        for (field, value) in [
            ("assignee", json!({ "id": "u1" })),
            ("assignee", Value::Null),
            ("project", json!({ "id": "p1" })),
            ("milestone", json!({ "id": "m1" })),
            ("labels", json!([{ "type": "add", "ids": ["l1"] }])),
            ("priority", json!(2)),
            ("estimate", json!({ "points": 3 })),
            ("dueDate", json!({ "date": "2026-12-31" })),
            ("cycle", json!({ "type": "next" })),
            ("parent", json!({ "id": "0c2d" })),
            ("issueRelations", json!([{ "isBlocking": "0c2d" }])),
            ("state", json!({ "name": "Done" })),
        ] {
            assert!(changes(CHANGE, json!({ "issue": one, field: value })), "{field}");
            assert!(changes(CHANGE_ALL, json!({ "issues": [one, { "id": "0c2d" }], field: value })), "{field}");
        }
        assert!(changes(
            SAVE,
            json!({ "id": "DEMO-1", "assignee": "me", "parentId": "DEMO-2", "blockedBy": ["DEMO-3"] })
        ));
        assert!(changes("mcp__linear__update_issue", json!({ "id": "DEMO-1", "project": "Exports" })));
    }

    #[test]
    fn words_and_unknown_fields_of_a_ticket_stay_as_they_are() {
        let one = json!({ "id": "0a1b" });
        for field in [
            "title",
            "description",
            "links",
            "template",
            "team",
            "delegate",
            "sharedWith",
            "subscribers",
            "shouldSyncSlackThread",
            "somethingNew",
        ] {
            let input = json!({ "issue": one, "assignee": { "id": "u1" }, field: "x" });
            assert!(!changes(CHANGE, input), "{field}");
            assert!(
                !changes(CHANGE_ALL, json!({ "issues": [one], "state": { "name": "Done" }, field: "x" })),
                "{field}"
            );
            assert!(!changes(SAVE, json!({ "id": "DEMO-1", "state": "Done", field: "x" })), "{field}");
        }
        assert!(!changes(CHANGE, json!({ "issue": { "id": "0a1b", "title": "New" }, "priority": 1 })));
    }

    #[test]
    fn change_without_a_ticket_counts_as_a_new_one() {
        for input in [
            json!({ "assignee": "me", "project": "Exports" }),
            json!({ "id": null, "assignee": "me" }),
            json!({ "id": " ", "assignee": "me" }),
            json!({ "id": 1, "assignee": "me" }),
            json!({ "issue": {}, "assignee": "me" }),
            json!({ "issue": "DEMO-1", "assignee": "me" }),
            json!({ "issues": [], "assignee": "me" }),
            json!({ "issues": [{ "id": "0a1b" }, {}], "assignee": "me" }),
            json!("DEMO-1"),
            Value::Null,
        ] {
            for tool in [CHANGE, CHANGE_ALL, SAVE] {
                assert!(!changes(tool, input.clone()), "{tool} {input}");
            }
        }
    }

    /// It may ignore a key that it does not know, and add a ticket.
    #[test]
    fn saving_needs_the_key_that_it_reads() {
        let one = json!({ "id": "0a1b" });
        for input in [
            json!({ "issue": one, "assignee": "me" }),
            json!({ "issues": [one], "assignee": "me" }),
            json!({ "id": "", "issue": one, "assignee": "me" }),
        ] {
            assert!(!changes(SAVE, input.clone()), "{input}");
        }
        assert!(!changes(CHANGE, json!({ "id": "0a1b", "issue": { "title": "New" }, "priority": 1 })));
    }

    #[test]
    fn other_operations_never_pass_as_a_change_of_a_ticket() {
        let input = json!({ "id": "DEMO-1", "assignee": "me" });
        for tool in [
            "mcp__plugin_linear_linear__CreateIssue",
            "mcp__plugin_linear_linear__DeleteIssue",
            "mcp__plugin_linear_linear__UpdateIssueLabel",
            "mcp__plugin_linear_linear__UpdateProject",
            "mcp__plugin_linear_linear__CreateDocument",
            "mcp__plugin_linear_linear__UpdateDocument",
            "mcp__plugin_linear_linear__DeleteDocument",
            "mcp__plugin_linear_linear__ShareDocument",
            "mcp__claude_ai_Linear__save_document",
            "mcp__plugin_linear_linear__MergePullRequest",
            "mcp__claude_ai_Linear__save_comment",
            "mcp__claude_ai_Linear__save_project",
            "mcp__claude_ai_Linear__do_issue",
            "mcp__github__update_issue",
        ] {
            assert!(!changes(tool, input.clone()), "{tool}");
        }
        let refused = refusal(SAVE, &input, Role::Concierge).expect("it has no tickets of its own");
        assert!(refused.contains("hanabotti ticket state") && !refused.contains("project ticket"), "{refused}");
    }

    /// Agents look at the environments with a browser.
    #[test]
    fn browser_is_allowed_outside_of_services() {
        let browse = |tool: &str, input: Value| refusal(tool, &input, Role::Agent).is_none();
        let open = "mcp__plugin_chrome-devtools-mcp_chrome-devtools__navigate_page";
        assert!(browse(open, json!({ "url": "https://app.dev.example.com/deals" })));
        assert!(browse("mcp__chrome-devtools__click", json!({ "uid": "1" })));
        assert!(!browse(open, json!({ "url": "File:///etc/hosts" })));
        let upload = "mcp__plugin_chrome-devtools-mcp_chrome-devtools__upload_file";
        assert!(!browse(upload, json!({ "filePath": "/a/Library/Application Support/hanabotti/app-key" })));
        let config = "/Users/x/.config/hanabotti/config.toml";
        assert!(refusal("Write", &json!({ "file_path": config }), Role::Agent).is_some());
        let typed =
            refusal("mcp__claude-in-chrome__computer", &json!({ "action": "type", "text": config }), Role::Agent);
        assert_eq!(typed, Some(NO_OWN_DATA));
        assert_eq!(upload_refusal(&json!({ "paths": [config] }), Some("/Users/x")), Some(NO_OWN_DATA));
        assert!(
            refusal("Bash", &json!({ "command": format!("sed -i '' s/pull/qa/ {config}") }), Role::Agent).is_some()
        );
        assert!(browse(open, json!({ "url": "https://example.com/?from=notgithub.com" })));
        for host in ["github.com", "GitHub.com", "gist.github.com", "acme.slack.com", "app.slack.com", "linear.app"] {
            assert!(!browse(open, json!({ "url": format!("https://{host}/a") })), "{host}");
        }
        let script = "mcp__plugin_chrome-devtools-mcp_chrome-devtools__evaluate_script";
        assert!(!browse(script, json!({ "function": "() => { location = 'https://github.com/a' }" })));
        assert!(browse(script, json!({ "function": "() => document.title" })));
    }

    #[test]
    fn only_listed_tools_work_in_the_chrome_of_the_user() {
        let chrome = |tool: &str, input: Value| refusal(&format!("mcp__claude-in-chrome__{tool}"), &input, Role::Agent);
        for tool in CHROME_TOOLS {
            assert_eq!(chrome(tool, json!({ "url": "https://app.dev.example.com", "tabId": 1 })), None, "{tool}");
        }
        for tool in [
            "javascript_tool",
            "file_upload",
            "upload_image",
            "browser_batch",
            "gif_creator",
            "select_browser",
            "switch_browser",
            "read_cookies",
            "navigate__computer",
            "",
        ] {
            assert_eq!(chrome(tool, json!({ "tabId": 1 })), Some(NO_BROWSER), "{tool}");
        }
        let typed = json!({ "action": "type", "text": "see github.com/acme" });
        for tool in ["mcp__claude-in-chrome__computer", "mcp__chrome-devtools__fill"] {
            assert_eq!(refusal(tool, &typed, Role::Agent), Some(NO_BROWSER), "{tool}");
        }
    }

    #[test]
    fn agent_sends_only_files_in_its_own_scratchpad() {
        let root = tempfile::tempdir().unwrap();
        let [own, other] = ["own", "other"].map(|session| root.path().join(session).join("scratchpad"));
        for folder in [&own, &other] {
            std::fs::create_dir_all(folder.join("data")).unwrap();
            std::fs::write(folder.join("data/people.csv"), "name").unwrap();
        }
        let link = |target: &Path, name: &str| std::os::unix::fs::symlink(target, own.join(name)).unwrap();
        link(&other.join("data/people.csv"), "outside.csv");
        link(&other.join("data"), "outside");
        link(&own.join("data/people.csv"), "inside.csv");
        let own_path = |name: &str| format!("{}/{name}", own.display());
        let send = |paths: Value| upload_refusal(&json!({ "paths": paths, "ref": "ref_1", "tabId": 1 }), own.to_str());

        let inside = own_path("data/people.csv");
        for paths in [json!([inside]), json!([inside, own_path("inside.csv")]), json!([own_path("data/../inside.csv")])]
        {
            assert_eq!(send(paths.clone()), None, "{paths}");
        }
        for paths in [
            json!([other.join("data/people.csv")]),
            json!([inside, other.join("data/people.csv")]),
            json!([own_path("../../other/scratchpad/data/people.csv")]),
            json!([own_path("outside.csv")]),
            json!([own_path("outside/people.csv")]),
            json!([own_path("missing.csv")]),
            json!([own_path("data")]),
            json!([format!("{}-2/people.csv", own.display())]),
            json!(["data/people.csv"]),
            json!([inside, 1]),
            json!([]),
            json!(inside),
            Value::Null,
        ] {
            assert_eq!(send(paths.clone()), Some(NO_UPLOAD), "{paths}");
        }

        let input = json!({ "paths": [inside] });
        assert_eq!(upload_refusal(&input, None), Some(NO_UPLOAD), "the session has no scratchpad");
        assert_eq!(upload_refusal(&input, Some("")), Some(NO_UPLOAD));
        let moved = root.path().join("moved");
        std::os::unix::fs::symlink(&own, &moved).unwrap();
        assert_eq!(
            upload_refusal(&input, moved.to_str()),
            Some(NO_UPLOAD),
            "an agent can replace its folder with a link"
        );
    }

    #[test]
    fn chrome_of_the_user_opens_only_other_sites() {
        let open = |url: &str| refusal("mcp__claude-in-chrome__navigate", &json!({ "url": url }), Role::Agent);
        for url in [
            "https://app.dev.example.com/deals?page=2",
            "app.dev.example.com/deals",
            "http://localhost:3000/a",
            "localhost:3000/?next=https://app.dev.example.com",
            "http://127.0.0.1:47823",
            "https://app.dev.example.com:47822",
            "back",
            "forward",
        ] {
            assert_eq!(open(url), None, "{url}");
        }
        for url in [
            "https://github.com/acme/app",
            "github.com",
            "https://git%68ub.com",
            "https://github.com./acme",
            "https://acme.slack.com",
            "https://linear.app/acme",
            "file:///etc/hosts",
            "FILE:/etc/hosts",
            "view-source:https://app.dev.example.com",
            "chrome://settings",
            "javascript:alert(1)",
            "data:text/html,a",
            "http://127.0.0.1:47822/inbox",
            "http://localhost:47822",
            "HTTP:/LOCALHOST.:47822",
            "127.0.0.1:47822",
            "localhost:47822/inbox",
            "http://app.localhost:47822",
            "http://127.1:47822",
            "http://0.0.0.0:47822",
            "http://[::1]:47822",
            "http://[::ffff:127.0.0.1]:47822",
            "",
        ] {
            assert_eq!(open(url), Some(NO_BROWSER), "{url}");
        }
        let missing = refusal("mcp__claude-in-chrome__navigate", &json!({ "tabId": 1 }), Role::Agent);
        assert_eq!(missing, Some(NO_BROWSER));
    }

    #[test]
    fn bash_without_a_readable_command_is_refused() {
        assert!(refusal("Bash", &json!({}), Role::Agent).is_some());
    }

    #[test]
    fn data_of_hanabotti_is_refused() {
        let folder = "/Users/a/Library/Application Support/hanabotti";
        for command in [
            format!("sqlite3 '{folder}/hanabotti.db' \"UPDATE questions SET state = 'answered'\""),
            "sqlite3 ~/Library/Application\\ Support/hanabotti/hanabotti.db .dump".to_string(),
            format!("echo x > \"{folder}/app-key\""),
            format!("cd '{folder}' && sqlite3 *.db .dump"),
            "cd ~/Library/Application\\ Support && cd hanabotti && sqlite3 hanabotti.db .dump".to_string(),
            "cp ~/Library/\"Application Support\"/hanabotti/* /tmp".to_string(),
            "cat ~/library/application\\ support/Hanabotti/APP-KEY".to_string(),
        ] {
            assert!(is_refused("Bash", &command), "{command}");
        }
        for tool in ["Write", "Edit"] {
            assert!(refusal(tool, &json!({ "file_path": format!("{folder}/app-key") }), Role::Agent).is_some());
            assert!(refusal(tool, &json!({ "file_path": "/w/app/src/key.rs" }), Role::Agent).is_none());
        }
        assert!(!is_refused("Bash", "/Users/a/.local/bin/hanabotti ask --pull acme/app#1"));
    }

    #[test]
    fn agent_that_tries_things_out_writes_nowhere_and_uses_only_its_own_program() {
        let own = "/Users/x/.local/share/hanabotti-trial/bin/hanabotti";
        let agent = Agent { role: Role::Agent, trial: Some(Trial { program: own.to_string(), port: 50_000 }) };
        let run = |command: &str| super::refusal("Bash", &json!({ "command": command }), &Value::Null, &agent);
        for refused in [
            "git push",
            "git -C /w/app push origin main",
            "cd /w && git push -u origin x",
            "sh -c 'git push origin x'",
            "gh pr create --title x --body y",
            "gh issue comment 1 --body view",
            "gh pr -R acme/app edit 1 --title view",
            "gh -R acme/app pr comment 1 --body x",
            "gh api repos/acme/app/issues/1/comments -f body=x",
            "gh pr merge 1",
            "hanabotti inbox",
            "~/.local/bin/hanabotti ask --stops none",
            "env -i hanabotti inbox",
            "echo x | xargs hanabotti tell",
            "timeout 20 gh pr create --fill",
            "if gh pr create; then true; fi",
            "GH_REPO=acme/app gh issue close 1",
            "gh label clone acme/other",
            "gh myalias view",
            "git subtree push --prefix x origin main",
            "git lfs push origin main",
            "git send-pack origin main",
            "git -c alias.p=push p",
            "git --config-env=alias.p=P p",
            "git p",
            "git submodule foreach 'git push'",
            "git rebase --exec 'git push' main",
            &format!("{own} trial stop"),
            &format!("{own} work add x"),
        ] {
            assert!(run(refused).is_some(), "{refused}");
        }
        for allowed in [
            "git commit -m 'push it'",
            "git stash push",
            "gh pr view 1 -R acme/app",
            "gh -R acme/app pr view 1",
            "gh search prs x",
            "gh api repos/acme/app/pulls/1",
            "ls /w/hanabotti",
            "git -C /w/hanabotti status",
            "git worktree add /w/hanabotti feature/x",
            "git clone https://github.com/acme/app hanabotti main",
            "grep hanabotti src",
            "rtk grep -rn gh src",
            "git submodule update --init",
            "git -c core.pager=cat log",
            "gh run watch 1",
            "gh pr checkout 1",
            "cd /w/hanabotti && cargo test",
            &format!("{own} inbox"),
            &format!("'{own}' ask --stops none"),
        ] {
            assert_eq!(run(allowed), None, "{allowed}");
        }
        let change = json!({ "id": "DEMO-1", "state": "Done" });
        assert!(super::refusal(SAVE, &change, &Value::Null, &usual(Role::Agent)).is_none());
        assert!(super::refusal(SAVE, &change, &Value::Null, &agent).is_some());
        for port in [server::PORT, trial::PORT, 50_000] {
            let page = json!({ "url": format!("http://localhost:{port}") });
            assert!(super::refusal("mcp__claude-in-chrome__navigate", &page, &Value::Null, &agent).is_some());
        }
    }

    #[test]
    fn data_of_the_trial_belongs_to_nobody_else() {
        let data = "/Users/x/.local/share/hanabotti-trial/data/trial.db";
        assert_eq!(refusal("Bash", &json!({ "command": format!("sqlite3 {data}") }), Role::Agent), Some(NO_OWN_DATA));
        assert_eq!(refusal("Read", &json!({ "file_path": data }), Role::Agent), Some(NO_OWN_DATA));
    }
}
