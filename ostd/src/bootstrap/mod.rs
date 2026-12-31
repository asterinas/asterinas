// SPDX-License-Identifier: MPL-2.0

//! A framework for running the steps of the bootstrap process in a correct order.
//!
//! This module contains only the framework.
//! The steps are defined by individual modules,
//! and the bootstrap process that runs them is in [`boot::init`].
//!
//! [`boot::init`]: crate::boot::init
//!
//! # Motivation
//!
//! The bootstrap phase of OSTD sets up the runtime environment
//! so that the kernel above OSTD can later take control and run properly.
//! During this phase, the state of the system is only partially initialized.
//! So some safe OSTD APIs may return wrong results, cause panics,
//! or even trigger undefined behaviors.
//! For example,
//! no code can allocate or use `Frame`s
//! before the metadata of frames is set up.
//! As another example,
//! no code can use `Vec`, `Arc`, or `String`
//! before the heap allocator is ready.
//!
//! Conventionally, the initialization APIs of individual modules
//! state such ordering requirements in ad-hoc safety comments:
//!
//! > This function must be called only once and only on the BSP.
//!
//! > This function must be called after the kernel page table is activated.
//!
//! Such comments are tedious to write, easy to leave incomplete,
//! and must be manually rechecked against the entire bootstrap code
//! whenever a step is added or moved.
//!
//! # Overview
//!
//! This module provides a standard interface
//! for specifying the pre- and post-conditions of a _bootstrap step_,
//! which is a crate-visible initialization API provided by a module.
//! Assuming that the conditions are given correctly by the author of each step,
//! this module leverages the type system to ensure at compile time that
//!
//! 1. the pre-conditions of a step are satisfied
//!    by the combined effects of all prior steps;
//! 2. the post-conditions of a step remain true for all subsequent steps,
//!    unless a later step explicitly removes them;
//! 3. a step runs at most once on each CPU; and
//! 4. the effects of a step, except the last one, are needed by a later step.
//!
//! A bootstrap sequence that violates any of these invariants does not compile.
//!
//! A [`Condition`] is something that is true during a part of the bootstrap phase.
//! Most often, it is that the safe APIs of a module are ready for use.
//! For example,
//! - `HEAP_READY` means that `Vec` and the like can be used;
//! - `CPU_LOCAL_READY` means that CPU-local variables can be used; and
//! - `BOOT_PAGE_TABLE_IN_USE` means that
//!   the current CPU has not given up the boot page table.
//!
//! Each module defines its own conditions
//! and implements its initialization logic
//! as one or more types that implement [`BootstrapStep`].
//! By convention, both are in a submodule named `init`,
//! which separates them from the code that runs after the bootstrap phase.
//!
//! A step declares the conditions that it requires, conflicts with, adds, and removes.
//! _Adding_ a condition means making it true, and _removing_ it means making it false.
//!
//! The steps are run through [`BootstrapCtx`],
//! whose type parameter records the [`History`] of the steps that have run.
//!
//! # Examples
//!
//! The following step activates the kernel page table on the current CPU.
//!
//! ```ignore
//! /// The kernel page table or a page table derived from it is active on the current CPU.
//! pub(crate) const KERNEL_PAGE_TABLE_ACTIVE: Condition =
//!     Condition::per_cpu("mm::kspace::KERNEL_PAGE_TABLE_ACTIVE");
//!
//! /// A step that activates the kernel page table on the current CPU.
//! pub(crate) struct ActivateKernelPageTable;
//!
//! // SAFETY: `run_once` activates the kernel page table, which contains non-executable pages.
//! // The boot page table will not be activated again.
//! unsafe impl BootstrapStep for ActivateKernelPageTable {
//!     type Output = ();
//!
//!     const NAME: &'static str = "mm::kspace::ActivateKernelPageTable";
//!     const REQUIRED_CONDS: &'static [Condition] =
//!         &[CPU_FEATURES_ENABLED, KERNEL_PAGE_TABLE_READY];
//!     const WILL_ADD_CONDS: &'static [Condition] = &[KERNEL_PAGE_TABLE_ACTIVE];
//!
//!     unsafe fn run_once(self) { /* ... */ }
//! }
//! ```
//!
//! It can then be used as a part of the bootstrap process.
//!
//! ```ignore
//! let ctx = ctx
//!     .run_once(InitFrameAllocator)
//!     .run_once(init_kernel_page_table)
//!     .run_once(ActivateKernelPageTable);
//! ```
//!
//! If `ActivateKernelPageTable` were run before `init_kernel_page_table`,
//! building the kernel would fail with the following error:
//!
//! ```text
//! error[E0080]: evaluation panicked: the step `mm::kspace::ActivateKernelPageTable` requires
//!     the condition `mm::kspace::KERNEL_PAGE_TABLE_READY`, which does not hold
//! ```
//!
//! The last note of the error points at the line that runs the step.
//!
//! A step can carry inputs, which are the fields of its type, and produce an output.
//! If the step relies on its inputs for safety,
//! the constructor of the type should be an unsafe function.
//!
//! # Completing the bootstrap process
//!
//! The conditions under which the kernel above OSTD can run are called the _ultimate_ conditions.
//! They are listed in [`boot::init`] and, for architecture-specific steps, in [`arch`].
//! The last step of a bootstrap sequence requires them.
//!
//! If no other step requires the conditions that a new step adds,
//! one of them must be listed as an ultimate condition.
//! Forgetting to do so is an error, too.
//! Otherwise, nothing would tell if the step were lost later.
//!
//! [`arch`]: crate::arch
//!
//! # Bootstrapping APs
//!
//! Each CPU has its own context and its own history.
//! A [`Condition`] is about the state of either the entire system or a single CPU.
//! When the BSP boots APs, all conditions in [`AP_INHERITED_CONDS`] must hold,
//! and APs start their histories with them.
//! From then on, global conditions can no longer be removed,
//! and they can only be added by the BSP.
//! Since an AP does not know what the BSP has added in the meantime,
//! a step that runs on an AP cannot conflict with a global condition.
//!
//! [`AP_INHERITED_CONDS`]: crate::boot::init::AP_INHERITED_CONDS
//!
//! # Limitations
//!
//! What is checked is whether the declarations of the steps are consistent.
//! Whether a declaration matches what the step really does
//! is up to its author, which is why [`BootstrapStep`] is an unsafe trait.
//!
//! In addition, code outside the steps is not checked.
//! So a function that takes a [`BootstrapCtx`] should do little more than run steps.
//!
//! Lastly, a misordered step is reported when the crate is built,
//! but not by `cargo check` or Clippy,
//! since they do not instantiate generic functions.
//! They could report it if the sequence were also written as a type,
//! but then every change to the sequence would have to be made twice.

mod condition;
mod ctx;
mod history;
mod step;

#[cfg(ktest)]
mod test;

pub(crate) use self::{
    condition::Condition,
    ctx::BootstrapCtx,
    history::{CpuRole, History, Record},
    step::BootstrapStep,
};
