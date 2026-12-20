#!/usr/bin/env bash
# Cargo runner on Apple Silicon: signs every executable it runs with the debug
# Developer ID before running it, then runs it unchanged. Ported from
# codex-router's scripts/cargo_debug_signing_runner.sh; only the stable debug
# identifiers below and this usage text differ.
#
# Keychain approvals and macOS security checks belong to a code identity.
# Linker-signed builds are identified by their hash, so each rebuild is a new
# identity. A Developer ID signature with a fixed identifier keeps one identity
# across rebuilds. The ".debug" identifiers keep debug builds a different
# identity from any released build.
#
# Test binaries, examples and helper executables are signed too. macOS
# verifies each new ad-hoc-signed executable it launches, and nextest launches
# every test binary (to list it, then once per test), so unsigned test builds
# trigger repeated XProtect/syspolicyd verification. They get a per-binary
# "dev.shravansunder.test.<name>" identifier.
#
# Usage: as the cargo runner, `<executable> [arguments...]`; or
# `--sign-only <executable>...` to sign builds another process starts directly,
# such as the agentstudio-gateway and agentstudio-daemon binaries that
# verification drivers under scripts/verification/ launch.
#
# Tests also launch bin targets directly (env!("CARGO_BIN_EXE_<name>"), often
# from a copy), bypassing the runner. So before running any executable the
# runner also signs every executable at the top of its profile directory
# (target/<profile>/), the files CARGO_BIN_EXE_* names. A copy keeps the
# signature.
#
# On a developer Mac the runner fails closed: an executable it cannot sign is
# never run, because every unsigned launch makes macOS verify it again and
# raises security prompts. In GitHub Actions (no prompts, maybe no
# certificate) it warns and runs the build linker-signed.
set -euo pipefail

if [[ "$(uname -s)" != Darwin ]]; then
  if [[ "${1:-}" == --sign-only ]]; then
    exit 0
  fi
  exec "$@"
fi

certificate_kind="Developer ID Application"
if [[ -n "${APPLE_DEV_IDENTITY:-}" ]]; then
  if [[ "${APPLE_DEV_IDENTITY_ALLOW_UNVERIFIED_OID:-}" != 1 ]]; then
    echo "Apple Development requires APPLE_DEV_IDENTITY_ALLOW_UNVERIFIED_OID=1 until MC-1a. local-peer-auth requires Developer ID OID 1.2.840.113635.100.6.1.13." >&2
    exit 1
  fi
  certificate_kind="Apple Development"
fi
signing_options=runtime
if [[ "${CARGO_DEBUG_SIGNING_HARD_KILL:-}" == 1 ]]; then
  signing_options=runtime,hard,kill
fi
readonly CACHE_VERSION="debug-v3:${certificate_kind}:${signing_options}"
readonly DEVELOPER_ID_TEAM="974QD84WVC"

debug_identifier_for() {
  case "$(basename "$1")" in
    agentstudio-gateway | agentstudio-daemon | agstui-ui)
      echo "dev.shravansunder.$(basename "$1").debug"
      ;;
    *)
      # Cargo test and example artifacts end in "-<16 hex digits>"; keep the
      # stable name. Bin targets have no hash and may contain "-".
      local name
      name="$(basename "$1")"
      if [[ "${name}" =~ ^(.+)-[0-9a-f]{16}$ ]]; then
        name="${BASH_REMATCH[1]}"
      fi
      echo "dev.shravansunder.test.${name}"
      ;;
  esac
}

warn_unsigned() {
  if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
    echo "cargo debug runner: $(basename "$1") stays linker-signed ($2)" >&2
    return 0
  fi
  echo "cargo debug runner: refusing to run unsigned $(basename "$1"): $2. Fix signing (login keychain unlocked, Developer ID for team ${DEVELOPER_ID_TEAM}); never run it unsigned." >&2
  exit 1
}

