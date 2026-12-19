use super::{
    Request,
    error::{ExtractError, Result},
    parse,
    session::{self, Session},
};
use serde_json::{Value, json};
use url::Url;

#[derive(Debug, PartialEq)]
pub enum Target {
    User { handle: String, timeline: String },
    Likes,
    Bookmarks,
    Search { query: String, product: String },
}
pub fn classify(input: &str) -> Result<Target> {
    let input = input.trim();
    let normalized = if !input.contains('/') {
        format!("https://x.com/{}", input.trim_start_matches('@'))
    } else if !input.contains("://") {
        format!("https://{input}")
    } else {
        input.into()
    };
    let url = Url::parse(&normalized)
        .map_err(|_| ExtractError::invalid("Use an X/Twitter URL or account handle"))?;
    if !["http", "https"].contains(&url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !matches!(
            url.host_str(),
            Some("x.com" | "www.x.com" | "twitter.com" | "www.twitter.com" | "mobile.twitter.com")
        )
    {
        return Err(ExtractError::invalid(
            "Use an X/Twitter URL or account handle",
        ));
    }
    let path = url.path().trim_matches('/');
    if path == "i/likes" {
        return Ok(Target::Likes);
    }
    if path == "i/bookmarks" {
        return Ok(Target::Bookmarks);
    }
    if path == "search" {
        let query = url
            .query_pairs()
            .find(|(key, _)| key == "q")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        if query.trim().is_empty() || query.len() > 4096 || query.chars().any(char::is_control) {
            return Err(ExtractError::invalid("Search requires a valid q parameter"));
        }
        let people = url
            .query_pairs()
            .any(|(key, value)| key == "f" && value == "user");
        if people && query.chars().count() > 200 {
            return Err(ExtractError::invalid(
                "Account search requires 1-200 characters",
            ));
        }
        let product = if people {
            "People"
        } else if ["filter:images", "filter:media", "filter:videos"]
            .iter()
            .any(|term| query.contains(term))
        {
            "Media"
        } else {
            "Latest"
        };
        return Ok(Target::Search {
            query,
            product: product.into(),
        });
    }
    let parts: Vec<_> = path.split('/').collect();
    let handle = parts
        .first()
        .copied()
        .unwrap_or_default()
        .trim_start_matches('@');
    if handle.is_empty()
        || handle.len() > 15
        || !handle
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        || [
            "i",
            "home",
            "search",
            "explore",
            "settings",
            "messages",
            "notifications",
        ]
        .contains(&handle.to_ascii_lowercase().as_str())
        || parts.len() > 2
    {
        return Err(ExtractError::invalid(
            "Use a profile, media, replies, Likes, Bookmarks, or search URL",
        ));
    }
    let timeline = match parts.get(1).copied().unwrap_or_default() {
        "" | "tweets" | "timeline" => "tweets",
        "media" => "media",
        "with_replies" => "with_replies",
        "likes" => "likes",
        _ => return Err(ExtractError::invalid("Unsupported timeline URL")),
    };
    Ok(Target::User {
        handle: handle.into(),
        timeline: timeline.into(),
    })
}
pub async fn run(session: &mut Session, request: &Request) -> Result<Value> {
    let target = classify(&request.url)?;
    let (account, endpoint) = match &target {
        Target::Likes | Target::Bookmarks => {
            let body = session.authenticated_user().await?;
            (
                parse::account(&body["data"]["user"]["result"], false)?,
                if target == Target::Likes {
                    session::LIKES
                } else {
                    session::BOOKMARKS
                },
            )
        }
        Target::User { handle, timeline } => {
            let body = if timeline == "likes" {
                session.authenticated_user().await?
            } else {
                session.lookup(handle).await?
            };
            let account = parse::account(&body["data"]["user"]["result"], false)?;
            if timeline == "likes"
                && !handle.eq_ignore_ascii_case(parse::string(&account["username"]))
            {
                return Err(ExtractError::new(
                    "private_source_mismatch",
                    "Likes are private. Use https://x.com/i/likes or the signed-in account's username",
                ));
            }
            (
                account,
                match timeline.as_str() {
                    "media" => session::MEDIA,
                    "with_replies" => session::REPLIES,
                    "likes" => session::LIKES,
                    _ => session::TWEETS,
                },
            )
        }
        Target::Search { query, product } => {
            let body = session
                .search(
                    query,
                    product,
                    if product == "People" {
                        request.count.min(40)
                    } else {
                        request.count
                    },
                    &request.cursor,
                )
                .await?;
            if product == "People" {
                let (accounts, cursor) = parse::search_accounts(&body)?;
                return Ok(with_rate_limit(
                    json!({"accounts":accounts,"has_more":!cursor.is_empty(),"next_cursor":cursor}),
                    session,
                ));
            }
            let (tweets, cursor, has_more) = parse::timeline(&body)?;
            return Ok(with_rate_limit(
                json!({"account":{},"tweets":filter(tweets,request),"next_cursor":cursor,"has_more":has_more}),
                session,
            ));
        }
    };
    let body = session
        .timeline(
            endpoint,
            parse::string(&account["id"]),
            request.count,
            &request.cursor,
        )
        .await?;
    let (tweets, cursor, has_more) = parse::timeline(&body)?;
    Ok(with_rate_limit(
        json!({"account":account,"tweets":filter(tweets,request),"next_cursor":cursor,"has_more":has_more}),
        session,
    ))
}
fn with_rate_limit(mut response: Value, session: &Session) -> Value {
    if let Some(rate) = &session.rate_limit {
        response["rate_limit"] = rate.clone();
    }
    response
}
fn filter(mut tweets: Vec<Value>, request: &Request) -> Vec<Value> {
    tweets.retain_mut(|tweet| {
        if request.retweets == "skip" && tweet["is_repost"] == true {
            return false;
        }
        if let Some(media) = tweet["media"].as_array_mut() {
            for (index, item) in media.iter_mut().enumerate() {
                item["media_position"] = json!(index + 1);
            }
            media.retain(|item| {
                (!request.no_videos || item["type"] != "video")
                    && (request.media_type == "all" || item["type"] == request.media_type)
            });
            !media.is_empty() || request.text_tweets
        } else {
            request.text_tweets
        }
    });
    tweets
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn client_sources_and_search_routes_are_recognized() {
        assert_eq!(
            classify("@Owner").unwrap(),
            Target::User {
                handle: "Owner".into(),
                timeline: "tweets".into()
            }
        );
        assert_eq!(
            classify("twitter.com/owner/media").unwrap(),
            Target::User {
                handle: "owner".into(),
                timeline: "media".into()
            }
        );
        assert_eq!(classify("https://x.com/i/likes").unwrap(), Target::Likes);
        assert_eq!(
            classify("https://x.com/i/bookmarks").unwrap(),
            Target::Bookmarks
        );
        assert_eq!(
            classify("https://x.com/search?q=from%3Aowner+filter%3Amedia&f=live").unwrap(),
            Target::Search {
                query: "from:owner filter:media".into(),
                product: "Media".into()
            }
        );
        assert!(classify("https://example.com/owner").is_err());
        assert!(classify("https://x.com/owner/status/100").is_err());
        assert!(classify("https://user:password@x.com/owner").is_err());
    }
    #[test]
    fn media_position_survives_filtering_and_resets_per_tweet() {
        let tweets = vec![
            json!({"tweet_id":"1","is_repost":false,"media":[{"type":"video"},{"type":"photo"}]}),
            json!({"tweet_id":"2","is_repost":true,"media":[{"type":"photo"}]}),
            json!({"tweet_id":"3","media":[]}),
        ];
        let request = Request {
            media_type: "photo".into(),
            ..Request::default()
        };
        let filtered = filter(tweets.clone(), &request);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["media"].as_array().unwrap().len(), 1);
        let request = Request {
            retweets: "include".into(),
            no_videos: true,
            text_tweets: true,
            ..Request::default()
        };
        let filtered = filter(tweets, &request);
        assert_eq!(filtered.len(), 3);
        assert_eq!(filtered[0]["media"][0]["media_position"], 2);
        assert_eq!(filtered[1]["media"][0]["media_position"], 1);
        assert_eq!(filtered[0]["media"].as_array().unwrap().len(), 1);
    }
}
