#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

# Run iperf3 client
echo "Running iperf3 client connected to $GUEST_SERVER_IP_ADDRESS"
iperf3 -R -u -b 0 -l 1460 -c $GUEST_SERVER_IP_ADDRESS -f m
