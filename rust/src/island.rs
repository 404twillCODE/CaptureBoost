//! The island at the top of the window: a small pill at rest that grows into one short list.

use crate::widgets::*;
use eframe::egui::{self, pos2, vec2, Align2, Color32, Id, Painter, Pos2, Rect, Sense, Stroke, Ui};

pub const WIDTH: f32 = 440.0;
const REST: egui::Vec2 = vec2(210.0, 44.0);
const TOP: f32 = 12.0;
const PAD: f32 = 12.0;
const HEAD: f32 = 58.0;
const ROW_H: f32 = 46.0;
const BIG_H: f32 = 84.0;
/// How far outside the open island the pointer still counts as on it.
const EDGE_ROOM: f32 = 12.0;
const OPEN_AFTER: f64 = 0.07;
const CLOSE_AFTER: f64 = 0.18;

pub enum Block<C> {
    /// Big squares side by side.
    Tiles(Vec<Tile<C>>),
    /// One of a list.
    Choice { label: String, note: String, chosen: bool, cmd: C },
    Toggle { label: String, on: bool, cmd: C },
    /// Opens another view or does something once.
    Link { label: String, value: String, primary: bool, cmd: C },
    Slider(Slider<C>),
    Stat { label: String, value: String },
    /// Frame gaps; even bars are smooth.
    Bars(Vec<f64>),
    Text { text: String, colour: Color32 },
}

pub enum Tile<C> {
    /// `width` of 0 shares what the fixed ones leave.
    Press { label: String, value: String, width: f32, cmd: C },
    Slider(Slider<C>),
}

pub struct Slider<C> {
    pub label: String,
    pub value: i32,
    pub range: (i32, i32),
    pub shown: String,
    pub cmd: fn(i32) -> C,
}

pub enum Head {
    /// Frame rate and delay, and the four sections.
    Home { figures: String, tab: usize },
    Back(String),
}

pub enum Event<C> {
    Cmd(C),
    Tab(usize),
    Back,
}

/// A value that swings to its target, a little past it and back.
#[derive(Clone, Copy, Default)]
struct Spring {
    at: f32,
    speed: f32,
}

impl Spring {
    fn step(&mut self, to: f32, dt: f32) -> bool {
        let mut left = dt.min(0.1);
        while left > 0.0 {
            let t = left.min(1.0 / 240.0);
            self.speed += (320.0 * (to - self.at) - 28.0 * self.speed) * t;
            self.at += self.speed * t;
            left -= t;
        }
        let moving = (to - self.at).abs() > 0.3 || self.speed.abs() > 4.0;
        if !moving {
            (self.at, self.speed) = (to, 0.0);
        }
        moving
    }
}

/// Whether the island is open, and what keeps it so.
#[derive(Default)]
pub struct Hover {
    pub open: bool,
    /// Opened by a key or by itself: moving away does not close it.
    pub held: bool,
    over_since: Option<f64>,
    away_since: Option<f64>,
    /// Put away by hand: hovering counts again once the pointer has left.
    dismissed: bool,
}

impl Hover {
    /// `over` is the pointer in reach, `busy` a drag that began inside. Returns how long
    /// until it has to be asked again.
    pub fn update(&mut self, over: bool, busy: bool, now: f64) -> Option<f64> {
        if self.dismissed {
            self.dismissed = over;
            return None;
        }
        if over || busy {
            self.away_since = None;
            if self.open {
                return None;
            }
            let since = *self.over_since.get_or_insert(now);
            if now - since < OPEN_AFTER {
                return Some(OPEN_AFTER - (now - since));
            }
            self.open = true;
        } else {
            self.over_since = None;
            if !self.open || self.held {
                return None;
            }
            let since = *self.away_since.get_or_insert(now);
            if now - since < CLOSE_AFTER {
                return Some(CLOSE_AFTER - (now - since));
            }
            self.close();
        }
        None
    }

    pub fn show(&mut self) {
        (self.open, self.held, self.dismissed) = (true, true, false);
        (self.over_since, self.away_since) = (None, None);
    }

