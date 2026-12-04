//! Crops, paints, blurs, and turns a staged picture over the whole window,
//! before it is sent.

use egui::{Align, Color32, Layout, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};

use super::widgets;
use crate::app::{App, Pending};
use crate::model::{
    Action, CropEdge, PictureCrop, PictureEditTool, PictureSource, PictureStroke,
    PictureStrokeKind,
};
use crate::theme::{self, Icon};

/// Room left around the editor, in points.
const MARGIN: f32 = 28.0;
/// Height of the row of controls above and below the picture.
const BAR: f32 = 44.0;
/// Side of a corner or edge handle, in points.
const HANDLE: f32 = 13.0;
/// How far around a handle a drag still counts as gripping it.
const GRIP: f32 = 22.0;
/// The crop's border, in points.
const BORDER: f32 = 2.0;
/// The round button that keeps the edit, like the composer's send button.
const KEEP: f32 = 36.0;

/// Preset colors offered for the freehand Paint brush.
const BRUSH_COLORS: [([u8; 4], &str); 8] = [
    ([239, 68, 68, 255], "Red"),
    ([249, 115, 22, 255], "Orange"),
    ([250, 204, 21, 255], "Yellow"),
    ([34, 197, 94, 255], "Green"),
    ([6, 182, 212, 255], "Cyan"),
    ([59, 130, 246, 255], "Blue"),
    ([255, 255, 255, 255], "White"),
    ([17, 24, 39, 255], "Black"),
];

/// A change asked for by the controls around the picture. It is recorded while
/// the window is drawn and applied afterwards, so the edit is not consumed
/// from inside the closure that borrows it.
#[derive(Clone, Copy)]
enum Change {
    Reset,
    Turn { clockwise: bool },
    Undo,
}

/// The cropper's layer.
pub(crate) fn area_id() -> egui::Id {
    egui::Id::unique("picture-editor")
}

/// Where the cropper notes its "Keep this crop" button, which focus enters
/// on when the keys or a screen reader opened it.
pub(crate) fn keep_note_id() -> egui::Id {
    egui::Id::unique("picture-editor-keep")
}

