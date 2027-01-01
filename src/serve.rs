//! The resident service.
use std::net::Ipv4Addr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use axum::Router;
use tokio::net::TcpListener;
use tokio::sync::{Notify, broadcast, watch};
use tokio::time::MissedTickBehavior;

use crate::agent;
use crate::app_key;
use crate::classify::message_link;
use crate::config::{self, Config, SlackSettings};
use crate::feedback::{Direct, inbox};
use crate::follow;
use crate::github::Gh;
use crate::github_reply;
use crate::ledger::Ledger;
use crate::linear::{self, LinearState};
use crate::logins;
use crate::monitor;
use crate::moving::Lookout;
use crate::notifier::Outages;
use crate::outbox::{self, Approved, PostError, Posting, Sent, Service};
use crate::place;
use crate::repository_stops::RepositoryStops;
use crate::routing;
use crate::server::{self, AppState, Push};
use crate::slack::api::{SlackApi, SlackError, TRIAL_URL_VARIABLE};
use crate::slack::catchup::{History, catch_up, store_message};
use crate::slack::socket::{self, ConnectionState, SocketEvent};
use crate::standing;
use crate::store::{Source, Store};
use crate::terminal::{Presence, Terminal};
use crate::unapproved;
use crate::usage;
use crate::workspace;

const POLL_INTERVAL: Duration = Duration::from_millis(500);
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const PURGE_INTERVAL_MS: i64 = 86_400_000;
const SOCKET_IDLE_LIMIT: Duration = Duration::from_secs(60);
const CATCH_UP_INTERVAL: Duration = Duration::from_secs(600);
const CATCH_UP_RETRY_DELAY: Duration = Duration::from_secs(60);

pub fn now_ms() -> i64 {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).expect("the clock is after 1970");
    i64::try_from(elapsed.as_millis()).expect("the clock is before the year 292 million")
}

pub const PORT_VARIABLE: &str = "HANABOTTI_PORT";

fn port() -> Result<u16> {
    match std::env::var(PORT_VARIABLE) {
        Ok(port) => port.parse().with_context(|| format!("{PORT_VARIABLE} is not a port")),
        Err(_) => Ok(server::PORT),
    }
}

pub async fn run() -> Result<()> {
    if place::trial().is_some() {
        bail!("\"hanabotti trial start\" runs the service of this folder");
    }
    let config = Config::load()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port()?)).await?;
    serve(config, listener, Router::new()).await
}

/// `controls` are the addresses that only the hanabotti for trying things out has.
pub(crate) async fn serve(config: Config, listener: TcpListener, controls: Router) -> Result<()> {
    let port = listener.local_addr()?.port();
    let path = config::database_path()?;
    let store = Arc::new(Mutex::new(Store::open(&path)?));
    let ledger = Arc::new(Mutex::new(Ledger::open(&path)?));
    let github = Gh { path: config.gh_path.clone(), can_write: config.can_write() };
    let terminal = config.terminal.clone();
    let (trouble, terminal_trouble) = watch::channel(None);
    let (github_failing, is_github_failing) = watch::channel(false);
    let (inbox_failing, is_inbox_failing) = watch::channel(false);
    let (routing_failing, is_routing_failing) = watch::channel(false);
    let (linear_state, linear) = watch::channel(LinearState::Ok);
    let first_state = if config.slack.is_some() { ConnectionState::Connecting } else { ConnectionState::Off };
    let (slack, _) = watch::channel(first_state);
    let (claude_version, installed_claude) = watch::channel(None);
    let (incomplete, is_incomplete) = watch::channel(false);
    let state = AppState {
        is_incomplete,
        store: store.clone(),
        ledger: ledger.clone(),
        github_failing: is_github_failing,
        inbox_failing: is_inbox_failing,
        routing_failing: is_routing_failing,
        linear,
        installed_claude,
        linear_workspace: config.linear_workspace.clone(),
        parallel_tasks: config.parallel_tasks,
        repository_stops: Arc::new(RepositoryStops::new(&config.repositories)),
        slack: slack.subscribe(),
        pushes: broadcast::channel(256).0,
        app_clients: Arc::default(),
        tab_clients: Arc::default(),
        terminal: Some(terminal.clone()),
        terminal_trouble,
        key_file: path.with_file_name(app_key::FILE_NAME),
        port,
        is_trial: place::trial().is_some(),
        lookout: Arc::new(Lookout::new(config.clone())),
    };
    let app = server::router(state.clone()).merge(controls);
    let receive = async {
        if let Some(settings) = &config.slack {
            if config::is_trial() && std::env::var(TRIAL_URL_VARIABLE).is_err() {
                eprintln!("slack: a trial run does not receive");
            } else if let Err(error) = receive_slack(settings, &config, &store, &ledger, &slack, &incomplete).await {
                eprintln!("slack: not receiving: {error:#}");
                slack.send_replace(ConnectionState::AuthFailed(error.to_string()));
            }
        }
        // The page keeps working without Slack, and shows that the connection is gone.
        std::future::pending::<Result<()>>().await
    };
    let policy = |repo: &str| config.policy(repo);
    let gcloud = config.gcloud();
    let direct = Direct::when_needed(&store, &config);
    let sender = Services { slack: config.slack.as_ref().map(|settings| Slack { settings }), github: &github };
    tokio::try_join!(
        async { axum::serve(listener, app).await.map_err(anyhow::Error::from) },
        receive,
        push_changes(&state, Store::open(&path)?),
        clean_up(&store, &terminal),
        monitor::watch(&github, &ledger, direct.as_ref(), &policy, &github_failing),
        agent::keep_tending(&terminal, &ledger, config.parallel_tasks, &claude_version, &trouble),
        workspace::keep_preparing(&terminal, &ledger),
        outbox::keep_sending(&sender, &ledger),
        linear::keep_reading(&ledger, &linear_state),
        inbox::keep_looking(direct.as_ref(), &github, &ledger, &inbox_failing),
        logins::keep_checking(gcloud.as_ref(), &ledger),
        routing::keep_routing(&ledger, &config, &routing_failing),
        standing::keep_checking(&github, &store, &ledger, &config),
        usage::keep_counting(&ledger),
    )?;
    Ok(())
}

