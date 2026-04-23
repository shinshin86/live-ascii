use std::collections::VecDeque;
use std::env;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use crossterm::event::KeyCode;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use crate::model::Model;

const DEFAULT_MODEL: &str = "gpt-4.1-nano";
const DEFAULT_SYSTEM_PROMPT: &str =
    "You are a friendly Live2D character chatting in a terminal. Reply in natural Japanese.";
const DEFAULT_API_URL: &str = "https://api.openai.com/v1/responses";
const REVEAL_SPEED_CHARS_PER_SEC: f32 = 40.0;

#[derive(Clone, Debug)]
pub enum ChatRole {
    User,
    Assistant,
    System,
}

impl ChatRole {
    pub fn label(&self) -> &'static str {
        match self {
            Self::User => "You",
            Self::Assistant => "AI",
            Self::System => "Sys",
        }
    }

    fn as_openai_role(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "developer",
        }
    }

    fn as_openai_content_type(&self) -> &'static str {
        match self {
            Self::Assistant => "output_text",
            Self::User | Self::System => "input_text",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

impl ChatMessage {
    pub fn new(role: ChatRole, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
        }
    }
}

#[derive(Debug)]
pub enum ChatKeyOutcome {
    NotHandled,
    Consumed,
}

#[derive(Debug)]
enum ChatEvent {
    ResponseReady(String),
    Error(String),
}

#[derive(Debug)]
struct PendingAssistant {
    full_text: String,
    revealed_chars: usize,
    reveal_progress: f32,
    history_index: usize,
}

pub struct ChatState {
    enabled: bool,
    api_key: Option<String>,
    model: String,
    api_url: String,
    system_prompt: String,
    tx: Sender<ChatEvent>,
    rx: Receiver<ChatEvent>,
    pub input_mode: bool,
    pub input: String,
    pub messages: Vec<ChatMessage>,
    pub request_in_flight: bool,
    pending_assistant: Option<PendingAssistant>,
    queued_inputs: VecDeque<String>,
    status: String,
    animation_time: f32,
}

