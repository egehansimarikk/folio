use cosmic_text::{Attrs, Buffer, Family, Metrics, Shaping, SwashContent};
use folio_core::{Document, Selection, TextStyle};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect, Transform};

use crate::layout::{DocumentLayout, RectF};
use crate::theme::{BlockMetrics, EditorPalette, Rgba};

/// Rasterized RGBA8 viewport frame ready to upload to `slint::Image`.
#[derive(Debug, Clone)]
pub struct RenderedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba_bytes: Vec<u8>,
}

/// Renders the visible viewport of `doc` using `tiny-skia` and `cosmic-text`'s `SwashCache`.
///
/// Every pixel in the output buffer is composited over an opaque background (`alpha == 255`),
/// making the RGBA8 output directly compatible with `slint::SharedPixelBuffer<Rgba8Pixel>`.
#[allow(clippy::too_many_arguments)]
pub fn render_viewport(
    doc: &Document,
    layout: &mut DocumentLayout,
    palette: EditorPalette,
    selection: Selection,
    scroll_y: f32,
    viewport_width: f32,
    viewport_height: f32,
    scale_factor: f32,
    show_caret: bool,
    read_only: bool,
) -> Option<RenderedFrame> {
    let scale = scale_factor.clamp(0.5, 4.0);
    let phys_w = ((viewport_width * scale).round() as u32).clamp(1, 8192);
    let phys_h = ((viewport_height * scale).round() as u32).clamp(1, 8192);

    let mut pixmap = Pixmap::new(phys_w, phys_h)?;
    pixmap.fill(palette.bg.to_tiny_skia());

    let visible = layout.visible_block_range(scroll_y, viewport_height);
    let column_x = layout.column_x();

    // 1. Span highlight backgrounds (Phase 2B rich highlights render seamlessly already).
    let mut highlight_rects = Vec::new();
    for b_idx in visible.clone() {
        let decorations = layout.blocks[b_idx].decorations.clone();
        for dec in decorations {
            if let Some(hl) = dec.highlight {
                highlight_rects.clear();
                layout.range_rects_in_block(b_idx, dec.start, dec.end, &mut highlight_rects);
                let color = palette.highlight_fill(hl);
                for rect in &highlight_rects {
                    fill_rounded_rect(
                        &mut pixmap,
                        RectF {
                            x: rect.x,
                            y: rect.y - scroll_y,
                            width: rect.width,
                            height: rect.height,
                        },
                        3.0,
                        scale,
                        color,
                    );
                }
            }
        }
    }

    // 2. Selection highlight rectangles.
    if !selection.is_collapsed() {
        let sel_rects = layout.selection_rects(selection, visible.clone());
        for rect in sel_rects {
            fill_rounded_rect(
                &mut pixmap,
                RectF {
                    x: rect.x,
                    y: rect.y - scroll_y,
                    width: rect.width,
                    height: rect.height,
                },
                2.5,
                scale,
                palette.selection_bg,
            );
        }
    }

    // 3. Subtle "Title" placeholder when document is completely empty and editable.
    let doc_is_empty = doc.blocks.len() == 1 && layout.blocks.first().is_some_and(|b| b.text_len == 0);
    if doc_is_empty && !read_only {
        let title_metrics = BlockMetrics::for_style(TextStyle::Title);
        let text_y = layout.blocks.first().map_or(18.0, |b| b.text_y);
        let mut ph_buf = Buffer::new(
            &mut layout.font_system,
            Metrics::new(title_metrics.font_size, title_metrics.line_height),
        );
        let attrs = Attrs::new()
            .family(Family::SansSerif)
            .weight(title_metrics.weight)
            .color(palette.text_placeholder.to_cosmic());
        ph_buf.set_text("Title", &attrs, Shaping::Advanced, None);
        ph_buf.shape_until_scroll(&mut layout.font_system, false);
        rasterize_buffer(
            &ph_buf,
            &mut layout.font_system,
            &mut layout.swash_cache,
            &mut pixmap,
            column_x,
            text_y - scroll_y,
            scale,
            palette.text_placeholder,
        );
    }

    // 4. Visible text glyphs (HiDPI swash rasterization).
    for b_idx in visible.clone() {
        let text_y = layout.blocks[b_idx].text_y - scroll_y;
        // Borrow disjoint fields of DocumentLayout cleanly.
        let DocumentLayout {
            font_system,
            swash_cache,
            blocks,
            ..
        } = layout;
        rasterize_buffer(
            &blocks[b_idx].buffer,
            font_system,
            swash_cache,
            &mut pixmap,
            column_x,
            text_y,
            scale,
            palette.text_primary,
        );
    }

    // 5. Underline and strikethrough decorations.
    let mut dec_rects = Vec::new();
    for b_idx in visible {
        let decorations = layout.blocks[b_idx].decorations.clone();
        let font_size = layout.blocks[b_idx].metrics.font_size;
        for dec in decorations {
            if !dec.underline && !dec.strikethrough {
                continue;
            }
            dec_rects.clear();
            layout.range_rects_in_block(b_idx, dec.start, dec.end, &mut dec_rects);
            let stroke_color = if dec.is_link {
                palette.link
            } else {
                palette.text_primary
            };
            let thickness = (font_size * 0.07).clamp(1.0, 2.0);
            for rect in &dec_rects {
                if dec.underline {
                    let y = rect.y - scroll_y + rect.height * 0.84;
                    fill_rect(
                        &mut pixmap,
                        RectF {
                            x: rect.x,
                            y,
                            width: rect.width,
                            height: thickness,
                        },
                        scale,
                        stroke_color,
                    );
                }
                if dec.strikethrough {
                    let y = rect.y - scroll_y + rect.height * 0.50;
                    fill_rect(
                        &mut pixmap,
                        RectF {
                            x: rect.x,
                            y,
                            width: rect.width,
                            height: thickness,
                        },
                        scale,
                        stroke_color,
                    );
                }
            }
        }
    }

    // 6. Crisp Apple-Notes gold blinking caret.
    if show_caret && !read_only {
        let caret = layout.caret_rect(selection.head);
        let caret_y = caret.y - scroll_y;
        if caret_y + caret.height >= 0.0 && caret_y <= viewport_height {
            fill_rounded_rect(
                &mut pixmap,
                RectF {
                    x: caret.x - 0.5,
                    y: caret_y,
                    width: 2.0,
                    height: caret.height,
                },
                1.0,
                scale,
                palette.caret,
            );
        }
    }

    Some(RenderedFrame {
        width: phys_w,
        height: phys_h,
        rgba_bytes: pixmap.take(),
    })
}

