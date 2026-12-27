# EON SCOPE

[한국어](README.md) | **English**

<p align="center"><img src="docs/eon-scope-ui.png" width="800" alt="EON SCOPE editor: 24-band spectrum with peak-hold markers above short-term loudness, true peak and stereo correlation meters"></p>

## Download

**[Download the latest release](https://github.com/EEF-SOWA/eon-scope/releases/latest)**

| Platform | File | Format |
| --- | --- | --- |
| macOS (Apple silicon) | `EON-SCOPE-macOS.zip` | VST3 |
| Windows x64 | `EON-SCOPE-Windows-x64.zip` | VST3 |

Each ZIP includes `INSTALL.txt` with install steps. The macOS build is ad-hoc signed, not notarized, so macOS can block it at first.

## Overview

A pass-through VST3 analyzer, written in Rust. It shows a 24-band spectrum, short-term loudness, true peak and stereo correlation for its track, and streams the same readings over local UDP so another program on your computer can follow the mix.

```text
Track in ──┬───────────────────────────────────────────► Track out (untouched)
           └─► 24 band-pass filters + LUFS / dBTP / correlation
                 └─► atomics ─┬─► editor
                              └─► sender thread ─► UDP 127.0.0.1:47123, 10×/s
```

The audio callback only runs the filters and stores the results in atomics. It does not allocate, lock or do I/O; the UDP socket lives on its own thread. The plugin adds no latency.

## Features

- **24-band spectrum**: log-spaced bands from 40 Hz to 16 kHz with about 300 ms smoothing, on a −72 to 0 dB grid. 0 dB is a full-scale sine in the band. Peak markers hold for 1.5 s, then fall.
- **Loudness**: short-term LUFS from K-weighted level over about 3 s. It is ungated and meant for mixing, not certified metering.
- **True peak**: 4× interpolated dBTP estimate. **CLIP** lights above 0 dBTP and stays on until you click it.
- **Stereo correlation**: −1 to +1 over about 300 ms. Below zero, in red, the track loses level in mono. A mono track reads +1.
- **UDP telemetry**: plain-text packets, sent only to your own computer.

*The screenshot is rendered by the plugin's own UI code with sample levels.*

## Controls

| Control | ID | Range | Default | Use |
|---|---|---|---|---|
| **Slot** | `slot` | `0`–`255` | `0` (Off) | Tells tracks apart in the UDP stream. `0` sends nothing. Use − / +, drag the number, or click it to type. |

The badge next to it shows the UDP target. **Active** means packets went out in the last half second; **Idle** means Slot is Off or the host is not running audio.

To follow several tracks, put one instance on each and give each its own slot.

## UDP packet

One ASCII datagram to `127.0.0.1:47123` every 100 ms while audio runs, 29 fields separated by single spaces:

```text
LAS2 <slot> <band 1> … <band 24> <LUFS> <true peak> <correlation>
```

| Field | Format | Notes |
|---|---|---|
| `LAS2` | text | Format name and version |
| slot | integer, `1`–`255` | The Slot parameter |
| bands 1–24 | dB, 1 decimal | Low to high; centre of band *n* is `40 × 400^((n − 1) / 23)` Hz |
| LUFS | 1 decimal | Short-term loudness |
| true peak | dBTP, 1 decimal | Falls 20 dB per second after a peak |
| correlation | 2 decimals | `-1.00` to `1.00`, `0.00` for silence |

Silence reads `-100.0`. To watch the packets:

```sh
nc -ul 127.0.0.1 47123
```

UDP does not confirm delivery, so **Active** does not mean that a program is listening.

## Build

Needs a current Rust toolchain; on macOS also the Xcode Command Line Tools.

```sh
cargo run --release -p xtask -- bundle la_spectrum --release
```

The plugin is written to `target/bundled/EON SCOPE.vst3`. To install it on macOS:

```sh
cp -R "target/bundled/EON SCOPE.vst3" ~/Library/Audio/Plug-Ins/VST3/
```

If you installed an older build named `LA Spectrum.vst3` or `la_spectrum.vst3`, remove it first: they all have the same plugin ID, so sessions keep working.

## Testing

```sh
cargo test
cargo clippy --all-targets
pluginval --strictness-level 10 --validate "target/bundled/EON SCOPE.vst3"
```

Version 0.1.0 passes all three on macOS 15 (Apple silicon). These checks do not cover Windows, Linux or individual DAWs.

`cargo test` also renders the editor and compares it with the screenshot above. After a UI change, update the image with `UPDATE_SCREENSHOT=1 cargo test screenshot`.

## License

The source code is under the [ISC license](LICENSE).

- **VST3 binaries**: [NIH-plug](https://github.com/robbert-vdh/nih-plug#licensing) uses GPLv3-licensed VST3 bindings, so a compiled plugin that you distribute must also comply with the GPLv3.
- **Fonts**: [Mona Sans](assets/fonts/MonaSans-OFL.txt) and [Geist Mono](assets/fonts/Geist-OFL.txt) are under the SIL Open Font License 1.1.
