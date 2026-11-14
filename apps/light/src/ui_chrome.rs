//! Window chrome: menu bar, toolbar, tool strip, editor tabs, breadcrumbs, status bar, toasts.

use crate::scrollbars::FadingScroll as _;
use eframe::egui::{self, Align, Align2, Color32, CornerRadius, Layout, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use ide_core::commands;
use ide_core::editor::LineEnding;

use crate::app::{App, RunConfig};
use crate::editor_view::Sev;
use crate::fonts;
use crate::i18n::{self, tr};
use crate::icons::{self, Icon};
use crate::state::*;
use crate::widgets::{self, Pill, CRUMB_H, STATUS_H, TAB_H};

#[derive(Clone, Copy, Default)]
struct TabStripState { offset: f32, active: u64, width: f32, count: usize }

impl App {
    fn menu_item(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, id: &str) {
        let Some(c) = commands::by_id(id) else { return };
        // Lisp's commands are there while the Lisp module is on
        if commands::is_lisp_command(id) && !self.lisp_enabled() {
            return;
        }
        let sc = c.shortcuts.first().map(|s| commands::display_shortcut(s)).unwrap_or_default();
        let icon = if id == "view.toggle_theme" { Some(if self.pal.dark { Icon::Sun } else { Icon::Moon }) } else { command_icon(id) };
        if widgets::menu_row(ui, &self.pal, icon, tr(c.title), &sc).clicked() {
            ui.close();
            self.run_command(ctx, id);
        }
    }

    fn menu_items(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, ids: &[&str]) {
        for id in ids {
            if *id == "-" {
                ui.separator();
            } else {
                self.menu_item(ui, ctx, id);
            }
        }
    }

    pub fn draw_menu_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let pal = self.pal;
        egui::MenuBar::new().config(widgets::menu_config(&pal)).ui(ui, |ui| {
            ui.set_min_height(widgets::MENU_H - 6.0);
            let v = ui.visuals_mut();
            v.override_text_color = Some(pal.text);
            for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
                w.fg_stroke = Stroke::new(1.0, pal.text);
                w.corner_radius = CornerRadius::same(8);
            }
            // the title of the open menu stays marked while its list is shown
            v.widgets.open.weak_bg_fill = pal.selected;
            ui.spacing_mut().button_padding = Vec2::new(10.0, 6.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.menu_button(tr("File"), |ui| {
                self.menu_items(ui, ctx, &["file.new", "file.new_project", "file.open_project", "file.clone", "file.open_file", "file.browse_files", "file.reopen_last"]);
                let recent = self.settings.recent_projects.clone();
                widgets::submenu_row(ui, &pal, Some(Icon::History), tr("Recent Projects"), |ui| {
                    if recent.is_empty() {
                        widgets::menu_caption(ui, &pal, tr("No recent projects"));
                    }
                    for p in recent.iter().take(15) {
                        let name = std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.clone());
                        if widgets::menu_row(ui, &pal, Some(Icon::Folder), &name, "").on_hover_text(p).clicked() {
                            ui.close();
                            self.request_open_project(std::path::Path::new(p));
                        }
                    }
                    // getting a new project from version control is offered with the list, whatever it holds
                    ui.separator();
                    self.menu_item(ui, ctx, "file.clone");
                });
                self.menu_items(ui, ctx, &["-", "file.reload", "file.close_tab", "file.close_all", "-", "file.copy_path", "file.reveal", "-", "app.modules", "app.settings", "app.exit"]);
            });
            ui.menu_button(tr("Edit"), |ui| {
                self.menu_items(
                    ui,
                    ctx,
                    &["edit.undo", "edit.redo", "-", "edit.cut", "edit.copy", "edit.paste", "edit.select_all", "-", "edit.extend_selection", "edit.shrink_selection", "edit.duplicate", "edit.delete_line", "code.comment_line", "edit.join_lines", "edit.toggle_case", "-", "edit.fold", "edit.unfold", "edit.fold_all", "edit.unfold_all", "-", "find.find", "find.replace", "find.next", "find.prev", "find.in_files", "find.replace_in_files", "find.usages"],
                );
            });
            ui.menu_button(tr("View"), |ui| {
                self.menu_items(
                    ui,
                    ctx,
                    &["view.project", "view.commit", "view.structure", "view.git", "view.repl", "view.run", "view.problems", "view.terminal", "-", "view.split_right", "view.split_down", "view.unsplit", "view.switch_pane", "-", "view.zoom_in", "view.zoom_out", "view.zoom_reset", "-", "view.preview_code", "view.preview_split", "view.preview_only", "-", "view.toggle_theme", "view.line_numbers", "view.whitespace", "view.rainbow", "view.hide_all"],
                );
            });
            ui.menu_button(tr("Navigate"), |ui| {
                self.menu_items(
                    ui,
                    ctx,
                    &["nav.search_everywhere", "nav.goto_file", "nav.goto_symbol", "nav.goto_line", "nav.recent_files", "nav.file_structure", "-", "nav.declaration", "nav.back", "nav.forward", "nav.matching_bracket", "nav.next_problem", "nav.prev_problem", "nav.last_edit"],
                );
            });
            ui.menu_button(tr("Code"), |ui| {
                self.menu_items(ui, ctx, &["code.complete", "code.quick_doc", "code.param_info", "code.expand_macro", "-", "code.reformat", "code.auto_indent"]);
                if self.lisp_enabled() {
                    ui.separator();
                    widgets::submenu_row(ui, &pal, Some(Icon::Code), tr("Structural Editing"), |ui| {
                        for c in commands::COMMANDS.iter().filter(|c| c.id.starts_with("lisp.")) {
                            self.menu_item(ui, ctx, c.id);
                        }
                    });
                }
            });
            ui.menu_button(tr("Refactor"), |ui| self.menu_items(ui, ctx, &["refactor.rename"]));
            ui.menu_button(tr("Git"), |ui| {
                self.menu_items(ui, ctx, &["git.commit", "git.local_commit", "git.reset_base", "git.push", "git.pull", "-", "git.branches", "git.new_branch", "git.merge", "git.compare", "git.resolve", "-", "git.blame", "git.file_history", "git.stash", "-", "git.diff", "git.rollback", "git.stage_file", "-", "git.refresh", "git.init"]);
            });
            ui.menu_button(tr("Run"), |ui| self.menu_items(ui, ctx, &["run.run_file", "run.coverage", "run.profile", "run.compile_file", "run.stop", "-", "debug.start", "debug.breakpoint", "debug.resume", "debug.step_over", "debug.step_into", "debug.step_out", "debug.stop", "-", "run.load_system", "run.test_system", "-", "run.scenarios"]));
            ui.menu_button(tr("Tools"), |ui| self.menu_items(ui, ctx, &["repl.eval", "repl.eval_last", "repl.load_file", "repl.restart", "repl.clear", "repl.focus", "-", "repl.inspect", "repl.who_calls", "repl.who_references", "repl.who_macroexpands", "repl.trace", "-", "view.terminal"]));
            ui.menu_button(tr("Window"), |ui| self.menu_items(ui, ctx, &["file.next_tab", "file.prev_tab", "file.close_others", "view.hide_all"]));
            ui.menu_button(tr("Help"), |ui| self.menu_items(ui, ctx, &["nav.find_action", "help.keymap", "help.about"]));
        });
    }

    // ------------------------------------------------------------------ toolbar

    pub fn draw_toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let pal = self.pal;
        ui.horizontal_centered(|ui| {
            ui.add_space(12.0);
            ui.spacing_mut().item_spacing.x = 6.0;

            // ---- project widget
            let name = self.project.as_ref().map_or(tr("No project").to_string(), |p| p.name.clone());
            let initials: String = name.chars().filter(|c| c.is_alphanumeric()).take(2).collect::<String>().to_uppercase();
            let g = ui.painter().layout_no_wrap(name.clone(), fonts::semibold(13.5), pal.text);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(g.size().x + 76.0, 38.0), Sense::click());
            ui.data_mut(|data| data.insert_temp(egui::Id::unique("recent_project_button"), rect));
            if resp.hovered() {
                ui.painter().rect_filled(rect, widgets::radius(), pal.hover);
            }
            let av = Rect::from_min_size(Pos2::new(rect.min.x + 6.0, rect.center().y - 14.0), Vec2::splat(28.0));
            ui.painter().rect_filled(av, CornerRadius::same(8), pal.accent);
            ui.painter().text(av.center(), Align2::CENTER_CENTER, if initials.is_empty() { "?".into() } else { initials }, fonts::semibold(11.5), Color32::WHITE);
            ui.painter().text(Pos2::new(av.max.x + 10.0, rect.center().y), Align2::LEFT_CENTER, &name, fonts::semibold(13.5), pal.text);
            icons::paint(ui.painter(), Rect::from_min_size(Pos2::new(rect.max.x - 22.0, rect.center().y - 6.0), Vec2::splat(12.0)), Icon::ChevronDown, pal.text_dim);
            let recents = self.settings.recent_projects.clone();
            let mut open_other: Option<String> = None;
            let mut cmd: Option<&str> = None;
            widgets::menu_popup(&resp, &pal).width(300.0).show(|ui| {
                // the ways to another project come first, so they are there however long the list below is
                if widgets::menu_row(ui, &pal, Some(Icon::FolderPlus), tr("New Project..."), "").clicked() {
                    cmd = Some("file.new_project");
                    ui.close();
                }
                if widgets::menu_row(ui, &pal, Some(Icon::FolderOpen), tr("Open Project..."), "").clicked() {
                    cmd = Some("file.open_project");
                    ui.close();
                }
                let clone_button = widgets::menu_row(ui, &pal, Some(Icon::FolderGit), tr("Get from Version Control..."), "");
                ui.data_mut(|data| data.insert_temp(egui::Id::unique("recent_clone_button"), clone_button.rect));
                if clone_button.clicked() {
                    cmd = Some("file.clone");
                    ui.close();
                }
                ui.separator();
                widgets::menu_caption(ui, &pal, if recents.is_empty() { tr("No recent projects") } else { tr("Recent projects") });
                let list_h = (ctx.content_rect().height() * 0.45).max(100.0);
                egui::ScrollArea::vertical().id_salt("recent_projects_list").max_height(list_h).min_scrolled_height(list_h).show_fading(ui, |ui| {
                    for p in &recents {
                        let n = std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.clone());
                        let current = self.project.as_ref().is_some_and(|proj| proj.root == std::path::Path::new(p));
                        let icon = if ide_core::wsl::wsl_path(std::path::Path::new(p)).is_some() { Icon::Linux } else { Icon::Folder };
                        if widgets::menu_row(ui, &pal, Some(icon), &n, if current { tr("opened") } else { "" }).on_hover_text(p).clicked() {
                            open_other = Some(p.clone());
                            ui.close();
                        }
                    }
                });
            });
            if let Some(p) = open_other {
                self.request_open_project(std::path::Path::new(&p));
            }
            if let Some(c) = cmd {
                self.run_command(ctx, c);
            }

            // ---- snapshot works for every project, git or not
            if self.project.is_some() && self.git.branch.is_none() {
                ui.add_space(4.0);
                if widgets::icon_button(ui, &pal, Icon::History, 34.0, pal.text_dim, tr("Create Snapshot (Ctrl+Alt+K)")).clicked() {
                    self.run_command(ctx, "git.local_commit");
                }
            }
            // ---- branch widget and VCS actions
            if let Some(branch) = self.git.branch.clone() {
                let resp = Pill::new(&branch).icon(Icon::Branch, pal.text_dim).chevron().height(34.0).show(ui, &pal);
                let branches = self.git.branches.clone();
                let mut checkout: Option<String> = None;
                let mut new_branch = false;
                widgets::menu_popup(&resp, &pal).width(280.0).show(|ui| {
                    if widgets::menu_row(ui, &pal, Some(Icon::Plus), tr("New Branch..."), "").clicked() {
                        new_branch = true;
                        ui.close();
                    }
                    ui.separator();
                    widgets::menu_caption(ui, &pal, tr("Local"));
                    for b in branches.iter().filter(|b| !b.remote) {
                        let resp = ui.add_enabled_ui(!b.current, |ui| widgets::menu_row(ui, &pal, Some(if b.current { Icon::Check } else { Icon::Branch }), &b.name, if b.current { tr("current") } else { "" })).inner;
                        if resp.clicked() {
                            checkout = Some(b.name.clone());
                            ui.close();
                        }
                    }
                    if branches.iter().any(|b| b.remote) {
                        ui.separator();
                        widgets::menu_caption(ui, &pal, tr("Remote"));
                        for b in branches.iter().filter(|b| b.remote) {
                            if widgets::menu_row(ui, &pal, Some(Icon::Globe), &b.name, "").clicked() {
                                checkout = Some(b.name.clone());
                                ui.close();
                            }
                        }
                    }
                });
                if new_branch {
                    self.popup = Popup::NewBranch { input: String::new(), just_opened: true };
                }
                if let Some(b) = checkout {
                    self.git_checkout(&b);
                }
                if self.git.repo.is_some() {
                    ui.add_space(4.0);
                    // new commits on the remote: the button says how many
                    let behind = self.commits_to_pull();
                    let tip = match &self.git.upstream {
                        Some(up) if behind > 0 => i18n::fmt("{0} new commit(s) on {1} - Update Project (Ctrl+T)", &[&behind, &up.name]),
                        _ => tr("Update Project (Ctrl+T)").to_string(),
                    };
                    let resp = widgets::icon_button(ui, &pal, Icon::ArrowDown, 34.0, if behind > 0 { pal.accent } else { pal.text_dim }, &tip);
                    if behind > 0 {
                        let text = if behind > 99 { "99+".to_string() } else { behind.to_string() };
                        let g = ui.painter().layout_no_wrap(text, fonts::semibold(9.5), pal.text_on_accent);
                        let badge = Rect::from_center_size(resp.rect.right_top() + Vec2::new(-7.0, 8.0), Vec2::new((g.size().x + 7.0).max(15.0), 15.0));
                        ui.painter().rect_filled(badge, CornerRadius::same(8), pal.accent);
                        ui.painter().galley(badge.center() - g.size() / 2.0, g, pal.text_on_accent);
                    }
                    if resp.clicked() {
                        self.run_command(ctx, "git.pull");
                    }
                    let n = self.git.changes.len();
                    let r = widgets::icon_button(ui, &pal, Icon::Commit, 34.0, if n > 0 { pal.accent } else { pal.text_dim }, tr("Commit (Ctrl+K)"));
                    if n > 0 {
                        ui.painter().circle_filled(r.rect.right_top() + Vec2::new(-8.0, 8.0), 3.5, pal.accent);
                    }
                    if r.clicked() {
                        self.run_command(ctx, "git.commit");
                    }
                    if widgets::icon_button(ui, &pal, Icon::History, 34.0, if self.base_is_local() { pal.accent } else { pal.text_dim }, tr("Create Snapshot (Ctrl+Alt+K)")).clicked() {
                        self.run_command(ctx, "git.local_commit");
                    }
                    if widgets::icon_button(ui, &pal, Icon::ArrowUp, 34.0, pal.text_dim, tr("Push (Ctrl+Shift+K)")).clicked() {
                        self.run_command(ctx, "git.push");
                    }
                    if let Some(b) = &self.git.busy {
                        ui.label(RichText::new(format!("{}...", i18n::tr_dyn(b))).color(pal.warning).size(12.0));
                    }
                }
            }

            // ---- right side
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(12.0);
                ui.spacing_mut().item_spacing.x = 4.0;
                if widgets::icon_button(ui, &pal, Icon::Gear, 36.0, pal.text_dim, tr("Settings (Ctrl+Alt+S)")).clicked() {
                    self.run_command(ctx, "app.settings");
                }
                if widgets::icon_button(ui, &pal, Icon::Search, 36.0, pal.text_dim, tr("Search Everywhere (Double Shift)")).clicked() {
                    self.run_command(ctx, "nav.search_everywhere");
                }
                ui.add_space(10.0);
                let running = self.run.running || self.compile.is_some();
                if widgets::icon_button(ui, &pal, Icon::Stop, 36.0, if running { pal.error } else { pal.text_dim.gamma_multiply(0.5) }, tr("Stop (Ctrl+F2)")).clicked() {
                    self.run_command(ctx, "run.stop");
                }
                if widgets::icon_button(ui, &pal, Icon::Check, 36.0, pal.text_dim, tr("Compile current file (Ctrl+F9)")).clicked() {
                    self.run_command(ctx, "run.compile_file");
                }
                let (r, resp) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, widgets::radius(), pal.hover);
                }
                icons::paint(ui.painter(), r.shrink(10.0), Icon::Play, pal.ok);
                if resp.on_hover_text(tr("Run (Shift+F10)")).clicked() {
                    self.run_command(ctx, "run.run_file");
                }
                if self.debuggable(self.active) && widgets::icon_button(ui, &pal, Icon::Bug, 36.0, pal.accent, tr("Debug (Shift+F9)")).clicked() {
                    self.run_command(ctx, "debug.start");
                }
                if self.html_browser_available() {
                    let response = widgets::secondary_button(ui, &pal, tr("Show in browser"));
                    if response.clicked() {
                        self.run_command(ctx, "run.show_in_browser");
                    }
                }
                let label = self.run_config_label();
                let icon = if matches!(self.run_config, RunConfig::Make(_)) {
                    (Icon::Hammer, pal.accent)
                } else if matches!(self.run_config, RunConfig::Scenario(_)) {
                    (Icon::Script, pal.blue)
                } else if matches!(self.run_config, RunConfig::Load(_) | RunConfig::Test(_)) || self.doc().is_some_and(|d| d.ed.is_lisp()) {
                    (Icon::Lisp, pal.keyword_form)
                } else {
                    (Icon::Play, pal.ok)
                };
                let resp = Pill::new(&label).icon(icon.0, icon.1).chevron().bordered().height(34.0).show(ui, &pal);
                let systems = self.asd_systems();
                let targets = self.make_targets.clone();
                let scenarios: Vec<String> = self.scenarios().iter().map(|s| s.name.clone()).collect();
                let mut edit_scenarios = false;
                // where the project runs: the same for every language
                if resp.clicked() && self.wsl.probe.is_none() && !self.wsl.probing() && self.project.is_some() {
                    self.wsl_probe();
                }
                let linux_fs = self.project_on_linux_fs();
                let distros: Vec<String> = self.wsl.distros().into_iter().filter(|d| crate::app_env::usable_distro(d)).collect();
                let current_env = self.project_distro();
                let mut env_choice: Option<Option<String>> = None;
                let mut chosen: Option<RunConfig> = None;
                let module_runs = self.available_module_runs();
                let current_config = self.run_config.clone();
                widgets::menu_popup(&resp, &pal).width(260.0).show(|ui| {
                    // as tall as the list (up to the window): a popup's first frame would otherwise fix a smaller height
                    let list_h = (ctx.content_rect().height() - 120.0).max(100.0);
                    egui::ScrollArea::vertical().id_salt("run_configuration_menu").max_height(list_h).min_scrolled_height(list_h).show_fading(ui, |ui| {
                    // the configuration in use carries a check mark instead of its icon
                    let mut pick = |ui: &mut egui::Ui, icon: Icon, label: &str, config: RunConfig| {
                        let icon = if current_config == config { Icon::Check } else { icon };
                        if widgets::menu_row(ui, &pal, Some(icon), label, "").clicked() {
                            chosen = Some(config);
                            ui.close();
                        }
                    };
                    pick(ui, Icon::Blank, tr("Current File"), RunConfig::CurrentFile);
                    if !module_runs.is_empty() {
                        ui.separator();
                        for (module, def) in &module_runs {
                            pick(ui, Icon::Play, &def.name, RunConfig::Module(module.clone(), def.name.clone()));
                        }
                    }
                    if !targets.is_empty() {
                        ui.separator();
                        widgets::menu_caption(ui, &pal, if self.wsl_target().is_some() { tr("make (in Linux)") } else { tr("make") });
                        for t in &targets {
                            pick(ui, Icon::Hammer, &format!("make {t}"), RunConfig::Make(t.clone()));
                        }
                    }
                    if !systems.is_empty() {
                        ui.separator();
                    }
                    for s in &systems {
                        pick(ui, Icon::Package, &i18n::fmt("Load system '{}'", &[&s]), RunConfig::Load(s.clone()));
                        pick(ui, Icon::Ok, &i18n::fmt("Test system '{}'", &[&s]), RunConfig::Test(s.clone()));
                    }
                    // console commands one after another
                    ui.separator();
                    widgets::menu_caption(ui, &pal, tr("Scenarios"));
                    for n in &scenarios {
                        pick(ui, Icon::Script, n, RunConfig::Scenario(n.clone()));
                    }
                    if widgets::menu_row(ui, &pal, Some(if scenarios.is_empty() { Icon::Plus } else { Icon::Pencil }), if scenarios.is_empty() { tr("Add a scenario...") } else { tr("Edit scenarios...") }, "").clicked() {
                        edit_scenarios = true;
                        ui.close();
                    }
                    if self.project.is_some() && !linux_fs {
                        ui.separator();
                        widgets::menu_caption(ui, &pal, tr("Run in"));
                        let on_windows = current_env.is_none();
                        if widgets::menu_row(ui, &pal, Some(if on_windows { Icon::Check } else { Icon::Monitor }), tr("On Windows"), "").clicked() {
                            env_choice = Some(None);
                            ui.close();
                        }
                        for d in &distros {
                            let here = current_env.as_deref() == Some(d.as_str());
                            if widgets::menu_row(ui, &pal, Some(if here { Icon::Check } else { Icon::Linux }), &i18n::fmt("In Linux: {}", &[d]), "").clicked() {
                                env_choice = Some(Some(d.clone()));
                                ui.close();
                            }
                        }
                    }
                    });
                });
                if let Some(c) = env_choice {
                    self.set_project_env(c);
                }
                if let Some(c) = chosen {
                    self.run_config = c;
                }
                if edit_scenarios {
                    self.open_scenarios_dialog();
                }
            });
        });
    }

    // ------------------------------------------------------------------ tool strip

    fn strip_button(&mut self, ui: &mut egui::Ui, icon: Icon, active: bool, tip: &str, badge: Option<Color32>) -> bool {
        self.strip_button_response(ui, icon, active, tip, badge).clicked()
    }

    fn strip_button_response(&mut self, ui: &mut egui::Ui, icon: Icon, active: bool, tip: &str, badge: Option<Color32>) -> egui::Response {
        let pal = self.pal;
        let (r, resp) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::click());
        if active {
            ui.painter().rect_filled(r, CornerRadius::same(14), pal.selected);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(14), pal.hover);
        }
        icons::paint(ui.painter(), r.shrink(10.0), icon, if active { pal.accent } else { pal.text_dim });
        if let Some(c) = badge {
            ui.painter().circle_filled(r.right_top() + Vec2::new(-8.0, 8.0), 4.0, c);
        }
        resp.on_hover_text(tip)
    }

    pub fn draw_tool_strip(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        ui.vertical_centered(|ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            let commit_badge = (!self.git.changes.is_empty()).then_some(self.pal.accent);
            for (icon, tool, tip, badge) in [
                (Icon::Project, LeftTool::Project, tr("Project (Alt+1)"), None),
                (Icon::Commit, LeftTool::Commit, tr("Commit (Alt+0)"), commit_badge),
                (Icon::List, LeftTool::Structure, tr("Structure (Alt+7)"), None),
                (Icon::Tasks, LeftTool::Tasks, tr("Tasks (Alt+2)"), None),
            ] {
                if self.strip_button(ui, icon, self.left_tool == Some(tool), tip, badge) {
                    self.toggle_left(tool);
                }
            }
            // the database of the project (its SQL consoles run on it)
            if self.sql_enabled() && self.strip_button(ui, Icon::Database, self.left_tool == Some(LeftTool::Database), tr("Database (Alt+D)"), None) {
                self.toggle_left(LeftTool::Database);
            }
            // the modules: a page of its own, with a dot when the open project asks for some that are not on
            let on_page = self.doc().is_some_and(|d| d.page == Some(crate::doc::Page::Modules));
            let badge = (!self.needed_modules.is_empty()).then_some(self.pal.accent);
            if self.strip_button(ui, Icon::Puzzle, on_page, tr("Modules (Ctrl+Alt+P)"), badge) {
                self.open_modules_tab();
            }
            let active = self.doc().and_then(|d| d.path.as_ref()).is_some_and(|p| p.components().any(|c| c.as_os_str() == ".light-notes"));
            let response = self.strip_button_response(ui, Icon::Notes, active, tr("Notes"), None);
            let pal = self.pal;
            widgets::menu_popup(&response, &pal).show(|ui| {
                if widgets::menu_row(ui, &pal, Some(Icon::Notes), tr("Project notes"), "").clicked() {
                    self.open_note(None); ui.close();
                }
                let file = self.doc().and_then(|d| d.path.clone());
                ui.add_enabled_ui(file.is_some(), |ui| {
                    if widgets::menu_row(ui, &pal, Some(Icon::File), tr("File notes"), "").clicked() {
                        self.open_note(file); ui.close();
                    }
                });
            });
        });
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            let errors = self.all_problems().iter().filter(|p| p.sev == Sev::Error).count();
            let pal = self.pal;
            let tools = [
                (Icon::Search, BottomTool::Find, tr("Find (Ctrl+Shift+F)"), None),
                (Icon::Warning, BottomTool::Problems, tr("Problems (Alt+6)"), (errors > 0).then_some(pal.error)),
                (Icon::Terminal, BottomTool::Terminal, tr("Terminal (Alt+F12)"), None),
                (Icon::Play, BottomTool::Run, tr("Run (Alt+4)"), None),
                (Icon::Eye, BottomTool::Repl, tr("REPL (Alt+8)"), self.repl.ready.then_some(pal.ok)),
                (Icon::History, BottomTool::Git, tr("Git (Alt+9)"), None),
                (Icon::Chat, BottomTool::Chat, tr("Chat with the Model"), None),
            ];
            let lisp = self.lisp_enabled();
            for (icon, tool, tip, badge) in tools.into_iter().filter(|t| lisp || t.1 != BottomTool::Repl) {
                if self.strip_button(ui, icon, self.bottom_tool == Some(tool), tip, badge) {
                    self.toggle_bottom(tool);
                }
            }
        });
    }

    // ------------------------------------------------------------------ tabs

    pub fn draw_tabs(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let pal = self.pal;
        let (strip, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), TAB_H), Sense::hover());
        let font = fonts::ui(13.5);
        let state_id = ui.scope_id().with("editor_tab_strip");
        let mut state = ui.data(|d| d.get_temp::<TabStripState>(state_id)).unwrap_or_default();
        let widths: Vec<f32> = self.docs.iter().map(|d| {
            (80.0 + ui.painter().layout_no_wrap(d.name(), font.clone(), pal.text).size().x).min(280.0)
        }).collect();
        let overflow = widths.iter().sum::<f32>() + widths.len() as f32 * 2.0 + 24.0 > strip.width();
        let viewport = Rect::from_min_max(strip.min, Pos2::new(strip.max.x - if overflow { 56.0 } else { 0.0 }, strip.max.y));
        let widths: Vec<f32> = widths.into_iter().map(|w| w.min((viewport.width() - 24.0).max(1.0))).collect();
        let content_width = widths.iter().sum::<f32>() + widths.len() as f32 * 2.0 + 24.0;
        let max_offset = (content_width - viewport.width()).max(0.0);
        let active_id = self.docs.get(self.active).map_or(0, |d| d.id);
        if active_id != state.active || state.width != viewport.width() || state.count != self.docs.len() {
            let left = 12.0 + widths.iter().take(self.active).map(|w| w + 2.0).sum::<f32>();
            let right = left + widths.get(self.active).copied().unwrap_or(0.0);
            if left < state.offset { state.offset = left - 12.0; }
            if right > state.offset + viewport.width() { state.offset = right - viewport.width() + 12.0; }
        }
        if overflow {
            for (n, icon, tip, enabled) in [(0, Icon::ChevronLeft, "Scroll tabs left", state.offset > 0.0), (1, Icon::ChevronRight, "Scroll tabs right", state.offset < max_offset)] {
                let r = Rect::from_min_size(Pos2::new(viewport.right() + n as f32 * 28.0, strip.center().y - 14.0), Vec2::splat(28.0));
                let resp = ui.interact(r, state_id.with(n), Sense::click()).on_hover_text(crate::i18n::tr_dyn(tip));
                if resp.hovered() { ui.painter().rect_filled(r, CornerRadius::same(6), pal.hover); }
                icons::paint(ui.painter(), r.shrink(6.0), icon, if enabled { pal.text } else { pal.text_dim.gamma_multiply(0.4) });
                if enabled && resp.clicked() { state.offset += if n == 0 { -viewport.width() * 0.7 } else { viewport.width() * 0.7 }; }
            }
            if ui.rect_contains_pointer(strip) {
                let delta = ui.input_mut(|i| { let d = i.smooth_scroll_delta; i.smooth_scroll_delta = Vec2::ZERO; d });
                state.offset -= delta.x + delta.y;
            }
        }
        state.offset = state.offset.clamp(0.0, max_offset);
        state.active = active_id;
        state.width = viewport.width();
        state.count = self.docs.len();
        ui.data_mut(|d| d.insert_temp(state_id, state));
        let mut tabs_ui = ui.new_child(egui::UiBuilder::new().max_rect(viewport));
        tabs_ui.set_clip_rect(viewport.intersect(ui.clip_rect()));
        let ui = &mut tabs_ui;
        let mut x = viewport.min.x + 12.0 - state.offset;
        let mut to_close: Option<usize> = None;
        let mut to_activate: Option<usize> = None;
        let names: Vec<(String, bool, bool)> = self.docs.iter().map(|d| (d.name(), d.ed.is_modified() && d.path.is_none() && d.diff.is_none(), d.conflict)).collect();
        let other_pane = self.split_other_index();
        let is_split = self.split.is_some();
        let mut split_request: Option<(usize, Option<bool>)> = None;
        let problems = self.all_problems();
        for (i, (name, modified, conflict)) in names.iter().enumerate() {
            let w = widths[i];
            let r = Rect::from_min_size(Pos2::new(x, strip.min.y), Vec2::new(w, TAB_H));
            let resp = ui.interact(r, ui.scope_id().with(("tab", i)), Sense::click()).on_hover_text(self.docs[i].path.as_ref().map_or_else(|| name.clone(), |p| p.display().to_string()));
            let active = i == self.active;
            let hit = r.shrink2(Vec2::new(0.0, 8.0));
            if active {
                ui.painter().rect_filled(hit, CornerRadius::same(12), pal.tab_active_bg);
            } else if other_pane == Some(i) {
                // the document of the other pane of a split
                ui.painter().rect_filled(hit, CornerRadius::same(12), pal.tab_active_bg.gamma_multiply(0.5));
            } else if resp.hovered() {
                ui.painter().rect_filled(hit, CornerRadius::same(12), pal.hover);
            }
            let ir = Rect::from_min_size(Pos2::new(r.min.x + 14.0, r.center().y - 8.0), Vec2::splat(16.0));
            let is_diff = self.docs[i].diff.is_some();
            let (tab_icon, tab_icon_color) = if self.docs[i].is_picture_tab() {
                (Icon::Preview, pal.accent)
            } else if self.docs[i].page == Some(crate::doc::Page::Results) {
                (Icon::Table, pal.accent)
            } else if self.docs[i].page.is_some() {
                (Icon::Puzzle, pal.accent)
            } else if is_diff {
                (Icon::FileDiff, pal.accent)
            } else {
                (Icon::File, pal.text_dim)
            };
            if tab_icon == Icon::File || self.docs[i].is_picture_tab() {
                let doc = &self.docs[i];
                crate::file_marks::paint(ui.painter(),ir,doc.path.as_deref(),doc.ed.language().map(|l| l.id()).or_else(||doc.ed.is_lisp().then_some("common-lisp")),&pal,false);
            } else { icons::paint(ui.painter(), ir, tab_icon, tab_icon_color); }
            let has_err = problems.iter().any(|p| p.path == self.docs[i].path && p.path.is_some() && p.sev == Sev::Error);
            let git_color = self.docs[i].path.as_ref().and_then(|p| self.git_change_of(p)).map(|k| self.git_color(k));
            let text_color = if has_err { pal.error } else if let Some(c) = git_color { c } else if active { pal.text } else { pal.text_dim };
            let label_rect = Rect::from_min_max(Pos2::new(r.min.x + 40.0, r.min.y), Pos2::new((r.max.x - 34.0).max(r.min.x + 40.0), r.max.y));
            ui.painter_at(label_rect).text(Pos2::new(r.min.x + 40.0, r.center().y), Align2::LEFT_CENTER, name, font.clone(), text_color);
            let cr = Rect::from_center_size(Pos2::new(r.max.x - 20.0, r.center().y), Vec2::splat(20.0));
            let close_resp = ui.interact(cr, ui.scope_id().with(("tabclose", i)), Sense::click());
            if *modified || *conflict {
                if close_resp.hovered() {
                    ui.painter().rect_filled(cr, CornerRadius::same(5), pal.hover);
                    icons::paint(ui.painter(), cr.shrink(5.0), Icon::Close, pal.text);
                } else {
                    ui.painter().circle_filled(cr.center(), 4.0, if *conflict { pal.warning } else { pal.modified });
                }
            } else if resp.hovered() || active || close_resp.hovered() {
                if close_resp.hovered() {
                    ui.painter().rect_filled(cr, CornerRadius::same(5), pal.selected);
                }
                icons::paint(ui.painter(), cr.shrink(5.0), Icon::Close, if close_resp.hovered() { pal.text } else { pal.text_dim });
            }
            if close_resp.clicked() || resp.middle_clicked() {
                to_close = Some(i);
            } else if resp.clicked() {
                to_activate = Some(i);
            }
            widgets::context_popup(&resp, &pal).show(|ui| {
                if widgets::menu_row(ui, &pal, Some(Icon::Close), tr("Close"), "Ctrl+F4").clicked() {
                    to_close = Some(i);
                    ui.close();
                }
                if widgets::menu_row(ui, &pal, None, tr("Close Other Tabs"), "").clicked() {
                    to_activate = Some(i);
                    self.pending_close_others = true;
                    ui.close();
                }
                ui.separator();
                if widgets::menu_row(ui, &pal, Some(Icon::Columns), tr("Split Right"), "").clicked() {
                    split_request = Some((i, Some(true)));
                    ui.close();
                }
                if widgets::menu_row(ui, &pal, None, tr("Split Down"), "").clicked() {
                    split_request = Some((i, Some(false)));
                    ui.close();
                }
                if is_split && widgets::menu_row(ui, &pal, None, tr("Unsplit"), "").clicked() {
                    split_request = Some((i, None));
                    ui.close();
                }
                ui.separator();
                if widgets::menu_row(ui, &pal, Some(Icon::Copy), tr("Copy Path"), "").clicked() {
                    if let Some(p) = &self.docs[i].path {
                        ctx.copy_text(p.to_string_lossy().into_owned());
                    }
                    ui.close();
                }
                if widgets::menu_row(ui, &pal, Some(Icon::FolderSearch), tr("Reveal in File Manager"), "").clicked() {
                    if let Some(p) = self.docs[i].path.clone() {
                        crate::input::reveal_in_file_manager(&p);
                    }
                    ui.close();
                }
            });
            x += w + 2.0;

        }
        if let Some(i) = to_activate {
            self.show_doc(i);
            self.editor_focus = true;
        }
        match split_request {
            Some((i, Some(vertical))) => {
                self.show_doc(i);
                self.split_editor(vertical);
            }
            Some((_, None)) => self.unsplit(),
            None => {}
        }
        if self.pending_close_others {
            self.pending_close_others = false;
            self.run_command(ctx, "file.close_others");
        }
        if let Some(i) = to_close {
            self.request_close_doc(i);
        }
    }

    pub fn git_color(&self, k: ide_core::git::ChangeKind) -> Color32 {
        use ide_core::git::ChangeKind::*;
        let p = &self.pal;
        match k {
            Modified | Renamed => p.git_modified,
            Added => p.git_added,
            Untracked => p.git_untracked,
            Deleted => p.text_dim,
            Conflicted => p.error,
        }
    }

    // ------------------------------------------------------------------ breadcrumbs

    pub fn draw_breadcrumbs(&mut self, ui: &mut egui::Ui, idx: usize) {
        let pal = self.pal;
        let def_label = self.docs.get_mut(idx).and_then(|d| {
            let caret = d.ed.caret();
            lisp_syntax::outline::definition_at(d.defs(), caret).map(|def| format!("{} {}", def.operator, def.name))
        });
        let Some(d) = self.docs.get(idx) else { return };
        let mut parts: Vec<String> = Vec::new();
        match (&d.path, self.project_root()) {
            (Some(p), Some(root)) if p.starts_with(root) => {
                parts.push(self.project.as_ref().map(|x| x.name.clone()).unwrap_or_default());
                parts.extend(ide_core::workspace::relative(root, p).split('/').map(str::to_string));
            }
            (Some(p), _) => parts.push(p.to_string_lossy().into_owned()),
            (None, _) => parts.push(d.name()),
        }
        if let Some(l) = def_label {
            parts.push(l);
        }
        let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), CRUMB_H), Sense::hover());
        ui.painter().rect_filled(r, CornerRadius::ZERO, pal.editor_bg);
        let mut x = r.min.x + 16.0;
        let font = fonts::ui(12.0);
        let n = parts.len();
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == n;
            let g = ui.painter().layout_no_wrap(part.clone(), font.clone(), if last { pal.text } else { pal.text_dim });
            ui.painter().galley(Pos2::new(x, r.center().y - g.size().y / 2.0), g.clone(), pal.text);
            x += g.size().x;
            if !last {
                icons::paint(ui.painter(), Rect::from_min_size(Pos2::new(x + 4.0, r.center().y - 5.0), Vec2::splat(10.0)), Icon::ChevronRight, pal.text_dim);
                x += 20.0;
            }
        }
        self.draw_preview_switch(ui, r, idx);
    }

    // ------------------------------------------------------------------ status bar

    pub fn draw_status_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let pal = self.pal;
        ui.horizontal_centered(|ui| {
            ui.add_space(14.0);
            if let Some(b) = self.git.branch.clone() {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                icons::paint(ui.painter(), r, Icon::Branch, pal.text_dim);
                ui.label(RichText::new(b).color(pal.text_dim).font(fonts::ui(12.0)));
                // how far the branch is from the one it follows: to pull (a click updates), to push
                if let Some(up) = self.git.upstream.clone() {
                    if up.behind > 0 {
                        let resp = ui.add(egui::Label::new(RichText::new(format!("\u{2193}{}", up.behind)).color(pal.accent).font(fonts::semibold(12.0))).sense(Sense::click()));
                        if resp.on_hover_text(i18n::fmt("{0} new commit(s) on {1} - click to update", &[&up.behind, &up.name])).clicked() {
                            self.run_command(ctx, "git.pull");
                        }
                    }
                    if up.ahead > 0 {
                        ui.label(RichText::new(format!("\u{2191}{}", up.ahead)).color(pal.text_dim).font(fonts::ui(12.0))).on_hover_text(i18n::fmt("{0} commit(s) not pushed to {1}", &[&up.ahead, &up.name]));
                    }
                }
                ui.add_space(8.0);
            }
            if self.base_is_local() {
                ui.label(RichText::new(i18n::fmt("diff vs {}", &[&self.base_label()])).color(pal.accent).font(fonts::ui(12.0)));
                ui.add_space(8.0);
            }
            if !self.status.is_empty() {
                ui.label(RichText::new(self.status.clone()).color(pal.text_dim).font(fonts::ui(12.0)));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(14.0);
                ui.spacing_mut().item_spacing.x = 18.0;
                let small = |t: String| RichText::new(t).color(pal.text_dim).font(fonts::ui(12.0));
                let info = self.doc().filter(|d| d.diff.is_none()).map(|d| {
                    let (line, col) = d.ed.line_col(d.ed.caret());
                    let sel = if d.ed.has_selection() { format!(" ({} chars)", d.ed.selected_text().chars().count()) } else { String::new() };
                    (format!("{}:{}{}", line + 1, col + 1, sel), d.ed.language().map_or(d.ed.dialect().name(), |l| l.name()).to_string(), d.ed.line_ending)
                });
                if let Some((pos, dialect, eol)) = info {
                    if ui.add(egui::Label::new(small(pos)).sense(Sense::click())).on_hover_text(tr("Go to Line (Ctrl+G)")).clicked() {
                        self.run_command(ctx, "nav.goto_line");
                    }
                    ui.label(small(dialect));
                    ui.label(small(tr("2 spaces").into()));
                    ui.label(small("UTF-8".into()));
                    // the line endings the file is written with, with a menu to change them (as in VS Code)
                    let resp = ui.add(egui::Label::new(small(eol.label().into())).sense(Sense::click())).on_hover_text(tr("Line endings of the file (LF or CRLF) - click to change"));
                    let mut pick = None;
                    widgets::menu_popup(&resp, &pal).show(|ui| {
                        widgets::menu_caption(ui, &pal, tr("Line endings"));
                        for (le, id) in [(LineEnding::Lf, "edit.eol_lf"), (LineEnding::CrLf, "edit.eol_crlf")] {
                            if widgets::menu_row(ui, &pal, (eol == le).then_some(Icon::Check), le.label(), "").clicked() {
                                pick = Some(id);
                                ui.close();
                            }
                        }
                    });
                    if let Some(id) = pick {
                        self.run_command(ctx, id);
                    }
                }
                if self.lisp_enabled() && (self.doc().is_some_and(|d| d.ed.is_lisp()) || self.repl.session.is_some()) {
                let (txt, color) = if self.repl.starting {
                    (tr("REPL starting...").to_string(), pal.warning)
                } else if self.repl.ready {
                    let busy = if self.repl.busy.is_empty() { "" } else { tr(" (busy)") };
                    (format!("{}{}", self.repl.package.to_lowercase(), busy), pal.ok)
                } else if self.lisp.is_none() {
                    (tr("No Lisp found").to_string(), pal.error)
                } else {
                    (tr("REPL off").to_string(), pal.text_dim)
                };
                let resp = ui.add(egui::Label::new(small(txt)).sense(Sense::click())).on_hover_text(tr("Toggle REPL (Alt+8)"));
                let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, color);
                if resp.clicked() {
                    self.run_command(ctx, "view.repl");
                }
                }
                // where the project is built and run, with a menu to switch it
                self.draw_env_chip(ui);
                // the background jobs (indexing, search), as in JetBrains IDEs: a caption and a thin bar
                for job in self.progress.snapshot() {
                    widgets::progress_bar_opt(ui, &pal, job.fraction, 120.0);
                    ui.label(small(job.title));
                }
            });
        });
    }

    // ------------------------------------------------------------------ toasts

    pub fn draw_toasts(&mut self, ctx: &egui::Context) {
        if let Some(details) = self.error_details.clone() {
            let mut open = true;
            egui::Window::new(tr("Error details")).id(egui::Id::unique("error_details"))
                .open(&mut open).default_width(640.0).max_width((ctx.content_rect().width() - 32.0).max(200.0))
                .show(ctx, |ui| {
                    if ui.button(tr("Copy full error")).clicked() { ctx.copy_text(details.clone()); }
                    egui::ScrollArea::both().max_height(ctx.content_rect().height() * 0.55).show(ui, |ui| {
                        let mut text = details.as_str();
                        ui.add(egui::TextEdit::multiline(&mut text).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
                    });
                });
            if !open { self.error_details = None; }
        }
        let pal = self.pal;
        let screen = ctx.content_rect();
        let mut y = screen.max.y - STATUS_H - 16.0;
        for (i, t) in self.toasts.iter().enumerate().rev() {
            let (icon, color) = match t.sev {
                Sev::Error => (Icon::Error, pal.error),
                Sev::Warning => (Icon::Warning, pal.warning),
                Sev::Weak => (Icon::Info, pal.accent),
            };
            let font = fonts::ui(13.5);
            let text = elide(&t.text, 80);
            let g = ctx.fonts_mut(|f| f.layout_no_wrap(text.clone(), font.clone(), pal.text));
            let w = (g.size().x + 68.0).min(620.0);
            let h = 48.0;
            let rect = Rect::from_min_size(Pos2::new(screen.max.x - w - 20.0, y - h), Vec2::new(w, h));
            egui::Area::new(egui::Id::unique(("toast", i))).fixed_pos(rect.min).order(egui::Order::Tooltip).interactable(true).show(ctx, |ui| {
                let p = ui.painter();
                p.rect_filled(rect, CornerRadius::same(12), pal.popup_bg);
                p.rect_filled(Rect::from_min_size(rect.min + Vec2::new(0.0, 10.0), Vec2::new(3.0, h - 20.0)), CornerRadius::same(2), color);
                icons::paint(p, Rect::from_min_size(rect.min + Vec2::new(18.0, 16.0), Vec2::splat(16.0)), icon, color);
                p.text(Pos2::new(rect.min.x + 46.0, rect.center().y), Align2::LEFT_CENTER, text, font, pal.text);
                if ui.allocate_rect(rect, Sense::click()).on_hover_text(&t.text).clicked() { self.error_details = Some(t.text.clone()); }
            });
            y -= h + 10.0;
        }
        if !self.toasts.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
    }
}