    /// Closed by a key or a click, even with the pointer still on the pill.
    pub fn dismiss(&mut self) {
        self.close();
        self.dismissed = true;
    }

    pub fn close(&mut self) {
        (self.open, self.held) = (false, false);
        (self.over_since, self.away_since) = (None, None);
    }
}

/// What was last drawn, kept so it can fade out when something else takes its place.
struct Shown<C> {
    key: Option<u32>,
    head: Option<Head>,
    blocks: Vec<Block<C>>,
}

pub struct Island<C> {
    pub hover: Hover,
    width: Spring,
    height: Spring,
    now: Shown<C>,
    old: Shown<C>,
    changed: f64,
    last: f64,
    scroll: f32,
    /// The chosen row has yet to be scrolled into sight.
    reveal: bool,
    /// Height the pointer may be in. Kept from a taller view until the pointer is back on
    /// the island, so a view that gets shorter does not leave it stranded outside.
    tall: f32,
    /// Where it was drawn this frame.
    pub rect: Rect,
}

impl<C> Default for Island<C> {
    fn default() -> Self {
        let empty = || Shown { key: None, head: None, blocks: Vec::new() };
        Island {
            hover: Hover::default(),
            width: Spring { at: REST.x, speed: 0.0 },
            height: Spring { at: REST.y, speed: 0.0 },
            now: empty(),
            old: empty(),
            changed: 0.0,
            last: 0.0,
            scroll: 0.0,
            reveal: false,
            tall: 0.0,
            rect: Rect::NOTHING,
        }
    }
}

/// What the island is asked to show this frame.
pub struct Content<C> {
    /// Changes when another view is shown.
    pub key: u32,
    pub head: Head,
    pub blocks: Vec<Block<C>>,
    /// The figures on the pill at rest.
    pub rest: String,
    /// How visible the pill at rest is.
    pub idle_alpha: f32,
}

