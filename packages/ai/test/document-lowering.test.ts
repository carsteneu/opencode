import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import * as Anthropic from "../src/providers/anthropic.js"
import * as OpenAI from "../src/providers/openai.js"
import * as AlibabaChat from "../src/protocols/alibaba-chat.js"
import * as AlibabaResponses from "../src/protocols/alibaba-responses.js"
import * as AnthropicMessages from "../src/protocols/anthropic-messages.js"
import * as BedrockConverse from "../src/protocols/bedrock-converse.js"
import * as GoogleInteractions from "../src/protocols/google-interactions.js"
import * as MetaResponses from "../src/protocols/meta-responses.js"
import * as MistralChat from "../src/protocols/mistral-chat.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import * as OpenAIResponses from "../src/protocols/openai-responses.js"
import * as OpenResponses from "../src/protocols/open-responses.js"
import { gatewayProtocol } from "../src/protocols/utils/gateway-protocol.js"
import * as VeniceChat from "../src/protocols/venice-chat.js"
import * as XAIResponses from "../src/protocols/xai-responses.js"
import * as ZAIChat from "../src/protocols/zai-chat.js"

const DOCX = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
const PPTX = "application/vnd.openxmlformats-officedocument.presentationml.presentation"

/**
 * Core reads this capability off the model's api to decide whether an office attachment can travel or must become a visible
 * notice, so every protocol that lowers one inline without declaring it silently loses the attachment. Each entry
 * wraps a lowering that emits a file or document part: the chat family (`OpenAIChat.fromRequest`), the responses
 * family (`OpenResponses.fromRequestWithAdapter`) and Bedrock's own document blocks.
 */
describe("lowersDocument", () => {
  test("every protocol that lowers office documents inline declares the capability", () => {
    const carriers = [
      OpenAIChat.protocol,
      OpenResponses.protocol,
      OpenAIResponses.protocol,
      XAIResponses.protocol,
      MetaResponses.protocol,
      AlibabaResponses.protocol,
      AlibabaChat.protocol,
      VeniceChat.protocol,
      ZAIChat.protocol,
      BedrockConverse.protocol,
    ]

    for (const carrier of carriers) expect([carrier.id, carrier.lowersDocument?.(DOCX)]).toEqual([carrier.id, true])
  })

  test("a provider that reuses a protocol through `with` keeps the capability", () => {
    // Providers mount a protocol's api instead of cloning it, so `with` must carry the field.
    expect(OpenAIChat.api.with({}).lowersDocument?.(DOCX)).toBe(true)
    expect(OpenResponses.api.with({}).lowersDocument?.(DOCX)).toBe(true)
  })

  test("protocols that refuse office documents do not declare the capability", () => {
    expect(AnthropicMessages.protocol.lowersDocument).toBeUndefined()
    expect(GoogleInteractions.protocol.lowersDocument).toBeUndefined()
    expect(MistralChat.protocol.lowersDocument).toBeUndefined()
  })

  test("Bedrock declares exactly the office formats its document blocks accept", () => {
    const lowers = BedrockConverse.protocol.lowersDocument
    expect(lowers?.("application/msword")).toBe(true)
    expect(lowers?.(DOCX)).toBe(true)
    expect(lowers?.("application/vnd.ms-excel")).toBe(true)
    expect(lowers?.("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")).toBe(true)
    expect(lowers?.(PPTX)).toBe(false)
    expect(lowers?.("application/vnd.oasis.opendocument.text")).toBe(false)
  })

  test("models forward the protocol capability through their api", () => {
    expect(OpenAI.model("gpt-5.4-mini").api.lowersDocument?.(DOCX)).toBe(true)
    expect(Anthropic.model("claude-sonnet-4-5").api.lowersDocument).toBeUndefined()
  })

  test("the gateway factory forwards the capability of the protocol it wraps", () => {
    const forwarded = gatewayProtocol(OpenAIChat.protocol, {
      id: "gateway-chat",
      prepare: (request) => Effect.succeed({ request, body: {} }),
    })

    expect(forwarded.lowersDocument?.(DOCX)).toBe(true)
  })
})