/// The icon a command shows in the menus, if it has one.
fn command_icon(id: &str) -> Option<Icon> {
    Some(match id {
        "file.new" => Icon::FilePlus,
        "file.new_project" => Icon::FolderPlus,
        "file.open_project" => Icon::FolderOpen,
        "file.clone" => Icon::FolderGit,
        "file.open_file" => Icon::Blank,
        "file.reopen_last" | "nav.recent_files" => Icon::History,
        "file.reload" | "git.refresh" => Icon::Refresh,
        "file.close_tab" => Icon::Close,
        "file.copy_path" | "edit.copy" => Icon::Copy,
        "file.reveal" | "find.in_files" => Icon::FolderSearch,
        "app.modules" => Icon::Puzzle,
        "app.settings" => Icon::Gear,
        "app.exit" => Icon::Exit,
        "edit.undo" | "git.rollback" => Icon::Undo,
        "edit.redo" => Icon::Redo,
        "edit.cut" => Icon::Cut,
        "edit.paste" => Icon::Paste,
        "find.find" | "nav.search_everywhere" | "nav.find_action" | "find.usages" => Icon::Search,
        "find.replace" | "find.replace_in_files" | "refactor.rename" => Icon::Pencil,
        "view.project" => Icon::Project,
        "view.commit" | "git.commit" => Icon::Commit,
        "view.structure" | "nav.file_structure" => Icon::List,
        "view.database" | "sql.run_statement" | "sql.run_file" => Icon::Database,
        "view.git" | "git.local_commit" => Icon::History,
        "view.repl" | "repl.focus" | "repl.eval" | "repl.eval_last" | "repl.load_file" => Icon::Repl,
        "view.run" | "run.run_file" => Icon::Play,
        "view.problems" | "nav.next_problem" | "nav.prev_problem" => Icon::Warning,
        "view.terminal" => Icon::Terminal,
        "view.split_right" | "view.split_down" | "view.preview_split" => Icon::Columns,
        "view.preview_only" => Icon::Preview,
        "view.preview_code" | "code.reformat" | "code.auto_indent" => Icon::Code,
        "view.hide_all" => Icon::Eye,
        "nav.goto_file" => Icon::Blank,
        "nav.back" => Icon::ArrowLeft,
        "nav.declaration" => Icon::ChevronRight,
        "code.quick_doc" | "code.param_info" => Icon::Info,
        "git.push" => Icon::ArrowUp,
        "git.pull" => Icon::ArrowDown,
        "git.branches" | "git.new_branch" => Icon::Branch,
        "git.merge" | "git.resolve" | "git.compare" => Icon::Merge,
        "git.blame" | "git.file_history" => Icon::History,
        "git.stash" => Icon::Package,
        "git.diff" => Icon::FileDiff,
        "git.stage_file" => Icon::Plus,
        "git.init" => Icon::FolderGit,
        "run.compile_file" | "run.test_system" => Icon::Check,
        "run.stop" => Icon::Stop,
        "run.load_system" => Icon::Package,
        "run.scenarios" => Icon::Script,
        "repl.restart" => Icon::Restart,
        "repl.clear" => Icon::Clear,
        "help.keymap" => Icon::Keyboard,
        "help.about" => Icon::Info,
        _ => return None,
    })
}

