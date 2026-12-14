//! CAD drawings (DWG/DXF) as raster previews.
//!
//! `arke_core::cad` parses the drawing into flat geometry; here it is written out as one SVG
//! (white paper, with CAD's black-model-space colours remapped to read on it: default ink goes
//! dark and light layer colours are darkened with their hue kept) and handed to GPUI's own
//! renderer (the same resvg that draws SVG files), bitmap side of [`CAD_IMAGE_SIDE`].
//! The result is a [`PreviewData::Image`], so Quick Look's zoom, pan and rotation work unchanged.
//! Zoomed past fitting, [`render_window`] cuts the part on screen out of the same pixel frame
//! (one `<svg viewBox>`) and renders it at the zoom's own scale, so lines and text stay crisp
//! instead of growing from the whole-sheet bitmap.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use arke_core::Fs;
use arke_core::cad::{Drawing, Ink, Item, Point};
use arke_core::filetype::MAX_THUMBNAIL_SOURCE;
use gpui::{DevicePixels, RenderImage, SvgSize};
use rust_i18n::t;

use super::PreviewData;

/// Long side of the rendered drawing, device pixels. The existing image preview zooms and pans
/// this bitmap; 2048 keeps it sharp at fitting size on high-DPI screens.
const CAD_IMAGE_SIDE: u32 = 2048;
/// Largest side of a window render, and the most pixels it may hold (96 MB BGRA): Quick Look's
/// deep zoom renders what is on screen at the zoom's own scale instead of one enormous bitmap.
const CAD_WINDOW_SIDE: f32 = 8192.;
const CAD_WINDOW_PIXELS: f32 = 24. * 1024. * 1024.;
/// Blank margin around the drawing so strokes on the bounds aren't clipped in half.
const CAD_PAD: f64 = 8.;
/// Entity colours that are near white with no real tint (colour 7 and the like) are the drawing's
/// default ink. They are drawn as [`DARK_INK`], since white on the white sheet would be invisible.
const NEAR_WHITE: u8 = 0xE0;
/// How far a default-ink colour's channels may spread and still count as the default ink; past
/// this it is a tinted colour and keeps its hue.
const INK_TINT: u8 = 0x10;
/// Ink the default ink becomes.
const DARK_INK: &str = "#23262b";
/// Drawings are authored on a black model space, so their light layer colours (yellow, green,
/// cyan, white) vanish on the white sheet. Those are darkened until they read: relative luminance
/// is pulled down to 4.5:1 contrast for strokes and 3:1 for fills — WCAG's levels for thin and
/// large graphics.
const STROKE_MAX_L: f32 = 0.183;
const FILL_MAX_L: f32 = 0.30;
/// Colours already this dark (3.5:1 and up) are drawn as authored, so ordinary ink keeps its
/// exact colour.
const KEEP_INK_L: f32 = 0.25;
/// Line width in bitmap pixels. A little over one keeps lines visible when the bitmap is shown
/// smaller than 100%.
const STROKE_WIDTH: &str = "1.2";

/// Reads and rasterizes the drawing at `path`. `extension` is the entry's (`dwg` or `dxf`).
pub(super) fn load_cad(
    fs: &dyn Fs,
    renderer: &gpui::SvgRenderer,
    path: &Path,
    extension: &str,
    size: u64,
) -> PreviewData {
    if size == 0 || size > MAX_THUMBNAIL_SOURCE {
        return PreviewData::Nothing;
    }
    let Ok(bytes) = fs.read(path, MAX_THUMBNAIL_SOURCE) else {
        return PreviewData::Nothing;
    };
    let drawing = match arke_core::cad::parse(bytes, extension) {
        Ok(drawing) => drawing,
        Err(error) => {
            return PreviewData::Unreadable(
                t!("preview.cad_unreadable", error = error.to_string()).into_owned(),
            );
        }
    };
    let Some((svg, width, height)) = drawing_svg(&drawing) else {
        return PreviewData::Nothing;
    };
    let Ok(parsed) = renderer.parse_svg(svg.as_bytes()) else {
        return PreviewData::Nothing;
    };
    let device = |value: u32| DevicePixels(i32::try_from(value).unwrap_or(i32::MAX));
    let bitmap = renderer.render_parsed(
        &parsed,
        SvgSize::ExactSize(gpui::size(device(width), device(height))),
    );
    match bitmap {
        Ok(image) => PreviewData::Image {
            image,
            width,
            height,
            info: None,
            cad: Some(std::sync::Arc::new(drawing)),
        },
        Err(_) => PreviewData::Nothing,
    }
}

