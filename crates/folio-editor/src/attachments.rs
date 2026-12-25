use std::path::Path;

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, Weight, Wrap};
use folio_core::{AttachmentDisplay, AttachmentId, human_readable_size};
use tiny_skia::{
    Color, FillRule, FilterQuality, Paint, PathBuilder, Pixmap, SpreadMode, Transform,
};

use crate::layout::RectF;
use crate::renderer::{fill_rounded_rect, rasterize_buffer, rounded_rect_path, stroke_rounded_rect};
use crate::theme::{EditorPalette, Rgba};

pub const ATTACHMENT_SPACING_BEFORE: f32 = 8.0;
pub const ATTACHMENT_SPACING_AFTER: f32 = 10.0;
pub const ATTACHMENT_IMAGE_MAX_W: f32 = 680.0;
pub const ATTACHMENT_IMAGE_MAX_H: f32 = 460.0;
pub const ATTACHMENT_CARD_HEIGHT: f32 = 68.0;
pub const ATTACHMENT_CARD_MAX_W: f32 = 460.0;
const CAPTION_GAP: f32 = 6.0;
const CAPTION_LINE_HEIGHT: f32 = 17.5;
const MENU_BTN_W: f32 = 30.0;
const MENU_BTN_H: f32 = 22.0;

/// Straight RGBA8 pixel buffer for an unlocked attachment preview thumbnail.
#[derive(Debug, Clone)]
pub struct AttachmentPreviewPixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Metadata + optional decoded preview pixels passed into `RichEditor` for rendering.
#[derive(Debug, Clone)]
pub struct AttachmentRenderData {
    pub id: AttachmentId,
    pub filename: String,
    pub mime_type: String,
    pub byte_size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_image: bool,
    pub preview: Option<AttachmentPreviewPixels>,
}

/// Hit-test result returned when clicking or hovering an attachment block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AttachmentHit {
    pub block_idx: usize,
    pub attachment_id: AttachmentId,
    pub is_image: bool,
    pub hit_menu_button: bool,
    pub screen_rect: RectF,
}

/// Cached layout and premultiplied pixel buffer for a single `BlockKind::Attachment`.
pub struct AttachmentBlockLayout {
    pub attachment_id: AttachmentId,
    pub display: AttachmentDisplay,
    pub is_image: bool,
    pub caption: Option<String>,
    pub content_rect: RectF,
    pub menu_btn_rect: RectF,
    pub caption_rect: Option<RectF>,
    pub preview_pixmap: Option<Pixmap>,
    pub ext_buffer: Option<Buffer>,
    pub caption_buffer: Option<Buffer>,
    pub card_title_buffer: Option<Buffer>,
    pub card_sub_buffer: Option<Buffer>,
    pub total_height: f32,
}

