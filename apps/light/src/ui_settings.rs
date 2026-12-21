//! The Settings dialog: a sidebar of pages and grouped rows (title + description on the left, control on the right).

use crate::scrollbars::FadingScroll as _;
use eframe::egui::{self, Align, Align2, CornerRadius, Key, Margin, Rect, RichText, Sense, Stroke, Vec2, pos2, vec2};
use ide_core::commands;
use ide_core::settings::{AiMode, Language, Theme};

use crate::app::App;
use crate::fonts;
use crate::i18n::{self, tr};
use crate::icons::{self, Icon};
use crate::state::*;
use crate::theme::Palette;
use crate::widgets::{self, TextField};

/// The settings pages; `WSL_PAGE` is the index of the Linux (WSL) one.
pub const PAGES: [(&str, Icon); 10] = [("Appearance", Icon::Palette), ("Editor", Icon::Code), ("Lisp & REPL", Icon::Repl), ("Linux (WSL)", Icon::Linux), ("Modules", Icon::Puzzle), ("Version Control", Icon::Branch), ("Keymap", Icon::Keyboard), ("Project", Icon::Folder), ("Updates", Icon::Download), ("AI", Icon::Sparkle)];
pub const WSL_PAGE: usize = 3;
pub const LISP_PAGE: usize = 2;
/// The settings of the open project (only while one is open).
pub const PROJECT_PAGE: usize = 7;

pub(crate) fn page_visible(page: usize, lisp_enabled: bool) -> bool {
    page < PAGES.len() && (page != LISP_PAGE || lisp_enabled)
}

/// The name of a page in the sidebar: on Linux itself the Linux page is about this computer's developer tools.
fn page_title(page: usize) -> &'static str {
    if page == WSL_PAGE && crate::app_wsl::host_is_linux() { "Linux" } else { PAGES[page].0 }
}

const DIALOG_W: f32 = 860.0;
const DIALOG_H: f32 = 560.0;
const SIDEBAR_W: f32 = 224.0;

/// Rows of one group card; draws a hairline between consecutive rows.
pub(crate) struct Rows {
    n: usize,
}

/// The measures of a row: its least height, the space added around its texts, and how far the texts are moved in from
/// the left (room for a checkbox).
#[derive(Clone, Copy)]
struct Look {
    min_h: f32,
    pad: f32,
    lead: f32,
}

impl Rows {
    /// One settings row: title + description on the left, `control` right-aligned and vertically centred.
    /// `ctrl_w` is the width reserved for the control (the texts wrap before it).
    pub(crate) fn row(&mut self, ui: &mut egui::Ui, pal: &Palette, title: &str, desc: &str, ctrl_w: f32, control: impl FnOnce(&mut egui::Ui)) {
        self.row_sized(ui, pal, (title, desc), ctrl_w, Look { min_h: 56.0, pad: 28.0, lead: 0.0 }, control);
    }

    /// A row of a list of many (the colors of a theme): lower than [`Rows::row`].
    pub(crate) fn slim(&mut self, ui: &mut egui::Ui, pal: &Palette, title: &str, ctrl_w: f32, control: impl FnOnce(&mut egui::Ui)) {
        self.row_sized(ui, pal, (title, ""), ctrl_w, Look { min_h: 44.0, pad: 14.0, lead: 0.0 }, control);
    }

