//! Previews of image files: decoding, and drawing as text rows either with
//! half blocks or as kitty graphics placed by Unicode placeholders.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "cells are at most `DIACRITICS.len()` a side, and colours and sizes are positive"
)]

use std::io::Cursor;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};
use resvg::{tiny_skia, usvg};
use xxhash_rust::xxh3::xxh3_64;

use crate::render::style::{Rgb, Theme};

/// How image files are previewed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImageMode {
    /// The header's stats only.
    #[default]
    Off,
    /// Truecolor `▀` cells, two pixels each: shows in any terminal or viewer.
    Blocks,
    /// Kitty graphics with Unicode placeholders, for kitty, Ghostty and a
    /// viewer that forwards the graphics commands.
    Kitty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Png,
    Jpeg,
    Gif,
    Webp,
    Svg,
}

impl Format {
    fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Webp => "WebP",
            Self::Svg => "SVG",
        }
    }

    fn raster(self) -> Option<ImageFormat> {
        match self {
            Self::Png => Some(ImageFormat::Png),
            Self::Jpeg => Some(ImageFormat::Jpeg),
            Self::Gif => Some(ImageFormat::Gif),
            Self::Webp => Some(ImageFormat::WebP),
            Self::Svg => None,
        }
    }
}

pub(crate) fn format_of(path: &str) -> Option<Format> {
    let extension = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some(Format::Png),
        "jpg" | "jpeg" => Some(Format::Jpeg),
        "gif" => Some(Format::Gif),
        "webp" => Some(Format::Webp),
        "svg" => Some(Format::Svg),
        _ => None,
    }
}

/// Larger images show as a plain binary file: each side is read whole to
/// find what it is, and again to render it.
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_SIDE: u32 = 16_384;

/// Whether a side of `path` keeps its bytes for a preview.
pub(crate) fn previews(path: &str, bytes: &[u8]) -> bool {
    bytes.len() <= MAX_BYTES && format_of(path).is_some()
}

/// Kitty pixel widths of a cell, twice as tall, from smallest to about a
/// Retina cell: as sharp as the screen shows, no more than it can.
const CELL_WIDTHS: [u32; 8] = [1, 2, 3, 4, 6, 8, 12, 16];
/// The most data an image sends, so that a preview stays quick to render on
/// each move through a diff.
const IMAGE_BUDGET: usize = 4 * 1024 * 1024;
const CHUNK: usize = 4096;

/// An image whose size is known; its pixels are decoded only to draw it, at
/// the size drawn.
pub(crate) struct Picture<'a> {
    pub(crate) format: Format,
    pub(crate) width: u32,
    pub(crate) height: u32,
    bytes: &'a [u8],
}

pub(crate) fn probe(bytes: &[u8], format: Format) -> Result<Picture<'_>> {
    let (width, height) = if let Some(raster) = format.raster() {
        let (decoder, orientation) = oriented_decoder(bytes, raster)?;
        let (width, height) = decoder.dimensions();
        if matches!(
            orientation,
            Orientation::Rotate90
                | Orientation::Rotate270
                | Orientation::Rotate90FlipH
                | Orientation::Rotate270FlipH
        ) {
            (height, width)
        } else {
            (width, height)
        }
    } else {
        // Without fonts text is left out, which does not change the size.
        let size = usvg::Tree::from_data(
            bytes,
            &usvg::Options::default(),
            &usvg::Resolvers::default(),
        )?
        .size();
        let round = |length: f32| (length.round() as u32).clamp(1, MAX_SIDE);
        (round(size.width()), round(size.height()))
    };
    ensure!(width > 0 && height > 0, "image has no area");
    Ok(Picture {
        format,
        width,
        height,
        bytes,
    })
}

/// A decoder for the image and how its EXIF data says to turn it: a phone's
/// portrait photo is stored sideways.
fn oriented_decoder(
    bytes: &[u8],
    format: ImageFormat,
) -> Result<(impl ImageDecoder + '_, Orientation)> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation()?;
    Ok((decoder, orientation))
}

/// The system's fonts, for SVG text: loading them takes a while, so once
/// per process and only when an SVG's text first needs a font.
static FONTS: LazyLock<usvg::FontdbResolver> = LazyLock::new(|| {
    usvg::FontdbResolver::new(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        install_generic_families(&mut fonts);
        fonts
    })
});

