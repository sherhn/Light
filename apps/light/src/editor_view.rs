//! The code editor widget: painting (highlighting, selection, caret, gutter, folds, change markers)
//! and mouse handling. Keyboard input is dispatched centrally by the app through the command registry.

use std::collections::HashSet;

use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Shape, Stroke, Vec2, text::LayoutJob};
use ide_core::diff::{Mark, MarkKind};
use ide_core::editor::Editor;
use lisp_syntax::highlight::{Span, highlight};

use crate::folding::{self, FoldKey, Region};
use crate::icons::{self, Icon};
use crate::theme::Palette;

fn word_occurrences<'a>(ed: &'a Editor, line: &'a str, line_start: usize, word: &'a str) -> impl Iterator<Item=(usize,usize)> + 'a {
    line.match_indices(word).filter_map(move |(start,_)| {
        let range=(line_start+start,line_start+start+word.len());
        (ed.identifier_range_at(range.0+word.chars().next()?.len_utf8())==range).then_some(range)
    })
}

#[cfg(test)]
mod occurrence_tests {
    use super::*;
    #[test]
    fn highlights_whole_identifiers_with_unicode_and_exact_case() {
        let ed=Editor::new("prime prime_count Prime prime2 prime\nчисло число2 число",lisp_syntax::Dialect::CommonLisp);
        let text=ed.text();
        assert_eq!(word_occurrences(&ed,text,0,"prime").collect::<Vec<_>>(),vec![(0,5),(31,36)]);
        let offset=text.find("число").unwrap();
        let ranges=word_occurrences(&ed,&text[offset..],offset,"число").collect::<Vec<_>>();
        assert_eq!(ranges.len(),2);
        for (start,end) in ranges { assert_eq!(&text[start..end],"число"); }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sev {
    Error,
    Warning,
    Weak,
}

#[derive(Clone, Debug)]
pub struct Marker {
    pub start: usize,
    pub end: usize,
    pub sev: Sev,
    pub msg: String,
}

#[derive(Default)]
pub struct ViewState {
    pub scroll: Vec2,
    pub scroll_to_caret: bool,
    pub last_input_time: f64,
    spans: Option<(u64, Vec<Span>)>,
    regions: Option<(u64, Vec<Region>)>,
    max_cols: Option<(u64, usize)>,
    pub last_viewport_lines: usize,
    pub last_text_rect: Option<Rect>,
    pressed_word: Option<(u64, (usize, usize))>,
    highlighted_word: Option<(u64, (usize, usize))>,
    /// Visible whole-word occurrences: byte range and whether it contains the caret.
    pub word_highlights: Vec<(usize, usize, bool)>,
    /// The (fractional) source line at the top of the view, as of the last frame.
    pub top_line_f: f32,
    /// Scroll so that this (fractional) source line is at the top (used to keep a preview beside the code in step).
    pub scroll_to_line_f: Option<f32>,
}


impl ViewState {
    pub fn invalidate_syntax(&mut self) {
        self.spans = None;
        self.regions = None;
    }

    /// How the character at `offset` was coloured last (comment, string...), if it was drawn.
    pub fn class_at(&self, offset: usize) -> Option<lisp_syntax::highlight::Class> {
        let (_, spans) = self.spans.as_ref()?;
        let i = spans.partition_point(|s| s.end <= offset);
        spans.get(i).filter(|s| s.start <= offset).map(|s| s.class)
    }
}

pub struct ViewCfg<'a> {
    pub pal: &'a Palette,
    pub font_size: f32,
    pub line_numbers: bool,
    pub whitespace: bool,
    pub rainbow: bool,
    pub focused: bool,
    pub markers: &'a [Marker],
    pub find: &'a [(usize, usize)],
    pub find_current: Option<usize>,
    pub git_marks: &'a [Mark],
    /// Code overview (minimap) next to the scrollbar.
    pub minimap: bool,
    /// Which document this is: each keeps its own scrolling (a fling or a scroll animation of one tab must not carry
    /// on in the tab shown after it).
    pub doc_id: u64,
    /// Buttons next to the line numbers (run a test, send a request); a document with none has no room for them.
    pub icons: &'a [GutterIcon],
    /// Lines with a background of their own (the two sides of a merge conflict): first and last 0-based line, colour.
    pub line_tints: &'a [(usize, usize, Color32)],
    /// The document can be debugged: a click on a line number sets or clears a breakpoint.
    pub breakpoint_lane: bool,
    /// The 0-based lines with a breakpoint, and how each looks.
    pub breakpoints: &'a [(usize, BreakpointLook)],
    /// What the last coverage report says of the lines: (0-based line, it ran).
    pub coverage: &'a [(usize, bool)],
    /// Blame: a label (when, who) and its colour for every line, shown left of the numbers; empty: none.
    pub annotations: &'a [(String, Color32)],
    /// The completion suggested for the caret, drawn dimmed after it (Tab takes it in). None: nothing to suggest.
    pub ghost: Option<&'a str>,
}

/// How a breakpoint is drawn next to its line number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakpointLook {
    /// A red dot.
    Plain,
    /// It stops only when its condition or hit count says: a dot with a light centre.
    Conditional,
    /// It logs a message and does not stop: a diamond.
    Log,
}

/// A button in the gutter, next to the number of its line.
#[derive(Clone, Debug)]
pub struct GutterIcon {
    /// 0-based line.
    pub line: usize,
    pub icon: Icon,
    pub color: Color32,
    pub tip: String,
}

#[derive(Default)]
pub struct ViewOut {
    pub context_action: Option<&'static str>,
    pub clicked: bool,
    /// Ctrl/Cmd+click target offset (go to declaration).
    pub ctrl_click: Option<usize>,
    /// Screen position just below the caret, for popups.
    pub caret_screen: Option<Pos2>,
    pub hover_offset: Option<usize>,
    /// The character the pointer is exactly over (`None` past the end of a line).
    pub hover_char: Option<usize>,
    /// Where the pointer is.
    pub hover_pos: Option<Pos2>,
    pub text_rect: Option<Rect>,
    /// A fold chevron was clicked.
    pub fold_toggle: Option<FoldKey>,
    /// A change marker in the gutter was clicked: (0-based line, screen position just below that line).
    pub gutter_click: Option<(usize, Pos2)>,
    /// A button of [`ViewCfg::icons`] was clicked: (0-based line, screen position just below it).
    pub icon_click: Option<(usize, Pos2)>,
    /// Where the visible gutter buttons are (0-based line, rectangle).
    pub icon_rects: Vec<(usize, Rect)>,
    /// A line number was clicked in a document that takes breakpoints (0-based line).
    pub breakpoint_click: Option<usize>,
    /// A line number was right-clicked there: edit the breakpoint (0-based line, screen position under it).
    pub breakpoint_menu: Option<(usize, Pos2)>,
    /// A line's blame label was clicked (0-based line).
    pub annotation_click: Option<usize>,
    pub gutter_rect: Option<Rect>,
}

#[allow(clippy::too_many_arguments)]
fn editor_menu_item(ui: &mut egui::Ui, pal: &Palette, label: &'static str, shortcut: &'static str, action: &'static str, enabled: bool, out: &mut ViewOut, rects: &mut Vec<(&'static str, Rect)>) {
    let icon = match action {
        "edit.undo" => Some(Icon::Undo),
        "edit.redo" => Some(Icon::Redo),
        "edit.cut" => Some(Icon::Cut),
        "edit.copy" | "file.copy_path" => Some(Icon::Copy),
        "edit.paste" => Some(Icon::Paste),
        "context.run" => Some(Icon::Play),
        "file.save" | "file.save_as" => Some(Icon::Download),
        "context.rename" => Some(Icon::Pencil),
        "file.reveal" => Some(Icon::FolderSearch),
        "context.delete" => Some(Icon::Trash),
        "context.diff" => Some(Icon::FileDiff),
        "context.stage" => Some(Icon::Plus),
        "context.rollback" => Some(Icon::Undo),
        "git.local_commit" => Some(Icon::History),
        _ => None,
    };
    let response = ui.add_enabled_ui(enabled, |ui| crate::widgets::menu_row(ui, pal, icon, crate::i18n::tr(label), shortcut)).inner;
    rects.push((action, response.rect));
    if response.clicked() { out.context_action = Some(action); ui.close(); }
}