    /// A row with a checkbox in front of its texts: `state` is what the box shows, and the result is whether the box
    /// (or the texts beside it) was clicked.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_row(&mut self, ui: &mut egui::Ui, pal: &Palette, state: ide_core::changes::Check, title: &str, desc: &str, ctrl_w: f32, control: impl FnOnce(&mut egui::Ui)) -> bool {
        let id = ui.next_auto_id();
        let rect = self.row_sized(ui, pal, (title, desc), ctrl_w, Look { min_h: 56.0, pad: 28.0, lead: 32.0 }, control);
        let hit = Rect::from_min_max(rect.min, pos2(rect.max.x - ctrl_w, rect.max.y));
        let resp = ui.interact(hit, id.with("check_row"), Sense::click());
        widgets::checkbox_state(ui.painter(), Rect::from_center_size(pos2(rect.min.x + 10.0, rect.center().y), Vec2::splat(18.0)), state, pal);
        resp.clicked()
    }

    /// The row: `texts` are the title and the description. Returns the rectangle it took.
    fn row_sized(&mut self, ui: &mut egui::Ui, pal: &Palette, texts: (&str, &str), ctrl_w: f32, look: Look, control: impl FnOnce(&mut egui::Ui)) -> Rect {
        let (title, desc) = texts;
        let w = ui.available_width();
        if self.n > 0 {
            let y = ui.cursor().min.y;
            ui.painter().line_segment([pos2(ui.cursor().min.x, y), pos2(ui.cursor().min.x + w, y)], Stroke::new(1.0, pal.border));
        }
        self.n += 1;
        // Stack controls when two columns cannot fit the translated labels.
        let stacked = w < ctrl_w + look.lead + 220.0;
        let text_w = if stacked { w - look.lead } else { w - ctrl_w - 24.0 - look.lead }.max(40.0);
        let tg = ui.painter().layout(title.to_string(), fonts::ui(13.5), pal.text, text_w);
        let dg = (!desc.is_empty()).then(|| ui.painter().layout(desc.to_string(), fonts::ui(11.5), pal.text_dim, text_w));
        let content_h = tg.size().y + dg.as_ref().map_or(0.0, |g| 3.0 + g.size().y);
        let h = (content_h + look.pad).max(look.min_h) + if stacked { 42.0 } else { 0.0 };
        let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let top = rect.min.y + if stacked { look.pad / 2.0 } else { (h - content_h) / 2.0 };
        let th = tg.size().y;
        ui.painter().galley(pos2(rect.min.x + look.lead, top), tg, pal.text);
        if let Some(g) = dg {
            ui.painter().galley(pos2(rect.min.x + look.lead, top + th + 3.0), g, pal.text_dim);
        }
        let ctrl_rect = if stacked {
            Rect::from_min_max(pos2(rect.min.x + look.lead, top + content_h + 8.0), pos2(rect.max.x, rect.max.y - 8.0))
        } else {
            Rect::from_min_max(pos2(rect.max.x - ctrl_w, rect.min.y), rect.max)
        };
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(ctrl_rect).layout(egui::Layout::right_to_left(Align::Center)));
        control(&mut c);
        rect
    }
}

/// A captioned card holding settings rows.
pub(crate) fn group(ui: &mut egui::Ui, pal: &Palette, title: &str, add: impl FnOnce(&mut egui::Ui, &mut Rows)) {
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        widgets::caption(ui, pal, &title.to_uppercase());
    });
    ui.add_space(6.0);
    egui::Frame::new().fill(pal.hover).corner_radius(CornerRadius::same(14)).inner_margin(Margin::symmetric(18, 2)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui, &mut Rows { n: 0 });
    });
    ui.add_space(18.0);
}