const KEYCHAIN_LIMIT: Duration = Duration::from_secs(20);

/// Sends approved texts to where their drafts say.
struct Services<'a> {
    /// None when Slack is not configured.
    slack: Option<Slack<'a>>,
    github: &'a Gh,
}

impl Posting for Services<'_> {
    async fn post(&self, approved: &Approved) -> Result<Sent, PostError> {
        match approved.service {
            // A draft that was approved before the settings were removed.
            Service::Slack => match &self.slack {
                Some(slack) => slack.post(approved).await,
                None => Err(PostError::NotSent("Slack is not configured".to_string())),
            },
            Service::Github => github_reply::post(self.github, approved).await,
            Service::Linear => match linear::connect().await {
                Ok(linear) => linear.post(approved).await,
                Err(error) => Err(PostError::NotSent(error.to_string())),
            },
        }
    }

    async fn obstacle(&self, approved: &Approved) -> Option<String> {
        if approved.service != Service::Linear {
            return Some("Linear のほかに送る文".to_string());
        }
        match linear::connect().await {
            Ok(linear) => unapproved::obstacle_in_linear(&linear, &approved.channel, &approved.text).await,
            Err(error) => Some(error.to_string()),
        }
    }
}

/// Posts to Slack. The tokens are read for each message, which keeps the service working without them.
struct Slack<'a> {
    settings: &'a SlackSettings,
}

impl Posting for Slack<'_> {
    async fn post(&self, approved: &Approved) -> Result<Sent, PostError> {
        // The Keychain may wait for the user to unlock it, which must not stop everything else.
        let reading = tokio::time::timeout(KEYCHAIN_LIMIT, tokio::task::spawn_blocking(SlackApi::from_environment));
        let api = match reading.await {
            Ok(Ok(Ok(api))) => api,
            Ok(Ok(Err(error))) => return Err(PostError::NotSent(format!("{error:#}"))),
            Ok(Err(error)) => return Err(PostError::NotSent(error.to_string())),
            Err(_) => return Err(PostError::NotSent("the Keychain did not answer".to_string())),
        };
        let ts = api.post(approved).await?;
        let link = message_link(self.settings, &approved.channel, &ts, approved.thread_ts.as_deref());
        Ok(Sent { ts, link })
    }
}

/// Closing a terminal ends its session without a hook.
async fn finish_closed_sessions<T: Terminal>(store: &Mutex<Store>, terminal: &T) -> Result<()> {
    let items = store.lock().expect("no panics while locked").items(false)?;
    for item in items.into_iter().filter(|item| item.source == Source::Claude) {
        // A failure says nothing about the tab.
        if terminal.presence(&item.target).await.is_ok_and(|presence| presence == Presence::Gone) {
            store.lock().expect("no panics while locked").mark_done(&item.key, now_ms())?;
        }
    }
    Ok(())
}

