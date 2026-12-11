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
 * download base at runtime, which is how the tests point it at a loopback server;
 * the stub accepts only an https base or a loopback http one, mirroring
 * `ForkRelease.url`, so the override cannot silently downgrade the download to a
 * plaintext origin whose checksum sidecar it would then have to trust. When the
 * caller supplies the tarball's SHA-256, the digest is baked in and verified
 * independently of the sidecar the download base serves.
 */
export function bridgeStub(version: string, baseUrl?: string, tarballDigest?: string) {
  const parsed = ForkRelease.version(version)
  if (!parsed) throw new Error(`Not a fork release version: ${version}`)
  const base = (baseUrl ?? `https://github.com/${ForkRelease.repository}/releases/download/${parsed}`).replace(
    /\/+$/,
    "",
  )
  if (!ForkRelease.url(base)) throw new Error(`Not a usable bridge download base: ${base}`)
  if (tarballDigest !== undefined && !/^[a-fA-F0-9]{64}$/.test(tarballDigest))
    throw new Error(`Not a SHA-256 digest: ${tarballDigest}`)
  const tarball = ForkRelease.asset("linux", "x64")
  if (!tarball) throw new Error("The bridge stub is generated for Linux x64 only")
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
EXPECTED_SHA256=${quote(tarballDigest?.toLowerCase() ?? "")}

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

WORK=$(mktemp -d "$DIRECTORY/.opencode.bridge-work.XXXXXX") || fail "could not create a workspace beside this stub"
REPLACEMENT=""
trap 'rm -rf "$WORK"; if [ -n "$REPLACEMENT" ]; then rm -f "$REPLACEMENT"; fi' EXIT
trap 'exit 1' INT TERM

BASE_URL=\${OPENCODE_BRIDGE_BASE:-$BASE}
while [ "$BASE_URL" != "\${BASE_URL%/}" ]; do BASE_URL=\${BASE_URL%/}; done
case $BASE_URL in
  *://*@*) fail "the bridge download base must not carry credentials" ;;
esac
case $BASE_URL in
  https://*|http://127.0.0.1:*|http://127.0.0.1/*|http://localhost:*|http://localhost/*|http://[::1]:*|http://[::1]/*) ;;
  *) fail "the bridge download base must be an https URL or a loopback http URL" ;;
esac

download() {
  case $BASE_URL in
    https://*) curl -fsSL --proto-redir '=https' --max-redirs 5 --max-filesize 268435456 --max-time 300 --connect-timeout 10 -o "$2" -- "$1" ;;
    *) curl -fsSL --max-redirs 5 --max-filesize 268435456 --max-time 300 --connect-timeout 10 -o "$2" -- "$1" ;;
  esac
}

download "$BASE_URL/$ASSET" "$WORK/$ASSET" || fail "download of $ASSET for $VERSION failed; this stub stays in place and the next start retries"
if [ -z "$EXPECTED_SHA256" ]; then
  download "$BASE_URL/$CHECKSUM_ASSET" "$WORK/$CHECKSUM_ASSET" || fail "download of $CHECKSUM_ASSET for $VERSION failed; this stub stays in place and the next start retries"
  EXPECTED=$(cut -d ' ' -f 1 "$WORK/$CHECKSUM_ASSET" | tr '[:upper:]' '[:lower:]')
else
  EXPECTED=$EXPECTED_SHA256
fi
ACTUAL=$(sha256sum "$WORK/$ASSET" | cut -d ' ' -f 1)
[ -n "$EXPECTED" ] && [ "$EXPECTED" = "$ACTUAL" ] || fail "checksum mismatch for $ASSET; this stub stays in place and the next start retries"

mkdir "$WORK/extract" || fail "could not create the extraction directory"
tar xzf "$WORK/$ASSET" -C "$WORK/extract" "$MEMBER" || fail "extracting $ASSET for $VERSION failed; this stub stays in place and the next start retries"
EXTRACTED="$WORK/extract/$MEMBER"
[ -f "$EXTRACTED" ] && [ ! -L "$EXTRACTED" ] || fail "$ASSET does not carry $MEMBER as a regular file; this stub stays in place and the next start retries"
chmod 755 "$EXTRACTED" || fail "could not make the extracted binary executable"

REPORTED=$("$EXTRACTED" --version 2>/dev/null) || fail "the downloaded binary for $VERSION failed its version probe; this stub stays in place and the next start retries"
[ "$REPORTED" = "$VERSION" ] || fail "the downloaded binary reported $REPORTED instead of $VERSION; this stub stays in place and the next start retries"

REPLACEMENT=$(mktemp "$DIRECTORY/.opencode.bridge.XXXXXX") || fail "could not create the staging file beside this stub"
cp "$EXTRACTED" "$REPLACEMENT" || fail "could not stage the real binary beside this stub"
chmod 755 "$REPLACEMENT" || fail "could not make the staged binary executable"
mv -f "$REPLACEMENT" "$SELF" || fail "could not replace this stub with the real binary"
REPLACEMENT=""
rm -rf "$WORK"
exec "$SELF" "$@"
`
}
