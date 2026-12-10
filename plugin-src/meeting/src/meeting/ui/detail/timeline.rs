use super::{super::actions::UiAction, rows};
use crate::meeting::{
    controller::MeetingController,
    i18n::tr,
    store::{MeetingBundle, Segment, Speaker},
};
use crate::session_coordinator::TranslationPreview;
use crate::ui::virtual_list;
use eframe::egui;
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::Arc,
};

const ROW_GAP: f32 = 4.0;
const CARD_PAD_X: i8 = 12;
const CARD_PAD_Y: i8 = 7;
const LINE_GAP: f32 = 2.5;

#[derive(Clone, Copy)]
enum Entry {
    Topic(usize),
    Waiting(usize),
    Segment(usize),
    Preview(usize),
    Empty,
    BottomSpacer,
}

struct Note {
    index: usize,
    text: Option<Arc<egui::Galley>>,
}

struct Row {
    id: egui::Id,
    entry: Entry,
    original: Arc<egui::Galley>,
    translated: Option<Arc<egui::Galley>>,
    speaker: String,
    notes: Vec<Note>,
    show_notes: bool,
    header_height: f32,
}

pub(super) fn render_timeline(
    controller: &mut MeetingController,
    language: crate::i18n::UiLanguage,
    action: &mut UiAction,
    ui: &mut egui::Ui,
) {
    let live = super::active_capture_visible(controller);
    let can_seek = controller.active_meeting_id().is_none();
    let can_merge = controller.can_merge_segments();
    let Some(bundle) = controller.bundle.as_ref() else {
        return;
    };
    let previews = controller.previews.entries();
    let query = controller.search.trim().to_lowercase();
    let mut by_topic: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut by_segment: HashMap<&str, Vec<usize>> = HashMap::new();
    let speakers = bundle
        .speakers
        .iter()
        .map(|speaker| (speaker.id.as_str(), speaker))
        .collect::<HashMap<_, _>>();
    for (index, segment) in bundle.segments.iter().enumerate() {
        by_topic.entry(&segment.topic_id).or_default().push(index);
    }
    for (index, marker) in bundle.markers.iter().enumerate() {
        by_segment
            .entry(&marker.segment_id)
            .or_default()
            .push(index);
    }
    let mut entries = Vec::new();
    for (index, topic) in bundle.topics.iter().enumerate() {
        let topic_matches = topic
            .title
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
            .contains(&query);
        let segments = by_topic
            .get(topic.id.as_str())
            .into_iter()
            .flatten()
            .copied()
            .filter(|index| {
                let segment = &bundle.segments[*index];
                let markers = by_segment.get(segment.id.as_str());
                (!controller.highlights_only || markers.is_some())
                    && (query.is_empty()
                        || topic_matches
                        || segment_matches(segment, &query)
                        || markers.into_iter().flatten().any(|index| {
                            bundle.markers[*index].text.to_lowercase().contains(&query)
                        }))
            })
            .collect::<Vec<_>>();
        if segments.is_empty() && (!query.is_empty() || controller.highlights_only) {
            continue;
        }
        if topic.title.is_some() || bundle.topics.len() > 1 {
            entries.push(Entry::Topic(index));
        }
        let has_inline_previews =
            query.is_empty() && !controller.highlights_only && !previews.is_empty();
        if segments.is_empty() && !has_inline_previews {
            entries.push(Entry::Waiting(index));
        }
        entries.extend(segments.into_iter().map(Entry::Segment));
    }
    if query.is_empty() && !controller.highlights_only {
        for (index, preview) in previews.iter().enumerate() {
            if !preview.source.trim().is_empty()
                || preview
                    .translated
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty())
            {
                entries.push(Entry::Preview(index));
            }
        }
    }
    if entries.is_empty() {
        entries.push(Entry::Empty);
    } else {
        entries.push(Entry::BottomSpacer);
    }
    let evidence = controller.evidence_target.as_deref().and_then(|target| {
        entries.iter().position(
            |entry| matches!(entry, Entry::Segment(index) if bundle.segments[*index].id == target),
        )
    });
    let active_id = controller
        .playback
        .current_segment(&bundle.segments)
        .map(|segment| segment.id.clone());
    let note_drafts = controller.marker_drafts.clone();
    let mut drafts_hash = std::collections::hash_map::DefaultHasher::new();
    for draft in &note_drafts {
        draft.hash(&mut drafts_hash);
    }
    let mut previews_hash = std::collections::hash_map::DefaultHasher::new();
    for preview in previews {
        preview.stream_id.hash(&mut previews_hash);
        preview.turn_id.hash(&mut previews_hash);
        preview.segment_index.hash(&mut previews_hash);
        preview.source.hash(&mut previews_hash);
        preview.translated.hash(&mut previews_hash);
    }
    let revision = egui::IdSalt::new((
        &bundle.meeting.id,
        controller.bundle_revision(),
        &query,
        controller.highlights_only,
        drafts_hash.finish(),
        previews_hash.finish(),
    ));
    let measurements_id = egui::Id::unique("meeting_timeline_measurements");
    let mut measurements = ui
        .data_mut(|data| data.remove_temp::<virtual_list::Measurements<Entry>>(measurements_id))
        .unwrap_or_default();
    let mut notes_changed = false;
    let follow = live && query.is_empty() && !controller.highlights_only;
    let empty_text = tr(
        language,
        if controller.highlights_only && query.is_empty() {
            "No highlights yet. Mark a message to find it here."
        } else {
            "No matching messages"
        },
    );
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        if ui.available_width() < 600.0 {
            ui.spacing_mut().interact_size.y = 32.0;
        }
        let scroll_id = ui.make_persistent_id(egui::IdSalt::new("meeting_timeline_scroll"));
        let geometry_id = scroll_id.with("geometry");
        let target = rows::scroll_target(ui, scroll_id, geometry_id, follow, evidence);
        let viewport = ui.available_rect_before_wrap();
        ui_director::egui::record_output(
            ui,
            "Meeting transcript",
            ui_director::egui::ElementValue::Number(entries.len() as f64),
            viewport,
        );
        let merged = virtual_list::show_subtitle_rows(
            ui,
            "meeting_timeline_scroll",
            ROW_GAP,
            target,
            |row: &virtual_list::MeasuredRow<Entry>| row.id,
            virtual_list::SubtitleMerge {
                enabled: can_merge,
                language,
                index: &|row: &virtual_list::MeasuredRow<Entry>| match row.entry {
                    Entry::Segment(index) => Some(index),
                    _ => None,
                },
                text: &|index| bundle.segments[index].original_text.as_str(),
            },
            |ui| {
                let prepared = measurements.prepare(
                    ui,
                    revision,
                    language,
                    || {
                        entries
                            .iter()
                            .map(|entry| {
                                row_geometry(
                                    ui,
                                    *entry,
                                    bundle,
                                    previews,
                                    &by_segment,
                                    &note_drafts,
                                    empty_text,
                                )
                            })
                            .collect()
                    },
                    |row| {
                        prepare_row(
                            ui,
                            row.entry,
                            bundle,
                            previews,
                            &by_segment,
                            &speakers,
                            &note_drafts,
                            empty_text,
                            language,
                        )
                        .0
                    },
                );
                rows::remember_geometry(
                    ui,
                    geometry_id,
                    prepared.as_ref(),
                    ROW_GAP,
                    viewport.height(),
                );
                prepared
            },
            |ui, _, height, measured| {
                let (_, row) = prepare_row(
                    ui,
                    measured.entry,
                    bundle,
                    previews,
                    &by_segment,
                    &speakers,
                    &note_drafts,
                    empty_text,
                    language,
                );
                ui.push_id(row.id, |ui| match row.entry {
                    Entry::Segment(index) => {
                        let segment = &bundle.segments[index];
                        notes_changed |= render_segment(
                            &row,
                            height,
                            bundle,
                            &mut controller.marker_drafts,
                            can_seek && controller.playback.can_seek_segment(segment),
                            can_merge,
                            active_id.as_deref() == Some(segment.id.as_str()),
                            language,
                            action,
                            ui,
                        );
                    }
                    Entry::Preview(_) => render_preview_row(&row, ui),
                    Entry::BottomSpacer => {}
                    _ => {
                        ui.add(egui::Label::new(row.original.clone()).wrap());
                    }
                });
            },
        );
        if let Some((source, target)) = merged {
            *action = UiAction::MergeSegments(
                bundle.segments[source].id.clone(),
                bundle.segments[target].id.clone(),
            );
        }
    });
    if notes_changed {
        measurements.invalidate();
    }
    ui.data_mut(|data| data.insert_temp(measurements_id, measurements));
    if evidence.is_some() {
        controller.evidence_target = None;
    }
}

