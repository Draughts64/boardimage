// Golden renders + file-size bounds (SPEC.md §10, task 6/8a).

use boardimage::render::{png, svg, Notation, Params};
use boardimage::{board, fen, theme};

fn params(fen: &str, gt: u32, size: u32) -> Params {
    let (bdef, _) = board::from_game_type(gt).unwrap();
    Params {
        pieces: boardimage::render::pieces_from_fen(&fen::parse(fen, &bdef).unwrap()),
        chess: None,
        board: bdef,
        size,
        theme: theme::default_theme(),
        flat: false,
        flipped: false,
        last_move: None,
        squares: vec![],
        arrows: vec![],
        notation: Notation::None,
        border: false,
        margin: 0,
        transparent: false,
        caption: None,
    }
}

#[test]
fn golden_png_signature_and_bounds() {
    let p = params("W:W31-50:B1-20", 20, 1024);
    let data = png(&p).unwrap();
    assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n");
    assert!(data.len() < 250 * 1024, "PNG@1024 too big: {}B", data.len());
}

#[test]
fn golden_russian_kings_lastmove() {
    let mut p = params("W:W21,K22:B1,2", 25, 512);
    p.last_move = Some((22, 18));
    let data = png(&p).unwrap();
    assert!(data.len() < 120 * 1024);
}

#[test]
fn golden_italian_light_squares() {
    let p = params("W:W21-32:B1-12", 22, 512);
    let data = png(&p).unwrap();
    assert!(data.len() > 10 * 1024, "suspiciously small render");
}

#[test]
fn golden_canadian_12x12() {
    let p = params("W:W43-72:B1-30", 27, 640);
    let data = png(&p).unwrap();
    assert!(data.len() > 20 * 1024);
}

#[test]
fn golden_svg_notation() {
    let mut p = params("W:W31-50:B1-20", 20, 512);
    p.notation = Notation::Numeric;
    let s = svg(&p);
    assert!(s.starts_with("<svg"));
    assert!(
        s.matches("<text").count() >= 50,
        "every playing square gets its number"
    );
}

#[test]
fn golden_gif_sizes() {
    use boardimage::gif::{encode, Frame, GifParams};
    let (bdef, _) = board::from_game_type(20).unwrap();
    let frames: Vec<Frame> = (0..30)
        .map(|i| Frame {
            fen: if i % 2 == 0 {
                "W:W31-50:B1-20".into()
            } else {
                "W:W31-49:B1-20".into()
            },
            last_move: (i % 2 == 1).then_some((47, 41)),
        })
        .collect();
    let data = encode(
        &GifParams {
            board: bdef,
            chess: false,
            size: 512,
            theme: theme::default_theme(),
            flat: false,
            flipped: false,
            delay_ms: 500,
            caption: None,
            comment: String::new(),
            notation: boardimage::render::Notation::None,
            margin: 0,
        },
        &frames,
    )
    .unwrap();
    assert_eq!(&data[..6], b"GIF89a");
    assert!(data.len() < 500 * 1024, "GIF too big: {}B", data.len());
    walk_gif_blocks(&data);
}

/// The logical screen of a GIF: bytes 6..10 and 10..14 of the header, little-endian.
fn gif_screen(data: &[u8]) -> (u32, u32) {
    (
        u32::from(data[6]) | u32::from(data[7]) << 8,
        u32::from(data[8]) | u32::from(data[9]) << 8,
    )
}

#[test]
fn gif_with_a_coordinate_border() {
    // --notation algebraic: every frame is the board in its margin band, the
    // labels at the edge — the first form of the GIF drew none
    use boardimage::gif::{encode, Frame, GifParams};
    use boardimage::render::Notation;
    let (bdef, _) = board::from_game_type(25).unwrap(); // russian, 8x8
    let frames: Vec<Frame> = ["W:W21-32:B1-12", "W:W21-31,32:B1-12"]
        .iter()
        .map(|f| Frame {
            fen: f.to_string(),
            last_move: None,
        })
        .collect();
    let mut params = GifParams {
        board: bdef,
        chess: false,
        size: 320,
        theme: theme::default_theme(),
        flat: false,
        flipped: false,
        delay_ms: 500,
        caption: None,
        comment: String::new(),
        notation: Notation::Algebraic,
        margin: 24,
    };
    let plain = encode(
        &GifParams {
            notation: Notation::None,
            margin: 0,
            ..params.clone()
        },
        &frames,
    )
    .unwrap();
    assert_eq!(gif_screen(&plain), (320, 320));
    let bordered = encode(&params, &frames).unwrap();
    assert_eq!(gif_screen(&bordered), (320 + 48, 320 + 48));
    assert!(
        bordered.len() > plain.len(),
        "the labels and the band are drawn"
    );
    walk_gif_blocks(&bordered);
    // with a caption the frame grows by its bar only
    params.caption = Some(boardimage::render::Caption {
        white: "A".into(),
        black: "B".into(),
        comment: String::new(),
    });
    let with_caption = encode(&params, &frames).unwrap();
    assert_eq!(gif_screen(&with_caption), (320 + 48, 320 + 48 + 320 / 5));
    walk_gif_blocks(&with_caption);
}