/// Builds the cached layout for an attachment block respecting aspect ratio, max width,
/// and caption height.
pub fn build_attachment_layout(
    attachment_id: AttachmentId,
    caption: Option<&str>,
    display: AttachmentDisplay,
    meta: Option<&AttachmentRenderData>,
    column_width: f32,
    font_system: &mut FontSystem,
    palette: EditorPalette,
) -> AttachmentBlockLayout {
    let is_image = meta.is_some_and(|m| m.is_image);
    let render_inline_image = display == AttachmentDisplay::Inline && is_image;
    let clean_caption = caption
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if render_inline_image {
        let info = meta.expect("is_image implies meta is Some");
        let max_w = column_width.clamp(120.0, ATTACHMENT_IMAGE_MAX_W);
        let max_h = ATTACHMENT_IMAGE_MAX_H;
        let nat_w = info
            .width
            .or_else(|| info.preview.as_ref().map(|p| p.width))
            .unwrap_or(400)
            .max(1) as f32;
        let nat_h = info
            .height
            .or_else(|| info.preview.as_ref().map(|p| p.height))
            .unwrap_or(260)
            .max(1) as f32;

        // Never upscale tiny images past 1x; preserve aspect ratio within max_w x max_h.
        let scale_fit = (max_w / nat_w).min(max_h / nat_h).min(1.0);
        let draw_w = (nat_w * scale_fit).max(96.0);
        let draw_h = (nat_h * scale_fit).max(64.0);

        let content_rect = RectF {
            x: 0.0,
            y: 0.0,
            width: draw_w,
            height: draw_h,
        };
        let menu_btn_rect = RectF {
            x: (draw_w - MENU_BTN_W - 8.0).max(4.0),
            y: 8.0,
            width: MENU_BTN_W,
            height: MENU_BTN_H,
        };

        let preview_pixmap = info.preview.as_ref().and_then(to_premultiplied_pixmap);

        let (caption_buffer, caption_rect, caption_h) = if let Some(ref cap) = clean_caption {
            let mut buf = Buffer::new(font_system, Metrics::new(12.5, CAPTION_LINE_HEIGHT));
            buf.set_wrap(Wrap::WordOrGlyph);
            buf.set_size(Some(draw_w), None);
            let attrs = Attrs::new()
                .family(Family::SansSerif)
                .color(palette.text_secondary.to_cosmic());
            buf.set_text(cap, &attrs, Shaping::Advanced, None);
            buf.shape_until_scroll(font_system, false);
            let ch = measure_buffer_height(&buf, CAPTION_LINE_HEIGHT);
            (
                Some(buf),
                Some(RectF {
                    x: 0.0,
                    y: draw_h + CAPTION_GAP,
                    width: draw_w,
                    height: ch,
                }),
                CAPTION_GAP + ch,
            )
        } else {
            (None, None, 0.0)
        };

        let card_sub_buffer = if preview_pixmap.is_none() {
            let mut buf = Buffer::new(font_system, Metrics::new(12.5, 18.0));
            let attrs = Attrs::new()
                .family(Family::SansSerif)
                .color(palette.text_secondary.to_cosmic());
            buf.set_text(&info.filename, &attrs, Shaping::Advanced, None);
            buf.shape_until_scroll(font_system, false);
            Some(buf)
        } else {
            None
        };

        return AttachmentBlockLayout {
            attachment_id,
            display,
            is_image: true,
            caption: clean_caption,
            content_rect,
            menu_btn_rect,
            caption_rect,
            preview_pixmap,
            ext_buffer: None,
            caption_buffer,
            card_title_buffer: None,
            card_sub_buffer,
            total_height: draw_h + caption_h,
        };
    }

    // Apple-Notes-style rounded file attachment card.
    let card_w = column_width.clamp(200.0, ATTACHMENT_CARD_MAX_W);
    let card_h = ATTACHMENT_CARD_HEIGHT;
    let content_rect = RectF {
        x: 0.0,
        y: 0.0,
        width: card_w,
        height: card_h,
    };
    let menu_btn_rect = RectF {
        x: card_w - MENU_BTN_W - 12.0,
        y: (card_h - MENU_BTN_H) * 0.5,
        width: MENU_BTN_W,
        height: MENU_BTN_H,
    };

    let filename = meta.map_or("Attachment", |m| m.filename.as_str());
    let title_text = clean_caption.as_deref().unwrap_or(filename);
    let subtitle_text = meta.map_or_else(
        || "Loading attachment…".to_string(),
        |m| {
            let size = human_readable_size(m.byte_size);
            if clean_caption.is_some() && clean_caption.as_deref() != Some(m.filename.as_str()) {
                format!("{} · {size}", m.filename)
            } else {
                let kind_label = file_kind_label(&m.filename, &m.mime_type);
                format!("{kind_label} · {size}")
            }
        },
    );

    let text_max_w = (card_w - 68.0 - 48.0).max(80.0);

    let mut card_title_buffer = Buffer::new(font_system, Metrics::new(13.5, 19.0));
    card_title_buffer.set_wrap(Wrap::WordOrGlyph);
    card_title_buffer.set_size(Some(text_max_w), None);
    let title_attrs = Attrs::new()
        .family(Family::SansSerif)
        .weight(Weight::SEMIBOLD)
        .color(palette.text_primary.to_cosmic());
    card_title_buffer.set_text(title_text, &title_attrs, Shaping::Advanced, None);
    card_title_buffer.shape_until_scroll(font_system, false);

    let mut card_sub_buffer = Buffer::new(font_system, Metrics::new(12.0, 17.0));
    card_sub_buffer.set_wrap(Wrap::None);
    card_sub_buffer.set_size(Some(text_max_w), None);
    let sub_attrs = Attrs::new()
        .family(Family::SansSerif)
        .color(palette.text_secondary.to_cosmic());
    card_sub_buffer.set_text(&subtitle_text, &sub_attrs, Shaping::Advanced, None);
    card_sub_buffer.shape_until_scroll(font_system, false);

    let ext_label = file_badge_ext(filename, meta.map_or("", |m| m.mime_type.as_str()));
    let mut ext_buffer = Buffer::new(font_system, Metrics::new(10.0, 13.0));
    let ext_attrs = Attrs::new()
        .family(Family::SansSerif)
        .weight(Weight::BOLD)
        .color(palette.tag_text.to_cosmic());
    ext_buffer.set_text(&ext_label, &ext_attrs, Shaping::Advanced, None);
    ext_buffer.shape_until_scroll(font_system, false);

    AttachmentBlockLayout {
        attachment_id,
        display,
        is_image,
        caption: clean_caption,
        content_rect,
        menu_btn_rect,
        caption_rect: None,
        preview_pixmap: None,
        ext_buffer: Some(ext_buffer),
        caption_buffer: None,
        card_title_buffer: Some(card_title_buffer),
        card_sub_buffer: Some(card_sub_buffer),
        total_height: card_h,
    }
}

