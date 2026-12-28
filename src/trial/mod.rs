//! A second hanabotti with real agents, for trying things out while the usual one keeps running.
//! The usual program only puts a copy of itself into the folder and hands over to it. The copy does the rest, and
//! cannot reach the records of the usual one (see `place`).
use std::fs::{self, DirBuilder, File, TryLockError};
use std::net::Ipv4Addr;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::http::StatusCode;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::agent;
use crate::apart::{Folder, Marker, controls, open_app};
use crate::chosen::Chosen;
use crate::config::{self, Config};
use crate::ledger::Ledger;
use crate::linear;
use crate::place::{self, DATABASE, FOLDER_NAME, SETTINGS, TRIAL, Trial};
use crate::serve;
use crate::server;
use crate::slack::api;
use crate::stage;
use crate::startup::quoted;
use crate::terminal::{Presence, Terminal};

pub const USAGE: &str =
    "usage: hanabotti trial start [--terminal rex|orca|cmux|tmux] [--folder PATH] [--port PORT] [--fresh] [--no-app]
       hanabotti trial stop [--closed]
The first start needs --terminal and --folder. Later ones go on with what is there, and --fresh deletes it first.
--closed says that you have closed the tabs yourself, for a terminal that cannot tell.";

/// Beside the port for filming.
pub const PORT: u16 = stage::PORT + 1;
const TICK: Duration = Duration::from_millis(100);
const END_LIMIT: Duration = Duration::from_secs(15);
/// In the settings. Orca needs it, and the concierge works there in every terminal.
const FOLDER_SETTING: &str = "orca_folder";

/// None of them may lead the copy elsewhere, or make it take part in a work of the usual one.
const VARIABLES: [&str; 5] = [
    config::DATABASE_VARIABLE,
    serve::PORT_VARIABLE,
    agent::SESSION_VARIABLE,
    api::TRIAL_URL_VARIABLE,
    linear::TRIAL_URL_VARIABLE,
];

#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    terminal: Option<String>,
    folder: Option<PathBuf>,
    port: Option<u16>,
    is_fresh: bool,
    has_no_app: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Start(Options),
    Stop { says_closed: bool },
}

fn parse(arguments: &[String]) -> Result<Action> {
    let (action, rest) = arguments.split_first().context(USAGE)?;
    match (action.as_str(), rest) {
        ("stop", []) => return Ok(Action::Stop { says_closed: false }),
        ("stop", [option]) if option == "--closed" => return Ok(Action::Stop { says_closed: true }),
        ("start", _) => {}
        _ => bail!(USAGE),
    }
    let mut options = Options::default();
    let mut rest = rest.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--terminal" => options.terminal = Some(rest.next().context(USAGE)?.clone()),
            "--folder" => options.folder = Some(PathBuf::from(rest.next().context(USAGE)?)),
            "--port" => options.port = Some(rest.next().context(USAGE)?.parse().context("PORT is not a port")?),
            "--fresh" => options.is_fresh = true,
            "--no-app" => options.has_no_app = true,
            _ => bail!(USAGE),
        }
    }
    match options.port {
        Some(server::PORT) => bail!("{} is the port of the usual hanabotti", server::PORT),
        Some(stage::PORT) => bail!("{} is the port of the hanabotti for filming", stage::PORT),
        _ => Ok(Action::Start(options)),
    }
}

pub async fn run(arguments: &[String]) -> Result<()> {
    // It ends agents and may delete their records, and `hand_over` drops the variable.
    if std::env::var_os(agent::SESSION_VARIABLE).is_some() {
        bail!("only the user starts and ends the hanabotti for trying things out, not an agent");
    }
    let action = parse(arguments)?;
    match (place::trial(), action) {
        (None, action) => hand_over(&action, arguments),
        (Some(trial), Action::Start(options)) => start(trial, options).await,
        (Some(trial), Action::Stop { says_closed }) => stop(trial, says_closed).await,
    }
}

/// Held as long as one of them runs. The system lets go of it after a crash as well.
struct Lock {
    _file: File,
}

impl Lock {
    /// None while somebody else holds it.
    fn take(trial: &Trial) -> Result<Option<Lock>> {
        let file = File::create(trial.lock_file())?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Lock { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error).context("lock the folder"),
        }
    }

    fn take_now(trial: &Trial) -> Result<Lock> {
        Lock::take(trial)?.context("it runs already, or is just ending. \"hanabotti trial stop\" ends it")
    }
}

