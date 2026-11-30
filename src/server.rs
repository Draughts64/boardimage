// HTTP server (std-only): board images with ETag/304 caching,
// GIF replays, health, Prometheus metrics, OpenAPI/Swagger (SPEC.md §2, §5, §6).
// v1: Connection: close, thread-per-connection — fine for the render
// workload; swap for axum if profiling ever says so.

use crate::cache::{sha256_hex, Cache};
use crate::gif::{Frame, GifParams};
use crate::metrics::{Metrics, Refusal};
use crate::render::{png, svg, webp, Arrow, Caption, Notation, Params};
use crate::{board, fen, theme};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Instant;

pub struct Server {
    pub metrics: Arc<Metrics>,
    pub cache: Arc<Cache>,
}

#[derive(Deserialize)]
struct GifRequest {
    #[serde(default)]
    board_size: Option<u16>,
    board_height: Option<u16>,
    #[serde(default)]
    light_squares: bool,
    #[serde(default = "d_numbering")]
    numbering: u8,
    #[serde(default)]
    all_squares: bool,
    #[serde(default, deserialize_with = "de_num_or_str")]
    game_type: Option<String>,
    #[serde(default)]
    game: Option<String>,
    variant: Option<String>,
    #[serde(default = "d_size")]
    size: u32,
    theme: Option<String>,
    #[serde(default)]
    flat: bool,
    #[serde(default)]
    orientation: Option<String>,
    #[serde(default = "d_delay")]
    delay_ms: u32,
    /// What is written on the squares, as `notation` of /board.png: with
    /// "algebraic" every frame gets the coordinate border, in a `margin` band.
    #[serde(default)]
    notation: Option<String>,
    #[serde(default)]
    margin: Option<u32>,
    #[serde(default)]
    white: String,
    #[serde(default)]
    black: String,
    #[serde(default)]
    comment: String,
    frames: Vec<GifFrame>,
}

#[derive(Deserialize)]
struct GifFrame {
    fen: String,
    last_move: Option<String>,
}

fn gif_notation(s: Option<&str>) -> Notation {
    match s {
        Some("numeric") => Notation::Numeric,
        Some("algebraic") => Notation::Algebraic,
        Some("coords") => Notation::Coords,
        _ => Notation::None,
    }
}

/// The margin band of a GIF frame, with the rule /board.png follows: the
/// border labels need a band, so "algebraic" without a margin wide enough
/// gets 22 px; nothing else gets a margin unless it is asked for.
fn gif_margin(notation: Notation, margin: Option<u32>) -> u32 {
    let asked = margin.unwrap_or(0).min(64);
    if matches!(notation, Notation::Algebraic) && asked < 22 {
        22
    } else {
        asked
    }
}

fn d_size() -> u32 {
    360
}

fn d_numbering() -> u8 {
    2
}

// accept gameType as JSON number (20) or string ("20" / "21,B,8,8,N1,0")
fn de_num_or_str<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde_json::Value;
    match Value::deserialize(d)? {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s)),
        Value::Number(n) => Ok(Some(n.to_string())),
        _ => Err(serde::de::Error::custom(
            "gameType must be a string or number",
        )),
    }
}
fn d_delay() -> u32 {
    700
}

pub fn run(bind: &str, metrics: Arc<Metrics>, cache: Arc<Cache>) -> std::io::Result<()> {
    let listener = TcpListener::bind(bind)?;
    eprintln!(
        "boardimage serving on http://{bind} (cache: {} entries)",
        cache.len()
    );
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let m = metrics.clone();
        let c = cache.clone();
        std::thread::spawn(move || {
            let srv = Server {
                metrics: m,
                cache: c,
            };
            let _ = srv.handle(stream);
        });
    }
    Ok(())
}

/// The service's own pages: its health, its metrics, the description of its
/// API. They are not what `boardimage_requests_in_flight` is for.
fn is_own_page(method: &str, path: &str) -> bool {
    method == "GET"
        && matches!(
            path,
            "/healthz" | "/metrics" | "/openapi.json" | "/swagger" | "/redoc"
        )
}

