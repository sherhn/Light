//! Automation: drive the real UI from a JSON script (synthetic keyboard/mouse events), assert on
//! application state and take screenshots of the app window. Used for end-to-end tests.
//!
//! A script is a JSON array of steps, e.g.
//! `[{"op":"open_project","path":"..."}, {"op":"key","value":"Ctrl+Shift+A"}, {"op":"text","value":"save"},
//!   {"op":"assert_popup","value":"palette"}, {"op":"screenshot","path":"a.png"}]`

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Event, Pos2};
use serde_json::Value;

use crate::app::App;
use crate::input;
use crate::state::*;

/// Where the screenshot of a frame lands once egui has taken it.
type ShotSlot = Arc<Mutex<Option<Arc<egui::ColorImage>>>>;

pub struct Script {
    steps: VecDeque<Value>,
    pending: Vec<Event>,
    wait_frames: u32,
    wait_cond: Option<(Value, f64)>,
    shot: Option<(PathBuf, ShotSlot)>,
    pub failures: Vec<String>,
    total: usize,
    done: bool,
    started: f64,
}

pub fn load(path: &Path) -> Result<Script, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("bad script JSON: {e}"))?;
    let arr = v.as_array().ok_or("script must be a JSON array")?;
    Ok(Script { total: arr.len(), steps: arr.iter().cloned().collect(), pending: vec![], wait_frames: 3, wait_cond: None, shot: None, failures: vec![], done: false, started: 0.0 })
}

pub fn save_png(path: &Path, img: &egui::ColorImage) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.width() as u32, img.height() as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
    w.write_image_data(&bytes).map_err(|e| e.to_string())
}

impl App {
    pub fn script_inject(&mut self, raw: &mut egui::RawInput) {
        if let Some(s) = self.script.as_mut() {
            // Scripted runs must not receive real mouse/keyboard events from the
            // desktop while the user continues working in other windows.
            raw.events.clear();
            raw.focused = true;
            let modifiers = s.pending.iter().filter_map(|event| match event {
                Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
            }).next_back().unwrap_or(egui::Modifiers::NONE);
            raw.events.push(Event::ModifiersChanged(modifiers));
            raw.events.append(&mut s.pending);
        }
    }

    fn cond_met(&self, cond: &Value) -> bool {
        match cond["what"].as_str().unwrap_or("") {
            "repl_ready" => self.repl.ready,
            "idle" => self.repl.busy.is_empty() && !self.run.running && self.compile.is_none() && self.repl.pending.is_empty(),
            "index" => self.project.as_ref().is_none_or(|p| p.index_rx.is_none()),
            "run_done" => !self.run.running && self.run.handle.is_none(),
            "sql_done" => !self.sql.running() && self.sql.schema.is_some(),
            "compile_done" => self.compile.is_none(),
            "repl_contains" => {
                let t = cond["value"].as_str().unwrap_or("");
                self.repl.log.iter().any(|l| l.text.contains(t))
            }
            "completion" => self.completion.active && !self.completion.items.is_empty(),
            // the completion server's suggestion stands at the caret (or none does)
            "ai_ghost" => self.ai_ghost_live(),
            "ai_no_ghost" => self.ai.ghost.is_none(),
            // the setup of the local completion server: downloaded, answering, stopped
            "ai_installed" => cond["value"].as_str().is_some_and(|id| self.ai_server.installing.is_none() && self.ai_setup_installed(id)),
            "ai_server_ready" => self.ai_server_running() && self.ai_server.server.as_ref().is_some_and(|s| s.ready),
            "ai_server_stopped" => !self.ai_server_running(),
            // the chat: the last answer of the model contains `value` and nothing is being waited for
            "chat_reply" => self.chat.pending.is_none()
                && self.chat.messages.iter().rev().find(|m| m.role == crate::chat::Role::Assistant).is_some_and(|m| m.text.contains(cond["value"].as_str().unwrap_or(""))),
            "hover" => self.hover.info.is_some(),
            "checks_idle" => self.checks.idle(),
            "debug_paused" => self.debug.status == crate::app_debug::DebugStatus::Paused && self.debug.stopped.as_ref().is_some_and(|s| !s.frames.is_empty() && !s.scopes.is_empty()) && !self.debug.variables.is_empty(),
            "debug_idle" => self.debug.status == crate::app_debug::DebugStatus::Idle,
            "lisp_debugger" => !self.repl.debuggers.is_empty(),
            "coverage" => !self.coverage.files.is_empty(),
            "profile" => self.profiler.profile.is_some(),
            "services_listed" => self.services.idle(),
            "services_logs" => cond["value"].as_str().is_some_and(|v| self.container_log_text().contains(v)),
            "container_state" => cond["name"].as_str().is_some_and(|n| self.services.containers.iter().any(|c| c.name == n && c.state == cond["value"].as_str().unwrap_or_default())),
            "debug_disassembly" => !self.debug.disassembly.is_empty() || !self.debug.view_note.is_empty(),
            "debug_memory" => self.debug.memory.is_some() || !self.debug.view_note.is_empty(),
            "lisp_locals" => self.repl.debuggers.last().is_some_and(|d| !d.locals.is_empty()),
            "inspector" => matches!(self.popup, Popup::Inspector(_)),
            "debug_console" => self.debug.console.iter().any(|l| l.text.contains(cond["value"].as_str().unwrap_or("\u{0}"))),
            "lsp_idle" => self.lsp_idle(),
            "lsp_install_done" => self.lsp.installing.is_none(),
            // a problem whose message has `value` is shown
            "problem" => self.all_problems().iter().any(|p| p.message.contains(cond["value"].as_str().unwrap_or(""))),
            "git_ready" => self.git.repo.is_some() && self.git.head.is_some() && self.git.rx.is_none(),
            "git_dirty" => self.git.rx.is_none() && !self.git.changes.is_empty(),
            // the picture of the active tab (a raster image, or the drawing beside the code of an SVG) is on screen
            "picture" => self.doc().and_then(|d| d.picture.as_deref()).is_some_and(|v| v.settled()),
            "error_details" => self.error_details.is_some(),
            "git_settled" => self.git.rx.is_none(),
            "shell_ended" => self.term.shell.as_ref().is_some_and(|sh| sh.exited.is_some()),
            "no_shell" => self.term.shell.is_none(),
            // the shell of Linux shows `value` on its screen
            "shell_contains" => self.term.shell.as_ref().is_some_and(|sh| sh.text().contains(cond["value"].as_str().unwrap_or(""))),
            // the commits of the remote branch not here yet, as of the last fetch: `value` of them, with no git work going on
            "git_behind" => self.git.rx.is_none() && self.git.op_rx.is_none() && self.git.fetch_rx.is_none() && self.commits_to_pull() as u64 == cond["value"].as_u64().unwrap_or(1),
            "git_clean" => self.git.rx.is_none() && self.git.changes.is_empty(),
            "term_idle" => !self.term_busy(),
            "term_input" => self.term.input==cond["value"].as_str().unwrap_or(""),
            "script_done" => self.term.script.is_none() && self.term.handle.is_none(),
            "term_contains" => {
                let t = cond["value"].as_str().unwrap_or("");
                self.term.log.iter().any(|l| l.text.contains(t))
            }
            "diff_new_contains" => {
                let t = cond["value"].as_str().unwrap_or("");
                self.docs.iter().filter_map(|d| d.diff.as_deref()).any(|d| d.new.contains(t))
            }
            // real time has passed (`sleep`): things that go by the clock, like scrolling while dragging, need it
            "after" => self.now >= cond["until"].as_f64().unwrap_or(0.0),
            "file_contains" => cond["path"].as_str().and_then(|path| std::fs::read_to_string(path).ok()).is_some_and(|text| text.contains(cond["value"].as_str().unwrap_or(""))),
            "wsl_idle" => !self.wsl.busy(),
            "project_browser_idle" => matches!(&self.popup, Popup::ProjectBrowser(browser) if browser.idle()) && !self.wsl.probing(),
            "file_transfer_idle"=>!self.transfer.busy(),
            "path_input" => matches!(&self.popup,Popup::ProjectBrowser(browser) if browser.shown().address()==cond["value"].as_str().unwrap_or("")),
            "new_project_idle" => matches!(&self.popup, Popup::NewProject { location, creating, .. } if location.job.is_none() && !creating),
            "clone_idle" => matches!(&self.popup, Popup::Clone(state) if state.run.is_none()),
            // the registry has answered (with a list or an error)
            "modules_index" => self.mods.index.is_some() || self.mods.index_error.is_some(),
            "modules_idle" => self.mods.busy.is_empty() && !self.mods.loading_index && !self.mods.loading_covers,
            // the running setup step has got at least this far (0.0..1.0)
            "wsl_progress" => {
                let min = cond["value"].as_f64().unwrap_or(0.0) as f32;
                self.wsl.task.as_ref().is_some_and(|t| t.tracker.progress().fraction.is_some_and(|f| f >= min))
            }
            "github_idle" => !self.github.busy(),
            "popup" => !matches!(self.popup, Popup::None),
            "all_saved" => self.docs.iter().all(|d| !d.ed.is_modified() || d.path.is_none()),
            "document_conflict" => self.doc().is_some_and(|doc| doc.conflict),
            "find_results" => self.find_results.hits.len() as u64 >= cond["min"].as_u64().unwrap_or(1),
            "find_done" => self.find_rx.is_none(),
            "ask_open" => matches!(self.popup, Popup::OpenProject { .. }),
            "no_popup" => matches!(self.popup, Popup::None),
            _ => true,
        }
    }

    fn fail(&mut self, msg: String) {
        eprintln!("SCRIPT FAIL: {msg}");
        if let Some(s) = self.script.as_mut() {
            s.failures.push(msg);
        }
    }

