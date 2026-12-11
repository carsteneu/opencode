import { ForkRelease } from "@opencode/util/installation/fork-release"

/**
 * The bridge stub published under the legacy raw asset name (`opencode-linux-x64`).
 *
 * An updater older than `2.4.5-patched.2` knows only that raw name and refuses the
 * compressed pair, and the real binary is past its 256 MiB download cap, so it cannot
 * be unstuck by re-publishing the raw binary. The stub is a few kilobytes instead: it
 * answers the updater's `--version` probe with the bare target version (the frozen 1.x
 * installer compares that output verbatim), and on its next real launch it downloads
 * the same release's tar.gz pair, verifies the checksum, replaces itself with the
 * extracted binary and execs it. Any failure before the replacement leaves the stub in
 * place, so the next launch retries. Updaters that know the tar.gz pair ignore the stub
 * and install the archive directly.
 *
 * Asset names come from `ForkRelease`, never from literals here, so the stub cannot
 * drift from the release contract. `OPENCODE_BRIDGE_BASE` overrides the baked-in
 * download base at runtime, which is how the tests point it at a loopback server.
 */
export function bridgeStub(version: string, baseUrl?: string) {
  const parsed = ForkRelease.version(version)
  if (!parsed) throw new Error(`Not a fork release version: ${version}`)
  const base = (baseUrl ?? `https://github.com/${ForkRelease.repository}/releases/download/${parsed}`).replace(
    /\/+$/,
    "",
  )
  if (/[\r\n]/.test(base)) throw new Error(`Not a usable bridge download base: ${base}`)
  const tarball = ForkRelease.asset()!
  const quote = (value: string) => `'${value.replace(/'/g, `'\\''`)}'`
  return `#!/bin/sh
# OpenCode ${parsed} bridge stub, published under the legacy raw asset name.
# Updaters older than 2.4.5-patched.2 know only that name and cannot unpack the
# tar.gz pair every current release ships, and the real binary is past their
# download cap. This stub answers their --version probe with the bare version
# above; on the next real launch it downloads this release's tar.gz and its
# checksum from the baked-in base (OPENCODE_BRIDGE_BASE overrides it), verifies
# both, replaces this file with the extracted binary and execs it. Updaters
# that know the tar.gz pair ignore this stub and install the archive directly.
# A failed download or verification leaves this stub in place untouched, so the
# next launch retries.
VERSION=${quote(parsed)}
BASE=${quote(base)}
ASSET=${quote(tarball)}
CHECKSUM_ASSET=${quote(ForkRelease.checksumAsset(tarball))}
MEMBER=${quote(ForkRelease.archiveMember(tarball))}

case "\${1:-}" in
  --version|-v|version)
    printf '%s\\n' "$VERSION"
    exit 0
    ;;
esac

fail() {
  printf 'opencode bridge: %s\\n' "$1" >&2
  exit 1
}

command -v curl >/dev/null 2>&1 || fail "curl is required to download the real binary for $VERSION"
command -v sha256sum >/dev/null 2>&1 || fail "sha256sum is required to verify the real binary for $VERSION"
command -v tar >/dev/null 2>&1 || fail "tar is required to unpack the real binary for $VERSION"

SELF=$0
case $SELF in
  */*) ;;
  *) SELF=$(command -v "$SELF" 2>/dev/null || printf '%s' "$SELF") ;;
esac
if RESOLVED=$(readlink -f "$SELF" 2>/dev/null); then SELF=$RESOLVED; fi
case $SELF in
  /*) ;;
  *) SELF=$(pwd)/$SELF ;;
esac
DIRECTORY=$(dirname -- "$SELF")

WORK=$(mktemp -d) || fail "could not create a temporary directory"
REPLACEMENT=""
trap 'rm -rf "$WORK"; if [ -n "$REPLACEMENT" ]; then rm -f "$REPLACEMENT"; fi' EXIT
trap 'exit 1' INT TERM

BASE_URL=\${OPENCODE_BRIDGE_BASE:-$BASE}
while [ "$BASE_URL" != "\${BASE_URL%/}" ]; do BASE_URL=\${BASE_URL%/}; done

curl -fsSL -o "$WORK/$ASSET" "$BASE_URL/$ASSET" || fail "download of $ASSET for $VERSION failed; this stub stays in place and the next start retries"
curl -fsSL -o "$WORK/$CHECKSUM_ASSET" "$BASE_URL/$CHECKSUM_ASSET" || fail "download of $CHECKSUM_ASSET for $VERSION failed; this stub stays in place and the next start retries"

EXPECTED=$(cut -d ' ' -f 1 "$WORK/$CHECKSUM_ASSET" | tr '[:upper:]' '[:lower:]')
ACTUAL=$(sha256sum "$WORK/$ASSET" | cut -d ' ' -f 1)
[ -n "$EXPECTED" ] && [ "$EXPECTED" = "$ACTUAL" ] || fail "checksum mismatch for $ASSET; this stub stays in place and the next start retries"

mkdir "$WORK/extract" || fail "could not create the extraction directory"
tar xzf "$WORK/$ASSET" -C "$WORK/extract" || fail "extracting $ASSET for $VERSION failed; this stub stays in place and the next start retries"
EXTRACTED="$WORK/extract/$MEMBER"
[ -f "$EXTRACTED" ] || fail "$ASSET does not carry $MEMBER; this stub stays in place and the next start retries"
chmod 755 "$EXTRACTED" || fail "could not make the extracted binary executable"

REPORTED=$("$EXTRACTED" --version 2>/dev/null) || fail "the downloaded binary for $VERSION failed its version probe; this stub stays in place and the next start retries"
[ "$REPORTED" = "$VERSION" ] || fail "the downloaded binary reported $REPORTED instead of $VERSION; this stub stays in place and the next start retries"

REPLACEMENT="$DIRECTORY/.opencode.bridge.$$"
rm -f "$REPLACEMENT"
cp "$EXTRACTED" "$REPLACEMENT" || fail "could not stage the real binary beside this stub"
chmod 755 "$REPLACEMENT" || fail "could not make the staged binary executable"
mv -f "$REPLACEMENT" "$SELF" || fail "could not replace this stub with the real binary"
REPLACEMENT=""
rm -rf "$WORK"
exec "$SELF" "$@"
`
}