impl<C: Clone> Island<C> {
    pub fn show(&mut self, ui: &mut Ui, full: Rect, content: Content<C>) -> Vec<Event<C>> {
        let ctx = ui.ctx().clone();
        let now = ctx.input(|i| i.time);
        let dt = (now - self.last) as f32;
        self.last = now;
        let mut events = Vec::new();

        // Hover, from where the pointer is rather than what is drawn under it.
        let centre = full.center().x;
        let reach = if self.hover.open {
            let height = TOP + self.tall.max(self.rect.height()) + EDGE_ROOM;
            Rect::from_min_size(pos2(centre - WIDTH / 2.0 - EDGE_ROOM, full.top()), vec2(WIDTH + 2.0 * EDGE_ROOM, height))
        } else {
            Rect::from_min_size(pos2(centre - REST.x / 2.0, full.top() + TOP), REST)
        };
        let (pointer, pressed_at, down) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.press_origin(), i.pointer.any_down()));
        let busy = self.hover.open && down && pressed_at.is_some_and(|p| self.rect.contains(p));
        // A drag that began on the picture, such as the compare line, does not open it.
        let dragging_past = down && !busy;
        let over = !dragging_past && pointer.is_some_and(|p| reach.contains(p));
        if let Some(wait) = self.hover.update(over, busy, now) {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
        }
        let open = self.hover.open;

        let key = open.then_some(content.key);
        if key != self.now.key {
            let fresh = Shown { key, head: None, blocks: Vec::new() };
            self.old = std::mem::replace(&mut self.now, fresh);
            self.changed = now;
            (self.scroll, self.reveal) = (0.0, true);
        }
        (self.now.head, self.now.blocks) = if open { (Some(content.head), content.blocks) } else { (None, Vec::new()) };

        let inside = (WIDTH - 2.0 * PAD).max(0.0);
        let body: f32 = heights(ui.painter(), &self.now.blocks, inside).iter().map(|h| h + 4.0).sum::<f32>() - 4.0;
        let most = (full.height() - 2.0 * TOP).max(HEAD + ROW_H);
        let target = if open { vec2(WIDTH, (HEAD + body.max(0.0) + PAD).min(most)) } else { REST };
        let on_it = Rect::from_min_size(pos2(centre - WIDTH / 2.0, full.top()), vec2(WIDTH, TOP + target.y + EDGE_ROOM));
        self.tall = match (open, pointer.is_some_and(|p| on_it.contains(p))) {
            (false, _) => 0.0,
            (true, true) => target.y,
            (true, false) => self.tall.max(self.rect.height()),
        };
        let first = dt <= 0.0 || dt > 0.5;
        if first {
            (self.width.at, self.height.at) = (target.x, target.y);
        }
        // Leaving is quicker than arriving.
        let pace = if open { dt } else { dt * 1.5 };
        let moving = self.width.step(target.x, pace) | self.height.step(target.y, pace);
        let size = vec2(self.width.at, self.height.at);
        self.rect = Rect::from_min_size(pos2(centre - size.x / 2.0, full.top() + TOP), size);
        let age = (now - self.changed) as f32;
        if moving || age < 0.5 {
            ctx.request_repaint();
        }

        // The pill fades while nothing is happening; opened or opening, it is solid.
        let alpha = if open || moving || age < 0.5 { 1.0 } else { content.idle_alpha };
        if alpha <= 0.0 {
            return events;
        }
        let mut painter = ui.painter().clone();
        painter.set_opacity(alpha);
        let radius = (size.y / 2.0).min(32.0);
        painter.rect_filled(self.rect.translate(vec2(0.0, 6.0)).expand(4.0), radius + 4.0, Color32::from_black_alpha(45));
        painter.rect_filled(self.rect, radius, SURFACE);
        painter.rect_stroke(self.rect, radius, Stroke::new(1.0, Color32::from_white_alpha(23)), egui::StrokeKind::Inside);
        // Takes the clicks, so none reach the picture behind.
        let back = ui.interact(self.rect, Id::new("island"), Sense::click_and_drag());
        if back.clicked() && !open {
            self.hover.show();
        }

        // Leaving content goes at once; arriving content waits for the island to make room.
        let out = 1.0 - (age / 0.1).min(1.0);
        let t = ((age - 0.07) / 0.3).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - t).powi(3);
        let clip = self.rect.shrink(1.0).intersect(full);
        let at = pos2(centre - WIDTH / 2.0, full.top() + TOP);

        if open && std::mem::take(&mut self.reveal) {
            let mut bottom = HEAD;
            for (block, h) in self.now.blocks.iter().zip(heights(ui.painter(), &self.now.blocks, inside)) {
                bottom += h + 4.0;
                if matches!(block, Block::Choice { chosen: true, .. }) {
                    self.scroll = (bottom + PAD - most).max(0.0);
                }
            }
        }
        if open {
            let over_body = pointer.is_some_and(|p| self.rect.contains(p));
            if over_body {
                self.scroll -= ctx.input(|i| i.smooth_scroll_delta.y);
            }
            self.scroll = self.scroll.clamp(0.0, (HEAD + body + PAD - most).max(0.0));
        }

        let draw = |ui: &mut Ui, shown: &Shown<C>, alpha: f32, shift: f32, scroll: f32, live: bool, events: &mut Vec<Event<C>>| {
            if alpha <= 0.0 {
                return;
            }
            let mut painter = ui.painter().with_clip_rect(clip);
            painter.set_opacity(alpha);
            let Some(head) = &shown.head else {
                // At rest.
                let text = painter.layout_no_wrap(content.rest.clone(), font(13.0, true), TEXT);
                let x = centre - (text.size().x + 17.0) / 2.0;
                let y = at.y + REST.y / 2.0;
                painter.circle_filled(pos2(x + 4.0, y), 4.0, ACCENT);
                painter.galley(pos2(x + 17.0, y - text.size().y / 2.0), text, TEXT);
                return;
            };
            draw_head(ui, &painter, at, head, live, events);
            let area = Rect::from_min_max(pos2(clip.left(), at.y + HEAD), clip.max);
            let mut painter = painter.with_clip_rect(area);
            painter.set_opacity(alpha);
            let mut y = at.y + HEAD + shift - scroll;
            let heights = heights(&painter, &shown.blocks, inside);
            for (n, (block, h)) in shown.blocks.iter().zip(heights).enumerate() {
                let rect = Rect::from_min_size(pos2(at.x + PAD, y), vec2(inside, h));
                y += h + 4.0;
                if rect.intersects(area) {
                    let mut pen = Pen { ui, painter: &painter, area, live, events, key: shown.key.unwrap_or(0) };
                    pen.block(n, rect, block);
                }
            }
        };
        draw(ui, &self.old, out, 0.0, 0.0, false, &mut events);
        draw(ui, &self.now, ease, 8.0 * (1.0 - ease), self.scroll, age > 0.12, &mut events);
        events
    }
}

