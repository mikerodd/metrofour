# MetroFour

A simple VST3 metronome plugin written in Rust (1.93+) on
[nice-plug](https://codeberg.org/RustAudio/nice-plug) — no JUCE. Builds and
runs on Linux and Windows.

MetroFour is an instrument-style plugin (stereo output, no audio or MIDI
input) that generates clicks synced to the host transport: a higher
accented click on beat 1 of every bar and a lower click on every other
beat, for any time signature (3/4, 7/8, 6/8, …). It is meant to sit inside
a host such as spaph and follow its tempo and play/stop state, with a
minimal editor for the meter and click volumes.

## Behaviour

- Instrument-style plugin: stereo output, no audio/MIDI input.
- Follows the host transport through the VST3 process context: silent while
  stopped, freezes on pause (resuming mid-beat), follows tempo changes, and
  starts on an accented beat 1 after stop/play-from-zero.
- Two synthesized clicks (no audio assets): a ~2 kHz accent on beat 1 and a
  ~1 kHz click on every other beat, each a short sine burst with exponential
  decay generated at the session sample rate.
- Any meter via the `numerator` (1–32) and `denominator` (1/2, 1/4, 1/8,
  1/16) parameters — 3/4, 7/8, 6/8, … Meter changes apply at the next bar.
- Host time signature: defaults to 4/4 from the parameters. If the host later
  *changes* the time signature it reports in the process context (e.g. a
  future spaph transport time signature), MetroFour adopts the new meter at
  the next bar. The first host value seen in a stream is adopted only when
  the parameters are still at their 4/4 default (fresh plugin in a host
  whose project starts in another meter); otherwise it is just a baseline,
  so a host's constant default (spaph currently always reports 4/4) never
  clobbers a manual non-default setting.

## Build

> Fresh clone: `.cargo/config.toml` points cargo at `vendor/`, which is not
> committed — a plain build will fail with a source-replacement error until
> you either generate `vendor/` (see "refresh" below) or temporarily remove
> the `[source.*]` section to fetch from crates.io. CI does the latter.

Dependencies are vendored into `vendor/`; builds run fully offline and keep
`CARGO_HOME` inside this directory (nothing is installed at user level):

```sh
cd metrofour
export CARGO_HOME="$PWD/.cargo-home"
cargo test -p metrofour
cargo xtask bundle metrofour --release   # -> target/bundled/metrofour.vst3
```

To refresh the vendored crates after changing dependencies:

```sh
export CARGO_HOME="$PWD/.cargo-home"
rm -rf vendor
# temporarily remove the [source.*] replacement from .cargo/config.toml,
# let cargo fetch, then:
cargo vendor vendor
# re-add the source replacement snippet printed by cargo vendor
```

### Building the `.vst3` package

Cargo has no built-in VST3 bundle target: a plain `cargo build` produces
only the raw shared library (`libmetrofour.so` / `metrofour.dll`). A
`.vst3` is a bundle *directory* — that library under
`Contents/x86_64-linux/` (or `Contents/x86_64-win/`, keeping the `.vst3`
name, on Windows) plus a `moduleinfo.json` — and assembling it is the
bundler's job. Hence the
xtask command above: `cargo xtask bundle metrofour --release` builds the
library and packages it into `target/bundled/metrofour.vst3` (our xtask
wrapper also writes the `moduleinfo.json`). The alternative is nice-plug's
standalone `cargo-nice-plug` binary (`cargo nice-plug bundle metrofour
--release`), which does the same packaging; this project uses the xtask
variant so nothing needs installing. On Windows the same commands produce
`metrofour.vst3` with an `x86_64-windows` payload, and GitHub Actions
(`.github/workflows/build.yml`) builds both OS bundles on every push.

## Use in spaph

```text
plugin load "<path-to>/metrofour.vst3" as metro auto
audio connect metro            # arm it (load-only plugins are not processed)
plugin param list metro        # numerator / denominator / volumes
transport bpm 90
transport play
plugin show metro              # optional: minimal egui editor (X11 on Linux)
transport stop
```

Note on `plugin param set` in spaph: the bracketed index shown by
`plugin param list` is the VST3 parameter ID (a hash, e.g. `1747334793` for
"Beats per bar"), and values are normalized `0..1` across each parameter's
range — so 7 beats per bar (range 1–32) is
`plugin param set metro 1747334793 0.1935`. The editor (above) is usually
the easier way to change the meter.

The editor is intentionally minimal: beats-per-bar slider, beat-unit combo,
click/accent volume sliders, and the effective meter currently playing.

## Layout

- `crates/metrofour/src/lib.rs` — everything: click synthesis (`ClickVoice`),
  transport-following beat scheduler (`Scheduler`, unit-tested), parameters,
  egui editor, plugin exports. The scheduler and click voice are pure Rust
  with no host dependencies, so they are tested without any audio device.
- `crates/xtask` — nice-plug bundler (`cargo xtask bundle …`), plus a
  `moduleinfo.json` written into the bundle so scanners (e.g. spaph's
  `plugin scan`) can index it by name/class.

## License

GPL-3.0-or-later. The plugin is built on nice-plug whose VST3 bindings
(`vst3` crate) are GPLv3; the framework itself is ISC.