/// Renders `window` of the drawing — `[x, y, w, h]` in the pixels of its [`CAD_IMAGE_SIDE`]
/// bitmap — at `zoom` device pixels per bitmap pixel, for Quick Look's deep zoom. The geometry
/// is vector up to the rasterization step, so text and strokes stay crisp at any zoom instead of
/// being blown up from the whole-drawing bitmap.
pub(super) fn render_window(
    drawing: &Drawing,
    renderer: &gpui::SvgRenderer,
    window: [u32; 4],
    zoom: f32,
) -> Option<std::sync::Arc<RenderImage>> {
    let (svg, width, height) =
        drawing_svg_window(drawing, Some((window, window_density(window, zoom))))?;
    let parsed = renderer.parse_svg(svg.as_bytes()).ok()?;
    let device = |value: u32| DevicePixels(i32::try_from(value).unwrap_or(i32::MAX));
    renderer
        .render_parsed(
            &parsed,
            SvgSize::ExactSize(gpui::size(device(width), device(height))),
        )
        .ok()
}

/// Device pixels per bitmap pixel a window may be rendered at: the zoom asked for, capped so the
/// bitmap stays within [`CAD_WINDOW_SIDE`] and [`CAD_WINDOW_PIXELS`].
pub(super) fn window_density(window: [u32; 4], zoom: f32) -> f32 {
    let width = window[2].max(1) as f32;
    let height = window[3].max(1) as f32;
    let by_side = (CAD_WINDOW_SIDE / width).min(CAD_WINDOW_SIDE / height);
    let by_area = (CAD_WINDOW_PIXELS / (width * height)).sqrt();
    zoom.max(0.01).min(by_side).min(by_area).max(0.01)
}

/// The scene as an SVG document and the bitmap size it should be rendered at; `None` when
/// there is nothing with a visible size to draw.
fn drawing_svg(drawing: &Drawing) -> Option<(String, u32, u32)> {
    drawing_svg_window(drawing, None)
}

/// [`drawing_svg`] for the whole sheet, or with `window` (`[x, y, w, h]` in bitmap pixels and
/// the device pixels each bitmap pixel takes) for one sharp part of it. The viewBox cuts the
/// window out of the same pixel frame, so a window lines up with the bitmap exactly.
fn drawing_svg_window(
    drawing: &Drawing,
    window: Option<([u32; 4], f32)>,
) -> Option<(String, u32, u32)> {
    let extents = drawing.extents?;
    let span_x = extents.max[0] - extents.min[0];
    let span_y = extents.max[1] - extents.min[1];
    if !(span_x > 0. || span_y > 0.) {
        return None;
    }
    let scale = f64::from(CAD_IMAGE_SIDE) / span_x.max(span_y);
    let width = ((span_x * scale).round() as u32).max(1);
    let height = ((span_y * scale).round() as u32).max(1);
    let sx = if span_x > 0. {
        f64::from(width) / span_x
    } else {
        scale
    };
    let sy = if span_y > 0. {
        f64::from(height) / span_y
    } else {
        scale
    };
    let pixel_width = f64::from(width) + 2. * CAD_PAD;
    let pixel_height = f64::from(height) + 2. * CAD_PAD;
    // Drawing coordinates (y up) to bitmap pixels (y down), with the margin.
    let to_px = [
        sx,
        0.,
        0.,
        -sy,
        CAD_PAD - extents.min[0] * sx,
        CAD_PAD + extents.max[1] * sy,
    ];
    let from_px = invert(to_px)?;

    let mut defs = String::new();
    for (id, block) in drawing.blocks.iter().enumerate() {
        defs.push_str("<g id=\"b");
        defs.push_str(&id.to_string());
        defs.push_str("\">");
        write_items(&block.items, &mut defs, to_px, from_px);
        defs.push_str("</g>");
    }
    let mut body = String::new();
    write_items(&drawing.root, &mut body, to_px, from_px);

    let (out_width, out_height, view_box) = match window {
        Some(([x, y, w, h], density)) => {
            let (w, h) = (w.max(1), h.max(1));
            let out_width = (f64::from(w) * f64::from(density)).round().max(1.) as u32;
            let out_height = (f64::from(h) * f64::from(density)).round().max(1.) as u32;
            (
                out_width,
                out_height,
                format!("viewBox=\"{x} {y} {w} {h}\""),
            )
        }
        None => (
            pixel_width.round() as u32,
            pixel_height.round() as u32,
            format!("viewBox=\"0 0 {pixel_width:.0} {pixel_height:.0}\""),
        ),
    };
    let mut svg = String::with_capacity(defs.len() + body.len() + 256);
    let _ = write!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{out_width}\" \
         height=\"{out_height}\" {view_box}>"
    );
    svg.push_str("<rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>");
    if !defs.is_empty() {
        svg.push_str("<defs>");
        svg.push_str(&defs);
        svg.push_str("</defs>");
    }
    svg.push_str(&body);
    svg.push_str("</svg>");
    Some((svg, out_width, out_height))
}

