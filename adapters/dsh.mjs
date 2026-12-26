import { randomUUID } from "node:crypto";
import { lstatSync } from "node:fs";
import { join } from "node:path";
import { asText, invoke, handoffText } from "./bridge.mjs";
export const name = "dsh-memorybridge";
const kind = "plugin:" + name;

function generation(path) {
  const stat = lstatSync(path, { bigint: true });
  if (!stat.isFile()) throw new Error("invalid core source");
  return [
    process.platform === "win32" ? 0 : stat.ino,
    stat.size,
    stat.mtimeNs,
  ].join(":");
}

// No connection is opened here. The plugin reads from its own live handle.
export function watchCore(ctx, send = invoke) {
  const path = process.env.MEMORYBRIDGE_CORE_FILE;
  const cwd = process.env.MEMORYBRIDGE_CORE_ROOT;
  let received;
  let visible;
  return async (header) => {
    if (!path || !cwd || header?.cwd !== cwd || header?.delegationDepth > 0)
      return;
    try {
      const core = ctx.get?.("memoryCore");
      if (
        !core?.config?.enabled ||
        core.config.path !== path ||
        typeof core.list !== "function"
      )
        return;
      const tag = () => generation(path) + "|" + generation(path + "-wal");
      const stamp = tag();
      const socket =
        process.env.MEMORYBRIDGE_HOME && process.platform !== "win32"
          ? lstatSync(join(process.env.MEMORYBRIDGE_HOME, "mb.sock"), {
              bigint: true,
            }).ino
          : 0;
      const key = socket.toString() + "|" + stamp;
      if (key === received) return visible;
      const rows = core.list(cwd, 1025);
      if (!Array.isArray(rows) || rows.length > 1024 || stamp !== tag()) return;
      const facts = [];
      const rendered = [];
      for (const [i, row] of rows.entries()) {
        if (row.workspace !== cwd || row.pinned !== 0 || row.source !== "model")
          continue;
        const { fact_id, content, pinned, source } = row;
        if (typeof content !== "string" || typeof fact_id !== "string") return;
        facts.push({ fact_id, content, pinned, source });
        if (i < core.config.maxFacts) rendered.push(content);
      }
      const view = { cwd, path, stamp, facts };
      if (Buffer.byteLength(JSON.stringify(view)) > 220 * 1024) return;
      const ack = await send("dsh", {
        audience: "private",
        cwd,
        event: "native_core",
        view,
      });
      if (stamp !== tag()) return;
      visible = rendered.join("\n").slice(-12000);
      if (ack?.observed) received = key;
      return visible;
    } catch {
      // When the WAL disappears, the broker reconciles the quiescent store.
      received = undefined;
      visible = undefined;
    }
  };
}

export function visibleFacts(history, nextMessages, core = "") {
  if (!Array.isArray(history)) return undefined;
  const snapshots = [...history, ...nextMessages].filter(
    (m) => m?.source?.kind === kind || m?.source?.kind === "plastic-memory",
  );
  // Keep marker IDs from the effective history even when native snapshots
  // displace older snippets from the bounded comparison window.
  const markers = new Set();
  for (const m of snapshots) {
    if (m.source.kind !== kind) continue;
    for (const [marker] of asText(m.content).matchAll(/\[MB:[a-z]+:\d+@\d+\]/g))
      markers.add(marker);
  }
  const ids = [...markers].slice(-128).join("\n").slice(-4096);
  const tail = snapshots
    .slice(-16)
    .map((m) => asText(m.content))
    .join("\n")
    .slice(-(23998 - ids.length - core.length));
  return [ids, core, tail].filter(Boolean).join("\n");
}

export function apply(ctx) {
  return attach(ctx, {});
}

// Send one tokenizer hint; keep provider names and endpoint settings in DSH.
export function usesGptMeter(selection) {
  const model = selection?.model;
  return (
    typeof model === "string" &&
    /^(?:openai(?:-codex)?\/)?gpt-(?:4o|4\.1|[5-9])(?:[.-]|$)/i.test(model)
  );
}

export function desktopMessage(root, header, message) {
  if (
    !root ||
    !header?.cwd ||
    header.parentSession ||
    header.origin ||
    header.isSeeded ||
    header.delegationDepth > 0
  )
    return false;
  if (header.cwd !== root && !header.cwd.startsWith(root + "/")) return false;
  const source = message?.source;
  return (
    source?.kind === "user" &&
    !source.principal &&
    !source.channel &&
    !source.remote &&
    /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(
      source.rpcId || "",
    )
  );
}

export function attach(ctx, options) {
  const current = new WeakMap();
  const observe = options.desktop ? () => undefined : watchCore(ctx);
  ctx.on("session/event", (session, event) => {
    if (event.type === "turn/end") void observe(session?.header);
    const active = current.get(session);
    if (!active || active.turn !== event.data?.turn) return;
    if (event.type === "assistant/message") {
      active.text = handoffText(event.data.message?.content);
    }
    if (event.type === "turn/end") {
      current.delete(session);
      if (active.text && event.data.reason?.kind === "completed") {
        void invoke("dsh", {
          audience: "private",
          session_id: session.header.id,
          turn_id: active.id,
          cwd: session.header.cwd,
          event: "handoff",
          text: active.text,
        }).catch(() => {});
      }
    }
  });
  ctx.on("agent/pre-step", async (payload, next) => {
    const decision = await next();
    try {
      const session = payload.agent?.session;
      const header = session?.header;
      const core =
        header?.id && !payload.signal?.aborted
          ? await observe(header)
          : undefined;
      if (
        payload.step !== 1 ||
        decision?.kind !== "enter" ||
        payload.signal?.aborted ||
        !header?.id ||
        header.delegationDepth > 0 ||
        !header.cwd
      )
        return decision;
      const user = payload.messages?.findLast(
        (m) =>
          m?.role === "user" &&
          (options.desktop
            ? ![kind, "plastic-memory"].includes(m.source?.kind)
            : m.source?.kind === "user"),
      );
      if (options.desktop && !desktopMessage(options.root, header, user))
        return decision;
      const text = asText(user?.content);
      if (!user?.id || !text.trim() || text.startsWith("[Relay]"))
        return decision;
      if (!options.desktop && process.env.MEMORYBRIDGE_HANDOFF !== "0")
        current.set(session, { turn: payload.turn, id: user.id });
      const visible = visibleFacts(
        session.deriveMessages?.(),
        decision.messages,
        core,
      );
      const { context } = await invoke(
        "dsh",
        {
          audience: "private",
          session_id: header.id,
          turn_id: user.id,
          cwd: header.cwd,
          dsh_gpt: usesGptMeter(payload.modelSelection),
          text,
          visible,
        },
        options,
      );
      if (!context || payload.signal?.aborted) return decision;
      const extra = {
        id: "memorybridge-" + randomUUID(),
        role: "user",
        source: { kind, form: "recall" },
        content: [{ type: "text", text: context }],
      };
      return { ...decision, messages: [extra, ...decision.messages] };
    } catch {
      return decision;
    }
  });
}
