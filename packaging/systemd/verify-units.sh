#!/usr/bin/env bash
# Verify the systemd unit templates without requiring systemd as PID 1.
#
# systemd-analyze verify works offline, but it reports missing ExecStart
# binaries as errors and does not fail when a User= or Group= account does not
# exist. This wrapper filters only the expected missing-binary lines for the
# template install paths, checks the account targets itself, and fails on any
# other warning or error (for example an unknown directive or a bad section).
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

units=(
  packaging/systemd/crafthost-panel.service
  packaging/systemd/crafthost-node.service
)

if ! command -v systemd-analyze >/dev/null 2>&1; then
  echo "systemd-analyze is not installed. Install the systemd package first." >&2
  exit 1
fi

for unit in "${units[@]}"; do
  while IFS= read -r directive; do
    key=${directive%%=*}
    value=${directive#*=}
    value="${value#"${value%%[![:space:]]*}"}"
    value="${value%"${value##*[![:space:]]}"}"
    if [ -z "$value" ]; then
      echo "$unit: $key= is empty." >&2
      exit 1
    fi
    case "$key" in
      User)
        if ! getent passwd "$value" >/dev/null 2>&1; then
          echo "$unit: User=$value does not exist on this host." >&2
          exit 1
        fi
        ;;
      Group)
        if ! getent group "$value" >/dev/null 2>&1; then
          echo "$unit: Group=$value does not exist on this host." >&2
          exit 1
        fi
        ;;
    esac
  done < <(grep -E '^(User|Group)=' "$unit" || true)
done

panel_missing='(^|.*/)crafthost-panel\.service: Command /usr/local/bin/crafthost-panel is not executable: No such file or directory$'
node_missing='(^|.*/)crafthost-node\.service: Command /usr/local/bin/crafthost is not executable: No such file or directory$'
# Dependencies such as network-online.target pull in units shipped by the host
# OS. Their diagnostics are outside this repository and must not hide problems
# in our own templates.
host_unit='^(/usr/lib/systemd/system/|/lib/systemd/system/)[^:]+\.(service|socket|target|slice|timer|mount|path|scope|device|swap|automount):'

set +e
output=$(systemd-analyze verify "${units[@]}" 2>&1)
status=$?
set -e

unexpected=""
filtered_lines=""
host_lines=""
filtered=0
ignored_host=0
while IFS= read -r line; do
  [ -z "$line" ] && continue
  if [[ "$line" =~ $panel_missing ]] || [[ "$line" =~ $node_missing ]]; then
    filtered=$((filtered + 1))
    filtered_lines+="${line}"$'\n'
    continue
  fi
  if [[ "$line" =~ $host_unit ]]; then
    ignored_host=$((ignored_host + 1))
    host_lines+="${line}"$'\n'
    continue
  fi
  unexpected+="${line}"$'\n'
done <<<"$output"

if [ -n "$unexpected" ]; then
  echo "systemd-analyze verify reported unexpected output:" >&2
  printf '%s' "$unexpected" >&2
  if [ "$filtered" -gt 0 ]; then
    echo "Filtered $filtered expected missing-binary warning(s)." >&2
  fi
  if [ "$ignored_host" -gt 0 ]; then
    echo "Ignored $ignored_host diagnostic(s) from host system units." >&2
  fi
  exit 1
fi

if [ "$status" -ne 0 ] && [ "$filtered" -eq 0 ]; then
  echo "systemd-analyze verify failed with exit code $status." >&2
  [ -n "$output" ] && printf '%s\n' "$output" >&2
  exit 1
fi

if [ "$filtered" -gt 0 ]; then
  echo "Filtered $filtered expected missing-binary warning(s):"
  printf '%s' "$filtered_lines"
fi
if [ "$ignored_host" -gt 0 ]; then
  echo "Ignored $ignored_host diagnostic(s) from host system units:"
  printf '%s' "$host_lines"
fi
echo "systemd unit templates verified."
