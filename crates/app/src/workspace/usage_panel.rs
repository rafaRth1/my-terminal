//! "Agent usage" overlay (Ctrl+Shift+U or the chart icon in the rail):
//! tokens, tasks and agent time from the agents' own transcripts. The scan
//! runs in the background when the overlay opens; closing it drops the data,
//! so nothing stays in memory or runs while it is closed.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, ElementId, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
    relative, svg,
};

use super::{Workspace, chrome};
use crate::usage::{self, AgentKind, Provider, Range, Store, Summary};

const ANTHROPIC: u32 = 0x00d9_7757;
const OPENAI: u32 = 0x0010_a37f;
const GOOGLE: u32 = 0x0042_85f4;
const OTHER: u32 = 0x006e_6e6e;
const INPUT_BAR: u32 = 0x0044_4444;
const OUTPUT_BAR: u32 = 0x0058_a6ff;
const CARD_BG: u32 = 0x0012_1212;
const UP: u32 = 0x003f_b950;
const DOWN: u32 = 0x00f4_4747;
/// Model rows shown before "N more".
const MODEL_ROWS: usize = 6;
/// Most bars in a chart; longer ranges add several days per bar.
const MAX_BARS: usize = 60;

pub(super) struct UsagePanel {
    range: Range,
    store: Option<Arc<Store>>,
    summary: Option<Summary>,
    loading: bool,
    focus: FocusHandle,
}