impl ChatState {
    pub fn from_env() -> Self {
        let (tx, rx) = mpsc::channel();
        let api_key = env::var("OPENAI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let enabled = api_key.is_some();
        let mut messages = Vec::new();
        let status = if enabled {
            "待機中".to_string()
        } else {
            messages.push(ChatMessage::new(
                ChatRole::System,
                "チャット機能を使うには設定が必要です。起動前に環境変数を確認してください。",
            ));
            "チャット未設定".to_string()
        };

        Self {
            enabled,
            api_key,
            model: env::var("OPENAI_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.to_string()),
            api_url: env::var("OPENAI_BASE_URL").unwrap_or_else(|_| DEFAULT_API_URL.to_string()),
            system_prompt: env::var("OPENAI_SYSTEM_PROMPT")
                .unwrap_or_else(|_| DEFAULT_SYSTEM_PROMPT.to_string()),
            tx,
            rx,
            input_mode: false,
            input: String::new(),
            messages,
            request_in_flight: false,
            pending_assistant: None,
            queued_inputs: VecDeque::new(),
            status,
            animation_time: 0.0,
        }
    }

    pub fn open_input(&mut self) {
        if self.request_in_flight || self.pending_assistant.is_some() {
            return;
        }
        self.input_mode = true;
        self.status = "入力中".to_string();
    }

    pub fn handle_key(&mut self, code: KeyCode) -> ChatKeyOutcome {
        if !self.input_mode {
            return ChatKeyOutcome::NotHandled;
        }

        match code {
            KeyCode::Esc => {
                self.input_mode = false;
                self.status = if self.enabled {
                    "待機中".to_string()
                } else {
                    "チャット未設定".to_string()
                };
                ChatKeyOutcome::Consumed
            }
            KeyCode::Enter => {
                self.submit_current_input();
                ChatKeyOutcome::Consumed
            }
            KeyCode::Backspace => {
                self.input.pop();
                ChatKeyOutcome::Consumed
            }
            KeyCode::Char(ch) => {
                self.input.push(ch);
                ChatKeyOutcome::Consumed
            }
            _ => ChatKeyOutcome::Consumed,
        }
    }

    fn submit_current_input(&mut self) {
        let prompt = self.input.trim().to_string();
        if prompt.is_empty() {
            return;
        }

        self.input.clear();
        self.input_mode = false;
        self.submit_prompt(prompt);
    }

    pub fn enqueue_external_input(&mut self, content: impl Into<String>) {
        let prompt = content.into();
        if prompt.trim().is_empty() {
            return;
        }
        self.queued_inputs.push_back(prompt);
    }

    pub fn push_system_message(&mut self, content: impl Into<String>) {
        self.messages
            .push(ChatMessage::new(ChatRole::System, content));
    }

    fn submit_prompt(&mut self, prompt: String) {
        self.messages
            .push(ChatMessage::new(ChatRole::User, prompt.clone()));

        if !self.enabled {
            self.push_system_message("チャット機能の設定が未完了のため送信できません。");
            self.status = "チャット未設定".to_string();
            return;
        }

        let Some(api_key) = self.api_key.clone() else {
            self.push_system_message("チャット機能の設定を読み取れませんでした。");
            self.status = "チャット未設定".to_string();
            return;
        };

        let request_messages = self
            .messages
            .iter()
            .filter(|msg| !matches!(msg.role, ChatRole::System))
            .cloned()
            .collect::<Vec<_>>();
        let tx = self.tx.clone();
        let model = self.model.clone();
        let api_url = self.api_url.clone();
        let system_prompt = self.system_prompt.clone();

        self.request_in_flight = true;
        self.pending_assistant = None;
        self.status = "応答待ち".to_string();
        self.animation_time = 0.0;

        thread::spawn(move || {
            let result = request_openai_response(
                &api_url,
                &api_key,
                &model,
                &system_prompt,
                &request_messages,
            );

            let event = match result {
                Ok(text) => ChatEvent::ResponseReady(text),
                Err(err) => ChatEvent::Error(err),
            };

            let _ = tx.send(event);
        });
    }

    pub fn tick(&mut self, delta_time: f32) {
        self.animation_time += delta_time;

        while let Ok(event) = self.rx.try_recv() {
            match event {
                ChatEvent::ResponseReady(text) => {
                    self.request_in_flight = false;
                    self.status = "返答中".to_string();
                    self.animation_time = 0.0;
                    self.messages
                        .push(ChatMessage::new(ChatRole::Assistant, String::new()));
                    let history_index = self.messages.len().saturating_sub(1);
                    self.pending_assistant = Some(PendingAssistant {
                        full_text: text,
                        revealed_chars: 0,
                        reveal_progress: 0.0,
                        history_index,
                    });
                }
                ChatEvent::Error(err) => {
                    self.request_in_flight = false;
                    self.pending_assistant = None;
                    self.status = "通信エラー".to_string();
                    self.push_system_message(err);
                }
            }
        }

        if let Some(pending) = &mut self.pending_assistant {
            let total_chars = pending.full_text.chars().count();
            pending.reveal_progress += delta_time * REVEAL_SPEED_CHARS_PER_SEC;
            let advance = pending.reveal_progress.floor() as usize;

            if advance > 0 {
                pending.reveal_progress -= advance as f32;
                pending.revealed_chars = (pending.revealed_chars + advance).min(total_chars);
                if let Some(message) = self.messages.get_mut(pending.history_index) {
                    message.content = pending
                        .full_text
                        .chars()
                        .take(pending.revealed_chars)
                        .collect::<String>();
                }
            }

            if pending.revealed_chars >= total_chars {
                self.pending_assistant = None;
                self.status = "待機中".to_string();
                self.animation_time = 0.0;
            }
        }

        if !self.input_mode && !self.request_in_flight && self.pending_assistant.is_none() {
            if let Some(prompt) = self.queued_inputs.pop_front() {
                self.submit_prompt(prompt);
            }
        }
    }

    pub fn apply_avatar_animation(&self, model: &mut Model) {
        if self.request_in_flight {
            let sway = (self.animation_time * 2.2).sin();
            model.set_parameter_value_by_id("ParamAngleX", sway * 8.0, 1.0);
            model.set_parameter_value_by_id("ParamAngleY", sway.cos() * 4.0, 1.0);
            model.set_parameter_value_by_id("ParamBodyAngleX", sway * 4.0, 1.0);
            model.set_parameter_value_by_id("ParamEyeBallX", sway * 0.25, 1.0);
            model.set_parameter_value_by_id("ParamMouthOpenY", 0.05, 1.0);
            return;
        }

        if self.pending_assistant.is_some() {
            let mouth = 0.15 + (self.animation_time * 12.0).sin().abs() * 0.65;
            let sway = (self.animation_time * 3.0).sin();
            model.set_parameter_value_by_id("ParamMouthOpenY", mouth, 1.0);
            model.set_parameter_value_by_id("ParamMouthForm", 0.1, 1.0);
            model.set_parameter_value_by_id("ParamAngleX", sway * 6.0, 1.0);
            model.set_parameter_value_by_id("ParamBodyAngleX", sway * 3.0, 1.0);
            model.set_parameter_value_by_id("ParamEyeBallX", sway * 0.2, 1.0);
            return;
        }

        model.set_parameter_value_by_id("ParamMouthOpenY", 0.0, 0.25);
    }

    pub fn transcript(&self, max_messages: usize) -> String {
        let start = self.messages.len().saturating_sub(max_messages);
        self.messages[start..]
            .iter()
            .map(|msg| format!("[{}] {}", msg.role.label(), msg.content))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    pub fn status_label(&self) -> &str {
        &self.status
    }

    pub fn can_trigger_idle_motion(&self) -> bool {
        !self.input_mode && !self.request_in_flight && self.pending_assistant.is_none()
    }

    pub fn input_hint(&self) -> String {
        if self.input_mode {
            if self.input.is_empty() {
                "> メッセージを入力して Enter で送信".to_string()
            } else {
                format!("> {}", self.input)
            }
        } else if self.request_in_flight {
            "返答を待っています...".to_string()
        } else if self.pending_assistant.is_some() {
            "返答を表示中です...".to_string()
        } else if self.enabled {
            "i で入力開始 / Enter で送信 / Esc でキャンセル".to_string()
        } else {
            "チャット機能を使うには設定が必要です".to_string()
        }
    }
}

#[derive(Serialize)]
struct ResponsesRequest {
    model: String,
    input: Vec<ResponsesMessage>,
    text: ResponseTextConfig,
    instructions: String,
    store: bool,
}

#[derive(Serialize)]
struct ResponseTextConfig {
    format: ResponseTextFormat,
}

#[derive(Serialize)]
struct ResponseTextFormat {
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
struct ResponsesMessage {
    role: String,
    content: Vec<ResponsesMessageContent>,
}

#[derive(Serialize)]
struct ResponsesMessageContent {
    #[serde(rename = "type")]
    kind: &'static str,
    text: String,
}

#[derive(Deserialize)]
struct ResponsesResponse {
    #[serde(default)]
    output_text: String,
    #[serde(default)]
    output: Vec<ResponsesOutputItem>,
    error: Option<ResponsesError>,
}

#[derive(Deserialize)]
struct ResponsesError {
    message: String,
}

#[derive(Deserialize, Default)]
struct ResponsesOutputItem {
    #[serde(default)]
    content: Vec<ResponsesOutputContent>,
}

#[derive(Deserialize, Default)]
struct ResponsesOutputContent {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    text: String,
}

fn request_openai_response(
    api_url: &str,
    api_key: &str,
    model: &str,
    system_prompt: &str,
    messages: &[ChatMessage],
) -> Result<String, String> {
    let client = Client::new();
    let body = ResponsesRequest {
        model: model.to_string(),
        input: messages
            .iter()
            .map(|message| ResponsesMessage {
                role: message.role.as_openai_role().to_string(),
                content: vec![ResponsesMessageContent {
                    kind: message.role.as_openai_content_type(),
                    text: message.content.clone(),
                }],
            })
            .collect(),
        text: ResponseTextConfig {
            format: ResponseTextFormat { kind: "text" },
        },
        instructions: system_prompt.to_string(),
        store: false,
    };

    let response = client
        .post(api_url)
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .map_err(|err| format!("通信に失敗しました: {}", err))?;

    let status = response.status();
    let api_response: ResponsesResponse = response
        .json()
        .map_err(|err| format!("応答の解析に失敗しました: {}", err))?;

    if !status.is_success() {
        if let Some(error) = api_response.error {
            return Err(format!("通信エラー: {}", error.message));
        }
        return Err(format!("通信エラー: HTTP {}", status));
    }

    if !api_response.output_text.trim().is_empty() {
        return Ok(api_response.output_text);
    }

    let text = api_response
        .output
        .iter()
        .flat_map(|item| item.content.iter())
        .filter(|content| content.kind == "output_text")
        .map(|content| content.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    if text.trim().is_empty() {
        Err("返答テキストを取得できませんでした。".to_string())
    } else {
        Ok(text)
    }
}
