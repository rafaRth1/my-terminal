//! Narrow icon rail on the far left: the app logo, then Sessions (shows or
//! hides the sidebar), Git panel and Command palette, with Settings at the
//! bottom. The selected icon sits on a lighter rounded square.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px, svg,
};

use super::agent_bar::TextTooltip;
use super::{TITLEBAR_HEIGHT, Workspace, chrome};
use crate::actions::ToggleSidebar;
use crate::decorations::Rounding;

pub(super) const RAIL_WIDTH: f32 = 56.0;
const BUTTON: f32 = 36.0;
const GLYPH: f32 = 18.0;

impl Workspace {
    pub(super) fn render_rail(&self, rounding: Rounding, cx: &mut Context<Self>) -> AnyElement {
        let logo = div()
            .id("rail-logo")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(TITLEBAR_HEIGHT))
            // The logo strip also drags the window, like the title bar.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .child(
                svg()
                    .path("ui/logo.svg")
                    .size(px(22.0))
                    .text_color(chrome::color(chrome::TEXT)),
            );
        rounding
            .apply(div())
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap_1()
            .w(px(RAIL_WIDTH))
            .h_full()
            .pb_3()
            .bg(chrome::color(chrome::SIDEBAR_BG))
            .border_r_1()
            .border_color(chrome::color(chrome::BORDER))
            .child(logo)
            .child(
                rail_button(
                    "rail-sessions",
                    "ui/sessions.svg",
                    "Sessions (Ctrl+Shift+B)",
                    self.sidebar_visible,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_sidebar(&ToggleSidebar, window, cx);
                })),
            )
            .child(
                rail_button(
                    "rail-git",
                    "ui/git.svg",
                    "Git changes (Ctrl+Shift+G)",
                    self.git_panel.is_some(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_git_panel(cx))),
            )
            .child(
                rail_button(
                    "rail-palette",
                    "ui/command.svg",
                    "Command palette (Ctrl+Shift+P)",
                    self.palette.is_some(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(window, cx))),
            )
            .child(
                rail_button(
                    "rail-usage",
                    "ui/chart.svg",
                    "Agent usage (Ctrl+Shift+U)",
                    self.usage.is_some(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle_usage(window, cx))),
            )
            .child(div().flex_1())
            .child(
                rail_button(
                    "rail-settings",
                    "ui/settings.svg",
                    "Settings",
                    self.settings_modal.is_some(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            )
            .into_any_element()
    }
}

fn rail_button(
    id: &'static str,
    icon: &'static str,
    tooltip: &'static str,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    let tooltip = SharedString::from(tooltip);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(BUTTON))
        .rounded_lg()
        .when(selected, |b| b.bg(chrome::color(chrome::SELECTED_BG)))
        .when(!selected, |b| {
            b.hover(|b| b.bg(chrome::color(chrome::HOVER_BG)))
        })
        .tooltip(move |_, cx| cx.new(|_| TextTooltip(tooltip.clone())).into())
        .child(
            svg()
                .path(icon)
                .size(px(GLYPH))
                .text_color(chrome::color(if selected {
                    chrome::TEXT
                } else {
                    chrome::TEXT_MUTED
                })),
        )
}
