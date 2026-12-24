//! Frame pacing: maps *real* capture-frame arrival times onto a constant-frame-rate grid.
//!
//! Why: a recorder that samples the screen on its own timer slowly drifts against the
//! monitor's refresh clock (59.94 vs 60 Hz, jitter...), which shows up as periodic
//! duplicated/skipped frames ("micro-stutter") even though nothing is overloaded.
//! Instead we let the frames Windows delivers drive the output:
//!
//!  * each arriving frame gets the nearest free slot of the CFR grid,
//!  * the grid phase is slowly *locked* to the arrivals (a tiny PLL), so drift is absorbed,
//!  * if nothing arrives (static screen) the previous frame is repeated on schedule,
//!  * frames that arrive faster than the output rate are dropped (never queued).
//!
//! All times are in 100 ns units since the start of the recording.

pub struct Pacer {
    interval: i64,
    origin: i64,
    last_slot: i64,
    started: bool,
    /// Consecutive frames accepted without a drop/repeat in between. The phase-lock is only
    /// trusted while arrivals map 1:1 onto slots; when we are decimating (capture rate >
    /// output rate) the residuals are biased and locking would speed the timeline up.
    clean: u32,
}

impl Pacer {
    pub fn new(interval: i64) -> Self {
        Pacer { interval: interval.max(1), origin: 0, last_slot: -1, started: false, clean: 0 }
    }

    #[inline]
    fn ts(&self, slot: i64) -> i64 {
        self.origin + slot * self.interval
    }

    #[inline]
    fn nearest_slot(&self, t: i64) -> i64 {
        (t - self.origin + self.interval / 2).div_euclid(self.interval)
    }

    /// A new frame arrived at time `t`. Returns the presentation timestamp to encode it
    /// with, or `None` if the frame should be dropped (output slot already taken).
    pub fn frame_arrived(&mut self, t: i64) -> Option<i64> {
        if !self.started {
            self.started = true;
            self.origin = t;
            self.last_slot = 0;
            return Some(t);
        }
        let slot = self.nearest_slot(t);
        if slot <= self.last_slot {
            self.clean = 0;
            return None;
        }
        // Phase-lock: nudge the grid 1/32 of the residual towards the real arrival time.
        if self.clean >= 8 {
            let resid = (t - self.origin) - slot * self.interval;
            self.origin += resid / 32;
        }
        self.clean = self.clean.saturating_add(1);
        self.last_slot = slot;
        Some(self.ts(slot))
    }

    /// When the next *repeat* of the previous frame is due if no new frame shows up.
    pub fn next_fill_deadline(&self) -> Option<i64> {
        if !self.started {
            None
        } else {
            Some(self.ts(self.last_slot + 1) + self.interval / 2)
        }
    }

