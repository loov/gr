use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{
    self, Align, CollapsingHeader, Color32, ComboBox, FontFamily, FontId, Galley, Id, Key, Layout,
    Painter, Panel, Pos2, Rect, RichText, Sense, Stroke, TextEdit, Vec2,
};
mod menu;
mod settings;
mod theme;

use egui_extras::{Column, TableBuilder};
use gr::pr::Mark;
use gr::{
    Annotations, Details, Dir, Field, History, Hit, Location, Locations, Mode, Query, RefKind,
    Repo, Rgb, Seg, Visit, Wrap, REMOTE_PREFIX,
};

const ROW_H: f32 = 18.0;
/// Commit list rows hold two lines: subject, then author and date.
const LIST_H: f32 = 2.0 * ROW_H;
/// Horizontal distance between graph lanes.
const LANE_W: f32 = 9.0;
const ID_EDIT: &str = "commit_id";
const FIND_EDIT: &str = "find";
/// The file list floating over the diff.
const FILES: &str = "files";

fn rgb(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// A core colour in the current theme. Colours the theme has no stand-in
/// for are used as is in light mode and get their HSL lightness inverted in
/// dark mode.
fn bg(ui: &egui::Ui, c: Rgb) -> Color32 {
    let dark = ui.visuals().dark_mode;
    if let Some(m) = theme::current(ui.ctx(), dark).and_then(|t| t.map(c)) {
        return m;
    }
    if !dark {
        return rgb(c);
    }
    let (lo, hi) = (c[0].min(c[1]).min(c[2]) as i16, c[0].max(c[1]).max(c[2]) as i16);
    let shift = 255 - hi - lo;
    rgb(c.map(|v| (v as i16 + shift) as u8))
}

/// Like `bg`, but inverted colours are lifted towards white so saturated
/// ones such as pure blue stay readable on a dark background.
fn fg(ui: &egui::Ui, c: Rgb) -> Color32 {
    let dark = ui.visuals().dark_mode;
    let themed = theme::current(ui.ctx(), dark).is_some_and(|t| t.map(c).is_some());
    let col = bg(ui, c);
    if dark && !themed {
        col.lerp_to_gamma(Color32::WHITE, 0.35)
    } else {
        col
    }
}

fn galley(p: &Painter, text: &str, font: FontId, color: Color32) -> Arc<Galley> {
    p.layout_no_wrap(text.to_string(), font, color)
}

fn font(size: f32, bold: bool) -> FontId {
    FontId::new(size, if bold { FontFamily::Name("bold".into()) } else { FontFamily::Proportional })
}

/// Paints a galley vertically centred on `y`.
fn paint_text(p: &Painter, x: f32, y: f32, g: Arc<Galley>, color: Color32) -> f32 {
    let w = g.size().x;
    p.galley(Pos2::new(x, y - g.size().y / 2.0), g, color);
    w
}

/// What `App::keys` does, for the Help menu. Cmd is Ctrl outside macOS.
const SHORTCUTS: &[(&str, &[(&str, &str)])] = &[
    (
        "Commits",
        &[
            ("↑ ↓  p n", "previous, next commit"),
            ("PageUp PageDown", "a page of commits up, down"),
            ("Home End", "first, last commit"),
            ("← z h", "back in the visit history"),
            ("→ x l", "forward in the visit history"),
            ("Cmd+1 … Cmd+9", "go to the first … ninth parent"),
            ("g", "type a commit id, branch or tag to go to"),
            ("Cmd+click a branch or tag", "copy its name"),
            ("Cmd+↑ Cmd+↓", "scroll the list by a commit"),
            ("Cmd+PageUp Cmd+PageDown", "scroll the list by a page"),
            ("Cmd+Home Cmd+End", "scroll the list to the top, bottom"),
        ],
    ),
    (
        "Review",
        &[("k", "mark the commit ok, or unmark it"), ("j", "next commit to review on this branch")],
    ),
    (
        "Find",
        &[
            ("/", "type what to find"),
            ("Enter  Cmd+F", "next match"),
            ("?", "previous match"),
            ("Cmd+G", "next match, without wrapping around"),
            ("Shift+↓ Shift+↑", "next, previous match without wrapping around"),
        ],
    ),
    (
        "Diff",
        &[
            ("Space Backspace", "a page down, up"),
            ("d u", "18 lines down, up"),
            ("f b", "next, previous file"),
        ],
    ),
    (
        "Window",
        &[
            ("r  F5", "reload"),
            ("Cmd+,", "settings"),
            ("Cmd+plus Cmd+minus", "text size"),
            ("Cmd+W  Cmd+Q", "close"),
        ],
    ),
];

struct App {
    repo: Repo,
    locs: Locations,
    notes: Annotations,
    /// Review counts by location (name, id); cleared when notes or
    /// locations change.
    review: ReviewCache,
    /// Graph segments of the rows drawn lately; replaying the lanes for a
    /// row allocates, and a wide graph has thousands of segments on screen.
    segs: HashMap<usize, Vec<Seg>>,
    sel: usize,
    /// The selected commit's details, and as shown: split side by side or not.
    raw: Details,
    details: Details,
    split: bool,
    /// Top of each shown line in the wrapped diff, and the total height;
    /// laid out for `layout`: the width, and the height and wrap width in
    /// chars of the lines beside the file list.
    ys: Vec<f32>,
    layout: Option<(f32, f32, usize)>,
    /// Height of the diff's content: the lines, and room below them to
    /// scroll the last file to the top.
    diff_total: f32,
    /// File list row at the top of the diff, and the list's scroll offset.
    files_cur: usize,
    files_off: f32,
    /// Width of the longest file name, measured once per commit.
    files_widest: Option<f32>,
    /// Diff line to scroll to once the diff is laid out.
    diff_goto: Option<usize>,
    /// Text selected in the diff.
    diff_sel: Option<DiffSel>,
    /// The diff line and side the context menu was opened on.
    diff_menu: Option<(usize, usize)>,
    /// The pull request patch set to show instead of the selected
    /// commit's own, and the one to compare it with.
    patch_set: Option<usize>,
    patch_cmp: Option<usize>,
    history: History,
    id_text: String,
    status: String,
    find_text: String,
    mode: Mode,
    field: Field,
    query: Option<Query>,
    scroll_list: bool,
    diff_scroll: Option<Vec2>,
    // d/u scroll animation: from, to, start time
    diff_anim: Option<(f32, f32, f64)>,
    diff_off: Vec2,
    diff_h: f32,
    /// Left edge of the diff column last frame; the bottom bar lines up with it.
    diff_left: f32,
    list_h: f32,
    list_off: f32,
    list_scroll: Option<f32>,
    /// A git command from the Git menu, running in the background.
    job: Option<std::thread::JoinHandle<Result<(), String>>>,
    /// The OS menu bar; None where the menu is drawn with egui.
    native: Option<menu::Native>,
    settings: settings::Settings,
    watch: gr::Watch,
    /// The keyboard shortcuts window is open.
    shortcuts: bool,
    /// The file whose history is shown, and the log arguments before.
    file_hist: Option<(String, Vec<String>)>,
    /// A reload running in the background.
    loading: Option<Loading>,
    ctx: egui::Context,
}

impl App {
    fn new(
        (repo, locs): (Repo, Locations),
        native: Option<menu::Native>,
        settings: settings::Settings,
        ctx: &egui::Context,
    ) -> App {
        let sel = repo.head_row.unwrap_or(0);
        let watch = {
            let ctx = ctx.clone();
            repo.watch(move || ctx.request_repaint())
        };
        let (notes, status) = match repo.annotations() {
            Ok(n) => (n, String::new()),
            Err(e) => (Annotations::default(), format!("gr.info: {e}")),
        };
        let mut app = App {
            locs,
            notes,
            review: Default::default(),
            segs: Default::default(),
            repo,
            sel,
            // filled by select below
            raw: Default::default(),
            details: Default::default(),
            split: false,
            ys: vec![],
            layout: None,
            diff_total: 0.0,
            files_cur: 0,
            files_off: 0.0,
            files_widest: None,
            diff_goto: None,
            diff_sel: None,
            diff_menu: None,
            patch_set: None,
            patch_cmp: None,
            history: History::default(),
            id_text: String::new(),
            status: String::new(),
            find_text: String::new(),
            mode: Mode::Exact,
            field: Field::All,
            query: None,
            scroll_list: true,
            diff_scroll: None,
            diff_anim: None,
            diff_off: Vec2::ZERO,
            diff_h: 0.0,
            diff_left: 0.0,
            list_h: 0.0,
            list_off: 0.0,
            list_scroll: None,
            job: None,
            native,
            settings,
            watch,
            shortcuts: false,
            loading: None,
            file_hist: None,
            ctx: ctx.clone(),
        };
        app.select(sel);
        // select clears the status, so report a bad gr.info after it
        app.status = status;
        app.carry_marks();
        app
    }

    fn select(&mut self, row: usize) {
        if self.repo.commits.is_empty() {
            return;
        }
        let row = row.min(self.repo.commits.len() - 1);
        if row != self.sel {
            (self.patch_set, self.patch_cmp) = (None, None);
        }
        self.sel = row;
        self.raw =
            self.repo.patch_set_details(row, self.patch_set, self.patch_cmp, &self.settings.diff);
        self.show_details();
        // a reload selects again; keep what is being typed
        if !self.ctx.memory(|m| m.has_focus(Id::unique(ID_EDIT))) {
            self.id_text = self.repo.commits[row].id().to_string();
        }
        self.status.clear();
        self.scroll_list = true;
        self.diff_goto = Some(0);
        // a no-op when revisiting the current history entry
        self.history.push(row);
    }

    /// Shows `raw`, split side by side when `split` says so.
    fn show_details(&mut self) {
        self.details = if self.split { self.raw.clone().split() } else { self.raw.clone() };
        // laid out again on the next frame
        self.layout = None;
        self.files_widest = None;
        // the lines it points at are gone
        self.diff_sel = None;
        self.diff_menu = None;
    }

    fn find(&mut self, dir: Dir, wrap: Wrap) {
        if let Some(q) = &self.query {
            if let Some(r) = self.repo.find(q, Some(self.sel), dir, wrap) {
                self.select(r);
            }
        }
    }

    fn visit(&mut self, v: Option<Visit>) {
        if let Some(v) = v {
            self.select(v.row);
            self.diff_goto = Some(v.line as usize);
        }
    }

    fn back(&mut self) {
        let v = self.history.back();
        self.visit(v);
    }

    fn forward(&mut self) {
        let v = self.history.forward();
        self.visit(v);
    }

    /// Starts reopening the repository; `poll_reload` takes the result.
    fn reload(&mut self) {
        let job = self.repo.reopen();
        self.load(job);
    }

    /// Shows only the commits that touched `file`, or everything again with None.
    fn file_history(&mut self, file: Option<String>) {
        // load would drop the job, leaving file_hist naming a view not shown
        if self.loading.is_some() {
            return;
        }
        let args = match (&file, self.file_hist.take()) {
            (Some(f), prev) => {
                let all = prev.map_or_else(|| self.repo.log_args().to_vec(), |(_, a)| a);
                let args = Repo::file_history_args(&all, f);
                self.file_hist = Some((f.clone(), all));
                args
            }
            (None, Some((_, all))) => all,
            (None, None) => return,
        };
        let job = self.repo.reopen_with(args);
        self.load(job);
    }

    fn load(&mut self, job: impl FnOnce() -> std::io::Result<Repo> + Send + 'static) {
        if self.loading.is_some() {
            return;
        }
        let ctx = self.ctx.clone();
        self.loading = Some(std::thread::spawn(move || {
            let r = job().map(with_locations);
            ctx.request_repaint();
            r
        }));
    }

    fn poll_reload(&mut self) {
        if !self.loading.as_ref().is_some_and(|j| j.is_finished()) {
            return;
        }
        let res = self
            .loading
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("load thread panicked")));
        match res.map(|(repo, locs)| {
            let row = self.repo.place(&repo, self.sel);
            (repo, locs, row)
        }) {
            Ok((repo, locs, row)) => {
                let old = std::mem::replace(&mut self.repo, repo);
                let new = &self.repo;
                self.history.remap(|r| old.commits.get(r).and_then(|c| new.index_of(c.id())));
                self.locs = locs;
                self.review.borrow_mut().clear();
                self.segs.clear();
                // select clears the status, but a failed git command
                // reports through it just before this reload
                let status = std::mem::take(&mut self.status);
                self.select(row);
                self.status = status;
                match self.repo.annotations() {
                    Ok(n) => {
                        self.notes = n;
                        self.carry_marks();
                    }
                    Err(e) => self.status = format!("gr.info: {e}"),
                }
            }
            Err(e) => self.status = e.to_string(),
        }
    }

    /// Starts `git args` in the background; `poll_job` reloads when it ends.
    fn run_git(&mut self, ctx: &egui::Context, args: &'static [&'static str]) {
        if let Some(n) = &self.native {
            n.set_enabled(false);
        }
        let (dir, ctx) = (self.repo.dir.clone(), ctx.clone());
        self.job = Some(std::thread::spawn(move || {
            let out = std::process::Command::new("git")
                .current_dir(dir)
                .args(args)
                // fail instead of waiting for a password nobody can type
                .env("GIT_TERMINAL_PROMPT", "0")
                .stdin(std::process::Stdio::null())
                .output();
            ctx.request_repaint();
            match out {
                Ok(o) if o.status.success() => Ok(()),
                Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                Err(e) => Err(format!("git: {e}")),
            }
        }));
    }

    fn poll_job(&mut self) {
        if !self.job.as_ref().is_some_and(|j| j.is_finished()) {
            return;
        }
        let res =
            self.job.take().unwrap().join().unwrap_or_else(|_| Err("git thread panicked".into()));
        if let Some(n) = &self.native {
            n.set_enabled(true);
        }
        self.reload();
        if let Err(e) = res {
            self.status = e;
        }
    }

    fn scroll_diff(&mut self, y: f32) {
        self.diff_scroll = Some(Vec2::new(self.diff_off.x, y));
    }

    /// Starts (or extends) an eased scroll of the diff by `dy`, stopping at either end.
    fn animate_diff(&mut self, ctx: &egui::Context, dy: f32) {
        let max = (self.diff_total - self.diff_h).max(0.0);
        let to = self.diff_anim.map_or(self.diff_off.y, |a| a.1) + dy;
        self.diff_anim = Some((self.diff_off.y, to.clamp(0.0, max), ctx.input(|i| i.time)));
    }

    /// The diff line at the top of the view.
    fn top_line(&self) -> usize {
        self.ys.partition_point(|&y| y <= self.diff_off.y).saturating_sub(1)
    }

    fn update_query(&mut self) {
        self.query = Query::new(&self.find_text, self.mode, self.field).ok().flatten();
    }

    fn keys(&mut self, ctx: &egui::Context) {
        let cmd = |k| ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, k));
        if cmd(Key::Q) || cmd(Key::W) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if cmd(Key::Comma) {
            self.settings.open = true;
        }
        if cmd(Key::F) {
            self.find(Dir::Down, Wrap::Around);
        }
        if cmd(Key::G) {
            self.find(Dir::Down, Wrap::Stop);
        }
        let list_page = (self.list_h - LIST_H).max(LIST_H);
        if cmd(Key::Home) {
            self.list_scroll = Some(0.0);
        } else if cmd(Key::End) {
            self.list_scroll = Some(self.repo.commits.len() as f32 * LIST_H);
        } else if cmd(Key::ArrowUp) {
            self.list_scroll = Some((self.list_off - LIST_H).max(0.0));
        } else if cmd(Key::ArrowDown) {
            self.list_scroll = Some(self.list_off + LIST_H);
        } else if cmd(Key::PageUp) {
            self.list_scroll = Some((self.list_off - list_page).max(0.0));
        } else if cmd(Key::PageDown) {
            self.list_scroll = Some(self.list_off + list_page);
        }
        let nums = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num8,
            Key::Num9,
        ];
        for (n, k) in nums.into_iter().enumerate() {
            if cmd(k) {
                let parent = self.repo.commits.get(self.sel).and_then(|c| c.parents().nth(n));
                if let Some(r) = parent.and_then(|p| self.repo.index_of(p)) {
                    self.select(r);
                }
            }
        }
        if ctx.input(|i| {
            i.key_pressed(Key::F5) && !(i.modifiers.ctrl || i.modifiers.alt || i.modifiers.command)
        }) {
            self.reload();
        }
        let shift = |k| ctx.input(|i| i.key_pressed(k) && i.modifiers.shift_only());
        if shift(Key::ArrowUp) {
            self.find(Dir::Up, Wrap::Stop);
        } else if shift(Key::ArrowDown) {
            self.find(Dir::Down, Wrap::Stop);
        }
        let page = ((self.list_h / LIST_H) as usize).saturating_sub(1).max(1);
        let last = self.repo.commits.len().saturating_sub(1);
        let pressed = |k| ctx.input(|i| i.key_pressed(k) && i.modifiers.is_none());
        // the arrows still move the list from the find field, but not from
        // the commit id entry, where they would replace what was typed, nor
        // from an open combo box
        let id_edit = ctx.memory(|m| m.has_focus(Id::unique(ID_EDIT)));
        if id_edit || egui::Popup::is_any_open(ctx) {
        } else if pressed(Key::ArrowUp) {
            self.select(self.sel.saturating_sub(1));
        } else if pressed(Key::ArrowDown) {
            self.select((self.sel + 1).min(last));
        } else if pressed(Key::PageUp) {
            self.select(self.sel.saturating_sub(page));
        } else if pressed(Key::PageDown) {
            self.select((self.sel + page).min(last));
        }
        if ctx.text_edit_focused() {
            return;
        }
        // a focused button turns Enter/Space into its own click
        let button = ctx.memory(|m| m.focused()).is_some();
        let diff_page = (self.diff_h - ROW_H).max(ROW_H);
        let typed = |s: &str| {
            ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Text(t) if t == s)))
        };
        // keep the focusing keystroke out of the entry
        let drop_text =
            || ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(_))));
        if pressed(Key::P) {
            self.select(self.sel.saturating_sub(1));
        } else if pressed(Key::N) {
            self.select((self.sel + 1).min(last));
        } else if pressed(Key::K) {
            self.toggle_note("ok");
        } else if pressed(Key::J) {
            self.next_unreviewed();
        } else if pressed(Key::R) {
            self.reload();
        } else if pressed(Key::Home) {
            self.select(0);
        } else if pressed(Key::End) {
            self.select(last);
        } else if pressed(Key::ArrowLeft) || pressed(Key::Z) || pressed(Key::H) {
            self.back();
        } else if pressed(Key::ArrowRight) || pressed(Key::X) || pressed(Key::L) {
            self.forward();
        } else if pressed(Key::Enter) && !button {
            self.find(Dir::Down, Wrap::Around);
        } else if typed("?") {
            self.find(Dir::Up, Wrap::Around);
        } else if typed("/") {
            drop_text();
            ctx.memory_mut(|m| m.request_focus(Id::unique(FIND_EDIT)));
        } else if pressed(Key::G) {
            drop_text();
            self.id_text.clear();
            ctx.memory_mut(|m| m.request_focus(Id::unique(ID_EDIT)));
        } else if pressed(Key::Space) && !button {
            self.scroll_diff(self.diff_off.y + diff_page);
        } else if pressed(Key::Backspace) || pressed(Key::Delete) {
            self.scroll_diff((self.diff_off.y - diff_page).max(0.0));
        } else if pressed(Key::D) {
            self.animate_diff(ctx, 18.0 * ROW_H);
        } else if pressed(Key::U) {
            self.animate_diff(ctx, -18.0 * ROW_H);
        } else if pressed(Key::F) {
            let next = self.details.file_at(self.top_line()) + 1;
            if let Some(&(_, line)) = self.details.files.get(next) {
                self.diff_goto = Some(line);
            }
        } else if pressed(Key::B) {
            let top = self.top_line();
            let prev = self.details.files.iter().rev().map(|f| f.1).find(|&l| l < top);
            self.diff_goto = Some(prev.unwrap_or(0));
        }
    }

    /// Selects the oldest commit not yet ok on the selected commit's branch,
    /// or on the checked out branch when the selection is on none.
    fn next_unreviewed(&mut self) {
        let id = self.repo.commits[self.sel].id();
        let mut branches: Vec<&Location> = self.locs.branches.iter().collect();
        branches.sort_by_key(|b| !b.current);
        let Some(b) = branches
            .iter()
            .find(|b| b.own.iter().any(|o| o == id))
            .or_else(|| branches.iter().find(|b| b.current))
        else {
            return;
        };
        let next = b
            .own
            .iter()
            .filter(|o| !self.notes.has(o, "ok"))
            .filter_map(|o| self.repo.index_of(o))
            .max();
        match next {
            Some(row) => self.select(row),
            None => self.status = format!("{} has no commits left to review", b.name),
        }
    }

    /// Moves ok marks from rewritten commits onto their new versions.
    fn carry_marks(&mut self) {
        let own: std::collections::BTreeSet<&str> =
            self.locs.branches.iter().flat_map(|b| &b.own).map(String::as_str).collect();
        let own: Vec<&str> = own.into_iter().collect();
        self.review.borrow_mut().clear();
        if let Err(e) = self.repo.carry_tag(&mut self.notes, "ok", &own) {
            self.status = format!("gr.info: {e}");
        }
    }

    /// Toggles `tag` on the selected commit.
    fn toggle_note(&mut self, tag: &str) {
        let c = &self.repo.commits[self.sel];
        if c.is_fake() {
            return;
        }
        let id = c.id().to_string();
        self.review.borrow_mut().clear();
        let res = self.notes.toggle(&id, tag).and_then(|set| {
            // the patch id lets the mark follow the commit through a rebase
            let pid =
                if set && tag == "ok" { self.repo.patch_ids(&[&id]).remove(&id) } else { None };
            self.notes.set_value(&id, "patch-id", pid.as_deref())
        });
        if let Err(e) = res {
            self.status = format!("gr.info: {e}");
        }
    }

    fn id_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let label = ui.label("Commit ID:");
            let r = ui
                .add(
                    TextEdit::singleline(&mut self.id_text)
                        .id(Id::unique(ID_EDIT))
                        .font(egui::TextStyle::Monospace)
                        .desired_width(330.0),
                )
                .labelled_by(label.id);
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                match self.repo.resolve(&self.id_text) {
                    Ok(row) => self.select(row),
                    Err(e) => self.status = e,
                }
            }
            if ui.add_enabled(self.history.can_back(), egui::Button::new("←")).clicked() {
                self.back();
            }
            if ui.add_enabled(self.history.can_forward(), egui::Button::new("→")).clicked() {
                self.forward();
            }
            ui.label(format!("Row {} / {}", self.sel + 1, self.repo.commits.len()));
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        // the gear first, so it keeps the right edge
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            if ui.button("⚙").on_hover_text("Settings").clicked() {
                self.settings.open = true;
            }
            ui.separator();
            // in a narrow window the find bar takes a second row instead of
            // running off the edge; the width is that of both bars, measured
            let wide = ui.available_width() >= 1450.0;
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    if self.job.is_some() || self.loading.is_some() {
                        ui.spinner();
                    }
                    if let Some((file, _)) = &self.file_hist {
                        ui.label(RichText::new(format!("History of {file}")).strong());
                        if ui.button("Show All").clicked() {
                            self.file_history(None);
                        }
                        ui.separator();
                    }
                    self.id_bar(ui);
                    if wide {
                        ui.separator();
                        self.find_bar(ui);
                    }
                    self.status_label(ui);
                });
                if !wide {
                    ui.horizontal(|ui| self.find_bar(ui));
                }
            });
        });
    }

    fn status_label(&self, ui: &mut egui::Ui) {
        let err = ui.visuals().error_fg_color;
        ui.add(egui::Label::new(RichText::new(&self.status).color(err)).truncate());
    }

    fn find_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let find = ui.button("Find").clicked();
            if ui.button("↓").clicked() || find {
                self.find(Dir::Down, Wrap::Around);
            }
            if ui.button("↑").clicked() {
                self.find(Dir::Up, Wrap::Around);
            }
            let label = ui.label("commit containing:");
            let r = ui
                .add(
                    TextEdit::singleline(&mut self.find_text)
                        .id(Id::unique(FIND_EDIT))
                        .desired_width(300.0),
                )
                .labelled_by(label.id);
            if r.changed() {
                self.update_query();
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                self.find(Dir::Down, Wrap::Around);
                r.request_focus();
            }
            let (mode, field) = (self.mode, self.field);
            // named for screen readers, which have no label to go by
            let named = |r: egui::Response, name: &'static str| {
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, name))
            };
            let r =
                ComboBox::from_id_salt("mode").selected_text(self.mode.label()).show_ui(ui, |ui| {
                    for m in Mode::ALL {
                        ui.selectable_value(&mut self.mode, m, m.label());
                    }
                });
            named(r.response, "Match");
            let r = ComboBox::from_id_salt("field")
                .selected_text(self.field.label())
                .width(110.0)
                .show_ui(ui, |ui| {
                    for f in Field::ALL {
                        ui.selectable_value(&mut self.field, f, f.label());
                    }
                });
            named(r.response, "Search in");
            if (mode, field) != (self.mode, self.field) {
                self.update_query();
            }
        });
    }

    fn commit_list(&mut self, ui: &mut egui::Ui) {
        let mut clicked = None;
        let scroll_to = std::mem::take(&mut self.scroll_list).then_some(self.sel);
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
        let mut table = TableBuilder::new(ui)
            .id_salt("commits")
            .resizable(true)
            .sense(Sense::click())
            // rows are exactly LIST_H; the paging and scroll maths rely on it
            .cell_margin(egui::Margin::ZERO)
            .animate_scrolling(false)
            .auto_shrink(false)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::remainder().clip(true));
        if let Some(r) = scroll_to {
            // recentre when far off, otherwise move just enough
            let rows = (self.list_h / LIST_H) as usize;
            let list_top = (self.list_off / LIST_H) as usize;
            let (top, bottom) = (list_top.saturating_sub(rows), list_top + 2 * rows);
            let align = if r < top || r > bottom { Some(Align::Center) } else { None };
            table = table.scroll_to_row(r, align);
        } else if let Some(off) = self.list_scroll.take() {
            table = table.vertical_scroll_offset(off);
        }
        let (repo, sel, query, notes) = (&self.repo, self.sel, &self.query, &self.notes);
        let counts = Reviewed { notes, cache: &self.review };
        let segs = &mut self.segs;
        // a few screens' worth of rows
        if segs.len() > 1000 {
            segs.clear();
        }
        let done: std::collections::HashSet<&str> = self
            .locs
            .branches
            .iter()
            .filter(|b| {
                let (d, n) = counts.counts(b);
                n > 0 && d == n
            })
            .map(|b| b.name.as_str())
            .collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let out = table.body(|body| {
            body.rows(LIST_H, repo.commits.len(), |mut row| {
                let i = row.index();
                let c = &repo.commits[i];
                let hit = query.as_ref().map_or(Hit::No, |q| q.hit(c));
                row.set_selected(i == sel);
                let mut label = None;
                row.col(|ui| {
                    label = draw_commit_cell(
                        ui,
                        c,
                        segs.entry(i).or_insert_with(|| repo.segs(i)),
                        hit != Hit::No,
                        notes.has(c.id(), "ok"),
                        &done,
                        repo.pr.as_ref().and_then(|p| p.find(c.id())).map(|(ch, _)| ch.marks()),
                        now,
                    )
                });
                let mut resp = row.response();
                if label.is_some() {
                    let tip = settings::keys(&resp.ctx, "Cmd+click to copy the name");
                    resp = resp.on_hover_text(tip);
                }
                if resp.clicked() {
                    match label.filter(|_| resp.ctx.input(|i| i.modifiers.command)) {
                        Some(name) => resp.ctx.copy_text(name.to_string()),
                        None => clicked = Some(i),
                    }
                }
            });
        });
        self.list_h = out.inner_rect.height();
        self.list_off = out.state.clamped_offset().y;
        if let Some(i) = clicked {
            self.select(i);
        }
    }

    fn diff_view(&mut self, ui: &mut egui::Ui) {
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font(12.0, false), 'x'));
        // the width lines wrap at, clear of the scroll bar
        let w = (ui.available_width() - ui.spacing().scroll.bar_width - 4.0).max(100.0);
        let split = self.settings.split.on(w / char_w);
        if split != self.split {
            // keep the file at the top in view
            let file = self.details.file_at(self.top_line());
            self.split = split;
            self.show_details();
            self.diff_goto = self.details.files.get(file).map(|f| f.1).or(self.diff_goto);
        }
        let (full, half) = (wrap_cols(w, char_w), wrap_cols(w / 2.0, char_w));
        // lines that start beside the file list, where it sits with the diff
        // scrolled to the top, wrap short of it; as of the last frame
        let area = ui.ctx().memory(|m| m.area_rect(Id::unique(FILES)));
        let (beside_h, beside) = area
            .filter(|_| !self.details.files.is_empty())
            .map(|r| {
                let left = ui.max_rect().left();
                (r.bottom() - ui.max_rect().top(), wrap_cols(r.left() - 8.0 - left, char_w))
            })
            .unwrap_or((0.0, full));
        let key = Some((w, beside_h, beside));
        if self.layout != key {
            if self.layout.is_some_and(|(lw, ..)| lw == w) {
                // the file list moved; lay out again once it settles
                ui.ctx().request_repaint();
            }
            self.layout = key;
            let rows = |l: &gr::Line, cols: usize| l.text.chars().count().div_ceil(cols).max(1);
            let mut y = 0.0;
            self.ys = Vec::with_capacity(self.details.lines.len() + 1);
            for l in &self.details.lines {
                self.ys.push(y);
                let n = match &l.right {
                    None => rows(l, if y < beside_h { beside } else { full }),
                    Some(r) => rows(l, half).max(rows(r, half)),
                };
                y += n as f32 * ROW_H;
            }
            self.ys.push(y);
        }
        // a jump to a short last file would otherwise stop at the end of
        // the diff, with an earlier file at the top
        let last_file = self.details.files.last().map_or(0, |f| f.1);
        let total = *self.ys.last().expect("ys ends with the total height");
        self.diff_total = total.max(self.ys[last_file.min(self.ys.len() - 1)] + self.diff_h);
        if let Some(line) = self.diff_goto.take() {
            self.diff_scroll = Some(Vec2::new(0.0, self.ys[line.min(self.ys.len() - 1)]));
        }

        let mut sa = egui::ScrollArea::vertical().id_salt("diff").auto_shrink(false);
        if ui.input(|i| i.smooth_scroll_delta.y != 0.0) || self.diff_scroll.is_some() {
            self.diff_anim = None;
        }
        if let Some((from, to, start)) = self.diff_anim {
            let t = ((ui.input(|i| i.time) - start) / 0.2).min(1.0) as f32;
            // ease-out cubic
            self.diff_scroll = Some(Vec2::new(0.0, from + (to - from) * (1.0 - (1.0 - t).powi(3))));
            if t < 1.0 {
                ui.ctx().request_repaint();
            } else {
                self.diff_anim = None;
            }
        }
        if let Some(off) = self.diff_scroll.take() {
            sa = sa.scroll_offset(off);
        }
        let mut link = None;
        let mut origin = None;
        let (lines, ys) = (&self.details.lines, &self.ys);
        let (sel, menu) = (&mut self.diff_sel, &mut self.diff_menu);
        let height = self.diff_total;
        let out = sa.show_viewport(ui, |ui, view| {
            ui.set_height(height);
            let top = ui.max_rect().min;
            if lines.is_empty() {
                return;
            }
            let wrap = |i: usize| if ys[i] < beside_h { beside } else { full };
            let hit = |p: Pos2, side| diff_hit(lines, ys, p - top, w, char_w, (&wrap, half), side);
            let side_at = |p: Pos2| usize::from(split && p.x - top.x >= w / 2.0);
            let resp = ui.interact(
                Rect::from_min_size(top, Vec2::new(w, height)),
                ui.scope_id().with("diff text"),
                Sense::click_and_drag(),
            );
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
            }
            let shift = ui.input(|i| i.modifiers.shift);
            if resp.drag_started() {
                if let Some(o) = ui.input(|i| i.pointer.press_origin()) {
                    let side = side_at(o);
                    match sel {
                        Some(s) if shift => s.head = hit(o, s.side),
                        _ => {
                            let at = hit(o, side);
                            *sel = Some(DiffSel { side, anchor: at, head: at });
                        }
                    }
                }
            }
            if let (true, Some(s), Some(p)) =
                (resp.dragged(), sel.as_mut(), resp.interact_pointer_pos())
            {
                s.head = hit(p, s.side);
                // past the top or bottom edge, scroll toward the pointer
                let clip = ui.clip_rect();
                let dy = if p.y < clip.top() {
                    clip.top() - p.y
                } else if p.y > clip.bottom() {
                    clip.bottom() - p.y
                } else {
                    0.0
                };
                if dy != 0.0 {
                    ui.scroll_with_delta(Vec2::new(0.0, dy * 0.3));
                    ui.ctx().request_repaint();
                }
            }
            if let (true, Some(p)) = (resp.clicked(), resp.interact_pointer_pos()) {
                match sel {
                    Some(s) if shift => s.head = hit(p, s.side),
                    _ => *sel = None,
                }
            }
            if let (true, Some(p)) = (resp.double_clicked(), resp.interact_pointer_pos()) {
                let side = side_at(p);
                let at = hit(p, side);
                let (a, b) = word_at(side_line(&lines[at.line], side), at.ch);
                *sel = Some(DiffSel {
                    side,
                    anchor: TextPos { line: at.line, ch: a },
                    head: TextPos { line: at.line, ch: b },
                });
            }
            if let (true, Some(p)) = (resp.secondary_clicked(), resp.interact_pointer_pos()) {
                *menu = Some((hit(p, side_at(p)).line, side_at(p)));
            }
            let copy = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
            if copy && !ui.ctx().egui_wants_keyboard_input() {
                if let Some(s) = sel.as_ref().filter(|s| s.anchor != s.head) {
                    ui.ctx().copy_text(s.text(lines));
                }
            }
            let menu_line = menu.map(|(i, side)| side_line(&lines[i], side));
            let numbered = menu_line.is_some_and(|l| l.old > 0 || l.new > 0);
            let has_sel = sel.is_some_and(|s| s.anchor != s.head);
            if numbered || has_sel {
                resp.context_menu(|ui| {
                    if has_sel && ui.button("Copy").clicked() {
                        if let Some(s) = sel.as_ref() {
                            ui.ctx().copy_text(s.text(lines));
                        }
                        ui.close();
                    }
                    if numbered && ui.button("Show Origin of This Line").clicked() {
                        if let (Some((i, _)), Some(l)) = (*menu, menu_line) {
                            origin = Some((i, l.clone()));
                        }
                        ui.close();
                    }
                });
            }
            let hover = resp.hover_pos();
            let first = ys.partition_point(|&y| y <= view.min.y).saturating_sub(1);
            for (i, line) in lines.iter().enumerate().skip(first) {
                if ys[i] >= view.max.y {
                    break;
                }
                let rect = Rect::from_min_size(
                    top + Vec2::new(0.0, ys[i]),
                    Vec2::new(w, ys[i + 1] - ys[i]),
                );
                // a column per side: its rect, line and wrap width in chars
                let cols: Vec<(Rect, &gr::Line, usize)> = match &line.right {
                    None => vec![(rect, line, wrap(i))],
                    Some(right) => {
                        let mid = rect.left() + w / 2.0;
                        vec![
                            (Rect::from_x_y_ranges(rect.left()..=mid, rect.y_range()), line, half),
                            (
                                Rect::from_x_y_ranges(mid..=rect.right(), rect.y_range()),
                                &**right,
                                half,
                            ),
                        ]
                    }
                };
                for (side, (r, l, n)) in cols.into_iter().enumerate() {
                    let chosen = sel.filter(|s| line.right.is_none() || s.side == side);
                    draw_line(ui, r, l, char_w, n, chosen.and_then(|s| s.chars(i, l)));
                    let over = |pos: Pos2| {
                        l.links.iter().find(|k| {
                            char_rects(r, k.chars.clone(), n, char_w).any(|c| c.contains(pos))
                        })
                    };
                    if let Some(k) = hover.filter(|p| r.contains(*p)).and_then(over) {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        if resp.clicked() {
                            link = Some(k.row);
                        }
                    }
                }
                if line.right.is_some() {
                    ui.painter().vline(
                        rect.left() + w / 2.0,
                        rect.y_range(),
                        ui.visuals().widgets.noninteractive.bg_stroke,
                    );
                }
            }
        });
        self.diff_off = out.state.clamped_offset();
        self.history.set_line(self.top_line() as f32);
        self.diff_h = out.inner_rect.height();
        if let Some(row) = link {
            self.select(row);
        }
        if let Some((i, line)) = origin {
            let f = self.details.file_at(i);
            let (file, old) = (&self.details.files[f].0, &self.details.old_names[f]);
            match self.repo.origin(self.sel, file, old, &line) {
                Ok(row) => self.select(row),
                Err(e) => self.status = e,
            }
        }
    }

    /// The file list, floating over the top-right corner of the diff in `diff`.
    fn file_list(&mut self, ctx: &egui::Context, diff: Rect) {
        let cur = self.details.file_at(self.top_line());
        let mut jump = None;
        let mut hist = None;
        let mut list_off = None;
        let h = (self.details.files.len() as f32 * ROW_H).min(diff.height() * 0.4);
        // keep the current file in view as the diff scrolls
        let follow = (cur != self.files_cur).then(|| {
            let y = cur as f32 * ROW_H;
            self.files_off.max(y + ROW_H - h).min(y)
        });
        self.files_cur = cur;
        let files = &self.details.files;
        if files.is_empty() {
            return;
        }
        let widest = *self.files_widest.get_or_insert_with(|| {
            files
                .iter()
                .map(|(name, _)| {
                    ctx.fonts_mut(|f| {
                        f.layout_no_wrap(name.clone(), font(13.0, false), Color32::WHITE).size().x
                    })
                })
                .fold(0.0, f32::max)
        });
        let w = (widest + 8.0).min(diff.width() * 0.4);
        // clear of the diff's vertical scroll bar
        let pos = diff.right_top() + Vec2::new(-18.0, 6.0);
        let id = Id::unique(FILES);
        // see-through once the diff scrolls under it, solid again under the pointer
        let hovered = ctx
            .memory(|m| m.area_rect(id))
            .zip(ctx.input(|i| i.pointer.hover_pos()))
            .is_some_and(|(r, p)| r.contains(p));
        let target = if self.diff_off.y > 0.0 && !hovered { 0.3 } else { 1.0 };
        let opacity = ctx.animate_value_with_time(id, target, 0.15);
        egui::Area::new(id).pivot(egui::Align2::RIGHT_TOP).fixed_pos(pos).show(ctx, |ui| {
            ui.set_opacity(opacity);
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                // the area sizes itself from the last frame, which can cut the last
                // row when the file count changes, so give the height outright
                let mut sa = egui::ScrollArea::vertical()
                    .id_salt("files")
                    .min_scrolled_height(h)
                    .max_height(h);
                if let Some(off) = follow {
                    sa = sa.vertical_scroll_offset(off);
                }
                let out = sa.show_rows(ui, ROW_H, files.len(), |ui, range| {
                    for (i, (name, line)) in
                        files.iter().enumerate().take(range.end).skip(range.start)
                    {
                        let color = ui.visuals().text_color();
                        let g = galley(ui.painter(), name, font(13.0, false), color);
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::new(w, ROW_H), Sense::click());
                        if i == cur {
                            ui.painter().rect_filled(rect, 0.0, ui.visuals().selection.bg_fill);
                        } else if resp.hovered() {
                            let fill = ui.visuals().widgets.hovered.weak_bg_fill;
                            ui.painter().rect_filled(rect, 0.0, fill);
                        }
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        // long names are cut at the list's edge
                        ui.painter().with_clip_rect(rect).galley(
                            Pos2::new(rect.left() + 4.0, rect.center().y - g.size().y / 2.0),
                            g,
                            color,
                        );
                        if resp.clicked() {
                            jump = Some(*line);
                        }
                        if i > 0 {
                            resp.context_menu(|ui| {
                                if ui.button("Show History of This File").clicked() {
                                    hist = Some(name.clone());
                                    ui.close();
                                }
                            });
                        }
                    }
                });
                list_off = Some(out.state.clamped_offset().y);
            });
        });
        if let Some(off) = list_off {
            self.files_off = off;
        }
        if let Some(line) = jump {
            self.diff_goto = Some(line);
        }
        if hist.is_some() {
            self.file_history(hist);
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let mut go = None;
        let cur = self.repo.commits[self.sel].id();
        let l = &self.locs;
        let notes = &Reviewed { notes: &self.notes, cache: &self.review };
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            // (title, entries, nest on '/', open by default)
            for (title, list, nest, open) in [
                ("BRANCHES", &l.branches, true, true),
                ("REMOTES", &l.remotes, true, false),
                ("TAGS", &l.tags, true, false),
                ("STASHES", &l.stashes, false, false),
                ("SUBMODULES", &l.submodules, false, false),
                ("WORKTREES", &l.worktrees, false, false),
            ] {
                let n = if title == "REMOTES" {
                    list.iter()
                        .map(|r| r.name.split('/').next())
                        .collect::<std::collections::HashSet<_>>()
                        .len()
                } else {
                    list.len()
                };
                CollapsingHeader::new(RichText::new(format!("{title} ({n})")).strong())
                    .default_open(open)
                    .show(ui, |ui| {
                        if nest {
                            location_tree(
                                ui,
                                title,
                                list,
                                0,
                                title == "BRANCHES",
                                (cur, notes),
                                &mut go,
                            );
                        } else {
                            for loc in list.iter() {
                                location_row(ui, &loc.name, loc, cur, notes, &mut go);
                            }
                        }
                    });
            }
        });
        if let Some(loc) = go {
            match self.repo.index_of(&loc.id) {
                Some(row) => self.select(row),
                None => self.status = format!("{} is not in this view", loc.name),
            }
        }
    }

    /// For a pull request's commit: buttons for each patch set to show and
    /// to compare with, marked by what changed in each.
    fn patch_set_bar(&mut self, ui: &mut egui::Ui) {
        let Some(pr) = &self.repo.pr else { return };
        let Some((ch, own)) = pr.find(self.repo.commits[self.sel].id()) else { return };
        let set = self.patch_set.filter(|&s| ch.sets[s].is_some()).unwrap_or(own);
        let cmp = self.patch_cmp.filter(|&k| k != set && ch.sets[k].is_some());
        let marks = ch.marks();
        let (mut new_set, mut new_cmp) = (None, None);
        ui.horizontal(|ui| {
            ui.add_space((self.diff_left - ui.cursor().left()).max(0.0));
            ui.label("Patch set:");
            for (k, &m) in marks.iter().enumerate() {
                if m == Mark::Absent {
                    continue;
                }
                let r = ui.selectable_label(k == set, mark_text(ui, k, m));
                if r.on_hover_text(mark_tip(m)).clicked() {
                    new_set = Some(k);
                }
            }
            ui.add_space(12.0);
            ui.label("Compare with:");
            if ui.selectable_label(cmp.is_none(), "Base").clicked() {
                new_cmp = Some(None);
            }
            for (k, &m) in marks.iter().enumerate().take(set) {
                if m == Mark::Absent {
                    continue;
                }
                if ui.selectable_label(Some(k) == cmp, format!("v{}", k + 1)).clicked() {
                    new_cmp = Some(Some(k));
                }
            }
        });
        if let Some(k) = new_set {
            (self.patch_set, self.patch_cmp) = (Some(k), None);
            self.select(self.sel);
        } else if let Some(k) = new_cmp {
            self.patch_cmp = k;
            self.select(self.sel);
        }
    }

    fn diff_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let opts = self.settings.diff.clone();
            let label = ui.label("Lines of context:");
            ui.add(egui::DragValue::new(&mut self.settings.diff.context).range(0..=1000))
                .labelled_by(label.id);
            ui.checkbox(&mut self.settings.diff.ignore_space, "Ignore space change");
            ui.label("Side by side:");
            for m in settings::Split::ALL {
                ui.selectable_value(&mut self.settings.split, m, m.name());
            }
            if opts != self.settings.diff {
                self.select(self.sel);
            }
        });
    }
}

