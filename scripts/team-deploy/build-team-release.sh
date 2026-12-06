#!/usr/bin/env bash
# Reproducibly build and verify an AWR Team release bundle (awr-server --features tls + Observer).
set -euo pipefail
umask 022

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"

OUT_DIR=""
SKIP_RUST=0
SKIP_OBSERVER=0
BUNDLE_NODE_MODULES=0
VERIFY_ONLY=""

usage() {
  cat >&2 <<USAGE
Usage:
  $0 [--out <dir>] [--skip-rust] [--skip-observer] [--bundle-node-modules]
  $0 --verify-only <bundle-dir>

Builds a version-pinned AWR Team release bundle containing:
  - bin/awr-server        (cargo build --release --locked -p awr-server --features tls)
  - observer/             (built dist/, server.js, server/, fixtures/, package*.json)
  - deploy/               (docker/Dockerfile.team, team-single-topology.yml, Caddyfile.team,
                           examples/team-mcp-deploy/, scripts/team-deploy/)
  - manifest.json         (source SHA, workspace/observer/schema versions, platform metadata)
  - SHA256SUMS.txt        (verified SHA-256 digest manifest for every bundled file)

Defaults to writing under .local/team-release-<utc-timestamp> (gitignored).
USAGE
  exit 2
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out) OUT_DIR="${2:-}"; shift 2 ;;
    --skip-rust) SKIP_RUST=1; shift ;;
    --skip-observer) SKIP_OBSERVER=1; shift ;;
    --bundle-node-modules) BUNDLE_NODE_MODULES=1; shift ;;
    --verify-only) VERIFY_ONLY="${2:-}"; shift 2 ;;
    -h|--help) usage ;;
    *) echo "unknown arg: $1" >&2; usage ;;
  esac
done

verify_bundle() {
  local dir="$1"
  [[ -d "$dir" ]] || { echo "FAIL: bundle directory not found: $dir" >&2; exit 1; }
  [[ -f "$dir/manifest.json" ]] || { echo "FAIL: missing manifest.json in $dir" >&2; exit 1; }
  [[ -f "$dir/SHA256SUMS.txt" ]] || { echo "FAIL: missing SHA256SUMS.txt in $dir" >&2; exit 1; }

  python3 - "$dir" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

bundle = Path(sys.argv[1]).resolve()
manifest = json.loads((bundle / "manifest.json").read_text(encoding="utf-8"))
if manifest.get("bundle_format") != "awr-team-release-v1":
    raise SystemExit(f"FAIL: unexpected bundle_format: {manifest.get('bundle_format')}")

sums_lines = [
    line.strip()
    for line in (bundle / "SHA256SUMS.txt").read_text(encoding="utf-8").splitlines()
    if line.strip()
]
if not sums_lines:
    raise SystemExit("FAIL: SHA256SUMS.txt is empty")

checked = 0
listed = set()
for line in sums_lines:
    parts = line.split("  ", 1)
    if len(parts) != 2:
        raise SystemExit(f"FAIL: malformed checksum line: {line}")
    expected_digest, rel_path = parts
    if rel_path.startswith("/") or ".." in Path(rel_path).parts:
        raise SystemExit(f"FAIL: unsafe relative path in SHA256SUMS.txt: {rel_path}")
    target = (bundle / rel_path).resolve()
    if not target.is_file() or not target.is_relative_to(bundle):
        raise SystemExit(f"FAIL: missing bundled file: {rel_path}")
    actual_digest = hashlib.sha256(target.read_bytes()).hexdigest()
    if actual_digest != expected_digest:
        raise SystemExit(
            f"FAIL: checksum mismatch for {rel_path}: expected {expected_digest}, got {actual_digest}"
        )
    listed.add(rel_path)
    checked += 1

if "manifest.json" not in listed:
    raise SystemExit("FAIL: manifest.json is missing from SHA256SUMS.txt")

print(
    f"Bundle OK: {checked} files verified "
    f"(workspace={manifest.get('workspace_version')} "
    f"schema={manifest.get('expected_schema_version')} "
    f"sha={str(manifest.get('source_sha', ''))[:12]})"
)
PY
}