/// Renders an inline image or rounded file card onto the `tiny-skia` canvas.
#[allow(clippy::too_many_arguments)]
pub fn render_attachment_block(
    att: &AttachmentBlockLayout,
    origin_x: f32,
    origin_y_doc: f32,
    scroll_y: f32,
    scale: f32,
    palette: EditorPalette,
    selected: bool,
    font_system: &mut FontSystem,
    swash_cache: &mut SwashCache,
    pixmap: &mut Pixmap,
) {
    let screen_rect = RectF {
        x: origin_x + att.content_rect.x,
        y: origin_y_doc - scroll_y + att.content_rect.y,
        width: att.content_rect.width,
        height: att.content_rect.height,
    };
    let menu_screen = RectF {
        x: origin_x + att.menu_btn_rect.x,
        y: origin_y_doc - scroll_y + att.menu_btn_rect.y,
        width: att.menu_btn_rect.width,
        height: att.menu_btn_rect.height,
    };
    let border_col = if selected {
        palette.attachment_selected_border
    } else {
        palette.attachment_card_border
    };
    let border_w = if selected { 2.0 } else { 1.0 };

    if att.display == AttachmentDisplay::Inline && att.is_image {
        if let Some(ref img_pix) = att.preview_pixmap {
            fill_rounded_image(pixmap, screen_rect, 12.0, scale, img_pix);
        } else {
            fill_rounded_rect(pixmap, screen_rect, 12.0, scale, palette.attachment_card_bg);
            if let Some(ref sub) = att.card_sub_buffer {
                rasterize_buffer(
                    sub,
                    font_system,
                    swash_cache,
                    pixmap,
                    screen_rect.x + 16.0,
                    screen_rect.y + screen_rect.height * 0.5 - 9.0,
                    scale,
                    palette.text_secondary,
                );
            }
        }
        stroke_rounded_rect(pixmap, screen_rect, 12.0, border_w, scale, border_col);

        // Subtle translucent glass menu pill (`•••`) in the top-right corner.
        let pill_bg = if palette.dark {
            Rgba::from_rgba(0x1e, 0x1e, 0x22, 0xc8)
        } else {
            Rgba::from_rgba(0xff, 0xff, 0xff, 0xd4)
        };
        fill_rounded_rect(pixmap, menu_screen, 11.0, scale, pill_bg);
        stroke_rounded_rect(
            pixmap,
            menu_screen,
            11.0,
            0.75,
            scale,
            palette.attachment_card_border,
        );
        draw_three_dots(pixmap, menu_screen, scale, palette.text_primary);

        if let (Some(cap_buf), Some(cap_rect)) = (&att.caption_buffer, att.caption_rect) {
            rasterize_buffer(
                cap_buf,
                font_system,
                swash_cache,
                pixmap,
                origin_x + cap_rect.x,
                origin_y_doc - scroll_y + cap_rect.y,
                scale,
                palette.text_secondary,
            );
        }
        return;
    }

    // Apple-Notes-style rounded file card.
    fill_rounded_rect(pixmap, screen_rect, 12.0, scale, palette.attachment_card_bg);
    stroke_rounded_rect(pixmap, screen_rect, 12.0, border_w, scale, border_col);

    // Left 44x44 file badge.
    let badge_rect = RectF {
        x: screen_rect.x + 12.0,
        y: screen_rect.y + 12.0,
        width: 44.0,
        height: 44.0,
    };
    fill_rounded_rect(pixmap, badge_rect, 10.0, scale, palette.attachment_badge_bg);
    if let Some(ref ext_buf) = att.ext_buffer {
        let label_w = ext_buf
            .layout_runs()
            .flat_map(|r| r.glyphs.iter())
            .map(|g| g.x + g.w)
            .fold(0.0f32, f32::max);
        rasterize_buffer(
            ext_buf,
            font_system,
            swash_cache,
            pixmap,
            badge_rect.x + (badge_rect.width - label_w) * 0.5,
            badge_rect.y + (badge_rect.height - 13.0) * 0.5,
            scale,
            palette.tag_text,
        );
    }

    if let Some(ref title_buf) = att.card_title_buffer {
        rasterize_buffer(
            title_buf,
            font_system,
            swash_cache,
            pixmap,
            screen_rect.x + 68.0,
            screen_rect.y + 15.0,
            scale,
            palette.text_primary,
        );
    }
    if let Some(ref sub_buf) = att.card_sub_buffer {
        rasterize_buffer(
            sub_buf,
            font_system,
            swash_cache,
            pixmap,
            screen_rect.x + 68.0,
            screen_rect.y + 37.0,
            scale,
            palette.text_secondary,
        );
    }

    // Subtle right-side menu pill (`•••`).
    fill_rounded_rect(pixmap, menu_screen, 11.0, scale, palette.code_bg);
    draw_three_dots(pixmap, menu_screen, scale, palette.text_secondary);
}