    pub fn script_step(&mut self, ctx: &egui::Context) {
        let Some(mut s) = self.script.take() else { return };
        let now = ctx.input(|i| i.time);
        if s.started == 0.0 {
            s.started = now;
        }
        ctx.request_repaint();
        s.pending.clear();
        // finish a pending screenshot
        if let Some((path, slot)) = s.shot.take() {
            let img = slot.lock().unwrap().take();
            match img {
                Some(img) => {
                    if let Err(e) = save_png(&path, &img) {
                        s.failures.push(format!("screenshot {}: {e}", path.display()));
                    } else {
                        println!("screenshot saved: {}", path.display());
                    }
                }
                None => {
                    s.shot = Some((path, slot));
                    self.script = Some(s);
                    return;
                }
            }
        }
        if s.wait_frames > 0 {
            s.wait_frames -= 1;
            self.script = Some(s);
            return;
        }
        if let Some((cond, deadline)) = s.wait_cond.take() {
            if self.cond_met(&cond) {
                s.wait_frames = 2;
            } else if now > deadline {
                s.failures.push(format!("timeout waiting for {}", cond));
                eprintln!("SCRIPT FAIL: timeout waiting for {cond}");
            } else {
                s.wait_cond = Some((cond, deadline));
            }
            self.script = Some(s);
            return;
        }
        let Some(step) = s.steps.pop_front() else {
            if !s.done {
                s.done = true;
                let ok = s.failures.is_empty();
                println!("SCRIPT {}: {} steps, {} failure(s)", if ok { "OK" } else { "FAILED" }, s.total, s.failures.len());
                println!("max frame time: {:.0} ms", self.max_frame_ms);
                for f in &s.failures {
                    println!("  - {f}");
                }
                let code = if ok { 0 } else { 1 };
                std::process::exit(code);
            }
            self.script = Some(s);
            return;
        };
        let op = step["op"].as_str().unwrap_or("").to_string();
        let sval = step["value"].as_str().unwrap_or("").to_string();
        eprintln!("[script step] {op} {}", step["value"]);
        let path = step["path"].as_str().map(PathBuf::from);
        // put the script back before executing steps that need &mut self
        self.script = Some(s);
        match op.as_str() {
            "open_project" => {
                if let Some(p) = path {
                    self.open_project(&p);
                }
            }
            "open" => {
                if let Some(p) = path {
                    self.open_file(&p);
                }
            }
            "close_project" => self.close_project(),
            // define a scenario: `value` is its name, `commands` its lines, `stop` (default true) stops at a failure
            "scenario" => {
                let commands: Vec<String> = step["commands"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                let sc = crate::app_env::Scenario { name: sval.clone(), commands, stop_on_error: step["stop"].as_bool().unwrap_or(true) };
                let mut list: Vec<_> = self.scenarios().iter().filter(|s| s.name != sval).cloned().collect();
                list.push(sc);
                self.save_scenarios(list);
            }
            // choose the run configuration: `scenario:NAME`, `file`, or `make:TARGET`
            "select_run" => {
                self.run_config = match sval.split_once(':') {
                    Some(("scenario", n)) => crate::app_run::RunConfig::Scenario(n.to_string()),
                    Some(("make", t)) => crate::app_run::RunConfig::Make(t.to_string()),
                    _ => crate::app_run::RunConfig::CurrentFile,
                };
            }
            // the Terminal window of a project in Linux: `shell` or `commands` (the line terminal)
            "terminal_mode" => {
                self.term.commands_in_linux = sval == "commands";
                self.term.focus_input = true;
            }
            // give the keyboard to the shell of Linux (as a click on it does): `text` and `key` go to it then
            "shell_focus" => ctx.memory_mut(|m| m.request_focus(egui::Id::unique("linux_shell_view"))),
            // write `value` to the shell of Linux as it is (a carriage return is Enter)
            "shell_write" => match &self.term.shell {
                Some(sh) => sh.write(sval.as_bytes()),
                None => self.fail("shell_write: no shell of Linux".into()),
            },
            "assert_shell_contains" => {
                let text = self.term.shell.as_ref().map(|sh| sh.text()).unwrap_or_default();
                if !text.contains(&sval) {
                    self.fail(format!("assert_shell_contains: {sval:?} not on the screen: {text:?}"));
                }
            }
            "assert_shell_focused" => {
                if self.term.shell_focused != step["value"].as_bool().unwrap_or(true) {
                    self.fail(format!("assert_shell_focused: {}", self.term.shell_focused));
                }
            }
            // the logo: `logo` sets the version chosen in the settings (auto, light, dark); `taskbar` pretends the taskbar is
            // light or dark; `dark` asserts the version of the window's icon (put on the window itself on Windows)
            "logo" => {
                if let Some(value) = step.get("external_logo").and_then(|v| v.as_str()) {
                    self.settings.external_logo = match value { "light" => ide_core::settings::LogoStyle::Light, "dark" => ide_core::settings::LogoStyle::Dark, _ => ide_core::settings::LogoStyle::Auto };
                }
                use ide_core::settings::LogoStyle;
                if let Some(style) = step["logo"].as_str() {
                    self.settings.logo = match style { "light" => LogoStyle::Light, "dark" => LogoStyle::Dark, _ => LogoStyle::Auto };
                }
                if let Some(light) = step["taskbar_light"].as_bool() {
                    self.taskbar_light = Some(light);
                    // keep what the script says instead of asking the system again
                    self.taskbar_frozen = true;
                }
            }
            "assert_window_icon" => {
                let want = step["dark"].as_bool().unwrap_or(false);
                if self.window_icon_dark != Some(want) {
                    self.fail(format!("assert_window_icon: dark={:?}, expected {want}", self.window_icon_dark));
                } else if cfg!(windows) && !self.window_icon_native {
                    self.fail("assert_window_icon: the icon was not put on the window".into());
                }
            }
            // the tabs of the Run window: `value` is the list of their titles in order; `active` the one shown
            "assert_run_tabs" => {
                let tabs = self.run_tabs();
                let titles: Vec<String> = tabs.iter().map(|(_, title, _)| title.clone()).collect();
                let want: Vec<String> = step["value"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
                if titles != want {
                    self.fail(format!("assert_run_tabs: {titles:?}, expected {want:?}"));
                } else if let Some(active) = step["active"].as_str()
                    && self.run.title != active
                {
                    self.fail(format!("assert_run_tabs: {:?} is shown, expected {active:?}", self.run.title));
                }
            }
            // click a tab of the Run window by its title: on the tab, or (`close`: true) on its cross
            "run_tab_click" => {
                let rects = ctx.data(|d| d.get_temp::<Vec<(String, egui::Rect, egui::Rect)>>(egui::Id::unique("run_tab_rects"))).unwrap_or_default();
                let tabs = self.run_tabs();
                let hit = tabs.iter().find(|(_, title, _)| *title == sval).and_then(|(key, _, _)| rects.iter().find(|(k, _, _)| k == key)).map(|(_, tab, cross)| if step["close"].as_bool().unwrap_or(false) { cross.center() } else { egui::pos2(tab.min.x + 34.0, tab.center().y) });
                match hit {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail(format!("run_tab_click: no visible run tab {sval:?}")),
                }
            }
            "gutter_icon_click" | "gutter_menu_click" => {
                let pos = if op == "gutter_icon_click" {
                    let line = step["line"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
                    let rects = ctx.data(|d| d.get_temp::<Vec<(usize, egui::Rect)>>(egui::Id::unique(crate::gutter::ICON_RECTS_ID))).unwrap_or_default();
                    let pos = rects.iter().find(|(l, _)| *l == line).map(|(_, r)| r.center());
                    // the editor may still be scrolling: click only where the button was a frame ago as well
                    if let Some(p) = pos
                        && step["seen"].as_array().is_none_or(|seen| seen.len() != 2 || (seen[0].as_f64().unwrap_or(0.0) - p.x as f64).abs() > 0.5 || (seen[1].as_f64().unwrap_or(0.0) - p.y as f64).abs() > 0.5)
                        && step["tries"].as_u64().unwrap_or(0) < 60
                    {
                        let mut again = step.clone();
                        again["seen"] = serde_json::json!([p.x, p.y]);
                        again["tries"] = serde_json::json!(step["tries"].as_u64().unwrap_or(0) + 1);
                        let s = self.script.as_mut().unwrap();
                        s.steps.push_front(again);
                        s.wait_frames = 1;
                        return;
                    }
                    if pos.is_none() && step["scrolled"].is_null() {
                        // off the screen: scroll the line into the middle and try again a few frames later
                        if let Some(d) = self.doc_mut() {
                            d.view.scroll_to_line_f = Some(line.saturating_sub(3) as f32);
                        }
                        let mut again = step.clone();
                        again["scrolled"] = serde_json::Value::Bool(true);
                        let s = self.script.as_mut().unwrap();
                        s.steps.push_front(again);
                        s.wait_frames = 3;
                        return;
                    }
                    pos
                } else {
                    self.gutter_menu.as_ref().and_then(|m| m.rows.iter().find(|(label, _)| *label == sval).map(|(_, r)| r.center()))
                };
                match pos {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail(format!("{op}: nothing to click ({step}); menu: {:?}", self.gutter_menu.as_ref().map(|m| m.rows.iter().map(|(l, _)| l.clone()).collect::<Vec<_>>()))),
                }
            }
            "assert_gutter_icons" => {
                // [[line, "play" | "ok" | "error"], ...]: exactly these buttons in the active document
                let got: Vec<(u64, &str)> = self.gutter_icons(self.active).iter().map(|g| (g.line as u64 + 1, match g.icon { crate::icons::Icon::Ok => "ok", crate::icons::Icon::Error => "error", crate::icons::Icon::Play => "play", _ => "other" })).collect();
                let want: Vec<(u64, String)> = step["value"].as_array().into_iter().flatten().filter_map(|p| Some((p[0].as_u64()?, p[1].as_str()?.to_string()))).collect();
                if got.iter().map(|(l, k)| (*l, k.to_string())).collect::<Vec<_>>() != want {
                    self.fail(format!("gutter icons: expected {want:?}, got {got:?}"));
                }
            }
            "conflict_click" => {
                // a button of the Conflicts window (`ours:path`, `theirs:path`, `merge:path`) or of the bar over a file
                // with conflicts (`ours`, `theirs`, `both`, `Mark as Resolved`)
                let dialog = ctx.data(|d| d.get_temp::<Vec<(String, egui::Rect)>>(egui::Id::unique("conflicts_dialog_rects"))).unwrap_or_default();
                let bar = ctx.data(|d| d.get_temp::<Vec<(&'static str, egui::Rect)>>(egui::Id::unique("conflict_bar_rects"))).unwrap_or_default();
                let hit = if self.popup.is_open() { dialog.iter().find(|(k, _)| *k == sval).map(|(_, r)| r.center()) } else { bar.iter().find(|(k, _)| *k == sval).map(|(_, r)| r.center()) };
                match hit {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail(format!("conflict_click: no button {sval:?}; dialog {:?}, bar {:?}", dialog.iter().map(|(k, _)| k).collect::<Vec<_>>(), bar.iter().map(|(k, _)| k).collect::<Vec<_>>())),
                }
            }
            "assert_merge" => {
                // the operation that waits ("merge", "rebase", "none") and how many files are in conflict
                let state = match self.git.merge { Some(ide_core::git::MergeKind::Merge) => "merge", Some(ide_core::git::MergeKind::Rebase) => "rebase", Some(ide_core::git::MergeKind::CherryPick) => "cherry-pick", Some(ide_core::git::MergeKind::Revert) => "revert", None => "none" };
                if state != sval {
                    self.fail(format!("assert_merge: expected {sval:?}, got {state:?}"));
                }
                if let Some(n) = step["conflicted"].as_u64()
                    && self.conflicted_files().len() as u64 != n
                {
                    self.fail(format!("assert_merge: expected {n} conflicted files, got {:?}", self.conflicted_files()));
                }
            }
            "assert_debug" => {
                let status = format!("{:?}", self.debug.status).to_lowercase();
                if status != sval {
                    self.fail(format!("assert_debug: expected {sval:?}, got {status:?}"));
                }
                let frame = self.debug.stopped.as_ref().and_then(|s| s.frames.get(s.frame).cloned());
                if let Some(line) = step["line"].as_u64()
                    && frame.as_ref().map(|f| f.line as u64) != Some(line)
                {
                    self.fail(format!("assert_debug: expected line {line}, stopped at {frame:?}"));
                }
                if let Some(name) = step["function"].as_str()
                    && !frame.as_ref().is_some_and(|f| f.name.contains(name))
                {
                    self.fail(format!("assert_debug: expected the frame {name:?}, got {frame:?}"));
                }
            }
            "assert_debug_variable" => {
                let name = step["name"].as_str().unwrap_or_default();
                let found: Vec<String> = self.debug.variables.values().flatten().filter(|v| v.name == name).map(|v| v.value.clone()).collect();
                if !found.iter().any(|value| if step["contains"].as_bool().unwrap_or(false) {value.contains(&sval)}else{value==&sval}) {
                    self.fail(format!("assert_debug_variable: {name} = {sval:?} not among {found:?}"));
                }
            }
            "debug_variable_hover" => {
                if let Some(rect)=ctx.data(|data|data.get_temp::<egui::Rect>(egui::Id::unique(("debug_variable_row",sval.as_str())))) {
                    self.script.as_mut().unwrap().pending.push(Event::PointerMoved(rect.center()));
                } else {self.fail(format!("no visible debug variable {sval:?}"));}
            }
            "assert_debug_console" => {
                if !self.debug.console.iter().any(|l| l.text.contains(&sval)) {
                    let tail: Vec<_> = self.debug.console.iter().rev().take(12).map(|l| l.text.clone()).collect();
                    self.fail(format!("assert_debug_console: {sval:?} not in {tail:?}"));
                }
            }
            "assert_breakpoints" => {
                let want: Vec<usize> = step["value"].as_array().into_iter().flatten().filter_map(|v| v.as_u64().map(|l| l as usize)).collect();
                let got: Vec<usize> = self.breakpoint_lines(self.active).iter().map(|l| l + 1).collect();
                if got != want {
                    self.fail(format!("assert_breakpoints: expected {want:?}, got {got:?}"));
                }
            }
            "debug_eval" => self.debug_evaluate(&sval),
            "breakpoint_editor_set" => match self.debug.editor.as_mut() {
                Some(ed) => {
                    for (key, field) in [("condition", &mut ed.options.condition), ("hit", &mut ed.options.hit), ("log", &mut ed.options.log)] {
                        if let Some(v) = step[key].as_str() { *field = v.to_string(); }
                    }
                }
                None => self.fail("breakpoint_editor_set: the breakpoint editor is not open".into()),
            },
            "debug_click" => {
                // a button of the breakpoint editor (`done`, `remove`) or a tab of the Debug window (`disassembly`...)
                let mut rects: Vec<(String, egui::Rect)> = ctx.data(|d| d.get_temp::<Vec<(&'static str, egui::Rect)>>(egui::Id::unique("breakpoint_editor_rects"))).unwrap_or_default().into_iter().map(|(k, r)| (k.to_string(), r)).collect();
                if self.debug.editor.is_none() {
                    rects = ctx.data(|d| d.get_temp::<Vec<(String, egui::Rect)>>(egui::Id::unique("debug_tab_rects"))).unwrap_or_default();
                }
                match rects.iter().find(|(k, _)| *k == sval).map(|(_, r)| r.center()) {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail(format!("debug_click: no {sval:?} among {:?}", rects.iter().map(|(k, _)| k).collect::<Vec<_>>())),
                }
            }
            "assert_breakpoint" => {
                let line = step["line"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
                let look = self.breakpoint_marks(self.active).into_iter().find(|(l, _)| *l == line).map(|(_, k)| format!("{k:?}").to_lowercase()).unwrap_or_else(|| "none".into());
                if look != sval {
                    self.fail(format!("assert_breakpoint: line {}: {look}, expected {sval}", line + 1));
                }
                let path = self.doc().and_then(|d| d.path.clone()).unwrap_or_default();
                let o = self.debug.options.get(&(path, line)).cloned().unwrap_or_default();
                for (key, got) in [("condition", &o.condition), ("hit", &o.hit), ("log", &o.log)] {
                    if let Some(want) = step[key].as_str() && want != got { self.fail(format!("assert_breakpoint: {key} {got:?}, expected {want:?}")); }
                }
            }
            "debug_memory" => {
                self.debug.memory_input = sval.clone();
                self.request_memory(&sval);
            }
            "assert_disassembly" => {
                let min = step["min"].as_u64().unwrap_or(1) as usize;
                if self.debug.disassembly.len() < min {
                    self.fail(format!("assert_disassembly: {} instructions ({}), expected {min}", self.debug.disassembly.len(), self.debug.view_note));
                }
                if let Some(text) = step["contains"].as_str() && !self.debug.disassembly.iter().any(|i| i.text.contains(text)) {
                    self.fail(format!("assert_disassembly: no {text:?}"));
                }
            }
            "assert_memory" => {
                let rows = self.debug.memory.as_ref().map(|m| crate::ui_debug::hex_rows(m.address, &m.bytes)).unwrap_or_default();
                if !rows.iter().any(|(_, hex, text)| hex.contains(&sval) || text.contains(&sval)) {
                    self.fail(format!("assert_memory: {sval:?} not in {:?} ({})", rows.iter().take(3).collect::<Vec<_>>(), self.debug.view_note));
                }
            }
            "debug_button" | "gutter_number_click" => {
                if op == "gutter_number_click" && !step["revealed"].as_bool().unwrap_or(false) {
                    let line = step["line"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
                    if let Some(doc) = self.doc_mut() {
                        doc.ed.set_caret(doc.ed.line_start(line.min(doc.ed.line_count().saturating_sub(1))), false);
                        doc.view.scroll_to_caret = true;
                    }
                    let mut retry = step.clone();
                    retry["revealed"] = true.into();
                    let script = self.script.as_mut().unwrap();
                    script.steps.push_front(retry);
                    script.wait_frames = 4;
                    script.wait_cond = Some((serde_json::json!({"what": "after", "until": self.now + 0.4}), self.now + 2.0));
                    return;
                }
                let pos = if op == "debug_button" {
                    let rects = ctx.data(|d| d.get_temp::<Vec<(&'static str, egui::Rect)>>(egui::Id::unique("debug_button_rects"))).unwrap_or_default();
                    rects.iter().find(|(k, _)| *k == sval).map(|(_, r)| r.center())
                } else {
                    let line = step["line"].as_u64().unwrap_or(1).saturating_sub(1) as f32;
                    let scroll = self.doc().map_or(0.0, |d| d.view.scroll.y);
                    let lh = crate::editor_view::line_height_for(self.settings.font_size);
                    self.gutter_rect.map(|g| egui::pos2(g.min.x + 12.0, g.min.y + line * lh - scroll + lh * 0.5))
                };
                // `"right": true`: a right click (the breakpoint's editor)
                let button = if step["right"].as_bool().unwrap_or(false) { egui::PointerButton::Secondary } else { egui::PointerButton::Primary };
                match pos {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail(format!("{op}: nothing to click ({step})")),
                }
            }
            "lisp_click" => {
                // a row of the Lisp debugger (`restart:NAME`, `frame:N`) or of the inspector (a part's label)
                let id = if matches!(self.popup, Popup::Inspector(_)) { "inspector_rects" } else { "lisp_debugger_rects" };
                let rects = ctx.data(|d| d.get_temp::<Vec<(String, egui::Rect)>>(egui::Id::unique(id))).unwrap_or_default();
                match rects.iter().find(|(k, _)| *k == sval).map(|(_, r)| r.center()) {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail(format!("lisp_click: no {sval:?} among {:?}", rects.iter().map(|(k, _)| k).collect::<Vec<_>>())),
                }
            }
            "lisp_debugger_value" => {
                if let Some(d) = self.repl.debuggers.last_mut() { d.value = sval.clone(); }
            }
            "assert_lisp_debugger" => {
                // {"value": a piece of the condition, "level": n, "restart": a name, "frame": a piece, "local": "name = value"}; "none": no debugger
                match self.repl.debuggers.last() {
                    None if sval == "none" => {}
                    None => self.fail("assert_lisp_debugger: no debugger is open".into()),
                    Some(d) if sval == "none" => self.fail(format!("assert_lisp_debugger: a debugger is open: {}", d.condition)),
                    Some(d) => {
                        let d = d.clone();
                        if !d.condition.contains(&sval) { self.fail(format!("assert_lisp_debugger: {sval:?} not in {:?}", d.condition)); }
                        if let Some(l) = step["level"].as_u64() && d.level as u64 != l { self.fail(format!("assert_lisp_debugger: level {} instead of {l}", d.level)); }
                        if let Some(r) = step["restart"].as_str() && !d.restarts.iter().any(|(n, _)| n == r) { self.fail(format!("assert_lisp_debugger: no restart {r:?} in {:?}", d.restarts)); }
                        if let Some(f) = step["frame"].as_str() && !d.frames.iter().any(|x| x.contains(f)) { self.fail(format!("assert_lisp_debugger: no frame {f:?} in {:?}", d.frames)); }
                        if let Some(v) = step["local"].as_str() && !d.locals.iter().any(|(n, x)| format!("{n} = {x}") == v) { self.fail(format!("assert_lisp_debugger: no local {v:?} in {:?}", d.locals)); }
                    }
                }
            }
            "assert_inspector" => {
                match &self.popup {
                    Popup::Inspector(st) => {
                        let st = st.clone();
                        if !st.object.contains(&sval) { self.fail(format!("assert_inspector: {sval:?} not in {:?}", st.object)); }
                        if let Some(n) = step["parts"].as_u64() && st.parts.len() as u64 != n { self.fail(format!("assert_inspector: {} parts, expected {n}", st.parts.len())); }
                        if let Some(p) = step["part"].as_str() && !st.parts.iter().any(|(l, v)| format!("{l} {v}") == p) { self.fail(format!("assert_inspector: no part {p:?} in {:?}", st.parts)); }
                    }
                    _ => self.fail("assert_inspector: the inspector is not open".into()),
                }
            }
            "assert_coverage" => {
                // {"file": relative path, "value": "75%"} or {"lines": [[line, true|false], ...]} of the active document
                if let Some(file) = step["file"].as_str() {
                    let root = self.project_root().map(std::path::Path::to_path_buf).unwrap_or_default();
                    match self.coverage.files.iter().find(|(p, _)| p.strip_prefix(&root).is_ok_and(|r| r.to_string_lossy().replace('\\', "/") == file)) {
                        Some((_, f)) => {
                            let got = format!("{}%", (f.ratio() * 100.0).round() as u32);
                            if !sval.is_empty() && got != sval { self.fail(format!("assert_coverage: {file} is {got}, expected {sval}")); }
                        }
                        None => self.fail(format!("assert_coverage: no {file:?} among {:?}", self.coverage.files.iter().map(|(p, _)| p.display().to_string()).collect::<Vec<_>>())),
                    }
                }
                if let Some(lines) = step["lines"].as_array() {
                    let got = self.coverage_lines(self.active);
                    for l in lines {
                        let (n, ran) = (l[0].as_u64().unwrap_or(0) as usize, l[1].as_bool().unwrap_or(false));
                        if !got.contains(&(n.saturating_sub(1), ran)) { self.fail(format!("assert_coverage: line {n} {} expected; got {got:?}", if ran { "ran" } else { "did not run" })); }
                    }
                }
            }
            "git_click" => {
                // a row or button of the Git window's views (`log:subject`, `history:subject`, `stash:pop:message`,
                // `file:path`...), a tab of it (`stashes`, `history`, `compare`), or of the rebase dialog (`0:reword`, `start`)
                let id = if matches!(self.popup, Popup::Rebase(_)) { "rebase_rects" } else { "git_tab_rects" };
                let mut rects: Vec<(String, egui::Rect)> = ctx.data(|d| d.get_temp::<Vec<(String, egui::Rect)>>(egui::Id::unique(id))).unwrap_or_default();
                if id == "git_tab_rects" {
                    rects.extend(self.git_tools.rows.iter().cloned());
                }
                let right = step["right"].as_bool().unwrap_or(false);
                let button = if right { egui::PointerButton::Secondary } else { egui::PointerButton::Primary };
                match rects.iter().find(|(k, _)| *k == sval).map(|(_, r)| r.center()) {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail(format!("git_click: no {sval:?} among {:?}", rects.iter().map(|(k, _)| k).collect::<Vec<_>>())),
                }
            }
            "assert_blame" => {
                let line = step["line"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
                let ann = self.blame_annotations(self.active);
                match ann.get(line) {
                    Some((text, _)) if text.contains(&sval) => {}
                    Some((text, _)) => self.fail(format!("assert_blame: line {}: {text:?} has no {sval:?}", line + 1)),
                    None if sval == "none" => {}
                    None => self.fail(format!("assert_blame: no blame on line {} ({} lines)", line + 1, ann.len())),
                }
            }
            "assert_stashes" => {
                let n = step["count"].as_u64().unwrap_or(0) as usize;
                if self.git_tools.stashes.len() != n {
                    self.fail(format!("assert_stashes: {} stashes, expected {n}: {:?}", self.git_tools.stashes.len(), self.git_tools.stashes));
                }
            }
            "stash_set" => {
                if let Popup::Stash { message, untracked, .. } = &mut self.popup {
                    if let Some(m) = step["message"].as_str() { *message = m.to_string(); }
                    if let Some(u) = step["untracked"].as_bool() { *untracked = u; }
                } else { self.fail("stash_set: the stash dialog is not open".into()); }
            }
            "rebase_set" => {
                // {"row": n, "message": "..."}: the new message of a reworded commit
                if let Popup::Rebase(st) = &mut self.popup {
                    let n = step["row"].as_u64().unwrap_or(0) as usize;
                    if let (Some(row), Some(m)) = (st.rows.get_mut(n), step["message"].as_str()) { row.message = m.to_string(); }
                } else { self.fail("rebase_set: the rebase dialog is not open".into()); }
            }
            "git_open_rebase" => {
                // the rebase dialog from the log's commit with this subject (what its menu does)
                match self.git.log.iter().find(|c| c.subject == sval).cloned() {
                    Some(c) => self.open_rebase(&c.hash, &format!("{}  {}", c.short, c.subject)),
                    None => self.fail(format!("git_open_rebase: no commit {sval:?}")),
                }
            }
            "git_cherry_pick" | "git_revert" => {
                match self.git.log.iter().find(|c| c.subject == sval).cloned() {
                    Some(c) => if op == "git_cherry_pick" { self.git_cherry_pick(&c.hash, &c.subject) } else { self.git_revert(&c.hash, &c.subject) },
                    None => self.fail(format!("{op}: no commit {sval:?}")),
                }
            }
            "services_click" => {
                // a row of the Services window (`container:NAME`) or a button of the container shown (`action:stop`)
                match self.services.rows.iter().find(|(k, _)| *k == sval).map(|(_, r)| r.center()) {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail(format!("services_click: no {sval:?} among {:?}", self.services.rows.iter().map(|(k, _)| k).collect::<Vec<_>>())),
                }
            }
            "assert_container" => {
                let name = step["name"].as_str().unwrap_or_default();
                match self.services.containers.iter().find(|c| c.name == name) {
                    Some(c) if sval == "gone" => self.fail(format!("assert_container: {name} is still there ({})", c.state)),
                    Some(c) if c.state != sval => self.fail(format!("assert_container: {name} is {}, expected {sval}", c.state)),
                    None if sval != "gone" => self.fail(format!("assert_container: no {name} among {:?}", self.services.containers.iter().map(|c| &c.name).collect::<Vec<_>>())),
                    _ => {}
                }
            }
            "profiler_click" => {
                if (sval.starts_with("hot:") || sval.starts_with("flame:")) && !step["revealed"].as_bool().unwrap_or(false) {
                    self.profiler.reveal = Some(sval.clone());
                    let mut retry = step.clone();
                    retry["revealed"] = true.into();
                    let script = self.script.as_mut().unwrap();
                    script.steps.push_front(retry);
                    script.wait_frames = 4;
                    script.wait_cond = Some((serde_json::json!({"what": "after", "until": self.now + 0.4}), self.now + 2.0));
                    return;
                }
                // a box of the flame graph (`flame:NAME`), a row of the table (`hot:NAME`), a view (`view:hot`), `reset`;
                // `"double": true` double-clicks
                match self.profiler.rows.iter().find(|(k, _)| *k == sval).map(|(_, r)| r.center()) {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        for _ in 0..if step["double"].as_bool().unwrap_or(false) { 2 } else { 1 } {
                            s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                            s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                        }
                    }
                    None => self.fail(format!("profiler_click: no {sval:?} among {:?}", self.profiler.rows.iter().map(|(k, _)| k).take(30).collect::<Vec<_>>())),
                }
            }
            "assert_profile" => {
                // {"value": a function the profile has, "min": its least share of the samples in %, "zoom": the depth}
                match self.profiler.profile.clone() {
                    None => self.fail("assert_profile: there is no profile".into()),
                    Some(p) => {
                        let hot = ide_core::profile::hot(&p.root);
                        match hot.iter().find(|h| h.name == sval) {
                            None if !sval.is_empty() => self.fail(format!("assert_profile: no {sval:?} among {:?}", hot.iter().take(10).map(|h| &h.name).collect::<Vec<_>>())),
                            Some(h) => {
                                let share = h.total as f64 * 100.0 / p.root.total.max(1) as f64;
                                if let Some(min) = step["min"].as_f64() && share < min { self.fail(format!("assert_profile: {sval} has {share:.1}%, expected {min}% or more")); }
                            }
                            None => {}
                        }
                        if let Some(z) = step["zoom"].as_u64() && self.profiler.zoom.len() as u64 != z { self.fail(format!("assert_profile: zoomed {} deep, expected {z}", self.profiler.zoom.len())); }
                        // `"zoomed": "NAME"`: the function zoomed into
                        if let Some(name) = step["zoomed"].as_str() {
                            let at = self.profiler.zoom.iter().try_fold(&p.root, |f, i| f.children.get(*i));
                            if at.is_none_or(|f| f.name != name) { self.fail(format!("assert_profile: not zoomed into {name:?} ({:?})", at.map(|f| &f.name))); }
                        }
                    }
                }
            }
            "assert_tasks" => {
                self.refresh_tasks(true);
                let file = step["file"].as_str().unwrap_or_default();
                let expected: Vec<String> = step["value"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
                match self.tasks.files.iter().find(|f| f.rel == file) {
                    Some(f) if f.tasks == expected => {}
                    Some(f) => self.fail(format!("tasks of {file}: expected {expected:?}, got {:?}", f.tasks)),
                    None => self.fail(format!("no tasks file {file:?} among {:?}", self.tasks.files.iter().map(|f| &f.rel).collect::<Vec<_>>())),
                }
            }
            "task_click" => {
                let file = step["file"].as_str().unwrap_or_default();
                match self.tasks.rows.iter().find(|(rel, task, _)| rel == file && *task == sval).map(|(_, _, r)| r.center()) {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail(format!("task_click: no visible task {sval:?} of {file:?}")),
                }
            }
            "select_module_run" => {
                if let Some((module, def)) = self.available_module_runs().into_iter().find(|(_, def)| def.name == sval) {
                    self.run_config = crate::app_run::RunConfig::Module(module, def.name);
                } else { self.fail(format!("no module run named {sval}")); }
            }
            "assert_run_options" => {
                let options = self.available_module_runs();
                for name in step["names"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
                    if !options.iter().any(|(_, def)| def.name == name) { self.fail(format!("missing module run {name}")); }
                }
            }
            "new_file_set" => {
                let kinds = self.new_file_kinds();
                if let Popup::NewFile { input, extension, kind, .. } = &mut self.popup {
                    *input = sval.clone();
                    *extension = step["extension"].as_str().unwrap_or("").into();
                    // the kind whose extension it is
                    *kind = kinds.iter().position(|k| k.extensions.contains(extension)).unwrap_or(0);
                } else { self.fail("new_file_set: no new file dialog".into()); }
            }
            // the New File dialog: pick a kind by its title (`File` for any name), as a click on its tile does
            "new_file_kind" => {
                let kinds = self.new_file_kinds();
                let found = kinds.iter().position(|k| k.title == sval || (sval == "File" && k.extensions.is_empty()));
                match (&mut self.popup, found) {
                    (Popup::NewFile { kind, extension, .. }, Some(i)) => {
                        *kind = i;
                        *extension = kinds[i].extensions.first().cloned().unwrap_or_default();
                    }
                    (Popup::NewFile { .. }, None) => self.fail(format!("new_file_kind: no kind {sval:?}")),
                    _ => self.fail("new_file_kind: no new file dialog".into()),
                }
            }
            // the kinds the New File dialog offers, by title (the first, a file of any name, has none)
            "assert_new_file_kinds" => {
                let titles: Vec<String> = self.new_file_kinds().into_iter().map(|k| k.title).collect();
                let want: Vec<String> = step["value"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
                if titles != want {
                    self.fail(format!("assert_new_file_kinds: {titles:?}, expected {want:?}"));
                }
            }
            "assert_new_file" => {
                match &self.popup {
                    Popup::NewFile { kind, extension, .. } => {
                        let want_kind = step["kind"].as_u64().map(|k| k as usize);
                        let want_ext = step["extension"].as_str();
                        if want_kind.is_some_and(|k| k != *kind) || want_ext.is_some_and(|e| e != extension) {
                            self.fail(format!("assert_new_file: kind {kind}, extension {extension:?}"));
                        }
                    }
                    _ => self.fail("assert_new_file: no new file dialog".into()),
                }
            }
            "assert_empty_directory" => {
                let empty = path.as_ref().and_then(|p| std::fs::read_dir(p).ok()).is_some_and(|mut entries| entries.next().is_none());
                if !empty { self.fail(format!("directory is not empty: {path:?}")); }
            }
            "project_modules_set" => {
                self.project_cfg.modules=step["value"].as_array().into_iter().flatten().filter_map(|value|value.as_str().map(String::from)).collect();
                if let Some(root)=self.project_root() {
                    if let Err(error)=crate::app_env::save_config(root,&self.project_cfg) {self.fail(error.to_string());}
                    self.refresh_needed_modules();
                } else {self.fail("project_modules_set: no project".into());}
            }
            "assert_project_modules" => {
                let wanted: Vec<_> = step["names"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
                if !wanted.iter().all(|name| self.project_cfg.modules.iter().any(|id| id == name)) { self.fail(format!("project modules {:?} lack {wanted:?}", self.project_cfg.modules)); }
            }
            "assert_project_config" => {
                if let Some(root) = path.as_deref().or_else(|| self.project_root()) {
                    let config = crate::app_env::load_config(root);
                    let text = serde_json::to_string(&config).unwrap_or_default();
                    if !text.contains(&sval) { self.fail(format!("project profile lacks {sval}: {text}")); }
                } else { self.fail("no project for profile assertion".into()); }
            }
            "editor_context_open" => {
                if let Some(rect) = self.editor_rect {
                    let pos = rect.min + egui::vec2(100.0, 45.0);
                    let s = self.script.as_mut().unwrap();
                    s.pending.push(Event::PointerMoved(pos));
                    for pressed in [true, false] { s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE }); }
                } else { self.fail("no editor rectangle".into()); }
            }
            "recent_project_menu" | "recent_clone" | "confirm_accept" | "confirm_discard" => {
                let id = if op == "confirm_discard" { "confirm_discard_button" } else if op == "confirm_accept" { "confirm_accept_button" } else if op == "recent_clone" { "recent_clone_button" } else { "recent_project_button" };
                if let Some(rect) = ctx.data(|data| data.get_temp::<egui::Rect>(egui::Id::unique(id))) {
                    let pos = rect.center(); let s = self.script.as_mut().unwrap();
                    s.pending.push(Event::PointerMoved(pos));
                    for pressed in [true, false] { s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }); }
                } else { self.fail(format!("missing button {id}")); }
            }
            "editor_menu_click" => {
                let rects = ctx.data(|data| data.get_temp::<Vec<(&'static str, egui::Rect)>>(egui::Id::unique("editor_context_rects"))).unwrap_or_default();
                if let Some((_, rect)) = rects.iter().find(|(action, _)| *action == sval) {
                    let pos = rect.center();
                    let s = self.script.as_mut().unwrap();
                    s.pending.push(Event::PointerMoved(pos));
                    for pressed in [true, false] { s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }); }
                } else { self.fail(format!("editor menu lacks {sval}")); }
            }
            "assert_run_lacks" => {
                if self.run.log.iter().any(|l| l.text.contains(&sval)) {
                    self.fail(format!("assert_run_lacks: {sval:?} is in the run log"));
                }
            }
            "project_env" => self.set_project_env(if sval == "windows" { None } else { Some(sval.clone()) }),
            "ask_open_project" => {
                if let Some(p) = path {
                    self.request_open_project(&p);
                }
            }
            "clone_set" => {
                if let Popup::Clone(c) = &mut self.popup {
                    if let Some(u) = step["value"].as_str() {
                        c.url = u.to_string();
                    }
                    if let Some(d) = step["dir"].as_str() {
                        c.parent = d.to_string();
                        c.dir_touched = true;
                    }
                    if let Some(b) = step["branch"].as_str() {
                        c.branch = b.to_string();
                    }
                    if let Some(b) = step["build_in_linux"].as_bool() {
                        c.build_in_linux = b;
                    }
                    if let Some(b) = step["linux"].as_bool() {
                        c.linux = b;
                    }
                    if let Some(value) = step["distro"].as_str() { c.linux_distro = value.into(); }
                    if let Some(value) = step["linux_dir"].as_str() { c.linux_dir = value.into(); }
                    // `browse`: open the explorer of the folder in Linux, as its Browse button does
                    if step["browse"].as_bool() == Some(true) {
                        let mut explorer = crate::ui_project_browser::Explorer::new(crate::ui_project_browser::Side::Linux, crate::ui_project_browser::Purpose::Pick, c.linux_distro.clone(), c.linux_dir.clone());
                        explorer.start();
                        c.browse = Some(Box::new(explorer));
                    }
                    if let Some(v) = step["modules"].as_array() {
                        c.modules = v.iter().filter_map(|x| x.as_str().map(String::from)).collect();
                        c.show_modules = true;
                    }
                } else {
                    self.fail("clone_set: the clone dialog is not open".to_string());
                }
            }
            "expand" => {
                if let (Some(p), Some(proj)) = (path, self.project.as_mut()) {
                    proj.expanded.insert(p);
                    proj.tree_ver += 1;
                }
            }
            "find_in_files" => self.run_find_in_files(&sval, ide_core::search::TextQuery::default()),
            "key" => {
                if let Some((key, mods)) = input::parse_key_combo(&sval) {
                    let s = self.script.as_mut().unwrap();
                    s.pending.push(Event::ModifiersChanged(mods));
                    s.pending.push(Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: mods });
                    s.pending.push(Event::Key { key, physical_key: Some(key), pressed: false, repeat: false, modifiers: mods });
                    s.pending.push(Event::ModifiersChanged(egui::Modifiers::NONE));
                } else {
                    self.fail(format!("bad key combo '{sval}'"));
                }
            }
            "text" => {
                let s = self.script.as_mut().unwrap();
                for ch in sval.chars() {
                    s.pending.push(Event::Text(ch.to_string()));
                }
            }
            "paste" => {
                let s = self.script.as_mut().unwrap();
                s.pending.push(Event::Paste(sval.clone()));
            }
            "command" => self.run_command(ctx, &sval),
            "sleep" => {
                let until = now + step["value"].as_f64().unwrap_or(1.0);
                self.script.as_mut().unwrap().wait_cond = Some((serde_json::json!({"what": "after", "until": until}), until + 10.0));
            }
            "frames" => {
                self.script.as_mut().unwrap().wait_frames = step["value"].as_u64().unwrap_or(1) as u32;
            }
            "wait" => {
                let timeout = step["timeout"].as_f64().unwrap_or(60.0);
                self.script.as_mut().unwrap().wait_cond = Some((step.clone(), now + timeout));
            }
            "disk_write" | "block_save" | "unblock_save" => {
                if let Some(path) = path {
                    let result = match op.as_str() {
                        "block_save" => std::fs::remove_file(&path).and_then(|()| std::fs::create_dir(&path)),
                        "unblock_save" => std::fs::remove_dir(&path).and_then(|()| std::fs::write(&path, &sval)),
                        _ => path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, &sval)),
                    };
                    if let Err(error) = result { self.fail(format!("{op}: {}: {error}", path.display())); }
                } else { self.fail(format!("{op}: missing path")); }
            }
            "set_text" => {
                if let Some(d) = self.doc_mut() {
                    let t = sval.replace("\\n", "\n");
                    d.ed.select_all();
                    d.ed.insert_text_raw(&t);
                    d.ed.set_caret(0, false);
                }
            }
            "caret" => {
                let line = step["line"].as_u64().unwrap_or(1) as usize;
                let col = step["col"].as_u64().unwrap_or(1) as usize;
                if let Some(d) = self.doc_mut() {
                    let o = d.ed.offset_of(line.saturating_sub(1), col.saturating_sub(1));
                    d.ed.set_caret(o, false);
                    d.view.scroll_to_caret = true;
                }
                self.editor_focus = true;
            }
            "focus_editor" => self.editor_focus = true,
            // the Open Project dialog: `side` shows this computer (`local`) or Linux; `go` goes to a folder (as typed in
            // the address); `select` picks a folder of the listing by name; `open`: Ctrl+Enter
            "copy_file"=>self.start_file_copy(Path::new(step["path"].as_str().unwrap_or("")),Path::new(step["destination"].as_str().unwrap_or(""))),
            "assert_file_copy"=>{
                let error=match &self.transfer.result {Some(Ok(_))=>None,Some(Err(error))=>Some(error.clone()),None=>Some("No completed file copy".into())};
                if step["error"].as_str().is_some_and(|want|error.as_ref().is_some_and(|error|error.contains(want))) {}else if error.is_some()||step["error"].is_string() {self.fail(format!("assert_file_copy: {error:?}; expected error {:?}",step["error"]));}
            },
            "file_browser_button"=>{
                let position=ctx.data(|data|data.get_temp::<Vec<(String,egui::Rect)>>(egui::Id::unique("file_browser_buttons"))).and_then(|rows|rows.into_iter().find(|(label,_)|*label==sval)).map(|(_,rect)|rect.center());
                if let Some(pos)=position {self.script.as_mut().unwrap().steps.push_front(serde_json::json!({"op":"click","x":pos.x,"y":pos.y}));}else{self.fail(format!("File browser button not found: {sval}"));}
            },
            "project_browser" => {
                let mut missing = None;
                if let Popup::ProjectBrowser(browser) = &mut self.popup {
                    match step["side"].as_str() {
                        Some("linux") => browser.switch(crate::ui_project_browser::Side::Linux),
                        Some(_) => browser.switch(crate::ui_project_browser::Side::Local),
                        None => {}
                    }
                    let ex = browser.shown_mut();
                    if let Some(path) = step["go"].as_str() {
                        ex.navigate(path.to_string());
                    }
                    if let Some(name) = step["select"].as_str() {
                        let found = ex.items().iter().find(|i| i.name == name && (i.is_dir||ex.purpose==crate::ui_project_browser::Purpose::Files)).map(|i| i.path.clone());
                        if found.is_none() {
                            missing = Some(format!("project_browser: no folder {name:?} listed"));
                        }
                        ex.select(found);
                    }
                } else {
                    missing = Some("project_browser: the Open Project dialog is not open".into());
                }
                if let Some(error) = missing {
                    self.fail(error);
                }
            }
            // what the Open Project dialog shows: `side`, the folder (`current` ends with it), and names listed
            // (`contains`), with `projects` among them marked as projects
            "assert_project_browser" => {
                let Popup::ProjectBrowser(browser) = &self.popup else {
                    self.fail("assert_project_browser: the Open Project dialog is not open".into());
                    return;
                };
                let ex = browser.shown();
                let side = if browser.side == crate::ui_project_browser::Side::Linux { "linux" } else { "local" };
                let mut errors = vec![];
                if let Some(want) = step["side"].as_str() && want != side {
                    errors.push(format!("side {side}, expected {want}"));
                }
                let current = ex.current_path().map(|p| p.display().to_string().replace('\\', "/")).unwrap_or_default();
                if let Some(want) = step["current"].as_str() && !current.ends_with(&want.replace('\\', "/")) {
                    errors.push(format!("folder {current}, expected one ending with {want}"));
                }
                for name in step["contains"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
                    if !ex.items().iter().any(|i| i.name == name) {
                        errors.push(format!("{name} is not listed"));
                    }
                }
                for name in step["projects"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
                    if !ex.items().iter().any(|i| i.name == name && i.project) {
                        errors.push(format!("{name} is not marked as a project"));
                    }
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_project_browser: {}", errors.join("; ")));
                }
            }
            "double_click" => {
                let s = self.script.as_mut().unwrap();
                let click = serde_json::json!({"op": "click", "x": step["x"], "y": step["y"]});
                // A gesture starts after the previous click chain expires. Send
                // its presses on separate frames, as native input does.
                s.steps.push_front(click.clone());
                s.steps.push_front(click);
                s.steps.push_front(serde_json::json!({"op": "sleep", "value": 0.35}));
            }
            "click" => {
                let (x,y)=if let Some(line)=step["line"].as_u64() {
                    let (Some(rect),Some(doc))=(self.editor_rect,self.doc())else{self.fail("click: no editor on screen".into());return};
                    let line=line.saturating_sub(1) as usize;let col=step["col"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
                    let rows=crate::folding::rows(doc.ed.line_count(),&crate::folding::regions(&doc.ed),&doc.folds);let row=rows.row_of_line(line);
                    let width=ctx.fonts_mut(|fonts|fonts.glyph_width(&egui::FontId::monospace(self.settings.font_size),'M')).max(1.0);
                    let display=crate::editor_view::display_col(doc.ed.line_text(line),col);
                    let height=crate::editor_view::line_height_for(self.settings.font_size);
                    (rect.min.x+6.0+(display as f32+0.1)*width-doc.view.scroll.x,rect.min.y+(row as f32+0.5)*height-doc.view.scroll.y)
                }else{(step["x"].as_f64().unwrap_or(0.0) as f32,step["y"].as_f64().unwrap_or(0.0) as f32)};
                let s = self.script.as_mut().unwrap();
                let pos = Pos2::new(x, y);
                s.pending.push(Event::PointerMoved(pos));
                s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
            }
            // Split gestures across frames for controls that react while the button is held (sliders, drags).
            "pointer" => {
                let pos = Pos2::new(step["x"].as_f64().unwrap_or(0.0) as f32, step["y"].as_f64().unwrap_or(0.0) as f32);
                let pending = &mut self.script.as_mut().unwrap().pending;
                pending.push(Event::PointerMoved(pos));
                if let Some(pressed) = match step["action"].as_str() { Some("down") => Some(true), Some("up") => Some(false), _ => None } {
                    pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
                }
            }
            // the mouse on a row of the console log last drawn: `line` is the text of the row as shown, `col` a character
            // column or "end"; `action`: down, move, up, or click (with `count`)
            "log_mouse" => {
                let Some(g) = ctx.data(|d| d.get_temp::<crate::ui_panels::LogGeometry>(egui::Id::unique(crate::ui_panels::LOG_GEOMETRY_ID))) else {
                    self.fail("log_mouse: no console log has been drawn".to_string());
                    return;
                };
                let want = match step["line"].as_str().unwrap_or("") {
                    // the first row may be cut off at the top: the one below it is whole
                    "@first" => g.rows.get(1).or(g.rows.first()).cloned().unwrap_or_default(),
                    "@last" => g.rows.last().cloned().unwrap_or_default(),
                    other => other.to_string(),
                };
                let want = want.as_str();
                let Some(row) = g.rows.iter().position(|r| r == want) else {
                    self.fail(format!("log_mouse: no row {want:?} on screen; rows: {:?}", g.rows));
                    return;
                };
                let len = g.rows[row].chars().count();
                let col = match &step["col"] {
                    serde_json::Value::String(s) if s == "end" => len,
                    v => v.as_u64().unwrap_or(0) as usize,
                };
                // the row's text starts 14 points in; a column boundary is where the pointer goes
                let mut pos = Pos2::new(g.left + 14.0 + col as f32 * g.char_w, g.top + (row as f32 + 0.5) * g.row_h);
                // `y`: above the top or below the bottom of the log by `px` points (dragging there scrolls)
                let px = step["px"].as_f64().unwrap_or(60.0) as f32;
                match step["y"].as_str() {
                    Some("above") => pos.y = g.top - px,
                    Some("below") => pos.y = g.top + g.view_h + px,
                    _ => {}
                }
                let button = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
                let s = self.script.as_mut().unwrap();
                s.pending.push(Event::PointerMoved(pos));
                match step["action"].as_str().unwrap_or("click") {
                    "down" => s.pending.push(button(true)),
                    "up" => s.pending.push(button(false)),
                    "move" => {}
                    _ => {
                        for _ in 0..step["count"].as_u64().unwrap_or(1) {
                            s.pending.push(button(true));
                            s.pending.push(button(false));
                        }
                    }
                }
            }
            "copy" => {
                let s = self.script.as_mut().unwrap();
                s.pending.push(Event::Copy);
            }
            // the mouse wheel over (x, y): `dy` points, negative scrolls down
            "wheel" => {
                let pos = Pos2::new(step["x"].as_f64().unwrap_or(0.0) as f32, step["y"].as_f64().unwrap_or(0.0) as f32);
                let s = self.script.as_mut().unwrap();
                s.pending.push(Event::PointerMoved(pos));
                // Let the new hovered scroll area be hit-tested before delivering the wheel.
                // Native input moves the pointer before scrolling; one synthetic frame can lose the first wheel.
                if !step["hovered"].as_bool().unwrap_or(false) {
                    let mut next = step.clone(); next["hovered"] = true.into();
                    s.steps.push_front(next); s.wait_frames = 2;
                    return;
                }
                s.pending.push(Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::Vec2::new(0.0, step["dy"].as_f64().unwrap_or(0.0) as f32), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::NONE });
                // egui eases wheel input by elapsed time, not frame count. Fast builds can run
                // dozens of scripted frames before that motion settles.
                s.wait_cond = Some((serde_json::json!({"what":"after", "until":now + 0.4}), now + 10.0));
            }
            // the mouse left the window (with a button down it keeps its capture, but egui forgets where it is)
            "pointer_gone" => {
                let s = self.script.as_mut().unwrap();
                s.pending.push(Event::PointerGone);
            }
            // fill the terminal log with `value` numbered lines, to have something to scroll
            "term_fill" => {
                self.terminal_start_dir();
                for i in 1..=step["value"].as_u64().unwrap_or(100) {
                    self.term.log.push(LogLine { kind: LogKind::Output, text: format!("line {i}\n") });
                }
                self.bottom_tool = Some(BottomTool::Terminal);
            }
            // a program of that name is not running any more (Windows `tasklist`)
            "assert_process_gone" => {
                let out = std::process::Command::new("tasklist").args(["/FI", &format!("IMAGENAME eq {sval}"), "/NH"]).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
                if out.to_lowercase().contains(&sval.to_lowercase()) {
                    self.fail(format!("assert_process_gone: {sval} is still running: {}", out.trim()));
                }
            }
            // fill in the New Project dialog: `name`, `parent`, `modules` (ids to tick) and `template` (`module/Name`)
            "new_project_set" => {
                if let Popup::NewProject { parent, name, modules, template, location, .. } = &mut self.popup {
                    if let Some(value) = step["linux"].as_bool() { location.linux = value; }
                    if let Some(value) = step["distro"].as_str() { location.distro = value.into(); }
                    if let Some(value) = step["linux_dir"].as_str() { location.parent = value.into(); }
                    if let Some(v) = step["parent"].as_str() {
                        *parent = v.to_string();
                    }
                    if let Some(v) = step["name"].as_str() {
                        *name = v.to_string();
                    }
                    if let Some(v) = step["modules"].as_array() {
                        *modules = v.iter().filter_map(|x| x.as_str().map(String::from)).collect();
                    }
                    if let Some(v) = step["template"].as_str() {
                        *template = v.to_string();
                    }
                } else {
                    self.fail("new_project_set: the New Project dialog is not open".to_string());
                }
            }
            "new_project_clear_modules" => {
                if let Some(rect) = ctx.data(|data| data.get_temp::<egui::Rect>(egui::Id::unique("new_project_clear_modules"))) {
                    let pos = rect.center();
                    self.script.as_mut().unwrap().steps.push_front(serde_json::json!({"op": "click", "x": pos.x, "y": pos.y}));
                } else {
                    self.fail("New Project module reset button is not visible".into());
                }
            }
            "assert_project_creation_error" => {
                let error = match &self.popup { Popup::NewProject { location, .. } => location.error.as_deref(), _ => None };
                if !error.is_some_and(|error| error.contains(&sval)) { self.fail(format!("expected project creation error containing {sval:?}, got {error:?}")); }
            }
            "assert_clone_error" => {
                let error = match &self.popup { Popup::Clone(state) => state.error.as_deref(), _ => None };
                if !error.is_some_and(|error| error.contains(&sval)) { self.fail(format!("expected clone error containing {sval:?}, got {error:?}")); }
            }
            // the completion setup of the AI page of the settings: install, run, stop, remove
            "ai_install" => self.ai_install(&sval),
            "ai_server_start" => self.ai_server_start(&sval),
            "ai_server_stop" => self.ai_server_stop(),
            "ai_setup_remove" => self.ai_setup_remove(&sval),
            // the chat panel: ask, forget
            "chat_ask" => {
                self.chat.input = sval.clone();
                self.chat_send(ctx);
            }
            "chat_clear" => self.chat_clear(),
            "module_install" => self.module_install(&sval),
            "module_remove" => self.module_remove(&sval),
            "module_enable" => self.module_set_enabled(&sval, step["on"].as_bool().unwrap_or(true)),
            "modules_tab" => self.open_modules_tab(),
            // the language of the active document: its id (`lisp` for Lisp)
            "assert_language" => {
                let got = self.active_language_id().unwrap_or_else(|| "lisp".to_string());
                if got != sval {
                    self.fail(format!("assert_language: expected {sval}, got {got}"));
                }
            }
            // `installed`, `enabled` and `needed` list module ids (any order); `tab`: the Modules tab is open
            "assert_modules" => {
                let ids = |key: &str| -> Option<Vec<String>> { step[key].as_array().map(|a| { let mut v: Vec<String> = a.iter().filter_map(|x| x.as_str().map(String::from)).collect(); v.sort(); v }) };
                let mut errors = vec![];
                let mut got_installed: Vec<String> = self.mods.installed.iter().map(|m| m.manifest.id.clone()).collect();
                got_installed.sort();
                let mut got_enabled: Vec<String> = self.mods.installed.iter().filter(|m| m.enabled).map(|m| m.manifest.id.clone()).collect();
                got_enabled.sort();
                let mut got_needed = self.needed_modules.clone();
                got_needed.sort();
                for (key, got) in [("installed", got_installed), ("enabled", got_enabled), ("needed", got_needed)] {
                    if let Some(want) = ids(key)
                        && want != got
                    {
                        errors.push(format!("{key}: expected {want:?}, got {got:?}"));
                    }
                }
                if let Some(b) = step["lisp"].as_bool()
                    && b != self.lisp_enabled()
                {
                    errors.push(format!("lisp: expected {b}, got {}", self.lisp_enabled()));
                }
                if let Some(b) = step["tab"].as_bool() {
                    let open = self.docs.iter().any(|d| d.page == Some(crate::doc::Page::Modules));
                    if open != b {
                        errors.push(format!("tab: expected {b}, got {open}"));
                    }
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_modules: {}", errors.join("; ")));
                }
            }
            "assert_log" => {
                let Some(g) = ctx.data(|d| d.get_temp::<crate::ui_panels::LogGeometry>(egui::Id::unique(crate::ui_panels::LOG_GEOMETRY_ID))) else {
                    self.fail("assert_log: no console log has been drawn".to_string());
                    return;
                };
                let up = g.max_offset - g.offset_y;
                let mut errors = vec![];
                if let Some(b) = step["at_bottom"].as_bool()
                    && b != (up < 2.0)
                {
                    errors.push(format!("at_bottom expected {b}: scrolled {up:.0} points up from the bottom"));
                }
                if let Some(n) = step["scrolled_up_at_least"].as_f64()
                    && (up as f64) < n
                {
                    errors.push(format!("expected to be scrolled up by at least {n}, got {up:.0}"));
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_log: {}", errors.join("; ")));
                }
            }
            "assert_copied" => {
                // `value`: the whole text; or `starts` / `ends` / `contains` for the parts that do not depend on the machine
                let got = ctx.data(|d| d.get_temp::<String>(egui::Id::unique(crate::ui_panels::LAST_COPIED_ID))).unwrap_or_default();
                let mut errors = vec![];
                if step["value"].is_string() && got != sval {
                    errors.push(format!("expected {sval:?}"));
                }
                if let Some(t) = step["starts"].as_str()
                    && !got.starts_with(t)
                {
                    errors.push(format!("expected it to start with {t:?}"));
                }
                if let Some(t) = step["ends"].as_str()
                    && !got.ends_with(t)
                {
                    errors.push(format!("expected it to end with {t:?}"));
                }
                if let Some(t) = step["contains"].as_str()
                    && !got.contains(t)
                {
                    errors.push(format!("expected it to contain {t:?}"));
                }
                if let Some(n) = step["min_lines"].as_u64()
                    && (got.lines().count() as u64) < n
                {
                    errors.push(format!("expected at least {n} lines, got {}", got.lines().count()));
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_copied: {}; got {got:?}", errors.join("; ")));
                }
            }
            "screenshot" => {
                let slot: ShotSlot = Arc::new(Mutex::new(None));
                let s2 = slot.clone();
                ctx.request_screenshot(move |img| {
                    *s2.lock().unwrap() = Some(img);
                });
                if let Some(p) = path {
                    self.script.as_mut().unwrap().shot = Some((p, slot));
                }
            }
            "mods" => {
                let m = match sval.as_str() {
                    "Shift" => egui::Modifiers::SHIFT,
                    _ => egui::Modifiers::NONE,
                };
                self.script.as_mut().unwrap().pending.push(Event::ModifiersChanged(m));
            }
            "assert_find" => {
                let want = step["matches"].as_u64().unwrap_or(0) as usize;
                self.refresh_find();
                if self.find.matches.len() != want {
                    self.fail(format!("assert_find: expected {want} matches, got {}", self.find.matches.len()));
                }
            }
            "assert_clone_url" => match &self.popup {
                Popup::Clone(c) if c.url == sval => {}
                Popup::Clone(c) => self.fail(format!("assert_clone_url: expected {sval:?}, got {:?}", c.url)),
                _ => self.fail("assert_clone_url: the clone dialog is not open".to_string()),
            },
            "assert_graph" => {
                let lanes = self.git.graph.iter().map(|g| g.width).max().unwrap_or(0);
                let want_lanes = step["min_lanes"].as_u64().unwrap_or(1) as usize;
                let want_commits = step["min_commits"].as_u64().unwrap_or(1) as usize;
                if lanes < want_lanes || self.git.graph.len() < want_commits {
                    self.fail(format!("assert_graph: {} commits in {lanes} lanes, wanted at least {want_commits} in {want_lanes}", self.git.graph.len()));
                }
            }
            "assert_hint" => {
                let ok = self.hint.as_ref().is_some_and(|h| h.0.contains(&sval));
                if !ok {
                    self.fail(format!("assert_hint: {sval:?} not shown (hint={:?})", self.hint));
                }
            }
            "log" => println!("[script] {sval}"),
            "assert_text" => {
                let want = sval.replace("\\n", "\n");
                let got = self.doc().map(|d| d.ed.text().to_string()).unwrap_or_default();
                if got != want {
                    self.fail(format!("assert_text: expected {want:?}, got {got:?}"));
                }
            }
            "assert_error_contains" => {
                if !self.error_details.as_deref().unwrap_or_default().contains(&sval) { self.fail(format!("full error does not contain {sval:?}")); }
            }
            "assert_text_contains" => {
                let got = self.doc().map(|d| d.ed.text().to_string()).unwrap_or_default();
                if !got.contains(&sval.replace("\\n", "\n")) {
                    self.fail(format!("assert_text_contains: {sval:?} not in {got:?}"));
                }
            }
            "assert_caret" => {
                let (l, c) = self.doc().map(|d| d.ed.line_col(d.ed.caret())).unwrap_or((0, 0));
                let (wl, wc) = (step["line"].as_u64().unwrap_or(1) as usize, step["col"].as_u64().unwrap_or(1) as usize);
                if (l + 1, c + 1) != (wl, wc) {
                    self.fail(format!("assert_caret: expected {wl}:{wc}, got {}:{}", l + 1, c + 1));
                }
            }
            "assert_selection" => {
                let got = self.doc().map(|d| d.ed.selected_text().to_string()).unwrap_or_default();
                if got != sval {
                    self.fail(format!("assert_selection: expected {sval:?}, got {got:?}"));
                }
            }
            "assert_repl_contains" => {
                let ok = self.repl.log.iter().any(|l| l.text.contains(&sval));
                if !ok {
                    let tail: Vec<String> = self.repl.log.iter().rev().take(8).map(|l| l.text.clone()).collect();
                    self.fail(format!("assert_repl_contains: {sval:?} not found; tail: {tail:?}"));
                }
            }
            "assert_run_contains" => {
                if !self.run.log.iter().any(|l| l.text.contains(&sval)) {
                    let tail: Vec<String> = self.run.log.iter().rev().take(8).map(|l| l.text.clone()).collect();
                    self.fail(format!("assert_run_contains: {sval:?} not found; tail: {tail:?}"));
                }
            }
            "assert_popup" => {
                let name = match &self.popup {
                    Popup::None => "none",
                    Popup::Palette(_) => "palette",
                    Popup::GotoLine { .. } => "goto_line",
                    Popup::Rename { .. } => "rename",
                    Popup::NewFile { .. } => "new_file",
                    Popup::NewProject { .. } => "new_project",
                    Popup::FindInFiles { .. } => "find_in_files",
                    Popup::Settings { .. } => "settings",
                    Popup::Clone(_) => "clone",
                    Popup::ProjectBrowser(_) => "project_browser",
                    Popup::LocalView(_) => "local_view",
                    Popup::About => "about",
                    Popup::OpenProject { .. } => "open_project",
                    Popup::Info { .. } => "info",
                    Popup::Confirm { .. } => "confirm",
                    Popup::RenameFile { .. } => "rename_file",
                    Popup::Scenarios(_) => "scenarios",
                    Popup::Conflicts => "conflicts",
                    Popup::Inspector(_) => "inspector",
                    Popup::Rebase(_) => "rebase",
                    Popup::Stash { .. } => "stash",
                    Popup::NewBranch { .. } => "new_branch",
                    Popup::LocalCommit { .. } => "local_commit",
                };
                if name != sval {
                    self.fail(format!("assert_popup: expected {sval}, got {name}"));
                }
            }
            "assert_completion" => {
                let has = self.completion.items.iter().any(|c| c.text == sval);
                if !(self.completion.active && has) {
                    let names: Vec<_> = self.completion.items.iter().take(8).map(|c| c.text.clone()).collect();
                    let idx = self.project.as_ref().map_or(0, |p| p.index.symbol_count());
                    self.fail(format!("assert_completion: {sval:?} not offered (active={}, prefix={:?}, index_symbols={idx}, items={names:?})", self.completion.active, self.completion.prefix));
                }
            }
            "assert_no_completion" => {
                if self.completion.active {
                    self.fail("assert_no_completion: popup is active".into());
                }
            }
            "assert_sql_tables" => {
                let have: Vec<String> = self.sql.schema.as_ref().map(|s| s.table_names().into_iter().map(String::from).collect()).unwrap_or_default();
                let want: Vec<String> = step["value"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
                if have != want {
                    self.fail(format!("assert_sql_tables: {have:?}, expected {want:?}"));
                }
            }
            // the columns of the set the Results tab shows
            "assert_result_columns" => {
                let want: Vec<String> = step["value"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect();
                match self.docs.iter().find(|d| d.page == Some(crate::doc::Page::Results)).and_then(|d| d.results.as_ref()).and_then(|v| v.sets.get(v.active)).map(|s| s.columns.clone()) {
                    Some(have) if have == want => {}
                    Some(have) => self.fail(format!("assert_result_columns: {have:?}, expected {want:?}")),
                    None => self.fail("assert_result_columns: the Results tab shows nothing".into()),
                }
            }
            // one cell of the set the Results tab shows, by row and column
            "assert_result_cell" => {
                let row = step["row"].as_u64().unwrap_or(0) as usize;
                let col = step["col"].as_u64().unwrap_or(0) as usize;
                let cell = self.docs.iter().find(|d| d.page == Some(crate::doc::Page::Results)).and_then(|d| d.results.as_ref()).and_then(|v| v.sets.get(v.active)).and_then(|s| s.rows.get(row)).and_then(|r| r.get(col)).map(|v| v.render());
                if cell.as_deref() != Some(sval.as_str()) {
                    self.fail(format!("assert_result_cell: [{row}][{col}] is {cell:?}, expected {sval:?}"));
                }
            }
            // click a button of the Results tab by its label ("Save", "Add Row", ...)
            "results_button" => {
                let pos = ctx.data(|d| d.get_temp::<Vec<(String, egui::Rect)>>(egui::Id::unique("results_button_rects")))
                    .and_then(|buttons| buttons.into_iter().find(|(label, _)| label.as_str() == sval.as_str()).map(|(_, rect)| rect.center()));
                match pos {
                    Some(pos) => self.script.as_mut().unwrap().steps.push_front(serde_json::json!({"op": "click", "x": pos.x, "y": pos.y})),
                    None => self.fail(format!("results_button: {sval:?} not found")),
                }
            }
            // open a table of the Database window as a grid (what a click on its row does)
            "sql_table_open" => {
                self.sql_show_table(&sval);
            }
            // how many changes of the editable grid wait for the save
            "sql_assert_pending" => {
                let want = step["value"].as_u64().unwrap_or(0) as usize;
                let have = self.docs.iter().find(|d| d.page == Some(crate::doc::Page::Results)).and_then(|d| d.results.as_ref()).map(|v| v.pending()).unwrap_or(usize::MAX);
                if have != want {
                    self.fail(format!("sql_assert_pending: {have} pending, expected {want}"));
                }
            }
            // click (or double-click) a cell of the editable grid, by row and visible column
            "results_cell" | "results_cell_double" => {
                let row = step["row"].as_u64().unwrap_or(0) as usize;
                let col = step["col"].as_u64().unwrap_or(0) as usize;
                let double = op == "results_cell_double";
                let pos = ctx.data(|d| d.get_temp::<Vec<((usize, usize), egui::Rect)>>(egui::Id::unique("results_cell_rects")))
                    .and_then(|cells| cells.into_iter().find(|((r, c), _)| *r == row && *c == col).map(|(_, rect)| rect.center()));
                match pos {
                    Some(pos) if double => self.script.as_mut().unwrap().steps.push_front(serde_json::json!({"op": "double_click", "x": pos.x, "y": pos.y})),
                    Some(pos) => self.script.as_mut().unwrap().steps.push_front(serde_json::json!({"op": "click", "x": pos.x, "y": pos.y})),
                    None => self.fail(format!("results_cell: [{row}][{col}] not on screen")),
                }
            }
            "assert_tabs" => {
                let n = step["value"].as_u64().unwrap_or(0) as usize;
                if self.docs.len() != n {
                    self.fail(format!("assert_tabs: expected {n}, got {}", self.docs.len()));
                }
            }
            "assert_active_file" => {
                let got = self.doc().map(|d| d.name()).unwrap_or_default();
                if got != sval {
                    self.fail(format!("assert_active_file: expected {sval}, got {got}"));
                }
            }
            "assert_modified" => {
                let want = step["value"].as_bool().unwrap_or(true);
                let got = self.doc().is_some_and(|d| d.ed.is_modified());
                if got != want {
                    self.fail(format!("assert_modified: expected {want}, got {got}"));
                }
            }
            "assert_eol" => {
                // value: LF or CRLF, what the status bar says; "file": true looks at the bytes on disk instead
                let got = if step["file"].as_bool().unwrap_or(false) {
                    let bytes = path.as_ref().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
                    let crlf = bytes.windows(2).filter(|w| w == b"\r\n").count();
                    let lf = bytes.iter().filter(|&&b| b == b'\n').count();
                    match (crlf, lf) {
                        (0, _) => "LF".to_string(),
                        (c, l) if c == l => "CRLF".to_string(),
                        _ => "mixed".to_string(),
                    }
                } else {
                    self.doc().map(|d| d.ed.line_ending.label().to_string()).unwrap_or_default()
                };
                if got != sval {
                    self.fail(format!("assert_eol: expected {sval}, got {got}"));
                }
            }
            "assert_env" => {
                let got = match self.wsl_target() {
                    Some(t) => format!("linux:{}", t.distro),
                    None => "windows".to_string(),
                };
                if !sval.is_empty() && got != sval {
                    self.fail(format!("assert_env: expected {sval}, got {got}"));
                }
                if let Some(b) = step["banner"].as_bool()
                    && b != self.env_banner
                {
                    self.fail(format!("assert_env: banner expected {b}, got {}", self.env_banner));
                }
                if let Some(b) = step["tools_banner"].as_bool()
                    && b != self.tools_banner_visible()
                {
                    self.fail(format!("assert_env: tools banner expected {b}, got {} (missing: {:?})", self.tools_banner_visible(), self.missing_build_tools()));
                }
                if let Some(rc) = step["run_config"].as_str() {
                    let label = self.run_config_label();
                    if label != rc {
                        self.fail(format!("assert_env: run configuration expected {rc:?}, got {label:?}"));
                    }
                }
            }
            // the "Install developer tools" button of the banner
            "banner_install_tools" => match self.missing_build_tools() {
                Some((d, missing)) if self.tools_banner_visible() => self.install_build_tools_here(&d, &missing),
                other => self.fail(format!("banner_install_tools: no banner ({other:?})")),
            },
            "assert_make_problem" => {
                let file = step["file"].as_str().unwrap_or("").replace('/', "\\");
                let line = step["line"].as_u64().unwrap_or(1) as usize;
                let found = self.compiler_problems.iter().any(|p| {
                    p.source == "make"
                        && p.path.as_ref().is_some_and(|f| f.to_string_lossy().replace('/', "\\").ends_with(&file) && f.exists())
                        && p.path.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).is_some_and(|t| t[..p.start.min(t.len())].matches('\n').count() + 1 == line)
                });
                if !found {
                    let rows: Vec<String> = self.compiler_problems.iter().map(|p| format!("{:?} @{} {}", p.path, p.start, p.message)).collect();
                    self.fail(format!("assert_make_problem: no make problem in {file} line {line}; have {rows:?}"));
                }
            }
            "assert_max_problems" => {
                let max = step["value"].as_u64().unwrap_or(0) as usize;
                let all = self.all_problems();
                if all.len() > max {
                    let rows: Vec<String> = all.iter().map(|p| format!("{:?}: {}", p.path, p.message)).collect();
                    self.fail(format!("assert_max_problems: expected <= {max}, got {rows:?}"));
                }
            }
            // a problem in the list whose text contains `value`; with `line`, on that 1-based line of the active file
            "assert_problem" => {
                let line = step["line"].as_u64().map(|l| l as usize);
                let found = self.all_problems().iter().any(|p| {
                    p.message.contains(&sval)
                        && line.is_none_or(|l| {
                            self.docs.iter().find(|d| d.path == p.path && d.diff.is_none()).is_some_and(|d| d.ed.line_col(p.start).0 + 1 == l)
                        })
                });
                if !found {
                    let rows: Vec<String> = self.all_problems().iter().map(|p| format!("{:?}@{}: {}", p.path.as_ref().and_then(|f| f.file_name()), p.start, p.message)).collect();
                    self.fail(format!("assert_problem: {sval:?} (line {line:?}) not among {rows:?}"));
                }
            }
            "assert_problems" => {
                let min = step["min"].as_u64().unwrap_or(1) as usize;
                let n = self.all_problems().len();
                if n < min {
                    self.fail(format!("assert_problems: expected >= {min}, got {n}"));
                }
            }
            "assert_file_contains" => {
                let got = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
                if !got.contains(&sval) {
                    self.fail(format!("assert_file_contains: {sval:?} not in {:?}", path));
                }
            }
            "assert_bottom" => {
                let name = match self.bottom_tool {
                    Some(BottomTool::Repl) => "repl",
                    Some(BottomTool::Run) => "run",
                    Some(BottomTool::Problems) => "problems",
                    Some(BottomTool::Find) => "find",
                    Some(BottomTool::Git) => "git",
                    Some(BottomTool::Terminal) => "terminal",
                    Some(BottomTool::Debug) => "debug",
                    Some(BottomTool::Coverage) => "coverage",
                    Some(BottomTool::Services) => "services",
                    Some(BottomTool::Profiler) => "profiler",
                    Some(BottomTool::Chat) => "chat",
                    None => "none",
                };
                if name != sval {
                    self.fail(format!("assert_bottom: expected {sval}, got {name}"));
                }
            }
            "assert_left" => {
                let name = match self.left_tool {
                    Some(LeftTool::Project) => "project",
                    Some(LeftTool::Structure) => "structure",
                    Some(LeftTool::Commit) => "commit",
                    Some(LeftTool::Tasks) => "tasks",
                    Some(LeftTool::Database) => "database",
                    None => "none",
                };
                if name != sval {
                    self.fail(format!("assert_left: expected {sval}, got {name}"));
                }
            }
            "assert_find_results" => {
                let min = step["min"].as_u64().unwrap_or(1) as usize;
                if self.find_results.hits.len() < min {
                    self.fail(format!("assert_find_results: expected >= {min}, got {}", self.find_results.hits.len()));
                }
                if let Some(t) = step["title_contains"].as_str()
                    && !self.find_results.title.contains(t)
                {
                    self.fail(format!("assert_find_results: {t:?} not in the title {:?}", self.find_results.title));
                }
            }
            "assert_git_changes" => {
                let want = step["value"].as_u64().unwrap_or(0) as usize;
                if self.git.changes.len() != want {
                    let names: Vec<_> = self.git.changes.iter().map(|c| c.path.clone()).collect();
                    self.fail(format!("assert_git_changes: expected {want}, got {names:?}"));
                }
            }
            "compare_snapshot" => self.local_set_base(ide_core::localvcs::Base::Local(step["value"].as_u64().unwrap_or(1))),
            "assert_base" => {
                let want_local = sval == "local";
                if self.base_is_local() != want_local {
                    let l = self.base_label();
                    self.fail(format!("assert_base: expected {sval}, got {l}"));
                }
            }
            "assert_local_commits" => {
                let want = step["value"].as_u64().unwrap_or(0) as usize;
                let n = self.git.local.as_ref().map_or(0, |l| l.commits().len());
                if n != want {
                    self.fail(format!("assert_local_commits: expected {want}, got {n}"));
                }
            }
            "assert_ignored" => {
                let want = step["ignored"].as_bool().unwrap_or(true);
                let is_dir = step["dir"].as_bool().unwrap_or(false);
                let got = match self.project.as_mut() {
                    Some(p) => {
                        let abs = p.root.join(&sval);
                        p.ignore.is_ignored(&abs, is_dir)
                    }
                    None => false,
                };
                if got != want {
                    self.fail(format!("assert_ignored: {sval} expected ignored={want}, got {got}"));
                }
            }
            "assert_project_file" => {
                let want = step["present"].as_bool().unwrap_or(true);
                let got = self.project.as_ref().is_some_and(|p| p.files_rel.contains(&sval));
                if got != want {
                    self.fail(format!("assert_project_file: {sval} expected present={want}, got {got}"));
                }
            }
            "assert_branch" => {
                let got = self.git.branch.clone().unwrap_or_default();
                if got != sval {
                    self.fail(format!("assert_branch: expected {sval:?}, got {got:?}"));
                }
            }
            "assert_git_log" => {
                if !self.git.log.iter().any(|c| c.subject.contains(&sval)) {
                    let all: Vec<_> = self.git.log.iter().map(|c| c.subject.clone()).collect();
                    self.fail(format!("assert_git_log: {sval:?} not in {all:?}"));
                }
            }
            "assert_marks" => {
                let min = step["min"].as_u64().unwrap_or(1) as usize;
                let n = self.docs.get_mut(self.active).map_or(0, |d| App::git_marks(d).len());
                if let Some(exact) = step["exact"].as_u64() {
                    if n != exact as usize {
                        self.fail(format!("assert_marks: expected exactly {exact} gutter marks, got {n}"));
                    }
                } else if n < min {
                    self.fail(format!("assert_marks: expected >= {min} gutter marks, got {n}"));
                }
            }
            "assert_folded" => {
                let want = step["value"].as_u64().unwrap_or(0) as usize;
                let n = self.doc().map_or(0, |d| d.folds.len());
                if n != want {
                    self.fail(format!("assert_folded: expected {want}, got {n}"));
                }
            }
            "assert_term_contains" => {
                if !self.term.log.iter().any(|l| l.text.contains(&sval)) {
                    let tail: Vec<String> = self.term.log.iter().rev().take(6).map(|l| l.text.clone()).collect();
                    self.fail(format!("assert_term_contains: {sval:?} not found; tail: {tail:?}"));
                }
            }
            // the text now in the terminal's command line
            "assert_term_input" => {
                if self.term.input != sval {
                    self.fail(format!("assert_term_input: expected {sval:?}, got {:?}", self.term.input));
                }
            }
            // the newest command of the terminal history
            "assert_term_history" => {
                if self.term.history.last() != Some(sval.as_str()) {
                    self.fail(format!("assert_term_history: expected {sval:?}, got {:?}", self.term.history.last()));
                }
            }
            "assert_no_term_contains" => {
                if self.term.log.iter().any(|l| l.text.contains(&sval)) {
                    self.fail(format!("assert_no_term_contains: {sval:?} was printed"));
                }
            }
            // the pointer moves to (x, y) without a button
            "move" => {
                let pos = Pos2::new(step["x"].as_f64().unwrap_or(0.0) as f32, step["y"].as_f64().unwrap_or(0.0) as f32);
                let s = self.script.as_mut().unwrap();
                s.pending.push(Event::PointerMoved(pos));
            }
            // the preview of the active tab: `mode` (code, split, preview), `blocks_min` (blocks laid out), `scrolled`
            // (it is not at the top) and `in_sync` (it shows the place the code shows)
            "assert_preview" => {
                let idx = self.active;
                let mut errors = vec![];
                let mode = if self.doc_preview(idx).is_some() { self.preview_mode(idx).name() } else { "none" };
                if let Some(m) = step["mode"].as_str()
                    && m != mode
                {
                    errors.push(format!("mode: expected {m}, got {mode}"));
                }
                if let Some(d) = self.docs.get(idx) {
                    let pv = &d.preview;
                    if let Some(n) = step["blocks_min"].as_u64()
                        && (pv.blocks_y.len() as u64) < n
                    {
                        errors.push(format!("blocks: expected at least {n}, got {}", pv.blocks_y.len()));
                    }
                    if let Some(b) = step["scrolled"].as_bool()
                        && b != (pv.scroll > 1.0)
                    {
                        errors.push(format!("scrolled: expected {b}, preview offset is {:.0}", pv.scroll));
                    }
                    if let Some(b) = step["in_sync"].as_bool() {
                        let want = pv.line_to_y(d.view.top_line_f);
                        let ok = want.is_some_and(|y| (y - pv.scroll).abs() < 40.0);
                        if ok != b {
                            errors.push(format!("in_sync: expected {b}; the code is at line {:.1} (preview y {:?}), the preview is at {:.0}", d.view.top_line_f, want, pv.scroll));
                        }
                    }
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_preview: {}", errors.join("; ")));
                }
            }
            // the picture of the active tab: `kind` (raster, svg), `width` and `height` (pixels at 100%), `shown` (a picture is
            // on screen), `error` (true: there is a reason it cannot be shown; a text: the reason has it), `fitted` (it follows
            // the size of the pane), `zoom` (what the zoom is now, within 1%)
            "assert_picture" => {
                let mut errors = vec![];
                match self.doc().and_then(|d| d.picture.as_deref()) {
                    None => errors.push("the active tab has no picture".to_string()),
                    Some(v) => {
                        let kind = if v.kind() == crate::imageview::Kind::Svg { "svg" } else { "raster" };
                        if let Some(k) = step["kind"].as_str()
                            && k != kind
                        {
                            errors.push(format!("kind: expected {k}, got {kind}"));
                        }
                        let [w, h] = v.natural().unwrap_or([0.0, 0.0]);
                        for (key, got) in [("width", w), ("height", h)] {
                            if let Some(want) = step[key].as_f64()
                                && (want - got as f64).abs() > 0.5
                            {
                                errors.push(format!("{key}: expected {want}, got {got}"));
                            }
                        }
                        if let Some(b) = step["shown"].as_bool()
                            && b != v.has_picture()
                        {
                            errors.push(format!("shown: expected {b}, got {}", v.has_picture()));
                        }
                        match (&step["error"], &v.error) {
                            (serde_json::Value::Bool(want), got) if *want != got.is_some() => errors.push(format!("error: expected {want}, got {got:?}")),
                            (serde_json::Value::String(want), got) if !got.as_deref().is_some_and(|e| e.contains(want.as_str())) => errors.push(format!("error: expected one with {want:?}, got {got:?}")),
                            _ => {}
                        }
                        if let Some(b) = step["fitted"].as_bool()
                            && b != v.zoom.is_none()
                        {
                            errors.push(format!("fitted: expected {b}, zoom is {:?}", v.zoom));
                        }
                        if let Some(z) = step["zoom"].as_f64()
                            && (z - v.shown_zoom as f64).abs() > z * 0.01
                        {
                            errors.push(format!("zoom: expected {z}, got {}", v.shown_zoom));
                        }
                    }
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_picture: {}", errors.join("; ")));
                }
            }
            // set the zoom of the picture of the active tab: `value` a number (1 = actual size) or "fit"
            "picture_zoom" => match self.doc_mut().and_then(|d| d.picture.as_deref_mut()) {
                Some(v) => v.zoom = step["value"].as_f64().map(|z| z as f32),
                None => self.fail("picture_zoom: the active tab has no picture".to_string()),
            },
            // rest the pointer on the first occurrence of `value` in the active document (`occurrence`: which one, from 1)
            "hover_on" => {
                let nth = step["occurrence"].as_u64().unwrap_or(1).max(1) as usize;
                let found = self.doc().and_then(|d| d.ed.text().match_indices(sval.as_str()).nth(nth - 1).map(|(i, _)| i));
                match found {
                    Some(off) => {
                        self.fake_hover = Some(off);
                        self.hide_hover();
                    }
                    None => self.fail(format!("hover_on: {sval:?} not in the document")),
                }
            }
            "hover_off" => {
                self.fake_hover = None;
                self.hide_hover();
            }
            // the hover popup: `title`, and `contains` (in the signature or the documentation); `value: "none"`: no popup
            "assert_hover" => {
                let info = self.hover.info.clone();
                if step["value"].as_str() == Some("none") {
                    if let Some(i) = info {
                        self.fail(format!("assert_hover: expected no popup, got {:?}", i.title));
                    }
                } else {
                    match info {
                        None => self.fail("assert_hover: no popup".to_string()),
                        Some(i) => {
                            let mut errors = vec![];
                            if let Some(t) = step["title"].as_str()
                                && i.title != t
                            {
                                errors.push(format!("title: expected {t:?}, got {:?}", i.title));
                            }
                            if let Some(c) = step["contains"].as_str()
                                && !i.signature.contains(c)
                                && !i.doc.contains(c)
                            {
                                errors.push(format!("{c:?} is in neither the signature {:?} nor the documentation {:?}", i.signature, i.doc));
                            }
                            if let Some(k) = step["kind"].as_str()
                                && i.kind != k
                            {
                                errors.push(format!("kind: expected {k:?}, got {:?}", i.kind));
                            }
                            if !errors.is_empty() {
                                self.fail(format!("assert_hover: {}", errors.join("; ")));
                            }
                        }
                    }
                }
            }
            // the language server the banner offers to install (`none`: no banner)
            "assert_lsp_offer" => {
                let got = self.lsp.offer.as_ref().map_or("none".to_string(), |o| o.def.name.clone());
                if got != sval {
                    self.fail(format!("assert_lsp_offer: expected {sval}, got {got}"));
                }
            }
            "lsp_install_click" => self.lsp_ask_install(),
            // the language servers of the settings: `status` is installed, path, missing or looking
            "assert_lsp_status" => {
                let (_, rows) = self.lsp_server_rows();
                let got = rows.iter().find(|r| r.def.name == sval).map(|r| match r.status {
                    Some(ide_core::lsp::install::Status::Installed) => "installed",
                    Some(ide_core::lsp::install::Status::OnPath) => "path",
                    Some(ide_core::lsp::install::Status::Missing) => "missing",
                    None => "looking",
                });
                let want = step["status"].as_str().unwrap_or("");
                if got != Some(want) {
                    self.fail(format!("assert_lsp_status: {sval} expected {want}, got {got:?}"));
                }
            }
            "lsp_settings_ask" => self.lsp.settings_confirm = Some(sval.clone()),
            "lsp_remove" => {
                let (_, rows) = self.lsp_server_rows();
                match rows.into_iter().find(|r| r.def.name == sval) {
                    Some(r) => self.lsp_remove(&r.module, &r.def),
                    None => self.fail(format!("lsp_remove: no server {sval}")),
                }
            }
            "log_lsp" => println!("[lsp] {}", self.lsp_state()),
            "lsp_decline" => self.lsp_decline_install(),
            "assert_lsp_install_failed" => match &self.lsp.install_failed {
                Some((_, why, _)) if why.contains(&sval) => {}
                other => {
                    let got = format!("{other:?}");
                    self.fail(format!("assert_lsp_install_failed: {sval:?} not in {got}"));
                }
            },
            "assert_toast" => {
                if !self.toasts.iter().any(|t| t.text.contains(&sval)) {
                    let all: Vec<_> = self.toasts.iter().map(|t| t.text.clone()).collect();
                    self.fail(format!("assert_toast: {sval:?} not in {all:?}"));
                }
            }
            // the theme: `value` is dark, light or custom; for custom, `dark` picks the palette it starts from, `set` is
            // a map of colour keys to hex codes and `reset` a list of keys (or `true`: all) to give back
            "file_icons" => {
                self.settings.file_icon_style=match sval.as_str() {
                    "colored"=>ide_core::settings::FileIconStyle::Colored,
                    "monochrome"=>ide_core::settings::FileIconStyle::Monochrome,
                    "standard"=>ide_core::settings::FileIconStyle::Standard,
                    _=>{self.fail(format!("unknown file icon style {sval}"));return;}
                };
                crate::file_marks::apply(ctx,self.settings.file_icon_style);
            }
            "assert_file_icons" => {
                let got=match self.settings.file_icon_style {
                    ide_core::settings::FileIconStyle::Colored=>"colored",
                    ide_core::settings::FileIconStyle::Monochrome=>"monochrome",
                    ide_core::settings::FileIconStyle::Standard=>"standard",
                };
                if got!=sval {self.fail(format!("file icon style {got}, expected {sval}"));}
                if crate::file_marks::style(ctx)!=self.settings.file_icon_style {self.fail("file icon rendering preference was not applied".into());}
            }
            "theme" => {
                use ide_core::settings::{Theme, parse_color};
                self.settings.theme = match sval.as_str() {
                    "dark" => Theme::Dark,
                    "light" => Theme::Light,
                    "custom" => Theme::Custom,
                    other => {
                        self.fail(format!("theme: unknown theme {other}"));
                        return;
                    }
                };
                if let Some(contrast) = step["contrast"].as_u64() { self.settings.theme_contrast = contrast.clamp(75,300) as u16; }
                if let Some(d) = step["dark"].as_bool() {
                    self.settings.custom_theme.dark = d;
                }
                if step["reset"].as_bool() == Some(true) {
                    self.settings.custom_theme.reset_all();
                }
                for k in step["reset"].as_array().into_iter().flatten().filter_map(|k| k.as_str()) {
                    self.settings.custom_theme.reset(k);
                }
                for (k, v) in step["set"].as_object().into_iter().flatten() {
                    match v.as_str().and_then(parse_color) {
                        Some(c) if self.pal.color(k).is_some() => self.settings.custom_theme.set(k, c),
                        _ => self.fail(format!("theme: cannot set {k} to {v}")),
                    }
                }
                self.theme_changed();
                self.pal.apply(ctx);
            }
            // `value`: the theme in use (dark, light, custom); `dark`: whether the palette on screen is dark; `colors`: a map
            // of colour keys to the hex codes the palette has now
            "assert_theme" => {
                use ide_core::settings::{Theme, format_color};
                let got = match self.settings.theme {
                    Theme::Dark => "dark",
                    Theme::Light => "light",
                    Theme::Custom => "custom",
                };
                let mut errors = vec![];
                if let Some(contrast) = step["contrast"].as_u64() && self.settings.theme_contrast as u64 != contrast {
                    errors.push(format!("contrast {}, expected {contrast}", self.settings.theme_contrast));
                }
                if !sval.is_empty() && got != sval {
                    errors.push(format!("theme {got}, expected {sval}"));
                }
                if let Some(d) = step["dark"].as_bool()
                    && d != self.pal.dark
                {
                    errors.push(format!("dark palette {}, expected {d}", self.pal.dark));
                }
                for (k, v) in step["colors"].as_object().into_iter().flatten() {
                    let now = self.pal.color(k).map(|c| format_color(c.to_srgba_unmultiplied()));
                    if now.as_deref() != v.as_str() {
                        errors.push(format!("{k} is {now:?}, expected {v}"));
                    }
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_theme: {}", errors.join("; ")));
                }
            }
            "language" => {
                let l = if sval.eq_ignore_ascii_case("ru") { ide_core::settings::Language::Russian } else { ide_core::settings::Language::English };
                self.settings.language = l;
                crate::i18n::set(l);
            }
            "open_local_commit" => self.open_local_view(step["value"].as_u64().unwrap_or(1)),
            "local_view" => {
                let p = std::mem::replace(&mut self.popup, Popup::None);
                if let Popup::LocalView(mut st) = p {
                    if let Some(id) = step["commit"].as_u64() {
                        self.local_view_goto(&mut st, id);
                    }
                    if let Some(f) = step["file"].as_str() {
                        match st.files.iter().position(|c| c.path == f) {
                            Some(i) => st.sel = i,
                            None => self.fail(format!("local_view: file {f} is not part of commit #{}", st.id)),
                        }
                    }
                    match step["mode"].as_str() {
                        Some("code") => st.mode = LocalViewMode::Code,
                        Some("changes") => st.mode = LocalViewMode::Changes,
                        _ => {}
                    }
                    self.popup = Popup::LocalView(st);
                } else {
                    self.popup = p;
                    self.fail("local_view: the commit browser is not open".to_string());
                }
            }
            "assert_local_view" => {
                let p = std::mem::replace(&mut self.popup, Popup::None);
                if let Popup::LocalView(mut st) = p {
                    self.local_view_load(&mut st);
                    if let Some(id) = step["commit"].as_u64()
                        && st.id != id
                    {
                        self.fail(format!("assert_local_view: expected commit #{id}, got #{}", st.id));
                    }
                    if let Some(n) = step["files"].as_u64()
                        && st.files.len() != n as usize
                    {
                        let names: Vec<_> = st.files.iter().map(|c| c.path.clone()).collect();
                        self.fail(format!("assert_local_view: expected {n} files, got {names:?}"));
                    }
                    if !sval.is_empty() {
                        let shown = match st.mode {
                            LocalViewMode::Code => st.code.join("\n"),
                            LocalViewMode::Changes => st.diff.iter().map(|l| format!("{}{}", match l.kind { ide_core::diff::LineKind::Added => "+", ide_core::diff::LineKind::Removed => "-", ide_core::diff::LineKind::Same => " " }, l.text)).collect::<Vec<_>>().join("\n"),
                        };
                        if !shown.contains(&sval.replace("\\n", "\n")) {
                            self.fail(format!("assert_local_view: {sval:?} not shown in {:?} view: {shown:?}", st.mode));
                        }
                    }
                    self.popup = Popup::LocalView(st);
                } else {
                    self.popup = p;
                    self.fail("assert_local_view: the commit browser is not open".to_string());
                }
            }
            "gutter_click" => {
                let line = step["line"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
                match (self.gutter_rect, self.docs.get(self.active)) {
                    (Some(g), Some(d)) => {
                        let pos = crate::editor_view::gutter_mark_pos(g, d.view.scroll.y, self.settings.font_size, line);
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    _ => self.fail("gutter_click: no editor on screen".to_string()),
                }
            }
            "assert_hunk_popup" => {
                if step["none"].as_bool().unwrap_or(false) {
                    if self.hunk_popup.is_some() {
                        self.fail("assert_hunk_popup: a popup is open but none was expected".to_string());
                    }
                } else {
                    let hp = self.hunk_popup.clone();
                    match &hp {
                        None => self.fail("assert_hunk_popup: no popup is open".to_string()),
                        Some(h) => {
                            let old = h.hunk.old_lines.join("\n");
                            if !sval.is_empty() && !old.contains(&sval) {
                                self.fail(format!("assert_hunk_popup: {sval:?} not in the old code {old:?}"));
                            }
                            if let Some(n) = step["old_lines"].as_u64()
                                && h.hunk.old_lines.len() != n as usize
                            {
                                self.fail(format!("assert_hunk_popup: expected {n} old lines, got {}", h.hunk.old_lines.len()));
                            }
                        }
                    }
                }
            }
            "hunk_revert" => self.hunk_revert(),
            "diff_edit_beside" => self.diff_edit_beside(),
            "clone_tab" => {
                if let Popup::Clone(c) = &mut self.popup {
                    c.tab = if sval == "github" { CloneTab::GitHub } else { CloneTab::Url };
                } else {
                    self.fail("clone_tab: the clone dialog is not open".to_string());
                }
            }
            "github_sign_in" => self.github_sign_in_token(&sval, step["remember"].as_bool().unwrap_or(false)),
            "github_sign_in_saved" => self.github_sign_in_saved(),
            "github_sign_in_browser" => self.github_sign_in_browser(),
            "github_cancel_browser" => self.github_cancel_browser(),
            "github_show_user" => self.github_show_user(&sval),
            "github_sign_out" => self.github_sign_out(),
            "github_filter" => {
                self.github.filter = sval.clone();
                if let Some(b) = step["forks"].as_bool() {
                    self.github.include_forks = b;
                }
                if let Some(b) = step["archived"].as_bool() {
                    self.github.include_archived = b;
                }
            }
            "github_select" => {
                let repo = self.github.repos.iter().find(|r| r.full_name == sval).cloned();
                match (repo, &mut self.popup) {
                    (Some(r), Popup::Clone(c)) => {
                        c.url = r.clone_url;
                        c.gh_selected = Some(r.full_name);
                    }
                    (None, _) => self.fail(format!("github_select: {sval} is not in the list")),
                    _ => self.fail("github_select: the clone dialog is not open".to_string()),
                }
            }
            "github_click" => {
                let hit = self.github.rects.iter().find(|(n, _)| *n == sval).map(|(_, r)| egui::pos2(r.center().x, r.center().y));
                match hit {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        if step["double"].as_bool().unwrap_or(false) {
                            s.steps.push_front(serde_json::json!({"op": "double_click", "x": pos.x, "y": pos.y}));
                        } else {
                            s.pending.push(Event::PointerMoved(pos));
                            s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                            s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                        }
                    }
                    None => self.fail(format!("github_click: {sval} is not a visible row")),
                }
            }
            "assert_github" => {
                let g = &self.github;
                let mut errors: Vec<String> = vec![];
                if let Some(b) = step["signed_in"].as_bool()
                    && g.signed_in() != b
                {
                    errors.push(format!("signed_in is {}, expected {b}", g.signed_in()));
                }
                if let Some(l) = step["login"].as_str() {
                    let shown = g.shown.as_ref().map(|a| a.login.as_str()).unwrap_or("");
                    if shown != l {
                        errors.push(format!("listing {shown:?}, expected {l:?}"));
                    }
                }
                if let Some(n) = step["repos"].as_u64()
                    && g.repos.len() != n as usize
                {
                    errors.push(format!("{} repositories, expected {n}", g.repos.len()));
                }
                if let Some(n) = step["visible"].as_u64()
                    && g.visible().len() != n as usize
                {
                    errors.push(format!("{} visible, expected {n}", g.visible().len()));
                }
                if let Some(t) = step["error_contains"].as_str() {
                    let e = g.error.as_ref().map(crate::app_github::error_text).unwrap_or_default();
                    if !e.contains(t) {
                        errors.push(format!("error {e:?} does not contain {t:?}"));
                    }
                }
                if let Some(t) = step["login_error_contains"].as_str() {
                    let e = g.login_error.as_ref().and_then(crate::app_github::login_error_text).unwrap_or_default();
                    if !e.contains(t) {
                        errors.push(format!("login error {e:?} does not contain {t:?}"));
                    }
                }
                if step["no_login_error"].as_bool().unwrap_or(false) && g.login_error.is_some() {
                    errors.push(format!("unexpected login error {:?}", g.login_error));
                }
                if let Some(b) = step["waiting"].as_bool()
                    && g.browser_cancel.is_some() != b
                {
                    errors.push(format!("waiting for the browser is {}, expected {b}", g.browser_cancel.is_some()));
                }
                if step["no_error"].as_bool().unwrap_or(false) && g.error.is_some() {
                    errors.push(format!("unexpected error {:?}", g.error));
                }
                if let Some(k) = step["listing"].as_str() {
                    let now = match &g.listing {
                        None => "none".to_string(),
                        Some(crate::app_github::Listing::Mine) => "mine".to_string(),
                        Some(crate::app_github::Listing::User(u)) => format!("user:{u}"),
                    };
                    if now != k {
                        errors.push(format!("listing {now}, expected {k}"));
                    }
                }
                if let Some(s) = step["selected"].as_str() {
                    let now = if let Popup::Clone(c) = &self.popup { c.gh_selected.clone().unwrap_or_default() } else { String::new() };
                    if now != s {
                        errors.push(format!("selected {now:?}, expected {s:?}"));
                    }
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_github: {}", errors.join("; ")));
                }
            }
            "segmented_click" => {
                let label=crate::i18n::tr_dyn(&sval);
                let scroll=egui::Id::unique("scroll_to_segmented_option");
                let target=ctx.data(|data|data.get_temp::<(egui::Rect,egui::Rect)>(egui::Id::unique(("segmented_option",label.as_ref()))));
                let pos=target.filter(|(rect,clip)|clip.contains(rect.center())).map(|(rect,_)|rect.center());
                let stable=pos.is_some_and(|p|step["seen"].as_array().is_some_and(|seen|seen.len()==2&&(seen[0].as_f64().unwrap_or(0.0)-p.x as f64).abs()<0.5&&(seen[1].as_f64().unwrap_or(0.0)-p.y as f64).abs()<0.5));
                if step["tries"].as_u64().unwrap_or(0)>=60 {
                    ctx.data_mut(|data|data.remove::<String>(scroll));
                    self.fail(format!("segmented_click: {sval:?} is not visible and stable; target={target:?}, seen={}",step["seen"]));
                }else if !stable {
                    ctx.data_mut(|data|data.insert_temp(scroll,label.into_owned()));
                    let mut again=step.clone();again["tries"]=serde_json::json!(step["tries"].as_u64().unwrap_or(0)+1);again["seen"]=pos.map_or(serde_json::Value::Null,|p|serde_json::json!([p.x,p.y]));
                    let script=self.script.as_mut().unwrap();script.steps.push_front(again);script.wait_frames=3;
                }else if let Some(pos)=pos {
                    ctx.data_mut(|data|data.remove::<String>(scroll));
                    let script=self.script.as_mut().unwrap();
                    script.pending.push(Event::PointerMoved(pos));
                    script.pending.push(Event::PointerButton {pos,button:egui::PointerButton::Primary,pressed:true,modifiers:egui::Modifiers::NONE});
                    script.pending.push(Event::PointerButton {pos,button:egui::PointerButton::Primary,pressed:false,modifiers:egui::Modifiers::NONE});
                }
            }
            "assert_word_highlights" => {
                if let Some(doc)=self.doc() {
                    let highlights=&doc.view.word_highlights;
                    if highlights.len()!=step["count"].as_u64().unwrap_or(0) as usize || highlights.iter().filter(|(_,_,active)|*active).count()!=step["active"].as_u64().unwrap_or(0) as usize || highlights.iter().any(|(start,end,_)|doc.ed.text().get(*start..*end)!=Some(sval.as_str())) {
                        self.fail(format!("word highlights: {highlights:?}, expected {step}"));
                    }
                }
            }
            "borders_click" => {
                if let Some(rect)=ctx.data(|data|data.get_temp::<egui::Rect>(egui::Id::unique("settings_border_toggle"))) {
                    let pos=rect.center();let script=self.script.as_mut().unwrap();
                    script.pending.push(Event::PointerMoved(pos));
                    script.pending.push(Event::PointerButton {pos,button:egui::PointerButton::Primary,pressed:true,modifiers:egui::Modifiers::NONE});
                    script.pending.push(Event::PointerButton {pos,button:egui::PointerButton::Primary,pressed:false,modifiers:egui::Modifiers::NONE});
                } else {self.fail("border toggle is not visible".into());}
            }
            "assert_borders" => {
                let expected=step["value"].as_bool().unwrap_or(true);
                if self.settings.show_borders!=expected || (crate::theme::Palette::for_settings(&self.settings).border.a()!=0)!=expected {self.fail("border preference and painted palette differ".into());}
            }
            "settings_page" => {
                if let Popup::Settings { page, .. } = &mut self.popup {
                    *page = step["value"].as_u64().unwrap_or(0) as usize;
                } else {
                    self.fail("settings_page: the settings dialog is not open".to_string());
                }
            }
            "wsl_action" => {
                let arg = step["arg"].as_str().unwrap_or("").to_string();
                match sval.as_str() {
                    "probe" => self.wsl_probe(),
                    "install_wsl" => self.wsl_install_wsl(),
                    "install_distro" => self.wsl_install_distro(&arg),
                    "install_file" => self.wsl_install_file(Path::new(&arg)),
                    "install_sbcl" => self.wsl_install_sbcl(&arg),
                    "use" => self.wsl_use(&arg),
                    "use_windows" => self.use_windows(),
                    "check_tools" => self.wsl_check_tools(&arg),
                    "install_tools" => self.wsl_install_tools(&arg),
                    "git_setup" => self.wsl_git_setup(&arg),
                    other => self.fail(format!("wsl_action: unknown action {other}")),
                }
            }
            // the developer tools: `value` is choose / skip (a package `name`, or every package of the group `group`),
            // open (the packages of the group `group` are listed), add (a tool of one's own: `name`, `packages` and
            // `programs`; what is wrong with it is kept in the form) or remove (the tool `name`)
            "linux_tool" => {
                let arg = |k: &str| step[k].as_str().unwrap_or("").to_string();
                match sval.as_str() {
                    "choose" | "skip" => {
                        let on = sval == "choose";
                        let mut names = vec![];
                        if step["name"].is_string() {
                            names.push(arg("name"));
                        }
                        if let Some(g) = self.tool_groups().iter().find(|g| g.name == arg("group")) {
                            names.extend(g.package_list().into_iter().map(String::from));
                        } else if step["group"].is_string() {
                            self.fail(format!("linux_tool: there is no group {}", arg("group")));
                        }
                        for n in names {
                            self.settings.linux_tools.choose(&n, on);
                        }
                    }
                    "open" => {
                        self.wsl.tools_open.insert(arg("group"));
                    }
                    "add" => {
                        self.wsl.tool_draft = Some(crate::app_wsl::ToolDraft { index: None, name: arg("name"), packages: arg("packages"), programs: arg("programs"), error: String::new() });
                        self.wsl_tool_save();
                    }
                    "remove" => match self.settings.linux_tools.custom.iter().position(|c| c.name == arg("name")) {
                        Some(i) => {
                            self.settings.linux_tools.custom.remove(i);
                            self.wsl_tools_changed();
                        }
                        None => self.fail(format!("linux_tool: there is no tool {}", arg("name"))),
                    },
                    other => self.fail(format!("linux_tool: unknown action {other}")),
                }
            }
            // `groups`: names of the groups offered; `custom`: the names of the tools of one's own, in order; `install`: the
            // packages that installing puts in (every one of `install_has` is in, none of `install_lacks`); `draft`: the
            // form of a tool is open (`true`) or not, and `draft_error` what it complains about
            "assert_linux_tools" => {
                let list = |k: &str| -> Vec<String> { step[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };
                let mut errors = vec![];
                let groups: Vec<String> = self.tool_groups().into_iter().map(|g| g.name).collect();
                for g in list("groups") {
                    if !groups.contains(&g) {
                        errors.push(format!("no group {g}; have {groups:?}"));
                    }
                }
                if step["custom"].is_array() {
                    let got: Vec<String> = self.settings.linux_tools.custom.iter().map(|c| c.name.clone()).collect();
                    if got != list("custom") {
                        errors.push(format!("custom tools {got:?}, expected {:?}", list("custom")));
                    }
                }
                let install: Vec<String> = self.chosen_tool_groups(&[]).iter().flat_map(|g| g.package_list().into_iter().map(String::from).collect::<Vec<_>>()).collect();
                for p in list("install_has") {
                    if !install.contains(&p) {
                        errors.push(format!("{p} is not installed by the tools; the packages are {install:?}"));
                    }
                }
                for p in list("install_lacks") {
                    if install.contains(&p) {
                        errors.push(format!("{p} is installed by the tools although it was left out"));
                    }
                }
                if let Some(open) = step["draft"].as_bool()
                    && open != self.wsl.tool_draft.is_some()
                {
                    errors.push(format!("the form is {}", if open { "closed" } else { "open" }));
                }
                if let Some(e) = step["draft_error"].as_str() {
                    let got = self.wsl.tool_draft.as_ref().map(|d| d.error.clone()).unwrap_or_default();
                    if !got.contains(e) {
                        errors.push(format!("the form says {got:?}, expected {e:?}"));
                    }
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_linux_tools: {}", errors.join("; ")));
                }
            }
            "assert_wsl_progress" => {
                // the running step: its stage, how far it is, and that the markers of the scripts are not in the log
                let Some(t) = self.wsl.task.as_ref() else {
                    self.fail("assert_wsl_progress: no setup step is running".to_string());
                    return;
                };
                let p = t.tracker.progress();
                let mut errors = vec![];
                if let Some(s) = step["stage"].as_str()
                    && format!("{:?}", p.stage) != s
                {
                    errors.push(format!("stage {:?}, expected {s}", p.stage));
                }
                let f = p.fraction;
                if let Some(min) = step["min"].as_f64()
                    && !f.is_some_and(|f| f as f64 >= min)
                {
                    errors.push(format!("fraction {f:?}, expected >= {min}"));
                }
                if let Some(max) = step["max"].as_f64()
                    && !f.is_some_and(|f| f as f64 <= max)
                {
                    errors.push(format!("fraction {f:?}, expected <= {max}"));
                }
                if self.wsl.log.iter().any(|l| l.contains("@@light")) {
                    errors.push("the log shows the progress markers".to_string());
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_wsl_progress: {}", errors.join("; ")));
                }
            }
            "assert_wsl" => {
                let w = &self.wsl;
                let presence = match w.probe.as_ref().map(|p| &p.presence) {
                    None => "unknown",
                    Some(lisp_runtime::wsl::Presence::Unsupported) => "unsupported",
                    Some(lisp_runtime::wsl::Presence::NotInstalled) => "not_installed",
                    Some(lisp_runtime::wsl::Presence::Installed { .. }) => "installed",
                };
                let mut errors = vec![];
                if let Some(p) = step["presence"].as_str()
                    && p != presence
                {
                    errors.push(format!("presence {presence}, expected {p}"));
                }
                if let Some(n) = step["distros"].as_u64()
                    && w.distros().len() != n as usize
                {
                    errors.push(format!("distros {:?}, expected {n}", w.distros()));
                }
                if let Some(s) = step["selected"].as_str()
                    && w.selected != s
                {
                    errors.push(format!("selected {:?}, expected {s}", w.selected));
                }
                if let Some(s) = step["sbcl"].as_str() {
                    let found = w.sbcl_path(&w.selected).is_some();
                    if (s == "found") != found {
                        errors.push(format!("sbcl in {:?}: {:?}, expected {s}", w.selected, w.sbcl.get(&w.selected)));
                    }
                }
                if let Some(s) = step["tools"].as_str() {
                    let got = match w.tools.get(&w.selected) {
                        Some(Ok(v)) if v.iter().all(|(_, f)| *f) => "ready",
                        Some(Ok(_)) => "missing",
                        Some(Err(_)) => "error",
                        None => "unknown",
                    };
                    if got != s {
                        errors.push(format!("tools in {:?}: {got} {:?}, expected {s}", w.selected, w.tools.get(&w.selected)));
                    }
                }
                if let Some(e) = step["run_env"].as_str() {
                    let now = if self.settings.run_env == ide_core::settings::RunEnv::Wsl { "wsl" } else { "windows" };
                    if now != e {
                        errors.push(format!("run_env {now}, expected {e}"));
                    }
                }
                if let Some(t) = step["outcome_contains"].as_str() {
                    let o = format!("{:?}", w.outcome);
                    if !o.contains(t) {
                        errors.push(format!("outcome {o}, expected it to contain {t:?}"));
                    }
                }
                if let Some(t) = step["log_contains"].as_str()
                    && !w.log.iter().any(|l| l.contains(t))
                {
                    errors.push(format!("the log of the step does not contain {t:?}"));
                }
                if let Some(t) = step["log_lacks"].as_str()
                    && w.log.iter().any(|l| l.contains(t))
                {
                    errors.push(format!("the log of the step contains {t:?}"));
                }
                // the packages the fake distribution got in its last install
                if let Some(t) = step["tools_found"].as_object() {
                    let found = w.tools.get(&w.selected).and_then(|r| r.as_ref().ok());
                    for (name, want) in t {
                        let got = found.and_then(|f| f.iter().find(|(n, _)| n == name)).map(|(_, ok)| *ok);
                        if got != want.as_bool() {
                            errors.push(format!("{name} found: {got:?}, expected {want}"));
                        }
                    }
                }
                if !errors.is_empty() {
                    self.fail(format!("assert_wsl: {}", errors.join("; ")));
                }
            }
            "assert_split" => {
                let (layout, focus, other) = match self.split.as_ref() {
                    None => ("none", "", None),
                    Some(sp) => (if sp.vertical { "vertical" } else { "horizontal" }, if sp.second_focused { "second" } else { "first" }, self.split_other_index().map(|i| self.docs[i].name())),
                };
                if layout != sval {
                    self.fail(format!("assert_split: expected layout {sval}, got {layout}"));
                }
                if let Some(f) = step["focus"].as_str()
                    && focus != f
                {
                    self.fail(format!("assert_split: expected the {f} pane focused, got {focus}"));
                }
                if let Some(o) = step["other"].as_str()
                    && other.as_deref() != Some(o)
                {
                    self.fail(format!("assert_split: expected {o} in the other pane, got {other:?}"));
                }
            }
            "pane_click" => {
                let k = step["pane"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
                match self.pane_rects.get(k).copied() {
                    Some(r) => {
                        let pos = egui::pos2(r.center().x, r.min.y + r.height() * 0.6);
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail("pane_click: the editor area is not split".to_string()),
                }
            }
            "diff_open" => self.open_diff_tab(&sval),
            "commit_click" => {
                let hit = self.commit_rects.iter().find(|(p, _, _)| *p == sval).map(|(_, r, cb)| if step["checkbox"].as_bool().unwrap_or(false) { cb.center() } else { egui::pos2(r.min.x + r.width() * 0.6, r.center().y) });
                match hit {
                    Some(pos) => {
                        let s = self.script.as_mut().unwrap();
                        s.pending.push(Event::PointerMoved(pos));
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
                        s.pending.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
                    }
                    None => self.fail(format!("commit_click: {sval} is not a visible row of the Commit window")),
                }
            }
            "assert_commit_rows" => {
                let n = step["value"].as_u64().unwrap_or(0) as usize;
                if self.commit_rects.len() != n {
                    let names: Vec<_> = self.commit_rects.iter().map(|r| r.0.clone()).collect();
                    self.fail(format!("assert_commit_rows: expected {n} visible files, got {names:?}"));
                }
            }
            "assert_checked" => {
                let n = step["value"].as_u64().unwrap_or(0) as usize;
                if self.git.checked.len() != n {
                    self.fail(format!("assert_checked: expected {n} checked files, got {:?}", self.git.checked));
                }
                if let Some(p) = step["path"].as_str()
                    && self.git.checked.contains(p) != step["on"].as_bool().unwrap_or(true)
                {
                    self.fail(format!("assert_checked: {p} checked state is not {}", step["on"].as_bool().unwrap_or(true)));
                }
            }
            "assert_diff" => {
                let t = self.active_diff().map(|t| (t.rel.clone(), t.hunk_count(), t.cur, t.unified, t.old.clone(), t.new.clone(), t.sbs.added, t.sbs.removed));
                match t {
                    None => self.fail("assert_diff: the active tab is not a diff tab".to_string()),
                    Some((rel, hunks, cur, unified, old, new, added, removed)) => {
                        if let Some(f) = step["file"].as_str()
                            && rel != f
                        {
                            self.fail(format!("assert_diff: expected file {f}, got {rel}"));
                        }
                        if let Some(n) = step["hunks"].as_u64()
                            && hunks != n as usize
                        {
                            self.fail(format!("assert_diff: expected {n} differences, got {hunks}"));
                        }
                        if let Some(n) = step["current"].as_u64()
                            && cur != Some(n as usize)
                        {
                            self.fail(format!("assert_diff: expected current difference {n}, got {cur:?}"));
                        }
                        if let Some(m) = step["mode"].as_str()
                            && unified != (m == "unified")
                        {
                            self.fail(format!("assert_diff: expected mode {m}, unified={unified}"));
                        }
                        if let Some(n) = step["added"].as_u64()
                            && added != n as usize
                        {
                            self.fail(format!("assert_diff: expected {n} added lines, got {added}"));
                        }
                        if let Some(n) = step["removed"].as_u64()
                            && removed != n as usize
                        {
                            self.fail(format!("assert_diff: expected {n} removed lines, got {removed}"));
                        }
                        // `\n` written out in the script is a line break, as in `set_text`
                        if let Some(s) = step["old_contains"].as_str()
                            && !old.contains(&s.replace("\\n", "\n"))
                        {
                            self.fail(format!("assert_diff: old text does not contain {s:?}: {old:?}"));
                        }
                        if let Some(s) = step["new_contains"].as_str()
                            && !new.contains(&s.replace("\\n", "\n"))
                        {
                            self.fail(format!("assert_diff: new text does not contain {s:?}: {new:?}"));
                        }
                    }
                }
            }
            "diff_mode" => {
                if let Some(t) = self.docs.get_mut(self.active).and_then(|d| d.diff.as_mut()) {
                    t.unified = sval == "unified";
                }
            }
            "local_restore" => {
                let id = step["value"].as_u64().unwrap_or(1);
                match step["file"].as_str() {
                    Some(f) => self.local_restore_file(id, f),
                    None => self.local_restore(id),
                }
            }
            "quit" => {
                let s = self.script.as_mut().unwrap();
                s.steps.clear();
            }
            other => self.fail(format!("unknown op '{other}'")),
        }
        if let Some(s) = self.script.as_mut() {
            // give the UI a couple of frames to react to the step
            if s.wait_frames == 0 {
                s.wait_frames = 2;
            }
        }
    }
}

#[cfg(test)]
mod input_isolation_tests {
    use super::*;

    #[test]
    fn scripted_runs_ignore_real_desktop_input() {
        let mut app = App::new(ide_core::settings::Settings::default());
        app.script = Some(Script { steps: VecDeque::new(), pending: vec![Event::Text("script".into())], wait_frames: 0, wait_cond: None, shot: None, failures: vec![], total: 0, done: false, started: 0.0 });
        let mut raw = egui::RawInput { events: vec![Event::Text("external".into())], focused: false, ..Default::default() };
        app.script_inject(&mut raw);
        assert!(raw.focused);
        assert_eq!(raw.events, vec![Event::ModifiersChanged(egui::Modifiers::NONE), Event::Text("script".into())]);
        raw.events.push(Event::Text("external".into()));
        app.script_inject(&mut raw);
        assert_eq!(raw.events, vec![Event::ModifiersChanged(egui::Modifiers::NONE)]);
    }
}