#[allow(clippy::too_many_arguments)]
fn rasterize_buffer(
    buffer: &Buffer,
    font_system: &mut cosmic_text::FontSystem,
    swash_cache: &mut cosmic_text::SwashCache,
    pixmap: &mut Pixmap,
    origin_x: f32,
    origin_y: f32,
    scale: f32,
    fallback_color: Rgba,
) {
    let pix_w = pixmap.width() as i32;
    let pix_h = pixmap.height() as i32;
    let data = pixmap.data_mut();

    for run in buffer.layout_runs() {
        let baseline_y = (origin_y + run.line_y) * scale;
        let run_top_px = ((origin_y + run.line_top) * scale).floor() as i32;
        let run_bot_px = ((origin_y + run.line_top + run.line_height) * scale).ceil() as i32;
        if run_bot_px < 0 || run_top_px >= pix_h {
            continue;
        }

        for glyph in run.glyphs {
            let phys = glyph.physical((origin_x * scale, baseline_y), scale);
            let Some(image) = swash_cache.get_image(font_system, phys.cache_key) else {
                continue;
            };
            let img_w = image.placement.width as i32;
            let img_h = image.placement.height as i32;
            if img_w <= 0 || img_h <= 0 {
                continue;
            }

            let glyph_left = phys.x + image.placement.left;
            let glyph_top = phys.y - image.placement.top;

            let color = glyph.color_opt.map_or(fallback_color, |c| {
                Rgba::from_rgba(c.r(), c.g(), c.b(), c.a())
            });

            match image.content {
                SwashContent::Mask => {
                    blend_mask(
                        data,
                        pix_w,
                        pix_h,
                        glyph_left,
                        glyph_top,
                        img_w,
                        img_h,
                        &image.data,
                        color,
                    );
                }
                SwashContent::Color => {
                    blend_rgba(
                        data,
                        pix_w,
                        pix_h,
                        glyph_left,
                        glyph_top,
                        img_w,
                        img_h,
                        &image.data,
                    );
                }
                SwashContent::SubpixelMask => {
                    blend_subpixel_mask(
                        data,
                        pix_w,
                        pix_h,
                        glyph_left,
                        glyph_top,
                        img_w,
                        img_h,
                        &image.data,
                        color,
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_mask(
    dst: &mut [u8],
    dst_w: i32,
    dst_h: i32,
    x0: i32,
    y0: i32,
    src_w: i32,
    src_h: i32,
    mask: &[u8],
    color: Rgba,
) {
    let start_y = (-y0).max(0);
    let end_y = src_h.min(dst_h - y0);
    let start_x = (-x0).max(0);
    let end_x = src_w.min(dst_w - x0);
    if start_y >= end_y || start_x >= end_x {
        return;
    }

    let color_a = u32::from(color.a);
    let sr = u32::from(color.r);
    let sg = u32::from(color.g);
    let sb = u32::from(color.b);

    for sy in start_y..end_y {
        let dy = (y0 + sy) as usize;
        let src_row = (sy * src_w) as usize;
        let dst_row = dy * (dst_w as usize);
        for sx in start_x..end_x {
            let coverage = u32::from(mask[src_row + sx as usize]);
            if coverage == 0 {
                continue;
            }
            let alpha = (coverage * color_a + 127) / 255;
            if alpha == 0 {
                continue;
            }
            let idx = (dst_row + (x0 + sx) as usize) * 4;
            if alpha == 255 {
                dst[idx] = color.r;
                dst[idx + 1] = color.g;
                dst[idx + 2] = color.b;
                dst[idx + 3] = 255;
            } else {
                let inv = 255 - alpha;
                dst[idx] = ((sr * alpha + u32::from(dst[idx]) * inv + 127) / 255) as u8;
                dst[idx + 1] = ((sg * alpha + u32::from(dst[idx + 1]) * inv + 127) / 255) as u8;
                dst[idx + 2] = ((sb * alpha + u32::from(dst[idx + 2]) * inv + 127) / 255) as u8;
                dst[idx + 3] = 255;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_subpixel_mask(
    dst: &mut [u8],
    dst_w: i32,
    dst_h: i32,
    x0: i32,
    y0: i32,
    src_w: i32,
    src_h: i32,
    mask: &[u8],
    color: Rgba,
) {
    let start_y = (-y0).max(0);
    let end_y = src_h.min(dst_h - y0);
    let start_x = (-x0).max(0);
    let end_x = src_w.min(dst_w - x0);
    if start_y >= end_y || start_x >= end_x {
        return;
    }

    let sr = u32::from(color.r);
    let sg = u32::from(color.g);
    let sb = u32::from(color.b);

    for sy in start_y..end_y {
        let dy = (y0 + sy) as usize;
        let src_row = (sy * src_w) as usize;
        let dst_row = dy * (dst_w as usize);
        for sx in start_x..end_x {
            let m_idx = (src_row + sx as usize) * 3;
            let ar = u32::from(mask[m_idx]);
            let ag = u32::from(mask[m_idx + 1]);
            let ab = u32::from(mask[m_idx + 2]);
            if (ar | ag | ab) == 0 {
                continue;
            }
            let idx = (dst_row + (x0 + sx) as usize) * 4;
            dst[idx] = ((sr * ar + u32::from(dst[idx]) * (255 - ar) + 127) / 255) as u8;
            dst[idx + 1] = ((sg * ag + u32::from(dst[idx + 1]) * (255 - ag) + 127) / 255) as u8;
            dst[idx + 2] = ((sb * ab + u32::from(dst[idx + 2]) * (255 - ab) + 127) / 255) as u8;
            dst[idx + 3] = 255;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_rgba(
    dst: &mut [u8],
    dst_w: i32,
    dst_h: i32,
    x0: i32,
    y0: i32,
    src_w: i32,
    src_h: i32,
    src: &[u8],
) {
    let start_y = (-y0).max(0);
    let end_y = src_h.min(dst_h - y0);
    let start_x = (-x0).max(0);
    let end_x = src_w.min(dst_w - x0);
    if start_y >= end_y || start_x >= end_x {
        return;
    }

    for sy in start_y..end_y {
        let dy = (y0 + sy) as usize;
        let src_row = (sy * src_w) as usize;
        let dst_row = dy * (dst_w as usize);
        for sx in start_x..end_x {
            let s_idx = (src_row + sx as usize) * 4;
            let alpha = u32::from(src[s_idx + 3]);
            if alpha == 0 {
                continue;
            }
            let idx = (dst_row + (x0 + sx) as usize) * 4;
            let inv = 255 - alpha;
            dst[idx] = ((u32::from(src[s_idx]) * alpha + u32::from(dst[idx]) * inv + 127) / 255) as u8;
            dst[idx + 1] =
                ((u32::from(src[s_idx + 1]) * alpha + u32::from(dst[idx + 1]) * inv + 127) / 255) as u8;
            dst[idx + 2] =
                ((u32::from(src[s_idx + 2]) * alpha + u32::from(dst[idx + 2]) * inv + 127) / 255) as u8;
            dst[idx + 3] = 255;
        }
    }
}

fn fill_rect(pixmap: &mut Pixmap, rect: RectF, scale: f32, color: Rgba) {
    let left = rect.x * scale;
    let top = rect.y * scale;
    let width = (rect.width * scale).max(1.0);
    let height = (rect.height * scale).max(1.0);
    let Some(skia_rect) = Rect::from_xywh(left, top, width, height) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.r, color.g, color.b, color.a));
    paint.anti_alias = false;
    pixmap.fill_rect(skia_rect, &paint, Transform::identity(), None);
}

fn fill_rounded_rect(pixmap: &mut Pixmap, rect: RectF, radius: f32, scale: f32, color: Rgba) {
    let left = rect.x * scale;
    let top = rect.y * scale;
    let width = (rect.width * scale).max(1.0);
    let height = (rect.height * scale).max(1.0);
    let rad = (radius * scale).min(width * 0.5).min(height * 0.5);

    if rad < 0.5 {
        fill_rect(pixmap, rect, scale, color);
        return;
    }

    let right = left + width;
    let bottom = top + height;
    let mut pb = PathBuilder::new();
    pb.move_to(left + rad, top);
    pb.line_to(right - rad, top);
    pb.quad_to(right, top, right, top + rad);
    pb.line_to(right, bottom - rad);
    pb.quad_to(right, bottom, right - rad, bottom);
    pb.line_to(left + rad, bottom);
    pb.quad_to(left, bottom, left, bottom - rad);
    pb.line_to(left, top + rad);
    pb.quad_to(left, top, left + rad, top);
    pb.close();

    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.r, color.g, color.b, color.a));
    paint.anti_alias = true;
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}
