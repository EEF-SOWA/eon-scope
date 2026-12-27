//! The plugin window. It reads the `Shared` atomics and `SpectrumParams`, and writes only the
//! Slot parameter, through `ParamSetter`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use nih_plug::prelude::{Editor, ParamSetter};
use nih_plug_egui::egui::{
    self, epaint::Vertex, pos2, vec2, Align2, Color32, CornerRadius, FontData, FontDefinitions,
    FontFamily, FontId, Mesh, Painter, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, TextStyle, Ui,
};
use nih_plug_egui::{create_egui_editor, EguiState};

use crate::bands::{BANDS, FLOOR_DB, HIGH_HZ, LOW_HZ};
use crate::{Shared, SpectrumParams, PORT};

pub const WIDTH: f32 = 800.0;
pub const HEIGHT: f32 = 496.0;

const BG: Color32 = Color32::from_rgb(0x0e, 0x10, 0x13);
const PANEL: Color32 = Color32::from_rgb(0x15, 0x18, 0x1c);
const RAISED: Color32 = Color32::from_rgb(0x20, 0x25, 0x2b);
const LINE: Color32 = Color32::from_rgb(0x2a, 0x30, 0x37);
const TEXT: Color32 = Color32::from_rgb(0xec, 0xe9, 0xe2);
const MUTED: Color32 = Color32::from_rgb(0x9d, 0xa4, 0xac);
const BAR_LOW: Color32 = Color32::from_rgb(0x2c, 0x40, 0x4a);
const BAR_HIGH: Color32 = Color32::from_rgb(0xd3, 0xe6, 0xe8);
const ACCENT: Color32 = Color32::from_rgb(0xf2, 0xa9, 0x3b);
const CLIP: Color32 = Color32::from_rgb(0xff, 0x5a, 0x4f);

const CAPTION: f32 = 10.5;
const LABEL: f32 = 11.5;
const VALUE: f32 = 20.0;

/// Bottom of the spectrum grid; the top is 0 dB.
const GRID_DB: f32 = -72.0;
/// Bottom of the loudness and true peak bars; the top is 0 dB.
const METER_DB: f32 = -60.0;
const PEAK_HOLD_S: f64 = 1.5;
const PEAK_FALL_DB_S: f32 = 20.0;
const BAR_FALL_DB_S: f32 = 40.0;
/// Audio and packets count as stopped after this long without a new one.
const STALE_S: f64 = 0.5;

/// Remembers when a counter last moved.
#[derive(Default)]
struct Activity {
    seen: Option<u32>,
    until: f64,
}

impl Activity {
    fn update(&mut self, count: u32, now: f64) -> bool {
        if self.seen.replace(count).is_some_and(|c| c != count) {
            self.until = now + STALE_S;
        }
        now < self.until
    }
}

/// What the window shows: the latest readings plus peak hold and the clip latch.
pub struct View {
    levels: [f32; BANDS],
    peaks: [f32; BANDS],
    peak_until: [f64; BANDS],
    lufs: f32,
    true_peak: f32,
    correlation: f32,
    clipped: bool,
    sending: bool,
    audio: Activity,
    packets: Activity,
}

impl Default for View {
    fn default() -> Self {
        Self {
            levels: [FLOOR_DB; BANDS],
            peaks: [FLOOR_DB; BANDS],
            peak_until: [0.0; BANDS],
            lufs: FLOOR_DB,
            true_peak: FLOOR_DB,
            correlation: 0.0,
            clipped: false,
            sending: false,
            audio: Activity::default(),
            packets: Activity::default(),
        }
    }
}

impl View {
    fn update(&mut self, shared: &Shared, now: f64, dt: f32) {
        self.sending = self
            .packets
            .update(shared.sent.load(Ordering::Relaxed), now);
        // The atomics keep their last values when audio stops, so fall back to silence.
        let running = self
            .audio
            .update(shared.blocks.load(Ordering::Relaxed), now);
        let (levels, meters) = if running {
            (shared.levels(), shared.meters())
        } else {
            ([FLOOR_DB; BANDS], [FLOOR_DB, FLOOR_DB, 0.0])
        };
        [self.lufs, self.true_peak, self.correlation] = meters;
        self.clipped |= self.true_peak > 0.0;
        for (i, level) in levels.into_iter().enumerate() {
            self.levels[i] = level.max(self.levels[i] - BAR_FALL_DB_S * dt);
            if self.levels[i] >= self.peaks[i] {
                self.peaks[i] = self.levels[i];
                self.peak_until[i] = now + PEAK_HOLD_S;
            } else if now >= self.peak_until[i] {
                self.peaks[i] = (self.peaks[i] - PEAK_FALL_DB_S * dt).max(self.levels[i]);
            }
        }
    }
}

