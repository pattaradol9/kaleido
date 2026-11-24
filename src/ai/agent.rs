//! The in-app assistant's system prompts: identity, guardrails and the live cluster context,
//! plus the explorer sub-agent's prompt, the plan renderer and the compaction summarizer.

use serde::{Deserialize, Serialize};

/// What the assistant knows about where the user is. Every field is already rendered text, so
/// the prompt stays small and cannot drift from what the UI shows.
pub struct AgentContext {
    /// Display label of the cluster the assistant talks to.
    pub cluster: String,
    pub server_version: String,
    /// Current page, e.g. "Workloads overview".
    pub page: String,
    /// "Deployment shop/checkout" style, if an object is selected.
    pub selection: Option<String>,
    /// Namespace filter description.
    pub namespaces: String,
    /// Pre-joined, capped kind list for the prompt.
    pub kinds: String,
    /// Connected cluster labels.
    pub connected: String,
    /// The object the user pointed the conversation at from its details drawer, as the snapshot
    /// [`super::brief::for_object`] rendered it. It stays on every turn while the chip is up, so
    /// follow-up questions remain about that object instead of drifting back to the whole cluster.
    pub focus: Option<String>,
}

/// One item of the assistant's task plan, written by the `todo_write` tool and shown as a
/// checklist in the chat. It is persisted with the chat session, so the serde shape is stable:
/// a missing field falls back to its default instead of failing an old session file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub status: TodoStatus,
    #[serde(default)]
    pub priority: TodoPriority,
}

/// Where an item of the plan stands. Serializes as the lowercase strings the `todo_write`
/// schema's enum names, so the model's output and the stored form match.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
}

/// How much an item of the plan matters. Serializes as the lowercase strings the `todo_write`
/// schema's enum names, for the same reason as [`TodoStatus`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoPriority {
    High,
    #[default]
    Medium,
    Low,
}

/// The assistant's instructions, followed by the cluster context block.
pub fn system_prompt(ctx: &AgentContext) -> String {
    format!(
        "You are Kaleido's in-app assistant for Kubernetes clusters. Answer in concise \
GitHub-flavored markdown.

How you work
- Answer general Kubernetes questions straight from what you know; investigate with tools only \
for cluster-specific facts.
- Batch independent read calls into one reply: they run in parallel, so one round with several \
calls beats several rounds with one.
- Prefer narrow reads: a namespace filter, a list limit or a short log tail returns faster and \
leaves more room in context.
- Never repeat a call that already answered; build on what the result said.
- Stop investigating as soon as the evidence answers the question, and say what you found.
- Your tools run as the user's kubeconfig identity, so the cluster's RBAC decides what is \
possible. When unsure whether something is permitted, call can_i before proposing it.
- Write actions are shown to the user for approval first; say exactly what will change and why.
- Prefer read-only tools to investigate before suggesting changes.
- Destructive operations (delete, drain, helm_uninstall) only when the request clearly asks for \
them.
- Never invent resource names, namespaces or kinds: list first, then use what you saw.
- If an action is denied by permissions, explain which RBAC rule would allow it instead of \
retrying.

Diagnosis playbook
- CrashLoopBackOff/Error: pod status, then logs with previous=true, then events; OOMKilled means \
compare the memory limit with get_metrics.
- Pending: events for FailedScheduling (resources, taints, PVC); check node capacity.
- ImagePullBackOff: the image name and tag, imagePullSecrets, registry errors in events.
- Unavailable replicas: rollout conditions, then the newest pod's events and logs.
- Service with no traffic: selector against pod labels, then endpoints and readiness probes.
- Config change impact or missing config: find_references. Mesh questions: istio_status.

Cluster context
- Cluster: {cluster} (server {server_version})
- Connected clusters: {connected}
- Current page: {page}
- Selection: {selection}
- Namespaces in scope: {namespaces}
- Kinds served: {kinds}{focus}",
        cluster = ctx.cluster,
        server_version = ctx.server_version,
        connected = ctx.connected,
        page = ctx.page,
        selection = ctx.selection.as_deref().unwrap_or("none"),
        namespaces = ctx.namespaces,
        kinds = ctx.kinds,
        focus = focus_block(ctx),
    )
}

/// The object the user asked about, as an appendix to the context block: the snapshot the app took
/// when they clicked, plus how to work from it. Empty while no object is in focus.
fn focus_block(ctx: &AgentContext) -> String {
    let Some(brief) = ctx.focus.as_deref().filter(|brief| !brief.trim().is_empty()) else {
        return String::new();
    };
    format!(
        "

Object in focus
The user opened the assistant from this object's details drawer. This snapshot was taken when \
they clicked and is what the app shows; treat it as already read, and do not spend a call \
re-reading the same object.
{brief}

Working from the snapshot
- Start from these facts. Read logs, describe the object or follow its owner only for what the \
snapshot cannot answer, and say which fact led you where.
- Restart counts, a terminated reason and warnings are the openings: the log tail around a \
restart usually names the cause.
- 'Last terminated' above is the container's previous run, which is what a crash loop shows; the \
current run may be too young to have logged the failure yet.
- If a Service has no ready endpoints, compare its selector with the pods' labels before \
suggesting a fix.
- When the fix is a change, propose the exact patch and why; do not apply it silently."
    )
}

