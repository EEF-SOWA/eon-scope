//! Renders the real editor without a window: it lays the UI out with egui, rasterizes the
//! triangles in software and compares the result with `docs/la-spectrum-ui.png`.
//! `UPDATE_SCREENSHOT=1 cargo test screenshot` rewrites that file.

use std::fs::File;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

use nih_plug::prelude::*;
use nih_plug_egui::egui::{
    self,
    epaint::{ClippedShape, Primitive},
    pos2, vec2, Color32, Event, ImageData, Pos2, Rect, Shape, TextureId,
};

use crate::bands::BANDS;
use crate::editor::{self, View, HEIGHT, WIDTH};
use crate::{Shared, SpectrumParams};

const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/la-spectrum-ui.png");

/// A full mix: bass-heavy, a dip in the low mids, falling highs.
const MIX: [f32; BANDS] = [
    -25.4, -19.8, -15.2, -12.9, -14.1, -17.6, -20.3, -22.8, -21.5, -19.2, -20.7, -23.1, -22.4,
    -24.9, -26.2, -24.7, -27.5, -30.1, -29.3, -32.8, -35.6, -38.9, -43.7, -51.2,
];

/// Records what the editor asks the host to do with the Slot parameter.
#[derive(Default)]
struct Host(Mutex<Vec<Edit>>);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edit {
    Begin,
    Slot(i32),
    End,
}

impl GuiContext for Host {
    fn plugin_api(&self) -> PluginApi {
        PluginApi::Vst3
    }
    fn request_resize(&self) -> bool {
        false
    }
    unsafe fn raw_begin_set_parameter(&self, _: ParamPtr) {
        self.0.lock().unwrap().push(Edit::Begin);
    }
    unsafe fn raw_set_parameter_normalized(&self, _: ParamPtr, value: f32) {
        let slot = (value * 255.0).round() as i32;
        self.0.lock().unwrap().push(Edit::Slot(slot));
    }
    unsafe fn raw_end_set_parameter(&self, _: ParamPtr) {
        self.0.lock().unwrap().push(Edit::End);
    }
    fn get_state(&self) -> PluginState {
        unimplemented!()
    }
    fn set_state(&self, _: PluginState) {}
}

struct Texture {
    size: [usize; 2],
    pixels: Vec<Color32>,
}

impl Texture {
    fn apply(&mut self, delta: egui::epaint::ImageDelta) {
        let (size, pixels) = match delta.image {
            ImageData::Color(image) => (image.size, image.pixels.clone()),
            ImageData::Font(image) => (image.size, image.srgba_pixels(None).collect()),
        };
        let Some([x, y]) = delta.pos else {
            *self = Texture { size, pixels };
            return;
        };
        for (row, line) in pixels.chunks(size[0]).enumerate() {
            let start = (y + row) * self.size[0] + x;
            self.pixels[start..start + size[0]].copy_from_slice(line);
        }
    }

