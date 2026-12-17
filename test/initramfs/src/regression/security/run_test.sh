#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

./capability/ambient
./capability/capabilities
./capability/capset
./capability/execve
./capability/kill
./capability/reboot
./capability/setfsgid
./capability/setfsuid
./capability/setgid
./capability/setgroups
./capability/setregid
./capability/setresgid
./capability/setresuid
./capability/setreuid
./capability/setuid
./capability/trusted_xattr

./lsm/module_selection
./lsm/yama

./namespace/cgroup_ns
./namespace/ipc_ns_sem
./namespace/mnt_ns
./namespace/proc_nsfs
./namespace/setns
./namespace/unshare
