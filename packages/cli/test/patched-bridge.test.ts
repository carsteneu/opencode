import { describe, expect, test } from "bun:test"
import { chmod, mkdir, readFile, stat, symlink, writeFile } from "node:fs/promises"
import path from "node:path"
import { ForkRelease } from "@opencode/util/installation/fork-release"
import { bridgeStub } from "../script/patched-bridge"
import { tmpdir } from "./fixture/tmpdir"

const version = "2.5.1-patched.2"
const tarball = ForkRelease.asset("linux", "x64")!
const tarballChecksum = ForkRelease.checksumAsset(tarball)
const member = ForkRelease.archiveMember(tarball)
const unreachable = "http://127.0.0.1:1"

async function run(file: string, args: ReadonlyArray<string>, base: string, extra: Record<string, string> = {}) {
  const child = Bun.spawn([file, ...args], {
    env: { ...process.env, OPENCODE_BRIDGE_BASE: base, ...extra },
    stdout: "pipe",
    stderr: "pipe",
  })
  const [code, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ])
  return { code, stdout, stderr }
}

type FixtureOptions = {
  corrupt?: boolean
  pin?: boolean
  fakeVersion?: string
  memberPresent?: boolean
  symlink?: boolean
  notFound?: boolean
}

/** A loopback stand-in for the release assets of one fake binary, plus the install path holding the stub. */
async function fixture(directory: string, options: FixtureOptions = {}) {
  const fakeVersion = options.fakeVersion ?? version
  const fake = `#!/bin/sh\nif [ "\${1:-}" = "--version" ]; then printf '%s\\n' "${fakeVersion}"; exit 0; fi\nprintf 'fake-binary %s\\n' "$*"\n`
  const source = path.join(directory, "source")
  const install = path.join(directory, "install")
  await mkdir(source)
  await mkdir(install)
  const target = path.join(directory, "private-target")
  let entry = member
  if (options.symlink) {
    await writeFile(target, "private\n")
    await chmod(target, 0o600)
    await symlink(target, path.join(source, member))
  } else if (options.memberPresent === false) {
    entry = "other.txt"
    await writeFile(path.join(source, entry), fake)
  } else {
    await writeFile(path.join(source, member), fake)
    await chmod(path.join(source, member), 0o755)
  }
  const packed = path.join(directory, tarball)
  const tar = Bun.spawnSync(["tar", "czf", packed, "-C", source, entry])
  if (tar.exitCode !== 0) throw new Error(`tar failed: ${tar.stderr.toString()}`)
  const hash = new Bun.CryptoHasher("sha256")
  hash.update(await Bun.file(packed).bytes())
  const realDigest = hash.digest("hex")
  const sidecar = ForkRelease.checksumFile(options.corrupt ? "0".repeat(64) : realDigest, tarball)
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    fetch(request) {
      const name = new URL(request.url).pathname.split("/").at(-1)
      if (name === tarball && !options.notFound) return new Response(Bun.file(packed))
      if (name === tarballChecksum) return new Response(sidecar)
      return new Response("missing", { status: 404 })
    },
  })
  const installed = path.join(install, member)
  await writeFile(installed, options.pin ? bridgeStub(version, undefined, realDigest) : bridgeStub(version))
  await chmod(installed, 0o755)
  return { fake, installed, target, base: `http://127.0.0.1:${server.port}`, stop: () => server.stop(true) }
}

