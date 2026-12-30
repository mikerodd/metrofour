//! MetroFour — a simple VST3 metronome plugin.
//!
//! Pure Rust (nice-plug), no JUCE. The plugin is an instrument-style generator:
//! stereo output, no audio or MIDI input. It follows the host transport through
//! the VST3 process context (playing state, tempo, position in quarter notes)
//! and emits two synthesized clicks: an accented click on beat 1 of every bar
//! and a uniform click on every other beat.
//!
//! Time signature handling: spaph (like some other hosts) does not supply a
//! meaningful time signature in the process context — its vendored host always
//! presents a constant 4/4. MetroFour therefore treats its own
//! numerator/denominator parameters as the default authority (4/4 out of the
//! box), but adopts a *changed* host time signature when the host issues one
//! (e.g. a future spaph transport time signature). The first host value seen
//! in a stream is normally only a baseline: it is adopted only when the
//! parameters are still at their 4/4 default (a fresh plugin in a host whose
//! project meter is e.g. 3/4), so a constant host default (spaph's 4/4) can
//! never clobber a manual non-default setting, while a host that starts the
//! stream in a different meter is still honoured for a fresh plugin. Manual
//! parameter edits and host changes both take effect at the next bar boundary.

use nice_plug::context::gui::GuiContext;
use nice_plug::prelude::*;
use nice_plug_egui::{
    EguiEditor, EguiEditorState, EguiNiceSettings, NiceEguiApp, RepaintNotifier,
    create_egui_editor, widgets,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

// ---------------------------------------------------------------------------
// Click synthesis
// ---------------------------------------------------------------------------

/// Synthesized click voice: a sine burst with an exponential decay envelope.
///
/// The accent click is higher in pitch than the normal click, so beat 1 is
/// easy to hear without looking at the editor.
pub struct ClickVoice {
    sample_rate: f64,
    elapsed_samples: u32,
    accent: bool,
    active: bool,
}

impl ClickVoice {
    /// Frequency of the accented (beat 1) click in Hz.
    pub const ACCENT_FREQ_HZ: f64 = 2000.0;
    /// Frequency of a normal click in Hz.
    pub const NORMAL_FREQ_HZ: f64 = 1000.0;
    /// Total click duration in seconds; the voice deactivates afterwards.
    pub const DURATION_SECS: f64 = 0.05;
    /// Envelope time constant in seconds: `exp(-t / TAU_SECS)`.
    const TAU_SECS: f64 = 0.010;
    /// Linear fade-out applied over this many seconds at the end of the click
    /// so the envelope tail reaches exactly zero instead of stepping.
    const FADE_SECS: f64 = 0.005;

    pub fn new(sample_rate: f64) -> Self {
        Self {
            sample_rate,
            elapsed_samples: 0,
            accent: false,
            active: false,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        if sample_rate > 0.0 {
            self.sample_rate = sample_rate;
        }
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.elapsed_samples = 0;
    }

    /// Start a new click, replacing any click still ringing.
    pub fn trigger(&mut self, accent: bool) {
        self.accent = accent;
        self.elapsed_samples = 0;
        self.active = true;
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Next sample of the click. `normal_gain` / `accent_gain` are linear
    /// gains in `[0, 1]` (already clamped by the parameter ranges).
    pub fn next_sample(&mut self, normal_gain: f32, accent_gain: f32) -> f32 {
        if !self.active {
            return 0.0;
        }
        let t = self.elapsed_samples as f64 / self.sample_rate;
        self.elapsed_samples += 1;
        if t >= Self::DURATION_SECS {
            self.active = false;
            return 0.0;
        }

        let freq = if self.accent {
            Self::ACCENT_FREQ_HZ
        } else {
            Self::NORMAL_FREQ_HZ
        };
        let mut envelope = (-t / Self::TAU_SECS).exp();
        let fade_start = Self::DURATION_SECS - Self::FADE_SECS;
        if t > fade_start {
            envelope *= (Self::DURATION_SECS - t) / Self::FADE_SECS;
        }
        let gain = if self.accent {
            accent_gain
        } else {
            normal_gain
        } as f64;
        ((2.0 * std::f64::consts::PI * freq * t).sin() * envelope * gain) as f32
    }
}

// ---------------------------------------------------------------------------
// Beat scheduling
// ---------------------------------------------------------------------------

/// Sample-accurate click scheduler driven by the host transport.
///
/// The scheduler counts down to the next click in *quarter notes*, converting
/// to samples using the current host tempo at runtime. Counting in quarter
/// notes (rather than samples) means a mid-interval tempo change rescales the
/// remaining fraction of the current beat interval, which is the musical
/// behaviour hosts themselves exhibit.
///
/// Position sync: at the start of every block the host position (in quarter
/// notes) is compared against where the scheduler expects to be. A backward
/// jump (stop/seek/loop) or a large forward jump triggers a resync that
/// recomputes the beat-in-bar and the fraction of the current beat remaining
/// from the absolute position. This makes pause (position frozen), stop
/// (position rewound to 0 in spaph) and play-from-stop (accent on beat 1)
/// fall out naturally, without depending on the host's bar-position or
/// time-signature fields (which spaph hard-codes to 4/4).
#[derive(Debug, Clone)]
pub struct Scheduler {
    sample_rate: f64,
    /// Effective meter currently being played.
    numerator: u32,
    denominator: u32,
    /// Meter requested by a parameter edit or a host change; applied when the
    /// current bar wraps to beat 1 (or immediately on a resync/seek).
    pending: Option<(u32, u32)>,
    /// Index of the *next* click within the bar: 0 is the accented beat 1.
    beat_in_bar: u32,
    /// Quarter notes until the next click; `<= 0.0` means "due now".
    quarters_until_next: f64,
    /// Tempo (BPM) from the most recent block; 120 is the fallback.
    tempo_bpm: f64,
    /// Where the scheduler believes the host playhead is, in quarter notes.
    expected_pos_beats: Option<f64>,
    /// Whether position sync has happened at least once for this stream.
    synced: bool,
    /// Last parameter meter seen, to detect manual edits.
    param_ts_seen: (u32, u32),
    /// Last host meter seen; the first value is a baseline and is not adopted.
    host_ts_seen: Option<(u32, u32)>,
}

/// Out-of-the-box meter; also the parameter default the baseline rule in
/// [`Scheduler::resolve_time_sig`] compares against.
pub const DEFAULT_TIME_SIG: (u32, u32) = (4, 4);

impl Scheduler {
    pub fn new(sample_rate: f64, numerator: u32, denominator: u32) -> Self {
        let numerator = numerator.max(1);
        let denominator = denominator.max(1);
        Self {
            sample_rate: if sample_rate > 0.0 {
                sample_rate
            } else {
                48_000.0
            },
            numerator,
            denominator,
            pending: None,
            beat_in_bar: 0,
            quarters_until_next: 0.0,
            tempo_bpm: 120.0,
            expected_pos_beats: None,
            synced: false,
            param_ts_seen: (numerator, denominator),
            host_ts_seen: None,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        if sample_rate > 0.0 {
            self.sample_rate = sample_rate;
        }
    }

    /// Reset scheduling for a new stream / activation, taking the meter from
    /// the parameters. The next block resyncs against the host position (or
    /// starts on an accent if the host reports no position).
    pub fn reset(&mut self, numerator: u32, denominator: u32) {
        let numerator = numerator.max(1);
        let denominator = denominator.max(1);
        self.numerator = numerator;
        self.denominator = denominator;
        self.pending = None;
        self.beat_in_bar = 0;
        self.quarters_until_next = 0.0;
        self.expected_pos_beats = None;
        self.synced = false;
        self.param_ts_seen = (numerator, denominator);
        self.host_ts_seen = None;
    }

    /// The meter currently being played (a pending change is not reflected
    /// until the next bar boundary).
    pub fn effective_time_sig(&self) -> (u32, u32) {
        (self.numerator, self.denominator)
    }

    fn beat_len_quarters(&self) -> f64 {
        4.0 / self.denominator as f64
    }

    fn request_time_sig(&mut self, ts: (u32, u32)) {
        let ts = (ts.0.max(1), ts.1.max(1));
        if ts == (self.numerator, self.denominator) {
            self.pending = None;
        } else if self.synced {
            self.pending = Some(ts);
        } else {
            self.numerator = ts.0;
            self.denominator = ts.1;
            self.pending = None;
        }
    }

    /// Resolve the effective meter from the parameter value and the host's
    /// reported time signature for this block.
    ///
    /// A manual parameter edit is adopted at the next bar boundary. A host
    /// time signature is adopted when it *changes* relative to the baseline
    /// recorded when the stream started. The baseline value itself (in spaph
    /// a constant 4/4 default) is adopted only if the parameter meter is
    /// still the 4/4 default — i.e. the user has not chosen a meter — so a
    /// manual non-default setting always survives a constant host default,
    /// while a fresh plugin honours a host that starts in another meter.
    /// If both change in the same block, the host wins (it is processed last).
    pub fn resolve_time_sig(&mut self, param_ts: (u32, u32), host_ts: Option<(u32, u32)>) {
        let param_ts = (param_ts.0.max(1), param_ts.1.max(1));
        if param_ts != self.param_ts_seen {
            self.param_ts_seen = param_ts;
            self.request_time_sig(param_ts);
        }

        if let Some(host_ts) = host_ts {
            let host_ts = (host_ts.0.max(1), host_ts.1.max(1));
            match self.host_ts_seen {
                None => {
                    self.host_ts_seen = Some(host_ts);
                    if self.param_ts_seen == DEFAULT_TIME_SIG
                        && (self.numerator, self.denominator) == DEFAULT_TIME_SIG
                    {
                        self.request_time_sig(host_ts);
                    }
                }
                Some(previous) if previous != host_ts => {
                    self.host_ts_seen = Some(host_ts);
                    self.request_time_sig(host_ts);
                }
                _ => {}
            }
        }
    }

    /// Prepare for a new audio block: store the tempo and resync against the
    /// host position if it jumped (seek/stop/loop/host edit).
    pub fn begin_block(&mut self, tempo_bpm: Option<f64>, pos_beats: Option<f64>) {
        if let Some(tempo) = tempo_bpm
            && tempo > 0.0
            && tempo.is_finite()
        {
            self.tempo_bpm = tempo;
        }

        if let Some(pos) = pos_beats {
            if !pos.is_finite() {
                return;
            }
            let needs_resync = match self.expected_pos_beats {
                None => true,
                Some(expected) => pos < expected - 1e-4 || pos > expected + 0.5,
            };
            if needs_resync {
                self.resync(pos);
            }
            self.synced = true;
        } else if !self.synced {
            // No position information from this host: start counting from an
            // accent on the first playing sample.
            self.quarters_until_next = 0.0;
            self.beat_in_bar = 0;
            self.synced = true;
        }
    }

    fn resync(&mut self, pos_beats: f64) {
        // A seek redefines bar alignment, so a pending meter change applies now.
        if let Some((n, d)) = self.pending.take() {
            self.numerator = n;
            self.denominator = d;
        }
        let beat_len = self.beat_len_quarters();
        let bar_len = beat_len * self.numerator as f64;

        let pos_in_bar = pos_beats.rem_euclid(bar_len);
        let beat_index = (pos_in_bar / beat_len).floor();
        let frac_into_beat = pos_in_bar - beat_index * beat_len;

        if frac_into_beat.abs() < 1e-6 {
            // Exactly on a beat boundary (including position 0 after stop).
            self.beat_in_bar = beat_index as u32 % self.numerator;
            self.quarters_until_next = 0.0;
        } else {
            self.beat_in_bar = (beat_index as u32 + 1) % self.numerator;
            self.quarters_until_next = beat_len - frac_into_beat;
        }
        self.expected_pos_beats = Some(pos_beats);
    }

    /// Advance by one sample. Returns `Some(accent)` when a click is due on
    /// this sample (`accent == true` for beat 1), `None` otherwise. While the
    /// transport is not playing the countdown (and expected position) freeze,
    /// so pause/resume continues mid-beat exactly where it left off.
    pub fn next_sample(&mut self, playing: bool) -> Option<bool> {
        if !playing {
            return None;
        }
        let quarters_per_sample = self.tempo_bpm / 60.0 / self.sample_rate;
        if let Some(expected) = self.expected_pos_beats {
            self.expected_pos_beats = Some(expected + quarters_per_sample);
        }

        // Check before decrementing for this sample: a click due at the very
        // start of a sample fires on that sample, and the interval to the
        // next click then spans a full beat length of *following* samples.
        // The epsilon absorbs floating-point dust when the countdown lands
        // on exactly zero after a whole number of decrements.
        let triggered = if self.quarters_until_next <= 1e-9 {
            let accent = self.beat_in_bar == 0;
            self.advance_beat();
            Some(accent)
        } else {
            None
        };
        self.quarters_until_next -= quarters_per_sample;
        triggered
    }

    fn advance_beat(&mut self) {
        self.beat_in_bar += 1;
        if self.beat_in_bar >= self.numerator {
            self.beat_in_bar = 0;
            if let Some((n, d)) = self.pending.take() {
                self.numerator = n;
                self.denominator = d;
            }
        }
        self.quarters_until_next += self.beat_len_quarters();
    }
}

// ---------------------------------------------------------------------------
// Parameters
// ---------------------------------------------------------------------------

#[derive(Enum, Clone, Copy, PartialEq, Eq, Debug)]
pub enum BeatUnit {
    #[name = "1/2"]
    Half,
    #[name = "1/4"]
    Quarter,
    #[name = "1/8"]
    Eighth,
    #[name = "1/16"]
    Sixteenth,
}

impl BeatUnit {
    pub fn denominator(self) -> u32 {
        match self {
            BeatUnit::Half => 2,
            BeatUnit::Quarter => 4,
            BeatUnit::Eighth => 8,
            BeatUnit::Sixteenth => 16,
        }
    }
}

#[derive(Params)]
struct MetroFourParams {
    #[id = "numerator"]
    numerator: IntParam,
    #[id = "denominator"]
    denominator: EnumParam<BeatUnit>,
    #[id = "volume"]
    volume: FloatParam,
    #[id = "accent_volume"]
    accent_volume: FloatParam,
}

impl Default for MetroFourParams {
    fn default() -> Self {
        Self {
            numerator: IntParam::new("Beats per bar", 4, IntRange::Linear { min: 1, max: 32 }),
            denominator: EnumParam::new("Beat unit", BeatUnit::Quarter),
            volume: FloatParam::new(
                "Click volume",
                0.7,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_step_size(0.01),
            accent_volume: FloatParam::new(
                "Accent volume",
                1.0,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_step_size(0.01),
        }
    }
}

impl MetroFourParams {
    fn param_time_sig(&self) -> (u32, u32) {
        (
            (self.numerator.value().max(1)) as u32,
            self.denominator.value().denominator(),
        )
    }
}

// ---------------------------------------------------------------------------
// Editor (minimal egui)
// ---------------------------------------------------------------------------

const WINDOW_SIZE: nice_plug::editor::dpi::LogicalSize<f32> =
    nice_plug::editor::dpi::LogicalSize::new(280.0, 210.0);

pub struct MetroEditor {
    params: Arc<MetroFourParams>,
    effective_num: Arc<AtomicU32>,
    effective_den: Arc<AtomicU32>,
    open_state: Option<OpenEditorState>,
}

struct OpenEditorState {
    _egui_ctx: egui::Context,
    nice_gui_ctx: GuiContext,
}

impl NiceEguiApp for MetroEditor {
    fn build(
        &mut self,
        egui_ctx: egui::Context,
        nice_gui_ctx: GuiContext,
        _frame: &mut nice_plug_egui::Frame,
    ) -> Result<(), nice_plug_egui::baseview::HandlerError> {
        self.open_state = Some(OpenEditorState {
            _egui_ctx: egui_ctx,
            nice_gui_ctx,
        });
        Ok(())
    }

    fn editor_closed(&mut self) {
        self.open_state = None;
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut nice_plug_egui::Frame) {
        let Some(state) = self.open_state.as_mut() else {
            return;
        };
        let setter = state.nice_gui_ctx.param_setter();

        ui.vertical_centered(|ui| {
            ui.heading("MetroFour");
            ui.label("Metronome follows the host transport (tempo, play/stop).");
            ui.add_space(6.0);

            ui.label("Beats per bar");
            ui.add(widgets::ParamSlider::for_param(
                &self.params.numerator,
                &setter,
            ));

            // Denominator as a combo box bound to the EnumParam through the
            // ParamSetter (nice-plug-egui has no enum widget yet).
            let current = self.params.denominator.value();
            let mut chosen = current;
            egui::ComboBox::from_label("Beat unit")
                .selected_text(format!("1/{}", current.denominator()))
                .show_ui(ui, |ui| {
                    for unit in [
                        BeatUnit::Half,
                        BeatUnit::Quarter,
                        BeatUnit::Eighth,
                        BeatUnit::Sixteenth,
                    ] {
                        ui.selectable_value(&mut chosen, unit, format!("1/{}", unit.denominator()));
                    }
                });
            if chosen != current {
                setter.begin_set_parameter(&self.params.denominator);
                setter.set_parameter(&self.params.denominator, chosen);
                setter.end_set_parameter(&self.params.denominator);
            }

            ui.label("Click volume");
            ui.add(widgets::ParamSlider::for_param(
                &self.params.volume,
                &setter,
            ));
            ui.label("Accent volume (beat 1)");
            ui.add(widgets::ParamSlider::for_param(
                &self.params.accent_volume,
                &setter,
            ));

            ui.add_space(4.0);
            let eff_num = self.effective_num.load(Ordering::Relaxed);
            let eff_den = self.effective_den.load(Ordering::Relaxed);
            ui.label(format!("Effective meter: {eff_num}/{eff_den}"));
        });
    }
}

// ---------------------------------------------------------------------------
// Plugin
// ---------------------------------------------------------------------------

pub struct MetroFour {
    params: Arc<MetroFourParams>,
    editor_state: Arc<EguiEditorState>,
    repaint_notifier: RepaintNotifier,
    initial_editor: Option<MetroEditor>,
    effective_num: Arc<AtomicU32>,
    effective_den: Arc<AtomicU32>,
    scheduler: Scheduler,
    voice: ClickVoice,
}

impl Default for MetroFour {
    fn default() -> Self {
        let params = Arc::new(MetroFourParams::default());
        let (num, den) = params.param_time_sig();
        let effective_num = Arc::new(AtomicU32::new(num));
        let effective_den = Arc::new(AtomicU32::new(den));
        let editor = MetroEditor {
            params: params.clone(),
            effective_num: effective_num.clone(),
            effective_den: effective_den.clone(),
            open_state: None,
        };
        Self {
            params,
            editor_state: EguiEditorState::from_size(WINDOW_SIZE, 1.0),
            repaint_notifier: RepaintNotifier::new(),
            initial_editor: Some(editor),
            effective_num,
            effective_den,
            scheduler: Scheduler::new(48_000.0, num, den),
            voice: ClickVoice::new(48_000.0),
        }
    }
}

impl Plugin for MetroFour {
    const NAME: &'static str = "MetroFour";
    const VENDOR: &'static str = "MetroFour";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: None,
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: None,
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    const MIDI_INPUT: MidiConfig = MidiConfig::None;
    const SAMPLE_ACCURATE_AUTOMATION: bool = true;

    type Editor = EguiEditor<MetroEditor>;
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Self::Editor> {
        let editor = self.initial_editor.take()?;
        create_egui_editor(
            self.editor_state.clone(),
            self.repaint_notifier.clone(),
            EguiNiceSettings::new(),
            editor,
        )
    }

    fn activate(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        _context: &mut impl ActivateContext<Self>,
    ) -> bool {
        let sr = buffer_config.sample_rate as f64;
        self.scheduler.set_sample_rate(sr);
        self.voice.set_sample_rate(sr);
        let (num, den) = self.params.param_time_sig();
        self.scheduler.reset(num, den);
        self.voice.reset();
        true
    }

    fn reset(&mut self) {
        let (num, den) = self.params.param_time_sig();
        self.scheduler.reset(num, den);
        self.voice.reset();
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let transport = context.transport();
        let playing = transport.playing;
        let tempo = transport.tempo;
        let pos_beats = transport.pos_beats;
        let host_ts = match (transport.time_sig_numerator, transport.time_sig_denominator) {
            (Some(n), Some(d)) if n > 0 && d > 0 => Some((n as u32, d as u32)),
            _ => None,
        };

        self.scheduler
            .resolve_time_sig(self.params.param_time_sig(), host_ts);
        self.scheduler.begin_block(tempo, pos_beats);

        let (eff_num, eff_den) = self.scheduler.effective_time_sig();
        self.effective_num.store(eff_num, Ordering::Relaxed);
        self.effective_den.store(eff_den, Ordering::Relaxed);

        let normal_gain = self.params.volume.value().clamp(0.0, 1.0);
        let accent_gain = self.params.accent_volume.value().clamp(0.0, 1.0);

        for mut frame in buffer.iter_samples() {
            if let Some(accent) = self.scheduler.next_sample(playing) {
                self.voice.trigger(accent);
            }
            let sample = self.voice.next_sample(normal_gain, accent_gain);
            for channel in frame.iter_mut() {
                *channel = sample;
            }
        }

        ProcessStatus::KeepAlive
    }
}

impl Vst3Plugin for MetroFour {
    const VST3_CLASS_ID: [u8; 16] = *b"MetroFourMetron1";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Instrument, Vst3SubCategory::Tools];
}

nice_export_vst3!(MetroFour);

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // Toy transport rig: sample rate 100 Hz, so at 60 BPM one quarter note is
    // exactly 100 samples and one eighth is 50 samples. The "host" advances
    // pos_beats exactly like a real host would (only while playing).
    struct Rig {
        scheduler: Scheduler,
        pos: f64,
        tempo: f64,
    }

    impl Rig {
        fn new(num: u32, den: u32) -> Self {
            Self {
                scheduler: Scheduler::new(100.0, num, den),
                pos: 0.0,
                tempo: 60.0,
            }
        }

        /// Run `frames` samples of one block; returns (offset, accent) clicks.
        fn run(&mut self, playing: bool, frames: usize) -> Vec<(usize, bool)> {
            self.scheduler.begin_block(Some(self.tempo), Some(self.pos));
            let mut clicks = Vec::new();
            for i in 0..frames {
                if playing {
                    self.pos += self.tempo / 60.0 / 100.0;
                }
                if let Some(accent) = self.scheduler.next_sample(playing) {
                    clicks.push((i, accent));
                }
            }
            clicks
        }
    }

    #[test]
    fn four_four_from_stop_accents_beat_one() {
        let mut rig = Rig::new(4, 4);
        let clicks = rig.run(true, 450);
        assert_eq!(
            clicks,
            vec![
                (0, true),
                (100, false),
                (200, false),
                (300, false),
                (400, true)
            ]
        );
    }

    #[test]
    fn three_four_and_seven_eight_patterns() {
        let mut rig34 = Rig::new(3, 4);
        assert_eq!(
            rig34.run(true, 350),
            vec![(0, true), (100, false), (200, false), (300, true)]
        );

        let mut rig78 = Rig::new(7, 8);
        // Eighth-note beats: 50 samples each, accent every 7 clicks.
        assert_eq!(
            rig78.run(true, 400),
            vec![
                (0, true),
                (50, false),
                (100, false),
                (150, false),
                (200, false),
                (250, false),
                (300, false),
                (350, true)
            ]
        );
    }

    #[test]
    fn six_eight_uses_eighth_pulse() {
        let mut rig = Rig::new(6, 8);
        let clicks = rig.run(true, 320);
        assert_eq!(clicks.len(), 7);
        assert!(clicks[0].1 && clicks[6].1);
        assert!(clicks[1..6].iter().all(|&(_, a)| !a));
    }

    #[test]
    fn pause_freezes_and_resume_continues_mid_beat() {
        let mut rig = Rig::new(4, 4);
        assert_eq!(rig.run(true, 150), vec![(0, true), (100, false)]);
        // Paused: host position frozen, no clicks however long the pause.
        assert!(rig.run(false, 500).is_empty());
        // Resumed 50 samples before the next beat.
        assert_eq!(rig.run(true, 60), vec![(50, false)]);
    }

    #[test]
    fn stop_rewind_to_zero_restarts_on_accent() {
        let mut rig = Rig::new(4, 4);
        assert_eq!(rig.run(true, 250).len(), 3);
        // Host stops: position rewound to 0 while stopped.
        rig.pos = 0.0;
        let _ = rig.run(false, 10);
        // Play again from the top: immediate accent.
        assert_eq!(rig.run(true, 120), vec![(0, true), (100, false)]);
    }

    #[test]
    fn tempo_change_rescales_remaining_fraction() {
        let mut rig = Rig::new(4, 4);
        assert_eq!(rig.run(true, 50), vec![(0, true)]);
        // 0.5 quarters remain in the beat; at 120 BPM that is 25 samples.
        rig.tempo = 120.0;
        assert_eq!(rig.run(true, 30), vec![(25, false)]);
    }

    #[test]
    fn param_time_sig_change_applies_at_next_bar() {
        let mut rig = Rig::new(4, 4);
        assert_eq!(rig.run(true, 150), vec![(0, true), (100, false)]);
        // User edits the meter to 3/4 mid-bar (pos = 1.5 quarters).
        rig.scheduler.resolve_time_sig((3, 4), None);
        rig.scheduler.begin_block(Some(60.0), Some(rig.pos));
        // Rest of the 4/4 bar still plays (beats at 200, 300)...
        let rest = rig.run(true, 200);
        assert_eq!(rest, vec![(50, false), (150, false)]);
        // ...then 3/4 bars from the next accent: accent, 2 clicks, accent.
        let next = rig.run(true, 320);
        assert_eq!(next, vec![(50, true), (150, false), (250, false)]);
        assert_eq!(rig.scheduler.effective_time_sig(), (3, 4));
    }

    #[test]
    fn host_time_sig_baseline_ignored_then_change_adopted() {
        let mut rig = Rig::new(4, 4);
        // Manual 7/8 chosen up-front (param seen at construction is 4/4, so
        // simulate the edit before the stream starts via reset).
        rig.scheduler.reset(7, 8);
        // First host value (spaph's constant 4/4 default) is only a baseline:
        // a manual 7/8 must not be clobbered.
        rig.scheduler.resolve_time_sig((7, 8), Some((4, 4)));
        assert_eq!(rig.scheduler.effective_time_sig(), (7, 8));

        assert_eq!(rig.run(true, 60), vec![(0, true), (50, false)]);
        // Host later issues a *changed* time signature (future spaph).
        rig.scheduler.resolve_time_sig((7, 8), Some((3, 4)));
        // Current 7/8 bar finishes first...
        let rest = rig.run(true, 300);
        assert_eq!(
            rest,
            vec![
                (40, false),
                (90, false),
                (140, false),
                (190, false),
                (240, false)
            ]
        );
        // ...then 3/4 with quarter pulse takes over at the bar line: the
        // next accent lands 40 samples into the following block (the
        // remaining fraction of the interval in which the meter changed),
        // followed by normal quarter-note clicks 100 samples apart.
        assert_eq!(rig.scheduler.effective_time_sig(), (3, 4));
        let bar = rig.run(true, 150);
        assert_eq!(bar, vec![(40, true), (140, false)]);
    }

    #[test]
    fn initial_host_meter_adopted_only_at_param_default() {
        // Fresh plugin (params still 4/4 default) in a host whose project
        // starts in 3/4: the first host value is adopted.
        let mut fresh = Scheduler::new(100.0, 4, 4);
        fresh.resolve_time_sig((4, 4), Some((3, 4)));
        assert_eq!(fresh.effective_time_sig(), (3, 4));

        // Fresh plugin, host starts at 4/4 (current spaph): adopting the
        // baseline is a no-op.
        let mut spaph_like = Scheduler::new(100.0, 4, 4);
        spaph_like.resolve_time_sig((4, 4), Some((4, 4)));
        assert_eq!(spaph_like.effective_time_sig(), (4, 4));

        // Manual non-default meter (e.g. restored state edited before the
        // stream starts): the host baseline must not clobber it.
        let mut manual = Scheduler::new(100.0, 7, 8);
        manual.resolve_time_sig((7, 8), Some((3, 4)));
        assert_eq!(manual.effective_time_sig(), (7, 8));
    }

    #[test]
    fn seek_to_mid_position_resyncs_beat_and_fraction() {
        // Host jumps to 5.5 quarters (bar 2, halfway between beats 2 and 3):
        // first click 50 samples in (non-accent), accent at the next bar.
        let mut rig = Rig::new(4, 4);
        rig.pos = 5.5;
        let clicks = rig.run(true, 460);
        assert_eq!(
            clicks,
            vec![
                (50, false),
                (150, false),
                (250, true),
                (350, false),
                (450, false)
            ]
        );
    }

    #[test]
    fn no_position_info_starts_on_accent_and_counts() {
        let mut scheduler = Scheduler::new(100.0, 3, 4);
        scheduler.begin_block(Some(60.0), None);
        let mut clicks = Vec::new();
        for i in 0..350 {
            if let Some(accent) = scheduler.next_sample(true) {
                clicks.push((i, accent));
            }
        }
        assert_eq!(
            clicks,
            vec![(0, true), (100, false), (200, false), (300, true)]
        );
    }

    fn zero_crossings(samples: &[f32]) -> usize {
        samples
            .windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count()
    }

    #[test]
    fn click_voice_accent_is_higher_and_louder() {
        let mut voice = ClickVoice::new(8_000.0);

        voice.trigger(false);
        let normal: Vec<f32> = (0..160).map(|_| voice.next_sample(0.8, 1.0)).collect();
        voice.trigger(true);
        let accent: Vec<f32> = (0..160).map(|_| voice.next_sample(0.8, 1.0)).collect();

        assert!(normal.iter().all(|s| s.is_finite()));
        assert!(accent.iter().all(|s| s.is_finite()));

        let normal_peak = normal.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let accent_peak = accent.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(normal_peak > 0.4, "normal peak {normal_peak}");
        assert!(accent_peak > normal_peak, "gain ratio");
        assert!(accent_peak <= 1.0);

        // Zero-crossing rate over the first 20 ms tracks the pitch ratio.
        let n_zc = zero_crossings(&normal[..160]);
        let a_zc = zero_crossings(&accent[..160]);
        assert!(
            a_zc > n_zc * 3 / 2,
            "accent crossings {a_zc} should exceed normal {n_zc}"
        );
    }

    #[test]
    fn click_voice_decays_to_silence() {
        let mut voice = ClickVoice::new(8_000.0);
        voice.trigger(true);
        let samples: Vec<f32> = (0..800).map(|_| voice.next_sample(0.8, 1.0)).collect();
        // Duration is 50 ms = 400 samples at 8 kHz; afterwards exactly silent.
        assert!(samples[400..].iter().all(|&s| s == 0.0));
        assert!(!voice.is_active());
        // And it is well decayed before it ends (last 5 ms fade region).
        let tail_peak = samples[320..400].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(tail_peak < 0.05, "tail {tail_peak}");
    }
}