/// Becomes the copy of this program.
fn hand_over(action: &Action, arguments: &[String]) -> Result<()> {
    let trial = Trial::at(config::home()?.join(".local/share").join(FOLDER_NAME));
    let data = Folder::at(TRIAL, &trial.data())?;
    match action {
        Action::Start(options) => {
            data.check()?;
            let program = trial.program();
            let programs = program.parent().context("no folder for the program")?;
            DirBuilder::new().recursive(true).mode(0o700).create(programs)?;
            let _lock = Lock::take_now(&trial)?;
            if data.marker()?.is_none() {
                data.mark(&Marker::new(options.port.unwrap_or(PORT))?)?;
            }
            install(&std::env::current_exe()?, &program)?;
        }
        Action::Stop { .. } if data.marker()?.is_none() => {
            println!("お試し用の hanabotti は、始めていない");
            return Ok(());
        }
        Action::Stop { .. } => {}
    }
    let mut command = Command::new(trial.program());
    command.arg("trial").args(arguments);
    for name in VARIABLES {
        command.env_remove(name);
    }
    Err(command.exec()).with_context(|| format!("run {}", trial.program().display()))
}

/// Agents may run the old copy at this moment, so it is not written over.
fn install(program: &Path, to: &Path) -> Result<()> {
    let new = to.with_extension("new");
    fs::copy(program, &new).with_context(|| format!("copy the program to {}", new.display()))?;
    Ok(fs::rename(&new, to)?)
}

/// The settings that the start writes. What the options do not name stays as it was the last time.
fn settings(options: &Options, last: Option<&str>) -> Result<String> {
    let mut settings: toml::Table = match last {
        Some(last) => toml::from_str(last).context("read the settings of the last time")?,
        None => toml::Table::new(),
    };
    if let Some(terminal) = &options.terminal {
        settings.insert("terminal".into(), terminal.as_str().into());
    }
    if let Some(folder) = &options.folder {
        let folder = folder.canonicalize().with_context(|| format!("open {}", folder.display()))?;
        if !folder.is_dir() {
            bail!("{} is not a folder", folder.display());
        }
        settings.insert(FOLDER_SETTING.into(), folder.to_str().context("the path is not UTF-8")?.into());
    }
    if !settings.contains_key("terminal") || !settings.contains_key(FOLDER_SETTING) {
        bail!("the first start needs --terminal and --folder\n{USAGE}");
    }
    Ok(toml::to_string(&settings)?)
}

/// Where the agents of the last time may still run.
struct Last {
    terminal: Chosen,
    ledger: Mutex<Ledger>,
}

impl Last {
    /// None when there are no records.
    fn read(trial: &Trial) -> Result<Option<Last>> {
        let (settings, database) = (trial.file(SETTINGS)?, trial.file(DATABASE)?);
        if !settings.exists() || !database.exists() {
            return Ok(None);
        }
        let terminal = Config::parse(&fs::read_to_string(settings)?)?.terminal;
        Ok(Some(Last { terminal, ledger: Mutex::new(Ledger::open(&database)?) }))
    }

    fn tabs(&self) -> Result<Vec<(i64, String)>> {
        self.ledger.lock().expect("no panics while locked").tabs_left()
    }

    /// Fails when one stays open, because its agent may still run.
    async fn close_tabs(&self, says_closed: bool) -> Result<()> {
        println!("お試し用のエージェントのタブ: {} つ", self.tabs()?.len());
        let left = agent::leave_tabs(&self.terminal, &self.ledger, says_closed, serve::now_ms()).await?;
        if left > 0 {
            let name = self.terminal.name();
            bail!(
                "{left} 人のエージェントを終わらせたと確かめられない。{name} を開き、残っているお試し用のタブを閉じてから「hanabotti trial stop --closed」を実行してください"
            );
        }
        Ok(())
    }
}

