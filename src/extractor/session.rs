use super::{
    error::{ExtractError, Result},
    parse::string,
    signer::Signer,
};
use reqwest::{
    Client, Method,
    cookie::{CookieStore, Jar},
    header::HeaderMap,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;

pub const USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
const BEARER: &str = "Bearer AAAAAAAAAAAAAAAAAAAAANRILgAAAAAAnNwIzUejRCOuH5E6I8xnZz4puTs%3D1Zv7ttfk8LF81IUq16cHjhLTvJu4FA33AGWWjCpTnA";
pub const USER_LOOKUP: &str = "/graphql/ck5KkZ8t5cOmoLssopN99Q/UserByScreenName";
pub const USER_REST: &str = "/graphql/8r5oa_2vD0WkhIAOkY4TTA/UserByRestId";
pub const TWEETS: &str = "/graphql/E8Wq-_jFSaU7hxVcuOPR9g/UserTweets";
pub const MEDIA: &str = "/graphql/jCRhbOzdgOHp6u9H4g2tEg/UserMedia";
pub const REPLIES: &str = "/graphql/-O3QOHrVn1aOm_cF5wyTCQ/UserTweetsAndReplies";
pub const LIKES: &str = "/graphql/TGEKkJG_meudeaFcqaxM-Q/Likes";
pub const BOOKMARKS: &str = "/graphql/pLtjrO4ubNh996M_Cubwsg/Bookmarks";
const SEARCH: &str = "/graphql/uGB-gNd5HE4TkpO70OcFNw/SearchTimeline";
const BODY_LIMIT: usize = 24 * 1024 * 1024;

pub struct Session {
    pub client: Client,
    jar: Arc<Jar>,
    token: String,
    csrf: String,
    signer: Option<Signer>,
    api_root: String,
    site_root: Url,
    lookups: HashMap<String, (Instant, Value)>,
    owner: Option<(Instant, Value)>,
    search: Option<SearchOperation>,
    pub rate_limit: Option<Value>,
    reset_at: Option<i64>,
}
#[derive(Debug)]
struct SearchOperation {
    path: String,
    features: Vec<String>,
    toggles: Vec<String>,
}

pub async fn bounded_body(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(ExtractError::new("other", "X response exceeds size limit"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > limit {
            return Err(ExtractError::new("other", "X response exceeds size limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub async fn discovery(client: &Client, address: &str, limit: usize) -> Result<String> {
    let response = client.get(address).header("Accept", "*/*").send().await?;
    if !response.status().is_success() {
        return Err(ExtractError::new(
            "network",
            format!("X discovery returned HTTP {}", response.status().as_u16()),
        ));
    }
    String::from_utf8(bounded_body(response, limit).await?)
        .map_err(|_| ExtractError::new("other", "X discovery returned invalid UTF-8"))
}

impl Session {
    pub async fn new(token: &str, data_dir: &Path) -> Result<Self> {
        let mut session = Self::with_roots(token, "https://x.com/", "https://x.com/i/api")?;
        session.signer = Signer::load_or_fetch(&session.client, data_dir).await;
        Ok(session)
    }
    fn with_roots(token: &str, site_root: &str, api_root: &str) -> Result<Self> {
        let site_root =
            Url::parse(site_root).map_err(|_| ExtractError::invalid("Invalid site root"))?;
        let jar = Arc::new(Jar::default());
        let csrf: String = (0..16)
            .map(|_| format!("{:02x}", rand::random::<u8>()))
            .collect();
        jar.add_cookie_str(&format!("ct0={csrf}; Path=/"), &site_root);
        if !token.is_empty() {
            jar.add_cookie_str(&format!("auth_token={token}; Path=/"), &site_root);
        }
        // The app's configured proxy (if any) applies to every X request.
        let client = crate::network::proxy::builder()
            .user_agent(USER_AGENT)
            .cookie_provider(jar.clone())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()?;
        Ok(Self {
            client,
            jar,
            token: token.into(),
            csrf,
            signer: None,
            api_root: api_root.into(),
            site_root,
            lookups: HashMap::new(),
            owner: None,
            search: None,
            rate_limit: None,
            reset_at: None,
        })
    }
    fn cookie(&self, name: &str) -> Option<String> {
        let header = self.jar.cookies(&self.site_root)?;
        header.to_str().ok()?.split(';').find_map(|part| {
            part.trim()
                .split_once('=')
                .filter(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
    }
    fn update_rate_limit(&mut self, headers: &HeaderMap) {
        let number = |key: &str| {
            headers
                .get(key)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<i64>().ok())
        };
        let (limit, remaining, reset) = (
            number("x-rate-limit-limit"),
            number("x-rate-limit-remaining"),
            number("x-rate-limit-reset"),
        );
        if limit.is_none() && remaining.is_none() && reset.is_none() {
            return;
        }
        self.reset_at = reset;
        let mut rate = json!({"limit":limit.unwrap_or(-1),"remaining":remaining.unwrap_or(-1)});
        if let Some(reset) = reset.and_then(|v| chrono::DateTime::from_timestamp(v, 0)) {
            rate["reset_at"] = reset
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                .into();
        }
        self.rate_limit = Some(rate);
    }
    async fn request_once(
        &mut self,
        endpoint: &str,
        variables: &Value,
        features: &Value,
        toggles: &Value,
    ) -> Result<Value> {
        let is_search = endpoint.ends_with("/SearchTimeline");
        let method = if is_search { Method::POST } else { Method::GET };
        let address = format!("{}{endpoint}", self.api_root);
        let mut request = self
            .client
            .request(method.clone(), address)
            .header("Accept", "*/*")
            .header("Accept-Language", "en-US,en;q=0.5")
            .header("Content-Type", "application/json")
            .header("Referer", self.site_root.as_str())
            .header("Authorization", BEARER)
            .header("X-Twitter-Client-Language", "en")
            .header("X-Twitter-Active-User", "yes")
            .header(
                "X-Csrf-Token",
                self.cookie("ct0").unwrap_or_else(|| self.csrf.clone()),
            )
            .header("Sec-Fetch-Dest", "empty")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Site", "same-origin");
        if !self.token.is_empty() {
            request = request.header("X-Twitter-Auth-Type", "OAuth2Session");
        }
        if let Some(signer) = &self.signer {
            request = request.header(
                "X-Client-Transaction-Id",
                signer.generate(method.as_str(), endpoint),
            );
        }
        if is_search {
            request = request.json(&json!({"queryId":endpoint.split('/').nth(2).unwrap_or_default(),"variables":variables,"features":features,"fieldToggles":toggles}));
        } else {
            request = request.query(&[
                ("variables", variables.to_string()),
                ("features", features.to_string()),
                ("fieldToggles", toggles.to_string()),
            ]);
        }
        let response = request.send().await?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        self.update_rate_limit(&headers);
        let bytes = bounded_body(response, BODY_LIMIT).await?;
        let body = serde_json::from_slice::<Value>(&bytes).ok();
        let classified = body.as_ref().and_then(classify_errors);
        if status >= 400 || classified.is_some() {
            let (kind, message) = classified.unwrap_or_else(|| {
                (
                    match status {
                        429 => "rate_limited",
                        401 => "auth_invalid",
                        403 => "ip_blocked",
                        404 => "user_not_found",
                        500 | 502 | 503 | 504 | 522 | 530 => "server_transient",
                        _ => "other",
                    }
                    .into(),
                    format!("X returned HTTP {status}"),
                )
            });
            let mut error = ExtractError::new(&kind, message);
            error.status_code = Some(status);
            error.reset_at_unix = self.reset_at;
            let retry = headers
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    v.parse::<u64>().ok().or_else(|| {
                        chrono::DateTime::parse_from_rfc2822(v)
                            .ok()
                            .map(|d| (d.timestamp() - chrono::Utc::now().timestamp()).max(0) as u64)
                    })
                })
                .or_else(|| {
                    self.reset_at
                        .map(|reset| (reset - chrono::Utc::now().timestamp()).max(0) as u64)
                });
            error.retry_after_seconds = retry.filter(|v| *v > 0);
            return Err(error);
        }
        body.ok_or_else(|| ExtractError::new("other", "X returned invalid JSON"))
    }
    async fn request(
        &mut self,
        endpoint: &str,
        variables: Value,
        features: Value,
        toggles: Value,
    ) -> Result<Value> {
        let result = tokio::time::timeout(Duration::from_secs(20), async {
            let first = self
                .request_once(endpoint, &variables, &features, &toggles)
                .await;
            if first.as_ref().is_err_and(|e| e.kind == "server_transient") {
                tokio::time::sleep(Duration::from_millis(500)).await;
                self.request_once(endpoint, &variables, &features, &toggles)
                    .await
            } else {
                first
            }
        })
        .await;
        result.unwrap_or_else(|_| Err(ExtractError::new("network", "X request timed out")))
    }
    pub async fn lookup(&mut self, handle: &str) -> Result<Value> {
        let key = handle.trim_start_matches('@').to_ascii_lowercase();
        if let Some((expiry, body)) = self.lookups.get(&key)
            && Instant::now() < *expiry
        {
            return Ok(body.clone());
        }
        let body = self
            .request(
                USER_LOOKUP,
                json!({"screen_name":key,"withGrokTranslatedBio":false}),
                profile_features(),
                json!({"withAuxiliaryUserLabels":true}),
            )
            .await?;
        if !string(&body["data"]["user"]["result"]["rest_id"]).is_empty() {
            if self.lookups.len() >= 128 {
                self.lookups.clear();
            }
            self.lookups.insert(
                key,
                (Instant::now() + Duration::from_secs(300), body.clone()),
            );
        }
        Ok(body)
    }
    pub async fn authenticated_user(&mut self) -> Result<Value> {
        if self.token.is_empty() {
            return Err(ExtractError::new(
                "auth_invalid",
                "Private lists require an auth_token from their owner",
            ));
        }
        if let Some((expiry, body)) = &self.owner
            && Instant::now() < *expiry
        {
            return Ok(body.clone());
        }
        discovery(
            &self.client,
            self.site_root.join("home").unwrap().as_str(),
            2 * 1024 * 1024,
        )
        .await?;
        let cookie = self.cookie("twid").unwrap_or_default();
        let decoded: String = url::form_urlencoded::parse(format!("value={cookie}").as_bytes())
            .next()
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        let id = decoded
            .strip_prefix("u=")
            .filter(|id| !id.is_empty() && id.len() <= 25 && id.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(|| {
                ExtractError::new(
                    "auth_invalid",
                    "Could not identify the signed-in account. Re-enter a valid auth_token",
                )
            })?;
        let body = self
            .request(
                USER_REST,
                json!({"userId":id}),
                profile_features(),
                json!({}),
            )
            .await?;
        if string(&body["data"]["user"]["result"]["rest_id"]) != id {
            return Err(ExtractError::new(
                "other",
                "Could not resolve the signed-in account's user ID",
            ));
        }
        self.owner = Some((Instant::now() + Duration::from_secs(300), body.clone()));
        Ok(body)
    }
    pub async fn timeline(
        &mut self,
        endpoint: &str,
        id: &str,
        count: usize,
        cursor: &str,
    ) -> Result<Value> {
        let mut variables = json!({"count":count,"includePromotedContent":false});
        if endpoint != BOOKMARKS {
            variables["userId"] = id.into();
            variables["withVoice"] = true.into();
            if endpoint == REPLIES {
                variables["withCommunity"] = true.into();
            } else {
                variables["withQuickPromoteEligibilityTweetFields"] = false.into();
            }
            if endpoint == MEDIA || endpoint == LIKES {
                variables["withClientEventToken"] = false.into();
                variables["withBirdwatchNotes"] = false.into();
            }
        }
        if !cursor.is_empty() {
            variables["cursor"] = cursor.into();
        }
        self.request(
            endpoint,
            variables,
            timeline_features(),
            json!({"withArticlePlainText":false}),
        )
        .await
    }
    pub async fn search(
        &mut self,
        query: &str,
        product: &str,
        count: usize,
        cursor: &str,
    ) -> Result<Value> {
        let mut variables = json!({"rawQuery":query,"count":count,"querySource":"typed_query","product":product,"withGrokTranslatedBio":false,"includePromotedContent":false});
        if !cursor.is_empty() {
            variables["cursor"] = cursor.into();
        }
        let result = self.search_request(variables.clone()).await;
        if result
            .as_ref()
            .is_err_and(|error| error.status_code == Some(404))
        {
            if let Ok(operation) = self.discover_search().await {
                self.search = Some(operation);
                return self.search_request(variables).await.map_err(search_error);
            }
            return result.map_err(search_error);
        }
        result
    }
    async fn search_request(&mut self, variables: Value) -> Result<Value> {
        let mut features = timeline_features();
        let mut toggles = json!({"withArticlePlainText":false});
        let path = if let Some(operation) = &self.search {
            for feature in &operation.features {
                features
                    .as_object_mut()
                    .unwrap()
                    .entry(feature.clone())
                    .or_insert(false.into());
            }
            for toggle in &operation.toggles {
                toggles[toggle] = false.into();
            }
            operation.path.clone()
        } else {
            SEARCH.into()
        };
        self.request(&path, variables, features, toggles).await
    }
    async fn discover_search(&self) -> Result<SearchOperation> {
        let page = discovery(&self.client, self.site_root.as_str(), 2 * 1024 * 1024).await?;
        let pattern = regex::Regex::new(
            r"https://abs\.twimg\.com/responsive-web/client-web/main\.[A-Za-z0-9_-]+\.js",
        )
        .unwrap();
        let bundle = pattern
            .find(&page)
            .ok_or_else(|| ExtractError::new("other", "Official main bundle was not found"))?;
        parse_search_operation(&discovery(&self.client, bundle.as_str(), 10 * 1024 * 1024).await?)
    }
}
fn search_error(mut error: ExtractError) -> ExtractError {
    if error.status_code == Some(404) {
        error.kind = "other".into();
        error.message = "Search endpoint is unavailable; X may have changed its search API".into();
        error.retry_after_seconds = None;
        error.reset_at_unix = None;
    }
    error
}
fn parse_search_operation(script: &str) -> Result<SearchOperation> {
    let pattern = regex::Regex::new(
        r#"queryId\s*:\s*"([A-Za-z0-9_-]{10,80})"\s*,\s*operationName\s*:\s*"SearchTimeline""#,
    )
    .unwrap();
    let captures = pattern
        .captures(script)
        .ok_or_else(|| ExtractError::new("other", "SearchTimeline operation was not found"))?;
    let start = captures.get(0).unwrap().end();
    let end = script[start..]
        .char_indices()
        .nth(4096)
        .map_or(script.len(), |(offset, _)| start + offset);
    let record = script[start..end].split("}}").next().unwrap_or_default();
    let metadata = |key: &str| -> Result<Vec<String>> {
        let pattern = regex::Regex::new(&format!(r"{key}\s*:\s*(\[[^\]]*\])")).unwrap();
        match pattern.captures(record) {
            Some(value) => Ok(serde_json::from_str(&value[1])?),
            None => Ok(vec![]),
        }
    };
    Ok(SearchOperation {
        path: format!("/graphql/{}/SearchTimeline", &captures[1]),
        features: metadata("featureSwitches")?,
        toggles: metadata("fieldToggles")?,
    })
}
fn classify_errors(body: &Value) -> Option<(String, String)> {
    let errors = body["errors"].as_array().filter(|v| !v.is_empty())?;
    for error in errors {
        let message = string(&error["message"]);
        let lower = message.to_ascii_lowercase();
        let code = error["code"].as_u64().unwrap_or_default();
        let kind = if lower.contains("could not authenticate") || [32, 89, 215].contains(&code) {
            "auth_invalid"
        } else if lower.contains("account is temporarily locked")
            || lower.contains("account has been locked")
            || code == 326
        {
            "account_locked"
        } else if lower.contains("has been suspended") || code == 63 {
            "user_suspended"
        } else if lower.contains("rate limit") || code == 88 {
            "rate_limited"
        } else if lower.starts_with("timeout") || error["source"] == "Server" {
            "server_transient"
        } else {
            continue;
        };
        return Some((kind.into(), message.chars().take(400).collect()));
    }
    Some((
        "other".into(),
        string(&errors[0]["message"]).chars().take(400).collect(),
    ))
}
fn profile_features() -> Value {
    json!({"hidden_profile_subscriptions_enabled":true,"payments_enabled":false,"rweb_xchat_enabled":false,
        "profile_label_improvements_pcf_label_in_post_enabled":true,"rweb_tipjar_consumption_enabled":true,"verified_phone_label_enabled":false,
        "highlights_tweets_tab_ui_enabled":true,"responsive_web_twitter_article_notes_tab_enabled":true,"subscriptions_feature_can_gift_premium":true,
        "creator_subscriptions_tweet_preview_api_enabled":true,"responsive_web_graphql_skip_user_profile_image_extensions_enabled":false,
        "responsive_web_graphql_timeline_navigation_enabled":true,"subscriptions_verification_info_is_identity_verified_enabled":true,
        "subscriptions_verification_info_verified_since_enabled":true})
}
fn timeline_features() -> Value {
    serde_json::from_str(include_str!("timeline_features.json"))
        .expect("embedded feature flags are valid JSON")
}