// Gutter, left to right: padding, line numbers, gap, change marker, fold chevron; then the code.
const GUTTER_PAD: f32 = 14.0;
const NUM_GAP: f32 = 10.0;
const MARK_W: f32 = 4.0;
const FOLD_W: f32 = 18.0;
/// The lane of the gutter buttons, between the line numbers and the change markers.
const ICON_W: f32 = 20.0;
const TEXT_PAD: f32 = 6.0;
/// Code overview (minimap): pixels per row and per character.
const MAP_W: f32 = 128.0;
const MAP_ROW: f32 = 5.0;
const MAP_COL: f32 = 2.0;
/// The scrollbar lane at the far right; it also shows problems and search matches in the whole file.
const BAR_W: f32 = 14.0;

/// Screen position of the change marker of display row `row` in a gutter (used by the UI tests to click it).
pub fn gutter_mark_pos(gutter: Rect, scroll_y: f32, font_size: f32, row: usize) -> Pos2 {
    let lh = line_height_for(font_size);
    Pos2::new(gutter.max.x - FOLD_W - MARK_W * 0.5, gutter.min.y + row as f32 * lh - scroll_y + lh * 0.5)
}

pub fn line_height_for(font_size: f32) -> f32 {
    (font_size * 1.62).round()
}

/// Display column of char column `col` in `line` (tabs expand to 4 cells).
pub fn display_col(line: &str, col: usize) -> usize {
    line.chars().take(col).map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

fn char_col_from_display(line: &str, disp: usize) -> usize {
    let mut d = 0;
    for (i, c) in line.chars().enumerate() {
        let w = if c == '\t' { 4 } else { 1 };
        if d + w > disp {
            return i;
        }
        d += w;
    }
    line.chars().count()
}

fn wavy(painter: &egui::Painter, x0: f32, x1: f32, y: f32, color: Color32, width: f32) {
    let mut pts = Vec::new();
    let mut x = x0;
    let mut up = false;
    while x < x1 {
        pts.push(Pos2::new(x, if up { y - 2.0 } else { y }));
        x += 2.0;
        up = !up;
    }
    pts.push(Pos2::new(x1, y));
    if pts.len() >= 2 {
        painter.add(Shape::line(pts, Stroke::new(width, color)));
    }
}

pub fn show(ui: &mut egui::Ui, ed: &mut Editor, state: &mut ViewState, folds: &mut HashSet<FoldKey>, cfg: &ViewCfg) -> ViewOut {
    let pal = cfg.pal;
    let font = FontId::monospace(cfg.font_size);
    let lh = line_height_for(cfg.font_size);
    let cw = ui.fonts_mut(|f| f.glyph_width(&font, 'M')).max(1.0);
    let total_lines = ed.line_count();
    let digits = total_lines.to_string().len().max(3);
    let num_font = FontId::monospace((cfg.font_size * 0.9).round());
    let num_cw = ui.fonts_mut(|f| f.glyph_width(&num_font, '0')).max(1.0);
    let icon_w = if cfg.icons.is_empty() { 0.0 } else { ICON_W };
    let ann_font = FontId::proportional((cfg.font_size * 0.78).round());
    let ann_w = if cfg.annotations.is_empty() { 0.0 } else {
        ui.fonts_mut(|f| cfg.annotations.iter().map(|(t, _)| t.as_str()).collect::<std::collections::HashSet<_>>().into_iter().map(|t| f.layout_no_wrap(t.to_string(), ann_font.clone(), Color32::WHITE).size().x).fold(0.0f32, f32::max)).min(220.0) + 18.0
    };
    let gutter_w = ann_w + icon_w + if cfg.line_numbers { GUTTER_PAD + num_cw * digits as f32 + NUM_GAP + MARK_W + FOLD_W } else { 8.0 + MARK_W + FOLD_W };

    // ---- caches
    let rev = ed.revision();
    if state.spans.as_ref().is_none_or(|(r, _)| *r != rev) {
        let spans = match ed.language_spans() {
            Some(s) => s.as_ref().clone(),
            None => highlight(ed.text(), &ed.parsed()),
        };
        state.spans = Some((rev, spans));
    }
    if state.regions.as_ref().is_none_or(|(r, _)| *r != rev) {
        state.regions = Some((rev, folding::regions(ed)));
    }
    let (spans_rev, spans) = state.spans.take().unwrap_or((0, Vec::new()));
    let (regions_rev, regions) = state.regions.take().unwrap_or((0, Vec::new()));

    // a caret inside a folded form unfolds it
    let (caret_line, caret_col) = ed.line_col(ed.caret());
    for line in [caret_line, ed.line_of(ed.anchor())] {
        if let Some(r) = folding::hidden_by(&regions, folds, line) {
            let key = r.key.clone();
            folds.remove(&key);
        }
    }
    let rows = folding::rows(total_lines, &regions, folds);
    let row_of_line = |line: usize| rows.row_of_line(line);
    if let Some(lf) = state.scroll_to_line_f.take() {
        let line = (lf.max(0.0).floor() as usize).min(total_lines.saturating_sub(1));
        state.scroll.y = ((row_of_line(line) as f32 + lf.max(0.0).fract()) * lh).max(0.0);
    }
    // Folding produces one region per start line in ascending order.
    let region_start = |line: usize| regions.binary_search_by_key(&line, |r| r.start_line).ok().map(|i| &regions[i]);

    let full = ui.available_rect_before_wrap();
    let gutter_rect = Rect::from_min_size(full.min, Vec2::new(gutter_w, full.height()));
    let map_w = if cfg.minimap && full.width() > 520.0 { MAP_W } else { 0.0 };
    // left to right: gutter, code, code overview, scrollbar
    let text_rect = Rect::from_min_max(Pos2::new(full.min.x + gutter_w, full.min.y), Pos2::new(full.max.x - BAR_W - map_w, (full.max.y - BAR_W).max(full.min.y)));
    let map_rect = Rect::from_min_max(Pos2::new(text_rect.max.x, full.min.y), Pos2::new(text_rect.max.x + map_w, full.max.y));
    let vbar = Rect::from_min_max(Pos2::new(full.max.x - BAR_W, full.min.y), full.max);
    let hbar = Rect::from_min_max(Pos2::new(text_rect.min.x, text_rect.max.y), Pos2::new(text_rect.max.x, full.max.y));
    state.last_text_rect = Some(text_rect);
    let mut out = ViewOut { text_rect: Some(text_rect), gutter_rect: Some(gutter_rect), ..Default::default() };

    let text = ed.text();
    let max_cols = match state.max_cols {
        Some((r, c)) if r == rev => c,
        _ => {
            let c = text.lines().map(|l| display_col(l, l.chars().count())).max().unwrap_or(0);
            state.max_cols = Some((rev, c));
            c
        }
    };
    let content_w = (max_cols as f32 + 10.0) * cw + TEXT_PAD;
    let content_h = rows.len() as f32 * lh + text_rect.height() * 0.45;

    let (sel_s, sel_e) = ed.selection();
    let caret = ed.caret();
    let revision = ed.revision();
    let word_range = ed.identifier_range_at(caret);
    if !cfg.focused || sel_s != sel_e || state.highlighted_word != Some((revision, word_range)) {
        state.highlighted_word = None;
    }
    let word = state.highlighted_word
        .map(|_| &text[word_range.0..word_range.1])
        .filter(|word| word.chars().any(|ch| ch.is_alphabetic() || ch == '_'));
    state.word_highlights.clear();
    let bracket = ed.matching_bracket(caret);
    let now = ui.input(|i| i.time);
    let blink_on = ((now - state.last_input_time).max(0.0) * 1.7) as i64 % 2 == 0;

    #[derive(Clone, Copy)]
    enum Act {
        Caret { off: usize, extend: bool },
        Word(usize),
        Line(usize),
    }
    let mut acts: Vec<Act> = Vec::new();

    // code overview (VS Code style): 2 px per row; a file taller than the overview scrolls in it proportionally
    let max_scroll_y = (content_h - text_rect.height()).max(0.0);
    let map_h = rows.len() as f32 * MAP_ROW;
    let map_offset = |scroll_y: f32| if map_h > map_rect.height() && max_scroll_y > 0.0 { (scroll_y / max_scroll_y).clamp(0.0, 1.0) * (map_h - map_rect.height()) } else { 0.0 };
    let slider_h = (text_rect.height() / lh * MAP_ROW).max(12.0);
    let slider_top = |scroll_y: f32| map_rect.min.y + scroll_y / lh * MAP_ROW - map_offset(scroll_y);
    let mut map_resp = None;
    if map_w > 0.0 {
        let resp = ui.interact(map_rect, ui.scope_id().with("minimap"), Sense::click_and_drag());
        let on_slider = |p: Pos2| p.y >= slider_top(state.scroll.y) && p.y <= slider_top(state.scroll.y) + slider_h;
        if let Some(p) = resp.interact_pointer_pos()
            && (resp.clicked() || resp.drag_started())
            && !on_slider(p)
        {
            // jump: the clicked row comes to the middle of the editor
            let row = (p.y - map_rect.min.y + map_offset(state.scroll.y)) / MAP_ROW;
            state.scroll.y = (row * lh - text_rect.height() / 2.0).clamp(0.0, max_scroll_y);
        } else if resp.dragged() {
            // drag the slider: it covers the whole overview height when the file is taller than it
            let travel = if map_h > map_rect.height() { (map_rect.height() - slider_h).max(1.0) } else { MAP_ROW / lh * max_scroll_y.max(1.0) };
            state.scroll.y = (state.scroll.y + resp.drag_delta().y * max_scroll_y / travel.max(1.0)).clamp(0.0, max_scroll_y);
        }
        if resp.is_pointer_button_down_on() || resp.dragged() {
            ui.ctx().request_repaint();
        }
        map_resp = Some(resp);
    }

    // own scrollbars (the built-in one would sit between the code and the overview): dragging or clicking a track
    let max_scroll_x = (content_w - text_rect.width()).max(0.0);
    let vthumb_h = (text_rect.height() / content_h.max(1.0) * vbar.height()).clamp(28.0, vbar.height().max(28.0));
    let hthumb_w = (text_rect.width() / content_w.max(1.0) * hbar.width()).clamp(28.0, hbar.width().max(28.0));
    let vresp = ui.interact(vbar, ui.scope_id().with("vbar"), Sense::click_and_drag());
    if max_scroll_y > 0.0
        && let (true, Some(p)) = (vresp.is_pointer_button_down_on() || vresp.dragged(), vresp.interact_pointer_pos())
    {
        let f = ((p.y - vbar.min.y - vthumb_h / 2.0) / (vbar.height() - vthumb_h).max(1.0)).clamp(0.0, 1.0);
        state.scroll.y = f * max_scroll_y;
        ui.ctx().request_repaint();
    }
    let hresp = ui.interact(hbar, ui.scope_id().with("hbar"), Sense::click_and_drag());
    if max_scroll_x > 0.0
        && let (true, Some(p)) = (hresp.is_pointer_button_down_on() || hresp.dragged(), hresp.interact_pointer_pos())
    {
        let f = ((p.x - hbar.min.x - hthumb_w / 2.0) / (hbar.width() - hthumb_w).max(1.0)).clamp(0.0, 1.0);
        state.scroll.x = f * max_scroll_x;
        ui.ctx().request_repaint();
    }

    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(text_rect).layout(egui::Layout::top_down(egui::Align::Min)));
    child.set_clip_rect(text_rect.intersect(ui.clip_rect()));
    let scroll = egui::ScrollArea::both().min_scrolled_height(0.0).min_scrolled_width(0.0).max_height(text_rect.height()).max_width(text_rect.width()).auto_shrink([false, false]).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).scroll_offset(state.scroll).id_salt(("editor_scroll", cfg.doc_id));
    let mut hover_marker: Option<String> = None;
    let area = scroll.show_viewport(&mut child, |ui, viewport| {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(content_w.max(viewport.width()), content_h.max(viewport.height())), Sense::click_and_drag());
        crate::widgets::context_popup(&resp, pal).show(|ui| {
            ui.set_width(240.0);
            let mut menu_rects: Vec<(&'static str, Rect)> = Vec::new();
            editor_menu_item(ui, pal, "Undo", "Ctrl+Z", "edit.undo", ed.can_undo(), &mut out, &mut menu_rects);
            editor_menu_item(ui, pal, "Redo", "Ctrl+Shift+Z", "edit.redo", ed.can_redo(), &mut out, &mut menu_rects);
            ui.separator();
            for (label, shortcut, action) in [("Cut", "Ctrl+X", "edit.cut"), ("Copy", "Ctrl+C", "edit.copy"), ("Paste", "Ctrl+V", "edit.paste"), ("Select All", "Ctrl+A", "edit.select_all")] {
                editor_menu_item(ui, pal, label, shortcut, action, true, &mut out, &mut menu_rects);
            }
            ui.separator();
            editor_menu_item(ui, pal, "Run Current File", "Ctrl+Shift+F10", "context.run", true, &mut out, &mut menu_rects);
            editor_menu_item(ui, pal, "Save", "Ctrl+S", "file.save", true, &mut out, &mut menu_rects);
            let file = crate::widgets::submenu_row(ui, pal, Some(Icon::Blank), crate::i18n::tr("File"), |ui| {
                ui.set_width(240.0);
                for (label, shortcut, action) in [("Save As...", "Ctrl+Shift+S", "file.save_as"), ("Rename...", "", "context.rename"), ("Copy Path", "", "file.copy_path"), ("Reveal in File Manager", "", "file.reveal")] {
                    editor_menu_item(ui, pal, label, shortcut, action, true, &mut out, &mut menu_rects);
                }
                ui.separator();
                editor_menu_item(ui, pal, "Delete...", "", "context.delete", true, &mut out, &mut menu_rects);
            });
            menu_rects.push(("submenu.file", file.response.rect));
            let git = crate::widgets::submenu_row(ui, pal, Some(Icon::Branch), "Git", |ui| {
                ui.set_width(240.0);
                for (label, action) in [("Show Diff", "context.diff"), ("Stage", "context.stage"), ("Unstage", "context.unstage")] {
                    editor_menu_item(ui, pal, label, "", action, true, &mut out, &mut menu_rects);
                }
                ui.separator();
                editor_menu_item(ui, pal, "Rollback...", "", "context.rollback", true, &mut out, &mut menu_rects);
                ui.separator();
                editor_menu_item(ui, pal, "Create Snapshot", "", "git.local_commit", true, &mut out, &mut menu_rects);
            });
            menu_rects.push(("submenu.git", git.response.rect));
            ui.data_mut(|data| data.insert_temp(egui::Id::unique("editor_context_rects"), menu_rects));
        });
        let painter = ui.painter_at(text_rect);
        // ScrollArea applies wheel input after painting. Keep the gutter and minimap
        // on the same pixel-aligned origin as the text until this frame is complete.
        state.scroll = text_rect.min - rect.min;
        let origin = rect.min + Vec2::new(TEXT_PAD, 0.0);
        let first = ((viewport.min.y / lh).floor().max(0.0)) as usize;
        let last = (((viewport.max.y / lh).ceil()) as usize + 1).min(rows.len());
        state.last_viewport_lines = ((text_rect.height() / lh) as usize).max(1);

        let mut caret_rect = None;
        for row in first..last {
            let line_no = rows.at(row);
            let ls = ed.line_start(line_no);
            let line = ed.line_text(line_no);
            let le = ls + line.len();
            let y = rect.min.y + row as f32 * lh;
            let x0 = origin.x;
            let ncols = line.chars().count();

            if let Some((_, _, tint)) = cfg.line_tints.iter().find(|(a, b, _)| (*a..=*b).contains(&line_no)) {
                painter.rect_filled(Rect::from_min_size(Pos2::new(text_rect.min.x, y), Vec2::new(rect.width().max(text_rect.width()), lh)), CornerRadius::ZERO, *tint);
            }
            // current line highlight
            if line_no == caret_line && sel_s == sel_e {
                painter.rect_filled(Rect::from_min_size(Pos2::new(text_rect.min.x, y), Vec2::new(rect.width().max(text_rect.width()), lh)), CornerRadius::ZERO, pal.current_line);
            }
            // Only scan visible lines, even for very large files. A single click
            // keeps an ordinary caret; the tint is not an editable selection.
            if let Some(word) = word {
                for (start, end) in word_occurrences(ed, line, ls, word) {
                    let active = (start, end) == word_range;
                    state.word_highlights.push((start, end, active));
                    let xa = x0 + display_col(line, line[..start-ls].chars().count()) as f32 * cw;
                    let xb = x0 + display_col(line, line[..end-ls].chars().count()) as f32 * cw;
                    let rect = Rect::from_min_max(Pos2::new(xa,y+1.0),Pos2::new(xb,y+lh-1.0));
                    painter.rect_filled(rect,CornerRadius::ZERO,if active {pal.find_current} else {pal.find_match});
                    if active { painter.rect_stroke(rect,CornerRadius::ZERO,Stroke::new(1.0,pal.accent.gamma_multiply(0.75)),egui::StrokeKind::Inside); }
                }
            }
            // selection background
            if sel_s != sel_e && sel_s <= le && sel_e >= ls {
                let a = sel_s.max(ls) - ls;
                let b = sel_e.min(le) - ls;
                let xa = x0 + display_col(line, line[..a].chars().count()) as f32 * cw;
                let mut xb = x0 + display_col(line, line[..b].chars().count()) as f32 * cw;
                if sel_e > le {
                    xb += cw * 0.6;
                }
                if xb <= xa {
                    xb = xa + 2.0;
                }
                painter.rect_filled(Rect::from_min_max(Pos2::new(xa, y), Pos2::new(xb, y + lh)), CornerRadius::ZERO, pal.selection);
            }
            // find highlights
            for (i, &(fs, fe)) in cfg.find.iter().enumerate() {
                if fe < ls || fs > le {
                    continue;
                }
                let a = fs.max(ls) - ls;
                let b = fe.min(le) - ls;
                let xa = x0 + display_col(line, line[..a].chars().count()) as f32 * cw;
                let xb = x0 + display_col(line, line[..b].chars().count()) as f32 * cw;
                let col = if cfg.find_current == Some(i) { pal.find_current } else { pal.find_match };
                painter.rect_filled(Rect::from_min_max(Pos2::new(xa, y + 2.0), Pos2::new(xb.max(xa + 2.0), y + lh - 2.0)), CornerRadius::same(3), col);
            }
            // matching bracket
            if let Some((a, b)) = bracket {
                for off in [a, b] {
                    if off >= ls && off < le {
                        let xa = x0 + display_col(line, line[..off - ls].chars().count()) as f32 * cw;
                        painter.rect_filled(Rect::from_min_size(Pos2::new(xa - 1.0, y + 2.0), Vec2::new(cw + 2.0, lh - 4.0)), CornerRadius::same(3), pal.match_bracket);
                    }
                }
            }

            // text
            if !line.is_empty() {
                let mut job = LayoutJob::default();
                job.wrap.max_width = f32::INFINITY;
                let mut pos = ls;
                let mut si = spans.partition_point(|s| s.end <= ls);
                let push = |job: &mut LayoutJob, from: usize, to: usize, color: Color32| {
                    if to > from {
                        let t = &text[from..to];
                        let t = if t.contains('\t') { t.replace('\t', "    ") } else { t.to_string() };
                        job.append(&t, 0.0, egui::TextFormat::simple(font.clone(), color));
                    }
                };
                // a comment with a marker in it (TODO, FIXME, INFO...): from the marker on it is coloured and slanted
                let push_comment = |job: &mut LayoutJob, from: usize, to: usize| match ide_core::todo::marker_in(&text[from..to]) {
                    Some((at, kind)) => {
                        push(job, from, from + at, pal.comment);
                        let t = text[from + at..to].replace('\t', "    ");
                        let color = if kind == ide_core::todo::TodoKind::Alert { pal.alert } else { pal.todo };
                        job.append(&t, 0.0, egui::TextFormat { italics: true, ..egui::TextFormat::simple(font.clone(), color) });
                    }
                    None => push(job, from, to, pal.comment),
                };
                while pos < le {
                    if si < spans.len() && spans[si].start < le {
                        let s = &spans[si];
                        let a = s.start.max(pos);
                        if a > pos {
                            push(&mut job, pos, a, pal.plain);
                        }
                        let b = s.end.min(le);
                        if s.class == lisp_syntax::highlight::Class::Comment {
                            push_comment(&mut job, a, b);
                        } else {
                            push(&mut job, a, b, pal.syntax(s.class, s.depth, cfg.rainbow));
                        }
                        pos = b;
                        si += 1;
                    } else {
                        push(&mut job, pos, le, pal.plain);
                        pos = le;
                    }
                }
                let galley = painter.layout_job(job);
                let gy = y + (lh - galley.size().y) / 2.0;
                painter.galley(Pos2::new(x0, gy), galley, pal.plain);
            }

            // folded placeholder
            if let Some(r) = region_start(line_no)
                && folds.contains(&r.key)
            {
                let xe = x0 + display_col(line, ncols) as f32 * cw + 8.0;
                let pill = Rect::from_min_size(Pos2::new(xe, y + 4.0), Vec2::new(32.0, lh - 8.0));
                painter.rect_filled(pill, CornerRadius::same(5), pal.hover);
                for k in 0..3 {
                    painter.circle_filled(Pos2::new(pill.min.x + 9.0 + k as f32 * 7.0, pill.center().y + 2.0), 1.4, pal.text_dim);
                }
            }

            if cfg.whitespace {
                for (i, ch) in line.chars().enumerate() {
                    if ch == ' ' {
                        let x = x0 + display_col(line, i) as f32 * cw + cw * 0.5;
                        painter.circle_filled(Pos2::new(x, y + lh * 0.5), 1.0, pal.whitespace);
                    } else if ch == '\t' {
                        // an arrow across the width the tab takes
                        let (xa, xb) = (x0 + display_col(line, i) as f32 * cw + cw * 0.3, x0 + display_col(line, i + 1) as f32 * cw - cw * 0.3);
                        let my = y + lh * 0.5;
                        let stroke = Stroke::new(1.0, pal.whitespace);
                        painter.line_segment([Pos2::new(xa, my), Pos2::new(xb, my)], stroke);
                        painter.line_segment([Pos2::new(xb - cw * 0.35, my - cw * 0.3), Pos2::new(xb, my)], stroke);
                        painter.line_segment([Pos2::new(xb - cw * 0.35, my + cw * 0.3), Pos2::new(xb, my)], stroke);
                    }
                }
            }

            // problems: a red line under a line with an error, the symbols that break the syntax tinted and a squiggle under them
            let line_end_x = x0 + display_col(line, line.chars().count()) as f32 * cw;
            if cfg.markers.iter().any(|m| m.sev == Sev::Error && m.end >= ls && m.start <= le) {
                painter.hline(x0..=line_end_x.max(x0 + cw), y + lh - 1.0, Stroke::new(1.0, pal.error.gamma_multiply(0.5)));
            }
            for m in cfg.markers {
                if m.end < ls || m.start > le {
                    continue;
                }
                let a = m.start.max(ls).min(le) - ls;
                let b = m.end.min(le).max(m.start.max(ls).min(le)) - ls;
                let ca = line[..a].chars().count();
                let cb = line[..b].chars().count().max(ca + 1);
                let xa = x0 + display_col(line, ca) as f32 * cw;
                let xb = x0 + display_col(line, cb) as f32 * cw;
                let color = match m.sev {
                    Sev::Error => pal.error,
                    Sev::Warning => pal.warning,
                    Sev::Weak => pal.weak_warning,
                };
                let xb = xb.max(xa + cw * 0.6);
                if m.sev == Sev::Error {
                    painter.rect_filled(Rect::from_min_max(Pos2::new(xa, y + 2.0), Pos2::new(xb, y + lh - 2.0)), CornerRadius::same(2), color.gamma_multiply(0.25));
                }
                wavy(&painter, xa, xb, y + lh - 4.0, color, if m.sev == Sev::Error { 1.6 } else { 1.0 });
            }

            if line_no == caret_line {
                let x = x0 + display_col(line, caret_col) as f32 * cw;
                caret_rect = Some(Rect::from_min_size(Pos2::new(x, y + 2.0), Vec2::new(2.0, lh - 4.0)));
            }
        }
        let caret_full = caret_rect.unwrap_or_else(|| {
            let line = ed.line_text(caret_line);
            Rect::from_min_size(Pos2::new(origin.x + display_col(line, caret_col) as f32 * cw, rect.min.y + row_of_line(caret_line) as f32 * lh + 2.0), Vec2::new(2.0, lh - 4.0))
        });
        if cfg.focused && blink_on && caret_rect.is_some() {
            painter.rect_filled(caret_full, CornerRadius::same(1), pal.caret);
        }
        if state.scroll_to_caret {
            ui.scroll_to_rect(caret_full.expand2(Vec2::new(cw * 6.0, lh * 2.0)), None);
            state.scroll_to_caret = false;
        }
        out.caret_screen = Some(Pos2::new(caret_full.min.x, caret_full.max.y + 2.0));

        // the suggestion of the completion model, dimmed, right after the caret: its first line, and how many more
        // lines a Tab would bring in
        if cfg.focused
            && let Some(ghost) = cfg.ghost
            && caret_rect.is_some()
        {
            let mut lines = ghost.split('\n');
            let first = lines.next().unwrap_or("").replace('\t', "    ");
            let extra = lines.count();
            let mut shown = if first.is_empty() && extra > 0 { String::new() } else { first };
            if extra > 0 {
                if !shown.is_empty() {
                    shown.push(' ');
                }
                shown.push_str(&format!("… +{extra}"));
            }
            if !shown.is_empty() {
                let mut job = LayoutJob::default();
                job.wrap.max_width = f32::INFINITY;
                job.append(&shown, 0.0, egui::TextFormat { italics: true, ..egui::TextFormat::simple(font.clone(), pal.text_dim.gamma_multiply(0.65)) });
                let galley = painter.layout_job(job);
                let gy = caret_full.min.y - 2.0 + (lh - galley.size().y) / 2.0;
                painter.with_clip_rect(text_rect).galley(Pos2::new(caret_full.max.x + 2.0, gy), galley, pal.plain);
            }
        }

        // ---------------------------------------------------------------- mouse
        let pos_to_offset = |p: Pos2, ed: &Editor| -> usize {
            let rel = p - origin;
            let row = ((p.y - rect.min.y) / lh).floor().clamp(0.0, (rows.len().max(1) - 1) as f32) as usize;
            let line_no = rows.get(row).unwrap_or(0);
            let line = ed.line_text(line_no);
            let disp = (rel.x / cw + 0.5).floor().max(0.0) as usize;
            ed.offset_of(line_no, char_col_from_display(line, disp))
        };
        let char_at = |p: Pos2, ed: &Editor| -> Option<usize> {
            let row = ((p.y - rect.min.y) / lh).floor();
            if row < 0.0 || row as usize >= rows.len() {
                return None;
            }
            let line_no = rows.at(row as usize);
            let line = ed.line_text(line_no);
            let disp = ((p.x - origin.x) / cw).floor();
            if disp < 0.0 {
                return None;
            }
            let col = char_col_from_display(line, disp as usize);
            (col < line.chars().count()).then(|| ed.offset_of(line_no, col))
        };
        if resp.hovered() {
            let ctrl = ui.input(|i| i.modifiers.command);
            if let Some(hp) = ui.input(|i| i.pointer.hover_pos())
                && text_rect.contains(hp)
            {
                let off = pos_to_offset(hp, ed);
                out.hover_offset = Some(off);
                out.hover_char = char_at(hp, ed);
                out.hover_pos = Some(hp);
                ui.set_cursor_icon(if ctrl { egui::CursorIcon::PointingHand } else { egui::CursorIcon::Text });
                if let Some(m) = cfg.markers.iter().find(|m| m.start <= off && off <= m.end.max(m.start + 1) && !m.msg.is_empty()) {
                    hover_marker = Some(m.msg.clone());
                }
            }
        }
        let pressed = ui.input(|i| i.pointer.primary_pressed());
        if let Some(p) = ui.input(|i| i.pointer.interact_pos())
            && pressed
            && resp.hovered()
            && text_rect.contains(p)
        {
            let off = pos_to_offset(p, ed);
            let (shift, cmd) = ui.input(|i| (i.modifiers.shift, i.modifiers.command));
            out.clicked = true;
            state.last_input_time = now;
            let clicked_word = ed.identifier_range_at(off);
            state.pressed_word = (!shift && !cmd && clicked_word != word_range
                && char_at(p, ed).is_some_and(|ch| (clicked_word.0..clicked_word.1).contains(&ch)))
                .then_some((revision, clicked_word));
            if cmd && !shift {
                out.ctrl_click = Some(off);
            } else {
                acts.push(Act::Caret { off, extend: shift });
            }
        }
        if resp.double_clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            acts.push(Act::Word(pos_to_offset(p, ed)));
        }
        if resp.triple_clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            acts.push(Act::Line(pos_to_offset(p, ed)));
        }
        if resp.dragged()
            && !resp.double_clicked()
            && !resp.triple_clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            state.pressed_word = None;
            acts.push(Act::Caret { off: pos_to_offset(p, ed), extend: true });
            ui.scroll_to_rect(Rect::from_center_size(p, Vec2::splat(4.0)), None);
        }
        if ui.input(|i| i.pointer.primary_released()) {
            let word = state.pressed_word.take();
            if resp.clicked_by(egui::PointerButton::Primary) && !resp.double_clicked() && !resp.triple_clicked()
                && let Some(word) = word
            {
                state.highlighted_word = Some(word);
                ui.ctx().request_repaint();
            }
        }
        if let Some(msg) = hover_marker.take() {
            resp.on_hover_ui_at_pointer(|ui| {
                ui.set_max_width(460.0);
                ui.label(egui::RichText::new(msg).size(12.5));
            });
        }
    });
    {
        let row_f = state.scroll.y.max(0.0) / lh;
        let r = (row_f.floor() as usize).min(rows.len().saturating_sub(1));
        state.top_line_f = rows.at(r) as f32 + row_f.fract();
    }
    for a in acts {
        match a {
            Act::Caret { off, extend } => ed.set_caret(off, extend),
            Act::Word(o) => ed.select_word_at(o),
            Act::Line(o) => ed.select_line_at(o),
        }
    }

    // ---------------------------------------------------------------- gutter
    // same background as the code (JetBrains style); the caret row is highlighted across numbers and code
    let gp = ui.painter_at(gutter_rect);
    let gresp = ui.interact(gutter_rect, ui.scope_id().with("gutter"), Sense::click());
    let hover_gutter = gresp.hovered();
    let first = ((state.scroll.y / lh).floor().max(0.0)) as usize;
    let last = ((((state.scroll.y + gutter_rect.height()) / lh).ceil()) as usize + 1).min(rows.len());
    let mark_x = gutter_rect.max.x - FOLD_W - MARK_W;
    let icon_x = mark_x - 2.0 - icon_w;
    let num_right = icon_x - if icon_w > 0.0 { 4.0 } else { NUM_GAP };
    let fold_x = gutter_rect.max.x - FOLD_W * 0.5;
    for row in first..last {
        let line_no = rows.at(row);
        let y = gutter_rect.min.y + row as f32 * lh - state.scroll.y;
        if line_no == caret_line && sel_s == sel_e {
            gp.rect_filled(Rect::from_min_size(Pos2::new(gutter_rect.min.x, y), Vec2::new(gutter_rect.width(), lh)), CornerRadius::ZERO, pal.current_line);
        }
        if let Some((text, color)) = cfg.annotations.get(line_no) {
            // the same label as the line above is not repeated: a commit's lines read as one block
            let same = line_no > 0 && cfg.annotations.get(line_no - 1).is_some_and(|(t, _)| t == text);
            if !same {
                gp.with_clip_rect(Rect::from_min_size(Pos2::new(gutter_rect.min.x, y), Vec2::new(ann_w - 6.0, lh))).text(Pos2::new(gutter_rect.min.x + 8.0, y + lh * 0.5), Align2::LEFT_CENTER, text, ann_font.clone(), *color);
            }
        }
        if ann_w > 0.0 {
            gp.line_segment([Pos2::new(gutter_rect.min.x + ann_w - 4.0, y), Pos2::new(gutter_rect.min.x + ann_w - 4.0, y + lh)], Stroke::new(1.0, pal.line_number.gamma_multiply(0.25)));
        }
        if let Some((_, look)) = cfg.breakpoints.iter().find(|(l, _)| *l == line_no) {
            let c = Pos2::new(gutter_rect.min.x + ann_w + 8.0, y + lh * 0.5);
            let r = (lh * 0.2).clamp(3.5, 5.5);
            match look {
                BreakpointLook::Plain => {
                    gp.circle_filled(c, r, pal.error);
                }
                BreakpointLook::Conditional => {
                    gp.circle_filled(c, r, pal.error);
                    gp.circle_filled(c, r * 0.42, pal.editor_bg);
                }
                BreakpointLook::Log => {
                    let d = r * 1.15;
                    gp.add(Shape::convex_polygon(vec![Pos2::new(c.x, c.y - d), Pos2::new(c.x + d, c.y), Pos2::new(c.x, c.y + d), Pos2::new(c.x - d, c.y)], pal.warning, Stroke::NONE));
                }
            }
        }
        if cfg.line_numbers {
            let color = if line_no == caret_line { pal.line_number_active } else { pal.line_number };
            gp.text(Pos2::new(num_right, y + lh * 0.5), Align2::RIGHT_CENTER, line_no + 1, num_font.clone(), color);
        }
        if let Some(r) = region_start(line_no) {
            let folded = folds.contains(&r.key);
            if folded || hover_gutter {
                let cr = Rect::from_center_size(Pos2::new(fold_x, y + lh * 0.5), Vec2::splat(12.0));
                icons::paint(&gp, cr, if folded { Icon::ChevronRight } else { Icon::ChevronDown }, pal.line_number);
            }
        }
    }
    let icon_rect = |row: usize| Rect::from_center_size(Pos2::new(icon_x + icon_w * 0.5, gutter_rect.min.y + row as f32 * lh - state.scroll.y + lh * 0.5), Vec2::splat((lh * 0.62).min(15.0)));
    let hover_pos = ui.input(|i| i.pointer.hover_pos());
    for g in cfg.icons {
        let row = row_of_line(g.line);
        if rows.get(row) != Some(g.line) {
            continue;
        }
        let r = icon_rect(row);
        if r.max.y < gutter_rect.min.y || r.min.y > gutter_rect.max.y {
            continue;
        }
        if hover_pos.is_some_and(|p| r.expand(3.0).contains(p)) {
            gp.rect_filled(r.expand(3.0), CornerRadius::same(4), pal.hover);
            ui.set_cursor_icon(egui::CursorIcon::PointingHand);
            let _ = gresp.clone().on_hover_text(&g.tip);
        }
        icons::paint(&gp, r, g.icon, g.color);
        out.icon_rects.push((g.line, r));
    }
    // coverage: a bar at the right edge of the gutter, green where the line ran and red where it did not
    for (line, ran) in cfg.coverage {
        let row = row_of_line(*line);
        if rows.get(row) != Some(*line) {
            continue;
        }
        let y = gutter_rect.min.y + row as f32 * lh - state.scroll.y;
        if y + lh < gutter_rect.min.y || y > gutter_rect.max.y {
            continue;
        }
        let color = if *ran { pal.git_added.gamma_multiply(0.85) } else { pal.error.gamma_multiply(0.85) };
        gp.rect_filled(Rect::from_min_size(Pos2::new(gutter_rect.max.x - 4.0, y + 1.0), Vec2::new(3.0, lh - 2.0)), CornerRadius::same(1), color);
    }
    let mark_color = |k: MarkKind| match k {
        MarkKind::Added => pal.git_added,
        MarkKind::Modified => pal.git_modified,
        MarkKind::Deleted => pal.error,
    };
    for m in cfg.git_marks {
        let row = row_of_line(m.line);
        if rows.get(row) != Some(m.line) {
            continue;
        }
        let y = gutter_rect.min.y + row as f32 * lh - state.scroll.y;
        if y + lh < gutter_rect.min.y || y > gutter_rect.max.y {
            continue;
        }
        match m.kind {
            MarkKind::Deleted => {
                gp.add(Shape::convex_polygon(vec![Pos2::new(mark_x - 1.0, y - 3.5), Pos2::new(mark_x + 6.0, y), Pos2::new(mark_x - 1.0, y + 3.5)], mark_color(m.kind), Stroke::NONE));
            }
            k => {
                gp.rect_filled(Rect::from_min_size(Pos2::new(mark_x, y), Vec2::new(3.5, lh)), CornerRadius::ZERO, mark_color(k));
            }
        }
    }
    // hovering a change marker shows a pointer, clicking it opens the old code; the chevrons fold
    let mark_zone = |p: Pos2| p.x >= mark_x - 4.0 && p.x <= mark_x + MARK_W + 4.0;
    let row_at = |p: Pos2| (((p.y - gutter_rect.min.y + state.scroll.y) / lh).floor().max(0.0)) as usize;
    let marked_line = |p: Pos2| rows.get(row_at(p)).filter(|line| cfg.git_marks.iter().any(|m| m.line == *line));
    if let Some(p) = ui.input(|i| i.pointer.hover_pos())
        && gutter_rect.contains(p)
        && mark_zone(p)
        && marked_line(p).is_some()
    {
        ui.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if cfg.breakpoint_lane
        && gresp.secondary_clicked()
        && let Some(p) = gresp.interact_pointer_pos()
        && p.x < mark_x - 2.0 - icon_w
        && let Some(line) = rows.get(row_at(p))
    {
        let y = gutter_rect.min.y + row_of_line(line) as f32 * lh - state.scroll.y;
        out.breakpoint_menu = Some((line, Pos2::new(gutter_rect.min.x + 4.0, y + lh + 2.0)));
    }
    if gresp.clicked()
        && let Some(p) = gresp.interact_pointer_pos()
    {
        let on_annotation = ann_w > 0.0 && p.x < gutter_rect.min.x + ann_w - 4.0;
        let on_numbers = cfg.breakpoint_lane && !on_annotation && p.x < icon_x.min(mark_x) - 2.0;
        let on_icon = (icon_w > 0.0 && p.x >= icon_x - 2.0 && p.x <= icon_x + icon_w + 1.0).then(|| rows.get(row_at(p))).flatten().filter(|line| cfg.icons.iter().any(|g| g.line == *line));
        if on_annotation && let Some(line) = rows.get(row_at(p)) {
            out.annotation_click = Some(line);
        } else if on_numbers && let Some(line) = rows.get(row_at(p)) {
            out.breakpoint_click = Some(line);
        } else if let Some(line) = on_icon {
            let y = gutter_rect.min.y + row_of_line(line) as f32 * lh - state.scroll.y;
            out.icon_click = Some((line, Pos2::new(icon_x, y + lh + 2.0)));
        } else if p.x > gutter_rect.max.x - FOLD_W {
            if let Some(line) = rows.get(row_at(p))
                && let Some(r) = region_start(line)
            {
                out.fold_toggle = Some(r.key.clone());
            }
        } else if mark_zone(p)
            && let Some(line) = marked_line(p)
        {
            let y = gutter_rect.min.y + row_of_line(line) as f32 * lh - state.scroll.y;
            out.gutter_click = Some((line, Pos2::new(gutter_rect.max.x + 6.0, y + lh + 2.0)));
        }
    }

    // ---------------------------------------------------------------- code overview
    let text_len = ed.text().len();
    if let Some(resp) = &map_resp {
        let mp = ui.painter_at(map_rect);
        let offset = map_offset(state.scroll.y);
        let first = (offset / MAP_ROW).floor().max(0.0) as usize;
        let last = (((offset + map_rect.height()) / MAP_ROW).ceil() as usize + 1).min(rows.len());
        let x0 = map_rect.min.x + 8.0;
        let max_cols = ((map_rect.max.x - 6.0 - x0) / MAP_COL) as usize;
        let mini_font = FontId::monospace(MAP_COL / 0.6);
        for row in first..last {
            let Some(line_no) = rows.get(row) else { continue };
            let ls = ed.line_start(line_no);
            let line = ed.line_text(line_no);
            if line.trim().is_empty() {
                continue;
            }
            let le = ls + line.len();
            let y = map_rect.min.y + row as f32 * MAP_ROW - offset;
            let mut si = spans.partition_point(|s| s.end <= ls);
            while si < spans.len() && spans[si].start < le {
                let sp = &spans[si];
                si += 1;
                let a = sp.start.max(ls) - ls;
                let b = sp.end.min(le) - ls;
                if a > 600 || !line.is_char_boundary(a) || !line.is_char_boundary(b) {
                    break;
                }
                let c0 = display_col(line, line[..a].chars().count());
                if c0 >= max_cols {
                    break;
                }
                if line[a..b].trim().is_empty() {
                    continue;
                }
                let text: String = line[a..b].replace('\t', "    ").chars().take(max_cols - c0).collect();
                mp.text(Pos2::new(x0 + c0 as f32 * MAP_COL, y), Align2::LEFT_TOP, text, mini_font.clone(), pal.syntax(sp.class, sp.depth, cfg.rainbow));
            }
        }
        // changed lines: a thin bar along the left edge of the overview
        for m in cfg.git_marks {
            let row = row_of_line(m.line);
            if rows.get(row) != Some(m.line) {
                continue;
            }
            let y = map_rect.min.y + row as f32 * MAP_ROW - offset;
            if y >= map_rect.min.y - MAP_ROW && y <= map_rect.max.y {
                mp.rect_filled(Rect::from_min_size(Pos2::new(map_rect.min.x + 2.0, y), Vec2::new(2.0, MAP_ROW.max(if m.kind == MarkKind::Deleted { 2.0 } else { MAP_ROW }))), CornerRadius::ZERO, mark_color(m.kind));
            }
        }
        // the visible part of the file
        let hot = resp.hovered() || resp.dragged();
        let top = slider_top(state.scroll.y);
        let fill = if pal.dark { Color32::from_white_alpha(if hot { 22 } else { 11 }) } else { Color32::from_black_alpha(if hot { 22 } else { 11 }) };
        mp.rect_filled(Rect::from_min_size(Pos2::new(map_rect.min.x, top), Vec2::new(map_rect.width(), slider_h)), CornerRadius::ZERO, fill);
    }

    // ---------------------------------------------------------------- scrollbars
    // The vertical lane shows problems and search matches; Git changes stay in the gutter and minimap.
    let vp = ui.painter_at(vbar);
    let n_rows = rows.len().max(1) as f32;
    let ruler_y = |line: usize| vbar.min.y + 4.0 + row_of_line(line) as f32 / n_rows * (vbar.height() - 8.0);
    for &(fs, _) in cfg.find {
        vp.rect_filled(Rect::from_min_size(Pos2::new(vbar.max.x - 6.0, ruler_y(ed.line_of(fs.min(text_len)))), Vec2::new(4.0, 2.0)), CornerRadius::ZERO, pal.find_current);
    }
    for m in cfg.markers {
        let color = match m.sev {
            Sev::Error => pal.error,
            Sev::Warning => pal.warning,
            Sev::Weak => pal.weak_warning,
        };
        vp.rect_filled(Rect::from_min_size(Pos2::new(vbar.max.x - 6.0, ruler_y(ed.line_of(m.start.min(text_len)))), Vec2::new(4.0, 3.0)), CornerRadius::ZERO, color);
    }
    // like every other scrollbar, the handles fade out while the editor is not being used
    let shown = crate::scrollbars::touch(ui.ctx(), ui.scope_id().with("bar_fade"), full, state.scroll, vresp.dragged() || hresp.dragged());
    let thumb = |resp: &egui::Response| {
        let (a, strength) = if resp.dragged() { (70.0, 1.0) } else if resp.hovered() { (50.0, 1.0) } else { (30.0, shown) };
        let a = (a * strength).round() as u8;
        if pal.dark { Color32::from_white_alpha(a) } else { Color32::from_black_alpha(a) }
    };
    if max_scroll_y > 0.0 {
        let f = (state.scroll.y / max_scroll_y).clamp(0.0, 1.0);
        let t = Rect::from_min_size(Pos2::new(vbar.min.x + 4.0, vbar.min.y + 4.0 + f * (vbar.height() - 8.0 - vthumb_h).max(0.0)), Vec2::new(BAR_W - 8.0, (vthumb_h - 8.0).max(16.0)));
        vp.rect_filled(t, CornerRadius::same(3), thumb(&vresp));
    }
    if max_scroll_x > 0.0 {
        let f = (state.scroll.x / max_scroll_x).clamp(0.0, 1.0);
        let t = Rect::from_min_size(Pos2::new(hbar.min.x + 4.0 + f * (hbar.width() - 8.0 - hthumb_w).max(0.0), hbar.min.y + 4.0), Vec2::new((hthumb_w - 8.0).max(16.0), BAR_W - 8.0));
        ui.painter_at(hbar).rect_filled(t, CornerRadius::same(3), thumb(&hresp));
    }
    state.spans = Some((spans_rev, spans));
    state.scroll = area.state.clamped_offset();
    state.regions = Some((regions_rev, regions));
    ui.advance_cursor_after_rect(full);
    out
}