impl Workspace {
    pub(super) fn toggle_usage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.usage.take().is_some() {
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        let focus = cx.focus_handle();
        window.focus(&focus);
        self.usage = Some(UsagePanel {
            range: Range::Days30,
            store: None,
            summary: None,
            loading: true,
            focus,
        });
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(std::path::PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| home.as_ref().map(|home| home.join(".cache")))
            .map(|dir| dir.join("my-terminal").join("usage.json"));
        cx.spawn(async move |this, cx| {
            let store = cx
                .background_spawn(async move {
                    let offset = usage::local_utc_offset();
                    home.map(|home| usage::scan(&home, cache.as_deref(), offset))
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                if let Some(panel) = workspace.usage.as_mut() {
                    panel.loading = false;
                    panel.store = store.map(Arc::new);
                    panel.refresh_summary();
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn close_usage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.usage = None;
        self.focus_active(window, cx);
        cx.notify();
    }

    fn set_usage_range(&mut self, range: Range, cx: &mut Context<Self>) {
        if let Some(panel) = self.usage.as_mut() {
            panel.range = range;
            panel.refresh_summary();
        }
        cx.notify();
    }

    fn on_usage_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            self.close_usage(window, cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn render_usage(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.usage.as_ref()?;
        let body: AnyElement = match &panel.summary {
            Some(summary) => Self::render_usage_body(summary, cx),
            None => div()
                .p_8()
                .text_color(chrome::color(chrome::TEXT_MUTED))
                .child(if panel.loading {
                    "Reading agent transcripts…"
                } else {
                    "No agent transcripts found"
                })
                .into_any_element(),
        };
        let subtitle = panel
            .summary
            .as_ref()
            .and_then(|s| s.first_day)
            .map_or_else(String::new, |day| format!("{} – today", short_date(day)));
        let header = Self::render_usage_header(panel, subtitle, cx);
        Some(
            div()
                .id("usage-overlay")
                .key_context("UsagePanel")
                .track_focus(&panel.focus)
                .on_key_down(cx.listener(Self::on_usage_key))
                .occlude()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .flex_col()
                .gap_6()
                .p_8()
                .overflow_y_scroll()
                // Same near-black as the terminal panes it covers.
                .bg(chrome::color(0x000a_0a0a))
                .text_size(px(13.0))
                .text_color(chrome::color(chrome::TEXT))
                .child(header)
                .child(body)
                .into_any_element(),
        )
    }

    /// Title, period and the range picker with the close chip.
    fn render_usage_header(
        panel: &UsagePanel,
        subtitle: String,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let ranges = [
            (Range::Days7, "7 days"),
            (Range::Days30, "30 days"),
            (Range::Days90, "90 days"),
            (Range::All, "All"),
        ];
        let picker = div()
            .flex()
            .gap_1()
            .p_1()
            .rounded_lg()
            .bg(chrome::color(chrome::SEGMENT_BG))
            .border_1()
            .border_color(chrome::color(chrome::BORDER))
            .children(ranges.into_iter().map(|(range, label)| {
                let selected = panel.range == range;
                div()
                    .id(ElementId::Name(format!("usage-range-{label}").into()))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .text_color(chrome::color(if selected {
                        chrome::TEXT
                    } else {
                        chrome::TEXT_MUTED
                    }))
                    .when(selected, |b| b.bg(chrome::color(chrome::SELECTED_BG)))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_usage_range(range, cx)))
                    .child(label)
            }));
        div()
            .flex()
            .items_start()
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(17.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Agent usage"),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(chrome::color(chrome::TEXT_MUTED))
                            .child(subtitle),
                    ),
            )
            .child(
                div().flex().items_center().gap_3().child(picker).child(
                    div()
                        .id("usage-close")
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .border_1()
                        .border_color(chrome::color(chrome::BORDER))
                        .text_size(px(12.0))
                        .text_color(chrome::color(chrome::TEXT_MUTED))
                        .hover(|b| b.bg(chrome::color(chrome::HOVER_BG)))
                        .on_click(cx.listener(|this, _, window, cx| this.close_usage(window, cx)))
                        .child("esc"),
                ),
            )
    }

    fn render_usage_body(summary: &Summary, _cx: &mut Context<Self>) -> AnyElement {
        let daily = &summary.daily;
        let per_turn = summary.output.checked_div(summary.turns).unwrap_or(0);
        let cache_share = percent(summary.cached, summary.input);
        let previous = summary.previous.as_ref();
        let cards = div()
            .flex()
            .gap_4()
            .child(card(
                "INPUT TOKENS",
                usage::compact(summary.input),
                format!("{cache_share}% from cache"),
                previous.and_then(|p| change(summary.input, p.input)),
                &daily.iter().map(|d| d.input).collect::<Vec<_>>(),
            ))
            .child(card(
                "OUTPUT TOKENS",
                usage::compact(summary.output),
                format!("{} per turn", usage::compact(per_turn)),
                previous.and_then(|p| change(summary.output, p.output)),
                &daily.iter().map(|d| d.output).collect::<Vec<_>>(),
            ))
            .child(card(
                "TASKS",
                group_digits(summary.tasks),
                format!("{} turns", group_digits(summary.turns)),
                previous.and_then(|p| change(summary.tasks, p.tasks)),
                &daily.iter().map(|d| d.tasks).collect::<Vec<_>>(),
            ))
            .child(card(
                "AGENT TIME",
                usage::hours(summary.agent_secs),
                format!("up to {} in one hour", summary.max_concurrent),
                previous.and_then(|p| change(summary.agent_secs, p.agent_secs)),
                &daily.iter().map(|d| d.agent_secs).collect::<Vec<_>>(),
            ));
        div()
            .flex()
            .flex_col()
            .gap_8()
            .child(cards)
            .child(
                div()
                    .flex()
                    .gap_8()
                    .child(div().flex_1().min_w_0().child(tokens_by_day(summary)))
                    .child(div().flex_1().min_w_0().child(heatmap(summary))),
            )
            .child(
                div()
                    .flex()
                    .gap_8()
                    .child(div().flex_1().min_w_0().child(models(summary)))
                    .child(div().flex_1().min_w_0().child(agents(summary))),
            )
            .into_any_element()
    }
}

impl UsagePanel {
    fn refresh_summary(&mut self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        self.summary = self
            .store
            .as_ref()
            .map(|store| store.summary(self.range, now));
    }
}

/// A stat card: title, change vs the previous period, big value, detail and
/// a sparkline of the daily values.
fn card(
    title: &'static str,
    value: String,
    detail: String,
    change: Option<i64>,
    spark: &[u64],
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap_1()
        .p_4()
        .rounded_lg()
        .bg(chrome::color(CARD_BG))
        .border_1()
        .border_color(chrome::color(chrome::BORDER))
        .child(
            // In a narrow card the badge wraps under the title instead of
            // running into it.
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x_2()
                .gap_y_1()
                .child(section_title(title))
                .when_some(change, |row, change| {
                    let (fg, text) = if change >= 0 {
                        (UP, format!("+{change}%"))
                    } else {
                        (DOWN, format!("{change}%"))
                    };
                    row.child(
                        div()
                            .flex_none()
                            .px_1p5()
                            .rounded_md()
                            .bg(chrome::color(chrome::BADGE_BG))
                            .text_size(px(12.0))
                            .text_color(chrome::color(fg))
                            .child(text),
                    )
                }),
        )
        .child(div().text_size(px(30.0)).child(value))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(chrome::color(chrome::TEXT_MUTED))
                .child(detail),
        )
        .child(bars(spark, 22.0, INPUT_BAR))
}

/// Sums `values` into at most `MAX_BARS` consecutive groups, so a long range
/// still fits (the gaps between thin bars would eat the whole width).
fn grouped(values: &[u64]) -> Vec<u64> {
    let per_bar = values.len().div_ceil(MAX_BARS).max(1);
    values
        .chunks(per_bar)
        .map(|chunk| chunk.iter().sum())
        .collect()
}

/// Bars from the bottom, one per value (grouped to fit), scaled to the
/// largest.
fn bars(values: &[u64], height: f32, color: u32) -> gpui::Div {
    let values = grouped(values);
    let max = values.iter().copied().max().unwrap_or(0).max(1);
    div()
        .flex()
        .items_end()
        .gap(px(2.0))
        .h(px(height))
        .mt_2()
        .children(values.into_iter().map(move |value| {
            div()
                .flex_1()
                .h(relative(fraction(value, max)))
                .min_h(px(if value > 0 { 2.0 } else { 0.0 }))
                .bg(chrome::color(color))
        }))
}

fn tokens_by_day(summary: &Summary) -> gpui::Div {
    let days = summary.daily.len();
    let active = summary.days_with_activity;
    let total: u64 = summary.daily.iter().map(|d| d.input).sum();
    let per_day = total.checked_div(u64::from(active.max(1))).unwrap_or(0);
    let inputs = grouped(&summary.daily.iter().map(|d| d.input).collect::<Vec<_>>());
    let outputs = grouped(&summary.daily.iter().map(|d| d.output).collect::<Vec<_>>());
    let max_in = inputs.iter().copied().max().unwrap_or(0).max(1);
    let max_out = outputs.iter().copied().max().unwrap_or(0).max(1);
    let column = |input: u64, output: u64| {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .h(relative(0.65))
                    .child(
                        div()
                            .h(relative(fraction(input, max_in)))
                            .bg(chrome::color(INPUT_BAR)),
                    ),
            )
            .child(
                div().h(relative(0.35)).child(
                    div()
                        .h(relative(fraction(output, max_out)))
                        .bg(chrome::color(OUTPUT_BAR)),
                ),
            )
    };
    let first = summary.daily.first().map(|d| short_date(d.day));
    let middle = summary.daily.get(days / 2).map(|d| short_date(d.day));
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_header(
            "TOKENS BY DAY",
            format!(
                "{active} of {days} days with agents · {}/day",
                usage::compact(per_day)
            ),
        ))
        .child(
            div()
                .flex()
                .gap_3()
                .h(px(150.0))
                .child(axis_labels(max_in, max_out))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .gap(px(3.0))
                        .children(inputs.into_iter().zip(outputs).map(|(i, o)| column(i, o))),
                ),
        )
        .child(
            div()
                .flex()
                .justify_between()
                .pl(px(64.0))
                .text_size(px(12.0))
                .text_color(chrome::color(chrome::TEXT_MUTED))
                .child(first.unwrap_or_default())
                .child(middle.unwrap_or_default())
                .child("today"),
        )
}

