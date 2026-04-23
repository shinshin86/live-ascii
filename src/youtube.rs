use std::collections::{HashSet, VecDeque};
use std::env;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use rand::prelude::IndexedRandom;
use reqwest::blocking::Client;
use serde::Deserialize;

use crate::chat::ChatState;

const DEFAULT_POLL_INTERVAL_MS: u64 = 5_000;
const RETRY_INTERVAL_MS: u64 = 10_000;
const SEEN_MESSAGE_IDS_LIMIT: usize = 4_096;
const YOUTUBE_VIDEOS_API_URL: &str = "https://www.googleapis.com/youtube/v3/videos";
const YOUTUBE_LIVE_CHAT_MESSAGES_API_URL: &str =
    "https://www.googleapis.com/youtube/v3/liveChat/messages";

#[derive(Debug)]
enum YouTubeEvent {
    Status(String),
    ChatMessage(YouTubeChatMessage),
    SystemMessage(String),
}

#[derive(Debug)]
struct YouTubeChatMessage {
    author_name: String,
    message_text: String,
}

pub struct YouTubeState {
    enabled: bool,
    status: String,
    rx: Receiver<YouTubeEvent>,
}

impl YouTubeState {
    pub fn from_env() -> Self {
        let (tx, rx) = mpsc::channel();
        let api_key = env::var("YOUTUBE_API_KEY")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let video_ref = env::var("YOUTUBE_LIVE_VIDEO_ID")
            .ok()
            .filter(|value| !value.trim().is_empty());

        let Some(api_key) = api_key else {
            return Self {
                enabled: false,
                status: "YouTube未設定".to_string(),
                rx,
            };
        };

        let Some(video_ref) = video_ref else {
            return Self {
                enabled: false,
                status: "YouTube未設定".to_string(),
                rx,
            };
        };

        let Some(video_id) = extract_video_id(&video_ref) else {
            return Self {
                enabled: false,
                status: "YouTube無効".to_string(),
                rx,
            };
        };

        let poll_interval_ms = env::var("YOUTUBE_POLL_INTERVAL_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(DEFAULT_POLL_INTERVAL_MS);

        thread::spawn(move || {
            let client = Client::new();
            run_poll_loop(&client, &api_key, &video_id, poll_interval_ms, tx);
        });

        Self {
            enabled: true,
            status: "YouTube接続中".to_string(),
            rx,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn status_label(&self) -> &str {
        &self.status
    }

    pub fn drain_into_chat(&mut self, chat: &mut ChatState) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                YouTubeEvent::Status(status) => {
                    self.status = status;
                }
                YouTubeEvent::ChatMessage(message) => {
                    chat.enqueue_external_input(format!(
                        "[YouTube: {}] {}",
                        message.author_name, message.message_text
                    ));
                }
                YouTubeEvent::SystemMessage(message) => {
                    chat.push_system_message(message);
                }
            }
        }
    }
}