/// Rows of `list` (sorted by name) nested on the '/'-separated segment at `depth`.
/// `at` is the selected commit's id and the review marks.
fn location_tree(
    ui: &mut egui::Ui,
    salt: &str,
    list: &[Location],
    depth: usize,
    open: bool,
    at: (&str, &Reviewed),
    go: &mut Option<Location>,
) {
    let (cur, notes) = at;
    let seg = |l: &Location| l.name.split('/').nth(depth).unwrap_or("").to_string();
    let leaf = |l: &Location| l.name.split('/').count() == depth + 1;
    let mut i = 0;
    while i < list.len() {
        let s = seg(&list[i]);
        if leaf(&list[i]) {
            location_row(ui, &s, &list[i], cur, notes, go);
            i += 1;
            continue;
        }
        // sorted names keep a shared prefix contiguous
        let n = list[i..].iter().take_while(|l| !leaf(l) && seg(l) == s).count();
        let path = list[i].name.split('/').take(depth + 1).collect::<Vec<_>>().join("/");
        CollapsingHeader::new(&s).id_salt((salt, &path)).default_open(open).show(ui, |ui| {
            location_tree(ui, salt, &list[i..i + n], depth + 1, open, at, go);
        });
        i += n;
    }
}

/// Characters that fit across `w`, after the text's left margin.
fn wrap_cols(w: f32, char_w: f32) -> usize {
    (((w - 8.0) / char_w).floor() as usize).max(8)
}

