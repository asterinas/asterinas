#!/bin/sh
# SPDX-License-Identifier: MPL-2.0
profile_setup() {
    # Legacy tests retain their original system mounts and fixture topology.
    return 0
}
profile_cleanup() {
    return 0
}