fn run_poll_loop(
    client: &Client,
    api_key: &str,
    video_id: &str,
    min_poll_interval_ms: u64,
    tx: Sender<YouTubeEvent>,
) {
    let mut next_page_token = None;
    let mut initialized = false;
    let mut seen_message_ids = HashSet::new();
    let mut seen_message_order = VecDeque::new();
    let mut live_chat_id = None;
    let mut last_error_message: Option<String> = None;
    let mut sleep_ms = min_poll_interval_ms.max(DEFAULT_POLL_INTERVAL_MS);

    loop {
        if live_chat_id.is_none() {
            match fetch_active_live_chat_id(client, api_key, video_id) {
                Ok(Some(id)) => {
                    live_chat_id = Some(id);
                    initialized = false;
                    next_page_token = None;
                    last_error_message = None;
                    let _ = tx.send(YouTubeEvent::Status("YouTube同期中".to_string()));
                }
                Ok(None) => {
                    let _ = tx.send(YouTubeEvent::Status("YouTube待機中".to_string()));
                    thread::sleep(Duration::from_millis(RETRY_INTERVAL_MS));
                    continue;
                }
                Err(err) => {
                    let _ = tx.send(YouTubeEvent::Status("YouTube再試行中".to_string()));
                    if last_error_message.as_deref() != Some(err.as_str()) {
                        let _ = tx.send(YouTubeEvent::SystemMessage(format!(
                            "YouTubeコメント取得の準備に失敗しました: {}",
                            err
                        )));
                        last_error_message = Some(err);
                    }
                    thread::sleep(Duration::from_millis(RETRY_INTERVAL_MS));
                    continue;
                }
            }
        }

        let Some(current_live_chat_id) = live_chat_id.as_deref() else {
            thread::sleep(Duration::from_millis(RETRY_INTERVAL_MS));
            continue;
        };

        match fetch_live_chat_messages(
            client,
            api_key,
            current_live_chat_id,
            next_page_token.as_deref(),
        ) {
            Ok(response) => {
                next_page_token = response.next_page_token.clone();
                last_error_message = None;
                sleep_ms = response
                    .polling_interval_millis
                    .unwrap_or(sleep_ms)
                    .max(min_poll_interval_ms);

                let mut candidates = Vec::new();
                for item in response.items {
                    let already_seen = seen_message_ids.contains(&item.id);
                    remember_seen_message(
                        &mut seen_message_ids,
                        &mut seen_message_order,
                        item.id.clone(),
                    );

                    if !initialized || already_seen {
                        continue;
                    }

                    let Some(snippet) = item.snippet else {
                        continue;
                    };

                    if snippet.kind != "textMessageEvent" {
                        continue;
                    }

                    let Some(message_text) = snippet
                        .text_message_details
                        .and_then(|details| details.message_text)
                        .filter(|text| !text.trim().is_empty())
                    else {
                        continue;
                    };

                    let author_name = item
                        .author_details
                        .and_then(|details| details.display_name)
                        .unwrap_or_else(|| "viewer".to_string());

                    candidates.push(YouTubeChatMessage {
                        author_name,
                        message_text,
                    });
                }

                if !initialized {
                    initialized = true;
                    let _ = tx.send(YouTubeEvent::Status("YouTube監視中".to_string()));
                } else if let Some(selected) = candidates.choose(&mut rand::rng()) {
                    let _ = tx.send(YouTubeEvent::ChatMessage(YouTubeChatMessage {
                        author_name: selected.author_name.clone(),
                        message_text: selected.message_text.clone(),
                    }));
                }

                if response.offline_at.is_some() {
                    let _ = tx.send(YouTubeEvent::Status("YouTube終了".to_string()));
                    break;
                }
            }
            Err(err) => {
                let _ = tx.send(YouTubeEvent::Status("YouTube再試行中".to_string()));
                if err.contains("liveChatEnded") {
                    let _ = tx.send(YouTubeEvent::Status("YouTube終了".to_string()));
                    break;
                }
                if err.contains("liveChatNotFound") || err.contains("liveChatDisabled") {
                    live_chat_id = None;
                }
                if last_error_message.as_deref() != Some(err.as_str()) {
                    let _ = tx.send(YouTubeEvent::SystemMessage(format!(
                        "YouTubeコメント取得に失敗しました: {}",
                        err
                    )));
                    last_error_message = Some(err);
                }
                thread::sleep(Duration::from_millis(RETRY_INTERVAL_MS));
                continue;
            }
        }

        thread::sleep(Duration::from_millis(sleep_ms));
    }
}

fn remember_seen_message(
    seen_message_ids: &mut HashSet<String>,
    seen_message_order: &mut VecDeque<String>,
    message_id: String,
) {
    if !seen_message_ids.insert(message_id.clone()) {
        return;
    }

    seen_message_order.push_back(message_id);
    while seen_message_order.len() > SEEN_MESSAGE_IDS_LIMIT {
        if let Some(oldest) = seen_message_order.pop_front() {
            seen_message_ids.remove(&oldest);
        }
    }
}

fn extract_video_id(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    if !trimmed.contains("://") {
        return Some(trimmed.to_string());
    }

    extract_query_param(trimmed, "v")
        .or_else(|| extract_path_segment_after(trimmed, "youtu.be/"))
        .or_else(|| extract_path_segment_after(trimmed, "/live/"))
}

fn extract_query_param(url: &str, key: &str) -> Option<String> {
    let needle = format!("{}=", key);
    let start = url.find(&needle)? + needle.len();
    Some(read_until_delimiter(&url[start..]))
}

fn extract_path_segment_after(url: &str, marker: &str) -> Option<String> {
    let start = url.find(marker)? + marker.len();
    Some(read_until_delimiter(&url[start..]))
}