/// Paints `line` into `rect`, wrapped at `cols` chars: background, changed
/// words, the `selected` chars, then its text.
fn draw_line(
    ui: &egui::Ui,
    rect: Rect,
    line: &gr::Line,
    char_w: f32,
    cols: usize,
    selected: Option<std::ops::Range<usize>>,
) {
    let fg = fg(ui, line.style.fg);
    let p = ui.painter().with_clip_rect(rect);
    let left = rect.left() + LINE_PAD;
    if let Some(bg_c) = line.style.bg {
        let bg = bg(ui, bg_c);
        p.rect_filled(rect, 0.0, bg);
        // the changed words in a deeper shade of the line's colour
        for &(s, e) in &line.changed {
            for r in char_rects(rect, s..e, cols, char_w) {
                p.rect_filled(r, 2.0, bg.lerp_to_gamma(fg, 0.25));
            }
        }
    }
    if let Some(r) = selected.filter(|r| !r.is_empty()) {
        for r in char_rects(rect, r, cols, char_w) {
            p.rect_filled(r, 0.0, ui.visuals().selection.bg_fill);
        }
    }
    let g = line_galley(ui, line, fg, cols as f32 * char_w + 0.5);
    for link in &line.links {
        let color = link_colour(ui, line, link, fg);
        for r in char_rects(rect, link.chars.clone(), cols, char_w) {
            p.hline(r.x_range(), r.top() + ROW_H / 2.0 + 7.0, Stroke::new(1.0, color));
        }
    }
    p.galley(Pos2::new(left, rect.top()), g, fg);
}

