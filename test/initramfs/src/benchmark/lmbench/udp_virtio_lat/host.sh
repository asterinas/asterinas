#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

# Warm up: We intentionally run another test for warmup here.
# Note that we can't use -W option for warmup here because it will fail due to receiving timeout.
echo "Warm up......"
lat_udp -P 1 -N 10 $GUEST_SERVER_IP_ADDRESS >/dev/null 2>&1
# Run lmbench udp client
echo "Running lmbench udp client connected to $GUEST_SERVER_IP_ADDRESS"
lat_udp -P 1 -N 10 $GUEST_SERVER_IP_ADDRESS
