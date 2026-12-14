//! Per-song dynamics. Timing decisions use host monotonic milliseconds only.
use super::{Grid, Sample};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug)]
pub struct Motion {
    pub confidence: f32,
    pub scale: f32,
    pub speed: f32,
    pub stride: u8,
    pub next_ms: f32,
    pub mode: &'static str,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            confidence: 0.0,
            scale: 1.0,
            speed: 1.0,
            stride: 1,
            next_ms: -1.0,
            mode: "idle",
        }
    }
}

impl Motion {
    // Optional UDP extension. All offsets in the original 440-byte frame stay unchanged.
    pub fn append_to(self, packet: &mut Vec<u8>) {
        packet.extend_from_slice(b"NOD1");
        for v in [self.scale, self.speed, self.confidence, self.next_ms] {
            packet.extend_from_slice(&v.to_le_bytes());
        }
        packet.extend_from_slice(&[self.stride, 0, 0, 0]);
    }
}

#[derive(Default)]
pub(super) struct Dynamics {
    pub motion: Motion,
    pub manual: bool,
    pub no_prediction: bool,
    pub quality: f32,
    pub threshold_factor: f32,
    pub reference: f32,
    recent: VecDeque<Sample>,
    scratch: Vec<f32>,
    levels: VecDeque<Sample>,
    accents: VecDeque<Sample>,
    last_update: u64,
    last_sound: Option<u64>,
    last_hit: Option<u64>,
    last_period: f32,
    consistent: u8,
    pending_stride: u8,
    pending_since: u64,
    activity: f32,
    density: f32,
    confirmed_scale: f32,
    forecast_scale: f32,
}

fn prune(q: &mut VecDeque<Sample>, now: u64, span: u64) {
    while q.front().is_some_and(|p| now - p.at_ms > span) {
        q.pop_front();
    }
}

impl Dynamics {
    pub fn reset(&mut self) {
        *self = Self {
            manual: self.manual,
            no_prediction: self.no_prediction,
            ..Self::default()
        };
    }

    // One robust baseline per 120ms, independent of the display refresh rate.
    pub fn observe(&mut self, now: u64, energy: f32, mean: f32, peaks: &VecDeque<Sample>) {
        if energy > 0.0015 {
            self.last_sound = Some(now);
        }
        if self.recent.back().is_none_or(|s| now - s.at_ms >= 12) {
            self.recent.push_back(Sample { at_ms: now, energy });
        }
        if now - self.last_update < 120 {
            return;
        }
        self.last_update = now;
        prune(&mut self.recent, now, 1600);
        prune(&mut self.levels, now, 20000);
        self.scratch.clear();
        self.scratch.extend(self.recent.iter().map(|s| s.energy));
        self.scratch.sort_unstable_by(f32::total_cmp);
        let mid = self.scratch.len() / 2;
        let median = self.scratch[mid];
        let high = self.scratch[self.scratch.len() * 9 / 10];
        for x in &mut self.scratch {
            *x = (*x - median).abs();
        }
        self.scratch.sort_unstable_by(f32::total_cmp);
        let mad = self.scratch[mid];
        self.reference = mean.max(high * 0.55);
        if mean > 0.0015 {
            self.levels.push_back(Sample {
                at_ms: now,
                energy: mean,
            });
        }
        self.scratch.clear();
        self.scratch.extend(self.levels.iter().map(|s| s.energy));
        self.scratch.sort_unstable_by(f32::total_cmp);
        let normal = self
            .scratch
            .get(self.scratch.len() * 3 / 4)
            .copied()
            .unwrap_or(0.01);
        self.activity += 0.2 * ((mean / normal.max(0.003)).clamp(0.0, 1.5) - self.activity);
        self.density = peaks
            .iter()
            .rev()
            .take_while(|p| now - p.at_ms <= 2000)
            .count() as f32
            / 2.0;
        let noise = mad / mean.max(0.004);
        self.threshold_factor = (0.87 + 0.55 * noise + 0.045 * (self.density - 4.0).max(0.0)
            - 0.18 * self.quality)
            .clamp(0.72, 1.45);
    }

