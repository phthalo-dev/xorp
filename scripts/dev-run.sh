#!/usr/bin/env bash
# Cargo's runner on macOS (see .cargo/config.toml). Before running the xorp
# app binary it signs it, so the macOS Keychain can keep trusting rebuilds
# with the server tokens. Other binaries (tests) run unchanged.
#
# Which certificate:
#   1. XORP_SIGN_IDENTITY, if set (a name or a SHA-1 from
#      `security find-identity -p codesigning`).
#   2. Otherwise an Apple Development certificate. It carries a Team ID, and
#      the Keychain trusts by Team ID, so "Always Allow" on the token prompt
#      sticks across rebuilds. It's free: Xcode > Settings > Accounts, add
#      your Apple ID, then Manage Certificates > + > Apple Development.
#   3. Otherwise "Xorp Dev", a self-signed code-signing certificate. With no
#      Team ID the Keychain trusts each build by its hash, so it asks again
#      after every rebuild.
#   4. Otherwise the app runs unsigned, and the Keychain asks after every
#      rebuild.
set -euo pipefail

bin="$1"

# The SHA-1 of the first code-signing identity whose name starts with $1.
# Not `-v`: a self-signed root isn't "valid" (trusted), yet signs fine.
identity_hash() {
    security find-identity -p codesigning 2>/dev/null \
        | awk -v want="\"$1" 'index($0, want) { print $2; exit }'
}

if [[ "$(basename "$bin")" == "xorp" ]]; then
    if [[ -n "${XORP_SIGN_IDENTITY:-}" ]]; then
        identity="$XORP_SIGN_IDENTITY"
        name="$XORP_SIGN_IDENTITY"
    elif identity="$(identity_hash "Apple Development:")" && [[ -n "$identity" ]]; then
        name="Apple Development"
    elif identity="$(identity_hash "Xorp Dev\"")" && [[ -n "$identity" ]]; then
        name="Xorp Dev"
        echo "xorp: signing with \"Xorp Dev\", which has no Team ID, so the Keychain" \
            "will ask again after each rebuild. An Apple Development certificate" \
            "fixes that: see scripts/dev-run.sh." >&2
    else
        identity=""
    fi
    if [[ -n "$identity" ]]; then
        codesign --force --sign "$identity" --identifier dev.xorp.app "$bin" 2>/dev/null \
            || echo "xorp: signing with \"$name\" failed; running unsigned." >&2
    else
        echo "xorp: no code-signing certificate, so running unsigned and the Keychain" \
            "will ask again after each rebuild. Setup: see scripts/dev-run.sh." >&2
    fi
fi

exec "$@"