# The debug identity is the identifier signed by the team's Developer ID. An ad-hoc or other
# team's signature can carry the same identifier, so the identifier alone proves nothing.
has_debug_identity() {
  local signature
  signature="$(codesign -dvvv "$1" 2>&1)" || return 1
  if [[ "$signing_options" == runtime ]]; then
    grep -Eq 'flags=0x[0-9a-f]+\(runtime\)' <<<"$signature" || return 1
  else
    grep -Eq 'flags=0x[0-9a-f]+\(hard,kill,runtime\)' <<<"$signature" || return 1
  fi
  grep -q "^Authority=${certificate_kind}:" <<<"$signature" &&
    grep -Fxq "Identifier=$2" <<<"${signature}" &&
    grep -qx "TeamIdentifier=${DEVELOPER_ID_TEAM}" <<<"${signature}" &&
    ! grep -qx "Signature=adhoc" <<<"${signature}" &&
    codesign --verify --strict "$1" 2>/dev/null
}

sign_with_debug_identity() {
  local executable="$1"
  local debug_identifier="$2"
  local signing_identity signing_output

  if has_debug_identity "${executable}" "${debug_identifier}"; then
    return 0
  fi

  # Drain the listing under pipefail; selecting an identity must not break
  # later security writes or hide a failure after the first match.
  signing_identity="$(
    security find-identity -v -p codesigning |
      awk -v kind="$certificate_kind:" -v team="(${DEVELOPER_ID_TEAM})\"" '!selected && index($0, kind) && index($0, team) { print $2; selected = 1 }'
  )"
  if [[ -z "${signing_identity}" ]]; then
    warn_unsigned "${executable}" "no Developer ID identity for team ${DEVELOPER_ID_TEAM}"
    return 0
  fi

  # nextest launches one binary several times at once (to list it, then per
  # test). Re-signing the file in place while another launch is executing it
  # invalidates that process's code signature and macOS kills it (SIGKILL,
  # no output). Sign a private copy instead and rename it over the original:
  # the rename is atomic, a process already running keeps the old file, and
  # concurrent signers each install a complete signed file.
  # Any failure (no space for the copy, codesign, the rename) removes the copy
  # and leaves the original in place, which then runs linker-signed.
  local signed_copy
  if ! signed_copy="$(mktemp "${executable}.signing.XXXXXX" 2>&1)"; then
    warn_unsigned "${executable}" "could not create a private copy: ${signed_copy}"
    return 0
  fi
  if ! signing_output="$(cp -p "${executable}" "${signed_copy}" 2>&1)"; then
    rm -f "${signed_copy}"
    warn_unsigned "${executable}" "could not copy for signing: ${signing_output}"
    return 0
  fi
  # Debug builds skip Apple's timestamp server so signing works offline.
  if ! signing_output="$(codesign --force --sign "${signing_identity}" --identifier "${debug_identifier}" --options "$signing_options" --timestamp=none "${signed_copy}" 2>&1)"; then
    rm -f "${signed_copy}"
    warn_unsigned "${executable}" "codesign failed: ${signing_output}"
    return 0
  fi
  if ! signing_output="$(mv -f "${signed_copy}" "${executable}" 2>&1)"; then
    rm -f "${signed_copy}"
    warn_unsigned "${executable}" "could not install the signed copy: ${signing_output}"
  fi
}

# Bin targets sit directly in the profile directory; test binaries in its
# deps/ subdirectory and examples in examples/.
profile_directory_for() {
  local directory
  directory="$(cd "$(dirname "$1")" && pwd)"
  case "$(basename "${directory}")" in
    deps | examples) dirname "${directory}" ;;
    *) echo "${directory}" ;;
  esac
}

# A file's identity for the verified list: its inode and inode-change time,
# to the nanosecond (an in-place overwrite keeps the inode).
# Cargo can install an older unsigned build with its original modification
# time (copies keep it), but any new file at the path gets a new inode and a
# new change time, which userland can't set back.
file_identity() {
  if stat --version > /dev/null 2>&1; then
    stat -L -c '%i:%z' "$1"
  else
    stat -L -f '%i:%Fc' "$1"
  fi
}

