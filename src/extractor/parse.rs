use super::error::{ExtractError, Result};
use serde_json::{Value, json};
use std::collections::HashSet;
use url::Url;

pub fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn number(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .unwrap_or(0)
}
fn boolean(value: &Value) -> bool {
    value.as_bool().unwrap_or(false)
}
fn prefer<'a>(first: &'a Value, second: &'a Value) -> &'a str {
    if string(first).is_empty() {
        string(second)
    } else {
        string(first)
    }
}

fn avatar_url(value: &str) -> String {
    let Some((stem, extension)) = value.rsplit_once('.') else {
        return value.into();
    };
    let stem = ["_mini", "_normal", "_bigger", "_200x200", "_400x400"]
        .iter()
        .find_map(|suffix| stem.strip_suffix(suffix))
        .unwrap_or(stem);
    format!("{stem}.{extension}")
}
fn avatar_variants(value: &str) -> Vec<Value> {
    if value.is_empty() {
        return vec![];
    }
    let Some((stem, extension)) = value.rsplit_once('.') else {
        return vec![];
    };
    [
        ("mini", "_mini"),
        ("normal", "_normal"),
        ("bigger", "_bigger"),
        ("200x200", "_200x200"),
        ("400x400", "_400x400"),
        ("orig", ""),
    ]
    .into_iter()
    .map(|(name, suffix)| json!({"name":name,"url":format!("{stem}{suffix}.{extension}")}))
    .collect()
}
fn banner_variants(value: &str) -> Vec<Value> {
    if value.is_empty() {
        return vec![];
    }
    ["300x100", "600x200", "1500x500", "mobile", "mobile_retina", "web", "web_retina", "ipad", "ipad_retina", "orig"].into_iter().map(|name| json!({"name":name,"url":if name == "orig" {value.trim_end_matches('/').to_owned()} else {format!("{}/{name}",value.trim_end_matches('/'))}})).collect()
}
pub fn account(user: &Value, search: bool) -> Result<Value> {
    let id = string(&user["rest_id"]);
    if id.is_empty() || user["__typename"] == "UserUnavailable" {
        return Err(ExtractError::new(
            "user_not_found",
            "Account is unavailable",
        ));
    }
    let legacy = &user["legacy"];
    let core = &user["core"];
    let avatar = avatar_url(prefer(
        &user["avatar"]["image_url"],
        &legacy["profile_image_url_https"],
    ));
    let banner = string(&legacy["profile_banner_url"]);
    let mut output = json!({
        "id":id,"username":prefer(&core["screen_name"], &legacy["screen_name"]),"name":prefer(&core["name"],&legacy["name"]),
        "bio":string(&legacy["description"]),"avatar":avatar,"avatar_variants":avatar_variants(&avatar),
        "banner":banner,"banner_variants":banner_variants(banner),"location":prefer(&user["location"]["location"], &legacy["location"]),
        "url":prefer(&legacy["entities"]["url"]["urls"][0]["expanded_url"],&legacy["url"]),
        "created_at":prefer(&core["created_at"],&legacy["created_at"]),
        "followers":number(&legacy["followers_count"]),"following":number(&legacy["friends_count"]),"tweets":number(&legacy["statuses_count"]),
        "media_count":number(&legacy["media_count"]),"listed":number(&legacy["listed_count"]),"favourites_count":number(&legacy["favourites_count"]),
        "protected":boolean(&user["privacy"]["protected"]) || boolean(&legacy["protected"]),
        "verified":boolean(&user["verification"]["verified"]) || boolean(&legacy["verified"]),"blue_verified":boolean(&user["is_blue_verified"]),
        "identity_verified":boolean(&user["verification_info"]["is_identity_verified"]),"business_account":user["business_account"].as_object().is_some_and(|v| !v.is_empty()),
        "profile_image_shape":string(&user["profile_image_shape"]),"highlights_count":number(&user["highlights_info"]["highlighted_tweets"]),
        "can_dm":boolean(&user["dm_permissions"]["can_dm"]),"can_media_tag":boolean(&user["media_permissions"]["can_media_tag"])
    });
    if search && legacy["followers_count"].as_u64().is_none() {
        output.as_object_mut().unwrap().remove("followers");
    }
    Ok(output)
}
fn mini_user(user: &Value) -> Value {
    let avatar = avatar_url(prefer(
        &user["avatar"]["image_url"],
        &user["legacy"]["profile_image_url_https"],
    ));
    json!({"user_id":string(&user["rest_id"]),"username":prefer(&user["core"]["screen_name"],&user["legacy"]["screen_name"]),
        "name":prefer(&user["core"]["name"],&user["legacy"]["name"]),"avatar":avatar,"avatar_variants":avatar_variants(&avatar),
        "verified":boolean(&user["verification"]["verified"]) || boolean(&user["legacy"]["verified"]),"blue_verified":boolean(&user["is_blue_verified"])})
}

