//! Application state, DJ scheduling logic and session control.
use crate::dj::*;
use crate::engine::*;
use crate::stems::Stems;
use crate::stemctl::StemJob;
use crate::tracks::{Track, SR};
use macroquad::prelude::*;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// The DJ may pick the Loop roll (the playing song loops one bar, repeating faster, then the next
/// song drops in) on its own. Switched off: it sounded like a stuck loop in the middle of a blend.
/// The style itself is still in the engine.
/// Enter the next song at a word shared with the outgoing singer (needs the words of both songs).
const WORD_MIX: bool = true;
const LOOP_ROLL_AUTO: bool = false;
/// When the DJ is not sure two songs fit (no trustworthy beat grid, tempos too far apart to
/// match) it scratches out of the old song and drops the next one in on the beat, instead of
/// a long crossfade that could play two grids against each other. Not used in Smooth mode.
const SCRATCH_AUTO: bool = true;

pub fn hsv(h: f32, s: f32, v: f32) -> Color {
    let h = h.rem_euclid(1.0) * 6.0;
    let i = h.floor();
    let f = h - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    let (r, g, b) = match i as i32 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    Color::new(r, g, b, 1.0)
}

/// Folds any hue (degrees, any range) into Vibe Craft's warm house band: deep
/// rose through red and orange into amber-gold. Per-track colour (from cover
/// art or the demo library) still varies, but it always reads as part of one
/// warm, premium palette instead of drifting into cool teals and violets.
pub fn warm_hue(deg: f32) -> f32 {
    const BAND_START: f32 = -22.0;
    const BAND_WIDTH: f32 = 72.0;
    let f = deg.rem_euclid(360.0) / 360.0;
    (BAND_START + BAND_WIDTH * f).rem_euclid(360.0) / 360.0
}

pub fn goertzel(seg: &[f32], freq: f32, sr: f32) -> f32 {
    let w = 2.0 * std::f32::consts::PI * freq / sr;
    let c = 2.0 * w.cos();
    let (mut s1, mut s2) = (0f32, 0f32);
    for &x in seg {
        let s0 = x + c * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 * s1 + s2 * s2 - c * s1 * s2).max(0.0).sqrt() / seg.len().max(1) as f32
}

#[derive(Clone, Default)]
pub struct Snap {
    pub active: usize,
    pub pos: [f64; 2],
    pub rate: [f64; 2],
    pub track: [Option<usize>; 2],
    pub playing: [bool; 2],
    pub len: [f64; 2],
    pub trans: Option<(f32, Style, usize, usize)>,
    pub paused: bool,
    pub master: f32,
    pub xf: f32,
    pub level: [f32; 2],
    pub eq: [[f32; 3]; 2],
    pub filt: [f32; 2],
    pub manual: bool,
    pub loop_on: [bool; 2],
    pub scope: Vec<f32>,
    pub stems: [bool; 2],
    pub sg: [[f32; crate::stems::NL]; 2],
    pub sr: f32,
    pub completed: u32,
    pub sync: [bool; 2],
    pub dj_only: [bool; 2],
    pub quantize: bool,
    pub trim: [f32; 2],
    pub fader: [f32; 2],
    pub xf_curve: f32,
    /// Beat offset of each deck to the other one (ms), for the phase meter.
    pub phase_ms: [Option<f32>; 2],
    pub pcm: [Option<std::sync::Arc<Vec<f32>>>; 2],
    /// Live transition automation per deck (EQ, filter, echo, volume, layers).
    pub tp: [crate::engine::TP; 2],
}

#[derive(Clone)]
pub struct Armed {
    pub track: usize,
    pub trigger: f64,
    pub style: Style,
    pub beats: u32,
    pub in_rate: f64,
    pub out_eff: f32,
    pub ks: f32,
    pub matched: bool,
    pub l_trk: f64,
    pub cur: usize,
    pub in_pos: f64,
    pub why: String,
    /// Layer-by-layer fade windows, when both songs have AI layers.
    pub script: Option<crate::engine::Script>,
}

fn next_boundary(origin: f64, step: f64, min: f64) -> f64 {
    let k = ((min - origin) / step).ceil().max(0.0);
    origin + k * step
}

