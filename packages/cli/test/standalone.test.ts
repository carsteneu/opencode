import { expect, test } from "bun:test"
import path from "node:path"
import fs from "node:fs/promises"
import os from "node:os"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { isolatedEnv } from "./fixture/environment"

test("standalone server exits when its owner is killed", async () => {
  // Windows can hold the server's files briefly after it exits; the fixture retries removal on EBUSY.
  await using root = await tmpdir("opencode-cli-standalone-")
  const owner = Bun.spawn([process.execPath, path.join(import.meta.dir, "fixture/standalone-owner.ts")], {
    cwd: path.join(import.meta.dir, ".."),
    env: isolatedEnv(root.path, { OPENCODE_SERVER_USERNAME: "custom" }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  })
  const line = await readLine(owner.stdout, "STANDALONE_READY ")
  const [, rawPID, url, status] = line?.split(" ") ?? []
  const pid = Number(rawPID)

  try {
    expect(pid).toBeGreaterThan(0)
    expect(url).toStartWith("http://127.0.0.1:")
    expect(status).toBe("200")
    expect(running(pid)).toBe(true)

    owner.kill("SIGKILL")
    await owner.exited

    expect(await waitForExit(pid)).toBe(true)
  } finally {
    owner.kill("SIGKILL")
    await owner.exited
    if (running(pid)) process.kill(pid, "SIGKILL")
  }
})

test("pipes the standalone server stderr into a sidecar log", async () => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-cli-stderr-"))
  const probe = Bun.spawn([process.execPath, path.join(import.meta.dir, "fixture/standalone-stderr.ts")], {
    cwd: path.join(import.meta.dir, ".."),
    env: isolatedEnv(root),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  })

  try {
    const line = await Promise.race([readLine(probe.stdout, "SIDECAR_LOG "), Bun.sleep(10_000).then(() => undefined)])
    expect(line).toBeDefined()
    expect(line).toContain(path.join(root, "data", "opencode", "log", "standalone-server.log"))
    expect(line).toContain("SIDECAR_MARKER")
  } finally {
    probe.kill("SIGKILL")
    await probe.exited
    await fs.rm(root, { recursive: true, force: true })
  }
})

async function readLine(stream: ReadableStream<Uint8Array>, prefix: string) {
  const reader = stream.getReader()
  const decoder = new TextDecoder()
  const chunks: string[] = []
  while (true) {
    const result = await reader.read()
    if (result.done) break
    chunks.push(decoder.decode(result.value, { stream: true }))
    const output = chunks.join("")
    const line = output.split("\n").find((line) => line.startsWith(prefix))
    if (line) {
      reader.releaseLock()
      return line
    }
  }
  reader.releaseLock()
  return (chunks.join("") + decoder.decode()).split("\n").find((line) => line.startsWith(prefix))
}

// The server is the owner's child, not this process's, so there is no exit event to await: check again after each
// event-loop turn. A server that never exits hangs until the test timeout.
async function waitForExit(pid: number) {
  while (running(pid)) await new Promise((resolve) => setImmediate(resolve))
  return true
}

function running(pid: number) {
  if (!Number.isSafeInteger(pid) || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch {
    return false
  }
}
