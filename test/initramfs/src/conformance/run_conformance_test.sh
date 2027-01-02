#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

CONFORMANCE_TEST_SUITE=${CONFORMANCE_TEST_SUITE:-ltp}
LTP_DIR=/opt/ltp
GVISOR_DIR=/opt/gvisor
KSELFTEST_DIR=/opt/kselftest
KVMTEST_DIR=/opt/kvmtest
PJDFSTEST_DIR=/opt/pjdfstest
XFSTESTS_DIR=/opt/xfstests
EROFSTEST_DIR=/opt/erofstest

if [ "${CONFORMANCE_TEST_SUITE}" = "ltp" ]; then
    echo "Running LTP syscall tests..."
    if ! "${LTP_DIR}/run_ltp_test.sh"; then
        echo "Error: LTP syscall tests failed." >&2
        exit 1
    fi
elif [ "${CONFORMANCE_TEST_SUITE}" = "gvisor" ]; then
    echo "Running gVisor syscall tests..."
    if ! "${GVISOR_DIR}/run_gvisor_test.sh"; then
        echo "Error: gVisor syscall tests failed." >&2
        exit 2
    fi
elif [ "${CONFORMANCE_TEST_SUITE}" == "kselftest" ]; then
    echo "Running Linux kernel selftest..."
    if ! "${KSELFTEST_DIR}/run_kselftest.sh"; then
        echo "Error: Linux kernel selftest failed." >&2
        exit 3
    fi
elif [ "${CONFORMANCE_TEST_SUITE}" = "pjdfstest" ]; then
    echo "Running pjdfstest..."
    if ! "${PJDFSTEST_DIR}/run_pjdfstest_test.sh"; then
        echo "Error: pjdfstest failed." >&2
        exit 4
    fi
elif [ "${CONFORMANCE_TEST_SUITE}" = "xfstests" ]; then
    echo "Running xfstests..."
    if [ -n "${XFSTESTS_RUNLIST}" ]; then
        set -- -R "${XFSTESTS_RUNLIST}"
    else
        set --
    fi
    if ! "${XFSTESTS_DIR}/run_xfstests.sh" "$@"; then
        echo "Error: xfstests failed." >&2
        exit 5
    fi
elif [ "${CONFORMANCE_TEST_SUITE}" = "erofstest" ]; then
    echo "Running erofstest..."
    if ! "${EROFSTEST_DIR}/run_erofstest.sh"; then
        echo "Error: erofstest failed." >&2
        exit 6
    fi
elif [ "${CONFORMANCE_TEST_SUITE}" = "kvmtest" ]; then
    echo "Running kvmtest..."
    if ! "${KVMTEST_DIR}/run_kvm_hello_world.sh"; then
        echo "Error: kvmtest failed." >&2
        exit 7
    fi
else
    echo "Error: Unknown test suite '${CONFORMANCE_TEST_SUITE}'." >&2
    exit 8
fi

echo "All conformance tests passed."
exit 0