/// Draws the cropper over the whole window and records whatever its controls
/// asked for. The staged picture is left alone until the crop is kept.
pub fn show(app: &mut App, ctx: &egui::Context) {
    let Some(mut edit) = app.picture_edit.clone() else {
        return;
    };
    let palette = app.palette;
    let locale = app.locale;
    // Captured before the edit is borrowed mutably, so the closure does not
    // need the whole app.
    let source = edit.source.clone();
    let pasted = pasted_texture(app, ctx, &edit);
    let screen = ctx.content_rect();
    let mut actions = Vec::new();
    let mut change = None;
    // It covers the window, so it keeps the keyboard as the viewer does:
    // Tab walks its own controls, never the chat hidden under it. The
    // pointer already met only the cropper.
    ctx.memory_mut(|memory| {
        memory.set_modal_layer(egui::LayerId::new(egui::Order::Foreground, area_id()));
    });
    egui::Area::new(area_id())
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::hover());
            // The window takes the theme's own colour, so the controls on it
            // read in a light theme as in a dark one.
            ui.painter().rect_filled(rect, 0.0, palette.window);
            let room = rect.shrink(MARGIN);
            let top = Rect::from_min_size(room.min, vec2(room.width(), BAR));
            let bottom =
                Rect::from_min_size(pos2(room.min.x, room.max.y - BAR), vec2(room.width(), BAR));
            let (wide, tall) = edit.displayed_size();
            let inner =
                Rect::from_min_max(pos2(room.min.x, top.max.y), pos2(room.max.x, bottom.min.y));
            let picture = fitted(vec2(wide as f32, tall as f32), inner);
            let scale = picture.width() / wide.max(1) as f32;
            if let Some(id) = texture(ui, &source, pasted.as_ref(), picture.size()) {
                paint_turned(ui, id, picture, edit.turns);
            }
            paint_strokes(ui, &edit.strokes, picture, scale);
            let crop_rect = to_screen(edit.crop, picture, scale);
            match edit.tool {
                PictureEditTool::Crop => {
                    // The region is kept in the picture's pixels, so a drag is
                    // turned into pixels before it is applied.
                    let moving = ui.interact(
                        crop_rect,
                        ui.scope_id().with("crop-inside"),
                        // `Sense::DRAG` is not focusable: a drag needs the pointer,
                        // and a focusable area is a nameless Tab stop.
                        Sense::DRAG,
                    );
                    if moving.dragged() {
                        let delta = moving.drag_delta() / scale;
                        edit.crop = edit.crop.drag(
                            CropEdge::Inside,
                            delta.x.round() as i64,
                            delta.y.round() as i64,
                            wide,
                            tall,
                        );
                    }
                    for (edge, at) in handles(to_screen(edit.crop, picture, scale)) {
                        let grip = Rect::from_center_size(at, Vec2::splat(GRIP));
                        let response = ui
                            .interact(
                                grip,
                                ui.scope_id().with(("crop-edge", edge as u8)),
                                Sense::DRAG,
                            )
                            .on_hover_cursor(cursor(edge));
                        if response.dragged() {
                            let delta = response.drag_delta() / scale;
                            edit.crop = edit.crop.drag(
                                edge,
                                delta.x.round() as i64,
                                delta.y.round() as i64,
                                wide,
                                tall,
                            );
                        }
                    }
                    shade_outside(ui, palette, picture, to_screen(edit.crop, picture, scale));
                }
                PictureEditTool::Paint | PictureEditTool::Blur => {
                    shade_outside_only(ui, palette, picture, crop_rect);
                    let longest = wide.max(tall).max(1) as f32;
                    let brush_px = (edit.brush_size_frac * longest).max(4.0);
                    let draw_id = ui.scope_id().with("draw-canvas");
                    let draw_resp = ui
                        .interact(picture, draw_id, Sense::DRAG)
                        .on_hover_cursor(egui::CursorIcon::Crosshair);
                    let active_key = draw_id.with("active");
                    let to_pixel = |pos: Pos2| -> [f32; 2] {
                        [
                            ((pos.x - picture.min.x) / scale).clamp(0.0, wide as f32),
                            ((pos.y - picture.min.y) / scale).clamp(0.0, tall as f32),
                        ]
                    };
                    if draw_resp.drag_started()
                        && let Some(pos) = draw_resp.interact_pointer_pos()
                    {
                        let kind = match edit.tool {
                            PictureEditTool::Paint => PictureStrokeKind::Paint {
                                color: edit.brush_color,
                            },
                            PictureEditTool::Blur => PictureStrokeKind::Blur,
                            PictureEditTool::Crop => unreachable!(),
                        };
                        edit.strokes.push(PictureStroke {
                            kind,
                            width: brush_px,
                            points: vec![to_pixel(pos)],
                        });
                        ui.ctx().data_mut(|d| d.insert_temp(active_key, true));
                    } else if draw_resp.dragged()
                        && ui.ctx().data(|d| d.get_temp::<bool>(active_key).unwrap_or(false))
                        && let Some(pos) = draw_resp.interact_pointer_pos()
                    {
                        let pt = to_pixel(pos);
                        if let Some(stroke) = edit.strokes.last_mut() {
                            let min_step = (brush_px * 0.12).max(1.5);
                            let should_push = stroke.points.last().is_none_or(|last| {
                                let dx = pt[0] - last[0];
                                let dy = pt[1] - last[1];
                                dx * dx + dy * dy >= min_step * min_step
                            });
                            if should_push {
                                stroke.points.push(pt);
                            }
                        }
                    } else if !draw_resp.dragged() {
                        ui.ctx().data_mut(|d| d.insert_temp(active_key, false));
                    }
                    if let Some(hover) = draw_resp.hover_pos() {
                        let r = (brush_px * scale * 0.5).max(3.0);
                        let ring_color = match edit.tool {
                            PictureEditTool::Paint => Color32::from_rgba_unmultiplied(
                                edit.brush_color[0],
                                edit.brush_color[1],
                                edit.brush_color[2],
                                230,
                            ),
                            PictureEditTool::Blur => Color32::from_rgba_unmultiplied(220, 230, 240, 220),
                            PictureEditTool::Crop => palette.accent,
                        };
                        let clipped = ui.painter().with_clip_rect(picture);
                        clipped.circle_stroke(hover, r + 1.0, Stroke::new(1.5, Color32::from_black_alpha(150)));
                        clipped.circle_stroke(hover, r, Stroke::new(1.5, ring_color));
                    }
                }
            }
            let top_right_w = 104.0;
            let top_left = Rect::from_min_max(
                top.min,
                pos2((top.max.x - top_right_w).max(top.min.x), top.max.y),
            );
            let top_right = Rect::from_min_max(pos2(top_left.max.x, top.min.y), top.max);
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(top_left)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let crop_label = crate::i18n::gettext(locale, "Crop");
                    if theme::soft_button(
                        ui,
                        &palette,
                        Some(Icon::Maximize),
                        &crop_label,
                        edit.tool == PictureEditTool::Crop,
                    )
                    .clicked()
                    {
                        edit.tool = PictureEditTool::Crop;
                    }
                    let paint_label = crate::i18n::gettext(locale, "Paint");
                    if theme::soft_button(
                        ui,
                        &palette,
                        Some(Icon::Pencil),
                        &paint_label,
                        edit.tool == PictureEditTool::Paint,
                    )
                    .clicked()
                    {
                        edit.tool = PictureEditTool::Paint;
                    }
                    let blur_label = crate::i18n::gettext(locale, "Blur");
                    if theme::soft_button(
                        ui,
                        &palette,
                        Some(Icon::EyeOff),
                        &blur_label,
                        edit.tool == PictureEditTool::Blur,
                    )
                    .clicked()
                    {
                        edit.tool = PictureEditTool::Blur;
                    }
                    if !edit.strokes.is_empty() {
                        let undo_label = crate::i18n::gettext(locale, "Undo");
                        if theme::soft_button(
                            ui,
                            &palette,
                            Some(Icon::RotateLeft),
                            &undo_label,
                            false,
                        )
                        .on_hover_text("Ctrl+Z")
                        .clicked()
                        {
                            change = Some(Change::Undo);
                        }
                    }
                },
            );
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(top_right)
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| {
                    let close = crate::i18n::gettext(locale, "Cancel (Esc)");
                    if theme::icon_button(
                        ui,
                        Icon::X,
                        18.0,
                        palette.secondary,
                        palette.text,
                        &close,
                    )
                    .clicked()
                    {
                        actions.push(Action::CancelPictureEdit);
                    }
                    let keep = crate::i18n::gettext(locale, "Keep this crop");
                    let kept = theme::circle_button(
                        ui,
                        Icon::Check,
                        KEEP,
                        palette.accent,
                        palette.accent_hover,
                        palette.on_accent,
                        &keep,
                    );
                    ui.ctx()
                        .data_mut(|data| data.insert_temp(keep_note_id(), kept.id));
                    if kept.clicked() {
                        actions.push(Action::ApplyPictureEdit);
                    }
                },
            );
            let bottom_right_w = 190.0;
            let bottom_left = Rect::from_min_max(
                bottom.min,
                pos2((bottom.max.x - bottom_right_w).max(bottom.min.x), bottom.max.y),
            );
            let bottom_right = Rect::from_min_max(pos2(bottom_left.max.x, bottom.min.y), bottom.max);
            if edit.tool != PictureEditTool::Crop {
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(bottom_left)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if edit.tool == PictureEditTool::Paint {
                            for (rgba, name) in BRUSH_COLORS {
                                let label = crate::i18n::gettext(locale, name);
                                if color_swatch(
                                    ui,
                                    &palette,
                                    rgba,
                                    edit.brush_color == rgba,
                                    &label,
                                )
                                .clicked()
                                {
                                    edit.brush_color = rgba;
                                }
                            }
                            ui.add_space(6.0);
                        }
                        let size_label = if edit.tool == PictureEditTool::Blur {
                            crate::i18n::gettext(locale, "Blur size")
                        } else {
                            crate::i18n::gettext(locale, "Brush size")
                        };
                        ui.label(
                            egui::RichText::new(size_label)
                                .font(theme::medium(12.0))
                                .color(palette.secondary),
                        );
                        ui.spacing_mut().slider_width = 96.0;
                        let min_frac = if edit.tool == PictureEditTool::Blur {
                            0.012
                        } else {
                            0.008
                        };
                        edit.brush_size_frac = edit.brush_size_frac.clamp(min_frac, 0.09);
                        ui.add(
                            egui::Slider::new(&mut edit.brush_size_frac, min_frac..=0.09)
                                .show_value(false),
                        );
                        let dot_r = (2.5 + (edit.brush_size_frac / 0.09) * 8.5).clamp(2.5, 11.0);
                        let (dot_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                        let dot_fill = if edit.tool == PictureEditTool::Paint {
                            Color32::from_rgba_unmultiplied(
                                edit.brush_color[0],
                                edit.brush_color[1],
                                edit.brush_color[2],
                                255,
                            )
                        } else {
                            Color32::from_rgba_unmultiplied(180, 192, 206, 210)
                        };
                        ui.painter().circle_filled(dot_rect.center(), dot_r, dot_fill);
                        ui.painter().circle_stroke(
                            dot_rect.center(),
                            dot_r,
                            Stroke::new(1.0, palette.outline),
                        );
                    },
                );
            }
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(bottom_right)
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| {
                    let reset = crate::i18n::gettext(locale, "Reset");
                    if theme::pill_button(ui, &palette, &reset, false).clicked() {
                        change = Some(Change::Reset);
                    }
                    let right = crate::i18n::gettext(locale, "Turn right");
                    if theme::icon_button(
                        ui,
                        Icon::RotateRight,
                        18.0,
                        palette.secondary,
                        palette.text,
                        &right,
                    )
                    .clicked()
                    {
                        change = Some(Change::Turn { clockwise: true });
                    }
                    let left = crate::i18n::gettext(locale, "Turn left");
                    if theme::icon_button(
                        ui,
                        Icon::RotateLeft,
                        18.0,
                        palette.secondary,
                        palette.text,
                        &left,
                    )
                    .clicked()
                    {
                        change = Some(Change::Turn { clockwise: false });
                    }
                },
            );
        });
    match change {
        Some(Change::Reset) => edit = edit.reset(),
        Some(Change::Turn { clockwise }) => edit = edit.turned(clockwise),
        Some(Change::Undo) => {
            edit.strokes.pop();
        }
        None => {}
    }
    app.picture_edit = Some(edit);
    app.actions.extend(actions);
}

