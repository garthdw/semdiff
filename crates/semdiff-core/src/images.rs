//! Which files are images, by their extension.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Png,
    Jpeg,
    Gif,
    Webp,
    Svg,
}

impl Format {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Webp => "WebP",
            Self::Svg => "SVG",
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

/// Whether a side of `path` keeps its bytes for a preview.
pub(crate) fn previews(path: &str, bytes: &[u8]) -> bool {
    bytes.len() <= MAX_BYTES && format_of(path).is_some()
}

#[cfg(test)]
mod tests {
    use super::{Format, format_of};

    #[test]
    fn formats_come_from_the_extension_in_any_case() {
        assert_eq!(format_of("assets/Logo.PNG"), Some(Format::Png));
        assert_eq!(format_of("photo.jpeg"), Some(Format::Jpeg));
        assert_eq!(format_of("icon.svg"), Some(Format::Svg));
        assert_eq!(format_of("notes.txt"), None);
        assert_eq!(format_of("png"), None);
    }
}