/// Scale of the day chart: the largest input above, the largest output below.
fn axis_labels(max_in: u64, max_out: u64) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .justify_between()
        .w(px(52.0))
        .text_size(px(12.0))
        .child(
            div()
                .flex()
                .flex_col()
                .child(usage::compact(max_in))
                .child(faint_text("input")),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .child(usage::compact(max_out))
                .child(div().text_color(chrome::color(OUTPUT_BAR)).child("output")),
        )
}

fn heatmap(summary: &Summary) -> gpui::Div {
    const DAYS: [&str; 7] = ["M", "T", "W", "T", "F", "S", "S"];
    const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let max = summary
        .heat
        .iter()
        .flat_map(|row| row.iter().copied())
        .max()
        .unwrap_or(0);
    let busiest = summary
        .heat
        .iter()
        .enumerate()
        .flat_map(|(d, row)| row.iter().enumerate().map(move |(h, &n)| (n, d, h)))
        .max();
    let note = busiest
        .filter(|(n, _, _)| *n > 0)
        .map_or_else(String::new, |(_, d, h)| {
            format!("most active {} {h} h", NAMES[d])
        });
    let rows = summary.heat.iter().enumerate().map(move |(d, row)| {
        div()
            .flex()
            .items_center()
            .gap(px(3.0))
            .child(
                div()
                    .w(px(16.0))
                    .text_size(px(12.0))
                    .text_color(chrome::color(chrome::TEXT_MUTED))
                    .child(DAYS[d]),
            )
            .children(row.iter().map(move |&n| {
                div()
                    .flex_1()
                    .h(px(15.0))
                    .rounded_sm()
                    .bg(chrome::color(shade(n, max)))
            }))
    });
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_header("WHEN THEY WORK", note))
        .child(div().flex().flex_col().gap(px(3.0)).children(rows))
        .child(
            div()
                .flex()
                .justify_between()
                .pl(px(19.0))
                .text_size(px(12.0))
                .text_color(chrome::color(chrome::TEXT_MUTED))
                .child("0")
                .child("6")
                .child("12")
                .child("18")
                .child("23"),
        )
}

