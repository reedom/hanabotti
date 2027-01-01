//! A hanabotti for filming. It shows made-up works, and a story plays everybody but the user.
//! It reads no settings and no tokens, and connects to nothing but its own port.
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::http::StatusCode;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::apart::{Call, Folder, Kind, Marker, controls, open_app};
use crate::app_key;
use crate::config;
use crate::ledger::Ledger;
use crate::linear::LinearState;
use crate::serve::{self, now_ms};
use crate::server::{self, AppState};
use crate::slack::socket::ConnectionState;
use crate::store::Store;

mod outside;
mod play;
mod story;

use play::Play;
use story::Scene;

pub const USAGE: &str = "usage: hanabotti stage start [S1..S11] [--no-app] [--folder PATH] [--port PORT]
       hanabotti stage next [--folder PATH]
       hanabotti stage stop [--folder PATH]";

/// Beside the port of the service of the user.
pub(crate) const PORT: u16 = server::PORT + 1;
const WORKSPACE: &str = "example";
const TICK: Duration = Duration::from_millis(250);
const ANSWER_LIMIT: Duration = Duration::from_secs(10);
const DATABASE: &str = "stage.db";
const FILMING: Kind = Kind {
    name: "stage",
    purpose: "filming",
    marker: "hanabotti-stage.json",
    files: &["stage.db", "stage.db-wal", "stage.db-shm", app_key::FILE_NAME],
    app: "Applications/Hanabotti Stage/Hanabotti.app",
};

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Start { scene: Scene, port: u16, opens_app: bool },
    Next,
    Stop,
}

fn parse(arguments: &[String]) -> Result<(Action, Option<PathBuf>)> {
    let (mut words, mut folder, mut port, mut opens_app) = (vec![], None, None, true);
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--folder" => folder = Some(PathBuf::from(rest.next().context(USAGE)?)),
            "--port" => port = Some(rest.next().context(USAGE)?.parse().context("PORT is not a port")?),
            "--no-app" => opens_app = false,
            word => words.push(word),
        }
    }
    let start = |scene| Action::Start { scene, port: port.unwrap_or(PORT), opens_app };
    let action = match (&words[..], port, opens_app) {
        (["start"], ..) => start(Scene::Whole),
        (["start", scene], ..) => start(Scene::parse(scene)?),
        (["next"], None, true) => Action::Next,
        (["stop"], None, true) => Action::Stop,
        _ => bail!(USAGE),
    };
    Ok((action, folder))
}

fn folder_at(path: &Path) -> Result<Folder> {
    Folder::at(FILMING, path)
}

pub async fn run(arguments: &[String]) -> Result<()> {
    let (action, folder) = parse(arguments)?;
    let folder = match folder {
        Some(path) => folder_at(&path)?,
        None => folder_at(&config::home()?.join("Library/Caches/hanabotti-stage"))?,
    };
    match action {
        Action::Start { scene, port, opens_app } => start(&folder, scene, port, opens_app).await,
        Action::Next => {
            let marker = folder.marker()?.context("not started")?;
            match folder.call(&marker, "next").await? {
                Some((StatusCode::OK, text)) => println!("{text}"),
                Some((StatusCode::CONFLICT, text)) => bail!(text),
                _ => bail!("not started"),
            }
            Ok(())
        }
        Action::Stop => {
            stop(&folder).await?;
            folder.clear()
        }
    }
}

/// Ends the one that uses the folder. Another program may have its port by now, and does not know the token.
async fn stop(folder: &Folder) -> Result<()> {
    let Some(marker) = folder.marker()? else { return Ok(()) };
    if !matches!(folder.call(&marker, "stop").await?, Some((StatusCode::OK, _))) {
        return Ok(());
    }
    // It takes its marker away as the last thing.
    let gone = async {
        while folder.marker()?.is_some_and(|left| left.token == marker.token) {
            tokio::time::sleep(TICK).await;
        }
        anyhow::Ok(())
    };
    tokio::time::timeout(ANSWER_LIMIT, gone).await.context("the hanabotti for filming does not end")?
}

