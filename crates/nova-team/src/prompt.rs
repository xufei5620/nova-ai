//! 发给各个 AI 的话。

use nova_agents::AgentKind;
use nova_core::tr;

use crate::{Duty, Run, Status, Team};

/// 检查者的副本里放着全部改动的文件。
pub const PATCH_FILE: &str = "nova-changes.diff";
/// 一次最多分成几件。
pub const MAX_JOBS: usize = 5;
const MAX_REPLY: usize = 3000;

fn name(agent: &str) -> &str {
    AgentKind::from_key(agent).map_or(agent, |kind| kind.label())
}

pub fn clip(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(MAX_REPLY) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.into(),
    }
}

/// 每个人都要知道的：自己在副本里，副本里少什么。
fn copy_note() -> &'static str {
    tr(
        "你在一份副本里工作，做完后会自动合到一起。只使用当前文件夹里的文件，用相对路径，不要去找或修改原来的文件夹。副本里没有 .git，也没有被 .gitignore 忽略的文件（例如依赖、密钥和编译结果）。缺了它们而做不了的检查，就如实说明，不要编造结果。",
        "You are working in a copy that is merged automatically when you finish. Use only files in the current folder, with relative paths; do not look for or change the original folder. The copy has no .git and no files ignored by .gitignore (such as dependencies, secrets and build output). If a check cannot run without them, say so plainly and do not invent results.",
    )
}

/// 命令每次都要用户点同意，能不用就不用。
fn command_note() -> &'static str {
    tr(
        "改文件用你自带的改文件工具。看文件用自带的读取工具，没有的话就用 cat、ls、rg 这类简单的只读命令，不要拼成脚本。其他命令都要停下来等用户同意，只在真的要运行什么时才用。",
        "Change files with your built-in editing tool. Read files with your built-in reading tool or, if you have none, with simple read-only commands such as cat, ls and rg, not combined into scripts. Every other command stops to wait for the user's approval, so use one only when something really has to run.",
    )
}

/// 主 AI：看一遍文件夹，把活分好。
pub fn plan(team: &Team) -> String {
    let who: String = if team.roster.members.is_empty() {
        let list = team.roster.available.iter();
        list.map(|agent| format!("- {agent}: {}\n", name(agent)))
            .collect()
    } else {
        let list = team.roster.members.iter();
        list.map(|member| {
            let role = match member.role.trim() {
                "" => tr("由你安排", "up to you"),
                role => role,
            };
            format!("- {}: {}, {role}\n", member.agent, name(&member.agent))
        })
        .collect()
    };
    let own = if team.roster.members.is_empty() {
        ""
    } else {
        tr(
            "用户自己选了上面这些人。每个人都要分到活，写明了负责什么的，必须按用户说的分。\n",
            "The user picked these people. Give each of them a job, and where the user named a responsibility, follow it.\n",
        )
    };
    format!(
        "{}\n{}\n\n{}\n{}\n\n{}\n{who}{own}\n{}",
        tr(
            "你是这次任务的主 AI，只负责安排，不要自己动手改文件。先看一遍当前文件夹里和任务有关的内容。需求里有会影响结果、又猜不出来的地方，先问用户。",
            "You lead this task. Only plan it; do not change any files yourself. First look through the parts of the current folder that matter. If something is unclear, cannot be guessed and would change the result, ask the user first.",
        ),
        command_note(),
        tr("任务：", "Task:"),
        team.goal,
        tr("可以派活给：", "You can assign work to:"),
        format_args!(
            "{}\n\n{}\n\n```json\n{{\"jobs\": [{{\"title\": \"\", \"who\": \"{}\", \"task\": \"\", \"after\": []}}]}}\n```",
            tr(
                "怎么分：\n- 件数越少越好，最多 5 件。一个人就能顺手做完的，只分 1 件。\n- 同时做的几件不要改同一个文件。后一件要用到前一件的结果时，写进 after。\n- 对方看不到这段对话，task 里要写全：做什么、涉及哪些文件、做到什么程度算完、几个人之间要对上的名字和格式。每个人的文件夹位置不同，只写相对路径，不要写完整路径。",
                "How to split:\n- Use as few jobs as possible, 5 at most. If one person can easily do it all, give just 1 job.\n- Jobs that run at the same time must not change the same file. When a job needs the result of another, list it in after.\n- They cannot see this conversation, so each task must say everything: what to do, which files, when it counts as done, and any names or formats that must match between people. Everyone's folder is in a different place, so give relative paths only, never full ones.",
            ),
            tr(
                "最后只用下面的格式回答。title 是几个字的名字，用户会看到，用用户的语言写。who 填上面的编号。after 填要先做完的是第几件，从 1 开始，没有就留空。",
                "Finish with only the format below. title is a name of a few words in the user's language, which the user will see. who is one of the ids above. after lists the numbers of the jobs that must finish first, counting from 1, or stays empty.",
            ),
            team.roster
                .members
                .first()
                .map(|member| member.agent.as_str())
                .or(team.roster.available.first().map(String::as_str))
                .unwrap_or_default(),
        ),
    )
}