/// When set, AutoMix plans the way it did before the energy-aware planner (for A/B tests).
pub static CLASSIC_AUTOMIX: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub struct App {
    pub lib: Rc<Vec<Track>>,
    pub mixer: Arc<Mutex<Mixer>>,
    pub set: Settings,
    pub prof: Profile,
    pub queue: Vec<QItem>,
    pub current: usize,
    pub tab: usize,
    pub listened: f32,
    pub seen_completed: u32,
    pub armed: Option<Armed>,
    pub dirty: bool,
    pub advanced: bool,
    pub scroll: f32,
    pub content_h: f32,
    pub vis: [f32; 32],
    pub drawn: Vec<&'static str>,
    pub skip_flag: bool,
    /// Set for one plan() call: mix within the next ~10 s at the best spot.
    pub quick_mix: bool,
    pub snap: Snap,
    pub mx: f32,
    pub my: f32,
    pub click: bool,
    pub down: bool,
    pub clip: bool,
    pub amb: Color,
    /// Accent colour, eased toward the current song so track changes glide.
    pub acc: Color,
    /// Per-widget hover animation (0..1), keyed by position.
    pub anim: std::collections::HashMap<(i32, i32), f32>,
    pub dt: f32,
    pub last_save: f32,
    pub persist: bool,
    pub genres: Vec<String>,
    pub toast: String,
    pub toast_t: f32,
    pub logo: Option<Texture2D>,
    pub upd: Option<crate::update::Shared>,
    pub time: f32,
    pub stem_cache: Vec<(usize, Arc<Stems>)>,
    pub profiles: Vec<(usize, Arc<crate::vibe::Profile>)>,
    pub stem_job: Option<(usize, Arc<StemJob>)>,
    pub use_stems: bool,
    pub sections: Vec<Option<(f64, f64)>>,
    pub forced_out: Option<(usize, f64)>,
    /// Seconds until the next live beat check during a mix.
    pub drift_t: f32,
    /// Live mix: zoomed beat view on/off and its width in seconds.
    pub zoom: bool,
    pub zoom_secs: f32,
    /// Beat Zoom: per-song low/mid/high peaks per BAND_BLOCK samples, computed once.
    pub band_cache: std::collections::HashMap<usize, std::sync::Arc<Vec<[f32; 3]>>>,
    /// Decks screen: smoothed playhead per deck (track, position) so the scrolling wave never stutters.
    pub wave_pos: [(Option<usize>, f64); 2],
    /// Decks screen: seconds shown across the scrolling waves, and where they were drawn (wheel zooms there).
    pub wave_secs: f32,
    pub wave_rect: (f32, f32, f32, f32),
    /// Knob being dragged: (key x, key y, mouse y at grab, value at grab).
    pub knob_grab: Option<(i32, i32, f32, f32)>,
    /// Where the zoom view was drawn last frame (the mouse wheel zooms there instead of scrolling).
    pub zoom_rect: (f32, f32, f32, f32),
    pub drag: Option<(f32, u8)>,
    /// Shortcut tooltip: hovered this frame (text, x, y, w, h); how long it has been hovered; its key.
    pub tip_now: Option<(String, f32, f32, f32, f32)>,
    pub tip_t: f32,
    pub tip_key: String,
    /// Part of a deck's song chosen on its waveform: (track, start, end) in samples.
    pub deck_sel: [Option<(usize, f64, f64)>; 2],
    /// Drag in progress on a deck waveform: (mouse x at grab, deck).
    pub deck_drag: Option<(f32, usize)>,
    pub search: String,
    pub loader: Option<std::sync::Arc<Mutex<crate::tracks::Progress>>>,
    pub use_demo: bool,
    pub scan_msg: String,
    pub scan_failed: Vec<String>,
    pub search_focus: bool,
    pub music_dir: String,
    /// Output devices available, the one in use, and a pending switch request.
    pub out_devices: Vec<String>,
    pub out_name: String,
    pub out_request: Option<Option<String>>,
    pub out_menu: bool,
    /// DJ (headphone) output: current device name ("" = off) and a pending change
    /// ("" = off, "*" = system default, otherwise a device name).
    pub dj_name: String,
    pub dj_request: Option<String>,
    /// Last drawn output-menu rectangle (x, y, w, h); clicks inside it must not reach the page behind.
    pub menu_rect: (f32, f32, f32, f32),
    pub cue_drag: bool,
    /// Beat-zoom scrub: (deck lane, mouse x at grab, position at grab, moved).
    pub zoom_drag: Option<(usize, f32, f64, bool, f32)>,
}

impl App {
    pub fn new(lib: Rc<Vec<Track>>, mixer: Arc<Mutex<Mixer>>, persist: bool) -> App {
        let mut prof = Profile::new(lib.len());
        if persist {
            prof.load(&lib);
        }
        let mut genres: Vec<String> = Vec::new();
        for t in lib.iter() {
            if !genres.contains(&t.genre) {
                genres.push(t.genre.clone());
            }
        }
        let mut app = App {
            lib,
            mixer,
            set: Settings::new(),
            prof,
            queue: Vec::new(),
            current: 0,
            tab: 0,
            listened: 0.0,
            seen_completed: 0,
            armed: None,
            dirty: false,
            advanced: false,
            scroll: 0.0,
            content_h: 0.0,
            vis: [0.0; 32],
            drawn: Vec::new(),
            skip_flag: false,
            quick_mix: false,
            snap: Snap::default(),
            mx: 0.0,
            my: 0.0,
            click: false,
            down: false,
            clip: true,
            amb: Color::new(0.1, 0.07, 0.05, 1.0),
            acc: Color::new(1.0, 0.72, 0.4, 1.0),
            anim: std::collections::HashMap::new(),
            dt: 0.016,
            last_save: 0.0,
            persist,
            genres,
            out_devices: Vec::new(),
            out_name: String::new(),
            out_request: None,
            out_menu: false,
            dj_name: String::new(),
            dj_request: None,
            menu_rect: (0.0, 0.0, 0.0, 0.0),
            cue_drag: false,
            zoom_drag: None,
            toast: String::new(),
            toast_t: 0.0,
            logo: None,
            upd: None,
            time: 0.0,
            stem_cache: Vec::new(),
            profiles: Vec::new(),
            stem_job: None,
            use_stems: true,
            sections: Vec::new(),
            forced_out: None,
            drift_t: 0.0,
            zoom: false,
            zoom_secs: 4.0,
            band_cache: std::collections::HashMap::new(),
            wave_pos: [(None, 0.0); 2],
            wave_secs: 12.0,
            wave_rect: (0.0, 0.0, 0.0, 0.0),
            knob_grab: None,
            zoom_rect: (0.0, 0.0, 0.0, 0.0),
            drag: None,
            tip_now: None,
            tip_t: 0.0,
            tip_key: String::new(),
            deck_sel: [None, None],
            deck_drag: None,
            search: String::new(),
            loader: None,
            use_demo: true,
            scan_msg: String::new(),
            scan_failed: Vec::new(),
            search_focus: false,
            music_dir: crate::tracks::primary_music_dir().to_string_lossy().to_string(),
        };
        app.start_session();
        app
    }

    fn start_session(&mut self) {
        let lib = self.lib.clone();
        let ex0 = self.demo_exclusions();
        let first = pick_next(&lib, None, None, &self.set, &self.prof, &ex0, &[]).map(|p| p.0).unwrap_or(0);
        self.current = first;
        {
            let audio = lib[first].audio(); // decode before taking the audio lock
            let mixer = self.mixer.clone();
            let mut m = mixer.lock().unwrap();
            let t = &lib[first];
            let d = &mut m.decks[0];
            d.pcm = Some(audio);
            d.track = Some(first);
            d.pos = t.start_pos();
            d.rate = 1.0;
            d.target_rate = 1.0;
            d.bpm = t.a.bpm;
            d.origin = t.a.origin;
            d.norm = t.a.gain;
            d.playing = true;
            m.active = 0;
        }
        self.snapshot();
        self.queue.clear();
        self.refill();
    }