/// The largest rectangle of `shape`'s proportions centred in `room`.
fn fitted(shape: Vec2, room: Rect) -> Rect {
    let scale = (room.width() / shape.x.max(1.0)).min(room.height() / shape.y.max(1.0));
    Rect::from_center_size(room.center(), shape * scale)
}

/// The texture to draw a pasted picture with, built from its buffer when the
/// strip no longer has it. Cropping a pasted picture leaves a file on disk and
/// takes the strip's copy of the pixels with it, so on the second visit the
/// pixels have to come from the buffer the crop was taken from.
fn pasted_texture(
    app: &mut App,
    ctx: &egui::Context,
    edit: &crate::model::PictureEdit,
) -> Option<egui::TextureHandle> {
    if let Some(at) = app.staged_at(edit.target)
        && let Some(Pending::Picture {
            texture: Some(handle),
            ..
        }) = app.pending.get(at).map(|staged| &staged.item)
    {
        return Some(handle.clone());
    }
    let PictureSource::Pasted(rgba) = &edit.source else {
        return None;
    };
    let key = std::sync::Arc::as_ptr(rgba) as usize;
    if let Some((cached, handle)) = &app.picture_texture
        && *cached == key
    {
        return Some(handle.clone());
    }
    let image = pasted_image(rgba, edit.width, edit.height)?;
    let handle = ctx.load_texture(
        format!("edited-picture-{key}"),
        image,
        egui::TextureOptions::LINEAR,
    );
    app.picture_texture = Some((key, handle.clone()));
    Some(handle)
}