#[cfg(test)]
mod scrollbar_tests {
    use super::*;

    #[test]
    fn wheel_moves_text_and_gutter_together_over_multiple_frames() {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        let pal = Palette::for_settings(&ide_core::settings::Settings::default());
        let mut editor = Editor::new(&"hello\n".repeat(100), lisp_syntax::Dialect::CommonLisp);
        let mut state = ViewState::default();
        let mut folds = HashSet::new();
        let cfg = ViewCfg { pal: &pal, font_size: 14.0, line_numbers: true, whitespace: false, rainbow: false, focused: true, markers: &[], find: &[], find_current: None, git_marks: &[], minimap: false, doc_id: 0, icons: &[], line_tints: &[], breakpoint_lane: false, breakpoints: &[], coverage: &[], annotations: &[], ghost: None };
        let mut positions = Vec::new();
        for frame in 0..9 {
            let mut events = vec![egui::Event::PointerMoved(Pos2::new(150.0, 100.0))];
            if frame == 2 {
                events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: Vec2::new(0.0, -80.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: egui::Modifiers::NONE });
            }
            let before = state.scroll.y;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 300.0))), events, ..Default::default() }, |ui| {
                show(ui, &mut editor, &mut state, &mut folds, &cfg);
            });
            output.textures_delta.clear();
            assert!((state.top_line_f * line_height_for(cfg.font_size) - before).abs() <= 1.0);
            positions.push(state.scroll.y);
        }
        assert!(positions.windows(2).filter(|p| p[1] > p[0]).count() >= 3);
    }

    #[test]
    fn horizontal_scrollbar_drags_without_covering_or_selecting_the_only_line() {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        let pal = Palette::for_settings(&ide_core::settings::Settings::default());
        let mut editor = Editor::new(&"x".repeat(500), lisp_syntax::Dialect::CommonLisp);
        let mut state = ViewState::default();
        let mut folds = HashSet::new();
        let cfg = ViewCfg { pal: &pal, font_size: 14.0, line_numbers: true, whitespace: false, rainbow: false, focused: true, markers: &[], find: &[], find_current: None, git_marks: &[], minimap: false, doc_id: 0, icons: &[], line_tints: &[], breakpoint_lane: false, breakpoints: &[], coverage: &[], annotations: &[], ghost: None };
        let mut track = Pos2::ZERO;
        for frame in 0..6 {
            let position = track + Vec2::new(if frame >= 3 { 80.0 } else { 0.0 }, 0.0);
            let events = match frame {
                2 => vec![egui::Event::PointerMoved(position), egui::Event::PointerButton { pos: position, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }],
                3 => vec![egui::Event::PointerMoved(position)],
                4 => vec![egui::Event::PointerButton { pos: position, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }],
                _ => vec![],
            };
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 64.0))), events, ..Default::default() }, |ui| {
                let full = ui.available_rect_before_wrap();
                let out = show(ui, &mut editor, &mut state, &mut folds, &cfg);
                let text = out.text_rect.unwrap();
                assert!(text.height() >= line_height_for(cfg.font_size));
                assert!(full.bottom() - text.bottom() >= BAR_W - 0.01);
                track = Pos2::new(text.left() + 20.0, text.bottom() + BAR_W / 2.0);
            });
            output.textures_delta.clear();
        }
        assert!(state.scroll.x > 0.0, "scrollbar did not scroll: {:?}", state.scroll);
        assert_eq!(editor.caret(), 0);
        assert!(!editor.has_selection());
    }
}

