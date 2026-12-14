//! 先定位低频和响度的瞬态，再从最近几秒的重音中拟合主拍周期与相位。
//! 节拍网格仅用于筛选，静音、持续音或缺拍时不凭空补拍。

use std::collections::VecDeque;
#[path = "nod.rs"]
mod nod;
pub use nod::Motion;

const HISTORY_MS: u64 = 1200;
const RHYTHM_MS: u64 = 6000;
/// 覆盖 15 fps 的一次推流间隔，且在下一拍之前留出低电平。
const PULSE_MS: u64 = 85;

pub fn rhythm_energy(rms: f32, bass: f32, low_mid: f32) -> f32 {
    let low = (0.72 * bass + 0.28 * low_mid).clamp(0.0, 1.0);
    rms.clamp(0.0, 1.0) * (0.45 + 3.0 * low * low)
}

/// 单帧的检测结果。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BeatInfo {
    /// 本帧是否命中节拍（0 或 1）。
    pub beat: f32,
    /// 估计出的 BPM；样本不足时为 0。
    pub bpm: f32,
    /// 本帧的动态阈值，调试用。
    pub threshold: f32,
    /// 本帧参与比较的能量值。
    pub energy: f32,
}

/// 内部保存的一条能量样本（带时间戳，便于按时间裁剪历史）。
#[derive(Clone, Copy)]
struct Sample {
    at_ms: u64,
    energy: f32,
}

#[derive(Clone, Copy)]
struct Grid {
    anchor: u64,
    period: f32,
}

impl Grid {
    fn distance(self, now: u64) -> f32 {
        let delta = now.abs_diff(self.anchor) as f32;
        (delta - (delta / self.period).round() * self.period).abs()
    }
}

