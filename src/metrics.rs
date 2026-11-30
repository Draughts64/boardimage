// Prometheus text exporter (SPEC.md §6) — no client crate: counters, a
// render-duration histogram by format, gauges.
//
// What a scrape has to hold, and the first form did not: a histogram has
// cumulative buckets, a `_sum` and a `_count` (Prometheus drops a histogram
// without its `_sum`), and every family is announced by one HELP and one
// TYPE. The time to render is kept by format: a PNG of 1024 px takes a few
// milliseconds, a GIF of a hundred frames a second or two — in one histogram
// neither could be read.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

pub const FORMATS: [&str; 4] = ["png", "webp", "svg", "gif"];
/// Upper bounds of a render's time, in milliseconds; the last bucket is +Inf.
const BUCKETS: [f64; 10] = [1.0, 2.5, 5.0, 10.0, 25.0, 50.0, 125.0, 250.0, 500.0, 1000.0];
const CACHES: [&str; 2] = ["miss", "hit"];

/// Why a request was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// 400: a FEN, a size, a frame count… the service could not take.
    Invalid,
    /// 404: no such route.
    NotFound,
}

struct Histogram {
    count: u64,
    sum_ms: f64,
    /// Cumulative: a sample is in every bucket whose bound it does not
    /// exceed; the last is +Inf.
    buckets: [u64; BUCKETS.len() + 1],
}