    /// Bilinear, clamped to the edge.
    fn sample(&self, uv: Pos2) -> [f32; 4] {
        let [w, h] = self.size;
        let x = (uv.x * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let y = (uv.y * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (fx, fy) = (x.fract(), y.fract());
        let mut out = [0.0; 4];
        for (tx, ty, weight) in [
            (x0, y0, (1.0 - fx) * (1.0 - fy)),
            (x1, y0, fx * (1.0 - fy)),
            (x0, y1, (1.0 - fx) * fy),
            (x1, y1, fx * fy),
        ] {
            let c = self.pixels[ty * w + tx].to_array();
            for (o, c) in out.iter_mut().zip(c) {
                *o += c as f32 / 255.0 * weight;
            }
        }
        out
    }
}

struct Window {
    ctx: egui::Context,
    params: SpectrumParams,
    shared: Shared,
    view: View,
    host: Host,
    font: Texture,
    scale: f32,
    frame: u32,
}

impl Window {
    /// An editor that has already seen a moment of audio.
    fn open(slot: i32, meters: [f32; 3], scale: f32) -> Self {
        let ctx = egui::Context::default();
        editor::setup(&ctx);
        let mut window = Window {
            ctx,
            params: SpectrumParams {
                slot: IntParam::new("Slot", slot, IntRange::Linear { min: 0, max: 255 }),
            },
            shared: Shared::default(),
            view: View::default(),
            host: Host::default(),
            font: Texture {
                size: [0, 0],
                pixels: Vec::new(),
            },
            scale,
            frame: 0,
        };
        for (a, v) in window.shared.meters.iter().zip(meters) {
            a.store(v.to_bits(), Ordering::Relaxed);
        }
        for _ in 0..59 {
            window.run(Vec::new());
        }
        window
    }

    /// One 60 Hz frame with new audio.
    fn run(&mut self, events: Vec<Event>) -> Vec<ClippedShape> {
        // Louder at first, so the peak markers end up above the bars.
        for (i, (a, db)) in self.shared.levels.iter().zip(MIX).enumerate() {
            let boost = if self.frame < 5 {
                2.0 + (i * 7 % 5) as f32
            } else {
                0.0
            };
            a.store((db + boost).to_bits(), Ordering::Relaxed);
        }
        self.shared.blocks.fetch_add(1, Ordering::Relaxed);
        if self.params.slot.value() != 0 {
            self.shared.sent.fetch_add(1, Ordering::Relaxed);
        }
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, HEIGHT))),
            time: Some(self.frame as f64 / 60.0),
            events,
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(self.scale);
        self.frame += 1;
        let setter = ParamSetter::new(&self.host);
        let output = self.ctx.run(input, |ctx| {
            editor::draw(ctx, &setter, &self.params, &self.shared, &mut self.view)
        });
        for (id, delta) in output.textures_delta.set {
            assert_eq!(id, TextureId::default());
            self.font.apply(delta);
        }
        output.shapes
    }

    /// The next frame as RGB pixels.
    fn pixels(&mut self) -> Vec<u8> {
        let shapes = self.run(Vec::new());
        rasterize(&self.ctx, shapes, &self.font, self.scale)
    }

    /// Presses at `from`, releases at `to`, and returns the edits the host saw.
    fn drag(&mut self, from: Pos2, to: Pos2) -> Vec<Edit> {
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        self.run(vec![Event::PointerMoved(from)]);
        self.run(vec![button(from, true)]);
        self.run(vec![Event::PointerMoved(to)]);
        self.run(vec![button(to, false)]);
        self.host.0.lock().unwrap().drain(..).collect()
    }
}

fn rasterize(
    ctx: &egui::Context,
    shapes: Vec<ClippedShape>,
    font: &Texture,
    scale: f32,
) -> Vec<u8> {
    let (w, h) = ((WIDTH * scale) as usize, (HEIGHT * scale) as usize);
    let mut canvas = vec![[0.0f32; 3]; w * h];
    let cross = |a: Pos2, b: Pos2, p: Pos2| (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
    for primitive in ctx.tessellate(shapes, scale) {
        let clip = primitive.clip_rect * scale;
        let Primitive::Mesh(mesh) = primitive.primitive else {
            panic!("the editor draws no callbacks");
        };
        for t in mesh.indices.as_chunks::<3>().0 {
            let mut v = [0, 1, 2].map(|i| {
                let v = mesh.vertices[t[i] as usize];
                (pos2(v.pos.x * scale, v.pos.y * scale), v.uv, v.color)
            });
            let mut area = cross(v[0].0, v[1].0, v[2].0);
            if area == 0.0 {
                continue;
            }
            if area < 0.0 {
                v.swap(1, 2);
                area = -area;
            }
            let bounds = Rect::from_points(&v.map(|v| v.0)).intersect(clip);
            for y in bounds.top().max(0.0) as usize..(bounds.bottom().ceil() as usize).min(h) {
                for x in bounds.left().max(0.0) as usize..(bounds.right().ceil() as usize).min(w) {
                    let p = pos2(x as f32 + 0.5, y as f32 + 0.5);
                    if !clip.contains(p) {
                        continue;
                    }
                    // A pixel on an edge two triangles share belongs to only one of them.
                    let weights = [(1, 2), (2, 0), (0, 1)].map(|(a, b)| {
                        let (a, b) = (v[a].0, v[b].0);
                        let e = cross(a, b, p);
                        let owns_edge = b.y < a.y || (b.y == a.y && b.x > a.x);
                        (e > 0.0 || (e == 0.0 && owns_edge)).then_some(e / area)
                    });
                    let [Some(a), Some(b), Some(c)] = weights else {
                        continue;
                    };
                    let mix = |f: &dyn Fn(usize) -> f32| a * f(0) + b * f(1) + c * f(2);
                    let uv = pos2(mix(&|i| v[i].1.x), mix(&|i| v[i].1.y));
                    let texel = font.sample(uv);
                    // Premultiplied blending in gamma space, like egui's OpenGL backend.
                    let source: [f32; 4] = std::array::from_fn(|ch| {
                        texel[ch] * mix(&|i| v[i].2.to_array()[ch] as f32 / 255.0)
                    });
                    for (d, s) in canvas[y * w + x].iter_mut().zip(source) {
                        *d = s + *d * (1.0 - source[3]);
                    }
                }
            }
        }
    }
    canvas
        .iter()
        .flatten()
        .map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8)
        .collect()
}

