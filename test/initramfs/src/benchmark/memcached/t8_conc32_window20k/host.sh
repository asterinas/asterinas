#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

# Run memaslap bench
echo "Running memaslap bench connected to $GUEST_SERVER_IP_ADDRESS"
# -S 1s: Dump statistic information every second
memaslap -s $GUEST_SERVER_IP_ADDRESS:11211 -t 30s -T 8 -c 32 -w 20k -S 1s