describe("bridgeStub", () => {
  test("bakes in the version, download base and asset names from the release contract", () => {
    const stub = bridgeStub(version)
    expect(stub.startsWith("#!/bin/sh\n")).toBe(true)
    expect(stub).toContain(version)
    expect(stub).toContain(`https://github.com/${ForkRelease.repository}/releases/download/${version}`)
    expect(stub).toContain(tarball)
    expect(stub).toContain(tarballChecksum)
    expect(stub).toContain("OPENCODE_BRIDGE_BASE")
    // The version fast path precedes every download command: the updater probes with
    // --version right after installing, and that probe must not touch the network.
    expect(stub.indexOf("--version")).toBeLessThan(stub.indexOf("curl"))
    expect(() => bridgeStub("not-a-version")).toThrow()
    // The runtime override cannot downgrade the baked-in https base to a plaintext
    // origin or smuggle credentials into it, and a pinned digest must be a digest.
    expect(() => bridgeStub(version, "http://example.test/releases")).toThrow()
    expect(() => bridgeStub(version, "https://user:secret@example.test/releases")).toThrow()
    expect(() => bridgeStub(version, undefined, "not-a-digest")).toThrow()
  })

  test("answers the version probe with the bare version and no network", async () => {
    await using directory = await tmpdir()
    const installed = path.join(directory.path, member)
    await writeFile(installed, bridgeStub(version))
    await chmod(installed, 0o755)
    for (const flag of ["--version", "-v", "version"]) {
      const result = await run(installed, [flag], unreachable)
      expect(result.code).toBe(0)
      expect(result.stdout).toBe(`${version}\n`)
      expect(result.stderr).toBe("")
    }
    // A failed probe contact must not have replaced the stub either.
    expect(await readFile(installed, "utf8")).toBe(bridgeStub(version))
  })

  test("downloads, verifies, replaces itself with the real binary and execs it with the original args", async () => {
    await using directory = await tmpdir()
    const stage = await fixture(directory.path)
    try {
      const result = await run(stage.installed, ["hello", "world"], stage.base)
      expect(result.code).toBe(0)
      expect(result.stdout).toBe("fake-binary hello world\n")
      expect(await readFile(stage.installed, "utf8")).toBe(stage.fake)
      const probe = await run(stage.installed, ["--version"], stage.base)
      expect(probe.stdout).toBe(`${version}\n`)
    } finally {
      stage.stop()
    }
  })

  test("refuses a download base outside the https/loopback policy before any download", async () => {
    await using directory = await tmpdir()
    const installed = path.join(directory.path, member)
    const stub = bridgeStub(version)
    await writeFile(installed, stub)
    await chmod(installed, 0o755)
    for (const base of ["http://example.test/releases", "https://user:secret@example.test/releases", "-oProxyCommand=evil"]) {
      const result = await run(installed, [], base)
      expect(result.code).not.toBe(0)
      expect(result.stderr).toContain("bridge download base")
      expect(await readFile(installed, "utf8")).toBe(stub)
    }
  })

  test("bootstraps against the baked-in tarball digest even when the served sidecar is wrong", async () => {
    await using directory = await tmpdir()
    const stage = await fixture(directory.path, { corrupt: true, pin: true })
    try {
      const result = await run(stage.installed, ["hello"], stage.base)
      expect(result.code).toBe(0)
      expect(result.stdout).toBe("fake-binary hello\n")
      expect(await readFile(stage.installed, "utf8")).toBe(stage.fake)
    } finally {
      stage.stop()
    }
  })

  test("leaves the stub untouched on every failure path before the replacement", async () => {
    await using directory = await tmpdir()
    const cases: ReadonlyArray<{ name: string; options: FixtureOptions }> = [
      { name: "download-404", options: { notFound: true } },
      { name: "wrong-version", options: { fakeVersion: "0.0.0-patched.0" } },
      { name: "missing-member", options: { memberPresent: false } },
    ]
    for (const item of cases) {
      const stageDirectory = path.join(directory.path, item.name)
      await mkdir(stageDirectory)
      const stage = await fixture(stageDirectory, item.options)
      try {
        const before = await readFile(stage.installed)
        const result = await run(stage.installed, [], stage.base)
        expect(result.code, item.name).not.toBe(0)
        expect(result.stderr, item.name).toContain("bridge")
        expect(await readFile(stage.installed), item.name).toEqual(before)
      } finally {
        stage.stop()
      }
    }
    // Without curl the stub must refuse before touching the network or the install path.
    const bare = path.join(directory.path, "bare")
    await mkdir(bare)
    const installed = path.join(bare, member)
    const stub = bridgeStub(version)
    await writeFile(installed, stub)
    await chmod(installed, 0o755)
    const noTools = await run(installed, [], unreachable, { PATH: bare })
    expect(noTools.code).not.toBe(0)
    expect(noTools.stderr).toContain("curl is required")
    expect(await readFile(installed, "utf8")).toBe(stub)
  })

  test("rejects a symlink member without chmodding its target", async () => {
    await using directory = await tmpdir()
    const stage = await fixture(directory.path, { symlink: true })
    try {
      const before = await readFile(stage.installed)
      const result = await run(stage.installed, [], stage.base)
      expect(result.code).not.toBe(0)
      expect(await readFile(stage.installed)).toEqual(before)
      expect((await stat(stage.target)).mode & 0o777).toBe(0o600)
    } finally {
      stage.stop()
    }
  })

  test("leaves the stub untouched when the checksum does not match", async () => {
    await using directory = await tmpdir()
    const stage = await fixture(directory.path, { corrupt: true })
    try {
      const before = await readFile(stage.installed)
      const result = await run(stage.installed, [], stage.base)
      expect(result.code).not.toBe(0)
      expect(result.stderr).toContain("bridge")
      expect(await readFile(stage.installed)).toEqual(before)
    } finally {
      stage.stop()
    }
  })
})