/// 一件活。
pub fn work(team: &Team, run: &Run) -> String {
    let others: String = team
        .runs
        .iter()
        .filter(|other| other.duty == Duty::Work && other.session != run.session)
        .map(|other| {
            let state = match other.status {
                Status::Done => tr("已经做完，在你的副本里", "finished, and in your copy"),
                _ => tr("别人在做，不用你管", "someone else is on it"),
            };
            format!("- {}（{state}）\n", other.title)
        })
        .collect();
    let mut text = format!("{}\n{}\n\n", tr("你负责：", "Your job:"), run.task.trim());
    if run.task.trim() != team.goal.trim() {
        text.push_str(&format!(
            "{}\n{}\n\n",
            tr(
                "这是下面这个大任务的一部分，只做你负责的：",
                "It is part of the larger task below. Do only your part:"
            ),
            team.goal
        ));
    }
    if !others.is_empty() {
        text.push_str(&format!("{}\n{others}\n", tr("其他部分：", "Other parts:")));
    }
    format!(
        "{text}{}\n{}\n\n{}",
        copy_note(),
        command_note(),
        tr(
            "做完后用几句大白话说明：改了什么，检查过什么，还有什么没做到。用用户的语言。",
            "When done, say in a few plain sentences, in the user's language: what you changed, what you checked, and anything left undone.",
        )
    )
}

/// 按检查意见或用户的补充要求修改。
pub fn fix(team: &Team, run: &Run) -> String {
    format!(
        "{}\n{}\n\n{}\n{}\n\n{}\n{}\n\n{}",
        tr("这个任务已经做了一遍：", "This task has been done once:"),
        team.goal,
        tr(
            "结果在当前文件夹里，现在要这样改：",
            "The result is in the current folder. Now change this:"
        ),
        run.task,
        copy_note(),
        command_note(),
        tr(
            "先确认每一条是不是真的有问题，确实有的才改，不要顺手改别的。做完后用几句大白话说明改了什么，哪一条没改、为什么。用用户的语言。",
            "First confirm that each point is real, fix only those that are, and change nothing else. Then say in a few plain sentences, in the user's language, what you changed and which points you left and why.",
        )
    )
}