/// Writes one item list (the model space or one block definition). Strokes and fills are
/// grouped by colour — one `<path>` per colour keeps the element count low on drawings with
/// many entities — then text and block instances follow.
fn write_items(items: &[Item], out: &mut String, to_px: [f64; 6], from_px: [f64; 6]) {
    let mut fills: BTreeMap<Ink, String> = BTreeMap::new();
    let mut strokes: BTreeMap<Ink, String> = BTreeMap::new();
    let mut rest = String::new();
    for item in items {
        match item {
            Item::Path { points, ink, fill } => {
                if points.len() == 1 {
                    // A point entity is a small cross, drawn apart from the grouped strokes.
                    let [x, y] = apply(to_px, points[0]);
                    let _ = write!(
                        rest,
                        "<path d=\"M{:.2} {:.2}h4m-2 -2v4\" fill=\"none\" stroke=\"{}\" \
                         stroke-width=\"{STROKE_WIDTH}\"/>",
                        x - 2.,
                        y,
                        paper_ink(*ink, false)
                    );
                    continue;
                }
                let data = if *fill {
                    fills.entry(*ink).or_default()
                } else {
                    strokes.entry(*ink).or_default()
                };
                for (index, point) in points.iter().enumerate() {
                    let [x, y] = apply(to_px, *point);
                    data.push(if index == 0 { 'M' } else { 'L' });
                    let _ = write!(data, "{x:.2} {y:.2}");
                }
                if *fill {
                    data.push('Z');
                }
            }
            Item::Text {
                origin,
                u,
                v,
                text,
                anchor,
                baseline,
                ink,
            } => rest.push_str(&text_svg(
                (*origin, *u, *v),
                (text.as_str(), *anchor, *baseline, *ink),
                to_px,
            )),
            Item::Instance { block, matrix } => {
                // The block is serialized in the same pixel frame as everything else, so the
                // instance transform is conjugated by it: to_px ∘ matrix ∘ from_px.
                let m = compose(to_px, compose(*matrix, from_px));
                let _ = write!(
                    rest,
                    "<use href=\"#b{block}\" transform=\"matrix({:.6} {:.6} {:.6} {:.6} \
                     {:.2} {:.2})\"/>",
                    m[0], m[1], m[2], m[3], m[4], m[5]
                );
            }
        }
    }
    for (ink, data) in &fills {
        let _ = write!(
            out,
            "<path d=\"{data}\" fill=\"{}\" fill-rule=\"evenodd\"/>",
            paper_ink(*ink, true)
        );
    }
    for (ink, data) in &strokes {
        let _ = write!(
            out,
            "<path d=\"{data}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{STROKE_WIDTH}\" \
             stroke-linejoin=\"round\"/>",
            paper_ink(*ink, false)
        );
    }
    out.push_str(&rest);
}