fn urldecode(s: &str) -> String {
    let b = s.as_bytes();
    let mut o = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16) {
                    Ok(v) => {
                        o.push(v);
                        i += 3;
                    }
                    Err(_) => {
                        o.push(b[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                o.push(b' ');
                i += 1;
            }
            c => {
                o.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&o).into_owned()
}

impl Server {
    fn handle(&self, mut stream: TcpStream) -> std::io::Result<()> {
        // In flight from the first byte. The service's own pages are let out
        // as soon as they are known — /metrics among them, or a scrape would
        // always read one request in flight: itself.
        let serving = Some(self.metrics.serving());
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut first = String::new();
        reader.read_line(&mut first)?;
        let mut parts = first.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let target = parts.next().unwrap_or("/").to_string();
        let mut content_length = 0usize;
        let mut if_none_match: Option<String> = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                break;
            }
            let l = line.trim();
            if l.is_empty() {
                break;
            }
            let low = l.to_ascii_lowercase();
            if let Some(v) = low.strip_prefix("content-length:") {
                content_length = v.trim().parse().unwrap_or(0);
            }
            if let Some(v) = low.strip_prefix("if-none-match:") {
                if_none_match = Some(v.trim().trim_matches('"').to_string());
            }
        }
        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p, q),
            None => (target.as_str(), ""),
        };
        if is_own_page(&method, path) {
            drop(serving);
        }
        let q: HashMap<String, String> = query
            .split('&')
            .filter_map(|kv| {
                kv.split_once('=')
                    .map(|(k, v)| (k.to_string(), urldecode(v)))
            })
            .collect();

        let (status, ctype, body, etag_out): (&str, &str, Vec<u8>, Option<String>) =
            match (method.as_str(), path) {
                ("GET", "/healthz") => {
                    ("200 OK", "text/plain; charset=utf-8", b"ok".to_vec(), None)
                }
                ("GET", "/metrics") => (
                    "200 OK",
                    "text/plain; version=0.0.4; charset=utf-8",
                    self.metrics.render().into_bytes(),
                    None,
                ),
                ("GET", "/openapi.json") => (
                    "200 OK",
                    "application/json",
                    crate::openapi::json().into_bytes(),
                    None,
                ),
                ("GET", "/swagger") => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    crate::openapi::swagger_html().as_bytes().to_vec(),
                    None,
                ),
                ("GET", "/redoc") => (
                    "200 OK",
                    "text/html; charset=utf-8",
                    crate::openapi::redoc_html().as_bytes().to_vec(),
                    None,
                ),
                ("GET", p) if p.starts_with("/board.") => {
                    self.board(p, &q, if_none_match.as_deref())
                }
                ("POST", "/game.gif") => {
                    let mut body = vec![0u8; content_length.min(4 << 20)];
                    reader.read_exact(&mut body)?;
                    self.game_gif(&body, if_none_match.as_deref())
                }
                _ => (
                    "404 Not Found",
                    "text/plain; charset=utf-8",
                    b"not found".to_vec(),
                    None,
                ),
            };
        if status.starts_with("400") {
            self.metrics.bad_request(Refusal::Invalid);
        } else if status.starts_with("404") {
            self.metrics.bad_request(Refusal::NotFound);
        }
        let etag_hdr = etag_out
            .map(|e| format!("ETag: \"{e}\"\r\n"))
            .unwrap_or_default();
        let payload = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: public, max-age=86400, immutable\r\n{etag_hdr}Connection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(payload.as_bytes())?;
        stream.write_all(&body)?;
        Ok(())
    }

    fn board(
        &self,
        path: &str,
        q: &HashMap<String, String>,
        etag_req: Option<&str>,
    ) -> (&'static str, &'static str, Vec<u8>, Option<String>) {
        let started = Instant::now();
        let format = match path {
            "/board.png" => 0,
            "/board.webp" => 1,
            "/board.svg" => 2,
            _ => unreachable!(),
        };
        let mut pairs: Vec<(&String, &String)> = q.iter().collect();
        pairs.sort();
        let canonical = format!(
            "{path}?{}",
            pairs
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("&")
        );
        let key = sha256_hex(canonical.as_bytes());
        let cached_ctype = match path {
            "/board.svg" => "image/svg+xml",
            "/board.webp" => "image/webp",
            _ => "image/png",
        };
        if let Some(body) = self.cache.get(&key) {
            self.metrics.request(format, true);
            if etag_req == Some(key.as_str()) {
                return ("304 Not Modified", "text/plain", vec![], Some(key));
            }
            return ("200 OK", cached_ctype, body, Some(key));
        }
        let result = self.render_board(path, q);
        match result {
            Ok((ctype, body)) => {
                self.cache.put(&key, body.clone());
                self.metrics.request(format, false);
                self.metrics.observe_render(format, started);
                let (entries, bytes, limit) = self.cache.usage();
                self.metrics.set_cache(entries, bytes, limit);
                ("200 OK", ctype, body, Some(key))
            }
            Err(msg) => (
                "400 Bad Request",
                "text/plain; charset=utf-8",
                msg.as_bytes().to_vec(),
                None,
            ),
        }
    }

    fn render_board(
        &self,
        path: &str,
        q: &HashMap<String, String>,
    ) -> Result<(&'static str, Vec<u8>), String> {
        let bdef = Self::resolve_board(q)?;
        let fen_s = q.get("fen").ok_or("fen required")?;
        let chess = q.get("game").is_some_and(|v| v == "chess");
        let (pieces, chess_set) = if chess {
            (
                crate::chess::parse(fen_s).map_err(|e| e.to_string())?,
                Some(crate::theme::chess_set()),
            )
        } else {
            (
                crate::render::pieces_from_fen(
                    &fen::parse(fen_s, &bdef).map_err(|e| e.to_string())?,
                ),
                None,
            )
        };
        let size: u32 = q
            .get("size")
            .and_then(|s| s.parse().ok())
            .unwrap_or(360)
            .clamp(16, 1024);
        let th = q
            .get("theme")
            .and_then(|t| theme::by_name(t))
            .unwrap_or_else(theme::default_theme);
        // inline board colour overrides (?light=#f0d9b5&dark=#b58863)
        let th = match (
            q.get("light").and_then(|c| theme::parse_hex(c)),
            q.get("dark").and_then(|c| theme::parse_hex(c)),
        ) {
            (None, None) => th,
            (l, d) => theme::with_colors(th, l, d),
        };
        let params = Params {
            pieces,
            chess: chess_set,
            board: bdef,
            size,
            theme: th,
            flat: q.get("pieceStyle").is_some_and(|s| s == "flat")
                || q.get("piece").is_some_and(|s| s == "flat"),
            flipped: q.get("orientation").is_some_and(|s| s == "black"),
            last_move: q
                .get("lastMove")
                .or(q.get("lastmove"))
                .and_then(|s| board::parse_move_squares(s, &bdef)),
            squares: q
                .get("squares")
                .map(|s| parse_squares(s, &bdef))
                .unwrap_or_default(),
            arrows: q
                .get("arrows")
                .map(|s| parse_arrows(s, &bdef))
                .unwrap_or_default(),
            notation: match q.get("notation").map(|s| s.as_str()) {
                Some("numeric") => Notation::Numeric,
                Some("algebraic") => Notation::Algebraic,
                Some("coords") => Notation::Coords,
                _ => match q.get("gameType").and_then(|g| board::from_game_type_str(g)) {
                    // PDN GameType tag: A = algebraic labels, N/S = numeric
                    Some((_, _, Some('A'))) => Notation::Algebraic,
                    Some((_, _, Some('N') | Some('S'))) => Notation::Numeric,
                    _ => Notation::None,
                },
            },
            margin: q
                .get("margin")
                .and_then(|s| s.parse().ok())
                .map(|m: u32| {
                    if q.get("notation").is_some_and(|v| v == "algebraic") && m < 22 {
                        22
                    } else {
                        m
                    }
                })
                .unwrap_or(if q.get("notation").is_some_and(|v| v == "algebraic") {
                    22
                } else {
                    0
                })
                .min(64),
            border: q
                .get("border")
                .map(|v| v == "true" || v == "1")
                .unwrap_or_else(|| {
                    let m = q
                        .get("margin")
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(0);
                    m > 0 || q.get("notation").is_some_and(|v| v == "algebraic")
                }),
            transparent: q
                .get("transparent")
                .is_some_and(|s| s == "true" || s == "1"),
            caption: Some(Caption {
                white: q.get("white").cloned().unwrap_or_default(),
                black: q.get("black").cloned().unwrap_or_default(),
                comment: q.get("comment").cloned().unwrap_or_default(),
            })
            .filter(|c| !c.white.is_empty() || !c.black.is_empty() || !c.comment.is_empty()),
        };
        match path {
            "/board.svg" => Ok(("image/svg+xml", svg(&params).into_bytes())),
            "/board.png" => Ok(("image/png", png(&params)?)),
            "/board.webp" => {
                let quality: u8 = q
                    .get("quality")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(85)
                    .clamp(1, 100);
                Ok(("image/webp", webp(&params, quality)?))
            }
            _ => unreachable!(),
        }
    }

    fn resolve_board(q: &HashMap<String, String>) -> Result<board::BoardDef, String> {
        if q.get("game").is_some_and(|v| v == "chess") {
            return Ok(crate::chess::board());
        }
        let resolved = q
            .get("gameType")
            .and_then(|g| board::from_game_type_str(g))
            .or_else(|| {
                q.get("variant")
                    .and_then(|v| board::from_variant(v))
                    .map(|(d, n)| (d, n, None))
            });
        let mut def = match resolved {
            Some((d, _, _)) => d,
            None => {
                // the monolith sends boardSize (width) only; height
                // defaults to the width so boardSize=8 yields 8x8
                let w = q
                    .get("boardSize")
                    .or(q.get("boardsize"))
                    .and_then(|s| s.parse().ok())
                    .filter(|v| *v >= 2 && *v <= 16 && v % 2 == 0)
                    .unwrap_or(10);
                board::BoardDef {
                    width: w,
                    height: q
                        .get("boardHeight")
                        .or(q.get("boardheight"))
                        .and_then(|s| s.parse().ok())
                        .filter(|v| *v >= 2 && *v <= 16 && v % 2 == 0)
                        .unwrap_or(w),
                    light_squares: false,
                    numbering: 2,
                    all_squares: false,
                }
            }
        };
        if let Some(ls) = q.get("lightSquares") {
            def.light_squares = ls == "true" || ls == "1";
        }
        if let Some(asq) = q.get("allSquares") {
            def.all_squares = asq == "true" || asq == "1";
        }
        if let Some(n) = q.get("numbering").and_then(|s| s.parse().ok()) {
            if n <= 3 {
                def.numbering = n;
            }
        }
        Ok(def)
    }

    fn game_gif(
        &self,
        body: &[u8],
        etag_req: Option<&str>,
    ) -> (&'static str, &'static str, Vec<u8>, Option<String>) {
        let started = Instant::now();
        let key = sha256_hex(body);
        if let Some(data) = self.cache.get(&key) {
            self.metrics.request(3, true);
            if etag_req == Some(key.as_str()) {
                return ("304 Not Modified", "text/plain", vec![], Some(key));
            }
            return ("200 OK", "image/gif", data, Some(key));
        }
        let go = || -> Result<Vec<u8>, String> {
            let req: GifRequest = serde_json::from_slice(body).map_err(|e| e.to_string())?;
            if req.frames.is_empty() || req.frames.len() > 500 {
                return Err("frames: 1..500 required".into());
            }
            let size = req.size.clamp(16, 640);
            let (bdef, _) = req
                .game_type
                .as_deref()
                .and_then(board::from_game_type_str)
                .map(|(d, n, _)| (d, n))
                .or_else(|| req.variant.as_deref().and_then(board::from_variant))
                .unwrap_or_else(|| {
                    let w = req.board_size.unwrap_or(10);
                    let h = req.board_height.unwrap_or(w);
                    let cw = if (2..=16).contains(&w) && w.is_multiple_of(2) {
                        w
                    } else {
                        10
                    };
                    let ch = if (2..=16).contains(&h) && h.is_multiple_of(2) {
                        h
                    } else {
                        10
                    };
                    (
                        board::BoardDef {
                            width: cw,
                            height: ch,
                            light_squares: req.light_squares,
                            numbering: req.numbering.min(3),
                            all_squares: req.all_squares,
                        },
                        "standard",
                    )
                });
            let th = req
                .theme
                .as_deref()
                .and_then(theme::by_name)
                .unwrap_or_else(theme::default_theme);
            let frames: Vec<Frame> = req
                .frames
                .into_iter()
                .map(|f| Frame {
                    last_move: f
                        .last_move
                        .and_then(|s| board::parse_move_squares(&s, &bdef)),
                    fen: f.fen,
                })
                .collect();
            let notation = gif_notation(req.notation.as_deref());
            let gparams = GifParams {
                board: bdef,
                chess: req.game.as_deref() == Some("chess"),
                size,
                theme: th,
                flat: req.flat,
                flipped: req.orientation.as_deref() == Some("black"),
                delay_ms: req.delay_ms,
                caption: (!req.white.is_empty() || !req.black.is_empty()).then(|| Caption {
                    white: req.white.clone(),
                    black: req.black,
                    comment: String::new(),
                }),
                comment: req.comment,
                notation,
                margin: gif_margin(notation, req.margin),
            };
            crate::gif::encode(&gparams, &frames)
        };
        match go() {
            Ok(data) => {
                self.cache.put(&key, data.clone());
                self.metrics.request(3, false);
                self.metrics.observe_render(3, started);
                let (entries, bytes, limit) = self.cache.usage();
                self.metrics.set_cache(entries, bytes, limit);
                ("200 OK", "image/gif", data, Some(key))
            }
            Err(e) => (
                "400 Bad Request",
                "text/plain; charset=utf-8",
                e.into_bytes(),
                None,
            ),
        }
    }
}