    pub fn refill(&mut self) {
        let lib = self.lib.clone();
        while self.queue.len() < 4 {
            let chain = self.queue.last().map(|q| q.track).unwrap_or(self.current);
            let mut exclude: Vec<usize> = self.queue.iter().map(|q| q.track).collect();
            exclude.extend(self.demo_exclusions());
            exclude.push(self.current);
            let mut recent: Vec<usize> = self.prof.history.iter().rev().take(6).cloned().collect();
            recent.reverse();
            recent.extend(self.queue.iter().map(|q| q.track));
            recent.push(self.current);
            let eff = if self.queue.is_empty() { Some(self.snap_eff()) } else { None };
            match pick_next(&lib, Some(chain), eff, &self.set, &self.prof, &exclude, &recent) {
                Some((id, why)) => self.queue.push(QItem { track: id, pinned: false, manual: false, reason: why }),
                None => break,
            }
        }
    }

    pub fn snap_eff(&self) -> f32 {
        let a = self.snap.active;
        self.lib[self.current].a.bpm * self.snap.rate[a].max(0.5) as f32
    }

    pub fn rebuild_queue(&mut self) {
        self.queue.retain(|q| q.pinned || q.manual);
        self.refill();
        self.dirty = true;
    }

    pub fn say(&mut self, s: &str) {
        self.toast = s.to_string();
        self.toast_t = 3.0;
    }

    fn cancel_pending(&mut self) {
        let mixer = self.mixer.clone();
        let mut m = mixer.lock().unwrap();
        if m.trans.is_none() {
            m.pending = None;
        }
        self.armed = None;
    }