fn models(summary: &Summary) -> gpui::Div {
    let total: u64 = summary.models.iter().map(|m| m.input).sum::<u64>().max(1);
    let mut shares: Vec<(Provider, u64)> = Vec::new();
    for row in &summary.models {
        match shares.iter_mut().find(|(p, _)| *p == row.provider) {
            Some((_, n)) => *n += row.input,
            None => shares.push((row.provider, row.input)),
        }
    }
    shares.retain(|&(_, n)| n > 0);
    shares.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    let bar = div()
        .flex()
        .h(px(6.0))
        .rounded_full()
        .overflow_hidden()
        .gap(px(2.0))
        .children(shares.iter().map(|&(provider, n)| {
            div()
                .h_full()
                .w(relative(fraction(n, total)))
                .bg(chrome::color(provider_color(provider)))
        }));
    let legend = div()
        .flex()
        .gap_4()
        .text_size(px(12.5))
        .text_color(chrome::color(chrome::TEXT_MUTED))
        .children(shares.iter().map(|&(provider, n)| {
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .size(px(8.0))
                        .rounded_full()
                        .bg(chrome::color(provider_color(provider))),
                )
                .child(format!("{} {}%", provider.name(), percent(n, total)))
        }));
    let max_in = summary.models.first().map_or(1, |m| m.input.max(1));
    let mut rows: Vec<gpui::Div> = summary
        .models
        .iter()
        .take(MODEL_ROWS)
        .map(|m| {
            table_row(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .size(px(8.0))
                            .rounded_full()
                            .bg(chrome::color(provider_color(m.provider))),
                    )
                    .child(m.name.clone()),
                Some((fraction(m.input, max_in), provider_color(m.provider))),
                [
                    usage::compact(m.input),
                    usage::compact(m.output),
                    group_digits(m.tasks),
                ],
            )
        })
        .collect();
    let rest = &summary.models[summary.models.len().min(MODEL_ROWS)..];
    if !rest.is_empty() {
        rows.push(table_row(
            div()
                .text_color(chrome::color(chrome::TEXT_MUTED))
                .child(format!("{} more", rest.len())),
            None,
            [
                usage::compact(rest.iter().map(|m| m.input).sum()),
                usage::compact(rest.iter().map(|m| m.output).sum()),
                group_digits(rest.iter().map(|m| m.tasks).sum()),
            ],
        ));
    }
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_header(
            "MODELS",
            format!("{} models", summary.models.len()),
        ))
        .child(bar)
        .child(legend)
        .child(table_head(["input", "output", "tasks"]))
        .children(rows)
}

fn agents(summary: &Summary) -> gpui::Div {
    let max_in = summary.agents.first().map_or(1, |a| a.input.max(1));
    // Agents with nothing in the range are left out.
    let rows = summary
        .agents
        .iter()
        .filter(|a| a.input > 0 || a.output > 0 || a.agent_secs > 0)
        .map(|a| {
            let icon = match a.agent {
                AgentKind::Claude => ("icons/claude.svg", ANTHROPIC),
                AgentKind::Codex => ("icons/openai.svg", 0x00e6_e6e6),
            };
            table_row(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        svg()
                            .path(icon.0)
                            .size(px(14.0))
                            .text_color(chrome::color(icon.1)),
                    )
                    .child(a.agent.name()),
                Some((fraction(a.input, max_in), 0x0099_9999)),
                [
                    usage::compact(a.input),
                    usage::compact(a.output),
                    usage::hours(a.agent_secs),
                ],
            )
        });
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(section_header("AGENTS", String::new()))
        .child(table_head(["input", "output", "time"]))
        .children(rows)
}

