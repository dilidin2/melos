//! Port of the `MusicDownloader` from `main/music_downloader.py`.
//!
//! Downloads audio from YouTube via the `yt-dlp` CLI (subprocess), filtering
//! by the "Music" category and maximum duration.
//!
//! Divergences:
//! - The Python `yt_dlp` library is replaced by the `yt-dlp` CLI (same codebase).
//! - The `AdminHandler` dependency is abstracted into the `ChannelWhitelist` trait.

use std::path::Path;
use std::process::Command;

/// Port of the `AdminHandler`'s channel-whitelist interface.
pub trait ChannelWhitelist: Send + Sync {
    /// Returns whether the channel ID is trusted.
    fn is_trusted_channel(&self, channel_id: &str) -> bool;
}

const MAX_DURATION_SECONDS: i64 = 900;
const AUDIO_QUALITY: i64 = 192;
const AUDIO_FORMAT: &str = "mp3";
const DOWNLOAD_TIMEOUT: i64 = 60;
const YOUTUBE_CATEGORY: &str = "Music";
const CHANNEL_WHITELIST_ENABLED: bool = false;

#[derive(Debug)]
pub struct SongTooLongError(pub String);
impl std::fmt::Display for SongTooLongError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for SongTooLongError {}

#[derive(Debug)]
pub struct CategoryError(pub String);
impl std::fmt::Display for CategoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for CategoryError {}

#[derive(Debug)]
pub struct ChannelNotTrustedError(pub String);
impl std::fmt::Display for ChannelNotTrustedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for ChannelNotTrustedError {}

#[derive(Debug)]
pub struct NoValidCandidateError(pub String);
impl std::fmt::Display for NoValidCandidateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for NoValidCandidateError {}

/// Port of the `MusicDownloader`.
pub struct MusicDownloader {
    admin_handler: Option<Box<dyn ChannelWhitelist>>,
    /// Directory where downloaded songs are stored
    /// (e.g. `~/.local/share/melos/downloads`).
    download_dir: String,
}

impl MusicDownloader {
    /// Creates a new `MusicDownloader` that stores songs in `download_dir`.
    pub fn new(admin_handler: Option<Box<dyn ChannelWhitelist>>, download_dir: &str) -> Self {
        std::fs::create_dir_all(download_dir).ok();
        Self {
            admin_handler,
            download_dir: download_dir.to_string(),
        }
    }

    fn is_url(&self, text: &str) -> bool {
        regex::Regex::new(r"(?i)https?://(www\.)?youtube\.com/|https?://youtu\.be/")
            .unwrap()
            .is_match(text)
    }

    fn extract_info(&self, url: &str) -> Option<serde_json::Value> {
        let args = [
            "--quiet",
            "--no-warnings",
            &format!("--socket-timeout={DOWNLOAD_TIMEOUT}"),
            "--no-playlist",
            "--skip-download",
            "--ignore-no-formats-error",
            "--dump-json",
            url,
        ];
        let output = Command::new("yt-dlp").args(args).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        serde_json::from_str(&stdout).ok()
    }

