//! How much of a desktop's picture is on its way to an app at once.
//!
//! An app that asks for it (`"flow": true`, see link.rs's `desktop`) says
//! each time it has shown a picture. From that this knows how many are still
//! on their way and how fast they get there, and holds the next one back
//! until the network is about ready for it. Without it a slow network only
//! shows as writes that block, once megabytes are queued, and all of those
//! are pictures from a while ago.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// A picture this big says something about how fast the network is; a smaller
/// one's time is mostly the way there and back.
const TELLS: usize = 32 * 1024;
/// The next picture is taken when what's on its way has about as long to go
/// as taking one and compressing it needs: this long, until it's known, and
/// never longer than that.
const LEAD: Duration = Duration::from_millis(30);
const LONGEST_LEAD: Duration = Duration::from_millis(80);
/// What may be on its way beyond a round trip's worth, once there are two.
const SLACK: Duration = Duration::from_millis(60);
/// Never more pictures than this on their way, however small.
const MOST: usize = 12;
/// A big picture taking longer than this is worth making smaller, and one
/// taking less than that can be better.
const SLOW: Duration = Duration::from_millis(90);
const QUICK: Duration = Duration::from_millis(45);
/// The lowest quality it goes down to: text can still be read. (What's still
/// is sent again sharp.)
const LOWEST: u8 = 45;

struct Sent {
    n: u64,
    bytes: usize,
    at: Instant,
}

pub struct Pace {
    /// The app says what it has shown; otherwise nothing is held back.
    on: bool,
    sent: VecDeque<Sent>,
    count: u64,
    /// When the app was told the stream began, which it answers (it has shown
    /// none yet) at once.
    began: Option<Instant>,
    /// The quickest way there and back: that answer's, or a small picture's.
    /// Not known from big pictures alone, whose size takes time of its own.
    round_trip: Option<Duration>,
    /// Bytes a second, from the big pictures.
    rate: Option<f64>,
    answered_at: Option<Instant>,
    /// When the picture being compressed was taken, and how long that takes.
    taken: Option<Instant>,
    lead: Duration,
    quality: u8,
    best: u8,
}

impl Pace {
    /// A stream that began (its HELLO went out) at `now`.
    pub fn new(on: bool, quality: u8, now: Instant) -> Pace {
        Pace { on, began: on.then_some(now), sent: VecDeque::new(), count: 0, round_trip: None, rate: None, answered_at: None, taken: None, lead: LEAD, quality, best: quality }
    }

    /// The JPEG quality for the next picture.
    pub fn quality(&self) -> u8 {
        self.quality
    }

    /// How many bytes of what can wait (the sharp pictures) to send at once,
    /// so that something new doesn't wait long behind them. None: any.
    pub fn portion(&self) -> Option<usize> {
        self.on.then(|| self.rate.map_or(256 * 1024, |r| (r * 0.04) as usize).max(TELLS))
    }

    /// A picture is taken now, to be compressed and sent.
    pub fn taking(&mut self, now: Instant) {
        self.taken = Some(now);
    }

    /// A picture goes out now.
    pub fn sending(&mut self, bytes: usize, now: Instant) {
        self.count += 1;
        if let Some(taken) = self.taken.take().filter(|_| bytes >= TELLS) {
            let took = now.saturating_duration_since(taken).min(LONGEST_LEAD);
            self.lead = (self.lead * 3 + took) / 4;
        }
        if self.on {
            self.sent.push_back(Sent { n: self.count, bytes, at: now });
        }
    }

    /// The app has shown the first `n` pictures.
    pub fn shown(&mut self, n: u64, now: Instant) {
        if let Some(began) = self.began.take()
            && n == 0
        {
            self.round_trip = Some(now.saturating_duration_since(began));
        }
        while self.sent.front().is_some_and(|s| s.n <= n) {
            let Some(s) = self.sent.pop_front() else { break };
            let took = now.saturating_duration_since(s.at);
            if s.bytes < TELLS || self.round_trip.is_some() {
                self.round_trip = Some(self.round_trip.map_or(took, |t| t.min(took)));
            }
            if s.bytes >= TELLS {
                let trip = self.round_trip.unwrap_or_default();
                // Its own time: from when it could have been there with nothing
                // to carry, or from when the one before it was done.
                let begun = self.answered_at.map_or(s.at + trip, |a| a.max(s.at + trip));
                let own = now.saturating_duration_since(begun).max(took / 3).max(Duration::from_micros(500));
                // (Several answered at once: the later ones have no time of
                // their own to go by.)
                if self.answered_at != Some(now) {
                    let rate = s.bytes as f64 / own.as_secs_f64();
                    self.rate = Some(self.rate.map_or(rate, |r| r * 0.7 + rate * 0.3));
                    if own > SLOW {
                        self.quality = self.quality.saturating_sub(6).max(LOWEST.min(self.best));
                    } else if own < QUICK {
                        self.quality = (self.quality + 3).min(self.best);
                    }
                }
            }
            self.answered_at = Some(now);
        }
    }