/// Name, an optional relative bar, then three right-aligned numbers.
fn table_row(name: gpui::Div, bar: Option<(f32, u32)>, values: [String; 3]) -> gpui::Div {
    let mut row = div()
        .flex()
        .items_center()
        .gap_3()
        .child(
            div()
                .w(px(180.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(name),
        )
        .child(
            div()
                .flex_1()
                .h(px(5.0))
                .when_some(bar, |slot, (share, color)| {
                    slot.child(
                        div()
                            .h_full()
                            .w(relative(share.max(0.01)))
                            .rounded_full()
                            .bg(chrome::color(color)),
                    )
                }),
        );
    for value in values {
        row = row.child(div().w(px(64.0)).text_right().child(value));
    }
    row
}

fn table_head(labels: [&'static str; 3]) -> gpui::Div {
    let mut row = div()
        .flex()
        .gap_3()
        .text_size(px(12.0))
        .text_color(chrome::color(chrome::TEXT_MUTED))
        .child(div().w(px(180.0)))
        .child(div().flex_1());
    for label in labels {
        row = row.child(div().w(px(64.0)).text_right().child(label));
    }
    row
}

fn section_header(title: &'static str, note: String) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(section_title(title))
        .child(div().flex_1().h(px(1.0)).bg(chrome::color(chrome::BORDER)))
        .child(faint_text(note))
}

fn section_title(title: &'static str) -> gpui::Div {
    div()
        .text_size(px(12.0))
        .text_color(chrome::color(chrome::TEXT_MUTED))
        .child(title)
}

fn faint_text(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(12.0))
        .text_color(chrome::color(chrome::TEXT_MUTED))
        .child(text.into())
}

fn provider_color(provider: Provider) -> u32 {
    match provider {
        Provider::Anthropic => ANTHROPIC,
        Provider::OpenAI => OPENAI,
        Provider::Google => GOOGLE,
        Provider::Other => OTHER,
    }
}

/// Gray from dark (none) to light (busiest).
fn shade(value: u32, max: u32) -> u32 {
    const LOW: u32 = 0x1e;
    const HIGH: u32 = 0xd0;
    let level = LOW + ((HIGH - LOW) * value).checked_div(max).unwrap_or(0);
    (level << 16) | (level << 8) | level
}

/// `part / whole` as a fraction for relative sizes.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "a bar fraction in 0..=1 needs no more precision than f32"
)]
fn fraction(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 / whole as f64).clamp(0.0, 1.0) as f32
    }
}

/// `part / whole` in whole percent.
fn percent(part: u64, whole: u64) -> u64 {
    (part.saturating_mul(100)).checked_div(whole).unwrap_or(0)
}

/// Change from `before` to `now` in whole percent, capped at ±999; `None`
/// when the previous period had nothing to compare with.
fn change(now: u64, before: u64) -> Option<i64> {
    let pct = (i128::from(now) - i128::from(before))
        .saturating_mul(100)
        .checked_div(i128::from(before))?;
    i64::try_from(pct.clamp(-999, 999)).ok()
}

/// 1110 → "1,110".
fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Days since the epoch → "Oct 23".
fn short_date(day: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let month = MONTHS[usize::try_from(m - 1).unwrap_or(0).min(11)];
    format!("{month} {d}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_numbers_read_like_the_reference() {
        // 2026-10-23 is 20_749 days after 1970-01-01.
        assert_eq!(short_date(20_749), "Oct 23");
        assert_eq!(short_date(0), "Jan 1");
        assert_eq!(group_digits(1110), "1,110");
        assert_eq!(group_digits(2_674_000), "2,674,000");
        assert_eq!(group_digits(999), "999");
        assert_eq!(change(578, 100), Some(478));
        assert_eq!(change(50, 100), Some(-50));
        assert_eq!(change(5_000, 1), Some(999));
        // Nothing to compare with: no badge.
        assert_eq!(change(5, 0), None);
        assert_eq!(change(0, 0), None);
        assert_eq!(percent(98, 100), 98);
        assert_eq!(percent(1, 0), 0);
    }

    #[test]
    fn long_ranges_are_grouped_into_few_bars() {
        assert_eq!(grouped(&[1, 2, 3]), [1, 2, 3]);
        let year: Vec<u64> = vec![1; 221];
        let bars = grouped(&year);
        assert!(bars.len() <= MAX_BARS, "{}", bars.len());
        assert_eq!(bars.iter().sum::<u64>(), 221);
        assert_eq!(grouped(&[]), Vec::<u64>::new());
    }

    #[test]
    fn heat_shades_go_from_dark_to_light() {
        assert_eq!(shade(0, 10), 0x001e_1e1e);
        assert_eq!(shade(10, 10), 0x00d0_d0d0);
        assert_eq!(shade(3, 0), 0x001e_1e1e);
        assert!((fraction(5, 10) - 0.5).abs() < f32::EPSILON);
        assert!(fraction(1, 0).abs() < f32::EPSILON);
    }
}
