use super::{
    error::{ExtractError, Result},
    session::{bounded_body, discovery},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CACHE_TTL: u64 = 3 * 3600;
const EPOCH: u64 = 1_682_924_400;

#[derive(Clone, Serialize, Deserialize)]
pub struct Signer {
    key_bytes: Vec<u8>,
    animation_key: String,
}
#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    saved_at_unix: u64,
    signer: Signer,
}

fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join("xtractor-signer.json")
}
fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
impl Signer {
    fn valid(&self) -> bool {
        self.key_bytes.len() > 5
            && self.key_bytes.len() <= 128
            && !self.animation_key.is_empty()
            && self.animation_key.len() <= 4096
    }
    pub async fn load_or_fetch(client: &Client, data_dir: &Path) -> Option<Self> {
        let path = cache_path(data_dir);
        if let Ok(metadata) = std::fs::metadata(&path)
            && metadata.len() <= 64 * 1024
            && let Ok(bytes) = std::fs::read(&path)
            && let Ok(cache) = serde_json::from_slice::<Cache>(&bytes)
            && cache.version == 1
            && cache.saved_at_unix <= timestamp()
            && timestamp() - cache.saved_at_unix < CACHE_TTL
            && cache.signer.valid()
        {
            return Some(cache.signer);
        }
        let result = tokio::time::timeout(Duration::from_secs(30), Self::fetch(client)).await;
        let signer = match result {
            Ok(Ok(signer)) => signer,
            _ => {
                eprintln!(
                    "warning: Transaction ID initialization failed; continuing without a signer"
                );
                return None;
            }
        };
        let cache = Cache {
            version: 1,
            saved_at_unix: timestamp(),
            signer: signer.clone(),
        };
        if let Ok(bytes) = serde_json::to_vec(&cache) {
            if let Some(directory) = path.parent() {
                let _ = std::fs::create_dir_all(directory);
            }
            let temporary = path.with_extension(format!("{}.tmp", rand::random::<u64>()));
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
            {
                let written = file.write_all(&bytes).and_then(|_| file.sync_all()).is_ok();
                drop(file);
                if written {
                    let _ = std::fs::rename(&temporary, &path);
                }
                let _ = std::fs::remove_file(&temporary);
            }
        }
        Some(signer)
    }
    async fn fetch(client: &Client) -> Result<Self> {
        let homepage = discovery(client, "https://x.com/", 2 * 1024 * 1024).await?;
        let ondemand = ondemand_hash(&homepage)?;
        let address =
            format!("https://abs.twimg.com/responsive-web/client-web/ondemand.s.{ondemand}a.js");
        let response = client.get(address).send().await?;
        if !response.status().is_success() {
            return Err(ExtractError::new(
                "other",
                "Animation bundle is unavailable",
            ));
        }
        let script = String::from_utf8(bounded_body(response, 10 * 1024 * 1024).await?)
            .map_err(|_| ExtractError::new("other", "Invalid animation bundle"))?;
        Self::from_documents(&homepage, &script)
    }
    fn from_documents(homepage: &str, script: &str) -> Result<Self> {
        let tags = regex::Regex::new(r#"<meta\b[^>]*>"#).unwrap();
        let content = regex::Regex::new(r#"content=["']([^"']+)["']"#).unwrap();
        let tag = tags
            .find_iter(homepage)
            .find(|tag| tag.as_str().contains("twitter-site-verification"))
            .ok_or_else(|| ExtractError::new("other", "Verification meta tag was not found"))?;
        let key = content
            .captures(tag.as_str())
            .ok_or_else(|| ExtractError::new("other", "Verification key was not found"))?;
        let key_bytes = STANDARD
            .decode(&key[1])
            .or_else(|_| STANDARD_NO_PAD.decode(&key[1]))
            .map_err(|_| ExtractError::new("other", "Invalid verification key"))?;
        let pattern = regex::Regex::new(r"\(\w\[(\d\d?)\],\s*16\)").unwrap();
        let indices: Vec<usize> = pattern
            .captures_iter(script)
            .filter_map(|v| v[1].parse().ok())
            .collect();
        if indices.len() < 2
            || key_bytes.len() <= 5
            || key_bytes.len() > 128
            || indices.iter().any(|index| *index >= key_bytes.len())
        {
            return Err(ExtractError::new("other", "Invalid animation key indices"));
        }
        let pattern =
            regex::Regex::new(r#"(?s)id=["']loading-x-anim-[^"']+["'].*?</svg>"#).unwrap();
        let frames: Vec<_> = pattern.find_iter(homepage).map(|v| v.as_str()).collect();
        let frame = frames
            .get(key_bytes[5] as usize % 4)
            .ok_or_else(|| ExtractError::new("other", "Animation frame is missing"))?;
        let rows = frame_rows(frame)?;
        let row = rows
            .get(key_bytes[indices[0]] as usize % 16)
            .ok_or_else(|| ExtractError::new("other", "Animation row is missing"))?;
        if row.len() < 11 {
            return Err(ExtractError::new("other", "Animation row is too short"));
        }
        let time = indices[1..]
            .iter()
            .try_fold(1_u64, |value, index| {
                value.checked_mul((key_bytes[*index] % 16) as u64)
            })
            .ok_or_else(|| ExtractError::new("other", "Invalid animation duration"))?;
        let target = ((time as f64 / 10.0) + 0.5).floor() * 10.0 / 4096.0;
        let animation_key = animate(row, target);
        Ok(Self {
            key_bytes,
            animation_key,
        })
    }
    pub fn generate(&self, method: &str, path: &str) -> String {
        self.generate_at(method, path, timestamp(), rand::random::<u8>())
    }
    fn generate_at(&self, method: &str, path: &str, now: u64, nonce: u8) -> String {
        let stamp = now.saturating_sub(EPOCH) as u32;
        let payload = format!(
            "{method}!{path}!{stamp}obfiowerehiring{}",
            self.animation_key
        );
        let digest = Sha256::digest(payload.as_bytes());
        let mut source = Vec::with_capacity(self.key_bytes.len() + 22);
        source.push(0);
        source.extend_from_slice(&self.key_bytes);
        source.extend_from_slice(&stamp.to_le_bytes());
        source.extend_from_slice(&digest[..16]);
        source.push(3);
        for byte in &mut source {
            *byte ^= nonce;
        }
        STANDARD_NO_PAD.encode(source)
    }
}
fn ondemand_hash(homepage: &str) -> Result<String> {
    let pattern = regex::Regex::new(r#"(\d+):"ondemand\.s""#).unwrap();
    let key = pattern
        .captures(homepage)
        .ok_or_else(|| ExtractError::new("other", "ondemand.s marker was not found"))?;
    let pattern = regex::Regex::new(&format!(r#"{}:"([A-Za-z0-9_-]+)""#, &key[1])).unwrap();
    let hash = pattern
        .captures(&homepage[key.get(0).unwrap().end()..])
        .ok_or_else(|| ExtractError::new("other", "Animation bundle hash was not found"))?;
    Ok(hash[1].into())
}
fn frame_rows(frame: &str) -> Result<Vec<Vec<u32>>> {
    let path = frame
        .split_once("</path><path d=\"")
        .and_then(|(_, rest)| rest.split_once('"').map(|(path, _)| path))
        .ok_or_else(|| ExtractError::new("other", "Animation path data was not found"))?;
    let path = path
        .get(9..)
        .ok_or_else(|| ExtractError::new("other", "Animation path data is too short"))?;
    let digits = regex::Regex::new(r"\d+").unwrap();
    Ok(path
        .split('C')
        .map(|segment| {
            digits
                .find_iter(segment)
                .filter_map(|number| number.as_str().parse().ok())
                .collect()
        })
        .collect())
}
fn scale(value: u32, min: f64, max: f64, floor: bool) -> f64 {
    let result = value as f64 * (max - min) / 255.0 + min;
    if floor {
        result.floor()
    } else {
        round(result, 2)
    }
}
fn round(value: f64, digits: i32) -> f64 {
    let multiplier = 10_f64.powi(digits);
    (value * multiplier).round() / multiplier
}
fn cubic(a: f64, b: f64, value: f64) -> f64 {
    let inverse = 1.0 - value;
    3.0 * a * inverse * inverse * value + 3.0 * b * inverse * value * value + value * value * value
}
fn cubic_value(curve: &[f64], time: f64) -> f64 {
    if curve.len() < 4 {
        return 0.0;
    }
    if time <= 0.0 {
        let value = if curve[0] > 0.0 {
            curve[1] / curve[0]
        } else if curve[1] == 0.0 && curve[2] > 0.0 {
            curve[3] / curve[2]
        } else {
            0.0
        };
        return value * time;
    }
    if time >= 1.0 {
        let value = if curve[2] < 1.0 {
            (curve[3] - 1.0) / (curve[2] - 1.0)
        } else if curve[2] == 1.0 && curve[0] < 1.0 {
            (curve[1] - 1.0) / (curve[0] - 1.0)
        } else {
            0.0
        };
        return 1.0 + value * (time - 1.0);
    }
    let (mut start, mut end) = (0.0, 1.0);
    let mut mid = 0.0;
    for _ in 0..64 {
        mid = (start + end) / 2.0;
        let estimate = cubic(curve[0], curve[2], mid);
        if (time - estimate).abs() < 0.00001 {
            break;
        }
        if estimate < time {
            start = mid
        } else {
            end = mid
        }
    }
    cubic(curve[1], curve[3], mid)
}
fn float_hex(value: f64) -> String {
    let mut output = format!("{:x}", value as u64);
    let mut fraction = value - value.floor();
    if fraction == 0.0 {
        return output;
    }
    output.push('.');
    for _ in 0..64 {
        fraction *= 16.0;
        let digit = fraction.floor() as u32;
        output.push(char::from_digit(digit, 16).unwrap_or('0'));
        fraction -= digit as f64;
        if fraction == 0.0 {
            break;
        }
    }
    output
}
fn animate(row: &[u32], target: f64) -> String {
    let curve: Vec<_> = row[7..]
        .iter()
        .enumerate()
        .map(|(i, value)| scale(*value, if i % 2 == 1 { -1.0 } else { 0.0 }, 1.0, false))
        .collect();
    let value = cubic_value(&curve, target);
    let mut output = String::new();
    for i in 0..3 {
        output.push_str(&format!(
            "{:x}",
            (row[i] as f64 * (1.0 - value) + row[i + 3] as f64 * value)
                .clamp(0.0, 255.0)
                .round() as u64
        ));
    }
    let rotation = value * scale(row[6], 60.0, 360.0, true) * std::f64::consts::PI / 180.0;
    let (sin, cos) = rotation.sin_cos();
    for part in [cos, -sin, sin, cos] {
        output.push_str(&float_hex(round(part, 2).abs()));
    }
    output.push_str("00");
    output.replace(['.', '-'], "")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transaction_contains_method_path_time_and_key() {
        let signer = Signer {
            key_bytes: vec![1, 2, 3, 4, 5, 6],
            animation_key: "abc123".into(),
        };
        let encoded = signer.generate_at("POST", "/graphql/query/SearchTimeline", EPOCH + 42, 0xa5);
        let decoded: Vec<_> = STANDARD_NO_PAD
            .decode(encoded)
            .unwrap()
            .into_iter()
            .map(|byte| byte ^ 0xa5)
            .collect();
        assert_eq!(&decoded[..7], &[0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(&decoded[7..11], &42_u32.to_le_bytes());
        assert_eq!(
            &decoded[11..27],
            &Sha256::digest(b"POST!/graphql/query/SearchTimeline!42obfiowerehiringabc123")[..16]
        );
        assert_eq!(decoded[27], 3);
        assert_ne!(
            signer.generate_at("GET", "/graphql/query/SearchTimeline", EPOCH + 42, 0xa5),
            signer.generate_at("POST", "/graphql/query/SearchTimeline", EPOCH + 42, 0xa5)
        );
    }
    #[test]
    fn malformed_animation_documents_return_errors() {
        assert!(Signer::from_documents("", "").is_err());
        assert!(
            Signer::from_documents(
                r#"<meta name="twitter-site-verification" content="AQIDBAUG"/>"#,
                "(a[99], 16)(a[0], 16)"
            )
            .is_err()
        );
        assert!(frame_rows("<svg></svg>").is_err());
        assert_eq!(
            ondemand_hash(r#",123:"ondemand.s",foo:1,123:"abc456""#).unwrap(),
            "abc456"
        );
    }

    #[test]
    fn documents_select_the_keyed_animation_frame_row_and_duration() {
        let key_bytes = vec![1, 2, 3, 4, 5, 6, 7, 8];
        let mut homepage = format!(
            r#"<meta content="{}" name="twitter-site-verification">"#,
            STANDARD.encode(&key_bytes)
        );
        for frame in 0..4 {
            let rows: Vec<String> = (0..16)
                .map(|row| format!("{} 34 56 210 180 160 99 15 150 220 80", 12 + frame + row))
                .collect();
            homepage.push_str(&format!(r#"<svg id="loading-x-anim-{frame}"><path></path><path d="M00000000{}"></path></svg>"#,rows.join("C")));
        }
        let signer = Signer::from_documents(&homepage, "(a[0], 16)(a[1], 16)(a[2], 16)").unwrap();
        assert_eq!(signer.key_bytes, key_bytes);
        assert_eq!(
            signer.animation_key,
            animate(
                &[15, 34, 56, 210, 180, 160, 99, 15, 150, 220, 80],
                10.0 / 4096.0
            )
        );
    }
}
