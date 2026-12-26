#!/bin/bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail
work=${1:?usage: build_virtiofs_test_initramfs.sh NEW_DIRECTORY [normal]}
mode=${2:-two}
[[ "$mode" == two || "$mode" == normal ]] || exit 2
mkdir "$work"
work=$(realpath "$work")
source_root=$(realpath "$(dirname "$0")/..")
mkdir "$work/root"
cat > "$work/init.c" <<'INIT'
#include <stdio.h>
#include <stdlib.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

int main(void)
{
    mkdir("/sys", 0755); mkdir("/proc", 0755); mkdir("/dev", 0755);
    mkdir("/mnt", 0755);
    if (mount("sysfs", "/sys", "sysfs", 0, NULL) ||
        mount("proc", "/proc", "proc", 0, NULL) ||
        mount("devtmpfs", "/dev", "devtmpfs", 0, NULL)) {
        perror("init mount");
        goto fail;
    }
    pid_t child = fork();
    if (child == 0) {
#ifdef FS_NORMAL
        execl("/virtio_fs", "virtio_fs", NULL);
#else
        execl("/virtio_fs", "virtio_fs", "--two-shares", NULL);
#endif
        _exit(127);
    }
    int status;
    if (child < 0 || waitpid(child, &status, 0) != child)
        goto fail;
    status = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    if (access("/mnt/fs-alpha", F_OK) == 0 || access("/mnt/fs-beta", F_OK) == 0) {
        puts("MOUNT_CLEANUP_FAILED"); status = 126;
    }
    printf("FS_INIT_STATUS %d\n", status);
    fflush(NULL); sync(); reboot(RB_POWER_OFF); return 1;
fail:
    puts("FS_INIT_STATUS 127"); fflush(NULL); reboot(RB_POWER_OFF); return 1;
}
INIT
flags=()
[[ "$mode" == normal ]] && flags+=(-DFS_NORMAL)
"${CC:-x86_64-linux-gnu-gcc}" -static -Wall -Wextra -Werror "${flags[@]}" "$work/init.c" -o "$work/root/init"
"${CC:-x86_64-linux-gnu-gcc}" -static -Wall -Wextra -Werror \
    "$source_root/test/initramfs/src/regression/fs/sysfs/device/virtio_fs.c" -o "$work/root/virtio_fs"
(cd "$work/root" && find . -print0 | cpio --null -o -H newc) > "$work/initramfs.cpio"
echo "$work/initramfs.cpio"
