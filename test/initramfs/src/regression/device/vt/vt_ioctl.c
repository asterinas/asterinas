// SPDX-License-Identifier: MPL-2.0

#define _GNU_SOURCE

#include <fcntl.h>
#include <linux/kd.h>
#include <linux/vt.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#include "../../common/test.h"

#define VT_DENYREL 0
#define VT_ALLOWREL 1

#define VT1_NUM 61
#define VT2_NUM 62

#define VT1_PATH "/dev/tty61"
#define VT2_PATH "/dev/tty62"

#define SLEEP_TIME_US 1000 * 1000
#define VT_WAITACTIVE_TIMEOUT_SEC 5

static int vt1_fd;

static const struct vt_mode auto_mode = {
	.mode = VT_AUTO,
	.waitv = 0,
	.relsig = 0,
	.acqsig = 0,
	.frsig = 0,
};
static const struct vt_mode process_mode = {
	.mode = VT_PROCESS,
	.waitv = 0,
	.relsig = SIGUSR1,
	.acqsig = SIGUSR2,
	.frsig = 0,
};

static volatile int sigusr1_received;
static volatile int sigusr2_received;

static void sigusr1_handler(int sig, siginfo_t *info, void *ctx)
{
	(void)sig;
	(void)info;
	(void)ctx;
	sigusr1_received = 1;
}

static void sigusr2_handler(int sig, siginfo_t *info, void *ctx)
{
	(void)sig;
	(void)info;
	(void)ctx;
	sigusr2_received = 1;
}

static int get_active_vt(int fd)
{
	struct vt_stat state;

	if (ioctl(fd, VT_GETSTATE, &state) < 0)
		return -1;

	return state.v_active;
}

// A controller can refuse a switch after `VT_ACTIVATE` succeeds.
// In both the worker and controller children, the five-second timeout
// relies on an unblocked `SIGALRM` with its default action (termination).
static int vt_waitactive(int fd, int vt)
{
	int ret;

	alarm(VT_WAITACTIVE_TIMEOUT_SEC);
	do {
		ret = ioctl(fd, VT_WAITACTIVE, vt);
	} while (ret == -1 && errno == EINTR);

	alarm(0);
	return ret;
}

FN_BEFORE_ALL(setup_signals_and_vt)
{
	struct sigaction sa;

	memset(&sa, 0, sizeof(sa));
	sa.sa_sigaction = sigusr1_handler;
	sa.sa_flags = SA_SIGINFO;
	sigemptyset(&sa.sa_mask);
	ASSERT_SUCC(sigaction(SIGUSR1, &sa, NULL));

	memset(&sa, 0, sizeof(sa));
	sa.sa_sigaction = sigusr2_handler;
	sa.sa_flags = SA_SIGINFO;
	sigemptyset(&sa.sa_mask);
	ASSERT_SUCC(sigaction(SIGUSR2, &sa, NULL));

	vt1_fd = ASSERT_SUCC(open(VT1_PATH, O_RDWR));
}

FN_TEST(vt_index_validation)
{
	// Test VT_ACTIVATE rejects invalid VT indices
	ASSERT_ERRNO(ioctl(vt1_fd, VT_ACTIVATE, 0), ENXIO);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_ACTIVATE, 64), ENXIO);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_ACTIVATE, -1), ENXIO);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_ACTIVATE, 257), ENXIO);

	// Test VT_WAITACTIVE rejects invalid VT indices
	ASSERT_ERRNO(ioctl(vt1_fd, VT_WAITACTIVE, 0), ENXIO);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_WAITACTIVE, 64), ENXIO);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_WAITACTIVE, -1), ENXIO);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_WAITACTIVE, 257), ENXIO);

	// Test VT_DISALLOCATE rejects invalid VT indices
	ASSERT_ERRNO(ioctl(vt1_fd, VT_DISALLOCATE, 64), ENXIO);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_DISALLOCATE, -1), ENXIO);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_DISALLOCATE, 257), ENXIO);
}

FN_TEST(kd_and_keyboard_mode_validation)
{
	char kb_type;
	int kb_mode, gfx_mode;

	// Test keyboard type query
	ASSERT_RES(ioctl(vt1_fd, KDGKBTYPE, &kb_type), kb_type == KB_101);

	// Test keyboard mode get/set with valid and invalid values
	ASSERT_SUCC(ioctl(vt1_fd, KDGKBMODE, &kb_mode));
	ASSERT_SUCC(ioctl(vt1_fd, KDSKBMODE, kb_mode));
	ASSERT_ERRNO(ioctl(vt1_fd, KDSKBMODE, 0x7fffffff), EINVAL);

	// Test graphics mode get/set with valid and invalid values
	ASSERT_SUCC(ioctl(vt1_fd, KDGETMODE, &gfx_mode));
	ASSERT_SUCC(ioctl(vt1_fd, KDSETMODE, gfx_mode));
	ASSERT_ERRNO(ioctl(vt1_fd, KDSETMODE, 0x7fffffff), EINVAL);
}

