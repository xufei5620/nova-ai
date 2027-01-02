//! “进度”标签：做到哪一步了。内容由会话提供，不分是哪一家。

use gpui_kit::{
    component::{ActiveTheme as _, Icon, IconName, Sizable as _, spinner::Spinner},
    prelude::*,
    *,
};
use nova_agents::{PlanStep, PlanStepStatus};
use nova_core::tr;

/// 最多列出这么多个最近的步骤。
const MAX_STEPS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    Running,
    /// 等用户批准。
    Waiting,
    Done,
    Failed,
    /// 没做完就停了。
    Stopped,
}

pub struct Step {
    pub icon: IconName,
    pub title: String,
    pub state: StepState,
}

/// 各家都能给出的进度。没有计划的，只有步骤。
#[derive(Default)]
pub struct Progress {
    /// 现在在做什么，或者这一轮的结果。
    pub status: String,
    pub running: bool,
    /// 停下来等用户审批或回答。
    pub waiting: bool,
    /// 这一轮出错停下了。
    pub failed: bool,
    /// 不在做，也没有做完。
    pub stopped: bool,
    pub plan: Vec<PlanStep>,
    /// 这一轮的步骤，按发生的顺序。
    pub steps: Vec<Step>,
}

fn section(title: String, cx: &App) -> Div {
    div().flex().flex_col().gap_2().child(
        div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(title),
    )
}

/// 计划的每一步，对话和右侧栏里长得一样。停下以后，没做完的不再显示进行中。
pub fn plan_steps(plan: &[PlanStep], running: bool, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    div()
        .flex()
        .flex_col()
        .gap_1()
        .text_sm()
        .children(plan.iter().map(|step| {
            let icon = match step.status {
                PlanStepStatus::Completed => IconName::CircleCheck,
                PlanStepStatus::InProgress if running => IconName::LoaderCircle,
                PlanStepStatus::InProgress | PlanStepStatus::Pending => IconName::Minus,
            };
            div()
                .flex()
                .items_center()
                .gap_2()
                .when(step.status == PlanStepStatus::Completed, |this| {
                    this.text_color(muted)
                })
                .child(Icon::new(icon).small())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(SharedString::from(step.content.clone())),
                )
        }))
}

pub fn render(progress: Progress, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    if progress.status.is_empty() && progress.plan.is_empty() && progress.steps.is_empty() {
        return super::hint(
            tr(
                "交给它干活后，这里会显示做到哪一步了。",
                "Once it starts working, you can follow each step here.",
            ),
            cx,
        );
    }
    let status = div()
        .p_3()
        .flex()
        .items_center()
        .gap_2()
        .rounded_lg()
        .bg(theme.secondary)
        .text_sm()
        .child(if progress.waiting || progress.failed {
            Icon::new(IconName::TriangleAlert)
                .small()
                .text_color(theme.warning)
                .into_any_element()
        } else if progress.running {
            Spinner::new().small().into_any_element()
        } else if progress.stopped {
            Icon::new(IconName::Minus).small().into_any_element()
        } else {
            Icon::new(IconName::CircleCheck).small().into_any_element()
        })
        .child(div().flex_1().min_w_0().child(progress.status));
    let done = progress
        .plan
        .iter()
        .filter(|step| step.status == PlanStepStatus::Completed)
        .count();
    let plan = (!progress.plan.is_empty()).then(|| {
        let title = format!("{} {done}/{}", tr("计划", "Plan"), progress.plan.len());
        section(title, cx).child(plan_steps(&progress.plan, progress.running, cx))
    });
    // 新的在最上面，不用往下翻。
    let steps = (!progress.steps.is_empty()).then(|| {
        let title = tr(
            "这一轮的步骤，最新的在上面",
            "Steps this turn, newest first",
        );
        section(title.into(), cx).children(progress.steps.into_iter().rev().take(MAX_STEPS).map(
            |step| {
                let (label, color) = match step.state {
                    StepState::Running => (tr("进行中", "Running"), muted),
                    StepState::Waiting => (tr("等你批准", "Waiting for you"), theme.warning),
                    StepState::Done => ("", muted),
                    StepState::Stopped => (tr("没做完", "Not finished"), muted),
                    StepState::Failed => (tr("没成功", "Did not succeed"), theme.danger),
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(Icon::new(step.icon).small().text_color(muted))
                    .child(div().flex_1().min_w_0().truncate().child(step.title))
                    .child(div().flex_none().text_xs().text_color(color).child(label))
            },
        ))
    });
    div()
        .id("progress")
        .size_full()
        .overflow_y_scroll()
        .p_4()
        .flex()
        .flex_col()
        .gap_4()
        .child(status)
        .children(plan)
        .children(steps)
        .into_any_element()
}
