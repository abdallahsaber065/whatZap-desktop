//! Global Files & PDFs Overview (`Page::Files`) in the same 2-pane layout as
//! Official WhatsApp Desktop:
//! - Left sidebar (`files::sidebar`, shown in place of the chat list): search,
//!   file-category tabs with live counts, and storage summary.
//! - Right workspace (`files::show`): sort & grid/list toggle, rich PDF cover
//!   preview cards, color-coded type badges, and one-click built-in viewer,
//!   download, Save As, and Jump-to-chat actions.

use egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, Rect, Sense, Stroke, Vec2, pos2, vec2};

use crate::app::App;
use crate::model::{Action, FilesFilter, FilesSort, SharedFileRow};
use crate::pdf_viewer::FileCategory;
use crate::theme::{self, Icon, Palette};

use super::widgets;

/// Left panel rendered in place of the chat list when `app.page == Page::Files`.
pub fn sidebar(app: &mut App, ui: &mut egui::Ui) {
    let palette = app.palette;
    let panel = egui::Panel::left("files-sidebar")
        .resizable(true)
        .default_size(app.settings.sidebar_width)
        .size_range(260.0..=520.0)
        .show_separator_line(false)
        .frame(Frame::new().fill(palette.sidebar()).inner_margin(Margin::ZERO));

    let response = panel.show(ui, |ui| {
        Frame::new()
            .inner_margin(Margin {
                left: 14,
                right: 14,
                top: 12,
                bottom: 10,
            })
            .show(ui, |ui| {
                // Header row.
                ui.horizontal(|ui| {
                    theme::text(ui, "Files", theme::bold(20.0), palette.text);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::icon_button(
                            ui,
                            Icon::Refresh,
                            17.0,
                            palette.secondary,
                            palette.text,
                            "Refresh files",
                        )
                        .clicked()
                        {
                            app.actions.push(Action::RefreshAllFiles);
                        }
                    });
                });
                ui.add_space(10.0);

                // Pill search field.
                let width = ui.available_width();
                widgets::search_field(
                    ui,
                    &palette,
                    egui::Id::unique("files-overview-search"),
                    &mut app.files_search,
                    "Search files or chats",
                    width,
                );
                ui.add_space(12.0);

                // Category navigation list (mirrors WhatsApp Settings/Calls sidebar).
                let counts = category_counts(&app.all_files);
                egui::ScrollArea::vertical()
                    .id_salt("files-categories")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for filter in FilesFilter::ALL {
                            let selected = app.files_filter == filter;
                            let count = counts[filter_index(filter)];
                            let icon = match filter {
                                FilesFilter::All => Icon::FileText,
                                FilesFilter::Pdf => Icon::FileText,
                                FilesFilter::Documents => Icon::FileText,
                                FilesFilter::Spreadsheets => Icon::ListChecks,
                                FilesFilter::Presentations => Icon::Monitor,
                                FilesFilter::Archives => Icon::Archive,
                                FilesFilter::CodeText => Icon::Keyboard,
                                FilesFilter::Downloaded => Icon::Download,
                            };
                            let accent = match filter {
                                FilesFilter::Pdf => FileCategory::Pdf.badge_color(),
                                FilesFilter::Documents => FileCategory::Document.badge_color(),
                                FilesFilter::Spreadsheets => FileCategory::Spreadsheet.badge_color(),
                                FilesFilter::Presentations => FileCategory::Presentation.badge_color(),
                                FilesFilter::Archives => FileCategory::Archive.badge_color(),
                                FilesFilter::CodeText => FileCategory::CodeText.badge_color(),
                                _ => palette.accent,
                            };
                            if category_row(ui, &palette, icon, accent, filter.label(), count, selected)
                                .clicked()
                            {
                                app.files_filter = filter;
                            }
                        }

                        ui.add_space(14.0);
                        // Storage summary card.
                        let downloaded_count =
                            app.all_files.iter().filter(|f| f.path.is_some()).count();
                        let downloaded_bytes: u64 = app
                            .all_files
                            .iter()
                            .filter(|f| f.path.is_some())
                            .map(|f| f.size)
                            .sum();
                        Frame::new()
                            .fill(palette.surface)
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                theme::text(
                                    ui,
                                    "Local downloads",
                                    theme::semibold(12.5),
                                    palette.text,
                                );
                                ui.add_space(3.0);
                                theme::text(
                                    ui,
                                    format!(
                                        "{downloaded_count} of {} files cached ({})",
                                        app.all_files.len(),
                                        crate::util::bytes(downloaded_bytes)
                                    ),
                                    theme::regular(11.5),
                                    palette.secondary,
                                );
                            });
                    });
            });
    });

    let width = response.response.rect.width();
    if (width - app.settings.sidebar_width).abs() > 1.0 {
        app.settings.sidebar_width = width;
        app.actions.push(Action::SettingsChanged);
    }
    widgets::paint_edge_beside(ui, &palette, response.response.rect);
}