    /// AutoMix: decides how and where the next queued song will be mixed in.
    /// It looks for the best exit point in the playing song and the best entry
    /// point in the next one (anywhere in either song), matches tempo, picks a
    /// transition style, loads the idle deck and arms the sample-accurate scheduler.
    pub fn plan(&mut self, force: bool) {
        // Quick auto mix: leave the playing song within the next ~10 s, at the best bar line.
        let quick = std::mem::take(&mut self.quick_mix);
        if self.queue.is_empty() {
            return;
        }
        let lib = self.lib.clone();
        let nt = self.queue[0].track;
        let mixer = self.mixer.clone();
        let (act, pos, rate, len, busy, cur, manual, cur_shift) = {
            let m = mixer.lock().unwrap();
            let a = m.active;
            (a, m.decks[a].pos, m.decks[a].rate, m.decks[a].len(), m.trans.is_some(), m.decks[a].track, m.manual, m.decks[a].key_shift())
        };
        if busy || manual {
            return;
        }
        let cur = match cur {
            Some(c) => c,
            None => return,
        };
        let ta = &lib[cur];
        let tin = &lib[nt];
        let out_eff = ta.a.bpm * rate as f32;
        let (r, _mult, ts) = tempo_match(out_eff, tin);
        let auto = self.set.auto;
        // 1.3: below this the beat grid is usually wrong (measured on a real folk library).
        let grid_ok = ta.a.beat_conf >= 1.3 && tin.a.beat_conf >= 1.3;
        let matched = auto && grid_ok && ts > 0.0;
        // Key shift (ported from automix): move the next song up or down by up to 1 semitone
        // when that turns a clash into a match. It keeps that pitch for the rest of the song.
        let (key_shift, ks) = if CLASSIC_AUTOMIX.load(std::sync::atomic::Ordering::Relaxed) || !self.set.auto {
            (0, key_score_shifted(ta, cur_shift, tin, 0))
        } else {
            best_key_shift(ta, cur_shift, tin)
        };
        let sr = SR as f64;
        let spb = sr * 60.0 / ta.a.bpm as f64;
        let spb_in = sr * 60.0 / tin.a.bpm as f64;
        let origin = ta.a.origin;
        let mut a_end = (origin + ta.a.last_bar as f64 * 4.0 * spb).min(len).max(pos + sr);
        let sec_cur = self.sections.get(cur).copied().flatten();
        let sec_next = self.sections.get(nt).copied().flatten();
        if let Some((_, b)) = sec_cur {
            a_end = a_end.min(b.max(pos + 2.0 * sr));
        }
        // Finish before the outgoing song starts fading, so the music never sags into dead air.
        let classic = CLASSIC_AUTOMIX.load(std::sync::atomic::Ordering::Relaxed);
        let a_fade = if classic { f64::MAX } else { loud_end(ta).max(pos + 2.0 * sr) };
        a_end = a_end.min(a_fade);
        let in_default = match sec_next {
            Some((a, _)) => a,
            None => tin.a.origin + tin.a.first_bar as f64 * 4.0 * spb_in,
        };
        let intro_quiet = quiet_intro_secs(tin, in_default);
        let out_limit = if classic { sec_cur.map(|s| s.1) } else { Some(sec_cur.map(|s| s.1).unwrap_or(f64::MAX).min(a_fade)) };
        let out_window = if quick { Some((pos + 1.5 * sr * rate, pos + 10.0 * sr * rate)) } else { None };
        let out_limit = if quick { None } else { out_limit };
        // A loop at the end of the song (checked against its audio) lets the blend run to the end.
        let tail_loop = if matched && !classic && !quick && !force && sec_cur.is_none() {
            crate::dj::tail_loop(ta).filter(|l| {
                let a = ta.audio();
                crate::dj::loop_audio_score(&a, l, ta.a.bpm) >= crate::dj::LOOP_AUDIO_MIN
            })
        } else {
            None
        };
        let opts = MixOpts { tail_loop, force_out: self.forced_out.filter(|f| f.0 == cur && f.1 > pos).map(|f| f.1), force_in: sec_next.map(|s| s.0), out_limit, out_window, after_melody: self.set.profile.after_melody(), club: !self.set.smooth };
        let calm = self.set.smooth;
        let mut bi: u32 = if self.set.intensity < 0.34 {
            32
        } else if self.set.intensity < 0.67 {
            16
        } else {
            8
        };
        if calm {
            bi = bi.max(16);
        }
        // Fit the length to the next song (ported from automix): a long quiet intro gets a long
        // blend, a song that starts loud a short one. The intensity setting stays the upper limit.
        let bi_cap = bi;
        if !CLASSIC_AUTOMIX.load(std::sync::atomic::Ordering::Relaxed) && sec_next.is_none() {
            bi = fit_blend_beats(intro_quiet, out_eff, bi, calm);
        }
        if force || quick {
            bi = bi.min(8);
        }
        // Layer build (settings option): needs the separated layers of both songs.
        let build_on = self.set.layer_build
            && !force
            && !quick
            && !CLASSIC_AUTOMIX.load(std::sync::atomic::Ordering::Relaxed)
            && self.profiles.iter().any(|p| p.0 == cur)
            && self.profiles.iter().any(|p| p.0 == nt);
        // Tempos too far apart to beat-match: a long, smooth crossfade (like AutoMix), not an echo cut.
        let scratch_ok = SCRATCH_AUTO && auto && !calm && !classic;
        let (style, mut beats, in_rate) = if scratch_ok && (!grid_ok || !matched) {
            (Style::Scratch, 0u32, 1.0)
        } else if !auto || !grid_ok || (!matched && !classic) {
            (Style::Fade, 0u32, 1.0)
        } else if !matched {
            (Style::EchoOut, 8, 1.0)
        } else if ks < 0.45 {
            // key clash: like the training DJs, hide it behind an echo or a reverb throw
            if nt % 2 == 0 { (Style::EchoOut, 8, r) } else { (Style::ReverbWash, 8, r) }
        } else if build_on {
            (Style::Blend, 32, r) // layer build: a long blend, the layers enter one after the other
        } else if calm || (!quick && self.set.intensity < 0.5) {
            (Style::Blend, bi, r)
        } else {
            // party sets: pick the trick from the energy move, vary the rest (as in the training mixes)
            let rise = tin.energy - ta.energy;
            if LOOP_ROLL_AUTO && rise > 0.12 && !quick {
                (Style::LoopRoll, 16, r) // building up: roll the loop, drop into the bigger song
            } else if rise < -0.12 {
                (Style::ReverbWash, 8, r) // coming down: let the old song wash away
            } else if ks >= 0.85 {
                (Style::Blend, bi.min(16), r) // same key: a long clean bass-swap blend sounds best
            } else if nt % 2 == 0 {
                (Style::FilterEcho, bi.min(16), r)
            } else {
                (Style::Blend, bi.min(16), r)
            }
        };
        let mut dur = if style == Style::Scratch {
            6.0 * 60.0 / out_eff.clamp(70.0, 180.0) // six beats: five of scratching, then the drop
        } else if style == Style::Fade {
            if force {
                3.0
            } else {
                // a quiet intro plays underneath the outgoing song, so it arrives at full energy
                if classic { 6.0 } else { (intro_quiet + 3.0).clamp(8.0, 16.0) }
            }
        } else {
            beats as f32 * 60.0 / out_eff.max(40.0)
        };
        let mut l_trk = if matches!(style, Style::Fade | Style::Scratch) { dur as f64 * sr * rate } else { beats as f64 * spb };
        let mut loop_out: Option<(f64, f64)> = None;
        let (trigger, mut in_pos, mut why) = if force {
            let t = if style != Style::Fade {
                let b = next_boundary(origin, 4.0 * spb, pos + 0.35 * sr * rate);
                if b + l_trk > a_end {
                    pos
                } else {
                    b
                }
            } else {
                pos
            };
            (t, in_default, format!("you asked for the next song: mixing in on the next bar line, entering {} from its start", tin.title))
        } else if style == Style::Scratch {
            let t = if quick { pos + 2.0 * sr * rate } else { (a_end - l_trk - 0.2 * sr).max(pos) };
            // on a beat line when the grid can be trusted
            let t = if grid_ok { next_boundary(origin, spb, t).min((a_end - l_trk).max(pos)).max(pos) } else { t };
            let reason = if !grid_ok { "no reliable beat grid in one of the songs" } else { "tempos too far apart to beat-match" };
            let drop_at = if sec_next.is_some() { in_default } else { crate::dj::scratch_entry(tin) };
            (t, drop_at, format!("not sure these two fit ({}): scratch out of {} and drop {} in at {}", reason, ta.title, tin.title, crate::dj::clock_str(drop_at)))
        } else if quick && style == Style::Fade {
            (pos + 2.0 * sr * rate, in_default, format!("auto mix: no shared beat, so a smart crossfade into {} starts in about 2 s", tin.title))
        } else if style == Style::Fade {
            let why = if !auto {
                "Auto DJ is off: simple crossfade at the end".to_string()
            } else if !grid_ok {
                format!("no reliable beat grid in one of the songs: {:.0} s smart crossfade before {} fades out", dur, ta.title)
            } else {
                format!("tempos too far apart to beat-match: {:.0} s smart crossfade before {} fades out", dur, ta.title)
            };
            ((a_end - l_trk - 0.2 * sr).max(pos), in_default, why)
        } else if let Some(c) = {
            let pa = self.profiles.iter().find(|p| p.0 == cur).map(|p| p.1.clone());
            let pb = self.profiles.iter().find(|p| p.0 == nt).map(|p| p.1.clone());
            let vp = match (&pa, &pb) {
                (Some(a), Some(b)) => Some((a.as_ref(), b.as_ref())),
                _ => None,
            };
            choose_mix(ta, tin, pos, rate, beats, calm, opts, vp)
        } {
            // The search may have found a better fit at a different blend length than
            // the one picked above; adopt it so the rest of the plan matches.
            loop_out = c.loop_out;
            if c.beats != beats {
                beats = c.beats;
                dur = beats as f32 * 60.0 / out_eff.max(40.0);
                l_trk = beats as f64 * spb;
            }
            (c.out_pos, c.in_pos, if quick { format!("auto mix, best spot in the next 10 s: {}", c.why) } else { c.why })
        } else if quick {
            let b = next_boundary(origin, 4.0 * spb, pos + 2.0 * sr * rate);
            (b.min(pos + 10.0 * sr * rate), in_default, format!("auto mix on the next phrase, entering {} from its start", tin.title))
        } else {
            let earliest = pos + 3.0 * sr * rate;
            let desired = (ta.a.outro_start - spb).max(earliest);
            let mut p = next_boundary(origin, 16.0 * spb, desired);
            if p + l_trk > a_end {
                let room = a_end - l_trk;
                let q = origin + ((room - origin) / (4.0 * spb)).floor() * 4.0 * spb;
                p = if q >= earliest { q } else { room.max(pos) };
            }
            (p, in_default, "mixing at the end of the song".to_string())
        };
        // Do not throw away the last seconds: when the mix would finish just before the outgoing
        // song's real last sound (its last bar line or the start of its fade), stretch the mix so
        // the old song plays out to the end under the new one.
        if !force && !quick && !classic && sec_cur.is_none() && style != Style::Scratch {
            let left = audible_end(ta) - (trigger + l_trk);
            if left > 0.05 * sr && left <= 6.0 * sr * rate {
                dur += (left / (sr * rate)) as f32;
                l_trk += left;
                why = format!("{}; plays the last {:.1} s of {} to the end", why, left / (sr * rate), ta.title);
            }
        }
        // Shared word: when both songs' words are known, enter the next song at a word that
        // matches (or rhymes with) the one the outgoing singer ends the phrase on.
        if WORD_MIX && !classic && !force && !quick && sec_next.is_none() && matches!(style, Style::Blend | Style::FilterEcho) && beats > 0 {
            if let (Some(wa), Some(wb)) = (crate::words::get(cur), crate::words::get(nt)) {
                let sr_f = crate::tracks::SR as f64;
                let bar_b = 4.0 * 60.0 / tin.a.bpm as f64 * sr_f;
                let beat_a = 60.0 / ta.a.bpm as f64 * sr_f;
                let lo = tin.a.origin + tin.a.first_bar as f64 * bar_b;
                let hi = (tin.a.origin + tin.a.last_bar as f64 * bar_b).min(0.55 * tin.samples() as f64).max(lo) - (beats as f64 / 4.0 + 4.0) * bar_b;
                if let Some(sh) = crate::words::find_shared_word(&wa, trigger, beat_a, &wb, tin.a.origin, bar_b, lo, hi, beats as f64) {
                    why = format!("{}; shared word: leaves on \"{}\", {} \"{}\" at {} instead", why, sh.word_out, if sh.exact { "enters on the same word" } else { "enters on the rhyme" }, sh.word_in, crate::dj::clock_str(sh.in_pos));
                    in_pos = sh.in_pos;
                }
            }
        }
        let tin_audio = tin.audio(); // decode before taking the audio lock
        // Phase 3: a layer-by-layer script when both songs have AI layers.
        let (script, why) = {
            let pa = self.profiles.iter().find(|p| p.0 == cur).map(|p| p.1.clone());
            let pb = self.profiles.iter().find(|p| p.0 == nt).map(|p| p.1.clone());
            match (pa, pb, style) {
                (Some(pa_out), Some(_), Style::Blend | Style::FilterEcho) if build_on => {
                    let vend = crate::vibe::vocal_run_end(&pa_out, trigger, beats as f32 / 4.0);
                    let (sc, desc) = crate::vibe::script_build(dur, vend);
                    (Some(sc), format!("{}; {}", why, desc))
                }
                (Some(pa), Some(pb), Style::Blend | Style::FilterEcho | Style::Fade) if !classic && !force => {
                    let t_bars = if style == Style::Fade { dur * out_eff.max(40.0) / 240.0 } else { beats as f32 / 4.0 };
                    let (sc, desc) = crate::vibe::script(&pa, trigger, &pb, in_pos, t_bars, style != Style::Fade);
                    (Some(sc), format!("{}; {}", why, desc))
                }
                _ => (None, why),
            }
        };
        // Lock the beats where the songs actually overlap: line up the drum hits there.
        // A section start was snapped to the drawn bar grid: keep it there (grid-to-grid) instead of
        // letting the onset search shift it off the bar line.
        let in_pos = if !classic && sec_next.is_none() && matches!(style, Style::Blend | Style::FilterEcho | Style::LoopRoll) {
            let a_audio = ta.audio();
            align_entry(&a_audio, trigger, rate, &tin_audio, in_pos, in_rate, 60.0 / out_eff.max(40.0) as f64, (dur as f64).min(10.0))
        } else {
            in_pos
        };
        let cached = if self.use_stems { self.stem_cache.iter().find(|c| c.0 == nt).map(|c| c.1.clone()) } else { None };
        {
            let mut m = mixer.lock().unwrap();
            let inn = 1 - act;
            let same = m.decks[inn].track == Some(nt);
            let d = &mut m.decks[inn];
            // The DJ is already playing / scrubbing this song on the idle deck: re-planning must
            // not pause it, move it or take it off the headphones.
            let user_playing = same && d.playing;
            d.pcm = Some(tin_audio);
            d.track = Some(nt);
            d.bpm = tin.a.bpm;
            d.origin = tin.a.origin;
            d.norm = tin.a.gain;
            if !user_playing {
                d.pos = in_pos;
                d.rate = in_rate;
                d.target_rate = in_rate;
                d.playing = false;
                d.to_main = true;
                d.to_dj = false;
                d.eq = [1.0; 3];
                d.filt = 1.0;
                d.loop_on = false;
                d.cues = [None; 4];
                d.ease = false;
                d.set_key_shift(key_shift);
            }
            // Same song re-planned: keep its layers and layer levels (no flicker).
            // A new song takes its layers straight from the cache when they are ready.
            if !same {
                d.stems = cached;
                d.sg = [1.0; crate::stems::NL];
            } else if d.stems.is_none() {
                d.stems = cached;
            }
            m.grid_lock = sec_next.is_some();
            m.pending = Some(Pending { deck_in: inn, trigger, start_pos: in_pos, in_rate, dur_secs: dur, style, out_bpm_eff: out_eff, script, loop_out });
        }
        let why = if key_shift != 0 {
            let (n1, l1) = shift_cam(crate::tracks::camelot(tin.a.key, tin.a.minor), 0);
            let (n2, l2) = shift_cam((n1, l1), key_shift);
            format!("{}; {} is shifted {:+} semitone{} to fit the key ({}{} -> {}{})", why, tin.title, key_shift, if key_shift.abs() == 1 { "" } else { "s" }, n1, l1, n2, l2)
        } else {
            why
        };
        let why = if style != Style::Fade && beats != bi_cap && beats > 0 && !force && !quick && !build_on {
            format!("{}; blend of {} beats fits {}'s {:.0} s intro", why, beats, tin.title, intro_quiet)
        } else {
            why
        };
        let why = if intro_quiet >= 2.0 { format!("{}; {} has a {:.0} s quiet intro", why, tin.title, intro_quiet) } else { why };
        self.armed = Some(Armed { track: nt, trigger, style, beats, in_rate, out_eff, ks, matched, l_trk, cur, in_pos, why, script });
    }