    /// The fill deadline passed with no new frame: returns the timestamp for a repeat.
    pub fn idle_fill(&mut self, now: i64) -> Option<i64> {
        if !self.started {
            return None;
        }
        let mut slot = self.last_slot + 1;
        let cur = self.nearest_slot(now);
        if cur > slot + 2 {
            // We were stalled for a while: skip ahead instead of emitting a burst.
            slot = cur - 1;
        }
        self.last_slot = slot;
        self.clean = 0;
        Some(self.ts(slot))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const I60: i64 = 166_667;

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> i64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as i64) % 20_001 - 10_000 // +-1 ms in 100 ns units
        }
    }

    /// Runs the pacer like the real encode loop: whichever comes first, an arrival or the
    /// idle-fill deadline, is processed. Returns (timestamps, fills, drops).
    fn simulate(interval: i64, arrivals: &[i64], end: i64) -> (Vec<i64>, usize, usize) {
        let mut p = Pacer::new(interval);
        let mut out = Vec::new();
        let (mut fills, mut drops) = (0, 0);
        let mut i = 0;
        loop {
            let next_a = arrivals.get(i).copied();
            let dl = p.next_fill_deadline();
            match (next_a, dl) {
                (Some(a), Some(d)) if a <= d => {
                    i += 1;
                    match p.frame_arrived(a) {
                        Some(ts) => out.push(ts),
                        None => drops += 1,
                    }
                }
                (Some(a), None) => {
                    i += 1;
                    if let Some(ts) = p.frame_arrived(a) {
                        out.push(ts)
                    }
                }
                (_, Some(d)) if d <= end => {
                    if let Some(ts) = p.idle_fill(d) {
                        out.push(ts);
                        fills += 1;
                    }
                }
                _ => break,
            }
        }
        (out, fills, drops)
    }

    fn strictly_increasing(v: &[i64]) -> bool {
        v.windows(2).all(|w| w[1] > w[0])
    }

    #[test]
    fn steady_60fps_has_no_repeats_or_drops() {
        let arr: Vec<i64> = (0..600).map(|k| 1_000_000 + k * I60).collect();
        let (out, fills, drops) = simulate(I60, &arr, 1_000_000 + 600 * I60);
        assert_eq!(fills, 0);
        assert_eq!(drops, 0);
        assert_eq!(out.len(), 600);
        assert!(strictly_increasing(&out));
        assert!(out.windows(2).all(|w| (w[1] - w[0] - I60).abs() <= I60 / 32 + 1));
    }

    #[test]
    fn drifting_jittery_display_clock_causes_no_repeats_or_drops() {
        // display really runs at 59.94 Hz and arrivals jitter by +-1 ms, for 10 minutes
        let period = 166_833i64;
        let mut rng = Lcg(42);
        let n = 36_000;
        let arr: Vec<i64> = (0..n).map(|k| 5_000_000 + k * period + rng.next()).collect();
        let (out, fills, drops) = simulate(I60, &arr, *arr.last().unwrap());
        assert_eq!(drops, 0, "dropped real frames");
        assert_eq!(fills, 0, "repeated frames although every frame arrived");
        assert_eq!(out.len(), n as usize);
        assert!(strictly_increasing(&out));
    }

    #[test]
    fn static_screen_is_filled_on_schedule_and_resumes_cleanly() {
        let mut arr = vec![1_000_000i64];
        // 2 s of nothing, then the display starts updating again
        let resume = 1_000_000 + 20_000_000 + 55_555;
        arr.extend((0..120).map(|k| resume + k * I60));
        let (out, fills, _drops) = simulate(I60, &arr, resume + 120 * I60);
        assert!((118..=123).contains(&fills), "fills = {fills}");
        assert!(strictly_increasing(&out));
        let max_gap = out.windows(2).map(|w| w[1] - w[0]).max().unwrap();
        assert!(max_gap <= 2 * I60, "gap {max_gap}");
    }

    #[test]
    fn capture_faster_than_output_is_decimated_not_queued() {
        // 180 Hz capture, 60 fps output
        let arr: Vec<i64> = (0..1800).map(|k| 1_000_000 + k * (I60 / 3)).collect();
        let (out, fills, drops) = simulate(I60, &arr, *arr.last().unwrap());
        assert_eq!(fills, 0);
        assert!(drops > 1000);
        assert!(strictly_increasing(&out));
        assert!((595..=605).contains(&out.len()), "len {}", out.len());
        // the timeline must advance in real time (no speed-up/slow-down vs. the audio clock)
        let span = out.last().unwrap() - out.first().unwrap();
        let real = arr.last().unwrap() - arr.first().unwrap();
        assert!((span - real).abs() < real / 500, "span {span} vs real {real}");
    }

    #[test]
    fn long_stall_does_not_emit_a_burst() {
        let mut p = Pacer::new(I60);
        assert!(p.frame_arrived(1_000_000).is_some());
        // thread was blocked for 3 seconds
        let ts = p.idle_fill(1_000_000 + 30_000_000).unwrap();
        let ts2 = p.idle_fill(1_000_000 + 30_000_000).unwrap();
        assert!(ts2 > ts);
        assert!(ts > 1_000_000 + 25_000_000);
    }
}
