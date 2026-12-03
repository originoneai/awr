#!/bin/sh
# Launch AWR 3D-Live standalone server.
#   ./start.sh                                # Auto-discover local AWR projects
#   ./start.sh /path/to/project               # Point catalog discovery at a specific project
#   ./start.sh --port 4195 --config ./my.json # Custom port and region config
set -e
DIR=$(cd "$(dirname "$0")" && pwd)
exec node "$DIR/server.mjs" "$@"