    pub fn skip(&mut self) {
        if self.snap.trans.is_some() {
            self.say("Already mixing - the next song is on its way");
            return;
        }
        if self.queue.is_empty() {
            self.refill();
        }
        if self.queue.is_empty() {
            self.say("No next song in the queue yet");
            return;
        }
        if self.snap.manual {
            // In manual (crossfader) mode the DJ does not mix by itself: just load the next song.
            let idle = 1 - self.snap.active;
            self.load_to_deck(idle);
            self.say("Manual mode: next song loaded on the other deck - use the crossfader, or switch manual off");
            return;
        }
        if self.snap.paused {
            self.toggle_pause(); // the mix can only start while the sound is running
        }
        self.skip_flag = true;
        self.plan(true);
        let armed = self.armed.as_ref().map(|a| self.lib[a.track].title.clone());
        match armed {
            Some(t) => self.say(&format!("Mixing into {}", t)),
            None => {
                self.skip_flag = false;
                self.say("Could not start the mix - try again");
            }
        }
    }

    /// Auto mix: take the playing song and the next one, find the best spot to leave the
    /// playing song in the next ~10 s and mix into the next with a planned transition.
    /// Works from manual (crossfader) mode too: it hands control back to the DJ for this mix.
    pub fn auto_mix_now(&mut self) {
        if self.snap.trans.is_some() {
            self.say("Already mixing - the next song is on its way");
            return;
        }
        if self.queue.is_empty() {
            self.refill();
        }
        if self.queue.is_empty() {
            self.say("No next song in the queue yet");
            return;
        }
        if self.snap.paused {
            self.toggle_pause();
        }
        {
            let mut m = self.mixer.lock().unwrap();
            m.manual = false;
            m.pending = None;
        }
        self.armed = None;
        self.skip_flag = true;
        self.quick_mix = true;
        self.snapshot();
        self.plan(false);
        let armed = self.armed.as_ref().map(|a| (self.lib[a.track].title.clone(), a.style.name()));
        match armed {
            Some((t, s)) => self.say(&format!("Auto mix into {} - {}", t, s)),
            None => {
                self.skip_flag = false;
                self.say("Could not start the auto mix - try again");
            }
        }
    }

