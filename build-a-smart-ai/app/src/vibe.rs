//! Phase 2: "where does the vibe continue?"
//!
//! From a song's AI layers we build a per-bar profile (how loud each layer is,
//! and which notes are sounding). AutoMix then looks for an exit in the playing
//! song and an entry in the next one so that:
//!   * the outgoing vocals have finished (or are about to) when the blend starts,
//!   * the incoming vocals only arrive once the blend is over,
//!   * the incoming song brings beats first (drums present at its entry),
//!   * what the next song sounds like after the blend matches what the
//!     current one sounded like before it (energy, layer balance, notes/key).

use crate::stems::{Stems, NL};
use crate::tracks::SR;

const V: usize = 0; // vocals
const MU: usize = 1; // music
const BA: usize = 2; // bass
const DR: usize = 3; // drums
const ME: usize = 4; // melody

pub struct Profile {
    pub origin: f64,
    pub bar: f64,
    /// RMS of each layer per bar, divided by the song's typical bar level.
    pub lv: Vec<[f32; NL]>,
    /// Layer "is playing" per bar (above a fraction of that layer's usual level).
    pub on: Vec<[bool; NL]>,
    /// Pitch-class profile per bar from the harmonic layers (normalised).
    pub chroma: Vec<[f32; 12]>,
}

fn goertzel(x: &[f32], sr: f32, f: f32) -> f32 {
    let w = 2.0 * std::f32::consts::PI * f / sr;
    let c = 2.0 * w.cos();
    let (mut s1, mut s2) = (0f32, 0f32);
    for &v in x {
        let s0 = v + c * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 * s1 + s2 * s2 - c * s1 * s2).max(0.0)
}

pub fn profile(stems: &Stems, origin: f64, bar: f64, nbars: usize) -> Profile {
    let n = stems.data[0].len();
    let mut lv = vec![[0f32; NL]; nbars];
    let mut chroma = vec![[0f32; 12]; nbars];
    for b in 0..nbars {
        let s = (origin + b as f64 * bar).max(0.0) as usize;
        let e = ((origin + (b + 1) as f64 * bar) as usize).min(n);
        if e <= s + 64 {
            continue;
        }
        for k in 0..NL {
            let d = &stems.data[k][s..e];
            lv[b][k] = (d.iter().map(|x| x * x).sum::<f32>() / d.len() as f32).sqrt();
        }
        // Notes: harmonic layers only (no drums), decimated 4x to ~5.5 kHz.
        let h: Vec<f32> = (s..e).step_by(4).map(|i| stems.data[V][i] * 0.5 + stems.data[MU][i] + stems.data[ME][i] + stems.data[BA][i] * 0.5).collect();
        let hsr = SR as f32 / 4.0;
        // Use a 0.5 s slice from the middle of the bar to keep it cheap.
        let mid = h.len() / 2;
        let half = ((0.25 * hsr) as usize).min(mid);
        let seg = &h[mid - half..(mid + half).min(h.len())];
        for pc in 0..12 {
            let mut acc = 0f32;
            for oct in 3..7 {
                let midi = 12 * (oct + 1) + pc as i32;
                let f = 440.0 * 2f32.powf((midi - 69) as f32 / 12.0);
                if f < hsr * 0.45 {
                    acc += goertzel(seg, hsr, f).sqrt();
                }
            }
            chroma[b][pc] = acc;
        }
        let m = chroma[b].iter().cloned().fold(0.0, f32::max);
        if m > 0.0 {
            chroma[b].iter_mut().for_each(|c| *c /= m);
        }
    }
    // Normalise by the song's typical (60th percentile) total bar level.
    let mut tot: Vec<f32> = lv.iter().map(|l| l.iter().map(|x| x * x).sum::<f32>().sqrt()).filter(|x| *x > 1e-4).collect();
    tot.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let body = if tot.is_empty() { 1.0 } else { tot[(tot.len() * 6 / 10).min(tot.len() - 1)].max(1e-4) };
    lv.iter_mut().for_each(|l| l.iter_mut().for_each(|x| *x /= body));
    // A layer is "on" in a bar if it is above 30% of its own loud level.
    let mut on = vec![[false; NL]; nbars];
    for k in 0..NL {
        let mut v: Vec<f32> = lv.iter().map(|l| l[k]).filter(|x| *x > 1e-3).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let loud = if v.is_empty() { f32::MAX } else { v[(v.len() * 8 / 10).min(v.len() - 1)] };
        for b in 0..nbars {
            on[b][k] = lv[b][k] > 0.3 * loud && lv[b][k] > 0.02;
        }
    }
    Profile { origin, bar, lv, on, chroma }
}

impl Profile {
    fn bar_at(&self, pos: f64) -> isize {
        ((pos - self.origin) / self.bar).round() as isize
    }

    fn frac_on(&self, k: usize, a: isize, b: isize) -> f32 {
        let lo = a.max(0) as usize;
        let hi = (b.max(0) as usize).min(self.on.len());
        if hi <= lo {
            return 0.0;
        }
        self.on[lo..hi].iter().filter(|o| o[k]).count() as f32 / (hi - lo) as f32
    }