fn fill_rounded_image(
    dst: &mut Pixmap,
    screen_rect: RectF,
    radius: f32,
    scale: f32,
    src_pixmap: &Pixmap,
) {
    let Some(path) = rounded_rect_path(screen_rect, radius, scale) else {
        return;
    };
    let sx = (screen_rect.width * scale) / (src_pixmap.width().max(1) as f32);
    let sy = (screen_rect.height * scale) / (src_pixmap.height().max(1) as f32);
    let transform = Transform::from_scale(sx, sy)
        .post_translate(screen_rect.x * scale, screen_rect.y * scale);
    let paint = Paint {
        shader: tiny_skia::Pattern::new(
            src_pixmap.as_ref(),
            SpreadMode::Pad,
            FilterQuality::Bilinear,
            1.0,
            transform,
        ),
        anti_alias: true,
        ..Default::default()
    };
    dst.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

fn draw_three_dots(pixmap: &mut Pixmap, rect: RectF, scale: f32, color: Rgba) {
    let cy = rect.y + rect.height * 0.5;
    let cx = rect.x + rect.width * 0.5;
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.r, color.g, color.b, color.a));
    paint.anti_alias = true;
    for dx in [-5.5f32, 0.0, 5.5] {
        if let Some(circle) = PathBuilder::from_circle((cx + dx) * scale, cy * scale, 1.55 * scale)
        {
            pixmap.fill_path(&circle, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
}

fn to_premultiplied_pixmap(preview: &AttachmentPreviewPixels) -> Option<Pixmap> {
    if preview.width == 0 || preview.height == 0 {
        return None;
    }
    let expected = (preview.width as usize)
        .checked_mul(preview.height as usize)?
        .checked_mul(4)?;
    if preview.rgba.len() != expected {
        return None;
    }
    let mut pixmap = Pixmap::new(preview.width, preview.height)?;
    let dst = pixmap.data_mut();
    let (src_chunks, _) = preview.rgba.as_chunks::<4>();
    let (dst_chunks, _) = dst.as_chunks_mut::<4>();
    for (src_px, dst_px) in src_chunks.iter().zip(dst_chunks.iter_mut()) {
        let a = u32::from(src_px[3]);
        if a == 255 {
            dst_px.copy_from_slice(src_px);
        } else if a == 0 {
            dst_px.fill(0);
        } else {
            dst_px[0] = ((u32::from(src_px[0]) * a + 127) / 255) as u8;
            dst_px[1] = ((u32::from(src_px[1]) * a + 127) / 255) as u8;
            dst_px[2] = ((u32::from(src_px[2]) * a + 127) / 255) as u8;
            dst_px[3] = a as u8;
        }
    }
    Some(pixmap)
}

fn measure_buffer_height(buffer: &Buffer, fallback: f32) -> f32 {
    let mut h = fallback;
    for run in buffer.layout_runs() {
        let bottom = run.line_top + run.line_height;
        if bottom > h {
            h = bottom;
        }
    }
    h
}

fn file_badge_ext(filename: &str, mime_type: &str) -> String {
    if let Some(ext) = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.len() <= 4)
    {
        return ext.to_ascii_uppercase();
    }
    match mime_type {
        "application/pdf" => "PDF",
        "application/zip" | "application/gzip" | "application/x-tar" => "ZIP",
        "text/plain" => "TXT",
        "text/markdown" => "MD",
        "application/json" => "JSON",
        _ => "FILE",
    }
    .to_string()
}

fn file_kind_label(filename: &str, mime_type: &str) -> String {
    if mime_type == "application/pdf" {
        return "PDF Document".to_string();
    }
    if matches!(
        mime_type,
        "application/zip" | "application/gzip" | "application/x-tar"
    ) {
        return "Archive".to_string();
    }
    if mime_type.starts_with("text/") {
        return "Text File".to_string();
    }
    if mime_type.starts_with("image/") {
        return "Image".to_string();
    }
    let ext = file_badge_ext(filename, mime_type);
    if ext == "FILE" {
        "File".to_string()
    } else {
        format!("{ext} File")
    }
}
