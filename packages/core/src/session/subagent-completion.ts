export * as SubagentCompletion from "./subagent-completion.js"

import { Effect } from "effect"
import { BackgroundResult } from "./background-result.js"
import type { Job } from "../job.js"
import { ToolOutput } from "../tool-output.js"
import type { SessionBackground } from "./background.js"
import type { SessionMessage } from "./message.js"
import type { SessionSchema } from "./schema.js"

export const NO_TEXT = "Subagent completed without a text response."

export type RunningBackgroundItem = SessionBackground.OutstandingItem

/** A Session handle narrow enough for both Session.Service and SessionExecution to deliver a report. */
export interface SyntheticSession<E = never> {
  readonly synthetic: (input: {
    readonly id?: SessionMessage.ID
    readonly sessionID: SessionSchema.ID
    readonly text: string
    readonly description?: string
    readonly metadata?: SessionSchema.Metadata
  }) => Effect.Effect<unknown, E>
}

export function text(message: SessionMessage.Info | undefined) {
  if (message?.type !== "assistant") return NO_TEXT
  return texts([message])
}

/** Joins the text of one or more assistant messages in order with a blank line, or NO_TEXT when none has text. */
export function texts(messages: ReadonlyArray<SessionMessage.Info>) {
  return (
    messages
      .flatMap((message) =>
        message.type === "assistant"
          ? message.content
              .filter((part) => part.type === "text")
              .map((part) => part.text)
              .filter((text) => text.length > 0)
          : [],
      )
      .join("\n\n") || NO_TEXT
  )
}

// v1 injected subagent results through Truncate.output with its default limits
// (packages/opencode/src/tool/task.ts:245; packages/opencode/src/tool/truncate.ts
// MAX_LINES 2000 / MAX_BYTES 50 KiB). The notification fiber is global rather
// than Location-scoped, so the full text is dropped instead of persisted. v1
// also wrote the full output to disk; that pointer is not available here, so the
// note states what was dropped without an over-approximate byte figure.
export function bound(value: string) {
  const lines = value.split("\n")
  if (value.endsWith("\n")) lines.pop()
  if (lines.length <= ToolOutput.MAX_LINES && Buffer.byteLength(value, "utf-8") <= ToolOutput.MAX_BYTES) return value
  const kept: string[] = []
  let bytes = 0
  for (const line of lines.slice(0, ToolOutput.MAX_LINES)) {
    const size = Buffer.byteLength(line, "utf-8") + (kept.length > 0 ? 1 : 0)
    if (bytes + size > ToolOutput.MAX_BYTES) break
    kept.push(line)
    bytes += size
  }
  // A single line longer than the whole budget keeps its beginning: replacing the subagent's output with
  // nothing but a truncation note would tell the parent less than a clipped first line does.
  const capped = kept.length === 0 && lines.length > 0
  if (capped) {
    const head = Buffer.from(lines[0]!, "utf-8").subarray(0, ToolOutput.MAX_BYTES)
    const text = head.toString("utf-8").replace(/\uFFFD$/, "")
    return `${text}\n\n...${Buffer.byteLength(lines[0]!, "utf-8") - Buffer.byteLength(text, "utf-8")} bytes truncated...`
  }
  if (kept.length === lines.length) return value
  return `${kept.join("\n")}\n\n...${lines.length - kept.length} lines truncated...`
}

/** `value` on one line, with runs of whitespace collapsed. */
export const clean = (value: string) => value.replace(/\s+/g, " ").trim()

/** `value` cut to at most `max` characters, ending with an ellipsis when cut, never splitting a surrogate pair. */
export const truncate = (value: string, max: number) => {
  const chars = Array.from(value)
  return chars.length <= max ? value : `${chars.slice(0, max - 1).join("")}…`
}

const STILL_RUNNING = "\n\nBackground work still running:\n"

export function formatBody(
  body: string,
  childSessionID: SessionSchema.ID,
  background?: ReadonlyArray<RunningBackgroundItem>,
): string {
  if (!background || background.length === 0) return body
  return `${body}${STILL_RUNNING}${background.map((item) => line(item, childSessionID)).join("\n")}`
}

/** One running background item as a list line, naming the session it runs in when that is not `owner`. */
export function line(item: RunningBackgroundItem, owner: SessionSchema.ID) {
  const location = item.sessionID !== owner ? `, in ${item.sessionID}` : ""
  if (item.kind === "codemode") return `- Code Mode script (${item.jobID}${location})`
  if (item.kind === "shell") return `- shell (${item.shellID}${location}): ${clean(item.command)}`
  if (item.kind === "image") return `- image (${item.model}${location}): ${item.path}`
  if (item.kind === "video") return `- video (${item.path}${location})`
  return `- subagent (${item.agent}, sessionID: ${item.childSessionID}): ${clean(item.description)}`
}

export const deliver = Effect.fnUntraced(function* <E>(
  sessions: SyntheticSession<E>,
  jobs: Pick<Job.Interface, "completeBackground">,
  input: Pick<Job.Info, "status" | "output" | "error" | "notificationID"> & {
    recovery: Extract<Job.Recovery, { kind: "subagent" }>
  },
  options?: { readonly join?: boolean },
) {
  if (input.status === "running") return
  const recovery = input.recovery
  const body =
    input.status === "completed"
      ? (input.output ?? NO_TEXT)
      : input.status === "error"
        ? (input.error ?? "Subagent failed")
        : (input.output ?? input.error ?? "Subagent cancelled")
  // Under subagent_join reports list nothing, ever: no still-running list and no state="running".
  const outstanding = options?.join ? [] : recovery.outstanding
  // Older rows lack the snapshot. Replay their recorded job status and preserve the full report body.
  const state = input.status === "completed" && outstanding?.length ? "running" : input.status
  const formatted = formatBody(body, recovery.childSessionID, outstanding)
  yield* sessions.synthetic({
    ...(input.notificationID ? { id: input.notificationID } : {}),
    sessionID: recovery.parentSessionID,
    description: recovery.description,
    text: BackgroundResult.render(
      `kind="subagent" sessionID="${recovery.childSessionID}" state="${state}" description="${recovery.description}"`,
      bound(formatted),
    ),
    metadata: { source: "subagent", childID: recovery.childSessionID, agent: recovery.agent, state: input.status },
  })
  if (input.notificationID) yield* jobs.completeBackground(input.notificationID, recovery.parentSessionID)
})
