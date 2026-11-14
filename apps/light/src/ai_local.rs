//! The completion server the IDE runs on this machine: what the catalog offers, the download with its progress in
//! the status bar, and the server process itself - started on a free port once a model is installed, stopped on the
//! way out. While it runs, the suggestions go to it when the settings say "the local server".

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

use eframe::egui::Context;
use lisp_runtime::runner::{self, RunHandle, RunEvent};

use crate::app::App;
use crate::editor_view::Sev;
use crate::i18n;

/// How much of the log the failure line keeps.
const LOG_TAIL: usize = 12;

/// The setup that is being downloaded and the server that is (or was) running.
#[derive(Default)]
pub struct AiServerState {
    pub(crate) installing: Option<InstallJob>,
    pub(crate) server: Option<RunningServer>,
}

pub(crate) struct InstallJob {
    pub(crate) id: String,
    pub(crate) progress: crate::state::SharedProgress,
    pub(crate) cancel: Arc<AtomicBool>,
    rx: Receiver<Result<(), String>>,
}

pub(crate) struct RunningServer {
    pub(crate) handle: RunHandle,
    pub(crate) port: u16,
    /// The server printed its listening line: it answers.
    pub(crate) ready: bool,
    log: Vec<String>,
    /// The server is gone (or never came up): the tail of its log, for the settings page.
    pub(crate) failed: Option<String>,
}

impl App {
    /// Is the catalog entry's model already on this machine (and the engine with it)?
    pub fn ai_setup_installed(&self, id: &str) -> bool {
        let Some(root) = ide_core::ai_local::ai_dir() else { return false };
        let Some(entry) = ide_core::ai_local::catalog().models.iter().find(|m| m.id == id) else { return false };
        ide_core::ai_local::installed_model(&root, entry).is_some()
    }

    /// Open the question about downloading a setup: what it is, how big it is and under which licence.
    pub fn ai_ask_install(&mut self, id: &str) {
        let Some(entry) = ide_core::ai_local::catalog().models.iter().find(|m| m.id == id) else { return };
        let c = ide_core::ai_local::catalog();
        let message = i18n::fmt(
            "To run a model on this machine, Light downloads the engine ({0}, {1}, {2} licence) and the model {3} ({4}, {5} licence) from their official sources, and checks every file against its pinned hash. Download them now?",
            &[&c.engine_version, &ide_core::ai_local::human_bytes(engine_size()), &c.engine_license, &entry.name, &ide_core::ai_local::human_bytes(entry.file.size), &entry.license],
        );
        self.popup = crate::state::Popup::Confirm { kind: crate::state::ConfirmKind::AiSetup(id.to_string()), message };
    }

