// SPDX-License-Identifier: MPL-2.0

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(pipe_1[0]));
	ASSERT_SUCC(close(pipe_1[1]));
	ASSERT_SUCC(close(pipe_2[0]));
	ASSERT_SUCC(close(pipe_2[1]));
	ASSERT_SUCC(close(sock[0]));
	ASSERT_SUCC(close(sock[1]));
	ASSERT_SUCC(close(epoll_fd));
	ASSERT_SUCC(close(event_fd));
	ASSERT_SUCC(close(timer_fd));
	ASSERT_SUCC(close(signal_fd));
	ASSERT_SUCC(close(inotify_fd));
	ASSERT_SUCC(close(pid_fd));
	ASSERT_SUCC(close(mem_fd));
	ASSERT_SUCC(close(ns_uts_fd));
	ASSERT_SUCC(kill(child, SIGKILL));
	int status;
	ASSERT_RES(waitpid(child, &status, 0),
		   _ret == child && WIFSIGNALED(status) &&
			   WTERMSIG(status) == SIGKILL);
}