    pub fn prev(&mut self) {
        if self.snap.trans.is_some() {
            return;
        }
        let a = self.snap.active;
        if self.listened > 4.0 || self.prof.history.is_empty() {
            let mixer = self.mixer.clone();
            let mut m = mixer.lock().unwrap();
            let o = m.decks[a].origin;
            m.decks[a].pos = o;
            drop(m);
            self.listened = 0.0;
            self.dirty = true;
            return;
        }
        if let Some(t) = self.prof.history.pop() {
            self.queue.insert(0, QItem { track: t, pinned: false, manual: true, reason: "you went back to this track".to_string() });
            self.plan(true);
        }
    }

    pub fn play_now(&mut self, t: usize) {
        if self.snap.trans.is_some() || t == self.current {
            return;
        }
        let lib = self.lib.clone();
        self.prof.replay(&lib[t]);
        self.queue.retain(|q| q.track != t);
        self.queue.insert(0, QItem { track: t, pinned: false, manual: true, reason: "you picked this track".to_string() });
        self.plan(true);
    }

    pub fn toggle_pause(&mut self) {
        let mixer = self.mixer.clone();
        let mut m = mixer.lock().unwrap();
        let a = m.active;
        // A deck can stop on its own (deck button, end of a section) while master isn't
        // paused. Treat that as paused so Play always brings the sound back.
        let silent = !m.decks[a].playing && m.trans.is_none();
        if m.paused || silent {
            m.paused = false;
            if m.decks[a].pcm.is_some() && m.decks[a].pos < m.decks[a].len() {
                m.decks[a].playing = true;
            }
        } else {
            m.paused = true;
        }
    }

    fn on_done(&mut self) {
        let lib = self.lib.clone();
        let newt = {
            let m = self.mixer.lock().unwrap();
            m.decks[m.active].track
        };
        let newt = match newt {
            Some(n) => n,
            None => return,
        };
        let old = self.current;
        let frac = (self.listened / lib[old].dur.max(1.0)).min(1.0);
        let skipped = self.skip_flag;
        self.prof.on_finished(&lib[old], frac, skipped);
        self.skip_flag = false;
        self.current = newt;
        self.listened = 0.0;
        if let Some(i) = self.queue.iter().position(|q| q.track == newt) {
            self.queue.remove(i);
        }
        self.armed = None;
        self.refill();
        self.dirty = false;
        if self.persist {
            self.prof.save(&lib);
        }
    }