    /// Download the setup (the engine when it is not there yet, then the model), with the progress in the status bar.
    pub fn ai_install(&mut self, id: &str) {
        if self.ai_server.installing.is_some() {
            return;
        }
        let Some(root) = ide_core::ai_local::ai_dir() else {
            self.toast(i18n::tr("There is no folder for the models on this machine"), Sev::Error);
            return;
        };
        let Some(entry) = ide_core::ai_local::catalog().models.iter().find(|m| m.id == id).cloned() else { return };
        let engine_size = engine_size();
        let total = engine_size + entry.file.size;
        let progress = self.progress.begin("ai-setup", i18n::tr("Downloading the completion setup").to_string());
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.ai_server.installing = Some(InstallJob { id: id.to_string(), progress: progress.clone(), cancel: cancel.clone(), rx });
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            let report = |step: ide_core::ai_local::Step, done: u64| {
                let done = match step {
                    ide_core::ai_local::Step::Engine => done.min(engine_size),
                    ide_core::ai_local::Step::Model => engine_size + done.min(entry.file.size),
                };
                let mut p = progress.lock().unwrap();
                p.fraction = Some(done as f32 / total as f32);
            };
            let result = ide_core::ai_local::install_setup(&entry, &root, &cancel, &report);
            let _ = tx.send(result);
        });
    }

    /// Stop the download that is running (what is half-written is removed).
    pub fn ai_install_cancel(&mut self) {
        if let Some(job) = &self.ai_server.installing {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Remove an installed model (the engine stays: it runs any of them).
    pub fn ai_setup_remove(&mut self, id: &str) {
        if self.ai_server_running() && self.settings.ai_completion.model == id {
            self.ai_server_stop();
        }
        if let (Some(root), Some(entry)) = (ide_core::ai_local::ai_dir(), ide_core::ai_local::catalog().models.iter().find(|m| m.id == id).cloned()) {
            ide_core::ai_local::remove_model(&root, &entry);
        }
    }

    /// Start the server for an installed model, on a port nobody is listening on yet.
    pub fn ai_server_start(&mut self, id: &str) {
        if self.ai_server_running() || self.ai_server.installing.is_some() {
            return;
        }
        let Some(root) = ide_core::ai_local::ai_dir() else { return };
        let Some(entry) = ide_core::ai_local::catalog().models.iter().find(|m| m.id == id).cloned() else { return };
        let Some(server) = ide_core::ai_local::server_path(&root) else {
            self.toast(i18n::tr("The engine is not installed yet"), Sev::Weak);
            return;
        };
        let Some(model) = ide_core::ai_local::installed_model(&root, &entry) else {
            self.toast(i18n::tr("The model is not installed yet"), Sev::Weak);
            return;
        };
        let Ok(port) = ide_core::dap::free_port() else {
            self.toast(i18n::tr("No free port for the server"), Sev::Error);
            return;
        };
        let cmd = ide_core::ai_local::server_command(&server, &model, port);
        match runner::spawn_streaming(cmd) {
            Ok(handle) => {
                // the settings follow the server: this is the model the suggestions ask for
                self.settings.ai_completion.model = entry.id.clone();
                self.settings.ai_completion.local = true;
                self.ai_server.server = Some(RunningServer { handle, port, ready: false, log: vec![], failed: None });
            }
            Err(e) => self.toast(i18n::fmt("The server could not start: {0}", &[&e.to_string()]), Sev::Error),
        }
    }

    /// Stop the server (its log stays, so the page can show what happened).
    pub fn ai_server_stop(&mut self) {
        if let Some(s) = &mut self.ai_server.server {
            if s.handle.is_running() {
                s.handle.kill();
            }
            s.ready = false;
        }
    }

    /// Stop the server on the way out: nothing is asked, nothing is explained.
    pub fn ai_server_shut_down(&mut self) {
        if let Some(s) = &mut self.ai_server.server {
            s.handle.kill();
        }
        self.ai_server.server = None;
        self.ai_server.installing = None;
    }

    /// Is the server alive (whatever it is still starting up)?
    pub fn ai_server_running(&self) -> bool {
        self.ai_server.server.as_ref().is_some_and(|s| s.handle.is_running())
    }

    /// The address the suggestions go to: the local server when it runs and the settings say so, the settings'
    /// address otherwise.
    pub fn ai_endpoint(&self) -> Option<String> {
        if self.settings.ai_completion.local
            && let Some(s) = self.ai_server.server.as_ref()
            && s.ready
        {
            return Some(format!("http://127.0.0.1:{}/v1", s.port));
        }
        if self.settings.ai_completion.local {
            return None; // the local server is wanted but is not answering yet
        }
        Some(self.settings.ai_completion.endpoint.clone())
    }

    /// Run once a frame: the download and the server's output.
    pub fn poll_ai_server(&mut self, ctx: &Context) {
        // the download that is out
        if let Some(job) = &self.ai_server.installing {
            match job.rx.try_recv() {
                Ok(result) => {
                    let id = job.id.clone();
                    self.ai_server.installing = None;
                    self.progress.end("ai-setup");
                    match result {
                        Ok(()) => {
                            let name = ide_core::ai_local::catalog().models.iter().find(|m| m.id == id).map(|m| m.name.clone()).unwrap_or_default();
                            self.toast(i18n::fmt("{0} is installed - you can run it from Settings - AI", &[&name]), Sev::Weak);
                        }
                        Err(e) if e == "cancelled" => {}
                        Err(e) => self.toast(i18n::fmt("The setup failed: {0}", &[&e]), Sev::Error),
                    }
                    ctx.request_repaint();
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
                Err(TryRecvError::Disconnected) => {
                    self.ai_server.installing = None;
                    self.progress.end("ai-setup");
                }
            }
        }
        // the server's output: the listening line makes it ready, an exit makes it failed
        let mut listening = false;
        let mut exited: Option<Option<i32>> = None;
        if let Some(s) = &mut self.ai_server.server {
            while let Some(ev) = s.handle.try_recv() {
                match ev {
                    RunEvent::Output { text, .. } => {
                        // the server announces itself as "listening on http://..." (the wording has varied
                        // between builds: "server is listening", "server_on_li: listening")
                        if text.contains("listening on http://") {
                            listening = true;
                        }
                        for line in text.lines() {
                            s.log.push(line.trim_end().to_string());
                        }
                        let extra = s.log.len().saturating_sub(400);
                        if extra > 0 {
                            s.log.drain(..extra);
                        }
                    }
                    RunEvent::Exited(code) => exited = Some(code),
                }
            }
            if listening && !s.ready {
                s.ready = true;
            }
            if let Some(code) = exited {
                s.ready = false;
                let tail: Vec<String> = s.log.iter().rev().take(LOG_TAIL).rev().cloned().collect();
                s.failed = Some(tail.join("\n"));
                let _ = code;
            }
        }
        if self.ai_server.installing.is_some() || self.ai_server.server.as_ref().is_some_and(|s| s.handle.is_running() && !s.ready) {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
    }
}

/// The size of the engine for this machine, as the catalog pins it (a machine the catalog has no engine for counts
/// none).
fn engine_size() -> u64 {
    ide_core::ai_local::platform_key().and_then(|p| ide_core::ai_local::catalog().engines.get(p)).map(|a| a.size).unwrap_or(0)
}