/// Right main pane showing filtered files in Grid (with PDF cover previews) or List mode.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let palette = app.palette;
    let locale = app.locale;

    // Trigger initial load once when opening Page::Files.
    if !app.all_files_loaded {
        app.all_files_loaded = true;
        app.actions.push(Action::RefreshAllFiles);
    }

    let query = crate::util::search_key(app.files_search.trim());
    let mut items: Vec<&SharedFileRow> = app
        .all_files
        .iter()
        .filter(|row| matches_filter(row, app.files_filter))
        .filter(|row| {
            query.is_empty()
                || crate::util::search_key(&row.file_name).contains(&query)
                || crate::util::search_key(&row.chat_name).contains(&query)
                || crate::util::search_key(&row.sender).contains(&query)
        })
        .collect();

    match app.files_sort {
        FilesSort::Newest => items.sort_by(|a, b| b.timestamp.cmp(&a.timestamp)),
        FilesSort::Oldest => items.sort_by(|a, b| a.timestamp.cmp(&b.timestamp)),
        FilesSort::Largest => items.sort_by(|a, b| b.size.cmp(&a.size)),
        FilesSort::NameAsc => {
            items.sort_by(|a, b| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()))
        }
    }

    // Header bar.
    let header_frame = Frame::new()
        .fill(palette.panel)
        .inner_margin(Margin::symmetric(20, 12));
    header_frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                theme::text(ui, app.files_filter.label(), theme::bold(18.0), palette.text);
                theme::text(
                    ui,
                    format!("{} files across unlocked chats", items.len()),
                    theme::regular(12.0),
                    palette.secondary,
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if widgets::chip_button(ui, &palette, "List", !app.files_grid_mode).clicked() {
                    app.files_grid_mode = false;
                }
                if widgets::chip_button(ui, &palette, "Grid", app.files_grid_mode).clicked() {
                    app.files_grid_mode = true;
                }
                egui::ComboBox::from_id_salt("files-sort-combo")
                    .selected_text(app.files_sort.label())
                    .width(136.0)
                    .show_ui(ui, |ui| {
                        for sort in FilesSort::ALL {
                            ui.selectable_value(&mut app.files_sort, sort, sort.label());
                        }
                    });
            });
        });
    });
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top(),
        Stroke::new(1.0, palette.outline),
    );

    if items.is_empty() {
        widgets::empty_state(
            ui,
            &palette,
            Icon::FileText,
            "No matching files",
            if app.all_files.is_empty() {
                "PDFs and documents shared across your chats will appear here."
            } else {
                "Try clearing your search or switching to another category."
            },
        );
        return;
    }

    let mut actions = Vec::new();
    let grid_mode = app.files_grid_mode;

    Frame::new().inner_margin(Margin::same(18)).show(ui, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("files-overview-list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if grid_mode {
                    let avail = ui.available_width();
                    let cols = ((avail / 250.0).floor() as usize).clamp(1, 5);
                    let gap = 12.0;
                    let card_w = ((avail - gap * (cols.saturating_sub(1) as f32)) / cols as f32)
                        .max(190.0);
                    for chunk in items.chunks(cols) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for row in chunk {
                                draw_grid_card(ui, &palette, locale, row, card_w, &mut actions);
                            }
                        });
                        ui.add_space(gap);
                    }
                } else {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    for row in &items {
                        draw_list_row(ui, &palette, locale, row, &mut actions);
                    }
                }
            });
    });

    app.actions.extend(actions);
}

