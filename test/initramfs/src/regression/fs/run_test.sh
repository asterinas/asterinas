#!/bin/sh
# SPDX-License-Identifier: MPL-2.0

set -e

FS_SUITE_DIR=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
export FS_SUITE_DIR
cd "$FS_SUITE_DIR"
. "$FS_SUITE_DIR/lib/runner.sh"
fs_main "$@"
