// Kept after the upstream Electron->Rune rewrite deleted the rest of src/main: this file is the
// fork's channel spec (local/dev/beta/prod plus the fork-only "special" channel). It has no TS
// consumer today; the Rust desktop build and release scripts reference the same channel names.
// Deleting it would lose the only in-tree record of the special channel.
import path from "node:path"

export type Channel = "local" | "dev" | "beta" | "prod" | "special"

const appNames: Record<Channel, string> = {
  local: "OpenCode Dev",
  dev: "OpenCode Dev",
  beta: "OpenCode Beta",
  prod: "OpenCode",
  special: "OCSpecial",
}

const appIDs: Record<Channel, string> = {
  local: "ai.opencode.desktop.dev",
  dev: "ai.opencode.desktop.dev",
  beta: "ai.opencode.desktop.beta",
  prod: "ai.opencode.desktop",
  special: "ai.opencode.desktop.special",
}

// Unpackaged dev runs keep the dev profile directory (`appID`), but use a separate Windows
// AppUserModelID: Electron writes a Start Menu `Electron.lnk` with the active AUMID on the first
// toast, which would otherwise shadow the installed OpenCode Dev shortcut and route its toast
// clicks to bare `electron.exe`.
const LOCAL_APP_USER_MODEL_ID = "ai.opencode.desktop.local"

export function resolveIdentity(channel: Channel, packaged: boolean) {
  return {
    appName: packaged ? appNames[channel] : "OpenCode Dev",
    appID: packaged ? appIDs[channel] : "ai.opencode.desktop.dev",
    appUserModelID: packaged ? appIDs[channel] : LOCAL_APP_USER_MODEL_ID,
  }
}

export function isCollidingDevShortcut(
  shortcut: { readonly appUserModelId?: string; readonly target: string },
  appUserModelID: string,
  execPath: string,
) {
  if (!shortcut.appUserModelId) return false

  if (shortcut.appUserModelId.toLowerCase() !== appUserModelID.toLowerCase()) return false

  return path.win32.normalize(shortcut.target).toLowerCase() !== path.win32.normalize(execPath).toLowerCase()
}
