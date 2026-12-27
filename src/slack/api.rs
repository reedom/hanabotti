//! The few Slack Web API methods this app needs.
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;

use super::Message;
use crate::config;
use crate::outbox::{Approved, PostError, escape};

#[derive(Debug)]
pub enum SlackError {
    /// The token no longer works. Retrying cannot help.
    Auth(String),
    Other(String),
}

impl fmt::Display for SlackError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SlackError::Auth(reason) => write!(formatter, "Slack authorization failed: {reason}"),
            SlackError::Other(reason) => write!(formatter, "Slack request failed: {reason}"),
        }
    }
}

impl std::error::Error for SlackError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub is_bot: bool,
}

pub struct SlackApi {
    client: reqwest::Client,
    base_url: String,
    app_token: String,
    user_token: String,
    users: Mutex<HashMap<String, User>>,
}

const HISTORY_PAGE: &str = "200";
const SEARCH_PAGE_SIZE: &str = "100";
/// A search that needs more pages than this is cut off; older messages stay in Slack.
const SEARCH_MAX_PAGES: u64 = 10;
const MAX_RETRY_AFTER_SECONDS: u64 = 120;
/// Slack answers with these when the token itself is the problem.
const AUTH_ERRORS: [&str; 6] =
    ["invalid_auth", "token_revoked", "token_expired", "account_inactive", "not_authed", "missing_scope"];

/// Slack may have done the work before it answers with one of these.
const UNCLEAR_ERRORS: [&str; 4] = ["fatal_error", "internal_error", "request_timeout", "service_unavailable"];
/// Where a trial run sends to, in place of Slack.
pub const TRIAL_URL_VARIABLE: &str = "HANABOTTI_SLACK_URL";

/// A channel, or a conversation with people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Channel(String),
    /// The ID of the other person.
    Person(String),
    /// Slack joins the names of the people.
    Group(String),
}

fn transport_error(error: reqwest::Error) -> SlackError {
    // The URL may carry a search query, and the token is only in a header, so report neither.
    SlackError::Other(error.without_url().to_string())
}

impl SlackApi {
    pub fn new(app_token: &str, user_token: &str) -> SlackApi {
        Self::with_base_url("https://slack.com", app_token, user_token)
    }

    /// A trial run never sees the real tokens.
    pub fn from_environment() -> anyhow::Result<SlackApi> {
        if !config::is_trial() {
            let token = config::keychain_token;
            return Ok(SlackApi::new(&token(config::APP_TOKEN)?, &token(config::USER_TOKEN)?));
        }
        match config::stand_in(TRIAL_URL_VARIABLE) {
            Some(url) => Ok(Self::with_base_url(&url, "trial", "trial")),
            None => anyhow::bail!("a trial run does not reach Slack"),
        }
    }

    /// Posts as the user, and never tries again. Returns the timestamp of the message.
    pub async fn post(&self, approved: &Approved) -> Result<String, PostError> {
        let text = escape(&approved.text);
        let mut parameters = vec![("channel", approved.channel.as_str()), ("text", &text)];
        parameters.extend(approved.thread_ts.as_deref().map(|ts| ("thread_ts", ts)));
        let request = self.client.post(format!("{}/api/chat.postMessage", self.base_url));
        let sent = request.bearer_auth(&self.user_token).form(&parameters).send().await;
        let response = sent.map_err(|error| {
            let is_unsent = error.is_connect() || error.is_builder();
            let reason = error.without_url().to_string();
            if is_unsent { PostError::NotSent(reason) } else { PostError::Unknown(reason) }
        })?;
        let status = response.status();
        if status.is_client_error() {
            return Err(PostError::NotSent(format!("Slack answered {status}")));
        }
        if !status.is_success() {
            return Err(PostError::Unknown(format!("Slack answered {status}")));
        }
        let body: Value = response.json().await.map_err(|error| PostError::Unknown(error.without_url().to_string()))?;
        match (body["ok"].as_bool(), body["ts"].as_str(), body["error"].as_str()) {
            (Some(true), Some(ts), _) => Ok(ts.to_string()),
            (Some(false), _, Some(reason)) if !UNCLEAR_ERRORS.contains(&reason) => {
                Err(PostError::NotSent(reason.to_string()))
            }
            (_, _, reason) => Err(PostError::Unknown(reason.unwrap_or("unexpected answer").to_string())),
        }
    }