fn row_id(bundle: &MeetingBundle, kind: &str, id: &str) -> egui::Id {
    egui::Id::unique(("meeting_row", &bundle.meeting.id, kind, id))
}

fn row_geometry(
    ui: &egui::Ui,
    entry: Entry,
    bundle: &MeetingBundle,
    previews: &[TranslationPreview],
    markers: &HashMap<&str, Vec<usize>>,
    drafts: &HashMap<String, String>,
    empty_text: &str,
) -> virtual_list::MeasuredRow<Entry> {
    let (id, signature) = match entry {
        Entry::Topic(index) => {
            let topic = &bundle.topics[index];
            (
                row_id(bundle, "topic", &topic.id),
                egui::IdSalt::new(&topic.title),
            )
        }
        Entry::Waiting(index) => (
            row_id(bundle, "waiting", &bundle.topics[index].id),
            egui::IdSalt::new(()),
        ),
        Entry::Empty => (row_id(bundle, "empty", ""), egui::IdSalt::new(empty_text)),
        Entry::BottomSpacer => (row_id(bundle, "bottom_spacer", ""), egui::IdSalt::new(())),
        Entry::Preview(index) => {
            let preview = &previews[index];
            (
                egui::Id::unique((
                    "meeting_preview",
                    &bundle.meeting.id,
                    preview.stream_id,
                    &preview.turn_id,
                    preview.segment_index,
                )),
                egui::IdSalt::new((&preview.source, &preview.translated)),
            )
        }
        Entry::Segment(index) => {
            let segment = &bundle.segments[index];
            let id = row_id(bundle, "segment", &segment.id);
            let expanded = ui
                .data(|data| data.get_temp::<bool>(id.with("notes")))
                .unwrap_or(false);
            let notes = markers
                .get(segment.id.as_str())
                .into_iter()
                .flatten()
                .map(|index| {
                    let marker = &bundle.markers[*index];
                    if expanded {
                        drafts.get(&marker.id).unwrap_or(&marker.text)
                    } else {
                        &marker.text
                    }
                })
                .collect::<Vec<_>>();
            (
                id,
                egui::IdSalt::new((
                    &segment.original_text,
                    &segment.translated_text,
                    segment.is_final,
                    expanded,
                    notes,
                )),
            )
        }
    };
    virtual_list::MeasuredRow {
        id,
        signature,
        entry,
    }
}

