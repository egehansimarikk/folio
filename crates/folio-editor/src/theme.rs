use folio_core::{HighlightColor, TextStyle};

/// RGBA8 color used by the custom `tiny-skia` + `cosmic-text` editor canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn from_rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn to_cosmic(self) -> cosmic_text::Color {
        cosmic_text::Color::rgba(self.r, self.g, self.b, self.a)
    }

    pub fn to_tiny_skia(self) -> tiny_skia::Color {
        tiny_skia::Color::from_rgba8(self.r, self.g, self.b, self.a)
    }
}

/// Adaptive Light/Dark palette aligned pixel-for-pixel with Folio's Slint theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditorPalette {
    pub dark: bool,
    pub bg: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_placeholder: Rgba,
    pub caret: Rgba,
    pub selection_bg: Rgba,
    pub link: Rgba,
    pub code_bg: Rgba,
    pub code_border: Rgba,
    pub quote_bar: Rgba,
    pub quote_bg: Rgba,
    pub divider: Rgba,
    pub checkbox_ring: Rgba,
    pub checkbox_checked_bg: Rgba,
    pub checkbox_check: Rgba,
    pub find_match_bg: Rgba,
    pub find_active_bg: Rgba,
    pub find_active_border: Rgba,
    pub table_border: Rgba,
    pub table_header_bg: Rgba,
    pub table_active_cell_bg: Rgba,
    pub table_resize_bar: Rgba,
    pub tag_bg: Rgba,
    pub tag_border: Rgba,
    pub tag_text: Rgba,
    pub attachment_card_bg: Rgba,
    pub attachment_card_border: Rgba,
    pub attachment_badge_bg: Rgba,
    pub attachment_selected_border: Rgba,
}

impl EditorPalette {
    pub const fn light() -> Self {
        Self {
            dark: false,
            bg: Rgba::rgb(0xfc, 0xfc, 0xfb),
            text_primary: Rgba::rgb(0x1d, 0x1d, 0x1f),
            text_secondary: Rgba::rgb(0x68, 0x68, 0x6f),
            text_placeholder: Rgba::rgb(0x96, 0x96, 0x9e),
            caret: Rgba::rgb(0xd4, 0x96, 0x00),
            selection_bg: Rgba::from_rgba(0xf7, 0xdc, 0x88, 0xb8),
            link: Rgba::rgb(0xb8, 0x81, 0x00),
            code_bg: Rgba::rgb(0xf6, 0xf5, 0xf1),
            code_border: Rgba::rgb(0xe7, 0xe5, 0xde),
            quote_bar: Rgba::rgb(0xd4, 0x96, 0x00),
            quote_bg: Rgba::from_rgba(0xf7, 0xf4, 0xe8, 0x88),
            divider: Rgba::rgb(0xe5, 0xe3, 0xdc),
            checkbox_ring: Rgba::rgb(0xa0, 0xa0, 0xa8),
            checkbox_checked_bg: Rgba::rgb(0xd4, 0x96, 0x00),
            checkbox_check: Rgba::rgb(0xff, 0xff, 0xff),
            find_match_bg: Rgba::from_rgba(0xff, 0xdf, 0x64, 0x88),
            find_active_bg: Rgba::from_rgba(0xf5, 0x9e, 0x0b, 0xc8),
            find_active_border: Rgba::rgb(0xb8, 0x6c, 0x00),
            table_border: Rgba::rgb(0xe0, 0xde, 0xd6),
            table_header_bg: Rgba::rgb(0xf7, 0xf6, 0xf2),
            table_active_cell_bg: Rgba::from_rgba(0xd4, 0x96, 0x00, 0x14),
            table_resize_bar: Rgba::rgb(0xd4, 0x96, 0x00),
            tag_bg: Rgba::from_rgba(0xd4, 0x93, 0x00, 0x1a),
            tag_border: Rgba::from_rgba(0xd4, 0x93, 0x00, 0x42),
            tag_text: Rgba::rgb(0x9e, 0x6b, 0x00),
            attachment_card_bg: Rgba::rgb(0xf7, 0xf6, 0xf2),
            attachment_card_border: Rgba::rgb(0xe2, 0xe0, 0xd8),
            attachment_badge_bg: Rgba::from_rgba(0xd4, 0x93, 0x00, 0x1f),
            attachment_selected_border: Rgba::rgb(0xd4, 0x93, 0x00),
        }
    }