    /// One message of any conversation, inside or outside of a thread.
    pub async fn message_at(&self, channel: &str, ts: &str) -> Result<Option<Message>, SlackError> {
        let parameters = [("channel", channel), ("ts", ts), ("limit", "1")];
        let body = self.call("conversations.replies", &self.user_token, &parameters).await?;
        Ok(body["messages"].get(0).and_then(|value| Message::from_json(channel, "", value)))
    }

    /// Search knows the name of a channel with messages. Asking for it directly needs more scopes.
    pub async fn place(&self, channel: &str) -> Result<Option<Place>, SlackError> {
        let query = format!("in:<#{channel}>");
        let body = self.call("search.messages", &self.user_token, &[("query", &query), ("count", "1")]).await?;
        let found = &body["messages"]["matches"][0]["channel"];
        Ok(found["name"].as_str().filter(|_| found["id"] == channel).map(|name| {
            if found["is_im"] == true {
                Place::Person(name.to_string())
            } else if found["is_mpim"] == true {
                Place::Group(name.to_string())
            } else {
                Place::Channel(name.to_string())
            }
        }))
    }

    fn with_base_url(base_url: &str, app_token: &str, user_token: &str) -> SlackApi {
        SlackApi {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                // Following one could post a message twice.
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("the HTTP client has a static configuration"),
            base_url: base_url.to_string(),
            app_token: app_token.to_string(),
            user_token: user_token.to_string(),
            users: Mutex::default(),
        }
    }

    async fn call(&self, method: &str, token: &str, parameters: &[(&str, &str)]) -> Result<Value, SlackError> {
        let mut retried = false;
        loop {
            let response = self
                .client
                .post(format!("{}/api/{method}", self.base_url))
                .bearer_auth(token)
                .form(parameters)
                .send()
                .await
                .map_err(transport_error)?;
            if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS && !retried {
                retried = true;
                let seconds = response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(1u64);
                tokio::time::sleep(Duration::from_secs(seconds.min(MAX_RETRY_AFTER_SECONDS))).await;
                continue;
            }
            let body: Value =
                response.error_for_status().map_err(transport_error)?.json().await.map_err(transport_error)?;
            if body["ok"] == true {
                return Ok(body);
            }
            let reason = format!("{method}: {}", body["error"].as_str().unwrap_or("unknown error"));
            let is_auth = body["error"].as_str().is_some_and(|error| AUTH_ERRORS.contains(&error));
            return Err(if is_auth { SlackError::Auth(reason) } else { SlackError::Other(reason) });
        }
    }

    pub async fn socket_url(&self) -> Result<String, SlackError> {
        let body = self.call("apps.connections.open", &self.app_token, &[]).await?;
        body["url"].as_str().map(str::to_string).ok_or_else(|| SlackError::Other("no socket URL".into()))
    }

    /// Messages of a DM after `oldest`, oldest first.
    pub async fn history(&self, channel: &str, oldest: &str) -> Result<Vec<Message>, SlackError> {
        let mut messages = Vec::new();
        let mut cursor = String::new();
        loop {
            let parameters = [("channel", channel), ("oldest", oldest), ("limit", HISTORY_PAGE), ("cursor", &cursor)];
            let body = self.call("conversations.history", &self.user_token, &parameters).await?;
            let page = body["messages"].as_array().into_iter().flatten();
            messages.extend(page.filter_map(|value| Message::from_json(channel, "im", value)));
            cursor = body["response_metadata"]["next_cursor"].as_str().unwrap_or_default().to_string();
            if cursor.is_empty() {
                messages.reverse();
                return Ok(messages);
            }
        }
    }

    /// One message of a DM, or None when it was deleted.
    pub async fn message(&self, channel: &str, ts: &str) -> Result<Option<Message>, SlackError> {
        let parameters = [("channel", channel), ("oldest", ts), ("latest", ts), ("inclusive", "true"), ("limit", "1")];
        let body = self.call("conversations.history", &self.user_token, &parameters).await?;
        Ok(body["messages"].get(0).and_then(|value| Message::from_json(channel, "im", value)))
    }

    /// The messages of a thread after `oldest`, and always the first one.
    pub async fn replies(&self, channel: &str, thread_ts: &str, oldest: &str) -> Result<Vec<Message>, SlackError> {
        let mut messages = Vec::new();
        let mut cursor = String::new();
        loop {
            let parameters = [
                ("channel", channel),
                ("ts", thread_ts),
                ("oldest", oldest),
                ("limit", HISTORY_PAGE),
                ("cursor", &cursor),
            ];
            let body = self.call("conversations.replies", &self.user_token, &parameters).await?;
            let page = body["messages"].as_array().into_iter().flatten();
            messages.extend(page.filter_map(|value| Message::from_json(channel, "", value)));
            cursor = body["response_metadata"]["next_cursor"].as_str().unwrap_or_default().to_string();
            if cursor.is_empty() {
                return Ok(messages);
            }
        }
    }

