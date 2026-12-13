#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

check_disk() {
    [ -b "$1" ] && [ "$(dd if="$1" bs=4096 count=16 status=none | wc -c)" -eq 65536 ]
}

if [ "${1:-}" = "--check-shared-intx" ]; then
    # On QEMU virt, these disks are in PCI slots 1 and 5 and share a PLIC source.
    check_disk /dev/vda &
    first_disk=$!
    check_disk /dev/vdc &
    third_disk=$!
    failed=0
    wait "$first_disk" || failed=1
    wait "$third_disk" || failed=1
    [ "$failed" -eq 0 ]
    echo "Shared PCI INTx disk I/O passed."
elif [ "${1:-}" = "--check-single-msix" ]; then
    check_disk /dev/vda
    # The vectors=1 disk is the 2 GiB ext2 image. The other disks are 512 MiB.
    [ "$(od -An -tx1 -j 1080 -N 2 /dev/vda | tr -d '[:space:]')" = "53ef" ]
    [ "$(dd if=/dev/vda bs=4096 skip=131072 count=1 status=none | wc -c)" -eq 4096 ]
    echo "Single-vector PCI block I/O passed."
fi

echo "Successfully booted."
