#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

# Run apache bench
echo "Running apache bench connected to $GUEST_SERVER_IP_ADDRESS"
ab -n 10000 -c 20 http://$GUEST_SERVER_IP_ADDRESS:8080/index.html