pub fn sized_photo(value: &str, size: &str) -> String {
    let Ok(mut url) = Url::parse(value) else {
        return value.into();
    };
    let path = url.path().to_owned();
    let (path, extension) = path
        .rsplit_once('.')
        .filter(|(_, ext)| ext.len() <= 5 && !ext.contains('/'))
        .unwrap_or((&path, "jpg"));
    let retained: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| key != "format" && key != "name")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    url.set_path(path);
    url.set_query(None);
    url.query_pairs_mut()
        .append_pair("format", extension)
        .append_pair("name", size)
        .extend_pairs(retained);
    url.into()
}
fn video_url(value: &str) -> String {
    let Ok(mut url) = Url::parse(value) else {
        return value.into();
    };
    let retained: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| key != "tag")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    url.set_query(None);
    if !retained.is_empty() {
        url.query_pairs_mut().extend_pairs(retained);
    }
    url.into()
}
fn resolution(value: &str) -> &str {
    value
        .split('/')
        .find(|part| {
            part.split_once('x').is_some_and(|(w, h)| {
                !w.is_empty()
                    && !h.is_empty()
                    && w.bytes().all(|c| c.is_ascii_digit())
                    && h.bytes().all(|c| c.is_ascii_digit())
            })
        })
        .unwrap_or_default()
}
fn media(raw: &Value) -> Value {
    let image = string(&raw["media_url_https"]);
    let sizes = raw["sizes"].as_object().into_iter().flatten().map(|(name, size)| (name.clone(), json!({"w":number(&size["w"]),"h":number(&size["h"]),"resize":string(&size["resize"]),"url":sized_photo(image,name)}))).collect::<serde_json::Map<_,_>>();
    let thumbs: Vec<_> = if image.is_empty() {
        vec![]
    } else {
        [
            "thumb",
            "small",
            "medium",
            "large",
            "360x360",
            "4096x4096",
            "orig",
        ]
        .into_iter()
        .map(|name| json!({"name":name,"url":sized_photo(image,name)}))
        .collect()
    };
    let variants: Vec<_> = raw["video_info"]["variants"].as_array().into_iter().flatten().map(|variant| {
        let url = video_url(string(&variant["url"]));
        json!({"url":url,"content_type":string(&variant["content_type"]),"bitrate":number(&variant["bitrate"]),"resolution":resolution(&url)})
    }).collect();
    json!({"type":string(&raw["type"]),"media_id":string(&raw["id_str"]),"media_key":string(&raw["media_key"]),"thumbnail":image,
        "expanded_url":string(&raw["expanded_url"]),"display_url":string(&raw["display_url"]),"availability":string(&raw["ext_media_availability"]["status"]),
        "monetizable":boolean(&raw["additional_media_info"]["monetizable"]),"width":number(&raw["original_info"]["width"]),"height":number(&raw["original_info"]["height"]),
        "alt_text":string(&raw["ext_alt_text"]),"sizes":sizes,"thumbs":thumbs,"variants":variants,
        "aspect_ratio":raw["video_info"]["aspect_ratio"].as_array().cloned().unwrap_or_default(),"duration_ms":number(&raw["video_info"]["duration_millis"])})
}
fn strip_html(value: &str) -> String {
    let mut inside = false;
    value
        .chars()
        .filter(|c| match c {
            '<' => {
                inside = true;
                false
            }
            '>' => {
                inside = false;
                false
            }
            _ => !inside,
        })
        .collect()
}
fn unwrap_tweet(raw: &Value) -> &Value {
    if raw["__typename"] == "TweetWithVisibilityResults" {
        &raw["tweet"]
    } else {
        raw
    }
}
fn tweet(raw: &Value) -> Option<Value> {
    let raw = unwrap_tweet(raw);
    let legacy = &raw["legacy"];
    let id = prefer(&legacy["id_str"], &raw["rest_id"]);
    if id.is_empty() {
        return None;
    }
    let author = mini_user(&raw["core"]["user_results"]["result"]);
    let username = string(&author["username"]);
    let medias = legacy["extended_entities"]["media"]
        .as_array()
        .filter(|v| !v.is_empty())
        .or_else(|| legacy["entities"]["media"].as_array());
    let media: Vec<_> = medias.into_iter().flatten().map(media).collect();
    let hashtags: Vec<_> = legacy["entities"]["hashtags"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| string(&v["text"]))
        .collect();
    let mentions: Vec<_> = legacy["entities"]["user_mentions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| string(&v["screen_name"]))
        .collect();
    let source = strip_html(prefer(&raw["source"], &legacy["source"]));
    let editable_until = string(&raw["edit_control"]["editable_until_msecs"])
        .parse::<i64>()
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default();
    Some(
        json!({"tweet_id":id,"url":format!("https://x.com/{}/status/{id}",if username.is_empty() {"i"} else {username}),
        "text":prefer(&raw["note_tweet"]["note_tweet_results"]["result"]["text"],&legacy["full_text"]),"lang":string(&legacy["lang"]),
        "created_at":string(&legacy["created_at"]),"source":source,"sensitive":boolean(&legacy["possibly_sensitive"]),
        "is_repost":false,"is_reply":!string(&legacy["in_reply_to_status_id_str"]).is_empty(),"is_quote":boolean(&legacy["is_quote_status"]),
        "conversation_id":string(&legacy["conversation_id_str"]),"is_translatable":boolean(&raw["is_translatable"]),
        "edits_remaining":number(&raw["edit_control"]["edits_remaining"]),"editable_until":editable_until,"author":author,
        "stats":{"likes":number(&legacy["favorite_count"]),"retweets":number(&legacy["retweet_count"]),"replies":number(&legacy["reply_count"]),
            "quotes":number(&legacy["quote_count"]),"bookmarks":number(&legacy["bookmark_count"]),"views":number(&raw["views"]["count"])},
        "media":media,"hashtags":hashtags,"mentions":mentions}),
    )
}
fn item_tweet(item: &Value) -> Option<Value> {
    if item["itemType"] != "TimelineTweet" {
        return None;
    }
    let raw = unwrap_tweet(&item["tweet_results"]["result"]);
    let mut result = tweet(raw)?;
    if let Some(mut original) = tweet(&raw["legacy"]["retweeted_status_result"]["result"]) {
        original["is_repost"] = true.into();
        original["reposted_by"] = result["author"].clone();
        result = original;
    }
    Some(result)
}
fn module_tweet(item: &Value) -> Option<Value> {
    item_tweet(&item["content"]["itemContent"]).or_else(|| item_tweet(&item["item"]["itemContent"]))
}
fn entries(content: &Value, output: &mut Vec<Value>, cursor: &mut String) {
    if !content["promotedMetadata"].is_null() {
        return;
    }
    match string(&content["entryType"]) {
        "TimelineTimelineItem" => {
            if let Some(tweet) = item_tweet(&content["itemContent"]) {
                output.push(tweet);
            }
        }
        "TimelineTimelineModule" => {
            for item in content["items"].as_array().into_iter().flatten() {
                if let Some(tweet) = module_tweet(item) {
                    output.push(tweet);
                }
            }
        }
        "TimelineTimelineCursor" if content["cursorType"] == "Bottom" => {
            *cursor = string(&content["value"]).into()
        }
        _ => {}
    }
}
pub fn timeline(body: &Value) -> Result<(Vec<Value>, String, bool)> {
    let instructions = [
        "/data/user/result/timeline/timeline/instructions",
        "/data/user/result/timeline_v2/timeline/instructions",
        "/data/bookmark_timeline_v2/timeline/instructions",
        "/data/search_by_raw_query/search_timeline/timeline/instructions",
    ]
    .into_iter()
    .find_map(|path| body.pointer(path).and_then(Value::as_array))
    .ok_or_else(|| ExtractError::new("other", "Timeline is missing or inaccessible"))?;
    let mut output = Vec::new();
    let mut cursor = String::new();
    for instruction in instructions {
        match string(&instruction["type"]) {
            "TimelineAddEntries" => {
                for entry in instruction["entries"].as_array().into_iter().flatten() {
                    entries(&entry["content"], &mut output, &mut cursor);
                }
            }
            "TimelinePinEntry" => {
                entries(&instruction["entry"]["content"], &mut output, &mut cursor)
            }
            "TimelineAddToModule" => {
                for item in instruction["moduleItems"].as_array().into_iter().flatten() {
                    if let Some(tweet) = module_tweet(item) {
                        output.push(tweet);
                    }
                }
            }
            "TimelineReplaceEntry" => {
                entries(&instruction["entry"]["content"], &mut output, &mut cursor)
            }
            _ => {}
        }
    }
    let mut seen = HashSet::new();
    output.retain(|tweet| seen.insert(string(&tweet["tweet_id"]).to_owned()));
    let has_more = !cursor.is_empty() && !output.is_empty();
    Ok((output, cursor, has_more))
}
pub fn search_accounts(body: &Value) -> Result<(Vec<Value>, String)> {
    let instructions = body
        .pointer("/data/search_by_raw_query/search_timeline/timeline/instructions")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ExtractError::new(
                "other",
                "Account search timeline is missing or inaccessible",
            )
        })?;
    fn walk(
        node: &Value,
        output: &mut Vec<Value>,
        seen: &mut HashSet<String>,
        cursor: &mut String,
    ) {
        match node {
            Value::Array(array) => {
                for child in array {
                    walk(child, output, seen, cursor);
                }
            }
            Value::Object(object) => {
                if node["itemType"] == "TimelineTweet" || !node["promotedMetadata"].is_null() {
                    return;
                }
                if node["cursorType"] == "Bottom" {
                    *cursor = string(&node["value"]).into();
                }
                if let Some(user) = object.get("user_results") {
                    if let Ok(account) = account(&user["result"], true)
                        && !string(&account["username"]).is_empty()
                        && seen.insert(string(&account["id"]).into())
                    {
                        output.push(account);
                    }
                    return;
                }
                for child in object.values() {
                    walk(child, output, seen, cursor);
                }
            }
            _ => {}
        }
    }
    let (mut output, mut seen, mut cursor) = (Vec::new(), HashSet::new(), String::new());
    for instruction in instructions {
        walk(instruction, &mut output, &mut seen, &mut cursor);
    }
    Ok((output, cursor))
}