pub fn check(team: &Team) -> String {
    let done: String = team
        .runs
        .iter()
        .filter(|run| matches!(run.duty, Duty::Work | Duty::Fix) && run.status == Status::Done)
        .map(|run| format!("## {}\n{}\n\n", run.title, clip(&run.reply)))
        .collect();
    format!(
        "{}\n{}\n\n{}\n{}\n\n{}\n{done}{}\n\n{}\n\n```json\n{{\"ok\": false, \"summary\": \"\", \"problems\": [\"\"]}}\n```",
        tr(
            "请检查别人做的结果。你只看不改。",
            "Check work done by others. Only look; do not change anything."
        ),
        command_note(),
        tr("任务：", "Task:"),
        team.goal,
        tr(
            "他们自己的说明，不一定对：",
            "Their own account, which may be wrong:"
        ),
        format_args!(
            "{}{PATCH_FILE}{}",
            tr(
                "当前文件夹是改好之后的样子，全部改动在 ",
                "The current folder is the result, and every change is in "
            ),
            tr(
                " 里。先看改动，再看相关的文件。看一遍就能确认的不用写脚本验证；项目自带的测试这类能运行的检查就运行，运行不了的如实说。副本里没有 .git 和被忽略的文件（例如依赖和密钥），缺少它们不算问题。",
                ". Read the changes first, then the files around them. Do not write scripts to confirm what reading already shows; do run checks such as the project's own tests, and say plainly which you could not run. The copy has no .git and no ignored files (such as dependencies and secrets); that is not a problem to report."
            )
        ),
        tr(
            "只报告真的会影响结果的问题：没做到任务要求、会出错、几部分对不上、弄丢了原来的内容。个人喜好和小建议不算。最后只用下面的格式回答，用用户的语言写大白话。没有问题时 ok 是 true，problems 留空；有问题时 ok 是 false，每条写清楚在哪个文件、会怎样。summary 用一两句话说检查了什么、结论是什么、什么没法检查。",
            "Report only problems that really affect the result: the task is not met, something breaks, parts do not fit together, or existing content is lost. Taste and small suggestions do not count. Finish with only the format below, in plain words in the user's language. With no problems, ok is true and problems is empty; otherwise ok is false and each problem names the file and what goes wrong. summary says in one or two sentences what you checked, the conclusion, and what could not be checked.",
        )
    )
}

/// 合不到一起时，让做的人自己处理。
pub fn conflict(paths: &[String]) -> String {
    format!(
        "{}\n{}\n\n{}",
        tr(
            "你做的时候，别人改了同样的文件。别人的改动已经放进你的文件夹，这些文件两边都改过：",
            "While you worked, someone else changed the same files. Their changes are now in your folder. Both of you changed:"
        ),
        paths
            .iter()
            .map(|path| format!("- {path}"))
            .collect::<Vec<_>>()
            .join("\n"),
        tr(
            "文件里用 <<<<<<< nova: current、======= nova 和 >>>>>>> nova: yours 标出了冲突的地方，上半段是别人的，下半段是你的。请让两边的目的都能达到，并去掉这三种标记。没有标记的文件可能是一边删除、一边修改，或者图片这类不能合并的，里面现在是留下来的那一份，请确认该用哪一份。处理完后再用几句大白话说明最后的结果。",
            "Conflicts are marked with <<<<<<< nova: current, ======= nova and >>>>>>> nova: yours. The upper half is theirs, the lower half is yours. Make both intentions work and remove all three markers. A file without markers was deleted by one side and edited by the other, or cannot be merged, like an image; it now holds the version that was kept, so decide which one is right. Then say in a few plain sentences how it ended up."
        )
    )
}

/// 有操作被拒绝，整轮停下了。
pub fn refused(duty: Duty) -> String {
    let mut text = tr(
        "刚才那个操作没有得到同意，没有执行。不要再提同样的操作，换个不需要它的办法接着做，实在做不到的部分最后如实说明。",
        "That action was not allowed and did not run. Do not ask for it again. Carry on without it, and say plainly at the end what could not be done.",
    )
    .to_string();
    if !duty.edits() {
        text.push_str(tr(
            "你这一步不能新建或修改文件。最后仍按约定的 JSON 格式回答。",
            " In this step you cannot create or change files. Finish with the agreed JSON format.",
        ));
    }
    text
}

/// 回答的格式不对，再问一次。
pub fn again(duty: Duty) -> &'static str {
    match duty {
        Duty::Plan => tr(
            "没能读出你的分工。请只用约定的 JSON 格式再回答一次，\"jobs\" 里至少一件，每件都要有 task。",
            "Your plan could not be read. Answer again using only the agreed JSON format, with at least one entry in \"jobs\" and a task in each.",
        ),
        _ => tr(
            "没能读出你的结论。请只用约定的 JSON 格式再回答一次：没有问题时 ok 是 true、\"problems\" 为空，有问题时 ok 是 false 并列出问题。",
            "Your conclusion could not be read. Answer again using only the agreed JSON format: ok is true with empty \"problems\" when nothing is wrong, otherwise ok is false and the problems are listed.",
        ),
    }
}