    pub fn snapshot(&mut self) {
        let m = self.mixer.lock().unwrap();
        let mut s = Snap::default();
        s.active = m.active;
        for d in 0..2 {
            s.pos[d] = m.decks[d].pos;
            s.rate[d] = m.decks[d].rate;
            s.track[d] = m.decks[d].track;
            s.playing[d] = m.decks[d].playing;
            s.len[d] = m.decks[d].len();
            s.level[d] = m.decks[d].level;
            s.eq[d] = m.decks[d].eq;
            s.filt[d] = m.decks[d].filt;
            s.loop_on[d] = m.decks[d].loop_on;
            s.stems[d] = m.decks[d].stems.is_some();
            s.sg[d] = m.decks[d].sg;
            s.sync[d] = m.decks[d].sync || m.decks[d].lock_auto;
            s.dj_only[d] = m.decks[d].to_dj && !m.decks[d].to_main;
            s.phase_ms[d] = m.phase_ms(d);
            s.pcm[d] = m.decks[d].pcm.clone();
            s.trim[d] = m.decks[d].trim;
            s.fader[d] = m.decks[d].fader;
        }
        s.tp = m.live_tp();
        s.trans = m.trans.map(|t| (t.elapsed as f32 / t.total as f32, t.style, t.out, t.inn));
        s.paused = m.paused || (!m.decks[m.active].playing && m.trans.is_none());
        s.master = m.master;
        s.xf = m.xfader;
        s.manual = m.manual;
        s.sr = m.sr;
        s.completed = m.completed;
        s.quantize = m.quantize;
        s.xf_curve = m.xf_curve;
        let n = m.scope.len();
        let mut sc = Vec::with_capacity(512);
        for i in 0..512 {
            sc.push(m.scope[(m.scope_head + n - 512 + i) % n]);
        }
        s.scope = sc;
        drop(m);
        self.snap = s;
    }

    pub fn update(&mut self, dt: f32, audio_secs: Option<f32>) {
        self.time += dt;
        self.poll_scan();
        // decode the next songs in the background so they start instantly
        for q in self.queue.iter().take(2) {
            self.lib[q.track].prefetch();
        }
        if let Some(secs) = audio_secs {
            let mixer = self.mixer.clone();
            let mut m = mixer.lock().unwrap();
            if !m.paused {
                m.render_virtual(secs);
            }
        }
        self.snapshot();
        self.manage_stems();
        self.drift_check(dt);
        if self.snap.completed > self.seen_completed {
            self.seen_completed = self.snap.completed;
            self.on_done();
            self.snapshot();
        }
        if !self.snap.paused {
            self.listened += audio_secs.unwrap_or(dt);
        }
        if self.snap.trans.is_none() && !self.queue.is_empty() && !self.snap.manual {
            let cur_eff = self.snap_eff();
            let stale = match &self.armed {
                None => true,
                Some(a) => a.track != self.queue[0].track || (a.out_eff - cur_eff).abs() > 0.05 || self.dirty || a.cur != self.current,
            };
            if stale {
                self.cancel_pending();
                self.dirty = false;
                self.plan(false);
            }
        }
        if self.snap.manual {
            self.armed = None;
        }
        if self.persist && self.time - self.last_save > 30.0 {
            self.last_save = self.time;
            let lib = self.lib.clone();
            self.prof.save(&lib);
        }
        if self.toast_t > 0.0 {
            self.toast_t -= dt;
        }
        let t = &self.lib[self.current];
        let target = hsv(warm_hue(t.hue), 0.55, 0.22);
        let k = (dt * 2.0).min(1.0);
        self.amb = Color::new(self.amb.r + (target.r - self.amb.r) * k, self.amb.g + (target.g - self.amb.g) * k, self.amb.b + (target.b - self.amb.b) * k, 1.0);
        let ta = hsv(warm_hue(t.hue), 0.6, 1.0);
        let ka = (dt * 3.0).min(1.0);
        self.acc = Color::new(self.acc.r + (ta.r - self.acc.r) * ka, self.acc.g + (ta.g - self.acc.g) * ka, self.acc.b + (ta.b - self.acc.b) * ka, 1.0);
        self.dt = dt;
        let sr = self.snap.sr.max(8000.0);
        for i in 0..32 {
            let f = 60.0 * (10000.0f32 / 60.0).powf(i as f32 / 31.0);
            let v = (goertzel(&self.snap.scope, f, sr) * 10.0).sqrt().min(1.0);
            self.vis[i] = (self.vis[i] * 0.85).max(v);
        }
    }
}

impl App {
    /// Demo tracks are skipped by the DJ once the person has loaded their own songs and turned demos off.
    pub fn demo_exclusions(&self) -> Vec<usize> {
        let users = self.lib.iter().filter(|t| t.user).count();
        if self.use_demo || users < 2 {
            return Vec::new();
        }
        self.lib.iter().filter(|t| !t.user).map(|t| t.id).collect()
    }

    pub fn scanning(&self) -> bool {
        self.loader.is_some()
    }

    /// Starts reading the chosen music folder in the background; playback and the UI keep running.
    pub fn begin_scan(&mut self) {
        if self.loader.is_some() {
            return;
        }
        let dir = crate::tracks::primary_music_dir();
        self.music_dir = dir.to_string_lossy().to_string();
        let prog = std::sync::Arc::new(Mutex::new(crate::tracks::Progress::default()));
        crate::tracks::start_scan(dir, prog.clone());
        self.loader = Some(prog);
        self.scan_msg.clear();
        self.scan_failed.clear();
    }