/// A place in the diff text: a line and a char in it.
#[derive(Clone, Copy, PartialEq, Debug)]
struct TextPos {
    line: usize,
    ch: usize,
}

/// Text selected in the diff. It is kept by line, not by widget, because
/// only the visible lines are laid out; in a split diff it follows one side.
#[derive(Clone, Copy, Debug)]
struct DiffSel {
    side: usize,
    anchor: TextPos,
    head: TextPos,
}

impl DiffSel {
    fn ordered(&self) -> (TextPos, TextPos) {
        let (a, b) = (self.anchor, self.head);
        if (a.line, a.ch) <= (b.line, b.ch) {
            (a, b)
        } else {
            (b, a)
        }
    }

    /// The chars selected in `l`, shown at line `i`.
    fn chars(&self, i: usize, l: &gr::Line) -> Option<std::ops::Range<usize>> {
        let (s, e) = self.ordered();
        if i < s.line || i > e.line {
            return None;
        }
        let n = l.text.chars().count();
        let from = if i == s.line { s.ch.min(n) } else { 0 };
        let to = if i == e.line { e.ch.min(n) } else { n };
        Some(from..to.max(from))
    }

    /// The selected text, a line per diff line.
    fn text(&self, lines: &[gr::Line]) -> String {
        let (s, e) = self.ordered();
        let mut out = vec![];
        for (i, row) in lines.iter().enumerate().take(e.line + 1).skip(s.line) {
            let l = side_line(row, self.side);
            // split rows hold only code lines; a plain one fills the gap
            // across from a run of adds or deletes
            if row.right.is_some() && l.kind == gr::Kind::Plain {
                continue;
            }
            let r = self.chars(i, l).unwrap_or_default();
            out.push(l.text.chars().skip(r.start).take(r.len()).collect::<String>());
        }
        out.join("\n")
    }
}