    /// Mean layer levels + mean chroma over bars a..b.
    fn window(&self, a: isize, b: isize) -> Option<([f32; NL], [f32; 12])> {
        let lo = a.max(0) as usize;
        let hi = (b.max(0) as usize).min(self.lv.len());
        if hi <= lo {
            return None;
        }
        let mut l = [0f32; NL];
        let mut c = [0f32; 12];
        for i in lo..hi {
            for k in 0..NL {
                l[k] += self.lv[i][k];
            }
            for p in 0..12 {
                c[p] += self.chroma[i][p];
            }
        }
        let n = (hi - lo) as f32;
        l.iter_mut().for_each(|x| *x /= n);
        c.iter_mut().for_each(|x| *x /= n);
        Some((l, c))
    }
}

fn cos(a: &[f32], b: &[f32]) -> f32 {
    let d: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na < 1e-6 || nb < 1e-6 {
        0.5
    } else {
        d / (na * nb)
    }
}

/// Best transposition match of two chroma vectors without shifting (keys are not
/// pitch-shifted yet): plain cosine, so only genuinely compatible notes score high.
fn note_match(a: &[f32; 12], b: &[f32; 12]) -> f32 {
    cos(a, b)
}

/// Extra score for leaving song A at `out_pos` with a blend `t_bars` long.
/// Returns (score, reason).
pub fn out_bonus(p: &Profile, out_pos: f64, t_bars: f64) -> (f32, &'static str) {
    let i = p.bar_at(out_pos);
    let t = t_bars.ceil() as isize;
    let voc_before = p.frac_on(V, i - 4, i);
    let voc_during = p.frac_on(V, i, i + t);
    // Best: vocals have just finished a line and the blend runs over an instrumental part.
    let mut s = 0.9 * (1.0 - voc_during);
    let mut why = "instrumental stretch";
    if voc_before > 0.5 && voc_during < 0.2 {
        s += 0.3;
        why = "right after a vocal line ends";
    } else if voc_during > 0.6 {
        why = "vocals still singing";
    }
    (s, why)
}

/// Extra score for entering song B at `in_pos` with a blend `t_bars` long.
pub fn in_bonus(p: &Profile, in_pos: f64, t_bars: f64) -> (f32, &'static str) {
    let j = p.bar_at(in_pos);
    let t = t_bars.ceil() as isize;
    let voc_during = p.frac_on(V, j, j + t);
    let voc_after = p.frac_on(V, j + t, j + t + 4);
    let drums_first = p.frac_on(DR, j, j + (t / 2).max(1));
    // Beats should lead in; vocals should wait until the blend is done, then arrive.
    let mut s = 0.8 * (1.0 - voc_during) + 0.5 * drums_first;
    let mut why = if drums_first > 0.5 { "beats lead in" } else { "soft entry" };
    if voc_during < 0.2 && voc_after > 0.5 {
        s += 0.3;
        why = "vocals arrive right after the blend";
    } else if voc_during > 0.6 {
        why = "vocals would overlap";
    }
    (s, why)
}