    pub fn poll_scan(&mut self) {
        let prog = match &self.loader {
            Some(p) => p.clone(),
            None => return,
        };
        let (result, found, failed) = {
            let mut p = prog.lock().unwrap();
            if !p.finished {
                return;
            }
            (p.result.take(), p.found, p.failed.clone())
        };
        self.loader = None;
        let user_tracks = result.unwrap_or_default();
        let loaded = user_tracks.len();
        self.scan_msg = if found == 0 {
            "No MP3, WAV, FLAC or OGG files were found in that folder (subfolders are searched too).".to_string()
        } else if failed.is_empty() {
            format!("Loaded all {} songs from your folder.", loaded)
        } else {
            format!("Loaded {} of {} songs; {} could not be read.", loaded, found, failed.len())
        };
        self.scan_failed = failed;
        let mut merged: Vec<Track> = self.lib.iter().filter(|t| !t.user).cloned().collect();
        let n_demo = merged.len();
        merged.extend(user_tracks);
        crate::tracks::finalize(&mut merged);
        let restart = self.current >= n_demo;
        self.lib = Rc::new(merged);
        self.sections.clear();
        self.stem_cache.clear();
        // Song numbers change with a new library: stop the running separation and
        // drop everything keyed by the old numbers or covers.
        if let Some((_, job)) = self.stem_job.take() {
            job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.profiles.clear();
        crate::ui::clear_covers();
        self.forced_out = None;
        let lib = self.lib.clone();
        self.prof = Profile::new(lib.len());
        if self.persist {
            self.prof.load(&lib);
        }
        let users = lib.len() - n_demo;
        if users >= 2 {
            self.use_demo = false;
        }
        let mut genres: Vec<String> = Vec::new();
        for t in lib.iter() {
            if !genres.contains(&t.genre) {
                genres.push(t.genre.clone());
            }
        }
        self.genres = genres;
        self.set.genre = None;
        if restart {
            self.mixer.lock().unwrap().reset();
            self.armed = None;
            self.start_session();
        } else {
            self.queue.clear();
            self.armed = None;
            self.refill();
            self.dirty = true;
        }
    }
}

impl App {
    pub fn snap_bar(&self, tid: usize, pos: f64) -> f64 {
        let t = &self.lib[tid];
        let len = t.samples() as f64;
        // Snap to the same bar lines the waveform / beat zoom draws, even when the grid is
        // low-confidence (otherwise the selection edges visibly miss the drawn grid).
        // "Snap to beat: OFF" gives free selection.
        if !self.snap.quantize {
            return pos.clamp(0.0, len);
        }
        let bar = 4.0 * SR as f64 * 60.0 / t.a.bpm as f64;
        let p = t.a.origin + ((pos - t.a.origin) / bar).round() * bar;
        p.clamp(0.0, len)
    }

    /// Restricts a song to one section: it is entered at the start of the
    /// section and the DJ mixes out at its end.
    pub fn set_section(&mut self, tid: usize, a: f64, b: f64) {
        if self.sections.len() < self.lib.len() {
            self.sections.resize(self.lib.len(), None);
        }
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let a = self.snap_bar(tid, a);
        let mut b = self.snap_bar(tid, b);
        let min = 2.0 * SR as f64 * 60.0 / self.lib[tid].a.bpm as f64 * 4.0;
        if b - a < min {
            b = (a + min).min(self.lib[tid].samples() as f64);
        }
        self.sections[tid] = Some((a, b));
        if tid == self.current {
            let mixer = self.mixer.clone();
            let mut m = mixer.lock().unwrap();
            let act = m.active;
            let p = m.decks[act].pos;
            if p < a || p > b {
                m.decks[act].pos = a;
            }
        }
        self.dirty = true;
        let name = self.lib[tid].title.clone();
        self.say(&format!("Only the selected section of {} will play", name));
    }

    pub fn clear_section(&mut self, tid: usize) {
        if let Some(s) = self.sections.get_mut(tid) {
            *s = None;
        }
        self.dirty = true;
    }
}

impl App {
    /// During a beat-matched mix, listens to both songs every 2 s (drum-hit
    /// cross-correlation over the last 3 s) and nudges the beat lock so the real
    /// kicks stay together even where the detected tempo is a hair off.
    fn drift_check(&mut self, dt: f32) {
        self.drift_t -= dt;
        if self.drift_t > 0.0 {
            return;
        }
        self.drift_t = 2.0;
        let mixer = self.mixer.clone();
        let (a, ap, ar, b, bp, br, beat, inn) = {
            let m = mixer.lock().unwrap();
            let Some(t) = m.trans else { return };
            let (o, i) = (&m.decks[t.out], &m.decks[t.inn]);
            if !i.lock_auto || !o.playing || !i.playing {
                return;
            }
            let (Some(a), Some(b)) = (o.pcm.clone(), i.pcm.clone()) else { return };
            (a, o.pos, o.rate, b, i.pos, i.rate, 60.0 / o.eff_bpm().max(40.0) as f64, t.inn)
        };
        let win = 3.0f64;
        let a0 = ap - win * SR as f64 * ar;
        let b0 = bp - win * SR as f64 * br;
        if a0 < 0.0 || b0 < 0.0 {
            return;
        }
        let off = crate::dj::align_entry(&a, a0, ar, &b, b0, br, beat, win) - b0;
        let secs = off / (SR as f64 * br);
        // Ignore tiny offsets (5 ms grid) and anything near half a beat (ambiguous).
        if secs.abs() >= 0.006 && secs.abs() < beat * 0.25 {
            mixer.lock().unwrap().nudge_phase(inn, off * 0.5);
        }
    }
}

/// Where a song's audio really ends: the last moment that is not near-silence.
fn audible_end(t: &Track) -> f64 {
    let p = &t.a.peaks;
    let len = t.samples() as f64;
    if p.is_empty() {
        return len;
    }
    let max = p.iter().fold(0f32, |m, &v| m.max(v));
    let thr = (max * 0.04).max(1e-4);
    let mut k = p.len();
    while k > 0 && p[k - 1] < thr {
        k -= 1;
    }
    (k as f64 * len / p.len() as f64).min(len)
}