fn prepare_row(
    ui: &egui::Ui,
    entry: Entry,
    bundle: &MeetingBundle,
    previews: &[TranslationPreview],
    markers: &HashMap<&str, Vec<usize>>,
    speakers: &HashMap<&str, &Speaker>,
    drafts: &HashMap<String, String>,
    empty_text: &str,
    language: crate::i18n::UiLanguage,
) -> (f32, Row) {
    let row_id = |kind, id: &str| row_id(bundle, kind, id);
    if let Entry::Preview(index) = entry {
        let preview = &previews[index];
        let id = egui::Id::unique((
            "meeting_preview",
            &bundle.meeting.id,
            preview.stream_id,
            &preview.turn_id,
            preview.segment_index,
        ));
        let width = (ui.available_width() - 2.0 * CARD_PAD_X as f32).max(1.0);
        let original = rows::text(
            ui,
            egui::RichText::new(&preview.source)
                .size(12.5)
                .color(crate::ui::theme::text_weak()),
            width,
        );
        let translated = preview
            .translated
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .map(|text| {
                rows::text(
                    ui,
                    egui::RichText::new(text)
                        .size(13.5)
                        .color(crate::ui::theme::text_strong()),
                    width,
                )
            });
        let mut heights = Vec::new();
        if !preview.source.trim().is_empty() {
            heights.push(original.size().y);
        }
        if let Some(ref translated_galley) = translated {
            heights.push(translated_galley.size().y);
        }
        let height = 2.0 * CARD_PAD_Y as f32
            + heights.iter().sum::<f32>()
            + LINE_GAP * heights.len().saturating_sub(1) as f32;
        return (
            height,
            Row {
                id,
                entry,
                original,
                translated,
                speaker: String::new(),
                notes: Vec::new(),
                show_notes: false,
                header_height: 0.0,
            },
        );
    }
    if matches!(entry, Entry::BottomSpacer) {
        return (
            12.0,
            Row {
                id: row_id("bottom_spacer", ""),
                entry,
                original: rows::text(ui, egui::RichText::new(""), 1.0),
                translated: None,
                speaker: String::new(),
                notes: Vec::new(),
                show_notes: false,
                header_height: 0.0,
            },
        );
    }
    let Entry::Segment(index) = entry else {
        let (id, text, extra) = match entry {
            Entry::Topic(index) => {
                let topic = &bundle.topics[index];
                (
                    row_id("topic", &topic.id),
                    egui::RichText::new(
                        topic
                            .title
                            .as_deref()
                            .unwrap_or_else(|| tr(language, "Untitled topic")),
                    )
                    .size(14.0)
                    .strong()
                    .color(crate::ui::theme::text_strong()),
                    6.0,
                )
            }
            Entry::Waiting(index) => (
                row_id("waiting", &bundle.topics[index].id),
                egui::RichText::new(tr(language, "Waiting for conversation…"))
                    .italics()
                    .color(crate::ui::theme::text_weak()),
                0.0,
            ),
            _ => (
                row_id("empty", ""),
                egui::RichText::new(empty_text).color(crate::ui::theme::text_weak()),
                0.0,
            ),
        };
        let original = rows::text(ui, text, ui.available_width());
        return (
            original.size().y + extra,
            Row {
                id,
                entry,
                original,
                translated: None,
                speaker: String::new(),
                notes: Vec::new(),
                show_notes: false,
                header_height: 0.0,
            },
        );
    };
    let segment = &bundle.segments[index];
    let id = row_id("segment", &segment.id);
    let show_notes = ui
        .data(|data| data.get_temp::<bool>(id.with("notes")))
        .unwrap_or(false);
    let width = (ui.available_width() - 2.0 * CARD_PAD_X as f32).max(1.0);
    let original = rows::text(
        ui,
        egui::RichText::new(&segment.original_text)
            .size(12.5)
            .color(crate::ui::theme::text_weak()),
        width,
    );
    let translated = segment.translated_text.as_ref().map(|text| {
        rows::text(
            ui,
            egui::RichText::new(text)
                .size(13.5)
                .color(crate::ui::theme::text_strong()),
            width,
        )
    });
    let header_height = 18.0_f32;
    let mut heights = vec![header_height, original.size().y];
    heights.extend(translated.iter().map(|galley| galley.size().y));
    let notes = markers
        .get(segment.id.as_str())
        .into_iter()
        .flatten()
        .map(|index| {
            let marker = &bundle.markers[*index];
            let text = if show_notes {
                heights.push(super::highlights::editor_height(
                    ui,
                    width,
                    drafts
                        .get(&marker.id)
                        .map(String::as_str)
                        .unwrap_or(&marker.text),
                    &marker.text,
                    language,
                ));
                None
            } else if !marker.text.trim().is_empty() {
                let text = rows::text(
                    ui,
                    egui::RichText::new(&marker.text)
                        .size(12.0)
                        .color(crate::ui::theme::text_normal()),
                    width,
                );
                heights.push(text.size().y);
                Some(text)
            } else {
                None
            };
            Note {
                index: *index,
                text,
            }
        })
        .collect();
    let speaker = segment
        .canonical_speaker_id
        .as_deref()
        .and_then(|id| speakers.get(id))
        .filter(|speaker| !speaker.is_provisional)
        .map(|speaker| crate::compact_speaker_label(&speaker.name).unwrap_or_default())
        .or_else(|| {
            segment
                .speaker_token
                .as_deref()
                .and_then(|token| token.rsplit(':').next())
                .and_then(crate::compact_speaker_label)
        })
        .unwrap_or_else(|| tr(language, "Unknown speaker").to_owned());
    let height = 2.0 * CARD_PAD_Y as f32
        + heights.iter().sum::<f32>()
        + LINE_GAP * heights.len().saturating_sub(1) as f32;
    (
        height,
        Row {
            id,
            entry,
            original,
            translated,
            speaker,
            notes,
            show_notes,
            header_height,
        },
    )
}