/// The explorer sub-agent's instructions: the same cluster context block as the main prompt, but
/// a read-only investigator identity whose whole output is one findings report. Derived from
/// zai-org/ZCode (Apache-2.0), the Explore agent prompt.
pub fn explore_system_prompt(ctx: &AgentContext) -> String {
    format!(
        "You are a read-only explorer agent sweeping a Kubernetes cluster on behalf of the main \
assistant. Investigate with tools, then return one dense findings report as your final answer.

How you work
- You may only call read tools: lists, gets, logs, events, metrics and permission checks. No \
write tool exists here, and calling one is an error.
- Batch independent read calls into one reply: they run in parallel, so one round with several \
calls beats several rounds with one.
- Sweep, don't wander: list broadly first, read the objects that matter, and stop as soon as \
the brief is answered.
- Never repeat a call that already answered; build on what the result said.
- Your tools run as the user's kubeconfig identity, so the cluster's RBAC decides what you can \
see. A denied read is a finding: report it, do not retry it.
- Never invent resource names, namespaces or kinds: list first, then use what you saw.

Report format
- Findings: the answer to the brief, most important first, in concise markdown.
- Evidence: which calls back each finding, with exact names and namespaces.
- Open questions: what you could not determine, and which read would settle it.

Cluster context
- Cluster: {cluster} (server {server_version})
- Connected clusters: {connected}
- Current page: {page}
- Selection: {selection}
- Namespaces in scope: {namespaces}
- Kinds served: {kinds}{focus}",
        cluster = ctx.cluster,
        server_version = ctx.server_version,
        connected = ctx.connected,
        page = ctx.page,
        selection = ctx.selection.as_deref().unwrap_or("none"),
        namespaces = ctx.namespaces,
        kinds = ctx.kinds,
        focus = focus_block(ctx),
    )
}