pub fn parse_squares(s: &str, b: &board::BoardDef) -> Vec<(u16, f32)> {
    s.split(',')
        .filter_map(|item| {
            let (sq, alpha) = match item.split_once(':') {
                Some((a, b)) => (a, b.parse::<f32>().unwrap_or(0.5)),
                None => (item, 0.5),
            };
            board::parse_square(sq, b).map(|v| (v, alpha.clamp(0.0, 1.0)))
        })
        .collect()
}

pub fn parse_arrows(s: &str, b: &board::BoardDef) -> Vec<Arrow> {
    s.split(',')
        .filter(|i| !i.trim().is_empty())
        .filter_map(|item| {
            let (color, rest) = match item.chars().next() {
                Some(c @ ('G' | 'B' | 'R' | 'Y')) => (Some(c), &item[1..]),
                _ => (None, item),
            };
            // from-to pair, or a lone square = circle marker on that cell
            board::parse_move_squares(rest, b)
                .map(|(from, to)| Arrow { from, to, color })
                .or_else(|| {
                    board::parse_square(rest, b).map(|sq| Arrow {
                        from: sq,
                        to: sq,
                        color,
                    })
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn board_defaults_height_follows_width() {
        let def = Server::resolve_board(&q(&[("boardSize", "8")])).unwrap();
        assert_eq!((def.width, def.height), (8, 8));
        assert_eq!(def.numbering, 2, "engine canon default");
        let def = Server::resolve_board(&q(&[])).unwrap();
        assert_eq!((def.width, def.height), (10, 10));
    }

    #[test]
    fn game_type_tag_string_resolves() {
        let def = Server::resolve_board(&q(&[("gameType", "21,B,8,8,N1,0")])).unwrap();
        assert_eq!((def.width, def.height), (8, 8));
        assert_eq!(def.numbering, 2);
        let def = Server::resolve_board(&q(&[("gameType", "22,W,8,8,N2,1")])).unwrap();
        assert!(def.light_squares);
    }

    #[test]
    fn overrides_apply() {
        let def = Server::resolve_board(&q(&[
            ("boardSize", "8"),
            ("lightSquares", "true"),
            ("numbering", "1"),
            ("allSquares", "true"),
        ]))
        .unwrap();
        assert!(def.light_squares && def.all_squares && def.numbering == 1);
    }

    #[test]
    fn arrows_and_squares_parsers() {
        let b = board::from_game_type(20).unwrap().0;
        let a = parse_arrows("G3228,R0622,c3-b4,44,99-99", &b);
        assert_eq!(a.len(), 4, "99-99 dropped, circle + algebraic ok");
        assert_eq!(a[0].color, Some('G'));
        let sq = parse_squares("46:0.8,12,bad", &b);
        assert_eq!(sq.len(), 2);
        assert!((sq[0].1 - 0.8).abs() < 1e-6);
    }

    /// A server with metrics and a cache of its own, as `run` makes one.
    fn server() -> Server {
        Server {
            metrics: Arc::new(Metrics::new()),
            cache: Arc::new(Cache::new(1, None, 0)),
        }
    }

    fn in_flight(srv: &Server) -> i64 {
        srv.metrics.in_flight()
    }

    /// One request through `handle`, on a real connection: the client writes
    /// it and reads the answer to its end (`handle` closes the connection).
    fn round_trip(srv: &Server, request: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let request = request.to_string();
        let writer = std::thread::spawn(move || {
            let mut c = TcpStream::connect(addr).unwrap();
            c.write_all(request.as_bytes()).unwrap();
            let mut text = String::new();
            c.read_to_string(&mut text).unwrap();
            text
        });
        let (stream, _) = listener.accept().unwrap();
        srv.handle(stream).unwrap();
        writer.join().unwrap()
    }

    #[test]
    fn a_scrape_does_not_count_itself() {
        let srv = server();
        for own in [
            "/healthz",
            "/metrics",
            "/openapi.json",
            "/swagger",
            "/redoc",
        ] {
            let text = round_trip(&srv, &format!("GET {own} HTTP/1.1\r\nHost: x\r\n\r\n"));
            assert!(
                text.starts_with("HTTP/1.1 200 OK"),
                "{own}: {}",
                text.split_once("\r\n").unwrap().0
            );
            assert_eq!(in_flight(&srv), 0, "{own}: not in flight once answered");
        }
        // the scrape's own text: nothing is being served while it is written
        let text = round_trip(&srv, "GET /metrics HTTP/1.1\r\nHost: x\r\n\r\n");
        let line = text
            .lines()
            .find(|l| l.starts_with("boardimage_requests_in_flight "))
            .unwrap();
        assert_eq!(
            line, "boardimage_requests_in_flight 0",
            "the scrape counts itself:\n{text}"
        );
        // a route nobody has is still a request
        let text = round_trip(&srv, "GET /nope HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(text.starts_with("HTTP/1.1 404"), "{text}");
        assert_eq!(in_flight(&srv), 0);
    }

    #[test]
    fn a_render_is_in_flight_while_it_is_served() {
        let srv = server();
        // a GIF whose body never comes: `handle` waits for it
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut stalled = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        stalled
            .write_all(b"POST /game.gif HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\n\r\n")
            .unwrap();
        let (stream, _) = listener.accept().unwrap();
        let worker = {
            let srv = Server {
                metrics: srv.metrics.clone(),
                cache: srv.cache.clone(),
            };
            std::thread::spawn(move || srv.handle(stream))
        };
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while in_flight(&srv) == 0 && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(in_flight(&srv), 1, "counted while it waits for its body");
        // the connection ends, and the request with it
        drop(stalled);
        assert!(worker.join().unwrap().is_err(), "the body never came");
        assert_eq!(in_flight(&srv), 0, "nothing left counted");
    }
}
