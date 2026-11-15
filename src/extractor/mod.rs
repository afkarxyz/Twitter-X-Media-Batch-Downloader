//! In-process X/Twitter timeline extractor.
//!
//! This is the former standalone `xtractor` worker, brought into the app so no
//! external binary is downloaded or spawned. The upstream "grabber" that
//! uploaded timelines and auth tokens to third-party servers is deliberately
//! omitted: tokens never leave the machine and are only sent to X itself.

mod error;
mod extract;
mod parse;
mod session;
mod signer;

pub use error::{ExtractError, Result};

use serde::Deserialize;
use serde_json::Value;
use session::Session;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// One extraction request. Field names match the former worker protocol so the
/// surrounding app code and its JSON error handling are unchanged.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Request {
    pub url: String,
    pub auth_token: String,
    pub cursor: String,
    #[serde(rename = "type")]
    pub media_type: String,
    pub retweets: String,
    pub count: usize,
    pub text_tweets: bool,
    pub no_videos: bool,
}
impl Default for Request {
    fn default() -> Self {
        Self {
            url: String::new(),
            auth_token: String::new(),
            cursor: String::new(),
            media_type: "all".into(),
            retweets: "skip".into(),
            count: 100,
            text_tweets: false,
            no_videos: false,
        }
    }
}
impl Request {
    pub fn validate(&mut self) -> Result<()> {
        self.auth_token = self.auth_token.trim().to_owned();
        if !self.auth_token.is_empty()
            && (self.auth_token.len() != 40
                || !self.auth_token.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err(ExtractError::new(
                "auth_invalid",
                "auth_token must contain exactly 40 ASCII letters or digits",
            ));
        }
        if self.url.len() > 8192 || self.cursor.len() > 16384 || !(1..=100).contains(&self.count) {
            return Err(ExtractError::invalid("Invalid worker request limits"));
        }
        if !["all", "photo", "video", "animated_gif"].contains(&self.media_type.as_str())
            || !["skip", "include", "original"].contains(&self.retweets.as_str())
        {
            return Err(ExtractError::invalid("Invalid media type or retweets mode"));
        }
        let target = extract::classify(&self.url)?;
        if self.auth_token.is_empty()
            && (matches!(target, extract::Target::Likes | extract::Target::Bookmarks)
                || matches!(target, extract::Target::User { ref timeline, .. } if timeline == "likes"))
        {
            return Err(ExtractError::new(
                "auth_invalid",
                "Private lists require an auth_token from their owner",
            ));
        }
        Ok(())
    }
}

/// A reusable extractor. One signed-in X session is cached per auth token and
/// refreshed every three hours, mirroring the former worker's behaviour.
pub struct Runtime {
    data_dir: PathBuf,
    session: Option<(String, Instant, Session)>,
}
impl Runtime {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            session: None,
        }
    }
    pub async fn execute(&mut self, mut request: Request) -> Result<Value> {
        request.validate()?;
        if self.session.as_ref().is_none_or(|(token, expiry, _)| {
            *token != request.auth_token || Instant::now() >= *expiry
        }) {
            let session = Session::new(&request.auth_token, &self.data_dir).await?;
            self.session = Some((
                request.auth_token.clone(),
                Instant::now() + Duration::from_secs(3 * 3600),
                session,
            ));
        }
        let (_, _, session) = self.session.as_mut().expect("session initialized");
        match tokio::time::timeout(Duration::from_secs(300), extract::run(session, &request)).await {
            Ok(Ok(data)) => Ok(data),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(ExtractError::new("network", "Extraction timed out")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_credentials_are_never_echoed_in_errors() {
        let token = "secret-token\nCookie: stolen";
        let mut request = Request {
            url: "owner".into(),
            auth_token: token.into(),
            ..Request::default()
        };
        let error = request.validate().unwrap_err();
        assert!(!error.to_string().contains(token));
        assert_eq!(error.kind, "auth_invalid");
    }
}