pub(crate) fn create(params: Arc<SpectrumParams>, shared: Arc<Shared>) -> Option<Box<dyn Editor>> {
    create_egui_editor(
        EguiState::from_size(WIDTH as u32, HEIGHT as u32),
        View::default(),
        |ctx, view| {
            // Every opened window has its own clock, so old timestamps are meaningless.
            *view = View::default();
            setup(ctx);
        },
        move |ctx, setter, view| draw(ctx, setter, &params, &shared, view),
    )
}

fn line(color: Color32) -> Stroke {
    Stroke::new(1.0_f32, color)
}

fn title_family() -> FontFamily {
    FontFamily::Name("title".into())
}

fn sans(size: f32) -> FontId {
    FontId::proportional(size)
}

fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

pub fn setup(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::empty();
    let mut add = |name: &str, family: FontFamily, data: &'static [u8]| {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(data)));
        fonts.families.insert(family, vec![name.into()]);
    };
    add(
        "MonaSans",
        FontFamily::Proportional,
        include_bytes!("../assets/fonts/MonaSans-Regular.otf"),
    );
    add(
        "GeistMono",
        FontFamily::Monospace,
        include_bytes!("../assets/fonts/GeistMono-Regular.otf"),
    );
    add(
        "MonaSansCondensed",
        title_family(),
        include_bytes!("../assets/fonts/MonaSansCondensed-SemiBold.otf"),
    );
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, sans(CAPTION)),
            (TextStyle::Body, sans(LABEL)),
            (TextStyle::Button, mono(13.0)),
            (TextStyle::Monospace, mono(13.0)),
            (TextStyle::Heading, sans(VALUE)),
        ]
        .into();
        style.drag_value_text_style = TextStyle::Monospace;
        style.spacing.button_padding = vec2(4.0, 4.0);
        let v = &mut style.visuals;
        v.panel_fill = BG;
        v.window_fill = RAISED;
        v.window_stroke = line(LINE);
        v.extreme_bg_color = BG;
        v.selection.bg_fill = ACCENT.gamma_multiply(0.35);
        v.selection.stroke = line(ACCENT);
        v.widgets.noninteractive.fg_stroke.color = TEXT;
        for (w, fill, stroke) in [
            (&mut v.widgets.inactive, PANEL, LINE),
            (&mut v.widgets.hovered, RAISED, MUTED),
            // egui also draws the focused widget with this one.
            (&mut v.widgets.active, RAISED, ACCENT),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = line(stroke);
            w.fg_stroke = line(TEXT);
            w.corner_radius = CornerRadius::same(4);
            w.expansion = 0.0;
        }
    });
}

pub(crate) fn draw(
    ctx: &egui::Context,
    setter: &ParamSetter,
    params: &SpectrumParams,
    shared: &Shared,
    view: &mut View,
) {
    let (now, dt) = ctx.input(|i| (i.time, i.stable_dt.min(0.1)));
    view.update(shared, now, dt);
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(BG))
        .show(ctx, |ui| {
            header(ui, setter, params, view.sending);
            spectrum(
                ui.painter(),
                Rect::from_min_max(pos2(16.0, 56.0), pos2(784.0, 384.0)),
                view,
            );
            meters(
                ui,
                Rect::from_min_max(pos2(16.0, 400.0), pos2(784.0, 480.0)),
                view,
            );
        });
}

