//! User avatars (CS3): `GET /index.php/avatar/{user}/{size}` and the
//! legacy `/avatar/{user}/{size}` shape, in the spirit of Nextcloud's
//! `lib/private/Avatar/Avatar.php`.
//!
//! Public (no auth — avatars are fetchable anonymously on real
//! Nextcloud). Deterministic: a solid-color square whose color is hashed
//! from the username, with the display name's initials drawn in a small
//! embedded 5×7 bitmap font (the `image` crate has no text renderer).
//! Deterministic output gets a strong ETag and a day-long private cache.
use actix_web::{HttpRequest, HttpResponse, web};
use image::{ImageFormat, Rgba, RgbaImage};

use crate::error::AppError;

/// Minimum requested avatar size (px); smaller requests clamp up.
pub const MIN_SIZE: u32 = 16;
/// Maximum requested avatar size (px); larger requests clamp down, so a
/// crafted URL cannot allocate an unbounded image.
pub const MAX_SIZE: u32 = 1024;

/// Muted background palette (RGB), in Nextcloud's spirit.
const PALETTE: &[(u8, u8, u8)] = &[
    (46, 134, 193),
    (211, 77, 77),
    (52, 160, 105),
    (222, 143, 44),
    (142, 68, 173),
    (41, 128, 185),
    (192, 57, 43),
    (39, 174, 96),
    (243, 156, 18),
    (93, 109, 126),
    (0, 172, 189),
    (230, 126, 34),
];

/// FNV-1a hash — stable across builds, unlike `DefaultHasher`.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// Background color for a username: deterministic, always from the palette.
pub fn color_for(username: &str) -> (u8, u8, u8) {
    PALETTE[(fnv1a(username.as_bytes()) % PALETTE.len() as u64) as usize]
}

/// Initials: first letters of the first two whitespace-separated words of
/// the display name, uppercased. `?` when there is no usable word.
pub fn initials_for(display_name: &str) -> String {
    let letters: Vec<char> = display_name
        .split_whitespace()
        .take(2)
        .filter_map(|word| word.chars().next())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if letters.is_empty() {
        "?".to_string()
    } else {
        letters.into_iter().collect()
    }
}