fn write_png(path: &str, rgb: &[u8], scale: f32) {
    let file = File::create(path).unwrap();
    let mut encoder = png::Encoder::new(file, (WIDTH * scale) as u32, (HEIGHT * scale) as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_compression(png::Compression::Best);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(rgb).unwrap();
}

#[test]
fn screenshot_is_current() {
    let rgb = Window::open(3, [-14.2, -1.1, 0.74], 1.0).pixels();
    if std::env::var_os("UPDATE_SCREENSHOT").is_some() {
        write_png(PATH, &rgb, 1.0);
        return;
    }
    let mut reader = png::Decoder::new(File::open(PATH).unwrap())
        .read_info()
        .unwrap();
    let mut golden = vec![0; reader.output_buffer_size()];
    reader.next_frame(&mut golden).unwrap();
    assert_eq!(golden.len(), rgb.len());
    let changed = golden
        .chunks(3)
        .zip(rgb.chunks(3))
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 3))
        .count();
    assert!(
        changed * 1000 <= rgb.len() / 3,
        "{changed} pixels differ; run UPDATE_SCREENSHOT=1 cargo test screenshot"
    );
}

#[test]
fn text_is_large_enough_inside_the_window_and_never_overlaps() {
    let window = Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, HEIGHT));
    // The widest readings, and an idle window with Slot off.
    for (slot, meters) in [(255, [-100.0, -99.9, -1.0]), (0, [-59.9, 12.3, 1.0])] {
        for scale in [1.0, 1.5, 2.0] {
            let shapes = Window::open(slot, meters, scale).run(Vec::new());
            let mut texts: Vec<(Rect, String)> = Vec::new();
            for clipped in &shapes {
                collect_text(
                    &clipped.shape,
                    clipped.clip_rect.intersect(window),
                    &mut texts,
                );
            }
            assert!(texts.len() > 30, "{}", texts.len());
            for (i, (a, name)) in texts.iter().enumerate() {
                for (b, other) in &texts[i + 1..] {
                    assert!(!a.intersects(*b), "{name:?} overlaps {other:?} at {scale}");
                }
            }
        }
    }
}

#[test]
fn slot_edits_reach_the_host_as_complete_gestures() {
    let mut window = Window::open(3, [-14.2, -1.1, 0.74], 1.0);
    let (minus, value, plus) = (pos2(668.0, 28.0), pos2(718.0, 28.0), pos2(768.0, 28.0));
    assert_eq!(
        window.drag(plus, plus),
        [Edit::Begin, Edit::Slot(4), Edit::End]
    );
    assert_eq!(
        window.drag(minus, minus),
        [Edit::Begin, Edit::Slot(2), Edit::End]
    );
    let edits = window.drag(value, value + vec2(40.0, 0.0));
    assert_eq!(edits.first(), Some(&Edit::Begin));
    assert_eq!(edits.last(), Some(&Edit::End));
    assert!(edits.len() > 2, "{edits:?}");
    assert!(edits[1..edits.len() - 1]
        .iter()
        .all(|e| matches!(e, Edit::Slot(4..=255))));

    // Slot 0 is the lowest: its minus button is disabled.
    let mut off = Window::open(0, [-100.0, -100.0, 0.0], 1.0);
    assert_eq!(off.drag(minus, minus), []);
}

#[test]
fn typing_sets_the_slot_once() {
    let mut window = Window::open(3, [-14.2, -1.1, 0.74], 1.0);
    let value = pos2(718.0, 28.0);
    assert_eq!(window.drag(value, value), []);
    window.run(vec![]);
    window.run(vec![Event::Text("12".into())]);
    window.run(vec![Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    }]);
    window.run(vec![]);
    let edits: Vec<Edit> = window.host.0.lock().unwrap().drain(..).collect();
    assert_eq!(edits, [Edit::Begin, Edit::Slot(12), Edit::End]);
}

fn collect_text(shape: &Shape, clip: Rect, out: &mut Vec<(Rect, String)>) {
    match shape {
        Shape::Text(text) => {
            let name = text.galley.text().to_string();
            // Ink bounds, without the line spacing.
            let rect = text.galley.mesh_bounds.translate(text.pos.to_vec2());
            assert!(clip.contains_rect(rect), "{name:?} is clipped");
            for section in &text.galley.job.sections {
                assert!(section.format.font_id.size >= 10.5, "{name:?} is too small");
            }
            out.push((rect, name));
        }
        Shape::Vec(shapes) => shapes.iter().for_each(|s| collect_text(s, clip, out)),
        _ => {}
    }
}
