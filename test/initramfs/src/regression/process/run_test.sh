#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

if [ "$(uname -m)" = "x86_64" ]; then
    ./arch_prctl/fsgsbase
fi

./clone3/clone_exit_signal
./clone3/clone_files
./clone3/clone_invalid_exit_signal
./clone3/clone_no_exit_signal
./clone3/clone_parent
./clone3/clone_process

./cpu_affinity/cpu_affinity
./cpu_affinity/permission

./execve/execve
./execve/execve_comm
./execve/execve_dir
./execve/execve_err
./execve/execve_memfd
./execve/execve_mt_parent
./execve/execveat

./exit/exit_code
./exit/exit_procfs

[ "$(uname -m)" = "x86_64" ] && ./fork/fork
./fork_c/fork

./getcpu/getcpu

./getpid/getpid

./personality/personality

./prctl/capbset
./prctl/keepcaps_exec
./prctl/no_new_privs
./prctl/secure_bits
./prctl/subreaper
./prctl/thread_name

./pthread/pthread_signal_test
./pthread/pthread_test

./ptrace/ptrace
./ptrace/set_options

if [ "$(uname -m)" = "x86_64" ]; then
    ./ptrace/debugger
    ./ptrace/read_write_regs
    ./ptrace/regset
fi

if [ "$(uname -m)" = "riscv64" ]; then
    ./riscv_vector/vector
fi

./sched/ioprio_permission
./sched/sched_attr_getset
./sched/sched_param_getset
./sched/sched_param_idle
./sched/sched_set_permission
./sched/setpriority_permission

./signal/kill
./signal/parent_death_signal
./signal/pidfd_send_signal
./signal/rt_sigpending
./signal/signal_fd
./signal/signal_test2
./signal/syscall_restart

if [ "$(uname -m)" = "x86_64" ]; then
    ./signal/fault_signals
    ./signal/sigaltstack
    ./signal/signal_fpu
    ./signal/signal_rflags_df
    ./signal/signal_test
    ./signal/sigtrap
    ./signal/user_regs
fi

./cgroup.sh
./group_session
./job_control
./pidfd
./pidfd_getfd
./set_tid_address
./wait4
