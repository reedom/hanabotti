//! What the hanabotti for filming and the one for trying things out share: a folder of their own that nothing else is in,
//! and a way to reach the one that runs.
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::config;

const ANSWER_LIMIT: Duration = Duration::from_secs(10);
const TOKEN_HEADER: &str = "x-hanabotti-token";

/// A hanabotti beside the usual one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Kind {
    /// In the addresses of its commands.
    pub(crate) name: &'static str,
    /// Completes "the hanabotti for ...".
    pub(crate) purpose: &'static str,
    pub(crate) marker: &'static str,
    /// All that it writes into its folder, apart from the marker.
    pub(crate) files: &'static [&'static str],
    /// What `packaging/build-other-app.sh` makes for it, in the home folder.
    pub(crate) app: &'static str,
}

/// The app ends with the service, so each start opens a new one.
pub(crate) async fn open_app(kind: Kind, folder: &Path) -> Result<()> {
    let app = config::home()?.join(kind.app);
    if !app.exists() {
        println!("専用のアプリが無い。packaging/build-other-app.sh {} で作ると、窓と通知も出る", kind.name);
        return Ok(());
    }
    // The one of the last time may still be ending, and must not be taken for the new one.
    let opened =
        Command::new("/usr/bin/open").arg("-n").arg(&app).args(["--args", "-folder"]).arg(folder).status().await?;
    if !opened.success() {
        eprintln!("could not open {}", app.display());
    }
    Ok(())
}

/// Says that hanabotti made the folder, and how to reach the one that uses it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Marker {
    pub(crate) port: u16,
    pub(crate) token: String,
}

impl Marker {
    pub(crate) fn new(port: u16) -> Result<Marker> {
        let mut bytes = [0_u8; 32];
        fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        Ok(Marker { port, token: bytes.iter().map(|byte| format!("{byte:02x}")).collect() })
    }
}

pub(crate) struct Folder {
    kind: Kind,
    path: PathBuf,
}

/// The real place, although the last parts may not exist yet.
fn resolved(path: &Path) -> Result<PathBuf> {
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                bail!("not a folder: {}", path.display());
            };
            Ok(resolved(parent)?.join(name))
        }
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

impl Folder {
    /// Refuses the place of the usual hanabotti, whatever is to happen there.
    pub(crate) fn at(kind: Kind, path: &Path) -> Result<Folder> {
        let path = resolved(&std::path::absolute(path)?)?;
        let usual = config::usual_database_path()?;
        let usual = resolved(usual.parent().context("no folder for the data")?)?;
        // The disk may not tell upper case from lower case, so the names alone do not decide.
        let identity = |path: &Path| fs::metadata(path).ok().map(|found| (found.dev(), found.ino()));
        let is_same = |path: &Path| path == usual || identity(path).is_some_and(|one| identity(&usual) == Some(one));
        if path.ancestors().any(is_same) {
            bail!("{} belongs to the usual hanabotti", path.display());
        }
        Ok(Folder { kind, path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn marker(&self) -> Result<Option<Marker>> {
        let path = self.path.join(self.kind.marker);
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(serde_json::from_str(&text).with_context(|| format!("read {}", path.display()))?)),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
            Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
        }
    }

    /// Refuses a folder that may hold something of the user.
    pub(crate) fn check(&self) -> Result<()> {
        let is_empty = match fs::read_dir(&self.path) {
            Ok(mut entries) => entries.next().is_none(),
            Err(error) if error.kind() == ErrorKind::NotFound => true,
            Err(error) => return Err(error).with_context(|| format!("read {}", self.path.display())),
        };
        if !is_empty && self.marker()?.is_none() {
            bail!("{} has files that are not for {}", self.path.display(), self.kind.purpose);
        }
        Ok(())
    }

    pub(crate) fn mark(&self, marker: &Marker) -> Result<()> {
        DirBuilder::new().recursive(true).mode(0o700).create(&self.path)?;
        let mut file =
            OpenOptions::new().create_new(true).write(true).mode(0o600).open(self.path.join(self.kind.marker))?;
        file.write_all(serde_json::to_string(marker)?.as_bytes())?;
        Ok(())
    }

    /// Replaces the marker that is there.
    pub(crate) fn mark_again(&self, marker: &Marker) -> Result<()> {
        fs::remove_file(self.path.join(self.kind.marker))?;
        self.mark(marker)
    }

    /// Deletes what it left. Without the marker, nothing there is known to come from it.
    pub(crate) fn clear(&self) -> Result<()> {
        if self.marker()?.is_none() {
            return Ok(());
        }
        // The marker goes last, because an end in the middle must leave the rest known.
        for name in self.kind.files.iter().chain([&self.kind.marker]) {
            match fs::remove_file(self.path.join(name)) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(error).with_context(|| format!("delete {name} in {}", self.path.display()));
                }
                _ => {}
            }
        }
        // The user may have put something into it.
        let _ = fs::remove_dir(&self.path);
        Ok(())
    }
}

impl Folder {
    /// Asks the one that uses the folder. None when nothing listens there.
    pub(crate) async fn call(&self, marker: &Marker, action: &str) -> Result<Option<(StatusCode, String)>> {
        // The variables of the shell may name a proxy.
        let client = reqwest::Client::builder().no_proxy().timeout(ANSWER_LIMIT).build()?;
        let Kind { name, purpose, .. } = self.kind;
        let url = format!("http://127.0.0.1:{}/{name}/{action}", marker.port);
        match client.post(url).header(TOKEN_HEADER, &marker.token).send().await {
            Ok(answer) => Ok(Some((answer.status(), answer.text().await?))),
            Err(error) if error.is_connect() => Ok(None),
            Err(error) => Err(error).with_context(|| format!("the hanabotti for {purpose} does not answer")),
        }
    }
}

/// One command from another process, and where its answer goes.
pub(crate) struct Call {
    pub(crate) action: &'static str,
    pub(crate) answer: oneshot::Sender<(StatusCode, String)>,
}

#[derive(Clone)]
struct Controls {
    token: String,
    calls: mpsc::Sender<Call>,
}

/// Another program may know the port, but only who reads the marker knows the token.
pub(crate) fn controls(kind: Kind, token: String, actions: &[&'static str], calls: mpsc::Sender<Call>) -> Router {
    let mut router = Router::new();
    for action in actions.iter().copied() {
        let route = post(async move |state, headers| pass_on(state, headers, action).await);
        router = router.route(&format!("/{}/{action}", kind.name), route);
    }
    router.with_state(Controls { token, calls })
}

async fn pass_on(State(controls): State<Controls>, headers: HeaderMap, action: &'static str) -> impl IntoResponse {
    if headers.get(TOKEN_HEADER).is_none_or(|token| token.as_bytes() != controls.token.as_bytes()) {
        return (StatusCode::FORBIDDEN, String::new());
    }
    let (answer, answered) = oneshot::channel();
    let ended = (StatusCode::SERVICE_UNAVAILABLE, String::new());
    if controls.calls.send(Call { action, answer }).await.is_err() {
        return ended;
    }
    answered.await.unwrap_or(ended)
}