    /// When the next picture can be taken: now, in a moment, or (None) once
    /// the app has said it showed another.
    pub fn next(&self, now: Instant) -> Option<Instant> {
        let Some(first) = self.sent.front() else { return Some(now) };
        let bytes: usize = self.sent.iter().map(|s| s.bytes).sum();
        let Some(rate) = self.rate else {
            return (self.sent.len() < 2 || (bytes < TELLS && self.sent.len() < MOST)).then_some(now);
        };
        let trip = self.round_trip.unwrap_or_default();
        if self.sent.len() >= MOST || (self.sent.len() >= 2 && bytes as f64 > rate * (trip + SLACK).as_secs_f64() + TELLS as f64) {
            return None;
        }
        // The first of them has been going since it was sent, or since the
        // one before it was through.
        let since = self.answered_at.map_or(first.at, |a| a.checked_sub(trip).map_or(first.at, |a| a.max(first.at)));
        let through = since + Duration::from_secs_f64((bytes as f64 / rate).min(60.));
        Some(through.checked_sub(self.lead).map_or(now, |t| t.max(now)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// A network that carries `rate` bytes a second, one picture after
    /// another, `trip` there and back, and the pictures sent over it for
    /// `secs`, each `bytes(quality)`, at most 30 a second. Returns how many
    /// got there, and the oldest a picture was when it was shown.
    fn run(pace: &mut Pace, start: Instant, rate: f64, trip: Duration, secs: u64, bytes: impl Fn(u8) -> usize) -> (usize, Duration) {
        let (mut now, mut free, mut next) = (start, start, start);
        let mut flying: VecDeque<(u64, Instant, Instant)> = VecDeque::new();
        let (mut n, mut shown, mut oldest) = (pace.count, 0, Duration::ZERO);
        let end = start + Duration::from_secs(secs);
        while now < end || !flying.is_empty() {
            while flying.front().is_some_and(|f| f.2 <= now) {
                let (n, at, _) = flying.pop_front().unwrap();
                pace.shown(n, now);
                shown += 1;
                oldest = oldest.max(now - at);
            }
            if now >= next && now < end && pace.next(now).is_some_and(|t| t <= now) {
                let size = bytes(pace.quality());
                free = free.max(now) + Duration::from_secs_f64(size as f64 / rate);
                n += 1;
                flying.push_back((n, now, free + trip));
                pace.sending(size, now);
                next = now + 33 * MS;
            }
            now += MS;
        }
        (shown, oldest)
    }

    #[test]
    fn without_answers_nothing_waits() {
        let now = Instant::now();
        let mut p = Pace::new(false, 78, Instant::now());
        for _ in 0..100 {
            p.sending(1 << 20, now);
            assert_eq!(p.next(now), Some(now));
        }
        assert_eq!((p.quality(), p.portion()), (78, None));
    }

    #[test]
    fn a_quick_network_runs_at_full_speed() {
        let (n, oldest) = run(&mut Pace::new(true, 78, Instant::now()), Instant::now(), 100e6, 4 * MS, 10, |_| 300_000);
        assert!(n >= 290, "{n} pictures in 10 s");
        assert!(oldest < 15 * MS, "{oldest:?}");
    }

    #[test]
    fn small_changes_far_away_dont_wait_for_each_other() {
        // 150 ms there and back, a picture every 33 ms: several at once.
        let (n, _) = run(&mut Pace::new(true, 78, Instant::now()), Instant::now(), 5e6, 150 * MS, 10, |_| 5_000);
        assert!(n >= 280, "{n} pictures in 10 s");
    }

    #[test]
    fn a_slow_network_isnt_filled_with_old_pictures() {
        // A whole 5K screen changing (0.7 MB) at 11 MB/s: 64 ms each, so at
        // best 156 in 10 s. All it can carry, and none much later than it has
        // to be, whether or not the app answered the stream's beginning. (An
        // answer that was held up lets one more on its way, until a small
        // picture tells better.)
        for (answered, most) in [(None, 200), (Some(20 * MS), 200), (Some(500 * MS), 300)] {
            let start = Instant::now();
            let mut p = Pace::new(true, 78, start);
            if let Some(after) = answered {
                p.shown(0, start + after);
            }
            let (n, oldest) = run(&mut p, start + 500 * MS, 11e6, 20 * MS, 10, |_| 700_000);
            assert!(n >= 125, "{answered:?}: {n} pictures in 10 s");
            assert!(oldest <= most * MS, "{answered:?}: {oldest:?}");
        }
    }

    #[test]
    fn quality_drops_when_the_network_slows_and_comes_back() {
        let size = |q: u8| 9_000 * q as usize;
        let start = Instant::now();
        let mut p = Pace::new(true, 78, Instant::now());
        run(&mut p, start, 40e6, 10 * MS, 3, size);
        assert_eq!(p.quality(), 78);
        run(&mut p, start + Duration::from_secs(3), 4e6, 10 * MS, 5, size);
        assert_eq!(p.quality(), LOWEST);
        run(&mut p, start + Duration::from_secs(8), 40e6, 10 * MS, 5, size);
        assert_eq!(p.quality(), 78);
        // Never above what was asked for, nor up to the lowest from below it.
        let mut low = Pace::new(true, 30, Instant::now());
        run(&mut low, start, 1e6, 10 * MS, 5, |_| 700_000);
        assert_eq!(low.quality(), 30);
    }

    #[test]
    fn a_stall_leaves_two_big_pictures_on_their_way_at_most() {
        let start = Instant::now();
        let mut p = Pace::new(true, 78, Instant::now());
        run(&mut p, start, 11e6, 20 * MS, 3, |_| 700_000);
        // Nothing answers any more.
        let (mut now, mut sent) = (start + Duration::from_secs(3), 0);
        for _ in 0..2000 {
            if p.next(now).is_some_and(|t| t <= now) {
                p.sending(700_000, now);
                sent += 1;
            }
            now += MS;
        }
        assert!(sent <= 2, "{sent}");
    }
}
