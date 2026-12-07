use iced::widget::{
    Space, button, column, container, image, progress_bar, row, space, text, text_input,
};
use iced::{Alignment, Element, Length};
use ss_core::ReminetLinkStatus;

use crate::app::{LauncherApp, Message, PendingAuthFlow, Screen, truncate_line};
use crate::theme;

pub fn view(app: &LauncherApp) -> Element<'_, Message> {
    let channel = app.active_flagship_channel();
    let summary = app.active_flagship_summary();

    let mc_ver = summary
        .map(|s| s.minecraft.as_str())
        .or_else(|| channel.map(|c| c.minecraft_version.as_str()))
        .unwrap_or("1.21.1");
    let meta_line = match summary.and_then(|s| s.pack_version.as_deref()) {
        Some(ver) => format!("{mc_ver} · Pack {ver}"),
        None => mc_ver.to_owned(),
    };

    let mut title_row = row![
        text(&app.core.flagship.brand_title)
            .size(30)
            .font(theme::FONT_MINCHO)
            .color(theme::REMILIA_NAVY),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    if app.is_internal_channel_active() {
        let tag = app.active_channel_id.to_ascii_uppercase();
        title_row = title_row.push(theme::chip(&tag, theme::REMILIA_PINK));
    }

    let hero = row![
        image(app.icon_handle.clone()).width(64).height(64),
        column![
            title_row,
            text(meta_line).size(12).color(theme::INK_SECONDARY),
        ]
        .spacing(4),
    ]
    .spacing(12)
    .align_y(Alignment::Center)
    .height(64)
    .width(Length::Fill);

    let signed_in = app.active_account().is_some();
    let direct_auth_ready = app.has_msa_client_id;
    let is_running = app.running_instance_id.is_some();
    let is_working = app.active_progress.is_some();
    let needs_reminet_link = !app.skip_reminet_gate
        && matches!(app.reminet_status, ReminetLinkStatus::NotLinked)
        && app.active_display_username().is_some();

    let (cta_label, cta_msg): (&'static str, Option<Message>) = if app.pending_auth.is_some() {
        ("WAITING FOR BROWSER…", None)
    } else if app.reminet_pending {
        ("LINKING REMINET…", None)
    } else if !signed_in && direct_auth_ready {
        ("SIGN IN WITH MICROSOFT", Some(Message::StartBrowserLogin))
    } else if is_working {
        if !signed_in && !direct_auth_ready {
            ("PREPARING…", None)
        } else {
            ("STARTING…", None)
        }
    } else if is_running {
        ("PLAYING", None)
    } else if needs_reminet_link {
        ("LINK REMINET & PLAY", Some(Message::LinkReminetAndPlay))
    } else {
        ("PLAY", Some(Message::PlayFlagship))
    };

    let mut cta_btn = button(
        container(text(cta_label).size(20).font(theme::FONT_MINCHO))
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .style(theme::cobalt_cta_style)
    .width(Length::Fill)
    .height(48);

    if let Some(msg) = cta_msg {
        cta_btn = cta_btn.on_press(msg);
    }

    let flagship_id = app.flagship_instance_id();
    let mut check_btn = compact_silver("Check Updates");
    if !is_working && !is_running {
        check_btn = check_btn.on_press(Message::CheckFlagshipUpdate);
    }

    let utilities = row![
        check_btn,
        compact_silver("Open Folder").on_press(Message::OpenInstanceFolder(flagship_id)),
        compact_silver("Console").on_press(Message::Navigate(Screen::Console)),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .height(24);

    let mut content = column![
        hero,
        Space::new().height(16),
        cta_btn,
        Space::new().height(12),
        utilities,
    ]
    .width(Length::Fill)
    .max_width(520);

    if let Some(status) = view_status_slot(app) {
        content = content.push(Space::new().height(12)).push(status);
    }

    container(content)
        .padding([16, 20])
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn view_status_slot(app: &LauncherApp) -> Option<Element<'_, Message>> {
    let needs_reminet_link = !app.skip_reminet_gate
        && matches!(app.reminet_status, ReminetLinkStatus::NotLinked)
        && app.active_display_username().is_some();

    if app.reminet_pending {
        let wait_msg = if app.reminet_tls_blocked {
            "Browser forced HTTPS — paste callback URL"
        } else {
            "Finish RemiNET sign-in in browser"
        };
        let mut actions = row![].spacing(6).align_y(Alignment::Center);
        if let Some(url) = &app.reminet_auth_url {
            actions = actions.push(compact_silver("Copy").on_press(Message::CopyText(url.clone())));
        }
        actions = actions
            .push(compact_silver("Paste URL").on_press(Message::ToggleReminetManualPaste))
            .push(compact_silver("Skip").on_press(Message::SkipReminetAndPlay))
            .push(compact_silver("Cancel").on_press(Message::CancelReminetLogin));

        let mut col = column![
            row![
                text(wait_msg).size(12).color(if app.reminet_tls_blocked {
                    theme::STATUS_WARNING
                } else {
                    theme::INK_SECONDARY
                }),
                space::horizontal(),
                actions,
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(6)
        .width(Length::Fill);

        if app.reminet_manual_open {
            col = col.push(
                row![
                    text_input(
                        "Paste http://127.0.0.1:47235/callback?...",
                        &app.reminet_manual_input,
                    )
                    .style(theme::input_style)
                    .size(12)
                    .padding([4, 8])
                    .on_input(Message::ReminetManualInputChanged)
                    .on_submit(Message::SubmitReminetManualCallback)
                    .width(Length::Fill),
                    compact_silver("Submit").on_press(Message::SubmitReminetManualCallback),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
            if let Some(err) = &app.reminet_manual_error {
                col = col.push(
                    text(truncate_line(err, 68))
                        .size(11)
                        .color(theme::STATUS_DANGER),
                );
            }
        }
        return Some(container(col).width(Length::Fill).into());
    }

    let inner: Element<'_, Message> = if let Some(pending) = &app.pending_auth {
        match pending {
            PendingAuthFlow::Browser => row![
                text("Continue in your browser")
                    .size(12)
                    .color(theme::INK_SECONDARY),
                space::horizontal(),
                compact_silver("Use a code").on_press(Message::StartDeviceCodeLogin),
                compact_silver("Cancel").on_press(Message::CancelPendingAuth),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
            PendingAuthFlow::DeviceCode { challenge } => row![
                text(format!("Code: {}", challenge.user_code))
                    .size(12)
                    .font(iced::Font::MONOSPACE)
                    .color(theme::REMILIA_NAVY),
                space::horizontal(),
                compact_silver("Copy").on_press(Message::CopyText(challenge.user_code.clone())),
                compact_silver("Open")
                    .on_press(Message::OpenUrl(challenge.verification_uri.clone())),
                compact_silver("Cancel").on_press(Message::CancelPendingAuth),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
        }
    } else if let Some(prog) = &app.active_progress {
        let pct = (prog.fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
        column![
            row![
                text(truncate_line(&prog.stage, 48))
                    .size(12)
                    .color(theme::INK_PRIMARY),
                space::horizontal(),
                text(format!("{pct}%")).size(12).color(theme::INK_SECONDARY),
            ]
            .align_y(Alignment::Center),
            progress_bar(0.0..=1.0, prog.fraction.clamp(0.0, 1.0))
                .style(theme::progress_style)
                .girth(8),
        ]
        .spacing(4)
        .width(Length::Fill)
        .into()
    } else if app.running_instance_id.is_some() {
        row![
            text("Running").size(12).color(theme::STATUS_SUCCESS),
            space::horizontal(),
            compact_silver("Stop").on_press(Message::StopRunningGame),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
    } else if let Some(err) = &app.status_error {
        let mut err_row = row![
            text(truncate_line(err, 36))
                .size(12)
                .color(theme::STATUS_DANGER),
            space::horizontal(),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        if app.recovery_actions.is_empty() {
            err_row = err_row
                .push(compact_silver("View log").on_press(Message::Navigate(Screen::Console)));
        } else {
            for action in app.recovery_actions.iter().take(2) {
                err_row = err_row
                    .push(compact_silver(action.label()).on_press(Message::RunRecovery(*action)));
            }
        }
        err_row.into()
    } else if let Some(notice) = &app.status_notice {
        text(truncate_line(notice, 60))
            .size(12)
            .color(theme::INK_SECONDARY)
            .into()
    } else if needs_reminet_link {
        row![
            text("Link RemiNET once before joining")
                .size(12)
                .color(theme::INK_SECONDARY),
            space::horizontal(),
            compact_silver("Already linked").on_press(Message::SkipReminetAndPlay),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into()
    } else if let ReminetLinkStatus::HeldPendingJoin { handle, .. } = &app.reminet_status {
        let msg = match handle {
            Some(h) => format!("RemiNET ready ({h}) — press Play"),
            None => "RemiNET ready — press Play".to_owned(),
        };
        text(msg).size(12).color(theme::REMILIA_NAVY).into()
    } else {
        return None;
    };

    Some(
        container(inner)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .height(28)
            .into(),
    )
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