/// The line of `row` shown on `side`; a row without a right side spans both.
fn side_line(row: &gr::Line, side: usize) -> &gr::Line {
    match &row.right {
        Some(r) if side == 1 => r,
        _ => row,
    }
}

/// The place in the diff at `at`, an offset from its top-left, on `side`;
/// `cols` holds the wrap width in chars of a line that spans both sides,
/// by line, and of a half line.
fn diff_hit(
    lines: &[gr::Line],
    ys: &[f32],
    at: Vec2,
    w: f32,
    char_w: f32,
    cols: (&dyn Fn(usize) -> usize, usize),
    side: usize,
) -> TextPos {
    let last = lines.len() - 1;
    let i = ys.partition_point(|&y| y <= at.y).saturating_sub(1).min(last);
    let row = &lines[i];
    let l = side_line(row, side);
    let n = l.text.chars().count();
    if at.y < 0.0 {
        return TextPos { line: 0, ch: 0 };
    }
    if at.y >= ys[last + 1] {
        return TextPos { line: last, ch: n };
    }
    let (cols, x0) = match row.right {
        None => (cols.0(i), 0.0),
        Some(_) => (cols.1, side as f32 * w / 2.0),
    };
    let col = ((at.x - x0 - LINE_PAD) / char_w).round().clamp(0.0, cols as f32) as usize;
    let wrapped = ((at.y - ys[i]) / ROW_H).floor().max(0.0) as usize;
    TextPos { line: i, ch: (wrapped * cols + col).min(n) }
}

/// The char range of the word around char `ch` of `l`.
fn word_at(l: &gr::Line, ch: usize) -> (usize, usize) {
    let chars: Vec<char> = l.text.chars().collect();
    let word = |c: &char| c.is_alphanumeric() || *c == '_';
    let a = chars[..ch.min(chars.len())].iter().rev().take_while(|c| word(c)).count();
    let b = chars[ch.min(chars.len())..].iter().take_while(|c| word(c)).count();
    (ch - a, ch + b)
}

/// Space left of a diff line's text.
const LINE_PAD: f32 = 4.0;