fn header(ui: &mut Ui, setter: &ParamSetter, params: &SpectrumParams, sending: bool) {
    let mid = 28.0;
    let p = ui.painter();
    let title = p.text(
        pos2(16.0, mid),
        Align2::LEFT_CENTER,
        "LA Spectrum",
        FontId::new(VALUE, title_family()),
        TEXT,
    );
    p.text(
        pos2(title.right() + 12.0, mid),
        Align2::LEFT_CENTER,
        "EON Audio",
        sans(LABEL),
        MUTED,
    );

    let badge = Rect::from_min_max(pos2(368.0, mid - 16.0), pos2(592.0, mid + 16.0));
    p.rect_stroke(badge, 4.0, line(LINE), StrokeKind::Inside);
    p.text(
        pos2(badge.left() + 12.0, mid),
        Align2::LEFT_CENTER,
        format!("UDP 127.0.0.1:{PORT}"),
        mono(LABEL),
        MUTED,
    );
    let (state, dot, color) = if sending {
        ("Active", ACCENT, TEXT)
    } else {
        ("Idle", LINE, MUTED)
    };
    p.circle_filled(pos2(badge.right() - 56.0, mid), 4.0, dot);
    p.text(
        pos2(badge.right() - 44.0, mid),
        Align2::LEFT_CENTER,
        state,
        sans(LABEL),
        color,
    );
    p.text(
        pos2(640.0, mid),
        Align2::RIGHT_CENTER,
        "Slot",
        sans(LABEL),
        MUTED,
    );
    let hint = if sending {
        "Sending readings ten times a second."
    } else if params.slot.value() == 0 {
        "Nothing is sent while Slot is Off."
    } else {
        "Waiting for the host to run audio."
    };
    ui.interact(badge, ui.id().with("badge"), Sense::hover())
        .on_hover_text(hint);
    slot_control(ui, setter, params, pos2(652.0, mid - 16.0));
}

fn slot_control(ui: &mut Ui, setter: &ParamSetter, params: &SpectrumParams, at: Pos2) {
    let slot = &params.slot;
    let set = |value: i32| {
        setter.begin_set_parameter(slot);
        setter.set_parameter(slot, value);
        setter.end_set_parameter(slot);
    };
    let value = slot.value();
    let button = vec2(32.0, 32.0);
    for (x, text, tip, target) in [
        (0.0, "−", "Previous slot", value - 1),
        (100.0, "+", "Next slot", value + 1),
    ] {
        ui.add_enabled_ui((0..=255).contains(&target), |ui| {
            let rect = Rect::from_min_size(at + vec2(x, 0.0), button);
            if ui
                .put(rect, egui::Button::new(text))
                .on_hover_text(tip)
                .clicked()
            {
                set(target);
            }
        });
    }

    let mut edited = value;
    let response = ui
        .put(
            Rect::from_min_size(at + vec2(36.0, 0.0), vec2(60.0, 32.0)),
            egui::DragValue::new(&mut edited)
                .range(0..=255)
                .speed(0.25)
                // Typing 12 must not pass through slot 1.
                .update_while_editing(false)
                .custom_formatter(|n, _| slot_text(n as i32))
                .custom_parser(parse_slot),
        )
        .on_hover_text("Tells tracks apart in the UDP stream. Drag, or click to type; 0 is Off.");
    if response.drag_started() {
        setter.begin_set_parameter(slot);
    }
    if edited != value {
        if response.dragged() || response.drag_stopped() {
            setter.set_parameter(slot, edited);
        } else {
            set(edited);
        }
    }
    if response.drag_stopped() {
        setter.end_set_parameter(slot);
    }
}

fn slot_text(slot: i32) -> String {
    if slot == 0 {
        "Off".into()
    } else {
        slot.to_string()
    }
}

fn parse_slot(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("off") {
        Some(0.0)
    } else {
        text.parse::<i32>().ok().map(f64::from)
    }
}

/// 0 at `floor` dB, 1 at 0 dB.
fn db_unit(db: f32, floor: f32) -> f32 {
    (1.0 - db / floor).clamp(0.0, 1.0)
}

fn hz_label(hz: f32) -> String {
    if hz >= 1000.0 {
        format!("{}k", hz / 1000.0)
    } else {
        format!("{hz}")
    }
}

fn gradient(p: &Painter, rect: Rect, corners: [Color32; 4]) {
    let mut mesh = Mesh::default();
    let points = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    mesh.vertices
        .extend(points.into_iter().zip(corners).map(|(pos, color)| Vertex {
            pos,
            uv: egui::epaint::WHITE_UV,
            color,
        }));
    mesh.indices = vec![0, 1, 2, 0, 2, 3];
    p.add(Shape::mesh(mesh));
}