if [[ -n "$VERIFY_ONLY" ]]; then
  verify_bundle "$VERIFY_ONLY"
  exit 0
fi

if [[ "$SKIP_RUST" -eq 1 && "$SKIP_OBSERVER" -eq 1 ]]; then
  echo "FAIL: cannot set both --skip-rust and --skip-observer" >&2
  exit 2
fi

if [[ -z "$OUT_DIR" ]]; then
  STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
  OUT_DIR="$ROOT_DIR/.local/team-release-$STAMP"
fi
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

SOURCE_SHA="$(git -C "$ROOT_DIR" rev-parse HEAD)"
GIT_DIRTY="false"
if [[ -n "$(git -C "$ROOT_DIR" status --porcelain)" ]]; then
  GIT_DIRTY="true"
  echo "WARNING: git working tree has uncommitted changes; bundle records git_dirty=true" >&2
fi

WORKSPACE_VERSION="$(python3 - "$ROOT_DIR/Cargo.toml" <<'PY'
import re, sys
from pathlib import Path
text = Path(sys.argv[1]).read_text(encoding="utf-8")
m = re.search(r'(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"', text)
if not m:
    raise SystemExit("failed to extract workspace.package.version from Cargo.toml")
print(m.group(1))
PY
)"

EXPECTED_SCHEMA_VERSION="$(python3 - "$ROOT_DIR/crates/awr-team-pg/src/migrate.rs" <<'PY'
import re, sys
from pathlib import Path
text = Path(sys.argv[1]).read_text(encoding="utf-8")
m = re.search(r'pub const EXPECTED_SCHEMA_VERSION:\s*i32\s*=\s*(\d+);', text)
if not m:
    raise SystemExit("failed to extract EXPECTED_SCHEMA_VERSION from migrate.rs")
print(m.group(1))
PY
)"

OBSERVER_VERSION="$(python3 - "$ROOT_DIR/tools/observer/package.json" <<'PY'
import json, sys
from pathlib import Path
print(json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))["version"])
PY
)"

AWR_SERVER_VERSION=""
AWR_SERVER_INCLUDED="false"
if [[ "$SKIP_RUST" -eq 0 ]]; then
  echo "==> Building awr-server (--release --locked --features tls)"
  (cd "$ROOT_DIR" && cargo build --release --locked -p awr-server --features tls)
  mkdir -p "$OUT_DIR/bin"
  install -m 0755 "$ROOT_DIR/target/release/awr-server" "$OUT_DIR/bin/awr-server"
  AWR_SERVER_VERSION="$("$OUT_DIR/bin/awr-server" --version)"
  AWR_SERVER_INCLUDED="true"
  echo "    Built: $AWR_SERVER_VERSION"
fi

OBSERVER_INCLUDED="false"
NODE_VERSION=""
if [[ "$SKIP_OBSERVER" -eq 0 ]]; then
  command -v node >/dev/null 2>&1 || { echo "FAIL: node >= 24 is required" >&2; exit 1; }
  NODE_VERSION="$(node -p 'process.versions.node')"
  NODE_MAJOR="${NODE_VERSION%%.*}"
  if [[ "$NODE_MAJOR" -lt 24 ]]; then
    echo "FAIL: Observer requires Node.js >= 24 (found v$NODE_VERSION)" >&2
    exit 1
  fi

  echo "==> Building and verifying Observer (Node v$NODE_VERSION)"
  (
    cd "$ROOT_DIR/tools/observer"
    npm ci
    npm run build
    node --test test/server.test.js test/server-topology.test.js
  )

  rm -rf "$OUT_DIR/observer"
  mkdir -p "$OUT_DIR/observer"
  cp "$ROOT_DIR/tools/observer/package.json" "$OUT_DIR/observer/package.json"
  cp "$ROOT_DIR/tools/observer/package-lock.json" "$OUT_DIR/observer/package-lock.json"
  cp "$ROOT_DIR/tools/observer/server.js" "$OUT_DIR/observer/server.js"
  cp -R "$ROOT_DIR/tools/observer/dist" "$OUT_DIR/observer/dist"
  cp -R "$ROOT_DIR/tools/observer/server" "$OUT_DIR/observer/server"
  cp -R "$ROOT_DIR/tools/observer/fixtures" "$OUT_DIR/observer/fixtures"

  if [[ "$BUNDLE_NODE_MODULES" -eq 1 ]]; then
    echo "==> Installing production node_modules into bundle"
    (cd "$OUT_DIR/observer" && npm ci --omit=dev --ignore-scripts)
  fi
  OBSERVER_INCLUDED="true"
