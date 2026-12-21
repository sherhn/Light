//! The root layout and the `eframe::App` implementation.

use eframe::egui::{self, CornerRadius, Frame, Margin};

use crate::app::App;
use crate::editor_view::{self, ViewCfg};
use crate::preview::PreviewMode;
use crate::state::*;
use crate::widgets::{self, STATUS_H, STRIP_W, TOOLBAR_H};

impl App {
    /// Keep the window's icon (the one the taskbar or the Dock shows) in the version of the logo that suits: the dark one
    /// on a light system unless the settings choose one. The system is asked in the background every few seconds, and
    /// only while the choice is Automatic; when it does not say, the icon stays as it is.
    fn update_window_icon(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.settings.external_logo == ide_core::settings::LogoStyle::Auto && !self.taskbar_frozen {
            let waker = ctx.clone();
            if let Some(light) = self.taskbar_probe.refresh(move || waker.request_repaint()) {
                self.taskbar_light = Some(light);
            }
        }
        let dark = crate::brand::use_dark_logo(self.settings.external_logo, self.taskbar_light.unwrap_or(false));
        if self.window_icon_dark == Some(dark) {
            return;
        }
        self.window_icon_dark = Some(dark);
        self.window_icon_native = false;
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = frame.window_handle()
                && let RawWindowHandle::Win32(window) = handle.as_raw()
                && crate::brand::set_window_icons(window.hwnd.get(), dark, ctx.pixels_per_point())
            {
                self.window_icon_native = true;
                return;
            }
        }
        let _ = frame;
        // macOS: the Dock's icon is the application's own, which the window's icon does not reach; when it cannot be set
        // the Dock keeps the icon of the bundle
        #[cfg(target_os = "macos")]
        {
            if crate::brand::set_dock_icon(dark) {
                self.window_icon_native = true;
                return;
            }
        }
        // elsewhere the window's icon (X11 shows it; Wayland takes the icon of the desktop file and ignores this)
        if let Some(icon) = crate::brand::window_icon(dark) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(std::sync::Arc::new(icon))));
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.script_inject(raw_input);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.exit_now {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        self.update_window_icon(&ctx, frame);
        self.tick(&ctx);
        self.handle_input(&ctx);
        for (idx, doc) in self.docs.iter_mut().enumerate() {
            if idx == self.active {
                doc.finish_moved_edit();
            } else {
                doc.editing_line = None;
            }
        }
        self.script_step(&ctx);
        crate::file_marks::apply(&ctx,self.settings.file_icon_style);
        self.handle_dropped_files(&ctx);
        // the shell of Linux says again, when it is drawn, whether it has the keyboard
        self.term.shell_focused = false;

        let pal = self.pal;
        // window title
        let title = {
            let file = self.doc().map(|d| d.name());
            match (&self.project, file) {
                (Some(p), Some(f)) => format!("{} [{}] - {f} - Light", p.name, p.root.display()),
                (Some(p), None) => format!("{} [{}] - Light", p.name, p.root.display()),
                (None, Some(f)) => format!("{f} - Light"),
                (None, None) => "Light".to_string(),
            }
        };
        if title != self.last_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
        if !self.exit_now && ctx.input(|i| i.viewport().close_requested()) {
            if self.sql_can_replace_results() {
                self.flush_saves();
                if self.has_unsaved() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.popup = Popup::Confirm { kind: ConfirmKind::Exit, message: crate::i18n::tr("Save changes before exiting?").into() };
                }
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }

        // soft gradient window background; tool windows float above it as rounded cards
        widgets::paint_base(ui.painter(), ui.max_rect(), &pal);
        let none = Frame::NONE;
        let gap = widgets::GAP;
        egui::Panel::top("titlebar").exact_size(crate::ui_titlebar::TITLEBAR_H).show_separator_line(false).frame(none).show(ui, |ui| self.draw_titlebar(ui, &ctx));
        egui::Panel::top("toolbar").exact_size(TOOLBAR_H).show_separator_line(false).frame(none).show(ui, |ui| self.draw_toolbar(ui, &ctx));
        egui::Panel::bottom("status").exact_size(STATUS_H).show_separator_line(false).frame(none).show(ui, |ui| self.draw_status_bar(ui, &ctx));
        egui::Panel::left("strip").exact_size(STRIP_W).resizable(false).show_separator_line(false).frame(none).show(ui, |ui| self.draw_tool_strip(ui, &ctx));
        if let Some(t) = self.left_tool {
            let margin = Margin { left: 0, right: gap, top: 0, bottom: gap };
            let (panel_id, width) = if t == LeftTool::Commit { ("left_commit", self.settings.commit_width) } else { ("left_tool", self.settings.sidebar_width) };
            let maximum = (ui.available_width() - 240.0).clamp(220.0, 700.0);
            let panel = egui::Panel::left(panel_id).resizable(true).default_size(width.clamp(220.0, maximum)).size_range(220.0..=maximum).show_separator_line(false).frame(none.inner_margin(margin)).show(ui, |ui| {
                // no card behind the side panels: a short file tree on a big slab looks like an empty block
                widgets::card_frame(&pal, egui::Color32::TRANSPARENT).show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
                    match t {
                        LeftTool::Project => self.draw_project_panel(ui, &ctx),
                        LeftTool::Structure => self.draw_structure_panel(ui),
                        LeftTool::Commit => self.draw_commit_panel(ui, &ctx),
                        LeftTool::Tasks => self.draw_tasks_panel(ui),
                        LeftTool::Database => self.draw_database_panel(ui),
                    }
                });
            });
            let actual = panel.response.rect.width();
            if width <= maximum || actual < maximum - 1.0 {
                if t == LeftTool::Commit { self.settings.commit_width = actual; }
                else { self.settings.sidebar_width = actual; }
            }
        }
        if self.bottom_tool.is_some() {
            let margin = Margin { left: 0, right: gap, top: gap, bottom: gap };
            // Keep the editor and its gutter usable even on a small or scaled desktop.
            let editor_space = match self.bottom_tool {
                Some(BottomTool::Profiler) => 140.0,
                Some(BottomTool::Debug) if ctx.content_rect().height() < 480.0 => 120.0,
                _ => 260.0,
            };
            let maximum = (ui.available_height() - editor_space).clamp(120.0, 900.0);
            let minimum = if self.bottom_tool == Some(BottomTool::Profiler) { maximum.min(240.0) } else { 120.0 };
            let height = self.settings.bottom_height;
            let panel = egui::Panel::bottom("bottom_tool").resizable(true).default_size(height.clamp(minimum, maximum)).size_range(minimum..=maximum).show_separator_line(false).frame(none.inner_margin(margin)).show(ui, |ui| {
                widgets::card_frame(&pal, pal.panel_bg).show(ui, |ui| {
                    if self.bottom_tool == Some(BottomTool::Debug) {
                        // Keep oversized debugger content from shifting the bottom panel's reported bounds.
                        let bounds = ui.available_rect_before_wrap();
                        let mut content = ui.new_child(egui::UiBuilder::new().max_rect(bounds));
                        content.shrink_clip_rect(bounds);
                        self.draw_bottom_panel(&mut content, &ctx);
                        ui.expand_to_include_rect(bounds);
                    } else {
                        ui.set_min_size(ui.available_size());
                        self.draw_bottom_panel(ui, &ctx);
                    }
                });
            });
            let actual = panel.response.rect.height();
            if (height <= maximum || actual < maximum - 1.0) && (height >= minimum || actual > minimum + 1.0) {
                self.settings.bottom_height = actual;
            }
        }
        let margin = Margin { left: 0, right: gap, top: 0, bottom: if self.bottom_tool.is_some() { 0 } else { gap } };
        egui::CentralPanel::default().frame(none.inner_margin(margin)).show(ui, |ui| {
            widgets::card_frame(&pal, pal.editor_bg).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                self.draw_central(ui, &ctx);
            });
        });

        self.tick_palette();
        self.draw_popups(&ctx);
        self.draw_gutter_menu(&ctx);
        self.draw_breakpoint_editor(&ctx);
        self.draw_toasts(&ctx);
        self.process_screenshots(&ctx);
        self.draw_resize_handles(&ctx);

        // keep animating only when needed
        let busy = self.repl.starting || !self.repl.busy.is_empty() || self.run.running || self.other_runs.iter().any(|tab| tab.run.running) || self.compile.is_some() || self.repl.session.is_some() || self.sql.running() || self.sql.opening() || !self.progress.is_empty();
        if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        } else if self.doc().is_some() && self.editor_focus {
            ctx.request_repaint_after(std::time::Duration::from_millis(250)); // caret blink
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if !self.exit_now { self.flush_saves(); }
        self.save_settings();
        self.stop_lsp();
        if let Some(s) = self.repl.session.take() {
            s.kill();
        }
        if let Some(h) = self.run.handle.take() {
            h.kill();
        }
        self.stop_other_runs();
        self.ai_server_shut_down();
        self.start_update_after_exit();
    }
}

