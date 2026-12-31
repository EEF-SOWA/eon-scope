//! EON SCOPE: a pass-through analyzer for the live-assistant app. It measures 24 band levels
//! plus short-term loudness, true peak and stereo correlation
//! of its track and sends them over UDP to 127.0.0.1:47123 ten times a second, tagged with the
//! Slot parameter the app sets. Audio passes through untouched.

// `nih_export_vst3!` of the pinned nih-plug revision trips this lint on current Rust.
#![allow(semicolon_in_expressions_from_non_local_macros)]

use std::net::UdpSocket;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use nih_plug::prelude::*;

pub mod bands;
mod editor;
pub mod meter;
#[cfg(test)]
mod snapshot;

use bands::{Analyzer, BANDS};
use meter::Meter;

pub const PORT: u16 = 47123;

#[derive(Params)]
struct SpectrumParams {
    /// Set by the app to tell tracks apart; 0 sends nothing.
    #[id = "slot"]
    slot: IntParam,
}

impl Default for SpectrumParams {
    fn default() -> Self {
        Self {
            slot: IntParam::new("Slot", 0, IntRange::Linear { min: 0, max: 255 }),
        }
    }
}

/// Written by the audio thread, read by the sender thread and the editor. f32 bits per band.
struct Shared {
    levels: [AtomicU32; BANDS],
    /// LUFS, true peak dBTP and correlation, as f32 bits.
    meters: [AtomicU32; 3],
    slot: AtomicI32,
    /// Bumped every block, so the sender only sends while audio is running.
    blocks: AtomicU32,
    /// Bumped by the sender thread for every packet that went out.
    sent: AtomicU32,
    stop: AtomicBool,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            levels: std::array::from_fn(|_| AtomicU32::new(bands::FLOOR_DB.to_bits())),
            meters: [
                AtomicU32::new(meter::FLOOR_DB.to_bits()),
                AtomicU32::new(meter::FLOOR_DB.to_bits()),
                AtomicU32::new(0f32.to_bits()),
            ],
            slot: AtomicI32::new(0),
            blocks: AtomicU32::new(0),
            sent: AtomicU32::new(0),
            stop: AtomicBool::new(false),
        }
    }
}

impl Shared {
    fn levels(&self) -> [f32; BANDS] {
        std::array::from_fn(|i| f32::from_bits(self.levels[i].load(Ordering::Relaxed)))
    }

    fn meters(&self) -> [f32; 3] {
        std::array::from_fn(|i| f32::from_bits(self.meters[i].load(Ordering::Relaxed)))
    }
}

struct LaSpectrum {
    params: Arc<SpectrumParams>,
    analyzer: Analyzer,
    meter: Meter,
    shared: Arc<Shared>,
    sender: Option<std::thread::JoinHandle<()>>,
}

impl Default for LaSpectrum {
    fn default() -> Self {
        Self {
            params: Arc::new(SpectrumParams::default()),
            analyzer: Analyzer::new(48_000.0),
            meter: Meter::new(48_000.0),
            shared: Arc::new(Shared::default()),
            sender: None,
        }
    }
}

/// Sends the latest levels every 100 ms while audio runs. Off the audio thread on purpose.
fn send_loop(shared: Arc<Shared>) {
    let Ok(socket) = UdpSocket::bind("127.0.0.1:0") else {
        return;
    };
    let mut text = String::with_capacity(256);
    let mut seen = 0;
    while !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
        let blocks = shared.blocks.load(Ordering::Relaxed);
        let slot = shared.slot.load(Ordering::Relaxed);
        if blocks == seen || slot == 0 {
            continue;
        }
        seen = blocks;
        bands::packet(slot, &shared.levels(), shared.meters(), &mut text);
        if socket.send_to(text.as_bytes(), ("127.0.0.1", PORT)).is_ok() {
            shared.sent.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Drop for LaSpectrum {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.sender.take() {
            let _ = t.join();
        }
    }
}

impl Plugin for LaSpectrum {
    const NAME: &'static str = "EON SCOPE";
    const VENDOR: &'static str = "EON Audio";
    const URL: &'static str = "https://github.com/EEF-SOWA/eon-scope";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        editor::create(self.params.clone(), self.shared.clone())
    }

    fn initialize(
        &mut self,
        _layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        _context: &mut impl InitContext<Self>,
    ) -> bool {
        self.analyzer = Analyzer::new(buffer_config.sample_rate);
        self.meter = Meter::new(buffer_config.sample_rate);
        if self.sender.is_none() {
            let shared = self.shared.clone();
            self.sender = std::thread::Builder::new()
                .name("la-spectrum-sender".into())
                .spawn(move || send_loop(shared))
                .ok();
        }
        true
    }

    fn reset(&mut self) {
        self.analyzer.reset();
        self.meter.reset();
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        _context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        // Mono sum of the channels; the audio itself is not touched.
        for mut frame in buffer.iter_samples() {
            let n = frame.len().max(1) as f32;
            let mut sum = 0.0;
            let (mut l, mut r) = (0.0, 0.0);
            for (i, s) in frame.iter_mut().enumerate() {
                sum += *s;
                if i == 0 {
                    (l, r) = (*s, *s); // mono: both sides the same
                } else if i == 1 {
                    r = *s;
                }
            }
            self.analyzer.push(sum / n);
            self.meter.push(l, r);
        }
        let levels = self.analyzer.levels_db();
        for (a, l) in self.shared.levels.iter().zip(levels.iter()) {
            a.store(l.to_bits(), Ordering::Relaxed);
        }
        let meters = [
            self.meter.lufs(),
            self.meter.true_peak_db(),
            self.meter.correlation(),
        ];
        for (a, v) in self.shared.meters.iter().zip(meters.iter()) {
            a.store(v.to_bits(), Ordering::Relaxed);
        }
        self.shared
            .slot
            .store(self.params.slot.value(), Ordering::Relaxed);
        self.shared.blocks.fetch_add(1, Ordering::Relaxed);
        ProcessStatus::Normal
    }
}

impl Vst3Plugin for LaSpectrum {
    const VST3_CLASS_ID: [u8; 16] = *b"EonScope00000001";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Fx, Vst3SubCategory::Analyzer];
}

nih_export_vst3!(LaSpectrum);
