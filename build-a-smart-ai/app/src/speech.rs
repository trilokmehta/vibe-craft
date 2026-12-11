//! Tells song from speech at the start of a track. Many film songs open with a few seconds of
//! dialogue lifted from the movie (or a spoken channel promo); the DJ should never play that,
//! it should start where the music starts.
//!
//! The track is measured in 2 s windows (1 s apart) over its first 70 s and compared with its
//! own body (the middle of the song), so the yardstick is "this song", not a fixed threshold:
//!  * `rms`   - loudness. Dialogue sits well below the song's body level.
//!  * `bass`  - share of the energy below ~200 Hz. Songs carry a kick or bassline, a voice does not.
//!  * `gaps`  - share of the window that is near-silent: the pauses between words and sentences.
//!  * `zcr`   - how much the zero-crossing rate jumps around (voiced / unvoiced sounds alternate).
//! A window is speech-like when it is quiet for this song and either gappy or jumpy with little
//! bass. The music starts where a run of speech-like windows is followed by a clear step up in
//! loudness into windows that are not speech-like. Anything less clear-cut is left alone: a quiet
//! piano or string intro is sustained (no gaps) and is kept.
use crate::tracks::SR;

/// Measurements for one window.
#[derive(Clone, Copy, Default, Debug)]
pub struct Win {
    pub t: f32,
    pub rms: f32,
    pub bass: f32,
    pub zcr: f32,
    pub gaps: f32,
}

const FR: usize = 220; // 10 ms
const WIN_S: f32 = 2.0;
const HOP_S: f32 = 1.0;
/// Only this much of the start of a song is searched for speech.
pub const SCAN_SECS: f32 = 70.0;

struct Frames {
    all: Vec<f32>,
    low: Vec<f32>,
    zcr: Vec<f32>,
}

fn frames(pcm: &[f32], secs: f32) -> Frames {
    let n = ((secs * SR as f32) as usize).min(pcm.len()) / FR;
    let (mut all, mut low, mut zcr) = (vec![0f32; n], vec![0f32; n], vec![0f32; n]);
    let a_lo = 1.0 - (-2.0 * std::f32::consts::PI * 200.0 / SR as f32).exp();
    let (mut l1, mut l2) = (0f32, 0f32);
    let mut prev = 0f32;
    for i in 0..n {
        let (mut e, mut el, mut z) = (0f32, 0f32, 0f32);
        for k in 0..FR {
            let x = pcm[i * FR + k];
            l1 += a_lo * (x - l1);
            l2 += a_lo * (l1 - l2);
            e += x * x;
            el += l2 * l2;
            if (x >= 0.0) != (prev >= 0.0) {
                z += 1.0;
            }
            prev = x;
        }
        all[i] = (e / FR as f32).sqrt();
        low[i] = (el / FR as f32).sqrt();
        zcr[i] = z / FR as f32;
    }
    Frames { all, low, zcr }
}

fn window(f: &Frames, a: usize, b: usize, t: f32) -> Win {
    let b = b.min(f.all.len());
    if b <= a + 20 {
        return Win { t, ..Default::default() };
    }
    let (mut sa, mut sl) = (1e-12f32, 0f32);
    let mut peak = 0f32;
    for i in a..b {
        sa += f.all[i] * f.all[i];
        sl += f.low[i] * f.low[i];
        peak = peak.max(f.all[i]);
    }
    let n = (b - a) as f32;
    let mut gaps = 0f32;
    let mut zs: Vec<f32> = Vec::new();
    for i in a..b {
        if f.all[i] < 0.12 * peak {
            gaps += 1.0;
        } else if f.all[i] > 0.3 * peak {
            zs.push(f.zcr[i]);
        }
    }
    let zm = zs.iter().sum::<f32>() / zs.len().max(1) as f32;
    let zv = (zs.iter().map(|z| (z - zm) * (z - zm)).sum::<f32>() / zs.len().max(1) as f32).sqrt();
    Win { t, rms: (sa / n).sqrt(), bass: sl / sa, zcr: zv / (zm + 0.02), gaps: gaps / n }
}

