#!/usr/bin/env bash
# Cargo's runner on macOS (see .cargo/config.toml). Before running the xorp
# app binary it signs it with a stable self-signed identity, so the macOS
# Keychain recognises every rebuild as the same app: "Always Allow" on the
# token prompt then sticks. Other binaries (tests) run unchanged.
#
# One-time setup, in Keychain Access:
#   Keychain Access > Certificate Assistant > Create a Certificate…
#   Name: Xorp Dev   Identity Type: Self-Signed Root
#   Certificate Type: Code Signing   (keep it in the login keychain)
# Then `cargo run -p xorp`, and answer the next token prompt with
# "Always Allow". Another name works too: set XORP_SIGN_IDENTITY.
#
# Without the certificate the app runs unsigned, as before.
set -euo pipefail

identity="${XORP_SIGN_IDENTITY:-Xorp Dev}"
bin="$1"

if [[ "$(basename "$bin")" == "xorp" ]]; then
    # Not `-v`: a self-signed root isn't "valid" (trusted), yet signs fine.
    if security find-identity -p codesigning 2>/dev/null | grep -qF "\"$identity\""; then
        codesign --force --sign "$identity" --identifier dev.xorp.app "$bin" 2>/dev/null \
            || echo "xorp: signing with \"$identity\" failed; running unsigned." >&2
    else
        echo "xorp: no \"$identity\" code-signing certificate, so running unsigned and the" \
            "Keychain will ask again after each rebuild. Setup: see scripts/dev-run.sh." >&2
    fi
fi

exec "$@"