pub fn elide(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let t: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{t}...")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflowing_tabs_reveal_the_active_document_and_allow_scrolling_back() {
        let ctx = egui::Context::default();
        fonts::install(&ctx);
        let mut app = App::new(ide_core::settings::Settings::default());
        app.docs = (0..20).map(crate::doc::Doc::untitled).collect();
        let frame = |app: &mut App, width: f32, events| {
            let name = app.docs[app.active].name();
            let mut state = TabStripState::default();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 200.0))), events, ..Default::default() }, |ui| {
                let id = ui.scope_id().with("editor_tab_strip");
                app.draw_tabs(ui, &ctx);
                state = ui.data(|d| d.get_temp::<TabStripState>(id)).unwrap();
                assert!(ui.min_rect().right() <= width + 1.0);
            });
            let visible = output.shapes.iter().any(|s| match &s.shape {
                egui::Shape::Text(t) => t.galley.job.text == name && t.pos.x >= s.clip_rect.left() && t.pos.x < s.clip_rect.right(),
                _ => false,
            });
            output.textures_delta.clear();
            (state, visible)
        };
        let (first, visible) = frame(&mut app, 640.0, vec![]);
        assert!(visible && first.offset == 0.0);
        app.active = 19;
        let (last, visible) = frame(&mut app, 640.0, vec![]);
        assert!(visible && last.offset > 0.0, "new active tab must be visible");
        let (_, visible) = frame(&mut app, 320.0, vec![]);
        assert!(visible, "resizing must keep the active tab in view");
        app.active = 0;
        let (first, visible) = frame(&mut app, 640.0, vec![]);
        assert!(visible && first.offset == 0.0);
        let (scrolled, _) = frame(&mut app, 640.0, vec![egui::Event::PointerMoved(Pos2::new(100.0, 24.0)), egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: Vec2::new(0.0, -100.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::NONE }]);
        assert!(scrolled.offset > 0.0, "wheel over tabs must scroll the strip");
        app.docs.truncate(1);
        let (single, visible) = frame(&mut app, 640.0, vec![]);
        assert!(visible && single.offset == 0.0, "closing tabs must clamp the offset");
    }

    #[test]
    fn elide_keeps_short_and_trims_long() {
        assert_eq!(elide("abc", 5), "abc");
        assert_eq!(elide("abcdefghij", 5), "abcd...");
        assert_eq!(elide("жукжукжук", 4), "жук...");
    }
}