    /// Matching messages, oldest first.
    pub async fn search(&self, query: &str) -> Result<Vec<Message>, SlackError> {
        let mut messages = Vec::new();
        for page in 1..=SEARCH_MAX_PAGES {
            let page_number = page.to_string();
            let parameters =
                [("query", query), ("sort", "timestamp"), ("count", SEARCH_PAGE_SIZE), ("page", &page_number)];
            let body = self.call("search.messages", &self.user_token, &parameters).await?;
            let matches = body["messages"]["matches"].as_array().into_iter().flatten();
            messages.extend(matches.filter_map(Message::from_search_match));
            if page >= body["messages"]["paging"]["pages"].as_u64().unwrap_or(0) {
                break;
            }
        }
        messages.reverse();
        Ok(messages)
    }

    pub async fn user(&self, id: &str) -> Result<User, SlackError> {
        if let Some(user) = self.users.lock().expect("no panics while locked").get(id) {
            return Ok(user.clone());
        }
        let body = self.call("users.info", &self.user_token, &[("user", id)]).await?;
        let profile = &body["user"]["profile"];
        let name = [&profile["display_name"], &profile["real_name"], &body["user"]["name"]]
            .into_iter()
            .filter_map(Value::as_str)
            .find(|name| !name.is_empty())
            .unwrap_or(id)
            .to_string();
        // Slackbot is reported as a person.
        let user = User { name, is_bot: body["user"]["is_bot"] == true || id == "USLACKBOT" };
        self.users.lock().expect("no panics while locked").insert(id.to_string(), user.clone());
        Ok(user)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::is_local;
    use crate::outbox::Service;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Answers each connection with the next canned response and returns the request heads.
    async fn api(responses: Vec<&'static str>) -> (SlackApi, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = vec![0; 8192];
                let length = stream.read(&mut buffer).await.unwrap();
                requests.push(String::from_utf8_lossy(&buffer[..length]).into_owned());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        (SlackApi::with_base_url(&base_url, "xapp-secret", "xoxp-secret"), server)
    }

    macro_rules! ok {
        ($body:expr) => {
            concat!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n", $body)
        };
    }

    fn approved() -> Approved {
        Approved {
            is_unapproved: false,
            question: 1,
            service: Service::Slack,
            channel: "C1".into(),
            thread_ts: Some("100.1".into()),
            text: "a < b".into(),
            ticket: None,
        }
    }

    #[tokio::test]
    async fn post_answers_the_thread_as_the_user() {
        let (api, server) = api(vec![ok!(r#"{"ok":true,"ts":"200.1"}"#)]).await;
        assert_eq!(api.post(&approved()).await, Ok("200.1".into()));
        let request = server.await.unwrap().remove(0);
        assert!(request.contains("Bearer xoxp-secret"));
        assert!(request.contains("channel=C1&text=a+%26lt%3B+b&thread_ts=100.1"), "{request}");
    }

    #[tokio::test]
    async fn post_is_never_repeated_and_tells_whether_it_may_have_gone_out() {
        for (response, is_unsent) in [
            (ok!(r#"{"ok":false,"error":"is_archived"}"#), true),
            (ok!(r#"{"ok":false,"error":"missing_scope"}"#), true),
            (
                "HTTP/1.1 429 Too Many Requests\r\nretry-after: 0\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                true,
            ),
            (ok!(r#"{"ok":false,"error":"internal_error"}"#), false),
            ("HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n", false),
            (ok!("<html>"), false),
            ("", false),
        ] {
            let (api, server) = api(vec![response]).await;
            let error = api.post(&approved()).await.unwrap_err();
            assert_eq!(matches!(error, PostError::NotSent(_)), is_unsent, "{response}: {error:?}");
            assert!(!format!("{error:?}").contains("xoxp-"));
            assert_eq!(server.await.unwrap().len(), 1);
        }
        let nowhere = SlackApi::with_base_url("http://127.0.0.1:1", "xapp-secret", "xoxp-secret");
        assert!(matches!(nowhere.post(&approved()).await, Err(PostError::NotSent(_))));
    }

    #[tokio::test]
    async fn redirect_does_not_post_again() {
        let redirect =
            "HTTP/1.1 307 Temporary Redirect\r\nlocation: /again\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        let (api, _server) = api(vec![redirect, ok!(r#"{"ok":true,"ts":"200.1"}"#)]).await;
        assert!(matches!(api.post(&approved()).await, Err(PostError::Unknown(_))));
    }

    #[test]
    fn trial_reaches_this_computer_only() {
        assert!(is_local("http://127.0.0.1:47921"));
        for url in ["http://127.0.0.1:1@example.com", "https://slack.com", "http://127.0.0.1.example.com:1", ""] {
            assert!(!is_local(url), "{url}");
        }
    }

    #[tokio::test]
    async fn place_is_the_channel_itself_or_unknown() {
        let found =
            ok!(r#"{"ok":true,"messages":{"matches":[{"channel":{"id":"C1","name":"support","is_im":false}}]}}"#);
        let (api, _server) = api(vec![found, found]).await;
        assert_eq!(api.place("C1").await.unwrap(), Some(Place::Channel("support".into())));
        assert_eq!(api.place("C2").await.unwrap(), None);
    }

    #[tokio::test]
    async fn revoked_token_is_an_auth_error_without_the_token() {
        let (api, _server) = api(vec![ok!(r#"{"ok":false,"error":"token_revoked"}"#)]).await;
        let error = api.history("D1", "0").await.unwrap_err();
        assert!(matches!(error, SlackError::Auth(_)));
        assert!(!format!("{error:?} {error}").contains("xoxp-"));
    }

    #[tokio::test]
    async fn unreachable_server_is_not_an_auth_error_and_hides_the_token() {
        let api = SlackApi::with_base_url("http://127.0.0.1:1", "xapp-secret", "xoxp-secret");
        let error = api.socket_url().await.unwrap_err();
        assert!(matches!(error, SlackError::Other(_)));
        assert!(!format!("{error:?}").contains("xapp-"));
    }

    #[tokio::test]
    async fn rate_limit_is_retried_once_after_the_given_delay() {
        let limited =
            "HTTP/1.1 429 Too Many Requests\r\nretry-after: 0\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        let (api, server) = api(vec![limited, ok!(r#"{"ok":true,"url":"wss://x"}"#)]).await;
        assert_eq!(api.socket_url().await.unwrap(), "wss://x");
        let requests = server.await.unwrap();
        assert!(requests[1].contains("Bearer xapp-secret"));
    }

    #[tokio::test]
    async fn history_follows_pages_and_returns_oldest_first() {
        let (api, server) = api(vec![
            ok!(r#"{"ok":true,"messages":[{"ts":"3.1","text":"c"},{"ts":"2.1","text":"b"}],"response_metadata":{"next_cursor":"next"}}"#),
            ok!(r#"{"ok":true,"messages":[{"ts":"1.1","text":"a"}],"response_metadata":{"next_cursor":""}}"#),
        ])
        .await;
        let order: Vec<_> = api.history("D1", "0.5").await.unwrap().into_iter().map(|message| message.ts).collect();
        assert_eq!(order, ["1.1", "2.1", "3.1"]);
        assert!(server.await.unwrap()[1].contains("cursor=next"));
    }

    #[tokio::test]
    async fn replies_follow_pages() {
        let (api, server) = api(vec![
            ok!(r#"{"ok":true,"messages":[{"ts":"1.1"},{"ts":"2.1","thread_ts":"1.1"}],"response_metadata":{"next_cursor":"next"}}"#),
            ok!(r#"{"ok":true,"messages":[{"ts":"1.1"},{"ts":"3.1","thread_ts":"1.1"}]}"#),
        ])
        .await;
        let order: Vec<_> = api.replies("C1", "1.1", "1.5").await.unwrap().into_iter().map(|one| one.ts).collect();
        assert_eq!(order, ["1.1", "2.1", "1.1", "3.1"]);
        assert!(server.await.unwrap()[1].contains("ts=1.1&oldest=1.5&limit=200&cursor=next"));
    }

    #[tokio::test]
    async fn user_is_looked_up_once() {
        let (api, _server) = api(vec![ok!(
            r#"{"ok":true,"user":{"name":"hanako","is_bot":false,"profile":{"display_name":"","real_name":"Hanako"}}}"#
        )])
        .await;
        for _ in 0..2 {
            assert_eq!(api.user("U1").await.unwrap(), User { name: "Hanako".into(), is_bot: false });
        }
    }
}