/// A pasted buffer as an image to upload, capped the way the strip caps its own
/// copy so a large paste does not meet the GPU's texture limit here.
fn pasted_image(rgba: &[u8], width: u32, height: u32) -> Option<egui::ColorImage> {
    let full = image::RgbaImage::from_raw(width.max(1), height.max(1), rgba.to_vec())?;
    let small = if width > 1024 || height > 1024 {
        let scale = 1024.0 / width.max(height) as f32;
        let (wide, tall) = (
            ((width as f32 * scale) as u32).max(1),
            ((height as f32 * scale) as u32).max(1),
        );
        image::imageops::resize(&full, wide, tall, image::imageops::FilterType::Triangle)
    } else {
        full
    };
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [small.width() as usize, small.height() as usize],
        &small,
    ))
}

/// The picture's texture, once it is ready to draw.
fn texture(
    ui: &mut egui::Ui,
    source: &PictureSource,
    pasted: Option<&egui::TextureHandle>,
    size: Vec2,
) -> Option<egui::TextureId> {
    match source {
        PictureSource::File(path) => {
            let image = widgets::file_image(ui, path);
            match image.load_for_size(ui.ctx(), size) {
                Ok(egui::load::TexturePoll::Ready { texture }) => Some(texture.id),
                _ => None,
            }
        }
        PictureSource::Pasted(_) => pasted.map(egui::TextureHandle::id),
    }
}