/// A rect per wrapped row that `chars` of a line drawn in `rect` cover.
fn char_rects(
    rect: Rect,
    chars: std::ops::Range<usize>,
    cols: usize,
    char_w: f32,
) -> impl Iterator<Item = Rect> {
    let (s, e) = (chars.start, chars.end);
    let left = rect.left() + LINE_PAD;
    (s / cols..=(e.max(s + 1) - 1) / cols).map(move |row| {
        let (a, b) = (s.max(row * cols) - row * cols, e.min((row + 1) * cols) - row * cols);
        let y = rect.top() + row as f32 * ROW_H;
        Rect::from_x_y_ranges(left + a as f32 * char_w..=left + b as f32 * char_w, y..=y + ROW_H)
    })
}

/// The colour `link`'s text is drawn in, to underline it the same.
fn link_colour(ui: &egui::Ui, line: &gr::Line, link: &gr::Link, fg: Color32) -> Color32 {
    let span = line.syntax.iter().find(|&&(s, _, _)| s == link.chars.start);
    span.map_or(fg, |&(_, _, c)| self::fg(ui, c))
}

/// A diff line's text in `fg` with its syntax colours, wrapped anywhere at
/// `wrap` so each row holds the same number of chars, each row `ROW_H` high.
fn line_galley(ui: &egui::Ui, line: &gr::Line, fg: Color32, wrap: f32) -> Arc<Galley> {
    let f = font(12.0, line.style.bold);
    let format = |color| egui::TextFormat {
        font_id: f.clone(),
        color,
        line_height: Some(ROW_H),
        valign: Align::Center,
        ..Default::default()
    };
    // byte offset of each char, and of the end; looking each up from the
    // start of the line made a long minified line quadratic
    let bytes: Vec<usize> =
        line.text.char_indices().map(|(b, _)| b).chain([line.text.len()]).collect();
    let byte = |c: usize| bytes[c.min(bytes.len() - 1)];
    let mut job = egui::text::LayoutJob::default();
    let mut at = 0;
    for &(s, e, color) in &line.syntax {
        let (s, e) = (byte(s), byte(e));
        job.append(&line.text[at..s], 0.0, format(fg));
        job.append(&line.text[s..e], 0.0, format(self::fg(ui, color)));
        at = e;
    }
    job.append(&line.text[at..], 0.0, format(fg));
    job.wrap =
        egui::text::TextWrapping { max_width: wrap, break_anywhere: true, ..Default::default() };
    ui.painter().layout_job(job)
}

/// Review marks, with the counts per location as drawn so far.
struct Reviewed<'a> {
    notes: &'a Annotations,
    cache: &'a ReviewCache,
}

impl Reviewed<'_> {
    /// (ok, all) of a location's own commits. Without a base branch a
    /// branch owns its whole history, so this is too slow to count again
    /// every frame.
    fn counts(&self, loc: &Location) -> (usize, usize) {
        let key = (loc.name.clone(), loc.id.clone());
        *self.cache.borrow_mut().entry(key).or_insert_with(|| {
            (loc.own.iter().filter(|id| self.notes.has(id, "ok")).count(), loc.own.len())
        })
    }
}

fn location_row(
    ui: &mut egui::Ui,
    name: &str,
    loc: &Location,
    cur: &str,
    notes: &Reviewed,
    go: &mut Option<Location>,
) {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
    let p = ui.painter();
    if !loc.id.is_empty() && loc.id == cur {
        p.rect_filled(rect, 2.0, ui.visuals().selection.bg_fill);
    } else if resp.hovered() {
        p.rect_filled(rect, 2.0, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    // the counts keep their place on the right; the name is cut short before them
    let mut right = rect.right() - 4.0;
    if let Some((behind, ahead)) = loc.track.filter(|&t| t != (0, 0)) {
        let weak = ui.visuals().weak_text_color();
        let g = galley(p, &format!("{behind}↓ {ahead}↑"), font(12.0, false), weak);
        right -= g.size().x;
        paint_text(p, right, rect.center().y, g, weak);
        right -= 8.0;
    }
    let (done, n) = notes.counts(loc);
    if done > 0 {
        // ✓ once every commit is ok, the progress until then
        let (text, color) = if done == n {
            ("✓".to_string(), fg(ui, [0, 0x98, 0]))
        } else {
            (format!("{done}/{n}"), ui.visuals().weak_text_color())
        };
        let g = galley(p, &text, font(12.0, done == n), color);
        right -= g.size().x;
        paint_text(p, right, rect.center().y, g, color);
        right -= 8.0;
    }
    let text = ui.visuals().text_color();
    let g = galley(p, name, font(13.0, loc.current), text);
    p.with_clip_rect(Rect::from_x_y_ranges(rect.left()..=right, rect.y_range())).galley(
        Pos2::new(rect.left() + 2.0, rect.center().y - g.size().y / 2.0),
        g,
        text,
    );
    let resp = resp.on_hover_text(&loc.name);
    if resp.clicked() && resp.ctx.input(|i| i.modifiers.command) {
        resp.ctx.copy_text(loc.name.clone());
    } else if resp.clicked() && !loc.id.is_empty() {
        *go = Some(loc.clone());
    }
}

/// A commit list row: graph, refs and subject on the first line;
/// author and short date on the second.
/// `done` names the branches whose own commits are all ok; their labels get a ✓.
/// Returns the name of the ref label under the pointer.
/// Version `k` of a patch, coloured by `m`: the patch is new, changed,
/// the same as in the version before, or not in this version.
fn mark_text(ui: &egui::Ui, k: usize, m: Mark) -> egui::RichText {
    let t = egui::RichText::new(format!("v{}", k + 1)).font(font(12.0, m != Mark::Same));
    match m {
        Mark::New => t.color(fg(ui, [0, 0x98, 0])),
        Mark::Changed => t.color(fg(ui, [0xff, 0xa5, 0])),
        Mark::Same => t.color(ui.visuals().weak_text_color()),
        Mark::Absent => t.color(ui.visuals().weak_text_color()).strikethrough(),
    }
}

fn mark_tip(m: Mark) -> &'static str {
    match m {
        Mark::New => "new in this version",
        Mark::Changed => "changed in this version",
        Mark::Same => "same patch as the version before",
        Mark::Absent => "not in this version",
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_commit_cell<'a>(
    ui: &mut egui::Ui,
    c: &'a gr::Commit,
    segs: &[Seg],
    bold: bool,
    ok: bool,
    done: &std::collections::HashSet<&str>,
    marks: Option<Vec<Mark>>,
    now: i64,
) -> Option<&'a str> {
    let rect = ui.max_rect();
    let p = ui.painter();
    let text = ui.visuals().text_color();
    let x0 = rect.left() + 3.0 + LANE_W / 2.0;
    // the node sits on the first line, so stretch the lower half of the graph
    let pt = |x: f32, y: f32| {
        let py = if y <= 0.5 {
            y * ROW_H
        } else {
            ROW_H / 2.0 + (y - 0.5) * 2.0 * (rect.height() - ROW_H / 2.0)
        };
        Pos2::new(x0 + x * LANE_W, rect.top() + py)
    };
    let thick = 1.5;
    for s in segs {
        p.line_segment([pt(s.x0, s.y0), pt(s.x1, s.y1)], Stroke::new(thick, fg(ui, s.color)));
    }
    let node = pt(c.lane as f32, 0.5);
    let text_x = x0 + c.width.max(1) as f32 * LANE_W - LANE_W / 2.0 + 6.0;
    let mut x = text_x;
    let y = node.y;
    let mut hovered = None;
    if !c.refs.is_empty() {
        p.hline(node.x..=x, y, Stroke::new(1.0, text));
        // gitk's label colours, as a tint of the theme's matching colour
        let panel = ui.visuals().panel_fill;
        let tint = |c: Rgb| panel.lerp_to_gamma(fg(ui, c), 0.3);
        for r in &c.refs {
            let accent = fg(ui, r.accent());
            let check = r.kind == RefKind::Head && done.contains(r.name.as_str());
            let name = if check { format!("{} ✓", r.name) } else { r.name.clone() };
            let g = galley(p, &name, font(11.0, r.current), text);
            let w = g.size().x + 6.0;
            let b = Rect::from_min_size(Pos2::new(x, rect.top() + 2.0), Vec2::new(w, ROW_H - 4.0));
            p.rect_filled(b, 2.0, tint(r.accent()));
            if ui.rect_contains_pointer(b) {
                hovered = Some(r.name.as_str());
            }
            let n = r.remote_prefix_len();
            if r.kind == RefKind::Remote && n > 0 {
                let pw = galley(p, &r.name[..n], font(11.0, r.current), text).size().x + 3.0;
                p.rect_filled(
                    Rect::from_min_size(b.min, Vec2::new(pw, b.height())),
                    2.0,
                    tint(REMOTE_PREFIX),
                );
            }
            p.rect_stroke(b, 2.0, Stroke::new(1.0, accent), egui::StrokeKind::Inside);
            paint_text(p, x + 3.0, y, g, text);
            x += w + 4.0;
        }
    }
    let fill = if ok { [0, 0x98, 0] } else { c.node_fill };
    p.circle(node, 3.5, fg(ui, fill), Stroke::new(1.0, Color32::BLACK));
    let g = galley(p, c.subject(), font(13.0, bold), text);
    paint_text(p, x, y, g, text);

    let weak = ui.visuals().weak_text_color();
    let y2 = y + ROW_H;
    let date = galley(p, &c.author_date_short(now), font(12.0, false), weak);
    let mut date_x = rect.right() - date.size().x - 6.0;
    paint_text(p, date_x, y2, date, weak);
    if ok {
        let g = galley(p, "✓ ok", font(12.0, true), fg(ui, [0, 0x98, 0]));
        date_x -= g.size().x + 8.0;
        paint_text(p, date_x, y2, g, fg(ui, [0, 0x98, 0]));
    }
    // the pull request versions this patch is in, newest last
    if let Some(marks) = marks {
        date_x -= 8.0;
        for (k, &m) in marks.iter().enumerate().rev() {
            let g = egui::WidgetText::from(mark_text(ui, k, m)).into_galley(
                ui,
                None,
                f32::INFINITY,
                egui::FontSelection::Default,
            );
            date_x -= g.size().x + 4.0;
            p.galley(Pos2::new(date_x, y2 - g.size().y / 2.0), g, text);
        }
    }
    let name = galley(p, c.author_name(), font(12.0, false), weak);
    // keep the name from running under the date
    p.with_clip_rect(Rect::from_x_y_ranges(rect.left()..=date_x - 8.0, rect.y_range())).galley(
        Pos2::new(text_x, y2 - name.size().y / 2.0),
        name,
        weak,
    );
    hovered
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.settings.save(storage);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_job();
        self.poll_reload();
        // changed() clears the flag, so leave it set until a reload can start
        if self.loading.is_none() && self.job.is_none() && self.watch.changed() {
            self.reload();
        }
        self.keys(ui.ctx());
        let w = ui.available_width();
        let mut clicked = self.native.as_ref().and_then(|n| n.clicked());
        if self.native.is_none() {
            Panel::top("menubar").show(ui, |ui| clicked = menu::egui_bar(ui, self.job.is_none()));
        }
        match clicked {
            Some(menu::Action::Git(i)) if self.job.is_none() => {
                self.run_git(ui.ctx(), menu::GIT[i].1)
            }
            Some(menu::Action::Settings) => self.settings.open = true,
            Some(menu::Action::Shortcuts) => self.shortcuts = true,
            _ => {}
        }
        egui::Window::new("Keyboard Shortcuts")
            .open(&mut self.shortcuts)
            .resizable(false)
            .collapsible(false)
            .show(ui.ctx(), |ui| {
                for &(group, keys) in SHORTCUTS {
                    ui.label(RichText::new(group).strong());
                    egui::Grid::new(group).num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
                        for (k, what) in keys {
                            ui.label(RichText::new(settings::keys(ui.ctx(), k)).monospace());
                            ui.label(*what);
                            ui.end_row();
                        }
                    });
                    ui.add_space(8.0);
                }
            });
        if self.settings.show(ui.ctx()) {
            self.select(self.sel);
        }
        let frame =
            egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(12, 8));
        Panel::top("toolbar").frame(frame).show(ui, |ui| self.toolbar(ui));
        Panel::bottom("statusbar").frame(frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                // under the diff, unless that pushes the controls off the
                // edge; they are about 620 wide
                let room = (ui.available_width() - 620.0).max(0.0);
                ui.add_space((self.diff_left - ui.cursor().left()).clamp(0.0, room));
                self.diff_bar(ui);
            });
            self.patch_set_bar(ui);
        });
        Panel::left("locations")
            .resizable(true)
            .default_size(230.0)
            .show(ui, |ui| self.sidebar(ui));
        Panel::left("list").resizable(true).default_size(w * 0.35).min_size(200.0).show(ui, |ui| {
            self.commit_list(ui);
        });
        egui::CentralPanel::default_margins().show(ui, |ui| {
            let left = ui.max_rect().left();
            if left != self.diff_left {
                // the bottom bar used the old edge this frame
                self.diff_left = left;
                ui.ctx().request_repaint();
            }
            self.diff_view(ui);
            self.file_list(ui.ctx(), ui.max_rect());
        });
    }
}