FN_TEST(vt_setmode_edge_cases)
{
	struct vt_mode old_mode, invalid_mode, process_mode, new_mode;

	ASSERT_SUCC(ioctl(vt1_fd, VT_GETMODE, &old_mode));

	// Test invalid mode value is rejected
	invalid_mode = old_mode;
	invalid_mode.mode = 0x7f;
	ASSERT_ERRNO(ioctl(vt1_fd, VT_SETMODE, &invalid_mode), EINVAL);

	// Test invalid `relsig` is accepted
	invalid_mode = old_mode;
	invalid_mode.relsig = 256;
	int set_relsig = ioctl(vt1_fd, VT_SETMODE, &invalid_mode);

	// Test invalid `acqsig` is accepted
	invalid_mode = old_mode;
	invalid_mode.acqsig = 256;
	int set_acqsig = ioctl(vt1_fd, VT_SETMODE, &invalid_mode);

	// Test multiple invalid fields are clamped to valid ranges
	invalid_mode = old_mode;
	invalid_mode.waitv = 2;
	invalid_mode.relsig = 256;
	invalid_mode.acqsig = 256;
	invalid_mode.frsig = 256;
	int set_all = ioctl(vt1_fd, VT_SETMODE, &invalid_mode);
	int result = ioctl(vt1_fd, VT_GETMODE, &new_mode);
	ASSERT_SUCC(ioctl(vt1_fd, VT_SETMODE, &old_mode));
	ASSERT(set_relsig == 0);
	ASSERT(set_acqsig == 0);
	ASSERT(set_all == 0);
	ASSERT(result == 0);

	// Test forced-release signal is exposed as `0`
	ASSERT(new_mode.frsig == 0);

	// FIXME: Asterinas converts `struct vt_mode` fields when applying VT_SETMODE:
	// - `waitv` is treated as a boolean; any non-zero value is exposed as `1`.
	// - Out-of-range `relsig`/`acqsig` are treated as no signal.
#ifdef __asterinas__
	ASSERT(new_mode.waitv == 1);
	ASSERT(new_mode.relsig == 0);
	ASSERT(new_mode.acqsig == 0);
#else
	ASSERT(new_mode.waitv == 2);
	ASSERT(new_mode.relsig == 256);
	ASSERT(new_mode.acqsig == 256);
#endif

	// Test switching to VT_PROCESS mode with valid signals
	process_mode = old_mode;
	process_mode.mode = VT_PROCESS;
	process_mode.relsig = SIGUSR1;
	process_mode.acqsig = SIGUSR2;
	ASSERT_SUCC(ioctl(vt1_fd, VT_SETMODE, &process_mode));

	// Verify VT_PROCESS mode signals are properly set
	result = ioctl(vt1_fd, VT_GETMODE, &new_mode);
	ASSERT_SUCC(ioctl(vt1_fd, VT_SETMODE, &old_mode));
	ASSERT(result == 0);
	ASSERT(new_mode.mode == VT_PROCESS);
	ASSERT(new_mode.relsig == SIGUSR1);
	ASSERT(new_mode.acqsig == SIGUSR2);
}

FN_TEST(vt_openqry_reflects_opened_vt)
{
	int next_vt, next_vt_fd, next_vt_after_open, next_vt_after_close;
	char next_vt_path[32];

	// Get the next available VT
	ASSERT_SUCC(ioctl(vt1_fd, VT_OPENQRY, &next_vt));
	SKIP_TEST_IF(next_vt == -1);
	ASSERT(next_vt >= 1 && next_vt <= 63);

	// Open the VT and verify the next available VT changes
	snprintf(next_vt_path, sizeof(next_vt_path), "/dev/tty%d", next_vt);
	next_vt_fd = ASSERT_SUCC(open(next_vt_path, O_RDWR));
	ASSERT_SUCC(ioctl(vt1_fd, VT_OPENQRY, &next_vt_after_open));
	ASSERT(next_vt_after_open == -1 || next_vt_after_open != next_vt);

	// Close the VT and verify it becomes available again
	ASSERT_SUCC(close(next_vt_fd));
	ASSERT_SUCC(ioctl(vt1_fd, VT_OPENQRY, &next_vt_after_close));
	ASSERT(next_vt_after_close == next_vt);
}