/// Which corner of the texture each corner of the picture takes, turned by
/// whole quarter turns clockwise. Read as the picture's own corners, going
/// clockwise from the top left.
fn turned_corners(turns: u8) -> [Pos2; 4] {
    let quarter = usize::from(turns % 4);
    let corners = [
        Pos2::new(0.0, 0.0),
        Pos2::new(1.0, 0.0),
        Pos2::new(1.0, 1.0),
        Pos2::new(0.0, 1.0),
    ];
    [
        corners[(4 - quarter) % 4],
        corners[(5 - quarter) % 4],
        corners[(6 - quarter) % 4],
        corners[(7 - quarter) % 4],
    ]
}

/// Draws the picture into `rect`, turned by whole quarter turns clockwise.
/// The turn is taken out of the texture's own corners, so the pixels are
/// never copied and turning a picture costs nothing.
fn paint_turned(ui: &egui::Ui, texture: egui::TextureId, rect: Rect, turns: u8) {
    let places = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    let mut mesh = egui::epaint::Mesh {
        texture_id: texture,
        ..Default::default()
    };
    for (place, uv) in places.into_iter().zip(turned_corners(turns)) {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: place,
            uv,
            color: Color32::WHITE,
        });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// Where a crop's edges and corners are on screen.
fn handles(crop: Rect) -> [(CropEdge, Pos2); 8] {
    [
        (CropEdge::TopLeft, crop.left_top()),
        (CropEdge::Top, crop.center_top()),
        (CropEdge::TopRight, crop.right_top()),
        (CropEdge::Right, crop.right_center()),
        (CropEdge::BottomRight, crop.right_bottom()),
        (CropEdge::Bottom, crop.center_bottom()),
        (CropEdge::BottomLeft, crop.left_bottom()),
        (CropEdge::Left, crop.left_center()),
    ]
}

/// The crop's place on screen, given where the picture is drawn.
fn to_screen(crop: PictureCrop, picture: Rect, scale: f32) -> Rect {
    Rect::from_min_size(
        picture.min + vec2(crop.x as f32 * scale, crop.y as f32 * scale),
        vec2(crop.width as f32 * scale, crop.height as f32 * scale),
    )
}

