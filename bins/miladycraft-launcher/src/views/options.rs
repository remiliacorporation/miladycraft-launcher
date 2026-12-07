use iced::widget::{
    button, column, container, pick_list, progress_bar, row, scrollable, slider, space, text,
    text_input, toggler,
};
use iced::{Alignment, Element, Length};
use ss_types::JvmTuningPreset;

use crate::app::{ALL_JVM_PRESETS, LauncherApp, Message};
use crate::theme;

pub fn view(app: &LauncherApp) -> Element<'_, Message> {
    let safe_ceiling = ss_java::safe_memory_ceiling_mb(app.system_ram_mb).clamp(2048, 32768);
    let current_mem = app.effective_flagship_memory_mb();
    let mem_gib = format!("{:.1} GiB", current_mem as f32 / 1024.0);

    let is_custom_mem = app
        .flagship_config
        .as_ref()
        .is_some_and(|c| c.memory_max_mb.is_some());

    let mut auto_btn = compact_silver("Auto");
    if is_custom_mem {
        auto_btn = auto_btn.on_press(Message::FlagshipMemoryAuto);
    }

    let memory_row = row![
        text("Memory").size(12).color(theme::INK_STRONG).width(120),
        slider(
            1024..=safe_ceiling,
            current_mem.clamp(1024, safe_ceiling),
            Message::FlagshipMemoryChanged,
        )
        .step(128_u32)
        .width(Length::Fill),
        text(mem_gib).size(12).color(theme::INK_PRIMARY).width(56),
        auto_btn,
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .height(32);

    let join_row = row![
        text("Join server on launch")
            .size(12)
            .color(theme::INK_STRONG),
        space::horizontal(),
        toggler(app.settings.direct_join_flagship).on_toggle(Message::ToggleDirectJoin),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .height(32);

    let power_row = row![
        text("Power Mode").size(12).color(theme::INK_STRONG),
        space::horizontal(),
        toggler(app.power_mode).on_toggle(Message::SetPowerMode),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .height(32);

    let internal_row = row![
        text("Internal channels").size(12).color(theme::INK_STRONG),
        space::horizontal(),
        toggler(app.settings.show_internal_channels).on_toggle(Message::ToggleInternalChannels),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .height(32);

    let mut launcher_section = column![
        section_caption("LAUNCHER"),
        power_row,
        theme::h_rule(1, theme::BORDER_LIGHT),
        internal_row,
    ]
    .spacing(4)
    .width(Length::Fill);

    if app.settings.show_internal_channels {
        let mut seg_row = row![].spacing(4);
        for ch in &app.core.flagship.channels {
            let active = ch.id == app.active_channel_id;
            seg_row = seg_row.push(
                button(
                    container(text(ch.id.to_ascii_uppercase()).size(12))
                        .align_y(Alignment::Center)
                        .height(Length::Fill),
                )
                .style(theme::tab_button_style(active))
                .height(24)
                .padding([0, 12])
                .on_press(Message::SelectFlagshipChannel(ch.id.clone())),
            );
        }
        let channel_row = row![
            text("Channel").size(12).color(theme::INK_STRONG),
            space::horizontal(),
            container(seg_row)
                .style(theme::segmented_track_style)
                .padding(2),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .height(32);

        launcher_section = launcher_section
            .push(theme::h_rule(1, theme::BORDER_LIGHT))
            .push(channel_row);
    }

    let adv_header = row![
        section_caption("ADVANCED"),
        space::horizontal(),
        compact_silver(if app.options_advanced_open {
            "Hide"
        } else {
            "Show"
        })
        .on_press(Message::ToggleOptionsAdvanced),
    ]
    .align_y(Alignment::Center)
    .height(24);

    let mut adv_section = column![adv_header].spacing(4).width(Length::Fill);

    if app.options_advanced_open {
        let java_major = app
            .flagship_config
            .as_ref()
            .and_then(|c| c.java_major)
            .or_else(|| app.active_flagship_channel().map(|c| c.java_major))
            .unwrap_or(25);
        let java_override = app
            .flagship_config
            .as_ref()
            .and_then(|c| c.java_override.as_ref());
        let managed_java = app
            .javas
            .iter()
            .find(|j| j.managed && j.major == java_major);
        let java_label = match (java_override, managed_java) {
            (Some(p), _) => p
                .file_name()
                .and_then(|n| n.to_str())
                .map_or_else(|| p.display().to_string(), str::to_owned),
            (None, Some(rt)) => format!("Temurin {} (ready)", rt.version_string),
            (None, None) => format!("Temurin {java_major} (auto on Play)"),
        };

        let mut java_controls = row![text(java_label).size(12).color(theme::INK_SECONDARY)]
            .spacing(8)
            .align_y(Alignment::Center);
        if java_override.is_none() && managed_java.is_none() {
            let mut install_btn =
                compact_silver(if app.installing_java_major == Some(java_major) {
                    "Installing…"
                } else {
                    "Install"
                });
            if app.installing_java_major.is_none() {
                install_btn = install_btn.on_press(Message::InstallManagedJava(java_major));
            }
            java_controls = java_controls.push(install_btn);
        }
        java_controls =
            java_controls.push(compact_silver("Browse").on_press(Message::FlagshipPickJavaExe));
        if java_override.is_some() {
            java_controls = java_controls
                .push(compact_silver("Reset").on_press(Message::FlagshipClearJavaOverride));
        }

        let java_row = row![
            text("Java").size(12).color(theme::INK_STRONG),
            space::horizontal(),
            java_controls,
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .height(32);

        let current_preset = app
            .flagship_config
            .as_ref()
            .map_or(JvmTuningPreset::ClientBalanced, |c| c.jvm_preset);

        let gc_row = row![
            text("Garbage collector").size(12).color(theme::INK_STRONG),
            space::horizontal(),
            pick_list(
                &ALL_JVM_PRESETS[..],
                Some(current_preset),
                Message::FlagshipJvmPresetChanged,
            )
            .text_size(12)
            .width(180),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .height(32);

        let jvm_args_row = row![
            text("JVM arguments")
                .size(12)
                .color(theme::INK_STRONG)
                .width(120),
            text_input("Optional flags", &app.flagship_jvm_args_input)
                .style(theme::input_style)
                .size(12)
                .padding([4, 8])
                .on_input(Message::FlagshipJvmArgsChanged)
                .on_submit(Message::CommitOptionsTextFields)
                .width(Length::Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .height(32);

        let msa_row = row![
            text("Microsoft client ID")
                .size(12)
                .color(theme::INK_STRONG)
                .width(120),
            text_input("Entra application ID", &app.msa_client_id_input)
                .style(theme::input_style)
                .size(12)
                .padding([4, 8])
                .on_input(Message::MsaClientIdChanged)
                .on_submit(Message::CommitOptionsTextFields)
                .width(Length::Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .height(32);

        let repair_busy = app.active_progress.is_some() || app.running_instance_id.is_some();
        let mut repair_btn = compact_silver(if repair_busy { "Working…" } else { "Repair" });
        if !repair_busy {
            repair_btn = repair_btn.on_press(Message::RepairFlagshipPack);
        }
        let pack_row = row![
            text("Pack integrity").size(12).color(theme::INK_STRONG),
            space::horizontal(),
            repair_btn,
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .height(32);

        let data_row = row![
            text("Data folder").size(12).color(theme::INK_STRONG),
            space::horizontal(),
            compact_silver("Open").on_press(Message::OpenDataFolder),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .height(32);

        adv_section = adv_section.push(java_row);
        if let Some(prog) = &app.active_progress
            && prog.instance_id.starts_with("java-")
        {
            adv_section = adv_section.push(
                progress_bar(0.0..=1.0, prog.fraction.clamp(0.0, 1.0))
                    .style(theme::progress_style)
                    .girth(8),
            );
        }
        adv_section = adv_section
            .push(theme::h_rule(1, theme::BORDER_LIGHT))
            .push(gc_row)
            .push(theme::h_rule(1, theme::BORDER_LIGHT))
            .push(jvm_args_row)
            .push(theme::h_rule(1, theme::BORDER_LIGHT))
            .push(msa_row)
            .push(theme::h_rule(1, theme::BORDER_LIGHT))
            .push(pack_row)
            .push(theme::h_rule(1, theme::BORDER_LIGHT))
            .push(data_row);
    }

    let game_section = column![
        section_caption("GAME"),
        memory_row,
        theme::h_rule(1, theme::BORDER_LIGHT),
        join_row,
    ]
    .spacing(4)
    .width(Length::Fill);

    let col = column![game_section, launcher_section, adv_section]
        .spacing(16)
        .width(Length::Fill);

    let body: Element<'_, Message> = if app.power_mode {
        container(col).max_width(560).padding(20).into()
    } else {
        container(col).padding(16).width(Length::Fill).into()
    };

    scrollable(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn section_caption(label: &'static str) -> Element<'static, Message> {
    text(label).size(10).color(theme::INK_MUTED).into()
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