fn spectrum(p: &Painter, panel: Rect, view: &View) {
    p.rect_filled(panel, 8.0, PANEL);
    let plot = Rect::from_min_max(panel.min + vec2(44.0, 16.0), panel.max - vec2(16.0, 28.0));
    let y_of = |db: f32| egui::lerp(plot.bottom()..=plot.top(), db_unit(db, GRID_DB));
    let column = plot.width() / BANDS as f32;
    let axis_y = plot.bottom() + 14.0;

    for step in 0..=6 {
        let db = -12 * step;
        let y = y_of(db as f32).round() + 0.5;
        p.hline(plot.x_range(), y, line(LINE));
        p.text(
            pos2(plot.left() - 8.0, y),
            Align2::RIGHT_CENTER,
            format!("{db}").replace('-', "−"),
            mono(CAPTION),
            MUTED,
        );
    }
    p.text(
        pos2(plot.left() - 8.0, axis_y),
        Align2::RIGHT_CENTER,
        "dB",
        sans(CAPTION),
        MUTED,
    );
    p.text(
        pos2(plot.right(), axis_y),
        Align2::RIGHT_CENTER,
        "Hz",
        sans(CAPTION),
        MUTED,
    );
    for hz in [50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0] {
        let band = (hz / LOW_HZ).ln() / (HIGH_HZ / LOW_HZ).ln() * (BANDS - 1) as f32;
        let x = (plot.left() + (band + 0.5) * column).round() + 0.5;
        p.vline(x, plot.bottom()..=plot.bottom() + 5.0, line(MUTED));
        p.text(
            pos2(x, axis_y),
            Align2::CENTER_CENTER,
            hz_label(hz),
            mono(CAPTION),
            MUTED,
        );
    }

    for i in 0..BANDS {
        let x0 = (plot.left() + i as f32 * column).round() + 3.0;
        let x1 = (plot.left() + (i + 1) as f32 * column).round() - 3.0;
        if view.levels[i] > GRID_DB {
            let top = BAR_LOW.lerp_to_gamma(BAR_HIGH, db_unit(view.levels[i], GRID_DB));
            gradient(
                p,
                Rect::from_min_max(pos2(x0, y_of(view.levels[i])), pos2(x1, plot.bottom())),
                [top, top, BAR_LOW, BAR_LOW],
            );
        }
        if view.peaks[i] > GRID_DB {
            let y = y_of(view.peaks[i]).round();
            p.rect_filled(
                Rect::from_min_max(pos2(x0, y - 2.0), pos2(x1, y)),
                0.0,
                ACCENT,
            );
        }
    }
}

fn reading(db: f32) -> String {
    if db <= FLOOR_DB {
        "−∞".into()
    } else {
        format!("{db:.1}").replace('-', "−")
    }
}

fn meters(ui: &mut Ui, strip: Rect, view: &mut View) {
    let column = strip.width() / 3.0;
    let cell = |i: usize| {
        Rect::from_min_size(
            strip.min + vec2(i as f32 * column, 0.0),
            vec2(column, strip.height()),
        )
        .shrink2(vec2(16.0, 0.0))
    };
    let p = ui.painter();
    for i in 1..3 {
        p.vline(
            strip.left() + i as f32 * column,
            strip.y_range(),
            line(LINE),
        );
    }

    let db_ticks = [
        (0.0, "−60"),
        (0.2, "−48"),
        (0.4, "−36"),
        (0.6, "−24"),
        (0.8, "−12"),
        (1.0, "0"),
    ];
    let lufs = meter_cell(
        p,
        cell(0),
        "Short-term",
        &reading(view.lufs),
        "LUFS",
        &db_ticks,
    );
    level_bar(p, lufs, view.lufs, BAR_HIGH);

    let peak_color = if view.true_peak > 0.0 { CLIP } else { BAR_HIGH };
    let peak = meter_cell(
        p,
        cell(1),
        "True peak",
        &reading(view.true_peak),
        "dBTP",
        &db_ticks,
    );
    level_bar(p, peak, view.true_peak, peak_color);

    let corr = meter_cell(
        p,
        cell(2),
        "Correlation",
        &format!("{:+.2}", view.correlation).replace('-', "−"),
        "",
        &[(0.0, "−1"), (0.5, "0"), (1.0, "+1")],
    );
    let zero = corr.center().x;
    let x = zero + view.correlation * corr.width() / 2.0;
    p.rect_filled(
        Rect::from_x_y_ranges(zero.min(x)..=zero.max(x), corr.y_range()),
        0.0,
        // Below zero the track loses level in mono.
        if view.correlation < 0.0 {
            CLIP
        } else {
            BAR_HIGH
        },
    );
    p.vline(zero, corr.y_range().expand(2.0), line(TEXT));

    clip_lamp(ui, cell(1).min + vec2(64.0, -4.0), &mut view.clipped);
}