/// The cursor that fits the edge being dragged.
fn cursor(edge: CropEdge) -> egui::CursorIcon {
    match edge {
        CropEdge::Left | CropEdge::Right => egui::CursorIcon::ResizeHorizontal,
        CropEdge::Top | CropEdge::Bottom => egui::CursorIcon::ResizeVertical,
        CropEdge::TopLeft | CropEdge::BottomRight => egui::CursorIcon::ResizeNwSe,
        CropEdge::TopRight | CropEdge::BottomLeft => egui::CursorIcon::ResizeNeSw,
        CropEdge::Inside => egui::CursorIcon::Grab,
    }
}

/// Renders freehand paint and blur strokes over `picture`, clipped to its bounds.
fn paint_strokes(ui: &egui::Ui, strokes: &[PictureStroke], picture: Rect, scale: f32) {
    if strokes.is_empty() {
        return;
    }
    let painter = ui.painter().with_clip_rect(picture);
    for stroke in strokes {
        if stroke.points.is_empty() {
            continue;
        }
        let width = (stroke.width * scale).max(2.0);
        let radius = width * 0.5;
        let to_pos = |&[x, y]: &[f32; 2]| picture.min + vec2(x * scale, y * scale);
        match stroke.kind {
            PictureStrokeKind::Paint { color } => {
                let c = Color32::from_rgba_unmultiplied(color[0], color[1], color[2], color[3]);
                let mut prev: Option<Pos2> = None;
                for pt in &stroke.points {
                    let pos = to_pos(pt);
                    if let Some(a) = prev {
                        painter.line_segment([a, pos], Stroke::new(width, c));
                    }
                    painter.circle_filled(pos, radius, c);
                    prev = Some(pos);
                }
            }
            PictureStrokeKind::Blur => {
                // Multi-pass frosted mosaic preview; final export applies real
                // downscale-mosaic + Gaussian blur directly onto the pixels.
                let outer = Color32::from_rgba_unmultiplied(150, 160, 174, 155);
                let inner = Color32::from_rgba_unmultiplied(226, 232, 240, 95);
                let tile = Color32::from_rgba_unmultiplied(40, 48, 58, 70);
                let mut prev: Option<Pos2> = None;
                for pt in &stroke.points {
                    let pos = to_pos(pt);
                    if let Some(a) = prev {
                        painter.line_segment([a, pos], Stroke::new(width, outer));
                        painter.line_segment([a, pos], Stroke::new((width * 0.65).max(1.5), inner));
                    }
                    painter.circle_filled(pos, radius, outer);
                    painter.circle_filled(pos, radius * 0.65, inner);
                    // Subtle mosaic tile markers along the blurred stroke.
                    let cell = (radius * 0.45).clamp(3.0, 9.0);
                    let r1 = Rect::from_center_size(pos + vec2(-cell * 0.5, -cell * 0.5), Vec2::splat(cell * 0.85));
                    let r2 = Rect::from_center_size(pos + vec2(cell * 0.5, cell * 0.5), Vec2::splat(cell * 0.85));
                    painter.rect_filled(r1, 1.0, tile);
                    painter.rect_filled(r2, 1.0, tile);
                    prev = Some(pos);
                }
            }
        }
    }
}

/// Fades what the crop leaves out while painting or blurring, without drawing
/// crop drag handles.
fn shade_outside_only(ui: &egui::Ui, palette: theme::Palette, picture: Rect, crop: Rect) {
    let shade = palette.window.gamma_multiply(0.55);
    for outside in [
        Rect::from_min_max(picture.min, pos2(picture.max.x, crop.min.y)),
        Rect::from_min_max(pos2(picture.min.x, crop.max.y), picture.max),
        Rect::from_min_max(
            pos2(picture.min.x, crop.min.y),
            pos2(crop.min.x, crop.max.y),
        ),
        Rect::from_min_max(
            pos2(crop.max.x, crop.min.y),
            pos2(picture.max.x, crop.max.y),
        ),
    ] {
        if outside.is_positive() {
            ui.painter().rect_filled(outside, 0.0, shade);
        }
    }
    ui.painter().rect_stroke(
        crop,
        0.0,
        Stroke::new(1.0, palette.accent.gamma_multiply(0.65)),
        StrokeKind::Inside,
    );
}