impl App {
    fn draw_central(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_env_banner(ui);
        self.draw_tools_banner(ui);
        self.draw_modules_banner(ui);
        self.draw_merge_banner(ui);
        self.draw_lsp_banner(ui);
        if self.docs.is_empty() {
            self.split = None;
            self.draw_welcome(ui, ctx);
            return;
        }
        self.fix_split();
        self.draw_tabs(ui, ctx);
        if self.docs.is_empty() {
            // the last tab was just closed
            self.split = None;
            return;
        }
        let shown = self.active.min(self.docs.len() - 1);
        self.active = shown;
        if self.split.is_some() {
            self.draw_split_panes(ui, ctx);
        } else {
            self.pane_rects.clear();
            self.draw_doc_pane(ui, ctx, shown, true, false);
        }
    }

    /// One editor pane: the diff of a diff tab, or the conflict banner, breadcrumbs, find bar and code of a file.
    /// Only the focused pane takes the keyboard, the find bar and the popup anchors. `own_view` means the pane keeps
    /// its scroll state apart from the document (both panes show the same document). Returns true on a click.
    pub fn draw_doc_pane(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, idx: usize, focused: bool, own_view: bool) -> bool {
        if self.docs[idx].diff.is_some() {
            if focused {
                self.editor_rect = None;
                self.gutter_rect = None;
                self.caret_screen = None;
            }
            match self.docs[idx].page {
                Some(crate::doc::Page::Modules) => self.draw_modules_page(ui, ctx),
                Some(crate::doc::Page::Image) => self.draw_picture_tab(ui, idx),
                Some(crate::doc::Page::Results) => self.draw_results(ui, idx),
                None => self.draw_diff_view(ui, idx),
            }
            return false;
        }
        // conflict banner
        if self.docs[idx].conflict {
            let pal = self.pal;
            let mut reload = false;
            let mut keep = false;
            Frame::new().fill(pal.warning.gamma_multiply(0.18)).inner_margin(Margin::symmetric(12, 6)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("This file was changed on disk, and you have unsaved edits.");
                    if ui.button("Reload from disk").clicked() {
                        reload = true;
                    }
                    if ui.button("Keep my version").clicked() {
                        keep = true;
                    }
                });
            });
            if reload {
                let _ = self.docs[idx].reload();
            }
            if keep {
                self.docs[idx].conflict = false;
            }
        }
        self.draw_conflict_bar(ui, idx);
        self.draw_breadcrumbs(ui, idx);
        if focused {
            self.draw_find_bar(ui, ctx);
            self.refresh_find();
        }
        // Markdown and reStructuredText: the code, the rendered document, or both side by side
        match (self.doc_preview(idx), self.preview_mode(idx)) {
            (Some(kind), PreviewMode::Preview) => {
                if focused {
                    self.editor_rect = None;
                    self.gutter_rect = None;
                    self.caret_screen = None;
                }
                self.draw_preview(ui, ctx, idx, kind);
                false
            }
            (Some(kind), PreviewMode::Split) => self.draw_split_markup(ui, ctx, idx, focused, own_view, kind),
            _ => self.draw_editor(ui, ctx, idx, focused, own_view),
        }
    }

    /// The code of a file: gutter, text, minimap and the problems on it.
    pub fn draw_editor(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, idx: usize, focused: bool, own_view: bool) -> bool {
        let markers = self.docs[idx].markers();
        let find: Vec<(usize, usize)> = if focused && self.find.open { self.find.matches.clone() } else { vec![] };
        let git_marks: Vec<ide_core::diff::Mark> = App::git_marks(&mut self.docs[idx]).to_vec();
        let gutter_icons = self.gutter_icons(idx);
        let mut line_tints = self.conflict_tints(idx);
        if let Some(line) = self.debug_line(idx) {
            line_tints.insert(0, (line, line, self.pal.warning.gamma_multiply(0.28)));
        }
        let breakpoint_lane = self.debuggable(idx);
        let breakpoints = self.breakpoint_marks(idx);
        let coverage = self.coverage_lines(idx);
        let annotations = self.blame_annotations(idx);
        let editor_on = focused && self.editor_active(ctx);
        let ghost = if editor_on { self.ai_ghost_text(idx) } else { None };
        let cfg = ViewCfg {
            pal: &self.pal,
            font_size: self.settings.font_size,
            line_numbers: self.settings.show_line_numbers,
            whitespace: self.settings.show_whitespace,
            rainbow: self.settings.rainbow_brackets,
            focused: editor_on,
            markers: &markers,
            find: &find,
            find_current: self.find.current,
            git_marks: &git_marks,
            minimap: self.settings.minimap,
            doc_id: self.docs[idx].id,
            icons: &gutter_icons,
            line_tints: &line_tints,
            breakpoint_lane,
            breakpoints: &breakpoints,
            coverage: &coverage,
            annotations: &annotations,
            ghost: ghost.as_deref(),
        };
        let mut view = match (own_view, self.split.as_mut()) {
            (true, Some(sp)) => std::mem::take(&mut sp.view),
            _ => std::mem::take(&mut self.docs[idx].view),
        };
        let doc = &mut self.docs[idx];
        let out = editor_view::show(ui, &mut doc.ed, &mut view, &mut doc.folds, &cfg);
        if let Some(key) = out.fold_toggle.clone()
            && !doc.folds.remove(&key)
        {
            doc.folds.insert(key);
        }
        match (own_view, self.split.as_mut()) {
            (true, Some(sp)) => sp.view = view,
            _ => self.docs[idx].view = view,
        }
        if focused {
            self.editor_rect = out.text_rect;
            self.gutter_rect = out.gutter_rect;
            if let Some((line, pos)) = out.gutter_click {
                self.open_hunk_popup(line, pos);
            }
            if let Some((line, pos)) = out.icon_click {
                self.open_gutter_menu(idx, line, pos);
            }
            if let Some(line) = out.breakpoint_click {
                self.toggle_breakpoint(idx, line);
            }
            if let Some((line, pos)) = out.breakpoint_menu {
                self.edit_breakpoint(idx, line, pos);
            }
            if let Some(line) = out.annotation_click {
                self.show_blamed_commit(idx, line);
            }
            let rects = out.icon_rects.clone();
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique(crate::gutter::ICON_RECTS_ID), rects));
            self.caret_screen = out.caret_screen;
        }
        if out.clicked {
            self.editor_focus = true;
            self.completion.active = false;
            self.ai_dismiss();
        }
        self.update_hover(ctx, idx, &out);
        if let Some(action) = out.context_action {
            self.show_doc(idx);
            self.editor_focus = true;
            let path = self.docs[idx].path.clone();
            let rel = self.current_vcs_rel_path();
            match action {
                "context.run" => self.run_current_file(),
                "context.rename" => if let Some(path) = path { let input = path.file_name().unwrap_or_default().to_string_lossy().into_owned(); self.popup = Popup::RenameFile { path, input, just_opened: true }; },
                "context.delete" => if let Some(path) = path { self.popup = Popup::Confirm { message: crate::i18n::fmt("Delete '{}'? This cannot be undone.", &[&path.display()]), kind: ConfirmKind::Delete(path) }; },
                "context.diff" => if let Some(rel) = rel { self.open_diff_tab(&rel); },
                "context.rollback" => if let Some(rel) = rel { self.popup = Popup::Confirm { message: crate::i18n::fmt("Discard all local changes to '{}'? This cannot be undone.", &[&rel]), kind: ConfirmKind::Rollback(rel) }; },
                "context.stage" | "context.unstage" => if let Some(rel) = rel { let stage = action == "context.stage"; self.save_doc(idx); self.git_run_sync(if stage { "Stage" } else { "Unstage" }, move |repo| if stage { repo.stage(&[rel]).map(|_| String::new()) } else { repo.unstage(&[rel]).map(|_| String::new()) }); },
                action => self.run_command(ctx, action),
            }
        }
        if let Some(off) = out.ctrl_click {
            self.show_doc(idx);
            let doc = &mut self.docs[idx];
            doc.ed.set_caret(off, false);
            if let Some(url) = crate::editor_view::link_at(doc.ed.text(), off) {
                crate::input::open_url(&url);
            } else {
                self.goto_declaration(None);
            }
        }
        out.clicked
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        for p in dropped {
            if p.is_dir() {
                self.request_open_project(&p);
            } else {
                self.open_file(&p);
            }
        }
    }

    fn process_screenshots(&mut self, ctx: &egui::Context) {
        let _ = (ctx, CornerRadius::ZERO);
    }
}