impl App {
    pub fn draw_settings(&mut self, ctx: &egui::Context) {
        if !matches!(self.popup, Popup::Settings { .. }) {
            return;
        }
        let pal = self.pal;
        let Popup::Settings { mut lisp_path, mut detected, mut filter, mut page } = std::mem::replace(&mut self.popup, Popup::None) else { return };
        let lisp_enabled = self.lisp_enabled();
        let has_project = self.project.is_some();
        let visible = |i: usize| page_visible(i, lisp_enabled) && (i != PROJECT_PAGE || has_project);
        if !visible(page) {
            page = 0;
        }
        let mut close = ctx.input(|i| i.key_pressed(Key::Escape));
        let mut changed_theme = false;
        let mut redetect = false;
        let mut registry_changed = false;
        let mut open_modules = false;
        let mut exit_for_update = false;
        let screen = ctx.content_rect();
        let (dw, dh) = (DIALOG_W.min(screen.width() - 40.0), DIALOG_H.min(screen.height() - 40.0));
        egui::Area::new(egui::Id::unique("settings")).order(egui::Order::Foreground).anchor(Align2::CENTER_CENTER, Vec2::ZERO).show(ctx, |ui| {
            let r = widgets::glass_frame(&pal).inner_margin(Margin::same(0)).show(ui, |ui| {
                let (full, _) = ui.allocate_exact_size(vec2(dw, dh), Sense::hover());

                // ---------------------------------------------------------------- sidebar
                ui.painter().text(pos2(full.min.x + 28.0, full.min.y + 38.0), Align2::LEFT_CENTER, tr("Settings"), fonts::semibold(18.0), pal.text);
                for (row, (i, (_, icon))) in PAGES.iter().enumerate().filter(|(i, _)| visible(*i)).enumerate() {
                    let name = page_title(i);
                    let r = Rect::from_min_size(pos2(full.min.x + 12.0, full.min.y + 78.0 + row as f32 * 40.0), vec2(SIDEBAR_W - 24.0, 38.0));
                    let resp = ui.interact(r, egui::Id::unique(("settings_page", i)), Sense::click());
                    widgets::row_background(ui, &pal, r.expand2(vec2(8.0, 1.0)), i == page, resp.hovered());
                    let c = if i == page { pal.accent } else { pal.text_dim };
                    icons::paint(ui.painter(), Rect::from_center_size(pos2(r.min.x + 22.0, r.center().y), Vec2::splat(16.0)), *icon, c);
                    ui.painter().text(pos2(r.min.x + 42.0, r.center().y), Align2::LEFT_CENTER, tr(name), if i == page { fonts::semibold(13.5) } else { fonts::ui(13.5) }, if i == page { pal.text } else { pal.text_dim });
                    if resp.clicked() {
                        page = i;
                    }
                }

                // ---------------------------------------------------------------- content
                let content = Rect::from_min_max(pos2(full.min.x + SIDEBAR_W + 8.0, full.min.y), pos2(full.max.x - 28.0, full.max.y));
                ui.painter().text(pos2(content.min.x + 6.0, full.min.y + 38.0), Align2::LEFT_CENTER, tr(page_title(page)), fonts::semibold(16.0), pal.text);
                let close_rect = Rect::from_center_size(pos2(full.max.x - 30.0, full.min.y + 38.0), Vec2::splat(32.0));
                let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(close_rect));
                if widgets::icon_button(&mut cui, &pal, Icon::Close, 32.0, pal.text_dim, tr("Close (Esc)")).clicked() {
                    close = true;
                }
                let body = Rect::from_min_max(pos2(content.min.x, full.min.y + 76.0), pos2(content.max.x, full.max.y - 14.0));
                let mut bui = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(egui::Layout::top_down(Align::Min)));
                egui::ScrollArea::vertical().auto_shrink([false, false]).show_fading(&mut bui, |ui| {
                    ui.set_width(body.width() - 14.0);
                    match page {
                        8 => exit_for_update = self.draw_updates_settings(ui),
                        9 => self.draw_ai_settings(ui),
                        0 => {
                            group(ui, &pal, tr("Theme"), |ui, rows| {
                                rows.row(ui, &pal, tr("Color theme"), tr("Dark, light, or your own with every color set by hand"), 280.0, |ui| {
                                    let cur = match self.settings.theme {
                                        Theme::Dark => 0,
                                        Theme::Light => 1,
                                        Theme::Custom => 2,
                                    };
                                    if let Some(i) = widgets::segmented(ui, &pal, &[tr("Dark"), tr("Light"), tr("Custom")], cur) {
                                        let before = self.settings.theme;
                                        self.settings.theme = [Theme::Dark, Theme::Light, Theme::Custom][i];
                                        // the first time, your theme starts from the look that is on screen
                                        if self.settings.theme == Theme::Custom && self.settings.custom_theme.colors.is_empty() {
                                            self.settings.custom_theme.dark = before != Theme::Light;
                                        }
                                        changed_theme = true;
                                    }
                                });
                                rows.row(ui, &pal, tr("Contrast"), tr("Adjust text, syntax and outlines together. Your custom colors stay saved."), 280.0, |ui| {
                                    if widgets::icon_button(ui, &pal, Icon::Undo, 28.0, pal.text_dim, tr("Reset contrast")).clicked() {
                                        self.settings.theme_contrast = 300;
                                        changed_theme = true;
                                    }
                                    changed_theme |= ui.add(egui::Slider::new(&mut self.settings.theme_contrast, 75..=300).suffix("%")).changed();
                                });
                                rows.row(ui,&pal,tr("Show borders"),tr("Dark outlines around panels and controls"),44.0,|ui| {
                                    let response=widgets::toggle(ui,&pal,&mut self.settings.show_borders);
                                    ui.ctx().data_mut(|data|data.insert_temp(egui::Id::unique("settings_border_toggle"),response.rect));
                                    changed_theme |= response.changed();
                                });
                                if self.settings.theme != Theme::Custom {
                                    ui.add_space(10.0);
                                    crate::ui_theme::sample(ui, &Palette::for_settings(&self.settings));
                                    ui.add_space(12.0);
                                }
                            });
                            if self.settings.theme == Theme::Custom && crate::ui_theme::theme_editor(ui, &pal, &mut self.settings.custom_theme, self.settings.theme_contrast) {
                                changed_theme = true;
                            }
                            group(ui, &pal, tr("File icons"), |ui, rows| {
                                rows.row(ui,&pal,tr("Style"),tr("Colored marks, monochrome marks, or the standard file icon in lists and tabs"),320.0,|ui| {
                                    use ide_core::settings::FileIconStyle;
                                    let styles=[FileIconStyle::Colored,FileIconStyle::Monochrome,FileIconStyle::Standard];
                                    let current=styles.iter().position(|style|*style==self.settings.file_icon_style).unwrap_or(0);
                                    if let Some(index)=widgets::segmented(ui,&pal,&[tr("Colored"),tr("Monochrome"),tr("Standard")],current) {
                                        self.settings.file_icon_style=styles[index];
                                        crate::file_marks::apply(ui.ctx(),styles[index]);
                                    }
                                });
                            });
                            group(ui, &pal, tr("Logo"), |ui, rows| {
                                rows.row(ui, &pal, tr("Logo inside the application"), tr("The light logo suits dark backgrounds, the dark one light ones. Automatic follows the theme inside the window and the system's light or dark setting for the window's icon (taskbar, Dock). Light and Dark never ask the system."), 280.0, |ui| {
                                    use ide_core::settings::LogoStyle;
                                    let styles = [LogoStyle::Auto, LogoStyle::Light, LogoStyle::Dark];
                                    let cur = styles.iter().position(|s| *s == self.settings.logo).unwrap_or(0);
                                    if let Some(i) = widgets::segmented(ui, &pal, &[tr("Automatic"), tr("Light"), tr("Dark")], cur) {
                                        self.settings.logo = styles[i];
                                    }
                                });
                            });
                            group(ui, &pal, tr("Window icon"), |ui, rows| {
                                rows.row(ui, &pal, tr("Taskbar and Dock icon"), tr("The light logo suits dark backgrounds, the dark one light ones. Automatic follows the theme inside the window and the system's light or dark setting for the window's icon (taskbar, Dock). Light and Dark never ask the system."), 280.0, |ui| {
                                    use ide_core::settings::LogoStyle;
                                    let styles = [LogoStyle::Auto, LogoStyle::Light, LogoStyle::Dark];
                                    let cur = styles.iter().position(|s| *s == self.settings.external_logo).unwrap_or(0);
                                    if let Some(i) = widgets::segmented(ui, &pal, &[tr("Automatic"), tr("Light"), tr("Dark")], cur) {
                                        self.settings.external_logo = styles[i];
                                        // ask the system again at once
                                        self.taskbar_probe.read_now();
                                    }
                                });
                            });
                            group(ui, &pal, tr("Language"), |ui, rows| {
                                rows.row(ui, &pal, tr("Interface language"), tr("Menus, dialogs and messages"), 220.0, |ui| {
                                    let labels: Vec<&str> = i18n::LANGUAGES.iter().map(|(_, n)| *n).collect();
                                    let cur = i18n::LANGUAGES.iter().position(|(l, _)| *l == self.settings.language).unwrap_or(0);
                                    if let Some(i) = widgets::segmented(ui, &pal, &labels, cur) {
                                        let lang: Language = i18n::LANGUAGES[i].0;
                                        self.settings.language = lang;
                                        i18n::set(lang);
                                    }
                                });
                            });
                            group(ui, &pal, tr("Font"), |ui, rows| {
                                rows.row(ui, &pal, tr("Editor font size"), tr("JetBrains Mono, in points"), 230.0, |ui| {
                                    widgets::slider(ui, &pal, &mut self.settings.font_size, ide_core::settings::MIN_FONT..=ide_core::settings::MAX_FONT, 1.0);
                                });
                            });
                        }
                        1 => {
                            group(ui, &pal, tr("Display"), |ui, rows| {
                                rows.row(ui, &pal, tr("Line numbers"), tr("Show the gutter with line numbers"), 44.0, |ui| {
                                    widgets::toggle(ui, &pal, &mut self.settings.show_line_numbers);
                                });
                                rows.row(ui, &pal, tr("Whitespace"), tr("Draw dots for spaces and arrows for tabs"), 44.0, |ui| {
                                    widgets::toggle(ui, &pal, &mut self.settings.show_whitespace);
                                });
                                rows.row(ui, &pal, tr("Code overview"), tr("Minimap with changes next to the scrollbar"), 44.0, |ui| {
                                    widgets::toggle(ui, &pal, &mut self.settings.minimap);
                                });
                                rows.row(ui, &pal, tr("Rainbow brackets"), tr("Color parentheses by nesting depth"), 44.0, |ui| {
                                    widgets::toggle(ui, &pal, &mut self.settings.rainbow_brackets);
                                });
                            });
                            group(ui, &pal, tr("Behavior"), |ui, rows| {
                                rows.row(ui, &pal, tr("Automatic completion"), tr("Open the popup while typing"), 44.0, |ui| {
                                    widgets::toggle(ui, &pal, &mut self.settings.auto_popup);
                                });
                            });
                            group(ui, &pal, tr("Project tree"), |ui, rows| {
                                rows.row(ui, &pal, tr("File size and date"), tr("Show beside each file how big it is and when it was last changed"), 44.0, |ui| {
                                    widgets::toggle(ui, &pal, &mut self.settings.show_file_details);
                                });
                            });
                        }
                        2 => {
                            group(ui, &pal, tr("Lisp implementation"), |ui, rows| {
                                rows.row(ui, &pal, tr("SBCL executable"), tr("Leave empty to use the bundled or installed SBCL"), 130.0, |ui| {
                                    if widgets::secondary_button(ui, &pal, tr("Browse...")).clicked()
                                        && let Some(f) = rfd::FileDialog::new().pick_file()
                                    {
                                        lisp_path = f.to_string_lossy().into_owned();
                                        redetect = true;
                                    }
                                });
                                let r = TextField::new(&mut lisp_path).paths(crate::path_completion::Target::local(false)).hint(tr("auto-detect")).icon(Icon::Terminal).show(ui, &pal);
                                if r.lost_focus() {
                                    redetect = true;
                                }
                                ui.add_space(10.0);
                                let (txt, col) = if detected.is_empty() { (tr("No Lisp implementation detected").to_string(), pal.error) } else { (i18n::fmt("Using {}", &[&detected]), pal.ok) };
                                ui.label(RichText::new(txt).color(col).size(12.0));
                                if self.settings.run_env == ide_core::settings::RunEnv::Wsl {
                                    ui.add_space(4.0);
                                    ui.label(RichText::new(tr("Lisp runs in Linux (WSL); the path above is used when you switch back to Windows.")).color(pal.text_dim).size(11.5));
                                    if widgets::secondary_button(ui, &pal, tr("Linux (WSL) settings...")).clicked() {
                                        page = WSL_PAGE;
                                    }
                                }
                                ui.add_space(14.0);
                            });
                        }
                        WSL_PAGE if crate::app_wsl::host_is_linux() => self.draw_host_tools_page(ui),
                        WSL_PAGE => self.draw_wsl_page(ui),
                        PROJECT_PAGE => self.draw_project_page(ui),
                        4 => {
                            group(ui, &pal, tr("Where modules come from"), |ui, rows| {
                                rows.row(ui, &pal, tr("Registry"), tr("A web address or a folder with the list of modules; leave empty for the published one"), 130.0, |ui| {
                                    if widgets::secondary_button(ui, &pal, tr("Browse...")).clicked()
                                        && let Some(d) = rfd::FileDialog::new().pick_folder()
                                    {
                                        self.settings.registry_url = d.to_string_lossy().into_owned();
                                        registry_changed = true;
                                    }
                                });
                                let local=!self.settings.registry_url.contains("://");
                                let field=TextField::new(&mut self.settings.registry_url).hint(tr("the published registry")).icon(Icon::Globe);
                                let field=if local {field.paths(crate::path_completion::Target::local(true))}else{field};
                                let r = field.show(ui, &pal);
                                if r.lost_focus() {
                                    registry_changed = true;
                                }
                                ui.add_space(10.0);
                                let now = match (&self.mods.index_source, &self.mods.index_error) {
                                    (_, Some(e)) => (i18n::fmt("Registry: {}", &[e]), pal.error),
                                    (Some(s), None) => (i18n::fmt("Registry: {}", &[&s.label()]), pal.ok),
                                    (None, None) => (tr("The list of modules has not been loaded yet").to_string(), pal.text_dim),
                                };
                                ui.label(RichText::new(now.0).color(now.1).size(12.0));
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    if widgets::secondary_button(ui, &pal, tr("Check the registry again")).clicked() {
                                        registry_changed = true;
                                    }
                                    if widgets::secondary_button(ui, &pal, tr("Open Modules")).clicked() {
                                        open_modules = true;
                                    }
                                });
                                ui.add_space(14.0);
                            });
                            if let Some(store) = &self.mods.store {
                                group(ui, &pal, tr("Installed modules"), |ui, _| {
                                    ui.label(RichText::new(tr("Modules are kept in this folder; remove one in the Modules tab")).color(pal.text_dim).size(12.0));
                                    ui.add_space(4.0);
                                    ui.label(RichText::new(store.dir().display().to_string()).size(12.5));
                                    ui.add_space(14.0);
                                });
                            }
                            self.draw_lsp_settings(ui);
                        }
                        5 => {
                            group(ui, &pal, tr("Remote changes"), |ui, rows| {
                                rows.row(ui, &pal, tr("Check for new commits"), tr("Every few minutes, ask the remotes of the project whether there are new commits to pull (a git fetch that never asks for a password)"), 44.0, |ui| {
                                    widgets::toggle(ui, &pal, &mut self.settings.git_auto_fetch);
                                });
                            });
                            group(ui, &pal, tr("Get from Version Control"), |ui, rows| {
                                rows.row(ui, &pal, tr("Default clone directory"), tr("Parent folder for cloned repositories"), 130.0, |ui| {
                                    if widgets::secondary_button(ui, &pal, tr("Browse...")).clicked()
                                        && let Some(d) = rfd::FileDialog::new().pick_folder()
                                    {
                                        self.settings.clone_dir = d.to_string_lossy().into_owned();
                                    }
                                });
                                TextField::new(&mut self.settings.clone_dir).paths(crate::path_completion::Target::local(true)).hint("~/LightProjects").icon(Icon::Folder).show(ui, &pal);
                                ui.add_space(12.0);
                                if widgets::secondary_button(ui, &pal, tr("Clone a repository...")).clicked() {
                                    self.run_command(ctx, "file.clone");
                                }
                                ui.add_space(14.0);
                            });
                        }
                        _ => {
                            TextField::new(&mut filter).hint(tr("Filter actions")).icon(Icon::Search).show(ui, &pal);
                            ui.add_space(10.0);
                            let f = filter.to_lowercase();
                            for c in commands::COMMANDS.iter().filter(|c| !c.shortcuts.is_empty() && !c.id.starts_with("caret.") && !c.id.starts_with("select.") && (f.is_empty() || c.title.to_lowercase().contains(&f) || tr(c.title).to_lowercase().contains(&f) || c.shortcuts.iter().any(|s| s.to_lowercase().contains(&f)))) {
                                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
                                ui.painter().text(pos2(r.min.x + 6.0, r.center().y), Align2::LEFT_CENTER, tr(c.title), fonts::ui(13.5), pal.text);
                                let mut cr = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::right_to_left(Align::Center)));
                                for s in c.shortcuts.iter().rev() {
                                    widgets::chip(&mut cr, &pal, &commands::display_shortcut(s));
                                }
                            }
                        }
                    }
                });
            });
            widgets::sheen(ui.painter(), r.response.rect, &pal);
        });
        if changed_theme {
            self.theme_changed();
            self.pal.apply(ctx);
        }
        if registry_changed {
            // look at the registry named now
            self.mods.index = None;
            self.mods.index_error = None;
            self.save_settings();
            self.modules_fetch_index();
        }
        if redetect {
            self.settings.lisp_path = lisp_path.clone();
            self.lisp = self.resolve_lisp();
            detected = self.lisp.as_ref().map(|l| l.describe()).unwrap_or_default();
        }
        if open_modules || exit_for_update {
            close = true;
        }
        if close {
            // the hidden folders typed and not applied yet are kept as they are
            self.apply_hidden_draft();
            self.hidden_draft = None;
            self.settings.lisp_path = lisp_path;
            self.lisp = self.resolve_lisp();
            self.save_settings();
            self.editor_focus = true;
            if open_modules {
                self.open_modules_tab();
            }
            if exit_for_update {
                self.run_command(ctx, "app.exit");
            }
        } else {
            self.popup = Popup::Settings { lisp_path, detected, filter, page };
        }
    }
}