/// Clickable color swatch for the Paint tool.
fn color_swatch(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    rgba: [u8; 4],
    selected: bool,
    label: &str,
) -> egui::Response {
    let size = Vec2::splat(24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, label)
    });
    if ui.is_rect_visible(rect) {
        let color = Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], rgba[3]);
        let r = if selected { 9.0 } else { 7.5 };
        ui.painter().circle_filled(rect.center(), r, color);
        let ring = if selected {
            Stroke::new(2.0, palette.accent)
        } else if response.hovered() {
            Stroke::new(1.5, palette.text)
        } else {
            Stroke::new(1.0, palette.outline)
        };
        ui.painter().circle_stroke(rect.center(), r + 2.0, ring);
    }
    response
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Fades what the crop leaves out toward the window, and marks the crop's
/// border and handles in the theme's accent.
fn shade_outside(ui: &egui::Ui, palette: theme::Palette, picture: Rect, crop: Rect) {
    let shade = palette.window.gamma_multiply(0.7);
    for outside in [
        Rect::from_min_max(picture.min, pos2(picture.max.x, crop.min.y)),
        Rect::from_min_max(pos2(picture.min.x, crop.max.y), picture.max),
        Rect::from_min_max(
            pos2(picture.min.x, crop.min.y),
            pos2(crop.min.x, crop.max.y),
        ),
        Rect::from_min_max(
            pos2(crop.max.x, crop.min.y),
            pos2(picture.max.x, crop.max.y),
        ),
    ] {
        if outside.is_positive() {
            ui.painter().rect_filled(outside, 0.0, shade);
        }
    }
    ui.painter().rect_stroke(
        crop,
        0.0,
        Stroke::new(BORDER, palette.accent),
        StrokeKind::Inside,
    );
    for (_, at) in handles(crop) {
        let handle = Rect::from_center_size(at, Vec2::splat(HANDLE));
        ui.painter().rect_filled(handle, 2.0, palette.accent);
        ui.painter().rect_stroke(
            handle,
            2.0,
            Stroke::new(1.0, palette.on_accent),
            StrokeKind::Inside,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_fills_the_room_in_one_direction() {
        let room = Rect::from_min_size(egui::pos2(10.0, 10.0), vec2(1000.0, 500.0));
        let wide = fitted(vec2(1920.0, 1080.0), room);
        assert!((wide.height() - 500.0).abs() < 0.01);
        assert!((wide.width() - 500.0 * 16.0 / 9.0).abs() < 0.01);
        assert_eq!(wide.center(), room.center());
        let tall = fitted(vec2(100.0, 1000.0), room);
        assert!((tall.height() - 500.0).abs() < 0.01 && tall.width() < 60.0);
    }

    #[test]
    fn a_quarter_turn_clockwise_puts_the_top_left_at_the_top_right() {
        assert_eq!(
            turned_corners(1),
            [
                Pos2::new(0.0, 1.0),
                Pos2::new(0.0, 0.0),
                Pos2::new(1.0, 0.0),
                Pos2::new(1.0, 1.0),
            ]
        );
    }

    #[test]
    fn turning_takes_whole_quarters_and_comes_back_round() {
        assert_eq!(
            turned_corners(0),
            [
                Pos2::new(0.0, 0.0),
                Pos2::new(1.0, 0.0),
                Pos2::new(1.0, 1.0),
                Pos2::new(0.0, 1.0),
            ]
        );
        assert_eq!(turned_corners(4), turned_corners(0));
        assert_eq!(turned_corners(7), turned_corners(3));
        // Half a turn puts each corner where the one across from it was.
        assert_eq!(turned_corners(2)[0], Pos2::new(1.0, 1.0));
        assert_eq!(turned_corners(2)[1], Pos2::new(0.0, 1.0));
    }
}