/// One `<text>`: `origin` on the baseline, `u` its direction and run length, `v` its ascent.
fn text_svg(
    (origin, u, v): (Point, Point, Point),
    (text, anchor, baseline, ink): (&str, u8, u8, Ink),
    to_px: [f64; 6],
) -> String {
    let [x, y] = apply(to_px, origin);
    let [ux, uy] = direction(to_px, u);
    let [vx, vy] = direction(to_px, v);
    let size = vx.hypot(vy);
    if !size.is_finite() || size < 0.75 {
        // Smaller than a pixel: a screenful of unreadable text elements only costs time.
        return String::new();
    }
    let along = ux.hypot(uy);
    let width = if along > 1e-9 { along / size } else { 1. };
    let angle = uy.atan2(ux).to_degrees();
    let anchor = match anchor {
        1 => "middle",
        2 => "end",
        _ => "start",
    };
    let baseline = match baseline {
        1 => " dominant-baseline=\"hanging\"",
        2 => " dominant-baseline=\"central\"",
        3 => " dominant-baseline=\"text-after-edge\"",
        _ => "",
    };
    format!(
        "<text transform=\"translate({x:.2} {y:.2}) rotate({angle:.2}) scale({width:.3} 1)\" \
         font-family=\"Segoe UI\" font-size=\"{size:.2}\" text-anchor=\"{anchor}\"{baseline} \
         fill=\"{}\">{}</text>",
        paper_ink(ink, false),
        escape_xml(text)
    )
}

/// One item's ink as `#rrggbb`, as it is drawn on the white sheet.
///
/// A drawing is authored on a black model space (AutoCAD's default), so its colours are taken
/// verbatim only while they read on white paper: the default ink (near-white and untinted, e.g.
/// ACI 7) becomes [`DARK_INK`], and light layer colours are darkened with their hue kept
/// (yellow stays yellow, just dark enough to see). Fills may stay lighter than strokes — a large
/// block of colour only needs 3:1, a 1 px line wants 4.5:1.
fn paper_ink(ink: Ink, fill: bool) -> String {
    if is_default_ink(ink) {
        return DARK_INK.to_owned();
    }
    let ink = readable_on_paper(ink, fill);
    format!("#{:02x}{:02x}{:02x}", ink[0], ink[1], ink[2])
}

/// [`paper_ink`]'s colour: the ink itself when it already reads on white, otherwise the same hue
/// scaled down in linear light until its contrast against the paper reaches the target.
fn readable_on_paper(ink: Ink, fill: bool) -> Ink {
    let limit = if fill { FILL_MAX_L } else { STROKE_MAX_L };
    let l = luminance(ink);
    // Already at the kept threshold, or already dark enough for the role it is drawn in (a fill
    // may sit lighter than a stroke).
    if l <= KEEP_INK_L.max(limit) {
        return ink;
    }
    let k = limit / l;
    [
        encode(linear(ink[0]) * k),
        encode(linear(ink[1]) * k),
        encode(linear(ink[2]) * k),
    ]
}

/// Whether the ink is the drawing's default line colour: near white and untinted.
fn is_default_ink(ink: Ink) -> bool {
    let min = ink[0].min(ink[1]).min(ink[2]);
    let max = ink[0].max(ink[1]).max(ink[2]);
    min >= NEAR_WHITE && max - min <= INK_TINT
}

/// Relative luminance of an sRGB colour (0 black, 1 white).
fn luminance(ink: Ink) -> f32 {
    0.2126 * linear(ink[0]) + 0.7152 * linear(ink[1]) + 0.0722 * linear(ink[2])
}

/// Linear-light value of one sRGB channel.
fn linear(channel: u8) -> f32 {
    let c = f32::from(channel) / 255.;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// One sRGB channel from its linear-light value.
fn encode(value: f32) -> u8 {
    let c = value.clamp(0., 1.);
    let c = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1. / 2.4) - 0.055
    };
    (c * 255.).round() as u8
}

