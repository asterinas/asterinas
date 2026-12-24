#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

echo "Running apache bench connected to $GUEST_SERVER_IP_ADDRESS"
redis-benchmark -h $GUEST_SERVER_IP_ADDRESS -n 100000 -c 20 -t ping_inline