/// The lines of the hidden-folders box as patterns: blank lines go, each line is trimmed.
pub(crate) fn hidden_lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

impl App {
    /// The page of the completion-model server: that it does, where it is and what it is called, and the setup the
    /// IDE can download and run on this machine.
    fn draw_ai_settings(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        group(ui, &pal, tr("Inline completion"), |ui, rows| {
            rows.row(ui, &pal, tr("Suggest completions"), tr("After a pause in typing, ask the server how the code could continue and show the answer dimmed after the caret. Tab takes it in."), 44.0, |ui| {
                widgets::toggle(ui, &pal, &mut self.settings.ai_completion.enabled);
            });
            rows.row(ui, &pal, tr("Prompt"), tr("The model is asked as an assistant with firm instructions to answer with code only (what the usual instruct models follow), or with a raw fill-in-the-middle prompt (for the models trained for it)"), 260.0, |ui| {
                let cur = match self.settings.ai_completion.mode {
                    AiMode::Chat => 0,
                    AiMode::Fim => 1,
                };
                if let Some(i) = widgets::segmented(ui, &pal, &[tr("Assistant"), tr("Fill-in-the-middle")], cur) {
                    self.settings.ai_completion.mode = [AiMode::Chat, AiMode::Fim][i];
                }
            });
        });
        self.draw_ai_local(ui, &pal);
        group(ui, &pal, tr("Server"), |ui, rows| {
            rows.row(ui, &pal, tr("Address"), tr("The base address of a server that answers completion requests - a hosted one, or a local one not run by the IDE"), 220.0, |ui| {
                TextField::new(&mut self.settings.ai_completion.endpoint).hint(ide_core::ai::DEFAULT_ENDPOINT).show(ui, &pal);
            });
            rows.row(ui, &pal, tr("Model"), tr("The name of the model the server completes with, the way the server knows it"), 220.0, |ui| {
                TextField::new(&mut self.settings.ai_completion.model).hint(tr("the name the server knows")).show(ui, &pal);
            });
            rows.row(ui, &pal, tr("Access token"), tr("Only for servers that ask for one; a server on this machine usually needs none"), 220.0, |ui| {
                TextField::new(&mut self.settings.ai_completion.api_key).password(true).show(ui, &pal);
            });
        });
        ui.label(RichText::new(tr("Your code is sent to this address and nowhere else: with a server on this machine, nothing leaves the computer.")).color(pal.text_dim).size(12.0));
    }

