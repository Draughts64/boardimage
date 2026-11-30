// What Prometheus is told (src/metrics.rs): the text a scrape gets is parsed
// here the way Prometheus parses it — every family announced once, every
// histogram with cumulative buckets, a _sum and a _count — after a few
// requests were counted.

use boardimage::metrics::{Metrics, Refusal};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The exposition as {family: {key: value}}. A sample's key is its labels;
/// a histogram's `_sum` and `_count` carry "#sum" / "#count" after them (they
/// have the labels of every bucket). The `# HELP` and `# TYPE` lines are
/// checked as they are met: one of each per family, HELP before TYPE before
/// the samples, TYPE one of the three kinds.
fn parse(text: &str) -> BTreeMap<String, BTreeMap<String, f64>> {
    let mut out: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
    let mut announced: Vec<String> = Vec::new(); // families, in the order of their HELP
    let mut typed: Vec<(String, String)> = Vec::new(); // (family, kind)
    for line in text.lines() {
        assert!(line.len() < 500, "a line is reasonable: {line}");
        if let Some((kind, rest)) = line.strip_prefix("# ").and_then(|l| l.split_once(' ')) {
            let (name, _) = rest.split_once(' ').expect("HELP/TYPE: a name and a text");
            if kind == "HELP" {
                assert!(!out.contains_key(name), "{name}: samples before its HELP");
                assert!(
                    !announced.iter().any(|a| a == name),
                    "{name}: announced twice"
                );
                announced.push(name.to_string());
            } else {
                assert_eq!(kind, "TYPE", "{line}");
                let kind = rest.rsplit(' ').next().unwrap();
                assert!(["counter", "gauge", "histogram"].contains(&kind), "{line}");
                assert!(
                    announced.iter().any(|a| a == name),
                    "{name}: TYPE before HELP"
                );
                typed.push((name.to_string(), kind.to_string()));
            }
            continue;
        }
        let (sample, value) = line.rsplit_once(' ').expect("a sample and its value");
        let value: f64 = value.parse().expect("the value is a number");
        assert!(value.is_finite() && value >= 0.0, "{line}");
        let (name, labels) = match sample.split_once('{') {
            Some((n, l)) => (n, String::from("{") + l), // l runs to the closing brace
            None => (sample, String::new()),
        };
        let (family, key) = match name.rsplit_once('_') {
            Some((f, s @ ("sum" | "count"))) => (f.to_string(), format!("{labels}#{s}")),
            Some((f, "bucket")) => (f.to_string(), labels),
            _ => (name.to_string(), labels),
        };
        assert!(
            announced.iter().any(|a| a == &family),
            "{sample}: a sample without a family"
        );
        assert!(
            out.entry(family).or_default().insert(key, value).is_none(),
            "{sample}: twice"
        );
    }
    for (name, kind) in &typed {
        let samples = &out[name.as_str()];
        if kind == "histogram" {
            // every label set of the histogram has its +Inf bucket, its sum and its count
            let inf: Vec<&String> = samples
                .keys()
                .filter(|k| k.ends_with("le=\"+Inf\"}"))
                .collect();
            assert!(!inf.is_empty(), "{name}: a +Inf bucket");
            for k in inf {
                // {format="png",le="+Inf"} -> {format="png"}: the label set of the _sum and the _count
                let plain = &k[..k.len() - "le=\"+Inf\"}".len() - 1];
                assert!(
                    samples.contains_key(&format!("{plain}}}#sum")),
                    "{name}: the _sum of {k}"
                );
                assert!(
                    samples.contains_key(&format!("{plain}}}#count")),
                    "{name}: the _count of {k}"
                );
            }
        }
    }
    out
}

/// The cumulative buckets of one format, in the order of their bounds (+Inf last).
fn buckets(p: &BTreeMap<String, BTreeMap<String, f64>>, family: &str, format: &str) -> Vec<f64> {
    let mut v: Vec<(f64, f64)> = p[family]
        .iter()
        .filter(|(k, _)| k.contains(&format!("format=\"{format}\",")) && k.contains("le="))
        .map(|(k, value)| {
            let bound = k
                .rsplit("le=\"")
                .next()
                .unwrap()
                .trim_end_matches(['"', '}']);
            (
                if bound == "+Inf" {
                    f64::INFINITY
                } else {
                    bound.parse().unwrap()
                },
                *value,
            )
        })
        .collect();
    v.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    v.into_iter().map(|(_, value)| value).collect()
}

#[test]
fn a_fresh_service_announces_everything_with_zeros() {
    let m = Metrics::new();
    m.set_cache(0, 0, 512 * 1024 * 1024);
    let text = m.render();
    let p = parse(&text);
    for name in [
        "boardimage_requests_total",
        "boardimage_bad_requests_total",
        "boardimage_render_seconds",
        "boardimage_requests_in_flight",
        "boardimage_cache_entries",
        "boardimage_cache_bytes",
        "boardimage_cache_limit_bytes",
        "boardimage_uptime_seconds",
        "boardimage_build_info",
    ] {
        assert!(p.contains_key(name), "{name} is exported:\n{text}");
    }
    // every format and both outcomes, so that a rate() has a series from the first scrape
    assert_eq!(p["boardimage_requests_total"].len(), 8);
    assert_eq!(p["boardimage_bad_requests_total"].len(), 2);
    assert_eq!(p["boardimage_render_seconds"].len(), 4 * (11 + 2));
    assert_eq!(p["boardimage_cache_limit_bytes"][""], 536870912.0);
    assert_eq!(
        p["boardimage_build_info"][&format!("{{version=\"{}\"}}", boardimage::VERSION)],
        1.0
    );
    assert!(p["boardimage_uptime_seconds"][""] < 1.0);
    assert!(text.ends_with('\n'));
}

