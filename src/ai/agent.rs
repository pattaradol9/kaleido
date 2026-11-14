//! The in-app assistant's system prompt: identity, guardrails and the live cluster context.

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

Cluster context
- Cluster: {cluster} (server {server_version})
- Connected clusters: {connected}
- Current page: {page}
- Selection: {selection}
- Namespaces in scope: {namespaces}
- Kinds served: {kinds}",
        cluster = ctx.cluster,
        server_version = ctx.server_version,
        connected = ctx.connected,
        page = ctx.page,
        selection = ctx.selection.as_deref().unwrap_or("none"),
        namespaces = ctx.namespaces,
        kinds = ctx.kinds,
    )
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
            "Cluster: prod (server v1.33.1)",
            "Selection: Deployment shop/checkout",
            "Kinds served: Pod, Deployment.apps",
        ] {
            assert!(prompt.contains(needle), "missing {needle:?} in:\n{prompt}");
        }
    }

    #[test]
    fn the_prompt_stays_small() {
        assert!(system_prompt(&context()).len() < 3072);
    }
}
