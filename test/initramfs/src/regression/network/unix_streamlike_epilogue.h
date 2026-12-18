/* SPDX-License-Identifier: MPL-2.0 */

FN_AFTER_ALL(cleanup)
{
	ASSERT_SUCC(close(sk_unbound));

	ASSERT_SUCC(close(sk_bound));

	ASSERT_SUCC(close(sk_listen));

	ASSERT_SUCC(close(sk_connected));

	ASSERT_SUCC(close(sk_accepted));

	ASSERT_SUCC(unlink(BOUND_ADDR.sun_path));

	ASSERT_SUCC(unlink(LISTEN_ADDR.sun_path));
}
