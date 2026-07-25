#!/usr/bin/env bash
# Wire-level check that a serve target never inherits another backend's key.
#
# Spins up a local capture server, points three backends at it, logs into
# exactly one, and asserts what reaches the wire for each of the three cases in
# ADR-0001 "Cross-backend key isolation":
#
#   1. keyed backend, not logged in     -> no request at all, told to run login
#   2. keyless-by-design backend        -> request sent, no Authorization header
#   3. logged-in backend                -> request sent with its own key only
#
# Runs entirely under a throwaway HOME, so your real ~/.pirs is never touched.
#
# usage: scripts/auth-isolation-probe.sh [path-to-pirs-binary]

set -euo pipefail

PIRS="${1:-$(dirname "$0")/../target/debug/pirs}"
PIRS="$(cd "$(dirname "$PIRS")" && pwd)/$(basename "$PIRS")"
PORT="${PORT:-8899}"
WORK="$(mktemp -d)"
trap 'kill "${CAP_PID:-}" 2>/dev/null || true; rm -rf "$WORK"' EXIT

AMBIENT="sk-AMBIENT-SESSION-KEY"
OWN="sk-LOGGED-IN-BACKEND-KEY"

cat > "$WORK/capture.py" <<'PY'
import http.server, json, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        auth = self.headers.get("Authorization") or self.headers.get("x-api-key") or "<none>"
        print(f"HIT {self.path} auth={auth}", flush=True)
        body = json.dumps({"error": {"message": "capture server", "type": "invalid_request_error"}})
        self.send_response(401)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body.encode())
    do_GET = do_POST
    def log_message(self, *a): pass
http.server.HTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
PY

python3 "$WORK/capture.py" "$PORT" > "$WORK/capture.log" 2>&1 &
CAP_PID=$!
sleep 1

export HOME="$WORK/home"
mkdir -p "$HOME/.pirs"

cat > "$HOME/.pirs/config.toml" <<EOF
# logged in, with a key of its own
[[backends]]
name = "loggedin"
base_url = "http://127.0.0.1:$PORT/v1"
api_key_env = "LOGGEDIN_API_KEY"

# declares a credential source but is NOT logged in
[[backends]]
name = "victim"
base_url = "http://127.0.0.1:$PORT/v1"
api_key_env = "VICTIM_API_KEY"

# keyless by design (local endpoint): no api_key_env at all
[[backends]]
name = "localllm"
base_url = "http://127.0.0.1:$PORT/v1"

[[models]]
alias = "probe-loggedin"
serve = [{ backend = "loggedin", model = "m" }]

[[models]]
alias = "probe-victim"
serve = [{ backend = "victim", model = "m" }]

[[models]]
alias = "probe-local"
serve = [{ backend = "localllm", model = "m" }]
EOF

printf '{"loggedin":{"kind":"api_key","key":"%s"}}\n' "$OWN" > "$HOME/.pirs/credentials.json"
chmod 600 "$HOME/.pirs/credentials.json"

# An ambient key in the environment is the bait: nothing may borrow it.
export OPENAI_API_KEY="$AMBIENT"

fail=0
check() { # <label> <model> <expected-substring-in-capture-log>
  local label="$1" model="$2" expect="$3"
  : > "$WORK/capture.log"
  local out
  out="$(timeout 60 "$PIRS" --model "$model" -p "say hi" 2>&1 || true)"
  local got
  got="$(tr -d '\000' < "$WORK/capture.log")"
  if grep -qF "$AMBIENT" <<<"$got"; then
    echo "FAIL $label: ambient key reached the wire"
    echo "  $got"
    fail=1
    return
  fi
  if [[ "$expect" == "NO_REQUEST" ]]; then
    if [[ -n "$got" ]]; then
      echo "FAIL $label: expected no request, got: $got"
      fail=1
    elif ! grep -q "run \`pirs login" <<<"$out"; then
      echo "FAIL $label: no request sent, but no login hint either"
      echo "$out" | grep -i error || true
      fail=1
    else
      echo "ok   $label: no request sent, told to run pirs login"
    fi
    return
  fi
  if grep -qF "$expect" <<<"$got"; then
    echo "ok   $label: $(tr -d '\n' <<<"$got")"
  else
    echo "FAIL $label: expected '$expect', got '$got'"
    fail=1
  fi
}

check "logged-out keyed backend " probe-victim   NO_REQUEST
check "keyless-by-design backend" probe-local    "auth=<none>"
check "logged-in backend        " probe-loggedin "auth=Bearer $OWN"

exit "$fail"
