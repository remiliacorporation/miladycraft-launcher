use iced::widget::{
    button, column, container, pick_list, row, scrollable, slider, space, text, text_input, toggler,
};
use iced::{Alignment, Element, Length};
use ss_types::InstanceConfig;

use crate::app::{ALL_JVM_PRESETS, ALL_LOADERS, DetailTab, LauncherApp, Message, Screen};
use crate::theme;

pub fn view(app: &LauncherApp) -> Element<'_, Message> {
    let Some(cfg) = &app.selected_config else {
        return container(
            column![
                text("No instance selected")
                    .size(14)
                    .color(theme::INK_SECONDARY),
                compact_silver("Back").on_press(Message::Navigate(Screen::Instances)),
            ]
            .spacing(12),
        )
        .padding(20)
        .into();
    };

    let is_running = app.running_instance_id.as_deref() == Some(cfg.id.as_str());
    let loader_meta = match &cfg.loader.version {
        Some(v) => format!("{} {v}", cfg.loader.family.display_name()),
        None => cfg.loader.family.display_name().to_owned(),
    };

    let play_btn: Element<'_, Message> = if is_running {
        compact_silver("Stop")
            .on_press(Message::StopRunningGame)
            .into()
    } else {
        button(
            container(text("Play").size(12))
                .align_y(Alignment::Center)
                .height(Length::Fill),
        )
        .style(theme::cobalt_cta_style)
        .height(24)
        .padding([0, 16])
        .on_press(Message::PlayInstance(cfg.id.clone()))
        .into()
    };

    let header = row![
        compact_silver("Back").on_press(Message::Navigate(Screen::Instances)),
        column![
            text(&cfg.name)
                .size(16)
                .font(theme::FONT_MINCHO)
                .color(theme::REMILIA_NAVY),
            text(format!("{} · {}", cfg.minecraft, loader_meta))
                .size(12)
                .color(theme::INK_SECONDARY),
        ]
        .spacing(4)
        .width(Length::Fill),
        play_btn,
        compact_silver("Folder").on_press(Message::OpenInstanceFolder(cfg.id.clone())),
    ]
    .spacing(12)
    .align_y(Alignment::Center);

    let tabs = container(
        row![
            tab_btn("Overview", DetailTab::Overview, app.detail_tab),
            tab_btn(
                &format!("Mods ({})", app.selected_mods.len()),
                DetailTab::Mods,
                app.detail_tab
            ),
            tab_btn("Java", DetailTab::VersionJava, app.detail_tab),
            tab_btn("Patches", DetailTab::Patches, app.detail_tab),
        ]
        .spacing(4),
    )
    .style(theme::segmented_track_style)
    .padding(2);

    let tab_body: Element<'_, Message> = match app.detail_tab {
        DetailTab::Overview => view_overview(app, cfg),
        DetailTab::Mods => view_mods(app),
        DetailTab::VersionJava => view_version_java(app),
        DetailTab::Patches => view_patches(app),
    };

    scrollable(
        container(
            column![header, tabs, tab_body]
                .spacing(12)
                .width(Length::Fill),
        )
        .padding(20)
        .width(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn tab_btn(label: &str, tab: DetailTab, current: DetailTab) -> Element<'static, Message> {
    button(
        container(text(label.to_owned()).size(12))
            .align_y(Alignment::Center)
            .height(Length::Fill),
    )
    .style(theme::tab_button_style(tab == current))
    .height(24)
    .padding([0, 12])
    .on_press(Message::SelectDetailTab(tab))
    .into()
}

fn view_overview<'a>(app: &'a LauncherApp, cfg: &'a InstanceConfig) -> Element<'a, Message> {
    let mut col = column![].spacing(12).width(Length::Fill);

    if let Some(pack) = &cfg.pack {
        col = col.push(
            container(
                row![
                    column![
                        text("PACK").size(10).color(theme::INK_MUTED),
                        text(format!("{} · {}", pack.pack_id, pack.channel))
                            .size(14)
                            .color(theme::INK_STRONG),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    compact_silver("Check Updates")
                        .on_press(Message::SyncInstance(cfg.id.clone(), true)),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .style(theme::panel_style)
            .padding(16)
            .width(Length::Fill),
        );
    }

    let play_mins = cfg.total_play_seconds / 60;
    let mut stats_col = column![
        text("PLAYTIME").size(10).color(theme::INK_MUTED),
        text(format!(
            "{}h {}m · Last played {}",
            play_mins / 60,
            play_mins % 60,
            cfg.last_played_at.as_deref().unwrap_or("never")
        ))
        .size(12)
        .color(theme::INK_PRIMARY),
    ]
    .spacing(8);

    if !cfg.flagship {
        let confirming = app.confirm_delete_id.as_deref() == Some(cfg.id.as_str());
        let delete_row: Element<'_, Message> = if confirming {
            row![
                text("Delete this instance and its files?")
                    .size(12)
                    .color(theme::STATUS_DANGER),
                space::horizontal(),
                compact_silver("Cancel").on_press(Message::CancelDeleteInstance),
                button(
                    container(text("Confirm delete").size(12))
                        .align_y(Alignment::Center)
                        .height(Length::Fill),
                )
                .style(theme::danger_confirm_style)
                .height(24)
                .padding([0, 12])
                .on_press(Message::ConfirmDeleteInstance(cfg.id.clone())),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
        } else {
            row![compact_silver("Delete").on_press(Message::RequestDeleteInstance(cfg.id.clone())),]
                .into()
        };
        stats_col = stats_col
            .push(theme::h_rule(1, theme::BORDER_LIGHT))
            .push(delete_row);
    }

    col = col.push(
        container(stats_col)
            .style(theme::panel_style)
            .padding(16)
            .width(Length::Fill),
    );
    col.into()
}

fn view_mods(app: &LauncherApp) -> Element<'_, Message> {
    let query = app.mod_search.trim().to_ascii_lowercase();
    let filtered: Vec<_> = app
        .selected_mods
        .iter()
        .filter(|m| {
            query.is_empty()
                || m.filename.to_ascii_lowercase().contains(&query)
                || m.mod_id
                    .as_deref()
                    .is_some_and(|id| id.to_ascii_lowercase().contains(&query))
        })
        .collect();

    let toolbar = row![
        text_input("Filter mods", &app.mod_search)
            .style(theme::input_style)
            .size(12)
            .padding([4, 8])
            .on_input(Message::ModSearchChanged)
            .width(Length::Fill),
        compact_silver("Add JAR").on_press(Message::AddLocalModJar),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let mut list = column![toolbar].spacing(8).width(Length::Fill);

    if filtered.is_empty() {
        list = list.push(text("No mods").size(12).color(theme::INK_MUTED));
    } else {
        for (idx, m) in filtered.into_iter().take(250).enumerate() {
            if idx > 0 {
                list = list.push(theme::h_rule(1, theme::BORDER_LIGHT));
            }
            let size_kb = m.size_bytes / 1024;
            let meta = match &m.mod_id {
                Some(id) => format!("{size_kb} KiB · {id}"),
                None => format!("{size_kb} KiB"),
            };

            let mut actions = row![
                compact_silver(if m.enabled { "Disable" } else { "Enable" })
                    .on_press(Message::ToggleMod(m.filename.clone())),
            ]
            .spacing(8);

            if !m.pack_managed {
                actions = actions.push(
                    compact_silver("Remove").on_press(Message::RemoveMod(m.filename.clone())),
                );
            }

            list = list.push(
                row![
                    column![
                        text(&m.filename).size(12).color(if m.enabled {
                            theme::INK_STRONG
                        } else {
                            theme::INK_MUTED
                        }),
                        text(meta).size(10).color(theme::INK_MUTED),
                    ]
                    .spacing(4)
                    .width(Length::Fill),
                    actions,
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .padding([4, 0]),
            );
        }
    }

    container(list)
        .style(theme::panel_style)
        .padding(16)
        .width(Length::Fill)
        .into()
}

fn view_version_java(app: &LauncherApp) -> Element<'_, Message> {
    let d = &app.detail_draft;
    let max_ram_slider = ss_java::safe_memory_ceiling_mb(app.system_ram_mb).clamp(2048, 32768);

    container(
        column![
            text("LOADER").size(10).color(theme::INK_MUTED),
            row![
                column![
                    text("Minecraft").size(12).color(theme::INK_SECONDARY),
                    text_input("1.21.1", &d.minecraft)
                        .style(theme::input_style)
                        .size(12)
                        .padding([4, 8])
                        .on_input(Message::DetailMcChanged),
                ]
                .spacing(4)
                .width(140),
                column![
                    text("Loader").size(12).color(theme::INK_SECONDARY),
                    pick_list(
                        &ALL_LOADERS[..],
                        Some(d.loader_family),
                        Message::DetailLoaderFamilyChanged,
                    )
                    .text_size(12)
                    .width(140),
                ]
                .spacing(4),
                column![
                    text("Version").size(12).color(theme::INK_SECONDARY),
                    text_input("Loader version", &d.loader_version)
                        .style(theme::input_style)
                        .size(12)
                        .padding([4, 8])
                        .on_input(Message::DetailLoaderVerChanged)
                        .width(Length::Fill),
                ]
                .spacing(4)
                .width(Length::Fill),
            ]
            .spacing(8),
            theme::h_rule(1, theme::BORDER_LIGHT),
            text("JAVA & MEMORY").size(10).color(theme::INK_MUTED),
            row![
                column![
                    text("Garbage collector")
                        .size(12)
                        .color(theme::INK_SECONDARY),
                    pick_list(
                        &ALL_JVM_PRESETS[..],
                        Some(d.jvm_preset),
                        Message::DetailJvmPresetChanged,
                    )
                    .text_size(12)
                    .width(200),
                ]
                .spacing(4),
                column![
                    text("Java major").size(12).color(theme::INK_SECONDARY),
                    text_input("Auto", &d.java_major)
                        .style(theme::input_style)
                        .size(12)
                        .padding([4, 8])
                        .on_input(Message::DetailJavaMajorChanged)
                        .width(96),
                ]
                .spacing(4),
                column![
                    text("Java executable").size(12).color(theme::INK_SECONDARY),
                    row![
                        text_input("Bundled Temurin", &d.java_override)
                            .style(theme::input_style)
                            .size(12)
                            .padding([4, 8])
                            .on_input(Message::DetailJavaOverrideChanged)
                            .width(Length::Fill),
                        compact_silver("Browse").on_press(Message::DetailPickJavaExe),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                ]
                .spacing(4)
                .width(Length::Fill),
            ]
            .spacing(8),
            column![
                row![
                    text("Memory").size(12).color(theme::INK_SECONDARY),
                    space::horizontal(),
                    text(format!(
                        "{:.1} GiB ({} MiB)",
                        d.memory_max_mb as f32 / 1024.0,
                        d.memory_max_mb
                    ))
                    .size(12)
                    .color(theme::INK_PRIMARY),
                ],
                slider(
                    1024..=max_ram_slider,
                    d.memory_max_mb.clamp(1024, max_ram_slider),
                    Message::DetailMemorySliderChanged,
                )
                .step(128_u32),
            ]
            .spacing(4),
            column![
                text("JVM arguments").size(12).color(theme::INK_SECONDARY),
                text_input("Optional flags", &d.extra_jvm_args)
                    .style(theme::input_style)
                    .size(12)
                    .padding([4, 8])
                    .on_input(Message::DetailJvmArgsChanged),
            ]
            .spacing(4),
            theme::h_rule(1, theme::BORDER_LIGHT),
            row![
                column![
                    text("Quick-play server")
                        .size(12)
                        .color(theme::INK_SECONDARY),
                    text_input("host:port", &d.quick_play_server)
                        .style(theme::input_style)
                        .size(12)
                        .padding([4, 8])
                        .on_input(Message::DetailQuickPlayChanged),
                ]
                .spacing(4)
                .width(Length::Fill),
                column![
                    text("Width").size(12).color(theme::INK_SECONDARY),
                    text_input("Default", &d.window_width)
                        .style(theme::input_style)
                        .size(12)
                        .padding([4, 8])
                        .on_input(Message::DetailWinWidthChanged)
                        .width(88),
                ]
                .spacing(4),
                column![
                    text("Height").size(12).color(theme::INK_SECONDARY),
                    text_input("Default", &d.window_height)
                        .style(theme::input_style)
                        .size(12)
                        .padding([4, 8])
                        .on_input(Message::DetailWinHeightChanged)
                        .width(88),
                ]
                .spacing(4),
            ]
            .spacing(8),
            row![
                toggler(d.quick_play_enabled)
                    .label("Join server on launch")
                    .text_size(12)
                    .on_toggle(Message::DetailQuickPlayToggle),
                space::horizontal(),
                compact_silver("Save").on_press(Message::SaveInstanceDetail),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(12),
    )
    .style(theme::panel_style)
    .padding(16)
    .width(Length::Fill)
    .into()
}

fn view_patches(app: &LauncherApp) -> Element<'_, Message> {
    let mut col = column![].spacing(12).width(Length::Fill);

    if app.selected_patch_ledger.files.is_empty() {
        col = col.push(
            text("No managed config patches")
                .size(12)
                .color(theme::INK_MUTED),
        );
    } else {
        for (file, keys) in &app.selected_patch_ledger.files {
            let mut file_col = column![
                text(format!("{file} ({})", keys.len()))
                    .size(12)
                    .font(iced::Font::MONOSPACE)
                    .color(theme::REMILIA_NAVY),
            ]
            .spacing(4);

            for (idx, (k, rec)) in keys.iter().take(120).enumerate() {
                if idx > 0 {
                    file_col = file_col.push(theme::h_rule(1, theme::BORDER_LIGHT));
                }
                let (tag, color) = if rec.diverged {
                    ("Custom", theme::STATUS_WARNING)
                } else {
                    ("Pack", theme::STATUS_SUCCESS)
                };
                file_col = file_col.push(
                    row![
                        text(k)
                            .size(12)
                            .font(iced::Font::MONOSPACE)
                            .color(theme::INK_STRONG)
                            .width(Length::Fill),
                        text(rec.last_written.to_string())
                            .size(12)
                            .font(iced::Font::MONOSPACE)
                            .color(theme::INK_SECONDARY),
                        text(tag).size(12).color(color),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .padding([4, 0]),
                );
            }
            col = col.push(file_col);
        }
    }

    container(col)
        .style(theme::panel_style)
        .padding(16)
        .width(Length::Fill)
        .into()
}

fn compact_silver(label: &'static str) -> button::Button<'static, Message> {
    button(
        container(text(label).size(12))
            .align_y(Alignment::Center)
            .height(Length::Fill),
    )
    .style(theme::silver_button_style)
    .height(24)
    .padding([0, 12])
}