fn read_until_delimiter(value: &str) -> String {
    value
        .chars()
        .take_while(|ch| !matches!(ch, '&' | '?' | '#' | '/'))
        .collect()
}

fn fetch_active_live_chat_id(
    client: &Client,
    api_key: &str,
    video_id: &str,
) -> Result<Option<String>, String> {
    let response = client
        .get(YOUTUBE_VIDEOS_API_URL)
        .query(&[
            ("part", "liveStreamingDetails"),
            ("id", video_id),
            ("key", api_key),
        ])
        .send()
        .map_err(|err| format!("videos.list request failed: {}", err))?;

    parse_json_response::<VideosListResponse>(response).map(|payload| {
        payload.items.into_iter().find_map(|item| {
            item.live_streaming_details
                .and_then(|details| details.active_live_chat_id)
        })
    })
}

fn fetch_live_chat_messages(
    client: &Client,
    api_key: &str,
    live_chat_id: &str,
    page_token: Option<&str>,
) -> Result<LiveChatMessagesListResponse, String> {
    let mut request = client.get(YOUTUBE_LIVE_CHAT_MESSAGES_API_URL).query(&[
        ("part", "id,snippet,authorDetails"),
        ("liveChatId", live_chat_id),
        ("maxResults", "200"),
        ("key", api_key),
    ]);

    if let Some(page_token) = page_token {
        request = request.query(&[("pageToken", page_token)]);
    }

    let response = request
        .send()
        .map_err(|err| format!("liveChatMessages.list request failed: {}", err))?;

    parse_json_response::<LiveChatMessagesListResponse>(response)
}

fn parse_json_response<T: for<'de> Deserialize<'de>>(
    response: reqwest::blocking::Response,
) -> Result<T, String> {
    let status = response.status();
    let body = response
        .text()
        .map_err(|err| format!("response body read failed: {}", err))?;

    if !status.is_success() {
        if let Ok(error_body) = serde_json::from_str::<YouTubeErrorEnvelope>(&body) {
            if let Some(error) = error_body.error {
                let reason = error
                    .errors
                    .first()
                    .and_then(|item| item.reason.clone())
                    .unwrap_or_else(|| "youtubeApiError".to_string());
                return Err(format!("{}: {}", reason, error.message));
            }
        }
        return Err(format!("HTTP {}: {}", status, body));
    }

    serde_json::from_str(&body).map_err(|err| format!("response parse failed: {}", err))
}

#[derive(Deserialize)]
struct VideosListResponse {
    #[serde(default)]
    items: Vec<VideoResource>,
}

#[derive(Deserialize)]
struct VideoResource {
    #[serde(rename = "liveStreamingDetails")]
    live_streaming_details: Option<LiveStreamingDetails>,
}

#[derive(Deserialize)]
struct LiveStreamingDetails {
    #[serde(rename = "activeLiveChatId")]
    active_live_chat_id: Option<String>,
}

#[derive(Deserialize)]
struct LiveChatMessagesListResponse {
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
    #[serde(rename = "pollingIntervalMillis")]
    polling_interval_millis: Option<u64>,
    #[serde(rename = "offlineAt")]
    offline_at: Option<String>,
    #[serde(default)]
    items: Vec<LiveChatMessageResource>,
}

#[derive(Deserialize)]
struct LiveChatMessageResource {
    id: String,
    snippet: Option<LiveChatMessageSnippet>,
    #[serde(rename = "authorDetails")]
    author_details: Option<LiveChatAuthorDetails>,
}

#[derive(Deserialize)]
struct LiveChatMessageSnippet {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "textMessageDetails")]
    text_message_details: Option<TextMessageDetails>,
}

#[derive(Deserialize)]
struct TextMessageDetails {
    #[serde(rename = "messageText")]
    message_text: Option<String>,
}

#[derive(Deserialize)]
struct LiveChatAuthorDetails {
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct YouTubeErrorEnvelope {
    error: Option<YouTubeErrorBody>,
}

#[derive(Deserialize)]
struct YouTubeErrorBody {
    message: String,
    #[serde(default)]
    errors: Vec<YouTubeSubError>,
}

#[derive(Deserialize)]
struct YouTubeSubError {
    reason: Option<String>,
}