    pub fn update(&mut self, now: u64, grid: Option<Grid>, hit: bool, rise: f32, energy: f32) {
        let m = &mut self.motion;
        m.next_ms = -1.0;
        let sounding = self.last_sound.is_some_and(|t| now - t < 100);
        if self.manual || !sounding {
            *m = Motion {
                mode: if self.manual { "manual" } else { "idle" },
                ..Motion::default()
            };
            self.consistent = 0;
            self.last_hit = None;
            self.confirmed_scale = 0.0;
            return;
        }
        let period = grid.map_or(0.0, |g| g.period);
        if grid.is_none() || (period - self.last_period).abs() > period * 0.055 {
            self.consistent = 0;
            self.last_hit = None;
        }
        if grid.is_none() {
            self.quality = 0.0;
        }
        self.last_period = period;
        if hit {
            if let Some(last) = self.last_hit {
                let err = ((now - last) as f32 - period).abs();
                self.consistent = if err <= (period * 0.13).max(48.0) {
                    self.consistent.saturating_add(1).min(6)
                } else {
                    0
                };
            }
            self.last_hit = Some(now);
            prune(&mut self.accents, now, 8000);
            self.accents.push_back(Sample {
                at_ms: now,
                energy: rise,
            });
            self.scratch.clear();
            self.scratch.extend(self.accents.iter().map(|s| s.energy));
            self.scratch.sort_unstable_by(f32::total_cmp);
            let strong = self.scratch[self.scratch.len() * 4 / 5].max(0.004);
            let strength = (rise / strong).clamp(0.05, 1.4);
            let activity = self.activity.clamp(0.2, 1.25);
            let scale = |value: f32| {
                ((0.24 + 0.76 * value.sqrt())
                    * activity.sqrt()
                    * if grid.is_some() { 1.0 } else { 0.72 })
                .clamp(0.16, 1.35)
            };
            self.confirmed_scale = scale(strength);
            self.forecast_scale = self.confirmed_scale;
            // Match repeated accents at the same position in a two- or four-beat pattern.
            // Use the recent median if the pattern is too irregular to extrapolate.
            if self.consistent >= 3 {
                let n = self.accents.len();
                let mut forecast = self.scratch[n / 2];
                for lag in [2, 4] {
                    if n < lag + 2 {
                        continue;
                    }
                    let old = self.accents[n - 1 - lag];
                    let elapsed = (now - old.at_ms) as f32;
                    if (elapsed - period * lag as f32).abs() < period * 0.18
                        && (old.energy - rise).abs() < strong * 0.22
                        && (self.accents[n - 2].energy - self.accents[n - 2 - lag].energy).abs()
                            < strong * 0.22
                    {
                        forecast = self.accents[n - lag].energy;
                        break;
                    }
                }
                self.forecast_scale = scale((forecast / strong).clamp(0.05, 1.4));
            }
            m.speed = (0.83 + 0.12 * activity + 0.06 * strength).clamp(0.85, 1.1);
        }
        m.scale = self.confirmed_scale;
        if self
            .last_hit
            .is_some_and(|t| (now - t) as f32 > period * 1.18)
        {
            self.consistent = 0;
        }
        m.confidence = if grid.is_some() {
            (0.55 * self.quality + 0.45 * (self.consistent as f32 / 4.0).min(1.0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bpm = 60000.0 / period.max(1.0);
        let wanted = if grid.is_none() {
            1
        } else if bpm >= 175.0 && self.density >= 7.5 {
            4
        } else if bpm >= (if m.stride > 1 { 155.0 } else { 168.0 })
            || (bpm >= 132.0 && self.density >= 6.5)
        {
            2
        } else {
            1
        };
        if wanted != self.pending_stride {
            self.pending_since = now;
            self.pending_stride = wanted;
        }
        if grid.is_none() || now - self.pending_since >= 850 {
            m.stride = wanted;
        }
        m.mode = if grid.is_none() {
            "accent"
        } else {
            match m.stride {
                4 => "quarter",
                2 => "half",
                _ => "full",
            }
        };
        // Only the immediately following confirmed beat can be anticipated. Never free-run.
        if let (Some(g), Some(last)) = (grid, self.last_hit) {
            if !self.no_prediction
                && self.consistent >= 3
                && m.confidence >= 0.70
                && energy > (self.reference * 0.04).max(0.0015)
            {
                let delta = (last as i64 - g.anchor as i64) as f32;
                let correction = ((delta / period).round() * period - delta).clamp(-35.0, 35.0);
                let until = period + correction - (now - last) as f32;
                if until > 0.0 {
                    m.next_ms = until;
                    if until <= 150.0 {
                        m.scale = self.forecast_scale;
                    }
                }
            }
        }
    }
}