/// The app, or the history still loading at startup.
/// Review counts by location (name, id).
type ReviewCache = RefCell<HashMap<(String, String), (usize, usize)>>;

/// A thread opening a repository.
type Loading = std::thread::JoinHandle<std::io::Result<(Repo, Locations)>>;

/// `repo` with its branch locations, read on the loading thread: they walk
/// the base branch's history.
fn with_locations(repo: Repo) -> (Repo, Locations) {
    let locs = repo.locations();
    (repo, locs)
}

// one for the whole run, so its size does not matter
#[allow(clippy::large_enum_variant)]
enum Gr {
    Loading(Option<(Loading, Option<menu::Native>, settings::Settings)>),
    Ready(Box<App>),
}

impl eframe::App for Gr {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if let Gr::Ready(app) = self {
            app.save(storage);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if let Gr::Loading(slot) = self {
            if !slot.as_ref().is_some_and(|(job, _, _)| job.is_finished()) {
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() / 2.0 - 30.0);
                        ui.spinner();
                        ui.label("Loading history…");
                    });
                });
                // the loader thread cannot wake egui
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
                return;
            }
            let (job, native, settings) = slot.take().expect("checked to be finished above");
            match job.join().unwrap_or_else(|_| Err(std::io::Error::other("load thread panicked")))
            {
                Ok(loaded) => {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(loaded.0.title()));
                    *self = Gr::Ready(Box::new(App::new(loaded, native, settings, ui.ctx())));
                }
                Err(e) => {
                    eprintln!("gr: {e}");
                    std::process::exit(1);
                }
            }
        }
        if let Gr::Ready(app) = self {
            app.ui(ui, frame);
        }
    }
}

/// Fonts and saved settings, before the first frame. Without
/// `system_fonts` only the bundled fonts are used, as the tests do.
fn init(cc: &eframe::CreationContext, system_fonts: bool) -> settings::Settings {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "regular".into(),
        Arc::new(egui::FontData::from_static(include_bytes!("../fonts/LythMono-Regular.ttf"))),
    );
    fonts.font_data.insert(
        "bold".into(),
        Arc::new(egui::FontData::from_static(include_bytes!("../fonts/LythMono-Bold.ttf"))),
    );
    // Menlo ships with macOS but may not be redistributed, so load it
    // from the system and keep Lyth Mono for other platforms.
    if let Some(menlo) =
        system_fonts.then(|| std::fs::read("/System/Library/Fonts/Menlo.ttc").ok()).flatten()
    {
        for (name, index) in [("regular", 0), ("bold", 1)] {
            let mut f = egui::FontData::from_owned(menlo.clone());
            f.index = index;
            fonts.font_data.insert(name.into(), Arc::new(f));
        }
    }
    for fam in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts.families.entry(fam).or_default().insert(0, "regular".into());
    }
    let bold = std::iter::once("bold".into())
        .chain(fonts.families[&FontFamily::Proportional].clone())
        .collect();
    fonts.families.insert(FontFamily::Name("bold".into()), bold);
    cc.egui_ctx.set_fonts(fonts);
    // egui follows the system light/dark setting until the toolbar overrides it
    settings::Settings::new(&cc.egui_ctx, |k| cc.storage.and_then(|s| s.get_string(k)))
}

/// A git review tool.
#[derive(clap::Parser, Debug, PartialEq)]
#[command(args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// The repository.
    #[arg(default_value = ".")]
    repo: String,
    /// Arguments for git log, then -- and paths.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    log_args: Vec<String>,
}

#[derive(clap::Subcommand, Debug, PartialEq)]
enum Cmd {
    /// Changes on GitHub.
    #[command(subcommand, alias = "gh")]
    Github(Github),
    /// Changes on Gerrit.
    #[command(subcommand)]
    Gerrit(Gerrit),
    /// Show local revisions of a branch as patch sets, as git range-diff
    /// <base> <rev>... compares them.
    RangeDiff {
        /// The commit the revisions are on, such as main.
        base: String,
        /// The revisions, oldest first, such as @{1} @.
        #[arg(num_args = 2.., required = true)]
        revs: Vec<String>,
        /// The repository.
        #[arg(long, default_value = ".")]
        repo: String,
    },
}

#[derive(clap::Subcommand, Debug, PartialEq)]
enum Gerrit {
    /// Show the patch sets of a change.
    Cl {
        number: u32,
        /// The repository.
        #[arg(default_value = ".")]
        repo: String,
        /// The remote the change is on.
        #[arg(long, default_value = "origin")]
        remote: String,
    },
}

#[derive(clap::Subcommand, Debug, PartialEq)]
enum Github {
    /// Show the versions of a pull request as Gerrit's patch sets.
    Pr {
        number: u32,
        /// The repository.
        #[arg(default_value = ".")]
        repo: String,
    },
}

impl Cli {
    /// Parses `args`, the program name first.
    fn try_from(args: Vec<String>) -> Result<Cli, clap::Error> {
        let mut cli = <Cli as clap::Parser>::try_parse_from(&args)?;
        // clap drops a first --, which tells git that paths follow; the
        // repository is always the first argument, so take the rest as is
        if cli.cmd.is_none() {
            cli.log_args = args.get(2..).unwrap_or_default().to_vec();
        }
        Ok(cli)
    }
}

