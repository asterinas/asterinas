#!/usr/bin/env sh

# SPDX-License-Identifier: MPL-2.0

set -e

# Emit LF-only lines on `ttyS1` for `grep -Fxq` in `run.sh`.
stty -onlcr

report_status() {
    echo "Linux regression exit status: $1"
    # Re-apply `-onlcr` (`TCSADRAIN`) to flush pending UART output before hangup.
    stty -onlcr || true
}
trap 'exit 1' HUP INT TERM
trap 'report_status "$?"' EXIT

# Installed from `test/initramfs/src/regression/scripts/run_regression_test.sh`.
/test/run_regression_test.sh