fn heights<C>(painter: &Painter, blocks: &[Block<C>], width: f32) -> Vec<f32> {
    blocks
        .iter()
        .map(|b| match b {
            Block::Tiles(_) | Block::Slider(_) | Block::Bars(_) => BIG_H,
            Block::Text { text, colour } => painter.layout(text.clone(), font(13.0, false), *colour, width - 24.0).size().y + 12.0,
            _ => ROW_H,
        })
        .collect()
}

fn draw_head<C>(ui: &mut Ui, painter: &Painter, at: Pos2, head: &Head, live: bool, events: &mut Vec<Event<C>>) {
    match head {
        Head::Home { figures, tab } => {
            painter.text(at + vec2(22.0, 28.0), Align2::LEFT_CENTER, figures, font(14.0, true), TEXT);
            for (n, name) in ["Picture", "Sound", "Source", "Help"].iter().enumerate() {
                let x = WIDTH - 12.0 - (4 - n) as f32 * 42.0 + 2.0;
                let rect = Rect::from_min_size(at + vec2(x, 11.0), vec2(40.0, 34.0));
                let mut colour = MUTED;
                if live {
                    let response = ui.interact(rect, Id::new(("tab", n)), Sense::click()).on_hover_text(*name);
                    if response.hovered() {
                        colour = TEXT;
                    }
                    if response.clicked() {
                        events.push(Event::Tab(n));
                    }
                }
                if *tab == n {
                    painter.rect_filled(rect, 17.0, Color32::from_white_alpha(31));
                    colour = TEXT;
                }
                icon(painter, rect.center(), n, colour);
            }
        }
        Head::Back(title) => {
            let text = painter.layout_no_wrap(title.clone(), font(13.0, true), TEXT);
            let rect = Rect::from_min_size(at + vec2(12.0, 11.0), vec2(text.size().x + 40.0, 34.0));
            let mut fill = Color32::from_white_alpha(18);
            if live {
                let response = ui.interact(rect, Id::new("island back"), Sense::click());
                if response.hovered() {
                    fill = Color32::from_white_alpha(34);
                }
                if response.clicked() {
                    events.push(Event::Back);
                }
            }
            painter.rect_filled(rect, 17.0, fill);
            let c = pos2(rect.left() + 16.0, rect.center().y);
            let line = Stroke::new(1.6, TEXT);
            painter.line_segment([c + vec2(2.0, -5.0), c + vec2(-3.0, 0.0)], line);
            painter.line_segment([c + vec2(-3.0, 0.0), c + vec2(2.0, 5.0)], line);
            painter.galley(pos2(rect.left() + 27.0, rect.center().y - text.size().y / 2.0), text, TEXT);
        }
    }
}

