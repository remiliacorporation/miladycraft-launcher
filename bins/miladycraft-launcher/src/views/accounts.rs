use iced::widget::{button, column, container, row, scrollable, space, text, text_input};
use iced::{Alignment, Element, Length};
use ss_core::ReminetLinkStatus;
use ss_types::AccountStatus;

use crate::app::{LauncherApp, Message, PendingAuthFlow, truncate_line};
use crate::theme;

pub fn view(app: &LauncherApp) -> Element<'_, Message> {
    let busy = app.pending_auth.is_some();

    let mut col = column![].spacing(12).width(Length::Fill);

    // 1. MINECRAFT (Single-Account Ergonomics)
    col = col.push(text("MINECRAFT").size(10).color(theme::INK_MUTED));

    let active_ms = app.accounts.iter().find(|a| a.is_microsoft);
    if app.has_msa_client_id {
        if let Some(acct) = active_ms {
            let (status_word, status_color) = match acct.status {
                AccountStatus::Active => ("Active", theme::STATUS_SUCCESS),
                AccountStatus::NeedsReauth => ("Expired", theme::STATUS_DANGER),
                AccountStatus::OfflineOnly => ("Offline", theme::STATUS_WARNING),
                AccountStatus::DevLocal => ("Dev", theme::INK_MUTED),
            };
            let mut acct_row = row![
                text(&acct.username).size(13).color(theme::INK_STRONG),
                text(status_word).size(12).color(status_color),
                space::horizontal(),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if !busy {
                acct_row = acct_row
                    .push(compact_silver("Switch").on_press(Message::SwitchMicrosoftAccount))
                    .push(compact_silver("Sign out").on_press(Message::SignOutMicrosoft));
            }
            col = col.push(
                container(acct_row)
                    .style(theme::panel_style)
                    .padding([10, 12])
                    .width(Length::Fill),
            );
        } else {
            let mut sign_in_btn = button(
                container(text("Sign in with Microsoft").size(12))
                    .align_y(Alignment::Center)
                    .height(Length::Fill),
            )
            .style(theme::cobalt_cta_style)
            .height(32)
            .padding([0, 16]);
            if !busy {
                sign_in_btn = sign_in_btn.on_press(Message::StartBrowserLogin);
            }

            let mut code_btn = button(
                container(text("Use a code").size(12))
                    .align_y(Alignment::Center)
                    .height(Length::Fill),
            )
            .style(theme::silver_button_style)
            .height(32)
            .padding([0, 12]);
            if !busy {
                code_btn = code_btn.on_press(Message::StartDeviceCodeLogin);
            }

            col = col.push(
                row![sign_in_btn, code_btn]
                    .spacing(8)
                    .align_y(Alignment::Center),
            );
        }
    } else {
        let mc_label = app
            .official_profile
            .as_ref()
            .map_or("Minecraft Launcher", |p| p.username.as_str());
        let (mc_status, mc_color, primary_action) = if app.official_launcher_detected.is_some() {
            (
                "Official Launcher",
                theme::STATUS_SUCCESS,
                compact_silver("Switch").on_press(Message::OpenOfficialLauncher),
            )
        } else if app.installing_official_launcher {
            (
                "Installing…",
                theme::INK_SECONDARY,
                compact_silver("Installing…"),
            )
        } else {
            (
                "Auto on Play",
                theme::INK_SECONDARY,
                compact_silver("Install").on_press(Message::InstallOfficialLauncher),
            )
        };
        let handoff_panel = container(
            row![
                text(mc_label).size(13).color(theme::INK_STRONG),
                text(mc_status).size(12).color(mc_color),
                space::horizontal(),
                primary_action,
                compact_silver("Client ID").on_press(Message::OpenAdvancedOptions),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .style(theme::panel_style)
        .padding([10, 12])
        .width(Length::Fill);
        col = col.push(handoff_panel);
    }

    if let Some(pending) = &app.pending_auth {
        let pending_panel: Element<'_, Message> = match pending {
            PendingAuthFlow::Browser => container(
                row![
                    text("Continue in your browser")
                        .size(12)
                        .color(theme::INK_PRIMARY),
                    space::horizontal(),
                    compact_silver("Cancel").on_press(Message::CancelPendingAuth),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .style(theme::panel_style)
            .padding([8, 12])
            .width(Length::Fill)
            .into(),
            PendingAuthFlow::DeviceCode { challenge } => container(
                column![
                    row![
                        text(&challenge.user_code)
                            .size(20)
                            .font(iced::Font::MONOSPACE)
                            .color(theme::REMILIA_NAVY),
                        space::horizontal(),
                        compact_silver("Copy")
                            .on_press(Message::CopyText(challenge.user_code.clone())),
                        compact_silver("Open")
                            .on_press(Message::OpenUrl(challenge.verification_uri.clone())),
                        compact_silver("Cancel").on_press(Message::CancelPendingAuth),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    text(&challenge.verification_uri)
                        .size(10)
                        .font(iced::Font::MONOSPACE)
                        .color(theme::INK_MUTED),
                ]
                .spacing(4),
            )
            .style(theme::panel_style)
            .padding(12)
            .width(Length::Fill)
            .into(),
        };
        col = col.push(pending_panel);
    }

    // 2. REMINET LINKING (Works in Launcher OR In-Game)
    col = col
        .push(theme::h_rule(1, theme::BORDER_LIGHT))
        .push(text("REMINET").size(10).color(theme::INK_MUTED));

    col = col.push(view_reminet_section(app));

    if let Some(err) = &app.status_error {
        col = col.push(
            text(truncate_line(err, 72))
                .size(12)
                .color(theme::STATUS_DANGER),
        );
    } else if let Some(notice) = &app.status_notice {
        col = col.push(
            text(truncate_line(notice, 72))
                .size(12)
                .color(theme::INK_SECONDARY),
        );
    }

    // 3. DEV PROFILES (Power Mode / Internal Channels only)
    if app.power_mode || app.settings.show_internal_channels {
        let dev_accounts: Vec<_> = app.accounts.iter().filter(|a| !a.is_microsoft).collect();
        let mut dev_col = column![
            text("DEV PROFILE").size(10).color(theme::INK_MUTED),
            row![
                text_input("Username", &app.dev_username_input)
                    .style(theme::input_style)
                    .size(12)
                    .padding([4, 8])
                    .on_input(Message::DevUsernameChanged)
                    .on_submit(Message::AddDevAccount)
                    .width(Length::Fill),
                compact_silver("Add").on_press(Message::AddDevAccount),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .height(32),
        ]
        .spacing(6)
        .width(Length::Fill);

        for acct in dev_accounts {
            let is_active = app.active_account_uuid.as_deref() == Some(acct.uuid.as_str());
            let mut actions = row![].spacing(6).align_y(Alignment::Center);
            if !is_active {
                actions = actions.push(
                    compact_silver("Use").on_press(Message::SetActiveAccount(acct.uuid.clone())),
                );
            }
            actions = actions
                .push(compact_silver("Remove").on_press(Message::RemoveAccount(acct.uuid.clone())));
            dev_col = dev_col.push(
                row![
                    text(&acct.username).size(13).color(theme::INK_PRIMARY),
                    text(if is_active { "Active" } else { "Dev" })
                        .size(11)
                        .color(if is_active {
                            theme::STATUS_SUCCESS
                        } else {
                            theme::INK_MUTED
                        }),
                    space::horizontal(),
                    actions,
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .height(28),
            );
        }

        col = col
            .push(theme::h_rule(1, theme::BORDER_LIGHT))
            .push(dev_col);
    }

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

fn view_reminet_section(app: &LauncherApp) -> Element<'_, Message> {
    if app.reminet_pending {
        let wait_msg = if app.reminet_tls_blocked {
            "Browser forced HTTPS — paste 127.0.0.1/callback URL"
        } else {
            "Continue in your browser"
        };
        let mut actions = row![].spacing(6).align_y(Alignment::Center);
        if let Some(url) = &app.reminet_auth_url {
            actions = actions.push(compact_silver("Copy").on_press(Message::CopyText(url.clone())));
        }
        actions = actions
            .push(compact_silver("Paste URL").on_press(Message::ToggleReminetManualPaste))
            .push(compact_silver("Cancel").on_press(Message::CancelReminetLogin));

        let mut pending_col = column![
            row![
                text(wait_msg).size(12).color(if app.reminet_tls_blocked {
                    theme::STATUS_WARNING
                } else {
                    theme::INK_PRIMARY
                }),
                space::horizontal(),
                actions,
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(8);

        if app.reminet_manual_open {
            pending_col = pending_col.push(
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
                pending_col = pending_col.push(
                    text(truncate_line(err, 72))
                        .size(11)
                        .color(theme::STATUS_DANGER),
                );
            }
        }

        return container(pending_col)
            .style(theme::panel_style)
            .padding([10, 12])
            .width(Length::Fill)
            .into();
    }

    let known_mc = app.active_display_username().is_some();

    let inner: Element<'_, Message> = match &app.reminet_status {
        ReminetLinkStatus::Linked {
            handle,
            pending_minutes: None,
            ..
        } => row![
            text(handle).size(13).color(theme::INK_STRONG),
            text("Linked").size(12).color(theme::STATUS_SUCCESS),
            space::horizontal(),
            compact_silver("Switch").on_press(Message::StartReminetLogin(true)),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into(),
        ReminetLinkStatus::Linked {
            handle,
            pending_minutes: Some(mins),
            pending_handle,
        } => {
            let label = pending_handle.as_deref().unwrap_or(handle.as_str());
            row![
                text(label).size(13).color(theme::INK_STRONG),
                text(format!("Join within {mins}m"))
                    .size(12)
                    .color(theme::REMILIA_NAVY),
                space::horizontal(),
                compact_silver("Cancel").on_press(Message::ClearReminetHandoff),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
        }
        ReminetLinkStatus::HeldPendingJoin {
            handle,
            minutes_left,
        } => row![
            text(handle.as_deref().unwrap_or("RemiNET"))
                .size(13)
                .color(theme::INK_STRONG),
            text(format!("Join within {minutes_left}m"))
                .size(12)
                .color(theme::REMILIA_NAVY),
            space::horizontal(),
            compact_silver("Cancel").on_press(Message::ClearReminetHandoff),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into(),
        ReminetLinkStatus::NotLinked => {
            if known_mc {
                row![
                    text("Not linked").size(12).color(theme::INK_SECONDARY),
                    space::horizontal(),
                    compact_silver("Sign in with RemiNET")
                        .on_press(Message::StartReminetLogin(false)),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .into()
            } else {
                row![
                    text_input("Minecraft username", &app.reminet_mc_username_input)
                        .style(theme::input_style)
                        .size(12)
                        .padding([4, 8])
                        .on_input(Message::ReminetUsernameChanged)
                        .on_submit(Message::StartReminetLogin(false))
                        .width(Length::Fill),
                    compact_silver("Sign in").on_press(Message::StartReminetLogin(false)),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .into()
            }
        }
    };

    container(inner)
        .style(theme::panel_style)
        .padding([10, 12])
        .width(Length::Fill)
        .into()
}

fn compact_silver<'a>(label: &'static str) -> button::Button<'a, Message> {
    button(
        container(text(label).size(12))
            .align_y(Alignment::Center)
            .height(Length::Fill),
    )
    .style(theme::silver_button_style)
    .height(24)
    .padding([0, 12])
}
