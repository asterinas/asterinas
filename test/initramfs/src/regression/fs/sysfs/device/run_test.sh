#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

cd "$(dirname "$0")"

./mem
./pci
./virtio
./virtio_fs

echo "All device model tests passed."
