use std::fmt::Write as _;

use iced::widget::{
    button, column, container, pick_list, row, scrollable, space, text, text_input,
};
use iced::{Alignment, Element, Length};

use crate::app::{ALL_LOADERS, LauncherApp, Message};
use crate::theme;

pub fn view(app: &LauncherApp) -> Element<'_, Message> {
    let new_btn: Element<'_, Message> = if app.new_instance.open {
        compact_silver("Cancel")
            .on_press(Message::CloseNewInstanceModal)
            .into()
    } else {
        button(
            container(text("New Instance").size(12))
                .align_y(Alignment::Center)
                .height(Length::Fill),
        )
        .style(theme::cobalt_cta_style)
        .height(24)
        .padding([0, 12])
        .on_press(Message::OpenNewInstanceModal)
        .into()
    };

    let header = row![
        text("Instances")
            .size(16)
            .font(theme::FONT_MINCHO)
            .color(theme::REMILIA_NAVY),
        space::horizontal(),
        compact_silver("Import…").on_press(Message::ToggleImportMenu),
        new_btn,
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .height(32);

    let mut page = column![header].spacing(12).width(Length::Fill);

    if app.import_menu_open {
        page = page.push(
            container(
                row![
                    text("IMPORT").size(10).color(theme::INK_MUTED),
                    compact_silver("Prism (.zip)").on_press(Message::ImportPrismZip),
                    compact_silver("Modrinth (.mrpack)").on_press(Message::ImportMrpack),
                    compact_silver("Packwiz folder").on_press(Message::ImportPackwizDir),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .style(theme::panel_style)
            .padding([8, 12])
            .width(Length::Fill),
        );
    }

    if app.new_instance.open {
        page = page.push(view_new_instance_builder(app));
    }

    let mut rows = column![].spacing(4).width(Length::Fill);
    for (idx, inst) in app.instances.iter().enumerate() {
        if idx > 0 {
            rows = rows.push(theme::h_rule(1, theme::BORDER_LIGHT));
        }
        let is_running = app.running_instance_id.as_deref() == Some(inst.id.as_str());
        let loader_str = match &inst.loader.version {
            Some(v) => format!("{} {v}", inst.loader.family.display_name()),
            None => inst.loader.family.display_name().to_owned(),
        };
        let mut meta = format!(
            "{} · {} · {} mods",
            inst.minecraft, loader_str, inst.mod_count
        );
        if let Some(pv) = &inst.pack_version {
            let _ = write!(meta, " · Pack {pv}");
        }

        let action_btn = if is_running {
            compact_silver("Stop").on_press(Message::StopRunningGame)
        } else {
            compact_silver("Play").on_press(Message::PlayInstance(inst.id.clone()))
        };

        rows = rows.push(
            row![
                column![
                    text(&inst.name).size(14).color(theme::INK_STRONG),
                    text(meta).size(12).color(theme::INK_SECONDARY),
                ]
                .spacing(4)
                .width(Length::Fill),
                row![
                    action_btn,
                    compact_silver("Configure")
                        .on_press(Message::OpenInstanceDetail(inst.id.clone())),
                    compact_silver("Folder").on_press(Message::OpenInstanceFolder(inst.id.clone())),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .padding([8, 4]),
        );
    }

    page = page.push(
        container(rows)
            .style(theme::panel_style)
            .padding([4, 12])
            .width(Length::Fill),
    );

    scrollable(container(page).padding(20).width(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn view_new_instance_builder(app: &LauncherApp) -> Element<'_, Message> {
    let draft = &app.new_instance;

    let mc_picker = row![
        text_input("Version", &draft.minecraft)
            .style(theme::input_style)
            .size(12)
            .padding([4, 8])
            .on_input(Message::NewInstanceMcChanged)
            .width(Length::Fill),
        pick_list(
            app.mojang_releases.as_slice(),
            Some(&draft.minecraft),
            Message::NewInstanceMcChanged,
        )
        .text_size(12)
        .placeholder("Release")
        .width(128),
        compact_silver(if app.loading_releases {
            "Loading…"
        } else {
            "Refresh"
        })
        .on_press(Message::FetchMojangReleases),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let loader_row = row![
        column![
            text("Loader").size(12).color(theme::INK_SECONDARY),
            pick_list(
                &ALL_LOADERS[..],
                Some(draft.loader_family),
                Message::NewInstanceLoaderChanged,
            )
            .text_size(12)
            .width(140),
        ]
        .spacing(4),
        column![
            text("Loader version").size(12).color(theme::INK_SECONDARY),
            text_input("Optional for Vanilla", &draft.loader_version)
                .style(theme::input_style)
                .size(12)
                .padding([4, 8])
                .on_input(Message::NewInstanceLoaderVerChanged)
                .width(Length::Fill),
        ]
        .spacing(4)
        .width(Length::Fill),
        column![
            text("Memory (MiB)").size(12).color(theme::INK_SECONDARY),
            text_input("5222", &draft.memory_mb)
                .style(theme::input_style)
                .size(12)
                .padding([4, 8])
                .on_input(Message::NewInstanceMemoryChanged)
                .width(96),
        ]
        .spacing(4),
    ]
    .spacing(8);

    container(
        column![
            text("NEW INSTANCE").size(10).color(theme::INK_MUTED),
            column![
                text("Name").size(12).color(theme::INK_SECONDARY),
                text_input("Instance name", &draft.name)
                    .style(theme::input_style)
                    .size(12)
                    .padding([4, 8])
                    .on_input(Message::NewInstanceNameChanged),
            ]
            .spacing(4),
            column![
                text("Minecraft").size(12).color(theme::INK_SECONDARY),
                mc_picker,
            ]
            .spacing(4),
            loader_row,
            row![
                space::horizontal(),
                compact_silver("Cancel").on_press(Message::CloseNewInstanceModal),
                button(
                    container(text("Create").size(12))
                        .align_y(Alignment::Center)
                        .height(Length::Fill),
                )
                .style(theme::cobalt_cta_style)
                .height(24)
                .padding([0, 12])
                .on_press(Message::CreateNewInstanceSubmit),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(12),
    )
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