/// Draws the label, value and scale of one meter and returns the rect of its empty bar.
fn meter_cell(
    p: &Painter,
    cell: Rect,
    label: &str,
    value: &str,
    unit: &str,
    ticks: &[(f32, &str)],
) -> Rect {
    let row = cell.top() + 12.0;
    p.text(
        pos2(cell.left(), row),
        Align2::LEFT_CENTER,
        label,
        sans(LABEL),
        MUTED,
    );
    let mut right = cell.right();
    if !unit.is_empty() {
        let unit = p.text(
            pos2(right, row + 2.0),
            Align2::RIGHT_CENTER,
            unit,
            sans(LABEL),
            MUTED,
        );
        right = unit.left() - 6.0;
    }
    p.text(
        pos2(right, row),
        Align2::RIGHT_CENTER,
        value,
        mono(VALUE),
        TEXT,
    );

    let bar = Rect::from_min_size(
        pos2(cell.left(), cell.top() + 36.0),
        vec2(cell.width(), 12.0),
    );
    p.rect_filled(bar, 0.0, RAISED);
    for (i, (at, text)) in ticks.iter().enumerate() {
        let x = egui::lerp(bar.x_range().min..=bar.x_range().max, *at);
        let align = if i == 0 {
            Align2::LEFT_CENTER
        } else if i + 1 == ticks.len() {
            Align2::RIGHT_CENTER
        } else {
            Align2::CENTER_CENTER
        };
        p.text(
            pos2(x, bar.bottom() + 16.0),
            align,
            text,
            mono(CAPTION),
            MUTED,
        );
    }
    bar
}

fn level_bar(p: &Painter, bar: Rect, db: f32, high: Color32) {
    let unit = db_unit(db, METER_DB);
    let end = BAR_LOW.lerp_to_gamma(high, unit);
    let fill = Rect::from_min_size(bar.min, vec2(bar.width() * unit, bar.height()));
    gradient(p, fill, [BAR_LOW, end, end, BAR_LOW]);
}

/// Stays lit after a true peak above 0 dBTP until it is clicked.
fn clip_lamp(ui: &mut Ui, at: Pos2, clipped: &mut bool) {
    let hit = Rect::from_min_size(at, vec2(48.0, 32.0));
    let response = ui
        .interact(hit, ui.id().with("clip"), Sense::click())
        .on_hover_text("Lights above 0 dBTP. Click to clear.");
    if response.clicked() {
        *clipped = false;
    }
    let lamp = hit.shrink2(vec2(4.0, 7.0));
    let (fill, text) = if *clipped { (CLIP, BG) } else { (BG, MUTED) };
    let border = if response.has_focus() {
        ACCENT
    } else if *clipped {
        CLIP
    } else if response.hovered() {
        MUTED
    } else {
        LINE
    };
    ui.painter()
        .rect(lamp, 4.0, fill, line(border), StrokeKind::Inside);
    ui.painter().text(
        lamp.center(),
        Align2::CENTER_CENTER,
        "CLIP",
        sans(CAPTION),
        text,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks_hold_then_fall_and_stopped_audio_reads_silence() {
        let shared = Shared::default();
        let mut view = View::default();
        let mut step = |blocks: u32, level: f32, now: f64| {
            shared.blocks.store(blocks, Ordering::Relaxed);
            shared.levels[0].store(level.to_bits(), Ordering::Relaxed);
            shared.meters[1].store((level + 6.5).to_bits(), Ordering::Relaxed);
            view.update(&shared, now, 0.1);
            (view.levels[0], view.peaks[0], view.true_peak, view.clipped)
        };
        step(0, -6.0, 0.0);
        assert_eq!(step(1, -6.0, 0.1), (-6.0, -6.0, 0.5, true));
        // The bar falls at its own rate, the peak stays, the clip lamp latches.
        assert_eq!(step(2, -60.0, 0.2), (-10.0, -6.0, -53.5, true));
        // The hold is over 1.5 s after the peak.
        let (level, peak, ..) = step(3, -60.0, 1.7);
        assert_eq!((level, peak), (-14.0, -8.0));
        // No new block for longer than STALE_S.
        assert_eq!(step(3, -6.0, 2.3).2, FLOOR_DB);
    }

    #[test]
    fn slot_text_round_trips() {
        for slot in [0, 1, 255] {
            assert_eq!(parse_slot(&slot_text(slot)), Some(slot as f64));
        }
        assert_eq!(parse_slot("x"), None);
    }
}
