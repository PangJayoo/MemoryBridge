import { invoke, handoffText } from "./bridge.mjs";

export function register(api) {
  const owner = (ctx) =>
    ctx.memoryAudience?.kind === "owner-private" &&
    ctx.agentId &&
    ctx.memoryAudience.agentId === ctx.agentId &&
    ctx.sessionId &&
    ctx.workspaceDir &&
    ctx.trigger === "user";
  api.on(
    "agent_end",
    async (event, ctx) => {
      try {
        if (!owner(ctx) || !event.success || !Array.isArray(event.messages))
          return;
        ctx.assertMemoryAudienceCurrent?.();
        const final = event.messages.at(-1);
        if (final?.role !== "assistant") return;
        const text = handoffText(final.content);
        if (text)
          await invoke(
            "openclaw",
            {
              audience: "private",
              session_id: ctx.sessionId,
              turn_id: ctx.runId || "",
              event: "handoff",
              cwd: ctx.workspaceDir,
              text,
            },
            api.pluginConfig,
          );
      } catch {
        /* An indeterminate audience skips the handoff. */
      }
    },
    { eligibleTriggers: ["user"] },
  );
  api.on(
    "before_prompt_build",
    async (event, ctx) => {
      try {
        if (
          !owner(ctx) ||
          !event.currentUserMessageId ||
          !event.currentUserMessage?.trim()
        )
          return;
        ctx.assertMemoryAudienceCurrent?.();
        const result = await invoke(
          "openclaw",
          {
            audience: "private",
            session_id: ctx.sessionId,
            turn_id: event.currentUserMessageId,
            cwd: ctx.workspaceDir,
            text: event.currentUserMessage,
          },
          api.pluginConfig,
        );
        ctx.hookInvocation?.assertActive();
        ctx.assertMemoryAudienceCurrent?.();
        if (result.appendContext)
          return { appendContext: result.appendContext };
      } catch {
        // A stale audience, expired invocation or missing broker yields no sidecar.
      }
    },
    { eligibleTriggers: ["user"] },
  );
}
