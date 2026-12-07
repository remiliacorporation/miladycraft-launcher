use iced::widget::{button, column, container, row, scrollable, text, text_input, toggler};
use iced::{Alignment, Element, Length};
use ss_launch::LogLevel;

use crate::app::{LauncherApp, LogFilter, Message};
use crate::theme;

pub fn view(app: &LauncherApp) -> Element<'_, Message> {
    let filtered = app.filtered_console_lines();

    let mut actions = row![].spacing(4).align_y(Alignment::Center);
    if app.running_instance_id.is_some() {
        actions = actions.push(compact_silver("Stop").on_press(Message::StopRunningGame));
    }
    actions = actions
        .push(compact_silver("Copy").on_press(Message::CopyConsoleLog))
        .push(compact_silver("Auth log").on_press(Message::CopyAuthDiagnostics))
        .push(compact_silver("Clear").on_press(Message::ClearConsole));

    let toolbar = row![
        container(
            row![
                filter_btn("ALL", LogFilter::All, app.console_filter),
                filter_btn("INFO", LogFilter::Info, app.console_filter),
                filter_btn("WARN", LogFilter::Warn, app.console_filter),
                filter_btn("ERR", LogFilter::Error, app.console_filter),
            ]
            .spacing(2),
        )
        .style(theme::segmented_track_style)
        .padding(2),
        text_input("Filter", &app.console_search)
            .style(theme::input_style)
            .size(12)
            .padding([4, 8])
            .on_input(Message::ConsoleSearchChanged)
            .width(Length::Fill),
        toggler(app.console_auto_scroll)
            .label("Tail")
            .text_size(12)
            .on_toggle(Message::ToggleAutoScroll),
        actions,
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let mut page = column![toolbar]
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill);

    if let Some(diag) = &app.last_crash {
        let mut crash_row = row![
            text(format!("{}: {}", diag.category, diag.summary))
                .size(12)
                .color(theme::STATUS_DANGER)
                .width(Length::Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        if let Some(path) = &diag.crash_report_path {
            crash_row = crash_row
                .push(compact_silver("Report").on_press(Message::OpenCrashReport(path.clone())));
        }
        page = page.push(crash_row);
    }

    let tail_start = filtered.len().saturating_sub(400);
    let mut log_col = column![].spacing(2).width(Length::Fill);
    for rec in &filtered[tail_start..] {
        let color = match rec.level {
            LogLevel::Error | LogLevel::Fatal => theme::LOG_ERROR,
            LogLevel::Warn => theme::LOG_WARN,
            LogLevel::Debug | LogLevel::Trace => theme::LOG_MUTED,
            LogLevel::Info => theme::LOG_INFO,
        };
        log_col = log_col.push(
            text(format!(
                "[{} {}] {}",
                rec.level.as_str(),
                rec.thread,
                rec.message
            ))
            .size(12)
            .font(iced::Font::MONOSPACE)
            .color(color),
        );
    }

    let mut log_scroll = scrollable(log_col).width(Length::Fill).height(Length::Fill);
    if app.console_auto_scroll {
        log_scroll = log_scroll.anchor_bottom();
    }

    let log_box = container(log_scroll)
        .style(theme::console_box_style)
        .padding(8)
        .width(Length::Fill)
        .height(Length::Fill);

    container(page.push(log_box))
        .padding(12)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn filter_btn(
    label: &'static str,
    filter: LogFilter,
    current: LogFilter,
) -> Element<'static, Message> {
    button(
        container(text(label).size(10))
            .align_y(Alignment::Center)
            .height(Length::Fill),
    )
    .style(theme::tab_button_style(filter == current))
    .height(20)
    .padding([0, 8])
    .on_press(Message::SetLogFilter(filter))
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
    .padding([0, 8])
}