/// 5×7 bitmap glyph, seven rows of five `0`/`1` characters. Unknown
/// characters get a hollow box.
fn glyph(c: char) -> [&'static str; 7] {
    const BOX: [&'static str; 7] = [
        "11111", "10001", "10001", "10001", "10001", "10001", "11111",
    ];
    match c {
        'A' => [
            "01110", "10001", "10001", "11111", "10001", "10001", "10001",
        ],
        'B' => [
            "11110", "10001", "10001", "11110", "10001", "10001", "11110",
        ],
        'C' => [
            "01110", "10001", "10000", "10000", "10000", "10001", "01110",
        ],
        'D' => [
            "11110", "10001", "10001", "10001", "10001", "10001", "11110",
        ],
        'E' => [
            "11111", "10000", "10000", "11110", "10000", "10000", "11111",
        ],
        'F' => [
            "11111", "10000", "10000", "11110", "10000", "10000", "10000",
        ],
        'G' => [
            "01110", "10001", "10000", "10111", "10001", "10001", "01111",
        ],
        'H' => [
            "10001", "10001", "10001", "11111", "10001", "10001", "10001",
        ],
        'I' => [
            "01110", "00100", "00100", "00100", "00100", "00100", "01110",
        ],
        'J' => [
            "00111", "00010", "00010", "00010", "00010", "10010", "01100",
        ],
        'K' => [
            "10001", "10010", "10100", "11000", "10100", "10010", "10001",
        ],
        'L' => [
            "10000", "10000", "10000", "10000", "10000", "10000", "11111",
        ],
        'M' => [
            "10001", "11011", "10101", "10101", "10001", "10001", "10001",
        ],
        'N' => [
            "10001", "11001", "10101", "10011", "10001", "10001", "10001",
        ],
        'O' => [
            "01110", "10001", "10001", "10001", "10001", "10001", "01110",
        ],
        'P' => [
            "11110", "10001", "10001", "11110", "10000", "10000", "10000",
        ],
        'Q' => [
            "01110", "10001", "10001", "10001", "10101", "10010", "01101",
        ],
        'R' => [
            "11110", "10001", "10001", "11110", "10100", "10010", "10001",
        ],
        'S' => [
            "01111", "10000", "10000", "01110", "00001", "00001", "11110",
        ],
        'T' => [
            "11111", "00100", "00100", "00100", "00100", "00100", "00100",
        ],
        'U' => [
            "10001", "10001", "10001", "10001", "10001", "10001", "01110",
        ],
        'V' => [
            "10001", "10001", "10001", "10001", "10001", "01010", "00100",
        ],
        'W' => [
            "10001", "10001", "10001", "10101", "10101", "10101", "01010",
        ],
        'X' => [
            "10001", "01010", "00100", "00100", "00100", "01010", "10001",
        ],
        'Y' => [
            "10001", "10001", "01010", "00100", "00100", "00100", "00100",
        ],
        'Z' => [
            "11111", "00001", "00010", "00100", "01000", "10000", "11111",
        ],
        '0' => [
            "01110", "10001", "10011", "10101", "11001", "10001", "01110",
        ],
        '1' => [
            "00100", "01100", "00100", "00100", "00100", "00100", "01110",
        ],
        '2' => [
            "01110", "10001", "00001", "00010", "00100", "01000", "11111",
        ],
        '3' => [
            "11111", "00010", "00100", "00010", "00001", "10001", "01110",
        ],
        '4' => [
            "00010", "00110", "01010", "10010", "11111", "00010", "00010",
        ],
        '5' => [
            "11111", "10000", "11110", "00001", "00001", "10001", "01110",
        ],
        '6' => [
            "00110", "01000", "10000", "11110", "10001", "10001", "01110",
        ],
        '7' => [
            "11111", "00001", "00010", "00100", "01000", "01000", "01000",
        ],
        '8' => [
            "01110", "10001", "10001", "01110", "10001", "10001", "01110",
        ],
        '9' => [
            "01110", "10001", "10001", "01111", "00001", "00010", "01100",
        ],
        '?' => [
            "01110", "10001", "00001", "00010", "00100", "00000", "00100",
        ],
        _ => BOX,
    }
}

/// Render the avatar PNG for a username/display-name pair at `size` px.
pub fn render_png(username: &str, display_name: &str, size: u32) -> Result<Vec<u8>, AppError> {
    let (r, g, b) = color_for(username);
    let mut img = RgbaImage::new(size, size);
    let bg = Rgba([r, g, b, 255]);
    for px in img.pixels_mut() {
        *px = bg;
    }
    let initials = initials_for(display_name);
    // Scale so the glyph block is about half the avatar height.
    let scale = (size / 14).max(1);
    let block_w = (initials.len() as u32 * 6 - 1) * scale;
    let block_h = 7 * scale;
    let origin_x = (size.saturating_sub(block_w)) / 2;
    let origin_y = (size.saturating_sub(block_h)) / 2;
    let fg = Rgba([255, 255, 255, 255]);
    for (i, c) in initials.chars().enumerate() {
        let glyph = glyph(c);
        for (row, line) in glyph.iter().enumerate() {
            for (col, bit) in line.bytes().enumerate() {
                if bit != b'1' {
                    continue;
                }
                let x0 = origin_x + (i as u32 * 6 + col as u32) * scale;
                let y0 = origin_y + row as u32 * scale;
                for dy in 0..scale {
                    for dx in 0..scale {
                        img.put_pixel(x0 + dx, y0 + dy, fg);
                    }
                }
            }
        }
    }
    let mut buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut buf), ImageFormat::Png)
        .map_err(|e| AppError::Internal(format!("avatar png encode: {e}")))?;
    Ok(buf)
}

