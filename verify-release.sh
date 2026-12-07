#!/usr/bin/env bash
# Verify the recorded 0.2.0 artifact before handing its numbers to the website.
set -euo pipefail
cd "$(dirname "$0")"

exe="target/release/crafthost.exe"
record="RELEASE-0.2.0.txt"
test -f "$exe" || { echo "missing $exe; run: cargo build --release" >&2; exit 1; }
test -f "$record" || { echo "missing $record" >&2; exit 1; }

expected_version=$(sed -n 's/^Version:[[:space:]]*//p' "$record" | head -n 1)
expected_size=$(sed -n '/^Size in bytes:/{n;s/[^0-9]//g;p;q}' "$record")
expected_hash=$(sed -n '/^SHA-256:/{n;s/[[:space:]]//g;p;q}' "$record")
actual_size=$(stat -c '%s' "$exe")
actual_hash=$(sha256sum "$exe" | cut -d' ' -f1)
actual_version=$("$exe" --version)

test "$actual_version" = "Crafthost $expected_version" || {
    echo "version mismatch: record=$expected_version binary=$actual_version" >&2
    exit 1
}
test "$actual_size" = "$expected_size" || {
    echo "size mismatch: record=$expected_size binary=$actual_size" >&2
    exit 1
}
test "$actual_hash" = "$expected_hash" || {
    echo "SHA-256 mismatch: record=$expected_hash binary=$actual_hash" >&2
    exit 1
}

echo "verified $actual_version"
echo "  path:     $exe"
echo "  bytes:    $actual_size"
echo "  sha256:   $actual_hash"