/// fontdb gives the generic families fonts of Windows and macOS. Where
/// those are missing, as on most Linux systems, each takes the first of its
/// candidates that is installed: usvg falls back to `serif`, and leaves out
/// text that no face matches.
fn install_generic_families(fonts: &mut usvg::fontdb::Database) {
    use usvg::fontdb::Family;
    let serif = ["DejaVu Serif", "Liberation Serif", "Noto Serif"];
    if let Some(family) = replacement(fonts, &Family::Serif, serif) {
        fonts.set_serif_family(family);
    }
    let sans_serif = ["DejaVu Sans", "Liberation Sans", "Noto Sans"];
    if let Some(family) = replacement(fonts, &Family::SansSerif, sans_serif) {
        fonts.set_sans_serif_family(family);
    }
    let monospace = ["DejaVu Sans Mono", "Liberation Mono", "Noto Sans Mono"];
    if let Some(family) = replacement(fonts, &Family::Monospace, monospace) {
        fonts.set_monospace_family(family);
    }
}

/// The first installed of `candidates`, if `generic`'s font is missing.
fn replacement<'a>(
    fonts: &usvg::fontdb::Database,
    generic: &usvg::fontdb::Family,
    candidates: [&'a str; 3],
) -> Option<&'a str> {
    let installed = |family: &str| {
        fonts
            .faces()
            .any(|face| face.families.iter().any(|(name, _)| name == family))
    };
    if installed(fonts.family_name(generic)) {
        return None;
    }
    candidates
        .into_iter()
        .find(|candidate| installed(candidate))
}

/// Commands that send images to the terminal, and the rows that show them.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Drawing {
    pub(crate) commands: Vec<String>,
    pub(crate) rows: Vec<String>,
}