// VT_SETMODE makes the caller the controller.
// Run the checks in a child so the worker can restore the saved mode
// even if the controller aborts.
static bool run_controller(int fd, void (*check)(int))
{
	pid_t pid = ASSERT_SUCC(fork());
	if (pid == 0) {
		die_with_worker();
		check(fd);
		_exit(EXIT_SUCCESS);
	}

	return wait_for_child_success(pid);
}

static void activate_vt1(int vt1_fd)
{
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT1_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT1_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);
}

static void check_with_saved_mode(int fd, void (*check)(int))
{
	struct vt_mode old_mode;
	ASSERT_SUCC(ioctl(fd, VT_GETMODE, &old_mode));
	bool ok = run_controller(fd, check);
	int restored = ioctl(fd, VT_SETMODE, &old_mode);
	if (!ok && get_active_vt(vt1_fd) == VT2_NUM)
		activate_vt1(vt1_fd);
	ASSERT(restored == 0);
	ASSERT(ok);
}

static void check_with_vt1_restored(void (*check)(int))
{
	bool ok = run_controller(vt1_fd, check);
	if (!ok)
		activate_vt1(vt1_fd);
	ASSERT(ok);
}

static void check_no_pending_switch(int vt1_fd)
{
	// In VT_AUTO mode, VT_ACKACQ should fail without pending switch
	ASSERT_SUCC(ioctl(vt1_fd, VT_SETMODE, &auto_mode));
	ASSERT_ERRNO(ioctl(vt1_fd, VT_RELDISP, VT_ACKACQ), EINVAL);

	// In VT_PROCESS mode, VT_ACKACQ succeeds but
	// VT_DENYREL/VT_ALLOWREL fail without pending switch
	ASSERT_SUCC(ioctl(vt1_fd, VT_SETMODE, &process_mode));
	ASSERT_SUCC(ioctl(vt1_fd, VT_RELDISP, VT_ACKACQ));
	ASSERT_ERRNO(ioctl(vt1_fd, VT_RELDISP, VT_DENYREL), EINVAL);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_RELDISP, VT_ALLOWREL), EINVAL);
}

FN_TEST(vt_reldisp_without_pending_switch)
{
	check_with_saved_mode(vt1_fd, check_no_pending_switch);
}

static void check_ackacq_switch(int vt1_fd)
{
	int vt2_fd;

	vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));

	// Activate VT1
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT1_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT1_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);

	// Set VT1 to process mode
	ASSERT_SUCC(ioctl(vt1_fd, VT_SETMODE, &process_mode));

	// Request a VT2 switch
	sigusr1_received = 0;
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT2_NUM));
	// Sleep to allow signal handler to run
	usleep(SLEEP_TIME_US);
	ASSERT(sigusr1_received == 1);

	// Test VT_ACKACQ completes the switch immediately
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);
	ASSERT_SUCC(ioctl(vt1_fd, VT_RELDISP, VT_ACKACQ));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT2_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT2_NUM);

	// VT_ACKACQ without a pending switch is a no-op
	ASSERT_SUCC(ioctl(vt1_fd, VT_RELDISP, VT_ACKACQ));

	// Switch back to VT1
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT1_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT1_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);

	ASSERT_SUCC(close(vt2_fd));
}

FN_TEST(vt_reldisp_ackacq_completes_switch)
{
	check_with_saved_mode(vt1_fd, check_ackacq_switch);
}

static void check_inactive_vt(int vt2_fd)
{
	// Activate VT1 so VT2 is inactive
	ASSERT_SUCC(ioctl(vt2_fd, VT_ACTIVATE, VT1_NUM));
	ASSERT_SUCC(vt_waitactive(vt2_fd, VT1_NUM));
	ASSERT_RES(get_active_vt(vt2_fd), _ret == VT1_NUM);

	// Set VT2 to process mode while inactive
	ASSERT_SUCC(ioctl(vt2_fd, VT_SETMODE, &process_mode));

	// Test VT_ACKACQ on inactive VT succeeds, but VT_ALLOWREL fails
	ASSERT_SUCC(ioctl(vt2_fd, VT_RELDISP, VT_ACKACQ));
	ASSERT_ERRNO(ioctl(vt2_fd, VT_RELDISP, VT_ALLOWREL), EINVAL);
}

FN_TEST(vt_reldisp_ackacq_on_inactive_process_vt)
{
	int vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));
	check_with_saved_mode(vt2_fd, check_inactive_vt);
	ASSERT_SUCC(close(vt2_fd));
}