pub fn link_at(text: &str, offset: usize) -> Option<String> {
    if offset > text.len() || !text.is_char_boundary(offset) { return None; }
    let delimiter = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`');
    let start = text[..offset].rfind(delimiter).map_or(0, |i| i + text[i..].chars().next().unwrap().len_utf8());
    let end = text[offset..].find(delimiter).map_or(text.len(), |i| offset + i);
    let token = &text[start..end];
    let scheme = token.find("https://").or_else(|| token.find("http://"))?;
    let url = token[scheme..].trim_end_matches([')', ']', '}', ',', '.', ';']);
    (offset >= start + scheme && offset < start + scheme + url.len()).then(|| url.to_string())
}

#[cfg(test)]
mod link_tests {
    use super::*;

    #[test]
    fn links_in_code_and_markdown() {
        for text in ["; https://example.org/path?q=1#part", "[site](https://example.org/path?q=1#part).", "\"https://example.org/path?q=1#part\""] {
            let offset = text.find("example").unwrap();
            assert_eq!(link_at(text, offset).as_deref(), Some("https://example.org/path?q=1#part"));
        }
        assert_eq!(link_at("(print value)", 3), None);
        assert_eq!(link_at("λ https://example.org", 1), None);
    }

}

#[cfg(test)]
mod problem_tests {
    use super::*;

    /// Paint two frames of `text` with `markers` and report (a tint behind a symbol, a line under the line).
    fn paint(text: &str, markers: &[Marker]) -> (bool, bool) {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        let pal = Palette::for_settings(&ide_core::settings::Settings::default());
        let mut editor = Editor::new(text, lisp_syntax::Dialect::CommonLisp);
        let mut state = ViewState::default();
        let mut folds = HashSet::new();
        let cfg = ViewCfg { pal: &pal, font_size: 14.0, line_numbers: true, whitespace: false, rainbow: false, focused: true, markers, find: &[], find_current: None, git_marks: &[], minimap: false, doc_id: 0, icons: &[], line_tints: &[], breakpoint_lane: false, breakpoints: &[], coverage: &[], annotations: &[], ghost: None };
        let (mut tint, mut underline) = (false, false);
        for _ in 0..2 {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 200.0))), ..Default::default() }, |ui| {
                show(ui, &mut editor, &mut state, &mut folds, &cfg);
            });
            output.textures_delta.clear();
            tint = false;
            underline = false;
            let mut stack: Vec<&Shape> = output.shapes.iter().map(|c| &c.shape).collect();
            while let Some(shape) = stack.pop() {
                match shape {
                    Shape::Vec(inner) => stack.extend(inner),
                    Shape::Rect(r) if r.fill == pal.error.gamma_multiply(0.25) => tint = true,
                    Shape::LineSegment { stroke, points } if stroke.color == pal.error.gamma_multiply(0.5) && points[0].y == points[1].y => underline = true,
                    _ => {}
                }
            }
        }
        (tint, underline)
    }

    fn marker(sev: Sev) -> [Marker; 1] {
        [Marker { start: 0, end: 1, sev, msg: "Unclosed '('".into() }]
    }

    #[test]
    fn an_error_gets_a_red_line_under_its_line_and_tinted_symbols() {
        assert_eq!(paint("(a b\nok\n", &marker(Sev::Error)), (true, true));
    }

    #[test]
    fn warnings_and_clean_text_get_neither() {
        assert_eq!(paint("(a b\n", &marker(Sev::Warning)), (false, false));
        assert_eq!(paint("(a b)\n", &[]), (false, false));
    }
}