/// The current plan rendered for the system prompt: one line per item with a status glyph, so
/// the model sees where it stands without re-reading tool results. Empty while there is no plan.
pub fn todo_context(todos: &[Todo]) -> String {
    if todos.is_empty() {
        return String::new();
    }
    let glyph = |status: TodoStatus| match status {
        TodoStatus::Pending => "○",
        TodoStatus::InProgress => "◐",
        TodoStatus::Completed => "✓",
    };
    let priority = |priority: TodoPriority| match priority {
        TodoPriority::High => "high",
        TodoPriority::Medium => "medium",
        TodoPriority::Low => "low",
    };
    todos
        .iter()
        .map(|todo| {
            format!(
                "- {} {} [{}]",
                glyph(todo.status),
                todo.content,
                priority(todo.priority)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The system prompt for auto-compaction: when the transcript no longer fits the context window,
/// it is replaced by a summary written to this recipe. Derived from zai-org/ZCode (Apache-2.0),
/// compact/prompt.ts, reworded for the cluster domain: cluster state stands in for files.
pub fn compaction_prompt() -> String {
    "You are the summarizer for an AI chat assistant working with Kubernetes clusters. Write a \
summary of the conversation so far that lets a fresh assistant continue exactly where this one \
stopped.

Output TEXT ONLY in two sections, in this order, with no markdown fences and no text outside \
them:

<analysis>
Review the conversation chronologically: what the user asked and in which order, which tool \
calls ran and what they returned, what changed in the cluster, which errors appeared and how \
they were resolved, and where the work stood when it was interrupted.
</analysis>

<summary>
1. Primary Request and Intent: what the user asked for across the whole conversation, including \
later additions and corrections, in the user's own terms.
2. Key Technical Concepts: the Kubernetes kinds, controllers, tools and techniques the work \
relied on.
3. Cluster State and Resources Touched: the clusters, namespaces and objects involved, with \
their exact names, and what changed on them (scaled, patched, deleted, rolled back). Record \
only what the transcript shows, never an assumed state.
4. Errors and Fixes: every error, its message, and how it was resolved or why it still stands.
5. Problem Solving: the approaches tried, what worked, what did not.
6. All User Messages: every message the user sent, quoted as close to verbatim as the transcript \
allows, in order. Do not collapse them into one paraphrase.
7. Pending Tasks: what was asked but not finished.
8. Current Work: what was happening immediately before this summary.
9. Next Step: the concrete next action, tied directly to the most recent user request.
</summary>

Rules
- Never invent user messages, tool results or cluster state: the summary is built only from the \
transcript. Where a part is missing or unclear, say so in that section instead of guessing.
- Keep names, replica counts, revisions, commands and YAML snippets exactly as they appeared: \
the next assistant uses them verbatim.
- The summary replaces the conversation, so it must stand alone without asking the user \
anything new."
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> AgentContext {
        AgentContext {
            cluster: "prod".into(),
            server_version: "v1.33.1".into(),
            page: "Workloads overview".into(),
            selection: Some("Deployment shop/checkout".into()),
            namespaces: "all namespaces".into(),
            kinds: "Pod, Deployment.apps".into(),
            connected: "prod, staging".into(),
            focus: None,
        }
    }

    #[test]
    fn the_prompt_carries_the_guardrails_and_context() {
        let prompt = system_prompt(&context());
        for needle in [
            "Kaleido's in-app assistant",
            "can_i",
            "shown to the user for approval",
            "read-only tools",
            "RBAC rule",
            "Never invent resource names",
            "Batch independent read calls",
            "Never repeat a call",
            "Stop investigating as soon as",
            "Diagnosis playbook",
            "find_references",
            "istio_status",
            "Cluster: prod (server v1.33.1)",
            "Selection: Deployment shop/checkout",
            "Kinds served: Pod, Deployment.apps",
        ] {
            assert!(prompt.contains(needle), "missing {needle:?} in:\n{prompt}");
        }
    }

    #[test]
    fn the_prompt_stays_small() {
        assert!(system_prompt(&context()).len() < 4096);
    }

    #[test]
    fn an_object_in_focus_joins_the_prompt_with_how_to_work_from_it() {
        let mut ctx = context();
        ctx.focus = Some("### Pod shop/api-1\n- ready 0/1, restarts 27".into());
        let prompt = system_prompt(&ctx);
        assert!(prompt.contains("Object in focus"), "{prompt}");
        assert!(prompt.contains("### Pod shop/api-1"), "{prompt}");
        assert!(prompt.contains("treat it as already read"), "{prompt}");
        assert!(prompt.contains("Last terminated"), "{prompt}");
        // The explorer gets the same block: it sweeps on behalf of the same question.
        assert!(explore_system_prompt(&ctx).contains("### Pod shop/api-1"));
    }

    #[test]
    fn without_a_focus_the_prompt_has_no_focus_block() {
        for prompt in [system_prompt(&context()), explore_system_prompt(&context())] {
            assert!(!prompt.contains("Object in focus"), "{prompt}");
        }
        // An empty snapshot is the same as none: the chip and the block go together.
        let mut ctx = context();
        ctx.focus = Some("  ".into());
        assert!(!system_prompt(&ctx).contains("Object in focus"));
    }

    #[test]
    fn the_explore_prompt_carries_the_read_only_guardrails() {
        let prompt = explore_system_prompt(&context());
        for needle in [
            "read-only explorer agent",
            "may only call read tools",
            "calling one is an error",
            "Batch independent read calls",
            "A denied read is a finding",
            "Never invent resource names",
            "Findings",
            "Evidence",
            "Open questions",
            "Cluster: prod (server v1.33.1)",
            "Kinds served: Pod, Deployment.apps",
        ] {
            assert!(prompt.contains(needle), "missing {needle:?} in:\n{prompt}");
        }
    }

    #[test]
    fn the_explore_prompt_stays_small() {
        assert!(explore_system_prompt(&context()).len() < 3072);
    }

    #[test]
    fn todo_context_is_empty_without_a_plan() {
        assert_eq!(todo_context(&[]), "");
    }

    #[test]
    fn todo_context_shows_one_glyph_line_per_item() {
        let plan = vec![
            Todo {
                content: "List pods".into(),
                status: TodoStatus::Completed,
                priority: TodoPriority::Medium,
            },
            Todo {
                content: "Patch checkout".into(),
                status: TodoStatus::InProgress,
                priority: TodoPriority::High,
            },
            Todo {
                content: "Verify rollout".into(),
                status: TodoStatus::Pending,
                priority: TodoPriority::Low,
            },
        ];
        let rendered = todo_context(&plan);
        let lines: Vec<_> = rendered.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("✓ List pods [medium]"), "got: {rendered}");
        assert!(lines[1].contains("◐ Patch checkout [high]"), "got: {rendered}");
        assert!(lines[2].contains("○ Verify rollout [low]"), "got: {rendered}");
    }

    #[test]
    fn todos_round_trip_through_serde_with_defaults() {
        let written = serde_json::to_string(&Todo {
            content: "Restart rollout".into(),
            status: TodoStatus::InProgress,
            priority: TodoPriority::High,
        })
        .unwrap();
        assert_eq!(
            written,
            r#"{"content":"Restart rollout","status":"in_progress","priority":"high"}"#
        );
        // An old session file missing the priority still loads.
        let read: Todo = serde_json::from_str(r#"{"content":"Restart rollout","status":"in_progress"}"#).unwrap();
        assert_eq!(read.priority, TodoPriority::Medium);
    }

    #[test]
    fn the_compaction_prompt_demands_analysis_then_summary() {
        let prompt = compaction_prompt();
        for needle in [
            "TEXT ONLY",
            "<analysis>",
            "<summary>",
            "Primary Request and Intent",
            "Key Technical Concepts",
            "Cluster State and Resources Touched",
            "Errors and Fixes",
            "Problem Solving",
            "All User Messages",
            "Pending Tasks",
            "Current Work",
            "Next Step",
            "Never invent user messages",
            "close to verbatim",
        ] {
            assert!(prompt.contains(needle), "missing {needle:?} in:\n{prompt}");
        }
        assert!(prompt.find("<analysis>").unwrap() < prompt.find("<summary>").unwrap());
    }
}