#[test]
fn golden_gif_comment_is_structurally_valid() {
    use boardimage::gif::{encode, Frame, GifParams};
    let (bdef, _) = boardimage::board::from_game_type(20).unwrap();
    let frames: Vec<Frame> = (0..3)
        .map(|i| Frame {
            fen: if i % 2 == 0 {
                "W:W31-50:B1-20".into()
            } else {
                "W:W31-49:B1-20".into()
            },
            last_move: None,
        })
        .collect();
    let data = encode(
        &GifParams {
            board: bdef,
            chess: false,
            size: 256,
            theme: theme::default_theme(),
            flat: false,
            flipped: false,
            delay_ms: 500,
            caption: None,
            comment: "Tournament 2026".into(),
            notation: boardimage::render::Notation::None,
            margin: 0,
        },
        &frames,
    )
    .unwrap();
    // the comment must sit AFTER the Logical Screen Descriptor (+GCT),
    // never between the header and the LSD (that corrupts the file)
    let comment_at = data
        .windows(2)
        .position(|w| w == [0x21, 0xFE])
        .expect("comment extension present");
    let packed = data[10];
    let lsd_end = 6
        + 7
        + if packed & 0x80 != 0 {
            3 * (1usize << ((packed & 0x07) + 1))
        } else {
            0
        };
    assert!(
        comment_at >= lsd_end,
        "comment at {comment_at} < lsd_end {lsd_end}"
    );
    walk_gif_blocks(&data);
}

/// Walk every GIF block; the file must parse cleanly to the trailer
/// (frames, delays and extensions all reachable).
fn walk_gif_blocks(data: &[u8]) {
    assert_eq!(&data[..6], b"GIF89a");
    let packed = data[10];
    let gct = if packed & 0x80 != 0 {
        3 * (1usize << ((packed & 0x07) + 1))
    } else {
        0
    };
    let mut p = 6 + 7 + gct;
    let mut frames = 0usize;
    let mut comments = 0usize;
    while p < data.len() {
        match data[p] {
            0x21 => {
                let label = data[p + 1];
                let mut q = p + 2;
                while data[q] != 0 {
                    q += 1 + data[q] as usize;
                }
                comments += usize::from(label == 0xFE);
                p = q + 1;
            }
            0x2C => {
                frames += 1;
                let lct_packed = data[p + 9];
                let mut q = p + 10;
                if lct_packed & 0x80 != 0 {
                    q += 3 * (1usize << ((lct_packed & 0x07) + 1));
                }
                q += 1; // LZW min code size
                while data[q] != 0 {
                    q += 1 + data[q] as usize;
                }
                p = q + 1;
            }
            0x3B => break, // trailer
            other => panic!("invalid GIF block 0x{other:02x} at offset {p}"),
        }
    }
    assert_eq!(data[p], 0x3B, "must end at the trailer");
    assert!(frames >= 1);
    assert!(comments <= 2, "ours + gifski's own watermark");
}

#[test]
fn golden_caption_bar_above_board() {
    use boardimage::render::{raster, Caption};
    let mut p = params("W:W31:B1", 20, 256);
    p.caption = Some(Caption {
        white: "Ivanov Alexander".into(),
        black: "Petrov Sergey".into(),
        comment: "Championship 2026 R7".into(),
    });
    let pm = raster(&p);
    let cap_h = 256 / 5;
    assert_eq!((pm.width(), pm.height()), (256, 256 + cap_h));
    // the bar strip at the very top is the caption background
    let cap = pm.pixel(128, 2).unwrap();
    assert_eq!((cap.red(), cap.green(), cap.blue()), (0x26, 0x24, 0x21));
    // black man on square 1 sits at the top-left playing cell — it must
    // render BELOW the caption bar, not under it (cell 1 -> x=1, y=9)
    let cell = 256.0 / 10.0;
    let px = pm
        .pixel((1.5 * cell) as u32, (cap_h as f32 + 0.5 * cell) as u32)
        .unwrap();
    let (r, g, b) = (px.red(), px.green(), px.blue());
    assert!(
        r < 80 && g < 80 && b < 80,
        "piece hidden by caption bar: {r},{g},{b}"
    );
    // and the strip just above the board (bottom of the caption) must
    // not contain piece pixels either
    let strip = pm.pixel((1.5 * cell) as u32, cap_h - 3).unwrap();
    assert_eq!(
        (strip.red(), strip.green(), strip.blue()),
        (0x26, 0x24, 0x21),
        "caption bar leaks onto the board"
    );
}