impl Picture<'_> {
    /// `PNG 640×480`.
    pub(crate) fn describe(&self) -> String {
        format!("{} {}×{}", self.format.label(), self.width, self.height)
    }

    /// The largest box of cells within `max_columns` by `max_rows` that keeps
    /// the aspect ratio (a cell is twice as tall as wide), never larger than
    /// one cell per two pixels.
    pub(crate) fn cells(&self, max_columns: usize, max_rows: usize) -> (usize, usize) {
        let (width, height) = (f64::from(self.width), f64::from(self.height));
        let max_columns = max_columns.min(DIACRITICS.len());
        let max_rows = max_rows.min(DIACRITICS.len());
        let scale = (max_columns as f64 / width)
            .min(2.0 * max_rows as f64 / height)
            .min(1.0);
        let columns = ((width * scale).round() as usize).clamp(1, max_columns.max(1));
        let rows = ((height * scale / 2.0).ceil() as usize).clamp(1, max_rows.max(1));
        (columns, rows)
    }

    pub(crate) fn draw(
        &self,
        mode: ImageMode,
        columns: usize,
        rows: usize,
        theme: Theme,
    ) -> Result<Drawing> {
        match mode {
            ImageMode::Off => Ok(Drawing::default()),
            ImageMode::Blocks => Ok(Drawing {
                commands: Vec::new(),
                rows: self.half_blocks(columns, rows, theme)?,
            }),
            ImageMode::Kitty => self.kitty(columns, rows),
        }
    }

    /// The image decoded and scaled to `width` by `height` pixels.
    fn pixels(&self, width: u32, height: u32) -> Result<RgbaImage> {
        let Some(raster) = self.format.raster() else {
            return self.render_svg(width, height);
        };
        let (decoder, orientation) = oriented_decoder(self.bytes, raster)?;
        let mut image = DynamicImage::from_decoder(decoder)?;
        image.apply_orientation(orientation);
        let pixels = image.into_rgba8();
        Ok(if width <= pixels.width() && height <= pixels.height() {
            image::imageops::thumbnail(&pixels, width, height)
        } else {
            image::imageops::resize(&pixels, width, height, FilterType::Triangle)
        })
    }

    fn render_svg(&self, width: u32, height: u32) -> Result<RgbaImage> {
        let resolvers = usvg::Resolvers {
            font: &*FONTS,
            ..Default::default()
        };
        let tree = usvg::Tree::from_data(self.bytes, &usvg::Options::default(), &resolvers)?;
        let mut pixmap = tiny_skia::Pixmap::new(width, height).context("SVG has no area")?;
        let size = tree.size();
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(
                width as f32 / size.width(),
                height as f32 / size.height(),
            ),
            &mut pixmap.as_mut(),
        );
        let mut pixels = pixmap.take();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            if let [red, green, blue, alpha @ 1..=254] = pixel {
                let alpha = u32::from(*alpha);
                for channel in [red, green, blue] {
                    *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                }
            }
        }
        RgbaImage::from_raw(width, height, pixels).context("SVG pixels do not fit its size")
    }

    /// Rows of `columns` `▀` cells: the top pixel is the foreground, the
    /// bottom the background. Transparency shows as a checkerboard.
    fn half_blocks(&self, columns: usize, rows: usize, theme: Theme) -> Result<Vec<String>> {
        let pixels = self.pixels(columns as u32, rows as u32 * 2)?;
        let (light, dark) = match theme {
            Theme::Dark => (64.0, 48.0),
            Theme::Light => (255.0, 230.0),
        };
        let color = |x: u32, y: u32| {
            let [red, green, blue, alpha] = pixels.get_pixel(x, y).0;
            let checker = if (x / 4 + y / 4).is_multiple_of(2) {
                light
            } else {
                dark
            };
            let opacity = f64::from(alpha) / 255.0;
            let blend = |channel: u8| {
                (f64::from(channel) * opacity + checker * (1.0 - opacity)).round() as u8
            };
            Rgb(blend(red), blend(green), blend(blue))
        };
        Ok((0..rows as u32)
            .map(|row| {
                let mut line: String = (0..columns as u32)
                    .map(|column| {
                        format!(
                            "\x1b[{};{}m▀",
                            color(column, row * 2).sgr(3),
                            color(column, row * 2 + 1).sgr(4)
                        )
                    })
                    .collect();
                line.push_str("\x1b[0m");
                line
            })
            .collect())
    }

    /// The commands that send the image for a kitty virtual placement, and
    /// rows of placeholder cells that show it. The id is the cells'
    /// foreground colour, taken from the image's bytes and size: the same
    /// preview shown twice (staged and unstaged panes, a re-render) is one
    /// image to the terminal.
    fn kitty(&self, columns: usize, rows: usize) -> Result<Drawing> {
        let id = (xxh3_64(&[self.bytes, &columns.to_le_bytes(), &rows.to_le_bytes()].concat())
            as u32
            & 0xff_ffff)
            .max(1);
        let data = self.kitty_data(columns, rows)?;
        let chunks: Vec<&str> = data
            .as_bytes()
            .chunks(CHUNK)
            .map(std::str::from_utf8)
            .collect::<Result<_, _>>()?;
        let last = chunks.len().saturating_sub(1);
        let commands = chunks
            .iter()
            .enumerate()
            .map(|(index, chunk)| {
                let more = u8::from(index != last);
                if index == 0 {
                    format!(
                        "\x1b_Ga=T,U=1,f=100,q=2,i={id},c={columns},r={rows},m={more};{chunk}\x1b\\"
                    )
                } else {
                    format!("\x1b_Gm={more},q=2;{chunk}\x1b\\")
                }
            })
            .collect();
        let [_, red, green, blue] = id.to_be_bytes();
        let color = Rgb(red, green, blue).sgr(3);
        let rows = (0..rows)
            .map(|row| {
                let mut line = format!("\x1b[{color}m");
                let row_mark = DIACRITICS.get(row).context("too many rows")?;
                for column in 0..columns {
                    let column_mark = DIACRITICS.get(column).context("too many columns")?;
                    line.extend([PLACEHOLDER, *row_mark, *column_mark]);
                }
                line.push_str("\x1b[39m");
                Ok(line)
            })
            .collect::<Result<_>>()?;
        Ok(Drawing { commands, rows })
    }

    /// The image as base64 PNG, within `IMAGE_BUDGET`, at a whole
    /// number of pixels per cell: a cell that shows a fractional slice of
    /// the image leaves a seam at its edge. A raster gets no more pixels per
    /// cell than it has.
    fn kitty_data(&self, columns: usize, rows: usize) -> Result<String> {
        let needed = match self.format.raster() {
            Some(_) => self.width.div_ceil(columns as u32),
            None => u32::MAX,
        };
        let start = CELL_WIDTHS
            .iter()
            .position(|&width| width >= needed)
            .unwrap_or(CELL_WIDTHS.len() - 1);
        let mut largest = None;
        for &cell_width in CELL_WIDTHS.iter().take(start + 1).rev() {
            let (width, height) = (columns as u32 * cell_width, rows as u32 * cell_width * 2);
            let pixels = match &largest {
                None => largest.insert(self.pixels(width, height)?),
                Some(largest) => &image::imageops::thumbnail(largest, width, height),
            };
            let mut png = Vec::new();
            pixels.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)?;
            let data = STANDARD.encode(&png);
            if data.len() <= IMAGE_BUDGET || cell_width == 1 {
                return Ok(data);
            }
        }
        bail!("no cell size fits the image")
    }
}