fn draw_grid_card(
    ui: &mut egui::Ui,
    palette: &Palette,
    locale: crate::i18n::Locale,
    row: &SharedFileRow,
    width: f32,
    actions: &mut Vec<Action>,
) {
    let cat = FileCategory::classify(&row.file_name, &row.mime);
    let resp = Frame::new()
        .fill(palette.panel)
        .stroke(Stroke::new(1.0, palette.outline))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(width - 20.0);
            // Preview header area (PDF page-1 thumbnail or stylized type banner).
            let preview_h = 112.0;
            let (preview_rect, preview_resp) =
                ui.allocate_exact_size(vec2(ui.available_width(), preview_h), Sense::click());
            ui.painter()
                .rect_filled(preview_rect, CornerRadius::same(8), palette.surface);

            if let Some(thumb) = row.thumbnail.as_deref()
                && !thumb.is_empty()
            {
                let uri = super::conversation::thumbnail_uri(
                    ui.ctx(),
                    &row.chat,
                    &row.message_id,
                    thumb,
                );
                egui::Image::new(uri)
                    .fit_to_exact_size(preview_rect.size())
                    .corner_radius(CornerRadius::same(8))
                    .paint_at(ui, preview_rect);
            } else {
                let badge = Rect::from_center_size(preview_rect.center(), vec2(58.0, 38.0));
                ui.painter()
                    .rect_filled(badge, CornerRadius::same(8), cat.badge_color());
                ui.painter().text(
                    badge.center(),
                    egui::Align2::CENTER_CENTER,
                    cat.badge(),
                    theme::bold(14.0),
                    Color32::WHITE,
                );
            }

            // Corner type pill on preview.
            let pill = Rect::from_min_size(preview_rect.min + vec2(8.0, 8.0), vec2(40.0, 20.0));
            ui.painter()
                .rect_filled(pill, CornerRadius::same(5), cat.badge_color());
            ui.painter().text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                cat.badge(),
                theme::bold(10.0),
                Color32::WHITE,
            );

            if preview_resp
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                push_primary_file_action(row, actions);
            }

            ui.add_space(8.0);
            let title = widgets::line(
                ui,
                &row.file_name,
                theme::semibold(13.0),
                palette.text,
                ui.available_width(),
                1,
            );
            title.paint_in(ui, palette.text);

            let mut detail = Vec::new();
            if let Some(pages) = row.pages.filter(|&p| p > 0) {
                detail.push(format!("{pages}p"));
            }
            detail.push(crate::util::bytes(row.size));
            detail.push(crate::util::chat_stamp(locale, row.timestamp));
            theme::text(ui, detail.join(" · "), theme::regular(11.5), palette.secondary);

            let chat_line = widgets::line(
                ui,
                &row.chat_name,
                theme::regular(11.5),
                palette.dim,
                ui.available_width(),
                1,
            );
            chat_line.paint_in(ui, palette.dim);

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let open_label = if row.path.is_some() {
                    if crate::pdf_viewer::is_pdf_path(row.path.as_deref().unwrap()) {
                        "Read PDF"
                    } else if crate::pdf_viewer::is_quick_previewable(row.path.as_deref().unwrap()) {
                        "Preview"
                    } else {
                        "Open"
                    }
                } else {
                    "Download"
                };
                if widgets::chip_button(ui, palette, open_label, row.path.is_some()).clicked() {
                    push_primary_file_action(row, actions);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::icon_button(
                        ui,
                        Icon::MessageCircle,
                        15.0,
                        palette.secondary,
                        palette.text,
                        "Jump to message",
                    )
                    .clicked()
                    {
                        actions.push(Action::OpenMessage {
                            chat: row.chat.clone(),
                            message: row.message_id.clone(),
                        });
                    }
                    if let Some(path) = &row.path
                        && theme::icon_button(
                            ui,
                            Icon::Download,
                            15.0,
                            palette.secondary,
                            palette.text,
                            "Save copy as…",
                        )
                        .clicked()
                    {
                        actions.push(Action::SaveAttachmentAs {
                            path: path.clone(),
                            name: row.file_name.clone(),
                        });
                    }
                });
            });
        })
        .response;
    let _ = resp;
}

fn draw_list_row(
    ui: &mut egui::Ui,
    palette: &Palette,
    locale: crate::i18n::Locale,
    row: &SharedFileRow,
    actions: &mut Vec<Action>,
) {
    let cat = FileCategory::classify(&row.file_name, &row.mime);
    Frame::new()
        .fill(palette.panel)
        .stroke(Stroke::new(1.0, palette.outline))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (tile, tile_resp) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::click());
                ui.painter()
                    .rect_filled(tile, CornerRadius::same(8), cat.badge_color());
                ui.painter().text(
                    tile.center(),
                    egui::Align2::CENTER_CENTER,
                    cat.badge(),
                    theme::bold(11.0),
                    Color32::WHITE,
                );
                if tile_resp
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    push_primary_file_action(row, actions);
                }

                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let text_w = (ui.available_width() - 180.0).max(120.0);
                    let title = widgets::line(
                        ui,
                        &row.file_name,
                        theme::semibold(13.5),
                        palette.text,
                        text_w,
                        1,
                    );
                    title.paint_in(ui, palette.text);
                    let mut meta = vec![row.chat_name.clone()];
                    if let Some(pages) = row.pages.filter(|&p| p > 0) {
                        meta.push(format!("{pages} pages"));
                    }
                    meta.push(crate::util::bytes(row.size));
                    meta.push(crate::util::chat_stamp(locale, row.timestamp));
                    theme::text(ui, meta.join(" · "), theme::regular(12.0), palette.secondary);
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::icon_button(
                        ui,
                        Icon::MessageCircle,
                        16.0,
                        palette.secondary,
                        palette.text,
                        "Jump to chat",
                    )
                    .clicked()
                    {
                        actions.push(Action::OpenMessage {
                            chat: row.chat.clone(),
                            message: row.message_id.clone(),
                        });
                    }
                    if let Some(path) = &row.path {
                        if theme::icon_button(
                            ui,
                            Icon::ExternalLink,
                            16.0,
                            palette.secondary,
                            palette.text,
                            "Open in external app",
                        )
                        .clicked()
                        {
                            actions.push(Action::OpenFile(path.clone()));
                        }
                        if widgets::chip_button(
                            ui,
                            palette,
                            if crate::pdf_viewer::is_pdf_path(path) {
                                "Read PDF"
                            } else if crate::pdf_viewer::is_quick_previewable(path) {
                                "Preview"
                            } else {
                                "Open"
                            },
                            true,
                        )
                        .clicked()
                        {
                            push_primary_file_action(row, actions);
                        }
                    } else if widgets::chip_button(ui, palette, "Download", false).clicked() {
                        push_primary_file_action(row, actions);
                    }
                });
            });
        });
}