fn escape_xml(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Applies a `[a b c d e f]` matrix to a point.
fn apply(m: [f64; 6], p: Point) -> Point {
    [
        m[0] * p[0] + m[2] * p[1] + m[4],
        m[1] * p[0] + m[3] * p[1] + m[5],
    ]
}

/// Applies only the linear part of a matrix, for directions.
fn direction(m: [f64; 6], d: Point) -> Point {
    [m[0] * d[0] + m[2] * d[1], m[1] * d[0] + m[3] * d[1]]
}

fn compose(outer: [f64; 6], inner: [f64; 6]) -> [f64; 6] {
    [
        outer[0] * inner[0] + outer[2] * inner[1],
        outer[1] * inner[0] + outer[3] * inner[1],
        outer[0] * inner[2] + outer[2] * inner[3],
        outer[1] * inner[2] + outer[3] * inner[3],
        outer[0] * inner[4] + outer[2] * inner[5] + outer[4],
        outer[1] * inner[4] + outer[3] * inner[5] + outer[5],
    ]
}

fn invert(m: [f64; 6]) -> Option<[f64; 6]> {
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-12 {
        return None;
    }
    let a = m[3] / det;
    let b = -m[1] / det;
    let c = -m[2] / det;
    let d = m[0] / det;
    Some([a, b, c, d, -(a * m[4] + c * m[5]), -(b * m[4] + d * m[5])])
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::cad::{Block, Extents};

    fn drawing(root: Vec<Item>, blocks: Vec<Block>) -> Drawing {
        Drawing {
            version: "AC1009".into(),
            extents: Some(Extents {
                min: [0., 0.],
                max: [100., 50.],
            }),
            root,
            blocks,
            skipped: 0,
            truncated: false,
        }
    }

    #[test]
    fn paper_near_white_ink_and_colours() {
        let svg = drawing(
            vec![
                Item::Path {
                    points: vec![[0., 0.], [100., 50.]],
                    ink: [255, 255, 255],
                    fill: false,
                },
                Item::Path {
                    points: vec![[0., 50.], [100., 0.]],
                    ink: [255, 0, 0],
                    fill: false,
                },
                Item::Path {
                    points: vec![[0., 0.], [0., 50.]],
                    ink: [255, 255, 0],
                    fill: false,
                },
            ],
            Vec::new(),
        );
        let (svg, width, height) = drawing_svg(&svg).expect("svg");
        assert!(svg.contains("<rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/>"));
        assert!(
            svg.contains("stroke=\"#23262b\""),
            "the default ink is drawn dark"
        );
        assert!(
            svg.contains("stroke=\"#ff0000\""),
            "ink that already reads keeps its colour"
        );
        assert!(
            svg.contains("stroke=\"#7b7b00\""),
            "yellow is darkened instead of staying paper-light"
        );
        // 2048 long side plus the margin on both sides.
        assert_eq!(width, 2048 + 16);
        assert_eq!(height, 1024 + 16);
    }

    fn hex_ink(hex: &str) -> Ink {
        let digits = hex.trim_start_matches('#');
        [
            u8::from_str_radix(&digits[0..2], 16).expect("hex"),
            u8::from_str_radix(&digits[2..4], 16).expect("hex"),
            u8::from_str_radix(&digits[4..6], 16).expect("hex"),
        ]
    }

    /// The layer colours of a black-model-space drawing (the sample panel drawing has exactly
    /// yellow, red, green, magenta and white) read on the white sheet: light ones are darkened to
    /// the contrast they need and keep their hue.
    #[test]
    fn light_layer_colours_read_on_the_white_sheet() {
        for ink in [[255, 255, 0], [0, 255, 0], [0, 255, 255], [255, 0, 255]] {
            let drawn = hex_ink(&paper_ink(ink, false));
            let l = luminance(drawn);
            assert!(
                l <= STROKE_MAX_L + 0.002,
                "{ink:?} is drawn at luminance {l}"
            );
        }
        // Yellow stays yellow — equal red and green, no blue — just dark enough to see.
        let yellow = hex_ink(&paper_ink([255, 255, 0], false));
        assert_eq!((yellow[0], yellow[2]), (yellow[1], 0));

        // The same colour as a fill stays lighter than as a stroke: 3:1 for a large area.
        let stroke = hex_ink(&paper_ink([255, 255, 0], false));
        let fill = hex_ink(&paper_ink([255, 255, 0], true));
        assert!(fill[0] > stroke[0], "the fill's yellow is lighter");
        assert!((luminance(fill) - FILL_MAX_L).abs() < 0.01);
    }

    /// Ink that already reads on white is kept byte for byte: only the paper-light colours move.
    #[test]
    fn dark_ink_keeps_its_exact_colour() {
        for ink in [[0, 0, 0], [12, 34, 56], [255, 0, 0], [0, 0, 128]] {
            assert_eq!(
                paper_ink(ink, false),
                format!("#{:02x}{:02x}{:02x}", ink[0], ink[1], ink[2])
            );
        }
    }

    /// A window is cut out of the very bitmap frame the whole-sheet render uses, at the
    /// zoom's own scale.
    #[test]
    fn a_window_is_cut_from_the_bitmap_frame() {
        let doc = drawing(
            vec![Item::Path {
                points: vec![[0., 0.], [100., 50.]],
                ink: [0, 0, 0],
                fill: false,
            }],
            Vec::new(),
        );
        let (svg, width, height) =
            drawing_svg_window(&doc, Some(([100, 50, 200, 100], 4.))).expect("svg");
        assert!(svg.contains("viewBox=\"100 50 200 100\""));
        assert!(svg.contains("width=\"800\" height=\"400\""));
        assert_eq!((width, height), (800, 400));
    }

    #[test]
    fn window_density_stays_within_the_bitmap_budget() {
        assert_eq!(window_density([0, 0, 100, 100], 4.), 4.);
        let capped = window_density([0, 0, 4_000, 4_000], 16.);
        assert!(capped < 16.);
        assert!(capped * 4_000. <= CAD_WINDOW_SIDE + 0.5);
        assert!((capped * 4_000.) * (capped * 4_000.) <= CAD_WINDOW_PIXELS * 1.001);
    }

    #[test]
    fn block_instances_are_conjugated_into_the_pixel_frame() {
        let block = Block {
            items: vec![Item::Path {
                points: vec![[0., 0.], [10., 0.]],
                ink: [0, 0, 0],
                fill: false,
            }],
            extents: Some(Extents {
                min: [0., 0.],
                max: [10., 0.],
            }),
        };
        let mut doc = drawing(
            vec![Item::Instance {
                block: 0,
                // Translate by (50, 25) in drawing units.
                matrix: [1., 0., 0., 1., 50., 25.],
            }],
            vec![block],
        );
        doc.extents = Some(Extents {
            min: [0., 0.],
            max: [100., 50.],
        });
        let (svg, _, _) = drawing_svg(&doc).expect("svg");
        assert!(svg.contains("<use href=\"#b0\" transform=\"matrix("));
        // The def is written in the pixel frame too, so the instance transform is conjugated:
        // F ∘ M ∘ F⁻¹ is a pure translation by the world offset scaled by F's linear part,
        // (50 · 20.48, 25 · −20.48) = (1024, −512).
        assert!(svg.contains(&format!("{:.2} {:.2})\"/>", 1024., -512.)));
    }

    #[test]
    fn text_is_escaped_and_tiny_text_is_dropped() {
        let text = Item::Text {
            origin: [0., 0.],
            u: [10., 0.],
            v: [0., 10.],
            text: "A&B <C>".into(),
            anchor: 0,
            baseline: 0,
            ink: [0, 0, 0],
        };
        let (svg, _, _) = drawing_svg(&drawing(vec![text], Vec::new())).expect("svg");
        assert!(svg.contains("A&amp;B &lt;C&gt;"));

        let tiny = Item::Text {
            origin: [0., 0.],
            u: [0.001, 0.],
            v: [0., 0.001],
            text: "tiny".into(),
            anchor: 0,
            baseline: 0,
            ink: [0, 0, 0],
        };
        let (svg, _, _) = drawing_svg(&drawing(vec![tiny], Vec::new())).expect("svg");
        assert!(!svg.contains("tiny"), "sub-pixel text is not written");
    }

    #[test]
    fn one_point_paths_become_crosses() {
        let point = Item::Path {
            points: vec![[50., 25.]],
            ink: [0, 0, 0],
            fill: false,
        };
        let (svg, _, _) = drawing_svg(&drawing(vec![point], Vec::new())).expect("svg");
        assert!(svg.contains("h4m-2 -2v4"));
    }
}
