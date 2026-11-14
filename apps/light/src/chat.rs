//! The chat with the completion model: a conversation in a bottom tool window. The whole history goes to the server
//! with every ask (the last few exchanges, capped), the current file can ride along as context, and the answers are
//! the model's markdown as it came. The same server answers it as the suggestions do: the local one when it runs.

use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui::Context;

use crate::app::App;
use crate::i18n;

/// The conversation is sent with every ask, this many messages at most (the oldest go first).
const HISTORY: usize = 16;

/// The most characters of the attached file that ride along as context.
const CONTEXT_CHARS: usize = 12_000;

/// Who said what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

/// One exchange of the conversation.
#[derive(Clone, Debug)]
pub struct ChatMsg {
    pub role: Role,
    pub text: String,
}

/// The conversation, the ask being typed, and the answer that is out.
#[derive(Default)]
pub struct ChatState {
    pub messages: Vec<ChatMsg>,
    pub(crate) input: String,
    pub(crate) attach: bool,
    pub(crate) pending: Option<Receiver<Result<String, String>>>,
    /// The ask failed: why (the conversation itself is kept).
    pub(crate) error: Option<String>,
}

/// Everything the request thread needs: the conversation so far.
struct Job {
    endpoint: String,
    api_key: String,
    model: String,
    messages: Vec<(String, String)>,
}

impl Job {
    fn run(self) -> Result<String, String> {
        ide_core::ai::run_chat_raw(&ide_core::ai::ChatQuery { endpoint: self.endpoint, api_key: self.api_key, model: self.model, messages: self.messages })
    }
}

impl App {
    /// Ask the model: the conversation goes as it is (capped), the current file rides along when the toggle says so.
    pub fn chat_send(&mut self, ctx: &Context) {
        let text = self.chat.input.trim().to_string();
        if text.is_empty() || self.chat.pending.is_some() {
            return;
        }
        let Some(endpoint) = self.ai_endpoint() else {
            self.chat.error = Some(i18n::tr("There is no server to ask: run the local one or fill in an address in Settings - AI").to_string());
            ctx.request_repaint();
            return;
        };
        let cfg = &self.settings.ai_completion;
        if cfg.model.is_empty() {
            self.chat.error = Some(i18n::tr("The model is not set: pick one in Settings - AI").to_string());
            ctx.request_repaint();
            return;
        }
        let mut messages: Vec<(String, String)> = vec![("system".into(), ide_core::ai::ASSISTANT_SYSTEM.into())];
        if self.chat.attach
            && let Some(d) = self.docs.get(self.active)
            && let Some(path) = d.path.clone()
        {
            let mut file = d.ed.text().to_string();
            if file.chars().count() > CONTEXT_CHARS {
                file = file.chars().take(CONTEXT_CHARS).collect();
            }
            messages.push(("user".into(), i18n::fmt("The file I am working in is {0}:", &[&path.display().to_string()])));
            messages.push(("user".into(), file));
        }
        for msg in self.chat.messages.iter().rev().take(HISTORY).rev() {
            let role = match msg.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            messages.push((role.into(), msg.text.clone()));
        }
        messages.push(("user".into(), text.clone()));
        self.chat.messages.push(ChatMsg { role: Role::User, text });
        self.chat.input.clear();
        self.chat.error = None;
        let job = Job { endpoint, api_key: cfg.api_key.clone(), model: cfg.model.clone(), messages };
        let (tx, rx) = mpsc::channel();
        self.chat.pending = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(job.run());
        });
    }

    /// Run once a frame: take the answer that came back, keep waiting otherwise.
    pub fn poll_chat(&mut self, ctx: &Context) {
        let Some(rx) = &self.chat.pending else { return };
        match rx.try_recv() {
            Ok(result) => {
                self.chat.pending = None;
                match result {
                    Ok(answer) if !answer.trim().is_empty() => {
                        self.chat.messages.push(ChatMsg { role: Role::Assistant, text: answer });
                    }
                    Ok(_) => self.chat.error = Some(i18n::tr("The model answered nothing").to_string()),
                    Err(e) => self.chat.error = Some(e),
                }
                ctx.request_repaint();
            }
            Err(TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(150)),
            Err(TryRecvError::Disconnected) => self.chat.pending = None,
        }
    }

    /// Forget the whole conversation.
    pub fn chat_clear(&mut self) {
        self.chat.messages.clear();
        self.chat.error = None;
    }
}