async fn start(trial: &Trial, options: Options) -> Result<()> {
    let _lock = Lock::take_now(trial)?;
    let data = Folder::at(TRIAL, &trial.data())?;
    let mut marker = trial.marker()?;
    let port = options.port.unwrap_or(marker.port);
    // Before anything is written, so that a port in use changes nothing.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| format!("port {port} is in use. Choose another one with --port"))?;
    let file = trial.file(SETTINGS)?;
    let earlier = if file.exists() { Some(fs::read_to_string(&file)?) } else { None };
    let settings = settings(&options, earlier.as_deref())?;
    let config = Config::parse(&settings)?;
    let last = Last::read(trial)?;
    if let Some(last) = last.as_ref().filter(|_| !options.is_fresh)
        && last.tabs()?.iter().any(|(_, block)| !config.terminal.owns(block))
    {
        // With the new settings, nobody could close them any more.
        let name = last.terminal.name();
        bail!("{name} にエージェントのタブが残っている。先に「hanabotti trial stop」を実行してください");
    }
    if let Some(trouble) = config.terminal.trouble().await {
        bail!(trouble);
    }
    if options.is_fresh {
        if let Some(last) = last {
            last.close_tabs(false).await?;
        }
        data.clear()?;
        marker = Marker::new(port)?;
        data.mark(&marker)?;
    } else if marker.port != port {
        marker.port = port;
        data.mark_again(&marker)?;
    }
    fs::write(&file, &settings)?;
    println!("http://127.0.0.1:{port}/");
    println!("お試し用の hanabotti。端末は {}、記録は {}", config.terminal.name(), trial.data().display());
    // Before the service runs, because it opens tabs as well.
    staff(trial, &config.terminal, &settings).await?;
    println!("終えて、タブも閉じる:\n  hanabotti trial stop");
    // The port takes connections already, and answers them from here on.
    if !options.has_no_app {
        open_app(TRIAL, &trial.data()).await?;
    }
    let (calls, mut called) = mpsc::channel(1);
    let controls = controls(TRIAL, marker.token, &["stop"], calls);
    tokio::select! {
        result = serve::serve(config, listener, controls) => result,
        call = called.recv() => {
            let _ = call.context("nobody can call any more")?.answer.send((StatusCode::OK, String::new()));
            // The answer has to leave before the server ends.
            tokio::time::sleep(TICK).await;
            Ok(())
        }
        result = tokio::signal::ctrl_c() => {
            println!("サービスだけを止めた。エージェントのタブは「hanabotti trial stop」で閉じる");
            Ok(result?)
        }
    }
}

/// Opens the tab where the user asks for work, unless the one of the last time is still there. Without it the service
/// is still of use, so a failure only shows how to try again.
async fn staff(trial: &Trial, terminal: &Chosen, settings: &str) -> Result<()> {
    let settings: toml::Table = toml::from_str(settings)?;
    let folder = settings[FOLDER_SETTING].as_str().context("the folder is a text")?;
    let ledger = Mutex::new(Ledger::open(&trial.file(DATABASE)?)?);
    let name = terminal.name();
    let started = match agent::concierge_presence(terminal, &ledger).await {
        Ok(Presence::Open) => {
            println!("{}", agent::concierge_place(terminal, &ledger, false).await?);
            return Ok(());
        }
        Ok(Presence::Unknown) => {
            println!(
                "総合コンシェルジュの前のタブが残っているか、確かめられない。{name} に残っていれば、そこで続ける。無ければ「hanabotti trial stop --closed」の後に始め直す"
            );
            return Ok(());
        }
        Ok(Presence::Gone) => agent::start_concierge(terminal, &ledger, Path::new(folder)).await,
        Err(error) => Err(error),
    };
    match started {
        Ok(_) => println!("{}", agent::concierge_place(terminal, &ledger, true).await?),
        Err(error) => {
            // The usual command would reach the usual hanabotti, so the user gets the full path.
            println!("総合コンシェルジュを始められなかった: {error:#}\n別のターミナルで、もう一度始める:");
            println!("  {} concierge --cwd {}", quoted(&trial.program().to_string_lossy()), quoted(folder));
        }
    }
    Ok(())
}

async fn stop(trial: &Trial, says_closed: bool) -> Result<()> {
    let _lock = match Lock::take(trial)? {
        Some(lock) => lock,
        None => {
            let data = Folder::at(TRIAL, &trial.data())?;
            data.call(&trial.marker()?, "stop").await?;
            let ended = async {
                loop {
                    if let Some(lock) = Lock::take(trial)? {
                        return anyhow::Ok(lock);
                    }
                    tokio::time::sleep(TICK).await;
                }
            };
            tokio::time::timeout(END_LIMIT, ended).await.context("the service does not end")??
        }
    };
    if let Some(last) = Last::read(trial)? {
        last.close_tabs(says_closed).await?;
    }
    println!("終えた。記録は残っている。「hanabotti trial start」で続けられる");
    Ok(())
}

#[cfg(test)]
mod tests;