/// `GET /index.php/avatar/{user}/{size}`.
#[actix_web::get("/index.php/avatar/{user}/{size}")]
pub async fn avatar_index_php(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    path: web::Path<(String, String)>,
) -> HttpResponse {
    serve(req, pool, path.into_inner()).await
}

/// `GET /avatar/{user}/{size}` — the legacy shape.
#[actix_web::get("/avatar/{user}/{size}")]
pub async fn avatar_legacy(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    path: web::Path<(String, String)>,
) -> HttpResponse {
    serve(req, pool, path.into_inner()).await
}

/// `GET /remote.php/dav/avatars/{user}/{size}` — the shape the iOS share
/// sheet probes; may carry a file extension (`128.png`), stripped in
/// [`serve`].
#[actix_web::get("/remote.php/dav/avatars/{user}/{size}")]
pub async fn avatar_dav(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    path: web::Path<(String, String)>,
) -> HttpResponse {
    serve(req, pool, path.into_inner()).await
}

async fn serve(
    req: HttpRequest,
    pool: web::Data<sqlx::SqlitePool>,
    (username, size_str): (String, String),
) -> HttpResponse {
    // Tolerate a trailing file extension (`128.png` — the shape the iOS
    // share sheet probes); the numeric stem is what the renderer consumes.
    let stem = size_str
        .rsplit_once('.')
        .filter(|&(_, ext)| matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp"))
        .map_or(size_str.as_str(), |(stem, _)| stem);
    let Ok(parsed) = stem.parse::<u32>() else {
        return HttpResponse::BadRequest().finish();
    };
    let size = parsed.clamp(MIN_SIZE, MAX_SIZE);
    let display_name: Option<String> = sqlx::query_scalar(
        "SELECT display_name FROM users WHERE username = ? AND status = 'active'",
    )
    .bind(&username)
    .fetch_optional(pool.as_ref())
    .await
    .unwrap_or(None);
    let Some(display_name) = display_name else {
        return HttpResponse::NotFound().finish();
    };
    let etag = format!(
        "\"avatar-{username}-{size}-{:016x}\"",
        fnv1a(username.as_bytes())
    );
    if req
        .headers()
        .get(actix_web::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == etag || v == "*")
    {
        return HttpResponse::NotModified()
            .insert_header(("ETag", etag))
            .finish();
    }
    let Ok(png) = render_png(&username, &display_name, size) else {
        return HttpResponse::InternalServerError().finish();
    };
    HttpResponse::Ok()
        .insert_header(("ETag", etag))
        .insert_header(("Cache-Control", "private, max-age=86400"))
        .content_type("image/png")
        .body(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_from_display_name() {
        assert_eq!(initials_for("Walter Taylor"), "WT");
        assert_eq!(initials_for("walter"), "W");
        assert_eq!(initials_for("  Marie   Curie "), "MC");
        assert_eq!(initials_for(""), "?");
        assert_eq!(initials_for("   "), "?");
        assert_eq!(initials_for("jean-luc picard"), "JP");
    }

    #[test]
    fn color_is_deterministic_and_in_palette() {
        assert_eq!(color_for("walter"), color_for("walter"));
        assert!(PALETTE.contains(&color_for("walter")));
        assert!(PALETTE.contains(&color_for("someone-else")));
    }

    #[test]
    fn glyph_rows_are_five_wide() {
        for c in ('A'..='Z').chain('0'..='9').chain(['?', ' ', 'é']) {
            for row in glyph(c) {
                assert_eq!(row.len(), 5, "glyph {c}: {row}");
            }
        }
        assert_eq!(glyph('A')[0], "01110");
        assert_eq!(glyph('A')[3], "11111");
    }

    #[test]
    fn render_png_has_magic_and_dimensions() {
        let png = render_png("walter", "Walter Taylor", 64).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let decoded = image::load_from_memory(&png).unwrap();
        assert_eq!(decoded.width(), 64);
        assert_eq!(decoded.height(), 64);
    }
}
