use cosmic_text::{Attrs, Buffer, Family, Metrics, Shaping, SwashContent};
use folio_core::{Document, FindMatch, ListType, Selection, TextStyle};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform,
};

use crate::layout::{
    BlockVisualKind, DocumentLayout, LIST_INDENT_STEP, LIST_MARKER_GUTTER, RectF,
    format_list_ordinal,
};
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
    active_cell: Option<(usize, usize)>,
    active_table_divider: Option<(usize, usize)>,
    find_matches: &[FindMatch],
    find_active_index: Option<usize>,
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
    let column_width = layout.column_width();

    // 1. Block-level cards, rules, quote bars, and list/checklist markers.
    for b_idx in visible.clone() {
        let kind = layout.blocks[b_idx].visual_kind.clone();
        let card_rect = layout.blocks[b_idx].card_rect;
        let text_y = layout.blocks[b_idx].text_y;
        let y_top = layout.blocks[b_idx].y_top;
        let spacing_before = layout.blocks[b_idx].metrics.spacing_before;
        let line_height = layout.blocks[b_idx].metrics.line_height;

        match kind {
            BlockVisualKind::CodeBlock { language } => {
                if let Some(card) = card_rect {
                    let screen_card = RectF {
                        x: card.x,
                        y: card.y - scroll_y,
                        width: card.width,
                        height: card.height,
                    };
                    fill_rounded_rect(&mut pixmap, screen_card, 10.0, scale, palette.code_bg);
                    stroke_rounded_rect(
                        &mut pixmap,
                        screen_card,
                        10.0,
                        1.0,
                        scale,
                        palette.code_border,
                    );

                    if let Some(lang) = language.filter(|l| !l.trim().is_empty()) {
                        let mut badge_buf = Buffer::new(
                            &mut layout.font_system,
                            Metrics::new(11.0, 15.0),
                        );
                        let attrs = Attrs::new()
                            .family(Family::Monospace)
                            .color(palette.text_placeholder.to_cosmic());
                        badge_buf.set_text(lang.trim(), &attrs, Shaping::Advanced, None);
                        badge_buf.shape_until_scroll(&mut layout.font_system, false);
                        let badge_w = badge_buf
                            .layout_runs()
                            .flat_map(|r| r.glyphs.iter())
                            .map(|g| g.x + g.w)
                            .fold(0.0f32, f32::max);
                        rasterize_buffer(
                            &badge_buf,
                            &mut layout.font_system,
                            &mut layout.swash_cache,
                            &mut pixmap,
                            screen_card.x + screen_card.width - badge_w - 12.0,
                            screen_card.y + 6.0,
                            scale,
                            palette.text_placeholder,
                        );
                    }
                }
            }
            BlockVisualKind::Blockquote => {
                if let Some(card) = card_rect {
                    let screen_card = RectF {
                        x: card.x,
                        y: card.y - scroll_y,
                        width: card.width,
                        height: card.height,
                    };
                    fill_rounded_rect(&mut pixmap, screen_card, 8.0, scale, palette.quote_bg);
                    fill_rounded_rect(
                        &mut pixmap,
                        RectF {
                            x: screen_card.x + 2.0,
                            y: screen_card.y + 3.0,
                            width: 3.5,
                            height: (screen_card.height - 6.0).max(12.0),
                        },
                        2.0,
                        scale,
                        palette.quote_bar,
                    );
                }
            }
            BlockVisualKind::Divider => {
                let rule_y = y_top + spacing_before + 2.0 - scroll_y;
                let rule_color = if selection.head.block == b_idx && show_caret && !read_only {
                    palette.caret
                } else {
                    palette.divider
                };
                fill_rounded_rect(
                    &mut pixmap,
                    RectF {
                        x: column_x,
                        y: rule_y,
                        width: column_width,
                        height: 1.5,
                    },
                    0.75,
                    scale,
                    rule_color,
                );
            }
            BlockVisualKind::ListItem {
                list_type,
                indent,
                checked,
                ordinal,
            } => {
                let gutter_x = column_x + f32::from(indent) * LIST_INDENT_STEP;
                let center_y = text_y - scroll_y + line_height * 0.5;
                match list_type {
                    ListType::Bulleted => {
                        let cx = gutter_x + 11.0;
                        match indent % 3 {
                            0 => fill_circle(
                                &mut pixmap,
                                cx,
                                center_y,
                                3.0,
                                scale,
                                palette.text_secondary,
                            ),
                            1 => stroke_circle(
                                &mut pixmap,
                                cx,
                                center_y,
                                3.0,
                                1.4,
                                scale,
                                palette.text_secondary,
                            ),
                            _ => fill_rounded_rect(
                                &mut pixmap,
                                RectF {
                                    x: cx - 2.6,
                                    y: center_y - 2.6,
                                    width: 5.2,
                                    height: 5.2,
                                },
                                1.2,
                                scale,
                                palette.text_secondary,
                            ),
                        }
                    }
                    ListType::Dashed => {
                        fill_rounded_rect(
                            &mut pixmap,
                            RectF {
                                x: gutter_x + 6.5,
                                y: center_y - 0.85,
                                width: 9.0,
                                height: 1.7,
                            },
                            0.85,
                            scale,
                            palette.text_secondary,
                        );
                    }
                    ListType::Numbered => {
                        let label = format_list_ordinal(indent, ordinal);
                        let mut num_buf = Buffer::new(
                            &mut layout.font_system,
                            Metrics::new(14.0, line_height),
                        );
                        let attrs = Attrs::new()
                            .family(Family::SansSerif)
                            .color(palette.text_secondary.to_cosmic());
                        num_buf.set_text(&label, &attrs, Shaping::Advanced, None);
                        num_buf.shape_until_scroll(&mut layout.font_system, false);
                        let label_w = num_buf
                            .layout_runs()
                            .flat_map(|r| r.glyphs.iter())
                            .map(|g| g.x + g.w)
                            .fold(0.0f32, f32::max);
                        let draw_x = (gutter_x + LIST_MARKER_GUTTER - 6.0 - label_w).max(gutter_x);
                        rasterize_buffer(
                            &num_buf,
                            &mut layout.font_system,
                            &mut layout.swash_cache,
                            &mut pixmap,
                            draw_x,
                            text_y - scroll_y,
                            scale,
                            palette.text_secondary,
                        );
                    }
                    ListType::Checklist => {
                        let cx = gutter_x + 11.0;
                        let radius = 7.5;
                        if checked {
                            fill_circle(
                                &mut pixmap,
                                cx,
                                center_y,
                                radius,
                                scale,
                                palette.checkbox_checked_bg,
                            );
                            draw_checkmark(
                                &mut pixmap,
                                cx,
                                center_y,
                                scale,
                                palette.checkbox_check,
                            );
                        } else {
                            stroke_circle(
                                &mut pixmap,
                                cx,
                                center_y,
                                radius,
                                1.6,
                                scale,
                                palette.checkbox_ring,
                            );
                        }
                    }
                }
            }
            BlockVisualKind::Paragraph(_)
            | BlockVisualKind::Table { .. }
            | BlockVisualKind::Attachment { .. } => {}
        }
    }

    // 2. Inline code pill backgrounds and span highlight backgrounds.
    let mut highlight_rects = Vec::new();
    for b_idx in visible.clone() {
        let decorations = layout.blocks[b_idx].decorations.clone();
        for dec in decorations {
            if dec.is_code {
                highlight_rects.clear();
                layout.range_rects_in_block(b_idx, dec.start, dec.end, &mut highlight_rects);
                for rect in &highlight_rects {
                    fill_rounded_rect(
                        &mut pixmap,
                        RectF {
                            x: rect.x - 2.0,
                            y: rect.y - scroll_y + 1.0,
                            width: rect.width + 4.0,
                            height: (rect.height - 2.0).max(4.0),
                        },
                        4.0,
                        scale,
                        palette.code_bg,
                    );
                }
            }
            if dec.is_tag {
                highlight_rects.clear();
                layout.range_rects_in_block(b_idx, dec.start, dec.end, &mut highlight_rects);
                for rect in &highlight_rects {
                    let pill = RectF {
                        x: rect.x - 2.5,
                        y: rect.y - scroll_y + 1.5,
                        width: rect.width + 5.0,
                        height: (rect.height - 3.0).max(4.0),
                    };
                    fill_rounded_rect(&mut pixmap, pill, 5.5, scale, palette.tag_bg);
                    stroke_rounded_rect(&mut pixmap, pill, 5.5, 0.75, scale, palette.tag_border);
                }
            }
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
                        3.5,
                        scale,
                        color,
                    );
                }
            }
        }
    }

    // 3. In-note Find & Replace match highlights (table cell matches are drawn by render_table).
    if !find_matches.is_empty() {
        let mut match_rects = Vec::new();
        for (m_idx, m) in find_matches.iter().enumerate() {
            if m.cell.is_some() || m.block < visible.start || m.block >= visible.end {
                continue;
            }
            match_rects.clear();
            layout.match_rects(*m, &mut match_rects);
            let is_active = find_active_index == Some(m_idx);
            let fill_col = if is_active {
                palette.find_active_bg
            } else {
                palette.find_match_bg
            };
            for rect in &match_rects {
                let screen_r = RectF {
                    x: rect.x - 1.0,
                    y: rect.y - scroll_y,
                    width: rect.width + 2.0,
                    height: rect.height,
                };
                fill_rounded_rect(&mut pixmap, screen_r, 3.5, scale, fill_col);
                if is_active {
                    stroke_rounded_rect(
                        &mut pixmap,
                        screen_r,
                        3.5,
                        1.4,
                        scale,
                        palette.find_active_border,
                    );
                }
            }
        }
    }

    // 4. Selection highlight rectangles (cell selection is rendered inside render_table).
    if active_cell.is_none() && !selection.is_collapsed() {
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

    // 5. Subtle "Title" placeholder when document is completely empty and editable.
    let doc_is_empty = doc.blocks.len() == 1
        && layout.blocks.first().is_some_and(|b| {
            b.text_len == 0 && matches!(b.visual_kind, BlockVisualKind::Paragraph(TextStyle::Title))
        });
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

    // 6. Visible text glyphs (HiDPI swash rasterization) & isolated resizable tables.
    for b_idx in visible.clone() {
        if matches!(layout.blocks[b_idx].visual_kind, BlockVisualKind::Divider) {
            continue;
        }
        if layout.blocks[b_idx].attachment_layout.is_some() {
            let att_y_doc = layout.blocks[b_idx].text_y;
            let (sel_start, sel_end) = selection.ordered();
            let in_selection = !selection.is_collapsed()
                && b_idx >= sel_start.block
                && b_idx <= sel_end.block;
            let selected = (selection.head.block == b_idx && active_cell.is_none() && !read_only)
                || in_selection;
            let DocumentLayout {
                font_system,
                swash_cache,
                blocks,
                ..
            } = layout;
            if let Some(att) = blocks[b_idx].attachment_layout.as_deref() {
                crate::attachments::render_attachment_block(
                    att,
                    column_x,
                    att_y_doc,
                    scroll_y,
                    scale,
                    palette,
                    selected,
                    font_system,
                    swash_cache,
                    &mut pixmap,
                );
            }
            continue;
        }
        if layout.blocks[b_idx].table_layout.is_some() {
            let table_y_doc = layout.blocks[b_idx].text_y;
            let cell_for_block = if selection.head.block == b_idx {
                active_cell
            } else {
                None
            };
            let div_for_block = active_table_divider
                .filter(|&(blk, _)| blk == b_idx)
                .map(|(_, d)| d);
            let DocumentLayout {
                font_system,
                swash_cache,
                blocks,
                ..
            } = layout;
            if let Some(tbl) = blocks[b_idx].table_layout.as_deref() {
                crate::table::render_table(
                    tbl,
                    b_idx,
                    column_x,
                    table_y_doc,
                    scroll_y,
                    scale,
                    palette,
                    selection,
                    cell_for_block,
                    div_for_block,
                    find_matches,
                    find_active_index,
                    font_system,
                    swash_cache,
                    &mut pixmap,
                );
            }
            continue;
        }
        let text_x = column_x + layout.blocks[b_idx].text_x_offset;
        let text_y = layout.blocks[b_idx].text_y - scroll_y;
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
            text_x,
            text_y,
            scale,
            palette.text_primary,
        );
    }

    // 7. Underline and strikethrough decorations.
    let mut dec_rects = Vec::new();
    for b_idx in visible {
        let decorations = layout.blocks[b_idx].decorations.clone();
        let font_size = layout.blocks[b_idx].metrics.font_size;
        let is_checked_item = matches!(
            layout.blocks[b_idx].visual_kind,
            BlockVisualKind::ListItem {
                list_type: ListType::Checklist,
                checked: true,
                ..
            }
        );
        for dec in decorations {
            if !dec.underline && !dec.strikethrough {
                continue;
            }
            dec_rects.clear();
            layout.range_rects_in_block(b_idx, dec.start, dec.end, &mut dec_rects);
            let stroke_color = if dec.is_link {
                palette.link
            } else if is_checked_item {
                palette.text_secondary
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

    // 8. Crisp Apple-Notes gold blinking caret (suppressed on selected attachments, which highlight border).
    let on_attachment = active_cell.is_none()
        && layout
            .blocks
            .get(selection.head.block)
            .is_some_and(|b| b.attachment_layout.is_some());
    if show_caret && !read_only && !on_attachment {
        let caret = layout.caret_rect_for_cell(selection.head, active_cell);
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
pub(crate) fn rasterize_buffer(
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

pub(crate) fn fill_rect(pixmap: &mut Pixmap, rect: RectF, scale: f32, color: Rgba) {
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

pub(crate) fn rounded_rect_path(rect: RectF, radius: f32, scale: f32) -> Option<tiny_skia::Path> {
    let left = rect.x * scale;
    let top = rect.y * scale;
    let width = (rect.width * scale).max(1.0);
    let height = (rect.height * scale).max(1.0);
    let rad = (radius * scale).min(width * 0.5).min(height * 0.5);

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
    pb.finish()
}

pub(crate) fn fill_rounded_rect(
    pixmap: &mut Pixmap,
    rect: RectF,
    radius: f32,
    scale: f32,
    color: Rgba,
) {
    if (radius * scale) < 0.5 {
        fill_rect(pixmap, rect, scale, color);
        return;
    }
    let Some(path) = rounded_rect_path(rect, radius, scale) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.r, color.g, color.b, color.a));
    paint.anti_alias = true;
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

pub(crate) fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    rect: RectF,
    radius: f32,
    stroke_width: f32,
    scale: f32,
    color: Rgba,
) {
    let inset = stroke_width * 0.5;
    let inset_rect = RectF {
        x: rect.x + inset,
        y: rect.y + inset,
        width: (rect.width - stroke_width).max(1.0),
        height: (rect.height - stroke_width).max(1.0),
    };
    let Some(path) = rounded_rect_path(inset_rect, radius, scale) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.r, color.g, color.b, color.a));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: (stroke_width * scale).max(1.0),
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, scale: f32, color: Rgba) {
    let Some(path) = PathBuilder::from_circle(cx * scale, cy * scale, radius * scale) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.r, color.g, color.b, color.a));
    paint.anti_alias = true;
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

fn stroke_circle(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    radius: f32,
    stroke_width: f32,
    scale: f32,
    color: Rgba,
) {
    let Some(path) = PathBuilder::from_circle(cx * scale, cy * scale, radius * scale) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.r, color.g, color.b, color.a));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: (stroke_width * scale).max(1.0),
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn draw_checkmark(pixmap: &mut Pixmap, cx: f32, cy: f32, scale: f32, color: Rgba) {
    let mut pb = PathBuilder::new();
    pb.move_to((cx - 3.3) * scale, (cy + 0.2) * scale);
    pb.line_to((cx - 0.9) * scale, (cy + 2.7) * scale);
    pb.line_to((cx + 3.6) * scale, (cy - 2.4) * scale);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color.r, color.g, color.b, color.a));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: (1.85 * scale).max(1.2),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}