fn render_preview_row(row: &Row, ui: &mut egui::Ui) {
    let fill = crate::ui::theme::panel_fill(
        ui.ctx(),
        crate::ui::theme::surface_card().lerp_to_gamma(crate::ui::theme::primary(), 0.06),
    );
    let frame_resp = egui::Frame::new()
        .fill(fill)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(CARD_PAD_X, CARD_PAD_Y))
        .stroke(egui::Stroke::NONE)
        .shadow(crate::ui::theme::shadow_subtle())
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = LINE_GAP;
            if !row.original.text().trim().is_empty() {
                ui.add(egui::Label::new(row.original.clone()).wrap());
            }
            if let Some(text) = &row.translated {
                ui.add(egui::Label::new(text.clone()).wrap());
            }
        });
    let stripe = egui::Rect::from_min_max(
        egui::pos2(
            frame_resp.response.rect.min.x + 2.0,
            frame_resp.response.rect.min.y + 6.0,
        ),
        egui::pos2(
            frame_resp.response.rect.min.x + 4.5,
            frame_resp.response.rect.max.y - 6.0,
        ),
    );
    ui.painter()
        .rect_filled(stripe, 2.0, crate::ui::theme::primary().gamma_multiply(0.75));
}

fn render_segment(
    row: &Row,
    height: f32,
    bundle: &MeetingBundle,
    drafts: &mut HashMap<String, String>,
    can_seek: bool,
    can_merge: bool,
    active: bool,
    language: crate::i18n::UiLanguage,
    action: &mut UiAction,
    ui: &mut egui::Ui,
) -> bool {
    let Entry::Segment(index) = row.entry else {
        return false;
    };
    let mut notes_changed = false;
    let segment = &bundle.segments[index];
    let rect = egui::Rect::from_min_size(
        ui.next_widget_position(),
        egui::vec2(ui.available_width(), height),
    );
    let marked = !row.notes.is_empty();
    let base_fill = crate::ui::theme::panel_fill(ui.ctx(), crate::ui::theme::surface_card());
    let fill = if active {
        base_fill.lerp_to_gamma(crate::ui::theme::primary(), 0.08)
    } else if marked {
        base_fill.lerp_to_gamma(crate::ui::theme::primary(), 0.04)
    } else {
        base_fill
    };
    let frame_resp = egui::Frame::new()
        .fill(fill)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(CARD_PAD_X, CARD_PAD_Y))
        .stroke(egui::Stroke::NONE)
        .shadow(crate::ui::theme::shadow_subtle())
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = LINE_GAP;
            ui.spacing_mut().interact_size.y = row.header_height;
            ui.spacing_mut().button_padding = egui::vec2(4.0, 0.0);
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), row.header_height),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&row.speaker).strong().size(11.5).color(
                                if active {
                                    crate::ui::theme::primary()
                                } else {
                                    crate::ui::theme::text_normal()
                                },
                            ),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&row.speaker);
                    super::timestamp(segment, can_seek, active, language, action, ui);

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let star_label = if marked { "★" } else { "☆" };
                        let star_color = if marked {
                            crate::ui::theme::primary()
                        } else {
                            crate::ui::theme::text_weak()
                        };
                        let star_resp = ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new(star_label)
                                        .size(13.0)
                                        .color(star_color),
                                )
                                .frame(false)
                                .min_size(egui::vec2(18.0, row.header_height)),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(tr(
                                language,
                                if marked {
                                    "Remove highlight"
                                } else {
                                    "Highlight"
                                },
                            ));
                        if star_resp.clicked() {
                            if let Some(note) = row.notes.first() {
                                *action =
                                    UiAction::RemoveMarker(bundle.markers[note.index].id.clone());
                                ui.data_mut(|data| {
                                    data.insert_temp(row.id.with("notes"), false)
                                });
                                notes_changed = true;
                            } else {
                                *action = UiAction::Highlight(segment.id.clone());
                            }
                        }
                        if marked {
                            let note_color = if row.show_notes {
                                crate::ui::theme::primary()
                            } else {
                                crate::ui::theme::text_weak()
                            };
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("✎").size(12.0).color(note_color),
                                    )
                                    .frame(false)
                                    .min_size(egui::vec2(18.0, row.header_height)),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(tr(language, "Add a note (optional)"))
                                .clicked()
                            {
                                ui.data_mut(|data| {
                                    data.insert_temp(row.id.with("notes"), !row.show_notes)
                                });
                                notes_changed = true;
                                ui.ctx().request_discard("Remeasure expanded meeting notes");
                            }
                        }
                    });
                },
            );
            super::sentence_text(
                row.original.clone(),
                &segment.id,
                can_seek,
                can_merge,
                language,
                action,
                ui,
            );
            if let Some(text) = &row.translated {
                super::sentence_text(
                    text.clone(),
                    &segment.id,
                    can_seek,
                    can_merge,
                    language,
                    action,
                    ui,
                );
            }
            for note in &row.notes {
                if row.show_notes {
                    super::highlights::note_editor(
                        &bundle.markers[note.index],
                        drafts,
                        language,
                        action,
                        ui,
                    );
                } else if let Some(text) = &note.text {
                    if ui
                        .add(
                            egui::Label::new(text.clone())
                                .wrap()
                                .sense(egui::Sense::click()),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        ui.data_mut(|data| data.insert_temp(row.id.with("notes"), true));
                        notes_changed = true;
                        ui.ctx().request_discard("Remeasure expanded meeting notes");
                    }
                }
            }
        });
    if active || marked || !segment.is_final {
        let stripe_color = if active {
            crate::ui::theme::primary()
        } else if marked {
            crate::ui::theme::primary().gamma_multiply(0.65)
        } else {
            crate::ui::theme::primary().gamma_multiply(0.45)
        };
        let stripe = egui::Rect::from_min_max(
            egui::pos2(
                frame_resp.response.rect.min.x + 2.0,
                frame_resp.response.rect.min.y + 6.0,
            ),
            egui::pos2(
                frame_resp.response.rect.min.x + 4.5,
                frame_resp.response.rect.max.y - 6.0,
            ),
        );
        ui.painter().rect_filled(stripe, 2.0, stripe_color);
    }
    rows::record(ui, &segment.id, rect);
    notes_changed
}

fn segment_matches(segment: &Segment, query: &str) -> bool {
    segment.original_text.to_lowercase().contains(query)
        || segment
            .translated_text
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
            .contains(query)
}
