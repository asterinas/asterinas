#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

# Run lmbench tcp client
echo "Running lmbench tcp client connected to $GUEST_SERVER_IP_ADDRESS"
lat_tcp -P 1 $GUEST_SERVER_IP_ADDRESS
