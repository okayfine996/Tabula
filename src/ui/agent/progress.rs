//! The last row of a running conversation. It stays out of the transcript and
//! can move to the composer while the user has the message list hidden.
use gpui_kit::component::{ActiveTheme as _, tooltip::Tooltip};

use super::*;

/// Each animation owns its redraws, even while no tokens are arriving.
#[derive(Debug)]
pub(super) struct Progress {
    generating: Entity<Indicator>,
    confirming: Entity<Indicator>,
}

impl Progress {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            generating: cx.new(|_| Indicator::Dots),
            confirming: cx.new(|_| Indicator::Sand),
        }
    }
}

#[derive(Debug)]
enum Indicator {
    Dots,
    Sand,
}

impl Render for Indicator {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // Match the stepped Braille indicators in Zed's Agent thread. Only wake on a new glyph.
        const DOTS: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        const SAND: &[&str] = &[
            "⠁", "⠂", "⠄", "⡀", "⡈", "⡐", "⡠", "⣀", "⣁", "⣂", "⣄", "⣌", "⣔", "⣤", "⣥", "⣦", "⣮",
            "⣶", "⣷", "⣿", "⡿", "⠿", "⢟", "⠟", "⡛", "⠛", "⠫", "⢋", "⠋", "⠍", "⡉", "⠉", "⠑", "⠡",
            "⢁",
        ];
        let (frames, duration) = match self {
            Self::Dots => (DOTS, Duration::from_secs(1)),
            Self::Sand => (SAND, Duration::from_secs(2)),
        };
        let cycle = Animation::new(duration)
            .repeat_synced()
            .with_steps(frames.len());
        let glyph = row().w_2().justify_center().with_animation(
            "agent-indicator",
            cycle,
            move |cell, phase| {
                let frame = (phase * frames.len() as f32).round() as usize % frames.len();
                cell.when_some(frames.get(frame).copied(), |cell, symbol| {
                    cell.debug_selector(|| symbol.to_owned()).child(symbol)
                })
            },
        );
        row()
            .gap_2()
            .child(glyph)
            .when(matches!(self, Self::Sand), |r| {
                r.child(div().min_w(rems(8.)).child(confirmation_label()))
            })
    }
}

/// Reveal the prompt once, then advance the ellipsis four times a second.
fn confirmation_label() -> impl IntoElement {
    let label = tr("等待确认");
    let second = Duration::from_secs(1);
    let letters = label.chars().count();
    let reveal = Animation::new(second).with_steps(letters);
    let dots = Animation::new(second).repeat().with_steps(4);
    row().whitespace_nowrap().with_animations(
        "agent-confirmation-label",
        vec![reveal, dots],
        move |line, stage, phase| {
            if stage == 0 {
                let count = (phase * letters as f32).round() as usize + 1;
                let end = label
                    .char_indices()
                    .nth(count)
                    .map_or(label.len(), |(at, _)| at);
                line.child(label.get(..end).unwrap_or(label))
            } else {
                let count = (phase * 4.) as usize;
                line.child(label).children("...".get(..count))
            }
        },
    )
}

impl Agent {
    pub(super) fn progress(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let Phase::Working(work) = &self.phase else {
            return None;
        };
        // Approval cards take precedence over updates from a still-running tool.
        let label = match &work.waiting {
            Some(Waiting::Settle { .. }) => tr("改动还没有提交，正在等待你决定").into(),
            Some(_) => tr("正在等待你确认").into(),
            None => work.status.clone(),
        };
        let status = row()
            .id("agent-status")
            .test_support()
            .role(Role::Status)
            .aria_label(label.clone())
            .text_color(cx.theme().muted_foreground)
            .text_size(rems(0.8125))
            .h_5()
            .px_2()
            .map(|r| {
                if cx.reduce_motion() || work.stop.is_cancelled() {
                    r.child(div().truncate().child(label.clone()))
                } else if work.waiting.is_some() {
                    r.child(work.progress.confirming.clone())
                } else {
                    r.child(work.progress.generating.clone())
                }
            })
            .tooltip(move |w, cx| Tooltip::new(label.clone()).build(w, cx));
        Some(row().py_2().child(status))
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use std::time::Duration;

    use gpui_kit::{TestAppContext, VisualTestContext};

    use super::Indicator;

    // GPUI records debug selectors only in debug builds. Advance the clock without delivering
    // tokens or requesting a redraw: a static icon or a missing animation timer must fail here.
    #[gpui_kit::test]
    fn test_should_animate_and_repeat_without_receiving_tokens(cx: &mut TestAppContext) {
        let dots = cx.add_window(|_, _| Indicator::Dots);
        let sand = cx.add_window(|_, _| Indicator::Sand);
        let mut dots = VisualTestContext::from_window(dots.into(), cx);
        let mut sand = VisualTestContext::from_window(sand.into(), cx);
        cx.run_until_parked();
        assert!(dots.debug_bounds("⠋").is_some());
        assert!(sand.debug_bounds("⠁").is_some());

        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(dots.debug_bounds("⠙").is_some());
        assert!(sand.debug_bounds("⠂").is_some());

        cx.executor().advance_clock(Duration::from_millis(900));
        cx.run_until_parked();
        assert!(dots.debug_bounds("⠋").is_some());
        assert!(sand.debug_bounds("⣶").is_some());

        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(sand.debug_bounds("⠁").is_some());
    }
}