static void check_nonstandard_release(int vt1_fd)
{
	int vt2_fd;

	vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));

	// Activate VT1
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT1_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT1_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);

	// Set VT1 to process mode
	ASSERT_SUCC(ioctl(vt1_fd, VT_SETMODE, &process_mode));

	// Request a VT2 switch
	sigusr1_received = 0;
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT2_NUM));
	// Sleep to allow signal handler to run
	usleep(SLEEP_TIME_US);
	ASSERT(sigusr1_received == 1);
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);

	// Test a non-standard VT_RELDISP value is treated as VT_ALLOWREL
	ASSERT_SUCC(ioctl(vt1_fd, VT_RELDISP, 123));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT2_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT2_NUM);

	// Switch back to VT1
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT1_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT1_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);

	ASSERT_SUCC(close(vt2_fd));
}

FN_TEST(vt_reldisp_nonstandard_value_treated_as_allow_release)
{
	check_with_saved_mode(vt1_fd, check_nonstandard_release);
}

static void check_switch_in_process_mode(int vt1_fd)
{
	int vt2_fd;

	vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));

	// Activate VT1
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT1_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT1_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);

	// Set VT1 to process mode
	ASSERT_SUCC(ioctl(vt1_fd, VT_SETMODE, &process_mode));

	// Request a VT2 switch
	sigusr1_received = 0;
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT2_NUM));
	// Sleep to allow signal handler to run
	usleep(SLEEP_TIME_US);
	ASSERT(sigusr1_received == 1);

	// Test denying the switch
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);
	ASSERT_SUCC(ioctl(vt1_fd, VT_RELDISP, VT_DENYREL));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_RELDISP, VT_ALLOWREL), EINVAL);

	// Request a VT2 switch
	sigusr1_received = 0;
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT2_NUM));
	// Sleep to allow signal handler to run
	usleep(SLEEP_TIME_US);
	ASSERT(sigusr1_received == 1);
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);

	// Test allowing the switch
	ASSERT_SUCC(ioctl(vt1_fd, VT_RELDISP, VT_ALLOWREL));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT2_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT2_NUM);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_RELDISP, VT_ALLOWREL), EINVAL);

	// Switch back to VT1
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT1_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT1_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);

	ASSERT_SUCC(close(vt2_fd));
}

FN_TEST(vt_switch_in_process_mode)
{
	check_with_saved_mode(vt1_fd, check_switch_in_process_mode);
}

FN_TEST(vt_activate_ignores_switch_rejection)
{
	int vt2_fd;
	int old_mode;

	vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));

	// Activate VT1
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT1_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT1_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);

	// Set KD_GRAPHICS mode which can reject VT switches
	ASSERT_SUCC(ioctl(vt1_fd, KDGETMODE, &old_mode));
	ASSERT_SUCC(ioctl(vt1_fd, KDSETMODE, KD_GRAPHICS));

	// Test VT_ACTIVATE succeeds even though the switch may be rejected
	int activated = ioctl(vt1_fd, VT_ACTIVATE, VT2_NUM);
	int active = get_active_vt(vt1_fd);
	int restored = ioctl(vt1_fd, KDSETMODE, old_mode);
	if (active == VT2_NUM)
		activate_vt1(vt1_fd);
	ASSERT(restored == 0);
	ASSERT(activated == 0);
	ASSERT(active == VT1_NUM);
	ASSERT_SUCC(close(vt2_fd));
}

static void check_busy_vt(int vt1_fd)
{
	int vt2_fd;

	vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));
	ASSERT_SUCC(close(vt2_fd));

	// Test VT2 cannot be deallocated while active
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT2_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT2_NUM));
	ASSERT_ERRNO(ioctl(vt1_fd, VT_DISALLOCATE, VT2_NUM), EBUSY);

	vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));

	// Test VT2 cannot be deallocated while open
	activate_vt1(vt1_fd);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_DISALLOCATE, VT2_NUM), EBUSY);

	// Test closing the file allows deallocation
	ASSERT_SUCC(close(vt2_fd));
	// Sleep to ensure kernel has processed the close
	usleep(SLEEP_TIME_US);
	ASSERT_SUCC(ioctl(vt1_fd, VT_DISALLOCATE, VT2_NUM));

	// Test reopening resets open file tracking
	vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT2_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT2_NUM));
	ASSERT_ERRNO(ioctl(vt1_fd, VT_DISALLOCATE, VT2_NUM), EBUSY);

	// Test closing the file allows deallocation
	activate_vt1(vt1_fd);
	ASSERT_SUCC(close(vt2_fd));
	// Sleep to ensure kernel has processed the close
	usleep(SLEEP_TIME_US);
	ASSERT_SUCC(ioctl(vt1_fd, VT_DISALLOCATE, VT2_NUM));
}

