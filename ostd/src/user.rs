// SPDX-License-Identifier: MPL-2.0

//! User mode.

use crate::{
    arch::{cpu::context::UserContext, trap::TrapFrame},
    irq::DisabledLocalIrqGuard,
};

/// The internal interface that every CPU architecture-specific [`UserContext`] implements.
///
/// It is only visible in `ostd`.
pub(crate) trait UserContextApiInternal {
    /// Goes to user space with the context, and comes back when a trap occurs.
    ///
    /// A _trap_ is a system call, a CPU exception, or an interrupt.
    /// After this method returns, the trap must be handled with [`Self::handle_trap`].
    ///
    /// Local IRQs are disabled on entry, as witnessed by `irq_guard`,
    /// and are disabled on return.
    /// They are enabled while the CPU is in user space.
    fn run(&mut self, irq_guard: &DisabledLocalIrqGuard);

    /// Handles the trap that made [`Self::run`] return.
    ///
    /// This method returns the [`ReturnReason`] to report to the user of [`UserMode`], if any.
    /// It returns `None` for a trap that it handles entirely
    /// (an interrupt, or a virtualization exception in an Intel TDX guest)
    /// if no kernel event is pending afterward.
    fn handle_trap<H: UserModeHooks>(
        &mut self,
        hooks: &H,
        irq_guard: DisabledLocalIrqGuard,
    ) -> Option<ReturnReason>;

    /// Uses the information inside CpuContext to build a trapframe
    fn as_trap_frame(&self) -> TrapFrame;
}

/// The common interface that every CPU architecture-specific [`UserContext`] implements.
pub trait UserContextApi {
    /// Sets the instruction pointer
    fn set_instruction_pointer(&mut self, ip: usize);

    /// Gets the instruction pointer
    fn instruction_pointer(&self) -> usize;

    /// Sets the stack pointer
    fn set_stack_pointer(&mut self, sp: usize);

    /// Gets the stack pointer
    fn stack_pointer(&self) -> usize;
}

/// Code execution in the user mode.
///
/// This type enables executing the code in user space from a task in the kernel
/// space safely.
///
/// Here is a sample code on how to use `UserMode`.
///
/// ```no_run
/// # fn handle_return(_reason: ostd::user::ReturnReason) -> bool { false }
/// #
/// use ostd::{
///     arch::cpu::context::UserContext,
///     user::{DummyUserHooks, UserMode},
/// };
///
/// let user_ctx = UserContext::default();
/// let mut user_mode = UserMode::new(user_ctx);
///
/// // Note: Users should activate a suitable `VmSpace` before to support
/// // user-mode execution.
///
/// user_mode.loop_with_until(&DummyUserHooks, |_hooks, return_reason, _user_ctx| {
///     // Handle the event, e.g., a system call, and return `true` to exit.
///     handle_return(return_reason)
/// });
/// ```
pub struct UserMode {
    context: UserContext,
}

// An instance of `UserMode` is bound to the current task. So it must not be sent to other tasks.
impl !Send for UserMode {}
// Note that implementing `!Sync` is unnecessary
// because entering the user space via `UserMode` requires taking a mutable reference.

impl UserMode {
    /// Creates a new `UserMode`.
    pub fn new(context: UserContext) -> Self {
        Self { context }
    }

    /// Executes in user space until `on_return_fn` returns `true`.
    ///
    /// This method enters user space repeatedly.
    /// Each time user space returns the control of the CPU to the kernel
    /// for one of the three reasons indicated by [`ReturnReason`],
    /// `on_return_fn` is invoked to handle it:
    /// 1. A system call is issued by user space;
    /// 2. A CPU exception is triggered by user space;
    /// 3. A kernel event is pending, as indicated by [`UserModeHooks::has_kernel_event`].
    ///
    /// For a trap that this method handles entirely, such as an interrupt,
    /// `on_return_fn` is invoked only if a kernel event is pending afterward.
    ///
    /// # Panics
    ///
    /// Panics if called in atomic mode, or if `on_return_fn` or [`UserModeHooks::has_kernel_event`]
    /// leaves atomic mode active before re-entering user space.
    #[track_caller]
    pub fn loop_with_until<H, F>(&mut self, hooks: &H, mut on_return_fn: F)
    where
        H: UserModeHooks,
        F: FnMut(&H, ReturnReason, &mut UserContext) -> bool,
    {
        crate::task::atomic_mode::might_sleep();

        loop {
            crate::task::scheduler::might_preempt();

            let irq_guard = crate::irq::disable_local();
            hooks.pre_user_run(&irq_guard);
            self.context.run(&irq_guard);
            let return_reason = self.context.handle_trap(hooks, irq_guard);

            if let Some(return_reason) = return_reason
                && on_return_fn(hooks, return_reason, &mut self.context)
            {
                return;
            }

            crate::task::atomic_mode::might_sleep();
        }
    }

    /// Returns an immutable reference the user-mode CPU context.
    pub fn context(&self) -> &UserContext {
        &self.context
    }

    /// Returns a mutable reference the user-mode CPU context.
    pub fn context_mut(&mut self) -> &mut UserContext {
        &mut self.context
    }
}

/// A reason as to why the control of the CPU is returned from
/// the user space to the kernel.
#[derive(Debug, Eq, PartialEq)]
pub enum ReturnReason {
    /// A system call is issued by the user space.
    UserSyscall,
    /// A CPU exception is triggered by the user space.
    UserException,
    /// A kernel event is pending
    KernelEvent,
}

/// Hooks that will be called during [`UserMode::loop_with_until`].
pub trait UserModeHooks {
    /// Checks whether a kernel event is pending.
    ///
    /// This method will be called after user space is interrupted
    /// by external interrupts. If the result is `true`,
    /// [`UserMode::loop_with_until`] will invoke its callback with [`ReturnReason::KernelEvent`].
    fn has_kernel_event(&self) -> bool {
        false
    }

    /// Prepares user space execution.
    ///
    /// This method will be called just before entering user space.
    /// Local IRQs are disabled and will only be enabled after entering user space.
    fn pre_user_run(&self, _guard: &DisabledLocalIrqGuard) {}
}

/// A struct that provides dummy (no-op) user mode hooks.
pub struct DummyUserHooks;

impl UserModeHooks for DummyUserHooks {}