/// `1.2 KiB`.
pub(crate) fn size_label(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
    }
}

const PLACEHOLDER: char = '\u{10EEEE}';

/// Kitty's row and column numbers for placeholder cells, in order
/// (`gen/rowcolumn-diacritics.txt` in kitty).
const DIACRITICS: [char; 297] = [
    '\u{0305}',
    '\u{030D}',
    '\u{030E}',
    '\u{0310}',
    '\u{0312}',
    '\u{033D}',
    '\u{033E}',
    '\u{033F}',
    '\u{0346}',
    '\u{034A}',
    '\u{034B}',
    '\u{034C}',
    '\u{0350}',
    '\u{0351}',
    '\u{0352}',
    '\u{0357}',
    '\u{035B}',
    '\u{0363}',
    '\u{0364}',
    '\u{0365}',
    '\u{0366}',
    '\u{0367}',
    '\u{0368}',
    '\u{0369}',
    '\u{036A}',
    '\u{036B}',
    '\u{036C}',
    '\u{036D}',
    '\u{036E}',
    '\u{036F}',
    '\u{0483}',
    '\u{0484}',
    '\u{0485}',
    '\u{0486}',
    '\u{0487}',
    '\u{0592}',
    '\u{0593}',
    '\u{0594}',
    '\u{0595}',
    '\u{0597}',
    '\u{0598}',
    '\u{0599}',
    '\u{059C}',
    '\u{059D}',
    '\u{059E}',
    '\u{059F}',
    '\u{05A0}',
    '\u{05A1}',
    '\u{05A8}',
    '\u{05A9}',
    '\u{05AB}',
    '\u{05AC}',
    '\u{05AF}',
    '\u{05C4}',
    '\u{0610}',
    '\u{0611}',
    '\u{0612}',
    '\u{0613}',
    '\u{0614}',
    '\u{0615}',
    '\u{0616}',
    '\u{0617}',
    '\u{0657}',
    '\u{0658}',
    '\u{0659}',
    '\u{065A}',
    '\u{065B}',
    '\u{065D}',
    '\u{065E}',
    '\u{06D6}',
    '\u{06D7}',
    '\u{06D8}',
    '\u{06D9}',
    '\u{06DA}',
    '\u{06DB}',
    '\u{06DC}',
    '\u{06DF}',
    '\u{06E0}',
    '\u{06E1}',
    '\u{06E2}',
    '\u{06E4}',
    '\u{06E7}',
    '\u{06E8}',
    '\u{06EB}',
    '\u{06EC}',
    '\u{0730}',
    '\u{0732}',
    '\u{0733}',
    '\u{0735}',
    '\u{0736}',
    '\u{073A}',
    '\u{073D}',
    '\u{073F}',
    '\u{0740}',
    '\u{0741}',
    '\u{0743}',
    '\u{0745}',
    '\u{0747}',
    '\u{0749}',
    '\u{074A}',
    '\u{07EB}',
    '\u{07EC}',
    '\u{07ED}',
    '\u{07EE}',
    '\u{07EF}',
    '\u{07F0}',
    '\u{07F1}',
    '\u{07F3}',
    '\u{0816}',
    '\u{0817}',
    '\u{0818}',
    '\u{0819}',
    '\u{081B}',
    '\u{081C}',
    '\u{081D}',
    '\u{081E}',
    '\u{081F}',
    '\u{0820}',
    '\u{0821}',
    '\u{0822}',
    '\u{0823}',
    '\u{0825}',
    '\u{0826}',
    '\u{0827}',
    '\u{0829}',
    '\u{082A}',
    '\u{082B}',
    '\u{082C}',
    '\u{082D}',
    '\u{0951}',
    '\u{0953}',
    '\u{0954}',
    '\u{0F82}',
    '\u{0F83}',
    '\u{0F86}',
    '\u{0F87}',
    '\u{135D}',
    '\u{135E}',
    '\u{135F}',
    '\u{17DD}',
    '\u{193A}',
    '\u{1A17}',
    '\u{1A75}',
    '\u{1A76}',
    '\u{1A77}',
    '\u{1A78}',
    '\u{1A79}',
    '\u{1A7A}',
    '\u{1A7B}',
    '\u{1A7C}',
    '\u{1B6B}',
    '\u{1B6D}',
    '\u{1B6E}',
    '\u{1B6F}',
    '\u{1B70}',
    '\u{1B71}',
    '\u{1B72}',
    '\u{1B73}',
    '\u{1CD0}',
    '\u{1CD1}',
    '\u{1CD2}',
    '\u{1CDA}',
    '\u{1CDB}',
    '\u{1CE0}',
    '\u{1DC0}',
    '\u{1DC1}',
    '\u{1DC3}',
    '\u{1DC4}',
    '\u{1DC5}',
    '\u{1DC6}',
    '\u{1DC7}',
    '\u{1DC8}',
    '\u{1DC9}',
    '\u{1DCB}',
    '\u{1DCC}',
    '\u{1DD1}',
    '\u{1DD2}',
    '\u{1DD3}',
    '\u{1DD4}',
    '\u{1DD5}',
    '\u{1DD6}',
    '\u{1DD7}',
    '\u{1DD8}',
    '\u{1DD9}',
    '\u{1DDA}',
    '\u{1DDB}',
    '\u{1DDC}',
    '\u{1DDD}',
    '\u{1DDE}',
    '\u{1DDF}',
    '\u{1DE0}',
    '\u{1DE1}',
    '\u{1DE2}',
    '\u{1DE3}',
    '\u{1DE4}',
    '\u{1DE5}',
    '\u{1DE6}',
    '\u{1DFE}',
    '\u{20D0}',
    '\u{20D1}',
    '\u{20D4}',
    '\u{20D5}',
    '\u{20D6}',
    '\u{20D7}',
    '\u{20DB}',
    '\u{20DC}',
    '\u{20E1}',
    '\u{20E7}',
    '\u{20E9}',
    '\u{20F0}',
    '\u{2CEF}',
    '\u{2CF0}',
    '\u{2CF1}',
    '\u{2DE0}',
    '\u{2DE1}',
    '\u{2DE2}',
    '\u{2DE3}',
    '\u{2DE4}',
    '\u{2DE5}',
    '\u{2DE6}',
    '\u{2DE7}',
    '\u{2DE8}',
    '\u{2DE9}',
    '\u{2DEA}',
    '\u{2DEB}',
    '\u{2DEC}',
    '\u{2DED}',
    '\u{2DEE}',
    '\u{2DEF}',
    '\u{2DF0}',
    '\u{2DF1}',
    '\u{2DF2}',
    '\u{2DF3}',
    '\u{2DF4}',
    '\u{2DF5}',
    '\u{2DF6}',
    '\u{2DF7}',
    '\u{2DF8}',
    '\u{2DF9}',
    '\u{2DFA}',
    '\u{2DFB}',
    '\u{2DFC}',
    '\u{2DFD}',
    '\u{2DFE}',
    '\u{2DFF}',
    '\u{A66F}',
    '\u{A67C}',
    '\u{A67D}',
    '\u{A6F0}',
    '\u{A6F1}',
    '\u{A8E0}',
    '\u{A8E1}',
    '\u{A8E2}',
    '\u{A8E3}',
    '\u{A8E4}',
    '\u{A8E5}',
    '\u{A8E6}',
    '\u{A8E7}',
    '\u{A8E8}',
    '\u{A8E9}',
    '\u{A8EA}',
    '\u{A8EB}',
    '\u{A8EC}',
    '\u{A8ED}',
    '\u{A8EE}',
    '\u{A8EF}',
    '\u{A8F0}',
    '\u{A8F1}',
    '\u{AAB0}',
    '\u{AAB2}',
    '\u{AAB3}',
    '\u{AAB7}',
    '\u{AAB8}',
    '\u{AABE}',
    '\u{AABF}',
    '\u{AAC1}',
    '\u{FE20}',
    '\u{FE21}',
    '\u{FE22}',
    '\u{FE23}',
    '\u{FE24}',
    '\u{FE25}',
    '\u{FE26}',
    '\u{10A0F}',
    '\u{10A38}',
    '\u{1D185}',
    '\u{1D186}',
    '\u{1D187}',
    '\u{1D188}',
    '\u{1D189}',
    '\u{1D1AA}',
    '\u{1D1AB}',
    '\u{1D1AC}',
    '\u{1D1AD}',
    '\u{1D242}',
    '\u{1D243}',
    '\u{1D244}',
];

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn png(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Result<Vec<u8>> {
        let image = RgbaImage::from_fn(width, height, |x, y| Rgba(pixel(x, y)));
        let mut bytes = Vec::new();
        image.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)?;
        Ok(bytes)
    }

    fn blocks(picture: &Picture, columns: usize, rows: usize) -> Result<Vec<String>> {
        Ok(picture
            .draw(ImageMode::Blocks, columns, rows, Theme::Dark)?
            .rows)
    }

    #[test]
    fn formats_come_from_the_extension_in_any_case() {
        assert_eq!(format_of("assets/Logo.PNG"), Some(Format::Png));
        assert_eq!(format_of("photo.jpeg"), Some(Format::Jpeg));
        assert_eq!(format_of("icon.svg"), Some(Format::Svg));
        assert_eq!(format_of("notes.txt"), None);
        assert_eq!(format_of("png"), None);
    }

    #[test]
    fn a_picture_fits_its_cells_keeping_its_aspect_and_never_grows() -> Result<()> {
        let bytes = png(640, 480, |_, _| [0, 0, 0, 255])?;
        let wide = probe(&bytes, Format::Png)?;
        assert_eq!(wide.describe(), "PNG 640×480");
        assert_eq!(wide.cells(80, 16), (43, 16));
        assert_eq!(wide.cells(20, 16), (20, 8));
        let bytes = png(4, 2, |_, _| [0, 0, 0, 255])?;
        assert_eq!(probe(&bytes, Format::Png)?.cells(80, 16), (4, 1));
        Ok(())
    }

    #[test]
    fn half_blocks_draw_the_top_pixel_over_the_bottom_one() -> Result<()> {
        let bytes = png(1, 2, |_, y| {
            if y == 0 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            }
        })?;
        assert_eq!(
            blocks(&probe(&bytes, Format::Png)?, 1, 1)?,
            ["\x1b[38;2;255;0;0;48;2;0;0;255m▀\x1b[0m"]
        );
        Ok(())
    }

    #[test]
    fn transparency_shows_the_checkerboard() -> Result<()> {
        let bytes = png(1, 2, |_, _| [255, 0, 0, 0])?;
        assert_eq!(
            blocks(&probe(&bytes, Format::Png)?, 1, 1)?,
            ["\x1b[38;2;64;64;64;48;2;64;64;64m▀\x1b[0m"]
        );
        Ok(())
    }

    #[test]
    fn kitty_rows_are_placeholders_coloured_with_the_image_id() -> Result<()> {
        let bytes = png(4, 4, |_, _| [0, 128, 0, 255])?;
        let picture = probe(&bytes, Format::Png)?;
        let kitty = picture.draw(ImageMode::Kitty, 2, 2, Theme::Dark)?;
        let [command] = kitty.commands.as_slice() else {
            panic!("{:?}", kitty.commands);
        };
        assert!(
            command.starts_with("\x1b_Ga=T,U=1,f=100,q=2,i="),
            "{command:?}"
        );
        assert!(command.contains(",c=2,r=2,m=0;"), "{command:?}");
        assert_eq!(kitty.rows.len(), 2);
        let second = kitty.rows.get(1).context("one row")?;
        assert!(second.starts_with("\x1b[38;2;"), "{second:?}");
        assert!(second.ends_with("\x1b[39m"));
        let marks: Vec<char> = second
            .chars()
            .skip_while(|&character| character != PLACEHOLDER)
            .take(6)
            .collect();
        assert_eq!(
            marks,
            [
                PLACEHOLDER,
                '\u{030D}',
                '\u{0305}',
                PLACEHOLDER,
                '\u{030D}',
                '\u{030D}'
            ]
        );
        // The id stays the same for the same image and box.
        assert_eq!(picture.draw(ImageMode::Kitty, 2, 2, Theme::Dark)?, kitty);
        Ok(())
    }

    #[test]
    fn a_kitty_image_has_whole_pixels_per_cell() -> Result<()> {
        // At its own size, 160×120 over 13 by 7 cells is 12.3 by 17.1
        // pixels a cell.
        let bytes = png(160, 120, |x, _| [x as u8, 0, 0, 255])?;
        let kitty = probe(&bytes, Format::Png)?.draw(ImageMode::Kitty, 13, 7, Theme::Dark)?;
        let data: String = kitty
            .commands
            .iter()
            .filter_map(|command| command.split_once(';'))
            .map(|(_, rest)| rest.trim_end_matches("\x1b\\"))
            .collect();
        let sent = image::load_from_memory(&STANDARD.decode(data)?)?;
        // 160 / 13 columns needs 13 pixels a cell: the next width is 16.
        assert_eq!((sent.width(), sent.height()), (13 * 16, 7 * 32));
        Ok(())
    }

    #[test]
    fn a_large_image_is_sent_as_one_transmission_in_chunks() -> Result<()> {
        let noise = |x: u32, y: u32| {
            let [red, green, blue, ..] =
                xxh3_64(&[x, y].map(u32::to_le_bytes).concat()).to_le_bytes();
            [red, green, blue, 255]
        };
        let bytes = png(1200, 1200, noise)?;
        let kitty = probe(&bytes, Format::Png)?.draw(ImageMode::Kitty, 32, 16, Theme::Dark)?;
        let more: Vec<&str> = kitty
            .commands
            .iter()
            .filter_map(|command| {
                let (control, _) = command.strip_prefix("\x1b_G")?.split_once(';')?;
                control.split(',').find_map(|key| key.strip_prefix("m="))
            })
            .collect();
        assert!(more.len() > 2, "{more:?}");
        assert!(
            more.iter().rev().skip(1).all(|more| *more == "1"),
            "{more:?}"
        );
        assert_eq!(more.last(), Some(&"0"));
        assert!(kitty.commands.concat().len() <= IMAGE_BUDGET + kitty.commands.len() * 64);
        Ok(())
    }

    #[test]
    fn a_photo_is_turned_as_its_exif_orientation_says() -> Result<()> {
        use image::ImageEncoder;
        use image::codecs::png::PngEncoder;
        // Stored 2 wide, 1 tall: red then blue. EXIF orientation 6 turns it a
        // quarter clockwise, red on top.
        let stored = RgbaImage::from_fn(2, 1, |x, _| {
            Rgba(if x == 0 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            })
        });
        let exif = [
            b"MM\0*\0\0\0\x08\0\x01".as_slice(),
            &[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0],
            &[0, 0, 0, 0],
        ]
        .concat();
        let mut bytes = Vec::new();
        let mut encoder = PngEncoder::new(&mut bytes);
        encoder.set_exif_metadata(exif)?;
        encoder.write_image(&stored, 2, 1, image::ExtendedColorType::Rgba8)?;
        let picture = probe(&bytes, Format::Png)?;
        assert_eq!(picture.describe(), "PNG 1×2");
        assert_eq!(
            blocks(&picture, 1, 1)?,
            ["\x1b[38;2;255;0;0;48;2;0;0;255m▀\x1b[0m"]
        );
        Ok(())
    }

    #[test]
    fn an_svg_has_its_own_size_and_is_drawn() -> Result<()> {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="12"><rect width="24" height="12" fill="#00ff00"/></svg>"##;
        let picture = probe(svg, Format::Svg)?;
        assert_eq!(picture.describe(), "SVG 24×12");
        assert_eq!(
            blocks(&picture, 1, 1)?,
            ["\x1b[38;2;0;255;0;48;2;0;255;0m▀\x1b[0m"]
        );
        Ok(())
    }

    #[test]
    fn svg_text_is_drawn_with_the_system_fonts() -> Result<()> {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><text x="0" y="16" font-size="16">Hi</text></svg>"#;
        let pixels = probe(svg, Format::Svg)?.render_svg(40, 20)?;
        assert!(pixels.pixels().any(|pixel| pixel.0[3] > 0));
        Ok(())
    }

    #[test]
    fn broken_bytes_are_no_picture() {
        assert!(probe(b"not a png", Format::Png).is_err());
        assert!(probe(b"<svg", Format::Svg).is_err());
    }

    #[test]
    fn sizes_read_in_binary_units() {
        assert_eq!(size_label(512), "512 B");
        assert_eq!(size_label(12_595), "12.3 KiB");
        assert_eq!(size_label(3 * 1_048_576), "3.0 MiB");
    }
}