FN_TEST(vt_cannot_disallocate_while_open)
{
	check_with_vt1_restored(check_busy_vt);
}

static void check_deallocation(int vt1_fd)
{
	struct vt_mode mode;
	int gfx_mode;
	int kb_mode;
	int vt2_fd;

	vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));

	// Set VT2 to process mode
	mode = process_mode;
	mode.waitv = 1;
	ASSERT_SUCC(ioctl(vt2_fd, VT_SETMODE, &mode));
	ASSERT_SUCC(ioctl(vt2_fd, VT_GETMODE, &mode));
	ASSERT(mode.mode == VT_PROCESS);
	ASSERT(mode.waitv == 1);
	ASSERT(mode.relsig == SIGUSR1);
	ASSERT(mode.acqsig == SIGUSR2);

	// Move VT2 away from its default graphics and keyboard modes
	ASSERT_SUCC(ioctl(vt2_fd, KDSETMODE, KD_GRAPHICS));
	ASSERT_SUCC(ioctl(vt2_fd, KDGETMODE, &gfx_mode));
	ASSERT(gfx_mode == KD_GRAPHICS);
	ASSERT_SUCC(ioctl(vt2_fd, KDSKBMODE, K_XLATE));
	ASSERT_SUCC(ioctl(vt2_fd, KDGKBMODE, &kb_mode));
	ASSERT(kb_mode == K_XLATE);

	// Deallocate VT2
	ASSERT_SUCC(close(vt2_fd));
	// Sleep to ensure kernel has processed the close
	usleep(SLEEP_TIME_US);
	ASSERT_SUCC(ioctl(vt1_fd, VT_DISALLOCATE, VT2_NUM));

	// Reopen and verify mode behavior matches deallocation result
	vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));
	ASSERT_SUCC(ioctl(vt2_fd, VT_GETMODE, &mode));
	ASSERT(mode.mode == VT_AUTO);
	ASSERT(mode.waitv == 0);
	ASSERT(mode.relsig == 0);
	ASSERT(mode.acqsig == 0);
	ASSERT(mode.frsig == 0);
	ASSERT_SUCC(ioctl(vt2_fd, KDGETMODE, &gfx_mode));
	ASSERT(gfx_mode == KD_TEXT);
	ASSERT_SUCC(ioctl(vt2_fd, KDGKBMODE, &kb_mode));
	ASSERT(kb_mode == K_UNICODE);

	ASSERT_SUCC(close(vt2_fd));
}

FN_TEST(vt_disallocate_resets_vt_state)
{
	// Activate VT1
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT1_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT1_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT1_NUM);

	// Only the controller opens VT2, so once it exits the worker can
	// try to deallocate VT2 even if the controller failed to do so.
	bool ok = run_controller(vt1_fd, check_deallocation);
	if (!ok)
		ioctl(vt1_fd, VT_DISALLOCATE, VT2_NUM);
	ASSERT(ok);
}

static void check_tty0_reference(int vt1_fd)
{
	int vt2_fd, tty0_fd;

	vt2_fd = ASSERT_SUCC(open(VT2_PATH, O_RDWR));

	// Activate VT2 and open `/dev/tty0` which should point to VT2
	ASSERT_SUCC(ioctl(vt1_fd, VT_ACTIVATE, VT2_NUM));
	ASSERT_SUCC(vt_waitactive(vt1_fd, VT2_NUM));
	ASSERT_RES(get_active_vt(vt1_fd), _ret == VT2_NUM);
	tty0_fd = ASSERT_SUCC(open("/dev/tty0", O_RDWR));

	activate_vt1(vt1_fd);

	// Test VT2 is busy due to `tty0_fd` reference
	ASSERT_SUCC(close(vt2_fd));
	// Sleep to ensure kernel has processed the close
	usleep(SLEEP_TIME_US);
	ASSERT_ERRNO(ioctl(vt1_fd, VT_DISALLOCATE, VT2_NUM), EBUSY);

	// Close `tty0_fd` and verify VT2 can now be deallocated
	ASSERT_SUCC(close(tty0_fd));
	// Sleep to ensure kernel has processed the close
	usleep(SLEEP_TIME_US);
	ASSERT_SUCC(ioctl(vt1_fd, VT_DISALLOCATE, VT2_NUM));
}

FN_TEST(tty0_keeps_vt_busy_across_switches)
{
	check_with_vt1_restored(check_tty0_reference);
}

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(vt1_fd));
}