fn main() {
    let cli = Cli::try_from(std::env::args().collect()).unwrap_or_else(|e| e.exit());
    let loading = std::thread::spawn(move || {
        let (dir, log_args) = match cli.cmd {
            Some(Cmd::Github(Github::Pr { number, repo })) => {
                let args = gr::pr::fetch(&repo.as_str().into(), number)?;
                (repo, args)
            }
            Some(Cmd::Gerrit(Gerrit::Cl { number, repo, remote })) => {
                let args = gr::pr::fetch_gerrit(&repo.as_str().into(), &remote, number)?;
                (repo, args)
            }
            Some(Cmd::RangeDiff { base, revs, repo }) => {
                let args = gr::pr::range_diff(&repo.as_str().into(), &base, &revs)?;
                (repo, args)
            }
            None => (cli.repo, cli.log_args),
        };
        Repo::open(&dir, &log_args).map(with_locations)
    });
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("gr")
            .with_inner_size([1600.0, 900.0]),
        ..Default::default()
    };
    let res = eframe::run_native(
        "gr",
        options,
        Box::new(|cc| {
            let settings = init(cc, true);
            let native = menu::Native::new(cc);
            Ok(Box::new(Gr::Loading(Some((loading, native, settings)))))
        }),
    );
    if let Err(e) = res {
        eprintln!("gr: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;

    /// A small repository with fixed names and dates, so renders repeat.
    /// `name` keeps tests running in parallel apart.
    fn sample_repo(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("gr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut n = 0;
        let mut sh = |args: &[&str]| {
            n += 1;
            let date = format!("2001-02-03T04:{n:02}:00Z");
            let ok = std::process::Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date)
                .args([
                    "-c",
                    "user.name=Ada Lovelace",
                    "-c",
                    "user.email=ada@example.com",
                    "-c",
                    "commit.gpgSign=false",
                    "-c",
                    "tag.gpgSign=false",
                ])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        };
        let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        sh(&["init", "-q", "-b", "main"]);
        write("lib.rs", "/// Says hello.\nfn greet(name: &str) -> String {\n    format!(\"hello {}\", name)\n}\n");
        sh(&["add", "lib.rs"]);
        sh(&["commit", "-q", "-m", "lib: greet by name"]);
        sh(&["tag", "v1.0"]);
        sh(&["checkout", "-q", "-b", "topic"]);
        write("lib.rs", "/// Says hello.\nfn greet(name: &str, times: u32) -> String {\n    format!(\"hello {}, it is good to see you again after all this time away from here\", name).repeat(times as usize)\n}\n");
        sh(&["commit", "-q", "-am", "lib: greet more than once"]);
        sh(&["checkout", "-q", "main"]);
        write("readme.txt", "hello\n");
        sh(&["add", "readme.txt"]);
        sh(&["commit", "-q", "-m", "readme: say hello"]);
        dir
    }

    #[test]
    fn snapshots() {
        let dir = sample_repo("snapshots");
        let repo = Repo::open(&dir, &[]).unwrap();
        // topic's only commit reviewed: its node, the ok label and the branch check
        let mut notes = repo.annotations().unwrap();
        let topic =
            repo.commits.iter().position(|c| c.subject() == "lib: greet more than once").unwrap();
        let topic_id = repo.commits[topic].id().to_string();
        notes.toggle(&topic_id, "ok").unwrap();
        let mut harness = Harness::builder()
            .with_size([1600.0, 470.0])
            .build_eframe(|cc| App::new(with_locations(repo), None, init(cc, false), &cc.egui_ctx));
        for (pref, name) in
            [(egui::ThemePreference::Light, "light"), (egui::ThemePreference::Dark, "dark")]
        {
            harness.ctx.set_theme(pref);
            harness.run();
            harness.snapshot(name);
        }
        // word diff and syntax colours
        harness.state_mut().select(topic);
        for (pref, name) in [
            (egui::ThemePreference::Light, "diff_light"),
            (egui::ThemePreference::Dark, "diff_dark"),
        ] {
            harness.ctx.set_theme(pref);
            harness.run();
            harness.snapshot(name);
        }
        harness.state_mut().settings.split = settings::Split::On;
        harness.state_mut().select(topic);
        harness.run();
        harness.snapshot("diff_split");
        harness.state_mut().settings.split = settings::Split::Off;
        harness.state_mut().select(0);
        harness.state_mut().settings.open = true;
        harness.ctx.set_theme(egui::ThemePreference::Dark);
        harness.set_size(egui::Vec2::new(1100.0, 760.0));
        harness.run();
        harness.snapshot("settings");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_the_command_line() {
        let parse = |args: &[&str]| {
            let args = std::iter::once("gr").chain(args.iter().copied());
            Cli::try_from(args.map(String::from).collect()).unwrap()
        };
        let log = |repo: &str, args: &[&str]| Cli {
            cmd: None,
            repo: repo.into(),
            log_args: args.iter().map(|s| s.to_string()).collect(),
        };
        assert_eq!(parse(&[]), log(".", &[]));
        assert_eq!(parse(&["x"]), log("x", &[]));
        let args = ["main", "--author", "ada", "-n", "5", "--", "src"];
        assert_eq!(parse(&[&["x"], &args[..]].concat()), log("x", &args));
        assert_eq!(parse(&["x", "--all"]), log("x", &["--all"]));
        assert_eq!(parse(&["x", "--", "src"]), log("x", &["--", "src"]));
        let pr = |repo: &str| Cli {
            cmd: Some(Cmd::Github(Github::Pr { number: 292, repo: repo.into() })),
            repo: ".".into(),
            log_args: vec![],
        };
        assert_eq!(parse(&["github", "pr", "292"]), pr("."));
        assert_eq!(parse(&["gh", "pr", "292", "x"]), pr("x"));
        let cl = Cli {
            cmd: Some(Cmd::Gerrit(Gerrit::Cl {
                number: 7,
                repo: ".".into(),
                remote: "upstream".into(),
            })),
            repo: ".".into(),
            log_args: vec![],
        };
        assert_eq!(parse(&["gerrit", "cl", "7", "--remote", "upstream"]), cl);
        let rd = Cli {
            cmd: Some(Cmd::RangeDiff {
                base: "main".into(),
                revs: vec!["@{1}".into(), "@".into()],
                repo: ".".into(),
            }),
            repo: ".".into(),
            log_args: vec![],
        };
        assert_eq!(parse(&["range-diff", "main", "@{1}", "@"]), rd);
    }

    #[test]
    fn pull_request_snapshot() {
        let dir = sample_repo("pr");
        let date = "2001-02-03T05:00:00Z";
        let sh = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_DATE", date)
                .env("GIT_COMMITTER_DATE", date)
                .args(["-c", "user.name=Ada Lovelace", "-c", "user.email=ada@example.com"])
                .args(["-c", "commit.gpgSign=false"])
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        };
        let commit = |file: &str, text: &str, msg: &str| {
            std::fs::write(dir.join(file), text).unwrap();
            sh(&["add", file]);
            sh(&["commit", "-q", "-m", msg]);
        };
        let lines: String = (1..10).map(|i| format!("line {i}\n")).collect();
        sh(&["update-ref", "refs/gh/pr/7/base", "main"]);
        sh(&["checkout", "-q", "-b", "pr", "main"]);
        commit("a.txt", "a\n", "a: add");
        commit("b.txt", &format!("{lines}one\n"), "b: add");
        sh(&["update-ref", "refs/gh/pr/7/v1", "HEAD"]);
        sh(&["reset", "-q", "--hard", "HEAD^"]);
        commit("b.txt", &format!("{lines}two\n"), "b: add");
        commit("c.txt", "c\n", "c: add");
        sh(&["update-ref", "refs/gh/pr/7/v2", "HEAD"]);
        sh(&["checkout", "-q", "main"]);
        let args = ["refs/gh/pr/7/v2", "^refs/gh/pr/7/base"].map(String::from);
        let repo = Repo::open(&dir, &args).unwrap();
        let b = repo.commits.iter().position(|c| c.subject() == "b: add").unwrap();
        let mut harness = Harness::builder()
            .with_size([1600.0, 470.0])
            .build_eframe(|cc| App::new(with_locations(repo), None, init(cc, false), &cc.egui_ctx));
        harness.ctx.set_theme(egui::ThemePreference::Light);
        harness.state_mut().select(b);
        harness.run();
        harness.snapshot("pull_request");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cmd_click_copies_ref_names() {
        let dir = sample_repo("cmd-click");
        let repo = Repo::open(&dir, &[]).unwrap();
        let mut harness = Harness::builder()
            .with_size([1600.0, 470.0])
            .build_eframe(|cc| App::new(with_locations(repo), None, init(cc, false), &cc.egui_ctx));
        harness.run();
        // the v1.0 label in the list and the topic row in the sidebar, as in
        // the light snapshot
        for (pos, name) in [((272.0, 145.0), "v1.0"), ((50.0, 117.0), "topic")] {
            let pos = egui::pos2(pos.0, pos.1);
            harness.hover_at(pos);
            let mut copied = false;
            // held by hand: event_modifiers runs a key-up frame after the
            // click, and output() then no longer shows the copy
            harness
                .input_mut()
                .events
                .push(egui::Event::ModifiersChanged(egui::Modifiers::COMMAND));
            for pressed in [true, false] {
                harness.input_mut().events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::COMMAND,
                });
                harness.step();
                copied |= harness
                    .output()
                    .platform_output
                    .commands
                    .iter()
                    .any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t == name));
            }
            harness.input_mut().events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
            assert!(copied, "cmd-click on {name} copied nothing");
            assert_eq!(harness.state().sel, 0, "cmd-click on {name} also selected");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn diff_selection_copies_one_side() {
        let dir = sample_repo("diff-sel");
        let repo = Repo::open(&dir, &[]).unwrap();
        let topic =
            repo.commits.iter().position(|c| c.subject() == "lib: greet more than once").unwrap();
        let lines = repo.details(topic, &Default::default()).split().lines;
        let all = |side| DiffSel {
            side,
            anchor: TextPos { line: 0, ch: 0 },
            head: TextPos { line: lines.len() - 1, ch: usize::MAX },
        };
        let (old, new) = (all(0).text(&lines), all(1).text(&lines));
        assert!(old.contains("-fn greet(name: &str) -> String"), "{old}");
        assert!(!old.contains("times: u32"), "{old}");
        assert!(new.contains("+fn greet(name: &str, times: u32)"), "{new}");
        assert!(!new.contains("-fn greet"), "{new}");
        // both sides keep the lines that span the whole width
        assert!(old.contains("lib.rs") && new.contains("lib.rs"));

        let ys: Vec<f32> = (0..=lines.len()).map(|i| i as f32 * ROW_H).collect();
        let hit = |y| diff_hit(&lines, &ys, Vec2::new(0.0, y), 800.0, 7.0, (&|_| 100, 50), 0);
        assert_eq!(hit(-5.0), TextPos { line: 0, ch: 0 });
        assert_eq!(hit(1e6).line, lines.len() - 1);
        assert_eq!(hit(ROW_H * 1.5).line, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn arrows_leave_the_commit_id_entry_alone() {
        let dir = sample_repo("id-arrows");
        let repo = Repo::open(&dir, &[]).unwrap();
        let mut harness = Harness::builder()
            .with_size([1600.0, 470.0])
            .build_eframe(|cc| App::new(with_locations(repo), None, init(cc, false), &cc.egui_ctx));
        harness.run();
        harness.key_press(Key::G);
        harness.run();
        harness.input_mut().events.push(egui::Event::Text("v1".into()));
        harness.run();
        harness.key_press(Key::ArrowDown);
        harness.run();
        assert_eq!(harness.state().sel, 0);
        assert_eq!(harness.state().id_text, "v1");
        harness.key_press(Key::Escape);
        harness.run();
        harness.key_press(Key::ArrowDown);
        harness.run();
        assert_eq!(harness.state().sel, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reload_keeps_history_and_status() {
        let dir = sample_repo("reload-hist");
        let repo = Repo::open(&dir, &[]).unwrap();
        let mut harness = Harness::builder()
            .with_size([1600.0, 470.0])
            .build_eframe(|cc| App::new(with_locations(repo), None, init(cc, false), &cc.egui_ctx));
        harness.run();
        harness.state_mut().select(2);
        harness.state_mut().status = "fatal: no upstream".into();
        harness.state_mut().reload();
        while harness.state().loading.is_some() {
            std::thread::sleep(std::time::Duration::from_millis(10));
            harness.step();
        }
        assert_eq!(harness.state().sel, 2);
        assert!(harness.state().history.can_back(), "reload cleared the history");
        assert_eq!(harness.state().status, "fatal: no upstream");
        harness.state_mut().back();
        assert_eq!(harness.state().sel, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