fn push_primary_file_action(row: &SharedFileRow, actions: &mut Vec<Action>) {
    if let Some(path) = &row.path {
        if crate::pdf_viewer::is_quick_previewable(path) {
            actions.push(Action::OpenDocument {
                path: path.clone(),
                file_name: row.file_name.clone(),
                chat: row.chat.clone(),
                message: row.message_id.clone(),
                sender: row.sender.clone(),
                timestamp: row.timestamp,
            });
        } else {
            actions.push(Action::OpenFile(path.clone()));
        }
    } else {
        actions.push(Action::Download {
            manual: true,
            card: None,
            chat: row.chat.clone(),
            message: row.message_id.clone(),
        });
    }
}

fn category_row(
    ui: &mut egui::Ui,
    palette: &Palette,
    icon: Icon,
    icon_tint: Color32,
    label: &str,
    count: usize,
    selected: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    if ui.is_rect_visible(rect) {
        if selected {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), palette.surface_active);
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), palette.surface_hover);
        }
        let icon_box = Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), Vec2::splat(20.0));
        theme::paint_icon(
            ui,
            icon,
            icon_box,
            17.0,
            if selected { icon_tint } else { palette.secondary },
        );
        ui.painter().text(
            pos2(rect.left() + 40.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            if selected {
                theme::semibold(13.5)
            } else {
                theme::medium(13.5)
            },
            palette.text,
        );
        if count > 0 {
            ui.painter().text(
                pos2(rect.right() - 12.0, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                count.to_string(),
                theme::regular(12.0),
                if selected { palette.accent } else { palette.dim },
            );
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn filter_index(f: FilesFilter) -> usize {
    match f {
        FilesFilter::All => 0,
        FilesFilter::Pdf => 1,
        FilesFilter::Documents => 2,
        FilesFilter::Spreadsheets => 3,
        FilesFilter::Presentations => 4,
        FilesFilter::Archives => 5,
        FilesFilter::CodeText => 6,
        FilesFilter::Downloaded => 7,
    }
}

fn matches_filter(row: &SharedFileRow, filter: FilesFilter) -> bool {
    let cat = FileCategory::classify(&row.file_name, &row.mime);
    match filter {
        FilesFilter::All => true,
        FilesFilter::Pdf => cat == FileCategory::Pdf,
        FilesFilter::Documents => cat == FileCategory::Document,
        FilesFilter::Spreadsheets => cat == FileCategory::Spreadsheet,
        FilesFilter::Presentations => cat == FileCategory::Presentation,
        FilesFilter::Archives => cat == FileCategory::Archive,
        FilesFilter::CodeText => cat == FileCategory::CodeText,
        FilesFilter::Downloaded => row.path.is_some(),
    }
}

fn category_counts(files: &[SharedFileRow]) -> [usize; 8] {
    let mut counts = [0usize; 8];
    counts[0] = files.len();
    for f in files {
        match FileCategory::classify(&f.file_name, &f.mime) {
            FileCategory::Pdf => counts[1] += 1,
            FileCategory::Document => counts[2] += 1,
            FileCategory::Spreadsheet => counts[3] += 1,
            FileCategory::Presentation => counts[4] += 1,
            FileCategory::Archive => counts[5] += 1,
            FileCategory::CodeText => counts[6] += 1,
            FileCategory::Other => {}
        }
        if f.path.is_some() {
            counts[7] += 1;
        }
    }
    counts
}