/// The section pictures, drawn so no icon font is needed.
fn icon(p: &Painter, c: Pos2, which: usize, colour: Color32) {
    let line = Stroke::new(1.4, colour);
    let at = |x: f32, y: f32| c + vec2(x, y);
    let path = |points: &[(f32, f32)]| {
        for pair in points.windows(2) {
            p.line_segment([at(pair[0].0, pair[0].1), at(pair[1].0, pair[1].1)], line);
        }
    };
    let frame = |a: Pos2, b: Pos2| {
        p.rect_stroke(Rect::from_min_max(a, b), 2.0, line, egui::StrokeKind::Middle);
    };
    match which {
        0 => {
            frame(at(-7.0, -5.5), at(7.0, 5.5));
            path(&[(-7.0, 2.5), (-3.0, -0.5), (0.0, 2.0), (3.0, -1.5), (7.0, 2.0)]);
        }
        1 => {
            path(&[(-6.0, -2.5), (-3.0, -2.5), (1.0, -6.0), (1.0, 6.0), (-3.0, 2.5), (-6.0, 2.5), (-6.0, -2.5)]);
            path(&[(4.0, -3.0), (6.0, 0.0), (4.0, 3.0)]);
        }
        2 => {
            frame(at(-7.0, -6.0), at(7.0, 3.0));
            path(&[(0.0, 3.0), (0.0, 6.5)]);
            path(&[(-4.0, 6.5), (4.0, 6.5)]);
        }
        _ => {
            p.circle_stroke(c, 7.0, line);
            p.text(c, Align2::CENTER_CENTER, "?", font(11.0, true), colour);
        }
    }
}

/// Draws one block and notes what was pressed in it.
struct Pen<'a, C> {
    ui: &'a mut Ui,
    painter: &'a Painter,
    area: Rect,
    live: bool,
    events: &'a mut Vec<Event<C>>,
    key: u32,
}