fi

echo "==> Staging deploy templates and operator scripts"
rm -rf "$OUT_DIR/deploy"
mkdir -p "$OUT_DIR/deploy/docker" "$OUT_DIR/deploy/examples" "$OUT_DIR/deploy/scripts"
cp "$ROOT_DIR/docker/Dockerfile.team" "$OUT_DIR/deploy/docker/Dockerfile.team"
cp "$ROOT_DIR/docker/team-single-topology.yml" "$OUT_DIR/deploy/docker/team-single-topology.yml"
cp "$ROOT_DIR/docker/Caddyfile.team" "$OUT_DIR/deploy/docker/Caddyfile.team"
cp -R "$ROOT_DIR/examples/team-mcp-deploy" "$OUT_DIR/deploy/examples/team-mcp-deploy"
cp -R "$ROOT_DIR/scripts/team-deploy" "$OUT_DIR/deploy/scripts/team-deploy"

echo "==> Writing manifest.json"
python3 - "$OUT_DIR/manifest.json" \
  "$SOURCE_SHA" \
  "$GIT_DIRTY" \
  "$WORKSPACE_VERSION" \
  "$EXPECTED_SCHEMA_VERSION" \
  "$OBSERVER_VERSION" \
  "$AWR_SERVER_INCLUDED" \
  "$AWR_SERVER_VERSION" \
  "$OBSERVER_INCLUDED" \
  "$NODE_VERSION" \
  "$BUNDLE_NODE_MODULES" <<'PY'
import datetime
import json
import platform
import sys
from pathlib import Path

(
    out_path,
    source_sha,
    git_dirty,
    workspace_version,
    expected_schema_version,
    observer_version,
    awr_server_included,
    awr_server_version,
    observer_included,
    node_version,
    bundle_node_modules,
) = sys.argv[1:]

manifest = {
    "bundle_format": "awr-team-release-v1",
    "built_at_utc": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "source_sha": source_sha,
    "git_dirty": git_dirty == "true",
    "workspace_version": workspace_version,
    "observer_version": observer_version,
    "expected_schema_version": int(expected_schema_version),
    "platform": {
        "os": platform.system().lower(),
        "arch": platform.machine().lower(),
    },
    "components": {
        "awr_server": {
            "included": awr_server_included == "true",
            "path": "bin/awr-server" if awr_server_included == "true" else None,
            "version": awr_server_version or None,
            "cargo_features": ["tls"] if awr_server_included == "true" else [],
        },
        "observer": {
            "included": observer_included == "true",
            "path": "observer" if observer_included == "true" else None,
            "node_version": node_version or None,
            "node_modules_bundled": bundle_node_modules == "1",
        },
    },
}
Path(out_path).write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
PY

echo "==> Generating and verifying SHA256SUMS.txt"
python3 - "$OUT_DIR" <<'PY'
import hashlib
import sys
from pathlib import Path

bundle = Path(sys.argv[1]).resolve()
files = sorted(
    p.relative_to(bundle).as_posix()
    for p in bundle.rglob("*")
    if p.is_file() and p.name != "SHA256SUMS.txt"
)
lines = []
for rel in files:
    digest = hashlib.sha256((bundle / rel).read_bytes()).hexdigest()
    lines.append(f"{digest}  {rel}")
(bundle / "SHA256SUMS.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")
PY

verify_bundle "$OUT_DIR"
echo "Release bundle ready at: $OUT_DIR"