pub struct Metrics {
    started: Instant,
    // format: 0=png 1=webp 2=svg 3=gif ; cache: 0=miss 1=hit
    requests: [[AtomicU64; 2]; 4],
    bad_requests: [AtomicU64; 2],
    render: Mutex<[Histogram; 4]>,
    in_flight: AtomicI64,
    cache_entries: AtomicU64,
    cache_bytes: AtomicU64,
    cache_limit_bytes: AtomicU64,
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            requests: Default::default(),
            bad_requests: Default::default(),
            render: Mutex::new(std::array::from_fn(|_| Histogram {
                count: 0,
                sum_ms: 0.0,
                buckets: [0; BUCKETS.len() + 1],
            })),
            in_flight: AtomicI64::new(0),
            cache_entries: AtomicU64::new(0),
            cache_bytes: AtomicU64::new(0),
            cache_limit_bytes: AtomicU64::new(0),
        }
    }

    /// A request answered: by `format`, and whether the cache had it (a 304
    /// is a hit too).
    pub fn request(&self, format: usize, cache_hit: bool) {
        self.requests[format][cache_hit as usize].fetch_add(1, Ordering::Relaxed);
    }
    pub fn bad_request(&self, why: Refusal) {
        self.bad_requests[why as usize].fetch_add(1, Ordering::Relaxed);
    }
    /// The cache did not have it, and it was rendered.
    pub fn observe_render(&self, format: usize, start: Instant) {
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let mut all = self.render.lock().unwrap();
        let h = &mut all[format];
        h.count += 1;
        h.sum_ms += ms;
        for (i, b) in BUCKETS.iter().enumerate() {
            if ms <= *b {
                h.buckets[i] += 1;
            }
        }
        *h.buckets.last_mut().unwrap() += 1;
    }
    /// A request is being served — until the guard is dropped, however `handle` ends.
    pub fn serving(&self) -> Serving<'_> {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        Serving(&self.in_flight)
    }
    /// How many requests are being served right now.
    pub fn in_flight(&self) -> i64 {
        self.in_flight.load(Ordering::Relaxed)
    }
    /// The memory cache: how many results it holds, how many bytes, and its limit.
    pub fn set_cache(&self, entries: usize, bytes: usize, limit_bytes: usize) {
        self.cache_entries.store(entries as u64, Ordering::Relaxed);
        self.cache_bytes.store(bytes as u64, Ordering::Relaxed);
        self.cache_limit_bytes
            .store(limit_bytes as u64, Ordering::Relaxed);
    }

    pub fn render(&self) -> String {
        let mut o = String::with_capacity(4096);
        family(
            &mut o,
            "boardimage_requests_total",
            "counter",
            "Requests answered, by format and by whether the cache had them (a 304 is a hit).",
        );
        for (fi, f) in FORMATS.iter().enumerate() {
            for (ci, c) in CACHES.iter().enumerate() {
                let v = self.requests[fi][ci].load(Ordering::Relaxed);
                o.push_str(&format!(
                    "boardimage_requests_total{{format=\"{f}\",cache=\"{c}\"}} {v}\n"
                ));
            }
        }
        family(&mut o, "boardimage_bad_requests_total", "counter",
               "Requests refused: invalid (400) — a FEN, a size, a frame count the service could not take — or for a route that does not exist (404).");
        for (why, kind) in [
            (Refusal::Invalid, "invalid"),
            (Refusal::NotFound, "not_found"),
        ] {
            let v = self.bad_requests[why as usize].load(Ordering::Relaxed);
            o.push_str(&format!(
                "boardimage_bad_requests_total{{kind=\"{kind}\"}} {v}\n"
            ));
        }
        family(
            &mut o,
            "boardimage_render_seconds",
            "histogram",
            "Time to render what the cache did not have, by format.",
        );
        {
            let all = self.render.lock().unwrap();
            for (fi, f) in FORMATS.iter().enumerate() {
                let h = &all[fi];
                for (i, b) in BUCKETS.iter().enumerate() {
                    // the bounds are milliseconds in the table, and the metric is in seconds
                    o.push_str(&format!(
                        "boardimage_render_seconds_bucket{{format=\"{f}\",le=\"{}\"}} {}\n",
                        b / 1000.0,
                        h.buckets[i]
                    ));
                }
                o.push_str(&format!(
                    "boardimage_render_seconds_bucket{{format=\"{f}\",le=\"+Inf\"}} {}\n",
                    h.buckets[BUCKETS.len()]
                ));
                o.push_str(&format!(
                    "boardimage_render_seconds_sum{{format=\"{f}\"}} {}\n",
                    h.sum_ms / 1000.0
                ));
                o.push_str(&format!(
                    "boardimage_render_seconds_count{{format=\"{f}\"}} {}\n",
                    h.count
                ));
            }
        }
        family(&mut o, "boardimage_requests_in_flight", "gauge", "Requests being served right now (the service's own pages, /metrics among them, are not counted: a scrape would else read itself).");
        o.push_str(&format!(
            "boardimage_requests_in_flight {}\n",
            self.in_flight()
        ));
        family(
            &mut o,
            "boardimage_cache_entries",
            "gauge",
            "Results held in the memory cache.",
        );
        o.push_str(&format!(
            "boardimage_cache_entries {}\n",
            self.cache_entries.load(Ordering::Relaxed)
        ));
        family(
            &mut o,
            "boardimage_cache_bytes",
            "gauge",
            "Memory the results in the cache take.",
        );
        o.push_str(&format!(
            "boardimage_cache_bytes {}\n",
            self.cache_bytes.load(Ordering::Relaxed)
        ));
        family(
            &mut o,
            "boardimage_cache_limit_bytes",
            "gauge",
            "The memory the cache may hold (CACHE_MB).",
        );
        o.push_str(&format!(
            "boardimage_cache_limit_bytes {}\n",
            self.cache_limit_bytes.load(Ordering::Relaxed)
        ));
        family(
            &mut o,
            "boardimage_uptime_seconds",
            "gauge",
            "Seconds since the service started.",
        );
        o.push_str(&format!(
            "boardimage_uptime_seconds {}\n",
            self.started.elapsed().as_secs()
        ));
        family(
            &mut o,
            "boardimage_build_info",
            "gauge",
            "The version of the service, as its manifest says.",
        );
        o.push_str(&format!(
            "boardimage_build_info{{version=\"{}\"}} 1\n",
            crate::VERSION
        ));
        o
    }
}

fn family(o: &mut String, name: &str, kind: &str, help: &str) {
    o.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"));
}

/// The guard of `Metrics::serving`.
pub struct Serving<'a>(&'a AtomicI64);

impl Drop for Serving<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}