/// How well the next song, once it has taken over, continues the current song's feel.
/// 0..1, plus a short description.
pub fn continuity(pa: &Profile, out_pos: f64, pb: &Profile, in_pos: f64, t_bars: f64) -> (f32, String) {
    let i = pa.bar_at(out_pos);
    let j = pb.bar_at(in_pos) + t_bars.ceil() as isize;
    let (Some((la, ca)), Some((lb, cb))) = (pa.window(i - 4, i), pb.window(j, j + 4)) else {
        return (0.5, String::new());
    };
    let ea: f32 = la.iter().map(|x| x * x).sum::<f32>().sqrt();
    let eb: f32 = lb.iter().map(|x| x * x).sum::<f32>().sqrt();
    let energy = 1.0 - ((ea - eb).abs() / ea.max(eb).max(0.05)).min(1.0);
    // Layer balance without vocals (vocals are handled by the hand-off rules).
    let ia = [la[MU], la[BA], la[DR], la[ME]];
    let ib = [lb[MU], lb[BA], lb[DR], lb[ME]];
    let balance = cos(&ia, &ib).max(0.0);
    let notes = note_match(&ca, &cb).max(0.0);
    let s = 0.4 * energy + 0.3 * balance + 0.3 * notes;
    (s, format!("vibe match {:.0}% (energy {:.0}%, layers {:.0}%, notes {:.0}%)", s * 100.0, energy * 100.0, balance * 100.0, notes * 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn tone(n: usize, f: f32, amp: f32) -> Vec<f32> {
        (0..n).map(|i| amp * (2.0 * std::f32::consts::PI * f * i as f32 / SR as f32).sin()).collect()
    }

    #[test]
    fn chroma_finds_a() {
        let n = SR as usize * 8;
        let a = Arc::new(tone(n, 440.0, 0.3));
        let z = Arc::new(vec![0f32; n]);
        let s = Stems { data: [z.clone(), a, z.clone(), z.clone(), z], ai: true };
        let p = profile(&s, 0.0, SR as f64 * 2.0, 4);
        let c = p.chroma[1];
        let best = (0..12).max_by(|x, y| c[*x].partial_cmp(&c[*y]).unwrap()).unwrap();
        assert_eq!(best, 9, "A is pitch class 9, got {:?}", c);
        assert!(p.on[1][MU] && !p.on[1][V]);
    }
}

/// `--vibe-test [n]`: separates the first n songs (default 3) of the music folder
/// and prints, for each consecutive pair, the mix AutoMix picks with and without
/// the layer profile, plus the vocal overlap each plan would cause.
pub fn self_test(lib: &[crate::tracks::Track], n: usize) {
    use crate::dj::{choose_mix, MixOpts};
    crate::sep::ensure_model();
    while matches!(crate::sep::model_state(), crate::sep::ModelState::Downloading(_)) {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let mut profs = Vec::new();
    for t in lib.iter().take(n) {
        let Some(path) = &t.path else { continue };
        let pcm = t.audio();
        let prog = std::sync::atomic::AtomicU32::new(0);
        let t0 = std::time::Instant::now();
        match crate::sep::separate_file(path, &pcm, &prog, &std::sync::atomic::AtomicBool::new(false)) {
            Ok(s) => {
                let bar = 4.0 * SR as f64 * 60.0 / t.a.bpm.max(40.0) as f64;
                profs.push((t, profile(&s, t.a.origin, bar, t.a.bars.len())));
                eprintln!("separated {} in {:.0} s", t.title, t0.elapsed().as_secs_f32());
            }
            Err(e) => eprintln!("skip {}: {}", t.title, e),
        }
    }
    let overlap = |pa: &Profile, o: f64, pb: &Profile, i: f64, tb: f64| -> f32 {
        // bars of the blend where both songs have vocals on
        let (a0, b0) = (pa.bar_at(o), pb.bar_at(i));
        (0..tb as isize).filter(|k| pa.frac_on(V, a0 + k, a0 + k + 1) > 0.0 && pb.frac_on(V, b0 + k, b0 + k + 1) > 0.0).count() as f32
    };
    let (mut ov_old, mut ov_new, mut c_old, mut c_new) = (0f32, 0f32, 0f32, 0f32);
    for w in profs.windows(2) {
        let ((ta, pa), (tb, pb)) = (&w[0], &w[1]);
        let old = choose_mix(ta, tb, 0.0, 1.0, 16, false, MixOpts::default(), None);
        let new = choose_mix(ta, tb, 0.0, 1.0, 16, false, MixOpts::default(), Some((pa, pb)));
        println!("\n{} -> {}", ta.title, tb.title);
        for (label, c) in [("old", &old), ("new", &new)] {
            if let Some(c) = c {
                let tbars = c.beats as f64 / 4.0;
                let ov = overlap(pa, c.out_pos, pb, c.in_pos, tbars);
                let (cv, _) = continuity(pa, c.out_pos, pb, c.in_pos, tbars);
                println!("  {}: {}\n       vocal-overlap bars {:.0}/4, vibe match {:.0}%", label, c.why, ov, cv * 100.0);
                if label == "old" { ov_old += ov; c_old += cv; } else { ov_new += ov; c_new += cv; }
            }
        }
    }
    let pairs = profs.len().saturating_sub(1).max(1) as f32;
    println!("\nTOTAL over {} pairs: vocal-overlap bars old {:.0} new {:.0}; mean vibe match old {:.0}% new {:.0}%", pairs, ov_old, ov_new, 100.0 * c_old / pairs, 100.0 * c_new / pairs);
}

// ---- Phase 3: staged, layer-by-layer transitions -------------------------

/// Where in a blend (0..1) the singer of the playing song finishes the vocal phrase he or she is
/// singing at the blend start: the first bar without vocals. 0.0 when nobody sings there,
/// 1.0 when the singing goes on for the whole blend.
pub fn vocal_run_end(pa: &Profile, out_pos: f64, t_bars: f32) -> f32 {
    let t = t_bars.max(1.0);
    let i0 = pa.bar_at(out_pos);
    let mut seen = false;
    for k in 0..(t.ceil() as isize) {
        let idx = i0 + k;
        let on = idx >= 0 && pa.on.get(idx as usize).map(|b| b[V]).unwrap_or(false);
        if on {
            seen = true;
        } else if seen {
            return (k as f32 / t).min(1.0);
        }
    }
    if seen {
        1.0
    } else {
        0.0
    }
}

/// Slow, complete vocal hand-over: the playing song's singer is not cut off mid-phrase (the fade
/// starts when the phrase ends, `vend` from `vocal_run_end`) and fades over at least `min_fade`
/// (fraction of the blend, about 2 bars); the next singer comes in while that fade is half way,
/// as slowly. With `overlap` false (clashing notes) the next singer waits until the old one is gone.
fn slow_vocals(sc: &mut crate::engine::Script, vend: f32, min_fade: f32, overlap: bool) {
    let w_out = (sc[0][V].1 - sc[0][V].0).max(min_fade).min(0.6);
    let start = if vend >= 1.0 { sc[0][V].0.max(0.45) } else if vend <= 0.0 { sc[0][V].0 } else { vend };
    let start = start.min(1.0 - w_out).max(0.0);
    sc[0][V] = (start, start + w_out);
    let w_in = (sc[1][V].1 - sc[1][V].0).max(min_fade).min(0.6);
    let s_in = if overlap { start + 0.5 * w_out } else { start + w_out };
    let s_in = s_in.min(1.0 - w_in).max(0.0);
    sc[1][V] = (s_in, s_in + w_in);
}

/// "Layer build" script (an option in the settings): the next song enters in stages and the
/// playing song leaves in the reverse order.
///   next song:  music bed (5-8 s on its own) -> melody (3-5 s) -> drums + bass -> vocals
///   this song:  vocals leave first -> drums + bass -> melody -> music bed last
/// `secs` is the length of the blend. Windows are fractions of the blend. Two basslines never
/// play together and the two drum kits overlap only for a moment around the swap.
pub fn script_build(secs: f32, vend: f32) -> (crate::engine::Script, String) {
    let t = secs.max(8.0);
    let l = ((0.30 * t).clamp(5.0, 8.0) / t).min(0.38); // music alone
    let m = ((0.20 * t).clamp(3.0, 5.0) / t).min(0.24); // melody joins
    let sw = (l + m).min(0.62); // drums + bass swap
    let sh = 0.04;
    let win = |a: f32, b: f32| (a.clamp(0.0, 0.97), b.clamp(0.0, 1.0).max(a.clamp(0.0, 0.97) + 0.02).min(1.0));
    let mut sc = [[(0.0f32, 1.0f32); NL]; 2];
    // next song
    sc[1][MU] = win(0.0, l);
    sc[1][ME] = win(l, l + m);
    sc[1][BA] = win(sw, sw + sh);
    sc[1][DR] = win(sw, sw + 0.08);
    let vs = (sw + 0.12).min(0.78);
    sc[1][V] = win(vs, vs + 0.18);
    // playing song
    sc[0][V] = win(0.0, 0.14);
    sc[0][BA] = win(sw - sh, sw);
    sc[0][DR] = win(sw - 0.02, sw + 0.06);
    sc[0][ME] = win(sw + 0.04, (sw + 0.24).min(0.95));
    sc[0][MU] = win(sw + 0.12, 1.0);
    // vocals: the singer finishes the phrase, then both voices cross over slowly (about 4 s)
    slow_vocals(&mut sc, vend, (4.0 / t).clamp(0.12, 0.35), true);
    // the next singer still comes last: after the drums and bass are in
    let (va, vb) = sc[1][V];
    let va2 = va.max(sw + sh).min(1.0 - (vb - va));
    sc[1][V] = (va2, va2 + (vb - va));
    let why = format!(
        "layer build: music {:.0} s -> melody {:.0} s -> drums + bass -> vocals; the playing song leaves vocals first, music last",
        l * t,
        m * t
    );
    (sc, why)
}

/// Builds the per-layer fade windows for a blend `t_bars` long that leaves song A at
/// `out_pos` and enters song B at `in_pos`. Windows snap to quarter bars.
/// Default order: beats -> bass swap -> instruments/melody -> vocals.
pub fn script(pa: &Profile, out_pos: f64, pb: &Profile, in_pos: f64, t_bars: f32, beatmatched: bool) -> (crate::engine::Script, String) {
    let t = t_bars.max(1.0);
    let q = |x: f32| ((x * t * 4.0).round() / (t * 4.0)).clamp(0.0, 1.0);
    let w = |a: f32, b: f32| (q(a), q(b).max(q(a) + 0.25 / t).min(1.0));
    let i0 = pa.bar_at(out_pos);
    let j0 = pb.bar_at(in_pos);
    let tb = t.ceil() as isize;
    let out_voc = pa.frac_on(V, i0, i0 + tb);
    let in_voc_early = pb.frac_on(V, j0, j0 + (tb * 3 / 4).max(1));
    let in_drums_early = pb.frac_on(DR, j0, j0 + (tb / 2).max(1));
    // Do the two songs' notes fit together while both melodies would play?
    let notes = match (pa.window(i0 - 2, i0 + 2), pb.window(j0, j0 + 4)) {
        (Some((_, ca)), Some((_, cb))) => note_match(&ca, &cb),
        _ => 0.7,
    };
    let clash = notes < 0.6;
    let mut sc = [[(0.0f32, 1.0f32); NL]; 2];
    let mut steps: Vec<(f32, &'static str)> = Vec::new();

    // 1. Beats.
    let drums_lead = in_drums_early > 0.3;
    if beatmatched {
        // two kits play together only for a moment, around the bass swap
        sc[1][DR] = if drums_lead { w(0.2, 0.4) } else { w(0.4, 0.55) };
        sc[0][DR] = w(0.45, 0.6);
    } else {
        // Without a shared beat two drum kits must never play together.
        sc[0][DR] = w(0.15, 0.4);
        sc[1][DR] = w(0.5, 0.75);
    }
    steps.push((sc[1][DR].0, "beats"));

    // 2. Bass swap: quick, on a bar line in the middle, never two basslines.
    let mid = q(0.5);
    sc[0][BA] = (mid - 0.25 / t, mid);
    sc[1][BA] = (mid, mid + 0.25 / t);
    steps.push((mid, "bass swap"));

    // 3. Instruments and melody.
    if clash {
        // Notes clash: hand over without overlap.
        sc[0][ME] = w(0.15, 0.45);
        sc[0][MU] = w(0.2, 0.5);
        sc[1][ME] = w(0.45, 0.75);
        sc[1][MU] = w(0.5, 0.8);
    } else if drums_lead {
        sc[1][MU] = w(0.2, 0.55);
        sc[1][ME] = w(0.3, 0.65);
        sc[0][ME] = w(0.35, 0.7);
        sc[0][MU] = w(0.4, 0.8);
    } else {
        // The next song opens with instruments: let them lead instead of the beat.
        sc[1][MU] = w(0.0, 0.35);
        sc[1][ME] = w(0.05, 0.4);
        sc[0][ME] = w(0.3, 0.65);
        sc[0][MU] = w(0.35, 0.75);
    }
    steps.push((sc[1][MU].0.min(sc[1][ME].0), if clash { "melody hand-off (notes clash)" } else { "instruments + melody" }));

    // 4. Vocals. With matching notes the singers hand over in a short crossfade (the old voice
    // fades out as the new one fades in, after the bass swap); with clashing notes they never overlap.
    //  mode 0: plain crossfade   1: the old singer rides on a little longer
    //  2: the new singer comes in early over the old music bed
    let mode = ((out_pos.abs() / 1000.0) as u64 + (in_pos.abs() / 1000.0) as u64) % 3;
    let mut vlabel = "vocals";
    if clash {
        sc[0][V] = if out_voc > 0.2 { w(0.0, 0.3) } else { w(0.35, 0.7) };
        sc[1][V] = if in_voc_early > 0.2 { w(0.85, 1.0) } else { w(0.6, 0.9) };
    } else {
        match mode {
            1 => {
                sc[0][V] = if out_voc > 0.2 { w(0.3, 0.9) } else { w(0.35, 0.85) };
                sc[1][V] = w(0.55, 0.9);
                vlabel = "old vocal rides on, then the new one";
            }
            2 => {
                sc[0][V] = if out_voc > 0.2 { w(0.1, 0.7) } else { w(0.3, 0.7) };
                sc[1][V] = w(0.5, 0.8);
                vlabel = "new vocal enters over the old music bed";
            }
            _ => {
                sc[0][V] = if out_voc > 0.2 { w(0.3, 0.8) } else { w(0.35, 0.8) };
                sc[1][V] = w(0.5, 0.8);
                vlabel = "vocals crossfade";
            }
        }
    }
    // Let the singer finish the phrase, then cross over slowly (>= 2 bars).
    slow_vocals(&mut sc, vocal_run_end(pa, out_pos, t_bars), (2.0 / t).clamp(0.1, 0.35), !clash);
    steps.push((sc[1][V].0, vlabel));

    // Safeguard: never let the outgoing song leave before the incoming one is
    // actually sounding (quiet intros), or the blend sags into near-silence.
    let body_a = pa.window(i0 - 4, i0).map(|(l, _)| l.iter().map(|x| x * x).sum::<f32>().sqrt()).unwrap_or(1.0).max(0.05);
    let mut ready = 1.0f32;
    for k in 0..tb {
        let lb = pb.window(j0 + k, j0 + k + 1).map(|(l, _)| l.iter().map(|x| x * x).sum::<f32>().sqrt()).unwrap_or(0.0);
        if lb >= 0.5 * body_a {
            ready = k as f32 / t;
            break;
        }
    }
    let mut late = false;
    if ready > 0.0 {
        // Squeeze every outgoing window into [ready, 1].
        for k in 0..NL {
            let (a, b) = sc[0][k];
            if a < ready {
                late = true;
            }
            let na = ready + a * (1.0 - ready);
            let nb = ready + b * (1.0 - ready);
            sc[0][k] = (q(na), q(nb).max(q(na) + 0.25 / t).min(1.0));
        }
        // Keep the bass swap clean after the shift.
        if sc[1][BA].0 < sc[0][BA].1 {
            sc[1][BA] = (sc[0][BA].1, (sc[0][BA].1 + 0.25 / t).min(1.0));
        }
    }
    // Loudness check: predict the blend's level from both songs' layer levels and,
    // where it would sag more than 6 dB, keep an outgoing layer playing longer.
    // Preference: the music bed, then melody, vocals, drums (bass never overlaps).
    let la = pa.window(i0 - 4, i0).map(|w| w.0).unwrap_or([0.3; NL]);
    let lbv: Vec<[f32; NL]> = (0..tb).map(|k| pb.window(j0 + k, j0 + k + 1).map(|w| w.0).unwrap_or([0.0; NL])).collect();
    let fade = |w: (f32, f32), x: f32| if w.1 > w.0 { ((x - w.0) / (w.1 - w.0)).clamp(0.0, 1.0) } else if x >= w.0 { 1.0 } else { 0.0 };
    let level = |sc: &crate::engine::Script, x: f32| -> f32 {
        let lb = &lbv[((x * t) as usize).min(lbv.len().saturating_sub(1))];
        let mut e = 0f32;
        for k in 0..NL {
            let go = (fade(sc[0][k], x) * std::f32::consts::FRAC_PI_2).cos();
            let gi = (fade(sc[1][k], x) * std::f32::consts::FRAC_PI_2).sin();
            e += (la[k] * go).powi(2) + (lb.get(k).copied().unwrap_or(0.0) * gi).powi(2);
        }
        e.sqrt()
    };
    let target = la.iter().map(|x| x * x).sum::<f32>().sqrt() * 0.4;
    let mut held = false;
    for _ in 0..2 {
        let steps_x = (t * 4.0) as usize;
        let dip = (0..=steps_x).map(|s| s as f32 / steps_x as f32).find(|&x| level(&sc, x) < target);
        let Some(x) = dip else { break };
        let mut fixed = false;
        for k in [MU, ME] {
            if sc[0][k].1 < (x + 0.2).min(1.0) && la[k] > 0.02 {
                sc[0][k] = (sc[0][k].0.max(q(x)), q((x + 0.25).min(1.0)).max(sc[0][k].1));
                held = true;
                fixed = true;
                break;
            }
        }
        if !fixed {
            break;
        }
    }
    if held {
        steps.push((1.0, "(kept part of the current song longer to avoid a gap)"));
    }
    steps.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let order: Vec<&str> = steps.iter().map(|s| s.1).collect();
    let note = if late { format!(" (holding the current song until bar {} while the next one's intro builds)", (ready * t).round() as i32 + 1) } else { String::new() };
    (sc, format!("layered: {}{}", order.join(" -> "), note))
}

#[cfg(test)]
mod script_tests {
    use super::*;
    use std::sync::Arc;

    fn flat(on: [bool; NL], bars: usize) -> Profile {
        Profile { origin: 0.0, bar: 1000.0, lv: vec![[0.5; NL]; bars], on: vec![on; bars], chroma: vec![[1.0; 12]; bars] }
    }

    #[test]
    fn beats_first_vocals_last() {
        let pa = flat([true; NL], 64);
        let pb = flat([true; NL], 64);
        let (sc, why) = script(&pa, 16000.0, &pb, 0.0, 8.0, true);
        assert!(sc[1][DR].0 < sc[1][BA].0, "{}", why);
        assert!(sc[1][BA].0 < sc[1][V].0);
        // never two basslines: outgoing bass is gone when incoming starts
        assert!(sc[0][BA].1 <= sc[1][BA].0 + 1e-6);
        assert!(why.starts_with("layered: beats"), "{}", why);
        let _ = Arc::new(0);
    }

    #[test]
    fn unmatched_drums_never_overlap() {
        let pa = flat([true; NL], 64);
        let pb = flat([true; NL], 64);
        let (sc, _) = script(&pa, 16000.0, &pb, 0.0, 8.0, false);
        assert!(sc[0][DR].1 <= sc[1][DR].0);
    }
}

/// `--layer-test [pairs]`: renders real transitions between songs in the music folder
/// twice, with the layered script and with the old fixed curves, to
/// layer_test/<n>_layered.wav and <n>_old.wav, and prints the loudness through each.
pub fn render_test(lib: &[crate::tracks::Track], pairs: usize) {
    use crate::dj::{choose_mix, MixOpts};
    use crate::engine::{Mixer, Pending, Style};
    crate::sep::ensure_model();
    while matches!(crate::sep::model_state(), crate::sep::ModelState::Downloading(_)) {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let out = std::path::Path::new("layer_test");
    let _ = std::fs::create_dir_all(out);
    let mut ready = Vec::new();
    for t in lib.iter() {
        if ready.len() > pairs {
            break;
        }
        let Some(path) = &t.path else { continue };
        let pcm = t.audio();
        let prog = std::sync::atomic::AtomicU32::new(0);
        if let Ok(s) = crate::sep::separate_file(path, &pcm, &prog, &std::sync::atomic::AtomicBool::new(false)) {
            let bar = 4.0 * SR as f64 * 60.0 / t.a.bpm.max(40.0) as f64;
            let p = profile(&s, t.a.origin, bar, t.a.bars.len());
            ready.push((t, std::sync::Arc::new(s), p, pcm));
            eprintln!("ready: {}", t.title);
        }
    }
    let mut tot = [[0f32, 0.0, 0.0, 0.0]; 2];
    let mut rows: Vec<String> = Vec::new();
    let npairs = ready.len().saturating_sub(1);
    for (n, w) in ready.windows(2).enumerate() {
        let ((ta, sa, pa, pcm_a), (tb, sb, pb, pcm_b)) = (&w[0], &w[1]);
        let rate = ta.a.bpm as f64 / tb.a.bpm as f64;
        let matched = (rate.ln()).abs() < 0.16;
        let (style, mut beats) = if matched { (Style::Blend, 32u32) } else { (Style::Fade, 0) };
        let mut dur = if matched { beats as f32 * 60.0 / ta.a.bpm } else { 12.0 };
        let Some(c) = choose_mix(ta, tb, 0.0, 1.0, beats.max(16), false, MixOpts::default(), Some((pa, pb))) else { continue };
        if matched && c.beats != beats {
            beats = c.beats;
            dur = beats as f32 * 60.0 / ta.a.bpm;
        }
        let t_bars = if matched { beats as f32 / 4.0 } else { dur * ta.a.bpm / 240.0 };
        let (sc, desc) = script(pa, c.out_pos, pb, c.in_pos, t_bars, matched);
        println!("\n#{} {} -> {}\n   {}\n   {}", n + 1, ta.title, tb.title, c.why, desc);
        for (label, scr) in [("layered", Some(sc)), ("old", None)] {
            let mut m = Mixer::new();
            m.set_sr(SR as f32);
            let pre = 8.0 * SR as f64;
            for (d, (t, s, pcm, pos)) in [(ta, sa, pcm_a, c.out_pos - pre), (tb, sb, pcm_b, c.in_pos)].into_iter().enumerate() {
                m.decks[d].pcm = Some(pcm.clone());
                m.decks[d].stems = Some(s.clone());
                m.decks[d].track = Some(d);
                m.decks[d].bpm = t.a.bpm;
                m.decks[d].origin = t.a.origin;
                m.decks[d].norm = t.a.gain;
                m.decks[d].pos = pos.max(0.0);
            }
            m.decks[0].playing = true;
            m.pending = Some(Pending { deck_in: 1, trigger: c.out_pos, start_pos: c.in_pos, in_rate: if matched { rate } else { 1.0 }, dur_secs: dur, style, out_bpm_eff: ta.a.bpm, script: scr, loop_out: None });
            let secs = 8.0 + dur + 10.0;
            let mut buf = vec![0f32; (SR as f32 * secs) as usize * 2];
            m.render(&mut buf, 2);
            let mono: Vec<f32> = buf.chunks(2).map(|f| f[0]).collect();
            crate::sep::write_wav(&out.join(format!("{}_{}.wav", n + 1, label)), &mono, SR);
            // loudness in 0.5 s windows during the blend vs before it
            let win = SR as usize / 2;
            let rms: Vec<f32> = mono.chunks(win).map(|c| (c.iter().map(|x| x * x).sum::<f32>() / c.len() as f32).sqrt()).collect();
            let before: f32 = rms[2..14].iter().sum::<f32>() / 12.0;
            let blend = &rms[16..(16 + (dur * 2.0) as usize).min(rms.len())];
            let lo = blend.iter().cloned().fold(f32::MAX, f32::min);
            let hi = blend.iter().cloned().fold(0.0, f32::max);
            let ov = overlaps(pa, c.out_pos, pb, c.in_pos, t_bars, dur, style, scr.as_ref());
            let dip = 20.0 * (lo / before).log10();
            println!("   {:<8} loudness {:+.1} .. {:+.1} dB | overlap: vocals {:.1} s, bass {:.1} s, drums {:.1} s{}", label, dip, 20.0 * (hi / before).log10(), ov[0], ov[1], ov[2], if matched { "" } else { " (unmatched tempo)" });
            let idx = if label == "layered" { 0 } else { 1 };
            tot[idx][0] += ov[0];
            tot[idx][1] += ov[1];
            tot[idx][2] += if matched { 0.0 } else { ov[2] };
            tot[idx][3] = tot[idx][3].min(dip);
            rows.push(format!("| {} | {} → {} | {} | {:+.1} | {:.1} | {:.1} | {:.1} |", n + 1, ta.title, tb.title, label, dip, ov[0], ov[1], ov[2]));
            if std::env::var("VC_DEBUG").is_ok() {
                let curve: Vec<String> = blend.iter().map(|v| format!("{:.0}", 20.0 * (v / before).log10())).collect();
                println!("     dB per 0.5 s: {}", curve.join(" "));
                if let Some(s) = scr { println!("     out {:?}
     in  {:?}", s[0], s[1]); }
            }
        }
    }
    println!("\nSUMMARY over {} transitions", npairs);
    println!("  {:<8} vocal overlap {:>5.1} s | bass overlap {:>5.1} s | drum clash (unmatched) {:>5.1} s | worst dip {:+.1} dB", "layered", tot[0][0], tot[0][1], tot[0][2], tot[0][3]);
    println!("  {:<8} vocal overlap {:>5.1} s | bass overlap {:>5.1} s | drum clash (unmatched) {:>5.1} s | worst dip {:+.1} dB", "old", tot[1][0], tot[1][1], tot[1][2], tot[1][3]);
    let mut md = String::from("# Transition eval\n\n| # | Songs | Mode | Worst dip dB | Vocal overlap s | Bass overlap s | Drum overlap s |\n|---|---|---|---|---|---|---|\n");
    for r in rows {
        md.push_str(&r);
        md.push('\n');
    }
    let _ = std::fs::write(out.join("report.md"), md);
}

/// Seconds during a blend where both songs play the same kind of layer audibly:
/// (vocals, bass, drums). Uses the real fade curves and each song's layer activity.
pub fn overlaps(pa: &Profile, out_pos: f64, pb: &Profile, in_pos: f64, t_bars: f32, dur_secs: f32, style: crate::engine::Style, script: Option<&crate::engine::Script>) -> [f32; 3] {
    let steps = 96;
    let (i0, j0) = (pa.bar_at(out_pos), pb.bar_at(in_pos));
    let mut hits = [0usize; 3];
    for s in 0..steps {
        let x = (s as f32 + 0.5) / steps as f32;
        let (mut o, mut i) = crate::engine::trans_params(style, x);
        if let Some(sc) = script {
            crate::engine::apply_script(sc, x, &mut o, &mut i);
        }
        let ba = i0 + (x * t_bars) as isize;
        let bb = j0 + (x * t_bars) as isize;
        for (slot, k) in [V, BA, DR].into_iter().enumerate() {
            let a_on = pa.frac_on(k, ba, ba + 1) > 0.0 && o.gain * o.stem[k] > 0.3;
            let b_on = pb.frac_on(k, bb, bb + 1) > 0.0 && i.gain * i.stem[k] > 0.3;
            if a_on && b_on {
                hits[slot] += 1;
            }
        }
    }
    hits.map(|h| h as f32 / steps as f32 * dur_secs)
}

#[cfg(test)]
mod build_tests {
    use super::*;

    #[test]
    fn layers_enter_in_stages_and_leave_in_reverse() {
        let (sc, why) = script_build(16.0, 0.3);
        let i = &sc[1];
        let o = &sc[0];
        // next song: music, then melody, then drums and bass, then vocals
        assert!(i[MU].0 < i[ME].0 && i[ME].0 < i[BA].0 && i[BA].0 < i[V].0, "{}", why);
        assert!((i[BA].0 - i[DR].0).abs() < 1e-6, "drums and bass arrive together");
        // the music bed is alone for 5-8 s before the melody
        let t = 16.0;
        assert!(i[ME].0 * t >= 4.9 && i[ME].0 * t <= 8.1, "melody at {} s", i[ME].0 * t);
        // playing song: vocals first, music last
        assert!(o[V].1 <= o[DR].1 && o[DR].1 <= o[ME].1 && o[ME].1 <= o[MU].1, "{}", why);
        // never two basslines: the playing song's bass is gone when the next one's starts
        assert!(o[BA].1 <= i[BA].0 + 1e-6);
        for l in 0..NL {
            for s in 0..2 {
                assert!(sc[s][l].0 >= 0.0 && sc[s][l].1 <= 1.0 && sc[s][l].1 > sc[s][l].0);
            }
        }
    }

    #[test]
    fn short_blends_still_make_a_valid_script() {
        for secs in [4.0f32, 8.0, 12.0, 32.0] {
            let (sc, _) = script_build(secs, 0.2);
            for l in 0..NL {
                for s in 0..2 {
                    assert!(sc[s][l].1 > sc[s][l].0 && sc[s][l].1 <= 1.0);
                }
            }
        }
    }
}

#[cfg(test)]
mod vocal_tests {
    use super::*;

    fn singer(on_bars: std::ops::Range<usize>, bars: usize) -> Profile {
        let mut on = vec![[false; NL]; bars];
        for b in on_bars {
            on[b][V] = true;
        }
        Profile { origin: 0.0, bar: 1000.0, lv: vec![[0.5; NL]; bars], on, chroma: vec![[1.0; 12]; bars] }
    }

    #[test]
    fn vocal_run_end_finds_the_end_of_the_phrase() {
        let p = singer(0..3, 32);
        assert!((vocal_run_end(&p, 0.0, 8.0) - 3.0 / 8.0).abs() < 1e-6);
        assert_eq!(vocal_run_end(&singer(4..8, 32), 0.0, 4.0), 0.0); // nobody sings at the start
        assert_eq!(vocal_run_end(&singer(0..32, 32), 0.0, 8.0), 1.0); // sings throughout
    }

    #[test]
    fn the_singer_finishes_and_the_crossfade_is_slow() {
        let pa = singer(0..3, 64);
        let pb = singer(0..64, 64);
        let (sc, why) = script(&pa, 0.0, &pb, 0.0, 8.0, true);
        let (o, i) = (sc[0][V], sc[1][V]);
        // the fade of the old singer starts only after the phrase (3 of 8 bars) is complete
        assert!(o.0 >= 3.0 / 8.0 - 1e-4, "{} {:?}", why, o);
        // and both fades last at least 2 bars (0.25 of the blend)
        assert!(o.1 - o.0 >= 0.25 - 1e-4 && i.1 - i.0 >= 0.25 - 1e-4, "{:?} {:?}", o, i);
        assert!(i.1 <= 1.0 + 1e-6);
    }
}
