//! In-process X/Twitter extraction.
//!
//! Formerly this spawned and spoke a JSON-lines protocol to an external
//! `xtractor` binary; the extractor now lives in [`crate::extractor`] and runs
//! inside the app. One shared [`Runtime`] is reused across requests and rebuilt
//! when the configured proxy changes. The `XTRACTOR_ERROR_JSON:` error format is
//! preserved so retry, token and search error handling stay unchanged.
use crate::download::engine::ExtractionOptions;
use crate::extractor::{self, ExtractError, Runtime};
use crate::fetch::strategy::Request;
use serde_json::Value;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::sync::Mutex;

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Pool {
    runtime: Option<Runtime>,
    proxy: u64,
}
fn pool() -> &'static Mutex<Pool> {
    static POOL: OnceLock<Mutex<Pool>> = OnceLock::new();
    POOL.get_or_init(Default::default)
}
async fn cancelled(flag: &AtomicBool) {
    while !flag.load(Ordering::Relaxed) && !SHUTDOWN.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn build_request(options: &ExtractionOptions, route: &Request, count: usize) -> extractor::Request {
    // The app does its own media/text filtering, so extraction stays unfiltered.
    extractor::Request {
        url: route.source.clone(),
        auth_token: options.auth_token.clone(),
        cursor: route.cursor.clone(),
        media_type: "all".into(),
        retweets: route.retweets.clone(),
        count: count.clamp(1, 100),
        text_tweets: true,
        no_videos: false,
    }
}

/// Keeps the structured error on the first line so callers can parse its kind,
/// retry delay and reset time, with a human-readable summary after it.
fn encode_error(error: &ExtractError) -> String {
    let json = serde_json::to_string(error).unwrap_or_else(|_| "{}".into());
    format!("XTRACTOR_ERROR_JSON:{json}\nerror: {}", error.message)
}

pub async fn request(
    options: &ExtractionOptions,
    route: &Request,
    count: usize,
    cancel: Arc<AtomicBool>,
) -> Result<Value, String> {
    let data_dir = crate::download::engine::app_data_dir()
        .ok_or("Could not locate the application data folder.")?;
    let generation = crate::network::proxy::generation();
    let mut pool = tokio::select! {
        guard = pool().lock() => guard,
        _ = cancelled(&cancel) => return Err("Extraction cancelled.".into()),
    };
    // A changed proxy needs a fresh session built through the new route.
    if pool.runtime.is_some() && pool.proxy != generation {
        pool.runtime = None;
    }
    if pool.runtime.is_none() {
        pool.runtime = Some(Runtime::new(data_dir));
        pool.proxy = generation;
    }
    let runtime = pool.runtime.as_mut().unwrap();
    let extraction = build_request(options, route, count);
    let result = tokio::select! {
        result = tokio::time::timeout(crate::network::timeouts::fetch(), runtime.execute(extraction)) =>
            match result {
                Ok(result) => result,
                Err(_) => return Err("xtractor worker timed out.".into()),
            },
        _ = cancelled(&cancel) => return Err("Extraction cancelled.".into()),
    };
    match result {
        Ok(data) if data.is_object() => Ok(data),
        Ok(_) => Err("Worker response is missing data".into()),
        Err(error) => Err(encode_error(&error)),
    }
}

pub async fn shutdown() {
    SHUTDOWN.store(true, Ordering::Relaxed);
    pool().lock().await.runtime = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_extract_unfiltered_and_carry_the_route() {
        let options = ExtractionOptions {
            auth_token: "a".repeat(40),
            retweets: "ignored".into(),
            ..Default::default()
        };
        let route = Request {
            source: "https://x.com/demo".into(),
            cursor: "next".into(),
            retweets: "include".into(),
            combined: false,
            reposts: false,
        };
        let request = build_request(&options, &route, 250);
        assert_eq!(request.url, "https://x.com/demo");
        assert_eq!(request.auth_token, "a".repeat(40));
        assert_eq!(request.cursor, "next");
        assert_eq!(request.retweets, "include");
        assert_eq!(request.count, 100, "page size is clamped to the API maximum");
        assert_eq!(request.media_type, "all");
        assert!(request.text_tweets && !request.no_videos);
    }

    #[test]
    fn encoded_errors_preserve_retry_metadata_on_the_first_line() {
        let error = ExtractError {
            retry_after_seconds: Some(5),
            ..ExtractError::new("rate_limited", "limited")
        };
        let encoded = encode_error(&error);
        assert!(encoded.starts_with("XTRACTOR_ERROR_JSON:"));
        let first = encoded.lines().next().unwrap();
        let data: Value =
            serde_json::from_str(first.trim_start_matches("XTRACTOR_ERROR_JSON:")).unwrap();
        assert_eq!(data["kind"], "rate_limited");
        assert_eq!(data["retry_after_seconds"], 5);
        assert!(encoded.contains("error: limited"));
    }

    #[tokio::test]
    async fn shutdown_clears_the_shared_runtime() {
        pool().lock().await.runtime = Some(Runtime::new(std::path::PathBuf::from(".")));
        shutdown().await;
        assert!(pool().lock().await.runtime.is_none());
        SHUTDOWN.store(false, Ordering::Relaxed);
    }
}