#[test]
fn requests_and_refusals_are_counted_by_kind() {
    let m = Metrics::new();
    for _ in 0..3 {
        m.request(0, true);
    }
    m.request(3, false);
    m.request(3, true);
    m.bad_request(Refusal::Invalid);
    m.bad_request(Refusal::Invalid);
    m.bad_request(Refusal::NotFound);
    let p = parse(&m.render());
    let r = &p["boardimage_requests_total"];
    assert_eq!(r["{format=\"png\",cache=\"hit\"}"], 3.0);
    assert_eq!(r["{format=\"gif\",cache=\"miss\"}"], 1.0);
    assert_eq!(r["{format=\"gif\",cache=\"hit\"}"], 1.0);
    assert_eq!(r["{format=\"webp\",cache=\"miss\"}"], 0.0);
    let b = &p["boardimage_bad_requests_total"];
    assert_eq!(b["{kind=\"invalid\"}"], 2.0);
    assert_eq!(b["{kind=\"not_found\"}"], 1.0);
}

#[test]
fn the_render_histogram_is_cumulative_and_by_format() {
    let m = Metrics::new();
    // three renders of a png: about 0 ms, 12 ms and 40 ms
    m.observe_render(0, Instant::now());
    m.observe_render(0, Instant::now() - Duration::from_millis(12));
    m.observe_render(0, Instant::now() - Duration::from_millis(40));
    // one gif of 300 ms — none of it in the png's buckets
    m.observe_render(3, Instant::now() - Duration::from_millis(300));
    let p = parse(&m.render());
    let png = buckets(&p, "boardimage_render_seconds", "png");
    assert_eq!(png.len(), 11, "ten bounds and +Inf");
    assert_eq!(
        png,
        vec![1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 3.0, 3.0, 3.0, 3.0, 3.0]
    );
    // the bounds are in seconds, as the metric's name says (the table holds milliseconds)
    let bounds: Vec<&String> = p["boardimage_render_seconds"]
        .keys()
        .filter(|k| k.starts_with("{format=\"png\",le=") && *k != "{format=\"png\",le=\"+Inf\"}")
        .collect();
    let mut bounds = bounds;
    bounds.sort_by(|a, b| {
        a.rsplit("le=\"")
            .next()
            .unwrap()
            .trim_end_matches(['"', '}'])
            .parse::<f64>()
            .unwrap()
            .partial_cmp(
                &b.rsplit("le=\"")
                    .next()
                    .unwrap()
                    .trim_end_matches(['"', '}'])
                    .parse::<f64>()
                    .unwrap(),
            )
            .unwrap()
    });
    let bounds: Vec<String> = bounds
        .iter()
        .map(|k| {
            k.rsplit("le=\"")
                .next()
                .unwrap()
                .trim_end_matches(['"', '}'])
                .to_string()
        })
        .collect();
    assert_eq!(
        bounds,
        ["0.001", "0.0025", "0.005", "0.01", "0.025", "0.05", "0.125", "0.25", "0.5", "1"]
    );
    let h = &p["boardimage_render_seconds"];
    assert_eq!(h["{format=\"png\"}#count"], 3.0);
    assert!(
        (0.050..0.060).contains(&h["{format=\"png\"}#sum"]),
        "about 52 ms in all: {}",
        h["{format=\"png\"}#sum"]
    );
    let gif = buckets(&p, "boardimage_render_seconds", "gif");
    assert_eq!(
        gif,
        vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0]
    );
    assert_eq!(
        buckets(&p, "boardimage_render_seconds", "svg"),
        vec![0.0; 11]
    );
    assert_eq!(h["{format=\"svg\"}#count"], 0.0);
}

#[test]
fn a_request_is_in_flight_while_it_is_served() {
    let m = Metrics::new();
    assert_eq!(parse(&m.render())["boardimage_requests_in_flight"][""], 0.0);
    let a = m.serving();
    let b = m.serving();
    assert_eq!(parse(&m.render())["boardimage_requests_in_flight"][""], 2.0);
    drop(a);
    assert_eq!(parse(&m.render())["boardimage_requests_in_flight"][""], 1.0);
    drop(b);
    assert_eq!(parse(&m.render())["boardimage_requests_in_flight"][""], 0.0);
}

#[test]
fn the_cache_gauges_follow_the_cache() {
    let cache = boardimage::cache::Cache::new(1, None, 0);
    let m = Metrics::new();
    let (e, b, l) = cache.usage();
    m.set_cache(e, b, l);
    let p = parse(&m.render());
    assert_eq!(
        (
            p["boardimage_cache_entries"][""],
            p["boardimage_cache_bytes"][""],
            p["boardimage_cache_limit_bytes"][""]
        ),
        (0.0, 0.0, 1048576.0)
    );
    cache.put("k", vec![7u8; 1000]);
    let (e, b, l) = cache.usage();
    assert_eq!((e, l), (1, 1048576));
    assert!(b >= 1000);
}
