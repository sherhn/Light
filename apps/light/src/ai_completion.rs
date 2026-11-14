//! The inline suggestion of a completion-model server: after a short pause in typing, the text around the caret (and a
//! few signatures the project's index offers for the names the file uses) is sent to the server, and what comes back
//! is drawn dimmed after the caret. Tab takes it into the text; any other change to the editor throws it away.
//!
//! Nothing is remembered between the pauses: each suggestion is asked for on its own, one request at a time, and an
//! answer for a caret that has moved is dropped.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui::Context;

use ide_core::ai;

use crate::app::App;
use crate::lang_completion::identifiers;

/// Seconds the typing has to stay quiet before the server is asked.
const QUIET: f64 = 0.4;

/// Seconds between polls of the request that is out.
const POLL: f64 = 0.06;

/// The most signatures the project offers the model with the prompt.
const MAX_NOTES: usize = 10;

/// A file bigger than this is not read for its signatures.
const BIG_NOTE_FILE: usize = 600_000;

/// The suggestion shown after the caret, when it is still where it was made.
#[derive(Clone, Debug)]
pub struct Ghost {
    pub text: String,
    /// The document, its revision and the caret the suggestion was asked for.
    pub doc: u64,
    pub rev: u64,
    pub caret: usize,
}

/// The request that is out, and the state of the editor it was asked for.
struct Pending {
    doc: u64,
    rev: u64,
    caret: usize,
    rx: Receiver<Result<String, String>>,
}

/// Everything the request thread needs: it reads the files of the signatures and talks to the server.
struct Job {
    doc: u64,
    rev: u64,
    caret: usize,
    endpoint: String,
    api_key: String,
    model: String,
    /// How the model is asked (as an assistant, or filled in the middle).
    mode: ide_core::settings::AiMode,
    prefix: String,
    suffix: String,
    /// The names the file uses that the project defines elsewhere: (name, file, 0-based line of the definition).
    notes: Vec<(String, PathBuf, usize)>,
    langs: light_lang::LanguageSet,
}