async fn clean_up<T: Terminal>(store: &Mutex<Store>, terminal: &T) -> Result<()> {
    let mut minutes = tokio::time::interval(SWEEP_INTERVAL);
    minutes.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut purged_at = None;
    loop {
        minutes.tick().await;
        if let Err(error) = finish_closed_sessions(store, terminal).await {
            eprintln!("could not check for closed tabs: {error:#}");
        }
        let now = now_ms();
        if purged_at.is_none_or(|purged_at| now - purged_at >= PURGE_INTERVAL_MS) {
            store.lock().expect("no panics while locked").purge(now)?;
            purged_at = Some(now);
        }
    }
}

/// Tells clients about changes. `observer` is a second connection, because SQLite reports only the writes of others.
pub async fn push_changes(state: &AppState, observer: Store) -> Result<()> {
    let mut slack = state.slack.clone();
    let mut is_incomplete = state.is_incomplete.clone();
    let mut github_failing = state.github_failing.clone();
    let mut inbox_failing = state.inbox_failing.clone();
    let mut linear = state.linear.clone();
    let mut installed_claude = state.installed_claude.clone();
    let mut terminal_trouble = state.terminal_trouble.clone();
    let mut version = observer.data_version()?;
    let mut outages = Outages::default();
    let mut ticks = tokio::time::interval(POLL_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let current = observer.data_version()?;
        let is_changed = slack.has_changed()?
            || is_incomplete.has_changed()?
            || github_failing.has_changed()?
            || inbox_failing.has_changed()?
            || linear.has_changed()?
            || installed_claude.has_changed()?
            || terminal_trouble.has_changed()?;
        if current != version || is_changed {
            version = current;
            slack.mark_unchanged();
            is_incomplete.mark_unchanged();
            github_failing.mark_unchanged();
            inbox_failing.mark_unchanged();
            linear.mark_unchanged();
            installed_claude.mark_unchanged();
            terminal_trouble.mark_unchanged();
            // Nobody may be listening.
            let _ = state.pushes.send(Push::Changed);
        }
        if state.app_clients.load(Ordering::SeqCst) > 0
            && let Some(terminal) = &state.terminal
            && let Err(error) = agent::check_prompts(terminal, &state.ledger, now_ms()).await
        {
            // A notice too many is better than none.
            eprintln!("agents: could not check the prompts: {error:#}");
        }
        server::send_notices(state, &mut outages, now_ms())?;
    }
}

/// Returns when the Slack tokens stop working.
async fn receive_slack(
    settings: &SlackSettings,
    config: &Config,
    store: &Mutex<Store>,
    ledger: &Mutex<Ledger>,
    state: &watch::Sender<ConnectionState>,
    incomplete: &watch::Sender<bool>,
) -> Result<()> {
    let api = SlackApi::from_environment()?;
    let connected = Notify::new();
    let handler = async |event| match event {
        SocketEvent::Connected => {
            connected.notify_one();
            Ok(())
        }
        SocketEvent::Message(message) => {
            follow::receive(&api, ledger, settings, &message, now_ms()).await?;
            store_message(&api, store, settings, config, *message, None, now_ms()).await
        }
    };
    tokio::select! {
        () = socket::run(&api, handler, state.clone(), SOCKET_IDLE_LIMIT) => {}
        reason = keep_caught_up(&api, store, ledger, settings, config, &connected, incomplete) => {
            eprintln!("slack: stopped, {reason}");
            state.send_replace(ConnectionState::AuthFailed(reason));
        }
    }
    Ok(())
}

