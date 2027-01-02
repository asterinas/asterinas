#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

./clock_nanosleep/nanosleep_err
./clock_nanosleep/nanosleep_short

./gettimeofday/gettimeofday

./itimer/setitimer
./itimer/timer_create

./timerfd/timerfd_clockid
./timerfd/timerfd_readiness
./alarm/alarm_itimer