impl Job {
    fn run(self) -> Result<String, String> {
        let mut notes = String::new();
        for (name, path, line) in self.notes.iter().take(MAX_NOTES) {
            let Some(lang) = self.langs.find(path, None) else { continue };
            if lang.is_plain() {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(path) else { continue };
            if text.len() > BIG_NOTE_FILE {
                continue;
            }
            let info = ide_core::docinfo::definition_doc(&text, *line, &lang);
            if info.signature.is_empty() {
                continue;
            }
            notes.push_str(&format!("// {}: {}\n", name, info.signature.replace('\n', " ")));
        }
        match self.mode {
            ide_core::settings::AiMode::Fim => {
                let prompt = ai::fim_prompt(&ai::Prompt { notes: &notes, prefix: &self.prefix, suffix: &self.suffix });
                ai::run(&ai::Query { endpoint: self.endpoint, api_key: self.api_key, model: self.model, prompt })
            }
            ide_core::settings::AiMode::Chat => {
                let query = ai::ChatQuery {
                    endpoint: self.endpoint,
                    api_key: self.api_key,
                    model: self.model,
                    system: ai::CHAT_SYSTEM.to_string(),
                    user: ai::chat_user(&notes, &self.prefix, &self.suffix),
                };
                let answer = ai::run_chat(&query)?;
                Ok(ai::strip_overlap(&self.prefix, &answer))
            }
        }
    }
}

#[derive(Default)]
pub struct AiState {
    pub ghost: Option<Ghost>,
    pending: Option<Pending>,
    /// The editor's state last seen (document, revision, caret): when it changes, the pause starts over.
    seen: Option<(u64, u64, usize)>,
    /// When the state was last seen (the UI clock): the server is asked after [`QUIET`] seconds of no change.
    quiet_since: f64,
    /// The state a request went out for (or was dismissed at): one state is asked once, so an idle editor does not
    /// ask the server over and over.
    asked: Option<(u64, u64, usize)>,
}

impl App {
    /// Run once a frame: the pause in typing, the request, and the answer that came back.
    pub fn ai_tick(&mut self, ctx: &Context) {
        if !self.settings.ai_completion.enabled {
            self.ai = AiState::default();
            return;
        }
        // the request that is out: take its answer when it comes, whatever it says
        if let Some(p) = &self.ai.pending {
            match p.rx.try_recv() {
                Ok(answer) => {
                    let (doc, rev, caret) = (p.doc, p.rev, p.caret);
                    self.ai.pending = None;
                    if let Ok(text) = answer
                        && !text.is_empty()
                        && self.ai_still_at(doc, rev, caret)
                    {
                        self.ai.ghost = Some(Ghost { text, doc, rev, caret });
                    }
                    ctx.request_repaint();
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_secs_f64(POLL)),
                Err(TryRecvError::Disconnected) => self.ai.pending = None,
            }
        }
        // a new state of the editor (any edit, any move of the caret, another document): what is shown no longer
        // fits it, and the pause starts over
        let key = self.docs.get(self.active).filter(|d| d.diff.is_none() && d.results.is_none()).map(|d| (d.id, d.ed.revision(), d.ed.caret()));
        if key != self.ai.seen {
            self.ai.seen = key;
            self.ai.quiet_since = self.now;
            self.ai.ghost = None;
        }
        // the pause has lasted long enough and nothing is in the way: ask (a state is asked once)
        if self.ai.pending.is_none() && self.ai.seen.is_some() && self.ai.asked != key && self.now - self.ai.quiet_since >= QUIET && self.ai_may_ask(ctx) {
            self.ai_fire();
        }
        // wake up when the pause is over, even if no key comes in
        if self.ai.pending.is_none() && self.ai.seen.is_some() {
            let left = QUIET - (self.now - self.ai.quiet_since);
            if left > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f64(left + 0.01));
            }
        }
    }

    /// The command: ask at once, without waiting for the pause.
    pub fn ai_request_now(&mut self, ctx: &Context) {
        if !self.settings.ai_completion.enabled || self.ai.pending.is_some() || !self.ai_may_ask(ctx) {
            return;
        }
        self.ai.quiet_since = self.now;
        self.ai.asked = self.ai.seen;
        if let Some(job) = self.ai_job() {
            self.ai_send(job);
        }
    }

    /// The suggestion for the editor `idx`, when it is still exactly where it was made.
    pub fn ai_ghost_text(&self, idx: usize) -> Option<String> {
        if self.completion.active {
            return None;
        }
        let d = self.docs.get(idx)?;
        let g = self.ai.ghost.as_ref()?;
        (g.doc == d.id && g.rev == d.ed.revision() && g.caret == d.ed.caret()).then(|| g.text.clone())
    }

    /// Is the suggestion live for the editor in front: its document, revision and caret unchanged?
    pub fn ai_ghost_live(&self) -> bool {
        self.ai_ghost_text(self.active).is_some()
    }

    /// Take the suggestion into the text: one undo step, like an item of the completion popup.
    pub fn ai_accept(&mut self) -> bool {
        let Some(g) = self.ai.ghost.clone() else { return false };
        let Some(d) = self.docs.get_mut(self.active) else { return false };
        if g.doc != d.id || g.rev != d.ed.revision() || g.caret != d.ed.caret() {
            return false;
        }
        d.edit_input(|ed| ed.replace_range(g.caret, g.caret, &g.text));
        d.view.scroll_to_caret = true;
        self.ai.ghost = None;
        true
    }

    pub fn ai_dismiss(&mut self) {
        self.ai.ghost = None;
        // thrown away here: the same state is not asked for again
        self.ai.asked = self.ai.seen;
    }

    /// Nothing in the way of a request: there is an address to ask (the local server when it runs), the editor has
    /// the keyboard, nothing is selected.
    fn ai_may_ask(&self, ctx: &Context) -> bool {
        if self.ai_endpoint().is_none() {
            return false;
        }
        let cfg = &self.settings.ai_completion;
        if !cfg.local && (cfg.endpoint.is_empty() || cfg.model.is_empty()) {
            return false;
        }
        if self.completion.active || !self.editor_active(ctx) {
            return false;
        }
        let Some(d) = self.docs.get(self.active) else { return false };
        d.ed.anchor() == d.ed.caret() && d.ed.caret() > 0
    }

    /// Is the editor still at the state the request was asked for?
    fn ai_still_at(&self, doc: u64, rev: u64, caret: usize) -> bool {
        self.docs.get(self.active).is_some_and(|d| d.id == doc && d.ed.revision() == rev && d.ed.caret() == caret)
    }

    /// What the request thread needs from the editor and the project, all owned.
    fn ai_job(&self) -> Option<Job> {
        let cfg = &self.settings.ai_completion;
        let d = self.docs.get(self.active)?;
        let text = d.ed.text().to_string();
        let caret = d.ed.caret();
        if text[..caret].is_empty() {
            return None;
        }
        // the names the file uses that the project defines elsewhere, in the order they are used here (a language of
        // a module; Lisp has no such language here, and its own index is not read this way)
        let mut notes: Vec<(String, PathBuf, usize)> = vec![];
        if let Some(lang) = d.ed.language() {
            for name in identifiers(&text, "", caret, lang) {
                if notes.len() >= MAX_NOTES {
                    break;
                }
                if notes.iter().any(|(n, _, _)| *n == name) {
                    continue;
                }
                if let Some(e) = self.hover.index.get(&name).first()
                    && Some(&e.path) != d.path.as_ref()
                {
                    notes.push((name, e.path.clone(), e.line));
                }
            }
        }
        Some(Job {
            doc: d.id,
            rev: d.ed.revision(),
            caret,
            endpoint: self.ai_endpoint().unwrap_or_default(),
            api_key: cfg.api_key.clone(),
            model: cfg.model.clone(),
            mode: cfg.mode,
            prefix: text[..caret].to_string(),
            suffix: text[caret..].to_string(),
            notes,
            langs: self.mods.langs.clone(),
        })
    }

    fn ai_send(&mut self, job: Job) {
        let (tx, rx) = mpsc::channel();
        self.ai.pending = Some(Pending { doc: job.doc, rev: job.rev, caret: job.caret, rx });
        std::thread::spawn(move || {
            let _ = tx.send(job.run());
        });
    }

    fn ai_fire(&mut self) {
        self.ai.asked = self.ai.seen;
        if let Some(job) = self.ai_job() {
            self.ai_send(job);
        }
    }
}