    fn search_candidates_with_info(
        &self,
        query: &str,
        max_results: i64,
    ) -> Vec<(String, serde_json::Value)> {
        let search_query = format!("ytsearch{max_results}:{query}");
        let args = [
            "--quiet",
            "--no-warnings",
            &format!("--socket-timeout={DOWNLOAD_TIMEOUT}"),
            "--no-playlist",
            "--skip-download",
            "--ignore-no-formats-error",
            "--dump-json",
            &search_query,
        ];
        let output = match Command::new("yt-dlp").args(args).output() {
            Ok(o) => o,
            Err(_) => return vec![],
        };
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let mut results = vec![];
        // `--dump-json` on a search outputs NDJSON: one JSON object per line,
        // one per search result (there is no wrapper object with an "entries"
        // array). Parse each line independently, skipping blank/malformed ones.
        for line in stdout.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let entry: serde_json::Value = match serde_json::from_str(line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if entry.is_null() {
                continue;
            }
            let url = entry
                .get("webpage_url")
                .and_then(|u| u.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    entry
                        .get("id")
                        .and_then(|i| i.as_str())
                        .map(|id| format!("https://www.youtube.com/watch?v={id}"))
                });
            if let Some(url) = url {
                results.push((url, entry));
            }
        }
        results
    }

    fn validate_song(&self, info: &serde_json::Value) -> (bool, String) {
        let duration = info.get("duration").and_then(|d| d.as_i64()).unwrap_or(0);
        if duration == 0 {
            return (false, "Duration not available".to_string());
        }
        if duration > MAX_DURATION_SECONDS {
            return (
                false,
                format!("Song too long ({duration}s > {MAX_DURATION_SECONDS}s)"),
            );
        }

        let categories = info
            .get("categories")
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default();
        if !categories
            .iter()
            .any(|c| c.as_str().unwrap_or("").to_lowercase().contains("music"))
        {
            let cat_str = if categories.is_empty() {
                "no category".to_string()
            } else {
                categories
                    .iter()
                    .filter_map(|c| c.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            return (
                false,
                format!(
                    "The video is in the '{cat_str}' category, not 'Music'. Only songs are accepted."
                ),
            );
        }

        if CHANNEL_WHITELIST_ENABLED {
            if let Some(admin) = &self.admin_handler {
                let channel_id = info
                    .get("channel_id")
                    .and_then(|c| c.as_str())
                    .or_else(|| info.get("uploader_id").and_then(|c| c.as_str()))
                    .unwrap_or("")
                    .to_string();
                if channel_id.is_empty() {
                    let channel_display = info
                        .get("channel")
                        .and_then(|c| c.as_str())
                        .or_else(|| info.get("uploader").and_then(|c| c.as_str()))
                        .unwrap_or("unknown");
                    return (
                        false,
                        format!(
                            "Unable to identify the channel '{channel_display}'. Channel whitelist is active but no channel ID is available."
                        ),
                    );
                }
                if !admin.is_trusted_channel(&channel_id) {
                    let channel_display = info
                        .get("channel")
                        .and_then(|c| c.as_str())
                        .or_else(|| info.get("uploader").and_then(|c| c.as_str()))
                        .unwrap_or("unknown");
                    return (
                        false,
                        format!(
                            "The channel '{channel_display}' is not in the trusted channels whitelist. Use !trust_channel to add it (admin only)."
                        ),
                    );
                }
            }
        }

        (true, String::new())
    }

    fn find_best_candidate(
        &self,
        query_or_url: &str,
    ) -> (Option<serde_json::Value>, Option<String>, Vec<String>, i64) {
        let candidates_with_info: Vec<(String, Option<serde_json::Value>)> =
            if self.is_url(query_or_url) {
                vec![(query_or_url.to_string(), None)]
            } else {
                self.search_candidates_with_info(query_or_url, 10)
                    .into_iter()
                    .map(|(url, info)| (url, Some(info)))
                    .collect()
            };

        if candidates_with_info.is_empty() {
            return (None, None, vec![], 0);
        }

        let mut rejection_reasons = vec![];

        for (candidate, prefetched_info) in &candidates_with_info {
            let candidate_info = match prefetched_info {
                Some(p) if p.get("duration").is_some() => Some(p.clone()),
                _ => self.extract_info(candidate),
            };
            match candidate_info {
                Some(info) => {
                    let (is_valid, error_msg) = self.validate_song(&info);
                    if is_valid {
                        return (
                            Some(info),
                            Some(candidate.clone()),
                            rejection_reasons,
                            candidates_with_info.len() as i64,
                        );
                    }
                    rejection_reasons.push(error_msg);
                }
                None => rejection_reasons.push("not available".to_string()),
            }
        }

        (
            None,
            None,
            rejection_reasons,
            candidates_with_info.len() as i64,
        )
    }

    fn classify_rejections(rejection_reasons: &[String]) -> String {
        if rejection_reasons.is_empty() {
            return "none".to_string();
        }
        if rejection_reasons.iter().all(|r| r.contains("too long")) {
            return "too_long".to_string();
        }
        if rejection_reasons.iter().all(|r| r.contains("category")) {
            return "wrong_category".to_string();
        }
        if rejection_reasons
            .iter()
            .all(|r| r.contains("not in the trusted channels whitelist"))
        {
            return "untrusted_channel".to_string();
        }
        "mixed".to_string()
    }

    pub fn find_matching_file(&self, query: &str) -> Option<String> {
        let files = std::fs::read_dir(&self.download_dir).ok()?;
        let audio_extensions = [".mp3", ".m4a", ".wav", ".webm", ".flac", ".ogg"];
        let query_lower = query.to_lowercase();

        let words: Vec<String> = query_lower
            .split_whitespace()
            .map(|w| {
                regex::Regex::new(r"[^a-z0-9]")
                    .unwrap()
                    .replace_all(w, "")
                    .to_string()
            })
            .filter(|w| !w.is_empty())
            .collect();

        if words.is_empty() {
            return None;
        }

        for entry in files.flatten() {
            let filename = entry.file_name().to_string_lossy().to_string();
            let lower_filename = filename.to_lowercase();
            if !audio_extensions
                .iter()
                .any(|ext| lower_filename.ends_with(ext))
            {
                continue;
            }

            let name_without_ext = Path::new(&filename)
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();

            let matched_words = words
                .iter()
                .filter(|w| {
                    regex::Regex::new(&format!(r"\b{w}\b"))
                        .unwrap()
                        .is_match(&name_without_ext)
                })
                .count();

            if matched_words == words.len() {
                return Some(format!("{}/{filename}", self.download_dir));
            }
        }
        None
    }

    pub fn get_local_file_duration(&self, file_path: &str) -> Option<i64> {
        let output = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "csv=p=0",
                file_path,
            ])
            .output()
            .ok()?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let duration_str = stdout.trim().to_string();
        if !duration_str.is_empty() {
            duration_str.parse::<f64>().ok().map(|d| d as i64)
        } else {
            None
        }
    }

    /// Port of the `precheck` method.
    pub fn precheck(&self, query_or_url: &str) -> serde_json::Value {
        if Path::new(query_or_url).is_file() {
            let title = Path::new(query_or_url)
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            return serde_json::json!({
                "status": "local",
                "file_path": query_or_url,
                "title": title,
                "duration": self.get_local_file_duration(query_or_url),
            });
        }

        if !self.is_url(query_or_url) {
            if let Some(local_file) = self.find_matching_file(query_or_url) {
                let title = Path::new(&local_file)
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                return serde_json::json!({
                    "status": "local",
                    "file_path": local_file,
                    "title": title,
                    "duration": self.get_local_file_duration(&local_file),
                });
            }
        }

        let (info, url, rejection_reasons, _num_tried) = self.find_best_candidate(query_or_url);
        if info.is_some() && url.is_some() {
            let title = info
                .as_ref()
                .and_then(|i| i.get("title"))
                .and_then(|t| t.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| query_or_url.to_string());
            let duration = info
                .as_ref()
                .and_then(|i| i.get("duration"))
                .and_then(|d| d.as_i64());

            // If the query was a URL and the song is already in the downloads
            // folder, use the local file instead of re-downloading. (Not in the
            // Python original; added so already-downloaded songs are recognized
            // by URL.) Only applies when the video is available, so we can
            // resolve its title.
            if self.is_url(query_or_url) {
                if let Some(local_file) = self.find_matching_file(&title) {
                    return serde_json::json!({
                        "status": "local",
                        "file_path": local_file,
                        "title": title,
                        "duration": self.get_local_file_duration(&local_file),
                    });
                }
            }

            return serde_json::json!({
                "status": "ok",
                "url": url,
                "title": title,
                "duration": duration,
            });
        }

        let kind = Self::classify_rejections(&rejection_reasons);
        let error = match kind.as_str() {
            "none" => format!(
                "Can't find '{query_or_url}' on YouTube. The song was NOT added to the queue."
            ),
            "too_long" => format!(
                "All found results are too long (max {} min). Search for a specific track, not the entire soundtrack.",
                MAX_DURATION_SECONDS / 60
            ),
            "wrong_category" => {
                let first_reason = rejection_reasons
                    .iter()
                    .find(|r| r.contains("category"))
                    .cloned()
                    .unwrap_or_else(|| {
                        format!(
                            "The video is not in the {YOUTUBE_CATEGORY} category. Only songs are accepted."
                        )
                    });
                first_reason
            }
            "untrusted_channel" => {
                "None of the search results come from a trusted channel. Use !trusted_channels to see authorized channels, or ask an admin to add one with !trust_channel."
                    .to_string()
            }
            _ => {
                let meaningful = rejection_reasons
                    .iter()
                    .find(|r| r.as_str() != "not available")
                    .cloned()
                    .unwrap_or_else(|| rejection_reasons.first().cloned().unwrap_or_default());
                meaningful
            }
        };
        serde_json::json!({
            "status": "rejected",
            "error": error,
        })
    }

    /// Port of the `download` method.
    pub fn download(
        &self,
        query_or_url: &str,
    ) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
        if Path::new(query_or_url).is_file() {
            return Ok(Some(query_or_url.to_string()));
        }

        if !self.is_url(query_or_url) {
            if let Some(local_file) = self.find_matching_file(query_or_url) {
                return Ok(Some(local_file));
            }
        }

        let (info, url, rejection_reasons, _num_tried) = self.find_best_candidate(query_or_url);
        if info.is_none() || url.is_none() {
            if !rejection_reasons.is_empty() {
                let all_too_long = rejection_reasons.iter().all(|r| r.contains("too long"));
                let all_wrong_category = rejection_reasons.iter().all(|r| r.contains("category"));
                let all_channel_not_trusted = rejection_reasons
                    .iter()
                    .all(|r| r.contains("not in the trusted channels whitelist"));

                if all_too_long {
                    return Err(Box::new(SongTooLongError(format!(
                        "All found results are too long (max {} min). Search for a specific track, not the entire soundtrack.",
                        MAX_DURATION_SECONDS / 60
                    ))));
                }
                if all_wrong_category {
                    let first_reason = rejection_reasons
                        .iter()
                        .find(|r| r.contains("category"))
                        .cloned()
                        .unwrap_or_else(|| {
                            format!(
                                "The video is not in the {YOUTUBE_CATEGORY} category. Only songs are accepted."
                            )
                        });
                    return Err(Box::new(CategoryError(first_reason)));
                }
                if all_channel_not_trusted {
                    return Err(Box::new(ChannelNotTrustedError(
                        "None of the search results come from a trusted channel. Use !trusted_channels to see authorized channels, or ask an admin to add one with !trust_channel."
                            .to_string(),
                    )));
                }
                let meaningful = rejection_reasons
                    .iter()
                    .find(|r| r.as_str() != "not available")
                    .cloned()
                    .unwrap_or_else(|| rejection_reasons.first().cloned().unwrap_or_default());
                return Err(Box::new(NoValidCandidateError(meaningful)));
            }
            return Ok(None);
        }

        let video_title = info
            .as_ref()
            .and_then(|i| i.get("title"))
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if !video_title.is_empty() {
            let title_safe: String = regex::Regex::new(r#"[<>:"/\\|?*]"#)
                .unwrap()
                .replace_all(&video_title, "_")
                .to_string()
                .chars()
                .take(100)
                .collect();
            for ext in [
                format!(".{AUDIO_FORMAT}"),
                ".mp3".to_string(),
                ".m4a".to_string(),
                ".webm".to_string(),
            ] {
                let expected = format!("{}/{title_safe}{ext}", self.download_dir);
                if Path::new(&expected).exists() {
                    return Ok(Some(expected));
                }
            }
        }

        let url = url.unwrap();
        let output = Command::new("yt-dlp")
            .args([
                "--quiet",
                "--no-warnings",
                &format!("--socket-timeout={DOWNLOAD_TIMEOUT}"),
                "--no-playlist",
                "-f",
                "bestaudio/best/b",
                "--extract-audio",
                "--audio-format",
                AUDIO_FORMAT,
                "--audio-quality",
                &AUDIO_QUALITY.to_string(),
                "-o",
                &format!("{}/%(title)s.%(ext)s", self.download_dir),
                "--format-sort",
                "proto:https,br,tbr:100",
                &url,
            ])
            .output();
        let output = match output {
            Ok(o) => o,
            Err(e) => return Err(Box::new(e)),
        };
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            return Err(Box::new(std::io::Error::other(stderr)));
        }

        let title = info
            .as_ref()
            .and_then(|i| i.get("title"))
            .and_then(|t| t.as_str())
            .unwrap_or("unknown")
            .trim()
            .to_string();
        let title_safe: String = regex::Regex::new(r#"[<>:"/\\|?*]"#)
            .unwrap()
            .replace_all(&title, "_")
            .to_string()
            .chars()
            .take(100)
            .collect();
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            for ext in [
                format!(".{AUDIO_FORMAT}"),
                ".mp3".to_string(),
                ".m4a".to_string(),
                ".webm".to_string(),
            ] {
                let file_path = format!("{}/{title_safe}{ext}", self.download_dir);
                if Path::new(&file_path).exists() {
                    return Ok(Some(file_path));
                }
            }
        }
        Err(Box::new(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Download completed but file not found for '{query_or_url}'"),
        )))
    }

    /// Port of the `resolve_channel_from_query` method.
    pub fn resolve_channel_from_query(&self, query_or_url: &str) -> Option<serde_json::Value> {
        let url = if self.is_url(query_or_url) {
            query_or_url.to_string()
        } else {
            let candidates = self.search_candidates_with_info(query_or_url, 1);
            candidates
                .into_iter()
                .next()
                .map(|(url, _)| url)
                .unwrap_or_default()
        };
        if url.is_empty() {
            return None;
        }
        let info = self.extract_info(&url)?;
        let channel_id = info
            .get("channel_id")
            .and_then(|c| c.as_str())
            .or_else(|| info.get("uploader_id").and_then(|c| c.as_str()))
            .unwrap_or("")
            .to_string();
        let channel_name = info
            .get("channel")
            .and_then(|c| c.as_str())
            .or_else(|| info.get("uploader").and_then(|c| c.as_str()))
            .unwrap_or("Unknown")
            .to_string();
        if channel_id.is_empty() {
            return None;
        }
        Some(serde_json::json!({
            "channel_id": channel_id,
            "channel_name": channel_name,
        }))
    }

    /// Port of the `get_song_info` method.
    pub fn get_song_info(&self, query_or_url: &str) -> Option<serde_json::Value> {
        if !self.is_url(query_or_url) {
            if let Some(local_file) = self.find_matching_file(query_or_url) {
                if Path::new(&local_file).exists() {
                    let duration = self.get_local_file_duration(&local_file);
                    let title = Path::new(&local_file)
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    return Some(serde_json::json!({
                        "title": title,
                        "duration": duration.unwrap_or(0),
                        "uploader": "",
                    }));
                }
            }

            let search_query = format!("ytsearch1:{query_or_url}");
            let args = [
                "--quiet",
                "--no-warnings",
                &format!("--socket-timeout={DOWNLOAD_TIMEOUT}"),
                "--no-playlist",
                "--skip-download",
                "--ignore-no-formats-error",
                "--dump-json",
                &search_query,
            ];
            let output = match Command::new("yt-dlp").args(args).output() {
                Ok(o) => o,
                Err(_) => return None,
            };
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            let info: serde_json::Value = match serde_json::from_str(&stdout) {
                Ok(v) => v,
                Err(_) => return None,
            };
            let entry = info.get("entries")?.get(0)?.clone();
            if entry.is_null() {
                return None;
            }
            let url = entry
                .get("webpage_url")
                .and_then(|u| u.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    entry
                        .get("id")
                        .and_then(|i| i.as_str())
                        .map(|id| format!("https://www.youtube.com/watch?v={id}"))
                })
                .unwrap_or_default();
            if url.is_empty() {
                return None;
            }
            let info = self.extract_info(&url)?;
            return Some(serde_json::json!({
                "title": info.get("title").and_then(|t| t.as_str()).unwrap_or(query_or_url).to_string(),
                "duration": info.get("duration").and_then(|d| d.as_i64()).unwrap_or(0),
                "uploader": info.get("uploader").and_then(|u| u.as_str()).unwrap_or("").to_string(),
            }));
        }

        let info = self.extract_info(query_or_url)?;
        Some(serde_json::json!({
            "title": info.get("title").and_then(|t| t.as_str()).unwrap_or(query_or_url).to_string(),
            "duration": info.get("duration").and_then(|d| d.as_i64()).unwrap_or(0),
            "uploader": info.get("uploader").and_then(|u| u.as_str()).unwrap_or("").to_string(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_url() {
        let dl = MusicDownloader::new(None, "/tmp/melos-test-downloads");
        assert!(dl.is_url("https://www.youtube.com/watch?v=abc123"));
        assert!(dl.is_url("https://youtu.be/abc123"));
        assert!(!dl.is_url("some song"));
        assert!(!dl.is_url("http://example.com"));
    }

    #[test]
    fn test_classify_rejections() {
        assert_eq!(MusicDownloader::classify_rejections(&[]), "none");
        assert_eq!(
            MusicDownloader::classify_rejections(&["Song too long (120s > 90s)".to_string()]),
            "too_long"
        );
        assert_eq!(
            MusicDownloader::classify_rejections(&[
                "The video is in the 'Gaming' category, not 'Music'.".to_string()
            ]),
            "wrong_category"
        );
        assert_eq!(
            MusicDownloader::classify_rejections(&[
                "The channel 'X' is not in the trusted channels whitelist.".to_string()
            ]),
            "untrusted_channel"
        );
        assert_eq!(
            MusicDownloader::classify_rejections(&[
                "Song too long".to_string(),
                "The video is in the 'Gaming' category".to_string()
            ]),
            "mixed"
        );
    }

    /// Verifies the title-sanitization regex. The regex must replace only the
    /// actual special characters (and a literal `*`) with `_`, NOT insert `_`
    // between every character. (A `*` quantifier outside the class would match
    // the empty string and corrupt every title.)
    #[test]
    fn test_title_sanitization_regex() {
        let sanitize = |title: &str| -> String {
            regex::Regex::new(r#"[<>:"/\\|?*]"#)
                .unwrap()
                .replace_all(title, "_")
                .to_string()
                .chars()
                .take(100)
                .collect()
        };
        // A normal title must be unchanged (no underscores inserted).
        assert_eq!(sanitize("ural mountains"), "ural mountains");
        assert_eq!(sanitize("Bella Ciao"), "Bella Ciao");
        // Special characters are each replaced with `_`.
        assert_eq!(sanitize("a:b"), "a_b");
        assert_eq!(sanitize("a/b"), "a_b");
        assert_eq!(sanitize("a*b"), "a_b");
        assert_eq!(sanitize(r"a\b"), "a_b");
        assert_eq!(sanitize("a|b"), "a_b");
        assert_eq!(sanitize("a?b"), "a_b");
        assert_eq!(sanitize("a<b>"), "a_b_");
        assert_eq!(sanitize(r#"a"b"#), "a_b");
    }
}
