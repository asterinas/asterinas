#!/bin/bash
# SPDX-License-Identifier: MPL-2.0
# Materialize the patched dependency from a local Git object database.
set -euo pipefail
repo=${1:?Usage: prepare-smoltcp.sh PATH_TO_SMOLTCP_REPO}
rev=56ab83798451a91dad5faa3314e5dc592c675d94
cd "$(dirname "$0")/.."
mkdir -p vendor
test ! -e vendor/smoltcp || { echo "vendor/smoltcp already exists" >&2; exit 1; }
tmp=$(mktemp -d vendor/smoltcp.XXXXXX)
trap 'rm -rf "$tmp"' EXIT
git -C "$repo" archive "$rev" | tar -x -C "$tmp"
(
    cd "$tmp"
    patch -p1 -F 0 <<'DIFF'
--- a/src/socket/tcp.rs
+++ b/src/socket/tcp.rs
@@ -698 +698,8 @@
-        let last_win_adjusted = last_ack + last_win - next_ack;
+        let right_edge = last_ack + last_win;
+        // Once the receive cursor reaches or passes the advertised right edge,
+        // the previously advertised window has no space left.
+        let last_win_adjusted = if right_edge > next_ack {
+            right_edge - next_ack
+        } else {
+            0
+        };
--- a/src/wire/mod.rs
+++ b/src/wire/mod.rs
@@ -102 +102,2 @@
-pub mod ipv6;
+/// IPv6 wire formats and address utilities.
+pub mod ipv6;
--- a/src/wire/ipv6.rs
+++ b/src/wire/ipv6.rs
@@ -79 +79,2 @@
-pub trait AddressExt {
+/// Extension methods for IPv6 addresses.
+pub trait AddressExt {
DIFF
)
mv "$tmp" vendor/smoltcp