// 随机起伏也可能碰巧凑成几个等距峰。对比整个上升包络和延迟一拍、
// 两拍的副本，用实际时间找最近样本，避免采集帧率漂移影响相关性。
fn correlation(samples: &VecDeque<Sample>, delay: f32) -> f32 {
    let mut j = 0;
    let (mut n, mut x, mut y, mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for (i, a) in samples.iter().enumerate() {
        let distance = |k: usize| ((a.at_ms - samples[k].at_ms) as f32 - delay).abs();
        while j + 1 < i && distance(j + 1) <= distance(j) {
            j += 1;
        }
        if distance(j) > 45.0 {
            continue;
        }
        let (u, v) = (a.energy, samples[j].energy);
        n += 1.0;
        x += u;
        y += v;
        xx += u * u;
        yy += v * v;
        xy += u * v;
    }
    let variance = (n * xx - x * x).max(0.0) * (n * yy - y * y).max(0.0);
    if variance <= 1e-10 {
        0.0
    } else {
        (n * xy - x * y) / variance.sqrt()
    }
}

// 一个拍位只取最强的瞬态。用预期拍数的平方根归一化，避免偏好
// 只覆盖一半重音的慢速网格，或把弱的半拍全部计入双倍速度。
fn fit_grid(
    peaks: &VecDeque<Sample>,
    now: u64,
    previous: Option<Grid>,
    frame_ms: f32,
) -> Option<Grid> {
    if peaks.len() < 4 {
        return None;
    }
    let span = (now - peaks.front()?.at_ms) as f32;
    let mut best = None;
    let mut best_score = 0.0;
    for bpm in 60..=200 {
        let period = 60000.0 / bpm as f32;
        let tolerance = (period * 0.12).clamp(42.0, 72.0).max(1.45 * frame_ms);
        for anchor in peaks.iter().rev().take_while(|p| now - p.at_ms <= 2000) {
            let grid = Grid {
                anchor: anchor.at_ms,
                period,
            };
            // 相对锚点最多向前 6s、向后 2s，最快 300ms 一拍。
            let mut slots = [0.0f32; 28];
            for peak in peaks {
                let delta = (anchor.at_ms as i64 - peak.at_ms as i64) as f32;
                let n = (delta / period).round();
                let err = (delta - n * period).abs() / tolerance;
                if err < 1.0 {
                    let slot = &mut slots[(n + 7.0) as usize];
                    *slot = slot.max(peak.energy * (1.0 - err * err));
                }
            }
            let count = slots.iter().filter(|&&v| v > 0.0).count();
            let expected = 1.0 + span / period;
            if count < 4 || (count as f32) < expected * 0.53 {
                continue;
            }
            let mut score = slots.iter().sum::<f32>() / expected.sqrt();
            // 倍速歧义时偏向自然的点头速度。稳定节奏允许小幅漂移。
            if bpm > 160 {
                score *= 0.86;
            }
            if let Some(old) = previous {
                if (old.period - period).abs() < period * 0.035
                    && old.distance(grid.anchor) < tolerance
                {
                    score *= 1.13;
                }
            }
            if score > best_score {
                best_score = score;
                best = Some(grid);
            }
        }
    }
    best
}

pub struct BeatDetector {
    dynamics: nod::Dynamics,
    sensitivity: f32,
    history: VecDeque<Sample>,
    peaks: VecDeque<Sample>,
    envelope: VecDeque<Sample>,
    grid: Option<Grid>,
    challenger: Option<Grid>,
    last_fit: u64,
    last_beat_ms: Option<u64>,
    last_input_ms: u64,
}

impl Default for BeatDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl BeatDetector {
    pub fn new() -> Self {
        Self {
            sensitivity: 1.0,
            dynamics: nod::Dynamics::default(),
            history: VecDeque::with_capacity(256),
            peaks: VecDeque::with_capacity(64),
            envelope: VecDeque::with_capacity(384),
            grid: None,
            challenger: None,
            last_fit: 0,
            last_beat_ms: None,
            last_input_ms: 0,
        }
    }

    pub fn set_motion(&mut self, adaptive: bool, prediction: bool) {
        if self.dynamics.manual == adaptive {
            self.dynamics.reset();
        }
        self.dynamics.manual = !adaptive;
        self.dynamics.no_prediction = !prediction;
    }

    pub fn motion(&self) -> Motion {
        self.dynamics.motion
    }

    pub fn set_sensitivity(&mut self, value: f32) {
        self.sensitivity = if value.is_finite() {
            value.clamp(0.5, 2.0)
        } else {
            1.0
        };
    }

    pub fn pulse_active(&self, at_ms: u64) -> bool {
        self.last_beat_ms
            .is_some_and(|last| at_ms.saturating_sub(last) < PULSE_MS)
    }

    /// 清空历史（切换采集源 / 重新起流时调用，避免拿旧能量当基线）。
    pub fn reset(&mut self) {
        self.dynamics.reset();
        self.history.clear();
        self.peaks.clear();
        self.envelope.clear();
        self.grid = None;
        self.challenger = None;
        self.last_fit = 0;
        self.last_beat_ms = None;
        self.last_input_ms = 0;
    }

    /// 喂一帧低频能量。
    ///
    /// * `energy` —— 由 rhythm_energy 计算的低频加权响度；
    /// * `at_ms` —— 宿主单调时钟毫秒。
    pub fn process(&mut self, energy: f32, at_ms: u64) -> BeatInfo {
        let energy = if energy.is_finite() {
            energy.max(0.0)
        } else {
            0.0
        };
        if at_ms < self.last_input_ms || at_ms - self.last_input_ms > 400 {
            self.reset();
        }
        self.last_input_ms = at_ms;

        // 按时间裁掉过老的样本
        while let Some(front) = self.history.front() {
            if at_ms - front.at_ms > HISTORY_MS {
                self.history.pop_front();
            } else {
                break;
            }
        }

        let ready = self.history.front().is_some_and(|s| at_ms - s.at_ms >= 180);
        let frame_ms = self.history.front().map_or(0.0, |s| {
            ((at_ms - s.at_ms) as f32 / self.history.len() as f32).min(67.0)
        });
        let mean =
            self.history.iter().map(|s| s.energy).sum::<f32>() / self.history.len().max(1) as f32;
        // 最近约 50ms 的上升量。采集帧率较低时至少保留上一帧。
        let mut floor = energy;
        for s in self.history.iter().rev() {
            floor = floor.min(s.energy);
            if at_ms - s.at_ms >= 48 {
                break;
            }
        }
        let rise = energy - floor;
        self.dynamics.observe(at_ms, energy, mean, &self.peaks);
        let adaptive =
            !self.dynamics.manual && at_ms - self.history.front().map_or(at_ms, |s| s.at_ms) >= 500;
        let scale = mean.max(if adaptive { 0.006 } else { 0.025 });
        let novelty = rise / scale;
        self.envelope.push_back(Sample {
            at_ms,
            energy: rise,
        });
        while self.envelope.len() > 1600
            || self
                .envelope
                .front()
                .is_some_and(|p| at_ms - p.at_ms > RHYTHM_MS)
        {
            self.envelope.pop_front();
        }
        let rising = self.history.back().is_some_and(|s| energy > s.energy);
        while self
            .peaks
            .front()
            .is_some_and(|p| at_ms - p.at_ms > RHYTHM_MS)
        {
            self.peaks.pop_front();
        }
        if self.peaks.back().is_some_and(|p| at_ms - p.at_ms > 1500) {
            self.peaks.clear();
            self.grid = None;
            self.challenger = None;
        }
        // 节奏估计使用独立的候选集，调灵敏度不会改变歌曲速度。
        if ready && rising && novelty > 0.32 && energy > mean * 0.8 {
            let peak = Sample {
                at_ms,
                // 压低弱分拍在周期拟合中的权重，限制单个爆音的影响。
                energy: novelty.min(3.0).powf(1.5),
            };
            match self.peaks.back_mut() {
                Some(last) if at_ms - last.at_ms < 100 => {
                    if peak.energy > last.energy {
                        *last = peak;
                    }
                }
                _ => self.peaks.push_back(peak),
            }
            if at_ms - self.last_fit >= 180 {
                let next = fit_grid(&self.peaks, at_ms, self.grid, frame_ms).filter(|g| {
                    let one = correlation(&self.envelope, g.period);
                    let two = correlation(&self.envelope, 2.0 * g.period);
                    self.dynamics.quality =
                        ((one.max(two) + 0.25 * one.min(two)) / 0.53).clamp(0.0, 1.0);
                    // 一拍只有几帧时，时间取整会把相邻重音错开整帧。
                    // 检查三拍后的重复，防止把 180 BPM 误判成 60 BPM。
                    (one.max(two) > 0.20 && one + two > 0.26)
                        || (frame_ms > 45.0 && correlation(&self.envelope, 3.0 * g.period) > 0.45)
                });
                // 跨速度或换重拍要连续两次拟合一致，单个切分音不改变相位。
                let similar = |a: Grid, b: Grid| {
                    (a.period - b.period).abs() < b.period * 0.045
                        && a.distance(b.anchor) < b.period * 0.18
                };
                match (self.grid, next) {
                    (Some(old), Some(new))
                        if !similar(old, new)
                            && !self.challenger.is_some_and(|c| similar(c, new)) =>
                    {
                        self.challenger = Some(new)
                    }
                    _ => {
                        self.grid = next;
                        self.challenger = None;
                    }
                }
                self.last_fit = at_ms;
            }
        }
        let (aligned, gap, ratio) = match self.grid {
            Some(g) => (
                g.distance(at_ms) <= (g.period * 0.10).clamp(42.0, 64.0).max(1.2 * frame_ms),
                g.period * 0.72,
                0.29,
            ),
            // 没有稳定周期时只响应明显的孤立重音，避免跟着人声颤动。
            None => (true, 320.0, if self.peaks.len() >= 6 { 1.55 } else { 0.52 }),
        };
        let (factor, absolute) = if adaptive {
            (
                self.dynamics.threshold_factor,
                (self.dynamics.reference * 0.40).clamp(0.004, 0.018),
            )
        } else {
            (1.0, 0.018)
        };
        let threshold =
            (floor + scale * ratio * factor / self.sensitivity).max(absolute / self.sensitivity);
        let gap_ok = self.last_beat_ms.is_none_or(|t| (at_ms - t) as f32 >= gap);
        let hit =
            ready && rising && aligned && gap_ok && energy > threshold && energy > mean * 0.75;
        if hit {
            self.last_beat_ms = Some(at_ms);
        }
        self.dynamics.update(at_ms, self.grid, hit, rise, energy);

        self.history.push_back(Sample { at_ms, energy });
        while self.history.len() > 512 {
            self.history.pop_front();
        }

        BeatInfo {
            beat: if hit { 1.0 } else { 0.0 },
            bpm: self.bpm(),
            threshold,
            energy,
        }
    }

    /// 尚未建立稳定的主拍时返回 0。
    pub fn bpm(&self) -> f32 {
        self.grid.map_or(0.0, |g| (60000.0 / g.period).round())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forecast_preserves_alternating_accents_and_expires_on_missing_beat() {
        let mut d = BeatDetector::new();
        let mut scales = Vec::new();
        for t in (0..10000).step_by(10) {
            let energy = if t % 500 >= 60 {
                0.018
            } else if t % 1000 == t % 500 {
                0.19
            } else {
                0.09
            };
            d.process(energy, t);
            if t >= 6000 && t % 500 == 430 {
                let m = d.motion();
                assert_eq!(m.mode, "full");
                assert!((m.next_ms - 70.0).abs() < 10.0 && m.confidence >= 0.7);
                scales.push(m.scale);
            }
        }
        assert!(scales.chunks_exact(2).all(|s| s[1] > s[0] + 0.12));
        for t in (10000..11500).step_by(10) {
            assert_eq!(d.process(0.018, t).beat, 0.0);
            assert!(d.motion().next_ms <= 0.0);
        }
        for t in (11500..12000).step_by(10) {
            d.process(0.0, t);
        }
        assert_eq!(d.motion().mode, "idle");
    }

    #[test]
    fn motion_switches_survive_restart_and_keep_legacy_frames_neutral() {
        let mut d = BeatDetector::new();
        d.set_motion(true, false);
        d.reset();
        for t in (0..9000).step_by(10) {
            d.process(if t % 300 < 50 { 0.18 } else { 0.02 }, t);
            assert!(d.motion().next_ms < 0.0);
        }
        let m = d.motion();
        assert_eq!(m.stride, 2);
        let mut packet = vec![0x51; 440];
        m.append_to(&mut packet);
        assert_eq!(packet.len(), 464);
        assert!(packet[..440].iter().all(|&v| v == 0x51));
        assert_eq!(&packet[440..444], b"NOD1");
        assert_eq!(packet[460], 2);
        d.set_motion(false, true);
        d.reset();
        d.process(0.09, 0);
        assert_eq!(d.motion().mode, "manual");
        assert_eq!(d.motion().scale, 1.0);
        assert!(d.motion().next_ms < 0.0);
    }

    #[test]
    fn adaptive_floor_picks_up_quiet_repeating_kicks_without_triggering_silence() {
        let mut d = BeatDetector::new();
        let mut count = 0;
        for t in (0..9000).step_by(10) {
            let info = d.process(if t % 500 < 50 { 0.012 } else { 0.002 }, t);
            if t >= 4000 && info.beat > 0.0 {
                count += 1;
            }
        }
        assert_eq!(count, 10);
        for t in (9000..11500).step_by(10) {
            assert_eq!(d.process(0.0, t).beat, 0.0);
            assert!(d.motion().next_ms < 0.0);
        }
    }

    #[test]
    fn tracks_period_across_frame_rates_and_rejects_weak_subdivisions() {
        for fps in [15, 30, 60, 144, 240] {
            for bpm in [72, 90, 100, 120, 138, 160, 180, 200] {
                let mut d = BeatDetector::new();
                let mut hits = 0;
                let mut locked = 0;
                let mut wrong = 0;
                for i in 0..fps * 14 {
                    let t = i * 1000 / fps;
                    let phase = (t * bpm) % 60000;
                    let energy = if phase < 72 * bpm {
                        0.18
                    } else if (30000..30000 + 72 * bpm).contains(&phase) {
                        0.056
                    } else {
                        0.025
                    };
                    let info = d.process(energy, t);
                    if t >= 7000 {
                        if (info.bpm - bpm as f32).abs() <= 3.0 {
                            locked += 1;
                        }
                        if info.beat > 0.0 {
                            hits += 1;
                            if phase >= 72 * bpm {
                                wrong += 1;
                            }
                        }
                    }
                }
                assert!(
                    locked >= fps * 6 && hits >= 6 * bpm / 60 && wrong == 0,
                    "{fps}fps {bpm}bpm: locked={locked}, hits={hits}, offbeat={wrong}, final={}",
                    d.bpm()
                );
            }
        }
    }

    #[test]
    fn tempo_change_relocks_and_silence_does_not_invent_beats() {
        let mut d = BeatDetector::new();
        for t in (0..18000).step_by(10) {
            let interval = if t < 9000 { 600 } else { 400 };
            let energy = if t % interval < 50 { 0.2 } else { 0.02 };
            d.process(energy, t);
            if t == 8000 {
                assert_eq!(d.bpm(), 100.0);
            }
        }
        assert_eq!(d.bpm(), 150.0);
        for t in (18000..21000).step_by(10) {
            assert_eq!(d.process(0.0, t).beat, 0.0);
        }
        assert_eq!(d.bpm(), 0.0);
    }

    #[test]
    fn random_amplitude_does_not_establish_a_persistent_tempo() {
        let mut d = BeatDetector::new();
        let mut seed = 42u32;
        let mut locked = 0;
        for i in 0..1200 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let energy = 0.02 + (seed as f32 / u32::MAX as f32) * 0.1;
            if d.process(energy, i * 17).bpm > 0.0 && i > 350 {
                locked += 1;
            }
        }
        assert!(locked < 85, "{locked} false locks");
    }

    #[test]
    fn sensitivity_and_wire_pulse_are_independent_of_frame_hits() {
        for (sensitivity, hit) in [(0.5, false), (1.0, false), (2.0, true), (f32::NAN, false)] {
            let mut d = BeatDetector::new();
            d.set_sensitivity(sensitivity);
            for i in 0..20 {
                d.process(0.1, i * 16);
            }
            assert_eq!(d.process(0.14, 320).beat > 0.0, hit);
            assert_eq!(d.process(0.1, 336).beat, 0.0);
            assert_eq!(d.pulse_active(387), hit);
            assert!(!d.pulse_active(405));
            d.reset();
            assert!(!d.pulse_active(406));
        }
    }

    /// 以 60fps 喂一个「安静 → 鼓点 → 安静」的序列，应当只在鼓点那一帧命中。
    #[test]
    fn sustained_bass_must_drop_before_another_hit() {
        let mut detector = BeatDetector::new();
        let mut hits = Vec::new();
        for i in 0..100 {
            let energy = if (20..60).contains(&i) || i >= 80 {
                0.7
            } else {
                0.05
            };
            if detector.process(energy, i * 16).beat > 0.0 {
                hits.push(i);
            }
        }
        assert_eq!(hits, [20, 80]);
    }

    #[test]
    fn a_loud_transient_after_a_quiet_baseline_is_a_beat() {
        let mut detector = BeatDetector::new();
        let mut hits = Vec::new();
        let mut at = 0u64;
        for frame in 0..120u64 {
            // 每 500ms（30 帧）来一次强瞬态，其余帧只有底噪
            let energy = if frame % 30 == 29 { 0.7 } else { 0.05 };
            let info = detector.process(energy, at);
            if info.beat > 0.0 {
                hits.push(at);
            }
            at += 16;
        }
        assert!(
            (3..=4).contains(&hits.len()),
            "expected ~4 beats, got {hits:?}"
        );
        // 120 BPM（500ms 一次）应当能被估出来
        let bpm = detector.bpm();
        assert!((110.0..=130.0).contains(&bpm), "bpm = {bpm}");
    }

    #[test]
    fn a_steady_tone_produces_no_beats() {
        let mut detector = BeatDetector::new();
        let mut hits = 0;
        let mut at = 0u64;
        for _ in 0..180 {
            if detector.process(0.3, at).beat > 0.0 {
                hits += 1;
            }
            at += 16;
        }
        // 恒定能量没有瞬态，最多允许开头阈值尚未稳定时的一次误判
        assert!(hits <= 1, "steady tone produced {hits} beats");
    }

    #[test]
    fn reset_clears_history() {
        let mut detector = BeatDetector::new();
        detector.process(0.5, 0);
        detector.process(0.5, 16);
        detector.reset();
        assert_eq!(detector.bpm(), 0.0);
        assert!(detector.history.is_empty());
    }

    #[test]
    fn a_long_gap_does_not_fake_a_beat() {
        let mut detector = BeatDetector::new();
        let mut at = 0u64;
        for frame in 0..90u64 {
            let energy = if frame % 30 == 29 { 0.7 } else { 0.05 };
            detector.process(energy, at);
            at += 16;
        }

        // 数据中断 2 秒后重新接上：第一帧不该被当成鼓点
        at += 2000;
        assert_eq!(
            detector.process(0.9, at).beat,
            0.0,
            "长时间中断后的第一帧不是节拍"
        );

        // 中断会把能量历史清空，检测器要重新攒够基线（至少 12 帧）才会再报节拍 ——
        // 这正是我们要的行为：宁可有 200ms 不响应，也别在接上的瞬间乱打一下
        let mut resumed = at + 16;
        for _ in 0..20 {
            detector.process(0.05, resumed);
            resumed += 16;
        }
        assert!(
            detector.process(0.9, resumed).beat > 0.0,
            "基线重建后应当能重新报节拍"
        );
    }
}