impl<C: Clone> Pen<'_, C> {
    fn sense(&mut self, rect: Rect, n: (usize, usize), sense: Sense) -> Option<egui::Response> {
        let seen = rect.intersect(self.area);
        (self.live && seen.is_positive()).then(|| self.ui.interact(seen, Id::new(("block", self.key, n)), sense))
    }

    /// A rounded backing that lights up under the pointer. Returns whether it was clicked.
    fn button(&mut self, rect: Rect, n: (usize, usize), fill: Color32, radius: f32) -> bool {
        let response = self.sense(rect, n, Sense::click());
        let hovered = response.as_ref().is_some_and(|r| r.hovered());
        self.painter.rect_filled(rect, radius, fill);
        if hovered {
            self.painter.rect_filled(rect, radius, Color32::from_white_alpha(12));
        }
        response.is_some_and(|r| r.clicked())
    }

    /// Text on one line, cut off at `room`.
    fn line(&self, at: Pos2, anchor: Align2, room: f32, size: f32, bold: bool, colour: Color32, text: &str) -> f32 {
        let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font(size, bold), colour);
        job.wrap = egui::text::TextWrapping::truncate_at_width(room.max(0.0));
        let galley = self.painter.layout_job(job);
        let size = galley.size();
        self.painter.galley(anchor.anchor_size(at, size).min, galley, colour);
        size.x
    }

    fn block(&mut self, n: usize, rect: Rect, block: &Block<C>) {
        let mid = rect.center().y;
        let (left, right) = (rect.left() + 18.0, rect.right() - 18.0);
        match block {
            Block::Tiles(tiles) => {
                let width = |t: &Tile<C>| match t {
                    Tile::Press { width, .. } => *width,
                    Tile::Slider(_) => 0.0,
                };
                let fixed: f32 = tiles.iter().map(width).sum();
                let shares = tiles.iter().filter(|t| width(t) == 0.0).count().max(1);
                let share = (rect.width() - fixed - 8.0 * (tiles.len().saturating_sub(1)) as f32) / shares as f32;
                let mut x = rect.left();
                for (i, tile) in tiles.iter().enumerate() {
                    let w = if width(tile) == 0.0 { share } else { width(tile) };
                    let r = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
                    x += w + 8.0;
                    match tile {
                        Tile::Press { label, value, cmd, .. } => {
                            if self.button(r, (n, i), TILE, 22.0) {
                                self.events.push(Event::Cmd(cmd.clone()));
                            }
                            let room = r.width() - 28.0;
                            self.line(r.left_top() + vec2(16.0, 30.0), Align2::LEFT_CENTER, room, 12.0, false, MUTED, label);
                            self.line(r.left_top() + vec2(16.0, 55.0), Align2::LEFT_CENTER, room, 18.0, true, TEXT, value);
                        }
                        Tile::Slider(slider) => self.slider((n, i), r, slider),
                    }
                }
            }
            Block::Slider(slider) => self.slider((n, 0), rect, slider),
            Block::Choice { label, note, chosen, cmd } => {
                let (fill, front) = if *chosen { (ACCENT, INK) } else { (ROW, TEXT) };
                if self.button(rect, (n, 0), fill, 16.0) {
                    self.events.push(Event::Cmd(cmd.clone()));
                }
                let used = if *chosen {
                    // Drawn: the interface font has no tick.
                    let tick = [pos2(right - 12.0, mid), pos2(right - 8.0, mid + 4.0), pos2(right, mid - 5.0)];
                    self.painter.line_segment([tick[0], tick[1]], Stroke::new(2.0, INK));
                    self.painter.line_segment([tick[1], tick[2]], Stroke::new(2.0, INK));
                    12.0
                } else {
                    self.line(pos2(right, mid), Align2::RIGHT_CENTER, 170.0, 12.0, false, MUTED, note)
                };
                self.line(pos2(left, mid), Align2::LEFT_CENTER, right - left - used - 12.0, 15.0, true, front, label);
            }
            Block::Toggle { label, on, cmd } => {
                if self.button(rect, (n, 0), ROW, 16.0) {
                    self.events.push(Event::Cmd(cmd.clone()));
                }
                self.line(pos2(left, mid), Align2::LEFT_CENTER, right - left - 52.0, 14.0, false, TEXT, label);
                let t = self.ui.ctx().animate_bool_with_time(Id::new(("switch", label)), *on, 0.18);
                let track = Rect::from_min_size(pos2(right - 40.0, mid - 11.0), vec2(40.0, 22.0));
                self.painter.rect_filled(track, 11.0, if *on { ACCENT } else { Color32::from_white_alpha(42) });
                let knob = pos2(track.left() + 11.0 + 18.0 * t, mid);
                self.painter.circle_filled(knob, 8.0, if *on { INK } else { TEXT });
            }
            Block::Link { label, value, primary, cmd } => {
                let (fill, front) = if *primary { (ACCENT, INK) } else { (ROW, TEXT) };
                if self.button(rect, (n, 0), fill, 16.0) {
                    self.events.push(Event::Cmd(cmd.clone()));
                }
                let quiet = if *primary { INK } else { MUTED };
                let used = self.line(pos2(right, mid), Align2::RIGHT_CENTER, 220.0, 13.0, false, quiet, value);
                self.line(pos2(left, mid), Align2::LEFT_CENTER, right - left - used - 12.0, 14.0, *primary, front, label);
            }
            Block::Stat { label, value } => {
                self.painter.rect_filled(rect, 16.0, ROW);
                self.line(pos2(left, mid), Align2::LEFT_CENTER, 220.0, 14.0, false, TEXT, label);
                self.line(pos2(right, mid), Align2::RIGHT_CENTER, 180.0, 14.0, true, TEXT, value);
            }
            Block::Bars(gaps) => {
                self.painter.rect_filled(rect, 22.0, TILE);
                self.painter.text(pos2(left, rect.top() + 17.0), Align2::LEFT_CENTER, "Frame pacing", font(12.0, false), MUTED);
                let usual = gaps.iter().sum::<f64>() / gaps.len().max(1) as f64;
                let step = (right - left) / gaps.len().max(1) as f32;
                for (i, gap) in gaps.iter().enumerate() {
                    let h = (24.0 * gap / usual.max(0.1)).clamp(2.0, 48.0) as f32;
                    let bar = Rect::from_min_size(pos2(left + i as f32 * step, rect.bottom() - 10.0 - h), vec2(step * 0.6, h));
                    self.painter.rect_filled(bar, 1.0, ACCENT);
                }
            }
            Block::Text { text, colour } => {
                let galley = self.painter.layout(text.clone(), font(13.0, false), *colour, rect.width() - 24.0);
                self.painter.galley(rect.left_top() + vec2(12.0, 6.0), galley, *colour);
            }
        }
    }

    fn slider(&mut self, n: (usize, usize), rect: Rect, slider: &Slider<C>) {
        self.painter.rect_filled(rect, 22.0, TILE);
        let (low, high) = slider.range;
        let track = Rect::from_min_max(pos2(rect.left() + 18.0, rect.top() + 55.0), pos2(rect.right() - 18.0, rect.top() + 61.0));
        // The whole lower half takes the drag; a thin line is hard to hit.
        let grab = Rect::from_min_max(pos2(rect.left(), rect.top() + 36.0), rect.max);
        if let Some(response) = self.sense(grab, n, Sense::click_and_drag()) {
            if response.is_pointer_button_down_on() {
                if let Some(p) = response.interact_pointer_pos() {
                    let part = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
                    let value = low + ((part * (high - low) as f32 / 5.0).round() as i32) * 5;
                    if value != slider.value {
                        self.events.push(Event::Cmd((slider.cmd)(value.clamp(low, high))));
                    }
                }
            }
        }
        let part = (slider.value - low) as f32 / (high - low).max(1) as f32;
        let knob = pos2(track.left() + track.width() * part.clamp(0.0, 1.0), track.center().y);
        self.painter.rect_filled(track, 3.0, Color32::from_white_alpha(42));
        self.painter.rect_filled(Rect::from_min_max(track.min, pos2(knob.x, track.bottom())), 3.0, ACCENT);
        self.painter.circle_filled(knob, 8.0, ACCENT);
        let used = self.line(pos2(rect.right() - 18.0, rect.top() + 25.0), Align2::RIGHT_CENTER, 90.0, 15.0, true, TEXT, &slider.shown);
        let room = rect.width() - used - 44.0;
        self.line(pos2(rect.left() + 18.0, rect.top() + 25.0), Align2::LEFT_CENTER, room, 12.0, false, MUTED, &slider.label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_on_hover_and_closes_after_leaving() {
        let mut h = Hover::default();
        assert!(h.update(true, false, 1.0).is_some());
        assert!(!h.open, "a pointer passing by does not open it");
        h.update(true, false, 1.1);
        assert!(h.open);
        assert!(h.update(false, false, 2.0).is_some());
        h.update(false, false, 2.1);
        assert!(h.open);
        h.update(true, false, 2.12);
        h.update(false, false, 2.2);
        h.update(false, false, 2.3);
        assert!(h.open, "coming back starts the wait again");
        h.update(false, false, 2.4);
        assert!(!h.open);
    }

    #[test]
    fn stays_while_dragging_or_held() {
        let mut h = Hover::default();
        h.show();
        h.update(false, false, 10.0);
        h.update(false, false, 20.0);
        assert!(h.open);
        h.close();
        h.update(true, false, 30.0);
        h.update(true, false, 30.1);
        h.update(false, true, 31.0);
        h.update(false, true, 40.0);
        assert!(h.open);
    }

    /// Runs the island in egui with a made-up mouse, one frame per call.
    struct Rig {
        ctx: egui::Context,
        island: Island<u8>,
        time: f64,
        /// Rows under the tiles, to make the view taller or shorter.
        rows: usize,
    }

    impl Rig {
        fn new() -> Rig {
            let ctx = egui::Context::default();
            theme(&ctx);
            Rig { ctx, island: Island::default(), time: 0.0, rows: 0 }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> Vec<Event<u8>> {
            self.time += 0.02;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (island, rows, mut out) = (&mut self.island, self.rows, Vec::new());
            let _ = self.ctx.run(input, |ctx| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                    let tile = |cmd| Tile::Press { label: "a".into(), value: "b".into(), width: 0.0, cmd };
                    let content = Content {
                        key: rows as u32,
                        head: Head::Home { figures: "x".into(), tab: 0 },
                        blocks: std::iter::once(Block::Tiles(vec![tile(1), tile(2)]))
                            .chain((0..rows).map(|_| Block::Stat { label: "a".into(), value: "b".into() }))
                            .collect(),
                        rest: "x".into(),
                        idle_alpha: 0.0,
                    };
                    out = island.show(ui, ui.max_rect(), content);
                });
            });
            out
        }

        fn wait(&mut self, seconds: f64) {
            for _ in 0..(seconds / 0.02) as usize {
                self.frame(Vec::new());
            }
        }

        fn move_to(&mut self, x: f32, y: f32) {
            self.frame(vec![egui::Event::PointerMoved(pos2(x, y))]);
        }

        fn click(&mut self, x: f32, y: f32) -> Vec<Event<u8>> {
            self.move_to(x, y);
            let button = |pressed| egui::Event::PointerButton {
                pos: pos2(x, y),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            let mut out = self.frame(vec![button(true)]);
            out.extend(self.frame(vec![button(false)]));
            out
        }
    }

    #[test]
    fn hovering_opens_it_and_its_tiles_and_tabs_can_be_clicked() {
        let mut rig = Rig::new();
        rig.wait(0.1);
        // The pill is faded out here, and hovering where it is still opens it.
        rig.move_to(640.0, 34.0);
        rig.wait(1.0);
        assert!(rig.island.hover.open);
        assert!((rig.island.rect.width() - WIDTH).abs() < 1.0, "{:?}", rig.island.rect);
        let (left, top) = (rig.island.rect.left(), rig.island.rect.top());
        assert!(matches!(rig.click(left + 60.0, top + HEAD + 40.0)[..], [Event::Cmd(1)]));
        assert!(matches!(rig.click(left + 380.0, top + HEAD + 40.0)[..], [Event::Cmd(2)]));
        // The third of the four section icons.
        assert!(matches!(rig.click(left + WIDTH - 14.0 - 2.0 * 42.0 + 20.0, top + 28.0)[..], [Event::Tab(2)]));
        // Just past the edge still counts; further off it goes at once.
        let bottom = rig.island.rect.bottom();
        rig.move_to(640.0, bottom + 6.0);
        rig.wait(1.0);
        assert!(rig.island.hover.open);
        rig.move_to(640.0, bottom + 40.0);
        rig.wait(0.4);
        assert!(!rig.island.hover.open);
        rig.wait(1.0);
        assert!(!rig.island.hover.open);
        assert!((rig.island.rect.width() - REST.x).abs() < 1.0);
    }

    #[test]
    fn dismissed_by_hand_it_waits_for_the_pointer_to_leave() {
        let mut h = Hover::default();
        h.update(true, false, 1.0);
        h.update(true, false, 1.1);
        h.dismiss();
        h.update(true, false, 1.2);
        h.update(true, false, 2.0);
        assert!(!h.open);
        h.update(false, false, 2.1);
        h.update(true, false, 2.2);
        h.update(true, false, 2.3);
        assert!(h.open);
    }

    #[test]
    fn a_view_getting_shorter_does_not_close_it_under_the_pointer() {
        let mut rig = Rig::new();
        rig.rows = 5;
        rig.wait(0.1);
        rig.move_to(640.0, 34.0);
        rig.wait(1.0);
        let low = rig.island.rect.bottom() - 20.0;
        rig.move_to(640.0, low);
        rig.wait(0.2);
        rig.rows = 0;
        rig.wait(1.5);
        assert!(rig.island.hover.open);
        // Once back on it, the old height no longer counts.
        rig.move_to(640.0, 60.0);
        rig.wait(0.2);
        rig.move_to(640.0, low);
        rig.wait(0.6);
        assert!(!rig.island.hover.open);
    }

    #[test]
    fn spring_settles_on_its_target() {
        let mut s = Spring::default();
        let mut frames = 0;
        let mut most = 0.0f32;
        while s.step(440.0, 1.0 / 120.0) {
            most = most.max(s.at);
            frames += 1;
            assert!(frames < 240);
        }
        assert_eq!(s.at, 440.0);
        assert!(most < 470.0, "{most}");
    }
}
