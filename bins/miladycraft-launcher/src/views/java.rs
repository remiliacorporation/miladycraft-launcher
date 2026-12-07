use iced::widget::{button, column, container, progress_bar, row, scrollable, space, text};
use iced::{Alignment, Element, Length};

use crate::app::{LauncherApp, Message};
use crate::theme;

pub fn view(app: &LauncherApp) -> Element<'_, Message> {
    let header = row![
        text("Java")
            .size(16)
            .font(theme::FONT_MINCHO)
            .color(theme::REMILIA_NAVY),
        space::horizontal(),
        compact_silver("Refresh").on_press(Message::RefreshJavas),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .height(32);

    let mut install_row = row![].spacing(8).align_y(Alignment::Center);
    for major in [8_u32, 17, 21, 25] {
        let label = if app.installing_java_major == Some(major) {
            format!("Installing {major}…")
        } else {
            format!("Temurin {major}")
        };
        let mut btn = button(
            container(text(label).size(12))
                .align_y(Alignment::Center)
                .height(Length::Fill),
        )
        .style(theme::silver_button_style)
        .height(24)
        .padding([0, 12]);
        if app.installing_java_major.is_none() {
            btn = btn.on_press(Message::InstallManagedJava(major));
        }
        install_row = install_row.push(btn);
    }

    let mut installer_col = column![
        text("INSTALL ECLIPSE TEMURIN")
            .size(10)
            .color(theme::INK_MUTED),
        install_row,
    ]
    .spacing(8);

    if let Some(prog) = &app.active_progress
        && prog.instance_id.starts_with("java-")
    {
        let pct = (prog.fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
        installer_col = installer_col.push(
            column![
                row![
                    text(&prog.stage).size(12).color(theme::INK_PRIMARY),
                    space::horizontal(),
                    text(format!("{pct}%")).size(12).color(theme::INK_SECONDARY),
                ],
                progress_bar(0.0..=1.0, prog.fraction.clamp(0.0, 1.0))
                    .style(theme::progress_style)
                    .girth(8),
            ]
            .spacing(4),
        );
    }

    let installer_panel = container(installer_col)
        .style(theme::panel_style)
        .padding(16)
        .width(Length::Fill);

    let mut list_col = column![text("INSTALLED").size(10).color(theme::INK_MUTED)]
        .spacing(4)
        .width(Length::Fill);

    if app.javas.is_empty() {
        list_col = list_col.push(
            text("No Java runtimes detected")
                .size(12)
                .color(theme::INK_MUTED),
        );
    } else {
        for (idx, rt) in app.javas.iter().enumerate() {
            if idx > 0 {
                list_col = list_col.push(theme::h_rule(1, theme::BORDER_LIGHT));
            }
            list_col = list_col.push(
                column![
                    row![
                        text(format!("Java {}", rt.major))
                            .size(14)
                            .color(theme::INK_STRONG),
                        text(format!("{} {}", rt.vendor, rt.version_string))
                            .size(12)
                            .color(theme::INK_SECONDARY),
                        space::horizontal(),
                        text(if rt.managed { "Managed" } else { "System" })
                            .size(12)
                            .color(if rt.managed {
                                theme::STATUS_SUCCESS
                            } else {
                                theme::INK_MUTED
                            }),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    text(rt.java_executable.display().to_string())
                        .size(10)
                        .font(iced::Font::MONOSPACE)
                        .color(theme::INK_MUTED),
                ]
                .spacing(4)
                .padding([8, 0]),
            );
        }
    }

    let list_panel = container(list_col)
        .style(theme::panel_style)
        .padding(16)
        .width(Length::Fill);

    scrollable(
        container(
            column![header, installer_panel, list_panel]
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
