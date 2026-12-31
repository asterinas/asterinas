// SPDX-License-Identifier: MPL-2.0

//! The bootstrap context.

use core::marker::PhantomData;

use super::{
    BootstrapStep,
    history::{After, CpuRole, History},
    step::{StepSpec, check_end},
};

/// The bootstrap context of the current CPU, on which the steps in `H` have run.
///
/// The context is the only means of running a [`BootstrapStep`].
/// Running a step consumes the context and returns a new one with a longer history.
/// Since there is only one context for each CPU,
/// the history covers every step that has run on the CPU.
///
/// A misordered step is reported as an error at compile time.
/// The error names the step and points at the call that runs it.
/// Note that the error can be detected only after generic types are instantiated.
/// So it is reported when building the kernel, but not by `cargo check` or Clippy.
#[must_use = "the bootstrap phase must be completed with `finish`"]
pub(crate) struct BootstrapCtx<H: History> {
    _history: PhantomData<H>,
    // The context must stay on the CPU that it describes, so it is `!Send` and `!Sync`.
    _not_send_sync: PhantomData<*const ()>,
}

impl<R: CpuRole> BootstrapCtx<R> {
    /// Creates the bootstrap context for the current CPU.
    ///
    /// # Safety
    ///
    /// The caller must ensure that
    /// 1. this method is called only once on each CPU, before any step runs on the CPU;
    /// 2. `R` is the role of the current CPU;
    /// 3. all conditions in `R::RECORD` hold, and no others do,
    ///    except that an AP may not know all the global conditions that hold; and
    /// 4. whenever a step runs with the context, no guards that disable local IRQs or preemption
    ///    are alive because some steps enable local IRQs.
    pub(crate) unsafe fn new_once() -> Self {
        // SAFETY: The context is new, so the history contains no steps.
        // The other conditions are upheld by the caller.
        unsafe { Self::new_unchecked() }
    }
}

impl<H: History> BootstrapCtx<H> {
    /// Runs a step that has no output.
    pub(crate) fn run_once<S: BootstrapStep<Output = ()>>(
        self,
        step: S,
    ) -> BootstrapCtx<After<H, S>> {
        // The same check is in `run_once_with_output`.
        // It is not shared by calling that method or another generic one
        // because the compiler reports where the method that contains the check is called,
        // which should be a line in the bootstrap sequence.
        const { StepSpec::of::<S>().assert_can_follow(H::RECORD) };

        // SAFETY: The order of the step is checked above.
        let ((), ctx) = unsafe { self.run_once_unchecked(step) };
        ctx
    }

    /// Runs a step and returns its output.
    pub(crate) fn run_once_with_output<S: BootstrapStep>(
        self,
        step: S,
    ) -> (S::Output, BootstrapCtx<After<H, S>>) {
        const { StepSpec::of::<S>().assert_can_follow(H::RECORD) };

        // SAFETY: The order of the step is checked above.
        unsafe { self.run_once_unchecked(step) }
    }

    /// Runs a step without checking whether it can run after the steps in `H`.
    ///
    /// # Safety
    ///
    /// The caller must ensure that [`StepSpec::assert_can_follow`] succeeds
    /// for the step `S` and the history `H`.
    unsafe fn run_once_unchecked<S: BootstrapStep>(
        self,
        step: S,
    ) -> (S::Output, BootstrapCtx<After<H, S>>) {
        // SAFETY:
        // 1. By induction, `H::RECORD` tells the conditions that hold at this point,
        //    except that an AP may not know all the global conditions that hold:
        //    this is true for a new context (guaranteed by the caller of `new_once`),
        //    and remains true after each step (guaranteed by the implementer of the step).
        //    So the check by the caller ensures that the required conditions hold
        //    and that the conflicting ones, which are never global on an AP, do not.
        // 2. There is only one context for each CPU,
        //    and the check by the caller rejects a step that is already in the history.
        //    It also ensures that global conditions are only added on the BSP,
        //    and only removed on the BSP before APs are booted.
        let output = unsafe { step.run_once() };

        // SAFETY: The step has just run after those in `H`. The only context of this CPU is consumed.
        let ctx = unsafe { BootstrapCtx::new_unchecked() };

        (output, ctx)
    }

    /// Completes the bootstrap phase on the current CPU.
    ///
    /// This checks that the effects of every step except the last one are needed by a later step.
    pub(crate) fn finish(self) {
        const {
            if let Err(violation) = check_end(H::RECORD) {
                violation.fail("the bootstrap sequence");
            }
        }
    }

    /// Creates a context that claims the history `H`.
    ///
    /// # Safety
    ///
    /// The caller must ensure that the steps in `H`, and no others, have run on the current CPU,
    /// and that there is no other context for the CPU.
    unsafe fn new_unchecked() -> Self {
        Self {
            _history: PhantomData,
            _not_send_sync: PhantomData,
        }
    }
}