#[test]
fn golden_custom_theme_from_dir() {
    use boardimage::render::{raster, Caption};
    use boardimage::theme;
    use std::sync::atomic::{AtomicU32, Ordering};
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "boardimage-theme-test-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let theme_dir = dir.join("spritestest");
    std::fs::create_dir_all(&theme_dir).unwrap();
    std::fs::write(
        theme_dir.join("theme.json"),
        r##"{"light":"#101010","dark":"#303030","pieces":{"wm":"wm.svg","bm":"bm.svg"}}"##,
    )
    .unwrap();
    std::fs::write(
        theme_dir.join("wm.svg"),
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="#00ff00"/></svg>"##,
    )
    .unwrap();
    std::fs::write(
        theme_dir.join("bm.svg"),
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="#ff0080"/></svg>"##,
    )
    .unwrap();
    let loaded = theme::load_dir(dir.to_str().unwrap());
    assert!(loaded >= 1);
    let t = theme::by_name("spritestest").expect("custom theme registered");
    assert_eq!(t.dark, [0x30, 0x30, 0x30]);

    let mut p = params("W:W46:B5", 20, 200);
    p.theme = t;
    let pm = raster(&p);
    let cell = 200.0 / 10.0;
    let cell_px = |n: u16| {
        let row = (n - 1) / 5;
        let col = (n - 1) % 5;
        let x = (col as f32 * 2.0 * cell
            + if row.is_multiple_of(2) { cell } else { 0.0 }
            + cell / 2.0) as u32;
        let y = (row as f32 * cell + cell / 2.0) as u32;
        pm.pixel(x, y)
            .map(|c| (c.red(), c.green(), c.blue()))
            .unwrap()
    };
    // sprite man = solid green square, black sprite man = magenta
    assert_eq!(cell_px(46), (0, 255, 0));
    assert_eq!(cell_px(5), (255, 0, 128));
    // board colours from the manifest
    assert_eq!(cell_px(1), (0x30, 0x30, 0x30));
    std::fs::remove_dir_all(&dir).ok();

    // inline colour overrides on top of a built-in
    let t2 = theme::with_colors(theme::default_theme(), Some([1, 2, 3]), None);
    assert_eq!(t2.light, [1, 2, 3]);
    assert_eq!(t2.dark, theme::default_theme().dark);
    let _ = Caption::default(); // keep the import used if params() drops it
}

#[test]
fn golden_arrows_draughtsground_style() {
    use boardimage::render::raster;
    let mut p = params("W:W32:B5", 20, 512);
    p.arrows = vec![
        boardimage::render::Arrow {
            from: 32,
            to: 28,
            color: Some('G'),
        },
        boardimage::render::Arrow {
            from: 44,
            to: 44,
            color: None,
        },
    ];
    let pm = raster(&p);
    let cell = 51.2_f32;
    let center = |n: u16| {
        let (x, y) = board::from_game_type(20).unwrap().0.xy(n).unwrap();
        // screen y is flipped: row 0 of the board is the bottom
        ((x as f32 + 0.5) * cell, (9.0 - y as f32 + 0.5) * cell)
    };
    let (ax, ay) = center(32);
    let (bx, by) = center(28);
    // shaft midpoint must be the green brush (#15781b over the board)
    let px = pm
        .pixel(((ax + bx) / 2.0) as u32, ((ay + by) / 2.0) as u32)
        .unwrap();
    assert!(
        px.green() > px.red() && px.green() > px.blue(),
        "green shaft: {} {} {}",
        px.red(),
        px.green(),
        px.blue()
    );
    // the circle marker: a pale-blue ring hugging cell 44's border
    let (cx, cy) = center(44);
    // 40% blue over the dark square shifts red down and blue up
    let edge = pm.pixel((cx + cell / 2.0 - 2.0) as u32, cy as u32).unwrap();
    assert!(
        edge.red() < 150 && edge.blue() > 90,
        "pale-blue ring tint: {} {} {}",
        edge.red(),
        edge.green(),
        edge.blue()
    );
}

#[test]
fn golden_chess_start_position() {
    use boardimage::render::{raster, BoardPiece};
    use boardimage::{chess, theme};
    let pieces: Vec<BoardPiece> =
        chess::parse("rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1").unwrap();
    assert_eq!(pieces.len(), 32);
    let mut p = params("W:W1:B1", 20, 400); // board fields overridden below
    p.board = chess::board();
    p.pieces = pieces;
    p.chess = Some(theme::chess_set());
    let pm = raster(&p);
    assert_eq!((pm.width(), pm.height()), (400, 400));
    // pieces on both halves: kings on e1 (bottom) and e8 (top)
    let cell = 50.0;
    let e1 = pm.pixel((4.5 * cell) as u32, (7.5 * cell) as u32).unwrap();
    let e8 = pm.pixel((4.5 * cell) as u32, (0.5 * cell) as u32).unwrap();
    let (r1, g1, b1) = (e1.red(), e1.green(), e1.blue());
    let (r8, g8, b8) = (e8.red(), e8.green(), e8.blue());
    // light square is (255,206,158): both kings must differ strongly
    assert!(
        r1 < 150 || g1 < 130,
        "white king visible on e1: {r1},{g1},{b1}"
    );
    assert!(
        r8 < 150 || g8 < 130,
        "black king visible on e8: {r8},{g8},{b8}"
    );
}