    pub const fn dark() -> Self {
        Self {
            dark: true,
            bg: Rgba::rgb(0x1a, 0x1a, 0x1c),
            text_primary: Rgba::rgb(0xf3, 0xf3, 0xf7),
            text_secondary: Rgba::rgb(0xa3, 0xa3, 0xad),
            text_placeholder: Rgba::rgb(0x6e, 0x6e, 0x78),
            caret: Rgba::rgb(0xf5, 0xc2, 0x11),
            selection_bg: Rgba::from_rgba(0x73, 0x5c, 0x1d, 0xd0),
            link: Rgba::rgb(0xf5, 0xc2, 0x11),
            code_bg: Rgba::rgb(0x23, 0x23, 0x28),
            code_border: Rgba::rgb(0x33, 0x33, 0x3a),
            quote_bar: Rgba::rgb(0xf5, 0xc2, 0x11),
            quote_bg: Rgba::from_rgba(0x2d, 0x29, 0x1d, 0x88),
            divider: Rgba::rgb(0x33, 0x33, 0x3a),
            checkbox_ring: Rgba::rgb(0x7c, 0x7c, 0x86),
            checkbox_checked_bg: Rgba::rgb(0xf5, 0xc2, 0x11),
            checkbox_check: Rgba::rgb(0x1a, 0x1a, 0x1c),
            find_match_bg: Rgba::from_rgba(0xa8, 0x85, 0x18, 0x85),
            find_active_bg: Rgba::from_rgba(0xe0, 0x95, 0x12, 0xd8),
            find_active_border: Rgba::rgb(0xff, 0xd6, 0x46),
            table_border: Rgba::rgb(0x35, 0x35, 0x3d),
            table_header_bg: Rgba::rgb(0x23, 0x23, 0x28),
            table_active_cell_bg: Rgba::from_rgba(0xf5, 0xc2, 0x11, 0x18),
            table_resize_bar: Rgba::rgb(0xf5, 0xc2, 0x11),
            tag_bg: Rgba::from_rgba(0xf5, 0xc2, 0x11, 0x24),
            tag_border: Rgba::from_rgba(0xf5, 0xc2, 0x11, 0x4c),
            tag_text: Rgba::rgb(0xf5, 0xc9, 0x3d),
            attachment_card_bg: Rgba::rgb(0x24, 0x24, 0x2a),
            attachment_card_border: Rgba::rgb(0x36, 0x36, 0x40),
            attachment_badge_bg: Rgba::from_rgba(0xf5, 0xc2, 0x11, 0x26),
            attachment_selected_border: Rgba::rgb(0xf5, 0xc2, 0x11),
        }
    }

    pub const fn for_dark_mode(dark: bool) -> Self {
        if dark { Self::dark() } else { Self::light() }
    }

    pub const fn highlight_fill(self, color: HighlightColor) -> Rgba {
        if self.dark {
            match color {
                HighlightColor::Yellow => Rgba::from_rgba(0x8a, 0x6d, 0x12, 0x99),
                HighlightColor::Green => Rgba::from_rgba(0x1f, 0x6b, 0x3a, 0x99),
                HighlightColor::Blue => Rgba::from_rgba(0x1f, 0x4f, 0x8a, 0x99),
                HighlightColor::Pink => Rgba::from_rgba(0x8a, 0x28, 0x58, 0x99),
                HighlightColor::Purple => Rgba::from_rgba(0x5b, 0x32, 0x8a, 0x99),
                HighlightColor::Orange => Rgba::from_rgba(0x8a, 0x4b, 0x18, 0x99),
            }
        } else {
            match color {
                HighlightColor::Yellow => Rgba::from_rgba(0xff, 0xe8, 0x78, 0xb8),
                HighlightColor::Green => Rgba::from_rgba(0xbb, 0xf0, 0xc6, 0xb8),
                HighlightColor::Blue => Rgba::from_rgba(0xbd, 0xde, 0xff, 0xb8),
                HighlightColor::Pink => Rgba::from_rgba(0xff, 0xc9, 0xe1, 0xb8),
                HighlightColor::Purple => Rgba::from_rgba(0xdf, 0xc9, 0xff, 0xb8),
                HighlightColor::Orange => Rgba::from_rgba(0xff, 0xd8, 0xb0, 0xb8),
            }
        }
    }
}

/// Typographic metrics for a text block style (in logical pixels).
#[derive(Debug, Clone, Copy)]
pub struct BlockMetrics {
    pub font_size: f32,
    pub line_height: f32,
    pub spacing_before: f32,
    pub spacing_after: f32,
    pub weight: cosmic_text::Weight,
    pub monospace: bool,
}

impl BlockMetrics {
    pub const fn for_style(style: TextStyle) -> Self {
        match style {
            TextStyle::Title => Self {
                font_size: 26.0,
                line_height: 35.0,
                spacing_before: 2.0,
                spacing_after: 10.0,
                weight: cosmic_text::Weight::BOLD,
                monospace: false,
            },
            TextStyle::Heading => Self {
                font_size: 20.0,
                line_height: 28.0,
                spacing_before: 10.0,
                spacing_after: 6.0,
                weight: cosmic_text::Weight::BOLD,
                monospace: false,
            },
            TextStyle::Subheading => Self {
                font_size: 17.0,
                line_height: 24.0,
                spacing_before: 6.0,
                spacing_after: 5.0,
                weight: cosmic_text::Weight::SEMIBOLD,
                monospace: false,
            },
            TextStyle::Body => Self {
                font_size: 15.0,
                line_height: 23.0,
                spacing_before: 0.0,
                spacing_after: 5.0,
                weight: cosmic_text::Weight::NORMAL,
                monospace: false,
            },
            TextStyle::Monospaced => Self {
                font_size: 13.5,
                line_height: 21.0,
                spacing_before: 2.0,
                spacing_after: 6.0,
                weight: cosmic_text::Weight::NORMAL,
                monospace: true,
            },
        }
    }
}