/// Catches up after each connection and then regularly, because search lists new messages with a delay.
/// Returns the reason when the user token stops working.
async fn keep_caught_up<S: History>(
    api: &S,
    store: &Mutex<Store>,
    ledger: &Mutex<Ledger>,
    settings: &SlackSettings,
    config: &Config,
    connected: &Notify,
    incomplete: &watch::Sender<bool>,
) -> String {
    connected.notified().await;
    loop {
        let followed = follow::catch_up(api, ledger, settings, now_ms()).await;
        let delay = match catch_up(api, store, settings, config, now_ms()).await.and(followed) {
            Ok(()) => {
                incomplete.send_replace(false);
                CATCH_UP_INTERVAL
            }
            Err(error) => {
                if let Some(SlackError::Auth(_)) = error.downcast_ref() {
                    return error.to_string();
                }
                eprintln!("slack: could not catch up, trying again: {error:#}");
                incomplete.send_replace(true);
                CATCH_UP_RETRY_DELAY
            }
        };
        // A new connection ends the wait early.
        let _ = tokio::time::timeout(delay, connected.notified()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rex::Rex;
    use crate::rex::tests::write_program;
    use crate::slack::Message;
    use crate::slack::api::User;
    use crate::store::{Action, Level, NewEvent};

    /// Runs one sweep over a waiting session, with a script in place of `rex`.
    async fn sweep_with(script: &str) -> usize {
        let directory = tempfile::tempdir().unwrap();
        let rex = directory.path().join("rex");
        write_program(&rex, &format!("#!/bin/sh\n{script}\n"));
        let mut store = Store::open(&directory.path().join("data/test.db")).unwrap();
        let event = NewEvent {
            source_id: "1".into(),
            item_key: "claude:s1".into(),
            source: Source::Claude,
            level: Level::Attention,
            kind: "failure".into(),
            actor: String::new(),
            title: String::new(),
            summary: String::new(),
            text: String::new(),
            target: "block:1".into(),
            occurred_at: 1,
            unclassified: false,
            standing: None,
            title_standing: None,
        };
        store.apply(&Action::Record(event), 1).unwrap();
        let store = Mutex::new(store);
        finish_closed_sessions(&store, &Rex { path: rex }).await.unwrap();
        store.into_inner().unwrap().items(false).unwrap().len()
    }

    #[tokio::test]
    async fn closed_block_finishes_its_session() {
        assert_eq!(sweep_with(r#"[ "$1 $2 $3" = "block inspect block:1" ] && exit 3"#).await, 0);
    }

    #[tokio::test]
    async fn unknown_liveness_keeps_the_item() {
        assert_eq!(sweep_with("exit 1").await, 1);
        assert_eq!(sweep_with("exit 0").await, 1);
    }

    /// Fails the first `failures` searches and counts all of them.
    struct Flaky {
        failures: usize,
        searches: std::sync::atomic::AtomicUsize,
    }

    impl History for Flaky {
        async fn history(&self, _: &str, _: &str) -> Result<Vec<Message>, SlackError> {
            Ok(vec![])
        }
        async fn message(&self, _: &str, _: &str) -> Result<Option<Message>, SlackError> {
            Ok(None)
        }
        async fn search(&self, _: &str) -> Result<Vec<Message>, SlackError> {
            let count = self.searches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if count < self.failures { Err(SlackError::Other("down".into())) } else { Ok(vec![]) }
        }
        async fn replies(&self, _: &str, _: &str, _: &str) -> Result<Vec<Message>, SlackError> {
            Ok(vec![])
        }
        async fn user(&self, _: &str) -> Result<User, SlackError> {
            Err(SlackError::Other(String::new()))
        }
    }

    /// Runs the catch-up loop for `duration` after one connection. Returns the search count and the last flag.
    async fn catch_up_for(duration: Duration, failures: usize) -> (usize, bool) {
        let directory = tempfile::tempdir().unwrap();
        let ledger = Mutex::new(Ledger::open(&directory.path().join("ledger/test.db")).unwrap());
        let store = Mutex::new(Store::open(&directory.path().join("data/test.db")).unwrap());
        let (settings, config) = (crate::config::tests::slack(), crate::config::tests::config());
        let api = Flaky { failures, searches: Default::default() };
        let (incomplete, is_incomplete) = watch::channel(false);
        let connected = Notify::new();
        connected.notify_one();
        let run = keep_caught_up(&api, &store, &ledger, &settings, &config, &connected, &incomplete);
        let _ = tokio::time::timeout(duration, run).await;
        (api.searches.into_inner(), *is_incomplete.borrow())
    }

    #[tokio::test(start_paused = true)]
    async fn catching_up_repeats_because_search_lags() {
        let (once, _) = catch_up_for(Duration::from_secs(1), 0).await;
        let (later, _) = catch_up_for(Duration::from_secs(601), 0).await;
        assert_eq!((once, later), (3, 6));
    }

    #[tokio::test(start_paused = true)]
    async fn failing_to_catch_up_is_reported_until_it_works() {
        assert!(catch_up_for(Duration::from_secs(1), 1).await.1);
        assert!(!catch_up_for(Duration::from_secs(61), 1).await.1);
    }
}