# Sign every executable at the top of the profile directory, so a test that
# launches CARGO_BIN_EXE_<name> directly, or a copy of it, starts a signed
# build. A list of files already verified (path, inode, change time) keeps
# repeated launches (nextest runs each test binary many times) to a stat per
# file; any file not on the list as it is now is checked and signed.
sign_profile_bins() {
  local profile_directory="$1"
  # Optional: the executable about to run, checked against the same list.
  local requested="${2:-}"
  local verified="${profile_directory}/.debug-signing-verified"
  local candidate identity
  # Globals, so the EXIT trap can still see them after a refusal exits. The
  # trap is installed before either file exists, so no failure path leaks one.
  sweep_listing=""
  sweep_verified=""
  trap 'rm -f ${sweep_listing:+"$sweep_listing"} ${sweep_verified:+"$sweep_verified"}' EXIT
  if ! sweep_listing="$(mktemp "${verified}.listing.XXXXXX" 2>&1)"; then
    sweep_listing=""
    warn_unsigned "${profile_directory}" "could not create sweep files"
    return 0
  fi
  if ! sweep_verified="$(mktemp "${verified}.next.XXXXXX" 2>&1)"; then
    sweep_verified=""
    warn_unsigned "${profile_directory}" "could not create sweep files"
    return 0
  fi
  # Enumerate into a file so a failed or partial scan is a refusal, not a
  # silently shorter list.
  if ! find "${profile_directory}" -maxdepth 1 -type f -perm -u+x ! -name '*.dylib' ! -name '*.signing.*' -print0 > "${sweep_listing}"; then
    warn_unsigned "${profile_directory}" "could not list its executables"
    return 0
  fi
  # The executable about to run is always checked, whatever its name or kind:
  # the scan above skips symlinks and some names, and a duplicate check of a
  # listed file costs only a line in the verified list.
  if [[ -n "${requested}" ]]; then
    printf '%s\0' "${requested}" >> "${sweep_listing}"
  fi
  local cache_current=false
  if [[ -f "${verified}" ]] && [[ "$(head -n 1 "${verified}")" == "${CACHE_VERSION}" ]]; then
    cache_current=true
  fi
  echo "${CACHE_VERSION}" > "${sweep_verified}"
  while IFS= read -r -d '' candidate; do
    identity="$(file_identity "${candidate}")"
    if [[ "${cache_current}" == true ]] && grep -Fqx -- "${identity} ${candidate}" "${verified}"; then
      echo "${identity} ${candidate}" >> "${sweep_verified}"
      continue
    fi
    sign_with_debug_identity "${candidate}" "$(debug_identifier_for "${candidate}")"
    if has_debug_identity "${candidate}" "$(debug_identifier_for "${candidate}")"; then
      echo "$(file_identity "${candidate}") ${candidate}" >> "${sweep_verified}"
    else
      warn_unsigned "${candidate}" "missing hardened debug signature"
    fi
  done < "${sweep_listing}"
  mv -f "${sweep_verified}" "${verified}"
  rm -f "${sweep_listing}"
  trap - EXIT
}

if [[ "${1:-}" == "--sign-only" ]]; then
  shift
  for executable in "$@"; do
    sign_with_debug_identity "${executable}" "$(debug_identifier_for "${executable}")"
    has_debug_identity "${executable}" "$(debug_identifier_for "${executable}")" || warn_unsigned "${executable}" "missing hardened debug signature"
  done
  exit 0
fi

executable="$1"
shift
# The sweep also checks (and signs) the executable itself, so an unchanged
# build costs a stat, not a full signature verification, on every launch.
sign_profile_bins "$(profile_directory_for "${executable}")" "$(cd "$(dirname "${executable}")" && pwd)/$(basename "${executable}")"
exec "${executable}" "$@"