/// Measurements for every window of the first `secs` seconds of `pcm`.
pub fn windows(pcm: &[f32], secs: f32) -> Vec<Win> {
    let f = frames(pcm, secs);
    let w = (WIN_S * 100.0) as usize;
    let h = (HOP_S * 100.0) as usize;
    let mut v = Vec::new();
    let mut a = 0;
    while a + w <= f.all.len() {
        v.push(window(&f, a, a + w, a as f32 / 100.0));
        a += h;
    }
    v
}

fn median(mut v: Vec<f32>) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

/// What the song's own body sounds like: median loudness and bass share.
pub struct Body {
    pub rms: f32,
    pub bass: f32,
}

pub fn body(pcm: &[f32]) -> Body {
    let from = (pcm.len() as f32 * 0.35) as usize;
    let w = windows(&pcm[from.min(pcm.len())..], 60.0);
    Body { rms: median(w.iter().map(|x| x.rms).collect()), bass: median(w.iter().map(|x| x.bass).collect()) }
}

/// True when the window sounds like talking rather than playing, for a song with this body.
fn speechy(w: &Win, b: &Body) -> bool {
    let quiet = w.rms < 0.55 * b.rms;
    let pauses = w.gaps >= 0.15;
    let jumpy = w.zcr >= 0.9 && w.bass < 0.75 * b.bass.max(0.1);
    quiet && (pauses || jumpy) && w.bass < 1.2 * b.bass.max(0.15)
}

/// Seconds into the song where its music starts, when the song opens with speech. `None` for
/// songs that open with music (the usual case) or when the evidence is not clear.
///
/// The speech run is the stretch of speech-like windows (a one-window hole is allowed) that starts
/// within the first 4 s and lasts at least 4 windows (about 5 s of talking). The music starts where
/// that run ends, moved to the quiet gap between the talking and the first notes when there is one.
pub fn music_start(pcm: &[f32]) -> Option<f32> {
    if pcm.len() < (SCAN_SECS * 2.0 * SR as f32) as usize {
        return None;
    }
    let b = body(pcm);
    if b.rms < 1e-3 {
        return None;
    }
    let w = windows(pcm, SCAN_SECS);
    let sp: Vec<bool> = w.iter().map(|x| speechy(x, &b)).collect();
    // windows are 2 s long, 1 s apart: window i covers [i, i + 2)
    let first = sp.iter().take(5).position(|&x| x)?;
    let (mut last, mut count, mut holes) = (first, 0usize, 0usize);
    for i in first..sp.len().min(46) {
        if sp[i] {
            last = i;
            count += 1;
            holes = 0;
        } else {
            holes += 1;
            if holes > 1 {
                break;
            }
        }
    }
    if count < 4 || last + 6 > w.len() {
        return None;
    }
    // the talking must really have stopped: at most one speech-like window in the next 4
    if sp[last + 1..(last + 5).min(sp.len())].iter().filter(|&&x| x).count() > 1 {
        return None;
    }
    // end of the last speech window, then the quietest 0.2 s within 1.5 s either side of it
    let end = last as f32 + 2.0;
    let lo = ((end - 1.5).max(0.0) * SR as f32) as usize;
    let f = frames(&pcm[lo.min(pcm.len())..], 3.0);
    let step = 20; // 0.2 s
    let mut best = (f32::MAX, 0usize);
    let mut i = 0;
    while i + step <= f.all.len() {
        let e = f.all[i..i + step].iter().map(|x| x * x).sum::<f32>() / step as f32;
        if e < best.0 {
            best = (e, i);
        }
        i += 5;
    }
    let around = f.all.iter().map(|x| x * x).sum::<f32>() / f.all.len().max(1) as f32;
    let start = if best.0 < 0.3 * around { (end - 1.5).max(0.0) + (best.1 + step) as f32 * 0.01 } else { end };
    Some(start.clamp(1.0, 45.0))
}

/// One character per window of the first 40 s: `S` speech-like, `.` not, for probing.
pub fn debug_flags(pcm: &[f32]) -> String {
    let b = body(pcm);
    let w = windows(pcm, 40.0);
    format!("body rms {:.3} bass {:.2} | {}", b.rms, b.bass, w.iter().map(|x| if speechy(x, &b) { 'S' } else { '.' }).collect::<String>())
}
