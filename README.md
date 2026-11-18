# LA Spectrum

A pass-through VST3 analyzer for the live-assistant app. It measures 24 log-spaced band levels
(40 Hz to 16 kHz) of its track and sends them as UDP text to `127.0.0.1:47123` ten times a
second while audio runs: `LAS1 <slot> <24 levels in dB>`. The app sets the **Slot** parameter
(1 to 255) to tell tracks apart; slot 0 sends nothing. Audio passes through untouched.

```sh
cargo test
cargo run --release -p xtask -- bundle la_spectrum --release
pluginval --strictness-level 10 --validate target/bundled/la_spectrum.vst3
cp -R target/bundled/la_spectrum.vst3 ~/Library/Audio/Plug-Ins/VST3/
```

The audio thread only runs the filter bank and stores atomics; the UDP send happens on a
sender thread started in `initialize`.