    /// The setups of the catalog and the server the IDE runs for one of them.
    fn draw_ai_local(&mut self, ui: &mut egui::Ui, pal: &Palette) {
        let installing = self.ai_server.installing.as_ref().map(|j| j.id.clone());
        group(ui, pal, tr("On this machine"), |ui, rows| {
            for entry in ide_core::ai_local::catalog().models.iter() {
                let (id, name) = (entry.id.clone(), entry.name.clone());
                let installed = self.ai_setup_installed(&id);
                let runs_this = self.ai_server_running() && self.settings.ai_completion.model == id;
                let title = format!("{name} · {} · {}", entry.params, entry.quant);
                let desc = format!("{} · {} · {}", ide_core::ai_local::human_bytes(entry.file.size), entry.license, entry.homepage);
                rows.row(ui, pal, &title, &desc, 150.0, |ui| {
                    if installing.as_deref() == Some(id.as_str()) {
                        let fraction = self.ai_server.installing.as_ref().and_then(|j| j.progress.lock().ok().and_then(|p| p.fraction));
                        if let Some(f) = fraction {
                            widgets::progress_bar_opt(ui, pal, Some(f), 110.0);
                            ui.label(RichText::new(format!("{:.0}%", f * 100.0)).size(12.0).color(pal.text_dim));
                        } else {
                            ui.label(RichText::new(tr("Downloading...")).size(12.5).color(pal.text_dim));
                        }
                        if widgets::secondary_button(ui, pal, tr("Cancel")).clicked() {
                            self.ai_install_cancel();
                        }
                    } else if installed {
                        if runs_this {
                            if widgets::secondary_button(ui, pal, tr("Stop")).clicked() {
                                self.ai_server_stop();
                            }
                        } else if widgets::secondary_button(ui, pal, tr("Run")).clicked() {
                            self.ai_server_start(&id);
                        }
                        if widgets::icon_button(ui, pal, Icon::Trash, 28.0, pal.text_dim, tr("Remove the model")).clicked() {
                            self.ai_setup_remove(&id);
                        }
                    } else if widgets::secondary_button(ui, pal, tr("Download")).clicked() {
                        self.ai_ask_install(&id);
                    }
                });
            }
        });
        group(ui, pal, tr("Local server"), |ui, rows| {
            rows.row(ui, pal, tr("Use the local server"), tr("The suggestions go to the server Light downloaded and runs on this machine; the address and the model follow it"), 44.0, |ui| {
                widgets::toggle(ui, pal, &mut self.settings.ai_completion.local);
            });
        });
        // how the server is doing
        if let Some(s) = self.ai_server.server.as_ref() {
            let (text, color) = if s.handle.is_running() && s.ready {
                (i18n::fmt("The server answers on 127.0.0.1:{0}", &[&s.port.to_string()]), pal.ok)
            } else if s.handle.is_running() {
                (tr("The server is starting...").to_string(), pal.text_dim)
            } else {
                (tr("The server has stopped").to_string(), pal.text_dim)
            };
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.painter().circle_filled(pos2(ui.cursor().min.x + 5.0, ui.cursor().min.y + 8.0), 3.5, color);
                ui.label(RichText::new(text).size(12.5).color(pal.text_dim));
            });
            if let Some(failed) = &s.failed {
                ui.add_space(4.0);
                ui.label(RichText::new(failed).size(11.5).color(pal.error).monospace());
            }
        }
    }

    /// The settings of the open project: what its tree, search and Go to File leave out.
    fn draw_project_page(&mut self, ui: &mut egui::Ui) {
        let pal = self.pal;
        let name = self.project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let draft = self.hidden_draft.get_or_insert_with(|| self.project_cfg.hidden.join("\n"));
        let changed = hidden_lines(draft) != self.project_cfg.hidden;
        let mut act: Option<Vec<String>> = None;
        ui.label(RichText::new(i18n::fmt("These settings belong to {} and are kept in your IDE profile, outside the project folder.", &[&name])).color(pal.text_dim).size(12.5));
        ui.add_space(14.0);
        group(ui, &pal, tr("Hidden folders"), |ui, rows| {
            rows.row(ui, &pal, tr("Folders not shown"), tr("Left out of the project tree, Go to File, Find in Files and the search for definitions. One per line: a name hides every folder of that name, a path starting with / only that one, and * matches anything (*.log)."), 150.0, |ui| {
                if widgets::secondary_button(ui, &pal, tr("Reset")).on_hover_text(tr("The folders of the coding agents (.claude, .codex, .cursor...)")).clicked() {
                    act = Some(crate::app_env::default_hidden());
                }
            });
            widgets::text_area(ui, &pal, draft, tr("nothing is hidden"), 190.0, Some(egui::Id::unique("project_hidden_folders")));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add_enabled_ui(changed, |ui| {
                    if widgets::primary_button(ui, &pal, tr("Apply")).clicked() {
                        act = Some(hidden_lines(draft));
                    }
                });
                if changed {
                    ui.label(RichText::new(tr("Not applied yet")).color(pal.text_dim).size(12.0));
                }
            });
            ui.add_space(14.0);
        });
        if let Some(list) = act {
            self.hidden_draft = Some(list.join("\n"));
            self.set_hidden_folders(list);
        }
    }

    /// Keep the hidden folders typed on the Project page when they differ from the project's.
    pub(crate) fn apply_hidden_draft(&mut self) {
        let Some(d) = &self.hidden_draft else { return };
        let list = hidden_lines(d);
        if self.project.is_some() && list != self.project_cfg.hidden {
            self.set_hidden_folders(list);
        }
    }

    /// Hide a folder of the tree from now on (as a path from the root, so that only it goes).
    pub fn hide_folder(&mut self, path: &std::path::Path) {
        let Some(root) = self.project_root() else { return };
        let rel = ide_core::workspace::relative(root, path);
        if rel.is_empty() {
            return;
        }
        let pattern = format!("/{rel}");
        let mut list = self.project_cfg.hidden.clone();
        if !list.contains(&pattern) {
            list.push(pattern);
        }
        self.hidden_draft = None;
        self.set_hidden_folders(list);
        self.toast(i18n::fmt("{} is hidden. Show it again in Settings > Project.", &[&rel]), crate::editor_view::Sev::Weak);
    }
}

#[cfg(test)]
mod row_layout_tests {
    use super::*;

    #[test]
    fn long_linux_labels_and_controls_fit_narrow_and_wide_rows() {
        for width in [300.0, 400.0, 560.0] {
            let ctx = egui::Context::default();
            fonts::install(&ctx);
            let pal = Palette::for_settings(&ide_core::settings::Settings::default());
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.set_width(width);
                let mut control_rect = Rect::NOTHING;
                let row = Rows { n: 0 }.row_sized(ui, &pal,
                    ("Среда разработки Linux", "Инструменты разработки и терминал запускаются в выбранном дистрибутиве Linux."),
                    250.0, Look { min_h: 56.0, pad: 28.0, lead: 0.0 }, |ui| {
                        control_rect = widgets::secondary_button(ui, &pal, "Установить Ubuntu").rect;
                    });
                assert!(row.contains_rect(control_rect), "control outside row at {width}: {control_rect:?} / {row:?}");
            });
            output.textures_delta.clear();
        }
    }
}