async fn start(folder: &Folder, scene: Scene, port: u16, opens_app: bool) -> Result<()> {
    if port == server::PORT {
        bail!("{port} is the port of the usual hanabotti");
    }
    folder.check()?;
    stop(folder).await?;
    // Before anything is written, so that a port in use leaves nothing behind.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .with_context(|| format!("port {port} is in use. Choose another one with --port"))?;
    folder.clear()?;
    let marker = Marker::new(port)?;
    folder.mark(&marker)?;
    let result = film(folder, &marker, listener, scene, opens_app).await;
    folder.clear()?;
    result
}

async fn film(folder: &Folder, marker: &Marker, listener: TcpListener, scene: Scene, opens_app: bool) -> Result<()> {
    let path = folder.path().join(DATABASE);
    let store = Arc::new(Mutex::new(Store::open(&path)?));
    let ledger = Arc::new(Mutex::new(Ledger::open(&path)?));
    // `push_changes` ends when one of the senders is gone.
    let failing = watch::Sender::new(false);
    let linear = watch::Sender::new(LinearState::Ok);
    let slack = watch::Sender::new(ConnectionState::Connected);
    let installed_claude = watch::Sender::new(None);
    let terminal_trouble = watch::Sender::new(None);
    let mut play = Play::new(ledger.clone(), store.clone());
    let state = AppState {
        repository_stops: Arc::default(),
        is_incomplete: failing.subscribe(),
        store,
        ledger,
        github_failing: failing.subscribe(),
        inbox_failing: failing.subscribe(),
        routing_failing: failing.subscribe(),
        linear: linear.subscribe(),
        installed_claude: installed_claude.subscribe(),
        linear_workspace: Some(WORKSPACE.into()),
        parallel_tasks: play::PARALLEL_TASKS,
        slack: slack.subscribe(),
        pushes: broadcast::channel(256).0,
        app_clients: Arc::default(),
        tab_clients: Arc::default(),
        terminal: None,
        terminal_trouble: terminal_trouble.subscribe(),
        key_file: path.with_file_name(app_key::FILE_NAME),
        port: marker.port,
        is_trial: false,
        lookout: Arc::default(),
    };
    story::prepare(&mut play, scene, now_ms()).await?;
    let (calls, called) = mpsc::channel(1);
    let app = server::router(state.clone()).merge(controls(FILMING, marker.token.clone(), &["next", "stop"], calls));
    println!("http://127.0.0.1:{}/", marker.port);
    println!("「hanabotti stage next」で場面を進め、「hanabotti stage stop」か Control+C で終える");
    let observer = Store::open(&path)?;
    // The port takes connections already, and answers them from here on.
    if opens_app {
        open_app(FILMING, folder.path()).await?;
    }
    tokio::select! {
        result = async { axum::serve(listener, app).await } => result.map_err(anyhow::Error::from),
        result = serve::push_changes(&state, observer) => result,
        result = perform(&mut play, called) => result,
        result = tokio::signal::ctrl_c() => result.map_err(anyhow::Error::from),
    }
}

/// Returns when somebody ends the filming.
async fn perform(play: &mut Play, mut called: mpsc::Receiver<Call>) -> Result<()> {
    let mut ticks = tokio::time::interval(TICK);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticks.tick() => {
                // Nothing that goes wrong in the story may end the filming.
                if let Err(error) = play.advance(now_ms()).await {
                    play.note_failure(&error);
                }
            }
            call = called.recv() => match call.context("nobody can call any more")? {
                Call { action: "next", answer } => {
                    let _ = answer.send(match story::next(play, now_ms()).await {
                        Ok(Some(cue)) => (StatusCode::OK, cue.text().to_string()),
                        Ok(None) => (StatusCode::OK, "この先に、進める場面は無い".to_string()),
                        Err(error) => (StatusCode::CONFLICT, error.to_string()),
                    });
                }
                Call { answer, .. } => {
                    let _ = answer.send((StatusCode::OK, String::new()));
                    // The answer has to leave before the server ends.
                    tokio::time::sleep(TICK).await;
                    return Ok(());
                }
            },
        }
    }
}

#[cfg(test)]
mod tests;
